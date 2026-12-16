//! A deterministic stand-in for a worker CLI (Claude Code / Codex), run by
//! Accord's `script` provider kind. It is an MCP client: it reads the
//! invocation JSON on stdin, connects to `ACCORD_MCP_URL` with the attempt
//! token `ACCORD_MCP_TOKEN`, calls `accord_checkin`, plays the persona the
//! check-in names and finishes with that job kind's terminal tool.
//!
//! Behaviour is steered by the JSON control file named in
//! `ACCORD_FAKE_CONTROL` (re-read on every run):
//!
//! ```json
//! {
//!   "hang_kinds":         ["research"],  // block after check-in until killed or sandbox removal
//!   "hang_after_submit":  ["design"],    // submit first, then block until killed or sandbox removal
//!   "ask_in":             "research",    // ask one user question (once per control dir)
//!   "delay_ms":           0,             // sleep before acting
//!   "dump_token":         false,         // write the attempt token to token-<kind>.txt
//!   "skip_submit_kinds":  [],            // exit 0 without calling the terminal tool
//!   "data":               {"threats": {"risk_level": "low"}},
//!                                        // per custom phase id (or job kind): the
//!                                        // `data` object of the terminal call
//!   "interface_requests": {"notes": [{"kind": "field", ...}]},
//!                                        // per phase id (or job kind): requests sent
//!                                        // once per control dir, before the terminal call
//!   "supply":             {"owner": "team-blue"},
//!                                        // per field name: what a supply job publishes
//!   "consults":           {"implement": [{"phase": "design", "question": "...", "blocks": "result"}]},
//!                                        // per phase id (or job kind): consultations
//!                                        // asked once per control dir, before the terminal call
//!   "rulings":            {"design": "side_with_author"},
//!                                        // per consulted phase: the ruling on a dispute
//!                                        // (default guidance)
//!   "questions":          {"implement": [{"title": "...", "context": "...", "recommendation": "...", "blocks": "nothing"}]},
//!                                        // per phase id (or job kind): `accord_ask_question`
//!                                        // calls, once per objective, before the terminal call
//!   "verdicts":           {"review": "challenge"},
//!                                        // per phase id (or job kind): the verdict of a checker
//!                                        // (default approve); re-read on every run
//!   "manager_answer":     "text"         // the reply text of a manage job
//! }
//!
//! A terminal call refused because a request that blocks the result is
//! still open parks the run (`accord_park`); consult jobs answer with
//! `accord_answer_consult`, manage jobs reply with `accord_manager_reply`.
//! ```
//!
//! Every run appends a JSON line to `<control dir>/runs.jsonl` (with the
//! check-in's `tickets`, `interface_requests`, `inputs`, `guidance`,
//! `rulings` and the job input); a hung run
//! writes `<control dir>/hung-<kind>.pid`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use accord_mcp::Client;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Control {
    hang_kinds: Vec<String>,
    hang_after_submit: Vec<String>,
    ask_in: String,
    delay_ms: u64,
    dump_token: bool,
    skip_submit_kinds: Vec<String>,
    data: serde_json::Map<String, Value>,
    interface_requests: serde_json::Map<String, Value>,
    supply: serde_json::Map<String, Value>,
    consults: serde_json::Map<String, Value>,
    rulings: serde_json::Map<String, Value>,
    questions: serde_json::Map<String, Value>,
    verdicts: serde_json::Map<String, Value>,
    manager_answer: String,
}

/// The session id to print when a run parks.
static SESSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Invocation {
    system_prompt: String,
    prompt: String,
    session_id: String,
    resume: bool,
    work_dir: PathBuf,
}

fn fatal(msg: impl std::fmt::Display) -> ! {
    eprintln!("fakeworker: {msg}");
    std::process::exit(1);
}

fn append_record(path: &Path, record: &Value) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("open worker log");
    // Formatting JSON directly into the file can interleave writes from different workers.
    let mut line = serde_json::to_vec(record).expect("serialize worker record");
    line.push(b'\n');
    file.lock().expect("lock worker log");
    file.write_all(&line).expect("append worker record");
}

fn s_of(v: &Value, path: &[&str]) -> String {
    s(v, path).to_owned()
}

fn s<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    let mut cur = v;
    for p in path {
        cur = &cur[*p];
    }
    cur.as_str().unwrap_or_default()
}

async fn call(c: &Client, tool: &str, args: Value) -> Value {
    match c.call(tool, args).await {
        Ok(v) => v,
        // A request that blocks the result is open: park, as the error says.
        Err(e) if e.code == "gate" && e.details.as_ref().is_some_and(|d| d["park"] == true) => {
            if let Err(e) = c
                .call(
                    "accord_park",
                    json!({"done_so_far": format!("ready to call {tool}")}),
                )
                .await
            {
                fatal(format!("accord_park: {}: {}", e.code, e.message));
            }
            let session = SESSION.get().cloned().unwrap_or_default();
            println!("{}", json!({"session_id": session, "final": "parked"}));
            std::process::exit(0);
        }
        Err(e) => fatal(format!("{tool}: {}: {} {:?}", e.code, e.message, e.details)),
    }
}

async fn hang(ctl_dir: &Path, kind: &str) {
    let _ = std::fs::write(
        ctl_dir.join(format!("hung-{kind}.pid")),
        std::process::id().to_string(),
    );
    // The daemon may die during a restart test. Keep blocking through
    // recovery, even if another worker replaces the PID marker. Once the
    // fixture is gone its cleanup code can no longer find this process.
    while !matches!(ctl_dir.try_exists(), Ok(false)) {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw);
    let inv: Invocation = serde_json::from_str(&raw).unwrap_or_default();
    let _ = SESSION.set(inv.session_id.clone());
    let url =
        std::env::var("ACCORD_MCP_URL").unwrap_or_else(|_| fatal("ACCORD_MCP_URL is not set"));
    let token =
        std::env::var("ACCORD_MCP_TOKEN").unwrap_or_else(|_| fatal("ACCORD_MCP_TOKEN is not set"));

    let ctl_path = std::env::var("ACCORD_FAKE_CONTROL").unwrap_or_default();
    let ctl_dir = Path::new(&ctl_path)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let ctl: Control = std::fs::read(&ctl_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();

    let client = match Client::connect_as(&url, Some(&token), "accord-fakeworker", "0").await {
        Ok(c) => c,
        Err(e) => fatal(format!("connect {url}: {}: {}", e.code, e.message)),
    };
    let checkin = call(&client, "accord_checkin", Value::Null).await;
    let kind = s(&checkin, &["job", "kind"]).to_owned();
    let subject = s(&checkin, &["job", "subject_id"]).to_owned();

    if !ctl_path.is_empty() {
        let line = json!({
            "selected_skills": format!("{}\n{}", inv.system_prompt, inv.prompt).lines().filter_map(|l| l.strip_prefix("### ")).collect::<Vec<_>>(),
            "kind": kind, "pid": std::process::id(),
            "provider": std::env::var("ACCORD_PROVIDER").unwrap_or_default(),
            "session": inv.session_id, "resume": inv.resume,
            "work_dir": inv.work_dir, "persona": s(&checkin, &["persona"]),
            "job": s(&checkin, &["job", "id"]),
            "tickets": checkin["tickets"], "interface_requests": checkin["interface_requests"],
            "inputs": checkin["inputs"], "guidance": checkin["guidance"],
            "rulings": checkin["rulings"], "job_input": checkin["job"]["input"],
        });
        append_record(&ctl_dir.join("runs.jsonl"), &line);
    }
    let hanging = ctl.hang_kinds.contains(&kind);
    if hanging || ctl.dump_token {
        let _ = std::fs::write(ctl_dir.join(format!("token-{kind}.txt")), &token);
    }
    if hanging {
        // An implementer hangs after doing its work and before submitting,
        // so whoever holds its token can still submit a real commit.
        if kind == "implement" {
            let _ = std::fs::write(
                inv.work_dir.join(format!("{subject}.txt")),
                "implemented by fakeworker\n",
            );
        }
        return hang(&ctl_dir, &kind).await;
    }
    if ctl.delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(ctl.delay_ms)).await;
    }

    // Active criteria from the check-in.
    let crits: Vec<String> = checkin["records"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["kind"] == "criterion")
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();

    if ctl.ask_in == kind {
        let marker = ctl_dir.join(format!("asked-{kind}"));
        if std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(marker)
            .is_ok()
        {
            call(
                &client,
                "accord_ask_question",
                json!({
                    "title": "Which flavour?",
                    "context": "The repository could go either way.",
                    "options": [
                        {"key": "vanilla", "label": "Vanilla", "consequences": "boring but safe"},
                        {"key": "chocolate", "label": "Chocolate", "consequences": "tastier"},
                    ],
                    "recommendation": "vanilla: safest",
                }),
            )
            .await;
        }
    }

    let phase = checkin["job"]["input"]["phase"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    // The key of scripted behaviour: the phase id of a custom job, `consult:<phase>`
    // for a consult job (the consulted phase), else the job kind.
    let key = if kind == "consult" && !phase.is_empty() {
        format!("consult:{phase}")
    } else if phase.is_empty() {
        kind.clone()
    } else {
        phase.clone()
    };
    if let Some(reqs) = ctl.questions.get(&key).and_then(Value::as_array) {
        let objective = s_of(&checkin, &["objective", "id"]);
        let marker = ctl_dir.join(format!("questions-{objective}-{key}"));
        if std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(marker)
            .is_ok()
        {
            for r in reqs {
                let out = match client.call("accord_ask_question", r.clone()).await {
                    Ok(v) => v,
                    Err(e) => json!({"error": e.code, "message": e.message}),
                };
                append_record(
                    &ctl_dir.join("questions.jsonl"),
                    &json!({"phase": key, "result": out}),
                );
            }
        }
    }
    if let Some(reqs) = ctl.interface_requests.get(&key).and_then(Value::as_array) {
        let marker = ctl_dir.join(format!("interface-{key}"));
        if std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(marker)
            .is_ok()
        {
            for r in reqs {
                let out = match client.call("accord_request_interface", r.clone()).await {
                    Ok(v) => v,
                    Err(e) => json!({"error": e.code, "message": e.message}),
                };
                append_record(
                    &ctl_dir.join("interface.jsonl"),
                    &json!({"phase": key, "result": out}),
                );
            }
        }
    }
    if let Some(reqs) = ctl.consults.get(&key).and_then(Value::as_array) {
        let marker = ctl_dir.join(format!("consult-{key}"));
        if std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(marker)
            .is_ok()
        {
            for r in reqs {
                let out = match client.call("accord_consult", r.clone()).await {
                    Ok(v) => v,
                    Err(e) => json!({"error": e.code, "message": e.message}),
                };
                append_record(
                    &ctl_dir.join("consult.jsonl"),
                    &json!({"phase": key, "result": out}),
                );
            }
        }
    }
    // The `data` argument of the terminal call, when the control file gives one.
    let data = ctl.data.get(&key).cloned();
    let with_data = |mut args: Value| {
        if let Some(d) = &data {
            args["data"] = d.clone();
        }
        args
    };

    if ctl.skip_submit_kinds.contains(&kind) {
        println!(
            "{}",
            json!({"session_id": inv.session_id, "final": "skipped"})
        );
        return;
    }

    match kind.as_str() {
        "research" => {
            call(
                &client,
                "accord_submit_brief",
                with_data(json!({"summary": "The repository is tiny.", "body": "Fake research body.", "sources": []})),
            )
            .await;
        }
        "design" => {
            call(
                &client,
                "accord_propose_design",
                with_data(json!({
                    "sections": [{"key": "overview", "title": "Overview", "body": "Do the thing, then check it."}],
                    "rationale": "Meets every criterion by doing the thing.",
                })),
            )
            .await;
        }
        "challenge" | "plan_check" | "review" | "custom_check" => {
            let verdict = ctl
                .verdicts
                .get(&key)
                .and_then(Value::as_str)
                .unwrap_or("approve")
                .to_owned();
            call(
                &client,
                "accord_submit_verdict",
                json!({"verdict": verdict, "rationale": "Looks right."}),
            )
            .await;
        }
        "plan" => {
            call(
                &client,
                "accord_submit_plan",
                with_data(json!({"tasks": [{
                    "key": "t1", "title": "Do the thing", "description": "Add the file.",
                    "criteria": crits, "deps": [], "tests": "none",
                }]})),
            )
            .await;
        }
        "implement" => {
            let file = inv.work_dir.join(format!("{subject}.txt"));
            if let Err(e) = std::fs::write(&file, "implemented by fakeworker\n") {
                fatal(format!("write {}: {e}", file.display()));
            }
            call(
                &client,
                "accord_submit_task",
                with_data(json!({"summary": "Added a file; nothing to test."})),
            )
            .await;
        }
        "integrate" => {
            call(
                &client,
                "accord_record_candidate",
                with_data(json!({"build_command": "true", "build_result": "pass", "environment": "fakeworker"})),
            )
            .await;
        }
        "verify" => {
            let wanted: Vec<String> = checkin["job"]["input"]["criteria"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c.as_str().map(str::to_owned))
                .collect();
            for c in &wanted {
                let art = call(
                    &client,
                    "accord_put_artifact",
                    json!({"name": "verify.log", "content": format!("verify done for {c}\n")}),
                )
                .await;
                call(
                    &client,
                    "accord_record_evidence",
                    json!({
                        "criterion_id": c, "procedure": "pretend to run it", "result": "pass",
                        "details": "observed OK",
                        "artifacts": [art],
                    }),
                )
                .await;
            }
            call(
                &client,
                "accord_complete_verification",
                with_data(json!({"summary": "verify done"})),
            )
            .await;
        }
        "custom" => {
            let data = data.clone().unwrap_or_else(|| json!({"phase": phase}));
            call(
                &client,
                "accord_submit_output",
                json!({
                    "title": format!("{phase} document"),
                    "summary": "Written by the fake worker.",
                    "body": format!("Fake document of phase {phase}."),
                    "data": data,
                }),
            )
            .await;
        }
        "supply" => {
            let name = s(&checkin, &["job", "input", "name"]).to_owned();
            let value = ctl
                .supply
                .get(&name)
                .cloned()
                .unwrap_or_else(|| json!(format!("supplied {name}")));
            call(
                &client,
                "accord_supply_field",
                json!({"name": name, "value": value}),
            )
            .await;
        }
        "select" => {
            call(
                &client,
                "accord_select_plan",
                json!({"difficulty": "medium", "rationale": "The fake selector always says medium.", "skip_phases": []}),
            )
            .await;
        }
        "consult" => {
            let ruling = ctl
                .rulings
                .get(&phase)
                .and_then(Value::as_str)
                .unwrap_or("guidance")
                .to_owned();
            call(
                &client,
                "accord_answer_consult",
                json!({"answer": format!("The {phase} author says: keep to the design."), "ruling": ruling}),
            )
            .await;
        }
        "manage" => {
            // Answers every request the job was created for, quoting the
            // questions (`manager_answer` overrides the text).
            let questions: Vec<String> = checkin["records"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|r| r["kind"] == "manager_request")
                .filter(|r| r["state"] == "pending")
                .filter_map(|r| r["data"]["question"].as_str().map(str::to_owned))
                .collect();
            let answer = if ctl.manager_answer.is_empty() {
                format!(
                    "The fake manager: work is on track. (re: {})",
                    questions.join(" | ")
                )
            } else {
                ctl.manager_answer.clone()
            };
            call(
                &client,
                "accord_manager_reply",
                json!({"answer": answer, "based_on": []}),
            )
            .await;
        }
        other => fatal(format!("unknown job kind {other:?}")),
    }

    if ctl.hang_after_submit.contains(&kind) {
        return hang(&ctl_dir, &kind).await;
    }
    println!(
        "{}",
        json!({"session_id": inv.session_id, "final": format!("fakeworker {kind} done")})
    );
}

#[test]
fn concurrent_workers_append_whole_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs.jsonl");
    let start = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        for worker in 0..4 {
            let (path, start) = (&path, &start);
            scope.spawn(move || {
                start.wait();
                for seq in 0..32 {
                    append_record(path, &json!([worker, seq]));
                }
            });
        }
    });
    let log = std::fs::read_to_string(path).unwrap();
    let mut records: Vec<(u32, u32)> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    records.sort_unstable();
    let expected: Vec<_> = (0..4)
        .flat_map(|worker| (0..32).map(move |seq| (worker, seq)))
        .collect();
    assert_eq!(records, expected);
}

#[tokio::test]
async fn hung_worker_waits_through_marker_changes_but_exits_with_its_sandbox() {
    use tokio::time::timeout;

    let dir = tempfile::tempdir().unwrap();
    let ctl = dir.path().to_owned();
    let blocked = hang(&ctl, "research");
    tokio::pin!(blocked);
    assert!(
        timeout(Duration::from_millis(20), &mut blocked)
            .await
            .is_err()
    );
    std::fs::remove_file(ctl.join("hung-research.pid")).unwrap();
    assert!(
        timeout(Duration::from_millis(1100), &mut blocked)
            .await
            .is_err()
    );
    dir.close().unwrap();
    timeout(Duration::from_secs(5), blocked)
        .await
        .expect("a worker must stop after the fixture disappears");
}
