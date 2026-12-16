//! Custom phase kinds (docs/PLANS.md "Custom phase kinds"): `document`
//! phases (author, checker, rounds, user gates, findings), `changes`
//! phases (a service task run and reviewed like an implement task and
//! merged into the candidate), plans of custom phases only, skipping,
//! re-planning and what custom agents may not do.

mod common;

use accord_core::ops::{FindingOpen, ObjectiveSetPlan, OutputSubmit};
use accord_core::record::{
    Answer, Criterion, Escalation, FindingState, ObjectiveState, OutputState, Phase, Route,
    Severity, TaskState,
};
use accord_core::{Code, Job, JobKind, JobState, Op, Persona};
use accord_engine::workflow::{OPT_ACCEPT_LATEST, OPT_CONTINUE};
use common::*;

// ---------------------------------------------------------------- helpers

fn answer_opt(key: &str) -> Answer {
    Answer {
        option_key: key.into(),
        ..Default::default()
    }
}

fn kinds_of(h: &Harness) -> Vec<JobKind> {
    h.jobs_in(None).iter().map(|j| j.kind).collect()
}

fn phase_of(j: &Job) -> String {
    job_input(j)["phase"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

const AGENTS: &str = "agents:
  architect: {profile: claude}
  challenger: {profile: [claude, codex]}
  implementer: {profile: [claude, codex]}
  reviewer: {profile: [claude, codex]}
  tester: {profile: [claude, codex]}
  security: {profile: claude}
  writer: {profile: claude}
  checker: {profile: [claude, codex]}
";

const KINDS: &str = "kinds:
  threat-model:
    description: Threat model for the change.
    produces: document
    instructions: List assets, entry points and trust boundaries.
    check_instructions: Reject if a trust boundary has no threat.
  docs:
    description: User documentation.
    produces: changes
    instructions: Update the README to match the behaviour.
  notes:
    produces: document
    instructions: Write release notes.
";

/// A plan named `name` with `acceptance` and the given phases (YAML list
/// items, indented two spaces).
fn plan(name: &str, acceptance: &str, phases: &str) -> String {
    format!(
        "version: 1\nname: {name}\ndescription: custom kinds test\nacceptance: {acceptance}\n{AGENTS}{KINDS}phases:\n{phases}"
    )
}

const DESIGN: &str = "  - id: design
    kind: design
    agent: architect
    check: {agent: challenger}
";
const THREATS: &str = "  - id: threats
    kind: threat-model
    agent: security
    check: {agent: checker, max_rounds: 3}
";
const IMPLEMENT: &str = "  - id: implement
    kind: implement
    agent: implementer
    check: {agent: reviewer}
";
const DOCS: &str = "  - id: docs
    kind: docs
    agent: writer
    check: {agent: checker}
";
const VERIFY: &str = "  - id: verify
    kind: verify
    agent: tester
";
const NOTES: &str = "  - id: notes
    kind: notes
    agent: writer
";

fn challenge_first(k: usize) -> Behavior {
    let mut n = 0;
    Box::new(move |h: &mut Harness, j: &Job| {
        n += 1;
        if n <= k {
            vec![challenge_change(
                h,
                &j.subject_id,
                "",
                "misses the upload path",
            )]
        } else {
            vec![approve_change(h, &j.subject_id, "")]
        }
    })
}

fn finding(title: &str, route: Route, phase: &str) -> FindingOpen {
    FindingOpen {
        title: title.into(),
        detail: format!("{title} (detail)"),
        route,
        severity: Severity::Blocking,
        criteria: Vec::new(),
        task_id: String::new(),
        phase: phase.into(),
    }
}

fn output_of(h: &Harness, phase: &str) -> accord_board::Output {
    h.board()
        .output_for_phase(phase)
        .cloned()
        .unwrap_or_else(|| panic!("no output for phase {phase}"))
}

// ---------------------------------------------------------------- document phases

#[test]
fn document_phase_between_design_and_implement() {
    let mut h = Harness::new("document_phase_between_design_and_implement");
    let yaml = plan(
        "threats",
        "evidence",
        &format!(
            "{DESIGN}{}{IMPLEMENT}{VERIFY}",
            THREATS.replace(
                "    check: {agent: checker, max_rounds: 3}\n",
                "    check: {agent: checker, max_rounds: 3}\n    human: {approve: true}\n"
            )
        ),
    );
    h.add_plan("threats", &yaml);
    h.on.insert(JobKind::CustomCheck, challenge_first(1));
    h.create_with(vec![], Some("threats"), None, None)
        .expect("create");
    // Design runs first; the custom phase waits for it.
    let cj = h.run_until(JobKind::Custom);
    assert_eq!(phase_of(&cj), "threats");
    assert!(h.board().approved_baseline().is_some());
    let ov = h.overview();
    assert_eq!(ov.phase, Phase::Custom);
    assert_eq!(h.board().objective_data().phase_id, "threats");
    h.run_job(&cj).expect("author");
    // The checker judges the exact revision submitted.
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::CustomCheck);
    let o1 = output_of(&h, "threats");
    assert_eq!(q[0].subject_id, o1.rec.id);
    assert_eq!(o1.data.round, 1);
    assert_eq!(o1.state, OutputState::Proposed);
    assert_eq!(
        o1.data.data.as_ref().map(|d| d["round"].clone()),
        Some(1.into())
    );
    h.run_job(&q[0]).expect("check 1");
    assert_eq!(output_of(&h, "threats").state, OutputState::Challenged);
    // Round 2: the author sees the challenge.
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Custom);
    let input = job_input(&q[0]);
    assert_eq!(input["round"], 2);
    assert!(
        input["challenges"]
            .to_string()
            .contains("misses the upload path")
    );
    assert!(h.queued_kinds().iter().all(|k| k != "implement"));
    h.run_all();
    let o2 = output_of(&h, "threats");
    assert_eq!(o2.data.round, 2);
    assert_eq!(o2.state, OutputState::Approved);
    assert!(o2.rec.rev > o1.rec.rev);
    assert!(h.board().output_approved(&o2));
    // human.approve: the user approves the exact revision.
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1, "{qs:?}");
    assert_eq!(qs[0].data.escalation, Some(Escalation::PhaseApproval));
    assert!(qs[0].data.subject_id.starts_with("threats:"));
    assert!(qs[0].data.subject_id.contains(&o2.rec.id));
    assert_eq!(count_kind(&kinds_of(&h), JobKind::Implement), 0);
    let qid = qs[0].rec.id.clone();
    h.answer(&qid, answer_opt(accord_board::OPT_APPROVE));
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let kinds = kinds_of(&h);
    assert_eq!(count_kind(&kinds, JobKind::Custom), 2);
    assert_eq!(count_kind(&kinds, JobKind::CustomCheck), 2);
    // The document shows in the design view (before implement).
    let dv = h.board().design_view();
    assert_eq!(dv.outputs.len(), 1);
    assert_eq!(dv.outputs[0].phase, "threats");
    assert_eq!(dv.outputs[0].kind, "threat-model");
    assert!(dv.outputs[0].approved);
    assert_eq!(dv.outputs[0].verdicts.len(), 2);
    let summary = h.overview().plan.expect("plan summary");
    assert_eq!(summary.custom_phases.len(), 1);
    assert_eq!(summary.custom_phases[0].produces, "document");
}

#[test]
fn document_phase_rejected_by_user_gets_a_new_revision() {
    let mut h = Harness::new("document_phase_rejected_by_user");
    let yaml = plan(
        "gated",
        "evidence",
        &format!(
            "{}{IMPLEMENT}{VERIFY}",
            THREATS.replace(
                "    check: {agent: checker, max_rounds: 3}\n",
                "    human: {approve: true}\n"
            )
        ),
    );
    h.add_plan("gated", &yaml);
    h.create_with(vec![], Some("gated"), None, None)
        .expect("create");
    h.run_all();
    let o1 = output_of(&h, "threats");
    // No check: the coordinator approved the submission.
    assert_eq!(o1.state, OutputState::Approved);
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    let qid = qs[0].rec.id.clone();
    h.answer(
        &qid,
        Answer {
            option_key: accord_board::OPT_REJECT.into(),
            text: "cover the admin API".into(),
            ..Default::default()
        },
    );
    assert_eq!(output_of(&h, "threats").state, OutputState::Reopened);
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Custom);
    assert!(job_input(&q[0]).to_string().contains("cover the admin API"));
    h.run_all();
    let o2 = output_of(&h, "threats");
    assert_eq!(o2.data.round, 2);
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    let qid = qs[0].rec.id.clone();
    h.answer(&qid, answer_opt(accord_board::OPT_APPROVE));
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn document_phase_after_verify_completes_the_objective() {
    let mut h = Harness::new("document_phase_after_verify");
    h.add_plan(
        "notes-last",
        &plan(
            "notes-last",
            "evidence",
            &format!("{IMPLEMENT}{VERIFY}{NOTES}"),
        ),
    );
    h.create_with(vec![], Some("notes-last"), None, None)
        .expect("create");
    let cj = h.run_until(JobKind::Custom);
    // Verified before the notes are written.
    assert!(count_kind(&kinds_of(&h), JobKind::Verify) == 1);
    assert_ne!(h.obj_state().0, ObjectiveState::Completed);
    h.run_job(&cj).expect("notes");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    // Documents after the code phases show in the work view.
    let wv = h.board().work_view();
    assert_eq!(wv.outputs.len(), 1);
    assert_eq!(wv.outputs[0].phase, "notes");
    assert!(h.board().design_view().outputs.is_empty());
}

#[test]
fn document_rounds_exhausted_ask_the_user() {
    let mut h = Harness::new("document_rounds_exhausted");
    h.add_plan(
        "tight",
        &plan(
            "tight",
            "evidence",
            &format!(
                "{}{IMPLEMENT}{VERIFY}",
                THREATS.replace("max_rounds: 3", "max_rounds: 1")
            ),
        ),
    );
    h.on.insert(JobKind::CustomCheck, challenge_first(100));
    h.create_with(vec![], Some("tight"), None, None)
        .expect("create");
    h.run_all();
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::OutputRounds));
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
    assert!(qs[0].data.accepts_text_only());
    let guidance = |text: &str| {
        ch_id(
            Op::QuestionAnswer,
            &qs[0].rec.id,
            &Answer {
                text: text.into(),
                ..Default::default()
            },
        )
    };
    want_code(h.user(vec![guidance("  ")]), Code::Invalid);
    let request = accord_core::ReportRequest {
        objective_id: h.obj.clone(),
        request_id: h.req_id(),
        changes: vec![guidance("Include the data retention policy")],
        ..Default::default()
    };
    h.eng
        .report(&accord_core::Identity::User, request.clone())
        .unwrap();
    assert!(
        h.eng
            .report(&accord_core::Identity::User, request)
            .unwrap()
            .replayed
    );
    let jobs = h.queued();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].kind, JobKind::Custom);
    assert_eq!(jobs[0].round, 2);
    assert_eq!(
        job_input(&jobs[0])["answers"][0]["answer"]["text"],
        "Include the data retention policy"
    );
    h.run_all();
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::OutputRounds));
    // Continue grants another round.
    let qid = qs[0].rec.id.clone();
    h.answer(&qid, answer_opt(OPT_CONTINUE));
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Custom);
    h.run_all();
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    let qid = qs[0].rec.id.clone();
    h.answer(&qid, answer_opt(OPT_ACCEPT_LATEST));
    let o = output_of(&h, "threats");
    assert_eq!(o.state, OutputState::Approved);
    // The checker's objection is kept as a non-blocking finding about the phase.
    assert!(
        h.board()
            .findings()
            .iter()
            .any(|f| f.data.phase == "threats" && f.data.severity == Severity::NonBlocking)
    );
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

// ---------------------------------------------------------------- changes phases

#[test]
fn changes_phase_after_implement_is_merged_and_verified() {
    let mut h = Harness::new("changes_phase_after_implement");
    h.add_plan(
        "with-docs",
        &plan(
            "with-docs",
            "evidence",
            &format!("{IMPLEMENT}{DOCS}{VERIFY}"),
        ),
    );
    h.create_with(vec![], Some("with-docs"), None, None)
        .expect("create");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let b = h.board();
    let docs = b.phase_tasks("docs");
    assert_eq!(docs.len(), 1);
    let t = docs[0];
    assert_eq!(t.state, TaskState::Approved);
    assert!(t.data.criteria.is_empty());
    // Its worktree builds on the implement task.
    let work = b.work_tasks();
    assert_eq!(work.len(), 1);
    assert_eq!(t.data.deps, vec![work[0].rec.id.clone()]);
    // Run and reviewed by the phase's agents, as implement / review jobs.
    let jobs = h.jobs_in(None);
    let docs_jobs: Vec<&Job> = jobs.iter().filter(|j| phase_of(j) == "docs").collect();
    let kinds: Vec<JobKind> = docs_jobs.iter().map(|j| j.kind).collect();
    assert_eq!(kinds, vec![JobKind::Implement, JobKind::Review]);
    assert_eq!(h.asg(&docs_jobs[0].assignment_id).agent, "writer");
    assert_eq!(h.asg(&docs_jobs[1].assignment_id).agent, "checker");
    // Merged into the candidate with the implement task (no integrate
    // phase: the service merged once the last code phase was done).
    let cc = b.current_candidate().expect("candidate");
    let merged: Vec<&str> = cc.data.tasks.iter().map(|tc| tc.task_id.as_str()).collect();
    assert!(merged.contains(&t.rec.id.as_str()));
    assert!(merged.contains(&work[0].rec.id.as_str()));
    let wv = b.work_view();
    assert!(wv.tasks.iter().any(|ti| ti.phase == "docs"));
}

#[test]
fn changes_phase_before_breakdown_keeps_its_approved_commit() {
    let mut h = Harness::new("changes_before_breakdown");
    let breakdown =
        "  - {id: breakdown, kind: breakdown, agent: architect, check: {agent: checker}}\n";
    h.add_plan(
        "early-docs",
        &plan(
            "early-docs",
            "evidence",
            &format!("{DOCS}{breakdown}{IMPLEMENT}{VERIFY}"),
        ),
    );
    h.plan_fn = Some(|h| {
        let board = h.board();
        let docs = board.phase_tasks("docs")[0];
        vec![
            accord_core::ops::PlanTask {
                key: docs.rec.key.clone(),
                title: docs.data.title.clone(),
                description: docs.data.description.clone(),
                criteria: docs.data.criteria.clone(),
                deps: docs.data.deps.clone(),
                tests: docs.data.tests.clone(),
            },
            accord_core::ops::PlanTask {
                key: "export".into(),
                title: "Implement export".into(),
                description: "write it".into(),
                criteria: h.crit_ids(),
                deps: Vec::new(),
                tests: "go test".into(),
            },
        ]
    });
    h.create_with(vec![], Some("early-docs"), None, None)
        .expect("create");
    h.run_until(JobKind::Plan);
    let before = h.board();
    let docs = before.phase_tasks("docs")[0];
    assert_eq!(docs.state, TaskState::Approved);
    assert!(!docs.data.candidate_commit.is_empty());
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let b = h.board();
    let after = b.phase_tasks("docs");
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].rec.id, docs.rec.id);
    assert_eq!(after[0].state, TaskState::Approved);
    assert_eq!(after[0].data.candidate_commit, docs.data.candidate_commit);
    assert_eq!(b.work_tasks().len(), 2);
    assert!(b.work_tasks().iter().any(|t| t.rec.key == "phase-docs~r1"));
    assert_eq!(
        h.jobs_in(None)
            .iter()
            .filter(|j| j.kind == JobKind::Implement && j.subject_id == docs.rec.id)
            .count(),
        1
    );
    assert!(
        b.current_candidate()
            .expect("candidate")
            .data
            .tasks
            .iter()
            .any(|t| t.task_id == docs.rec.id && t.commit == docs.data.candidate_commit)
    );
}

#[test]
fn changes_phase_standing_alone_builds_the_candidate() {
    let mut h = Harness::new("changes_phase_standing_alone");
    h.add_plan(
        "docs-only",
        &plan("docs-only", "evidence", &format!("{DOCS}{VERIFY}")),
    );
    h.create_with(vec![], Some("docs-only"), None, None)
        .expect("create");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let b = h.board();
    let docs = b.phase_tasks("docs");
    assert_eq!(docs.len(), 1);
    // Without implement, the phase's task serves every criterion.
    assert_eq!(docs[0].data.criteria.len(), h.crit_ids().len());
    assert!(b.current_candidate().is_some());
}

// ---------------------------------------------------------------- custom-only plans

#[test]
fn only_custom_phases_with_acceptance_none() {
    let mut h = Harness::new("only_custom_none");
    h.add_plan(
        "paper",
        &plan("paper", "none", &format!("{THREATS}{NOTES}")),
    );
    h.create_with(vec![], Some("paper"), None, None)
        .expect("create");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let kinds = kinds_of(&h);
    assert_eq!(
        kinds,
        vec![JobKind::Custom, JobKind::CustomCheck, JobKind::Custom]
    );
    let b = h.board();
    assert!(b.tasks().is_empty());
    assert!(b.candidates().is_empty());
}

#[test]
fn only_custom_phases_with_acceptance_user() {
    let mut h = Harness::new("only_custom_user");
    h.add_plan("paper", &plan("paper", "user", NOTES));
    h.create_with(vec![], Some("paper"), None, None)
        .expect("create");
    h.run_all();
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::Acceptance));
    // Rejecting reopens the last authoring phase: the document.
    let qid = qs[0].rec.id.clone();
    h.answer(
        &qid,
        Answer {
            option_key: accord_board::OPT_REJECT.into(),
            text: "shorter".into(),
            ..Default::default()
        },
    );
    assert_eq!(output_of(&h, "notes").state, OutputState::Reopened);
    h.run_all();
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    let qid = qs[0].rec.id.clone();
    h.answer(&qid, answer_opt(accord_board::OPT_ACCEPT));
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(output_of(&h, "notes").data.round, 2);
}

#[test]
fn revised_release_notes_require_fresh_acceptance_for_the_same_candidate() {
    let mut h = Harness::new("revised_release_notes");
    h.add_plan(
        "release",
        &plan("release", "user", &format!("{IMPLEMENT}{VERIFY}{NOTES}")),
    );
    h.create_with(vec![], Some("release"), None, None)
        .expect("create");
    h.run_all();
    let first = h.open_questions();
    assert_eq!(first.len(), 1);
    let candidate = h.board().current_candidate().unwrap().clone();
    let original_notes = output_of(&h, "notes");
    let candidate_subject = format!("acceptance:{}@{}", candidate.rec.id, candidate.data.commit);
    let requirements = h
        .crit_ids()
        .iter()
        .map(|id| format!("+{id}@1"))
        .collect::<String>();
    assert_eq!(
        first[0].data.subject_id,
        format!(
            "{candidate_subject}+{}@{}{requirements}",
            original_notes.rec.id, original_notes.data.submitted_rev
        )
    );
    h.answer(
        &first[0].rec.id,
        Answer {
            option_key: accord_board::OPT_REJECT.into(),
            text: "Describe the migration".into(),
            ..Default::default()
        },
    );
    h.run_all();
    let next = h.open_questions();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].data.escalation, Some(Escalation::Acceptance));
    assert_ne!(first[0].rec.id, next[0].rec.id);
    let revised_notes = output_of(&h, "notes");
    assert_eq!(revised_notes.data.round, 2);
    assert_eq!(original_notes.rec.id, revised_notes.rec.id);
    assert!(revised_notes.data.submitted_rev > original_notes.data.submitted_rev);
    assert_eq!(
        next[0].data.subject_id,
        format!(
            "{candidate_subject}+{}@{}{requirements}",
            revised_notes.rec.id, revised_notes.data.submitted_rev
        )
    );
    let b = h.board();
    let current = b.current_candidate().unwrap();
    assert_eq!(current.rec.id, candidate.rec.id);
    assert_eq!(current.data.commit, candidate.data.commit);
    h.answer(&next[0].rec.id, answer_opt(accord_board::OPT_ACCEPT));
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

// ---------------------------------------------------------------- findings

#[test]
fn finding_reopens_a_document_phase() {
    let mut h = Harness::new("finding_reopens_document");
    h.add_plan(
        "threats",
        &plan(
            "threats",
            "evidence",
            &format!("{THREATS}{IMPLEMENT}{VERIFY}"),
        ),
    );
    h.create_with(vec![], Some("threats"), None, None)
        .expect("create");
    let ij = h.run_until(JobKind::Implement);
    let o1 = output_of(&h, "threats");
    assert_eq!(o1.state, OutputState::Approved);
    // The implementer finds a gap in the threat model.
    h.on.insert(
        JobKind::Implement,
        Box::new(|h: &mut Harness, j: &Job| {
            let mut out = vec![ch(
                Op::FindingOpen,
                &finding(
                    "Upload path missing from the threat model",
                    Route::Interface,
                    "threats",
                ),
            )];
            out.extend(default_behavior(h, j));
            out
        }),
    );
    h.run_job(&ij).expect("implement with finding");
    h.on.remove(&JobKind::Implement);
    // The document goes back to its author; implementation waits.
    assert_eq!(output_of(&h, "threats").state, OutputState::Reopened);
    let q = h.queued();
    assert_eq!(q.len(), 1, "{:?}", h.queued_kinds());
    assert_eq!(q[0].kind, JobKind::Custom);
    assert!(
        job_input(&q[0])["findings"]
            .to_string()
            .contains("Upload path")
    );
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let o2 = output_of(&h, "threats");
    assert_eq!(o2.data.round, 2);
    let f = h
        .board()
        .findings()
        .iter()
        .find(|f| f.data.phase == "threats")
        .cloned()
        .expect("finding");
    assert_eq!(f.state, FindingState::Resolved);
    // The finished implement task was not redone.
    assert_eq!(h.board().work_tasks().len(), 1);
}

#[test]
fn finding_opens_a_corrective_task_in_a_changes_phase() {
    let mut h = Harness::new("finding_reopens_changes");
    h.add_plan(
        "with-docs",
        &plan(
            "with-docs",
            "evidence",
            &format!("{IMPLEMENT}{DOCS}{VERIFY}"),
        ),
    );
    h.on.insert(
        JobKind::Verify,
        Box::new({
            let mut first = true;
            move |h: &mut Harness, j: &Job| {
                let mut out = Vec::new();
                if first {
                    first = false;
                    out.push(ch(
                        Op::FindingOpen,
                        &finding("README still shows the old flag", Route::Code, "docs"),
                    ));
                }
                let _ = h;
                out.extend(verify_changes(j, &[]));
                out
            }
        }),
    );
    h.create_with(vec![], Some("with-docs"), None, None)
        .expect("create");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let b = h.board();
    let docs = b.phase_tasks("docs");
    assert_eq!(docs.len(), 2, "the phase task and its corrective task");
    assert!(docs.iter().all(|t| t.state == TaskState::Approved));
    let f = b
        .findings()
        .iter()
        .find(|f| f.data.phase == "docs")
        .cloned()
        .expect("finding");
    assert_eq!(f.state, FindingState::Resolved);
    assert_eq!(f.data.corrective_task_id, docs[1].rec.id);
    assert_eq!(b.work_tasks().len(), 1);
}

#[test]
fn finding_must_name_a_custom_phase() {
    let mut h = Harness::new("finding_must_name_custom_phase");
    h.add_plan(
        "threats",
        &plan(
            "threats",
            "evidence",
            &format!("{THREATS}{IMPLEMENT}{VERIFY}"),
        ),
    );
    h.create_with(vec![], Some("threats"), None, None)
        .expect("create");
    for phase in ["implement", "nope"] {
        let r = h.user(vec![ch(Op::FindingOpen, &finding("x", Route::Code, phase))]);
        want_code(r, Code::Invalid);
    }
}

// ---------------------------------------------------------------- selection and re-planning

#[test]
fn skipping_an_optional_custom_phase() {
    let mut h = Harness::new("skipping_optional_custom");
    h.add_plan(
        "threats",
        &plan(
            "threats",
            "evidence",
            &format!(
                "{}{IMPLEMENT}{VERIFY}",
                THREATS.replace(
                    "    kind: threat-model\n",
                    "    kind: threat-model\n    optional: true\n"
                )
            ),
        ),
    );
    h.create_with(vec![], Some("threats"), None, Some(vec!["threats".into()]))
        .expect("create");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&kinds_of(&h), JobKind::Custom), 0);
    assert_eq!(h.board().plan().expect("plan").skipped, vec!["threats"]);
}

#[test]
fn user_acceptance_uses_the_candidate_when_the_document_is_skipped() {
    let mut h = Harness::new("acceptance_with_skipped_document");
    let optional_notes =
        NOTES.replace("    kind: notes\n", "    kind: notes\n    optional: true\n");
    h.add_plan(
        "release",
        &plan(
            "release",
            "user",
            &format!("{IMPLEMENT}{VERIFY}{optional_notes}"),
        ),
    );
    h.create_with(vec![], Some("release"), None, Some(vec!["notes".into()]))
        .expect("create");
    h.run_all();

    let questions = h.open_questions();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].data.escalation, Some(Escalation::Acceptance));
    let board = h.board();
    let candidate = board.current_candidate().expect("candidate");
    assert_eq!(board.plan().expect("plan").skipped, vec!["notes"]);
    assert!(board.output_for_phase("notes").is_none());
    assert_eq!(
        questions[0].data.subject_id,
        format!(
            "acceptance:{}@{}+{}@1+{}@1",
            candidate.rec.id,
            candidate.data.commit,
            h.crit_ids()[0],
            h.crit_ids()[1]
        )
    );
    h.answer(&questions[0].rec.id, answer_opt(accord_board::OPT_ACCEPT));
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn replan_adds_and_removes_custom_phases() {
    let mut h = Harness::new("replan_custom_phases");
    h.add_plan(
        "threats",
        &plan(
            "threats",
            "evidence",
            &format!("{THREATS}{IMPLEMENT}{VERIFY}"),
        ),
    );
    h.add_plan(
        "with-docs",
        &plan(
            "with-docs",
            "evidence",
            &format!("{IMPLEMENT}{DOCS}{VERIFY}"),
        ),
    );
    h.create_with(vec![], Some("threats"), None, None)
        .expect("create");
    // Remove the custom phase while its author's job is queued.
    let cj = h.queued().into_iter().next().expect("custom job");
    assert_eq!(cj.kind, JobKind::Custom);
    h.user(vec![ch_id(
        Op::ObjectiveSetPlan,
        &h.obj.clone(),
        &ObjectiveSetPlan {
            plan: Some("with-docs".into()),
            reason: "no threat model needed".into(),
            ..Default::default()
        },
    )])
    .expect("set_plan");
    assert_eq!(h.job(&cj.id).state, JobState::Cancelled);
    assert!(
        h.board()
            .assignments()
            .iter()
            .filter(|a| a.persona == Persona::Author)
            .all(|a| a.state != accord_core::AssignmentState::Active)
    );
    // The new plan's custom phase runs after implement.
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(h.board().phase_tasks("docs").len(), 1);
    assert!(
        h.jobs_in(None)
            .iter()
            .filter(|j| j.kind == JobKind::Custom)
            .all(|j| j.state == JobState::Cancelled)
    );
}

#[test]
fn replan_removing_a_changes_phase_cancels_its_open_task() {
    let mut h = Harness::new("replan_removes_changes_phase");
    h.add_plan(
        "docs-first",
        &plan(
            "docs-first",
            "evidence",
            &format!("{DOCS}{IMPLEMENT}{VERIFY}"),
        ),
    );
    h.create_with(vec![], Some("docs-first"), None, None)
        .expect("create");
    let ij = h.queued().into_iter().next().expect("docs implement job");
    assert_eq!(ij.kind, JobKind::Implement);
    assert_eq!(phase_of(&ij), "docs");
    h.user(vec![ch_id(
        Op::ObjectiveSetPlan,
        &h.obj.clone(),
        &ObjectiveSetPlan {
            plan: Some("standard".into()),
            ..Default::default()
        },
    )])
    .expect("set_plan");
    assert_eq!(h.job(&ij.id).state, JobState::Cancelled);
    let b = h.board();
    let t = b.task_by_id(&ij.subject_id).expect("task");
    assert_eq!(t.state, TaskState::Cancelled);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

// ---------------------------------------------------------------- same kind twice

#[test]
fn one_kind_used_by_two_phases() {
    let mut h = Harness::new("one_kind_two_phases");
    let second = NOTES.replace("id: notes", "id: notes-final");
    h.add_plan(
        "twice",
        &plan(
            "twice",
            "evidence",
            &format!("{NOTES}{IMPLEMENT}{VERIFY}{second}"),
        ),
    );
    h.create_with(vec![], Some("twice"), None, None)
        .expect("create");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let b = h.board();
    let a = b.output_for_phase("notes").expect("first");
    let z = b.output_for_phase("notes-final").expect("second");
    assert_ne!(a.rec.id, z.rec.id);
    let authors: Vec<String> = b
        .assignments()
        .iter()
        .filter(|x| x.persona == Persona::Author)
        .map(|x| x.subject_id.clone())
        .collect();
    assert_eq!(
        authors.len(),
        2,
        "one author assignment per phase: {authors:?}"
    );
}

// ---------------------------------------------------------------- permissions

#[test]
fn custom_agents_cannot_record_evidence_approve_or_change_criteria() {
    let mut h = Harness::new("custom_agent_permissions");
    h.add_plan(
        "threats",
        &plan(
            "threats",
            "evidence",
            &format!("{THREATS}{IMPLEMENT}{VERIFY}"),
        ),
    );
    h.create_with(vec![], Some("threats"), None, None)
        .expect("create");
    let subject = format!("{}:threats", h.obj);
    let author = h.agent(Persona::Author, &subject, "claude");
    let crit = h.crit_ids()[0].clone();
    let forbidden = [
        ch(
            Op::EvidenceRecord,
            &accord_core::ops::EvidenceRecord {
                criterion_id: crit.clone(),
                criterion_rev: 0,
                candidate_id: String::new(),
                environment: "default".into(),
                procedure: "p".into(),
                command: None,
                exit_code: None,
                result: accord_core::record::CheckResult::Pass,
                details: String::new(),
                artifacts: Vec::new(),
            },
        ),
        ch(
            Op::CriterionAdd,
            &Criterion {
                text: "x".into(),
                required: true,
                ..Default::default()
            },
        ),
        ch(
            Op::ApprovalSubmit,
            &accord_core::ops::ApprovalSubmit {
                target: h.target_ref(&h.obj.clone()),
                candidate_commit: String::new(),
                verdict: accord_core::record::Verdict::Approve,
                rationale: String::new(),
                conditions: Vec::new(),
            },
        ),
        ch(
            Op::ExceptionAccept,
            &accord_core::record::Exception {
                criteria: vec![crit.clone()],
                ..Default::default()
            },
        ),
        ch(Op::TaskSubmit, &accord_core::ops::TaskSubmit::default()),
    ];
    for c in forbidden.iter().cloned() {
        let op = c.op;
        let r = h.report_as(&author, vec![c]);
        let e = want_code(r, Code::Forbidden);
        assert!(!e.message.is_empty(), "{op}");
    }
    // The checker judges; it never writes the document, evidence or criteria.
    let checker = h.agent(Persona::Checker, &subject, "codex");
    for c in [
        ch(
            Op::OutputSubmit,
            &OutputSubmit {
                title: "t".into(),
                body: "b".into(),
                ..Default::default()
            },
        ),
        forbidden[0].clone(),
        forbidden[1].clone(),
    ] {
        let r = h.report_as(&checker, vec![c]);
        want_code(r, Code::Forbidden);
    }
    // The allowed set of a custom job kind is exactly its submit op,
    // findings, questions, interface requests, consultations and parking.
    let ops = accord_engine::permission::allowed_ops_for(Persona::Author, Some(JobKind::Custom));
    assert_eq!(
        ops,
        vec![
            Op::OutputSubmit,
            Op::FindingOpen,
            Op::QuestionAsk,
            Op::InterfaceRequest,
            Op::ConsultRequest,
            Op::JobPark
        ]
    );
    let ops =
        accord_engine::permission::allowed_ops_for(Persona::Checker, Some(JobKind::CustomCheck));
    assert_eq!(
        ops,
        vec![
            Op::ApprovalSubmit,
            Op::FindingOpen,
            Op::QuestionAsk,
            Op::InterfaceRequest,
            Op::ConsultRequest,
            Op::JobPark
        ]
    );
}

#[test]
fn only_the_phase_checker_judges_its_document() {
    let mut h = Harness::new("only_phase_checker_judges");
    h.add_plan(
        "two-docs",
        &plan(
            "two-docs",
            "evidence",
            &format!(
                "{}{}{IMPLEMENT}{VERIFY}",
                THREATS.replace("max_rounds: 3", "max_rounds: 3, independent_provider: true"),
                THREATS.replace("id: threats", "id: threats-2")
            ),
        ),
    );
    h.create_with(vec![], Some("two-docs"), None, None)
        .expect("create");
    let cj = h.run_until(JobKind::CustomCheck);
    let out = cj.subject_id.clone();
    // A checker assigned to another phase may not judge it.
    let other = h.agent(Persona::Checker, &format!("{}:threats-2", h.obj), "codex");
    let r = h.report_as(&other, vec![approve_change(&h, &out, "")]);
    want_code(r, Code::Forbidden);
    // The phase's own checker on the author's provider may not either
    // (the check requires an independent provider).
    let author_provider = h
        .board()
        .assignments()
        .iter()
        .find(|a| a.persona == Persona::Author && a.subject_id.ends_with(":threats"))
        .map(|a| a.provider.clone())
        .expect("author assignment");
    let same = h.agent(
        Persona::Checker,
        &format!("{}:threats", h.obj),
        &author_provider,
    );
    let r = h.report_as(&same, vec![approve_change(&h, &out, "")]);
    want_code(r, Code::Forbidden);
    // An author may not judge it at all.
    let author = h.agent(Persona::Author, &format!("{}:threats-2", h.obj), "claude");
    let r = h.report_as(&author, vec![approve_change(&h, &out, "")]);
    want_code(r, Code::Forbidden);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn output_submit_validation() {
    let mut h = Harness::new("output_submit_validation");
    h.add_plan(
        "threats",
        &plan(
            "threats",
            "evidence",
            &format!("{THREATS}{IMPLEMENT}{VERIFY}"),
        ),
    );
    h.create_with(vec![], Some("threats"), None, None)
        .expect("create");
    let cj = h.queued().into_iter().next().expect("custom job");
    let c = h.claim(&cj.id);
    let bad = [
        OutputSubmit {
            title: String::new(),
            body: "b".into(),
            ..Default::default()
        },
        OutputSubmit {
            title: "t".into(),
            body: " ".into(),
            ..Default::default()
        },
        OutputSubmit {
            title: "t".into(),
            body: "b".into(),
            data: Some(serde_json::json!([1, 2])),
            ..Default::default()
        },
        OutputSubmit {
            phase: "other".into(),
            title: "t".into(),
            body: "b".into(),
            ..Default::default()
        },
    ];
    for p in bad {
        let r = h.report_as(&c.who, vec![ch(Op::OutputSubmit, &p)]);
        want_code(r, Code::Invalid);
    }
    for field in ["title", "summary", "body"] {
        let submission = OutputSubmit {
            title: "t".into(),
            body: "b".into(),
            data: Some(serde_json::json!({(field): "conflicting", "custom": 1})),
            ..Default::default()
        };
        let result = h.report_as(&c.who, vec![ch(Op::OutputSubmit, &submission)]);
        want_code(result, Code::Invalid);
    }
    let ok = OutputSubmit {
        title: "Threats".into(),
        summary: "s".into(),
        body: "b".into(),
        data: Some(serde_json::json!({"threats": 3})),
        ..Default::default()
    };
    h.report_as(&c.who, vec![ch(Op::OutputSubmit, &ok)])
        .expect("submit");
    let o = output_of(&h, "threats");
    assert_eq!(o.rec.key, "threats");
    assert_eq!(o.data.submitted_rev, o.rec.rev);
    assert_eq!(o.data.data, Some(serde_json::json!({"threats": 3})));
}

#[test]
fn verification_handoff_survives_restart_with_custom_and_skipped_phases() {
    let mut h = Harness::new("verification_handoff");
    let phases = format!(
        "{THREATS}{IMPLEMENT}{DOCS}{}",
        VERIFY.replace("id: verify", "id: validate")
    );
    h.add_plan("handoff", &plan("handoff", "evidence", &phases));
    h.create_with(vec![], Some("handoff"), None, Some(vec!["threats".into()]))
        .unwrap();
    let job = h.run_until(JobKind::Verify);
    let mut input = job_input(&job);
    let total = input.to_string().len();
    assert!(input.get("criterion_revisions").is_none());
    let snapshot = input
        .as_object_mut()
        .unwrap()
        .remove("verification_handoff")
        .unwrap();
    assert_eq!(snapshot["version"], 1);
    assert_eq!(snapshot["phase"], "validate");
    assert_eq!(snapshot["candidate"]["source"], input["candidate"]);
    assert_eq!(snapshot["candidate"]["fields"]["commit"], input["commit"]);
    assert_eq!(snapshot["revision"], input["verification_key"]);
    let board = h.board();
    assert_eq!(
        snapshot["criteria"].as_array().unwrap().len(),
        board.active_criteria().len()
    );
    for (entry, criterion) in snapshot["criteria"]
        .as_array()
        .unwrap()
        .iter()
        .zip(board.active_criteria())
    {
        assert_eq!(entry["source"], serde_json::json!(criterion.rec.to_ref()));
        assert_eq!(entry["fields"]["required"], criterion.data.required);
        assert_eq!(
            entry["fields"]["check"],
            serde_json::json!(criterion.data.check)
        );
        assert_eq!(entry["body_field"], "text");
        assert!(!snapshot.to_string().contains(&criterion.data.text));
    }
    eprintln!(
        "verification input bytes: legacy {} + snapshot field {} = {}",
        input.to_string().len(),
        total - input.to_string().len(),
        total
    );
    h.reopen();
    assert_eq!(job_input(&h.job(&job.id))["verification_handoff"], snapshot);
}
