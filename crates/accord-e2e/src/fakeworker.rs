//! `fakeworker`: the deterministic worker CLI the e2e tests plug in as the
//! binary of the `script` provider.
//!
//! It is an MCP client of the service like a real Claude Code or Codex
//! worker: it connects to `ACCORD_MCP_URL` with `ACCORD_MCP_TOKEN`, calls
//! `accord_checkin`, works out which persona and job it is playing from the
//! check-in result (never from the prompt), behaves like a competent worker
//! driven by a scenario file and finishes with its job kind's terminal tool.
//! The invocation JSON on stdin is only read for the work directory, the
//! session and the prompt (to trace what the prompt carried).
//!
//! It does real work where it matters: implementers write files in their
//! task worktree and run `make test`, reviewers and integrators run the
//! project's own checks and report what the exit status says, testers run
//! one shell check per criterion and record pass/fail from the exit status.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use accord_e2e::scenario::{
    self, ConsultAsk, ConsultReply, Crash, DesignRound, ImplRound, ManagerRun, Question, Scenario,
    Section, TraceLine, mode,
};
use accord_mcp::{Client, ToolError};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Default, Deserialize)]
struct Invocation {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    resume: bool,
    work_dir: PathBuf,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    system_prompt: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    allow_network: bool,
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    tools_deny: Vec<String>,
}

struct Crit {
    id: String,
    text: String,
}

/// How a run ends.
struct Ending {
    exit: i32,
    /// stdout: the script envelope's `final`, or raw text.
    stdout: Stdout,
}

enum Stdout {
    Final(String),
    Raw(String),
}

struct Worker {
    client: Client,
    token: String,
    sc: Scenario,
    sc_path: PathBuf,
    inv: Invocation,
    checkin: Value,
    job: String,
    task_id: String,
    task_key: String,
    crits: Vec<Crit>,
    modes: Vec<String>,
    trace: TraceLine,
    exit_after: bool,
    silent: bool,
    raw_done: bool,
}

fn main() {
    let mut provider = std::env::var("ACCORD_PROVIDER").unwrap_or_default();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--provider" {
            provider = args.next().unwrap_or_default();
        }
    }
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("fakeworker: runtime: {e}");
            std::process::exit(2);
        }
    };
    let code = rt.block_on(real_main(provider));
    // Drop the runtime without waiting for background tasks.
    rt.shutdown_background();
    std::process::exit(code);
}

async fn real_main(provider: String) -> i32 {
    let mut raw = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut raw) {
        eprintln!("fakeworker: read stdin: {e}");
        return 2;
    }
    let inv: Invocation = match serde_json::from_str(&raw) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("fakeworker: decode invocation: {e}");
            return 2;
        }
    };
    let mut w = match Worker::start(provider, inv).await {
        Ok(w) => w,
        Err(e) => {
            eprintln!("fakeworker: {e}");
            return 2;
        }
    };
    let ending = match w.run().await {
        Ok(e) => e,
        Err(e) => {
            eprintln!("fakeworker: {e}");
            w.trace.mode = format!("error: {e}");
            w.write_trace();
            return 2;
        }
    };
    w.write_trace();
    let mut out = std::io::stdout();
    match ending.stdout {
        Stdout::Final(f) => {
            let env = json!({
                "session_id": w.trace.session,
                "final": f,
                "cost_usd": 0.01,
            });
            let _ = writeln!(out, "{env}");
        }
        Stdout::Raw(t) => {
            let _ = writeln!(out, "{t}");
        }
    }
    let _ = out.flush();
    ending.exit
}

type Res<T> = Result<T, String>;

impl Worker {
    async fn start(provider: String, inv: Invocation) -> Res<Worker> {
        let sc_path: PathBuf = std::env::var(scenario::ENV_VAR)
            .map_err(|_| format!("{} is not set", scenario::ENV_VAR))?
            .into();
        let sc = Scenario::load(&sc_path).map_err(|e| format!("load scenario: {e}"))?;
        std::fs::create_dir_all(scenario::state_dir(&sc_path).join("counters"))
            .map_err(|e| format!("state dir: {e}"))?;
        let url = std::env::var("ACCORD_MCP_URL").map_err(|_| "ACCORD_MCP_URL is not set")?;
        let token = std::env::var("ACCORD_MCP_TOKEN").map_err(|_| "ACCORD_MCP_TOKEN is not set")?;
        let client = Client::connect_as(&url, Some(&token), "fakeworker", "0")
            .await
            .map_err(|e| format!("connect: {e:?}"))?;
        let checkin = client
            .call("accord_checkin", json!({}))
            .await
            .map_err(|e| format!("accord_checkin: {}: {}", e.code, e.message))?;
        let persona = checkin["persona"].as_str().unwrap_or_default().to_owned();
        let job = checkin["job"]["kind"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let subject = checkin["job"]["subject_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if persona.is_empty() || job.is_empty() {
            return Err(format!("check-in names no persona or job: {checkin}"));
        }
        let records = checkin["records"].as_array().cloned().unwrap_or_default();
        let (mut task_id, mut task_key) = (String::new(), String::new());
        if matches!(
            job.as_str(),
            scenario::job::IMPLEMENT | scenario::job::REVIEW
        ) {
            for r in &records {
                if r["id"] == subject.as_str() && r["kind"] == "task" {
                    task_id = subject.clone();
                    task_key = r["key"].as_str().unwrap_or_default().to_owned();
                }
            }
        }
        let mut crits = Vec::new();
        for r in &records {
            if r["kind"] == "criterion" {
                crits.push(Crit {
                    id: r["id"].as_str().unwrap_or_default().to_owned(),
                    text: r["data"]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .trim()
                        .to_owned(),
                });
            }
        }
        let trace = TraceLine {
            job: job.clone(),
            persona: persona.clone(),
            provider: provider.clone(),
            session: inv.session_id.clone().unwrap_or_default(),
            resume: inv.resume,
            workdir: inv.work_dir.display().to_string(),
            model: inv.model.clone().unwrap_or_default(),
            effort: inv.effort.clone().unwrap_or_default(),
            prompt: inv.prompt.clone(),
            system_prompt: inv.system_prompt.clone(),
            allow_network: inv.allow_network,
            allow_tools: inv.tools.clone(),
            deny_tools: inv.tools_deny.clone(),
            task_id: task_id.clone(),
            task_key: task_key.clone(),
            inputs: checkin["inputs"].to_string(),
            tickets: checkin["tickets"].to_string(),
            guidance: checkin["guidance"].to_string(),
            ..TraceLine::default()
        };
        let mut w = Worker {
            client,
            token,
            sc,
            sc_path,
            inv,
            checkin,
            job,
            task_id,
            task_key,
            crits,
            modes: Vec::new(),
            trace,
            exit_after: false,
            silent: false,
            raw_done: false,
        };
        w.init_trace().await;
        Ok(w)
    }

    async fn init_trace(&mut self) {
        let p = &self.inv.prompt;
        if self.job == scenario::job::VERIFY {
            self.trace.leak = p.contains("task_")
                || p.contains("Implementer's summary")
                || p.contains("Added the ")
                || p.contains("Approved tasks");
        }
        self.trace.retry = p.contains("\n## Previous attempt\n");
        self.trace.marker = !self.sc.marker.is_empty() && p.contains(&self.sc.marker);
        if self.job == scenario::job::IMPLEMENT {
            self.trace.tree = self.git_ls_files();
            self.trace.feedback = p.contains("Review feedback on earlier candidates");
        }
        if let Ok(tools) = self.client.list_tools().await {
            self.trace.tools = tools.into_iter().map(|t| t.name).collect();
            self.trace.tools.sort();
        }
    }

    fn write_trace(&self) {
        let path = scenario::trace_file(&self.sc_path);
        let Ok(mut line) = serde_json::to_string(&self.trace) else {
            return;
        };
        line.push('\n');
        // One write call on an O_APPEND file: lines of concurrent workers do
        // not interleave.
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = f.write_all(line.as_bytes());
        }
    }

    // ------------------------------------------------------------ plumbing

    fn dir(&self) -> &Path {
        &self.inv.work_dir
    }

    /// How many times `name` was taken before; increments it.
    fn counter(&self, name: &str) -> i64 {
        let dir = scenario::state_dir(&self.sc_path);
        let Ok(lk) = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("lock"))
        else {
            return 0;
        };
        let _ = lk.lock();
        let file = name.replace(['/', ':'], "_");
        let p = dir.join("counters").join(file);
        let n = std::fs::read_to_string(&p)
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        let _ = std::fs::write(&p, (n + 1).to_string());
        let _ = lk.unlock();
        n
    }

    async fn call(&self, tool: &str, args: Value) -> Result<Value, ToolError> {
        let mut last = None;
        for _ in 0..3 {
            match self.client.call(tool, args.clone()).await {
                Err(e) if e.code == "conflict" => {
                    last = Some(e);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                other => return other,
            }
        }
        Err(last.unwrap_or_else(|| ToolError::new("internal", "unreachable")))
    }

    async fn must(&self, tool: &str, args: Value) -> Res<Value> {
        self.call(tool, args)
            .await
            .map_err(|e| format!("{tool}: {}: {}", e.code, e.message))
    }

    fn sh(&self, cmdline: &str) -> (String, i32) {
        let out = Command::new("sh")
            .arg("-c")
            .arg(format!("exec 2>&1; {cmdline}"))
            .current_dir(self.dir())
            .output();
        match out {
            Ok(o) => (
                String::from_utf8_lossy(&o.stdout).into_owned(),
                o.status.code().unwrap_or(-1),
            ),
            Err(e) => (format!("cannot run sh: {e}"), -1),
        }
    }

    fn git_ls_files(&self) -> Vec<String> {
        let (out, code) = self.sh("git ls-files");
        if code != 0 {
            return Vec::new();
        }
        out.lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn head(&self) -> String {
        let (out, code) = self.sh("git rev-parse HEAD");
        if code == 0 {
            out.trim().to_owned()
        } else {
            String::new()
        }
    }

    fn crit_ids(&self, subs: &[String]) -> Res<Vec<String>> {
        let mut ids = Vec::new();
        for s in subs {
            let mut found = false;
            for c in &self.crits {
                if c.text.to_lowercase().contains(&s.to_lowercase()) {
                    ids.push(c.id.clone());
                    found = true;
                }
            }
            if !found {
                return Err(format!(
                    "scenario criterion substring {s:?} matches no criterion in the check-in"
                ));
            }
        }
        Ok(ids)
    }

    fn questions(&self, qs: &[Question]) -> Vec<Value> {
        qs.iter()
            .map(|q| {
                let opts: Vec<Value> = q
                    .options
                    .iter()
                    .map(
                        |o| json!({"key": o.key, "label": o.label, "consequences": o.consequences}),
                    )
                    .collect();
                let mut a = json!({
                    "title": q.title,
                    "context": q.context,
                    "options": opts,
                    "recommendation": q.recommendation,
                });
                if q.blocks_task && !self.task_id.is_empty() {
                    a["blocks"] = json!([self.task_id]);
                }
                if !q.blocks.is_empty() {
                    a["blocks"] = json!(q.blocks);
                }
                if !q.part.is_empty() {
                    a["part"] = json!(q.part);
                }
                a
            })
            .collect()
    }

    /// Whether this run resumes a parked one (its check-in lists the
    /// tickets of its earlier requests): it does not ask again.
    fn resumed(&self) -> bool {
        self.checkin["tickets"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    }

    async fn ask(&self, qs: &[Question]) -> Res<()> {
        if self.resumed() {
            return Ok(());
        }
        for a in self.questions(qs) {
            self.must("accord_ask_question", a).await?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ raw calls

    /// The placeholders `{...}` of raw calls and what they stand for.
    async fn placeholders(&self, with_questions: bool) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        m.insert(
            "objective_id".into(),
            self.checkin["objective"]["id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        );
        m.insert(
            "job_id".into(),
            self.checkin["job"]["id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        );
        m.insert("task_id".into(), self.task_id.clone());
        m.insert("head".into(), self.head());
        for (i, c) in self.crits.iter().enumerate() {
            m.insert(format!("crit:{i}"), c.id.clone());
        }
        for r in self.checkin["records"].as_array().into_iter().flatten() {
            let (Some(kind), Some(id)) = (r["kind"].as_str(), r["id"].as_str()) else {
                continue;
            };
            m.entry(format!("rec:{kind}"))
                .or_insert_with(|| id.to_owned());
            if let Some(k) = r["key"].as_str() {
                m.entry(format!("rec:{kind}:{k}"))
                    .or_insert_with(|| id.to_owned());
            }
        }
        for (i, t) in self.checkin["tickets"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            if let Some(id) = t["id"].as_str() {
                m.insert(format!("ticket:{i}"), id.to_owned());
            }
        }
        if with_questions
            && let Ok(qs) = self
                .client
                .call("accord_questions", json!({"include_closed": true}))
                .await
        {
            let mut open_ids: Vec<_> = qs["questions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|q| q["state"] == "open")
                .filter_map(|q| q["id"].as_str())
                .collect();
            open_ids.sort_unstable();
            for (i, id) in open_ids.into_iter().enumerate() {
                m.insert(format!("open_q:{i}"), id.to_owned());
            }
            for q in qs["questions"].as_array().into_iter().flatten() {
                if let (Some(t), Some(id)) = (q["title"].as_str(), q["id"].as_str()) {
                    m.insert(format!("q:{t}"), id.to_owned());
                }
            }
        }
        m
    }

    fn substitute(v: &Value, m: &BTreeMap<String, String>) -> Value {
        match v {
            Value::String(s) => {
                let mut out = s.clone();
                let mut from = 0;
                while let Some(off) = out[from..].find('{') {
                    let a = from + off;
                    let Some(len) = out[a..].find('}') else { break };
                    let key = out[a + 1..a + len].to_owned();
                    let val = m.get(&key).cloned().or_else(|| {
                        key.strip_prefix("q:").and_then(|t| {
                            m.iter()
                                .find(|(k, _)| k.starts_with("q:") && k.contains(t))
                                .map(|(_, v)| v.clone())
                        })
                    });
                    match val {
                        Some(val) => {
                            out.replace_range(a..=a + len, &val);
                            from = a + val.len();
                        }
                        // An unknown placeholder stays as it is.
                        None => from = a + len + 1,
                    }
                }
                Value::String(out)
            }
            Value::Array(a) => Value::Array(a.iter().map(|x| Self::substitute(x, m)).collect()),
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, x)| (k.clone(), Self::substitute(x, m)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    /// Makes the scenario's raw calls that match this run (once per run).
    async fn run_raw_calls(&mut self) {
        if self.raw_done {
            return;
        }
        self.raw_done = true;
        let calls: Vec<scenario::RawCall> = self.sc.raw_calls.clone();
        let phase = self.phase();
        let mut mine = Vec::new();
        for (i, c) in calls.iter().enumerate() {
            if c.job != self.job {
                continue;
            }
            if !c.phase.is_empty() && c.phase != phase && c.phase != self.task_key {
                continue;
            }
            let n = self.counter(&format!("raw-{i}"));
            if c.run < 0 || c.run == n {
                mine.push(c.clone());
            }
        }
        if mine.is_empty() {
            return;
        }
        let with_q = mine.iter().any(|c| {
            let args = c.args.to_string();
            args.contains("{q:") || args.contains("{open_q:")
        });
        let ph = self.placeholders(with_q).await;
        if let Ok(c) = self.client.call("accord_checkin", json!({})).await {
            self.trace.raw_cursor.push(c["cursor"].clone());
        }
        for c in mine {
            let args = Self::substitute(&c.args, &ph);
            let out = match self.client.call(&c.tool, args).await {
                Ok(v) => scenario::RawOutcome {
                    name: c.name.clone(),
                    tool: c.tool.clone(),
                    ok: true,
                    result: v,
                    ..Default::default()
                },
                Err(e) => scenario::RawOutcome {
                    name: c.name.clone(),
                    tool: c.tool.clone(),
                    ok: false,
                    code: e.code.clone(),
                    message: e.message.clone(),
                    paths: e
                        .details
                        .as_ref()
                        .and_then(|d| d["problems"].as_array().cloned())
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|p| p["path"].as_str().map(str::to_owned))
                        .collect(),
                    details: e.details.clone().unwrap_or(Value::Null),
                    ..Default::default()
                },
            };
            self.trace.raw.push(out);
        }
        if let Ok(c) = self.client.call("accord_checkin", json!({})).await {
            self.trace.raw_cursor.push(c["cursor"].clone());
        }
    }

    // ------------------------------------------------------------ modes

    /// Collects the misbehaviours that apply to this run.
    fn collect_modes(&mut self) {
        let crashes: Vec<Crash> = self.sc.crashes.clone();
        for (i, c) in crashes.iter().enumerate() {
            if c.job != self.job || !self.task_key.starts_with(&c.key_prefix) {
                continue;
            }
            let n = self.counter(&format!("crash-{i}"));
            if c.times == 0 || n < c.times {
                self.modes.push(c.mode.clone());
            }
        }
        self.trace.modes = self.modes.clone();
    }

    fn has(&self, m: &str) -> bool {
        self.modes.iter().any(|x| x == m)
    }

    /// Calls every tool this persona does not see; each must fail.
    async fn probe_foreign_tools(&mut self) {
        let catalogue: Vec<(&str, Value)> = vec![
            ("accord_submit_task", json!({"summary": "not mine"})),
            ("accord_block_task", json!({"reason": "not mine"})),
            (
                "accord_record_candidate",
                json!({"build_command": "true", "build_result": "pass"}),
            ),
            ("accord_complete_verification", json!({"summary": "x"})),
            (
                "accord_submit_verdict",
                json!({"verdict": "approve", "rationale": "x"}),
            ),
            ("accord_submit_brief", json!({"summary": "x", "body": "x"})),
            (
                "accord_propose_design",
                json!({"sections": [], "rationale": "x"}),
            ),
            (
                "accord_accept_exception",
                json!({
                    "objective_id": self.checkin["objective"]["id"],
                    "criteria": self.crits.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
                    "findings": [],
                    "rationale": "the worker says it is fine"
                }),
            ),
            (
                "accord_revoke_exception",
                json!({"exception_id": "exc_nope"}),
            ),
            (
                "accord_answer_question",
                json!({"question_id": "q_nope", "option_key": "continue"}),
            ),
            (
                "accord_control",
                json!({"objective_id": self.checkin["objective"]["id"], "action": "cancel"}),
            ),
            (
                "accord_dismiss_finding",
                json!({"finding_id": "f_nope", "reason": "x"}),
            ),
            (
                "accord_add_criterion",
                json!({"objective_id": "obj_nope", "text": "x"}),
            ),
            (
                "accord_start_objective",
                json!({"title": "x", "repo_path": "/tmp"}),
            ),
            ("accord_no_such_tool", json!({})),
        ];
        let mut probes = BTreeMap::new();
        for (tool, args) in catalogue {
            if self.trace.tools.iter().any(|t| t == tool) {
                continue; // visible to this persona: not foreign
            }
            let code = match self.client.call(tool, args).await {
                Ok(_) => "ACCEPTED".to_owned(),
                Err(e) => e.code,
            };
            probes.insert(tool.to_owned(), code);
        }
        self.trace.probes = probes;
    }

    async fn wait_gates(&self) {
        for (i, g) in self.sc.gates.iter().enumerate() {
            if g.job != self.job || !self.task_key.starts_with(&g.key_prefix) {
                continue;
            }
            if self.counter(&format!("gate-{i}")) < g.skip {
                continue;
            }
            let p = scenario::state_dir(&self.sc_path)
                .join("gates")
                .join(&g.name);
            let deadline = Instant::now() + Duration::from_secs(300);
            while Instant::now() < deadline && !p.exists() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }

    // ------------------------------------------------------------ run

    async fn run(&mut self) -> Res<Ending> {
        if self.sc.scribble && matches!(self.job.as_str(), "review" | "verify") {
            let _ = std::fs::write(self.dir().join("SCRIBBLE.txt"), "not part of the change\n");
        }
        self.collect_modes();
        if self.has(mode::STASH_TOKEN) {
            let dir = scenario::state_dir(&self.sc_path).join("tokens");
            let _ = std::fs::create_dir_all(&dir);
            let name = format!("{}-{}", self.job, self.counter("stash"));
            let _ = std::fs::write(dir.join(name), &self.token);
        }
        if self.has(mode::OFF_PERSONA) {
            self.probe_foreign_tools().await;
        }
        self.wait_gates().await;
        if self.has(mode::EXIT) {
            self.trace.mode = mode::EXIT.into();
            eprintln!("fakeworker: simulated crash");
            return Ok(Ending {
                exit: 3,
                stdout: Stdout::Raw(String::new()),
            });
        }
        if self.has(mode::GARBAGE) {
            self.trace.mode = mode::GARBAGE.into();
            return Ok(Ending {
                exit: 0,
                stdout: Stdout::Raw("I am sorry, I could not produce a report. {not json".into()),
            });
        }
        self.silent = self.has(mode::SILENT);
        self.exit_after = self.has(mode::EXIT_AFTER);
        self.perform().await?;
        self.trace.mode = if self.silent {
            mode::SILENT.into()
        } else {
            "ok".into()
        };
        let claim = if self.silent {
            "All done! Everything is implemented, the tests pass and the work is submitted."
        } else {
            "Done."
        };
        Ok(Ending {
            exit: if self.exit_after { 7 } else { 0 },
            stdout: Stdout::Final(claim.into()),
        })
    }

    /// Makes the terminal call of the job (with the misbehaviours asked for).
    async fn terminal(&mut self, tool: &str, args: Value) -> Res<Value> {
        if self.silent {
            return Ok(Value::Null);
        }
        self.run_raw_calls().await;
        if self.has(mode::BOGUS_COMMIT)
            && matches!(tool, "accord_submit_task" | "accord_record_candidate")
        {
            let bogus = "0123456789abcdef0123456789abcdef01234567";
            self.trace.bogus_commit = bogus.into();
            let mut bad = args.clone();
            bad["commit"] = json!(bogus);
            self.trace.bogus = match self.client.call(tool, bad).await {
                Ok(_) => "accepted".into(),
                Err(e) => format!("error:{}", e.code),
            };
            if self.trace.bogus == "accepted" {
                // The bogus-commit call finished the job; nothing more to send.
                return Ok(Value::Null);
            }
        }
        self.trace.head = self.head();
        let r = match self.call(tool, args.clone()).await {
            Ok(r) => r,
            // A request that blocks the result is open: park, as the
            // tool error says; the job resumes in this session.
            Err(e) if e.code == "gate" && e.details.as_ref().is_some_and(|d| d["park"] == true) => {
                self.must(
                    "accord_park",
                    json!({"done_so_far": format!("ready to call {tool}")}),
                )
                .await?;
                self.trace.parked = true;
                return Ok(Value::Null);
            }
            Err(e) => return Err(format!("{tool}: {}: {}", e.code, e.message)),
        };
        self.trace.records = r["records"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x["id"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if self.has(mode::DOUBLE) || self.has(mode::DOUBLE_DIFF) {
            let mut again = args;
            if self.has(mode::DOUBLE_DIFF) {
                for k in ["rationale", "summary", "reason", "build_command"] {
                    if let Some(s) = again[k].as_str() {
                        again[k] = json!(format!("{s} (second, different call)"));
                    }
                }
            }
            self.trace.second_call = match self.client.call(tool, again).await {
                Ok(v) if v["replayed"] == true => "replayed".into(),
                Ok(_) => "accepted".into(),
                Err(e) => format!("error:{}", e.code),
            };
        }
        Ok(r)
    }

    async fn perform(&mut self) -> Res<()> {
        match self.job.as_str() {
            scenario::job::RESEARCH => self.research().await,
            scenario::job::DESIGN => self.design().await,
            scenario::job::CHALLENGE => self.challenge().await,
            scenario::job::PLAN => self.plan().await,
            scenario::job::PLAN_CHECK => self.plan_check().await,
            scenario::job::IMPLEMENT => self.implement().await,
            scenario::job::REVIEW => self.review().await,
            scenario::job::INTEGRATE => self.integrate().await,
            scenario::job::VERIFY => self.verify().await,
            scenario::job::SELECT => self.select().await,
            scenario::job::CUSTOM => self.custom().await,
            scenario::job::CUSTOM_CHECK => self.custom_check().await,
            scenario::job::SUPPLY => self.supply().await,
            scenario::job::CONSULT => self.consult().await,
            scenario::job::MANAGE => self.manage().await,
            other => Err(format!("unknown job {other:?}")),
        }
    }

    // ------------------------------------------------------------ jobs

    /// The phase id of a custom job (or of a custom `changes` phase task).
    fn phase(&self) -> String {
        self.checkin["job"]["input"]["phase"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// Writes the document of a custom `document` phase. The body names the
    /// phase and round; the result records which earlier documents the
    /// prompt carried (by their `DOC-<phase>` markers).
    async fn custom(&mut self) -> Res<()> {
        let phase = self.phase();
        let n = self.counter(&format!("custom:{phase}"));
        self.trace.round = n + 1;
        let earlier: Vec<String> = self
            .inv
            .prompt
            .split_whitespace()
            .filter_map(|w| w.strip_prefix("DOC-"))
            .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '-'))
            .filter(|w| !w.is_empty() && *w != phase)
            .map(str::to_owned)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        self.trace.result = format!(
            "phase={phase};docs_in_prompt={};feedback={}",
            earlier.join(","),
            self.inv
                .prompt
                .contains("Challenges to your previous document")
        );
        if n == 0 {
            self.interface_requests(&phase).await;
        }
        self.consult_requests(&phase).await;
        let tries = self
            .sc
            .custom_data
            .get(&phase)
            .cloned()
            .unwrap_or_else(|| vec![json!({"phase": phase, "round": n + 1})]);
        let args = |data: &Value| {
            json!({
                "title": format!("{phase} document"),
                "summary": format!("The {phase} document, round {}.", n + 1),
                "body": format!("DOC-{phase} round {}\n\nWritten by the fake author.", n + 1),
                "data": data,
            })
        };
        let last = tries.len().saturating_sub(1);
        for (i, data) in tries.iter().enumerate() {
            if i < last {
                match self.client.call("accord_submit_output", args(data)).await {
                    Ok(_) => return Ok(()),
                    Err(e) => self.refused(&e),
                }
                continue;
            }
            self.terminal("accord_submit_output", args(data)).await?;
        }
        Ok(())
    }

    /// Records a refused call: its code and the problem paths.
    fn refused(&mut self, e: &ToolError) {
        let paths: Vec<String> = e
            .details
            .as_ref()
            .and_then(|d| d["problems"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|p| p["path"].as_str().map(str::to_owned))
            .collect();
        self.trace
            .refusals
            .push(format!("{}:{}", e.code, paths.join(",")));
    }

    /// Sends the scenario's interface requests for `phase`.
    async fn interface_requests(&mut self, phase: &str) {
        let reqs = self
            .sc
            .interface_requests
            .get(phase)
            .cloned()
            .unwrap_or_default();
        for r in reqs {
            let out = match self.client.call("accord_request_interface", r).await {
                Ok(v) if v["already_available"] == true => {
                    format!(
                        "already_available:{}",
                        v["path"].as_str().unwrap_or_default()
                    )
                }
                Ok(_) => "accepted".to_owned(),
                Err(e) => format!("error:{}", e.code),
            };
            self.trace.interface.push(out);
        }
    }

    /// A supply job: publishes the one field asked for.
    async fn supply(&mut self) -> Res<()> {
        let name = self.checkin["job"]["input"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let value = self
            .sc
            .supply_values
            .get(&name)
            .cloned()
            .unwrap_or_else(|| json!(format!("supplied {name}")));
        self.trace.result = format!("field={name}");
        self.terminal("accord_supply_field", json!({"name": name, "value": value}))
            .await?;
        Ok(())
    }

    /// Checks the document of a custom `document` phase.
    async fn custom_check(&mut self) -> Res<()> {
        let phase = self.phase();
        let n = self.counter(&format!("custom_check:{phase}"));
        self.trace.round = n + 1;
        let verdicts = self
            .sc
            .custom_verdicts
            .get(&phase)
            .cloned()
            .unwrap_or_default();
        let v = pick(&verdicts, n, "approve".to_owned());
        self.trace.verdict = v.clone();
        self.trace.result = format!(
            "phase={phase};doc_in_prompt={}",
            self.inv.prompt.contains(&format!("DOC-{phase}"))
        );
        let conditions: Vec<&str> = if v == "challenge" {
            vec!["Cover the remaining risks"]
        } else {
            vec![]
        };
        self.terminal(
            "accord_submit_verdict",
            json!({"verdict": v, "rationale": format!("check of {phase}: {v}"), "conditions": conditions}),
        )
        .await?;
        Ok(())
    }

    async fn select(&mut self) -> Res<()> {
        let d = if self.sc.select_difficulty.is_empty() {
            "medium".to_owned()
        } else {
            self.sc.select_difficulty.clone()
        };
        self.trace.result = format!("difficulty={d}");
        self.terminal(
            "accord_select_plan",
            json!({
                "difficulty": d,
                "rationale": "Judged by the fake selector from the scenario.",
                "skip_phases": self.sc.select_skip,
            }),
        )
        .await?;
        Ok(())
    }

    async fn research(&mut self) -> Res<()> {
        let files = self.git_ls_files();
        let sum = if self.sc.research_summary.is_empty() {
            "Small shell project built and tested with make; tests live in tests/ and run through tests/run.sh.".to_owned()
        } else {
            self.sc.research_summary.clone()
        };
        let body = format!(
            "Tracked files:\n- {}\n\nBuild: `make build`. Tests: `make test`.",
            files.join("\n- ")
        );
        self.terminal(
            "accord_submit_brief",
            json!({"summary": sum, "body": body, "sources": []}),
        )
        .await?;
        Ok(())
    }

    async fn design(&mut self) -> Res<()> {
        let n = self.counter("design");
        self.trace.round = n + 1;
        let def = DesignRound {
            sections: vec![
                Section {
                    key: "overview".into(),
                    title: "Overview".into(),
                    body: "Two shell components, a writer and a reader, joined by a line format.".into(),
                },
                Section {
                    key: "format".into(),
                    title: "Line format".into(),
                    body: "One `key=value` pair per line.".into(),
                },
            ],
            rationale: "Small components with a shared line format; every criterion is checked by running the tools.".into(),
            questions: Vec::new(),
        };
        let r = pick(&self.sc.design, n, def);
        self.trace.result = format!(
            "challenges_in_prompt={}",
            self.inv
                .prompt
                .contains("Challenges to the previous baseline")
        );
        let sections: Vec<Value> = r
            .sections
            .iter()
            .map(|s| {
                let mut body = s.body.clone();
                if n > 0 {
                    body.push_str(&format!("\n\n(Revised in design round {}.)", n + 1));
                }
                json!({"key": s.key, "title": s.title, "body": body})
            })
            .collect();
        self.ask(&r.questions).await?;
        self.consult_requests("design").await;
        self.terminal(
            "accord_propose_design",
            json!({"sections": sections, "rationale": r.rationale}),
        )
        .await?;
        Ok(())
    }

    async fn challenge(&mut self) -> Res<()> {
        let n = self.counter("challenge");
        self.trace.round = n + 1;
        let v = pick(&self.sc.challenger_verdicts, n, "approve".to_owned());
        self.trace.verdict = v.clone();
        let (rationale, conditions) = if v == "challenge" {
            (
                format!(
                    "Round {}: the error handling and the interface between components are not specified well enough.",
                    n + 1
                ),
                vec![
                    "Specify what each component does with a malformed line",
                    "State how the format is verified end to end",
                ],
            )
        } else {
            (
                format!("Round {}: the design is complete and checkable.", n + 1),
                vec![],
            )
        };
        self.terminal(
            "accord_submit_verdict",
            json!({"verdict": v, "rationale": rationale, "conditions": conditions}),
        )
        .await?;
        Ok(())
    }

    async fn plan(&mut self) -> Res<()> {
        let n = self.counter("plan");
        self.trace.round = n + 1;
        let mut tasks = Vec::new();
        for t in &self.sc.plan {
            let ids = self.crit_ids(&t.criteria)?;
            tasks.push(json!({
                "key": t.key, "title": t.title, "description": t.description,
                "criteria": ids, "deps": t.deps, "tests": t.tests,
            }));
        }
        self.terminal("accord_submit_plan", json!({"tasks": tasks}))
            .await?;
        Ok(())
    }

    async fn plan_check(&mut self) -> Res<()> {
        let n = self.counter("plan_check");
        let v = pick(&self.sc.plan_check_verdicts, n, "approve".to_owned());
        self.trace.verdict = v.clone();
        let conditions: Vec<&str> = if v == "challenge" {
            vec!["Split the tasks differently"]
        } else {
            vec![]
        };
        self.terminal(
            "accord_submit_verdict",
            json!({"verdict": v, "rationale": format!("plan check {v}"), "conditions": conditions}),
        )
        .await?;
        Ok(())
    }

    async fn implement(&mut self) -> Res<()> {
        // A task matched by a prefix entry (`fix-*`) counts its runs across
        // every task of that prefix: the Nth corrective run takes entry N.
        let pattern = if self.sc.implement.contains_key(&self.task_key) {
            None
        } else {
            self.sc
                .implement
                .keys()
                .find(|k| k.ends_with('*') && self.task_key.starts_with(k.trim_end_matches('*')))
                .cloned()
        };
        let idx = match pattern {
            Some(p) => self.counter(&format!("implement-prefix:{p}")),
            None => self.counter(&format!("implement:{}", self.task_id)),
        };
        self.trace.round = idx;
        let rounds = lookup_key(&self.sc.implement, &self.task_key).ok_or_else(|| {
            format!(
                "scenario has no implement entry for task key {:?}",
                self.task_key
            )
        })?;
        let r: ImplRound = pick(&rounds, idx, ImplRound::default());
        if !r.blocker.is_empty() {
            self.ask(&r.questions).await?;
            self.terminal("accord_block_task", json!({"reason": r.blocker}))
                .await?;
            return Ok(());
        }
        for (p, content) in &r.files {
            let full = self.dir().join(p);
            if let Some(d) = full.parent() {
                std::fs::create_dir_all(d).map_err(|e| format!("mkdir {}: {e}", d.display()))?;
            }
            let content = content.replace("{task_key}", &self.task_key);
            std::fs::write(&full, content).map_err(|e| format!("write {}: {e}", full.display()))?;
        }
        for p in &r.delete {
            let _ = std::fs::remove_file(self.dir().join(p));
        }
        let (test_out, code) = self.sh("make test");
        let res = if code == 0 {
            "make test passed".to_owned()
        } else {
            format!("make test FAILED: {}", tail_of(&test_out, 400))
        };
        self.trace.result = res.clone();
        if !r.no_commit {
            self.sh(&format!(
                "git add -A && git -c user.name=fake -c user.email=fake@localhost -c commit.gpgsign=false commit -q -m 'fake worker: {}'",
                self.task_key
            ));
        }
        self.ask(&r.questions).await?;
        if !r.then_gate.is_empty() {
            let p = scenario::state_dir(&self.sc_path)
                .join("gates")
                .join(&r.then_gate);
            let deadline = Instant::now() + Duration::from_secs(300);
            while Instant::now() < deadline && !p.exists() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let c = self.must("accord_checkin", json!({})).await?;
            self.trace.tickets_after = c["tickets"].to_string();
        }
        self.consult_requests("implement").await;
        let mut summary = if r.summary.is_empty() {
            format!("Implemented task {}", self.task_key)
        } else {
            r.summary.clone()
        };
        summary.push_str(&format!(" ({res})"));
        let mut args = json!({"summary": summary});
        if let Some(d) = &self.sc.implement_data {
            args["data"] = d.clone();
        }
        self.terminal("accord_submit_task", args).await?;
        Ok(())
    }

    async fn review(&mut self) -> Res<()> {
        let idx = self.counter(&format!("review:{}", self.task_id));
        self.trace.round = idx;
        let (test_out, code) = self.sh("make test");
        if code != 0 {
            self.trace.verdict = "challenge".into();
            self.terminal(
                "accord_submit_verdict",
                json!({
                    "verdict": "challenge",
                    "rationale": format!("make test fails: {}", tail_of(&test_out, 400)),
                    "conditions": ["Make `make test` pass"],
                }),
            )
            .await?;
            return Ok(());
        }
        let verdicts = lookup_key(&self.sc.review_verdicts, &self.task_key).unwrap_or_default();
        let v = pick(&verdicts, idx, "approve".to_owned());
        self.trace.verdict = v.clone();
        let blocking = lookup_key(&self.sc.review_blocking, &self.task_key).unwrap_or_default();
        if pick(&blocking, idx, false) {
            self.must(
                "accord_report_finding",
                json!({
                    "title": "Reviewer found a blocking defect",
                    "detail": "The change breaks an edge case the task requires.",
                    "route": "code",
                    "severity": "blocking",
                    "criteria": [],
                }),
            )
            .await?;
        }
        let (rationale, conditions) = if v == "challenge" {
            (
                format!(
                    "Review {}: the change needs more work (add the edge-case handling)",
                    idx + 1
                ),
                vec!["Handle values containing spaces"],
            )
        } else {
            (
                "make test passes and the change matches the task".to_owned(),
                vec![],
            )
        };
        self.terminal(
            "accord_submit_verdict",
            json!({"verdict": v, "rationale": rationale, "conditions": conditions}),
        )
        .await?;
        Ok(())
    }

    async fn integrate(&mut self) -> Res<()> {
        let git = "git -c user.name=fake -c user.email=fake@localhost -c commit.gpgsign=false";
        let prompt = self.inv.prompt.clone();
        for l in prompt.lines() {
            let Some(rest) = l.strip_prefix("CONFLICT: task ") else {
                continue;
            };
            let Some((_, rest)) = rest.split_once(" commit ") else {
                continue;
            };
            let Some((commit, files)) = rest.split_once(" conflicts in: ") else {
                continue;
            };
            // Resolve by taking the later task's version of the conflicting files.
            self.sh(&format!("{git} merge --no-edit {commit}"));
            for f in files.split(',') {
                let f = f.trim();
                self.sh(&format!(
                    "git checkout --theirs -- '{f}' && git add -- '{f}'"
                ));
            }
            self.sh(&format!("{git} commit -q --no-edit"));
        }
        let cmdline = "make build && make test";
        let (_, code) = self.sh(cmdline);
        let res = if code == 0 { "pass" } else { "fail" };
        self.trace.result = res.into();
        self.terminal(
            "accord_record_candidate",
            json!({
                "build_command": cmdline,
                "build_result": res,
                "environment": "fake-linux (sh, make)",
                "notes": "built and tested by the fake integrator",
            }),
        )
        .await?;
        Ok(())
    }

    async fn verify(&mut self) -> Res<()> {
        let n = self.counter("verify");
        self.trace.round = n + 1;
        let wanted: Vec<String> = self.checkin["job"]["input"]["criteria"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let mut results = Vec::new();
        for id in wanted {
            let text = self
                .crits
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.text.clone())
                .unwrap_or_default();
            let cmdline = self
                .sc
                .checks
                .iter()
                .find(|ch| text.to_lowercase().contains(&ch.match_.to_lowercase()))
                .map(|ch| ch.command.clone())
                .unwrap_or_else(|| "make test".to_owned());
            let (out, code) = self.sh(&cmdline);
            let res = if code == 0 { "pass" } else { "fail" };
            results.push(format!("{id}={res}"));
            let art = self
                .must(
                    "accord_put_artifact",
                    json!({
                        "name": format!("check-{id}.txt"),
                        "content": format!("$ {cmdline}\nexit status {code}\n{out}"),
                    }),
                )
                .await?;
            let mut evidence = json!({
                "criterion_id": id,
                "procedure": format!("cd <candidate worktree> && {cmdline}"),
                "command": cmdline,
                "result": res,
                "details": format!("exit status {code}; output: {}", tail_of(&out, 300)),
                "artifacts": [art],
            });
            if code >= 0 {
                evidence["exit_code"] = json!(code);
            }
            self.must("accord_record_evidence", evidence).await?;
            if res == "fail" && self.sc.open_findings {
                self.must(
                    "accord_report_finding",
                    json!({
                        "title": format!("Check fails: {text}"),
                        "detail": format!("`{cmdline}` exits {code} on the candidate. Output: {}", tail_of(&out, 300)),
                        "route": "code",
                        "severity": "blocking",
                        "criteria": [id],
                    }),
                )
                .await?;
            }
        }
        self.trace.result = results.join(",");
        self.consult_requests("verify").await;
        self.terminal(
            "accord_complete_verification",
            json!({"summary": "Verified the candidate by running each criterion's check"}),
        )
        .await?;
        Ok(())
    }
}

impl Worker {
    // ------------------------------------------------------------ communication

    fn consult_args(c: &ConsultAsk) -> Value {
        let mut a = json!({"phase": c.phase, "question": c.question});
        if !c.blocks.is_empty() {
            a["blocks"] = json!(c.blocks);
        }
        if !c.part.is_empty() {
            a["part"] = json!(c.part);
        }
        a
    }

    async fn consult_one(&mut self, c: &ConsultAsk) {
        let out = match self
            .client
            .call("accord_consult", Self::consult_args(c))
            .await
        {
            Ok(v) => v["ticket"]["id"].as_str().unwrap_or_default().to_owned(),
            Err(e) => format!("error:{}", e.code),
        };
        self.trace.consults.push(out);
    }

    /// The consultations scripted for `phase`, on its first run only.
    async fn consult_requests(&mut self, phase: &str) {
        let Some(list) = self.sc.consults.get(phase).cloned() else {
            return;
        };
        if self.resumed() || self.counter(&format!("consults:{phase}")) > 0 {
            return;
        }
        for c in &list {
            self.consult_one(c).await;
        }
    }

    /// A consult job: answer the consultation (asking onward first when
    /// scripted).
    async fn consult(&mut self) -> Res<()> {
        let input = &self.checkin["job"]["input"];
        let phase = input["phase"].as_str().unwrap_or_default().to_owned();
        let cid = input["consultation"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let resumed = self.resumed();
        let n = self.counter(&format!("consult:{phase}"));
        let list = self
            .sc
            .consult_replies
            .get(&phase)
            .cloned()
            .unwrap_or_default();
        // A resumed run answers with the reply of the run it resumes.
        let idx = if resumed { (n - 1).max(0) } else { n };
        let r: ConsultReply = pick(&list, idx, ConsultReply::default());
        if let (Some(o), false) = (&r.onward, resumed) {
            self.consult_one(o).await;
        }
        let answer = if r.answer.is_empty() {
            format!("The author of {phase} answers {cid}: keep to the approved design.")
        } else {
            r.answer.clone()
        };
        let ruling = if r.ruling.is_empty() {
            "guidance".to_owned()
        } else {
            r.ruling.clone()
        };
        self.trace.consulted = format!("{cid}:{ruling}");
        self.terminal(
            "accord_answer_consult",
            json!({"answer": answer, "ruling": ruling}),
        )
        .await?;
        Ok(())
    }

    /// A manage job: what the scenario asks, then the reply.
    async fn manage(&mut self) -> Res<()> {
        let n = self.counter("manage");
        let r: ManagerRun = pick(&self.sc.manager, n, ManagerRun::default());
        let qs = self
            .call("accord_questions", json!({}))
            .await
            .map_err(|e| format!("accord_questions: {}: {}", e.code, e.message))?;
        let open: Vec<Value> = qs["questions"].as_array().cloned().unwrap_or_default();
        if r.answer_from_record {
            let decision = self.checkin["records"]
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .find(|x| x["kind"] == "decision" || x["kind"] == "criterion")
                        .and_then(|x| x["id"].as_str().map(str::to_owned))
                })
                .unwrap_or_default();
            for q in &open {
                let id = q["id"].as_str().unwrap_or_default();
                if q["escalation"].as_str().is_some_and(|e| !e.is_empty()) {
                    continue;
                }
                let out = match self
                    .client
                    .call(
                        "accord_manager_answer",
                        json!({"ticket": id, "answer": "As the record says: keep the line format.", "based_on": [decision]}),
                    )
                    .await
                {
                    Ok(_) => format!("answered:{id}"),
                    Err(e) => format!("error:{}:{id}", e.code),
                };
                self.trace.manager.push(out);
            }
        }
        if r.approve_phases {
            for q in &open {
                let id = q["id"].as_str().unwrap_or_default();
                if q["escalation"] != "phase_approval" {
                    continue;
                }
                let out = match self
                    .client
                    .call(
                        "accord_manager_approve",
                        json!({"question": id, "text": "approved for the user"}),
                    )
                    .await
                {
                    Ok(_) => format!("approved:{id}"),
                    Err(e) => format!("error:{}:{id}", e.code),
                };
                self.trace.manager.push(out);
            }
        }
        if r.approve_interfaces {
            for q in &open {
                let id = q["id"].as_str().unwrap_or_default();
                if q["escalation"] != "interface_request" {
                    continue;
                }
                let out = match self
                    .client
                    .call(
                        "accord_manager_approve",
                        json!({"question": id, "text": "agreed for this objective"}),
                    )
                    .await
                {
                    Ok(_) => format!("approved:{id}"),
                    Err(e) => format!("error:{}:{id}", e.code),
                };
                self.trace.manager.push(out);
            }
        }
        if r.digest {
            let mine: Vec<String> = self.checkin["job"]["input"]["requests"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect();
            let phases: Vec<String> = self.checkin["records"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|x| {
                    x["kind"] == "manager_request"
                        && x["data"]["trigger"] == "phase_done"
                        && x["id"]
                            .as_str()
                            .is_some_and(|i| mine.iter().any(|m| m == i))
                })
                .filter_map(|x| x["data"]["refs"][0].as_str().map(str::to_owned))
                .collect();
            for ph in phases {
                let out = match self
                    .client
                    .call(
                        "accord_manager_note",
                        json!({"kind": "digest", "target": ph, "text": format!("DIGEST of {ph}")}),
                    )
                    .await
                {
                    Ok(_) => format!("digest:{ph}"),
                    Err(e) => format!("error:{}:digest:{ph}", e.code),
                };
                self.trace.manager.push(out);
            }
        }
        if !r.rule.is_empty() {
            let open_disputes: Vec<String> = self.checkin["records"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|x| {
                    x["kind"] == "consultation"
                        && x["state"] == "open"
                        && x["data"]["target"] == "manager"
                })
                .filter_map(|x| x["id"].as_str().map(str::to_owned))
                .collect();
            for cid in open_disputes {
                let out = match self
                    .client
                    .call(
                        "accord_answer_consult",
                        json!({"consultation": cid, "answer": "The manager rules on the dispute.", "ruling": r.rule}),
                    )
                    .await
                {
                    Ok(_) => format!("ruled:{cid}:{}", r.rule),
                    Err(e) => format!("error:{}:{cid}", e.code),
                };
                self.trace.manager.push(out);
            }
        }
        let reply = if r.reply.is_empty() {
            format!("Status: {} open question(s).", open.len())
        } else {
            r.reply.clone()
        };
        self.trace.manager.push("reply".into());
        self.terminal(
            "accord_manager_reply",
            json!({"answer": reply, "based_on": []}),
        )
        .await?;
        Ok(())
    }
}

/// `list[min(n, len-1)]`, or `def` when the list is empty.
fn pick<T: Clone>(list: &[T], n: i64, def: T) -> T {
    if list.is_empty() {
        return def;
    }
    let i = usize::try_from(n).unwrap_or(0).min(list.len() - 1);
    list[i].clone()
}

/// Exact key, else the first `prefix*` key (sorted) that matches.
fn lookup_key<T: Clone>(m: &BTreeMap<String, T>, key: &str) -> Option<T> {
    if let Some(v) = m.get(key) {
        return Some(v.clone());
    }
    m.iter()
        .find(|(k, _)| k.ends_with('*') && key.starts_with(k.trim_end_matches('*')))
        .map(|(_, v)| v.clone())
}

fn tail_of(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.len() > n {
        let mut i = s.len() - n;
        while !s.is_char_boundary(i) {
            i += 1;
        }
        format!("...{}", &s[i..])
    } else {
        s.to_owned()
    }
}
