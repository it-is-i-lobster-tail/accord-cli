//! Black-box system-test harness for Accord.
//!
//! Tests start real `accordd` processes on temporary data directories and
//! talk to them only through what a user or an app has: an MCP client with
//! the user's bearer token ([`Api`]), raw HTTP ([`http`]), the `accord` CLI
//! ([`cli`]) and the stdio bridge ([`StdioMcp`]). Nothing here links the
//! engine, the scheduler or the store.

#![allow(clippy::missing_panics_doc)]

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use accord_mcp::{Client, ToolError};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

mod binaries;
pub use binaries::Bins;

/// Return this suite's executable paths.
pub fn bins() -> &'static Bins {
    binaries::binaries("accord-fakeworker")
}

// ---------------------------------------------------------------- sandbox

/// A temporary directory tree for one test: homes, repositories, control
/// files. Removed on drop.
pub struct Sandbox {
    root: tempfile::TempDir,
    n: std::sync::atomic::AtomicUsize,
}

impl Default for Sandbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Sandbox {
    /// A fresh sandbox.
    pub fn new() -> Self {
        Sandbox {
            root: tempfile::Builder::new()
                .prefix("acst")
                .tempdir()
                .expect("tempdir"),
            n: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// `<root>/<name>` (not created).
    pub fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn next(&self, prefix: &str) -> PathBuf {
        let n = self.n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.path(&format!("{prefix}{n}"))
    }

    /// A fresh, not yet existing data directory path.
    pub fn home(&self) -> PathBuf {
        self.next("home")
    }

    /// A temp git repository with one commit on branch `main`.
    pub fn repo(&self) -> PathBuf {
        let dir = self.next("repo");
        std::fs::create_dir_all(&dir).expect("mkdir repo");
        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("README.md"), "# demo\n").expect("write README");
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "initial"]);
        dir
    }

    /// Create an explicitly approved fixture using the local owner CLI.
    /// Use `repo()` instead to test untrusted paths or configuration alone.
    pub async fn trusted_repo(&self, home: &Path) -> PathBuf {
        let repo = self.repo();
        let out = cli(home, &["trust", "grant", repo.to_str().unwrap()]).await;
        assert_eq!(out.code, 0, "grant test repository: {}", out.stderr);
        repo
    }

    /// A fresh directory (created).
    pub fn dir(&self, prefix: &str) -> PathBuf {
        let d = self.next(prefix);
        std::fs::create_dir_all(&d).expect("mkdir");
        d
    }
}

/// Environment for git subprocesses: identity set, no user/system config.
pub fn git_env() -> Vec<(&'static str, &'static str)> {
    vec![
        ("GIT_AUTHOR_NAME", "Test"),
        ("GIT_AUTHOR_EMAIL", "test@example.com"),
        ("GIT_COMMITTER_NAME", "Test"),
        ("GIT_COMMITTER_EMAIL", "test@example.com"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ]
}

/// Runs git in `dir`, panicking on failure.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .envs(git_env())
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

// ---------------------------------------------------------------- waiting

/// Polls `cond` every 50 ms until it returns true; panics after `timeout`.
pub async fn wait_until<F, Fut>(timeout: Duration, what: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + timeout;
    loop {
        if cond().await {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {timeout:?} waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ---------------------------------------------------------------- processes

fn sh(cmd: &str) {
    let _ = std::process::Command::new("sh").args(["-c", cmd]).output();
}

/// Sends SIGKILL to `pid` and its process group.
pub fn kill_process(pid: u32) {
    if pid > 0 {
        sh(&format!(
            "kill -9 -- -{pid} 2>/dev/null; kill -9 {pid} 2>/dev/null"
        ));
    }
}

/// Whether `pid` is a live (non-zombie) process.
pub fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("/bin/ps")
            .args(["-p", &pid.to_string(), "-o", "stat="])
            .output()
            .expect("inspect worker");
        assert!(
            output.status.success()
                || (output.status.code() == Some(1) && output.stderr.is_empty()),
            "ps failed: {output:?}"
        );
        let status = String::from_utf8_lossy(&output.stdout);
        !status.trim().is_empty() && !status.trim().starts_with('Z')
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Linux returns ENOENT on open or ESRCH if the worker exits before read.
        const ESRCH: i32 = 3;
        let s = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(v) => v,
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(ESRCH) =>
            {
                assert!(std::path::Path::new("/proc/self/stat").exists());
                return false;
            }
            Err(e) => panic!("inspect worker: {e}"),
        };
        match s.rfind(')') {
            Some(i) => s[i + 1..]
                .trim_start()
                .chars()
                .next()
                .is_some_and(|c| c != 'Z' && c != 'X'),
            None => true,
        }
    }
}

// ---------------------------------------------------------------- daemon

/// A running `accordd` process on a data directory.
pub struct Daemon {
    /// The data directory.
    pub home: PathBuf,
    extra: Vec<String>,
    env: std::collections::BTreeMap<String, String>,
    bind: String,
    log_path: PathBuf,
    child: Option<Child>,
}

impl Daemon {
    /// Starts `accordd --home <home> --bind 127.0.0.1:0 --tick 100ms
    /// <extra...>` and waits until it serves MCP.
    pub async fn start(home: &Path, extra: &[&str]) -> Daemon {
        Self::start_with_env(home, extra, &[]).await
    }

    /// Set variables on this daemon alone, including after a restart.
    pub async fn start_with_env(home: &Path, extra: &[&str], env: &[(&str, &str)]) -> Daemon {
        let mut d = Daemon {
            home: home.to_path_buf(),
            extra: extra.iter().map(|s| (*s).to_owned()).collect(),
            env: env.iter().map(|&(k, v)| (k.into(), v.into())).collect(),
            bind: "127.0.0.1:0".into(),
            log_path: home.with_extension("log"),
            child: None,
        };
        d.spawn().await;
        d
    }

    /// Starts a daemon with the fake worker configured on a fresh home.
    pub async fn start_with_fake(sb: &Sandbox, extra: &[&str]) -> (Daemon, FakeEnv) {
        let home = sb.home();
        let fe = FakeEnv::install(sb, &home);
        (Daemon::start(&home, extra).await, fe)
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&bins().accordd);
        cmd.arg("--home")
            .arg(&self.home)
            .arg("--bind")
            .arg(&self.bind)
            .args(["--tick", "100ms"])
            .args(&self.extra)
            .envs(git_env())
            .envs(&self.env)
            .stdin(Stdio::null())
            .kill_on_drop(false);
        cmd
    }

    async fn spawn(&mut self) {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
            .expect("open daemon log");
        let mut cmd = self.command();
        cmd.stdout(log.try_clone().expect("clone log")).stderr(log);
        let child = cmd.spawn().expect("spawn accordd");
        let pid = child.id().expect("pid");
        self.child = Some(child);
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(st) = self
                .child
                .as_mut()
                .and_then(|c| c.try_wait().ok().flatten())
            {
                panic!("accordd exited during startup ({st}); log:\n{}", self.log());
            }
            if let Some((url, p)) = self.endpoint()
                && p == pid
                && let Ok(tok) = std::fs::read_to_string(self.home.join("user.token"))
                && let Ok(c) = Client::connect(&url, Some(tok.trim())).await
            {
                c.close().await;
                // remember the real port so a restart can reuse it
                if let Some(port) = url
                    .strip_prefix("http://")
                    .and_then(|r| r.split('/').next())
                {
                    self.bind = port.to_owned();
                }
                return;
            }
            assert!(
                Instant::now() < deadline,
                "accordd did not become ready; log:\n{}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// `(url, pid)` from `endpoint.json`, if present.
    pub fn endpoint(&self) -> Option<(String, u32)> {
        let b = std::fs::read(self.home.join("endpoint.json")).ok()?;
        let v: Value = serde_json::from_slice(&b).ok()?;
        Some((
            v["url"].as_str()?.to_owned(),
            u32::try_from(v["pid"].as_u64()?).ok()?,
        ))
    }

    /// The MCP URL.
    pub fn url(&self) -> String {
        self.endpoint().expect("endpoint.json").0
    }

    /// `host:port` of the listener.
    pub fn addr(&self) -> String {
        self.url()
            .strip_prefix("http://")
            .and_then(|r| r.split('/').next())
            .expect("addr")
            .to_owned()
    }

    /// The user's bearer token.
    pub fn token(&self) -> String {
        std::fs::read_to_string(self.home.join("user.token"))
            .expect("user.token")
            .trim()
            .to_owned()
    }

    /// A new MCP client with the user's identity.
    pub async fn api(&self) -> Api {
        Api::connect(&self.url(), &self.token()).await
    }

    /// The daemon's log.
    pub fn log(&self) -> String {
        std::fs::read_to_string(&self.log_path).unwrap_or_default()
    }

    /// Process ID.
    pub fn pid(&self) -> u32 {
        self.child.as_ref().and_then(Child::id).unwrap_or(0)
    }

    /// Whether the process is still running.
    pub fn alive(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    /// SIGKILL: no cleanup runs.
    pub async fn kill9(&mut self) {
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill().await;
        }
    }

    /// SIGTERM, then waits up to `timeout` for the process to exit.
    pub async fn term(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let pid = self.pid();
        sh(&format!("kill -TERM {pid}"));
        let c = self.child.as_mut()?;
        tokio::time::timeout(timeout, c.wait()).await.ok()?.ok()
    }

    /// Starts a new process on the same data directory and the same port
    /// (the old one must be dead).
    pub async fn restart(&mut self, extra: &[&str]) {
        assert!(!self.alive(), "restart: previous accordd still alive");
        self.extra = extra.iter().map(|s| (*s).to_owned()).collect();
        self.spawn().await;
    }

    /// Runs a second `accordd` on this data directory with `extra` flags
    /// (instead of `--bind`'s default) and returns its exit status (None if
    /// it was still running after `wait` and had to be killed) and output.
    pub async fn run_second(&self, extra: &[&str], wait: Duration) -> (Option<i32>, String) {
        let mut cmd = Command::new(&bins().accordd);
        cmd.arg("--home")
            .arg(&self.home)
            .args(extra)
            .envs(git_env())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().expect("spawn second accordd");
        let mut out = child.stdout.take().expect("stdout");
        let mut err = child.stderr.take().expect("stderr");
        let status = tokio::time::timeout(wait, child.wait()).await;
        let code = match status {
            Ok(Ok(st)) => Some(st.code().unwrap_or(-1)),
            _ => {
                let _ = child.kill().await;
                None
            }
        };
        let mut text = String::new();
        let _ = out.read_to_string(&mut text).await;
        let _ = err.read_to_string(&mut text).await;
        (code, text)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(c) = self.child.as_mut() {
            let _ = c.start_kill();
        }
    }
}

// ---------------------------------------------------------------- MCP client

/// A user-identity MCP client with JSON conveniences.
#[derive(Clone)]
pub struct Api(pub Arc<Client>);

impl Api {
    /// Connects to `url` with `token`.
    pub async fn connect(url: &str, token: &str) -> Api {
        match Client::connect_as(url, Some(token), "accord-systest", "0").await {
            Ok(c) => Api(Arc::new(c)),
            Err(e) => panic!("connect {url}: {}: {}", e.code, e.message),
        }
    }

    /// Calls a tool.
    pub async fn call(&self, tool: &str, args: Value) -> Result<Value, ToolError> {
        self.0.call(tool, args).await
    }

    /// Calls a tool, panicking on failure.
    pub async fn ok(&self, tool: &str, args: Value) -> Value {
        match self.0.call(tool, args.clone()).await {
            Ok(v) => v,
            Err(e) => panic!(
                "{tool} {args} failed: {}: {} {:?}",
                e.code, e.message, e.details
            ),
        }
    }

    /// Calls a tool that must fail; returns the error.
    pub async fn err(&self, tool: &str, args: Value) -> ToolError {
        match self.0.call(tool, args.clone()).await {
            Ok(v) => panic!("{tool} {args} unexpectedly succeeded: {v}"),
            Err(e) => e,
        }
    }

    /// `accord_status`.
    pub async fn status(&self) -> Value {
        self.ok("accord_status", Value::Null).await
    }

    /// Starts an objective with required `system` criteria; returns
    /// `(objective_id, result)`.
    pub async fn start_objective(
        &self,
        repo: &Path,
        request_id: &str,
        criteria: &[&str],
    ) -> (String, Value) {
        let crit: Vec<Value> = criteria.iter().map(|t| json!({"text": t})).collect();
        let r = self
            .ok(
                "accord_start_objective",
                json!({
                    "title": format!("Objective {request_id}"),
                    "description": "system test objective",
                    "repo_path": repo,
                    "request_id": request_id,
                    "criteria": crit,
                }),
            )
            .await;
        let id = r["objective_id"].as_str().expect("objective_id").to_owned();
        (id, r)
    }

    /// `accord_add_criterion`.
    pub async fn add_criterion(
        &self,
        obj: &str,
        request_id: &str,
        text: &str,
    ) -> Result<Value, ToolError> {
        self.call(
            "accord_add_criterion",
            json!({"objective_id": obj, "text": text, "request_id": request_id}),
        )
        .await
    }

    /// `accord_update_criterion` pinned at `expected_rev`.
    pub async fn update_criterion(
        &self,
        cid: &str,
        request_id: &str,
        text: &str,
        expected_rev: i64,
    ) -> Result<Value, ToolError> {
        self.call(
            "accord_update_criterion",
            json!({"criterion_id": cid, "text": text, "request_id": request_id, "expected_rev": expected_rev}),
        )
        .await
    }

    /// `accord_report_finding` (non-blocking, code route).
    pub async fn open_finding(
        &self,
        obj: &str,
        request_id: &str,
        title: &str,
    ) -> Result<Value, ToolError> {
        self.call(
            "accord_report_finding",
            json!({
                "objective_id": obj, "title": title, "detail": "detail", "route": "code",
                "severity": "non_blocking", "request_id": request_id,
            }),
        )
        .await
    }

    /// `accord_snapshot` of an objective.
    pub async fn snapshot(&self, obj: &str) -> Value {
        self.ok("accord_snapshot", json!({"objective_id": obj}))
            .await
    }

    /// `accord_record`.
    pub async fn record(&self, id: &str, history: bool) -> Value {
        self.ok("accord_record", json!({"id": id, "history": history}))
            .await
    }

    /// `accord_activity`.
    pub async fn activity(&self, obj: &str) -> Value {
        self.ok("accord_activity", json!({"objective_id": obj}))
            .await
    }

    /// Every event of a scope (`""` = all) by paging with explicit `after`
    /// (which never touches a cursor).
    pub async fn all_events(&self, scope: &str) -> Vec<Value> {
        let mut out = Vec::new();
        let mut after = 0;
        let consumer = format!("test:all:{scope}:{}", out.len());
        loop {
            let mut args = json!({"consumer": consumer, "after": after, "limit": 500});
            if !scope.is_empty() {
                args["objective_id"] = json!(scope);
            }
            let pg = self.ok("accord_events", args).await;
            let evs = pg["events"].as_array().cloned().unwrap_or_default();
            let n = evs.len();
            out.extend(evs);
            if pg["more"] != true || n == 0 {
                return out;
            }
            after = pg["next_seq"].as_i64().expect("next_seq");
        }
    }

    /// The objective completes when the last terminal report is processed; the
    /// service marks that attempt and its job `succeeded` only once it sees
    /// the worker process end, a moment later. Waits (bounded, 20s) until no
    /// job is queued or running so that job states can be asserted.
    pub async fn wait_jobs_idle(&self, obj: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let act = self.activity(obj).await;
            let busy = act["jobs"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|j| matches!(j["state"].as_str(), Some("queued" | "running")));
            if !busy || Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// `(state, phase, readiness)` of an objective.
    pub async fn objective_state(&self, obj: &str) -> (String, String, String) {
        let r = self.record(obj, false).await;
        let s = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        (
            s(&r["record"]["state"]),
            s(&r["record"]["data"]["phase"]),
            s(&r["record"]["data"]["readiness"]),
        )
    }

    /// Waits until the objective is `completed` with readiness `ready`;
    /// panics (with the activity) on failure states or timeout.
    pub async fn wait_completed(&self, obj: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            let (state, phase, ready) = self.objective_state(obj).await;
            if state == "completed" {
                assert_eq!(ready, "ready", "objective completed with readiness {ready}");
                self.wait_jobs_idle(obj).await;
                return;
            }
            let act = self.activity(obj).await;
            assert!(
                !matches!(state.as_str(), "failed" | "cancelled" | "blocked"),
                "objective ended in state {state} (phase {phase})\nactivity: {act}"
            );
            assert!(
                Instant::now() < deadline,
                "objective not completed after {timeout:?}: state={state} phase={phase}\nactivity: {act}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Api {
    /// The running attempt of a job of `kind` in the objective, if any.
    pub async fn running_attempt(&self, obj: &str, kind: &str) -> Option<Value> {
        let act = self.activity(obj).await;
        let jobs = act["jobs"].as_array().cloned().unwrap_or_default();
        act["attempts"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|a| {
                (a["state"] == "running"
                    && jobs
                        .iter()
                        .any(|j| j["id"] == a["job_id"] && j["kind"] == kind))
                .then(|| a.clone())
            })
    }

    /// A job of an objective by ID.
    pub async fn job(&self, obj: &str, id: &str) -> Value {
        let act = self.activity(obj).await;
        act["jobs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|j| j["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("job {id} not found in {act}"))
    }
}

/// Asserts the event log never creates a record twice nor accepts a request
/// ID twice.
pub fn check_no_duplicate_records(events: &[Value]) {
    let mut created = std::collections::BTreeSet::new();
    let mut accepted = std::collections::BTreeSet::new();
    for e in events {
        let id = e["record_id"].as_str().unwrap_or_default().to_owned();
        let rid = e["request_id"].as_str().unwrap_or_default().to_owned();
        match e["type"].as_str() {
            Some("record.created") => {
                assert!(created.insert(id.clone()), "record {id} created twice")
            }
            Some("report.accepted") => assert!(
                accepted.insert(rid.clone()),
                "request {rid} accepted twice (seq {})",
                e["seq"]
            ),
            _ => {}
        }
    }
}

/// The records of `kind` in a snapshot.
pub fn records_of<'a>(snap: &'a Value, kind: &str) -> Vec<&'a Value> {
    snap["records"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["kind"] == kind)
        .collect()
}

/// The events of `typ`.
pub fn events_of<'a>(events: &'a [Value], typ: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == typ).collect()
}

/// Checks a snapshot against the event log: the records and revisions must
/// be exactly what the record events up to `snap.cursor` describe.
pub fn check_snapshot_matches_events(snap: &Value, events: &[Value]) -> Result<(), String> {
    let cursor = snap["cursor"].as_i64().unwrap_or(0);
    let mut want = std::collections::BTreeMap::<String, i64>::new();
    for e in events {
        if e["seq"].as_i64().unwrap_or(0) > cursor {
            break;
        }
        if matches!(
            e["type"].as_str(),
            Some("record.created" | "record.updated")
        ) && let Some(id) = e["record_id"].as_str()
        {
            let rev = e["record_rev"].as_i64().unwrap_or(0);
            let slot = want.entry(id.to_owned()).or_insert(0);
            *slot = (*slot).max(rev);
        }
    }
    let got: std::collections::BTreeMap<String, i64> = snap["records"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            (
                r["id"].as_str().unwrap_or_default().to_owned(),
                r["rev"].as_i64().unwrap_or(0),
            )
        })
        .collect();
    let mut problems = Vec::new();
    for (id, rev) in &want {
        match got.get(id) {
            None => problems.push(format!(
                "record {id} (rev {rev} per events) missing from snapshot"
            )),
            Some(g) if g != rev => {
                problems.push(format!("record {id} rev {g} in snapshot, {rev} per events"))
            }
            _ => {}
        }
    }
    for (id, rev) in &got {
        if !want.contains_key(id) {
            problems.push(format!(
                "record {id} (rev {rev}) in snapshot but no event up to cursor {cursor} creates it"
            ));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        let n = problems.len();
        problems.truncate(5);
        Err(format!(
            "snapshot at cursor {cursor} does not match event log ({n} problems): {}",
            problems.join("; ")
        ))
    }
}

// ---------------------------------------------------------------- fake worker

/// The fake worker's configuration and control files for one home.
pub struct FakeEnv {
    /// Control directory (`control.json`, `runs.jsonl`, `hung-*.pid`, ...).
    pub dir: PathBuf,
}

impl FakeEnv {
    /// Writes `<home>/config.json` with two `script` providers ("claude"
    /// and "codex") that run the fake worker, and an empty control file.
    pub fn install(sb: &Sandbox, home: &Path) -> FakeEnv {
        let fe = FakeEnv { dir: sb.dir("ctl") };
        fe.set_control(&json!({}));
        let prov = json!({
            "kind": "script",
            "binary": bins().fakeworker,
            "env": {"ACCORD_FAKE_CONTROL": fe.control_path()},
        });
        let cfg = json!({
            "providers": {"claude": prov, "codex": prov},
            "limits": {"retry_backoff_base": "100ms", "retry_backoff_max": "1s"},
        });
        std::fs::create_dir_all(home).expect("mkdir home");
        std::fs::write(
            home.join("config.json"),
            serde_json::to_vec_pretty(&cfg).expect("json"),
        )
        .expect("write config");
        fe
    }

    /// Path of the control file.
    pub fn control_path(&self) -> PathBuf {
        self.dir.join("control.json")
    }

    /// Atomically replaces the control file.
    pub fn set_control(&self, v: &Value) {
        let tmp = self.dir.join("control.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(v).expect("json")).expect("write control");
        std::fs::rename(&tmp, self.control_path()).expect("rename control");
    }

    /// Every run recorded so far.
    pub fn runs(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join("runs.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// Runs of one job kind.
    pub fn runs_of(&self, kind: &str) -> Vec<Value> {
        self.runs()
            .into_iter()
            .filter(|r| r["kind"] == kind)
            .collect()
    }

    /// PID of the worker hung on `kind`, or 0.
    pub fn hung_pid(&self, kind: &str) -> u32 {
        std::fs::read_to_string(self.dir.join(format!("hung-{kind}.pid")))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0)
    }

    /// Forgets the hung marker of `kind`.
    pub fn clear_hung(&self, kind: &str) {
        let _ = std::fs::remove_file(self.dir.join(format!("hung-{kind}.pid")));
    }

    /// The attempt token a worker of `kind` wrote (needs `dump_token` or a
    /// hang on that kind).
    pub fn token_of(&self, kind: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(format!("token-{kind}.txt"))).ok()
    }
}

impl Drop for FakeEnv {
    fn drop(&mut self) {
        // Never leave a hung worker behind.
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with("hung-")
                    && name.ends_with(".pid")
                    && let Some(pid) = std::fs::read_to_string(e.path())
                        .ok()
                        .and_then(|s| s.trim().parse::<u32>().ok())
                {
                    kill_process(pid);
                }
            }
        }
    }
}

impl FakeEnv {
    /// Simulates a crash with work in flight: SIGKILLs the service and the
    /// worker hung on `kind`, waits for the worker to die, clears its marker
    /// and lets the next worker run normally.
    pub async fn crash(&self, d: &mut Daemon, kind: &str) {
        let pid = self.hung_pid(kind);
        assert!(pid > 0, "no worker hung on {kind}");
        d.kill9().await;
        kill_process(pid);
        wait_until(
            Duration::from_secs(10),
            "the hung worker to die",
            || async move { !process_alive(pid) },
        )
        .await;
        self.clear_hung(kind);
        self.set_control(&json!({}));
    }
}

// ---------------------------------------------------------------- CLI

/// The result of an `accord` CLI run.
#[derive(Debug, Clone)]
pub struct CliOut {
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
    /// Exit code.
    pub code: i32,
}

impl CliOut {
    /// Parses stdout as JSON.
    pub fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim()).unwrap_or_else(|e| {
            panic!(
                "cli stdout is not JSON: {e}\nstdout: {}\nstderr: {}",
                self.stdout, self.stderr
            )
        })
    }
}

/// Runs `accord --home <home> args...`.
pub async fn cli(home: &Path, args: &[&str]) -> CliOut {
    cli_env(home, &[], args).await
}

/// [`cli`] with extra environment variables.
pub async fn cli_env(home: &Path, env: &[(&str, &str)], args: &[&str]) -> CliOut {
    let out = Command::new(&bins().accord)
        .arg("--home")
        .arg(home)
        .args(args)
        .envs(git_env())
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .await
        .expect("run accord");
    CliOut {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

// ---------------------------------------------------------------- raw HTTP

/// Raw HTTP/1.1 against the service, for tests of the protocol itself.
pub mod http {
    use super::{AsyncReadExt, AsyncWriteExt, Duration};

    /// A parsed response.
    #[derive(Debug, Clone)]
    pub struct Resp {
        /// Status code.
        pub status: u16,
        /// Header (lower-cased name, value) pairs.
        pub headers: Vec<(String, String)>,
        /// Body.
        pub body: String,
    }

    impl Resp {
        /// First header with this (case-insensitive) name.
        pub fn header(&self, name: &str) -> Option<&str> {
            let n = name.to_ascii_lowercase();
            self.headers
                .iter()
                .find(|(k, _)| *k == n)
                .map(|(_, v)| v.as_str())
        }
    }

    /// Sends one request to `addr` (`host:port`). `host` overrides the Host
    /// header; `headers` are added verbatim.
    pub async fn request(
        addr: &str,
        method: &str,
        path: &str,
        host: Option<&str>,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Resp {
        let mut s = tokio::net::TcpStream::connect(addr).await.expect("connect");
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
            host.unwrap_or(addr)
        );
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        if let Some(b) = body {
            req.push_str(&format!("Content-Length: {}\r\n", b.len()));
        }
        req.push_str("\r\n");
        if let Some(b) = body {
            req.push_str(b);
        }
        // A size-limit refusal can arrive before the upload completes. A
        // broken pipe alone is never proof of rejection. Read the reply.
        let interrupted = match s.write_all(req.as_bytes()).await {
            Ok(()) => false,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                true
            }
            Err(e) => panic!("write request: {e}"),
        };
        let mut raw = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut raw))
            .await
            .expect("response timed out");
        let reset = match read {
            Ok(_) => false,
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => true,
            Err(e) => panic!("read response: {e}"),
        };
        let response = parse_response(method, &raw, reset || interrupted);
        assert!(
            !interrupted || response.status >= 400,
            "successful reply to a partial request"
        );
        response
    }

    fn parse_response(method: &str, mut raw: &[u8], reset: bool) -> Resp {
        let (status, headers) = loop {
            let end = raw
                .windows(4)
                .position(|bytes| bytes == b"\r\n\r\n")
                .expect("incomplete HTTP response headers");
            let mut lines = std::str::from_utf8(&raw[..end])
                .expect("HTTP headers")
                .lines();
            let status = lines
                .next()
                .and_then(|line| line.strip_prefix("HTTP/1."))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|code| code.parse::<u16>().ok())
                .expect("HTTP status");
            raw = &raw[end + 4..];
            if (100..200).contains(&status) && status != 101 {
                continue;
            }
            let headers: Vec<_> = lines
                .filter_map(|line| line.split_once(':'))
                .map(|(key, value)| (key.trim().to_ascii_lowercase(), value.trim().to_owned()))
                .collect();
            break (status, headers);
        };
        let header = |key| {
            headers
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        };
        // A server can send an early rejection and reset while the peer is
        // still uploading. Only a complete, independently framed reply counts.
        let body = if method == "HEAD" || matches!(status, 204 | 304) {
            assert!(raw.is_empty(), "unexpected body for HTTP {status}");
            Vec::new()
        } else if header("transfer-encoding").is_some_and(|value| {
            value
                .rsplit(',')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("chunked")
        }) {
            dechunk(raw).expect("incomplete chunked HTTP response")
        } else if let Some(length) = header("content-length") {
            assert_eq!(
                raw.len(),
                length.parse::<usize>().expect("HTTP Content-Length"),
                "incomplete HTTP response body"
            );
            raw.to_vec()
        } else {
            assert!(
                !reset,
                "connection reset before a close-delimited response completed"
            );
            raw.to_vec()
        };
        Resp {
            status,
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        }
    }

    fn dechunk(mut rest: &[u8]) -> Option<Vec<u8>> {
        let mut body = Vec::new();
        loop {
            let end = rest.windows(2).position(|bytes| bytes == b"\r\n")?;
            let line = std::str::from_utf8(&rest[..end]).ok()?;
            let size = line.split(';').next()?.trim();
            let size = usize::from_str_radix(size, 16).ok()?;
            rest = &rest[end + 2..];
            if size == 0 {
                return (rest == b"\r\n" || rest.ends_with(b"\r\n\r\n")).then_some(body);
            }
            body.extend_from_slice(rest.get(..size)?);
            rest = rest.get(size..)?.strip_prefix(b"\r\n")?;
        }
    }

    /// POST of a JSON-RPC request to `/mcp` with the standard headers.
    pub async fn rpc(
        addr: &str,
        bearer: Option<&str>,
        method: &str,
        params: serde_json::Value,
        extra: &[(&str, &str)],
    ) -> Resp {
        let body =
            serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
                .to_string();
        let auth = bearer.map(|t| format!("Bearer {t}"));
        let mut headers: Vec<(&str, &str)> = vec![
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
        ];
        if let Some(a) = auth.as_deref() {
            headers.push(("Authorization", a));
        }
        headers.extend_from_slice(extra);
        request(addr, "POST", "/mcp", None, &headers, Some(&body)).await
    }

    #[cfg(test)]
    mod tests {
        use super::parse_response;

        #[tokio::test]
        async fn early_refusal_while_uploading_requires_a_real_response() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap().to_string();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                socket.read_exact(&mut [0; 16]).await.unwrap();
                socket
                    .write_all(
                        b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 7\r\n\r\nrefused",
                    )
                    .await
                    .unwrap();
                socket.shutdown().await.unwrap();
            });
            let body = "x".repeat(5 * 1024 * 1024);
            let reply = super::request(&addr, "POST", "/", None, &[], Some(&body)).await;
            server.await.unwrap();
            assert_eq!(reply.status, 413);
            assert_eq!(reply.body, "refused");
        }

        #[test]
        fn a_complete_rejection_after_continue_survives_a_reset() {
            let prefix = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 413 Payload Too Large\r\n";
            for body in [
                b"Content-Length: 7\r\n\r\nrefused".as_slice(),
                b"Transfer-Encoding: chunked\r\n\r\n7\r\nrefused\r\n0\r\n\r\n".as_slice(),
            ] {
                let response = parse_response("POST", &[prefix.as_slice(), body].concat(), true);
                assert_eq!(response.status, 413);
                assert_eq!(response.body, "refused");
            }
        }

        #[test]
        #[should_panic(expected = "incomplete HTTP response body")]
        fn a_reset_with_only_part_of_the_response_is_a_failure() {
            parse_response(
                "POST",
                b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 7\r\n\r\nref",
                true,
            );
        }
    }
}

// ---------------------------------------------------------------- stdio MCP

/// A JSON-RPC error.
#[derive(Debug, Clone)]
pub struct RpcError {
    /// JSON-RPC code.
    pub code: i64,
    /// Message.
    pub message: String,
}

/// A decoded `tools/call` result.
#[derive(Debug, Clone)]
pub struct ToolResult {
    /// `isError`.
    pub is_error: bool,
    /// The single text block.
    pub text: String,
    /// `structuredContent`, if any.
    pub structured: Option<Value>,
}

impl ToolResult {
    /// The text as JSON.
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text)
            .unwrap_or_else(|e| panic!("tool content is not JSON: {e}\n{}", self.text))
    }

    /// Panics unless the call succeeded; returns the JSON body.
    pub fn ok(&self, what: &str) -> Value {
        assert!(!self.is_error, "{what} failed: {}", self.text);
        self.json()
    }

    /// Panics unless the call failed; returns `(code, message, body)`.
    pub fn err(&self) -> (String, String, Value) {
        assert!(
            self.is_error,
            "expected an error result, got success: {}",
            self.text
        );
        let body = self.json();
        let code = body["code"].as_str().unwrap_or_default().to_owned();
        let msg = body["message"].as_str().unwrap_or_default().to_owned();
        assert!(
            !code.is_empty() && !msg.is_empty(),
            "error lacks code/message: {}",
            self.text
        );
        (code, msg, body)
    }
}

/// An MCP host speaking stdio to `accord mcp`, by hand.
pub struct StdioMcp {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: BufReader<ChildStdout>,
    next_id: i64,
    /// Everything the bridge wrote to stderr is discarded; stdout is the protocol.
    pub stderr_path: PathBuf,
}

impl StdioMcp {
    /// Spawns `accord --home <home> mcp`.
    pub fn spawn(sb: &Sandbox, home: &Path) -> StdioMcp {
        let stderr_path = sb.path(&format!(
            "bridge{}.err",
            sb.n.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let err = std::fs::File::create(&stderr_path).expect("stderr file");
        let mut child = Command::new(&bins().accord)
            .arg("--home")
            .arg(home)
            .arg("mcp")
            .envs(git_env())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(err)
            .kill_on_drop(true)
            .spawn()
            .expect("spawn accord mcp");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout");
        StdioMcp {
            child,
            stdin,
            lines: BufReader::new(stdout),
            next_id: 0,
            stderr_path,
        }
    }

    /// Bridge stderr so far.
    pub fn stderr(&self) -> String {
        std::fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }

    async fn send(&mut self, v: &Value) {
        let mut b = serde_json::to_vec(v).expect("json");
        b.push(b'\n');
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(&b).await.expect("write to accord mcp");
        stdin.flush().await.expect("flush");
    }

    /// Sends a request and waits (60 s) for its response.
    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.request_within(method, params, Duration::from_secs(60))
            .await
    }

    /// [`request`](Self::request) with an explicit timeout.
    pub async fn request_within(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, RpcError> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let mut line = String::new();
            let n = tokio::time::timeout(left, self.lines.read_line(&mut line))
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "timeout waiting for {method} response; stderr: {}",
                        self.stderr()
                    )
                })
                .expect("read stdout");
            assert!(
                n > 0,
                "accord mcp closed stdout while waiting for {method}; stderr: {}",
                self.stderr()
            );
            if line.trim().is_empty() {
                continue;
            }
            let v: Value = serde_json::from_str(line.trim()).unwrap_or_else(|_| {
                panic!("stdout carries a non-JSON line (stdio must carry only protocol messages): {line:?}")
            });
            if v["id"] != json!(id) {
                continue;
            }
            if let Some(e) = v.get("error") {
                return Err(RpcError {
                    code: e["code"].as_i64().unwrap_or(0),
                    message: e["message"].as_str().unwrap_or_default().to_owned(),
                });
            }
            return Ok(v["result"].clone());
        }
    }

    /// Sends a notification.
    pub async fn notify(&mut self, method: &str) {
        self.send(&json!({"jsonrpc": "2.0", "method": method}))
            .await;
    }

    /// `initialize` + `notifications/initialized`; returns the initialize result.
    pub async fn handshake(&mut self) -> Value {
        let init = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": {"name": "systest-app", "version": "0"},
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("initialize: {e:?}"));
        self.notify("notifications/initialized").await;
        init
    }

    /// `tools/list` names.
    pub async fn tool_names(&mut self) -> Vec<String> {
        let r = self
            .request("tools/list", json!({}))
            .await
            .expect("tools/list");
        let mut v: Vec<String> = r["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["name"].as_str().map(str::to_owned))
            .collect();
        v.sort();
        v
    }

    /// `tools/call`.
    pub async fn tool(&mut self, name: &str, args: Value) -> ToolResult {
        self.tool_within(name, args, Duration::from_secs(60)).await
    }

    /// `tools/call` with an explicit timeout.
    pub async fn tool_within(&mut self, name: &str, args: Value, timeout: Duration) -> ToolResult {
        let res = self
            .request_within(
                "tools/call",
                json!({"name": name, "arguments": args}),
                timeout,
            )
            .await
            .unwrap_or_else(|e| panic!("tools/call {name} transport-level error: {e:?}"));
        let content = res["content"].as_array().cloned().unwrap_or_default();
        assert!(
            content.len() == 1 && content[0]["type"] == "text",
            "tool result content should be exactly one text block: {res}"
        );
        ToolResult {
            is_error: res["isError"].as_bool().unwrap_or(false),
            text: content[0]["text"].as_str().unwrap_or_default().to_owned(),
            structured: res.get("structuredContent").cloned(),
        }
    }

    /// Closes stdin (an app quitting) and waits for a clean exit.
    pub async fn close(&mut self) -> Option<std::process::ExitStatus> {
        self.stdin = None;
        tokio::time::timeout(Duration::from_secs(10), self.child.wait())
            .await
            .ok()
            .and_then(Result::ok)
    }
}
