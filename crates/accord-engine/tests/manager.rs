//! The manager (docs/PLANS.md, "Manager"): requests, the one manage job
//! per objective, failure that blocks nothing, the abilities a plan grants
//! (each recorded with its name) and the hard limits no plan can lift.

mod common;

use std::sync::Barrier;

use accord_core::ops::{
    ConsultAnswer, ManagerAnswer, ManagerApprove, ManagerAsk, ManagerGuide, ManagerNoteOp,
    ManagerReply, QuestionAsk,
};
use accord_core::record::{
    Answer, ConsultationState, Escalation, FindingState, ManagerRequestState, ObjectiveState,
    QuestionState, Ruling, TicketBlocks,
};
use accord_core::{Change, Code, Identity, Job, JobKind, JobState, Op, Persona, ReportRequest};
use accord_engine::OutcomeKind;
use common::*;
use serde_json::json;

/// The full plan with a `manager:` block appended.
fn with_manager(h: &mut Harness, name: &str, block: &str) {
    let block = block.to_owned();
    h.add_full_variant(name, move |y| format!("{y}\n{block}"));
}

fn ask(h: &mut Harness, q: &str) -> String {
    let r = h.must_user(vec![ch(Op::ManagerAsk, &ManagerAsk { question: q.into() })]);
    r.records[0].id.clone()
}

fn manage_jobs(h: &Harness) -> Vec<Job> {
    h.jobs_in(None)
        .into_iter()
        .filter(|j| j.kind == JobKind::Manage)
        .collect()
}

fn live_manage(h: &Harness) -> Vec<Job> {
    manage_jobs(h)
        .into_iter()
        .filter(|j| {
            matches!(
                j.state,
                JobState::Queued | JobState::Running | JobState::Waiting
            )
        })
        .collect()
}

fn request_state(h: &Harness, id: &str) -> (ManagerRequestState, String, String) {
    let b = h.board();
    let r = b.manager_request_by_id(id).expect("request");
    (r.state, r.data.answer.clone(), r.data.failure.clone())
}

fn reply() -> Change {
    ch(
        Op::ManagerReply,
        &ManagerReply {
            answer: "status".into(),
            based_on: Vec::new(),
        },
    )
}

fn agent_question(blocks: TicketBlocks) -> Change {
    ch(
        Op::QuestionAsk,
        &QuestionAsk {
            title: "Which separator?".into(),
            context: "c".into(),
            recommendation: "equals".into(),
            ticket_blocks: Some(blocks),
            ..Default::default()
        },
    )
}

/// Runs to the first implement job, has it ask a result-blocking question
/// and park; returns (implement job, question id).
fn implementer_asks(h: &mut Harness) -> (Job, String) {
    let imp = h.run_until(JobKind::Implement);
    let c = h.claim(&imp.id);
    let r = h
        .report_as(&c.who, vec![agent_question(TicketBlocks::Result)])
        .expect("ask");
    let qid = r.records[0].id.clone();
    h.finish(&c, OutcomeKind::Retry, "parked", "");
    assert_eq!(h.job(&imp.id).state, JobState::Waiting);
    (imp, qid)
}

// ---------------------------------------------------------------- thin manager

#[test]
fn the_user_asks_and_the_manager_replies_without_interrupting_work() {
    let mut h = Harness::new("manager_ask_reply");
    h.create(vec![]);
    let research = h.queued()[0].clone();
    let c = h.claim(&research.id);
    let rid = ask(&mut h, "How far along are we?");
    assert_eq!(request_state(&h, &rid).0, ManagerRequestState::Pending);
    let m = live_manage(&h);
    assert_eq!(m.len(), 1);
    assert_eq!(job_input(&m[0])["requests"][0], rid.as_str());
    let asg = h.asg(&m[0].assignment_id);
    assert_eq!(asg.persona, Persona::Manager);
    // The working agent's attempt is untouched.
    assert_eq!(h.job(&research.id).state, JobState::Running);
    h.run_job(&m[0]).expect("reply");
    let (st, answer, _) = request_state(&h, &rid);
    assert_eq!(st, ManagerRequestState::Answered);
    assert_eq!(answer, "fake manager reply");
    assert_eq!(h.job(&research.id).state, JobState::Running);
    let brief = default_behavior(&mut h, &research);
    h.report_as(&c.who, brief).expect("research goes on");
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    // A finished objective's manager does not run: the request fails at
    // once (the user tool then returns the plain board status).
    let second = ask(&mut h, "again?");
    let (st, _, why) = request_state(&h, &second);
    assert_eq!(st, ManagerRequestState::Failed);
    assert!(why.contains("completed"), "{why}");
}

#[test]
fn requests_are_batched_into_one_manage_job_at_a_time() {
    let mut h = Harness::new("manager_coalesce");
    h.create(vec![]);
    let r1 = ask(&mut h, "one");
    let r2 = ask(&mut h, "two");
    assert_eq!(live_manage(&h).len(), 1, "one manage job per objective");
    let first = live_manage(&h)[0].clone();
    h.run_job(&first).expect("reply 1");
    assert_eq!(request_state(&h, &r1).0, ManagerRequestState::Answered);
    // The second request arrived after the job was created: the next run.
    assert_eq!(request_state(&h, &r2).0, ManagerRequestState::Pending);
    let next = live_manage(&h);
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].assignment_id, first.assignment_id, "same session");
    h.run_job(&next[0]).expect("reply 2");
    assert_eq!(request_state(&h, &r2).0, ManagerRequestState::Answered);
    assert!(live_manage(&h).is_empty());
}

#[test]
fn concurrent_user_asks_get_separate_turns_from_each_other_and_background_work() {
    let mut h = Harness::new("manager_concurrent_asks");
    with_manager(
        &mut h,
        "concurrent-asks",
        "manager:\n  max_turns: 4\n  can: [add_context, digest]\n",
    );
    h.create_with(vec![], Some("concurrent-asks"), None, None)
        .expect("create");

    let research = h.run_until(JobKind::Research);
    let researcher = h.claim(&research.id);
    let question = h
        .report_as(&researcher.who, vec![agent_question(TicketBlocks::Nothing)])
        .expect("open inbox item")
        .records[0]
        .id
        .clone();
    let one_manage_job = |h: &Harness| {
        let mut jobs = live_manage(h);
        assert_eq!(jobs.len(), 1, "one live manager job: {jobs:?}");
        jobs.pop().unwrap()
    };
    let inbox_job = one_manage_job(&h);
    let manager = h.claim(&inbox_job.id);
    let brief = default_behavior(&mut h, &research);
    h.report_as(&researcher.who, brief).expect("research brief");
    h.finish(&researcher, OutcomeKind::Succeeded, "", "");

    let questions = ["What passed?", "What is next?", "What is blocked?"];
    let barrier = Barrier::new(questions.len());
    std::thread::scope(|scope| {
        let handles: Vec<_> = questions
            .into_iter()
            .enumerate()
            .map(|(index, question)| {
                let (engine, objective, barrier) = (&h.eng, &h.obj, &barrier);
                scope.spawn(move || {
                    let request = ReportRequest {
                        request_id: format!("concurrent-manager-ask-{index}"),
                        objective_id: objective.clone(),
                        changes: vec![ch(
                            Op::ManagerAsk,
                            &ManagerAsk {
                                question: question.into(),
                            },
                        )],
                        ..Default::default()
                    };
                    barrier.wait();
                    let first = engine
                        .report(&Identity::User, request.clone())
                        .expect("ask");
                    let replay = engine.report(&Identity::User, request).expect("repeat ask");
                    assert!(replay.replayed);
                    assert_eq!(replay.records, first.records);
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("ask thread");
        }
    });

    let b = h.board();
    let requests = b.manager_requests();
    assert_eq!(requests.len(), 5, "one inbox, one digest and three asks");
    assert!(
        requests
            .iter()
            .all(|r| r.state == ManagerRequestState::Pending)
    );
    let inbox = requests.iter().find(|r| r.data.trigger == "inbox").unwrap();
    assert_eq!(inbox.data.refs, std::slice::from_ref(&question));
    assert_eq!(job_input(&inbox_job)["requests"], json!([inbox.rec.id]));
    let digest = requests
        .iter()
        .find(|r| r.data.trigger == "phase_done")
        .unwrap();
    assert_eq!(digest.data.refs, ["research"]);
    let mut asks: Vec<_> = requests
        .iter()
        .filter(|r| r.data.trigger == "ask")
        .collect();
    asks.sort_by_key(|r| r.rec.created_at);
    assert_eq!(asks.len(), 3);
    assert_eq!(one_manage_job(&h).id, inbox_job.id);

    let complete = |h: &Harness, claimed: &Claimed, answer: &str, mut changes: Vec<Change>| {
        changes.push(ch(
            Op::ManagerReply,
            &ManagerReply {
                answer: answer.into(),
                based_on: vec![],
            },
        ));
        let request = ReportRequest {
            request_id: format!("manager-reply-{}", claimed.attempt.job_id),
            objective_id: h.obj.clone(),
            changes,
            ..Default::default()
        };
        let first = h.eng.report(&claimed.who, request.clone()).expect("reply");
        let replay = h.eng.report(&claimed.who, request).expect("repeat reply");
        assert!(replay.replayed);
        assert_eq!(replay.records, first.records);
        h.finish(claimed, OutcomeKind::Succeeded, "", "");
    };
    let note = |kind: &str, target: &str, text: &str| {
        ch(
            Op::ManagerNote,
            &ManagerNoteOp {
                kind: kind.into(),
                target: target.into(),
                text: text.into(),
                ..Default::default()
            },
        )
    };
    complete(
        &h,
        &manager,
        "Inbox context added",
        vec![note("context", &question, "Confirm the export separator.")],
    );

    let digest_job = one_manage_job(&h);
    assert_eq!(job_input(&digest_job)["requests"], json!([digest.rec.id]));
    let manager = h.claim(&digest_job.id);
    complete(
        &h,
        &manager,
        "Digest recorded",
        vec![note(
            "digest",
            "research",
            "The export requirements are documented.",
        )],
    );

    for request in &asks[..2] {
        let job = one_manage_job(&h);
        assert_eq!(job_input(&job)["requests"], json!([request.rec.id]));
        let manager = h.claim(&job.id);
        let answer = format!("Answer to {}", request.data.question);
        complete(&h, &manager, &answer, vec![]);
        let b = h.board();
        let answered = b.manager_request_by_id(&request.rec.id).unwrap();
        assert_eq!(answered.state, ManagerRequestState::Answered);
        assert_eq!(answered.data.answer, answer);
        assert_eq!(answered.data.job_id, job.id);
    }

    let b = h.board();
    let fallback = b.manager_request_by_id(&asks[2].rec.id).unwrap();
    assert_eq!(fallback.state, ManagerRequestState::Failed);
    assert!(fallback.data.failure.contains("max_turns"));
    assert!(fallback.data.answer.is_empty());
    assert!(fallback.data.job_id.is_empty());
    assert!(live_manage(&h).is_empty());
    assert_eq!(manage_jobs(&h).len(), 4);
    assert_eq!(b.manager_requests().len(), 5);
    for (kind, count) in [("reply", 4), ("context", 1), ("digest", 1)] {
        assert_eq!(
            b.manager_notes()
                .iter()
                .filter(|note| note.data.kind == kind)
                .count(),
            count
        );
    }
}

#[test]
fn an_in_flight_legacy_batch_cannot_attribute_its_reply_to_individual_asks() {
    let mut h = Harness::new("manager_legacy_batch");
    h.create(vec![]);
    let first = ask(&mut h, "What passed?");
    let mut job = live_manage(&h).pop().unwrap();
    let second = ask(&mut h, "What failed?");
    job.input = Some(serde_json::json!({"requests": [first, second]}));
    h.store.write(|tx| tx.update_job(&job)).unwrap();

    h.run_job(&job).expect("legacy run completes");
    for id in [first, second] {
        let (state, answer, reason) = request_state(&h, &id);
        assert_eq!(state, ManagerRequestState::Failed);
        assert!(answer.is_empty());
        assert!(reason.contains("individual answer"), "{reason}");
    }
    assert!(live_manage(&h).is_empty());
}

#[test]
fn the_manager_runs_while_the_objective_waits_for_the_user() {
    let mut h = Harness::new("manager_waiting_input");
    h.add_full_variant("ask-research", |y| {
        y.replacen(
            "description: Writes the research brief.\n    profile: claude",
            "description: Writes the research brief.\n    profile: ask",
            1,
        )
    });
    h.create_with(vec![], Some("ask-research"), None, None)
        .expect("create");
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
    let rid = ask(&mut h, "what is blocked?");
    let m = live_manage(&h);
    assert_eq!(m.len(), 1);
    h.run_job(&m[0]).expect("reply");
    assert_eq!(request_state(&h, &rid).0, ManagerRequestState::Answered);
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
}

#[test]
fn a_disabled_manager_fails_the_request_at_once() {
    let mut h = Harness::new("manager_disabled");
    with_manager(&mut h, "nomgr", "manager: {enabled: false}\n");
    h.create_with(vec![], Some("nomgr"), None, None)
        .expect("create");
    let rid = ask(&mut h, "status?");
    let (st, _, why) = request_state(&h, &rid);
    assert_eq!(st, ManagerRequestState::Failed);
    assert!(why.contains("off"), "{why}");
    assert!(manage_jobs(&h).is_empty());
}

#[test]
fn the_manager_is_bounded_by_max_turns() {
    let mut h = Harness::new("manager_max_turns");
    with_manager(&mut h, "one-turn", "manager:\n  max_turns: 1\n");
    h.create_with(vec![], Some("one-turn"), None, None)
        .expect("create");
    let r1 = ask(&mut h, "one");
    let m = live_manage(&h)[0].clone();
    h.run_job(&m).expect("reply");
    assert_eq!(request_state(&h, &r1).0, ManagerRequestState::Answered);
    let r2 = ask(&mut h, "two");
    let (st, _, why) = request_state(&h, &r2);
    assert_eq!(st, ManagerRequestState::Failed);
    assert!(why.contains("max_turns"), "{why}");
    assert!(live_manage(&h).is_empty());
}

/// The built-in manager runs on profile `claude`; without that profile it
/// runs on the profile of the plan's first phase author.
#[test]
fn the_default_manager_falls_back_to_a_configured_profile() {
    let mut cfg = test_config();
    let claude = cfg.profiles.remove("claude").expect("claude profile");
    cfg.profiles.insert("big".into(), claude);
    let mut h = Harness::with_config("manager_default_profile", cfg);
    h.add_full_variant("no-claude", |y| y.replace("claude", "big"));
    h.create_with(vec![], Some("no-claude"), None, None)
        .expect("create");
    ask(&mut h, "How far along?");
    let m = live_manage(&h);
    assert_eq!(m.len(), 1, "the manager runs");
    assert_eq!(h.asg(&m[0].assignment_id).profile, "big");
}

#[test]
fn a_failing_manager_blocks_nothing() {
    let mut h = Harness::new("manager_fails");
    h.create(vec![]);
    let before = h.open_questions().len();
    let rid = ask(&mut h, "status?");
    for _ in 0..10 {
        let Some(m) = live_manage(&h)
            .into_iter()
            .find(|j| j.state == JobState::Queued)
        else {
            break;
        };
        let c = h.claim(&m.id);
        h.finish(&c, OutcomeKind::Failed, "provider down", "provider");
    }
    let (st, _, why) = request_state(&h, &rid);
    assert_eq!(st, ManagerRequestState::Failed);
    assert!(why.contains("manager failed"), "{why}");
    assert_eq!(
        h.open_questions().len(),
        before,
        "no question about the manager"
    );
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn the_manager_cannot_reply_for_another_job() {
    let mut h = Harness::new("manager_reply_only_manage");
    h.create(vec![]);
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    want_code(h.report_as(&c.who, vec![reply()]), Code::Forbidden);
}

// ---------------------------------------------------------------- abilities

#[test]
fn thin_manager_has_no_abilities() {
    let mut h = Harness::new("manager_thin_no_abilities");
    h.create(vec![]);
    let (_, qid) = implementer_asks(&mut h);
    // A thin manager is not run for an inbox item.
    assert!(manage_jobs(&h).is_empty());
    ask(&mut h, "status?");
    let m = live_manage(&h)[0].clone();
    let c = h.claim(&m.id);
    let crit = h.crit_ids()[0].clone();
    for change in [
        ch(
            Op::ManagerAnswer,
            &ManagerAnswer {
                ticket: qid.clone(),
                answer: "equals".into(),
                based_on: vec![crit.clone()],
            },
        ),
        ch(
            Op::ManagerGuide,
            &ManagerGuide {
                phase: "implement".into(),
                text: "t".into(),
                ..Default::default()
            },
        ),
        ch(
            Op::ManagerNote,
            &ManagerNoteOp {
                kind: "digest".into(),
                target: "design".into(),
                text: "t".into(),
                ..Default::default()
            },
        ),
        ch(
            Op::ManagerApprove,
            &ManagerApprove {
                question: qid.clone(),
                text: "t".into(),
            },
        ),
    ] {
        want_code(h.report_as(&c.who, vec![change]), Code::Forbidden);
    }
}

#[test]
fn answer_from_record_answers_an_agent_and_cites_the_record() {
    let mut h = Harness::new("manager_answer_from_record");
    with_manager(&mut h, "afr", "manager:\n  can: [answer_from_record]\n");
    h.create_with(vec![], Some("afr"), None, None)
        .expect("create");
    let (imp, qid) = implementer_asks(&mut h);
    // The inbox item triggers a manager run.
    let m = live_manage(&h);
    assert_eq!(m.len(), 1);
    let req = job_input(&m[0])["requests"][0]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let b = h.board();
    let r = b.manager_request_by_id(&req).expect("request");
    assert_eq!(r.data.trigger, "inbox");
    assert_eq!(r.data.refs, vec![qid.clone()]);
    let c = h.claim(&m[0].id);
    let answer = |based_on: Vec<String>| {
        ch(
            Op::ManagerAnswer,
            &ManagerAnswer {
                ticket: qid.clone(),
                answer: "equals".into(),
                based_on,
            },
        )
    };
    // Citations must exist and settle the question.
    want_code(h.report_as(&c.who, vec![answer(vec![])]), Code::Invalid);
    want_code(
        h.report_as(&c.who, vec![answer(vec!["dec_0000000000000000".into()])]),
        Code::Invalid,
    );
    want_code(
        h.report_as(&c.who, vec![answer(vec![qid.clone()])]),
        Code::Invalid,
    );
    want_code(
        h.report_as(&c.who, vec![answer(vec!["plan:nowhere".into()])]),
        Code::Invalid,
    );
    let crit = h.crit_ids()[0].clone();
    h.report_as(
        &c.who,
        vec![answer(vec![crit.clone(), "plan:implement".into()])],
    )
    .expect("answer from the record");
    let b = h.board();
    let q = b.question_by_id(&qid).expect("q");
    assert_eq!(q.state, QuestionState::Answered);
    let cite = q.data.manager.clone().expect("marked as the manager's");
    assert_eq!(cite.ability, "answer_from_record");
    assert_eq!(cite.based_on, vec![crit, "plan:implement".to_owned()]);
    let notes = b.manager_notes();
    assert!(
        notes
            .iter()
            .any(|n| n.data.ability == "answer_from_record" && n.data.target == qid)
    );
    // The waiting implementer resumes.
    assert_eq!(h.job(&imp.id).state, JobState::Queued);
    let attributed = accord_board::question_answer(q).unwrap();
    assert_eq!(attributed["answered_by"], "manager");
    assert_eq!(attributed["question_rev"], q.rec.rev);
    assert_eq!(attributed["based_on"], json!(cite.based_on));
    assert_eq!(attributed["overrode_manager"], false);
    assert_eq!(
        job_input(&h.job(&imp.id))["answers"][0]["answer"],
        attributed
    );
    h.report_as(&c.who, vec![reply()]).expect("reply");
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    // The agent insists on the human: the manager may not answer that.
    let c2 = h.claim(&imp.id);
    let checkin = h.eng.worker_checkin(&c2.who, |_| &[]).unwrap();
    assert_eq!(job_input(&checkin.job)["answers"][0]["answer"], attributed);
    assert_eq!(
        checkin.board.job_tickets(&imp.id)[0].answer.as_ref(),
        Some(&attributed)
    );
    let r = h
        .report_as(
            &c2.who,
            vec![ch(
                Op::QuestionAsk,
                &QuestionAsk {
                    title: "Really equals?".into(),
                    context: "c".into(),
                    recommendation: "r".into(),
                    ticket_blocks: Some(TicketBlocks::Nothing),
                    insist: qid.clone(),
                    ..Default::default()
                },
            )],
        )
        .expect("insist");
    let insisted = r.records[0].id.clone();
    assert!(
        live_manage(&h).is_empty(),
        "an insisted question is not the manager's to answer"
    );
    ask(&mut h, "status?");
    let m = live_manage(&h)[0].clone();
    let c3 = h.claim(&m.id);
    want_code(
        h.report_as(
            &c3.who,
            vec![ch(
                Op::ManagerAnswer,
                &ManagerAnswer {
                    ticket: insisted,
                    answer: "equals".into(),
                    based_on: vec![h.crit_ids()[0].clone()],
                },
            )],
        ),
        Code::Forbidden,
    );
    // The user can override the manager's answer.
    h.answer(
        &qid,
        Answer {
            text: "use a colon after all".into(),
            ..Default::default()
        },
    );
    let b = h.board();
    let q = b.question_by_id(&qid).expect("q");
    assert!(q.data.manager.is_none());
    let replacement = accord_board::question_answer(q).unwrap();
    assert_eq!(replacement["answered_by"], "user");
    assert_eq!(replacement["overrode_manager"], true);
    assert_eq!(replacement["question_rev"], q.rec.rev);
    assert!(replacement.get("based_on").is_none());
    let checkin = h.eng.worker_checkin(&c2.who, |_| &[]).unwrap();
    let current = job_input(&checkin.job);
    assert_eq!(current["answers"][0]["answer"], replacement);
    assert!(!current["answers"].to_string().contains("equals"));
    let handoff = checkin.board.task_handoff(&checkin.job).unwrap();
    assert_eq!(handoff.snapshot, job_input(&imp)["task_handoff"]);
    assert_eq!(handoff.live["answers"], current["answers"]);
    assert_eq!(handoff.live["cursor"], checkin.board.cursor());
    assert!(
        handoff.live["updates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| {
                entry["source"] == json!(q.rec.to_ref()) && entry["actor"] == q.rec.updated_by
            })
    );
    assert_eq!(
        checkin.board.job_tickets(&imp.id)[0].answer.as_ref(),
        Some(&replacement)
    );
    assert_eq!(
        q.data.answer.as_ref().map(|a| a.text.as_str()),
        Some("use a colon after all")
    );
}

#[test]
fn answer_from_record_never_answers_escalations() {
    let mut h = Harness::new("manager_afr_no_escalation");
    with_manager(&mut h, "afr2", "manager:\n  can: [answer_from_record]\n");
    h.add_full_variant("x", |y| y.to_owned());
    h.create_with(vec![], Some("afr2"), None, None)
        .expect("create");
    h.on.insert(
        JobKind::Review,
        Box::new(|h: &mut Harness, j: &Job| {
            let commit = h.task_data(&j.subject_id).candidate_commit;
            vec![challenge_change(h, &j.subject_id, &commit, "no")]
        }),
    );
    h.run_all();
    let esc = h
        .open_questions()
        .into_iter()
        .find(|q| q.data.escalation == Some(Escalation::ReviewCycles))
        .expect("escalation");
    ask(&mut h, "status?");
    let m = live_manage(&h)[0].clone();
    let c = h.claim(&m.id);
    want_code(
        h.report_as(
            &c.who,
            vec![ch(
                Op::ManagerAnswer,
                &ManagerAnswer {
                    ticket: esc.rec.id.clone(),
                    answer: "continue".into(),
                    based_on: vec![h.crit_ids()[0].clone()],
                },
            )],
        ),
        Code::Forbidden,
    );
}

fn design_needs_human(y: &str) -> String {
    y.replacen(
        "    check:\n      agent: challenger",
        "    human: {approve: always}\n    check:\n      agent: challenger",
        1,
    )
    .replacen(
        "    check:\n      agent: architect",
        "    human: {approve: always}\n    check:\n      agent: architect",
        1,
    )
}

#[test]
fn answering_one_phase_approval_leaves_the_other_in_the_inbox() {
    let mut h = Harness::new("manager_separate_approvals");
    h.add_full_variant("ap", |y| {
        format!(
            "{}\nmanager:\n  can: [add_context]\n",
            design_needs_human(y)
        )
    });
    h.create_with(vec![], Some("ap"), None, None)
        .expect("create");
    h.run_all();
    let q = h
        .open_questions()
        .into_iter()
        .find(|q| q.data.escalation == Some(Escalation::PhaseApproval))
        .expect("approval");
    let other = "q_second_approval";
    let mut second = h.rec(&q.rec.id);
    second.id = other.into();
    second.key.clear();
    second.data["subject_id"] = json!("design:other@1");
    h.eng
        .exec(|tx| {
            tx.create_record(second, "test", "second")?;
            Ok(())
        })
        .expect("second approval");
    ask(&mut h, "summarize decisions");
    let c = h.claim(&live_manage(&h)[0].id);
    let note = ManagerNoteOp {
        kind: "context".into(),
        target: q.rec.id.clone(),
        merges: vec![other.into()],
        text: "Both require approval".into(),
        ..Default::default()
    };
    want_code(
        h.report_as(&c.who, vec![ch(Op::ManagerNote, &note)]),
        Code::Invalid,
    );
    // Older databases can already contain a context note joining these approvals.
    let mut legacy = h.rec(&q.rec.id);
    legacy.id = "note_legacy".into();
    legacy.kind = accord_core::Kind::ManagerNote;
    legacy.key.clear();
    legacy.state = "recorded".into();
    legacy.data = serde_json::to_value(note).expect("serialize");
    h.eng
        .exec(|tx| {
            tx.create_record(legacy, "test", "legacy")?;
            Ok(())
        })
        .expect("old context note");
    h.answer(
        &q.rec.id,
        Answer {
            option_key: "approve".into(),
            ..Default::default()
        },
    );
    let b = h.board();
    assert_eq!(
        b.question_by_id(&q.rec.id).unwrap().state,
        QuestionState::Answered
    );
    assert!(
        b.inbox()
            .iter()
            .any(|(q, _)| q.rec.id == other && q.data.answer.is_none())
    );
}

#[test]
fn approve_phases_approves_only_listed_phases_at_the_current_revision() {
    let mut h = Harness::new("manager_approve_phases");
    h.add_full_variant("ap", |y| {
        format!(
            "{}\nmanager:\n  can: [{{approve_phases: [design]}}]\n",
            design_needs_human(y)
        )
    });
    h.create_with(vec![], Some("ap"), None, None)
        .expect("create");
    h.run_all();
    let q = h
        .open_questions()
        .into_iter()
        .find(|q| q.data.escalation == Some(Escalation::PhaseApproval))
        .expect("approval question");
    assert!(q.data.subject_id.starts_with("design:"));
    // The inbox item triggered a manager run (the default fake only
    // replied); ask again to get a run that approves.
    let b = h.board();
    assert!(
        b.manager_requests()
            .iter()
            .any(|r| r.data.trigger == "inbox" && r.data.refs == vec![q.rec.id.clone()])
    );
    ask(&mut h, "approve the design");
    let m = live_manage(&h);
    assert_eq!(m.len(), 1);
    let c = h.claim(&m[0].id);
    let approve = |qid: &str| {
        ch(
            Op::ManagerApprove,
            &ManagerApprove {
                question: qid.into(),
                text: "the design matches the brief".into(),
            },
        )
    };
    // A stale revision is refused.
    let rec = h.rec(&q.rec.id);
    let mut stale = q.data.clone();
    stale.subject_id = format!("{}-old", q.data.subject_id);
    h.eng
        .exec(|tx| {
            let v = serde_json::to_value(&stale).expect("json");
            tx.update_record(&rec.id, None, "", Some(&v), "test", "forge-stale")
                .map(|_| ())
                .map_err(Into::into)
        })
        .expect("forge");
    want_code(h.report_as(&c.who, vec![approve(&q.rec.id)]), Code::Gate);
    h.eng
        .exec(|tx| {
            let v = serde_json::to_value(&q.data).expect("json");
            tx.update_record(&rec.id, None, "", Some(&v), "test", "restore")
                .map(|_| ())
                .map_err(Into::into)
        })
        .expect("restore");
    h.report_as(&c.who, vec![approve(&q.rec.id), reply()])
        .expect("approve design");
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    let b = h.board();
    let aq = b.question_by_id(&q.rec.id).expect("q");
    assert_eq!(
        aq.data.manager.as_ref().map(|m| m.ability.as_str()),
        Some("approve_phases")
    );
    // The breakdown also needs the human, but is not listed.
    h.run_all();
    let bq = h
        .open_questions()
        .into_iter()
        .find(|q| q.data.escalation == Some(Escalation::PhaseApproval))
        .expect("breakdown approval");
    assert!(bq.data.subject_id.starts_with("breakdown:"));
    ask(&mut h, "approve it");
    let m = live_manage(&h)[0].clone();
    let c = h.claim(&m.id);
    want_code(
        h.report_as(&c.who, vec![approve(&bq.rec.id)]),
        Code::Forbidden,
    );
}

#[test]
fn guide_note_and_digest_are_recorded_with_their_ability() {
    let mut h = Harness::new("manager_guide_note_digest");
    with_manager(
        &mut h,
        "gnd",
        "manager:\n  can: [guide, add_context, digest]\n",
    );
    h.create_with(vec![], Some("gnd"), None, None)
        .expect("create");
    // Digest: a finished phase triggers the manager.
    let research = h.queued()[0].clone();
    h.run_job(&research).expect("research");
    let b = h.board();
    assert!(
        b.manager_requests()
            .iter()
            .any(|r| r.data.trigger == "phase_done" && r.data.refs == vec!["research".to_owned()])
    );
    let m = live_manage(&h)[0].clone();
    let c = h.claim(&m.id);
    h.report_as(
        &c.who,
        vec![
            ch(
                Op::ManagerNote,
                &ManagerNoteOp {
                    kind: "digest".into(),
                    target: "research".into(),
                    text: "Research done: CSV is expected.".into(),
                    ..Default::default()
                },
            ),
            ch(
                Op::ManagerGuide,
                &ManagerGuide {
                    phase: "implement".into(),
                    text: "Keep the writer small.".into(),
                    ..Default::default()
                },
            ),
        ],
    )
    .expect("digest and guidance");
    want_code(
        h.report_as(
            &c.who,
            vec![ch(
                Op::ManagerNote,
                &ManagerNoteOp {
                    kind: "context".into(),
                    target: "q_nothing".into(),
                    text: "x".into(),
                    ..Default::default()
                },
            )],
        ),
        Code::Invalid,
    );
    h.report_as(
        &c.who,
        vec![ch(
            Op::ManagerGuide,
            &ManagerGuide {
                phase: "design".into(),
                text: "The baseline contradicts the brief.".into(),
                finding: true,
                ..Default::default()
            },
        )],
    )
    .expect("guidance with a finding");
    let b = h.board();
    assert_eq!(b.guidance_for("implement", "").len(), 1);
    let abilities: Vec<(String, String)> = b
        .manager_notes()
        .iter()
        .map(|n| (n.data.kind.clone(), n.data.ability.clone()))
        .collect();
    assert!(abilities.contains(&("digest".into(), "digest".into())));
    assert!(abilities.contains(&("guidance".into(), "guide".into())));
    assert!(abilities.contains(&("finding".into(), "guide".into())));
    assert!(
        b.findings()
            .iter()
            .any(|f| f.state == FindingState::Open || f.data.title.starts_with("Manager:"))
    );
}

#[test]
fn the_manager_rules_a_dispute_it_is_named_for() {
    let mut h = Harness::new("manager_rules_dispute");
    h.add_full_variant("mrd", |y| {
        format!(
            "{}\nmanager:\n  can: [rule_disputes]\n",
            y.replacen(
                "on_no_accord: [{consult: design}, ask_human]\n  - id: integrate",
                "on_no_accord: [{consult: manager}, ask_human]\n  - id: integrate",
                1
            )
        )
    });
    h.on.insert(
        JobKind::Plan,
        Box::new(|h: &mut Harness, _j: &Job| {
            let mut tasks = h.default_plan();
            tasks.truncate(1);
            vec![ch(
                Op::PlanPropose,
                &accord_core::ops::PlanPropose { data: None, tasks },
            )]
        }),
    );
    h.on.insert(
        JobKind::Review,
        Box::new(|h: &mut Harness, j: &Job| {
            let commit = h.task_data(&j.subject_id).candidate_commit;
            vec![challenge_change(h, &j.subject_id, &commit, "no")]
        }),
    );
    h.on.insert(
        JobKind::Manage,
        Box::new(|h: &mut Harness, _j: &Job| {
            let b = h.board();
            let mut v: Vec<Change> = b
                .consultations()
                .iter()
                .filter(|c| c.state == ConsultationState::Open && c.data.target == "manager")
                .map(|c| {
                    ch(
                        Op::ConsultAnswer,
                        &ConsultAnswer {
                            answer: "Split the writer first.".into(),
                            ruling: Some(Ruling::SideWithChecker),
                            consultation: c.rec.id.clone(),
                            data: None,
                        },
                    )
                })
                .collect();
            v.push(reply());
            v
        }),
    );
    h.create_with(vec![], Some("mrd"), None, None)
        .expect("create");
    h.run_all();
    let b = h.board();
    let r = b.rulings_for_phase("implement");
    assert_eq!(r.len(), 1);
    assert_eq!(r[0]["consulted"], "manager");
    assert_eq!(r[0]["ruling"], "side_with_checker");
    assert_eq!(h.ran.iter().filter(|k| **k == JobKind::Review).count(), 3);
    assert!(
        h.open_questions()
            .iter()
            .any(|q| q.data.escalation == Some(Escalation::ReviewCycles))
    );
    // (A plan naming {consult: manager} without rule_disputes is invalid:
    // accord-plan's validation.)
}

// ---------------------------------------------------------------- hard limits

#[test]
fn hard_limits_hold_whatever_the_plan_grants() {
    let mut h = Harness::new("manager_hard_limits");
    with_manager(
        &mut h,
        "all",
        "manager:\n  can: [add_context, answer_from_record, digest, guide, rule_disputes, approve_interfaces, {approve_phases: [design, breakdown]}]\n",
    );
    h.create_with(vec![], Some("all"), None, None)
        .expect("create");
    ask(&mut h, "status?");
    let m = live_manage(&h)[0].clone();
    let c = h.claim(&m.id);
    let allowed = [
        Op::ManagerReply,
        Op::ManagerAnswer,
        Op::ManagerGuide,
        Op::ManagerNote,
        Op::ManagerApprove,
        Op::ConsultAnswer,
    ];
    let ops = accord_engine::permission::allowed_ops_for(Persona::Manager, Some(JobKind::Manage));
    for op in &ops {
        assert!(allowed.contains(op), "manager offered {op}");
    }
    // Every other op is refused, whatever its payload: evidence, approvals
    // as a checker, exceptions, criteria, acceptance (question answers),
    // plans and plan selection, repository writes (submissions,
    // candidates), findings of its own outside `guide`.
    for op in accord_core::Op::ALL {
        if allowed.contains(op) {
            continue;
        }
        want_code(h.report_as(&c.who, vec![ch_nil(*op)]), Code::Forbidden);
    }
    // Approving a question that is not a phase approval or an interface
    // request (acceptance, plan selection, escalations) is refused.
    let qid = h
        .open_questions()
        .first()
        .map(|q| q.rec.id.clone())
        .unwrap_or_default();
    if !qid.is_empty() {
        want_code(
            h.report_as(
                &c.who,
                vec![ch(
                    Op::ManagerApprove,
                    &ManagerApprove {
                        question: qid,
                        text: "t".into(),
                    },
                )],
            ),
            Code::Forbidden,
        );
    }
}

#[test]
fn approve_interfaces_adds_for_this_objective_only() {
    let mut h = Harness::new("manager_approve_interfaces");
    with_manager(&mut h, "ai", "manager:\n  can: [approve_interfaces]\n");
    h.create_with(vec![], Some("ai"), None, None)
        .expect("create");
    let j = h.run_until(JobKind::Plan);
    let c = h.claim(&j.id);
    h.report_as(
        &c.who,
        vec![ch(
            Op::InterfaceRequest,
            &accord_core::ops::InterfaceRequest {
                kind: "talk_to".into(),
                target: "design".into(),
                when: "anytime".into(),
                max: 1,
                why: "the split is open".into(),
                without_it: "guess".into(),
                ticket_blocks: Some(TicketBlocks::Nothing),
                ..Default::default()
            },
        )],
    )
    .expect("request");
    let qid = h
        .open_questions()
        .iter()
        .find(|q| q.data.escalation == Some(Escalation::InterfaceRequest))
        .map(|q| q.rec.id.clone())
        .expect("interface question");
    let m = live_manage(&h);
    assert_eq!(m.len(), 1, "the inbox item triggers the manager");
    let mc = h.claim(&m[0].id);
    h.report_as(
        &mc.who,
        vec![ch(
            Op::ManagerApprove,
            &ManagerApprove {
                question: qid.clone(),
                text: "the architect can answer that".into(),
            },
        )],
    )
    .expect("approve");
    let b = h.board();
    let q = b.question_by_id(&qid).expect("q");
    let a = q.data.answer.clone().expect("answer");
    assert_eq!(a.option_key, accord_board::OPT_ADD, "never add_and_save");
    assert_eq!(
        q.data.manager.as_ref().map(|m| m.ability.as_str()),
        Some("approve_interfaces")
    );
    // The planner may now consult the architect.
    h.report_as(
        &c.who,
        vec![ch(
            Op::ConsultRequest,
            &accord_core::ops::ConsultRequest {
                phase: "design".into(),
                question: "how many tasks?".into(),
                ticket_blocks: Some(TicketBlocks::Nothing),
                ..Default::default()
            },
        )],
    )
    .expect("consult");
}

#[test]
fn stored_ordinary_merge_only_answers_the_same_question() {
    let mut h = Harness::new("manager_ordinary_identity");
    with_manager(&mut h, "context", "manager:\n  can: [add_context]");
    h.create_with(vec![], Some("context"), None, None)
        .expect("create");
    let (_, original) = implementer_asks(&mut h);
    let mut duplicate = h.rec(&original);
    duplicate.id = "q_duplicate".into();
    duplicate.key.clear();
    let mut unrelated = duplicate.clone();
    unrelated.id = "q_unrelated".into();
    unrelated.data["title"] = json!("Which authentication provider?");
    let mut legacy = h.rec(&original);
    legacy.id = "note_ordinary".into();
    legacy.kind = accord_core::Kind::ManagerNote;
    legacy.key.clear();
    legacy.state = "recorded".into();
    legacy.data = json!({
        "kind": "context",
        "target": original,
        "merges": ["q_duplicate", "q_unrelated"]
    });
    h.eng
        .exec(|tx| {
            tx.create_record(duplicate, "test", "duplicate")?;
            tx.create_record(unrelated, "test", "unrelated")?;
            tx.create_record(legacy, "test", "legacy")?;
            Ok(())
        })
        .expect("test records");
    h.answer(
        &original,
        Answer {
            text: "equals".into(),
            ..Default::default()
        },
    );
    let b = h.board();
    assert_eq!(
        b.question_by_id("q_duplicate").unwrap().state,
        QuestionState::Answered
    );
    assert_eq!(
        b.question_by_id("q_unrelated").unwrap().state,
        QuestionState::Open
    );
}

#[test]
fn independent_context_probe() {
    let mut h = Harness::new("manager_context_probe");
    with_manager(&mut h, "context", "manager:\n  can: [add_context]");
    h.create_with(vec![], Some("context"), None, None).unwrap();
    let (_, original) = implementer_asks(&mut h);
    let mut duplicate = h.rec(&original);
    duplicate.id = "q_context_child".into();
    duplicate.key.clear();
    let mut leaf = duplicate.clone();
    leaf.id = "q_context_leaf".into();
    h.eng
        .exec(|tx| {
            tx.create_record(duplicate, "test", "duplicate")?;
            tx.create_record(leaf, "test", "leaf")?;
            Ok(())
        })
        .unwrap();
    ask(&mut h, "summarize decisions");
    let c = h.claim(&live_manage(&h)[0].id);
    let note = |target: &str, merges: &[&str], text: &str| {
        ch(
            Op::ManagerNote,
            &ManagerNoteOp {
                kind: "context".into(),
                target: target.into(),
                merges: merges.iter().map(|s| (*s).into()).collect(),
                text: text.into(),
                ..Default::default()
            },
        )
    };
    h.report_as(
        &c.who,
        vec![
            note(&original, &["q_context_child"], "root"),
            note("q_context_child", &["q_context_leaf"], "child"),
        ],
    )
    .unwrap();
    want_code(
        h.report_as(&c.who, vec![note("q_context_leaf", &[&original], "cycle")]),
        Code::Invalid,
    );
    h.answer(
        &original,
        Answer {
            text: "equals".into(),
            ..Default::default()
        },
    );
    for id in [&original, "q_context_child", "q_context_leaf"] {
        assert_eq!(
            h.board().question_by_id(id).unwrap().state,
            QuestionState::Answered
        );
    }
}

#[test]
fn independent_context_probe_tied_clock() {
    let mut h = Harness::new("manager_context_tied_clock");
    with_manager(&mut h, "context", "manager:\n  can: [add_context]");
    h.create_with(vec![], Some("context"), None, None).unwrap();
    let (_, original) = implementer_asks(&mut h);
    let mut duplicate = h.rec(&original);
    duplicate.id = "q_context_child".into();
    duplicate.key.clear();
    h.eng
        .exec(|tx| {
            tx.create_record(duplicate, "test", "duplicate")?;
            Ok(())
        })
        .unwrap();
    ask(&mut h, "summarize decisions");
    let c = h.claim(&live_manage(&h)[0].id);
    let now = h.now();
    let clock = std::sync::Arc::new(accord_core::traits::TestClock::new(now));
    let store = accord_store::Store::open(h.dir.path(), clock.clone()).unwrap();
    let engine = accord_engine::Engine::new(accord_engine::EngineOptions {
        store,
        config: h.cfg.clone(),
        version: "test".into(),
        instance: "inst-1".into(),
        clock,
        user_token: USER_TOKEN.into(),
        inspector: Some(h.inspector.clone()),
        data_dir: h.dir.path().to_path_buf(),
    })
    .unwrap();
    engine.set_plan_source(h.plans.clone().unwrap());
    let note = |merges: &[&str], text: &str| {
        ch(
            Op::ManagerNote,
            &ManagerNoteOp {
                kind: "context".into(),
                target: original.clone(),
                merges: merges.iter().map(|s| (*s).into()).collect(),
                text: text.into(),
                ..Default::default()
            },
        )
    };
    let request_id = (0..100)
        .map(|i| format!("t19-replacement-{i}"))
        .find(|req| {
            accord_core::ids::derived_id("mnote", req, 1)
                > accord_core::ids::derived_id("mnote", req, 2)
        })
        .unwrap();
    engine
        .report(
            &c.who,
            ReportRequest {
                request_id,
                objective_id: h.obj.clone(),
                changes: vec![note(&["q_context_child"], "merge"), note(&[], "release")],
                ..Default::default()
            },
        )
        .unwrap();
    let board = engine.board(&h.obj).unwrap();
    assert!(
        board
            .inbox()
            .iter()
            .any(|(q, _)| q.rec.id == "q_context_child")
    );
}
