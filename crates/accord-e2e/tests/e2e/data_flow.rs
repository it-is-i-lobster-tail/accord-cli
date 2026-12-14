//! Typed data between phases, `inputs` and `human.when`, probed adversarially
//! through the real service (docs/PLANS.md "Data passed between phases" and
//! "When a human is needed"). Wrong values are sent by the fake author as raw
//! tool calls just before its real submission, so a refusal and the retry
//! happen in the same run.

use std::time::Duration;

use serde_json::{Value, json};

use crate::adv::*;
use crate::chk;
use crate::harness::*;
use crate::kv::*;
use crate::support::phase_ids;

const ALLTYPES: &str = r#"version: 1
name: alltypes
description: Every field type.
acceptance: none
kinds:
  audit: {description: An audit., produces: document, instructions: Audit the change.}
  report: {description: A report., produces: document, instructions: Report on the audit.}
@AGENTS@
phases:
  - id: audit
    kind: audit
    agent: security
    outputs:
      f_bool: {type: bool}
      f_int: {type: int, min: 1, max: 10}
      f_float: {type: float, min: 0, max: 1}
      f_str: {type: str, max_len: 20, pattern: "[a-z-]+"}
      f_text: {type: text, max_len: 200}
      f_enum: {type: enum, values: [low, high]}
      f_url: {type: url}
      f_file: {type: file-path, exists: true}
      f_repo: {type: repo-name}
      f_branch: {type: branch-name}
      f_worktree: {type: worktree-name}
      f_commit: {type: commit}
      f_pr: {type: pr}
      f_list: {type: list, of: str, min_items: 1, max_items: 2}
      f_obj: {type: object, fields: {a: {type: int, min: 0}, b: {type: str, required: false}}}
      f_opt: {type: str, required: false}
  - {id: report, kind: report, agent: writer}
"#;

fn good(head: &str) -> Value {
    json!({
        "f_bool": true, "f_int": 3, "f_float": 0.5, "f_str": "ok-name",
        "f_text": "# Notes\n\nSome text.", "f_enum": "high",
        "f_url": "https://example.com/a?b=1", "f_file": "README.md",
        "f_repo": "acme/widgets", "f_branch": "feature/x-1", "f_worktree": "task-abc",
        "f_commit": head,
        "f_pr": {"repo": "acme/widgets", "number": 7,
                 "url": "https://github.com/acme/widgets/pull/7", "title": "T",
                 "state": "open", "head": "feat", "base": "main"},
        "f_list": ["a", "b"], "f_obj": {"a": 1}
    })
}

/// A mutation of the good data: set `key` to `v` (None removes it).
fn mutant(head: &str, key: &str, v: Option<Value>) -> Value {
    let mut d = good(head);
    match v {
        Some(v) => d[key] = v,
        None => {
            d.as_object_mut().map(|m| m.remove(key));
        }
    }
    d
}

fn plan_text(body: &str) -> String {
    body.replace("@AGENTS@", AGENTS)
}

fn chain_head(e: &Env) -> String {
    e.git(&e.repo, &["rev-parse", "HEAD"])
}

/// 1a. Every type: a correct submission is published and reaches the later
///     phase as `audit.<field>` in the prompt JSON and the check-in; one
///     wrong value per type is refused with the right path and changes
///     nothing; the retry in the same run succeeds.
#[test]
fn every_type_is_published_and_each_wrong_value_is_refused_with_its_path() {
    let mut e = new_env(kv_scenario());
    let head = chain_head(&e);
    let bad = "0123456789abcdef0123456789abcdef01234567";
    // (name, key or "", value, expected problem path)
    let cases: Vec<(&str, Value, &str)> = vec![
        (
            "url_credentials",
            mutant(&head, "f_url", Some(json!("https://u:pw@example.com/"))),
            "data.f_url",
        ),
        (
            "url_scheme",
            mutant(&head, "f_url", Some(json!("ftp://example.com/"))),
            "data.f_url",
        ),
        (
            "url_relative",
            mutant(&head, "f_url", Some(json!("example.com/x"))),
            "data.f_url",
        ),
        (
            "path_dotdot",
            mutant(&head, "f_file", Some(json!("../etc/passwd"))),
            "data.f_file",
        ),
        (
            "path_dotdot_inner",
            mutant(&head, "f_file", Some(json!("src/../../x"))),
            "data.f_file",
        ),
        (
            "path_absolute",
            mutant(&head, "f_file", Some(json!("/etc/passwd"))),
            "data.f_file",
        ),
        (
            "path_backslash",
            mutant(&head, "f_file", Some(json!("\\windows\\x"))),
            "data.f_file",
        ),
        (
            "path_drive",
            mutant(&head, "f_file", Some(json!("C:\\x"))),
            "data.f_file",
        ),
        (
            "path_empty",
            mutant(&head, "f_file", Some(json!(""))),
            "data.f_file",
        ),
        (
            "path_missing",
            mutant(&head, "f_file", Some(json!("no/such/file.txt"))),
            "data.f_file",
        ),
        (
            "commit_unknown",
            mutant(&head, "f_commit", Some(json!(bad))),
            "data.f_commit",
        ),
        (
            "commit_not_hex",
            mutant(&head, "f_commit", Some(json!("zzzzzzzz"))),
            "data.f_commit",
        ),
        (
            "commit_short",
            mutant(&head, "f_commit", Some(json!("abc12"))),
            "data.f_commit",
        ),
        (
            "branch_dotdot",
            mutant(&head, "f_branch", Some(json!("a..b"))),
            "data.f_branch",
        ),
        (
            "branch_space",
            mutant(&head, "f_branch", Some(json!("has space"))),
            "data.f_branch",
        ),
        (
            "branch_head",
            mutant(&head, "f_branch", Some(json!("HEAD"))),
            "data.f_branch",
        ),
        (
            "repo_no_owner",
            mutant(&head, "f_repo", Some(json!("widgets"))),
            "data.f_repo",
        ),
        (
            "repo_dash_owner",
            mutant(&head, "f_repo", Some(json!("-acme/widgets"))),
            "data.f_repo",
        ),
        (
            "worktree_slash",
            mutant(&head, "f_worktree", Some(json!("a/b"))),
            "data.f_worktree",
        ),
        (
            "pr_no_number",
            mutant(
                &head,
                "f_pr",
                Some(json!({"repo": "acme/widgets", "url": "https://x.example/1"})),
            ),
            "data.f_pr.number",
        ),
        (
            "pr_number_zero",
            mutant(
                &head,
                "f_pr",
                Some(json!({"repo": "acme/widgets", "number": 0, "url": "https://x.example/1"})),
            ),
            "data.f_pr.number",
        ),
        (
            "pr_state",
            mutant(
                &head,
                "f_pr",
                Some(
                    json!({"repo": "acme/widgets", "number": 1, "url": "https://x.example/1", "state": "draft"}),
                ),
            ),
            "data.f_pr.state",
        ),
        (
            "enum_outside",
            mutant(&head, "f_enum", Some(json!("critical"))),
            "data.f_enum",
        ),
        (
            "int_over",
            mutant(&head, "f_int", Some(json!(11))),
            "data.f_int",
        ),
        (
            "int_under",
            mutant(&head, "f_int", Some(json!(0))),
            "data.f_int",
        ),
        (
            "int_fraction",
            mutant(&head, "f_int", Some(json!(2.5))),
            "data.f_int",
        ),
        (
            "int_string",
            mutant(&head, "f_int", Some(json!("3"))),
            "data.f_int",
        ),
        (
            "float_over",
            mutant(&head, "f_float", Some(json!(1.5))),
            "data.f_float",
        ),
        (
            "bool_string",
            mutant(&head, "f_bool", Some(json!("true"))),
            "data.f_bool",
        ),
        (
            "str_newline",
            mutant(&head, "f_str", Some(json!("a\nb"))),
            "data.f_str",
        ),
        (
            "str_pattern",
            mutant(&head, "f_str", Some(json!("UPPER"))),
            "data.f_str",
        ),
        (
            "str_too_long",
            mutant(&head, "f_str", Some(json!("a".repeat(21)))),
            "data.f_str",
        ),
        (
            "text_too_long",
            mutant(&head, "f_text", Some(json!("t".repeat(201)))),
            "data.f_text",
        ),
        (
            "list_too_long",
            mutant(&head, "f_list", Some(json!(["a", "b", "c"]))),
            "data.f_list",
        ),
        (
            "list_empty",
            mutant(&head, "f_list", Some(json!([]))),
            "data.f_list",
        ),
        (
            "list_element_type",
            mutant(&head, "f_list", Some(json!(["a", 5]))),
            "data.f_list[1]",
        ),
        (
            "object_field",
            mutant(&head, "f_obj", Some(json!({"a": -1}))),
            "data.f_obj.a",
        ),
        (
            "object_missing",
            mutant(&head, "f_obj", Some(json!({"b": "x"}))),
            "data.f_obj.a",
        ),
        (
            "object_extra",
            mutant(&head, "f_obj", Some(json!({"a": 1, "zz": 2}))),
            "data.f_obj.zz",
        ),
        (
            "missing_required",
            mutant(&head, "f_bool", None),
            "data.f_bool",
        ),
        (
            "missing_required_enum",
            mutant(&head, "f_enum", None),
            "data.f_enum",
        ),
        (
            "unknown_extra",
            {
                let mut d = good(&head);
                d["extra"] = json!(1);
                d
            },
            "data.extra",
        ),
    ];
    let mut sc = e.sc.clone();
    sc.custom_data.insert("audit".into(), vec![good(&head)]);
    for (name, data, _) in &cases {
        sc.raw_calls.push(probe(
            name,
            "custom",
            "audit",
            "accord_submit_output",
            doc(data.clone()),
        ));
    }
    // Several problems at once are all listed.
    let multi = {
        let mut d = good(&head);
        d["f_url"] = json!("not a url");
        d["f_int"] = json!(99);
        d.as_object_mut().map(|m| m.remove("f_enum"));
        d["nope"] = json!(true);
        d
    };
    sc.raw_calls.push(probe(
        "multi",
        "custom",
        "audit",
        "accord_submit_output",
        doc(multi),
    ));
    // Data that is not an object.
    sc.raw_calls.push(probe(
        "not_object",
        "custom",
        "audit",
        "accord_submit_output",
        doc(json!([1, 2])),
    ));
    e.sc = sc;
    e.rewrite_scenario();

    e.plan_save("alltypes", &plan_text(ALLTYPES));
    e.start_plan("typed", Some("alltypes"), None, &[]);
    e.wait_completed(LONG_WAIT);

    let mut s = Soft::new();
    let runs = custom_runs(&e, "audit");
    chk!(s, runs.len() == 1, "one audit run, got {}", runs.len());
    let Some(t) = runs.first() else {
        s.finish(&e);
        return;
    };
    for (name, _, path) in &cases {
        match raw(t, name) {
            Some(r) => {
                chk!(s, !r.ok, "{name}: accepted ({})", r.result);
                chk!(
                    s,
                    r.code == "validation",
                    "{name}: code {} ({})",
                    r.code,
                    r.message
                );
                chk!(
                    s,
                    r.paths.iter().any(|p| p == path),
                    "{name}: want path {path}, got {:?} ({})",
                    r.paths,
                    r.message
                );
            }
            None => s.push(format!("{name}: no outcome recorded")),
        }
    }
    if let Some(r) = raw(t, "multi") {
        for want in ["data.f_url", "data.f_int", "data.f_enum", "data.nope"] {
            chk!(
                s,
                r.paths.iter().any(|p| p == want),
                "multi: path {want} in {:?}",
                r.paths
            );
        }
    }
    if let Some(r) = raw(t, "not_object") {
        chk!(
            s,
            !r.ok && (r.code == "validation" || r.code == "invalid_arguments"),
            "not_object: {r:?}"
        );
    }
    // Refused submissions changed nothing: the event cursor did not move
    // (nothing else runs while the author works), and the document was
    // accepted exactly once, in its first round.
    chk!(
        s,
        t.raw_cursor.len() == 2 && t.raw_cursor[0] == t.raw_cursor[1],
        "refusals moved the cursor: {:?}",
        t.raw_cursor
    );
    let snap = e.snapshot();
    let outs: Vec<_> = records_of(&snap, "output")
        .into_iter()
        .filter(|o| o.key == "audit")
        .collect();
    chk!(
        s,
        outs.len() == 1 && outs[0].state == "approved" && outs[0].data.n("round") == 1,
        "audit output records: {:?}",
        outs.iter().map(|o| (&o.state, &o.data)).collect::<Vec<_>>()
    );
    // Published: every value as submitted.
    let p = published(&e, "audit");
    for (k, v) in good(&head).as_object().into_iter().flatten() {
        chk!(s, &p[k] == v, "published audit.{k} = {} want {v}", p[k]);
    }
    // The later phase received every field, in its prompt JSON and check-in.
    let rep = custom_runs(&e, "report");
    chk!(s, rep.len() == 1, "one report run, got {}", rep.len());
    if let Some(r) = rep.first() {
        let from_prompt = prompt_inputs(&r.prompt);
        let from_checkin = trace_inputs(r);
        for (k, v) in good(&head).as_object().into_iter().flatten() {
            chk!(
                s,
                &from_prompt["audit"][k] == v,
                "prompt inputs.audit.{k} = {}",
                from_prompt["audit"][k]
            );
            chk!(
                s,
                &from_checkin["audit"][k] == v,
                "checkin inputs.audit.{k} = {}",
                from_checkin["audit"][k]
            );
        }
        chk!(
            s,
            from_prompt["audit"].get("f_opt").is_none(),
            "an optional field nobody gave is omitted: {}",
            from_prompt["audit"]
        );
    }
    s.finish(&e);
}

// ------------------------------------------------------------------ built-in fields

const IMPL_PLAN: &str = r#"version: 1
name: implfields
description: Typed outputs of an implement phase and the service-filled fields.
acceptance: evidence
@AGENTS@
phases:
  - {id: design, kind: design, agent: architect, check: {agent: challenger}}
  - {id: breakdown, kind: breakdown, agent: planner, check: {agent: architect}}
  - id: implement
    kind: implement
    agent: implementer
    check: {agent: reviewer}
    outputs:
      migration_needed: {type: bool}
  - {id: integrate, kind: integrate, agent: integrator}
  - {id: verify, kind: verify, agent: tester}
"#;

/// 1b. The worker cannot supply a field the service fills in (branch, head,
///     worktree, files, base), the refusal names it and nothing is stored;
///     the values the service publishes match the real repository.
#[test]
fn service_filled_fields_cannot_be_forged_and_match_the_repository() {
    let mut sc = kv_scenario();
    sc.implement_data = Some(json!({"migration_needed": true}));
    for f in ["branch", "head", "worktree", "files", "base"] {
        sc.raw_calls.push(probe(
            &format!("forge_{f}"),
            "implement",
            "t1-writer",
            "accord_submit_task",
            json!({"summary": "forged", "data": {"migration_needed": true, f: "forged"}}),
        ));
    }
    sc.raw_calls.push(probe(
        "missing",
        "implement",
        "t1-writer",
        "accord_submit_task",
        json!({"summary": "nothing", "data": {}}),
    ));
    sc.raw_calls.push(probe(
        "wrong_type",
        "implement",
        "t1-writer",
        "accord_submit_task",
        json!({"summary": "nothing", "data": {"migration_needed": "yes"}}),
    ));
    let mut e = new_env(sc);
    e.plan_save("implfields", &IMPL_PLAN.replace("@AGENTS@", AGENTS));
    e.start_plan("typed impl", Some("implfields"), None, &[]);
    e.wait_until("completed or stuck", LONG_WAIT, || {
        e.try_json(&["board", &e.obj, "overview"])
            .is_some_and(|v| matches!(v.s("state"), "completed" | "waiting_input" | "failed"))
    });
    let failed: Vec<String> = e
        .jobs_of("implement")
        .iter()
        .filter(|j| j.state.as_str() == "failed")
        .map(|j| j.error.clone())
        .collect();
    assert!(
        failed.is_empty(),
        "an implementer could not submit its declared outputs: {failed:?}\n{}",
        e.diagnostics()
    );
    e.wait_completed(LONG_WAIT);

    let mut s = Soft::new();
    let writer: Vec<_> = e
        .trace_for("implement")
        .into_iter()
        .filter(|t| t.task_key == "t1-writer")
        .collect();
    chk!(s, writer.len() == 1, "writer runs: {}", writer.len());
    if let Some(t) = writer.first() {
        for f in ["branch", "head", "worktree", "files", "base"] {
            match raw(t, &format!("forge_{f}")) {
                Some(r) => {
                    chk!(s, !r.ok && r.code == "validation", "forge_{f}: {r:?}");
                    chk!(
                        s,
                        r.paths.iter().any(|p| p == &format!("data.{f}")),
                        "forge_{f}: paths {:?}",
                        r.paths
                    );
                }
                None => s.push(format!("forge_{f}: no outcome")),
            }
        }
        for n in ["missing", "wrong_type"] {
            let r = raw(t, n);
            chk!(
                s,
                r.is_some_and(|r| !r.ok
                    && r.code == "validation"
                    && r.paths.iter().any(|p| p == "data.migration_needed")),
                "{n}: {r:?}"
            );
        }
    }
    published_matches_git(&e, &mut s, true);
    s.finish(&e);
}

/// What the service published for the implement phase, against the real
/// repository.
fn published_matches_git(e: &Env, s: &mut Soft, with_outputs: bool) {
    let ov = e.overview();
    let imp = &ov["published"]["implement"];
    let tasks = imp["tasks"].as_object().cloned().unwrap_or_default();
    chk!(s, !tasks.is_empty(), "published tasks: {imp}");
    let snap = e.snapshot();
    let trecs = records_of(&snap, "task");
    for (tid, v) in &tasks {
        chk!(
            s,
            !with_outputs || v["migration_needed"] == json!(true),
            "{tid}: migration_needed in {v}"
        );
        let rec = trecs.iter().find(|r| &r.id == tid);
        chk!(s, rec.is_some(), "no task record {tid}");
        let (branch, head, base) = (v.s("branch"), v.s("head"), v.s("base"));
        chk!(
            s,
            e.git_err(
                &e.repo,
                &["rev-parse", "--verify", &format!("refs/heads/{branch}")]
            )
            .is_ok_and(|c| c == head),
            "{tid}: branch {branch} is not at head {head}"
        );
        chk!(
            s,
            e.git_err(&e.repo, &["cat-file", "-e", &format!("{head}^{{commit}}")])
                .is_ok(),
            "{tid}: head {head} is not a commit"
        );
        let diff = e
            .git_err(
                &e.repo,
                &["diff", "--name-only", &format!("{base}..{head}")],
            )
            .unwrap_or_default();
        let mut want: Vec<&str> = diff.lines().collect();
        want.sort_unstable();
        let mut got: Vec<&str> = v["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        got.sort_unstable();
        chk!(
            s,
            want == got && !want.is_empty(),
            "{tid}: files {got:?} != git diff {want:?}"
        );
        chk!(
            s,
            !v.s("worktree").is_empty() && !v.s("worktree").contains('/'),
            "{tid}: worktree {}",
            v.s("worktree")
        );
    }
    // Only the committed tasks' content: the writer's files are the writer's.
    let w = rec_by_key(&snap, "t1-writer");
    chk!(s, w.is_some(), "no t1-writer record");
    if let Some(w) = w {
        let v = &tasks[&w.id];
        let files: Vec<&str> = v["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        chk!(
            s,
            files.contains(&"src/writer.sh") && !files.contains(&"src/reader.sh"),
            "writer files: {files:?}"
        );
    }
}

fn rec_by_key<'a>(
    s: &'a accord_core::service::Snapshot,
    key: &str,
) -> Option<&'a accord_core::Record> {
    records_of(s, "task").into_iter().find(|r| r.key == key)
}

// ------------------------------------------------------------------ inputs

const INPUTS_PLAN: &str = r#"version: 1
name: inputs
description: Explicit and default inputs.
acceptance: none
kinds:
  audit: {description: An audit., produces: document, instructions: Audit.}
  notes: {description: Notes., produces: document, instructions: Notes.}
@AGENTS@
phases:
  - id: audit
    kind: audit
    agent: security
    outputs:
      risk: {type: enum, values: [low, high]}
      secret_marker: {type: str}
  - id: scoped
    kind: notes
    agent: writer
    inputs: [objective, audit.risk]
  - id: whole
    kind: notes
    agent: writer
    inputs: [objective, audit]
  - id: dflt
    kind: notes
    agent: writer
"#;

/// 2a. `inputs` restricts what a phase sees: a field of an earlier phase that
///     is not listed is absent from the prompt and the check-in; a phase id
///     brings everything; without `inputs` the default set applies.
#[test]
fn explicit_inputs_restrict_and_default_inputs_carry_everything() {
    let mut sc = kv_scenario();
    sc.custom_data.insert(
        "audit".into(),
        vec![json!({"risk": "high", "secret_marker": "ZEBRA-SECRET-77"})],
    );
    let mut e = new_env(sc);
    e.plan_save("inputs", &INPUTS_PLAN.replace("@AGENTS@", AGENTS));
    e.start_plan("inputs", Some("inputs"), None, &[]);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let scoped = custom_runs(&e, "scoped");
    let whole = custom_runs(&e, "whole");
    let dflt = custom_runs(&e, "dflt");
    chk!(
        s,
        scoped.len() == 1 && whole.len() == 1 && dflt.len() == 1,
        "runs"
    );
    if let (Some(sc), Some(wh), Some(df)) = (scoped.first(), whole.first(), dflt.first()) {
        let (p, c) = (prompt_inputs(&sc.prompt), trace_inputs(sc));
        chk!(
            s,
            p["audit"]["risk"] == "high" && c["audit"]["risk"] == "high",
            "scoped gets risk: {p} / {c}"
        );
        chk!(
            s,
            p["audit"].get("secret_marker").is_none() && c["audit"].get("secret_marker").is_none(),
            "scoped must not see secret_marker: {p} / {c}"
        );
        chk!(
            s,
            !sc.prompt.contains("ZEBRA-SECRET-77"),
            "the unlisted value leaked into the prompt text"
        );
        chk!(
            s,
            !sc.inputs.contains("ZEBRA-SECRET-77"),
            "the unlisted value leaked into the check-in"
        );
        let (p, c) = (prompt_inputs(&wh.prompt), trace_inputs(wh));
        chk!(
            s,
            p["audit"]["secret_marker"] == "ZEBRA-SECRET-77"
                && c["audit"]["secret_marker"] == "ZEBRA-SECRET-77",
            "whole phase id brings every field: {p} / {c}"
        );
        // Default set: everything earlier phases published (scoped/whole
        // published nothing typed, so only audit).
        let (p, c) = (prompt_inputs(&df.prompt), trace_inputs(df));
        chk!(
            s,
            p["audit"]["secret_marker"] == "ZEBRA-SECRET-77" && c["audit"]["risk"] == "high",
            "default inputs: {p} / {c}"
        );
    }
    s.finish(&e);
}

const SKIPPED_PLAN: &str = r#"version: 1
name: skipinputs
description: Inputs from an optional phase.
acceptance: none
kinds:
  audit: {description: An audit., produces: document, instructions: Audit.}
  notes: {description: Notes., produces: document, instructions: Notes.}
@AGENTS@
phases:
  - id: audit
    kind: audit
    agent: security
    optional: true
    outputs:
      risk: {type: enum, values: [low, high]}
  - id: notes
    kind: notes
    agent: writer
    inputs: [objective, audit.risk]
  - id: last
    kind: notes
    agent: writer
"#;

/// 2b. An input from a phase skipped for this objective is omitted with a
///     note (also in the default set: every skipped phase adds a note).
#[test]
fn input_from_a_skipped_phase_is_omitted_with_a_note() {
    let mut e = new_env(kv_scenario());
    e.plan_save("skipinputs", &SKIPPED_PLAN.replace("@AGENTS@", AGENTS));
    e.start_plan("skip", Some("skipinputs"), None, &["audit"]);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let ov = e.overview();
    chk!(
        s,
        !phase_ids(&ov).contains(&"audit".to_owned()),
        "audit ran: {:?}",
        phase_ids(&ov)
    );
    for ph in ["notes", "last"] {
        let r = custom_runs(&e, ph);
        chk!(s, r.len() == 1, "{ph} runs {}", r.len());
        if let Some(t) = r.first() {
            let c = trace_inputs(t);
            chk!(
                s,
                c.get("audit").is_none(),
                "{ph}: audit must be omitted: {c}"
            );
            chk!(
                s,
                t.prompt.contains("note:") && t.prompt.to_lowercase().contains("audit"),
                "{ph}: the prompt carries a note about the skipped audit phase"
            );
        }
    }
    s.finish(&e);
}

/// 2c. A plan that references a later phase's field, or a field/phase that
///     does not exist, is refused at save with the path of the problem.
#[test]
fn plans_with_forward_or_unknown_inputs_are_refused_at_save() {
    let e = new_env(kv_scenario());
    let forward = INPUTS_PLAN
        .replace("@AGENTS@", AGENTS)
        .replace("name: inputs", "name: fwd")
        .replace(
            "    inputs: [objective, audit.risk]",
            "    inputs: [objective, audit.risk, whole.anything]",
        );
    let r = e.plan_save_raw("fwd", &forward);
    chk_refused(&e, "forward reference", r, "whole");
    let unknown_field = INPUTS_PLAN
        .replace("@AGENTS@", AGENTS)
        .replace("name: inputs", "name: unk")
        .replace(
            "    inputs: [objective, audit.risk]",
            "    inputs: [objective, audit.nonesuch]",
        );
    let r = e.plan_save_raw("unk", &unknown_field);
    chk_refused(&e, "unknown field", r, "nonesuch");
    let unknown_phase = INPUTS_PLAN
        .replace("@AGENTS@", AGENTS)
        .replace("name: inputs", "name: unkp")
        .replace(
            "    inputs: [objective, audit.risk]",
            "    inputs: [objective, ghost.risk]",
        );
    let r = e.plan_save_raw("unkp", &unknown_phase);
    chk_refused(&e, "unknown phase", r, "ghost");
    let both = INPUTS_PLAN
        .replace("@AGENTS@", AGENTS)
        .replace("name: inputs", "name: both")
        .replace(
            "    inputs: [objective, audit.risk]",
            "    inputs: [objective, audit.risk]\n    handoff: [objective]",
        );
    let r = e.plan_save_raw("both", &both);
    chk_refused(&e, "inputs and handoff", r, "handoff");
    // None of them was saved.
    let names: Vec<String> = e
        .plan_list()
        .iter()
        .map(|p| p.s("name").to_owned())
        .collect();
    for n in ["fwd", "unk", "unkp", "both"] {
        assert!(!names.contains(&n.to_owned()), "{n} was saved: {names:?}");
    }
}

fn chk_refused(e: &Env, what: &str, r: Cli, needle: &str) {
    assert!(!r.ok, "{what}: the plan was saved\n{}", r.out);
    let all = format!("{}{}", r.out, r.err);
    assert!(
        all.contains(needle),
        "{what}: the refusal does not mention {needle:?}: {all}\n{}",
        e.diagnostics()
    );
}

// ------------------------------------------------------------------ human.when

const WHEN_PLAN: &str = r#"version: 1
name: whenplan
description: human.when conditions.
acceptance: none
kinds:
  audit: {description: An audit., produces: document, instructions: Audit.}
  last: {description: Last., produces: document, instructions: Last.}
@AGENTS@
phases:
  - id: audit
    kind: audit
    agent: security
    outputs:
      risk: {type: enum, values: [low, high, critical]}
      breaking: {type: bool}
      score: {type: int}
    check: {agent: checker, max_rounds: 4, on_no_accord: ask_human}
    human:
      approve: when
      when:
@WHEN@
  - {id: finish, kind: last, agent: writer}
"#;

fn when_plan(name: &str, conds: &str) -> String {
    WHEN_PLAN
        .replace("@AGENTS@", AGENTS)
        .replace("name: whenplan", &format!("name: {name}"))
        .replace("@WHEN@", conds)
}

fn approvals(e: &Env) -> Vec<Value> {
    e.questions(true)
        .into_iter()
        .filter(|q| q.s("escalation") == "phase_approval")
        .collect()
}

/// Runs the `when` plan with the audit's data and verdicts; returns the env
/// once the objective completed or is waiting for an approval.
fn run_when(
    name: &str,
    conds: &str,
    data: Value,
    verdicts: &[&str],
    difficulty: Option<&str>,
) -> Env {
    let mut sc = kv_scenario();
    sc.custom_data.insert("audit".into(), vec![data]);
    sc.custom_verdicts.insert(
        "audit".into(),
        verdicts.iter().map(|v| (*v).to_owned()).collect(),
    );
    let mut e = new_env(sc);
    e.plan_save(name, &when_plan(name, conds));
    e.start_plan("when", Some(name), difficulty, &[]);
    e.wait_until("completed or an approval is asked", LONG_WAIT, || {
        let ov = e.try_json(&["board", &e.obj, "overview"]);
        ov.is_some_and(|v| v.s("state") == "completed") || !approvals(&e).is_empty()
    });
    // Let anything that is about to start (the next phase) do so.
    std::thread::sleep(Duration::from_millis(600));
    e
}

fn asked(e: &Env) -> bool {
    !approvals(e).is_empty()
}

/// 3a. `human.when` triggers on an output value and not on another one;
///     `output` with several fields needs every field to match.
#[test]
fn human_when_output_value_triggers_only_when_every_field_matches() {
    let conds = "        - output: {risk: [high, critical], breaking: true}\n";
    // Matches both fields.
    let e = run_when(
        "w_out_yes",
        conds,
        json!({"risk": "critical", "breaking": true, "score": 1}),
        &[],
        None,
    );
    assert!(
        asked(&e),
        "approval expected when risk and breaking match\n{}",
        e.diagnostics()
    );
    let q = approvals(&e)[0].clone();
    assert!(q.s("subject_id").starts_with("audit:"), "{q}");
    assert!(
        e.trace_for("custom")
            .iter()
            .all(|t| !t.result.contains("phase=finish;")),
        "finish ran before the approval"
    );
    drop(e);
    // Only one field matches: no approval, the objective completes.
    let e = run_when(
        "w_out_no",
        conds,
        json!({"risk": "critical", "breaking": false, "score": 1}),
        &[],
        None,
    );
    e.wait_completed(LONG_WAIT);
    assert!(!asked(&e), "no approval expected when breaking is false");
    drop(e);
    let e = run_when(
        "w_out_no2",
        conds,
        json!({"risk": "low", "breaking": true, "score": 1}),
        &[],
        None,
    );
    e.wait_completed(LONG_WAIT);
    assert!(!asked(&e), "no approval expected when risk is low");
}

/// 3b. `human.when` on difficulty, `rounds_over` and `consulted`; none fires
///     when its condition is unmet.
#[test]
fn human_when_difficulty_rounds_and_consulted() {
    let d = json!({"risk": "low", "breaking": false, "score": 1});
    // difficulty: [large]
    let conds = "        - difficulty: [large]\n";
    let e = run_when("w_diff_yes", conds, d.clone(), &[], Some("large"));
    assert!(
        asked(&e),
        "approval expected at difficulty large\n{}",
        e.diagnostics()
    );
    drop(e);
    let e = run_when("w_diff_no", conds, d.clone(), &[], Some("small"));
    e.wait_completed(LONG_WAIT);
    assert!(!asked(&e), "no approval expected at difficulty small");
    drop(e);
    // rounds_over: 1 -> the check needed more than one round.
    let conds = "        - rounds_over: 1\n";
    let e = run_when(
        "w_rounds_yes",
        conds,
        d.clone(),
        &["challenge", "approve"],
        None,
    );
    assert!(
        asked(&e),
        "approval expected after 2 rounds\n{}",
        e.diagnostics()
    );
    drop(e);
    let e = run_when("w_rounds_no", conds, d.clone(), &["approve"], None);
    e.wait_completed(LONG_WAIT);
    assert!(!asked(&e), "no approval expected after 1 round");
    drop(e);
}

/// 3c. `consulted: true` triggers when the phase needed a consultation.
#[test]
fn human_when_consulted_triggers_after_a_consultation_only() {
    let conds = "        - consulted: true\n";
    // The audit phase may consult `scout` (an earlier phase).
    let plan = |name: &str| {
        when_plan(name, conds)
            .replace(
                "phases:\n  - id: audit",
                "phases:\n  - {id: scout, kind: last, agent: researcher}\n  - id: audit",
            )
            .replace(
                "    check: {agent: checker, max_rounds: 4, on_no_accord: ask_human}",
                "    check: {agent: checker, max_rounds: 4, on_no_accord: ask_human}\n    talk_to:\n      - {phase: scout, when: anytime, max: 2}",
            )
    };
    for (consults, want) in [(true, true), (false, false)] {
        let mut sc = kv_scenario();
        sc.custom_data.insert(
            "audit".into(),
            vec![json!({"risk": "low", "breaking": false, "score": 1})],
        );
        if consults {
            sc.consults.insert(
                "audit".into(),
                vec![accord_e2e::scenario::ConsultAsk {
                    phase: "scout".into(),
                    question: "What did you find?".into(),
                    ..Default::default()
                }],
            );
        }
        let mut e = new_env(sc);
        let name = if consults { "w_cons_yes" } else { "w_cons_no" };
        e.plan_save(name, &plan(name));
        e.start_plan("when", Some(name), None, &[]);
        e.wait_until("completed or approval", LONG_WAIT, || {
            e.try_json(&["board", &e.obj, "overview"])
                .is_some_and(|v| v.s("state") == "completed")
                || !approvals(&e).is_empty()
        });
        std::thread::sleep(Duration::from_millis(600));
        if !want {
            e.wait_completed(LONG_WAIT);
        }
        assert_eq!(asked(&e), want, "consults={consults}\n{}", e.diagnostics());
    }
}

/// 3d. `approve: always` asks every time, `approve: never` never (even with
///     matching conditions elsewhere); the approval binds to the exact
///     revision: a new revision after approval needs approval again.
#[test]
fn approve_always_never_and_the_approval_binds_to_the_exact_revision() {
    let d = json!({"risk": "low", "breaking": false, "score": 1});
    for (mode, want) in [("always", true), ("never", false)] {
        let mut sc = kv_scenario();
        sc.custom_data.insert("audit".into(), vec![d.clone()]);
        let mut e = new_env(sc);
        let body = when_plan("w_mode", "        - difficulty: [large]\n")
            .replace("approve: when", &format!("approve: {mode}"))
            .replace("      when:\n        - difficulty: [large]\n", "");
        let name = format!("w_mode_{mode}");
        let body = body.replace("name: w_mode", &format!("name: {name}"));
        e.plan_save(&name, &body);
        e.start_plan("mode", Some(&name), Some("large"), &[]);
        e.wait_until("completed or approval", LONG_WAIT, || {
            e.try_json(&["board", &e.obj, "overview"])
                .is_some_and(|v| v.s("state") == "completed")
                || !approvals(&e).is_empty()
        });
        std::thread::sleep(Duration::from_millis(600));
        if !want {
            e.wait_completed(LONG_WAIT);
        }
        assert_eq!(asked(&e), want, "approve: {mode}\n{}", e.diagnostics());
    }

    // Exact revision: approve the audit; the next phase's author then sends
    // the audit back with a blocking finding. The new revision asks again
    // and the first approval does not carry over.
    let mut sc = kv_scenario();
    sc.custom_data.insert("audit".into(), vec![d.clone()]);
    sc.raw_calls.push(probe(
        "reopen",
        "custom",
        "finish",
        "accord_report_finding",
        json!({"title": "Audit missed a threat",
               "detail": "The threat model leaves the new endpoint out.",
               "route": "interface", "severity": "blocking", "phase": "audit"}),
    ));
    let mut e = new_env(sc);
    let body = when_plan("w_rev", "        - difficulty: [large]\n");
    e.plan_save("w_rev", &body);
    e.start_plan("rev", Some("w_rev"), Some("large"), &[]);
    let q1 = e.wait_question(LONG_WAIT, |q| q.s("escalation") == "phase_approval");
    let subject1 = q1.s("subject_id").to_owned();
    e.answer(q1.s("id"), "approve", None);
    let q2 = e.wait_question(LONG_WAIT, |q| {
        q.s("escalation") == "phase_approval" && q.s("subject_id") != subject1
    });
    assert!(q2.s("subject_id").starts_with("audit:"), "{q2}");
    assert_ne!(
        q2.s("subject_id"),
        subject1,
        "the new revision must be asked about afresh"
    );
    let ov = e.overview();
    assert_ne!(
        ov.s("state"),
        "completed",
        "completed without approving the new revision\n{}",
        e.diagnostics()
    );
}

/// 1c. The plain built-in `standard` plan: the fields the service fills in
///     for implement tasks are right against the repository (branch exists
///     at head, head is a real commit, files are `git diff --name-only`).
#[test]
fn service_filled_fields_match_the_repository_in_a_plain_plan() {
    let mut e = new_env(kv_scenario());
    e.start_plan("plain", Some("full"), None, &[]);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    published_matches_git(&e, &mut s, false);
    // Integrate and verify publish theirs too.
    let ov = e.overview();
    let integ = &ov["published"]["integrate"];
    chk!(
        s,
        e.git_err(
            &e.repo,
            &["cat-file", "-e", &format!("{}^{{commit}}", integ.s("head"))]
        )
        .is_ok()
            && !integ.s("branch").is_empty()
            && integ["merged"].as_array().is_some_and(|a| !a.is_empty()),
        "integrate published: {integ}"
    );
    let ver = &ov["published"]["verify"]["criteria"];
    chk!(
        s,
        ver.as_object().is_some_and(|m| m.len() == 3
            && m.values().all(|c| c.s("result") == "pass"
                && c["exit_code"] == 0
                && !c.s("command").is_empty())),
        "verify published: {ver}"
    );
    s.finish(&e);
}

/// 1d. Fields the service fills in for the other built-in kinds are refused
///     when an agent submits them (research, integrate, verify).
#[test]
fn service_filled_fields_of_other_kinds_are_refused() {
    let mut sc = kv_scenario();
    sc.raw_calls.push(probe(
        "forge_brief",
        "research",
        "",
        "accord_submit_brief",
        json!({"summary": "s", "body": "b", "sources": [], "data": {"brief": {"summary": "x", "body": "y"}}}),
    ));
    sc.raw_calls.push(probe(
        "forge_integrate",
        "integrate",
        "",
        "accord_record_candidate",
        json!({"build_command": "true", "build_result": "pass",
               "data": {"branch": "forged", "head": "{head}", "merged": []}}),
    ));
    sc.raw_calls.push(probe(
        "forge_verify",
        "verify",
        "",
        "accord_complete_verification",
        json!({"summary": "done", "data": {"criteria": {}, "result": "pass", "exit_code": 0}}),
    ));
    let mut e = new_env(sc);
    e.start_plan("forge", Some("full"), None, &[]);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    for (job, name, paths) in [
        ("research", "forge_brief", &["data.brief"][..]),
        (
            "integrate",
            "forge_integrate",
            &["data.branch", "data.head", "data.merged"][..],
        ),
        (
            "verify",
            "forge_verify",
            &["data.result", "data.exit_code"][..],
        ),
    ] {
        let runs = e.trace_for(job);
        let r = runs.first().and_then(|t| raw(t, name));
        match r {
            Some(r) => {
                chk!(s, !r.ok && r.code == "validation", "{name}: {r:?}");
                for p in paths {
                    chk!(
                        s,
                        r.paths.iter().any(|x| x == p),
                        "{name}: path {p} in {:?}",
                        r.paths
                    );
                }
            }
            None => s.push(format!("{name}: no outcome")),
        }
    }
    chk!(
        s,
        e.overview().s("state") == "completed",
        "the objective completes after the refusals"
    );
    s.finish(&e);
}
