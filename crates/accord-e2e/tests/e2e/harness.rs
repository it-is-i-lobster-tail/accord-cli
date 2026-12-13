//! The black-box harness: one `accordd` per test (real binary, loopback
//! HTTP), driven only through the real `accord` CLI. The agents are
//! `fakeworker` processes the service launches as `script` providers.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use accord_core::config::{Config, ModelProfile, ProviderConfig, ProviderKind};
use accord_core::service::{Activity, RecordWithHistory, Snapshot};
use accord_core::{Persona, Record};
use accord_e2e::scenario::{self, Scenario, TraceLine};
use serde_json::Value;

/// A generous bound for a whole objective to complete.
pub const LONG_WAIT: Duration = Duration::from_secs(150);

// ------------------------------------------------------------------ binaries

pub struct Bins {
    pub accordd: PathBuf,
    pub accord: PathBuf,
    pub fake: PathBuf,
}

/// Builds `accordd` and `accord` once (the test binary only gets
/// `fakeworker` from cargo) and returns the three paths.
pub fn bins() -> &'static Bins {
    static BINS: OnceLock<Bins> = OnceLock::new();
    BINS.get_or_init(|| {
        let fake = PathBuf::from(env!("CARGO_BIN_EXE_fakeworker"));
        let dir = fake.parent().expect("target dir").to_path_buf();
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let mut cmd = Command::new(cargo);
        cmd.args(["build", "-p", "accordd", "-p", "accord", "--quiet"])
            .current_dir(env!("CARGO_MANIFEST_DIR"));
        if dir.file_name().is_some_and(|n| n == "release") {
            cmd.arg("--release");
        }
        let out = cmd.output().expect("run cargo build");
        assert!(
            out.status.success(),
            "cargo build -p accordd -p accord failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let b = Bins {
            accordd: dir.join("accordd"),
            accord: dir.join("accord"),
            fake,
        };
        assert!(b.accordd.exists(), "missing {}", b.accordd.display());
        assert!(b.accord.exists(), "missing {}", b.accord.display());
        b
    })
}

// ------------------------------------------------------------------ soft assertions

/// Collects failed expectations so a test reports all of them at once.
#[derive(Default)]
pub struct Soft(pub Vec<String>);

impl Soft {
    pub fn new() -> Soft {
        Soft::default()
    }

    pub fn push(&mut self, m: String) {
        self.0.push(m);
    }

    /// Panics with every failure (and the diagnostics) when there are any.
    pub fn finish(self, e: &Env) {
        if !self.0.is_empty() {
            panic!(
                "{} expectation(s) failed:\n  - {}\n{}",
                self.0.len(),
                self.0.join("\n  - "),
                e.diagnostics()
            );
        }
    }
}

/// `chk!(soft, condition, "message {}", args)`.
#[macro_export]
macro_rules! chk {
    ($s:expr, $c:expr, $($a:tt)+) => {
        if !($c) {
            $s.push(format!($($a)+));
        }
    };
}

// ------------------------------------------------------------------ JSON helpers

static EMPTY: Vec<Value> = Vec::new();

/// Lenient accessors: a missing key reads as empty/zero/false.
pub trait Jx {
    fn s(&self, k: &str) -> &str;
    fn n(&self, k: &str) -> i64;
    fn b(&self, k: &str) -> bool;
    fn a(&self, k: &str) -> &Vec<Value>;
}

impl Jx for Value {
    fn s(&self, k: &str) -> &str {
        self[k].as_str().unwrap_or("")
    }
    fn n(&self, k: &str) -> i64 {
        self[k].as_i64().unwrap_or(0)
    }
    fn b(&self, k: &str) -> bool {
        self[k].as_bool().unwrap_or(false)
    }
    fn a(&self, k: &str) -> &Vec<Value> {
        self[k].as_array().unwrap_or(&EMPTY)
    }
}

pub fn contains<S: AsRef<str>>(list: &[S], s: &str) -> bool {
    list.iter().any(|x| x.as_ref() == s)
}

pub fn contains_line(text: &str, line: &str) -> bool {
    text.lines().any(|l| l == line)
}

/// Records of one kind, oldest first.
pub fn records_of<'a>(s: &'a Snapshot, kind: &str) -> Vec<&'a Record> {
    let mut v: Vec<&Record> = s
        .records
        .iter()
        .filter(|r| r.kind.as_str() == kind)
        .collect();
    v.sort_by_key(|r| r.created_at);
    v
}

pub fn assignments_of(a: &Activity, persona: Persona) -> Vec<&accord_core::Assignment> {
    a.assignments
        .iter()
        .filter(|x| x.persona == persona)
        .collect()
}

pub fn must<T, E: std::fmt::Display>(r: Result<T, E>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what}: {e}"),
    }
}

// ------------------------------------------------------------------ raw MCP

/// Calls one tool over MCP with `token` (connecting afresh): the error is
/// `(code, message)`; a refused connection reads as `unauthorized`.
pub fn mcp_call(
    url: &str,
    token: Option<&str>,
    tool: &str,
    args: Value,
) -> Result<Value, (String, String)> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async {
        let c = accord_mcp::Client::connect_as(url, token, "e2e", "0")
            .await
            .map_err(|e| (e.code.clone(), e.message.clone()))?;
        let r = c
            .call(tool, args)
            .await
            .map_err(|e| (e.code.clone(), e.message.clone()));
        c.close().await;
        r
    })
}

// ------------------------------------------------------------------ environment

/// Output of one `accord` invocation.
pub struct Cli {
    pub out: String,
    pub err: String,
    pub ok: bool,
}

/// One accordd instance with its data dir, a git repository to work on and a
/// fake-worker scenario.
pub struct Env {
    pub name: String,
    pub root: PathBuf,
    _tmp: tempfile::TempDir,
    pub home: PathBuf,
    pub repo: PathBuf,
    pub sc_path: PathBuf,
    pub log_path: PathBuf,
    pub git_env: Vec<(String, String)>,
    child: Option<Child>,
    pub obj: String,
    pub sc: Scenario,
    cli_seq: AtomicU64,
}

pub fn new_env(sc: Scenario) -> Env {
    Env::new(sc, |_| {})
}

impl Env {
    /// Writes config + scenario, creates the repository and starts accordd.
    /// `mutate` may adjust the configuration before it is written.
    pub fn new(sc: Scenario, mutate: impl FnOnce(&mut Config)) -> Env {
        let b = bins();
        let tmp = tempfile::Builder::new()
            .prefix("accord-e2e-")
            .tempdir()
            .expect("tempdir");
        let root = tmp.path().to_path_buf();
        let user_home = root.join("userhome");
        let home = root.join("home");
        for d in [&home, &user_home] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(user_home.join("gitconfig"), "").expect("gitconfig");
        let git_env = vec![
            ("HOME".to_owned(), user_home.display().to_string()),
            (
                "GIT_CONFIG_GLOBAL".to_owned(),
                user_home.join("gitconfig").display().to_string(),
            ),
            ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
            ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
            (
                "PATH".to_owned(),
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()),
            ),
        ];
        let sc_path = root.join("scn").join("scenario.json");
        sc.write(&sc_path).expect("write scenario");
        std::fs::create_dir_all(scenario::state_dir(&sc_path).join("gates")).expect("gates dir");

        let mut cfg = Config::default();
        cfg.providers.clear();
        cfg.profiles.clear();
        for p in ["claude", "codex"] {
            cfg.providers.insert(
                p.into(),
                ProviderConfig {
                    kind: ProviderKind::Script,
                    binary: b.fake.display().to_string(),
                    args: vec!["--provider".into(), p.into()],
                    env: BTreeMap::from([(
                        scenario::ENV_VAR.to_owned(),
                        sc_path.display().to_string(),
                    )]),
                },
            );
            cfg.profiles.insert(
                p.into(),
                ModelProfile {
                    provider: p.into(),
                    ..ModelProfile::default()
                },
            );
        }
        cfg.limits.job_timeout = Duration::from_secs(300).into();
        cfg.limits.retry_backoff_base = Duration::from_millis(50).into();
        cfg.limits.retry_backoff_max = Duration::from_millis(200).into();
        mutate(&mut cfg);
        cfg.validate().expect("test config is valid");
        std::fs::write(
            home.join("config.json"),
            serde_json::to_vec_pretty(&cfg).expect("config json"),
        )
        .expect("write config");

        let mut e = Env {
            name: std::thread::current().name().unwrap_or("test").to_owned(),
            repo: root.join("repo"),
            log_path: root.join("accordd.log"),
            root,
            _tmp: tmp,
            home,
            sc_path,
            git_env,
            child: None,
            obj: String::new(),
            sc,
            cli_seq: AtomicU64::new(0),
        };
        e.make_repo();
        e.start();
        e
    }

    // -------------------------------------------------------------- service

    pub fn start(&mut self) {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
            .expect("open log");
        let log2 = log.try_clone().expect("clone log");
        let mut cmd = Command::new(&bins().accordd);
        cmd.args(["--home"])
            .arg(&self.home)
            .args(["--bind", "127.0.0.1:0", "--tick", "100ms"])
            .env_clear()
            .envs(self.git_env.iter().cloned())
            .env("ACCORD_HOME", &self.home)
            .env("ACCORD_LOG", "info,rmcp=warn")
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(log2);
        let child = cmd.spawn().expect("spawn accordd");
        self.child = Some(child);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if self.cli(&["status"]).ok {
                return;
            }
            if let Some(c) = self.child.as_mut()
                && let Ok(Some(st)) = c.try_wait()
            {
                panic!("accordd exited at startup ({st}):\n{}", self.log_tail(40));
            }
            assert!(
                Instant::now() < deadline,
                "accordd did not come up:\n{}",
                self.log_tail(40)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// SIGTERM, then wait for the service to exit.
    pub fn stop(&mut self) {
        let Some(mut c) = self.child.take() else {
            return;
        };
        if c.try_wait().ok().flatten().is_none() {
            let _ = Command::new("kill")
                .args(["-TERM", &c.id().to_string()])
                .status();
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if c.try_wait().ok().flatten().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    pub fn log_tail(&self, n: usize) -> String {
        let b = std::fs::read_to_string(&self.log_path).unwrap_or_default();
        let lines: Vec<&str> = b.trim_end().lines().collect();
        lines[lines.len().saturating_sub(n)..].join("\n")
    }

    /// The service's MCP URL, from its endpoint file.
    pub fn url(&self) -> String {
        let b = must(
            std::fs::read(self.home.join("endpoint.json")),
            "read endpoint.json",
        );
        let v: Value = must(serde_json::from_slice(&b), "parse endpoint.json");
        v.s("url").to_owned()
    }

    // -------------------------------------------------------------- CLI

    /// Runs `accord <args>` against this instance (30s bound).
    pub fn cli(&self, args: &[&str]) -> Cli {
        let n = self.cli_seq.fetch_add(1, Ordering::Relaxed);
        let dir = self.root.join("cli");
        let _ = std::fs::create_dir_all(&dir);
        let (so, se) = (dir.join(format!("{n}.out")), dir.join(format!("{n}.err")));
        let fso = std::fs::File::create(&so).expect("stdout file");
        let fse = std::fs::File::create(&se).expect("stderr file");
        let mut child = Command::new(&bins().accord)
            .args(args)
            .env_clear()
            .envs(self.git_env.iter().cloned())
            .env("ACCORD_HOME", &self.home)
            .stdin(Stdio::null())
            .stdout(fso)
            .stderr(fse)
            .spawn()
            .expect("spawn accord");
        let deadline = Instant::now() + Duration::from_secs(30);
        let ok = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st.success(),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(4));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
            }
        };
        let out = std::fs::read_to_string(&so).unwrap_or_default();
        let err = std::fs::read_to_string(&se).unwrap_or_default();
        let _ = std::fs::remove_file(&so);
        let _ = std::fs::remove_file(&se);
        Cli { out, err, ok }
    }

    pub fn must_cli(&self, args: &[&str]) -> String {
        let r = self.cli(args);
        assert!(
            r.ok,
            "accord {} failed\nstdout: {}\nstderr: {}\n{}",
            args.join(" "),
            r.out,
            r.err,
            self.diagnostics()
        );
        r.out
    }

    pub fn json(&self, args: &[&str]) -> Value {
        let out = self.must_cli(args);
        match serde_json::from_str(&out) {
            Ok(v) => v,
            Err(e) => panic!("accord {}: bad JSON: {e}\n{out}", args.join(" ")),
        }
    }

    pub fn try_json(&self, args: &[&str]) -> Option<Value> {
        let r = self.cli(args);
        if !r.ok {
            return None;
        }
        serde_json::from_str(&r.out).ok()
    }

    fn typed<T: serde::de::DeserializeOwned>(&self, args: &[&str]) -> T {
        let v = self.json(args);
        match serde_json::from_value(v) {
            Ok(t) => t,
            Err(e) => panic!("accord {}: unexpected shape: {e}", args.join(" ")),
        }
    }

    pub fn view(&self, name: &str) -> Value {
        self.json(&["board", &self.obj, name])
    }
    pub fn overview(&self) -> Value {
        self.view("overview")
    }
    pub fn acceptance(&self) -> Value {
        self.view("acceptance")
    }
    pub fn work(&self) -> Value {
        self.view("work")
    }
    pub fn snapshot(&self) -> Snapshot {
        self.typed(&["snapshot", &self.obj])
    }
    pub fn activity(&self) -> Activity {
        self.typed(&["activity", &self.obj])
    }
    pub fn history(&self, id: &str) -> RecordWithHistory {
        self.typed(&["record", id, "--history"])
    }

    /// Open (or all) questions of the objective, as the CLI prints them.
    pub fn questions(&self, all: bool) -> Vec<Value> {
        let mut args = vec!["questions", self.obj.as_str()];
        if all {
            args.push("--all");
        }
        self.json(&args).as_array().cloned().unwrap_or_default()
    }

    pub fn answer(&self, q: &str, option: &str, text: Option<&str>) {
        let mut args = vec!["answer", q, "--option", option];
        if let Some(t) = text {
            args.extend(["--text", t]);
        }
        self.must_cli(&args);
    }

    // -------------------------------------------------------------- trace & gates

    /// The fake workers' trace, in completion order.
    pub fn trace(&self) -> Vec<TraceLine> {
        let b = std::fs::read_to_string(scenario::trace_file(&self.sc_path)).unwrap_or_default();
        b.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| match serde_json::from_str(l) {
                Ok(t) => t,
                Err(e) => panic!("bad trace line {l:?}: {e}"),
            })
            .collect()
    }

    /// Trace lines of runs of `job` that completed as scripted.
    pub fn trace_for(&self, job: &str) -> Vec<TraceLine> {
        self.trace()
            .into_iter()
            .filter(|t| t.job == job && t.mode == "ok")
            .collect()
    }

    pub fn open_gate(&self, name: &str) {
        let p = scenario::state_dir(&self.sc_path).join("gates").join(name);
        must(std::fs::write(p, "open"), "open gate");
    }

    /// Tokens stashed by `stash_token` runs.
    pub fn stashed_tokens(&self) -> Vec<(String, String)> {
        let dir = scenario::state_dir(&self.sc_path).join("tokens");
        let mut v = Vec::new();
        for ent in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let tok = std::fs::read_to_string(ent.path()).unwrap_or_default();
            v.push((ent.file_name().to_string_lossy().into_owned(), tok));
        }
        v.sort();
        v
    }

    // -------------------------------------------------------------- objective

    /// Creates the objective (criteria in `accord objective create` syntax)
    /// and remembers its ID.
    pub fn start_objective(&mut self, title: &str, criteria: &[&str]) -> String {
        let repo = self.repo.display().to_string();
        let mut args = vec![
            "objective",
            "create",
            "--title",
            title,
            "--description",
            "Build a tiny key=value toolkit in shell.",
            "--repo",
            &repo,
        ];
        for c in criteria {
            args.extend(["--criterion", c]);
        }
        let out = self.json(&args);
        let id = out.s("objective_id").to_owned();
        assert!(id.starts_with("obj_"), "no objective_id in {out}");
        self.obj = id.clone();
        id
    }

    pub fn objectives(&self) -> Vec<Value> {
        self.json(&["objective", "list"])
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    // -------------------------------------------------------------- waiting & diagnostics

    /// Polls `cond` every 120ms; on timeout the test fails with a dump.
    pub fn wait_until(&self, what: &str, timeout: Duration, mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            if cond() {
                return;
            }
            if Instant::now() > deadline {
                panic!(
                    "timed out after {timeout:?} waiting for: {what}\n{}",
                    self.diagnostics()
                );
            }
            std::thread::sleep(Duration::from_millis(120));
        }
    }

    pub fn wait_state(&self, state: &str, timeout: Duration) {
        self.wait_until(&format!("objective state {state}"), timeout, || {
            self.try_json(&["board", &self.obj, "overview"])
                .is_some_and(|v| v.s("state") == state)
        });
        self.settle_trace(false);
    }

    /// A fake worker appends its trace line only after its terminal report
    /// was accepted and the service may already have acted on that report, so
    /// the objective can read completed (or any later state) a moment before
    /// the last run's line exists. Waits until every attempt whose terminal
    /// report was accepted (`Succeeded`, plus `Running` ones when
    /// `include_running`, for a completed objective) has its line and, with
    /// `include_running`, no attempt is still running. Bounded:
    /// killed workers never write one, and the tests then assert on what is
    /// there.
    pub fn settle_trace(&self, include_running: bool) {
        use accord_core::AttemptState;
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let act = self.activity();
            let running = act
                .attempts
                .iter()
                .filter(|a| a.state == AttemptState::Running)
                .count();
            let want = act
                .attempts
                .iter()
                .filter(|a| {
                    a.state == AttemptState::Succeeded
                        || (include_running && a.state == AttemptState::Running)
                })
                .count();
            // The attempt (and its job) turns succeeded only when the service
            // sees the process end, a moment after the line is written.
            let ended = !include_running || running == 0;
            if (self.trace().len() >= want && ended) || Instant::now() > deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn wait_completed(&self, timeout: Duration) {
        self.wait_until("objective completed", timeout, || {
            let Some(v) = self.try_json(&["board", &self.obj, "overview"]) else {
                return false;
            };
            match v.s("state") {
                "failed" | "cancelled" => panic!(
                    "objective went {} ({})\n{}",
                    v.s("state"),
                    v.s("status_reason"),
                    self.diagnostics()
                ),
                "waiting_input" => panic!(
                    "objective is waiting for input unexpectedly: {}\n{}",
                    v.s("status_reason"),
                    self.diagnostics()
                ),
                s => s == "completed",
            }
        });
        self.settle_trace(true);
    }

    /// Waits for an open question matching `pred` and returns it.
    pub fn wait_question(&self, timeout: Duration, pred: impl Fn(&Value) -> bool) -> Value {
        let mut found = Value::Null;
        self.wait_until("an open question", timeout, || {
            let Some(v) = self.try_json(&["questions", &self.obj]) else {
                return false;
            };
            for q in v.as_array().into_iter().flatten() {
                if pred(q) {
                    found = q.clone();
                    return true;
                }
            }
            false
        });
        found
    }

    pub fn jobs_of(&self, kind: &str) -> Vec<accord_core::Job> {
        self.activity()
            .jobs
            .into_iter()
            .filter(|j| j.kind.as_str() == kind)
            .collect()
    }

    pub fn attempts_of(&self, job_id: &str) -> Vec<accord_core::Attempt> {
        let mut v: Vec<_> = self
            .activity()
            .attempts
            .into_iter()
            .filter(|a| a.job_id == job_id)
            .collect();
        v.sort_by_key(|a| a.n);
        v
    }

    /// Everything useful when a test fails.
    pub fn diagnostics(&self) -> String {
        let mut b = String::new();
        let _ = writeln!(b, "==== diagnostics for {} ====", self.name);
        if !self.obj.is_empty() {
            let r = self.cli(&["--pretty", "board", &self.obj, "overview"]);
            let _ = writeln!(
                b,
                "---- accord board overview (ok={})\n{}{}",
                r.ok, r.out, r.err
            );
            let r = self.cli(&["--pretty", "activity", &self.obj]);
            let mut so = r.out;
            if so.len() > 6000 {
                let head: String = so.chars().take(3000).collect();
                let tail: String = so
                    .chars()
                    .rev()
                    .take(3000)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                so = format!("{head}\n...\n{tail}");
            }
            let _ = writeln!(b, "---- accord activity (ok={})\n{}{}", r.ok, so, r.err);
        }
        let _ = writeln!(b, "---- fake worker trace");
        for t in self.trace() {
            let _ = writeln!(
                b,
                "  {}/{} {} session={} resume={} key={} mode={} verdict={} result={} retry={}",
                t.job,
                t.provider,
                t.persona,
                t.session,
                t.resume,
                t.task_key,
                t.mode,
                t.verdict,
                t.result,
                t.retry
            );
        }
        let _ = writeln!(b, "---- accordd log (tail)\n{}", self.log_tail(60));
        b
    }

    // -------------------------------------------------------------- git

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        match self.git_err(dir, args) {
            Ok(o) => o,
            Err(o) => panic!("git {} failed: {o}", args.join(" ")),
        }
    }

    pub fn git_err(&self, dir: &Path, args: &[&str]) -> Result<String, String> {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env_clear()
            .envs(self.git_env.iter().cloned())
            .output()
            .map_err(|e| e.to_string())?;
        let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
        s.push_str(&String::from_utf8_lossy(&out.stderr));
        let s = s.trim().to_owned();
        if out.status.success() { Ok(s) } else { Err(s) }
    }

    /// What the user can see of their checkout.
    pub fn repo_state(&self) -> [String; 4] {
        let r = &self.repo;
        [
            self.git(r, &["rev-parse", "HEAD"]),
            self.git(r, &["rev-parse", "--abbrev-ref", "HEAD"]),
            self.git(r, &["status", "--porcelain"]),
            self.git(r, &["ls-tree", "-r", "HEAD"]),
        ]
    }

    pub fn branches(&self) -> String {
        self.git(
            &self.repo,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads/"],
        )
    }

    /// Whether `path` exists in `commit`.
    pub fn in_commit(&self, commit: &str, path: &str) -> bool {
        self.git_err(&self.repo, &["cat-file", "-e", &format!("{commit}:{path}")])
            .is_ok()
    }

    pub fn rewrite_scenario(&self) {
        must(self.sc.write(&self.sc_path), "rewrite scenario");
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        self.stop();
    }
}
