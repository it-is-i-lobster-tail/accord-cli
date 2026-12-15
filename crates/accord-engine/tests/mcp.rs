//! Behaviour new in the MCP-era engine: attempt tokens, per-job-kind tool
//! sets, several reports per attempt with a terminal marker, derived request
//! IDs, inspector-observed commits, approve downgrades, `verify.complete`,
//! post-commit dispatch and long-polled events.

mod common;

use std::time::Duration as StdDuration;

use accord_core::ops::{FindingOpen, TaskSubmit, VerifyComplete};
use accord_core::record::{Brief, CheckLevel, Criterion, Route, Severity, TaskState, Verdict};
use accord_core::service::{AckRequest, EventsRequest, ViewName, ViewRequest};
use accord_core::{
    Change, Code, Identity, JobKind, JobState, ObservedCommit, Op, Persona, ReportRequest,
};
use accord_engine::permission::allowed_ops_for;
use accord_engine::report::derived_request_id;
use accord_engine::{OutcomeKind, persona};
use common::*;
use tokio::sync::broadcast::error::TryRecvError;

fn brief(s: &str) -> Change {
    ch(
        Op::BriefPut,
        &Brief {
            data: None,
            summary: s.into(),
            body: "b".into(),
            ..Default::default()
        },
    )
}

fn nb_finding(title: &str) -> Change {
    ch(
        Op::FindingOpen,
        &FindingOpen {
            title: title.into(),
            detail: "d".into(),
            route: Route::Code,
            severity: Severity::NonBlocking,
            criteria: vec![],
            task_id: String::new(),
            phase: String::new(),
        },
    )
}

fn agent_report(
    h: &mut Harness,
    who: &Identity,
    rid: &str,
    changes: Vec<Change>,
) -> Result<accord_core::Receipt, accord_core::Error> {
    let req = ReportRequest {
        request_id: rid.into(),
        objective_id: h.obj.clone(),
        changes,
        ..Default::default()
    };
    h.eng.report(who, req)
}

// ---------------------------------------------------------------- tokens

#[test]
fn worker_credentials_belong_to_one_service_start() {
    let mut h = Harness::new("worker_owner");
    h.create(vec![]);
    let c = h.claim(&h.queued()[0].id);
    let client = accord_core::client_token::issue(h.dir.path(), "reader").unwrap();
    assert_eq!(h.eng.authenticate(Some(&c.token)).unwrap(), c.who);
    // A persisted running record must not grant access before recovery.
    let next = accord_engine::Engine::new(accord_engine::EngineOptions {
        store: h.store.clone(),
        config: h.cfg.clone(),
        instance: "inst-2".into(),
        clock: h.clock.clone(),
        version: "test".into(),
        user_token: USER_TOKEN.into(),
        inspector: None,
        data_dir: h.dir.path().to_owned(),
    })
    .unwrap();
    want_code(next.authenticate(Some(&c.token)), Code::Unauthorized);
    want_code(next.list_objectives(&c.who), Code::Unauthorized);
    want_code(
        next.worker_checkin(&c.who, |_| &[]).map(|_| ()),
        Code::Unauthorized,
    );
    assert!(next.allowed_ops(&c.who).is_empty());
    want_code(
        next.report(
            &c.who,
            ReportRequest {
                objective_id: h.obj.clone(),
                changes: vec![brief("late")],
                ..Default::default()
            },
        ),
        Code::Unauthorized,
    );
    assert!(next.attempt_terminal(&c.attempt.id).unwrap().is_none());
    assert_eq!(next.authenticate(Some(USER_TOKEN)).unwrap(), Identity::User);
    assert!(matches!(
        next.authenticate(Some(&client)).unwrap(),
        Identity::Client { .. }
    ));
}

#[test]
fn recovery_replays_a_durable_worker_observation_without_restoring_credentials() {
    let mut h = Harness::new("worker_journal");
    h.create(vec![]);
    let job = h.run_until(JobKind::Implement);
    let c = h.claim(&job.id);
    let task = h.rec(&job.subject_id);
    let req = ReportRequest {
        objective_id: h.obj.clone(),
        request_id: c.attempt.request_id.clone(),
        changes: vec![ch_id(
            Op::TaskSubmit,
            &task.id,
            &serde_json::json!({"summary":"done"}),
        )],
        ..Default::default()
    };
    // Crash after the observation was persisted and before its result
    // could be accepted. Only the exact journaled report may be completed.
    let key = format!("engine.git.{}", h.obj);
    let journal = serde_json::json!([
        {"Report": [c.who, req]},
        {"done": [[
            {"Observe": [h.obj, [task.id, task.rev]]},
            {"Observed": {"Ok": {"base":"origin","head":"observed","branch":"accord/test"}}}
        ]], "pending": null}
    ]);
    h.eng
        .exec(|tx| {
            let mut prior = tx.get_attempt(&c.attempt.id)?;
            prior.owner = "inst-previous".into();
            tx.update_attempt(&prior)?;
            Ok(tx.set_meta(&key, &journal.to_string())?)
        })
        .unwrap();
    want_code(h.eng.authenticate(Some(&c.token)), Code::Unauthorized);
    h.eng.recover_git().unwrap();
    assert_eq!(h.task_data(&task.id).candidate_commit, "observed");
    assert_eq!(
        h.eng.attempt_terminal(&c.attempt.id).unwrap(),
        Some(req.request_id)
    );
    let seq = h.max_seq();
    h.eng.recover_git().unwrap();
    assert_eq!(h.max_seq(), seq);
    want_code(h.eng.authenticate(Some(&c.token)), Code::Unauthorized);
}

#[test]
fn token_lifecycle() {
    let mut h = Harness::new("token_lifecycle");
    h.create(vec![]);
    assert_eq!(
        h.eng.authenticate(Some(USER_TOKEN)).expect("user"),
        Identity::User
    );
    for bad in [None, Some(""), Some("nope"), Some("user-token")] {
        want_code(h.eng.authenticate(bad), Code::Unauthorized);
    }
    let j = h.queued()[0].clone();
    // A token can only be issued for a running attempt.
    let c = h.claim(&j.id);
    let Identity::Attempt {
        assignment_id,
        persona: per,
        objective_id,
        job_id,
        attempt_id,
    } = &c.who
    else {
        panic!("not an attempt identity");
    };
    assert_eq!(assignment_id, &j.assignment_id);
    assert_eq!(*per, Persona::Researcher);
    assert_eq!(objective_id, &h.obj);
    assert_eq!(job_id, &j.id);
    assert_eq!(attempt_id, &c.attempt.id);
    // The store keeps only the hash.
    let stored = h
        .eng
        .query(|tx| Ok(tx.get_attempt(&c.attempt.id)?))
        .expect("attempt");
    assert!(!stored.token_hash.is_empty());
    assert_ne!(stored.token_hash, c.token);
    // Reissuing replaces the token: the old one stops working.
    let t2 = h
        .eng
        .exec(|tx| persona::issue_attempt_token(tx, &c.attempt.id))
        .expect("reissue");
    want_code(h.eng.authenticate(Some(&c.token)), Code::Unauthorized);
    let who = h.eng.authenticate(Some(&t2)).expect("new token");
    assert_eq!(who, c.who);
    // Valid while running; revoked when the attempt finishes.
    let rid = c.attempt.request_id.clone();
    agent_report(&mut h, &who, &rid, vec![brief("s")]).expect("report");
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    want_code(h.eng.authenticate(Some(&t2)), Code::Unauthorized);
    want_code(
        agent_report(&mut h, &who, "late-1", vec![nb_finding("late")]),
        Code::Unauthorized,
    );
    let stored = h
        .eng
        .query(|tx| Ok(tx.get_attempt(&c.attempt.id)?))
        .expect("attempt");
    assert!(stored.token_hash.is_empty(), "token not revoked");
    want_code(
        h.eng
            .exec(|tx| persona::issue_attempt_token(tx, &c.attempt.id)),
        Code::Conflict,
    );
    // A job that is not running invalidates its attempt's token as well.
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    h.eng
        .exec(|tx| {
            let mut job = tx.get_job(&j.id)?;
            job.state = JobState::Queued;
            Ok(tx.update_job(&job)?)
        })
        .expect("requeue behind its back");
    want_code(h.eng.authenticate(Some(&c.token)), Code::Unauthorized);
}

#[test]
fn allowed_ops_per_job_kind() {
    use Op::*;
    let table: &[(JobKind, &[Op])] = &[
        (
            JobKind::Research,
            &[
                BriefPut,
                FindingOpen,
                QuestionAsk,
                InterfaceRequest,
                ConsultRequest,
                JobPark,
            ],
        ),
        (
            JobKind::Design,
            &[
                BaselinePropose,
                FindingOpen,
                QuestionAsk,
                InterfaceRequest,
                ConsultRequest,
                JobPark,
            ],
        ),
        (
            JobKind::Challenge,
            &[
                ApprovalSubmit,
                FindingOpen,
                QuestionAsk,
                InterfaceRequest,
                ConsultRequest,
                JobPark,
            ],
        ),
        (
            JobKind::Plan,
            &[
                PlanPropose,
                FindingOpen,
                QuestionAsk,
                InterfaceRequest,
                ConsultRequest,
                JobPark,
            ],
        ),
        (
            JobKind::PlanCheck,
            &[
                ApprovalSubmit,
                FindingOpen,
                QuestionAsk,
                InterfaceRequest,
                ConsultRequest,
                JobPark,
            ],
        ),
        (
            JobKind::Implement,
            &[
                TaskSubmit,
                TaskBlock,
                FindingOpen,
                QuestionAsk,
                InterfaceRequest,
                ConsultRequest,
                JobPark,
            ],
        ),
        (
            JobKind::Review,
            &[
                ApprovalSubmit,
                FindingOpen,
                QuestionAsk,
                InterfaceRequest,
                ConsultRequest,
                JobPark,
            ],
        ),
        (
            JobKind::Integrate,
            &[
                CandidateRecord,
                FindingOpen,
                QuestionAsk,
                InterfaceRequest,
                ConsultRequest,
                JobPark,
            ],
        ),
        (
            JobKind::Verify,
            &[
                VerifyComplete,
                EvidenceRecord,
                FindingOpen,
                QuestionAsk,
                InterfaceRequest,
                ConsultRequest,
                JobPark,
            ],
        ),
    ];
    for (kind, want) in table {
        let mut got = allowed_ops_for(kind.persona(), Some(*kind));
        let mut want = want.to_vec();
        got.sort();
        want.sort();
        assert_eq!(got, want, "{kind}");
        // Another persona never gets this kind's tools.
        let other = if kind.persona() == Persona::Tester {
            Persona::Researcher
        } else {
            Persona::Tester
        };
        assert!(allowed_ops_for(other, Some(*kind)).is_empty());
    }
    // Communication: a consulted author answers (and may ask or park); the
    // manager gets its reply and the ops its abilities may unlock.
    let mut got = allowed_ops_for(Persona::Architect, Some(JobKind::Consult));
    got.sort();
    let mut want = vec![ConsultAnswer, QuestionAsk, ConsultRequest, JobPark];
    want.sort();
    assert_eq!(got, want);
    let got = allowed_ops_for(Persona::Manager, Some(JobKind::Manage));
    assert!(got.contains(&ManagerReply) && got.contains(&ManagerAnswer));
    for op in [
        EvidenceRecord,
        ApprovalSubmit,
        ExceptionAccept,
        CriterionAdd,
        QuestionAnswer,
        ObjectiveSetPlan,
        PlanSelect,
    ] {
        assert!(!got.contains(&op), "manager gets {op}");
    }
    // The user gets every op the matrix grants the user, and no agent tools.
    let user = allowed_ops_for(Persona::User, None);
    assert!(user.contains(&ObjectiveCreate) && user.contains(&QuestionAnswer));
    assert!(!user.contains(&BriefPut) && !user.contains(&QuestionAsk));

    // Engine::allowed_ops resolves the attempt's job kind.
    let mut h = Harness::new("allowed_ops_per_job_kind");
    h.create(vec![]);
    assert_eq!(h.eng.allowed_ops(&Identity::User), user);
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    let mut got = h.eng.allowed_ops(&c.who);
    got.sort();
    // The plan's research phase may consult no one: no consult.request.
    let mut want = vec![
        BriefPut,
        FindingOpen,
        QuestionAsk,
        InterfaceRequest,
        JobPark,
    ];
    want.sort();
    assert_eq!(got, want);
    // An op of the persona but not of this job kind is forbidden: an
    // architect plan-check attempt may not edit sections or propose.
    h.finish(&c, OutcomeKind::Abandoned, "", "");
    let pc = h.run_until(JobKind::PlanCheck);
    let who = h.agent_on(&pc.assignment_id, JobKind::PlanCheck);
    for c in [
        ch(
            SectionPut,
            &accord_core::ops::SectionPut {
                key: "k".into(),
                title: "t".into(),
                body: "b".into(),
            },
        ),
        ch(
            BaselinePropose,
            &accord_core::ops::BaselinePropose {
                data: None,
                rationale: "r".into(),
            },
        ),
    ] {
        let rid = h.req_id();
        want_code(agent_report(&mut h, &who, &rid, vec![c]), Code::Forbidden);
    }
}

// ---------------------------------------------------------------- reports

#[test]
fn multiple_reports_per_attempt_and_terminal_marker() {
    let mut h = Harness::new("multiple_reports_per_attempt_and_terminal_marker");
    h.create(vec![]);
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    agent_report(&mut h, &c.who, "r-1", vec![nb_finding("first note")]).expect("r1");
    assert_eq!(h.eng.attempt_terminal(&c.attempt.id).expect("t"), None);
    // A rejected report leaves no marker.
    let bad = ch(Op::BriefPut, &Brief::default());
    want_code(
        agent_report(&mut h, &c.who, "r-2", vec![bad]),
        Code::Invalid,
    );
    assert_eq!(h.eng.attempt_terminal(&c.attempt.id).expect("t"), None);
    agent_report(&mut h, &c.who, "r-3", vec![brief("the brief")]).expect("r3");
    assert_eq!(
        h.eng.attempt_terminal(&c.attempt.id).expect("t").as_deref(),
        Some("r-3")
    );
    // One terminal result per attempt: a further report after the terminal
    // one is refused (gate); the marker stays.
    let e = want_code(
        agent_report(&mut h, &c.who, "r-4", vec![nb_finding("afterthought")]),
        Code::Gate,
    );
    assert!(e.message.contains("already complete"), "{}", e.message);
    assert_eq!(
        h.eng.attempt_terminal(&c.attempt.id).expect("t").as_deref(),
        Some("r-3")
    );
    let log = h
        .eng
        .query(|tx| accord_engine::report::attempt_log(tx, &c.attempt.id))
        .expect("log");
    assert_eq!(log.requests, vec!["r-1", "r-3"]);
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    assert_eq!(h.job(&j.id).state, JobState::Succeeded);
    assert_eq!(h.board().findings().len(), 1);
    h.run_all();
    assert_eq!(
        h.obj_state().0,
        accord_core::record::ObjectiveState::Completed
    );
}

#[test]
fn derived_request_ids_replay_duplicates() {
    let mut h = Harness::new("derived_request_ids_replay_duplicates");
    h.create(vec![]);
    // The user must send a request ID.
    want_code(
        agent_report(&mut h, &Identity::User, "", vec![nb_finding("x")]),
        Code::Invalid,
    );
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    let changes = vec![nb_finding("one")];
    let r1 = agent_report(&mut h, &c.who, "", changes.clone()).expect("r1");
    let want = derived_request_id(&c.attempt.id, &changes);
    assert_eq!(r1.request_id, want);
    assert!(want.starts_with(&format!("att:{}:", c.attempt.id)));
    assert_eq!(want.len(), format!("att:{}:", c.attempt.id).len() + 16);
    let seq = h.max_seq();
    // A resent report is a replay that writes nothing.
    let r2 = agent_report(&mut h, &c.who, "", changes.clone()).expect("r2");
    assert!(r2.replayed);
    assert_eq!((r2.first_seq, r2.last_seq), (r1.first_seq, r1.last_seq));
    assert_eq!(h.max_seq(), seq);
    assert_eq!(h.board().findings().len(), 1);
    // Key order does not change the derived ID.
    let mut reordered = changes[0].clone();
    let v = reordered.data.take().expect("data");
    let s = serde_json::to_string(&v).expect("json");
    let mut m: Vec<(String, serde_json::Value)> =
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&s)
            .expect("map")
            .into_iter()
            .collect();
    m.reverse();
    reordered.data = Some(serde_json::Value::Object(m.into_iter().collect()));
    assert_eq!(derived_request_id(&c.attempt.id, &[reordered]), want);
    // Different content, different ID.
    let r3 = agent_report(&mut h, &c.who, "", vec![nb_finding("two")]).expect("r3");
    assert_ne!(r3.request_id, r1.request_id);
    assert!(!r3.replayed);
    // Another attempt sending the same content gets its own ID.
    assert_ne!(derived_request_id("att_other", &changes), want);
}

#[test]
fn worker_commit_ignored_with_inspector() {
    let mut h = Harness::new("worker_commit_ignored_with_inspector");
    h.mirror_inspector = false;
    h.create(vec![]);
    let imp = h.run_until(JobKind::Implement);
    let task = imp.subject_id.clone();
    let obj = h.obj.clone();
    h.inspector.set_task(
        &obj,
        &task,
        ObservedCommit {
            base: "obsbase".into(),
            head: "obshead".into(),
            branch: "accord/observed".into(),
        },
    );
    h.run_job(&imp).expect("implement");
    let t = h.task_data(&task);
    assert_eq!(t.candidate_commit, "obshead", "worker commit not ignored");
    assert_eq!(t.base_commit, "obsbase");
    assert_eq!(t.branch, "accord/observed");
    assert_eq!(h.rec(&task).state, TaskState::InReview.as_str());
    // Nothing committed (HEAD == base) is refused.
    let rv = h.run_until(JobKind::Review);
    let commit = t.candidate_commit.clone();
    h.on.insert(
        JobKind::Review,
        Box::new(move |h: &mut Harness, j: &accord_core::Job| {
            vec![challenge_change(h, &j.subject_id, &commit, "redo")]
        }),
    );
    h.run_job(&rv).expect("review");
    let imp2 = h.run_until(JobKind::Implement);
    h.inspector.set_task(
        &obj,
        &task,
        ObservedCommit {
            base: "obsbase".into(),
            head: "obsbase".into(),
            branch: "accord/observed".into(),
        },
    );
    let c = h.claim(&imp2.id);
    let sub = ch_id(
        Op::TaskSubmit,
        &task,
        &TaskSubmit {
            data: None,
            candidate_commit: "claimed".into(),
            summary: "s".into(),
            base_commit: "base0".into(),
            branch: "x".into(),
        },
    );
    let rid = c.attempt.request_id.clone();
    want_code(agent_report(&mut h, &c.who, &rid, vec![sub]), Code::Gate);
    h.finish(&c, OutcomeKind::Abandoned, "", "");
    assert_eq!(h.task_data(&task).candidate_commit, "obshead");
}

#[test]
fn approve_with_blocking_finding_is_downgraded() {
    let mut h = Harness::new("approve_with_blocking_finding_is_downgraded");
    h.create(vec![]);
    let rv = h.run_until(JobKind::Review);
    let task = rv.subject_id.clone();
    let commit = h.task_data(&task).candidate_commit;
    let c = h.claim(&rv.id);
    // Same report: finding then approve.
    let f = ch(
        Op::FindingOpen,
        &FindingOpen {
            title: "drops the header".into(),
            detail: "d".into(),
            route: Route::Code,
            severity: Severity::Blocking,
            criteria: vec![],
            task_id: task.clone(),
            phase: String::new(),
        },
    );
    let a = approve_change(&h, &task, &commit);
    agent_report(&mut h, &c.who, "dg-1", vec![f, a]).expect("report");
    let b = h.board();
    let ap = b
        .approvals_for(&task)
        .into_iter()
        .last()
        .expect("approval")
        .clone();
    assert_eq!(ap.data.verdict, Verdict::Challenge);
    assert!(
        ap.data.rationale.contains("downgraded"),
        "{}",
        ap.data.rationale
    );
    assert!(ap.data.rationale.contains("drops the header"));
    assert_ne!(h.rec(&task).state, TaskState::Approved.as_str());
    h.finish(&c, OutcomeKind::Succeeded, "", "");

    // Earlier report of the same attempt opened the blocking finding.
    let mut h = Harness::new("approve_downgraded_across_reports");
    h.create(vec![]);
    let rv = h.run_until(JobKind::Review);
    let task = rv.subject_id.clone();
    let commit = h.task_data(&task).candidate_commit;
    let c = h.claim(&rv.id);
    let f = ch(
        Op::FindingOpen,
        &FindingOpen {
            title: "leaks a file handle".into(),
            detail: "d".into(),
            route: Route::Code,
            severity: Severity::Blocking,
            criteria: vec![],
            task_id: task.clone(),
            phase: String::new(),
        },
    );
    agent_report(&mut h, &c.who, "dg-2", vec![f]).expect("finding");
    let a = approve_change(&h, &task, &commit);
    agent_report(&mut h, &c.who, "dg-3", vec![a]).expect("approve");
    let ap = h
        .board()
        .approvals_for(&task)
        .into_iter()
        .last()
        .expect("approval")
        .clone();
    assert_eq!(ap.data.verdict, Verdict::Challenge);
    assert!(ap.data.rationale.contains("leaks a file handle"));
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    // The user is never downgraded.
    let mut h = Harness::new("user_approve_not_downgraded");
    h.create(vec![]);
    let rv = h.run_until(JobKind::Review);
    let task = rv.subject_id.clone();
    let commit = h.task_data(&task).candidate_commit;
    let a = approve_change(&h, &task, &commit);
    h.must_user(vec![
        ch(
            Op::FindingOpen,
            &FindingOpen {
                title: "user nit".into(),
                detail: "d".into(),
                route: Route::Code,
                severity: Severity::Blocking,
                criteria: vec![],
                task_id: task.clone(),
                phase: String::new(),
            },
        ),
        a,
    ]);
    let ap = h
        .board()
        .approvals_for(&task)
        .into_iter()
        .last()
        .expect("approval")
        .clone();
    assert_eq!(ap.data.verdict, Verdict::Approve);
}

#[test]
fn verify_complete_rules() {
    let mut h = Harness::new("verify_complete_rules");
    h.create(vec![]);
    let v = h.run_until(JobKind::Verify);
    let crits = h.crit_ids();
    let c = h.claim(&v.id);
    let done = || {
        ch(
            Op::VerifyComplete,
            &VerifyComplete {
                data: None,
                summary: "s".into(),
            },
        )
    };
    let full = verify_changes(&v, &[]);
    let ev = |i: usize| full[i].clone();
    // No evidence at all.
    want_code(
        agent_report(&mut h, &c.who, "v-1", vec![done()]),
        Code::Gate,
    );
    // Evidence for the first criterion in an earlier report counts.
    agent_report(&mut h, &c.who, "v-2", vec![ev(0)]).expect("evidence");
    let e = want_code(
        agent_report(&mut h, &c.who, "v-3", vec![done()]),
        Code::Gate,
    );
    assert!(e.message.contains(&crits[1]), "{}", e.message);
    assert!(!e.message.contains(&crits[0]), "{}", e.message);
    assert_eq!(h.eng.attempt_terminal(&c.attempt.id).expect("t"), None);
    // A finding naming the second criterion explains it.
    let f = ch(
        Op::FindingOpen,
        &FindingOpen {
            title: "cannot run the system check here".into(),
            detail: "no display".into(),
            route: Route::Code,
            severity: Severity::NonBlocking,
            criteria: vec![crits[1].clone()],
            task_id: String::new(),
            phase: String::new(),
        },
    );
    agent_report(&mut h, &c.who, "v-4", vec![f, done()]).expect("complete");
    assert_eq!(
        h.eng.attempt_terminal(&c.attempt.id).expect("t").as_deref(),
        Some("v-4")
    );
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    // Only the tester may complete verification.
    let rid = h.req_id();
    want_code(
        agent_report(&mut h, &Identity::User, &rid, vec![done()]),
        Code::Forbidden,
    );

    // A non-required criterion needs no evidence; an objective-wide
    // question explains everything.
    let mut h = Harness::new("verify_complete_rules_question");
    h.create(vec![
        Criterion {
            text: "required".into(),
            required: true,
            check: CheckLevel::System,
        },
        Criterion {
            text: "optional".into(),
            required: false,
            check: CheckLevel::System,
        },
    ]);
    let v = h.run_until(JobKind::Verify);
    let c = h.claim(&v.id);
    let full = verify_changes(&v, &[]);
    agent_report(&mut h, &c.who, "w-1", vec![full[0].clone(), done()]).expect("optional skipped");
    h.finish(&c, OutcomeKind::Succeeded, "", "");
}

// ---------------------------------------------------------------- dispatch

fn drain(
    rx: &mut tokio::sync::broadcast::Receiver<accord_engine::Committed>,
) -> Vec<accord_engine::Committed> {
    let mut out = vec![];
    loop {
        match rx.try_recv() {
            Ok(c) => out.push(c),
            Err(TryRecvError::Empty | TryRecvError::Closed) => return out,
            Err(TryRecvError::Lagged(_)) => {}
        }
    }
}

#[test]
fn dispatch_once_per_commit() {
    let mut h = Harness::new("dispatch_once_per_commit");
    h.create(vec![]);
    let mut rx = h.eng.subscribe();
    let crit = Criterion {
        text: "more".into(),
        required: false,
        check: CheckLevel::default(),
    };
    let req = ReportRequest {
        request_id: "d-1".into(),
        objective_id: h.obj.clone(),
        changes: vec![ch(Op::CriterionAdd, &crit)],
        ..Default::default()
    };
    let r = h.eng.report(&Identity::User, req.clone()).expect("report");
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].objective_id, h.obj);
    assert_eq!(
        (got[0].first_seq, got[0].last_seq),
        (r.first_seq, r.last_seq)
    );
    // Replays, failed reports, acks and reads dispatch nothing.
    let r2 = h.eng.report(&Identity::User, req).expect("replay");
    assert!(r2.replayed);
    want_code(
        h.user(vec![ch(
            Op::CriterionAdd,
            &serde_json::json!({"check": "bogus"}),
        )]),
        Code::Invalid,
    );
    h.eng
        .ack(
            &Identity::User,
            AckRequest {
                consumer: "x".into(),
                objective_id: h.obj.clone(),
                seq: 3,
            },
        )
        .expect("ack");
    let _ = h.eng.view(
        &Identity::User,
        ViewRequest {
            objective_id: h.obj.clone(),
            view: ViewName::Overview,
        },
    );
    assert!(drain(&mut rx).is_empty());
    // A worker report and its finish_attempt are one notice each.
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    assert_eq!(drain(&mut rx).len(), 0, "claim wrote no events");
    let rid = c.attempt.request_id.clone();
    let r = agent_report(&mut h, &c.who, &rid, vec![brief("s")]).expect("brief");
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].first_seq, got[0].last_seq),
        (r.first_seq, r.last_seq)
    );
    let seq = h.max_seq();
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].first_seq, seq + 1);
    assert_eq!(got[0].last_seq, h.max_seq());
    // An idempotent finish dispatches nothing.
    h.finish(&c, OutcomeKind::Succeeded, "", "");
    assert!(drain(&mut rx).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_events_returns_on_commit_and_on_timeout() {
    let mut h = Harness::new("wait_events_returns_on_commit_and_on_timeout");
    h.create(vec![]);
    let newest = h.max_seq();
    h.eng
        .ack(
            &Identity::User,
            AckRequest {
                consumer: "w".into(),
                objective_id: h.obj.clone(),
                seq: newest,
            },
        )
        .expect("ack");
    let req = EventsRequest {
        consumer: "w".into(),
        objective_id: h.obj.clone(),
        ..Default::default()
    };
    // Timeout: an empty page.
    let t0 = std::time::Instant::now();
    let p = h
        .eng
        .wait_events(&Identity::User, req.clone(), StdDuration::from_millis(100))
        .await
        .expect("wait");
    assert!(p.events.is_empty());
    assert_eq!(p.cursor, newest);
    assert!(t0.elapsed() >= StdDuration::from_millis(90));
    // A commit wakes the waiter.
    let eng = h.eng.clone();
    let waiter = tokio::spawn({
        let req = req.clone();
        async move {
            eng.wait_events(&Identity::User, req, StdDuration::from_secs(20))
                .await
        }
    });
    tokio::time::sleep(StdDuration::from_millis(50)).await;
    let t1 = std::time::Instant::now();
    let r = h
        .user(vec![ch(
            Op::CriterionAdd,
            &Criterion {
                text: "wake".into(),
                required: false,
                check: CheckLevel::default(),
            },
        )])
        .expect("report");
    let p = waiter.await.expect("join").expect("wait");
    assert!(
        t1.elapsed() < StdDuration::from_secs(10),
        "waited for timeout"
    );
    assert!(!p.events.is_empty());
    assert_eq!(p.events[0].seq, r.first_seq);
    // Events already pending return at once.
    let p = h
        .eng
        .wait_events(&Identity::User, req, StdDuration::from_secs(20))
        .await
        .expect("wait");
    assert!(!p.events.is_empty());
    // Agents wait on their own consumer.
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    let areq = EventsRequest {
        consumer: j.assignment_id.clone(),
        ..Default::default()
    };
    let p = h
        .eng
        .wait_events(&c.who, areq, StdDuration::from_millis(10))
        .await
        .expect("agent wait");
    assert!(p.events.iter().all(|e| e.objective_id == h.obj));
}

#[test]
fn reads_never_write() {
    let mut h = Harness::new("reads_never_write");
    h.create(vec![]);
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    let seq = h.max_seq();
    let meta_before = h
        .eng
        .query(|tx| Ok(tx.get_meta(&format!("engine.attempt.{}", c.attempt.id))?))
        .expect("meta");
    let mut rx = h.eng.subscribe();
    for who in [Identity::User, c.who.clone()] {
        let _ = h.eng.authenticate(Some(&c.token));
        let _ = h.eng.allowed_ops(&who);
        let _ = h.eng.attempt_terminal(&c.attempt.id);
        let _ = h.eng.list_objectives(&who);
        let _ = h.eng.activity(&who, &h.obj);
        let _ = h.eng.status(&who);
        let consumer = match &who {
            Identity::User | Identity::Client { .. } => "reader".to_string(),
            Identity::Attempt { assignment_id, .. } => assignment_id.clone(),
        };
        let _ = h.eng.events(
            &who,
            EventsRequest {
                consumer,
                objective_id: if who == Identity::User {
                    h.obj.clone()
                } else {
                    String::new()
                },
                ..Default::default()
            },
        );
        for v in ViewName::ALL {
            let _ = h.eng.view(
                &who,
                ViewRequest {
                    objective_id: h.obj.clone(),
                    view: *v,
                },
            );
        }
    }
    assert_eq!(h.max_seq(), seq);
    assert!(drain(&mut rx).is_empty());
    let meta_after = h
        .eng
        .query(|tx| Ok(tx.get_meta(&format!("engine.attempt.{}", c.attempt.id))?))
        .expect("meta");
    assert_eq!(meta_before, meta_after);
    assert!(
        h.eng
            .query(|tx| Ok(tx.get_cursor("reader")?))
            .expect("cursor")
            .is_none(),
        "events created a cursor"
    );
}

#[test]
fn client_report_audit_preserves_user_receipt_replay() {
    let mut h = Harness::new("client_report_audit");
    h.create(vec![]);
    let token = accord_core::client_token::issue(h.dir.path(), "writer").unwrap();
    let client = h.eng.authenticate(Some(&token)).unwrap();
    let changes = vec![nb_finding("audit")];
    let legacy = agent_report(&mut h, &Identity::User, "legacy", changes.clone()).unwrap();
    let replay = agent_report(&mut h, &client, "legacy", changes.clone()).unwrap();
    assert!(replay.replayed);
    assert_eq!(legacy.last_seq, replay.last_seq);
    let report = agent_report(&mut h, &client, "named", changes).unwrap();
    let (events, _) = h
        .store
        .read(|tx| tx.events_after(&h.obj, report.first_seq - 1, 0))
        .unwrap();
    let event = events.iter().find(|e| e.seq == report.last_seq).unwrap();
    assert_eq!(event.actor, "user:client:writer");
    assert_eq!(
        event.actor.parse::<accord_core::Actor>().unwrap(),
        client.actor()
    );
    assert!(!serde_json::to_string(&events).unwrap().contains(&token));
}
