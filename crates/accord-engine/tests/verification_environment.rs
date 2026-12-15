//! Independent regressions for verification environment currency.

mod common;

use accord_core::record::ObjectiveState;
use accord_core::{JobKind, Kind, Op};
use accord_engine::OutcomeKind;
use common::{Harness, ch, job_input, verify_changes};

#[test]
fn changed_setup_under_same_name_retires_running_verification() {
    let mut h = Harness::new("change_verification_setup");
    h.create_with(vec![], Some("standard"), None, None).unwrap();
    let old = h.run_until(JobKind::Verify);
    let old_claim = h.claim(&old.id);
    let mut old_results = verify_changes(&old, &[]);
    let old_done = old_results.pop().unwrap();
    h.report_as(&old_claim.who, old_results).unwrap();

    h.cfg
        .verification_envs
        .get_mut("default")
        .unwrap()
        .setup
        .push("true".into());
    h.reopen();
    assert!(h.report_as(&old_claim.who, vec![old_done]).is_err());
    h.user(vec![ch(
        Op::ObjectiveUpdate,
        &serde_json::json!({
            "title": "Verify with updated setup"
        }),
    )])
    .unwrap();

    let fresh = h.run_until(JobKind::Verify);
    assert_ne!(old.id, fresh.id);
    assert_eq!(
        job_input(&fresh)["environment"],
        job_input(&old)["environment"]
    );
    let claim = h.claim(&fresh.id);
    let mut results = verify_changes(&fresh, &[]);
    let done = results.last().unwrap().clone();

    let start = h
        .eng
        .worker_checkin(&claim.who, |_| &[Kind::Evidence])
        .unwrap();
    assert_eq!(
        job_input(&start.job)["criteria"],
        job_input(&old)["criteria"]
    );
    assert!(
        start.records.is_empty(),
        "retired evidence must stay out of check-in"
    );
    assert_ne!(h.obj_state().0, ObjectiveState::Completed);
    assert!(h.report_as(&claim.who, vec![done]).is_err());
    h.report_as(&claim.who, vec![results.remove(0)]).unwrap();
    let partial = h
        .eng
        .worker_checkin(&claim.who, |_| &[Kind::Evidence])
        .unwrap();
    assert_eq!(partial.records.len(), 1);
    assert_eq!(
        job_input(&partial.job)["criteria"],
        serde_json::json!([h.crit_ids()[1]])
    );
    assert_eq!(
        job_input(&partial.job)["verification_handoff"],
        job_input(&fresh)["verification_handoff"]
    );
    h.report_as(&claim.who, results).unwrap();
    h.finish(&claim, OutcomeKind::Succeeded, "", "");
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}
