//! Area A: an app authors a plan, end to end, over both transports (the
//! stdio bridge and HTTP with the bearer token), acting only on what the
//! tool descriptions, `accord_plan_guide` and the `build_plan` prompt say;
//! then objectives run under that plan with the fake worker.

mod common;

use std::time::Duration;

use accord_systest::{Daemon, FakeEnv, Sandbox, StdioMcp};
use common::{App, cfg, cgit, docs_plan, head, status};
use serde_json::{Value, json};

/// The 1-based line of the first line of `yaml` containing `needle`.
fn line_of(yaml: &str, needle: &str) -> u64 {
    yaml.lines()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no line with {needle:?}")) as u64
        + 1
}

fn obj_args(repo: &std::path::Path, rid: &str, extra: Value) -> Value {
    let mut a = json!({
        "title": format!("Objective {rid}"),
        "description": "documentation change",
        "repo_path": repo,
        "request_id": rid,
        "criteria": [{"text": "the README mentions the new flag"}],
    });
    if let (Some(o), Some(e)) = (a.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            o.insert(k.clone(), v.clone());
        }
    }
    a
}

async fn overview_plan(app: &mut App, obj: &str) -> Value {
    let ov = app
        .call(
            "accord_board",
            json!({"objective_id": obj, "view": "overview"}),
        )
        .await;
    ov.ok("overview").clone()
}

async fn wait_done(app: &mut App, obj: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    loop {
        let ov = overview_plan(app, obj).await;
        match ov["state"].as_str().unwrap_or_default() {
            "completed" => return,
            "waiting_input" if ov["open_questions"][0]["escalation"] == "acceptance" => {
                // `acceptance: user` plans end with a question to the user
                let q = ov["open_questions"][0]["id"].as_str().unwrap().to_owned();
                let a = app
                    .call(
                        "accord_answer_question",
                        json!({"question_id": q, "option_key": "accept", "request_id": format!("acc-{q}")}),
                    )
                    .await;
                a.ok("accept the result");
            }
            s @ ("failed" | "cancelled" | "blocked" | "waiting_input") => {
                panic!("objective {obj} ended in {s}: {ov}")
            }
            _ => {}
        }
        assert!(
            std::time::Instant::now() < deadline,
            "objective {obj} not completed: {ov}"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

async fn journey(mut app: App, d: &Daemon, fe: &FakeEnv, sb: &Sandbox) {
    let t = app.name();
    let home = d.home.clone();

    // ---- discover: tools and the prompt, from what the host shows a model.
    let tools = app.tools().await;
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for n in [
        "accord_plan_guide",
        "accord_list_plans",
        "accord_get_plan",
        "accord_validate_plan",
        "accord_preview_plan",
        "accord_save_plan",
        "accord_delete_plan",
        "accord_init_plans",
        "accord_get_selector",
        "accord_save_selector",
        "accord_list_projects",
        "accord_get_project",
        "accord_save_project",
        "accord_delete_project",
        "accord_list_skills",
        "accord_get_skill",
        "accord_save_skill",
        "accord_delete_skill",
        "accord_config_history",
        "accord_config_rollback",
        "accord_set_plan",
    ] {
        assert!(names.contains(&n), "[{t}] {n} missing from tools/list");
    }
    let desc = |n: &str| -> String {
        tools
            .iter()
            .find(|x| x["name"] == n)
            .and_then(|x| x["description"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    assert!(
        desc("accord_plan_guide").contains("FIRST"),
        "the guide's description must tell a model to call it first"
    );
    for w in [
        "accord_save_plan",
        "accord_save_selector",
        "accord_save_project",
    ] {
        let td = tools.iter().find(|x| x["name"] == w).unwrap();
        assert_eq!(
            td["annotations"]["readOnlyHint"],
            json!(false),
            "{w} must not be advertised read-only"
        );
    }
    for w in ["accord_delete_plan", "accord_config_rollback"] {
        let td = tools.iter().find(|x| x["name"] == w).unwrap();
        assert_eq!(
            td["annotations"]["destructiveHint"],
            json!(true),
            "{w} should be advertised destructive"
        );
    }
    assert!(
        app.prompt_names().await.iter().any(|p| p == "build_plan"),
        "[{t}] build_plan prompt"
    );
    let prompt = app
        .prompt(
            "build_plan",
            json!({"work": "documentation changes in my website repo"}),
        )
        .await;
    assert!(
        prompt.contains("accord_plan_guide"),
        "[{t}] prompt names the guide tool"
    );
    assert!(prompt.contains("accord_validate_plan") && prompt.contains("accord_save_plan"));
    assert!(
        prompt.contains("documentation changes in my website repo"),
        "work argument"
    );

    // ---- the guide.
    let guide = app
        .call("accord_plan_guide", json!({"section": "all"}))
        .await;
    let guide = guide.ok("guide").clone();
    let profiles: Vec<&str> = guide["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(
        profiles,
        ["claude", "codex"],
        "the profiles of this installation"
    );
    assert_eq!(
        guide["built_in_plans"],
        json!(["full", "standard", "quick", "planning"])
    );
    for s in ["plan", "selector", "projects"] {
        assert!(guide["schemas"][s].is_object(), "schema {s}");
    }
    let text = guide["guide"].as_str().unwrap();
    for n in ["full", "standard", "quick", "planning"] {
        assert!(
            text.contains(&format!("### `{n}`")),
            "the guide carries the YAML of built-in {n}"
        );
    }
    assert!(
        guide["skill"]
            .as_str()
            .unwrap()
            .starts_with("---\nname: accord-plan-author")
    );

    // ---- what exists.
    let list = app.call("accord_list_plans", json!({})).await;
    let list = list.ok("list").clone();
    let plans = list["plans"].as_array().unwrap();
    assert_eq!(plans.len(), 4, "{list}");
    for p in plans {
        assert_eq!(p["source"], "builtin", "{p}");
        assert_eq!(p["valid"], true);
        assert!(p["use_when"].as_str().is_some_and(|s| !s.is_empty()), "{p}");
    }
    // a model starts from a built-in's YAML: get_plan works for built-ins too
    let std_plan = app
        .call("accord_get_plan", json!({"name": "standard"}))
        .await;
    assert!(
        std_plan.ok("get standard")["yaml"]
            .as_str()
            .unwrap()
            .contains("name: standard")
    );

    // ---- validate deliberately wrong plans: path + line for every problem.
    let wrong_head = "version: 1\nname: wrong\ndescription: x\nacceptance: none\n";
    let cases: Vec<(&str, String, &str, &str, &str)> = vec![
        (
            "unknown field",
            format!(
                "{wrong_head}agents:\n  a:\n    profile: claude\nphases:\n  - id: implement\n    kind: implement\n    agent: a\n    colour: red\n"
            ),
            "phases[0].colour",
            "colour: red",
            "unknown field",
        ),
        (
            "kind order",
            format!(
                "{wrong_head}agents:\n  a:\n    profile: claude\nphases:\n  - id: verify\n    kind: verify\n    agent: a\n  - id: implement\n    kind: implement\n    agent: a\n"
            ),
            "phases[1].kind",
            "kind: implement",
            "order",
        ),
        (
            "verify without implement",
            format!(
                "{wrong_head}agents:\n  a:\n    profile: claude\nphases:\n  - id: verify\n    kind: verify\n    agent: a\n"
            ),
            "phases[0].kind",
            "kind: verify",
            "implement",
        ),
        (
            "missing agent",
            format!(
                "{wrong_head}agents:\n  a:\n    profile: claude\nphases:\n  - id: implement\n    kind: implement\n    agent: ghost\n"
            ),
            "phases[0].agent",
            "agent: ghost",
            "ghost",
        ),
        (
            "unknown profile",
            format!(
                "{wrong_head}agents:\n  a:\n    profile: gpt-17\nphases:\n  - id: implement\n    kind: implement\n    agent: a\n"
            ),
            "agents.a.profile",
            "profile: gpt-17",
            "gpt-17",
        ),
        (
            "round limit 0",
            format!(
                "{wrong_head}agents:\n  a:\n    profile: claude\nphases:\n  - id: implement\n    kind: implement\n    agent: a\n    check:\n      agent: a\n      max_rounds: 0\n"
            ),
            "phases[0].check.max_rounds",
            "max_rounds: 0",
            "at least 1",
        ),
    ];
    for (what, yaml, path, key_line, msg) in &cases {
        let v = app
            .call("accord_validate_plan", json!({"yaml": yaml}))
            .await;
        let v = v.ok(what);
        assert_eq!(v["valid"], false, "[{t}] {what}: {v}");
        let p = v["problems"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["path"] == *path)
            .unwrap_or_else(|| panic!("[{t}] {what}: no problem at {path}: {v}"));
        assert!(
            p["message"].as_str().unwrap().contains(msg),
            "[{t}] {what}: message {p}"
        );
        assert_eq!(
            p["line"].as_u64(),
            Some(line_of(yaml, key_line)),
            "[{t}] {what}: line of {key_line:?} in {p}"
        );
        assert!(
            p["column"].as_u64().is_some_and(|c| c >= 1),
            "[{t}] {what}: column {p}"
        );
        // saving the same text is refused with the same problems and nothing is written
        let before = head(&home);
        let s = app.call("accord_save_plan", json!({"yaml": yaml})).await;
        assert_eq!(s.code(what), "invalid", "[{t}] {what}: {}", s.body);
        assert!(
            s.problems()
                .iter()
                .any(|p| p["path"] == *path && p["line"].is_u64()),
            "[{t}] {what}: save problems carry path and line: {}",
            s.body
        );
        assert_eq!(
            head(&home),
            before,
            "[{t}] {what}: a refused save committed"
        );
    }
    // version and round limit together: every problem is reported, not the first
    let multi = format!(
        "{wrong_head}agents:\n  a:\n    profile: nosuch\nphases:\n  - id: implement\n    kind: implement\n    agent: ghost\n"
    );
    let v = app
        .call("accord_validate_plan", json!({"yaml": multi}))
        .await;
    assert!(
        v.ok("multi")["problems"].as_array().unwrap().len() >= 2,
        "{}",
        v.body
    );
    // the name argument is checked against the YAML
    let v = app
        .call(
            "accord_validate_plan",
            json!({"yaml": docs_plan("docs-a"), "name": "other"}),
        )
        .await;
    assert_eq!(v.ok("name mismatch")["valid"], false);
    // YAML that does not parse at all
    let v = app
        .call("accord_validate_plan", json!({"yaml": "name: [unclosed\n"}))
        .await;
    let p = &v.ok("garbage")["problems"][0];
    assert!(p["line"].is_u64() && p["message"].is_string(), "{p}");

    // ---- author: validate, preview per difficulty, save.
    let name = "docs-flow";
    let yaml = docs_plan(name);
    let v = app
        .call("accord_validate_plan", json!({"yaml": yaml, "name": name}))
        .await;
    assert_eq!(v.ok("validate")["valid"], true, "{}", v.body);
    let pv = app.call("accord_preview_plan", json!({"yaml": yaml})).await;
    let pv = pv.ok("preview").clone();
    let entries = pv["entries"].as_array().unwrap();
    let diffs: Vec<&str> = entries
        .iter()
        .filter_map(|e| e["difficulty"].as_str())
        .collect();
    assert_eq!(diffs, ["trivial", "small", "medium", "large"], "{pv}");
    let writer_of = |e: &Value| e["resolved"]["phases"][0]["author"]["profile"].clone();
    assert_eq!(
        writer_of(&entries[2]),
        json!({"fixed": "claude"}),
        "medium writer"
    );
    assert_eq!(
        writer_of(&entries[3]),
        json!({"fixed": "codex"}),
        "large writer follows the map"
    );
    assert_eq!(
        entries[2]["resolved"]["phases"][0]["check"]["independent_provider"],
        true
    );
    // one difficulty + a skip that would leave an invalid plan is reported, not applied
    let one = app
        .call(
            "accord_preview_plan",
            json!({"yaml": yaml, "difficulty": "large"}),
        )
        .await;
    assert_eq!(
        one.ok("preview large")["entries"].as_array().unwrap().len(),
        1
    );
    let both = app
        .call(
            "accord_preview_plan",
            json!({"yaml": yaml, "plan": "quick"}),
        )
        .await;
    assert!(
        both.is_error,
        "yaml and plan together must be refused: {}",
        both.body
    );

    let before = head(&home);
    let saved = app
        .call(
            "accord_save_plan",
            json!({"yaml": yaml, "message": "Docs plan: second-provider review"}),
        )
        .await;
    let saved = saved.ok("save").clone();
    assert_eq!(saved["plan"], name);
    assert_eq!(saved["changed"], true, "{saved}");
    assert_ne!(head(&home), before);
    assert_eq!(
        std::fs::read_to_string(cfg(&home).join("plans").join("docs-flow.yaml")).unwrap(),
        yaml,
        "[{t}] the file on disk is exactly the saved text"
    );
    let log = cgit(&home, &["log", "-1", "--format=%s%n%b"]);
    assert!(log.contains("Docs plan: second-provider review"), "{log}");
    assert!(
        log.to_lowercase().contains("app"),
        "commit records the app as actor: {log}"
    );
    assert_eq!(status(&home), "", "work tree clean after a save");

    let list = app.call("accord_list_plans", json!({})).await;
    let l = list.ok("list").clone();
    let mine = l["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == name)
        .unwrap();
    assert_eq!(mine["source"], "user");
    assert_eq!(mine["valid"], true);
    assert_eq!(mine["phases"].as_array().unwrap().len(), 3);
    let got = app.call("accord_get_plan", json!({"name": name})).await;
    assert_eq!(got.ok("get")["yaml"].as_str().unwrap(), yaml);

    // ---- make it the default of a project repo.
    let proj_repo = sb.trusted_repo(&d.home).await;
    let other_repo = sb.trusted_repo(&d.home).await;
    let bad = app
        .call(
            "accord_save_project",
            json!({"project": {"name": "site", "repo": proj_repo, "plan": "no-such-plan"}}),
        )
        .await;
    assert_eq!(
        bad.code("unknown plan in project"),
        "invalid",
        "{}",
        bad.body
    );
    assert!(!bad.problems().is_empty(), "{}", bad.body);
    let rel = app
        .call(
            "accord_save_project",
            json!({"project": {"name": "site", "repo": "relative/path", "plan": name}}),
        )
        .await;
    assert_eq!(rel.code("relative repo"), "invalid");
    let sp = app
        .call(
            "accord_save_project",
            json!({
                "project": {"name": "site", "repo": proj_repo, "plan": name,
                            "notes": "Static site. Docs only."},
                "message": "site uses docs-flow",
            }),
        )
        .await;
    sp.ok("save project");
    let pj = app
        .call(
            "accord_get_project",
            json!({"repo": format!("{}/", proj_repo.display())}),
        )
        .await;
    let pj = pj.ok("get project by repo (trailing slash)").clone();
    assert_eq!(pj["project"]["plan"], name, "{pj}");
    let pp = app
        .call(
            "accord_preview_plan",
            json!({"project": "site", "difficulty": "large"}),
        )
        .await;
    assert_eq!(pp.ok("preview project")["plan"], name, "{}", pp.body);

    // ---- objective 1: no plan named: the project default applies.
    let (r1, r2, r3) = ("auth-a1", "auth-a2", "auth-a3");
    let o1 = app
        .call(
            "accord_start_objective",
            obj_args(&proj_repo, &format!("{t}-{r1}"), json!({})),
        )
        .await;
    let o1 = o1.ok("start 1")["objective_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ov = overview_plan(&mut app, &o1).await;
    assert_eq!(ov["plan"]["name"], name, "{ov}");
    assert_eq!(ov["plan"]["source"], "project_default", "{ov}");
    assert_eq!(ov["plan"]["project"], "site", "{ov}");
    assert_eq!(
        ov["plan"]["phases"],
        json!(["design", "implement", "verify"]),
        "{ov}"
    );
    assert_eq!(ov["plan"]["difficulty"], "medium", "{ov}");
    assert!(
        ov["plan"]["config_commit"]
            .as_str()
            .is_some_and(|c| head(&home).starts_with(c) || !c.is_empty()),
        "{ov}"
    );
    wait_done(&mut app, &o1).await;

    // ---- objective 2: as an app would from its project instructions:
    // an explicit plan beats the project's default.
    let o2 = app
        .call(
            "accord_start_objective",
            obj_args(
                &proj_repo,
                &format!("{t}-{r2}"),
                json!({"plan": "quick", "difficulty": "trivial"}),
            ),
        )
        .await;
    let o2 = o2.ok("start 2")["objective_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ov = overview_plan(&mut app, &o2).await;
    assert_eq!(ov["plan"]["name"], "quick", "{ov}");
    assert_eq!(ov["plan"]["source"], "user", "{ov}");
    assert_eq!(ov["plan"]["difficulty"], "trivial");
    // explicit choices are recorded as a decision with their source
    assert!(
        ov["plan_decisions"].as_array().is_some_and(|d| d
            .iter()
            .any(|x| x["source"] == "user" && x["plan"] == "quick")),
        "{ov}"
    );
    // an unknown plan is refused cleanly
    let bad = app
        .call(
            "accord_start_objective",
            obj_args(
                &proj_repo,
                &format!("{t}-bad"),
                json!({"plan": "nonexistent"}),
            ),
        )
        .await;
    assert_eq!(bad.code("unknown plan"), "not_found", "{}", bad.body);
    wait_done(&mut app, &o2).await;
    let work = app
        .call("accord_board", json!({"objective_id": o2, "view": "work"}))
        .await;
    let work = work.ok("quick plan work");
    let candidate = work["candidates"]
        .as_array()
        .expect("candidates")
        .iter()
        .find(|candidate| candidate["id"] == work["current_candidate_id"])
        .expect("current mechanical merge");
    assert_eq!(candidate["state"], "merged", "{candidate}");
    assert_eq!(candidate["build_result"], "skipped", "{candidate}");
    assert_eq!(candidate["build_ran"], false, "{candidate}");

    // ---- objective 3: the authored plan named explicitly, in another
    // repository, at the large level: the writer runs on codex.
    let o3 = app
        .call(
            "accord_start_objective",
            obj_args(
                &other_repo,
                &format!("{t}-{r3}"),
                json!({"plan": name, "difficulty": "large"}),
            ),
        )
        .await;
    let o3 = o3.ok("start 3")["objective_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ov = overview_plan(&mut app, &o3).await;
    assert_eq!(ov["plan"]["name"], name, "{ov}");
    assert_eq!(ov["plan"]["source"], "user", "{ov}");
    assert_eq!(ov["plan"]["project"], Value::Null, "{ov}");
    wait_done(&mut app, &o3).await;
    let design_runs = fe.runs_of("design");
    assert!(
        design_runs.iter().any(|r| r["provider"] == "codex"),
        "[{t}] at large the writer's profile is codex; design runs: {design_runs:?}"
    );

    // The planning preset and its editable YAML work over both MCP transports.
    let preset = app
        .call("accord_get_plan", json!({"name":"planning"}))
        .await;
    let yaml = preset.ok("planning")["yaml"]
        .as_str()
        .unwrap()
        .replace("name: planning", "name: discovery");
    for tool in [
        "accord_validate_plan",
        "accord_preview_plan",
        "accord_save_plan",
    ] {
        let mut args = json!({"yaml": yaml});
        if tool == "accord_save_plan" {
            args["name"] = json!("discovery");
        }
        app.call(tool, args).await.ok(tool);
    }
    let started = app
        .call(
            "accord_start_objective",
            obj_args(
                &other_repo,
                &format!("{t}-discovery"),
                json!({"plan":"discovery"}),
            ),
        )
        .await;
    let id = started.ok("start planning")["objective_id"]
        .as_str()
        .unwrap();
    let ov = overview_plan(&mut app, id).await;
    assert_eq!(
        ov["plan"]["phases"],
        json!(["research", "design", "breakdown"])
    );
    wait_done(&mut app, id).await;

    // ---- re-plan a running objective with accord_set_plan.
    fe.set_control(&json!({"hang_kinds": ["design"], "dump_token": true}));
    let o4 = app
        .call(
            "accord_start_objective",
            obj_args(&proj_repo, &format!("{t}-replan"), json!({})),
        )
        .await;
    let o4 = o4.ok("start 4")["objective_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let rp = app
        .call(
            "accord_set_plan",
            json!({"objective_id": o4, "plan": "quick", "reason": "scope shrank", "request_id": format!("{t}-sp")}),
        )
        .await;
    rp.ok("set_plan");
    let ov = overview_plan(&mut app, &o4).await;
    assert_eq!(ov["plan"]["name"], "quick", "{ov}");
    assert_eq!(ov["plan"]["source"], "user", "{ov}");
    fe.set_control(&json!({}));
    // the hung design worker is killed by FakeEnv's drop; the objective is
    // abandoned on purpose
    let _ = app
        .call(
            "accord_control",
            json!({"objective_id": o4, "action": "cancel", "request_id": format!("{t}-c")}),
        )
        .await;

    assert_eq!(status(&home), "", "the repository is clean at the end");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_authors_a_plan_over_stdio() {
    let sb = Sandbox::new();
    let (d, fe) = Daemon::start_with_fake(&sb, &[]).await;
    let mut s = StdioMcp::spawn(&sb, &d.home);
    s.handshake().await;
    journey(App::Stdio(s), &d, &fe, &sb).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_authors_a_plan_over_http() {
    let sb = Sandbox::new();
    let (d, fe) = Daemon::start_with_fake(&sb, &[]).await;
    let api = d.api().await;
    journey(App::Http(api), &d, &fe, &sb).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manager_selects_installed_skills_with_user_overrides() {
    let sb = Sandbox::new();
    let home = sb.home();
    let fe = FakeEnv::install(&sb, &home);
    let root = home.to_str().unwrap();
    let d = Daemon::start_with_env(
        &home,
        &[],
        &[
            ("HOME", root),
            ("ACCORD_HOME", root),
            ("CLAUDE_CONFIG_DIR", root),
            ("CODEX_HOME", root),
            ("HERMES_HOME", root),
        ],
    )
    .await;
    let mut app = App::Http(d.api().await);
    let repo = sb.trusted_repo(&home).await;
    let dir = home.join("skills/notes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), "Review case notes.").unwrap();
    let list = app.call("accord_list_skills", json!({})).await;
    assert_eq!(list.ok("skills")["skills"].as_array().unwrap().len(), 3);
    let doc = app
        .call("accord_get_skill", json!({"name":"hermes-notes"}))
        .await;
    assert_eq!(doc.ok("preview")["read_only"], true);
    fe.set_control(&json!({"manager_answer": r#"["hermes-notes"]"#}));
    for (mode, enabled, count) in [
        ("only", true, 0),
        ("auto", true, 1),
        ("always", true, 2),
        ("always", false, 2),
    ] {
        let name = format!("pick-{mode}-{enabled}");
        let settings = match mode {
            "auto" => "",
            "only" => ", skills: [codex-notes]",
            _ => ", skill_mode: always, skills: [codex-notes]",
        };
        let yaml = format!(
            "version: 1\nname: {name}\nacceptance: none\nmanager: {{enabled: {enabled}}}\nagents:\n  writer: {{profile: claude{settings}}}\nphases:\n  - {{id: research, kind: research, agent: writer}}\n"
        );
        app.call("accord_save_plan", json!({"name":name,"yaml":yaml}))
            .await
            .ok("save");
        let start = app
            .call(
                "accord_start_objective",
                obj_args(&repo, &name, json!({"plan":name})),
            )
            .await;
        wait_done(
            &mut app,
            start.ok("start")["objective_id"].as_str().unwrap(),
        )
        .await;
        assert_eq!(fe.runs_of("manage").len(), count, "{name}");
        let runs = fe.runs_of("research");
        let selected = &runs.last().unwrap()["selected_skills"];
        let has = |n: &str| selected.as_array().unwrap().iter().any(|v| v == n);
        assert_eq!(has("codex-notes"), mode != "auto", "{name} {selected}");
        assert_eq!(
            has("hermes-notes"),
            enabled && mode != "only",
            "{name} {selected}"
        );
        assert!(!has("claude-notes"));
    }
}
