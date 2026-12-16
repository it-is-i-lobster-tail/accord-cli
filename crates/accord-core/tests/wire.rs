//! JSON wire compatibility with the Go types. Each expected literal was
//! written from the Go struct tags (`internal/model`, `internal/api`): field
//! names, `omitempty` behaviour and enum strings.

use std::collections::BTreeMap;

use accord_core::config::{ConfigOverrides, Limits};
use accord_core::exec::*;
use accord_core::ops::*;
use accord_core::record::*;
use accord_core::service::*;
use accord_core::{Code, Duration, Error};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use time::macros::datetime;

/// Asserts that `value` encodes to exactly `expected` and that `expected`
/// decodes back to `value`.
fn wire<T>(value: &T, expected: Value)
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let got = serde_json::to_value(value).unwrap();
    assert_eq!(got, expected, "encoding of {value:?}");
    let back: T = serde_json::from_value(expected.clone()).unwrap();
    assert_eq!(&back, value, "decoding of {expected}");
}

/// Asserts that a JSON document Go would produce (with `null` for nil
/// slices) decodes to `value`.
fn reads<T>(go_json: Value, value: &T)
where
    T: DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let back: T = serde_json::from_value(go_json.clone()).unwrap();
    assert_eq!(&back, value, "decoding of {go_json}");
}

const T1: time::OffsetDateTime = datetime!(2026-03-04 05:06:07.123456789 UTC);
const T2: time::OffsetDateTime = datetime!(2026-03-04 05:06:08 UTC);

// ------------------------------------------------------------------ records

#[test]
fn record_and_revision() {
    let r = Record {
        id: "task_0123456789abcdef".into(),
        kind: Kind::Task,
        objective_id: "obj_1".into(),
        key: "t1".into(),
        rev: 3,
        state: TaskState::InReview.to_string(),
        data: json!({"title": "x"}),
        created_at: T1,
        updated_at: T2,
        updated_by: "implementer:asg_1".into(),
    };
    wire(
        &r,
        json!({
            "id": "task_0123456789abcdef", "kind": "task", "objective_id": "obj_1", "key": "t1",
            "rev": 3, "state": "in_review", "data": {"title": "x"},
            "created_at": "2026-03-04T05:06:07.123456789Z", "updated_at": "2026-03-04T05:06:08Z",
            "updated_by": "implementer:asg_1"
        }),
    );
    let mut r2 = r.clone();
    r2.key.clear();
    let v = serde_json::to_value(&r2).unwrap();
    assert!(v.get("key").is_none(), "key is omitempty");

    assert_eq!(r.state_as::<Task>().unwrap(), TaskState::InReview);
    assert!(r.state_as::<Plan>().is_err(), "kind mismatch");
    assert_eq!(r.to_ref(), Ref::new("task_0123456789abcdef", 3));

    wire(
        &Revision {
            record_id: "crit_1".into(),
            rev: 2,
            state: "active".into(),
            data: json!({"text": "t", "required": true, "check": "unit"}),
            actor: "user".into(),
            request_id: "req_1".into(),
            event_seq: 42,
            created_at: T2,
        },
        json!({
            "record_id": "crit_1", "rev": 2, "state": "active",
            "data": {"text": "t", "required": true, "check": "unit"},
            "actor": "user", "request_id": "req_1", "event_seq": 42,
            "created_at": "2026-03-04T05:06:08Z"
        }),
    );
}

#[test]
fn record_decode_typed() {
    let task = Task {
        title: "t".into(),
        criteria: vec!["crit_1".into()],
        ..Default::default()
    };
    let mut r = Record {
        id: "task_1".into(),
        kind: Kind::Task,
        objective_id: "obj_1".into(),
        key: String::new(),
        rev: 1,
        state: "pending".into(),
        data: Value::Null,
        created_at: T1,
        updated_at: T1,
        updated_by: "coordinator".into(),
    };
    r.set_data(&task).unwrap();
    assert_eq!(r.decode::<Task>().unwrap(), task);
    let err = r.decode::<Brief>().unwrap_err();
    assert_eq!(err.code, Code::Internal);
    assert!(err.message.contains("is a task, not a brief"), "{err}");
    assert_eq!(<Task as RecordData>::id_prefix(), "task");
}

#[test]
fn kinds_prefixes_and_states() {
    let want = [
        (Kind::Objective, "objective", "obj"),
        (Kind::Criterion, "criterion", "crit"),
        (Kind::Brief, "brief", "brief"),
        (Kind::Section, "section", "sec"),
        (Kind::Baseline, "baseline", "base"),
        (Kind::Plan, "plan", "plan"),
        (Kind::Approval, "approval", "appr"),
        (Kind::Task, "task", "task"),
        (Kind::Finding, "finding", "find"),
        (Kind::Evidence, "evidence", "evid"),
        (Kind::Question, "question", "q"),
        (Kind::Candidate, "candidate", "cand"),
        (Kind::Exception, "exception", "exc"),
        (Kind::Decision, "decision", "dec"),
        (Kind::Output, "output", "out"),
        (Kind::Published, "published", "pub"),
        (Kind::Consultation, "consultation", "cons"),
        (Kind::ManagerRequest, "manager_request", "mreq"),
        (Kind::ManagerNote, "manager_note", "mnote"),
    ];
    assert_eq!(Kind::ALL.len(), want.len());
    for (k, s, p) in want {
        assert_eq!(k.as_str(), s);
        assert_eq!(s.parse::<Kind>().unwrap(), k);
        assert_eq!(k.id_prefix(), p);
        assert_eq!(Kind::of_id(&format!("{p}_0123")), Some(k));
    }
    assert_eq!(Kind::of_id("nope_1"), None);
    let e = "wizard".parse::<Kind>().unwrap_err();
    assert!(
        e.to_string()
            .starts_with(r#"unknown record kind "wizard" (want one of objective, "#)
    );

    assert_eq!(
        ObjectiveState::STRS,
        [
            "active",
            "waiting_input",
            "blocked",
            "paused",
            "failed",
            "completed",
            "cancelled"
        ]
    );
    assert_eq!(CriterionState::STRS, ["active", "removed"]);
    assert_eq!(BriefState::STRS, ["current", "invalidated"]);
    assert_eq!(SectionState::STRS, ["current", "removed"]);
    assert_eq!(
        BaselineState::STRS,
        ["proposed", "approved", "challenged", "superseded"]
    );
    assert_eq!(
        PlanState::STRS,
        ["proposed", "approved", "challenged", "superseded"]
    );
    assert_eq!(ApprovalState::STRS, ["recorded", "reopened"]);
    assert_eq!(
        TaskState::STRS,
        [
            "planned",
            "pending",
            "implementing",
            "in_review",
            "approved",
            "blocked",
            "escalated",
            "cancelled"
        ]
    );
    assert_eq!(
        FindingState::STRS,
        ["open", "routed", "resolved", "accepted", "dismissed"]
    );
    assert_eq!(EvidenceState::STRS, ["recorded"]);
    assert_eq!(QuestionState::STRS, ["open", "answered", "withdrawn"]);
    assert_eq!(
        CandidateState::STRS,
        [
            "built",
            "build_failed",
            "merged",
            "merge_failed",
            "superseded"
        ]
    );
    assert_eq!(ExceptionState::STRS, ["accepted", "revoked"]);
    assert_eq!(DecisionState::STRS, ["recorded"]);
    assert_eq!(states_of(Kind::Task), TaskState::STRS);
    assert_eq!(
        Phase::STRS,
        [
            "selecting",
            "research",
            "design",
            "planning",
            "implementation",
            "integration",
            "verification",
            "custom",
            "acceptance",
            "done"
        ]
    );
    assert_eq!(
        OutputState::STRS,
        ["proposed", "approved", "challenged", "reopened"]
    );
    assert_eq!(states_of(Kind::Output), OutputState::STRS);
    assert_eq!(
        Readiness::STRS,
        ["not_ready", "ready", "ready_with_accepted_exceptions"]
    );
    assert_eq!(Verdict::STRS, ["approve", "challenge"]);
    assert_eq!(Route::STRS, ["code", "interface", "assumption", "product"]);
    assert_eq!(Severity::STRS, ["blocking", "non_blocking"]);
    assert_eq!(CheckResult::STRS, ["pass", "fail"]);
    assert_eq!(CheckLevel::STRS, ["manual", "unit", "system"]);
    assert!(CheckLevel::Manual < CheckLevel::Unit && CheckLevel::Unit < CheckLevel::System);
    assert_eq!(
        Escalation::STRS,
        [
            "design_rounds",
            "plan_rounds",
            "review_cycles",
            "correction_rounds",
            "product_finding",
            "manual_model",
            "job_failed",
            "no_progress",
            "task_blocked",
            "plan_selection",
            "phase_approval",
            "acceptance",
            "output_rounds",
            "interface_request"
        ]
    );
}

#[test]
fn objective_payload() {
    let o = Objective {
        title: "T".into(),
        description: "D".into(),
        repo_path: "/r".into(),
        base_branch: "main".into(),
        phase: Phase::Research,
        phase_id: String::new(),
        status_reason: String::new(),
        readiness: Readiness::NotReady,
        overrides: None,
        plan: None,
        selection: None,
    };
    wire(
        &o,
        json!({"title": "T", "description": "D", "repo_path": "/r", "base_branch": "main",
               "phase": "research", "readiness": "not_ready"}),
    );
    let o2 = Objective {
        status_reason: "no_independent_provider".into(),
        readiness: Readiness::ReadyWithExceptions,
        phase: Phase::Done,
        overrides: Some(ConfigOverrides {
            limits: Some(Limits {
                max_review_cycles: 1,
                job_timeout: Duration::from_mins(1),
                ..Default::default()
            }),
            verification_env: "ci".into(),
        }),
        ..o
    };
    wire(
        &o2,
        json!({"title": "T", "description": "D", "repo_path": "/r", "base_branch": "main",
        "phase": "done", "status_reason": "no_independent_provider",
        "readiness": "ready_with_accepted_exceptions",
        "overrides": {
            "limits": {
                "max_design_rounds": 0, "max_plan_rounds": 0, "max_review_cycles": 1,
                "max_correction_rounds": 0, "max_attempts_per_job": 0, "max_concurrent_jobs": 0,
                "max_concurrent_per_provider": 0, "max_objective_attempts": 0,
                "max_objective_cost_usd": 0.0, "job_timeout": "1m0s", "lease_duration": "0s",
                "retry_backoff_base": "0s", "retry_backoff_max": "0s"
            },
            "verification_env": "ci"
        }}),
    );
    // Go writes only the Go limit fields; partial limits decode with zeros.
    reads(
        json!({"phase": "design", "readiness": "ready",
               "overrides": {"limits": {"max_review_cycles": 2, "job_timeout": "10m"}}}),
        &Objective {
            title: String::new(),
            description: String::new(),
            repo_path: String::new(),
            base_branch: String::new(),
            phase: Phase::Design,
            phase_id: String::new(),
            status_reason: String::new(),
            readiness: Readiness::Ready,
            overrides: Some(ConfigOverrides {
                limits: Some(Limits {
                    max_review_cycles: 2,
                    job_timeout: Duration::from_mins(10),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            plan: None,
            selection: None,
        },
    );
}

#[test]
fn criterion_payload() {
    let c = Criterion {
        text: "works".into(),
        required: true,
        check: CheckLevel::Unit,
    };
    wire(
        &c,
        json!({"text": "works", "required": true, "check": "unit"}),
    );
    let sys = Criterion {
        text: "w".into(),
        required: false,
        check: CheckLevel::System,
    };
    // Go substitutes "system" for an empty check.
    reads(json!({"text": "w", "required": false, "check": ""}), &sys);
    reads(json!({"text": "w"}), &sys);
    assert!(serde_json::from_value::<Criterion>(json!({"text": "w", "check": "vibes"})).is_err());
}

#[test]
fn research_and_design_payloads() {
    let b = Brief {
        data: None,
        summary: "s".into(),
        body: "b".into(),
        sources: vec![
            Source {
                title: "doc".into(),
                url: "https://x".into(),
                note: String::new(),
            },
            Source {
                title: "n".into(),
                url: String::new(),
                note: "note".into(),
            },
        ],
    };
    wire(
        &b,
        json!({"summary": "s", "body": "b", "sources": [
            {"title": "doc", "url": "https://x"}, {"title": "n", "note": "note"}]}),
    );
    // Go writes a nil slice as null; Rust writes [].
    let empty = Brief {
        data: None,
        summary: "s".into(),
        body: "b".into(),
        sources: vec![],
    };
    reads(
        json!({"summary": "s", "body": "b", "sources": null}),
        &empty,
    );
    wire(&empty, json!({"summary": "s", "body": "b", "sources": []}));

    wire(
        &Section {
            title: "API".into(),
            body: "..".into(),
        },
        json!({"title": "API", "body": ".."}),
    );

    let bl = Baseline {
        round: 2,
        sections: vec![Ref::new("sec_1", 1)],
        criteria: vec![Ref::new("crit_1", 3)],
        brief: Some(Ref::new("brief_1", 1)),
        rationale: "r".into(),
    };
    wire(
        &bl,
        json!({"round": 2, "sections": [{"id": "sec_1", "rev": 1}],
               "criteria": [{"id": "crit_1", "rev": 3}], "brief": {"id": "brief_1", "rev": 1},
               "rationale": "r"}),
    );
    let bl0 = Baseline { brief: None, ..bl };
    let v = serde_json::to_value(&bl0).unwrap();
    assert!(v.get("brief").is_none());

    wire(
        &Plan {
            round: 1,
            baseline: Ref::new("base_1", 1),
            tasks: vec![Ref::new("task_1", 1), Ref::new("task_2", 2)],
        },
        json!({"round": 1, "baseline": {"id": "base_1", "rev": 1},
               "tasks": [{"id": "task_1", "rev": 1}, {"id": "task_2", "rev": 2}]}),
    );
}

#[test]
fn approval_payload() {
    let a = Approval {
        target: Ref::new("task_1", 4),
        target_kind: Kind::Task,
        candidate_commit: "abc".into(),
        verdict: Verdict::Challenge,
        rationale: "tests missing".into(),
        conditions: vec!["add tests".into()],
        persona: Persona::Reviewer,
        provider: "codex".into(),
        assignment_id: "asg_1".into(),
    };
    wire(
        &a,
        json!({"target": {"id": "task_1", "rev": 4}, "target_kind": "task", "candidate_commit": "abc",
               "verdict": "challenge", "rationale": "tests missing", "conditions": ["add tests"],
               "persona": "reviewer", "provider": "codex", "assignment_id": "asg_1"}),
    );
    let min = Approval {
        target: Ref::new("base_1", 1),
        target_kind: Kind::Baseline,
        candidate_commit: String::new(),
        verdict: Verdict::Approve,
        rationale: String::new(),
        conditions: vec![],
        persona: Persona::Architect,
        provider: String::new(),
        assignment_id: String::new(),
    };
    wire(
        &min,
        json!({"target": {"id": "base_1", "rev": 1}, "target_kind": "baseline",
               "verdict": "approve", "rationale": "", "persona": "architect"}),
    );
}

#[test]
fn task_payload() {
    let t = Task {
        title: "T".into(),
        description: "D".into(),
        criteria: vec!["crit_1".into()],
        deps: vec![],
        tests: "go test".into(),
        branch: "accord/task_1".into(),
        worktree: "/w".into(),
        base_commit: "b0".into(),
        candidate_commit: "c1".into(),
        summary: "did it".into(),
        review_cycles: 1,
        blocker: "need input".into(),
        corrects_finding: "find_1".into(),
        phase: String::new(),
    };
    wire(
        &t,
        json!({"title": "T", "description": "D", "criteria": ["crit_1"], "deps": [], "tests": "go test",
               "branch": "accord/task_1", "worktree": "/w", "base_commit": "b0", "candidate_commit": "c1",
               "summary": "did it", "review_cycles": 1, "blocker": "need input",
               "corrects_finding": "find_1"}),
    );
    let fresh = Task {
        title: "T".into(),
        ..Default::default()
    };
    wire(
        &fresh,
        json!({"title": "T", "description": "", "criteria": [], "deps": [], "tests": "",
               "review_cycles": 0}),
    );
    reads(
        json!({"title": "T", "description": "", "criteria": null, "deps": null, "tests": "",
               "review_cycles": 0}),
        &fresh,
    );
}

#[test]
fn finding_payload() {
    let f = Finding {
        title: "bug".into(),
        detail: "d".into(),
        route: Route::Code,
        severity: Severity::NonBlocking,
        criteria: vec!["crit_1".into()],
        task_id: "task_1".into(),
        phase: String::new(),
        candidate_id: "cand_1".into(),
        source: "tester:asg_9".into(),
        corrective_task_id: "task_2".into(),
        question_id: "q_1".into(),
        resolution: "fixed".into(),
    };
    wire(
        &f,
        json!({"title": "bug", "detail": "d", "route": "code", "severity": "non_blocking",
               "criteria": ["crit_1"], "task_id": "task_1", "candidate_id": "cand_1",
               "source": "tester:asg_9", "corrective_task_id": "task_2", "question_id": "q_1",
               "resolution": "fixed"}),
    );
    let min = Finding {
        title: "t".into(),
        detail: String::new(),
        route: Route::Assumption,
        severity: Severity::Blocking,
        criteria: vec![],
        task_id: String::new(),
        phase: String::new(),
        candidate_id: String::new(),
        source: "user".into(),
        corrective_task_id: String::new(),
        question_id: String::new(),
        resolution: String::new(),
    };
    wire(
        &min,
        json!({"title": "t", "detail": "", "route": "assumption", "severity": "blocking",
               "source": "user"}),
    );
}

#[test]
fn evidence_payload() {
    let art = ArtifactRef {
        sha256: "a".repeat(64),
        name: "log.txt".into(),
        media_type: "text/plain".into(),
        size: 12,
    };
    let e = Evidence {
        criterion: Ref::new("crit_1", 2),
        candidate_id: "cand_1".into(),
        candidate_commit: "abc".into(),
        environment: "default".into(),
        environment_key: String::new(),
        procedure: "ran it".into(),
        command: None,
        exit_code: None,
        result: CheckResult::Pass,
        details: "ok".into(),
        artifacts: vec![art.clone()],
    };
    wire(
        &e,
        json!({"criterion": {"id": "crit_1", "rev": 2}, "candidate_id": "cand_1",
               "candidate_commit": "abc", "environment": "default", "procedure": "ran it",
               "result": "pass", "details": "ok",
               "artifacts": [{"sha256": "a".repeat(64), "name": "log.txt", "media_type": "text/plain", "size": 12}]}),
    );
    let min = Evidence {
        result: CheckResult::Fail,
        details: String::new(),
        artifacts: vec![],
        ..e
    };
    wire(
        &min,
        json!({"criterion": {"id": "crit_1", "rev": 2}, "candidate_id": "cand_1",
               "candidate_commit": "abc", "environment": "default", "procedure": "ran it",
               "result": "fail"}),
    );
    wire(
        &ArtifactRef {
            media_type: String::new(),
            ..art
        },
        json!({"sha256": "a".repeat(64), "name": "log.txt", "size": 12}),
    );
}

#[test]
fn question_payload() {
    let q = Question {
        title: "Which DB?".into(),
        context: "c".into(),
        options: vec![QuestionOption {
            key: "a".into(),
            label: "SQLite".into(),
            consequences: "simple".into(),
        }],
        recommendation: "a".into(),
        blocks: vec!["task_1".into()],
        source: "coordinator".into(),
        escalation: Some(Escalation::ReviewCycles),
        subject_id: "task_1".into(),
        correction: None,
        overridden_manager: None,
        interface: None,
        ticket: None,
        manager: None,
        answer: Some(Answer {
            option_key: "a".into(),
            text: "go".into(),
            ..Default::default()
        }),
    };
    wire(
        &q,
        json!({"title": "Which DB?", "context": "c",
               "options": [{"key": "a", "label": "SQLite", "consequences": "simple"}],
               "recommendation": "a", "blocks": ["task_1"], "source": "coordinator",
               "escalation": "review_cycles", "subject_id": "task_1",
               "answer": {"option_key": "a", "text": "go"}}),
    );
    let open = Question {
        title: "Q".into(),
        source: "planner:asg_1".into(),
        ..Default::default()
    };
    wire(
        &open,
        json!({"title": "Q", "context": "", "options": [], "recommendation": "",
               "source": "planner:asg_1"}),
    );
    wire(&Answer::default(), json!({}));
}

#[test]
fn candidate_and_exception_payloads() {
    let c = Candidate {
        commit: "c".into(),
        branch: "accord/integration".into(),
        tasks: vec![TaskCommit {
            task_id: "task_1".into(),
            rev: 5,
            commit: "t1".into(),
        }],
        build_command: "make".into(),
        environment: "default".into(),
        build_result: CheckResult::Pass.into(),
        build_log: Some(ArtifactRef {
            sha256: "b".repeat(64),
            name: "build.log".into(),
            media_type: String::new(),
            size: 1,
        }),
        notes: "n".into(),
    };
    wire(
        &c,
        json!({"commit": "c", "branch": "accord/integration",
               "tasks": [{"task_id": "task_1", "rev": 5, "commit": "t1"}],
               "build_command": "make", "environment": "default", "build_result": "pass",
               "build_log": {"sha256": "b".repeat(64), "name": "build.log", "size": 1},
               "notes": "n"}),
    );
    let min = Candidate {
        build_log: None,
        notes: String::new(),
        build_result: CheckResult::Fail.into(),
        ..c
    };
    wire(
        &min,
        json!({"commit": "c", "branch": "accord/integration",
               "tasks": [{"task_id": "task_1", "rev": 5, "commit": "t1"}],
               "build_command": "make", "environment": "default", "build_result": "fail"}),
    );

    wire(
        &Exception {
            criteria: vec!["crit_1".into()],
            findings: vec!["find_1".into()],
            rationale: "ok".into(),
        },
        json!({"criteria": ["crit_1"], "findings": ["find_1"], "rationale": "ok"}),
    );
    wire(&Exception::default(), json!({"rationale": ""}));
}

// ------------------------------------------------------------------ exec

#[test]
fn personas_actor_identity() {
    assert_eq!(
        Persona::STRS,
        [
            "user",
            "coordinator",
            "researcher",
            "architect",
            "challenger",
            "planner",
            "implementer",
            "reviewer",
            "integrator",
            "tester",
            "selector",
            "author",
            "checker",
            "manager"
        ]
    );
    assert_eq!(
        AGENT_PERSONAS.map(|p| p.as_str()),
        [
            "researcher",
            "architect",
            "challenger",
            "planner",
            "implementer",
            "reviewer",
            "integrator",
            "tester"
        ]
    );
    assert!(
        !Persona::User.is_agent() && !Persona::Coordinator.is_agent() && Persona::Tester.is_agent()
    );

    assert_eq!(Actor::user().to_string(), "user");
    assert_eq!(Actor::coordinator().to_string(), "coordinator");
    let a = Actor::agent(Persona::Reviewer, "asg_1");
    assert_eq!(a.to_string(), "reviewer:asg_1");
    assert_eq!("reviewer:asg_1".parse::<Actor>().unwrap(), a);
    assert_eq!("user".parse::<Actor>().unwrap(), Actor::user());
    assert!("wizard:asg".parse::<Actor>().is_err());
    wire(&a, json!({"persona": "reviewer", "assignment_id": "asg_1"}));
    wire(&Actor::user(), json!({"persona": "user"}));

    let id = Identity::Attempt {
        assignment_id: "asg_1".into(),
        persona: Persona::Implementer,
        objective_id: "obj_1".into(),
        job_id: "job_1".into(),
        attempt_id: "att_1".into(),
    };
    assert_eq!(id.persona(), Persona::Implementer);
    assert_eq!(id.actor().to_string(), "implementer:asg_1");
    assert_eq!(id.objective_id(), Some("obj_1"));
    assert_eq!(id.attempt_id(), Some("att_1"));
    assert_eq!(id.job_id(), Some("job_1"));
    assert!(!id.is_user());
    assert_eq!(Identity::User.actor(), Actor::user());
    assert_eq!(Identity::User.objective_id(), None);
}

#[test]
fn job_kinds() {
    let want = [
        (JobKind::Research, "research", Persona::Researcher),
        (JobKind::Design, "design", Persona::Architect),
        (JobKind::Challenge, "challenge", Persona::Challenger),
        (JobKind::Plan, "plan", Persona::Planner),
        (JobKind::PlanCheck, "plan_check", Persona::Architect),
        (JobKind::Implement, "implement", Persona::Implementer),
        (JobKind::Review, "review", Persona::Reviewer),
        (JobKind::Integrate, "integrate", Persona::Integrator),
        (JobKind::Verify, "verify", Persona::Tester),
        (JobKind::Select, "select", Persona::Selector),
        (JobKind::Custom, "custom", Persona::Author),
        (JobKind::CustomCheck, "custom_check", Persona::Checker),
        (JobKind::Supply, "supply", Persona::Author),
        (JobKind::Consult, "consult", Persona::Author),
        (JobKind::Manage, "manage", Persona::Manager),
    ];
    assert_eq!(JobKind::ALL.len(), want.len());
    for (k, s, p) in want {
        assert_eq!(k.as_str(), s);
        assert_eq!(k.persona(), p);
    }
    assert_eq!(
        JobState::STRS,
        [
            "queued",
            "running",
            "succeeded",
            "failed",
            "cancelled",
            "waiting"
        ]
    );
    assert_eq!(
        AttemptState::STRS,
        [
            "running",
            "succeeded",
            "failed",
            "uncertain",
            "abandoned",
            "parked"
        ]
    );
    assert_eq!(AssignmentState::STRS, ["active", "released"]);
}

#[test]
fn assignment_row() {
    let a = Assignment {
        id: "asg_1".into(),
        objective_id: "obj_1".into(),
        persona: Persona::Implementer,
        subject_id: "task_1".into(),
        agent: String::new(),
        profile: "claude".into(),
        provider: "claude".into(),
        model: "opus".into(),
        effort: "high".into(),
        session_id: "s-1".into(),
        state: AssignmentState::Active,
        attempts: 2,
        cost_usd: 1.25,
        created_at: T1,
    };
    wire(
        &a,
        json!({"id": "asg_1", "objective_id": "obj_1", "persona": "implementer", "subject_id": "task_1",
               "profile": "claude", "provider": "claude", "model": "opus", "effort": "high",
               "session_id": "s-1", "state": "active", "attempts": 2, "cost_usd": 1.25,
               "created_at": "2026-03-04T05:06:07.123456789Z"}),
    );
    let omitted = Assignment {
        effort: String::new(),
        session_id: String::new(),
        model: String::new(),
        ..a
    };
    let v = serde_json::to_value(&omitted).unwrap();
    assert!(v.get("token_hash").is_none());
    assert!(v.get("effort").is_none() && v.get("session_id").is_none());
    assert_eq!(v["model"], "", "model is not omitempty");
}

#[test]
fn job_row() {
    let j = Job {
        id: "job_1".into(),
        objective_id: "obj_1".into(),
        kind: JobKind::Review,
        subject_id: "task_1".into(),
        subject_rev: 4,
        round: 1,
        dedupe_key: "review:task_1:abc".into(),
        assignment_id: "asg_2".into(),
        state: JobState::Queued,
        attempts: 3,
        attempt_base: 2,
        abandoned: 0,
        max_attempts: 3,
        not_before: T2,
        input: Some(json!({"commit": "abc"})),
        error: "boom".into(),
        created_at: T1,
        updated_at: T2,
    };
    wire(
        &j,
        json!({"id": "job_1", "objective_id": "obj_1", "kind": "review", "subject_id": "task_1",
               "subject_rev": 4, "round": 1, "dedupe_key": "review:task_1:abc", "assignment_id": "asg_2",
               "state": "queued", "attempts": 3, "attempt_base": 2, "max_attempts": 3,
               "not_before": "2026-03-04T05:06:08Z", "input": {"commit": "abc"}, "error": "boom",
               "created_at": "2026-03-04T05:06:07.123456789Z", "updated_at": "2026-03-04T05:06:08Z"}),
    );
    assert_eq!(j.attempts_used(), 1);
    assert!(!j.attempts_exhausted());
    // Go output: no attempt_base, no input/error.
    let go = json!({"id": "job_1", "objective_id": "obj_1", "kind": "review", "subject_id": "task_1",
                    "subject_rev": 4, "round": 1, "dedupe_key": "review:task_1:abc", "assignment_id": "asg_2",
                    "state": "queued", "attempts": 3, "max_attempts": 3,
                    "not_before": "2026-03-04T05:06:08Z",
                    "created_at": "2026-03-04T05:06:07.123456789Z", "updated_at": "2026-03-04T05:06:08Z"});
    reads(
        go,
        &Job {
            attempt_base: 0,
            input: None,
            error: String::new(),
            ..j
        },
    );
}

#[test]
fn attempt_row() {
    let a = Attempt {
        id: "att_1".into(),
        job_id: "job_1".into(),
        n: 1,
        state: AttemptState::Succeeded,
        owner: "inst_1".into(),
        session_id: "s".into(),
        request_id: "att:att_1".into(),
        lease_expires_at: T2,
        started_at: T1,
        ended_at: Some(T2),
        error: "e".into(),
        cost_usd: 0.5,
        log: Some(ArtifactRef {
            sha256: "c".repeat(64),
            name: "worker.log".into(),
            media_type: "text/plain".into(),
            size: 9,
        }),
        token_hash: "secret".into(),
    };
    let mut expected = json!({"id": "att_1", "job_id": "job_1", "n": 1, "state": "succeeded",
               "owner": "inst_1", "session_id": "s", "request_id": "att:att_1",
               "lease_expires_at": "2026-03-04T05:06:08Z", "started_at": "2026-03-04T05:06:07.123456789Z",
               "ended_at": "2026-03-04T05:06:08Z", "error": "e", "cost_usd": 0.5,
               "log": {"sha256": "c".repeat(64), "name": "worker.log", "media_type": "text/plain", "size": 9}});
    assert_eq!(
        serde_json::to_value(&a).unwrap(),
        expected,
        "token_hash never serialised"
    );
    let back: Attempt = serde_json::from_value(expected.clone()).unwrap();
    assert_eq!(
        back,
        Attempt {
            token_hash: String::new(),
            ..a.clone()
        }
    );

    let running = Attempt {
        state: AttemptState::Running,
        session_id: String::new(),
        ended_at: None,
        error: String::new(),
        log: None,
        token_hash: String::new(),
        ..a
    };
    expected = json!({"id": "att_1", "job_id": "job_1", "n": 1, "state": "running",
               "owner": "inst_1", "request_id": "att:att_1",
               "lease_expires_at": "2026-03-04T05:06:08Z", "started_at": "2026-03-04T05:06:07.123456789Z",
               "cost_usd": 0.5});
    wire(&running, expected.clone());
    // Go's zero time (omitzero) reads as None.
    expected["ended_at"] = json!("0001-01-01T00:00:00Z");
    reads(expected, &running);
}

#[test]
fn event_row() {
    let e = Event {
        seq: 7,
        objective_id: "obj_1".into(),
        event_type: EventType::RecordUpdated.as_str().into(),
        record_id: "task_1".into(),
        record_rev: 2,
        actor: "coordinator".into(),
        request_id: "req_1".into(),
        payload: Some(json!({"from": "pending", "to": "implementing"})),
        at: T1,
    };
    wire(
        &e,
        json!({"seq": 7, "objective_id": "obj_1", "type": "record.updated", "record_id": "task_1",
               "record_rev": 2, "actor": "coordinator", "request_id": "req_1",
               "payload": {"from": "pending", "to": "implementing"},
               "at": "2026-03-04T05:06:07.123456789Z"}),
    );
    assert_eq!(e.kind(), Some(EventType::RecordUpdated));
    let min = Event {
        seq: 1,
        objective_id: String::new(),
        event_type: "service.started".into(),
        record_id: String::new(),
        record_rev: 0,
        actor: "coordinator".into(),
        request_id: String::new(),
        payload: None,
        at: T2,
    };
    wire(
        &min,
        json!({"seq": 1, "type": "service.started", "actor": "coordinator", "at": "2026-03-04T05:06:08Z"}),
    );
    assert_eq!(
        EventType::STRS,
        [
            "record.created",
            "record.updated",
            "approval.reopened",
            "report.accepted",
            "objective.phase",
            "objective.status",
            "assignment.created",
            "job.queued",
            "job.started",
            "job.succeeded",
            "job.failed",
            "job.cancelled",
            "job.waiting",
            "attempt.uncertain",
            "attempt.reconciled",
            "escalated",
            "service.started",
            "service.resumed"
        ]
    );
}

// ------------------------------------------------------------------ ops

/// Every op with a representative payload, its Go JSON, and its typed form.
fn op_cases() -> Vec<(Op, Value, ChangeData)> {
    vec![
        (
            Op::ObjectiveCreate,
            json!({"title": "T", "description": "D", "repo_path": "/r", "base_branch": "main",
                   "criteria": [{"text": "c", "required": true, "check": "system"}],
                   "overrides": {"verification_env": "ci"}}),
            ChangeData::ObjectiveCreate(ObjectiveCreate {
                title: "T".into(),
                description: "D".into(),
                repo_path: "/r".into(),
                base_branch: "main".into(),
                criteria: vec![Criterion {
                    text: "c".into(),
                    required: true,
                    check: CheckLevel::System,
                }],
                overrides: Some(ConfigOverrides {
                    verification_env: "ci".into(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        ),
        (
            Op::ObjectiveUpdate,
            json!({"title": "T2"}),
            ChangeData::ObjectiveUpdate(ObjectiveUpdate {
                title: Some("T2".into()),
                ..Default::default()
            }),
        ),
        (
            Op::ObjectivePause,
            json!({"reason": "lunch"}),
            ChangeData::ObjectivePause(Reason {
                reason: "lunch".into(),
            }),
        ),
        (
            Op::ObjectiveCancel,
            json!({}),
            ChangeData::ObjectiveCancel(Reason::default()),
        ),
        (
            Op::CriterionAdd,
            json!({"text": "c", "required": false, "check": "manual"}),
            ChangeData::CriterionAdd(Criterion {
                text: "c".into(),
                required: false,
                check: CheckLevel::Manual,
            }),
        ),
        (
            Op::CriterionUpdate,
            json!({"text": "c2", "required": true, "check": "unit"}),
            ChangeData::CriterionUpdate(Criterion {
                text: "c2".into(),
                required: true,
                check: CheckLevel::Unit,
            }),
        ),
        (
            Op::CriterionRemove,
            json!({"reason": "dup"}),
            ChangeData::CriterionRemove(Reason {
                reason: "dup".into(),
            }),
        ),
        (
            Op::BriefPut,
            json!({"summary": "s", "body": "b", "sources": [{"title": "t"}]}),
            ChangeData::BriefPut(Brief {
                data: None,
                summary: "s".into(),
                body: "b".into(),
                sources: vec![Source {
                    title: "t".into(),
                    ..Default::default()
                }],
            }),
        ),
        (
            Op::SectionPut,
            json!({"key": "api", "title": "API", "body": "b"}),
            ChangeData::SectionPut(SectionPut {
                key: "api".into(),
                title: "API".into(),
                body: "b".into(),
            }),
        ),
        (
            Op::SectionRemove,
            json!({"key": "api"}),
            ChangeData::SectionRemove(SectionRemove { key: "api".into() }),
        ),
        (
            Op::BaselinePropose,
            json!({"rationale": "r"}),
            ChangeData::BaselinePropose(BaselinePropose {
                rationale: "r".into(),
                data: None,
            }),
        ),
        (
            Op::PlanPropose,
            json!({"tasks": [{"key": "a", "title": "A", "description": "d", "criteria": ["crit_1"],
                              "deps": [], "tests": "t"},
                             {"key": "b", "title": "B", "description": "", "criteria": [],
                              "deps": ["a"], "tests": ""}]}),
            ChangeData::PlanPropose(PlanPropose {
                tasks: vec![
                    PlanTask {
                        key: "a".into(),
                        title: "A".into(),
                        description: "d".into(),
                        criteria: vec!["crit_1".into()],
                        deps: vec![],
                        tests: "t".into(),
                    },
                    PlanTask {
                        key: "b".into(),
                        title: "B".into(),
                        deps: vec!["a".into()],
                        ..Default::default()
                    },
                ],
                data: None,
            }),
        ),
        (
            Op::ApprovalSubmit,
            json!({"target": {"id": "task_1", "rev": 2}, "candidate_commit": "abc",
                   "verdict": "approve", "rationale": "lgtm", "conditions": ["c"]}),
            ChangeData::ApprovalSubmit(ApprovalSubmit {
                target: Ref::new("task_1", 2),
                candidate_commit: "abc".into(),
                verdict: Verdict::Approve,
                rationale: "lgtm".into(),
                conditions: vec!["c".into()],
            }),
        ),
        (
            Op::TaskSubmit,
            json!({"candidate_commit": "c1", "summary": "done", "base_commit": "b0",
                   "branch": "accord/task_1"}),
            ChangeData::TaskSubmit(TaskSubmit {
                candidate_commit: "c1".into(),
                summary: "done".into(),
                base_commit: "b0".into(),
                branch: "accord/task_1".into(),
                data: None,
            }),
        ),
        (
            Op::TaskBlock,
            json!({"reason": "unclear"}),
            ChangeData::TaskBlock(Reason {
                reason: "unclear".into(),
            }),
        ),
        (
            Op::CandidateRecord,
            json!({"commit": "c", "branch": "b", "tasks": [{"task_id": "task_1", "rev": 3, "commit": "t"}],
                   "build_command": "make", "environment": "default", "build_result": "pass"}),
            ChangeData::CandidateRecord(CandidateRecord {
                commit: "c".into(),
                branch: "b".into(),
                tasks: vec![TaskCommit {
                    task_id: "task_1".into(),
                    rev: 3,
                    commit: "t".into(),
                }],
                build_command: "make".into(),
                environment: "default".into(),
                build_result: CheckResult::Pass,
                build_log: None,
                notes: String::new(),
                data: None,
            }),
        ),
        (
            Op::EvidenceRecord,
            json!({"criterion_id": "crit_1", "criterion_rev": 2, "candidate_id": "cand_1",
                   "environment": "default", "procedure": "p", "result": "fail", "details": "d"}),
            ChangeData::EvidenceRecord(EvidenceRecord {
                criterion_id: "crit_1".into(),
                criterion_rev: 2,
                candidate_id: "cand_1".into(),
                environment: "default".into(),
                procedure: "p".into(),
                command: None,
                exit_code: None,
                result: CheckResult::Fail,
                details: "d".into(),
                artifacts: vec![],
            }),
        ),
        (
            Op::FindingOpen,
            json!({"title": "t", "detail": "d", "route": "interface", "severity": "blocking",
                   "criteria": ["crit_1"], "task_id": "task_1"}),
            ChangeData::FindingOpen(FindingOpen {
                title: "t".into(),
                detail: "d".into(),
                route: Route::Interface,
                severity: Severity::Blocking,
                criteria: vec!["crit_1".into()],
                task_id: "task_1".into(),
                phase: String::new(),
            }),
        ),
        (
            Op::FindingResolve,
            json!({"reason": "fixed"}),
            ChangeData::FindingResolve(Reason {
                reason: "fixed".into(),
            }),
        ),
        (
            Op::FindingDismiss,
            json!({"reason": "wontfix"}),
            ChangeData::FindingDismiss(Reason {
                reason: "wontfix".into(),
            }),
        ),
        (
            Op::QuestionAsk,
            json!({"title": "q", "context": "c",
                   "options": [{"key": "a", "label": "A", "consequences": "x"}],
                   "recommendation": "a", "blocks": ["task_1"]}),
            ChangeData::QuestionAsk(QuestionAsk {
                title: "q".into(),
                context: "c".into(),
                options: vec![QuestionOption {
                    key: "a".into(),
                    label: "A".into(),
                    consequences: "x".into(),
                }],
                recommendation: "a".into(),
                blocks: vec!["task_1".into()],
                ..Default::default()
            }),
        ),
        (
            Op::QuestionAnswer,
            json!({"option_key": "a"}),
            ChangeData::QuestionAnswer(Answer {
                option_key: "a".into(),
                text: String::new(),
                ..Default::default()
            }),
        ),
        (
            Op::ExceptionAccept,
            json!({"criteria": ["crit_1"], "rationale": "fine"}),
            ChangeData::ExceptionAccept(Exception {
                criteria: vec!["crit_1".into()],
                findings: vec![],
                rationale: "fine".into(),
            }),
        ),
        (
            Op::ExceptionRevoke,
            json!({"reason": "no"}),
            ChangeData::ExceptionRevoke(Reason {
                reason: "no".into(),
            }),
        ),
        (
            Op::JobRetry,
            json!({"job_id": "job_1"}),
            ChangeData::JobRetry(JobRetry {
                job_id: "job_1".into(),
            }),
        ),
        (
            Op::VerifyComplete,
            json!({"summary": "all criteria checked"}),
            ChangeData::VerifyComplete(VerifyComplete {
                summary: "all criteria checked".into(),
                data: None,
            }),
        ),
        (
            Op::PlanSelect,
            json!({"difficulty": "small", "rationale": "one file", "skip_phases": ["research"]}),
            ChangeData::PlanSelect(PlanSelect {
                difficulty: "small".into(),
                rationale: "one file".into(),
                skip_phases: vec!["research".into()],
            }),
        ),
        (
            Op::ObjectiveSetPlan,
            json!({"plan": "quick", "reason": "simpler"}),
            ChangeData::ObjectiveSetPlan(ObjectiveSetPlan {
                plan: Some("quick".into()),
                reason: "simpler".into(),
                ..Default::default()
            }),
        ),
        (
            Op::OutputSubmit,
            json!({"phase": "threat-model", "title": "T", "summary": "S", "body": "B",
                   "data": {"risks": 2}}),
            ChangeData::OutputSubmit(OutputSubmit {
                phase: "threat-model".into(),
                title: "T".into(),
                summary: "S".into(),
                body: "B".into(),
                data: Some(json!({"risks": 2})),
            }),
        ),
        (
            Op::InterfaceRequest,
            json!({"kind": "field", "from_phase": "design", "name": "api_url",
                   "field": {"type": "url"}, "why": "w", "without_it": "guess"}),
            ChangeData::InterfaceRequest(accord_core::ops::InterfaceRequest {
                kind: "field".into(),
                from_phase: "design".into(),
                name: "api_url".into(),
                field: Some(json!({"type": "url"})),
                target: String::new(),
                when: String::new(),
                max: 0,
                why: "w".into(),
                without_it: "guess".into(),
                ..Default::default()
            }),
        ),
        (
            Op::FieldSupply,
            json!({"name": "api_url", "value": "https://x.example"}),
            ChangeData::FieldSupply(accord_core::ops::FieldSupply {
                name: "api_url".into(),
                value: json!("https://x.example"),
            }),
        ),
        (
            Op::JobPark,
            json!({"done_so_far": "half", "waiting_on": ["q_1"]}),
            ChangeData::JobPark(accord_core::ops::JobPark {
                done_so_far: "half".into(),
                waiting_on: vec!["q_1".into()],
            }),
        ),
        (
            Op::ConsultRequest,
            json!({"phase": "design", "question": "why?", "ticket_blocks": "part", "part": "api"}),
            ChangeData::ConsultRequest(accord_core::ops::ConsultRequest {
                phase: "design".into(),
                question: "why?".into(),
                ticket_blocks: Some(accord_core::record::TicketBlocks::Part),
                part: "api".into(),
                ..Default::default()
            }),
        ),
        (
            Op::ConsultAnswer,
            json!({"answer": "because", "ruling": "guidance"}),
            ChangeData::ConsultAnswer(accord_core::ops::ConsultAnswer {
                answer: "because".into(),
                ruling: Some(accord_core::record::Ruling::Guidance),
                ..Default::default()
            }),
        ),
        (
            Op::ManagerAsk,
            json!({"question": "status?"}),
            ChangeData::ManagerAsk(accord_core::ops::ManagerAsk {
                question: "status?".into(),
            }),
        ),
        (
            Op::ManagerReply,
            json!({"answer": "fine", "based_on": ["dec_1"]}),
            ChangeData::ManagerReply(accord_core::ops::ManagerReply {
                answer: "fine".into(),
                based_on: vec!["dec_1".into()],
            }),
        ),
        (
            Op::ManagerAnswer,
            json!({"ticket": "q_1", "answer": "a", "based_on": ["dec_1"]}),
            ChangeData::ManagerAnswer(accord_core::ops::ManagerAnswer {
                ticket: "q_1".into(),
                answer: "a".into(),
                based_on: vec!["dec_1".into()],
            }),
        ),
        (
            Op::ManagerGuide,
            json!({"phase": "design", "text": "t"}),
            ChangeData::ManagerGuide(accord_core::ops::ManagerGuide {
                phase: "design".into(),
                text: "t".into(),
                ..Default::default()
            }),
        ),
        (
            Op::ManagerNote,
            json!({"kind": "digest", "target": "design", "text": "t"}),
            ChangeData::ManagerNote(accord_core::ops::ManagerNoteOp {
                kind: "digest".into(),
                target: "design".into(),
                text: "t".into(),
                ..Default::default()
            }),
        ),
        (
            Op::ManagerApprove,
            json!({"question": "q_1", "text": "ok"}),
            ChangeData::ManagerApprove(accord_core::ops::ManagerApprove {
                question: "q_1".into(),
                text: "ok".into(),
            }),
        ),
    ]
}

#[test]
fn op_names() {
    let want = [
        "objective.create",
        "objective.update",
        "objective.pause",
        "objective.resume",
        "objective.cancel",
        "criterion.add",
        "criterion.update",
        "criterion.remove",
        "brief.put",
        "section.put",
        "section.remove",
        "baseline.propose",
        "plan.propose",
        "approval.submit",
        "task.submit",
        "task.block",
        "candidate.record",
        "evidence.record",
        "finding.open",
        "finding.resolve",
        "finding.dismiss",
        "question.ask",
        "question.answer",
        "exception.accept",
        "exception.revoke",
        "job.retry",
        "verify.complete",
        "plan.select",
        "objective.set_plan",
        "output.submit",
        "interface.request",
        "field.supply",
        "job.park",
        "consult.request",
        "consult.answer",
        "manager.ask",
        "manager.reply",
        "manager.answer",
        "manager.guide",
        "manager.note",
        "manager.approve",
    ];
    assert_eq!(Op::STRS, want);
    for (op, s) in Op::ALL.iter().zip(want) {
        assert_eq!(s.parse::<Op>().unwrap(), *op);
        assert_eq!(op.to_string(), s);
    }
}

#[test]
fn every_op_payload_in_a_report() {
    let cases = op_cases();
    // Every op except objective.resume (no payload) has a case.
    let covered: Vec<Op> = cases.iter().map(|c| c.0).collect();
    for op in Op::ALL {
        assert!(
            *op == Op::ObjectiveResume || covered.contains(op),
            "{op} not covered"
        );
    }

    let mut changes = Vec::new();
    let mut changes_json = Vec::new();
    for (i, (op, js, typed)) in cases.into_iter().enumerate() {
        assert_eq!(typed.op(), op);
        let c = Change::targeting(format!("rec_{i}"), typed.clone())
            .unwrap()
            .expecting(i as i64);
        assert_eq!(c.op, op);
        assert_eq!(c.data.as_ref(), Some(&js), "{op} payload encoding");
        assert_eq!(c.data().unwrap(), typed, "{op} payload decoding");
        changes_json.push(
            json!({"op": op.as_str(), "id": format!("rec_{i}"), "expected_rev": i, "data": js}),
        );
        changes.push(c);
    }
    let resume = Change::new(ChangeData::ObjectiveResume).unwrap();
    assert_eq!(resume.data, None);
    assert_eq!(resume.data().unwrap(), ChangeData::ObjectiveResume);
    changes_json.push(json!({"op": "objective.resume"}));
    changes.push(resume);

    let req = ReportRequest {
        request_id: "req_1".into(),
        objective_id: "obj_1".into(),
        expected: BTreeMap::from([("task_1".into(), 3)]),
        changes,
        last_processed_seq: 9,
        consumer: "user-cli".into(),
        note: "n".into(),
    };
    wire(
        &req,
        json!({"request_id": "req_1", "objective_id": "obj_1", "expected": {"task_1": 3},
               "changes": changes_json, "last_processed_seq": 9, "consumer": "user-cli", "note": "n"}),
    );
    let min = ReportRequest {
        request_id: "req_2".into(),
        ..Default::default()
    };
    wire(&min, json!({"request_id": "req_2", "changes": []}));
    reads(json!({"request_id": "req_2", "changes": null}), &min);
}

#[test]
fn payload_decoding_is_strict_like_go() {
    let c = |op: Op, data: Value| Change {
        op,
        id: String::new(),
        expected_rev: None,
        data: Some(data),
    };
    // Unknown fields are rejected, at any depth.
    let e = c(Op::SectionPut, json!({"key": "k", "colour": "red"}))
        .data()
        .unwrap_err();
    assert_eq!(e.code, Code::Invalid);
    assert_eq!(
        e.message,
        r#"invalid section.put payload: unknown field "colour""#
    );
    let e = c(
        Op::ObjectiveCreate,
        json!({"title": "t", "criteria": [{"text": "x", "weight": 1}]}),
    )
    .data()
    .unwrap_err();
    assert!(e.message.contains("criteria"), "{e}");
    // null members are Go's zero value; absent data is the zero payload.
    assert_eq!(
        c(
            Op::SectionPut,
            json!({"key": "k", "title": null, "body": null})
        )
        .data()
        .unwrap(),
        ChangeData::SectionPut(SectionPut {
            key: "k".into(),
            ..Default::default()
        })
    );
    let none = Change {
        op: Op::TaskBlock,
        id: "task_1".into(),
        expected_rev: None,
        data: None,
    };
    assert_eq!(
        none.data().unwrap(),
        ChangeData::TaskBlock(Reason::default())
    );
    // Bad enum values are invalid.
    let e = c(
        Op::ApprovalSubmit,
        json!({"target": {"id": "x", "rev": 1}, "verdict": "maybe"}),
    )
    .data()
    .unwrap_err();
    assert!(e.message.contains(r#"unknown verdict "maybe""#), "{e}");
    // Worker-supplied commits decode (the service overwrites them) but are optional.
    assert_eq!(
        c(Op::TaskSubmit, json!({"summary": "s"})).data().unwrap(),
        ChangeData::TaskSubmit(TaskSubmit {
            summary: "s".into(),
            ..Default::default()
        })
    );
    assert!(matches!(
        c(Op::CandidateRecord, json!({"build_result": "pass"})).data().unwrap(),
        ChangeData::CandidateRecord(CandidateRecord { ref commit, .. }) if commit.is_empty()
    ));
}

#[test]
fn receipt() {
    let r = Receipt {
        request_id: "req_1".into(),
        objective_id: "obj_1".into(),
        accepted: true,
        replayed: true,
        first_seq: 10,
        last_seq: 14,
        records: vec![Ref::new("task_1", 2)],
        jobs: vec!["job_1".into()],
        cursor: 14,
    };
    wire(
        &r,
        json!({"request_id": "req_1", "objective_id": "obj_1", "accepted": true, "replayed": true,
               "first_seq": 10, "last_seq": 14, "records": [{"id": "task_1", "rev": 2}],
               "jobs": ["job_1"], "cursor": 14}),
    );
    let min = Receipt {
        request_id: "req_1".into(),
        objective_id: "obj_1".into(),
        accepted: true,
        first_seq: 1,
        last_seq: 1,
        ..Default::default()
    };
    wire(
        &min,
        json!({"request_id": "req_1", "objective_id": "obj_1", "accepted": true,
               "first_seq": 1, "last_seq": 1, "records": []}),
    );
}

// ------------------------------------------------------------------ errors

#[test]
fn errors() {
    assert_eq!(
        Code::STRS,
        [
            "invalid",
            "unauthorized",
            "forbidden",
            "not_found",
            "conflict",
            "request_id_reuse",
            "gate",
            "internal"
        ]
    );
    let e = Error::gate("phase is design");
    assert_eq!(e.to_string(), "gate: phase is design");
    wire(&e, json!({"code": "gate", "message": "phase is design"}));

    let c = Error::conflict_revisions(
        "stale",
        &BTreeMap::from([(
            "task_1".to_owned(),
            accord_core::error::ConflictDetail {
                expected: 2,
                actual: 3,
            },
        )]),
    );
    wire(
        &c,
        json!({"code": "conflict", "message": "stale",
               "details": {"task_1": {"expected": 2, "actual": 3}}}),
    );
    assert_eq!(c.conflict_details()["task_1"].actual, 3);
    for (e, code) in [
        (Error::invalid("x"), Code::Invalid),
        (Error::unauthorized("x"), Code::Unauthorized),
        (Error::forbidden("x"), Code::Forbidden),
        (Error::not_found("x"), Code::NotFound),
        (Error::conflict("x"), Code::Conflict),
        (Error::request_id_reuse("x"), Code::RequestIdReuse),
        (Error::internal("x"), Code::Internal),
    ] {
        assert!(e.is(code));
        let boxed: Box<dyn std::error::Error> = Box::new(e);
        assert_eq!(accord_core::error::code_of(boxed.as_ref()), Some(code));
    }
}

// ------------------------------------------------------------------ service

#[test]
fn service_types() {
    wire(
        &SnapshotRequest {
            objective_id: "obj_1".into(),
            kinds: vec![Kind::Task, Kind::Finding],
        },
        json!({"objective_id": "obj_1", "kinds": ["task", "finding"]}),
    );
    wire(
        &SnapshotRequest {
            objective_id: "obj_1".into(),
            kinds: vec![],
        },
        json!({"objective_id": "obj_1"}),
    );
    wire(
        &Snapshot {
            objective_id: "obj_1".into(),
            cursor: 5,
            records: vec![],
            assignments: vec![],
            jobs: vec![],
        },
        json!({"objective_id": "obj_1", "cursor": 5, "records": [], "assignments": [], "jobs": []}),
    );
    wire(
        &EventsRequest {
            consumer: "asg_1".into(),
            objective_id: "obj_1".into(),
            after: Some(0),
            limit: 50,
            important_only: false,
        },
        json!({"consumer": "asg_1", "objective_id": "obj_1", "after": 0, "limit": 50}),
    );
    let er = EventsRequest {
        consumer: "c".into(),
        ..Default::default()
    };
    wire(&er, json!({"consumer": "c"}));
    assert_eq!(er.effective_limit(), 100);
    assert_eq!(
        EventsRequest {
            limit: 9999,
            ..Default::default()
        }
        .effective_limit(),
        500
    );
    wire(
        &EventsPage {
            events: vec![],
            cursor: 3,
            next_seq: 3,
            more: false,
        },
        json!({"events": [], "cursor": 3, "next_seq": 3, "more": false}),
    );
    wire(
        &AckRequest {
            consumer: "c".into(),
            objective_id: String::new(),
            seq: 4,
        },
        json!({"consumer": "c", "seq": 4}),
    );
    wire(&AckResponse { cursor: 4 }, json!({"cursor": 4}));
    assert_eq!(
        ViewName::STRS,
        [
            "overview",
            "design",
            "decisions",
            "work",
            "findings",
            "acceptance"
        ]
    );
    wire(
        &ViewRequest {
            objective_id: "obj_1".into(),
            view: ViewName::Acceptance,
        },
        json!({"objective_id": "obj_1", "view": "acceptance"}),
    );
    wire(
        &GetRecordRequest {
            id: "task_1".into(),
            history: true,
        },
        json!({"id": "task_1", "history": true}),
    );
    wire(
        &GetRecordRequest {
            id: "task_1".into(),
            history: false,
        },
        json!({"id": "task_1"}),
    );
    wire(
        &Activity::default(),
        json!({"assignments": [], "jobs": [], "attempts": []}),
    );
    wire(
        &PutArtifactRequest {
            name: "a.txt".into(),
            media_type: "text/plain".into(),
            content: b"hello\n".to_vec(),
        },
        json!({"name": "a.txt", "media_type": "text/plain", "content": "aGVsbG8K"}),
    );
    wire(
        &Status {
            version: "0.1.0".into(),
            instance: "inst_1".into(),
            data_dir: "/d".into(),
            started_at: "2026-03-04T05:06:08Z".into(),
            scheduler_on: true,
            running_jobs: 1,
            queued_jobs: 2,
            open_questions: 3,
            last_event_seq: 4,
        },
        json!({"version": "0.1.0", "instance": "inst_1", "data_dir": "/d",
               "started_at": "2026-03-04T05:06:08Z", "scheduler_on": true, "running_jobs": 1,
               "queued_jobs": 2, "open_questions": 3, "last_event_seq": 4}),
    );
    wire(
        &BackupResult {
            dir: "/b".into(),
            db_bytes: 10,
            artifacts: 2,
        },
        json!({"dir": "/b", "db_bytes": 10, "artifacts": 2}),
    );
}
