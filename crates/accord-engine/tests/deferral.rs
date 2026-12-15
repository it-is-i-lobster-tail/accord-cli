//! An attempt's partial results wait for its terminal report, tester
//! changes bind to the candidate their verify job is for, and an attempt
//! delivers one terminal result.

mod common;

use accord_core::ops::{EvidenceRecord, FindingOpen, VerifyComplete};
use accord_core::record::{CheckResult, FindingState, ObjectiveState, Route, Severity};
use accord_core::{Change, Code, Identity, JobKind, JobState, Op, Receipt, ReportRequest};
use accord_engine::OutcomeKind;
use common::*;

fn rep(
    h: &mut Harness,
    who: &Identity,
    rid: &str,
    changes: Vec<Change>,
) -> Result<Receipt, accord_core::Error> {
    let req = ReportRequest {
        request_id: rid.into(),
        objective_id: h.obj.clone(),
        changes,
        ..Default::default()
    };
    h.eng.report(who, req)
}

fn evidence(crit: &str, result: CheckResult) -> Change {
    ch(
        Op::EvidenceRecord,
        &EvidenceRecord {
            criterion_id: crit.into(),
            criterion_rev: 0,
            candidate_id: String::new(),
            environment: "default".into(),
            procedure: "run the check".into(),
            command: None,
            exit_code: None,
            result,
            details: format!("details {result}"),
            artifacts: Vec::new(),
        },
    )
}

fn complete() -> Change {
    ch(
        Op::VerifyComplete,
        &VerifyComplete {
            data: None,
            summary: "checked".into(),
        },
    )
}

fn blocking_finding(title: &str, crit: &str) -> Change {
    ch(
        Op::FindingOpen,
        &FindingOpen {
            title: title.into(),
            detail: "the check fails".into(),
            route: Route::Code,
            severity: Severity::Blocking,
            criteria: vec![crit.into()],
            task_id: String::new(),
            phase: String::new(),
        },
    )
}

fn corrective_tasks(h: &Harness) -> usize {
    h.board()
        .live_tasks()
        .iter()
        .filter(|t| !t.data.corrects_finding.is_empty())
        .count()
}

fn current_candidate(h: &Harness) -> Option<String> {
    h.board().current_candidate().map(|c| c.rec.id.clone())
}

/// While the tester's attempt runs, its failing evidence derives no finding
/// and its own blocking finding is not routed; the candidate stays current
/// and the tester records the rest. At `verify.complete` the tester's
/// finding (bound to the job's candidate) is routed, and the coordinator
/// does not open a second one for the same criterion: one failure, one
/// finding, one corrective task.
#[test]
fn partial_results_wait_for_the_terminal_report() {
    let mut h = Harness::new("partial_results_wait_for_the_terminal_report");
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    let cand = v.subject_id.clone();
    let crits = h.crit_ids();
    let c = h.claim(&v.id);

    rep(
        &mut h,
        &c.who,
        "e-1",
        vec![evidence(&crits[0], CheckResult::Fail)],
    )
    .expect("fail evidence");
    assert!(
        h.board().findings().is_empty(),
        "a finding was derived from partial evidence"
    );
    assert_eq!(corrective_tasks(&h), 0);
    assert_eq!(current_candidate(&h).as_deref(), Some(cand.as_str()));

    let r = rep(
        &mut h,
        &c.who,
        "f-1",
        vec![blocking_finding("round trip fails", &crits[0])],
    )
    .expect("finding");
    let fid = r.records[0].id.clone();
    let b = h.board();
    let f = b.finding_by_id(&fid).expect("finding");
    assert_eq!(
        f.state,
        FindingState::Open,
        "the attempt's finding was routed early"
    );
    assert_eq!(
        f.data.candidate_id, cand,
        "the tester's finding names its job's candidate"
    );
    assert_eq!(corrective_tasks(&h), 0);
    assert_eq!(current_candidate(&h).as_deref(), Some(cand.as_str()));

    rep(
        &mut h,
        &c.who,
        "e-2",
        vec![evidence(&crits[1], CheckResult::Pass)],
    )
    .expect("remaining evidence");
    rep(&mut h, &c.who, "done", vec![complete()]).expect("verify.complete");
    h.finish(&c, OutcomeKind::Succeeded, "", "");

    let b = h.board();
    assert_eq!(
        b.findings().len(),
        1,
        "one failure, one finding: {:?}",
        b.findings()
    );
    let f = b.finding_by_id(&fid).expect("finding");
    assert_eq!(f.state, FindingState::Routed);
    assert_eq!(corrective_tasks(&h), 1);
    assert_eq!(h.job(&v.id).state, JobState::Succeeded);
    let on_cand = b
        .evidence()
        .iter()
        .filter(|e| e.data.candidate_id == cand)
        .count();
    assert_eq!(on_cand, 2, "both criteria have evidence on the candidate");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

/// Without a finding from the tester, the coordinator opens exactly one
/// "Required criterion … fails" finding, at the terminal report.
#[test]
fn coordinator_finding_is_derived_at_the_terminal_report() {
    let mut h = Harness::new("coordinator_finding_is_derived_at_the_terminal_report");
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    let cand = v.subject_id.clone();
    let crits = h.crit_ids();
    let c = h.claim(&v.id);
    rep(
        &mut h,
        &c.who,
        "e-1",
        vec![evidence(&crits[0], CheckResult::Fail)],
    )
    .expect("e1");
    rep(
        &mut h,
        &c.who,
        "e-2",
        vec![evidence(&crits[1], CheckResult::Pass)],
    )
    .expect("e2");
    assert!(h.board().findings().is_empty());
    rep(&mut h, &c.who, "done", vec![complete()]).expect("complete");
    let b = h.board();
    assert_eq!(b.findings().len(), 1);
    let f = &b.findings()[0];
    assert_eq!(f.data.source, "coordinator");
    assert_eq!(f.data.criteria, vec![crits[0].clone()]);
    assert_eq!(f.data.candidate_id, cand);
    assert_eq!(f.state, FindingState::Routed);
    assert_eq!(corrective_tasks(&h), 1);
    h.finish(&c, OutcomeKind::Succeeded, "", "");
}

/// A tester's finding and the coordinator's are the same failure when they
/// name the same criterion on the same candidate, whichever report the
/// finding came in (here: together with the terminal op).
#[test]
fn tester_finding_and_coordinator_finding_are_deduplicated() {
    let mut h = Harness::new("tester_finding_and_coordinator_finding_are_deduplicated");
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    let crits = h.crit_ids();
    let c = h.claim(&v.id);
    rep(
        &mut h,
        &c.who,
        "e-1",
        vec![evidence(&crits[0], CheckResult::Fail)],
    )
    .expect("e1");
    rep(
        &mut h,
        &c.who,
        "last",
        vec![
            evidence(&crits[1], CheckResult::Pass),
            blocking_finding("check fails", &crits[0]),
            complete(),
        ],
    )
    .expect("terminal report");
    let b = h.board();
    assert_eq!(b.findings().len(), 1, "{:?}", b.findings());
    assert_ne!(b.findings()[0].data.source, "coordinator");
    assert_eq!(corrective_tasks(&h), 1);
    h.finish(&c, OutcomeKind::Succeeded, "", "");
}

/// An attempt that ends without a terminal report and whose job fails for
/// good has its partial results processed at once: the failing evidence
/// stays recorded and is routed.
#[test]
fn partial_results_are_processed_when_the_job_fails() {
    let mut h = Harness::new("partial_results_are_processed_when_the_job_fails");
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    let crits = h.crit_ids();
    let c = h.claim(&v.id);
    let r = rep(
        &mut h,
        &c.who,
        "e-1",
        vec![evidence(&crits[0], CheckResult::Fail)],
    )
    .expect("e1");
    let ev = r.records[0].id.clone();
    assert!(h.board().findings().is_empty());
    h.finish(&c, OutcomeKind::Failed, "crashed", "");
    assert_eq!(h.job(&v.id).state, JobState::Failed);
    let b = h.board();
    assert!(
        b.evidence_by_id(&ev).is_some(),
        "evidence is immutable fact"
    );
    assert_eq!(b.findings().len(), 1);
    assert_eq!(b.findings()[0].state, FindingState::Routed);
    assert_eq!(corrective_tasks(&h), 1);
}

/// An attempt that ends without a terminal report and is retried keeps its
/// partial results deferred, so they cannot make the retry impossible: the
/// verify job stays queued, its input lists only the criteria still lacking
/// current evidence, and the retry's terminal report processes everything.
#[test]
fn retried_tester_covers_only_the_rest() {
    let mut h = Harness::new("retried_tester_covers_only_the_rest");
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    let cand = v.subject_id.clone();
    let crits = h.crit_ids();
    let c = h.claim(&v.id);
    rep(
        &mut h,
        &c.who,
        "e-1",
        vec![evidence(&crits[0], CheckResult::Fail)],
    )
    .expect("e1");
    rep(
        &mut h,
        &c.who,
        "f-1",
        vec![blocking_finding("check fails", &crits[0])],
    )
    .expect("f1");
    h.finish(&c, OutcomeKind::Retry, "you did not submit a result", "");

    let j = h.job(&v.id);
    assert_eq!(j.state, JobState::Queued, "the retry must stay possible");
    assert_eq!(
        job_input(&j)["criteria"],
        serde_json::json!([crits[1].clone()])
    );
    assert_eq!(h.board().findings()[0].state, FindingState::Open);
    assert_eq!(corrective_tasks(&h), 0);
    assert_eq!(current_candidate(&h).as_deref(), Some(cand.as_str()));
    assert_eq!(
        h.queued()
            .iter()
            .filter(|q| q.kind == JobKind::Verify)
            .count(),
        1
    );

    let c2 = h.claim(&v.id);
    rep(
        &mut h,
        &c2.who,
        "e-2",
        vec![evidence(&crits[1], CheckResult::Pass)],
    )
    .expect("e2");
    rep(&mut h, &c2.who, "done", vec![complete()]).expect("the retry completes with the rest");
    h.finish(&c2, OutcomeKind::Succeeded, "", "");
    let b = h.board();
    assert_eq!(b.findings().len(), 1);
    assert_eq!(b.findings()[0].state, FindingState::Routed);
    assert_eq!(corrective_tasks(&h), 1);
    assert_eq!(h.job(&v.id).state, JobState::Succeeded);
}

/// Readiness reached by a tester's partial evidence does not complete the
/// objective while that attempt is still in flight: completion waits for
/// its terminal report, so a later failing report keeps it active.
#[test]
fn completion_waits_for_the_verify_attempt_in_flight() {
    let mut h = Harness::new("completion_waits_for_the_verify_attempt_in_flight");
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    let crits = h.crit_ids();
    let c = h.claim(&v.id);
    for (i, crit) in crits.iter().enumerate() {
        rep(
            &mut h,
            &c.who,
            &format!("e-{i}"),
            vec![evidence(crit, CheckResult::Pass)],
        )
        .expect("pass evidence");
    }
    let b = h.board();
    assert_eq!(b.readiness().0, accord_core::record::Readiness::NotReady);
    let (st, _) = h.obj_state();
    assert_eq!(st, ObjectiveState::Active, "completed mid-verification");
    assert_eq!(h.job(&v.id).state, JobState::Running);
    // The terminal report releases completion.
    rep(&mut h, &c.who, "done", vec![complete()]).expect("verify.complete");
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

/// A final report is mandatory even with complete evidence.
#[test]
fn missing_verification_report_retries_without_repeating_evidence() {
    let mut h = Harness::new("missing_verification_report");
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    let crits = h.crit_ids();
    let c = h.claim(&v.id);
    for (i, crit) in crits.iter().enumerate() {
        rep(
            &mut h,
            &c.who,
            &format!("e-{i}"),
            vec![evidence(crit, CheckResult::Pass)],
        )
        .expect("pass evidence");
    }
    assert_eq!(h.obj_state().0, ObjectiveState::Active);
    h.finish(&c, OutcomeKind::Retry, "you did not submit a result", "");
    assert_ne!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(h.job(&v.id).state, JobState::Queued);
    assert_eq!(job_input(&h.job(&v.id))["criteria"], serde_json::json!([]));
    let retry = h.claim(&v.id);
    rep(&mut h, &retry.who, "retry-complete", vec![complete()]).unwrap();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

/// Crash recovery converges: an abandoned attempt's partial results are
/// processed by the resumed attempt's terminal report, or as soon as the
/// job is no longer wanted.
#[test]
fn abandoned_attempt_partial_results_converge() {
    let mut h = Harness::new("abandoned_attempt_partial_results_converge");
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    let crits = h.crit_ids();
    let c = h.claim(&v.id);
    rep(
        &mut h,
        &c.who,
        "e-1",
        vec![evidence(&crits[0], CheckResult::Fail)],
    )
    .expect("e1");
    rep(
        &mut h,
        &c.who,
        "e-2",
        vec![evidence(&crits[1], CheckResult::Pass)],
    )
    .expect("e2");
    h.finish(&c, OutcomeKind::Abandoned, "service restarted", "");
    // Complete the report before routing deferred failures.
    assert_eq!(h.job(&v.id).state, JobState::Queued);
    let retry = h.claim(&v.id);
    rep(&mut h, &retry.who, "retry-complete", vec![complete()]).unwrap();
    h.finish(&retry, OutcomeKind::Succeeded, "", "");
    let b = h.board();
    assert_eq!(b.findings().len(), 1);
    assert_eq!(b.findings()[0].state, FindingState::Routed);
    assert_eq!(corrective_tasks(&h), 1);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

/// One attempt's deferral holds back only that attempt's records: a user's
/// blocking finding is routed at once, and the tester, bound to its job's
/// candidate, still finishes although that candidate is no longer current.
/// Another objective progresses normally meanwhile.
#[test]
fn deferral_does_not_affect_other_records_or_objectives() {
    let mut h = Harness::new("deferral_does_not_affect_other_records_or_objectives");
    h.create(vec![]);
    let obj1 = h.obj.clone();
    let v = h.run_until(JobKind::Verify);
    let cand = v.subject_id.clone();
    let crits = h.crit_ids();
    let c = h.claim(&v.id);
    rep(
        &mut h,
        &c.who,
        "t-f",
        vec![blocking_finding("tester: fails", &crits[0])],
    )
    .expect("tester finding");
    rep(
        &mut h,
        &c.who,
        "t-e1",
        vec![evidence(&crits[0], CheckResult::Fail)],
    )
    .expect("e1");

    // Another objective runs to completion meanwhile.
    h.create(vec![]);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    h.obj = obj1;

    // The user's own blocking finding is routed at once.
    h.must_user(vec![blocking_finding("user: fails", &crits[1])]);
    let b = h.board();
    let uf = b
        .findings()
        .iter()
        .find(|f| f.data.title == "user: fails")
        .expect("user finding")
        .rec
        .id
        .clone();
    assert_eq!(
        b.finding_by_id(&uf).expect("uf").state,
        FindingState::Routed
    );
    let tf = b
        .findings()
        .iter()
        .find(|f| f.data.title == "tester: fails")
        .expect("tester finding")
        .clone();
    assert_eq!(
        tf.state,
        FindingState::Open,
        "the tester's finding waits for its terminal report"
    );
    assert_eq!(corrective_tasks(&h), 1);
    assert_ne!(current_candidate(&h).as_deref(), Some(cand.as_str()));

    // The tester's evidence and completion still bind to its candidate.
    let r = rep(
        &mut h,
        &c.who,
        "t-e2",
        vec![evidence(&crits[1], CheckResult::Pass)],
    )
    .expect("e2 on its candidate");
    let ev = h
        .board()
        .evidence_by_id(&r.records[0].id)
        .expect("ev")
        .clone();
    assert_eq!(ev.data.candidate_id, cand);
    rep(&mut h, &c.who, "t-done", vec![complete()]).expect("complete on its candidate");
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    let b = h.board();
    assert_eq!(
        b.finding_by_id(&tf.rec.id).expect("tf").state,
        FindingState::Routed
    );
    // The coordinator adds nothing: criterion 0 is named by the tester's
    // finding, criterion 1 passed.
    assert_eq!(b.findings().len(), 2);
    assert_eq!(corrective_tasks(&h), 2);
}

/// After the terminal report, any further report of the attempt is refused
/// with `gate` whatever its ops; an exact replay still returns the receipt.
#[test]
fn one_terminal_result_per_attempt() {
    let mut h = Harness::new("one_terminal_result_per_attempt");
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    let crits = h.crit_ids();
    let c = h.claim(&v.id);
    // Evidence before verify.complete is fine.
    let e1 = evidence(&crits[0], CheckResult::Pass);
    let r1 = rep(&mut h, &c.who, "e-1", vec![e1.clone()]).expect("e1");
    let done = rep(
        &mut h,
        &c.who,
        "done",
        vec![evidence(&crits[1], CheckResult::Pass), complete()],
    )
    .expect("complete");
    let seq = h.max_seq();
    for (rid, changes) in [
        ("late-ev", vec![evidence(&crits[1], CheckResult::Fail)]),
        ("late-done", vec![complete()]),
        ("late-finding", vec![blocking_finding("late", &crits[0])]),
    ] {
        let e = want_code(rep(&mut h, &c.who, rid, changes), Code::Gate);
        assert!(e.message.contains("already complete"), "{}", e.message);
    }
    assert_eq!(h.max_seq(), seq, "a refused report wrote something");
    // Exact replays of earlier requests still return their receipts.
    let again = rep(
        &mut h,
        &c.who,
        "done",
        vec![evidence(&crits[1], CheckResult::Pass), complete()],
    )
    .expect("replay");
    assert!(again.replayed);
    assert_eq!(again.records, done.records);
    let again = rep(&mut h, &c.who, "e-1", vec![e1]).expect("replay e1");
    assert!(again.replayed);
    assert_eq!(again.records, r1.records);
    h.finish(&c, OutcomeKind::Succeeded, "", "");
}

/// A design attempt's section changes are companions of its baseline in the
/// same report; after that report the attempt is done.
#[test]
fn design_single_report_then_done() {
    let mut h = Harness::new("design_single_report_then_done");
    h.create(vec![]);
    let d = h.run_until(JobKind::Design);
    let c = h.claim(&d.id);
    let changes = default_behavior(&mut h, &d);
    assert!(changes.iter().any(|x| x.op == Op::SectionPut));
    rep(&mut h, &c.who, "design", changes).expect("single-report design");
    let late = ch(
        Op::SectionPut,
        &accord_core::ops::SectionPut {
            key: "extra".into(),
            title: "Extra".into(),
            body: "b".into(),
        },
    );
    want_code(rep(&mut h, &c.who, "late", vec![late]), Code::Gate);
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn stale_reviewer_cannot_approve_the_replacement_commit() {
    let mut h = Harness::new("review_replacement");
    h.create(vec![]);
    let first = h.run_until(JobKind::Review);
    let stale = h.claim(&first.id);
    let old = h.task_data(&first.subject_id).candidate_commit;
    h.must_user(vec![challenge_change(
        &h,
        &first.subject_id,
        &old,
        "rework this",
    )]);
    let next = h.run_until(JobKind::Review);
    assert_eq!(next.subject_id, first.subject_id);
    assert_ne!(next.subject_rev, first.subject_rev);
    assert_ne!(h.task_data(&first.subject_id).candidate_commit, old);
    let forged = default_behavior(&mut h, &next);
    let err = rep(&mut h, &stale.who, "stale-review", forged).unwrap_err();
    assert!(
        matches!(err.code, Code::Gate | Code::Unauthorized),
        "{err:?}"
    );
    h.run_job(&next).unwrap();
}

#[test]
fn optional_checks_still_require_a_final_report() {
    let mut h = Harness::new("verify_optional_only");
    h.create(vec![crit("Optional CSV check", false)]);
    let job = h.run_until(JobKind::Verify);
    let worker = h.claim(&job.id);
    assert_eq!(
        h.board().readiness().0,
        accord_core::record::Readiness::NotReady
    );
    let receipt = rep(&mut h, &worker.who, "final", vec![complete()]).unwrap();
    assert!(receipt.accepted);
    assert!(
        rep(&mut h, &worker.who, "final", vec![complete()])
            .unwrap()
            .replayed
    );
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn tester_without_questions_explains_a_missing_prerequisite_with_a_finding() {
    let mut h = Harness::new("verify_no_questions");
    h.add_full_variant("noquestions", |yaml| {
        yaml.replace(
            "    kind: verify\n",
            "    kind: verify\n    questions: forbidden\n",
        )
    });
    h.create_with(vec![], Some("noquestions"), None, None)
        .unwrap();
    let job = h.run_until(JobKind::Verify);
    let worker = h.claim(&job.id);
    let ops = h.eng.allowed_ops(&worker.who);
    assert!(!ops.contains(&Op::QuestionAsk));
    let guidance = accord_core::worker_tools::verification_guidance(ops.contains(&Op::QuestionAsk));
    assert!(!guidance.contains("accord_ask_question"));
    assert!(guidance.contains("accord_report_finding"));
    let ids = h.crit_ids();
    let checks = vec![evidence(&ids[0], CheckResult::Pass), complete()];
    want_code(rep(&mut h, &worker.who, "summary-only", checks), Code::Gate);
    rep(
        &mut h,
        &worker.who,
        "missing-prerequisite",
        vec![
            evidence(&ids[0], CheckResult::Pass),
            blocking_finding("Sample file missing", &ids[1]),
            complete(),
        ],
    )
    .unwrap();
    assert!(h.board().evidence_for(&ids[1]).is_empty());
}

#[test]
fn stale_criterion_rejects_both_evidence_and_final_report() {
    let mut h = Harness::new("stale_checks");
    h.create(vec![]);
    let job = h.run_until(JobKind::Verify);
    let worker = h.claim(&job.id);
    let id = h.crit_ids()[0].clone();
    h.must_user(vec![ch_id(
        Op::CriterionUpdate,
        &id,
        &crit("new acceptance condition", true),
    )]);
    for (rid, change) in [
        ("old-pass", evidence(&id, CheckResult::Pass)),
        ("old-final", complete()),
    ] {
        let err = rep(&mut h, &worker.who, rid, vec![change]).unwrap_err();
        assert!(
            matches!(err.code, Code::Unauthorized | Code::Gate),
            "{err:?}"
        );
    }
    assert_ne!(h.obj_state().0, ObjectiveState::Completed);
}
