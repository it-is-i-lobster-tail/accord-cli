//! Plan-driven orchestration: built-in plans end to end, absent phases,
//! checks and their round limits, user gates, plan selection and re-planning.

mod common;

use accord_core::ops::{FindingOpen, ObjectiveSetPlan, QuestionAsk};
use accord_core::record::{
    Answer, ApprovalState, Escalation, FindingState, ObjectiveState, Phase, Route, Severity,
    TaskState, Verdict,
};
use accord_core::{Code, Job, JobKind, JobState, Op, Persona};
use accord_engine::OutcomeKind;
use accord_engine::workflow::{
    MERGE_CONFLICT, NO_CHECK, OPT_ACCEPT_LATEST, OPT_ACCEPT_PROPOSAL, OPT_CONTINUE,
    OPT_PLAN_PREFIX, OPT_STOP,
};
use accord_plan::{PhaseKind, SelectionSource};
use common::*;

// ---------------------------------------------------------------- helpers

fn answer_opt(key: &str) -> Answer {
    Answer {
        option_key: key.into(),
        ..Default::default()
    }
}

fn answer_text(text: &str) -> Answer {
    Answer {
        text: text.into(),
        ..Default::default()
    }
}

fn plan_name(h: &Harness) -> String {
    h.board().plan().map(|p| p.plan.clone()).unwrap_or_default()
}

fn always_challenge() -> Behavior {
    Box::new(|h: &mut Harness, j: &Job| {
        let commit = if j.kind == JobKind::Review {
            h.task_data(&j.subject_id).candidate_commit
        } else {
            String::new()
        };
        vec![challenge_change(h, &j.subject_id, &commit, "still wrong")]
    })
}

fn challenge_n(k: usize) -> Behavior {
    let mut n = 0;
    Box::new(move |h: &mut Harness, j: &Job| {
        n += 1;
        let commit = if j.kind == JobKind::Review {
            h.task_data(&j.subject_id).candidate_commit
        } else {
            String::new()
        };
        if n <= k {
            vec![challenge_change(h, &j.subject_id, &commit, "still wrong")]
        } else {
            vec![approve_change(h, &j.subject_id, &commit)]
        }
    })
}

/// A plan with one checked design phase (rounds `rounds`, `on_no_accord`)
/// followed by implement and verify.
fn design_plan(name: &str, rounds: u32, on_no_accord: &str, extra: &str) -> String {
    format!(
        "version: 1
name: {name}
description: test plan
acceptance: evidence
agents:
  architect: {{profile: claude}}
  challenger: {{profile: [claude, codex]}}
  implementer: {{profile: [claude, codex]}}
  tester: {{profile: [claude, codex]}}
phases:
  - id: design
    kind: design
    agent: architect
    check: {{agent: challenger, max_rounds: {rounds}, on_no_accord: {on_no_accord}}}
{extra}  - id: implement
    kind: implement
    agent: implementer
  - id: verify
    kind: verify
    agent: tester
"
    )
}

fn kinds_of(h: &Harness) -> Vec<JobKind> {
    h.jobs_in(None).iter().map(|j| j.kind).collect()
}

// ---------------------------------------------------------------- built-in plans

#[test]
fn builtin_full_end_to_end() {
    let mut h = Harness::new("builtin_full_end_to_end");
    h.create_with(vec![], Some("full"), None, None)
        .expect("create");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let kinds = kinds_of(&h);
    for k in [
        JobKind::Research,
        JobKind::Design,
        JobKind::Challenge,
        JobKind::Plan,
        JobKind::PlanCheck,
        JobKind::Implement,
        JobKind::Review,
        JobKind::Integrate,
        JobKind::Verify,
    ] {
        assert_eq!(count_kind(&kinds, k), 1, "{k}: {kinds:?}");
    }
    let p = h.board().plan().cloned().expect("plan");
    assert_eq!(p.plan, "full");
    assert_eq!(p.source, SelectionSource::User);
    let ov = h.overview();
    assert_eq!(ov.plan.as_ref().map(|p| p.name.as_str()), Some("full"));
    assert_eq!(ov.plan_decisions.len(), 1);

    let b = h.board();
    let candidate = b.current_candidate().expect("built candidate");
    let record = h.rec(&candidate.rec.id);
    let work = val(&b.work_view());
    assert_eq!(record.data["build_result"], "pass");
    assert_eq!(work["candidates"][0]["state"], "built");
    assert_eq!(work["candidates"][0]["build_command"], "make");
    assert_eq!(work["candidates"][0]["build_result"], "pass");
    assert_eq!(work["candidates"][0]["build_ran"], true);
}

#[test]
fn builtin_standard_end_to_end() {
    let mut h = Harness::new("builtin_standard_end_to_end");
    h.create_with(vec![], Some("standard"), None, None)
        .expect("create");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let kinds = kinds_of(&h);
    for k in [
        JobKind::Research,
        JobKind::Plan,
        JobKind::PlanCheck,
        JobKind::Integrate,
    ] {
        assert_eq!(count_kind(&kinds, k), 0, "{k}: {kinds:?}");
    }
    for k in [
        JobKind::Design,
        JobKind::Challenge,
        JobKind::Implement,
        JobKind::Review,
        JobKind::Verify,
    ] {
        assert_eq!(count_kind(&kinds, k), 1, "{k}: {kinds:?}");
    }
    let b = h.board();
    // The work plan is the service's: one task over every criterion.
    let plan = b.latest_plan().expect("work plan");
    assert_eq!(plan.data.tasks.len(), 1);
    assert_eq!(b.tasks().len(), 1);
    assert_eq!(b.tasks()[0].data.criteria.len(), b.active_criteria().len());
    let pa = b.approvals_for(&plan.rec.id);
    assert_eq!(pa.len(), 1);
    assert_eq!(pa[0].data.verdict, Verdict::Approve);
    assert_eq!(pa[0].rec.updated_by, "coordinator");
    // The candidate is the service's mechanical merge.
    assert_eq!(b.candidates().len(), 1);
    assert_eq!(b.candidates()[0].rec.updated_by, "coordinator");
}

#[test]
fn mechanical_merge_skips_the_build_and_waits_for_tester_report() {
    let mut h = Harness::new("mechanical_merge_skips_the_build_and_waits_for_tester_report");
    h.create_with(vec![], Some("standard"), None, None)
        .expect("create");
    let verify = h.run_until(JobKind::Verify);
    let record = h.rec(&verify.subject_id);
    assert_eq!(record.data["build_result"], "skipped");
    assert_eq!(record.data["build_command"], "");
    assert_eq!(record.state, "merged");
    assert_eq!(job_input(&verify)["commit"], record.data["commit"]);

    let work = val(&h.board().work_view());
    assert_eq!(work["current_candidate_id"], verify.subject_id);
    let candidate = &work["candidates"][0];
    assert_eq!(candidate["state"], "merged");
    assert_eq!(candidate["build_result"], "skipped");
    assert_eq!(candidate["build_ran"], false);

    let tester = h.claim(&verify.id);
    let mut changes = verify_changes(&verify, &[]);
    let complete = changes.pop().expect("verify.complete");
    let error = want_code(h.report_as(&tester.who, vec![complete.clone()]), Code::Gate);
    assert!(error.message.contains("verification is incomplete"));
    h.report_as(&tester.who, changes).expect("tester evidence");
    assert_eq!(h.obj_state().0, ObjectiveState::Active);
    assert_eq!(h.overview().phase, Phase::Verification);
    let b = h.board();
    let candidate = b.current_candidate().expect("merged candidate");
    assert!(b.verification_receipt(candidate).is_none());

    h.report_as(&tester.who, vec![complete])
        .expect("tester report");
    h.finish(&tester, OutcomeKind::Succeeded, "", "");
    h.reopen();
    let b = h.board();
    let view = b.acceptance_view();
    let result = view.verification.expect("persisted verification");
    assert_eq!(result.candidate_id, verify.subject_id);
    assert_eq!(result.summary, "checked");
    assert!(result.outstanding_criteria.is_empty());
    assert_eq!(result.evidence_ids.len(), view.criteria.len());
    for criterion in view.criteria {
        assert!(
            result
                .evidence_ids
                .contains(&criterion.evidence.unwrap().id)
        );
    }
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn builtin_quick_end_to_end() {
    for accept in [true, false] {
        let mut h = Harness::new(&format!("builtin_quick_end_to_end_{accept}"));
        h.create_with(vec![], Some("quick"), None, None)
            .expect("create");
        h.run_all();
        assert_eq!(count_kind(&kinds_of(&h), JobKind::Implement), 1);
        assert_eq!(kinds_of(&h).len(), 1, "{:?}", kinds_of(&h));
        let b = h.board();
        // No check: the coordinator approved the task.
        let t = &b.tasks()[0];
        assert_eq!(t.state, TaskState::Approved);
        let ap = b.approvals_for(&t.rec.id);
        assert_eq!(ap.len(), 1);
        assert_eq!(ap[0].data.rationale, NO_CHECK);
        // acceptance: user.
        let qs = h.open_questions();
        assert_eq!(qs.len(), 1, "{qs:?}");
        assert_eq!(qs[0].data.escalation, Some(Escalation::Acceptance));
        assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
        assert_eq!(h.overview().phase, Phase::Acceptance);
        let qid = qs[0].rec.id.clone();
        if accept {
            h.answer(&qid, answer_opt(accord_board::OPT_ACCEPT));
            assert_eq!(h.obj_state().0, ObjectiveState::Completed);
            continue;
        }
        h.answer(
            &qid,
            Answer {
                option_key: accord_board::OPT_REJECT.into(),
                text: "handle empty input".into(),
                ..Default::default()
            },
        );
        let q = h.queued();
        assert_eq!(q.len(), 1, "{q:?}");
        assert_eq!(q[0].kind, JobKind::Implement);
        h.run_all();
        let qs = h.open_questions();
        assert_eq!(qs.len(), 1);
        assert_eq!(qs[0].data.escalation, Some(Escalation::Acceptance));
        let qid = qs[0].rec.id.clone();
        h.answer(&qid, answer_opt(accord_board::OPT_ACCEPT));
        assert_eq!(h.obj_state().0, ObjectiveState::Completed);
        assert_eq!(count_kind(&kinds_of(&h), JobKind::Implement), 2);
    }
}

#[test]
fn no_plan_configuration_keeps_todays_flow() {
    // No plan source, no explicit plan: the built-in default (full).
    let mut h = Harness::new("no_plan_configuration_keeps_todays_flow");
    h.create(vec![]);
    assert_eq!(h.queued_kinds(), vec!["research"]);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let p = h.board().plan().cloned().expect("plan");
    assert_eq!(p.plan, "full");
    assert_eq!(p.source, SelectionSource::Default);
}

// ---------------------------------------------------------------- absent phases

#[test]
fn absent_research_skipped_by_explicit_skip() {
    let mut h = Harness::new("absent_research_skipped_by_explicit_skip");
    h.create_with(vec![], Some("full"), None, Some(vec!["research".into()]))
        .expect("create");
    assert_eq!(h.queued_kinds(), vec!["design"]);
    let d = h.queued()[0].clone();
    assert!(
        job_input(&d).get("brief").is_none_or(|b| b.is_null()),
        "{:?}",
        d.input
    );
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let b = h.board();
    assert!(b.brief().is_none());
    assert_eq!(b.plan().expect("plan").skipped, vec!["research".to_owned()]);
    assert!(!b.has_phase(PhaseKind::Research));
}

#[test]
fn absent_design_breakdown_without_baseline() {
    let mut h = Harness::new("absent_design_breakdown_without_baseline");
    h.add_plan(
        "nodesign",
        "version: 1
name: nodesign
description: breakdown without a design
acceptance: evidence
agents:
  planner: {profile: claude}
  architect: {profile: codex}
  implementer: {profile: [claude, codex]}
  tester: {profile: [claude, codex]}
phases:
  - id: breakdown
    kind: breakdown
    agent: planner
    check: {agent: architect}
  - id: implement
    kind: implement
    agent: implementer
  - id: verify
    kind: verify
    agent: tester
",
    );
    h.create_with(vec![], Some("nodesign"), None, None)
        .expect("create");
    assert_eq!(h.queued_kinds(), vec!["plan"]);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let b = h.board();
    assert!(b.latest_baseline().is_none());
    assert!(b.approved_plan().is_some());
    let kinds = kinds_of(&h);
    assert_eq!(count_kind(&kinds, JobKind::PlanCheck), 1);
    assert_eq!(count_kind(&kinds, JobKind::Review), 0);
    // The implement phase has no check: the coordinator approved the task.
    let t = &b.tasks()[0];
    assert_eq!(b.approvals_for(&t.rec.id)[0].data.rationale, NO_CHECK);
}

#[test]
fn absent_verify_with_acceptance_none() {
    let mut h = Harness::new("absent_verify_with_acceptance_none");
    h.add_plan(
        "bare",
        "version: 1
name: bare
description: implement only
acceptance: none
agents:
  implementer: {profile: claude}
  reviewer: {profile: [claude, codex]}
phases:
  - id: implement
    kind: implement
    agent: implementer
    check: {agent: reviewer}
",
    );
    h.create_with(vec![], Some("bare"), None, None)
        .expect("create");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let kinds = kinds_of(&h);
    assert_eq!(
        kinds,
        vec![JobKind::Implement, JobKind::Review],
        "{kinds:?}"
    );
    let b = h.board();
    assert!(b.evidence().is_empty());
    assert!(h.open_questions().is_empty());
}

#[test]
fn no_check_design_is_approved_by_coordinator() {
    let mut h = Harness::new("no_check_design_is_approved_by_coordinator");
    h.add_plan(
        "unchecked2",
        "version: 1
name: unchecked2
description: design without a check
acceptance: evidence
agents:
  architect: {profile: claude}
  implementer: {profile: [claude, codex]}
  tester: {profile: [claude, codex]}
phases:
  - id: design
    kind: design
    agent: architect
  - id: implement
    kind: implement
    agent: implementer
  - id: verify
    kind: verify
    agent: tester
",
    );
    h.create_with(vec![], Some("unchecked2"), None, None)
        .expect("create");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let kinds = kinds_of(&h);
    assert_eq!(count_kind(&kinds, JobKind::Challenge), 0);
    assert_eq!(count_kind(&kinds, JobKind::Review), 0);
    let b = h.board();
    let bl = b.latest_baseline().expect("baseline");
    // The architect's own approval, then the coordinator's in place of a
    // checker's.
    let ap = b.approvals_for(&bl.rec.id);
    assert_eq!(ap.len(), 2, "{ap:#?}");
    assert_eq!(ap[0].data.persona, Persona::Architect);
    assert_eq!(ap[1].data.persona, Persona::Coordinator);
    assert_eq!(ap[1].data.rationale, NO_CHECK);
    assert_eq!(ap[1].state, ApprovalState::Recorded);
}

#[test]
fn mechanical_integration_conflict_routes_back() {
    let mut h = Harness::new("mechanical_integration_conflict_routes_back");
    h.create_with(vec![], Some("standard"), None, None)
        .expect("create");
    let r = h.run_until(JobKind::Review);
    h.inspector.set_conflict(&r.subject_id);
    h.run_job(&r).expect("review");
    let b = h.board();
    assert_eq!(b.candidates().len(), 1);
    let record = h.rec(&b.candidates()[0].rec.id);
    assert_eq!(record.state, "merge_failed");
    assert_eq!(record.data["build_result"], "skipped");
    let work = val(&b.work_view());
    assert_eq!(work["candidates"][0]["state"], "merge_failed");
    assert_eq!(work["candidates"][0]["build_result"], "skipped");
    assert_eq!(work["candidates"][0]["build_ran"], false);
    let f = b
        .findings()
        .iter()
        .find(|f| f.data.title.starts_with(MERGE_CONFLICT))
        .cloned()
        .expect("conflict finding");
    assert_eq!(f.state, FindingState::Routed);
    assert_eq!(f.data.route, Route::Code);
    let t = b.task_by_id(&r.subject_id).expect("task").clone();
    assert_eq!(t.state, TaskState::Implementing);
    let q = h.queued();
    assert_eq!(q.len(), 1, "{q:?}");
    assert_eq!(q[0].kind, JobKind::Implement);
    h.inspector.clear_conflicts();
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let b = h.board();
    assert_eq!(
        b.finding_by_id(&f.rec.id).expect("f").state,
        FindingState::Resolved
    );
    assert_eq!(b.candidates().len(), 2);
}

// ---------------------------------------------------------------- round limits and on_no_accord

#[test]
fn max_rounds_from_plan_then_fail() {
    let mut h = Harness::new("max_rounds_from_plan_then_fail");
    h.add_plan("dfail", &design_plan("dfail", 1, "fail", ""));
    h.on.insert(JobKind::Challenge, always_challenge());
    h.create_with(vec![], Some("dfail"), None, None)
        .expect("create");
    h.run_all();
    // One round (the plan's limit, not the config's two).
    assert_eq!(count_kind(&kinds_of(&h), JobKind::Design), 1);
    let (st, od) = h.obj_state();
    assert_eq!(st, ObjectiveState::Failed);
    assert!(od.status_reason.contains("design"), "{}", od.status_reason);
    assert!(h.open_questions().is_empty());
    assert!(h.queued().is_empty());
}

#[test]
fn on_no_accord_accept_records_objections() {
    let mut h = Harness::new("on_no_accord_accept_records_objections");
    h.add_plan("daccept", &design_plan("daccept", 1, "accept", ""));
    h.on.insert(JobKind::Challenge, always_challenge());
    h.create_with(vec![], Some("daccept"), None, None)
        .expect("create");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let b = h.board();
    assert_eq!(count_kind(&kinds_of(&h), JobKind::Design), 1);
    let objections: Vec<_> = b
        .findings()
        .iter()
        .filter(|f| f.data.severity == Severity::NonBlocking)
        .collect();
    assert_eq!(objections.len(), 1, "{:?}", b.findings());
    assert!(objections[0].data.detail.contains("still wrong"));
    let bl = b.latest_baseline().expect("baseline");
    assert!(
        b.approvals_for(&bl.rec.id)
            .iter()
            .any(|a| a.data.persona == Persona::Coordinator && a.data.verdict == Verdict::Approve)
    );
}

#[test]
fn on_no_accord_ask_human_answers() {
    for answer in ["continue", "accept", "stop", "text"] {
        let mut h = Harness::new(&format!("on_no_accord_ask_human_{answer}"));
        h.add_plan("dask", &design_plan("dask", 1, "ask_human", ""));
        // Challenges the first two rounds, then approves.
        h.on.insert(JobKind::Challenge, challenge_n(2));
        h.create_with(vec![], Some("dask"), None, None)
            .expect("create");
        h.run_all();
        let qs = h.open_questions();
        assert_eq!(qs.len(), 1, "{answer}");
        assert_eq!(qs[0].data.escalation, Some(Escalation::DesignRounds));
        let keys: Vec<&str> = qs[0].data.options.iter().map(|o| o.key.as_str()).collect();
        assert_eq!(keys, vec![OPT_CONTINUE, OPT_ACCEPT_LATEST, OPT_STOP]);
        let qid = qs[0].rec.id.clone();
        match answer {
            "continue" => {
                h.answer(&qid, answer_opt(OPT_CONTINUE));
                let q = h.queued();
                assert_eq!(q.len(), 1);
                assert_eq!(q[0].kind, JobKind::Design);
                assert_eq!(q[0].round, 2);
                h.run_all();
                // Round 2 was challenged too: asked again; text guidance
                // grants round 3, which is approved.
                let qs = h.open_questions();
                assert_eq!(qs.len(), 1);
                let qid = qs[0].rec.id.clone();
                h.answer(&qid, answer_text("split the writer from the format"));
                h.run_all();
                assert_eq!(h.obj_state().0, ObjectiveState::Completed);
                assert_eq!(count_kind(&kinds_of(&h), JobKind::Design), 3);
            }
            "accept" => {
                h.answer(&qid, answer_opt(OPT_ACCEPT_LATEST));
                h.run_all();
                assert_eq!(h.obj_state().0, ObjectiveState::Completed);
                assert_eq!(count_kind(&kinds_of(&h), JobKind::Design), 1);
                let b = h.board();
                let bl = b.latest_baseline().expect("baseline");
                assert!(b.approvals_for(&bl.rec.id).iter().any(|a| {
                    a.data.persona == Persona::User && a.data.verdict == Verdict::Approve
                }));
                assert!(
                    b.findings()
                        .iter()
                        .any(|f| f.data.severity == Severity::NonBlocking
                            && f.data.detail.contains("still wrong"))
                );
            }
            "stop" => {
                h.answer(&qid, answer_opt(OPT_STOP));
                assert_eq!(h.obj_state().0, ObjectiveState::Cancelled);
                assert!(h.queued().is_empty());
            }
            _ => {
                h.answer(&qid, answer_text("use a streaming writer"));
                let q = h.queued();
                assert_eq!(q.len(), 1);
                assert_eq!(q[0].kind, JobKind::Design);
                let input = job_input(&q[0]);
                assert!(
                    input.to_string().contains("use a streaming writer"),
                    "guidance reaches the author: {input}"
                );
            }
        }
    }
}

#[test]
fn review_rounds_from_plan_accept() {
    let mut h = Harness::new("review_rounds_from_plan_accept");
    h.add_plan(
        "raccept",
        "version: 1
name: raccept
description: review accept
acceptance: none
agents:
  implementer: {profile: claude}
  reviewer: {profile: [claude, codex]}
phases:
  - id: implement
    kind: implement
    agent: implementer
    check: {agent: reviewer, max_rounds: 1, on_no_accord: accept}
",
    );
    h.on.insert(JobKind::Review, always_challenge());
    h.create_with(vec![], Some("raccept"), None, None)
        .expect("create");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let b = h.board();
    assert_eq!(b.tasks()[0].state, TaskState::Approved);
    assert_eq!(count_kind(&kinds_of(&h), JobKind::Implement), 1);
    assert!(
        b.findings()
            .iter()
            .any(|f| f.data.severity == Severity::NonBlocking)
    );
}

// ---------------------------------------------------------------- user gates

#[test]
fn human_approve_gate() {
    for approve in [true, false] {
        let mut h = Harness::new(&format!("human_approve_gate_{approve}"));
        h.add_plan(
            "gated",
            &design_plan("gated", 2, "ask_human", "").replace(
                "    check: {agent: challenger, max_rounds: 2, on_no_accord: ask_human}\n",
                "    check: {agent: challenger, max_rounds: 2, on_no_accord: ask_human}\n    human: {approve: true}\n",
            ),
        );
        h.create_with(vec![], Some("gated"), None, None)
            .expect("create");
        h.run_all();
        let qs = h.open_questions();
        assert_eq!(qs.len(), 1);
        assert_eq!(qs[0].data.escalation, Some(Escalation::PhaseApproval));
        assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
        assert_eq!(count_kind(&kinds_of(&h), JobKind::Implement), 0);
        let qid = qs[0].rec.id.clone();
        if approve {
            h.answer(&qid, answer_opt(accord_board::OPT_APPROVE));
            h.run_all();
            assert_eq!(h.obj_state().0, ObjectiveState::Completed);
            assert_eq!(count_kind(&kinds_of(&h), JobKind::Design), 1);
            continue;
        }
        h.answer(
            &qid,
            Answer {
                option_key: accord_board::OPT_REJECT.into(),
                text: "name the columns".into(),
                ..Default::default()
            },
        );
        let q = h.queued();
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].kind, JobKind::Design);
        assert!(job_input(&q[0]).to_string().contains("name the columns"));
        h.run_all();
        // The new baseline needs the user's approval again.
        let qs = h.open_questions();
        assert_eq!(qs.len(), 1);
        assert_eq!(qs[0].data.escalation, Some(Escalation::PhaseApproval));
        let qid = qs[0].rec.id.clone();
        h.answer(&qid, answer_opt(accord_board::OPT_APPROVE));
        h.run_all();
        assert_eq!(h.obj_state().0, ObjectiveState::Completed);
        assert_eq!(count_kind(&kinds_of(&h), JobKind::Design), 2);
    }
}

#[test]
fn integration_retry_carries_only_its_rejected_candidates_feedback() {
    let mut h = Harness::new("integration_retry_guidance");
    h.add_plan(
        "gated",
        "version: 1
name: gated
acceptance: none
agents: {worker: {profile: claude}}
phases:
  - {id: implement, kind: implement, agent: worker}
  - {id: assemble, kind: integrate, agent: worker, human: {approve: true}}
",
    );
    h.create_with(vec![], Some("gated"), None, None).unwrap();
    for feedback in [
        "preserve the offline manifest",
        "rebuild the translation catalog",
    ] {
        h.run_all();
        let question = &h.open_questions()[0];
        let candidate = h.board().current_candidate().unwrap().rec.id.clone();
        h.answer(
            &question.rec.id,
            Answer {
                option_key: accord_board::OPT_REJECT.into(),
                text: feedback.into(),
                ..Default::default()
            },
        );
        let jobs = h.queued();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].kind, JobKind::Integrate);
        assert_eq!(
            job_input(&jobs[0])["rejection"],
            serde_json::json!({"candidate_id": candidate, "feedback": feedback})
        );
    }
}

// ---------------------------------------------------------------- selection

const SELECTOR_AGENT: &str = "version: 1
mode: agent
default_plan: full
default_difficulty: medium
agent:
  profile: claude
  instructions: Judge by blast radius.
confirm: never
rules:
  trivial: {plan: quick}
  small: {plan: standard}
  medium: {plan: full}
  large: {plan: full}
";

fn selector_difficulty(d: &'static str, skip: Vec<String>) -> Behavior {
    Box::new(move |_: &mut Harness, _: &Job| {
        vec![ch(
            Op::PlanSelect,
            &accord_core::ops::PlanSelect {
                difficulty: d.into(),
                rationale: format!("looks {d}"),
                skip_phases: skip.clone(),
            },
        )]
    })
}

fn set_projects(h: &mut Harness, yaml: &str) {
    let spec = accord_plan::ProjectsSpec::from_yaml(yaml).expect("projects yaml");
    h.plan_source().update(|snap| snap.projects = Some(spec));
}

#[test]
fn selector_agent_mode() {
    let mut h = Harness::new("selector_agent_mode");
    h.set_selector_yaml(SELECTOR_AGENT);
    h.on.insert(JobKind::Select, selector_difficulty("small", vec![]));
    h.create(vec![]);
    // Nothing but the select job runs before the plan is resolved.
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Select);
    assert!(h.board().plan().is_none());
    assert_eq!(h.overview().phase, Phase::Selecting);
    let input = job_input(&q[0]);
    assert!(
        input.to_string().contains("Judge by blast radius"),
        "{input}"
    );
    let asg = h.asg(&q[0].assignment_id);
    assert_eq!(asg.persona, Persona::Selector);
    assert_eq!(asg.profile, "claude");
    // The selector may report nothing but plan.select.
    let who = h.agent_on(&q[0].assignment_id, JobKind::Select);
    let ops = h.eng.allowed_ops(&who);
    assert_eq!(ops, vec![Op::PlanSelect]);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let p = h.board().plan().cloned().expect("plan");
    assert_eq!(p.plan, "standard");
    assert_eq!(p.source, SelectionSource::SelectorAgent);
    assert_eq!(p.difficulty.to_string(), "small");
    let ov = h.overview();
    assert_eq!(ov.plan_decisions.len(), 1);
    assert!(
        ov.plan_decisions[0].rationale.contains("looks small"),
        "{:?}",
        ov.plan_decisions[0]
    );
}

#[test]
fn selector_confirm_asks_user() {
    for choice in ["accept", "other"] {
        let mut h = Harness::new(&format!("selector_confirm_asks_user_{choice}"));
        h.set_selector_yaml(&SELECTOR_AGENT.replace("confirm: never", "confirm: always"));
        h.on.insert(JobKind::Select, selector_difficulty("small", vec![]));
        h.create(vec![]);
        let s = h.run_until(JobKind::Select);
        h.run_job(&s).expect("select");
        let qs = h.open_questions();
        assert_eq!(qs.len(), 1);
        assert_eq!(qs[0].data.escalation, Some(Escalation::PlanSelection));
        assert!(h.queued().is_empty());
        assert!(h.board().plan().is_none());
        let keys: Vec<String> = qs[0].data.options.iter().map(|o| o.key.clone()).collect();
        assert_eq!(keys[0], OPT_ACCEPT_PROPOSAL);
        assert!(
            keys.contains(&format!("{OPT_PLAN_PREFIX}quick")),
            "{keys:?}"
        );
        let qid = qs[0].rec.id.clone();
        if choice == "accept" {
            h.answer(&qid, answer_opt(OPT_ACCEPT_PROPOSAL));
            assert_eq!(plan_name(&h), "standard");
        } else {
            h.answer(&qid, answer_opt(&format!("{OPT_PLAN_PREFIX}quick")));
            assert_eq!(plan_name(&h), "quick");
            assert_eq!(
                h.board().plan().expect("plan").source,
                SelectionSource::User
            );
        }
        assert!(h.open_questions().is_empty());
        assert!(!h.queued().is_empty());
    }
}

#[test]
fn accepted_proposal_keeps_its_skill_revision() {
    let mut h = Harness::new("accepted_proposal_keeps_its_skill_revision");
    let dir = tempfile::tempdir().unwrap();
    let repo = std::sync::Arc::new(
        accord_config::ConfigRepo::open(dir.path(), &h.cfg, h.clock.clone()).unwrap(),
    );
    let by = accord_config::ChangeBy::new(accord_config::Actor::User);
    repo.save_skill("guide", "Original instructions", &by)
        .unwrap();
    repo.save_plan(
        "guided",
        "version: 1
name: guided
description: A guided change
acceptance: none
agents:
  author: {profile: claude, skills: [guide]}
phases:
  - {id: implement, kind: implement, agent: author}
",
        &by,
    )
    .unwrap();
    let proposed = repo
        .save_selector(
            "version: 1
mode: ask
default_plan: guided
default_difficulty: medium
rules:
  medium: {plan: guided}
",
            &by,
        )
        .unwrap()
        .commit;
    h.eng.set_plan_source(repo.clone());
    h.create(vec![]);
    assert_eq!(h.obj_state().1.selection.unwrap().config_commit, proposed);
    let qid = h.open_questions()[0].rec.id.clone();
    let edited = repo
        .save_skill("guide", "Updated instructions", &by)
        .unwrap();
    assert_ne!(edited.commit, proposed);
    h.answer(&qid, answer_opt(OPT_ACCEPT_PROPOSAL));

    let b = h.board();
    let plan = b.objective_data().plan.as_ref().unwrap();
    assert_eq!(plan.config_commit, proposed);
    let decision = b.record(&plan.decision_id).unwrap();
    assert_eq!(decision.data["config_commit"], proposed);
    let skills = &b.plan().unwrap().phases[0].author.skills;
    assert_eq!(skills, &["guide"]);
    assert_eq!(
        h.eng
            .skill_at(&skills[0], &plan.config_commit)
            .unwrap()
            .unwrap()
            .trim(),
        "Original instructions"
    );
}

#[test]
fn selector_ask_mode() {
    let mut h = Harness::new("selector_ask_mode");
    h.set_selector_yaml(&SELECTOR_AGENT.replace("mode: agent", "mode: ask"));
    h.create(vec![]);
    assert!(h.queued().is_empty());
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::PlanSelection));
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
    let qid = qs[0].rec.id.clone();
    // A plan-choice answer naming plan and difficulty.
    h.answer(
        &qid,
        Answer {
            plan: "standard".into(),
            difficulty: "large".into(),
            ..Default::default()
        },
    );
    let p = h.board().plan().cloned().expect("plan");
    assert_eq!(p.plan, "standard");
    assert_eq!(p.difficulty.to_string(), "large");
    assert_eq!(h.queued_kinds(), vec!["design"]);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn project_default_and_explicit_precedence() {
    let projects = |repo: &str| {
        format!(
            "version: 1
projects:
  - name: demo
    repo: {repo}
    plan: standard
"
        )
    };
    // The project's default beats selector.yaml.
    let mut h = Harness::new("project_default");
    h.set_selector_yaml(SELECTOR_AGENT);
    let repo = h.repo.clone();
    set_projects(&mut h, &projects(&repo));
    h.create(vec![]);
    let p = h.board().plan().cloned().expect("plan");
    assert_eq!(p.plan, "standard");
    assert_eq!(p.source, SelectionSource::ProjectDefault);
    assert_eq!(p.project.as_deref(), Some("demo"));
    assert_eq!(h.queued_kinds(), vec!["design"]);

    // An explicit plan beats both: no selector job.
    let mut h = Harness::new("explicit_precedence");
    h.set_selector_yaml(SELECTOR_AGENT);
    let repo = h.repo.clone();
    set_projects(&mut h, &projects(&repo));
    h.create_with(vec![], Some("quick"), Some("trivial"), None)
        .expect("create");
    let p = h.board().plan().cloned().expect("plan");
    assert_eq!(p.plan, "quick");
    assert_eq!(p.source, SelectionSource::User);
    assert_eq!(h.queued_kinds(), vec!["implement"]);
    assert_eq!(count_kind(&kinds_of(&h), JobKind::Select), 0);

    // A difficulty alone also overrides the selector (its rule applies).
    let mut h = Harness::new("explicit_difficulty");
    h.set_selector_yaml(SELECTOR_AGENT);
    h.create_with(vec![], None, Some("small"), None)
        .expect("create");
    assert_eq!(plan_name(&h), "standard");
    assert_eq!(count_kind(&kinds_of(&h), JobKind::Select), 0);
}

#[test]
fn illegal_selection_rejected() {
    let mut h = Harness::new("illegal_selection_rejected");
    want_code(
        h.create_with(vec![], Some("nonexistent"), None, None),
        Code::NotFound,
    );
    // implement is not optional and verify needs it.
    let mut h = Harness::new("illegal_skip_rejected");
    want_code(
        h.create_with(vec![], Some("full"), None, Some(vec!["implement".into()])),
        Code::Invalid,
    );
    let mut h = Harness::new("illegal_difficulty_rejected");
    want_code(
        h.create_with(vec![], Some("full"), Some("enormous"), None),
        Code::Invalid,
    );
    // The selector agent may only skip optional phases.
    let mut h = Harness::new("illegal_selector_skip");
    h.set_selector_yaml(SELECTOR_AGENT);
    h.on.insert(
        JobKind::Select,
        selector_difficulty("medium", vec!["verify".into()]),
    );
    h.create(vec![]);
    let s = h.run_until(JobKind::Select);
    let r = h.run_job(&s);
    want_code(r, Code::Invalid);
    assert!(h.board().plan().is_none());
    // Only the selector reports plan.select.
    let mut h = Harness::new("plan_select_by_user");
    h.set_selector_yaml(SELECTOR_AGENT);
    h.create(vec![]);
    let r = h.user(vec![ch(
        Op::PlanSelect,
        &accord_core::ops::PlanSelect {
            difficulty: "small".into(),
            rationale: "me".into(),
            skip_phases: vec![],
        },
    )]);
    want_code(r, Code::Forbidden);
}

// ---------------------------------------------------------------- re-planning

fn set_plan(
    h: &mut Harness,
    p: &ObjectiveSetPlan,
) -> Result<accord_core::Receipt, accord_core::Error> {
    let obj = h.obj.clone();
    h.user(vec![ch_id(Op::ObjectiveSetPlan, &obj, p)])
}

#[test]
fn replan_mid_flight_keeps_present_results() {
    let mut h = Harness::new("replan_mid_flight_keeps_present_results");
    h.create_with(vec![], Some("full"), None, None)
        .expect("create");
    let pj = h.run_until(JobKind::Plan);
    let baseline = h
        .board()
        .latest_baseline()
        .expect("baseline")
        .rec
        .id
        .clone();
    set_plan(
        &mut h,
        &ObjectiveSetPlan {
            plan: Some("standard".into()),
            reason: "smaller than it looked".into(),
            ..Default::default()
        },
    )
    .expect("set_plan");
    assert_eq!(h.job(&pj.id).state, JobState::Cancelled);
    assert_eq!(plan_name(&h), "standard");
    // The approved design is kept; the service's work plan replaces the
    // planner's and implementation starts.
    let b = h.board();
    assert_eq!(b.latest_baseline().expect("baseline").rec.id, baseline);
    assert!(b.approved_plan().is_some());
    assert_eq!(h.queued_kinds(), vec!["implement"]);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let kinds = kinds_of(&h);
    assert_eq!(count_kind(&kinds, JobKind::Design), 1);
    assert_eq!(count_kind(&kinds, JobKind::Integrate), 0);
    let ov = h.overview();
    assert_eq!(ov.plan_decisions.len(), 2);
    assert!(
        ov.plan_decisions[1]
            .rationale
            .contains("smaller than it looked")
    );
    // A finished objective's plan no longer changes.
    let r = set_plan(
        &mut h,
        &ObjectiveSetPlan {
            plan: Some("quick".into()),
            ..Default::default()
        },
    );
    want_code(r, Code::Gate);
}

#[test]
fn replan_requires_a_change() {
    let mut h = Harness::new("replan_requires_a_change");
    h.create_with(vec![], Some("full"), None, None)
        .expect("create");
    want_code(
        set_plan(&mut h, &ObjectiveSetPlan::default()),
        Code::Invalid,
    );
    want_code(
        set_plan(
            &mut h,
            &ObjectiveSetPlan {
                plan: Some("nonexistent".into()),
                ..Default::default()
            },
        ),
        Code::NotFound,
    );
    assert_eq!(plan_name(&h), "full");
}

#[test]
fn replan_resolves_a_pending_selection() {
    let mut h = Harness::new("replan_resolves_a_pending_selection");
    h.set_selector_yaml(SELECTOR_AGENT);
    h.create(vec![]);
    let s = h.run_until(JobKind::Select);
    set_plan(
        &mut h,
        &ObjectiveSetPlan {
            plan: Some("quick".into()),
            ..Default::default()
        },
    )
    .expect("set_plan");
    assert_eq!(h.job(&s.id).state, JobState::Cancelled);
    assert_eq!(plan_name(&h), "quick");
    assert_eq!(h.queued_kinds(), vec!["implement"]);
}

#[test]
fn resolved_plan_is_immutable_when_yaml_changes() {
    let mut h = Harness::new("resolved_plan_is_immutable_when_yaml_changes");
    h.add_plan("mine", &design_plan("mine", 2, "ask_human", ""));
    h.create_with(vec![], Some("mine"), None, None)
        .expect("create");
    let before = h.board().plan().cloned().expect("plan");
    // The YAML changes under the running objective: implement only.
    h.add_plan(
        "mine",
        "version: 1
name: mine
description: changed
acceptance: none
agents:
  implementer: {profile: claude}
phases:
  - id: implement
    kind: implement
    agent: implementer
",
    );
    h.reopen();
    let after = h.board().plan().cloned().expect("plan");
    assert_eq!(after, before);
    assert_eq!(h.queued_kinds(), vec!["design"]);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&kinds_of(&h), JobKind::Verify), 1);
    // A new objective gets the new YAML.
    h.create_with(vec![], Some("mine"), None, None)
        .expect("create");
    assert_eq!(h.queued_kinds(), vec!["implement"]);
    assert_ne!(h.board().plan().expect("plan").hash, before.hash);
}

// ---------------------------------------------------------------- routing

#[test]
fn finding_routed_past_absent_phase() {
    // standard has no research: an assumption finding reopens the design.
    let mut h = Harness::new("finding_routed_past_absent_research");
    let mut n = 0;
    h.on.insert(
        JobKind::Verify,
        Box::new(move |h: &mut Harness, j: &Job| {
            n += 1;
            if n > 1 {
                return verify_changes(j, &[]);
            }
            let c = h.crit_ids()[0].clone();
            let mut out = verify_changes(j, std::slice::from_ref(&c));
            let f = FindingOpen {
                title: "users want XLSX".into(),
                detail: "the design assumed CSV".into(),
                route: Route::Assumption,
                severity: Severity::Blocking,
                criteria: vec![c],
                task_id: String::new(),
                phase: String::new(),
            };
            out.insert(out.len() - 1, ch(Op::FindingOpen, &f));
            out
        }),
    );
    h.create_with(vec![], Some("standard"), None, None)
        .expect("create");
    let v = h.run_until(JobKind::Verify);
    h.run_job(&v).expect("verify");
    let b = h.board();
    assert_eq!(
        b.latest_baseline().expect("baseline").state,
        accord_core::record::BaselineState::Superseded
    );
    assert_eq!(h.overview().phase, Phase::Design);
    assert_eq!(h.queued_kinds(), vec!["design"]);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&kinds_of(&h), JobKind::Research), 0);
    assert!(
        h.board()
            .findings()
            .iter()
            .all(|f| f.state == FindingState::Resolved)
    );

    // quick has neither research nor design: an interface finding becomes
    // a corrective implementation task.
    let mut h = Harness::new("finding_routed_past_absent_design");
    let mut n = 0;
    h.on.insert(
        JobKind::Implement,
        Box::new(move |h: &mut Harness, j: &Job| {
            n += 1;
            let mut out = default_behavior(h, j);
            if n == 1 {
                out.insert(
                    0,
                    ch(
                        Op::FindingOpen,
                        &FindingOpen {
                            title: "writer interface missing".into(),
                            detail: "needs a trait".into(),
                            route: Route::Interface,
                            severity: Severity::Blocking,
                            criteria: vec![],
                            task_id: j.subject_id.clone(),
                            phase: String::new(),
                        },
                    ),
                );
            }
            out
        }),
    );
    h.create_with(vec![], Some("quick"), None, None)
        .expect("create");
    h.run_all();
    let b = h.board();
    let f = &b.findings()[0];
    assert!(!f.data.corrective_task_id.is_empty(), "{f:?}");
    assert!(
        h.open_questions()
            .iter()
            .all(|q| q.data.escalation == Some(Escalation::Acceptance))
    );
    assert_eq!(count_kind(&kinds_of(&h), JobKind::Design), 0);
}

// ---------------------------------------------------------------- agents

#[test]
fn questions_forbidden_by_plan() {
    let mut h = Harness::new("questions_forbidden_by_plan");
    h.add_plan(
        "silent",
        "version: 1
name: silent
description: no questions
acceptance: none
defaults: {questions: forbidden}
agents:
  implementer: {profile: claude}
phases:
  - id: implement
    kind: implement
    agent: implementer
",
    );
    h.create_with(vec![], Some("silent"), None, None)
        .expect("create");
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    // The tool list omits question.ask (the provider is denied it too).
    let ops = h.eng.allowed_ops(&c.who);
    assert!(!ops.is_empty());
    assert!(!ops.contains(&Op::QuestionAsk), "{ops:?}");
    let req = accord_core::ReportRequest {
        request_id: c.attempt.request_id.clone(),
        objective_id: h.obj.clone(),
        changes: vec![ch(
            Op::QuestionAsk,
            &QuestionAsk {
                title: "Which delimiter?".into(),
                context: "comma or semicolon".into(),
                ..Default::default()
            },
        )],
        ..Default::default()
    };
    let r = h.eng.report(&c.who, req);
    want_code(r, Code::Forbidden);
}

#[test]
fn agent_level_follows_difficulty() {
    let yaml = "version: 1
name: levels
description: levels
acceptance: none
agents:
  implementer:
    profile: {small: codex, default: claude}
    instructions: Keep it small.
phases:
  - id: implement
    kind: implement
    agent: implementer
";
    for (d, want) in [
        ("small", "codex"),
        ("medium", "claude"),
        ("large", "claude"),
    ] {
        let mut h = Harness::new(&format!("agent_level_follows_difficulty_{d}"));
        h.add_plan("levels", yaml);
        h.create_with(vec![], Some("levels"), Some(d), None)
            .expect("create");
        let j = h.queued()[0].clone();
        let a = h.asg(&j.assignment_id);
        assert_eq!(a.profile, want, "{d}");
        assert_eq!(a.agent, "implementer");
    }
    // agent_levels: false → the default entry.
    let mut h = Harness::new("agent_levels_off");
    h.set_selector_yaml(&SELECTOR_AGENT.replace("mode: agent", "mode: fixed\nagent_levels: false"));
    h.add_plan("levels", yaml);
    h.create_with(vec![], Some("levels"), Some("small"), None)
        .expect("create");
    let j = h.queued()[0].clone();
    assert_eq!(h.asg(&j.assignment_id).profile, "claude");
}

#[test]
fn on_attempts_exhausted_fail() {
    let mut h = Harness::new("on_attempts_exhausted_fail");
    h.add_plan(
        "strict",
        "version: 1
name: strict
description: fail fast
acceptance: none
defaults: {on_attempts_exhausted: fail}
agents:
  implementer: {profile: claude}
phases:
  - id: implement
    kind: implement
    agent: implementer
",
    );
    h.create_with(vec![], Some("strict"), None, None)
        .expect("create");
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    h.finish(
        &c,
        accord_engine::OutcomeKind::Failed,
        "binary not found",
        "",
    );
    assert_eq!(h.job(&j.id).state, JobState::Failed);
    assert!(h.open_questions().is_empty());
    let (st, od) = h.obj_state();
    assert_eq!(st, ObjectiveState::Failed);
    assert!(
        od.status_reason.contains("binary not found"),
        "{}",
        od.status_reason
    );
}

#[test]
fn planning_ends_with_a_reviewed_task_list() {
    let mut h = Harness::new("planning_only");
    h.create_with(vec![], Some("planning"), None, None).unwrap();
    h.run_all();
    let kinds = kinds_of(&h);
    assert_eq!(
        kinds,
        vec![
            JobKind::Research,
            JobKind::Design,
            JobKind::Challenge,
            JobKind::Plan,
            JobKind::PlanCheck
        ]
    );
    let b = h.board();
    assert!(b.approved_plan().is_some());
    assert!(!b.tasks().is_empty());
    assert!(b.tasks().iter().all(|t| t.state == TaskState::Planned));
    assert!(b.candidates().is_empty());
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::Acceptance));
    let qid = qs[0].rec.id.clone();
    h.answer(&qid, answer_opt(accord_board::OPT_ACCEPT));
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(kinds_of(&h), kinds);
}

#[test]
fn absent_implement_design_only_plan() {
    let mut h = Harness::new("absent_implement_design_only_plan");
    h.add_plan(
        "spike",
        "version: 1
name: spike
description: research and design only
acceptance: user
agents:
  researcher: {profile: claude}
  architect: {profile: claude}
  challenger: {profile: [claude, codex]}
phases:
  - id: research
    kind: research
    agent: researcher
  - id: design
    kind: design
    agent: architect
    check: {agent: challenger}
",
    );
    h.create_with(vec![], Some("spike"), None, None)
        .expect("create");
    h.run_all();
    let kinds = kinds_of(&h);
    assert_eq!(
        kinds,
        vec![JobKind::Research, JobKind::Design, JobKind::Challenge],
        "{kinds:?}"
    );
    let b = h.board();
    assert!(b.tasks().is_empty());
    assert!(b.candidates().is_empty());
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::Acceptance));
    let qid = qs[0].rec.id.clone();
    h.answer(&qid, answer_opt(accord_board::OPT_ACCEPT));
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn correction_rounds_from_plan_then_fail() {
    let mut h = Harness::new("correction_rounds_from_plan_then_fail");
    h.add_plan(
        "fixonce",
        "version: 1
name: fixonce
description: one correction round
acceptance: evidence
agents:
  implementer: {profile: claude}
  tester: {profile: [claude, codex]}
phases:
  - id: implement
    kind: implement
    agent: implementer
  - id: verify
    kind: verify
    agent: tester
    max_correction_rounds: 1
    on_no_accord: fail
",
    );
    h.on.insert(
        JobKind::Verify,
        Box::new(|h: &mut Harness, j: &Job| {
            let c = h.crit_ids()[0].clone();
            let mut out = verify_changes(j, std::slice::from_ref(&c));
            let f = FindingOpen {
                title: "export drops the last row".into(),
                detail: "off by one".into(),
                route: Route::Code,
                severity: Severity::Blocking,
                criteria: vec![c],
                task_id: String::new(),
                phase: String::new(),
            };
            out.insert(out.len() - 1, ch(Op::FindingOpen, &f));
            out
        }),
    );
    h.create_with(vec![], Some("fixonce"), None, None)
        .expect("create");
    h.run_all();
    let kinds = kinds_of(&h);
    // One original implementation plus one correction round.
    assert_eq!(count_kind(&kinds, JobKind::Implement), 2, "{kinds:?}");
    let (st, od) = h.obj_state();
    assert_eq!(st, ObjectiveState::Failed);
    assert!(
        od.status_reason.contains("correction"),
        "{}",
        od.status_reason
    );
}

#[test]
fn changing_verification_environment_retires_running_results() {
    let mut cfg = test_config();
    cfg.verification_envs
        .insert("ci".into(), Default::default());
    let mut h = Harness::with_config("change_running_verification_env", cfg);
    h.create_with(vec![], Some("standard"), None, None).unwrap();
    let first = h.run_until(JobKind::Verify);
    let tester = h.claim(&first.id);
    let mut changes = verify_changes(&first, &[]);
    let complete = changes.pop().unwrap();
    h.report_as(&tester.who, changes).unwrap();

    h.user(vec![ch(
        Op::ObjectiveUpdate,
        &serde_json::json!({
            "overrides":{"verification_env":"ci"}
        }),
    )])
    .unwrap();
    assert!(h.report_as(&tester.who, vec![complete]).is_err());
    assert_ne!(h.obj_state().0, ObjectiveState::Completed);

    let fresh = h.run_until(JobKind::Verify);
    assert_ne!(
        job_input(&first)["verification_handoff"]["revision"],
        job_input(&fresh)["verification_handoff"]["revision"]
    );
    assert_ne!(first.id, fresh.id);
    assert_eq!(job_input(&fresh)["criteria"], job_input(&first)["criteria"]);
    assert_eq!(job_input(&fresh)["environment"], "ci");
    let worker = h.claim(&fresh.id);
    let mut changes = verify_changes(&fresh, &[]);
    assert!(h.report_as(&worker.who, changes.clone()).is_err());
    for change in &mut changes {
        if change.op == Op::EvidenceRecord {
            change
                .data
                .as_mut()
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("environment");
        }
    }
    h.report_as(&worker.who, changes).unwrap();
    h.finish(&worker, OutcomeKind::Succeeded, "", "");
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&kinds_of(&h), JobKind::Verify), 2);
}

#[test]
fn changed_verification_inputs_hide_the_previous_receipt_and_summary() {
    let mut cfg = test_config();
    cfg.verification_envs
        .insert("ci".into(), Default::default());
    let mut h = Harness::with_config("replace_verification_result", cfg);
    h.add_plan(
        "user-verify",
        "version: 1
name: user-verify
acceptance: user
agents:
  implementer: {profile: claude}
  tester: {profile: codex}
phases:
  - id: implement
    kind: implement
    agent: implementer
  - id: integrate
    kind: integrate
    agent: implementer
  - id: verify
    kind: verify
    agent: tester
",
    );
    h.create_with(vec![], Some("user-verify"), None, None)
        .unwrap();

    let first = h.run_until(JobKind::Verify);
    let worker = h.claim(&first.id);
    let mut changes = verify_changes(&first, &[]);
    changes.last_mut().unwrap().data.as_mut().unwrap()["summary"] = "local verification".into();
    let local_receipt = h.report_as(&worker.who, changes).unwrap();
    h.finish(&worker, OutcomeKind::Succeeded, "", "");
    h.reopen();
    let board = h.board();
    let candidate = board.current_candidate().unwrap();
    assert_eq!(
        board.verification_receipt(candidate),
        Some(local_receipt.request_id.as_str())
    );
    let local_key = board.verification_key(candidate).unwrap();
    let verify = board.plan_phase(PhaseKind::Verify).unwrap();
    let approved = board.approval_subjects(verify);
    assert_eq!(approved.len(), 1);
    h.must_user(vec![ch(
        Op::ObjectiveUpdate,
        &serde_json::json!({"title":"renamed"}),
    )]);
    let renamed = h.board();
    assert_eq!(renamed.approval_subjects(verify), approved);
    let local = board.verification_result(candidate).unwrap();
    assert_eq!(local.summary, "local verification");
    assert!(!local.evidence_ids.is_empty());

    h.must_user(vec![ch(
        Op::ObjectiveUpdate,
        &serde_json::json!({"overrides": {"verification_env": "ci"}}),
    )]);
    let board = h.board();
    let candidate = board.current_candidate().unwrap();
    assert_ne!(board.verification_key(candidate).unwrap(), local_key);
    assert!(board.approval_subjects(verify).is_empty());
    assert!(board.verification_receipt(candidate).is_none());
    assert!(board.acceptance_view().verification.is_none());
}
