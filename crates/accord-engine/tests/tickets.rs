//! Tickets and parking (docs/PLANS.md, "Agents are not blocked"): every
//! agent request returns a ticket at once; what it blocks decides whether
//! the agent may submit; parking ends an attempt as waiting without using
//! the attempt budget and resumes the same job (same assignment, same
//! provider session) once the answers arrive.

mod common;

use accord_core::ops::{JobPark, QuestionAsk};
use accord_core::record::{Answer, ObjectiveState, TicketBlocks};
use accord_core::{AttemptState, Change, Code, Job, JobKind, JobState, Op, ReportRequest};
use accord_engine::OutcomeKind;
use common::*;

fn question(title: &str, blocks: Option<TicketBlocks>, part: &str) -> Change {
    ch(
        Op::QuestionAsk,
        &QuestionAsk {
            title: title.into(),
            context: "c".into(),
            recommendation: "r".into(),
            ticket_blocks: blocks,
            part: part.into(),
            ..Default::default()
        },
    )
}

fn park(done: &str) -> Change {
    ch(
        Op::JobPark,
        &JobPark {
            done_so_far: done.into(),
            waiting_on: Vec::new(),
        },
    )
}

fn report(
    h: &mut Harness,
    c: &Claimed,
    changes: Vec<Change>,
) -> Result<accord_core::Receipt, accord_core::Error> {
    let rid = h.req_id();
    h.eng.report(
        &c.who,
        ReportRequest {
            request_id: rid,
            objective_id: h.obj.clone(),
            changes,
            ..Default::default()
        },
    )
}

fn text(t: &str) -> Answer {
    Answer {
        text: t.into(),
        ..Default::default()
    }
}

/// The research job, claimed.
fn research(h: &mut Harness) -> (Job, Claimed) {
    h.create(vec![]);
    let j = h.queued()[0].clone();
    assert_eq!(j.kind, JobKind::Research);
    let c = h.claim(&j.id);
    (j, c)
}

#[test]
fn request_returns_its_ticket_at_once() {
    let mut h = Harness::new("request_returns_its_ticket_at_once");
    let (j, c) = research(&mut h);
    let r = report(&mut h, &c, vec![question("q?", None, "")]).expect("ask");
    let qid = r.records[0].id.clone();
    let t = h.board().job_tickets(&j.id);
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].id, qid);
    assert_eq!(t[0].status, "open");
    assert_eq!(t[0].blocks, TicketBlocks::Result, "result is the default");
    assert_eq!(t[0].kind, "question");
    // The job keeps running: the attempt is not ended by the request.
    assert_eq!(h.job(&j.id).state, JobState::Running);
}

#[test]
fn nothing_and_part_tickets_let_the_result_through() {
    for (blocks, part) in [(TicketBlocks::Nothing, ""), (TicketBlocks::Part, "sources")] {
        let mut h = Harness::new(&format!("nothing_and_part_{blocks}"));
        let (j, c) = research(&mut h);
        report(&mut h, &c, vec![question("q?", Some(blocks), part)]).expect("ask");
        let brief = default_behavior(&mut h, &j);
        report(&mut h, &c, brief).expect("the result goes through");
        h.finish(&c, OutcomeKind::Succeeded, "", "");
        assert_eq!(h.job(&j.id).state, JobState::Succeeded);
        assert_eq!(h.queued_kinds(), vec!["design"]);
    }
}

#[test]
fn part_needs_its_name() {
    let mut h = Harness::new("part_needs_its_name");
    let (_, c) = research(&mut h);
    want_code(
        report(
            &mut h,
            &c,
            vec![question("q?", Some(TicketBlocks::Part), "")],
        ),
        Code::Invalid,
    );
    want_code(
        report(
            &mut h,
            &c,
            vec![question("q?", Some(TicketBlocks::Result), "x")],
        ),
        Code::Invalid,
    );
}

#[test]
fn submit_with_an_open_result_ticket_is_refused_with_park_guidance() {
    let mut h = Harness::new("submit_with_an_open_result_ticket_is_refused");
    let (j, c) = research(&mut h);
    let r = report(&mut h, &c, vec![question("q?", None, "")]).expect("ask");
    let qid = r.records[0].id.clone();
    let brief = default_behavior(&mut h, &j);
    let e = want_code(report(&mut h, &c, brief), Code::Gate);
    assert!(e.message.contains("accord_park"), "{e:?}");
    let d = e.details.expect("details");
    assert_eq!(d["park"], true);
    assert_eq!(d["open_tickets"][0], qid.as_str());
    // A question and a result in one report: refused the same way.
    let mut both = default_behavior(&mut h, &j);
    both.push(question("again?", None, ""));
    want_code(report(&mut h, &c, both), Code::Gate);
}

#[test]
fn tester_parks_for_a_missing_prerequisite_then_verifies_only_the_remaining_check() {
    let mut h = Harness::new("tester_prerequisite");
    h.create(vec![]);
    let j = h.run_until(JobKind::Verify);
    let worker = h.claim(&j.id);
    let mut results = verify_changes(&j, &[]);
    let complete = results.pop().unwrap();
    report(&mut h, &worker, vec![results.remove(0)]).unwrap();
    let missing = h.crit_ids()[1].clone();
    let err = want_code(report(&mut h, &worker, vec![complete.clone()]), Code::Gate);
    assert!(err.message.contains(&missing));
    let ask = question(
        &format!("Which sample covers {missing}?"),
        Some(TicketBlocks::Result),
        "",
    );
    let qid = report(&mut h, &worker, vec![ask]).unwrap().records[0]
        .id
        .clone();
    let blocked = want_code(report(&mut h, &worker, vec![complete]), Code::Gate);
    assert!(blocked.message.contains("accord_park"));
    report(&mut h, &worker, vec![park("Waiting for the sample")]).unwrap();
    h.finish(&worker, OutcomeKind::Retry, "parked", "");
    assert_eq!(h.job(&j.id).state, JobState::Waiting);
    assert_eq!(h.board().evidence().len(), 1);
    h.answer(&qid, text("Use sample.csv"));
    let retry = h.run_until(JobKind::Verify);
    assert_eq!(j.id, retry.id);
    assert_eq!(job_input(&retry)["criteria"], serde_json::json!([missing]));
    h.run_job(&retry).unwrap();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn park_is_refused_without_a_result_ticket_and_with_a_result() {
    let mut h = Harness::new("park_is_refused_without_a_result_ticket");
    let (j, c) = research(&mut h);
    want_code(report(&mut h, &c, vec![park("nothing")]), Code::Gate);
    report(
        &mut h,
        &c,
        vec![question("q?", Some(TicketBlocks::Nothing), "")],
    )
    .expect("ask");
    want_code(report(&mut h, &c, vec![park("nothing")]), Code::Gate);
    report(&mut h, &c, vec![question("q2?", None, "")]).expect("ask");
    let mut both = default_behavior(&mut h, &j);
    both.push(park("both"));
    want_code(report(&mut h, &c, both), Code::Gate);
    report(&mut h, &c, vec![park("drafted the brief")]).expect("park");
    // Nothing more from a parked attempt.
    want_code(
        report(
            &mut h,
            &c,
            vec![question("q3?", Some(TicketBlocks::Nothing), "")],
        ),
        Code::Gate,
    );
}

#[test]
fn park_uses_no_attempt_and_resumes_the_same_job_in_the_same_session() {
    let mut h = Harness::new("park_uses_no_attempt_and_resumes");
    let (j, c) = research(&mut h);
    let r = report(&mut h, &c, vec![question("q?", None, "")]).expect("ask");
    let qid = r.records[0].id.clone();
    report(&mut h, &c, vec![park("read the repository")]).expect("park");
    h.finish(&c, OutcomeKind::Retry, "exited", "");
    let jw = h.job(&j.id);
    assert_eq!(jw.state, JobState::Waiting);
    assert_eq!(jw.attempts_used(), 0);
    let at = h
        .activity()
        .attempts
        .into_iter()
        .find(|a| a.id == c.attempt.id)
        .expect("attempt");
    assert_eq!(at.state, AttemptState::Parked);
    assert!(at.error.contains("read the repository"), "{}", at.error);
    let session = h.asg(&j.assignment_id).session_id;
    assert!(!session.is_empty());
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
    assert!(h.queued().is_empty());

    h.answer(&qid, text("power users"));
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].id, j.id);
    assert_eq!(q[0].assignment_id, j.assignment_id, "same assignment");
    assert_eq!(
        h.asg(&j.assignment_id).session_id,
        session,
        "same provider session"
    );
    let t = &h.board().job_tickets(&j.id)[0];
    assert_eq!(t.status, "answered");
    assert_eq!(t.answer.as_ref().expect("answer")["text"], "power users");
    assert_eq!(t.answer.as_ref().unwrap()["answered_by"], "user");
    assert_eq!(t.answer.as_ref().unwrap()["overrode_manager"], false);
    assert_eq!(
        job_input(&q[0])["answers"][0]["answer"],
        *t.answer.as_ref().unwrap()
    );
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn an_attempt_ending_with_an_open_result_ticket_and_no_park_is_parked() {
    let mut h = Harness::new("ending_with_open_result_ticket_is_parked");
    let (j, c) = research(&mut h);
    report(&mut h, &c, vec![question("q?", None, "")]).expect("ask");
    h.finish(
        &c,
        OutcomeKind::Retry,
        "worker exited without submitting a result",
        "",
    );
    assert_eq!(h.job(&j.id).state, JobState::Waiting);
    assert_eq!(h.job(&j.id).attempts_used(), 0);
    // A failing provider (binary missing) still fails the job.
    let mut h = Harness::new("failed_attempt_is_not_parked");
    let (j, c) = research(&mut h);
    report(&mut h, &c, vec![question("q?", None, "")]).expect("ask");
    h.finish(&c, OutcomeKind::Failed, "binary missing", "");
    assert_eq!(h.job(&j.id).state, JobState::Failed);
}

#[test]
fn repeated_parking_never_exhausts_the_attempt_budget() {
    let mut h = Harness::new("repeated_parking_never_exhausts");
    h.create(vec![]);
    let j = h.queued()[0].clone();
    let max = j.max_attempts;
    for i in 0..(max + 2) {
        let c = h.claim(&j.id);
        let r = report(&mut h, &c, vec![question(&format!("q{i}?"), None, "")]).expect("ask");
        h.finish(&c, OutcomeKind::Retry, "exited", "");
        assert_eq!(h.job(&j.id).state, JobState::Waiting, "round {i}");
        h.answer(&r.records[0].id, text("ok"));
        assert_eq!(h.job(&j.id).state, JobState::Queued, "round {i}");
    }
    assert_eq!(h.job(&j.id).attempts_used(), 0);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn waiting_job_resumes_only_when_every_result_ticket_is_answered() {
    let mut h = Harness::new("resumes_when_every_result_ticket_answered");
    let (j, c) = research(&mut h);
    let a = report(&mut h, &c, vec![question("a?", None, "")])
        .expect("ask")
        .records[0]
        .id
        .clone();
    let b = report(&mut h, &c, vec![question("b?", None, "")])
        .expect("ask")
        .records[0]
        .id
        .clone();
    let n = report(
        &mut h,
        &c,
        vec![question("n?", Some(TicketBlocks::Nothing), "")],
    )
    .expect("ask")
    .records[0]
        .id
        .clone();
    report(&mut h, &c, vec![park("half")]).expect("park");
    h.finish(&c, OutcomeKind::Retry, "", "");
    h.answer(&a, text("x"));
    assert_eq!(h.job(&j.id).state, JobState::Waiting);
    h.answer(&b, text("y"));
    assert_eq!(
        h.job(&j.id).state,
        JobState::Queued,
        "nothing tickets do not hold it"
    );
    // The open `nothing` ticket does not stop the result either.
    let c = h.claim(&j.id);
    let brief = default_behavior(&mut h, &j);
    report(&mut h, &c, brief).expect("result");
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    assert_eq!(h.job(&j.id).state, JobState::Succeeded);
    assert_eq!(h.open_questions().len(), 1);
    assert_eq!(h.open_questions()[0].rec.id, n);
}

#[test]
fn a_parked_job_is_cancelled_with_its_objective() {
    let mut h = Harness::new("parked_job_cancelled_with_objective");
    let (j, c) = research(&mut h);
    report(&mut h, &c, vec![question("q?", None, "")]).expect("ask");
    h.finish(&c, OutcomeKind::Retry, "", "");
    assert_eq!(h.job(&j.id).state, JobState::Waiting);
    h.must_user(vec![ch_nil(Op::ObjectiveCancel)]);
    assert_eq!(h.job(&j.id).state, JobState::Cancelled);
}
