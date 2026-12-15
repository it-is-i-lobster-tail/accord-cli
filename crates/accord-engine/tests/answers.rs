//! Answering questions.
//!
//! The rule (docs/PLANS.md, "Agents are not blocked"): an agent's question
//! is a ticket. With `blocks: result` (the default) the agent may not
//! submit its result while the question is open: it parks, the job waits
//! (no attempt used) and, once the question is answered, the same job
//! resumes with the answer in its tickets. With `blocks: nothing` (or a
//! part) the result goes through and flows on; a later answer does not
//! re-run the stage (a contradiction is raised as a finding or manager
//! guidance, not detected automatically).

mod common;

use accord_core::ops::QuestionAsk;
use accord_core::record::{
    Answer, BaselineState, Escalation, ObjectiveState, PlanState, QuestionOption, TaskState,
    TicketBlocks,
};
use accord_core::{Change, Job, JobKind, JobState, Op};
use accord_engine::workflow::OPT_CONTINUE;
use common::*;

fn wide_question(title: &str, blocks: Option<TicketBlocks>) -> Change {
    let o = |k: &str, l: &str, c: &str| QuestionOption {
        key: k.into(),
        label: l.into(),
        consequences: c.into(),
    };
    ch(
        Op::QuestionAsk,
        &QuestionAsk {
            title: title.into(),
            context: "ambiguous".into(),
            options: vec![
                o("eq", "key=value", "shell style"),
                o("colon", "key: value", "header style"),
            ],
            recommendation: "eq".into(),
            blocks: vec![],
            ticket_blocks: blocks,
            ..Default::default()
        },
    )
}

/// Wraps the default behaviour of `kind`, adding a question the first time
/// (and, when `with_artifact` is false, nothing else).
fn ask_once(
    h: &mut Harness,
    kind: JobKind,
    title: &'static str,
    with_artifact: bool,
    blocks: Option<TicketBlocks>,
) {
    let mut asked = false;
    h.on.insert(
        kind,
        Box::new(move |h: &mut Harness, j: &Job| {
            let mut out = default_behavior(h, j);
            if asked {
                return out;
            }
            asked = true;
            if !with_artifact {
                out.clear();
            }
            out.push(wide_question(title, blocks));
            out
        }),
    );
}

fn waiting_with_one_question(h: &Harness) -> String {
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
    assert!(
        h.queued().is_empty(),
        "jobs queued while the only work waits for an answer: {:?}",
        h.queued_kinds()
    );
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    qs[0].rec.id.clone()
}

fn opt(key: &str) -> Answer {
    Answer {
        option_key: key.into(),
        ..Default::default()
    }
}

/// The job parked on its question; answering it resumes the same job (same
/// round) with the answer in its ticket.
fn parked_then_resumed(h: &mut Harness, j: &Job, key: &str) -> String {
    assert_eq!(h.job(&j.id).state, JobState::Waiting);
    assert_eq!(h.job(&j.id).attempts_used(), 0, "parking uses no attempt");
    let qid = waiting_with_one_question(h);
    h.answer(&qid, opt(key));
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].id, j.id, "the same job resumes");
    assert_eq!(q[0].round, j.round);
    let t = h.board().job_tickets(&j.id);
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].status, "answered");
    assert_eq!(t[0].answer.as_ref().expect("answer")["option_key"], key);
    qid
}

#[test]
fn architect_result_question_parks_design_until_answered() {
    let mut h = Harness::new("architect_result_question_parks_design_until_answered");
    ask_once(&mut h, JobKind::Design, "Which separator?", true, None);
    h.create(vec![]);
    let d = h.run_until(JobKind::Design);
    h.run_job(&d).expect("design");
    assert!(
        h.board().latest_baseline().is_none(),
        "the result is refused while the question blocks it"
    );
    parked_then_resumed(&mut h, &d, "eq");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&h.ran, JobKind::Design), 2);
    assert_eq!(count_kind(&h.ran, JobKind::Challenge), 1);
    let bl = h.board().approved_baseline().expect("approved").clone();
    assert_eq!(bl.data.round, 1);
    assert_eq!(bl.state, BaselineState::Approved);
}

#[test]
fn architect_question_without_baseline_reruns_design() {
    let mut h = Harness::new("architect_question_without_baseline_reruns_design");
    ask_once(&mut h, JobKind::Design, "Which separator?", false, None);
    h.create(vec![]);
    let d1 = h.run_until(JobKind::Design);
    h.run_job(&d1).expect("design");
    assert!(h.board().latest_baseline().is_none());
    let qid = waiting_with_one_question(&h);
    h.answer(&qid, opt("colon"));
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].id, d1.id, "the same design job should re-run");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn planner_result_question_parks_plan_until_answered() {
    let mut h = Harness::new("planner_result_question_parks_plan_until_answered");
    ask_once(&mut h, JobKind::Plan, "Split export by format?", true, None);
    h.create(vec![]);
    let p = h.run_until(JobKind::Plan);
    h.run_job(&p).expect("plan");
    assert!(h.board().latest_plan().is_none());
    parked_then_resumed(&mut h, &p, "eq");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&h.ran, JobKind::Plan), 2);
    assert_eq!(count_kind(&h.ran, JobKind::PlanCheck), 1);
    assert_eq!(h.board().plans().len(), 1);
    assert_eq!(h.board().plans()[0].state, PlanState::Approved);
}

#[test]
fn planner_question_blocking_nothing_lets_the_plan_flow_on() {
    let mut h = Harness::new("planner_question_blocking_nothing_lets_the_plan_flow_on");
    ask_once(
        &mut h,
        JobKind::Plan,
        "Split export by format?",
        true,
        Some(TicketBlocks::Nothing),
    );
    h.create(vec![]);
    let p = h.run_until(JobKind::Plan);
    h.run_job(&p).expect("plan");
    let lp = h.board().latest_plan().expect("plan").clone();
    assert_eq!(lp.state, PlanState::Proposed);
    assert_eq!(h.job(&p.id).state, JobState::Succeeded);
    assert_eq!(h.obj_state().0, ObjectiveState::Active);
    assert_eq!(h.queued_kinds(), vec!["plan_check"]);
    let qid = h.open_questions()[0].rec.id.clone();
    h.answer(&qid, opt("eq"));
    assert_eq!(
        h.board().plan_by_id(&lp.rec.id).expect("plan").state,
        PlanState::Proposed,
        "a later answer does not re-run the stage"
    );
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&h.ran, JobKind::Plan), 1);
}

#[test]
fn architect_check_question_parks_plan_check() {
    let mut h = Harness::new("architect_check_question_parks_plan_check");
    ask_once(&mut h, JobKind::PlanCheck, "Ship CSV only?", true, None);
    h.create(vec![]);
    let j = h.run_until(JobKind::PlanCheck);
    h.run_job(&j).expect("plan check");
    assert!(h.board().approved_plan().is_none());
    parked_then_resumed(&mut h, &j, "eq");
    h.run_all();
    let b = h.board();
    assert_eq!(b.baselines().len(), 1);
    assert_eq!(b.plans().len(), 1);
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&h.ran, JobKind::Design), 1);
    assert_eq!(count_kind(&h.ran, JobKind::Plan), 1);
}

#[test]
fn challenger_question_parks_the_challenge() {
    let mut h = Harness::new("challenger_question_parks_the_challenge");
    ask_once(
        &mut h,
        JobKind::Challenge,
        "Support Excel quirks?",
        true,
        None,
    );
    h.create(vec![]);
    let j = h.run_until(JobKind::Challenge);
    h.run_job(&j).expect("challenge");
    assert!(h.board().approved_baseline().is_none());
    parked_then_resumed(&mut h, &j, "colon");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&h.ran, JobKind::Design), 1);
    assert_eq!(count_kind(&h.ran, JobKind::Challenge), 2);
}

#[test]
fn implementer_result_question_parks_the_task() {
    let mut h = Harness::new("implementer_result_question_parks_the_task");
    ask_once(&mut h, JobKind::Implement, "Quote all fields?", true, None);
    h.create(vec![]);
    let imp = h.run_until(JobKind::Implement);
    h.run_job(&imp).expect("implement");
    assert_eq!(
        h.rec(&imp.subject_id).state,
        TaskState::Implementing.as_str()
    );
    parked_then_resumed(&mut h, &imp, "eq");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&h.ran, JobKind::Implement), 2);
    assert_eq!(count_kind(&h.ran, JobKind::Review), 1);
}

#[test]
fn implementer_question_blocking_a_part_does_not_revisit_the_task() {
    let mut h = Harness::new("implementer_question_blocking_a_part_does_not_revisit_the_task");
    let mut asked = false;
    h.on.insert(
        JobKind::Implement,
        Box::new(move |h: &mut Harness, j: &Job| {
            let mut out = default_behavior(h, j);
            if !asked {
                asked = true;
                out.insert(
                    0,
                    ch(
                        Op::QuestionAsk,
                        &QuestionAsk {
                            title: "Quote all fields?".into(),
                            context: "c".into(),
                            recommendation: "no".into(),
                            ticket_blocks: Some(TicketBlocks::Part),
                            part: "quoting".into(),
                            ..Default::default()
                        },
                    ),
                );
            }
            out
        }),
    );
    h.create(vec![]);
    let imp = h.run_until(JobKind::Implement);
    h.run_job(&imp).expect("implement");
    assert_eq!(h.rec(&imp.subject_id).state, TaskState::InReview.as_str());
    let qid = h.open_questions()[0].rec.id.clone();
    assert_eq!(h.board().job_tickets(&imp.id)[0].part, "quoting");
    h.answer(
        &qid,
        Answer {
            text: "minimal quoting".into(),
            ..Default::default()
        },
    );
    assert_ne!(
        h.rec(&imp.subject_id).state,
        TaskState::Implementing.as_str()
    );
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&h.ran, JobKind::Implement), 1);
    assert_eq!(count_kind(&h.ran, JobKind::Review), 1);
}

#[test]
fn escalation_answer_does_not_revisit() {
    let mut h = Harness::new("escalation_answer_does_not_revisit");
    h.on.insert(
        JobKind::Challenge,
        Box::new(|h: &mut Harness, j: &Job| {
            vec![challenge_change(h, &j.subject_id, "", "not convinced")]
        }),
    );
    h.create(vec![]);
    h.run_all();
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::DesignRounds));
    let before = h.board().baselines().len();
    let qid = qs[0].rec.id.clone();
    h.answer(&qid, opt(OPT_CONTINUE));
    assert_eq!(h.board().baselines().len(), before);
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Design);
    assert!(!job_input(&q[0]).to_string().contains(&qid));
}

#[test]
fn worker_checkin_consistent_during_answer() {
    let mut h = Harness::new("worker_checkin_consistent_during_answer");
    h.create(vec![]);
    let claimed = h.claim(&h.queued()[0].id);
    h.report_as(&claimed.who, vec![wide_question("format?", None)])
        .expect("ask");
    let question = h.open_questions()[0].rec.id.clone();
    let cursor = h.max_seq();
    let eng = h.eng.clone();
    let before = eng
        .worker_checkin(&claimed.who, |_| {
            h.must_user(vec![ch_id(Op::QuestionAnswer, &question, &opt("eq"))]);
            &[accord_core::record::Kind::Question]
        })
        .unwrap();
    let after = eng
        .worker_checkin(&claimed.who, |_| &[accord_core::record::Kind::Question])
        .unwrap();
    assert_eq!(before.board.cursor(), cursor);
    assert_eq!(after.board.cursor(), h.max_seq());
    assert!(after.board.cursor() > cursor);
    for (checkin, status) in [(before, "open"), (after, "answered")] {
        assert_eq!(
            checkin
                .records
                .iter()
                .find(|r| r.id == question)
                .unwrap()
                .state,
            status
        );
        assert_eq!(checkin.board.job_tickets(&checkin.job.id)[0].status, status);
    }
}

#[test]
fn board_activity_and_inbox_have_bounded_query_counts() {
    use accord_core::Identity;
    use accord_store::reader_statement_count;
    let mut h = Harness::new("inbox_history");
    let obj = h.create(vec![]);
    let job = h.queued().remove(0);
    assert!(
        h.eng
            .inbox_board(&Identity::User, &obj, false)
            .unwrap()
            .is_none()
    );
    let claimed = h.claim(&job.id);
    h.report_as(&claimed.who, vec![wide_question("format?", None)])
        .unwrap();
    let measure = |jobs| {
        let before = reader_statement_count();
        let board = h.eng.board(&obj).unwrap();
        let first = reader_statement_count();
        let activity = h.eng.activity(&Identity::User, &obj).unwrap();
        let second = reader_statement_count();
        let inbox = h
            .eng
            .inbox_board(&Identity::User, &obj, false)
            .unwrap()
            .unwrap();
        let counts = [
            first - before,
            second - first,
            reader_statement_count() - second,
        ];
        assert!(counts.iter().all(|n| *n > 0));
        eprintln!("{jobs} jobs, reader statements for board, activity, inbox {counts:?}");
        assert_eq!(board.jobs().len(), jobs);
        assert_eq!(board.attempts(), activity.attempts);
        let expected = h
            .eng
            .query(|tx| {
                let mut ordered = Vec::new();
                for j in &activity.jobs {
                    ordered.extend(tx.list_attempts_by_job(&j.id)?);
                }
                Ok(ordered)
            })
            .unwrap();
        assert_eq!(activity.attempts, expected);
        assert!(inbox.attempts().is_empty());
        assert_eq!(inbox.questions(), board.questions());
        assert_eq!(inbox.jobs().len(), 1);
        assert_eq!(inbox.jobs()[0].id, job.id);
        counts
    };
    let one = measure(1);
    h.eng
        .exec(|tx| {
            for i in 1..120 {
                let mut copy = job.clone();
                copy.id = format!("job_extra_{i}");
                copy.dedupe_key = copy.id.clone();
                assert!(tx.insert_job(&copy)?);
                // Empty jobs, running attempts and retries inserted out of order.
                for n in (1..=i % 3).rev() {
                    let mut attempt = claimed.attempt.clone();
                    attempt.n = n;
                    attempt.job_id = copy.id.clone();
                    attempt.id = accord_core::ids::attempt_id(&copy.id, n);
                    attempt.request_id = accord_core::ids::attempt_request_id(&attempt.id);
                    attempt.token_hash.clear();
                    if n == 1 && i % 3 == 2 {
                        attempt.state = accord_core::AttemptState::Abandoned;
                    }
                    tx.create_attempt(&attempt)?;
                }
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(measure(120), one);
}

#[test]
fn worker_checkin_query_count_is_constant() {
    let mut h = Harness::new("worker_checkin_query_count_is_constant");
    h.create(vec![]);
    let job = h.queued().remove(0);
    let claimed = h.claim(&job.id);
    let measure = |jobs| {
        let start = accord_store::reader_statement_count();
        let checkin = h.eng.worker_checkin(&claimed.who, |_| &[]).unwrap();
        let count = accord_store::reader_statement_count() - start;
        assert_eq!(checkin.board.jobs().len(), jobs);
        assert!(count > 0);
        eprintln!("{jobs} jobs: {count} reader statements");
        count
    };
    let one = measure(1);
    h.eng
        .exec(|tx| {
            for i in 1..100 {
                let mut copy = job.clone();
                copy.id = format!("job_extra_{i}");
                copy.dedupe_key = copy.id.clone();
                assert!(tx.insert_job(&copy)?);
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(measure(100), one);
}
