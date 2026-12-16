//! Scheduler and executor tests. Workers are fake providers that report by calling the
//! engine as their attempt identity.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use accord_core::config::{ConfigOverrides, VerificationEnv};
use accord_core::ops::{FindingOpen, PlanTask};
use accord_core::record::{
    CandidateState, ObjectiveState, QuestionState, Route, Severity, TaskState,
};
use accord_core::{AttemptState, Code, EventType, Identity, JobKind, JobState, Op, ids};
use accord_provider::{Access, CancellationToken, ProviderError, RunResult};
use accord_sched::tools;
use common::*;

fn research_job(fx: &Fx, obj: &str) -> accord_core::Job {
    fx.jobs_of(obj, JobKind::Research)
        .into_iter()
        .next()
        .expect("research job")
}

/// A worker that exits without reporting.
fn silent() -> Behavior {
    behave(|c: Ctx| async move { Ok(c.ok()) })
}

/// An objective whose researcher runs on codex (a plan with the
/// researcher's profile changed; per-objective roles no longer exist).
fn create_codex_research(fx: &Fx) -> String {
    fx.add_plan("codex-research", |y| {
        y.replacen(
            "description: Writes the research brief.\n    profile: claude",
            "description: Writes the research brief.\n    profile: codex",
            1,
        )
    });
    fx.create_plan("codex-research")
}

fn running_per_provider(fx: &Fx) -> (usize, usize) {
    let mut c = (0, 0);
    for a in fx.running_attempts() {
        let j = fx.job(&a.job_id);
        let asg = fx
            .eng
            .query(|tx| Ok(tx.get_assignment(&j.assignment_id)?))
            .unwrap();
        if asg.provider == "claude" {
            c.0 += 1;
        } else {
            c.1 += 1;
        }
    }
    c
}

// ---------------------------------------------------------------- claims

#[tokio::test(flavor = "multi_thread")]
async fn saturated_queue_skips_admission_and_pages_past_ineligible_jobs() {
    let mut cfg = test_config();
    cfg.limits.max_concurrent_jobs = 1;
    let fx = Fx::with_config(cfg);
    let gate = Gate::new();
    fx.set_all(gate.behavior());
    let first = fx.create(None);
    let template = research_job(&fx, &first);
    assert_eq!(fx.sched.tick_once().await.unwrap(), 1);
    let later = fx.create(None);
    let eligible = research_job(&fx, &later);
    fx.eng
        .exec(|tx| {
            let rec = tx.get_record(&first)?;
            for i in 0..1000 {
                let mut paused = rec.clone();
                paused.id = format!("paused-{i}");
                paused.objective_id = paused.id.clone();
                paused.state = "paused".into();
                tx.create_record(paused, "user", "")?;
                let mut job = template.clone();
                job.id = format!("backlog-{i}");
                job.dedupe_key = job.id.clone();
                job.objective_id = format!("paused-{i}");
                job.created_at = eligible.created_at - time::Duration::seconds(1);
                tx.insert_job(&job)?;
            }
            Ok(())
        })
        .unwrap();
    // Every admission of an unpinned objective writes its repository pin.
    let pins = || {
        fx.eng
            .query(|tx| {
                let mut count = 0;
                for i in 0..1000 {
                    count += usize::from(
                        tx.get_meta(&format!("engine.repository.paused-{i}"))?
                            .is_some(),
                    );
                }
                Ok(count)
            })
            .unwrap()
    };
    assert_eq!(fx.sched.tick_once().await.unwrap(), 0);
    assert_eq!(pins(), 0);
    gate.open();
    fx.sched.wait_idle().await;
    let mut previous = 0;
    for _ in 0..35 {
        fx.sched.tick_once().await.unwrap();
        fx.sched.wait_idle().await;
        let current = pins();
        assert!(
            current - previous <= 32,
            "admission writes exceeded one page"
        );
        previous = current;
        if fx.job(&eligible.id).attempts > 0 {
            return;
        }
    }
    panic!("later eligible job starved");
}

#[tokio::test(flavor = "multi_thread")]
async fn claim_respects_global_and_provider_limits() {
    let mut cfg = test_config();
    cfg.limits.max_concurrent_jobs = 3;
    cfg.limits.max_concurrent_provider = 2;
    let fx = Fx::with_config(cfg);
    let g = Gate::new();
    fx.set_all(g.behavior());
    for _ in 0..3 {
        fx.create(None);
    }
    for _ in 0..2 {
        create_codex_research(&fx);
    }
    let n = fx.sched.tick_once().await.unwrap();
    assert_eq!(n, 3, "first tick");
    // claude limit 2 and global 3 reached.
    assert_eq!(running_per_provider(&fx), (2, 1));
    assert_eq!(
        fx.sched.tick_once().await.unwrap(),
        0,
        "claimed at the limit"
    );
    assert_eq!(fx.sched.running(), 3);
    g.open();
    fx.sched.wait_idle().await;
    let n = fx.tick().await;
    assert!(n >= 2, "after release claimed {n}");
    for _ in 0..5 {
        fx.sched.tick_once().await.unwrap();
        let (c, x) = running_per_provider(&fx);
        assert!(c <= 2 && x <= 2 && c + x <= 3, "limits broken: {c} {x}");
    }
    fx.sched.wait_idle().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrency_limits_come_from_the_service_config_only() {
    let mut cfg = test_config();
    cfg.limits.max_concurrent_jobs = 1;
    let fx = Fx::with_config(cfg);
    let g = Gate::new();
    fx.set_all(g.behavior());
    let objs = [fx.create(None), fx.create(None)];
    // Overrides that set the service-wide limits are rejected on create and
    // update; one stored anyway (e.g. written before the rule) is ignored.
    for obj in &objs {
        fx.eng
            .exec(|tx| {
                let r = tx.get_record(obj)?;
                let mut od = r.decode::<accord_core::record::Objective>()?;
                od.overrides = Some(ConfigOverrides {
                    limits: Some(accord_core::config::Limits {
                        max_concurrent_jobs: 10,
                        max_concurrent_provider: 10,
                        ..Default::default()
                    }),
                    ..Default::default()
                });
                let data = serde_json::to_value(&od).expect("json");
                tx.update_record(
                    obj,
                    None,
                    &r.state,
                    Some(&data),
                    "user",
                    &ids::new_request_id(),
                )?;
                Ok(())
            })
            .unwrap();
    }
    assert_eq!(fx.sched.tick_once().await.unwrap(), 1, "service limit 1");
    assert_eq!(
        fx.sched.tick_once().await.unwrap(),
        0,
        "at the service limit"
    );
    g.open();
    fx.sched.wait_idle().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn claim_respects_objective_state() {
    for (state, want) in [
        ("active", 1),
        ("waiting_input", 1),
        ("paused", 0),
        ("blocked", 0),
        ("failed", 0),
        ("completed", 0),
        ("cancelled", 0),
    ] {
        let fx = Fx::new();
        let obj = fx.create(None);
        fx.set_record_state(&obj, state);
        assert_eq!(fx.tick().await, want, "state {state}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claim_one_job_per_workspace() {
    let fx = Fx::new();
    let g = Gate::new();
    fx.set_all(g.behavior());
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    // A second job on the same read-only workspace (same assignment).
    fx.eng
        .exec(|tx| {
            let mut j2 = j.clone();
            j2.id = "job_second".into();
            j2.dedupe_key = "second".into();
            tx.insert_job(&j2)?;
            Ok(())
        })
        .unwrap();
    assert_eq!(fx.sched.tick_once().await.unwrap(), 1);
    assert_eq!(fx.sched.tick_once().await.unwrap(), 0, "busy workspace");
    g.open();
    fx.sched.wait_idle().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn budget_exhausted_is_reported_not_claimed() {
    let mut cfg = test_config();
    cfg.limits.max_objective_attempts = 1;
    let fx = Fx::with_config(cfg);
    fx.set_all(silent());
    let obj = fx.create(None);
    assert_eq!(fx.tick().await, 1);
    let j = research_job(&fx, &obj);
    assert_eq!(
        fx.job(&j.id).state,
        JobState::Queued,
        "re-queued after the failure"
    );
    tokio::time::sleep(Duration::from_millis(10)).await;
    for _ in 0..2 {
        assert_eq!(fx.tick().await, 0, "claimed beyond the attempt budget");
    }
    let b = fx.board(&obj);
    assert_eq!(b.objective_state(), ObjectiveState::Failed);
    assert!(
        b.objective_data()
            .status_reason
            .contains("attempt budget exhausted"),
        "{}",
        b.objective_data().status_reason
    );
    assert_eq!(fx.job(&j.id).state, JobState::Cancelled);
}

#[tokio::test(flavor = "multi_thread")]
async fn final_budgeted_attempt_can_report_before_remaining_work_fails() {
    let mut cfg = test_config();
    cfg.limits.max_objective_attempts = 6;
    let fx = Fx::with_config(cfg);
    *fx.hooks.plan.lock().unwrap() = Some(Arc::new(three_task_plan));
    let obj = fx.create(None);
    for _ in 0..5 {
        assert_eq!(fx.tick().await, 1);
    }
    let g = Gate::new();
    fx.set_all(g.behavior());
    assert_eq!(fx.sched.tick_once().await.unwrap(), 1);
    g.started().await;
    assert_eq!(fx.sched.tick_once().await.unwrap(), 0);
    assert_eq!(fx.obj_state(&obj), ObjectiveState::Active);
    g.open();
    fx.sched.wait_idle().await;
    assert!(
        fx.jobs_of(&obj, JobKind::Implement)
            .iter()
            .any(|j| j.state == JobState::Succeeded)
    );
    assert_eq!(fx.tick().await, 0);
    assert_eq!(fx.obj_state(&obj), ObjectiveState::Failed);
}

#[tokio::test(flavor = "multi_thread")]
async fn final_budgeted_attempt_that_parks_frees_capacity() {
    let mut cfg = test_config();
    cfg.limits.max_objective_attempts = 6;
    let fx = Fx::with_config(cfg);
    *fx.hooks.plan.lock().unwrap() = Some(Arc::new(three_task_plan));
    let obj = fx.create(None);
    for _ in 0..5 {
        assert_eq!(fx.tick().await, 1);
    }
    fx.set_all(behave(|c: Ctx| async move {
        let ask = accord_core::ops::QuestionAsk {
            title: "Which input should this task use?".into(),
            context: "Two formats are available".into(),
            recommendation: "Use the existing format".into(),
            ..Default::default()
        };
        c.report(vec![ch(Op::QuestionAsk, &ask)])
            .await
            .expect("ask");
        Ok(c.ok())
    }));
    assert_eq!(fx.tick().await, 1);
    assert!(
        fx.jobs_of(&obj, JobKind::Implement)
            .iter()
            .any(|j| j.state == JobState::Waiting)
    );
    assert_eq!(
        fx.eng.query(|tx| Ok(tx.objective_usage(&obj)?.0)).unwrap(),
        5
    );
    assert_eq!(fx.tick().await, 1, "the other ready task can run");
}

#[tokio::test(flavor = "multi_thread")]
async fn cost_budget_exhausted() {
    let mut cfg = test_config();
    cfg.limits.max_objective_cost_usd = 0.005;
    let fx = Fx::with_config(cfg);
    fx.set_all(behave(|c: Ctx| async move {
        Err(ProviderError::Exit {
            code: 1,
            stderr_tail: String::new(),
            message: "boom".into(),
            partial: Some(Box::new(RunResult {
                cost_usd: 0.01,
                session_id: c.inv.session_id.clone(),
                ..RunResult::default()
            })),
        })
    }));
    let obj = fx.create(None);
    assert_eq!(fx.tick().await, 1);
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(fx.tick().await, 0, "claimed beyond the cost budget");
    let b = fx.board(&obj);
    assert_eq!(b.objective_state(), ObjectiveState::Failed);
    assert!(
        b.objective_data()
            .status_reason
            .contains("cost budget exhausted")
    );
}

// ---------------------------------------------------------------- full objective

/// Three tasks created in reverse dependency order: "second" depends on
/// "first"; "third" is independent.
fn three_task_plan(b: &accord_board::Board) -> Vec<PlanTask> {
    let crits: Vec<String> = b
        .active_criteria()
        .iter()
        .map(|c| c.rec.id.clone())
        .collect();
    let t = |key: &str, deps: &[&str], crits: Vec<String>| PlanTask {
        key: key.into(),
        title: format!("Task {key}"),
        description: format!("do {key}"),
        criteria: crits,
        deps: deps.iter().map(|d| (*d).to_owned()).collect(),
        tests: "cargo test".into(),
    };
    vec![
        t("second", &["first"], vec![crits[0].clone()]),
        t("first", &[], vec![crits[0].clone()]),
        t("third", &[], vec![crits[1].clone()]),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn full_objective_end_to_end() {
    let fx = Fx::new();
    *fx.hooks.plan.lock().unwrap() = Some(Arc::new(three_task_plan));
    *fx.hooks.review_rationale.lock().unwrap() = Some("REVIEW-VERDICT-XYZ".into());
    let dep_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let tokens = Arc::new(Mutex::new(Vec::<String>::new()));
    {
        let (dep_seen, tokens) = (dep_seen.clone(), tokens.clone());
        fx.set_all(behave(move |c: Ctx| {
            let (dep_seen, tokens) = (dep_seen.clone(), tokens.clone());
            async move {
                // The token is valid while the attempt runs.
                assert!(c.who().is_ok(), "token rejected during the run");
                tokens.lock().unwrap().push(c.inv.mcp.bearer_token.clone());
                let job = c.job.clone().expect("job");
                if job.kind != JobKind::Implement {
                    c.play()
                        .await
                        .map_err(|e| ProviderError::Config(format!("{e:?}")))?;
                    return Ok(c.ok());
                }
                let b = c.eng.board(&job.objective_id).unwrap();
                let key = b.task_by_id(&job.subject_id).unwrap().rec.key.clone();
                // Dependency commits are merged into the worktree.
                if key == "second" {
                    let first = b.tasks().iter().find(|t| t.rec.key == "first").unwrap();
                    if c.inv
                        .work_dir
                        .join(format!("{}.txt", first.rec.id))
                        .exists()
                    {
                        dep_seen.lock().unwrap().push(key.clone());
                    }
                }
                // "third" leaves its work uncommitted: the service commits it.
                implement_in(&c.inv.work_dir, &job.subject_id, key != "third");
                let sub = accord_core::ops::TaskSubmit {
                    data: None,
                    candidate_commit: "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".into(),
                    summary: "IMPL-SUMMARY".into(),
                    base_commit: "bogus".into(),
                    branch: "bogus".into(),
                };
                c.report(vec![ch_id(Op::TaskSubmit, &job.subject_id, &sub)])
                    .await
                    .map_err(|e| ProviderError::Config(format!("{e:?}")))?;
                Ok(c.ok())
            }
        }));
    }
    let obj = fx.create(None);
    let (stop, h) = fx.start();
    fx.wait_for("objective completed", 60, |fx| {
        fx.obj_state(&obj) == ObjectiveState::Completed
    })
    .await;
    // Shutdown deliberately leaves active workers for restart recovery.
    // Wait for the terminal attempt to finish log and worktree cleanup.
    fx.sched.wait_idle().await;
    stop.cancel();
    h.await.unwrap();

    let b = fx.board(&obj);
    assert_eq!(b.tasks().len(), 3);
    for t in b.tasks() {
        assert_eq!(t.state, TaskState::Approved);
        // Observed, not claimed: the task branch head in the repository.
        let head = git(
            &fx.repo,
            &["rev-parse", &format!("accord/{obj}/{}", t.rec.id)],
        );
        assert_eq!(t.data.candidate_commit, head, "task {}", t.rec.key);
        assert_ne!(t.data.base_commit, "bogus");
        assert_eq!(t.data.branch, format!("accord/{obj}/{}", t.rec.id));
    }
    let third = b.tasks().iter().find(|t| t.rec.key == "third").unwrap();
    let author = git(
        &fx.repo,
        &["log", "-1", "--format=%an", &third.data.candidate_commit],
    );
    assert_eq!(author, accord_sched::IMPLEMENTER_AUTHOR);
    assert_eq!(*dep_seen.lock().unwrap(), vec!["second".to_owned()]);

    // Integration merged the approved commits in dependency order.
    let cand = b
        .candidates()
        .iter()
        .find(|c| c.state == CandidateState::Built)
        .unwrap();
    let order: Vec<String> = cand
        .data
        .tasks
        .iter()
        .map(|tc| b.task_by_id(&tc.task_id).unwrap().rec.key.clone())
        .collect();
    let int_head = git(
        &fx.repo,
        &["rev-parse", &format!("accord/{obj}/integration")],
    );
    assert_eq!(cand.data.commit, int_head);
    let msgs = git(
        &fx.repo,
        &[
            "log",
            "--first-parent",
            "--format=%s",
            &format!("{}..{int_head}", fx.base),
        ],
    );
    let key_of = |commit: &str| {
        b.tasks()
            .iter()
            .find(|t| t.data.candidate_commit == commit)
            .map(|t| t.rec.key.clone())
            .unwrap()
    };
    let merged: Vec<String> = msgs
        .lines()
        .rev()
        .map(|l| key_of(l.trim_start_matches("accord: merge ")))
        .collect();
    // Dependency order: "second" depends on "first"; "third" is independent.
    let pos = |k: &str| merged.iter().position(|m| m == k).expect(k);
    assert_eq!(merged.len(), 3, "{merged:?}");
    assert!(pos("first") < pos("second"), "{merged:?}");
    assert_eq!(
        merged, order,
        "merge order matches the candidate's task list"
    );

    // Every job kind ran; prompts name the right tools.
    let calls = fx.all_calls();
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
        assert!(calls.iter().any(|c| c.kind == Some(k)), "{k} never ran");
    }
    for c in &calls {
        let k = c.kind.unwrap();
        let sys = &c.inv.system_prompt;
        assert!(sys.contains(tools::CHECKIN.name), "{k}: no checkin");
        assert!(
            sys.contains(accord_sched::TRUST_BOUNDARY),
            "{k}: no trust boundary"
        );
        for t in tools::terminal_tools(k) {
            assert!(sys.contains(t.name), "{k}: no {}", t.name);
        }
        for other in [
            tools::SUBMIT_BRIEF,
            tools::SUBMIT_PLAN,
            tools::RECORD_CANDIDATE,
        ] {
            if !tools::terminal_tools(k).contains(&other) {
                assert!(!sys.contains(other.name), "{k} names {}", other.name);
            }
        }
        assert!(!sys.contains("JSON object"), "{k}: old output contract");
        assert_eq!(c.inv.mcp.name, "accord");
        assert_eq!(c.inv.mcp.url, MCP_URL);
        let tok = &c.inv.mcp.bearer_token;
        assert!(!c.inv.prompt.contains(tok.as_str()) && !sys.contains(tok.as_str()));
        let ro = matches!(
            k,
            JobKind::Research
                | JobKind::Design
                | JobKind::Challenge
                | JobKind::Plan
                | JobKind::PlanCheck
        );
        assert_eq!(c.inv.access == Access::ReadOnly, ro, "{k} access");
        assert_eq!(c.inv.allow_network, k == JobKind::Research, "{k} network");
        assert!(!c.inv.timeout.is_zero() && c.inv.timeout <= Duration::from_secs(60));
    }
    let v = fx.calls_of(JobKind::Verify);
    assert!(v[0].inv.system_prompt.contains(tools::RECORD_EVIDENCE.name));
    let imp = &fx.calls_of(JobKind::Implement)[0].inv.allow_shell;
    assert!(imp.iter().any(|s| s == "git commit"));

    // The tester sees no review judgement.
    let p = &v[0].inv.prompt;
    for banned in [
        "REVIEW-VERDICT-XYZ",
        "IMPL-SUMMARY",
        "INTEGRATOR-NOTES-XYZ",
        "Task first",
    ] {
        assert!(!p.contains(banned), "tester prompt contains {banned:?}");
    }
    for c in b.active_criteria() {
        assert!(p.contains(&c.rec.id) && p.contains(&c.data.text));
    }
    assert!(p.contains(&cand.rec.id));

    // Tokens are rejected once the attempt ended; never stored in logs.
    for t in tokens.lock().unwrap().iter() {
        assert_eq!(
            fx.eng.authenticate(Some(t)).unwrap_err().code,
            Code::Unauthorized
        );
    }
    // Every attempt finished exactly once, with its log stored.
    for j in fx.jobs(&obj) {
        for a in fx.attempts(&j.id) {
            assert_ne!(a.state, AttemptState::Running);
            if a.state == AttemptState::Succeeded {
                assert!(a.log.is_some(), "attempt {} without log", a.id);
                assert!(!a.session_id.is_empty());
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn corrective_task_starts_from_failing_candidate() {
    let fx = Fx::new();
    let starts = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let verifies = Arc::new(Mutex::new(0));
    {
        let (starts, verifies) = (starts.clone(), verifies.clone());
        fx.set_all(behave(move |c: Ctx| {
            let (starts, verifies) = (starts.clone(), verifies.clone());
            async move {
                let job = c.job.clone().unwrap();
                let err = |e| ProviderError::Config(format!("{e:?}"));
                match job.kind {
                    JobKind::Implement => {
                        let head = git(&c.inv.work_dir, &["rev-parse", "HEAD"]);
                        starts.lock().unwrap().push((job.subject_id.clone(), head));
                        c.play().await.map_err(err)?;
                    }
                    JobKind::Verify => {
                        let first = {
                            let mut n = verifies.lock().unwrap();
                            *n += 1;
                            *n == 1
                        };
                        if first {
                            let b = c.eng.board(&job.objective_id).unwrap();
                            let crit = b.active_criteria()[0].rec.id.clone();
                            let mut changes = verify_changes(&job, std::slice::from_ref(&crit));
                            let f = FindingOpen {
                                title: "greeting is missing".into(),
                                detail: "prints nothing".into(),
                                route: Route::Code,
                                severity: Severity::Blocking,
                                criteria: vec![crit],
                                task_id: String::new(),
                                phase: String::new(),
                            };
                            changes.insert(changes.len() - 1, ch(Op::FindingOpen, &f));
                            c.report(changes).await.map_err(err)?;
                        } else {
                            c.play().await.map_err(err)?;
                        }
                    }
                    _ => {
                        c.play().await.map_err(err)?;
                    }
                }
                Ok(c.ok())
            }
        }));
    }
    let obj = fx.create(None);
    let (stop, h) = fx.start();
    fx.wait_for("objective completed", 60, |fx| {
        fx.obj_state(&obj) == ObjectiveState::Completed
    })
    .await;
    stop.cancel();
    h.await.unwrap();
    let b = fx.board(&obj);
    let ct = b
        .tasks()
        .iter()
        .find(|t| !t.data.corrects_finding.is_empty())
        .expect("corrective task");
    let failing = b
        .candidates()
        .iter()
        .find(|c| {
            c.rec.id
                == b.finding_by_id(&ct.data.corrects_finding)
                    .unwrap()
                    .data
                    .candidate_id
        })
        .unwrap();
    assert_eq!(ct.data.base_commit, failing.data.commit);
    let starts = starts.lock().unwrap();
    let (_, head) = starts.iter().find(|(t, _)| *t == ct.rec.id).unwrap();
    assert_eq!(*head, failing.data.commit, "corrective worktree start");
    // The corrective prompt explains its starting point.
    let call = fx
        .calls_of(JobKind::Implement)
        .into_iter()
        .find(|c| c.job.as_ref().unwrap().subject_id == ct.rec.id)
        .unwrap();
    assert!(call.inv.prompt.contains("This is a corrective task"));
}

#[tokio::test(flavor = "multi_thread")]
async fn integration_missing_task_commit_is_refused_then_retried() {
    let fx = Fx::new();
    let refusals = Arc::new(Mutex::new(Vec::<String>::new()));
    {
        let refusals = refusals.clone();
        let base = fx.base.clone();
        fx.set_all(behave(move |c: Ctx| {
            let (refusals, base) = (refusals.clone(), base.clone());
            async move {
                let job = c.job.clone().unwrap();
                if job.kind == JobKind::Integrate && refusals.lock().unwrap().is_empty() {
                    // Drop the merged task commit.
                    git(&c.inv.work_dir, &["reset", "-q", "--hard", &base]);
                    let e = c.play().await.expect_err("incomplete integration accepted");
                    refusals.lock().unwrap().push(e.message);
                    return Ok(c.ok());
                }
                c.play()
                    .await
                    .map_err(|e| ProviderError::Config(format!("{e:?}")))?;
                Ok(c.ok())
            }
        }));
    }
    let obj = fx.create(None);
    let (stop, h) = fx.start();
    fx.wait_for("objective completed", 60, |fx| {
        fx.obj_state(&obj) == ObjectiveState::Completed
    })
    .await;
    stop.cancel();
    h.await.unwrap();
    let r = refusals.lock().unwrap();
    assert_eq!(r.len(), 1);
    assert!(
        r[0].contains("does not contain approved task commits"),
        "{}",
        r[0]
    );
    let int = &fx.jobs_of(&obj, JobKind::Integrate)[0];
    let atts = fx.attempts(&int.id);
    assert_eq!(atts.len(), 2);
    assert!(
        atts[0]
            .error
            .contains("without submitting a result via accord_record_candidate")
    );
    assert_eq!(atts[1].state, AttemptState::Succeeded);
}

#[tokio::test(flavor = "multi_thread")]
async fn verify_runs_environment_setup() {
    let mut cfg = test_config();
    cfg.verification_envs.insert(
        "staging".into(),
        VerificationEnv {
            description: "STAGING-ENV".into(),
            setup: vec!["echo prepared > setup.txt".into(), "test -f a.txt".into()],
            env: [("ACCORD_TEST_ENV".to_owned(), "1".to_owned())].into(),
        },
    );
    cfg.verification_envs.insert(
        "broken".into(),
        VerificationEnv {
            description: "BROKEN".into(),
            setup: vec!["echo broken-setup; exit 3".into()],
            env: Default::default(),
        },
    );
    let fx = Fx::with_config(cfg);
    let seen = Arc::new(Mutex::new(Vec::<(bool, Option<String>)>::new()));
    {
        let seen = seen.clone();
        fx.set_all(behave(move |c: Ctx| {
            let seen = seen.clone();
            async move {
                if c.kind == Some(JobKind::Verify) {
                    seen.lock().unwrap().push((
                        c.inv.work_dir.join("setup.txt").exists(),
                        c.inv.env.get("ACCORD_TEST_ENV").cloned(),
                    ));
                }
                c.play()
                    .await
                    .map_err(|e| ProviderError::Config(format!("{e:?}")))?;
                Ok(c.ok())
            }
        }));
    }
    let env = |name: &str| {
        Some(ConfigOverrides {
            verification_env: name.into(),
            ..Default::default()
        })
    };
    let good = fx.create(env("staging"));
    let bad = fx.create(env("broken"));
    let (stop, h) = fx.start();
    fx.wait_for("staging objective completed", 60, |fx| {
        fx.obj_state(&good) == ObjectiveState::Completed
    })
    .await;
    fx.wait_for("broken verify failed", 60, |fx| {
        fx.jobs_of(&bad, JobKind::Verify)
            .iter()
            .any(|j| j.state == JobState::Failed)
    })
    .await;
    stop.cancel();
    h.await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![(true, Some("1".to_owned()))]);
    let v = fx.calls_of(JobKind::Verify);
    assert_eq!(v.len(), 1, "provider launched despite failed setup");
    assert!(v[0].inv.prompt.contains("STAGING-ENV"));
    let good_job = &fx.jobs_of(&good, JobKind::Verify)[0];
    let handoff = &good_job.input.as_ref().unwrap()["verification_handoff"];
    assert_eq!(handoff["version"], 1);
    assert_eq!(v[0].inv.prompt.matches(&handoff.to_string()).count(), 1);
    assert_eq!(v[0].inv.prompt.matches("\"environment_key\"").count(), 1);
    assert!(!v[0].inv.prompt.contains("\"verification_handoff\""));
    let bd = fx.board(&good);
    let ev = &bd.evidence()[0];
    assert_eq!(ev.data.environment, "staging");
    let vj = &fx.jobs_of(&bad, JobKind::Verify)[0];
    let a = &fx.attempts(&vj.id)[0];
    assert!(
        a.error.contains("setup step") && !a.error.contains("broken-setup"),
        "{}",
        a.error
    );
}

// ---------------------------------------------------------------- outcomes

#[tokio::test(flavor = "multi_thread")]
async fn exit_without_terminal_report_retries_with_feedback() {
    let fx = Fx::new();
    let n = Arc::new(Mutex::new(0));
    {
        let n = n.clone();
        fx.set_all(behave(move |c: Ctx| {
            let n = n.clone();
            async move {
                let first = {
                    let mut n = n.lock().unwrap();
                    *n += 1;
                    *n == 1
                };
                if first {
                    // Claims success in chat, reports nothing.
                    let mut r = c.ok();
                    r.final_message = "All done, brief submitted!".into();
                    return Ok(r);
                }
                c.play()
                    .await
                    .map_err(|e| ProviderError::Config(format!("{e:?}")))?;
                Ok(c.ok())
            }
        }));
    }
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    fx.tick().await;
    let a = fx.attempts(&j.id);
    assert_eq!(a[0].state, AttemptState::Failed);
    assert!(
        a[0].error
            .starts_with("worker exited without submitting a result via accord_submit_brief"),
        "{}",
        a[0].error
    );
    assert_eq!(fx.job(&j.id).state, JobState::Queued);
    fx.step_until("second attempt", |fx| fx.attempts(&j.id).len() == 2)
        .await;
    let a = fx.attempts(&j.id);
    assert_eq!(a[1].state, AttemptState::Succeeded);
    assert_ne!(a[0].id, a[1].id);
    let calls = fx.calls_of(JobKind::Research);
    let p = &calls[1].inv.prompt;
    assert!(
        p.contains("did not submit a result") && p.contains("accord_submit_brief"),
        "{p}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn report_then_nonzero_exit_succeeds() {
    let fx = Fx::new();
    fx.set_all(behave(|c: Ctx| async move {
        c.play().await.unwrap();
        Err(ProviderError::Exit {
            code: 1,
            stderr_tail: "crashed on exit".into(),
            message: String::new(),
            partial: Some(Box::new(RunResult {
                session_id: Some("sess-from-cli".into()),
                cost_usd: 0.5,
                ..RunResult::default()
            })),
        })
    }));
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    fx.tick().await;
    let a = &fx.attempts(&j.id)[0];
    assert_eq!(a.state, AttemptState::Succeeded);
    assert_eq!(a.session_id, "sess-from-cli");
    assert!((a.cost_usd - 0.5).abs() < 1e-9);
    assert!(a.log.is_some());
    assert_eq!(fx.job(&j.id).state, JobState::Succeeded);
}

#[tokio::test(flavor = "multi_thread")]
async fn timeout_is_retry() {
    let fx = Fx::new();
    fx.set_all(behave(|_c: Ctx| async move {
        Err(ProviderError::Timeout {
            after: Duration::from_secs(60),
            partial: None,
        })
    }));
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    fx.tick().await;
    let a = &fx.attempts(&j.id)[0];
    assert_eq!(a.state, AttemptState::Failed);
    assert!(a.error.contains("timed out"), "{}", a.error);
    assert_eq!(fx.job(&j.id).state, JobState::Queued);
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_binary_is_failed() {
    let fx = Fx::new();
    fx.set_all(behave(|_c: Ctx| async move {
        Err(ProviderError::BinaryMissing {
            binary: "claude".into(),
            reason: "not found".into(),
        })
    }));
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    fx.tick().await;
    assert_eq!(fx.attempts(&j.id).len(), 1);
    assert_eq!(fx.job(&j.id).state, JobState::Failed);
    let b = fx.board(&obj);
    assert!(b.questions().iter().any(|q| q.state == QuestionState::Open
        && q.data.escalation == Some(accord_core::record::Escalation::JobFailed)));
}

#[tokio::test(flavor = "multi_thread")]
async fn token_valid_during_run_and_never_stored() {
    let fx = Fx::new();
    let tok = Arc::new(Mutex::new(String::new()));
    {
        let tok = tok.clone();
        fx.set_all(behave(move |c: Ctx| {
            let tok = tok.clone();
            async move {
                let who = c.who().expect("token valid during the run");
                assert!(matches!(who, Identity::Attempt { .. }));
                let t = c.inv.mcp.bearer_token.clone();
                *tok.lock().unwrap() = t.clone();
                std::fs::write(&c.inv.log_path, format!("leaked {t} in output\n")).unwrap();
                Err(ProviderError::Exit {
                    code: 1,
                    stderr_tail: String::new(),
                    message: format!("error mentioning {t}"),
                    partial: None,
                })
            }
        }));
    }
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    fx.tick().await;
    let t = tok.lock().unwrap().clone();
    assert!(!t.is_empty());
    assert_eq!(
        fx.eng.authenticate(Some(&t)).unwrap_err().code,
        Code::Unauthorized
    );
    let a = &fx.attempts(&j.id)[0];
    assert!(
        !a.error.contains(&t) && a.error.contains("[REDACTED]"),
        "{}",
        a.error
    );
    let log = a.log.as_ref().expect("log");
    let art = fx.eng.get_artifact(&Identity::User, &log.sha256).unwrap();
    let art = String::from_utf8(art).unwrap();
    assert!(!art.contains(&t) && art.contains("[REDACTED]"), "{art}");
    let disk =
        std::fs::read_to_string(fx.dir.path().join("logs").join(format!("{}.log", a.id))).unwrap();
    assert!(!disk.contains(&t));
    let call = &fx.calls_of(JobKind::Research)[0];
    assert!(!call.inv.prompt.contains(&t) && !call.inv.system_prompt.contains(&t));
}

#[tokio::test(flavor = "multi_thread")]
async fn log_capped_head_and_tail() {
    let fx = Fx::new();
    fx.set_all(behave(|c: Ctx| async move {
        let big = format!(
            "HEAD-MARK{}TAIL-MARK",
            "x".repeat(accord_sched::MAX_LOG_BYTES)
        );
        std::fs::write(&c.inv.log_path, big).unwrap();
        c.play().await.unwrap();
        Ok(c.ok())
    }));
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    fx.tick().await;
    let a = &fx.attempts(&j.id)[0];
    let art = fx
        .eng
        .get_artifact(&Identity::User, &a.log.as_ref().unwrap().sha256)
        .unwrap();
    let s = String::from_utf8(art).unwrap();
    assert!(s.len() <= accord_sched::MAX_LOG_BYTES + 200);
    assert!(s.starts_with("HEAD-MARK") && s.ends_with("TAIL-MARK") && s.contains("bytes omitted"));
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_failure_falls_back_to_fresh_session() {
    let fx = Fx::new();
    let n = Arc::new(Mutex::new(0));
    {
        let n = n.clone();
        fx.set_all(behave(move |c: Ctx| {
            let n = n.clone();
            async move {
                let i = {
                    let mut n = n.lock().unwrap();
                    *n += 1;
                    *n
                };
                match i {
                    1 => Ok(c.ok()), // no result: retried, same session
                    2 => {
                        assert!(c.inv.resume);
                        Err(ProviderError::Exit {
                            code: 1,
                            stderr_tail: String::new(),
                            message: "no such session".into(),
                            partial: None,
                        })
                    }
                    _ => {
                        c.play().await.unwrap();
                        let mut r = c.ok();
                        r.session_id = Some("fresh-thread".into());
                        Ok(r)
                    }
                }
            }
        }));
    }
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    fx.tick().await;
    fx.step_until("second attempt", |fx| fx.attempts(&j.id).len() == 2)
        .await;
    let calls = fx.calls_of(JobKind::Research);
    assert_eq!(calls.len(), 3);
    let s = |i: usize| calls[i].inv.session_id.clone().unwrap();
    assert!(!calls[0].inv.resume);
    assert!(calls[1].inv.resume && s(1) == s(0));
    assert!(!calls[2].inv.resume && s(2) != s(0));
    let a = &fx.attempts(&j.id)[1];
    assert_eq!(a.state, AttemptState::Succeeded);
    assert_eq!(a.session_id, "fresh-thread");
    let log = fx
        .eng
        .get_artifact(&Identity::User, &a.log.as_ref().unwrap().sha256)
        .unwrap();
    assert_eq!(
        String::from_utf8(log)
            .unwrap()
            .matches("fake worker log")
            .count(),
        2
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_submission_before_empty_exit_ends_attempt() {
    let fx = Fx::new();
    fx.set_all(behave(|c: Ctx| async move {
        if c.inv.resume {
            c.play().await.unwrap();
            return Err(ProviderError::Exit {
                code: 1,
                stderr_tail: String::new(),
                message: "no such session".into(),
                partial: None,
            });
        }
        Ok(c.ok())
    }));
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    fx.tick().await;
    fx.step_until("second attempt", |fx| fx.attempts(&j.id).len() == 2)
        .await;
    assert_eq!(fx.calls_of(JobKind::Research).len(), 2);
    assert_eq!(fx.attempts(&j.id)[1].state, AttemptState::Succeeded);
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_subject_is_rejected_without_launch() {
    let fx = Fx::new();
    let obj = fx.create(None);
    fx.step_until("challenge queued", |fx| {
        fx.jobs_of(&obj, JobKind::Challenge)
            .iter()
            .any(|j| j.state == JobState::Queued)
    })
    .await;
    let j = fx.jobs_of(&obj, JobKind::Challenge).remove(0);
    fx.set_record_state(&j.subject_id, "superseded");
    fx.tick().await;
    let a = &fx.attempts(&j.id)[0];
    assert_eq!(a.state, AttemptState::Failed);
    assert!(a.error.contains("not actionable"), "{}", a.error);
    assert!(
        fx.calls_of(JobKind::Challenge).is_empty(),
        "worker launched"
    );
}

// ---------------------------------------------------------------- leases, sleep, shutdown

#[tokio::test(flavor = "multi_thread")]
async fn heartbeat_renews_lease() {
    let mut cfg = test_config();
    cfg.limits.lease_duration = accord_core::Duration::from_millis(300);
    let fx = Fx::with_config(cfg);
    let g = Gate::new();
    fx.set_all(g.behavior());
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    assert_eq!(fx.sched.tick_once().await.unwrap(), 1);
    g.started().await;
    let first = fx.attempts(&j.id)[0].lease_expires_at;
    fx.clock.advance(Duration::from_secs(10));
    tokio::time::sleep(Duration::from_millis(450)).await;
    let a = &fx.attempts(&j.id)[0];
    assert!(
        a.lease_expires_at > first + time::Duration::seconds(9),
        "lease not renewed: {first} -> {}",
        a.lease_expires_at
    );
    assert_eq!(a.state, AttemptState::Running);
    fx.sched.tick_once().await.unwrap();
    assert!(fx.events(EventType::AttemptUncertain.as_str()).is_empty());
    g.open();
    fx.sched.wait_idle().await;
    assert_eq!(fx.attempts(&j.id)[0].state, AttemptState::Succeeded);
}

#[tokio::test(flavor = "multi_thread")]
async fn lease_lost_cancels_without_finish() {
    let mut cfg = test_config();
    cfg.limits.lease_duration = accord_core::Duration::from_millis(150);
    let fx = Fx::with_config(cfg);
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let tx = Arc::new(Mutex::new(Some(tx)));
    let g = Gate::new();
    {
        let (tx, g2) = (tx.clone(), g.clone());
        let inner = g2.behavior();
        fx.set_all(behave(move |c: Ctx| {
            let (tx, inner) = (tx.clone(), inner.clone());
            async move {
                let cancel = c.cancel.clone();
                let r = inner(c).await;
                if cancel.is_cancelled()
                    && let Some(tx) = tx.lock().unwrap().take()
                {
                    let _ = tx.send(());
                }
                r
            }
        }));
    }
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    fx.sched.tick_once().await.unwrap();
    g.started().await;
    // Another instance takes the attempt over.
    fx.eng
        .exec(|t| {
            let mut a = t.list_attempts_by_job(&j.id)?.remove(0);
            a.owner = "inst_other".into();
            t.update_attempt(&a)?;
            Ok(())
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), rx)
        .await
        .expect("executor not cancelled after losing its lease")
        .unwrap();
    fx.sched.wait_idle().await;
    let a = &fx.attempts(&j.id)[0];
    assert_eq!(a.state, AttemptState::Running, "finish_attempt called");
    assert!(a.ended_at.is_none());
    assert_eq!(fx.job(&j.id).state, JobState::Running);
}

/// A re-plan that cancels a running job stops its worker on the next tick
/// (the engine's commit notice wakes the scheduler), not at the next lease
/// renewal (lease/3 = 40 s here).
#[tokio::test(flavor = "multi_thread")]
async fn replan_stops_the_running_worker_promptly() {
    let fx = Fx::new();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let tx = Arc::new(Mutex::new(Some(tx)));
    let g = Gate::new();
    {
        let (tx, inner) = (tx.clone(), g.behavior());
        fx.set_all(behave(move |c: Ctx| {
            let (tx, inner) = (tx.clone(), inner.clone());
            async move {
                let cancel = c.cancel.clone();
                let r = inner(c).await;
                if cancel.is_cancelled()
                    && let Some(tx) = tx.lock().unwrap().take()
                {
                    let _ = tx.send(());
                }
                r
            }
        }));
    }
    let obj = fx.create(None);
    let (stop, h) = fx.start();
    g.started().await;
    let j = research_job(&fx, &obj);
    assert_eq!(fx.job(&j.id).state, JobState::Running);

    let who = fx.eng.authenticate(Some(USER_TOKEN)).unwrap();
    let p = accord_core::ops::ObjectiveSetPlan {
        skip_phases: Some(vec!["research".into()]),
        reason: "research is not needed".into(),
        ..Default::default()
    };
    fx.eng
        .report(
            &who,
            accord_core::ReportRequest {
                objective_id: obj.clone(),
                request_id: ids::new_request_id(),
                changes: vec![ch_id(Op::ObjectiveSetPlan, &obj, &p)],
                ..Default::default()
            },
        )
        .expect("set_plan");
    assert_eq!(fx.job(&j.id).state, JobState::Cancelled);
    let t0 = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(2), rx)
        .await
        .expect("worker of a re-planned job still running after 2 s")
        .unwrap();
    assert!(t0.elapsed() < Duration::from_secs(2));
    fx.wait_for("the attempt is closed", 5, |fx| {
        fx.attempts(&j.id)[0].state != AttemptState::Running
    })
    .await;
    assert_eq!(fx.job(&j.id).state, JobState::Cancelled);
    stop.cancel();
    h.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn sleep_gap_extends_leases() {
    let fx = Fx::new();
    let g = Gate::new();
    fx.set_all(g.behavior());
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    fx.sched.tick_once().await.unwrap();
    g.started().await;
    let before = fx.attempts(&j.id)[0].lease_expires_at;
    fx.clock.advance(Duration::from_secs(600)); // the machine slept
    fx.sched.tick_once().await.unwrap();
    let a = &fx.attempts(&j.id)[0];
    assert!(a.lease_expires_at - before >= time::Duration::minutes(10));
    let evs = fx.events(EventType::ServiceResumed.as_str());
    assert_eq!(evs.len(), 1);
    let p = evs[0].payload.as_ref().unwrap();
    assert!(p["gap"].as_str().unwrap().starts_with("10m"), "{p}");
    assert_eq!(p["leases_extended"], 1);
    assert_eq!(a.state, AttemptState::Running);
    assert!(fx.events(EventType::AttemptUncertain.as_str()).is_empty());
    // A small gap is not a sleep.
    fx.clock.advance(Duration::from_secs(1));
    fx.sched.tick_once().await.unwrap();
    assert_eq!(fx.events(EventType::ServiceResumed.as_str()).len(), 1);
    g.open();
    fx.sched.wait_idle().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_leaves_attempt_running() {
    let fx = Fx::new();
    let g = Gate::new();
    fx.set_all(g.behavior());
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    let (stop, h) = fx.start();
    g.started().await;
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(5), h)
        .await
        .expect("run did not return")
        .unwrap();
    assert_eq!(fx.sched.running(), 0);
    let a = &fx.attempts(&j.id)[0];
    assert_eq!(a.state, AttemptState::Running);
    assert_eq!(fx.job(&j.id).state, JobState::Running);
    g.open();
}

// ---------------------------------------------------------------- recovery

#[tokio::test(flavor = "multi_thread")]
async fn recovery_with_terminal_report_succeeds() {
    let fx = Fx::new();
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    let (a, token) = fx.crashed_claim(&j.id, INSTANCE, "sess-1");
    // The dead instance's worker reported before the crash.
    let who = fx.eng.authenticate(Some(&token)).unwrap();
    let job = fx.job(&j.id);
    let b = fx.board(&obj);
    report(
        &fx.eng,
        &who,
        default_changes(&b, &job, fx.repo.as_path(), &Hooks::default()).unwrap(),
    )
    .unwrap();
    // Represent the persisted worker as belonging to a previous start.
    fx.eng
        .exec(|tx| {
            let mut prior = tx.get_attempt(&a.id)?;
            prior.owner = "inst_dead".into();
            Ok(tx.update_attempt(&prior)?)
        })
        .unwrap();
    assert_eq!(
        fx.eng.authenticate(Some(&token)).unwrap_err().code,
        Code::Unauthorized
    );
    fx.sched.recover().await.unwrap();
    fx.sched.recover().await.unwrap();
    let got = &fx.attempts(&j.id)[0];
    assert_eq!(got.id, a.id);
    assert_eq!(got.state, AttemptState::Succeeded);
    assert_eq!(fx.job(&j.id).state, JobState::Succeeded);
    assert_eq!(fx.events(EventType::AttemptUncertain.as_str()).len(), 1);
    let rec = fx.events(EventType::AttemptReconciled.as_str());
    assert_eq!(rec.len(), 1);
    assert_eq!(rec[0].payload.as_ref().unwrap()["decision"], "succeeded");
    assert!(fx.all_calls().is_empty(), "recovery launched a worker");
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_without_terminal_keeps_commits_and_resumes() {
    let fx = Fx::new();
    let crashed = Arc::new(Mutex::new(None::<String>));
    {
        let crashed = crashed.clone();
        fx.set_all(behave(move |c: Ctx| {
            let crashed = crashed.clone();
            async move {
                let job = c.job.clone().unwrap();
                if job.kind == JobKind::Implement && crashed.lock().unwrap().is_none() {
                    // Commits, then the service dies before the worker reports.
                    implement_in(&c.inv.work_dir, &job.subject_id, true);
                    let head = git(&c.inv.work_dir, &["rev-parse", "HEAD"]);
                    *crashed.lock().unwrap() = Some(head);
                    c.cancel.cancelled().await;
                    return Err(ProviderError::Cancelled { partial: None });
                }
                if job.kind == JobKind::Implement {
                    // The resumed run adds nothing and submits.
                    let sub = accord_core::ops::TaskSubmit {
                        data: None,
                        candidate_commit: "bogus".into(),
                        summary: "already done".into(),
                        base_commit: String::new(),
                        branch: String::new(),
                    };
                    c.report(vec![ch_id(Op::TaskSubmit, &job.subject_id, &sub)])
                        .await
                        .unwrap();
                    return Ok(c.ok());
                }
                c.play()
                    .await
                    .map_err(|e| ProviderError::Config(format!("{e:?}")))?;
                Ok(c.ok())
            }
        }));
    }
    let obj = fx.create(None);
    let (stop, h) = fx.start();
    fx.wait_for("crash point", 60, |_| crashed.lock().unwrap().is_some())
        .await;
    stop.cancel();
    h.await.unwrap();
    let commit = crashed.lock().unwrap().clone().unwrap();
    let ij = fx.jobs_of(&obj, JobKind::Implement).remove(0);
    let a0 = fx.attempts(&ij.id).remove(0);
    assert_eq!(a0.state, AttemptState::Running);

    // A replacement scheduler on the same engine reconciles it.
    let s2 = fx.new_scheduler(INSTANCE);
    s2.recover().await.unwrap();
    let a = fx.attempts(&ij.id).remove(0);
    assert_eq!(a.state, AttemptState::Abandoned);
    let task = fx.board(&obj).task_by_id(&ij.subject_id).unwrap().clone();
    let dir = fx
        .dir
        .path()
        .join("worktrees")
        .join(&obj)
        .join(format!("task-{}", task.rec.id));
    assert_eq!(
        git(&dir, &["rev-parse", "HEAD"]),
        commit,
        "commits discarded"
    );
    assert!(
        a.error
            .contains(&format!("to {commit}; commits kept, session will resume")),
        "{}",
        a.error
    );
    let rec = fx.events(EventType::AttemptReconciled.as_str());
    assert_eq!(
        rec.last().unwrap().payload.as_ref().unwrap()["decision"],
        "abandoned"
    );

    // The retry resumes the same session in the same worktree and the
    // commit made before the crash becomes the candidate.
    let t = CancellationToken::new();
    let (s, t2) = (s2.clone(), t.clone());
    let h = tokio::spawn(async move { s.run(t2).await });
    fx.wait_for("task in review", 30, |fx| {
        fx.board(&obj).task_by_id(&task.rec.id).unwrap().state != TaskState::Implementing
    })
    .await;
    t.cancel();
    h.await.unwrap();
    let calls = fx.calls_of(JobKind::Implement);
    assert_eq!(calls.len(), 2);
    assert!(calls[1].inv.resume);
    assert_eq!(calls[1].inv.session_id, calls[0].inv.session_id);
    assert_eq!(calls[1].inv.work_dir, dir);
    assert!(calls[1].inv.prompt.contains("commits kept"));
    let t = fx.board(&obj).task_by_id(&task.rec.id).unwrap().clone();
    assert_eq!(t.data.candidate_commit, commit);
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_lease_of_other_instance_reconciled_on_tick() {
    let fx = Fx::new();
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    fx.crashed_claim(&j.id, "inst_dead", "");
    // Lease still valid: a tick leaves it alone.
    fx.tick().await;
    assert_eq!(fx.attempts(&j.id)[0].state, AttemptState::Running);
    fx.clock.advance(Duration::from_secs(7200));
    fx.tick().await;
    let a = fx.attempts(&j.id);
    assert_eq!(a[0].state, AttemptState::Abandoned);
    assert!(
        a[0].error
            .contains("read-only workspace; no external effects")
    );
    // Reconciled before the retry ran.
    assert_eq!(a.len(), 2);
    assert_eq!(a[1].state, AttemptState::Succeeded);
}

// ---------------------------------------------------------------- tools

#[test]
fn tool_names_per_job_kind() {
    use accord_sched::tools::*;
    assert_eq!(terminal_names(JobKind::Research), "accord_submit_brief");
    assert_eq!(terminal_names(JobKind::Design), "accord_propose_design");
    for k in [
        JobKind::Challenge,
        JobKind::PlanCheck,
        JobKind::Review,
        JobKind::CustomCheck,
    ] {
        assert_eq!(terminal_names(k), "accord_submit_verdict");
    }
    assert_eq!(terminal_names(JobKind::Custom), "accord_submit_output");
    assert_eq!(terminal_names(JobKind::Plan), "accord_submit_plan");
    assert_eq!(
        terminal_names(JobKind::Implement),
        "accord_submit_task or accord_block_task"
    );
    assert_eq!(
        terminal_names(JobKind::Integrate),
        "accord_record_candidate"
    );
    assert_eq!(
        terminal_names(JobKind::Verify),
        "accord_complete_verification"
    );
    assert_eq!(step_tools(JobKind::Verify), &[RECORD_EVIDENCE]);
    // One terminal tool per terminal op of the kind.
    for k in [
        JobKind::Research,
        JobKind::Design,
        JobKind::Plan,
        JobKind::Implement,
        JobKind::Integrate,
        JobKind::Verify,
        JobKind::Custom,
        JobKind::CustomCheck,
    ] {
        assert_eq!(terminal_tools(k).len(), k.terminal_ops().len(), "{k}");
    }
}

/// The manager runs in its own reserved slot: it is claimed even when the
/// global limit is reached. Other managers need ordinary capacity.
#[tokio::test(flavor = "multi_thread")]
async fn manager_has_one_reserved_slot_across_objectives() {
    let mut cfg = test_config();
    cfg.limits.max_concurrent_jobs = 1;
    let fx = Fx::with_config(cfg);
    let g = Gate::new();
    fx.set_all(g.behavior());
    let obj = fx.create(None);
    assert_eq!(fx.sched.tick_once().await.unwrap(), 1, "research claimed");
    assert_eq!(fx.sched.running(), 1);
    let ask = |objective: &str, q: &str| {
        fx.eng
            .report(
                &Identity::User,
                accord_core::ReportRequest {
                    request_id: format!("ask-{q}"),
                    objective_id: objective.into(),
                    changes: vec![ch(
                        Op::ManagerAsk,
                        &accord_core::ops::ManagerAsk { question: q.into() },
                    )],
                    ..Default::default()
                },
            )
            .expect("ask")
    };
    ask(&obj, "status?");
    assert_eq!(
        fx.sched.tick_once().await.unwrap(),
        1,
        "the manager is claimed at the global limit"
    );
    assert_eq!(fx.sched.running(), 2);
    let running: Vec<JobKind> = fx
        .jobs(&obj)
        .into_iter()
        .filter(|j| j.state == JobState::Running)
        .map(|j| j.kind)
        .collect();
    assert!(running.contains(&JobKind::Manage) && running.contains(&JobKind::Research));
    // A second request while the manager runs waits for the next run.
    ask(&obj, "and now?");
    let another = fx.create(None);
    ask(&another, "what is blocked?");
    assert_eq!(
        fx.sched.tick_once().await.unwrap(),
        0,
        "only one manager can run above the ordinary limits"
    );
    g.open();
    fx.sched.wait_idle().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn live_worker_group_holds_its_slot_across_restart() {
    use std::os::unix::process::CommandExt;
    let fx = Fx::new();
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    let (attempt, _) = fx.crashed_claim(&j.id, "previous-instance", "session");
    let logs = fx.dir.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let mut child = std::process::Command::new("sleep")
        .arg("20")
        .process_group(0)
        .spawn()
        .unwrap();
    std::fs::write(
        logs.join(format!("{}.pgid", attempt.id)),
        child.id().to_string(),
    )
    .unwrap();
    fx.sched.recover().await.unwrap();
    assert_eq!(fx.attempts(&j.id)[0].state, AttemptState::Uncertain);
    assert_eq!(fx.sched.tick_once().await.unwrap(), 0);
    assert!(fx.all_calls().is_empty());
    child.kill().unwrap();
    child.wait().unwrap();
    fx.sched.recover().await.unwrap();
    assert_eq!(fx.attempts(&j.id)[0].state, AttemptState::Abandoned);
}

#[tokio::test(flavor = "multi_thread")]
async fn unreadable_worker_ownership_holds_until_operator_recovery() {
    let fx = Fx::new();
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    let (attempt, _) = fx.crashed_claim(&j.id, "previous-instance", "session");
    let logs = fx.dir.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let owner = logs.join(format!("{}.pgid", attempt.id));
    std::fs::write(&owner, b"").unwrap();
    fx.sched.recover().await.unwrap();
    let held = &fx.attempts(&j.id)[0];
    assert_eq!(held.state, AttemptState::Uncertain);
    assert!(held.error.contains("Cannot verify worker ownership"));
    assert_eq!(fx.sched.tick_once().await.unwrap(), 0);
    assert!(fx.all_calls().is_empty());
    std::fs::rename(&owner, owner.with_extension("saved")).unwrap();
    fx.sched.recover().await.unwrap();
    assert_eq!(fx.attempts(&j.id)[0].state, AttemptState::Abandoned);
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_provider_launch_is_rejected_before_start() {
    let fx = Fx::new();
    let obj = fx.create(None);
    let j = research_job(&fx, &obj);
    fx.eng
        .exec(|tx| Ok(tx.set_meta(&format!("engine.launch.{}", j.assignment_id), "different")?))
        .unwrap();
    fx.sched.tick_once().await.unwrap();
    fx.sched.wait_idle().await;
    assert!(fx.all_calls().is_empty());
    assert_eq!(fx.job(&j.id).state, JobState::Failed);
}

#[test]
fn verify_file_checks_are_scoped_to_the_candidate_checkout() {
    let fx = Fx::new();
    let inspector = fx.sched.inspector();
    let ws = accord_core::WorkspaceRef {
        objective_id: "obj_test".into(),
        repo_path: fx.repo.to_string_lossy().into_owned(),
        kind: JobKind::Verify,
        subject_id: "cand_test".into(),
        assignment_id: "asg_test".into(),
    };
    std::fs::write(fx.repo.join("original.txt"), "original").unwrap();
    assert!(inspector.file_exists(&ws, "original.txt").is_err());
    let dir = fx.dir.path().join("worktrees/obj_test/verify-cand_test");
    std::fs::create_dir_all(&dir).unwrap();
    // A directory with the expected name is insufficient. Only the
    // approved repository's registered checkout can supply evidence.
    assert!(inspector.file_exists(&ws, "original.txt").is_err());
    common::git(
        &fx.repo,
        &["worktree", "add", "--detach", dir.to_str().unwrap(), "HEAD"],
    );
    std::fs::write(dir.join("verified.txt"), "tested").unwrap();
    assert_eq!(
        inspector.file_exists(&ws, "original.txt").unwrap(),
        Some(false)
    );
    assert_eq!(
        inspector.file_exists(&ws, "verified.txt").unwrap(),
        Some(true)
    );
}
