//! Important-event projections retain cursor semantics and consult current state.

mod common;

use accord_core::ops::{ManagerAsk, QuestionAsk, Reason};
use accord_core::record::{Answer, TicketBlocks};
use accord_core::service::{AckRequest, EventsPage, EventsRequest};
use accord_core::{AttemptState, Event, EventType, Identity, JobKind, Op};
use accord_engine::OutcomeKind;
use common::*;
use serde_json::json;
use std::time::Duration;

fn request(h: &Harness) -> EventsRequest {
    EventsRequest {
        consumer: "notifier".into(),
        objective_id: h.obj.clone(),
        important_only: true,
        limit: 500,
        ..Default::default()
    }
}

fn page(h: &Harness) -> EventsPage {
    h.eng.events(&Identity::User, request(h)).unwrap()
}

fn signals(page: &EventsPage) -> Vec<&str> {
    page.events
        .iter()
        .map(|e| e.payload.as_ref().unwrap()["signal"].as_str().unwrap())
        .collect()
}

#[test]
fn current_questions_tickets_and_status_omit_private_text() {
    let mut h = Harness::new("important_questions");
    h.create(vec![]);
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    let asked = h
        .report_as(
            &c.who,
            vec![ch(
                Op::QuestionAsk,
                &QuestionAsk {
                    title: "private question title".into(),
                    context: "private context".into(),
                    recommendation: "private suggestion".into(),
                    ticket_blocks: Some(TicketBlocks::Nothing),
                    ..Default::default()
                },
            )],
        )
        .unwrap();
    let question = &asked.records[0].id;
    let p = page(&h);
    assert_eq!(signals(&p), ["question"]);
    assert_eq!(p.events[0].record_id, *question);
    assert!(p.events[0].request_id.is_empty() && p.events[0].actor.is_empty());
    assert!(!serde_json::to_string(&p).unwrap().contains("private"));
    h.answer(
        question,
        Answer {
            text: "private answer".into(),
            ..Default::default()
        },
    );
    assert!(page(&h).events.is_empty());

    let manager = h.must_user(vec![ch(
        Op::ManagerAsk,
        &ManagerAsk {
            question: "private request".into(),
        },
    )]);
    let manage = h.run_until(JobKind::Manage);
    h.run_job(&manage).unwrap();
    let p = page(&h);
    assert_eq!(signals(&p), ["manager_answered"]);
    assert_eq!(p.events[0].record_id, manager.records[0].id);
    assert!(
        !serde_json::to_string(&p)
            .unwrap()
            .contains("fake manager reply")
    );

    h.must_user(vec![ch(
        Op::ObjectivePause,
        &Reason {
            reason: "private reason".into(),
        },
    )]);
    h.must_user(vec![ch_nil(Op::ObjectiveResume)]);
    h.must_user(vec![ch(
        Op::ObjectivePause,
        &Reason {
            reason: "new private reason".into(),
        },
    )]);
    let p = page(&h);
    assert_eq!(signals(&p), ["manager_answered", "objective_status"]);
    assert_eq!(
        p.events.last().unwrap().payload.as_ref().unwrap()["state"],
        "paused"
    );
    assert!(!serde_json::to_string(&p).unwrap().contains("private"));
    assert_eq!(p.cursor, 0);
    let raw = h
        .eng
        .events(
            &Identity::User,
            EventsRequest {
                important_only: false,
                ..request(&h)
            },
        )
        .unwrap();
    assert_eq!(raw.next_seq, p.next_seq);
    assert!(
        serde_json::to_string(&raw)
            .unwrap()
            .contains("private reason")
    );
    assert_eq!(
        h.eng
            .ack(
                &Identity::User,
                AckRequest {
                    consumer: "notifier".into(),
                    objective_id: h.obj.clone(),
                    seq: p.next_seq
                }
            )
            .unwrap()
            .cursor,
        p.next_seq
    );
    assert!(page(&h).events.is_empty());
}

#[tokio::test]
async fn filtered_wait_advances_locally_through_routine_events() {
    let mut h = Harness::new("important_wait");
    h.create(vec![]);
    let one = EventsRequest {
        limit: 1,
        ..request(&h)
    };
    let p = h
        .eng
        .wait_events(&Identity::User, one, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(p.events.is_empty() && p.more && p.next_seq > p.cursor);
    let idle = h
        .eng
        .wait_events(&Identity::User, request(&h), Duration::from_millis(20))
        .await
        .unwrap();
    assert!(idle.events.is_empty() && !idle.more);
    assert_eq!(idle.cursor, 0);
    assert_eq!(idle.next_seq, h.max_seq());
    let req = request(&h);
    let eng = h.eng.clone();
    let wait = tokio::spawn(async move {
        eng.wait_events(&Identity::User, req, Duration::from_secs(5))
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    h.must_user(vec![ch(
        Op::CriterionAdd,
        &json!({"text":"routine","required":false}),
    )]);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!wait.is_finished());
    h.must_user(vec![ch(
        Op::ObjectivePause,
        &Reason {
            reason: "important".into(),
        },
    )]);
    let p = tokio::time::timeout(Duration::from_secs(2), wait)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(signals(&p), ["objective_status"]);
    assert_eq!(p.cursor, 0);
}

#[test]
fn failed_jobs_and_uncertain_attempts_disappear_after_resolution() {
    let mut h = Harness::new("important_job_failures");
    h.create(vec![]);
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    h.store
        .write(|tx| -> accord_store::Result<()> {
            let mut attempt = tx.get_attempt(&c.attempt.id)?;
            attempt.state = AttemptState::Uncertain;
            tx.update_attempt(&attempt)?;
            tx.append_event(&Event {
                seq: 0,
                objective_id: h.obj.clone(),
                event_type: EventType::AttemptUncertain.as_str().into(),
                record_id: String::new(),
                record_rev: 0,
                actor: "private actor".into(),
                request_id: "private request".into(),
                payload: Some(
                    json!({"attempt_id":attempt.id,"job_id":j.id,"reason":"private reason"}),
                ),
                at: h.now(),
            })?;
            Ok(())
        })
        .unwrap();
    let p = page(&h);
    assert_eq!(signals(&p), ["attempt_uncertain"]);
    assert_eq!(
        p.events[0].payload.as_ref().unwrap()["attempt_id"],
        c.attempt.id
    );
    assert!(!serde_json::to_string(&p).unwrap().contains("private"));
    h.finish(&c, OutcomeKind::Failed, "private failure", "");
    let p = page(&h);
    assert_eq!(signals(&p), ["job_failed", "escalation"]);
    assert_eq!(p.events[0].payload.as_ref().unwrap()["job_id"], j.id);
    assert!(!serde_json::to_string(&p).unwrap().contains("private"));
    let q = h.open_questions()[0].rec.id.clone();
    h.answer(
        &q,
        Answer {
            option_key: "retry".into(),
            ..Default::default()
        },
    );
    assert!(page(&h).events.is_empty());
}

#[test]
fn human_approval_and_failed_manager_tickets_are_current_notifications() {
    let mut h = Harness::new("important_approval");
    h.add_plan(
        "gated",
        "version: 1
name: gated
acceptance: user
agents:
  author: {profile: claude}
phases:
  - id: design
    kind: design
    agent: author
    human: {approve: true}
",
    );
    h.create_with(vec![], Some("gated"), None, None).unwrap();
    h.run_all();
    let p = page(&h);
    assert_eq!(signals(&p), ["approval_needed"]);
    let phase_question = h.open_questions()[0].rec.id.clone();
    assert_eq!(p.events[0].record_id, phase_question);
    h.answer(
        &phase_question,
        Answer {
            option_key: accord_board::OPT_APPROVE.into(),
            ..Default::default()
        },
    );
    h.run_all();
    let p = page(&h);
    assert_eq!(signals(&p), ["approval_needed"]);
    let accept = h.open_questions()[0].rec.id.clone();
    assert_ne!(accept, phase_question);
    assert_eq!(p.events[0].record_id, accept);
    h.answer(
        &accept,
        Answer {
            option_key: accord_board::OPT_ACCEPT.into(),
            ..Default::default()
        },
    );
    h.run_all();
    let ticket = h.must_user(vec![ch(
        Op::ManagerAsk,
        &ManagerAsk {
            question: "private final question".into(),
        },
    )]);
    let p = page(&h);
    assert_eq!(signals(&p), ["objective_status", "manager_failed"]);
    assert_eq!(p.events[0].payload.as_ref().unwrap()["state"], "completed");
    assert_eq!(p.events[1].record_id, ticket.records[0].id);
    assert!(!serde_json::to_string(&p).unwrap().contains("private"));
}

#[test]
fn reopened_approval_disappears_after_the_replacement_verdict() {
    let mut h = Harness::new("important_reopened");
    h.add_plan(
        "review-notes",
        "version: 1
name: review-notes
acceptance: none
agents:
  writer: {profile: claude}
  checker: {profile: codex}
kinds:
  notes: {produces: document, instructions: Write release notes.}
phases:
  - id: notes
    kind: notes
    agent: writer
    check: {agent: checker}
    human: {approve: true}
",
    );
    h.create_with(vec![], Some("review-notes"), None, None)
        .unwrap();
    h.run_all();
    let q = h.open_questions()[0].rec.id.clone();
    h.answer(
        &q,
        Answer {
            option_key: accord_board::OPT_REJECT.into(),
            text: "private feedback".into(),
            ..Default::default()
        },
    );
    let revision = h.run_until(JobKind::Custom);
    h.run_job(&revision).unwrap();
    let p = page(&h);
    assert_eq!(signals(&p), ["approval_reopened"]);
    let target = h.board().outputs()[0].rec.id.clone();
    assert_eq!(p.events[0].payload.as_ref().unwrap()["target_id"], target);
    h.run_all();
    assert_eq!(signals(&page(&h)), ["approval_needed"]);
}
