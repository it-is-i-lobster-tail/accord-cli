//! Decisions must identify the work shown to the user.
mod common;

use accord_core::record::{Answer, Escalation, ObjectiveState, QuestionState, TaskState};
use accord_core::{Identity, JobKind, Op, ReportRequest};
use accord_engine::workflow::OPT_ACCEPT_LATEST;
use common::*;
use serde_json::json;

fn choice(key: &str) -> Answer {
    Answer {
        option_key: key.into(),
        ..Default::default()
    }
}

fn exhausted_correction(name: &str, leave_untested: bool) -> Harness {
    let mut h = Harness::new(name);
    h.add_plan(
        "fixonce",
        "version: 1
name: fixonce
acceptance: evidence
agents:
  author: {profile: claude}
  tester: {profile: codex}
kinds:
  notes: {produces: changes, instructions: Update release notes.}
phases:
  - {id: implement, kind: implement, agent: author}
  - {id: notes, kind: notes, agent: author}
  - {id: verify, kind: verify, agent: tester, max_correction_rounds: 1, on_no_accord: ask_human}
",
    );
    h.on.insert(
        JobKind::Verify,
        Box::new(move |h, j| {
            let ids = h.crit_ids();
            let mut changes = verify_changes(j, &ids[..1]);
            if leave_untested && h.ran.contains(&JobKind::Verify) {
                changes[2] = ch(
                    Op::FindingOpen,
                    &json!({
                        "title":"Unavailable test fixture", "route":"code",
                        "severity":"non_blocking", "criteria":[ids[2]]
                    }),
                );
            }
            changes
        }),
    );
    h.create_with(
        vec![crit("A", true), crit("B", true), crit("C", true)],
        Some("fixonce"),
        None,
        None,
    )
    .unwrap();
    h.run_all();
    assert_eq!(h.open_questions().len(), 1);
    assert_eq!(
        h.open_questions()[0].data.escalation,
        Some(Escalation::CorrectionRounds)
    );
    h
}

#[test]
fn correction_answer_covers_only_shown_failures_and_keeps_unrelated_work() {
    let mut h = exhausted_correction("correction_scope", true);
    let ids = h.crit_ids();
    let q = h.open_questions().remove(0);
    let scope = q.data.correction.unwrap();
    assert_eq!(scope.criteria.len(), 1);
    assert_eq!(scope.criteria[0].id, ids[0]);
    assert_eq!(scope.findings.len(), 2);
    for item in scope
        .candidate
        .iter()
        .chain(&scope.findings)
        .chain(&scope.criteria)
    {
        assert!(
            q.data
                .context
                .contains(&format!("{}@{}", item.id, item.rev))
        );
    }
    h.must_user(vec![ch(
        Op::FindingOpen,
        &json!({
            "title":"Independent notes issue", "route":"code", "severity":"blocking",
            "criteria":[ids[1]], "phase":"notes"
        }),
    )]);
    let later = h.board().findings().last().unwrap().clone();
    let request = ReportRequest {
        objective_id: h.obj.clone(),
        request_id: h.req_id(),
        changes: vec![ch_id(
            Op::QuestionAnswer,
            &q.rec.id,
            &choice(OPT_ACCEPT_LATEST),
        )],
        ..Default::default()
    };
    h.eng.report(&Identity::User, request.clone()).unwrap();
    assert!(h.eng.report(&Identity::User, request).unwrap().replayed);
    let b = h.board();
    assert_eq!(b.accepted_exceptions().len(), 1);
    assert!(b.exception_covering(&ids[0]).is_some());
    for id in [&ids[1], &ids[2], &later.rec.id] {
        assert!(b.exception_covering(id).is_none());
    }
    assert_ne!(
        b.task_by_id(&later.data.corrective_task_id).unwrap().state,
        TaskState::Cancelled
    );
    assert_ne!(b.objective_state(), ObjectiveState::Completed);
}

fn revise_fixture(h: &Harness, id: &str, data: Option<&serde_json::Value>) {
    h.store
        .write::<_, accord_store::StoreError, _>(|tx| {
            tx.update_record(id, None, "", data, "fixture", "fixture-change")?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn legacy_correction_without_a_scope_must_be_reviewed_again() {
    let mut h = exhausted_correction("legacy_correction", false);
    let q = h.open_questions().remove(0);
    let mut data = q.rec.data;
    data.as_object_mut().unwrap().remove("correction");
    revise_fixture(&h, &q.rec.id, Some(&data));
    h.answer(&q.rec.id, choice(OPT_ACCEPT_LATEST));
    assert!(h.board().accepted_exceptions().is_empty());
    let fresh = h.open_questions();
    assert_eq!(fresh.len(), 1);
    assert_ne!(fresh[0].rec.id, q.rec.id);
    assert_eq!(fresh[0].data.correction, q.data.correction);
}

#[test]
fn changed_candidate_refreshes_correction_question() {
    let mut h = exhausted_correction("correction_candidate", false);
    let q = h.open_questions().remove(0);
    let original = q
        .data
        .correction
        .as_ref()
        .unwrap()
        .candidate
        .as_ref()
        .unwrap();
    revise_fixture(&h, &original.id, None);
    h.answer(&q.rec.id, choice(OPT_ACCEPT_LATEST));
    assert!(h.board().accepted_exceptions().is_empty());
    assert_eq!(
        h.board().question_by_id(&q.rec.id).unwrap().state,
        QuestionState::Withdrawn
    );
    let fresh = h.open_questions();
    assert_eq!(fresh.len(), 1);
    assert_ne!(fresh[0].data.correction, q.data.correction);
    h.answer(&fresh[0].rec.id, choice(OPT_ACCEPT_LATEST));
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

fn accept_result(h: &mut Harness) {
    let questions = h.open_questions();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].data.escalation, Some(Escalation::Acceptance));
    h.answer(&questions[0].rec.id, choice(accord_board::OPT_ACCEPT));
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn legacy_subjects_reopen_once_without_repeating_approved_work() {
    let mut h = Harness::new("legacy_approvals");
    h.add_plan(
        "gated",
        "version: 1
name: gated
acceptance: user
agents:
  author: {profile: claude}
phases:
  - {id: implement, kind: implement, agent: author, human: {approve: true}}
",
    );
    h.create_with(vec![], Some("gated"), None, None).unwrap();
    h.run_all();
    let q = h.open_questions().remove(0);
    let task = h.board().live_tasks()[0].clone();
    let mut data = q.rec.data;
    data["subject_id"] = json!(format!(
        "implement:{}@{}",
        task.rec.id, task.data.candidate_commit
    ));
    revise_fixture(&h, &q.rec.id, Some(&data));
    let rename = |name: &str| ch(Op::ObjectiveUpdate, &json!({"title":name}));
    h.must_user(vec![rename("Reconcile task approval")]);
    let fresh = h.open_questions();
    assert_eq!(fresh.len(), 1);
    assert_ne!(fresh[0].rec.id, q.rec.id);
    assert_eq!(fresh[0].data.subject_id, q.data.subject_id);
    h.answer(&fresh[0].rec.id, choice(accord_board::OPT_APPROVE));
    let acceptance = h.open_questions().remove(0);
    accept_result(&mut h);
    let mut legacy = h.rec(&acceptance.rec.id).data;
    legacy["subject_id"] = json!(acceptance.data.subject_id.split_once('+').unwrap().0);
    revise_fixture(&h, &acceptance.rec.id, Some(&legacy));
    h.must_user(vec![rename("Reconcile acceptance")]);
    assert!(!h.board().user_accepted());
    assert!(h.queued().is_empty());
    assert_eq!(h.board().live_tasks()[0].rec.to_ref(), task.rec.to_ref());
    accept_result(&mut h);
    h.must_user(vec![rename("Still accepted")]);
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn uncovered_requirement_extends_only_the_missing_work() {
    for plan in ["quick", "checked"] {
        for accepted in [false, true] {
            let mut h = Harness::new(&format!("coverage_{plan}_{accepted}"));
            h.add_plan(
                "checked",
                "version: 1
name: checked
acceptance: user
agents:
  author: {profile: claude}
  tester: {profile: codex}
phases:
  - {id: implement, kind: implement, agent: author}
  - {id: verify, kind: verify, agent: tester}
",
            );
            h.create_with(vec![], Some(plan), None, None).unwrap();
            h.run_all();
            let old = h.open_questions().remove(0);
            let first = h.board().work_tasks()[0].rec.to_ref();
            if accepted {
                accept_result(&mut h);
            }
            h.must_user(vec![ch(
                Op::CriterionAdd,
                &crit("Stream large exports", true),
            )]);
            let b = h.board();
            assert_eq!(b.objective_state(), ObjectiveState::Active);
            assert_eq!(b.task_by_id(&first.id).unwrap().rec.to_ref(), first);
            assert!(!b.user_accepted());
            if !accepted {
                assert_eq!(
                    b.question_by_id(&old.rec.id).unwrap().state,
                    QuestionState::Withdrawn
                );
            }
            let jobs = h.queued();
            assert_eq!(jobs.len(), 1);
            assert_eq!(jobs[0].kind, JobKind::Implement);
            let task = &b.task_by_id(&jobs[0].subject_id).unwrap().data;
            assert_eq!(task.criteria, h.crit_ids()[2..]);
            assert_eq!(task.deps, vec![first.id]);
            h.run_all();
            assert_ne!(h.open_questions()[0].data.subject_id, old.data.subject_id);
            accept_result(&mut h);
            let unchanged = h.board().acceptance_subject();
            h.must_user(vec![ch(Op::ObjectiveUpdate, &json!({"title":"Renamed"}))]);
            assert_eq!(h.board().acceptance_subject(), unchanged);
            assert_eq!(h.obj_state().0, ObjectiveState::Completed);
            assert!(h.queued().is_empty());
            let id = h.crit_ids()[0].clone();
            h.must_user(vec![ch_id(
                Op::CriterionUpdate,
                &id,
                &crit("Revised export requirements", true),
            )]);
            assert!(!h.board().user_accepted());
            if plan == "checked" {
                let verify = h.queued().remove(0);
                assert_eq!(verify.kind, JobKind::Verify);
                assert_eq!(job_input(&verify)["criteria"], json!([id]));
            }
            h.run_all();
            assert_ne!(h.board().acceptance_subject(), unchanged);
            accept_result(&mut h);
        }
    }
}

#[test]
fn same_commit_resubmission_needs_one_new_approval() {
    for phase in ["implement", "notes"] {
        let mut h = Harness::new(&format!("human_{phase}"));
        let yaml = "version: 1
name: gated
acceptance: user
agents:
  author: {profile: claude}
kinds:
  notes: {produces: changes, instructions: Update release notes.}
phases:
  - id: PHASE
    kind: PHASE
    agent: author
    human: {approve: true}
    outputs:
      reviewed: {type: bool}
"
        .replace("PHASE", phase);
        h.add_plan("gated", &yaml);
        h.on.insert(
            JobKind::Implement,
            Box::new(|h, j| {
                let mut changes = default_behavior(h, j);
                changes[0].data.as_mut().unwrap()["data"] = json!({"reviewed":false});
                changes
            }),
        );
        h.create_with(vec![], Some("gated"), None, None).unwrap();
        h.run_all();
        let original = h.open_questions().remove(0);
        let task = h.board().live_tasks()[0].clone();
        assert_eq!(original.data.escalation, Some(Escalation::PhaseApproval));
        h.answer(
            &original.rec.id,
            Answer {
                text: "Correct the submission summary".into(),
                ..choice(accord_board::OPT_REJECT)
            },
        );
        let job = h.run_until(JobKind::Implement);
        let claim = h.claim(&job.id);
        // The inspector still reports the previous HEAD. Only metadata changes.
        let request = ReportRequest {
            objective_id: h.obj.clone(),
            request_id: claim.attempt.request_id.clone(),
            changes: vec![ch_id(
                Op::TaskSubmit,
                &task.rec.id,
                &json!({
                    "summary":"Corrected summary", "data":{"reviewed":true}
                }),
            )],
            ..Default::default()
        };
        h.eng.report(&claim.who, request.clone()).unwrap();
        assert!(h.eng.report(&claim.who, request).unwrap().replayed);
        h.finish(&claim, accord_engine::OutcomeKind::Succeeded, "", "");
        let board = h.board();
        let updated = board.task_by_id(&task.rec.id).unwrap();
        assert_eq!(updated.data.candidate_commit, task.data.candidate_commit);
        assert_eq!(updated.data.summary, "Corrected summary");
        assert_eq!(board.objective_state(), ObjectiveState::WaitingInput);
        let questions = h.open_questions();
        assert_eq!(questions.len(), 1);
        let new = &questions[0];
        assert_eq!(new.data.escalation, Some(Escalation::PhaseApproval));
        assert_ne!(new.data.subject_id, original.data.subject_id);
        assert!(!board.approval_subject_current(&original.data.subject_id));
        assert!(board.approval_subject_current(&new.data.subject_id));
        assert_eq!(
            board.pending_approvals(),
            vec![(phase.into(), new.data.subject_id.clone())]
        );
        assert!(
            h.user(vec![ch_id(
                Op::QuestionAnswer,
                &original.rec.id,
                &choice(accord_board::OPT_APPROVE)
            )])
            .is_err()
        );
        h.answer(&new.rec.id, choice(accord_board::OPT_APPROVE));
        accept_result(&mut h);
    }
}
