//! Shared rig of the communication system tests: a real `accordd` with the
//! fake worker, an app (stdio bridge or HTTP) and helpers to author plans,
//! start objectives and wait on the inbox. Everything goes through tools.
#![allow(dead_code)]

use std::path::PathBuf;
use std::time::Duration;

use accord_systest::{Api, Daemon, FakeEnv, Sandbox, StdioMcp, cli, wait_until};
use serde_json::{Value, json};

use crate::common::{App, Out};

pub struct Rig {
    pub sb: Sandbox,
    pub d: Daemon,
    pub fe: FakeEnv,
    pub user: Api,
}

impl Rig {
    pub async fn new() -> Rig {
        Rig::with(&[]).await
    }

    pub async fn with(extra: &[&str]) -> Rig {
        let sb = Sandbox::new();
        let (d, fe) = Daemon::start_with_fake(&sb, extra).await;
        let user = d.api().await;
        Rig { sb, d, fe, user }
    }

    /// A rig whose service runs up to 12 jobs at once (many hung workers).
    pub async fn wide() -> Rig {
        let sb = Sandbox::new();
        let home = sb.home();
        let fe = FakeEnv::install(&sb, &home);
        let mut cfg: Value =
            serde_json::from_slice(&std::fs::read(home.join("config.json")).unwrap()).unwrap();
        cfg["limits"]["max_concurrent_jobs"] = json!(12);
        cfg["limits"]["max_concurrent_per_provider"] = json!(12);
        std::fs::write(home.join("config.json"), serde_json::to_vec(&cfg).unwrap()).unwrap();
        let d = Daemon::start(&home, &[]).await;
        let user = d.api().await;
        Rig { sb, d, fe, user }
    }

    pub fn home(&self) -> PathBuf {
        self.d.home.clone()
    }

    /// Both transports as apps.
    pub async fn apps(&self) -> Vec<App> {
        let mut s = StdioMcp::spawn(&self.sb, &self.d.home);
        s.handshake().await;
        vec![App::Stdio(s), App::Http(self.d.api().await)]
    }

    pub async fn stdio(&self) -> App {
        let mut s = StdioMcp::spawn(&self.sb, &self.d.home);
        s.handshake().await;
        App::Stdio(s)
    }

    /// Saves a plan through the tool and returns nothing; panics when invalid.
    pub async fn save_plan(&self, yaml: &str) {
        let r = self
            .user
            .call(
                "accord_save_plan",
                json!({"yaml": yaml, "message": "systest", "via": "app"}),
            )
            .await;
        if let Err(e) = r {
            panic!(
                "save_plan: {} {} {:?}\n{yaml}",
                e.code, e.message, e.details
            );
        }
    }

    /// Starts an objective on a fresh repo with one criterion.
    pub async fn start(&self, plan: &str, rid: &str) -> String {
        self.start_with(plan, rid, json!({})).await
    }

    pub async fn start_with(&self, plan: &str, rid: &str, extra: Value) -> String {
        let mut args = json!({
            "title": format!("Objective {rid}"),
            "description": "systest objective: add the file",
            "repo_path": self.sb.trusted_repo(&self.home()).await,
            "request_id": rid,
            "criteria": [{"text": "the file exists"}],
            "plan": plan,
            "difficulty": "medium",
        });
        for (k, v) in extra.as_object().into_iter().flatten() {
            args[k] = v.clone();
        }
        let r = self.user.ok("accord_start_objective", args).await;
        r["objective_id"].as_str().expect("objective_id").to_owned()
    }

    /// Open questions of an objective via the user tool.
    pub async fn questions(&self, obj: &str) -> Vec<Value> {
        self.user
            .ok("accord_questions", json!({"objective_id": obj}))
            .await["questions"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// Waits until an open question satisfying `pred` exists; returns it.
    pub async fn wait_question<F: Fn(&Value) -> bool>(
        &self,
        obj: &str,
        what: &str,
        pred: F,
    ) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(40);
        loop {
            let qs = self.questions(obj).await;
            if let Some(q) = qs.iter().find(|q| pred(q)) {
                return q.clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for question: {what}; open: {}",
                Value::Array(qs)
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Waits for the objective state.
    pub async fn wait_state(&self, obj: &str, state: &str) {
        wait_until(Duration::from_secs(40), &format!("state {state}"), || {
            let u = self.user.clone();
            let obj = obj.to_owned();
            let state = state.to_owned();
            async move { u.objective_state(&obj).await.0 == state }
        })
        .await;
    }

    pub async fn cli(&self, args: &[&str]) -> accord_systest::CliOut {
        cli(&self.d.home, args).await
    }
}

pub fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

pub fn ok(o: &Out, what: &str) -> Value {
    o.ok(what).clone()
}

/// Design (checked, user approves), implement (checked, may consult design)
/// and verify; the user accepts at the end. Used with the fake worker's
/// `verdicts` to make both checks run out of rounds (`ask_human`).
pub const JOURNEY_PLAN: &str = "version: 1
name: journey
description: Every kind of inbox item.
use_when: system tests of the inbox
acceptance: user
agents:
  arch: {profile: claude}
  chal: {profile: codex}
  dev: {profile: claude}
  rev: {profile: codex}
  tester: {profile: claude}
phases:
  - id: design
    kind: design
    agent: arch
    outputs:
      risk: {type: enum, values: [low, high]}
    check: {agent: chal, max_rounds: 1, on_no_accord: ask_human}
    human: {approve: always}
  - id: implement
    kind: implement
    agent: dev
    talk_to: [{phase: design, when: anytime, max: 2}]
    check: {agent: rev, max_rounds: 1, on_no_accord: ask_human}
  - id: verify
    kind: verify
    agent: tester
";

/// A one-phase plan, the user accepts at the end.
pub const SOLO_PLAN: &str = "version: 1
name: solo
description: One implement phase.
use_when: system tests
acceptance: user
agents:
  dev: {profile: claude}
phases:
  - id: implement
    kind: implement
    agent: dev
";

impl Rig {
    /// Forgets which scripted questions / requests were already sent, so the
    /// next objective's worker sends them again.
    pub fn rearm(&self, what: &[&str]) {
        for w in what {
            let _ = std::fs::remove_file(self.fe.dir.join(w));
        }
    }

    /// The check-in snapshots of every run of `kind`.
    pub fn runs_of(&self, kind: &str) -> Vec<Value> {
        self.fe.runs_of(kind)
    }
}

/// `accord_answer_question` through an app.
pub async fn answer(app: &mut App, qid: &str, rid: &str, mut extra: Value) -> Out {
    extra["question_id"] = json!(qid);
    extra["request_id"] = json!(rid);
    app.call("accord_answer_question", extra).await
}

/// The open questions of an objective as an app sees them.
pub async fn app_questions(app: &mut App, obj: &str) -> Vec<Value> {
    let o = app
        .call("accord_questions", json!({"objective_id": obj}))
        .await;
    o.ok("accord_questions")["questions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// Polls an app until an open question matches.
pub async fn app_wait_question<F: Fn(&Value) -> bool>(
    app: &mut App,
    obj: &str,
    what: &str,
    pred: F,
) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    loop {
        let qs = app_questions(app, obj).await;
        if let Some(q) = qs.iter().find(|q| pred(q)) {
            return q.clone();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "[{}] timed out waiting for question: {what}; open: {}",
            app.name(),
            Value::Array(qs)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Design (done early), implement asks the design phase for a field.
pub const IFACE_PLAN: &str = "version: 1
name: iface
description: Interface requests.
use_when: system tests of interface requests
acceptance: none
agents:
  arch: {profile: claude}
  dev: {profile: claude}
phases:
  - id: design
    kind: design
    agent: arch
    outputs:
      risk: {type: enum, values: [low, high]}
  - id: implement
    kind: implement
    agent: dev
";

pub fn iface_control(name: &str, field: Value, data: Value) -> Value {
    json!({
        "data": {"design": data},
        "supply": {"owner": "team-blue"},
        "interface_requests": {"implement": [{
            "kind": "field", "from_phase": "design", "name": name,
            "field": field, "why": "needed for the commit message", "without_it": "leave it out",
        }]},
    })
}

/// Number of commits of the configuration repository.
pub fn config_commits(home: &std::path::Path) -> usize {
    crate::common::commit_count(home)
}

/// Extension helpers on the user API.
pub trait ApiExt {
    /// Waits until the objective is completed or waiting for the user.
    fn wait_completed_or_waiting(&self, obj: &str) -> impl std::future::Future<Output = ()>;
}

impl ApiExt for Api {
    async fn wait_completed_or_waiting(&self, obj: &str) {
        for _ in 0..800 {
            let (state, _, _) = self.objective_state(obj).await;
            if matches!(state.as_str(), "completed" | "waiting_input") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("objective {obj} neither completed nor waiting");
    }
}
