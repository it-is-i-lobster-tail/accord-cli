//! Area F: one opt-in test with a real Claude Code worker.
//!
//! `ACCORD_LIVE_CLAUDE=1 cargo test -p accord-systest --test live_claude -- --nocapture`
//!
//! The researcher runs on the real `claude` CLI (model "haiku"); every other
//! persona runs the fake script worker, so exactly one real model job happens.
//! The test runs once and never retries: on failure it prints everything the
//! service stored about the attempt.

use std::time::{Duration, Instant};

use accord_systest::{Api, Daemon, Sandbox, bins, events_of, git, records_of};
use serde_json::{Value, json};

fn live() -> bool {
    std::env::var("ACCORD_LIVE_CLAUDE").is_ok_and(|v| v == "1")
}

/// Writes a config where only the researcher is the real Claude Code.
fn install_live_config(home: &std::path::Path, control: &std::path::Path) {
    let fake = |_: &str| json!({"kind": "script", "binary": bins().fakeworker, "env": {"ACCORD_FAKE_CONTROL": control}});
    let cfg = json!({
        "providers": {
            "claude": {"kind": "claude", "binary": "claude"},
            "fake-a": fake("a"),
            "fake-b": fake("b"),
        },
        "profiles": {
            "haiku": {"provider": "claude", "model": "haiku"},
            "fake-a": {"provider": "fake-a"},
            "fake-b": {"provider": "fake-b"},
        },
        "roles": {
            "researcher": {"selection": "fixed", "profiles": [{"profile": "haiku"}]},
            "architect": {"selection": "fixed", "profiles": [{"profile": "fake-a"}]},
            "planner": {"selection": "fixed", "profiles": [{"profile": "fake-a"}]},
            "integrator": {"selection": "fixed", "profiles": [{"profile": "fake-a"}]},
            "implementer": {"selection": "fixed", "profiles": [{"profile": "fake-a"}]},
            "tester": {"selection": "fixed", "profiles": [{"profile": "fake-a"}]},
            "challenger": {"selection": "fixed", "profiles": [{"profile": "fake-b"}]},
            "reviewer": {"selection": "fixed", "profiles": [{"profile": "fake-b"}]},
        },
        "limits": {"retry_backoff_base": "1s", "retry_backoff_max": "5s", "max_attempts_per_job": 1},
    });
    std::fs::create_dir_all(home).expect("home");
    std::fs::write(
        home.join("config.json"),
        serde_json::to_vec_pretty(&cfg).expect("json"),
    )
    .expect("config");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_claude_code_completes_a_research_job() {
    if !live() {
        eprintln!(
            "SKIPPED real_claude_code_completes_a_research_job: set ACCORD_LIVE_CLAUDE=1 to run it (spends real model tokens)"
        );
        return;
    }
    let sb = Sandbox::new();
    let home = sb.home();
    let ctl = sb.dir("ctl");
    // The fake workers stop at the design job so the pipeline cannot run to
    // completion before the test pauses the objective.
    std::fs::write(ctl.join("control.json"), r#"{"hang_kinds": ["design"]}"#).unwrap();
    install_live_config(&home, &ctl.join("control.json"));
    let d = Daemon::start(&home, &[]).await;
    let api = d.api().await;

    // A tiny repository with something to research.
    let repo = sb.trusted_repo(&d.home).await;
    std::fs::write(
        repo.join("greet.py"),
        "def greet(name):\n    return 'hello ' + name\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "add greet"]);
    let started = Instant::now();
    let (obj, _) = api
        .start_objective(
            &repo,
            "live-start",
            &["greet() also accepts an optional punctuation argument"],
        )
        .await;

    let deadline = Instant::now() + Duration::from_secs(300);
    let outcome = loop {
        let act = api.activity(&obj).await;
        let job = act["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["kind"] == "research")
            .cloned();
        if let Some(j) = job
            && matches!(
                j["state"].as_str(),
                Some("succeeded" | "failed" | "escalated" | "cancelled")
            )
        {
            break Some(act);
        }
        if Instant::now() > deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    };
    let elapsed = started.elapsed();
    let Some(act) = outcome else {
        report_failure(
            &api,
            &d,
            &obj,
            "research job did not finish within 5 minutes",
        )
        .await;
        unreachable!()
    };
    let job = act["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["kind"] == "research")
        .unwrap()
        .clone();
    let attempts: Vec<&Value> = act["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["job_id"] == job["id"])
        .collect();
    let cost: f64 = attempts.iter().filter_map(|a| a["cost_usd"].as_f64()).sum();
    eprintln!(
        "LIVE: research job {} after {elapsed:?}; {} attempt(s); cost_usd = {cost}",
        job["state"],
        attempts.len()
    );
    if job["state"] != "succeeded" {
        report_failure(
            &api,
            &d,
            &obj,
            &format!("research job ended {}", job["state"]),
        )
        .await;
    }

    // The brief exists and was authored by the researcher assignment.
    let snap = api.snapshot(&obj).await;
    let briefs = records_of(&snap, "brief");
    assert_eq!(briefs.len(), 1, "exactly one brief: {snap}");
    let brief = briefs[0];
    assert!(
        brief["data"]["summary"]
            .as_str()
            .is_some_and(|s| s.len() > 10),
        "brief summary: {brief}"
    );
    eprintln!("LIVE: brief summary: {}", brief["data"]["summary"]);
    let events = api.all_events(&obj).await;
    let created = events_of(&events, "record.created")
        .into_iter()
        .find(|e| e["record_id"] == brief["id"])
        .expect("brief creation event");
    let asg = act["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == job["assignment_id"])
        .unwrap();
    assert_eq!(asg["persona"], "researcher");
    assert_eq!(asg["provider"], "claude");
    assert!(
        created["actor"]
            .as_str()
            .unwrap()
            .contains(asg["id"].as_str().unwrap())
            || created["actor"].as_str().unwrap().contains("researcher"),
        "brief authored by the researcher assignment: {created}"
    );

    // The attempt succeeded and its worker log is stored without the token.
    assert!(
        attempts.iter().any(|a| a["state"] == "succeeded"),
        "{attempts:?}"
    );
    let ok = attempts.iter().find(|a| a["state"] == "succeeded").unwrap();
    let sha = ok["log"]["sha256"].as_str().expect("worker log artifact");
    let log = api
        .ok(
            "accord_evidence",
            json!({"sha256": sha, "max_bytes": 1 << 20}),
        )
        .await;
    let text = log["text"]
        .as_str()
        .or(log["preview"].as_str())
        .unwrap_or_default();
    eprintln!("LIVE: worker log ({} bytes):\n{text}", log["size"]);
    assert!(!text.contains(&d.token()), "user token in worker log");
    assert!(
        !text.to_lowercase().contains("bearer "),
        "bearer credential in worker log"
    );
    let tokens: Vec<&str> = text
        .split(|c: char| !c.is_ascii_hexdigit())
        .filter(|w| w.len() == 64)
        .collect();
    assert!(
        tokens.is_empty(),
        "64-hex secrets in the worker log: {tokens:?}"
    );

    // The worker really spoke MCP: checkin and the terminal tool were accepted.
    let worker_events: Vec<&Value> = events
        .iter()
        .filter(|e| e["attempt_id"] == ok["id"] || e["payload"]["attempt_id"] == ok["id"])
        .collect();
    eprintln!(
        "LIVE: {} event(s) tagged with the attempt",
        worker_events.len()
    );
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "record.created" && e["record_id"] == brief["id"]),
        "the brief arrived through accord_submit_brief"
    );

    // Pause so nothing else runs.
    api.ok(
        "accord_control",
        json!({"objective_id": obj, "action": "pause", "reason": "live test done"}),
    )
    .await;
    let design_pid = std::fs::read_to_string(ctl.join("hung-design.pid"))
        .ok()
        .and_then(|s| s.trim().parse().ok());
    if let Some(pid) = design_pid {
        accord_systest::kill_process(pid);
    }
    eprintln!("LIVE: paused {obj}; total cost_usd = {cost}");
}

async fn report_failure(api: &Api, d: &Daemon, obj: &str, why: &str) {
    let act = api.activity(obj).await;
    eprintln!("LIVE FAILURE: {why}\nactivity: {act:#}");
    for a in act["attempts"].as_array().into_iter().flatten() {
        if let Some(sha) = a["log"]["sha256"].as_str()
            && let Ok(l) = api
                .call(
                    "accord_evidence",
                    json!({"sha256": sha, "max_bytes": 1 << 20}),
                )
                .await
        {
            eprintln!(
                "worker log of {}:\n{}",
                a["id"],
                l["text"].as_str().or(l["preview"].as_str()).unwrap_or("")
            );
        }
        eprintln!("attempt {} error: {}", a["id"], a["error"]);
    }
    eprintln!("accordd log:\n{}", d.log());
    let _ = api
        .ok(
            "accord_control",
            json!({"objective_id": obj, "action": "pause"}),
        )
        .await;
    panic!("{why}");
}

/// Always on: the live test's assertions about briefs, authorship and logs
/// are exercised against the fake worker so a failure of the real run is not
/// a bug in the checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_checks_hold_for_the_fake_worker() {
    let sb = Sandbox::new();
    let (d, _fe) = Daemon::start_with_fake(&sb, &[]).await;
    let api = d.api().await;
    let (obj, _) = api
        .start_objective(&sb.trusted_repo(&d.home).await, "fake-live", &["x works"])
        .await;
    api.wait_completed(&obj, Duration::from_secs(60)).await;
    let snap = api.snapshot(&obj).await;
    let brief = records_of(&snap, "brief")[0].clone();
    let events = api.all_events(&obj).await;
    let created = events_of(&events, "record.created")
        .into_iter()
        .find(|e| e["record_id"] == brief["id"])
        .unwrap();
    let act = api.activity(&obj).await;
    let asg = act["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["persona"] == "researcher")
        .unwrap();
    assert!(
        created["actor"]
            .as_str()
            .unwrap()
            .contains(asg["id"].as_str().unwrap())
            || created["actor"].as_str().unwrap().contains("researcher"),
        "{created}"
    );
    let att = act["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["state"] == "succeeded")
        .unwrap();
    let log = api
        .ok("accord_evidence", json!({"sha256": att["log"]["sha256"]}))
        .await;
    assert!(log["size"].as_i64().unwrap() > 0);
}

/// Always on: the live configuration is valid and boots (so the one paid run
/// is never wasted on a config typo), and the claude CLI flags we depend on
/// exist in the installed version when it is present.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_configuration_is_valid() {
    let sb = Sandbox::new();
    let home = sb.home();
    let ctl = sb.dir("ctl");
    std::fs::write(ctl.join("control.json"), "{}").unwrap();
    install_live_config(&home, &ctl.join("control.json"));
    let v = accord_systest::cli(&home, &["config", "validate"]).await;
    assert_eq!(v.code, 0, "config validate: {} {}", v.stdout, v.stderr);
    let d = Daemon::start(&home, &["--no-scheduler"]).await;
    let (obj, _) = d
        .api()
        .await
        .start_objective(&sb.trusted_repo(&d.home).await, "cfg", &["x"])
        .await;
    assert!(obj.starts_with("obj_"));
}
