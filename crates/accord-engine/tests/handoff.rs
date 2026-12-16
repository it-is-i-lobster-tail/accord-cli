//! Implementation and review share a versioned set of references. Running
//! jobs keep the original pins, including across restart and late guidance.
mod common;

use accord_core::{Code, Job, JobKind, Op};
use common::*;
use serde_json::{Value, json};

fn pair(name: &str) -> (Harness, Job) {
    let mut h = Harness::new(name);
    h.add_plan(
        "pair",
        "version: 1
name: pair
acceptance: user
agents:
  author: {profile: claude}
  checker: {profile: codex}
kinds:
  notes: {produces: document, instructions: Write a short document.}
phases:
  - {id: skipped, kind: notes, agent: author, optional: true}
  - id: notes
    kind: notes
    agent: author
    outputs:
      owner: {type: str, required: false}
  - id: implement
    kind: implement
    agent: author
    check:
      agent: checker
      inputs: [notes.body]
",
    );
    h.create_with(vec![], Some("pair"), None, Some(vec!["skipped".into()]))
        .unwrap();
    h.on.insert(JobKind::Custom,Box::new(|_,_| vec![ch(Op::OutputSubmit, &json!({
        "title":"Context", "summary":"Read this first", "body":"long document".repeat(1024)
    }))]));
    let imp = h.run_until(JobKind::Implement);
    (h, imp)
}

fn review(name: &str) -> (Harness, Job) {
    let (mut h, imp) = pair(name);
    h.run_job(&imp).unwrap();
    let review = h.run_until(JobKind::Review);
    (h, review)
}

fn revise(h: &Harness, id: &str, data: Option<&Value>) {
    h.eng
        .exec(|tx| {
            tx.update_record(id, None, "", data, "fixture", "concurrent-edit")?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn captured_paths_differ_by_role_and_survive_restart() {
    let (mut h, imp) = pair("capture");
    let manifest = job_input(&imp)["task_handoff"].clone();
    assert_eq!(manifest["version"], 1);
    assert_eq!(manifest["role"], "implement");
    assert_eq!(manifest["phase"], "implement");
    assert_eq!(manifest["task"]["source"], job_input(&imp)["task"]);
    assert!(!manifest.to_string().contains("long document"));
    let omitted = manifest["omissions"].as_array().unwrap();
    assert!(omitted.iter().any(|o| o["path"] == "inputs.skipped"
        && o["reason"] == "phase skipped"
        && o["required"] == false));
    assert!(omitted.iter().any(|o| o["path"] == "inputs.notes.owner"
        && o["reason"] == "optional field omitted"
        && o["required"] == false));
    let before = h.board().task_handoff(&imp).unwrap();
    assert!(before.changes.is_empty());
    assert_eq!(before.inputs.value["notes"]["summary"], "Read this first");
    h.run_job(&imp).unwrap();
    let job = h.run_until(JobKind::Review);
    let captured = job_input(&job)["task_handoff"].clone();
    assert_eq!(captured["role"], "review");
    assert_eq!(captured["task"]["head"], job_input(&job)["commit"]);
    assert_eq!(captured["task"]["base"], "base0");
    let output = h.board().output_for_phase("notes").unwrap().rec.to_ref();
    assert_eq!(
        captured["inputs"],
        json!([{"path":"inputs.notes.body","field":"body","source":output}])
    );
    h.reopen();
    let checked = h.board().task_handoff(&h.job(&job.id)).unwrap();
    assert_eq!(checked.snapshot, captured);
    assert!(checked.changes.is_empty());
    assert!(!checked.legacy);
    assert_eq!(
        checked.inputs.value["notes"],
        json!({"body":"long document".repeat(1024)})
    );
    h.run_job(&job).unwrap();
}

#[test]
fn changed_upstream_source_cannot_receive_a_stale_verdict() {
    let (mut h, job) = review("stale_source");
    let claim = h.claim(&job.id);
    let output = h.board().output_for_phase("notes").unwrap().rec.clone();
    let mut data = output.data;
    data["body"] = json!("replacement");
    revise(&h, &output.id, Some(&data));
    let handoff = h.board().task_handoff(&job).unwrap();
    assert_eq!(handoff.snapshot, job_input(&job)["task_handoff"]);
    assert!(handoff.changes.iter().any(|s| s == "inputs.notes.body"));
    assert!(handoff.inputs.value["notes"].get("body").is_none());
    let verdict = approve_change(
        &h,
        &job.subject_id,
        &h.task_data(&job.subject_id).candidate_commit,
    );
    let e = h.report_as(&claim.who, vec![verdict]).unwrap_err();
    assert_eq!(e.code, Code::Gate);
    assert!(e.message.contains("inputs.notes.body"));
    h.finish(
        &claim,
        accord_engine::OutcomeKind::Rejected,
        &e.message,
        "gate",
    );
    let next = h.job(&job.id);
    let fresh = h.board().task_handoff(&next).unwrap();
    assert!(fresh.changes.is_empty(), "{:?}", fresh.changes);
    assert_eq!(fresh.inputs.value["notes"]["body"], "replacement");
    assert_eq!(fresh.snapshot["inputs"][0]["source"]["rev"], output.rev + 1);
    h.run_job(&next).unwrap();
}

#[test]
fn changed_commit_is_visible_and_stale_review_fails() {
    let (mut h, job) = review("changed_commit");
    let claim = h.claim(&job.id);
    let mut data = h.rec(&job.subject_id).data;
    data["candidate_commit"] = json!("new-head");
    revise(&h, &job.subject_id, Some(&data));
    let handoff = h.board().task_handoff(&job).unwrap();
    assert_eq!(handoff.snapshot["task"]["head"], job_input(&job)["commit"]);
    assert!(handoff.changes.iter().any(|s| s == "task.head"));
    let verdict = approve_change(&h, &job.subject_id, "new-head");
    want_code(h.report_as(&claim.who, vec![verdict]), Code::Gate);
}

#[test]
fn legacy_review_resumes_but_unknown_versions_are_not_legacy() {
    let (mut h, mut job) = review("legacy_review");
    job.input.as_mut().unwrap()["task_handoff"]["version"] = json!(2);
    let unknown = h.board().task_handoff(&job).unwrap();
    assert!(!unknown.legacy);
    assert!(unknown.changes.iter().any(|s| s == "version"));
    job.input
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("task_handoff");
    h.store.write(|tx| tx.update_job(&job)).unwrap();
    h.reopen();
    let job = h.job(&job.id);
    let old = h.board().task_handoff(&job).unwrap();
    assert!(old.legacy);
    assert!(old.changes.is_empty());
    assert_eq!(old.snapshot["task"]["source"], job_input(&job)["task"]);
    assert_eq!(old.snapshot["task"]["head"], job_input(&job)["commit"]);
    h.run_job(&job).unwrap();
}

#[test]
fn revalidate_only_the_assigned_submission_in_the_shared_record() {
    let (mut h, job) = review("task_data");
    let published = h.board().published_for("implement").unwrap().rec.clone();
    let mut data = published.data;
    data["submitted"]["another-task"] = json!({"extra":"sibling value"});
    revise(&h, &published.id, Some(&data));
    assert!(h.board().task_handoff(&job).unwrap().changes.is_empty());
    let claim = h.claim(&job.id);
    data["submitted"][&job.subject_id] = json!({"extra":"changed"});
    revise(&h, &published.id, Some(&data));
    let handoff = h.board().task_handoff(&job).unwrap();
    assert!(handoff.changes.iter().any(|s| s == "task.data_hash"));
    let verdict = approve_change(
        &h,
        &job.subject_id,
        &h.task_data(&job.subject_id).candidate_commit,
    );
    want_code(h.report_as(&claim.who, vec![verdict]), Code::Gate);
}

#[test]
fn serving_the_same_commit_after_a_criterion_edit_needs_fresh_review() {
    let (mut h, job) = review("edit_criterion");
    let claim = h.claim(&job.id);
    let id = h.crit_ids()[0].clone();
    let pinned = job_input(&job)["task_handoff"]["criteria"].clone();
    let mut data = h.rec(&id).data;
    data["text"] = json!("revised criterion");
    revise(&h, &id, Some(&data));
    let handoff = h.board().task_handoff(&job).unwrap();
    assert!(handoff.changes.iter().any(|s| s == "criteria"), "{pinned}");
    assert_eq!(handoff.snapshot["criteria"], pinned);
    let verdict = approve_change(
        &h,
        &job.subject_id,
        &h.task_data(&job.subject_id).candidate_commit,
    );
    let error = h.report_as(&claim.who, vec![verdict]).unwrap_err();
    assert_eq!(error.code, Code::Gate);
    assert!(error.message.contains("criteria"));
}
