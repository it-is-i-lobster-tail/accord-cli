//! Findings: automatic findings, routing and resolution.

mod common;

use accord_board::CriterionStatus;
use accord_core::ops::{CandidateRecord, FindingOpen, Reason};
use accord_core::record::{
    Answer, BaselineState, BriefState, CheckResult, Escalation, Exception, FindingState,
    ObjectiveState, Phase, Readiness, Route, Severity, TaskState,
};
use accord_core::{Change, Code, Job, JobKind, Op, Persona, ReportRequest};
use common::*;

fn finding(title: &str, detail: &str, route: Route, severity: Severity) -> FindingOpen {
    FindingOpen {
        title: title.into(),
        detail: detail.into(),
        route,
        severity,
        criteria: vec![],
        task_id: String::new(),
        phase: String::new(),
    }
}

/// Fails the first criterion on the first verify job, filing a finding when
/// `route` is set.
fn fail_first_verify(route: Option<Route>) -> Behavior {
    let mut n = 0;
    Box::new(move |h: &mut Harness, j: &Job| {
        n += 1;
        if n > 1 {
            return verify_changes(j, &[]);
        }
        let c = h.crit_ids()[0].clone();
        let mut out = verify_changes(j, std::slice::from_ref(&c));
        out.last_mut().unwrap().data.as_mut().unwrap()["summary"] = "Export failed".into();
        if let Some(route) = route {
            let f = FindingOpen {
                criteria: vec![c],
                ..finding(
                    "export drops the last row",
                    "off by one",
                    route,
                    Severity::Blocking,
                )
            };
            // Findings go before verify.complete.
            out.insert(out.len() - 1, ch(Op::FindingOpen, &f));
        }
        out
    })
}

fn first_n<F>(k: usize, mut first: F) -> Behavior
where
    F: FnMut(&mut Harness, &Job) -> Vec<Change> + 'static,
{
    let mut n = 0;
    Box::new(move |h: &mut Harness, j: &Job| {
        n += 1;
        if n <= k {
            first(h, j)
        } else {
            default_behavior(h, j)
        }
    })
}

#[test]
fn code_finding_correction_loop() {
    let mut h = Harness::new("code_finding_correction_loop");
    h.on.insert(JobKind::Verify, fail_first_verify(Some(Route::Code)));
    h.create(vec![]);
    let v1 = h.run_until(JobKind::Verify);
    h.run_job(&v1).expect("verify");
    let b = h.board();
    assert_eq!(b.findings().len(), 1);
    let f = b.findings()[0].clone();
    assert_eq!(f.state, FindingState::Routed);
    assert!(!f.data.corrective_task_id.is_empty());
    assert!(!f.data.candidate_id.is_empty());
    let ct = b
        .task_by_id(&f.data.corrective_task_id)
        .expect("ct")
        .clone();
    assert_eq!(ct.data.corrects_finding, f.rec.id);
    assert_eq!(ct.data.criteria, vec![h.crit_ids()[0].clone()]);
    let c = b.candidate_by_id(&f.data.candidate_id).expect("cand");
    assert!(!c.data.commit.is_empty());
    assert_eq!(ct.data.base_commit, c.data.commit);
    let cs = b.criterion_acceptance(&h.crit_ids()[0]).expect("acc");
    let failed = b.acceptance_view().verification.unwrap();
    assert_eq!(failed.summary, "Export failed");
    assert_eq!(failed.candidate_id, v1.subject_id);
    assert_eq!(failed.outstanding_criteria, vec![cs.criterion_id.clone()]);
    assert!(
        failed
            .evidence_ids
            .contains(cs.evidence_id.as_ref().unwrap())
    );
    assert_eq!(cs.status, CriterionStatus::Failed);
    assert!(cs.reason.contains(&ct.rec.id), "reason {}", cs.reason);
    let ov = h.overview();
    assert_eq!(ov.phase, Phase::Implementation);
    assert_eq!(ov.readiness, Readiness::NotReady);
    let before = h.ran.len();
    h.run_all();
    use JobKind::*;
    assert_eq!(h.ran[before..], [Implement, Review, Integrate, Verify]);
    let b = h.board();
    let f = b.finding_by_id(&f.rec.id).expect("f");
    assert_eq!(f.state, FindingState::Resolved);
    assert!(!f.data.resolution.is_empty());
    let jobs = h.jobs_in(None);
    let v2 = jobs.last().expect("job");
    let corrected = b.acceptance_view().verification.unwrap();
    assert_eq!(corrected.candidate_id, v2.subject_id);
    assert_ne!(corrected.candidate_id, failed.candidate_id);
    assert_eq!(corrected.summary, "checked");
    assert!(corrected.outstanding_criteria.is_empty());
    assert_eq!(v2.kind, Verify);
    assert_ne!(v2.assignment_id, v1.assignment_id, "no fresh tester");
    let (st, od) = h.obj_state();
    assert_eq!(st, ObjectiveState::Completed);
    assert_eq!(od.readiness, Readiness::Ready);
}

#[test]
fn fail_without_finding_gets_coordinator_finding() {
    let mut h = Harness::new("fail_without_finding_gets_coordinator_finding");
    h.on.insert(JobKind::Verify, fail_first_verify(None));
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    h.run_job(&v).expect("verify");
    let b = h.board();
    assert_eq!(b.findings().len(), 1);
    let f = &b.findings()[0];
    assert_eq!(f.data.source, "coordinator");
    assert_eq!(f.data.route, Route::Code);
    assert_eq!(f.data.severity, Severity::Blocking);
    assert_eq!(f.data.criteria.len(), 1);
    assert_eq!(f.state, FindingState::Routed);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn build_failed_routes() {
    let mut h = Harness::new("build_failed_routes");
    h.on.insert(
        JobKind::Integrate,
        first_n(1, |h, j| {
            let mut out = default_behavior(h, j);
            let mut p: CandidateRecord = out[0].decode().expect("candidate");
            p.build_result = CheckResult::Fail;
            out[0].data = Some(val(&p));
            out
        }),
    );
    h.create(vec![]);
    let j = h.run_until(JobKind::Integrate);
    h.run_job(&j).expect("integrate");
    let b = h.board();
    let record = h.rec(&b.candidates()[0].rec.id);
    let work = val(&b.work_view());
    assert_eq!(record.data["build_result"], "fail");
    assert_eq!(work["candidates"][0]["state"], "build_failed");
    assert_eq!(work["candidates"][0]["build_command"], "make");
    assert_eq!(work["candidates"][0]["build_result"], "fail");
    assert_eq!(work["candidates"][0]["build_ran"], true);
    assert_eq!(b.findings().len(), 1);
    assert!(b.findings()[0].data.title.contains("Build failed"));
    assert_eq!(b.findings()[0].state, FindingState::Routed);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(h.board().findings()[0].state, FindingState::Resolved);
}

#[test]
fn interface_finding_reopens_design() {
    let mut h = Harness::new("interface_finding_reopens_design");
    h.on.insert(
        JobKind::Review,
        first_n(1, |_, j| {
            let f = FindingOpen {
                task_id: j.subject_id.clone(),
                phase: String::new(),
                ..finding(
                    "API shape is wrong",
                    "exporter needs a writer interface",
                    Route::Interface,
                    Severity::Blocking,
                )
            };
            vec![ch(Op::FindingOpen, &f)]
        }),
    );
    h.create(vec![]);
    let j = h.run_until(JobKind::Review);
    h.run_job(&j).expect("review");
    let b = h.board();
    let f = b.findings()[0].clone();
    assert_eq!(f.state, FindingState::Routed);
    assert_eq!(
        b.latest_baseline().expect("bl").state,
        BaselineState::Superseded
    );
    assert_eq!(h.overview().phase, Phase::Design);
    let d = h.run_until(JobKind::Design);
    let input = job_input(&d);
    assert_eq!(
        input["interface_findings"].as_array().map(Vec::len),
        Some(1),
        "input {input}"
    );
    h.run_all();
    assert_eq!(
        h.board().finding_by_id(&f.rec.id).expect("f").state,
        FindingState::Resolved
    );
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn assumption_finding_reopens_research() {
    let mut h = Harness::new("assumption_finding_reopens_research");
    h.on.insert(
        JobKind::Plan,
        first_n(1, |_, _| {
            vec![ch(
                Op::FindingOpen,
                &finding(
                    "Users want XLSX, not CSV",
                    "brief assumed CSV",
                    Route::Assumption,
                    Severity::Blocking,
                ),
            )]
        }),
    );
    h.create(vec![]);
    let j = h.run_until(JobKind::Plan);
    h.run_job(&j).expect("plan");
    let b = h.board();
    assert_eq!(b.brief().expect("brief").state, BriefState::Invalidated);
    assert_eq!(h.overview().phase, Phase::Research);
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Research);
    assert_eq!(q[0].round, 2);
    h.run_all();
    assert_eq!(h.board().findings()[0].state, FindingState::Resolved);
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn product_finding_asks_user() {
    let mut h = Harness::new("product_finding_asks_user");
    h.on.insert(
        JobKind::Design,
        first_n(1, |_, _| {
            vec![ch(
                Op::FindingOpen,
                &finding(
                    "Which delimiter?",
                    "comma or semicolon",
                    Route::Product,
                    Severity::Blocking,
                ),
            )]
        }),
    );
    h.create(vec![]);
    let d = h.run_until(JobKind::Design);
    h.run_job(&d).expect("design");
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::ProductFinding));
    assert!(qs[0].data.blocks.is_empty());
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
    assert!(h.queued().is_empty());
    let qid = qs[0].rec.id.clone();
    h.answer(
        &qid,
        Answer {
            text: "comma".into(),
            ..Default::default()
        },
    );
    let b = h.board();
    let f = &b.findings()[0];
    assert_eq!(f.state, FindingState::Resolved);
    assert!(f.data.resolution.contains("comma"));
    let q = b.question_by_id(&qid).expect("q");
    assert_eq!(
        q.data.answer.as_ref().map(|a| a.text.as_str()),
        Some("comma")
    );
    // The design job (which succeeded without progress) is re-queued.
    assert_eq!(h.job(&d.id).state, accord_core::JobState::Queued);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(h.board().decisions_view().answered_questions.len(), 1);
}

#[test]
fn failing_check_beats_approvals() {
    let mut h = Harness::new("failing_check_beats_approvals");
    h.on.insert(
        JobKind::Verify,
        Box::new(|h: &mut Harness, j: &Job| verify_changes(j, &h.crit_ids()[..1])),
    );
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    h.run_job(&v).expect("verify");
    let f = h.board().findings()[0].clone();
    h.must_user(vec![ch_id(
        Op::FindingDismiss,
        &f.rec.id,
        &Reason {
            reason: "I like it".into(),
        },
    )]);
    let cand = h.board().current_candidate().expect("candidate").clone();
    let c = approve_change(&h, &cand.rec.id, "");
    h.must_user(vec![c]);
    let b = h.board();
    assert_eq!(
        b.task_by_id(&f.data.corrective_task_id).expect("ct").state,
        TaskState::Cancelled
    );
    assert_eq!(b.readiness().0, Readiness::NotReady);
    assert_eq!(
        b.criterion_acceptance(&h.crit_ids()[0])
            .expect("acc")
            .status,
        CriterionStatus::Failed
    );
    assert_ne!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(b.findings().len(), 1, "a finding was invented");
}

#[test]
fn exception_path() {
    let mut h = Harness::new("exception_path");
    h.on.insert(JobKind::Verify, fail_first_verify(Some(Route::Code)));
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    h.run_job(&v).expect("verify");
    let f = h.board().findings()[0].clone();
    let crit = h.crit_ids()[0].clone();
    let exc = Exception {
        criteria: vec![crit],
        findings: vec![f.rec.id.clone()],
        rationale: "good enough for now".into(),
    };
    let tester = h.agent(Persona::Tester, "x", "codex");
    let req = ReportRequest {
        request_id: h.req_id(),
        objective_id: h.obj.clone(),
        changes: vec![ch(Op::ExceptionAccept, &exc)],
        ..Default::default()
    };
    want_code(h.eng.report(&tester, req), Code::Forbidden);
    let r = h.must_user(vec![ch(Op::ExceptionAccept, &exc)]);
    let exc_id = r.records[0].id.clone();
    let (st, od) = h.obj_state();
    assert_eq!(st, ObjectiveState::Completed);
    assert_eq!(od.readiness, Readiness::ReadyWithExceptions);
    assert!(h.queued().is_empty());
    h.must_user(vec![ch_id(
        Op::ExceptionRevoke,
        &exc_id,
        &Reason::default(),
    )]);
    let b = h.board();
    let f2 = b.finding_by_id(&f.rec.id).expect("f");
    assert_ne!(b.objective_state(), ObjectiveState::Completed);
    assert_eq!(f2.state, FindingState::Routed);
    assert_ne!(f2.data.corrective_task_id, f.data.corrective_task_id);
    h.run_all();
    let (st, od) = h.obj_state();
    assert_eq!(st, ObjectiveState::Completed);
    assert_eq!(od.readiness, Readiness::Ready);
}

#[test]
fn non_blocking_finding_stays_open() {
    let mut h = Harness::new("non_blocking_finding_stays_open");
    h.on.insert(
        JobKind::Review,
        Box::new(|h: &mut Harness, j: &Job| {
            let mut out = default_behavior(h, j);
            out.push(ch(
                Op::FindingOpen,
                &finding("naming nit", "rename x", Route::Code, Severity::NonBlocking),
            ));
            out
        }),
    );
    h.create(vec![]);
    h.run_all();
    let b = h.board();
    assert_eq!(b.findings().len(), 1);
    assert_eq!(b.findings()[0].state, FindingState::Open);
    assert_eq!(b.live_tasks().len(), 1, "non-blocking finding was routed");
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let fv = b.findings_view();
    assert_eq!(fv.groups.len(), 1);
    assert_eq!(fv.groups[0].state, FindingState::Open);
    assert_eq!(fv.blocking, 0);
}
