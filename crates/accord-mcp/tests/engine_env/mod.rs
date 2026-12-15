//! A real engine served over real HTTP, for the tool-layer tests (adapted
//! from `crates/accord-engine/tests/common/mod.rs`): a temp data dir and git
//! repo, a ticking clock, the engine with a table inspector, an
//! [`EngineBackend`] behind `serve_http`, and the scheduler's claim.

#![allow(dead_code)]

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use accord_core::{
    Attempt, AttemptState, Clock, Config, Duration, Error, FixedInspector, Identity, Job, JobState,
    TestClock, ids,
};
use accord_engine::{AttemptOutcome, Engine, EngineOptions, OutcomeKind, persona};
use accord_mcp::tools::EngineBackend;
use accord_mcp::{Client, HttpOptions, serve_http};
use accord_store::Store;
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;

pub const USER_TOKEN: &str = "user-token-for-tool-tests";

/// Strictly increasing (1ms per reading).
pub struct TickClock {
    inner: TestClock,
}

impl Clock for TickClock {
    fn now(&self) -> OffsetDateTime {
        self.inner.advance(Duration::from_millis(1))
    }
}

pub fn test_config() -> Config {
    let mut cfg = Config::default();
    cfg.limits.max_design_rounds = 2;
    cfg.limits.max_plan_rounds = 2;
    cfg.limits.max_review_cycles = 2;
    cfg.limits.max_correction_rounds = 2;
    cfg.limits.max_attempts_per_job = 3;
    cfg
}

pub fn git_repo() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    let run = |args: &[&str], cwd: &Path| {
        let out = Command::new("git")
            .args(["-c", "user.email=t@example.invalid", "-c", "user.name=t"])
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    run(
        &["init", "-q", "-b", "main", repo.to_str().expect("utf8")],
        dir.path(),
    );
    run(&["commit", "-q", "--allow-empty", "-m", "init"], &repo);
    dir
}

/// A claimed attempt.
#[derive(Debug, Clone)]
pub struct Claimed {
    pub job: Job,
    pub attempt: Attempt,
    pub token: String,
    pub who: Identity,
}

pub struct Env {
    pub dir: TempDir,
    _repo_dir: TempDir,
    pub repo: String,
    pub eng: Engine,
    pub inspector: Arc<FixedInspector>,
    pub backend: Arc<EngineBackend>,
    pub url: String,
    pub ct: CancellationToken,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.ct.cancel();
    }
}

impl Env {
    pub async fn new() -> Env {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo_dir = git_repo();
        let repo = repo_dir.path().join("repo").display().to_string();
        accord_core::trust::grant(dir.path(), std::path::Path::new(&repo))
            .expect("trust fixture repository");
        let clock: Arc<dyn Clock> = Arc::new(TickClock {
            inner: TestClock::new(time::macros::datetime!(2026-03-01 09:00:00 UTC)),
        });
        let inspector = Arc::new(FixedInspector::new());
        let store = Store::open(dir.path(), clock.clone()).expect("store");
        let eng = Engine::new(EngineOptions {
            store,
            config: test_config(),
            version: "test".into(),
            instance: "inst-1".into(),
            clock,
            user_token: USER_TOKEN.into(),
            inspector: Some(inspector.clone()),
            data_dir: dir.path().to_path_buf(),
        })
        .expect("engine");
        let backend = Arc::new(EngineBackend::new(eng.clone(), "test"));
        let ct = CancellationToken::new();
        let bound = serve_http(backend.clone(), HttpOptions::default(), ct.clone())
            .await
            .expect("serve_http");
        Env {
            dir,
            _repo_dir: repo_dir,
            repo,
            eng,
            inspector,
            backend,
            url: bound.url,
            ct,
        }
    }

    /// Like [`Env::new`], with the configuration repository
    /// (`<data>/config`) attached to the backend (config tools, prompts).
    pub async fn with_config() -> Env {
        let mut env = Env::new().await;
        env.ct.cancel();
        let repo = accord_config::ConfigRepo::open(
            env.dir.path(),
            &test_config(),
            Arc::new(TickClock {
                inner: TestClock::new(time::macros::datetime!(2026-03-01 09:00:00 UTC)),
            }),
        )
        .expect("config repo");
        let backend = Arc::new(EngineBackend::new(env.eng.clone(), "test").with_config(repo));
        let ct = CancellationToken::new();
        let bound = serve_http(backend.clone(), HttpOptions::default(), ct.clone())
            .await
            .expect("serve_http");
        env.backend = backend;
        env.url = bound.url;
        env.ct = ct;
        env
    }

    pub async fn client(&self, token: &str) -> Client {
        Client::connect(&self.url, Some(token))
            .await
            .expect("connect")
    }

    pub async fn user(&self) -> Client {
        self.client(USER_TOKEN).await
    }

    /// Starts an objective through `accord_start_objective`.
    pub async fn start(&self, user: &Client) -> String {
        let r = user
            .call(
                "accord_start_objective",
                json!({
                    "title": "Add CSV export",
                    "description": "Users want CSV.",
                    "repo_path": self.repo,
                    "criteria": [
                        {"text": "CSV export works end to end"},
                        {"text": "Export has unit tests", "check": "unit"}
                    ]
                }),
            )
            .await
            .expect("start objective");
        r["objective_id"].as_str().expect("objective_id").to_owned()
    }

    pub fn jobs(&self, obj: &str, state: Option<JobState>) -> Vec<Job> {
        self.eng
            .activity(&Identity::User, obj)
            .expect("activity")
            .jobs
            .into_iter()
            .filter(|j| state.is_none_or(|s| j.state == s))
            .collect()
    }

    pub fn queued(&self, obj: &str) -> Vec<Job> {
        self.jobs(obj, Some(JobState::Queued))
    }

    /// The scheduler's claim: attempt, job running, attempt token.
    pub fn claim(&self, job_id: &str) -> Claimed {
        let (job, attempt, token) = self
            .eng
            .exec(|tx| {
                let mut j = tx.get_job(job_id)?;
                if j.state != JobState::Queued {
                    return Err(Error::conflict(format!("job {} is {}", j.id, j.state)));
                }
                let mut n = j.attempts;
                for p in tx.list_attempts_by_job(&j.id)? {
                    n = n.max(p.n);
                }
                n += 1;
                let now = tx.now();
                let id = ids::attempt_id(&j.id, n);
                tx.create_attempt(&Attempt {
                    id: id.clone(),
                    job_id: j.id.clone(),
                    n,
                    state: AttemptState::Running,
                    owner: "inst-1".into(),
                    session_id: String::new(),
                    request_id: ids::attempt_request_id(&id),
                    lease_expires_at: now + time::Duration::minutes(10),
                    started_at: now,
                    ended_at: None,
                    error: String::new(),
                    cost_usd: 0.0,
                    log: None,
                    token_hash: String::new(),
                })?;
                j.state = JobState::Running;
                j.attempts = n;
                tx.update_job(&j)?;
                let token = persona::issue_attempt_token(tx, &id)?;
                Ok((j, tx.get_attempt(&id)?, token))
            })
            .expect("claim");
        let who = self.eng.authenticate(Some(&token)).expect("authenticate");
        Claimed {
            job,
            attempt,
            token,
            who,
        }
    }

    pub fn finish(&self, c: &Claimed, kind: OutcomeKind) {
        let out = AttemptOutcome {
            session_id: format!("sess-{}", c.job.id),
            cost_usd: 0.01,
            ..AttemptOutcome::new(&c.attempt.id, kind)
        };
        self.eng.finish_attempt(out).expect("finish_attempt");
    }

    /// Calls `tool` and returns `(value, error)`.
    pub async fn call(c: &Client, tool: &str, args: Value) -> Value {
        match c.call(tool, args).await {
            Ok(v) => v,
            Err(e) => panic!("{tool} failed: {e:?}"),
        }
    }
}
