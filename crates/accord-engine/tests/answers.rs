//! Answering questions.
//!
//! The rule: answering a question asked by persona P re-runs P's stage job
//! with the answer while that stage's artifact is not approved; once it is
//! approved, the answer only flows into downstream jobs.

mod common;

use accord_core::ops::QuestionAsk;
use accord_core::record::{
    Answer, BaselineState, Escalation, ObjectiveState, PlanState, QuestionOption, TaskState,
};
use accord_core::{Change, Job, JobKind, Op};
use accord_engine::workflow::OPT_CONTINUE;
use common::*;

fn wide_question(title: &str) -> Change {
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
        },
    )
}

/// Wraps the default behaviour of `kind`, adding an objective-wide question
/// the first time (and, when `with_artifact` is false, nothing else).
fn ask_once(h: &mut Harness, kind: JobKind, title: &'static str, with_artifact: bool) {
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
            out.push(wide_question(title));
            out
        }),
    );
}

fn answers_in_input(j: &Job, qid: &str) -> bool {
    job_input(j)["answers"]
        .as_array()
        .is_some_and(|a| a.iter().any(|x| x["question_id"] == qid))
}

fn waiting_with_one_question(h: &Harness) -> String {
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
    assert!(
        h.queued().is_empty(),
        "jobs queued while an objective-wide question is open: {:?}",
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

#[test]
fn architect_question_with_baseline_revisits_design() {
    let mut h = Harness::new("architect_question_with_baseline_revisits_design");
    ask_once(&mut h, JobKind::Design, "Which separator?", true);
    h.create(vec![]);
    let d = h.run_until(JobKind::Design);
    h.run_job(&d).expect("design");
    let lb = h.board().latest_baseline().expect("baseline").clone();
    assert_eq!(lb.state, BaselineState::Proposed);
    assert_eq!(lb.data.round, 1);
    let qid = waiting_with_one_question(&h);
    h.answer(
        &qid,
        Answer {
            option_key: "eq".into(),
            text: "use equals".into(),
            ..Default::default()
        },
    );
    assert_eq!(
        h.board().baseline_by_id(&lb.rec.id).expect("bl").state,
        BaselineState::Superseded
    );
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Design);
    assert_eq!(q[0].round, 2);
    assert!(answers_in_input(&q[0], &qid));
    assert!(!job_input(&q[0])["previous_baseline"].is_null());
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&h.ran, JobKind::Design), 2);
    assert_eq!(count_kind(&h.ran, JobKind::Challenge), 1);
    assert_eq!(
        h.board().approved_baseline().expect("approved").data.round,
        2
    );
}

#[test]
fn architect_question_without_baseline_reruns_design() {
    let mut h = Harness::new("architect_question_without_baseline_reruns_design");
    ask_once(&mut h, JobKind::Design, "Which separator?", false);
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
fn planner_question_with_plan_revisits_plan() {
    let mut h = Harness::new("planner_question_with_plan_revisits_plan");
    ask_once(&mut h, JobKind::Plan, "Split export by format?", true);
    h.create(vec![]);
    let p = h.run_until(JobKind::Plan);
    h.run_job(&p).expect("plan");
    let lp = h.board().latest_plan().expect("plan").clone();
    assert_eq!(lp.state, PlanState::Proposed);
    let qid = waiting_with_one_question(&h);
    h.answer(&qid, opt("eq"));
    assert_eq!(
        h.board().plan_by_id(&lp.rec.id).expect("plan").state,
        PlanState::Superseded
    );
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Plan);
    assert_eq!(q[0].round, 2);
    assert!(answers_in_input(&q[0], &qid));
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&h.ran, JobKind::Plan), 2);
    assert_eq!(count_kind(&h.ran, JobKind::PlanCheck), 1);
}

#[test]
fn architect_question_after_approval_flows_downstream() {
    let mut h = Harness::new("architect_question_after_approval_flows_downstream");
    ask_once(&mut h, JobKind::PlanCheck, "Ship CSV only?", true);
    h.create(vec![]);
    let j = h.run_until(JobKind::PlanCheck);
    h.run_job(&j).expect("plan check");
    assert!(h.board().approved_plan().is_some());
    let qid = waiting_with_one_question(&h);
    h.answer(&qid, opt("eq"));
    let b = h.board();
    assert_eq!(b.baselines().len(), 1);
    assert_eq!(b.plans().len(), 1);
    assert!(b.approved_baseline().is_some());
    for k in h.queued_kinds() {
        assert_eq!(k, "implement");
    }
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&h.ran, JobKind::Design), 1);
    assert_eq!(count_kind(&h.ran, JobKind::Plan), 1);
}

#[test]
fn challenger_question_with_approval_flows_downstream() {
    let mut h = Harness::new("challenger_question_with_approval_flows_downstream");
    ask_once(&mut h, JobKind::Challenge, "Support Excel quirks?", true);
    h.create(vec![]);
    let j = h.run_until(JobKind::Challenge);
    h.run_job(&j).expect("challenge");
    let qid = waiting_with_one_question(&h);
    h.answer(
        &qid,
        Answer {
            option_key: "colon".into(),
            text: "no quirks".into(),
            ..Default::default()
        },
    );
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Plan);
    assert!(answers_in_input(&q[0], &qid));
    h.run_all();
    assert_eq!(count_kind(&h.ran, JobKind::Design), 1);
}

#[test]
fn implementer_question_after_submit_revisits_task() {
    let mut h = Harness::new("implementer_question_after_submit_revisits_task");
    ask_once(&mut h, JobKind::Implement, "Quote all fields?", true);
    h.create(vec![]);
    let imp = h.run_until(JobKind::Implement);
    h.run_job(&imp).expect("implement");
    assert_eq!(h.rec(&imp.subject_id).state, TaskState::InReview.as_str());
    let qid = waiting_with_one_question(&h);
    h.answer(&qid, opt("eq"));
    assert_eq!(
        h.rec(&imp.subject_id).state,
        TaskState::Implementing.as_str()
    );
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Implement);
    assert_eq!(q[0].subject_id, imp.subject_id);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&h.ran, JobKind::Implement), 2);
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
