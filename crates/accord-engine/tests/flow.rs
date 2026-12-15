//! Whole objectives through the workflow, stage by stage.

mod common;

use accord_board::CriterionStatus;
use accord_core::ops::PlanTask;
use accord_core::record::{ObjectiveState, Phase, Readiness, TaskState};
use accord_core::{JobKind, JobState};
use common::*;

// Milestone 2/3: the full happy path with two dependent tasks.
#[test]
fn happy_path() {
    let mut h = Harness::new("happy_path");
    h.plan_fn = Some(|h| {
        let ids = h.crit_ids();
        vec![
            PlanTask {
                key: "core".into(),
                title: "Core export".into(),
                description: "d".into(),
                criteria: ids[..1].to_vec(),
                deps: vec![],
                tests: "go test".into(),
            },
            PlanTask {
                key: "tests".into(),
                title: "Export tests".into(),
                description: "d".into(),
                criteria: ids[1..].to_vec(),
                deps: vec!["core".into()],
                tests: "go test".into(),
            },
        ]
    });
    h.create(vec![]);
    assert_eq!(h.queued_kinds(), vec!["research"]);
    let mut phases = vec![h.overview().phase];
    let mut saw_dep_wait = false;
    for _ in 0..100 {
        let q = h.queued();
        let Some(j) = q.first().cloned() else { break };
        if j.kind == JobKind::Implement {
            let b = h.board();
            let tk = b.task_by_id(&j.subject_id).expect("task").clone();
            for d in &tk.data.deps {
                let dt = b.task_by_id(d).expect("dep");
                assert!(
                    b.task_approved(dt),
                    "task {} started before its dependency {d} was approved",
                    j.subject_id
                );
            }
            if tk.rec.key == "core" {
                for x in b.tasks() {
                    if x.rec.key == "tests" && x.state == TaskState::Pending {
                        saw_dep_wait = true;
                    }
                }
            }
        }
        if let Err(e) = h.run_job(&j) {
            panic!("{} rejected: {e:?}", j.kind);
        }
        let ov = h.overview();
        if *phases.last().expect("phase") != ov.stored_phase {
            phases.push(ov.stored_phase);
        }
        assert_eq!(ov.phase, ov.stored_phase, "stored phase != derived");
    }
    assert!(saw_dep_wait, "dependent task was not observed waiting");
    assert_eq!(
        phases,
        vec![
            Phase::Research,
            Phase::Design,
            Phase::Planning,
            Phase::Implementation,
            Phase::Integration,
            Phase::Verification,
            Phase::Done
        ]
    );
    use JobKind::*;
    assert_eq!(
        h.ran,
        vec![
            Research, Design, Challenge, Plan, PlanCheck, Implement, Review, Implement, Review,
            Integrate, Verify
        ]
    );
    let ov = h.overview();
    assert_eq!(ov.state, ObjectiveState::Completed);
    assert_eq!(ov.readiness, Readiness::Ready);
    assert_eq!(ov.phase, Phase::Done);
    let acc = h.acceptance();
    for c in &acc.criteria {
        assert_eq!(c.status.status, CriterionStatus::Satisfied);
    }
    assert!(acc.gaps.is_empty(), "gaps {:?}", acc.gaps);
    for tk in h.board().tasks() {
        assert_eq!(tk.data.base_commit, "base0");
        assert!(tk.data.branch.starts_with("accord/"));
    }
    for j in h.jobs_in(None) {
        assert_eq!(j.state, JobState::Succeeded, "job {} ({})", j.id, j.kind);
    }
}

#[test]
fn large_task_batches_queue_once_when_ready() {
    fn check<const N: usize>() {
        let mut h = Harness::new(&format!("large_task_batch_{N}"));
        h.plan_fn = Some(|h| {
            let criteria = h.crit_ids();
            (0..=N)
                .map(|i| PlanTask {
                    key: format!("task-{i}"),
                    title: format!("Task {i}"),
                    description: "d".into(),
                    criteria: criteria.clone(),
                    deps: if i == N {
                        vec!["task-0".into()]
                    } else {
                        vec![]
                    },
                    tests: "go test".into(),
                })
                .collect()
        });
        h.create(vec![]);
        let check = h.run_until(JobKind::PlanCheck);
        h.run_job(&check).unwrap();
        let b = h.board();
        let tasks = b.tasks();
        let dependent = tasks
            .iter()
            .find(|t| t.rec.key == format!("task-{N}"))
            .unwrap();
        assert_eq!(dependent.state, TaskState::Pending);
        let jobs = h.queued();
        assert_eq!(jobs.len(), N);
        for task in tasks.iter().filter(|t| t.rec.id != dependent.rec.id) {
            assert_eq!(task.state, TaskState::Implementing);
            assert_eq!(
                jobs.iter()
                    .filter(|j| j.kind == JobKind::Implement && j.subject_id == task.rec.id)
                    .count(),
                1
            );
        }
        let root = jobs
            .iter()
            .find(|j| j.subject_id == dependent.data.deps[0])
            .unwrap();
        h.run_job(root).unwrap();
        let review = h
            .queued()
            .into_iter()
            .find(|j| j.kind == JobKind::Review && j.subject_id == root.subject_id)
            .unwrap();
        h.run_job(&review).unwrap();
        assert_eq!(
            h.queued()
                .iter()
                .filter(|j| j.kind == JobKind::Implement && j.subject_id == dependent.rec.id)
                .count(),
            1
        );
        assert_eq!(
            h.jobs_in(None)
                .iter()
                .filter(|j| j.kind == JobKind::Implement)
                .count(),
            N + 1
        );
    }
    check::<65>();
    check::<100>();
    check::<150>();
}

#[test]
fn overview_at_stages() {
    let mut h = Harness::new("overview_at_stages");
    h.create(vec![]);
    let ov = h.overview();
    assert_eq!(ov.phase, Phase::Research);
    assert_eq!(ov.state, ObjectiveState::Active);
    assert_eq!(ov.jobs.len(), 1);
    h.run_until(JobKind::Challenge);
    assert_eq!(h.overview().phase, Phase::Design);
    h.run_until(JobKind::Integrate);
    for c in &h.acceptance().criteria {
        assert_eq!(c.status.status, CriterionStatus::MissingWork);
    }
    h.run_until(JobKind::Verify);
    let acc = h.acceptance();
    for c in &acc.criteria {
        assert_eq!(c.status.status, CriterionStatus::MissingEvidence);
    }
    assert!(!acc.candidate_id.is_empty(), "no current candidate");
    h.run_all();
    assert_eq!(h.acceptance().readiness, Readiness::Ready);
}
