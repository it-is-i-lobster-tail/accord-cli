//! A checkout must never hold the shared SQLite writer while inspecting a report.

mod common;

use accord_core::{
    Code, FixedInspector, IntegrationOutcome, IntegrationRequest, JobKind, ObservedCommit,
    ReportRequest, Result, WorkspaceInspector, WorkspaceRef,
};
use common::*;
use serde_json::json;
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

#[derive(Default)]
struct Inspector {
    diff_unavailable: bool,
    pause: Option<(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>)>,
    batches: AtomicUsize,
    files: AtomicUsize,
    diffs: AtomicUsize,
    integrations: AtomicUsize,
}

impl WorkspaceInspector for Inspector {
    fn observe_task(&self, _: &Path, _: &str, _: &str) -> Result<ObservedCommit> {
        Ok(ObservedCommit {
            base: "observed-base".into(),
            head: "observed-head".into(),
            branch: "temp".into(),
        })
    }

    fn observe_integration(&self, _: &Path, _: &str) -> Result<ObservedCommit> {
        unreachable!()
    }

    fn integrate(&self, req: &IntegrationRequest) -> Result<IntegrationOutcome> {
        self.integrations.fetch_add(1, Ordering::SeqCst);
        FixedInspector::new().integrate(req)
    }

    fn commits_exist(&self, _: &str, commits: &[String]) -> Result<Vec<Option<bool>>> {
        self.batches.fetch_add(1, Ordering::SeqCst);
        assert_eq!(commits.len(), 128);
        Ok(vec![Some(true); commits.len()])
    }

    fn file_exists(&self, _: &WorkspaceRef, file: &str) -> Result<Option<bool>> {
        assert_eq!(file, "src/main.rs");
        self.files.fetch_add(1, Ordering::SeqCst);
        Ok(Some(true))
    }

    fn changed_files(&self, _: &str, base: &str, head: &str) -> Result<Option<Vec<String>>> {
        assert_eq!((base, head), ("observed-base", "observed-head"));
        self.diffs.fetch_add(1, Ordering::SeqCst);
        if self.diff_unavailable {
            return Ok(None);
        }
        if let Some((entered, resume)) = &self.pause {
            entered.send(()).unwrap();
            resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .expect("writer blocked while inspecting the checkout");
        }
        Ok(Some(vec!["src/main.rs".into()]))
    }
}

#[test]
fn each_submission_replaces_the_file_snapshot_even_when_unavailable() {
    let mut h = Harness::new("inspection_files");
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
    h.inspector.set_changed_files("c0001", &[" old\nfile\t"]);
    let task = h.run_until(JobKind::Implement).subject_id;
    for (head, files) in [
        ("c0001", json!([" old\nfile\t"])),
        ("observed-head", json!(null)),
        ("c0003", json!([])),
    ] {
        if head == "observed-head" {
            h.eng.set_inspector(Some(Arc::new(Inspector {
                diff_unavailable: true,
                ..Default::default()
            })));
        } else {
            h.eng.set_inspector(Some(h.inspector.clone()));
        }
        h.run_all();
        let b = h.board();
        let source = b.plan().unwrap().phase_by_id("implement").unwrap();
        let published = b.phase_published(source);
        let fields = &published["tasks"][&task];
        assert_eq!(fields["head"], head);
        assert_eq!(fields.get("files"), Some(&files));
        let snapshot = &b.published_for("implement").unwrap().data.service[&task];
        assert_eq!(snapshot["head"], fields["head"]);
        assert_eq!(snapshot["base"], fields["base"]);
        if head != "c0003" {
            let q = h.open_questions().remove(0);
            h.answer(
                &q.rec.id,
                accord_core::record::Answer {
                    option_key: "reject".into(),
                    text: "Revise".into(),
                    ..Default::default()
                },
            );
        }
    }
}

#[test]
fn diff_releases_writer_and_rejects_a_changed_task() {
    let mut h = Harness::new("inspection_writer");
    h.create_with(vec![], Some("quick"), None, None).unwrap();
    let other = h.run_until(JobKind::Implement);
    let attempt = h.claim(&other.id).attempt;
    h.create_with(vec![], Some("quick"), None, None).unwrap();
    let job = h.run_until(JobKind::Implement);
    let worker = h.claim(&job.id);
    let (entered, wait) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    h.eng.set_inspector(Some(Arc::new(Inspector {
        pause: Some((entered, Mutex::new(paused))),
        ..Default::default()
    })));
    let request = ReportRequest {
        request_id: worker.attempt.request_id,
        objective_id: h.obj.clone(),
        changes: default_behavior(&mut h, &job),
        ..Default::default()
    };
    let engine = h.eng.clone();
    let report = std::thread::spawn(move || engine.report(&worker.who, request));
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    let until = attempt.lease_expires_at + time::Duration::minutes(1);
    h.eng
        .exec(|tx| {
            tx.renew_lease(&attempt.id, &attempt.owner, until)?;
            assert_eq!(tx.get_attempt(&attempt.id)?.lease_expires_at, until);
            tx.update_record(&job.subject_id, None, "", None, "user", "concurrent")?;
            Ok(())
        })
        .unwrap();
    resume.send(()).unwrap();
    want_code(report.join().unwrap(), Code::Conflict);
    assert!(h.task_data(&job.subject_id).candidate_commit.is_empty());
}

#[test]
fn one_commit_batch_and_one_diff_survive_staged_integration() {
    let mut h = Harness::new("inspection_batch");
    h.add_plan(
        "batched",
        "version: 1
name: batched
acceptance: user
agents:
  impl: {profile: claude}
phases:
  - id: implement
    kind: implement
    agent: impl
    outputs:
      entry: {type: file-path, exists: true}
      shas: {type: list, of: commit}
",
    );
    h.create_with(vec![], Some("batched"), None, None).unwrap();
    let job = h.run_until(JobKind::Implement);
    let worker = h.claim(&job.id);
    let inspector = Arc::new(Inspector::default());
    h.eng.set_inspector(Some(inspector.clone()));
    let mut changes = default_behavior(&mut h, &job);
    let shas: Vec<_> = (0..128).map(|n| format!("{n:040x}")).collect();
    changes[0].data.as_mut().unwrap()["data"] = json!({"entry":"src/main.rs", "shas":shas});
    h.report_as(&worker.who, changes).unwrap();
    assert_eq!(inspector.integrations.load(Ordering::SeqCst), 1);
    assert_eq!(inspector.diffs.load(Ordering::SeqCst), 1);
    assert_eq!(inspector.batches.load(Ordering::SeqCst), 1);
    assert_eq!(inspector.files.load(Ordering::SeqCst), 1);
}
