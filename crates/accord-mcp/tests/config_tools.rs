//! The plan-authoring tools and the `build_plan` prompt over a real
//! configuration repository (in the engine's temp data directory) and real
//! HTTP.

mod engine_env;

use std::collections::BTreeSet;

use accord_mcp::Client;
use accord_mcp::codes;
use accord_mcp::tools::{CONFIG_TOOLS, PLAN_AUTHOR_SKILL};
use engine_env::Env;
use serde_json::{Value, json};

const DOCS_PLAN: &str = "version: 1
name: docs
description: One writer, the user accepts.
use_when: Documentation-only changes.
acceptance: user
agents:
  writer:
    profile: claude
  editor:
    profile: [claude, codex]
phases:
  - id: write
    kind: implement
    agent: writer
    check:
      agent: editor
      max_rounds: 2
      on_no_accord: accept
";

async fn ok(c: &Client, tool: &str, args: Value) -> Value {
    match c.call(tool, args).await {
        Ok(v) => v,
        Err(e) => panic!("{tool} failed: {e:?}"),
    }
}

async fn err(c: &Client, tool: &str, args: Value) -> accord_mcp::ToolError {
    match c.call(tool, args).await {
        Ok(v) => panic!("{tool} unexpectedly succeeded: {v}"),
        Err(e) => e,
    }
}

async fn tool_names(c: &Client) -> BTreeSet<String> {
    c.list_tools()
        .await
        .expect("list tools")
        .into_iter()
        .map(|t| t.name)
        .collect()
}

/// A running worker attempt's client.
async fn worker(env: &Env, user: &Client) -> Client {
    let obj = env.start(user).await;
    let job = env.queued(&obj).into_iter().next().expect("a queued job");
    let claimed = env.claim(&job.id);
    env.client(&claimed.token).await
}

#[tokio::test(flavor = "multi_thread")]
async fn user_only_tools_and_prompt() {
    let env = Env::with_config().await;
    let user = env.user().await;
    let names = tool_names(&user).await;
    for t in CONFIG_TOOLS {
        assert!(names.contains(*t), "user lacks {t}");
    }
    assert!(names.contains("accord_set_plan"));

    // Descriptions and schemas a model can act on.
    let defs = user.list_tools().await.expect("tools");
    let save = defs
        .iter()
        .find(|d| d.name == "accord_save_plan")
        .expect("save");
    assert!(save.description.contains("accord_plan_guide"));
    assert!(save.description.contains("accord_validate_plan"));
    assert!(save.description.contains("accord_preview_plan"));
    assert_eq!(save.input_schema["required"], json!(["yaml"]));
    let guide = defs
        .iter()
        .find(|d| d.name == "accord_plan_guide")
        .expect("guide");
    assert!(guide.read_only);

    // The prompt.
    let prompts = user.list_prompts().await.expect("prompts");
    assert_eq!(
        prompts.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["build_plan"]
    );
    let text = user
        .get_prompt("build_plan", json!({"work": "docs in my website"}))
        .await
        .expect("get prompt");
    assert!(text.starts_with(PLAN_AUTHOR_SKILL.trim_end()), "{text}");
    assert!(text.contains("accord_plan_guide"));
    assert!(text.ends_with("The user wants a plan for: docs in my website"));
    let e = user
        .get_prompt("nope", json!({}))
        .await
        .expect_err("unknown prompt");
    assert_eq!(e.code, codes::UNKNOWN_TOOL);

    // A worker sees none of it and cannot call any of it.
    let w = worker(&env, &user).await;
    let wnames = tool_names(&w).await;
    assert!(!wnames.is_empty());
    for t in CONFIG_TOOLS {
        assert!(!wnames.contains(*t), "worker sees {t}");
        let e = err(&w, t, json!({})).await;
        assert_eq!(e.code, codes::UNKNOWN_TOOL, "{t}: {e:?}");
    }
    assert!(w.list_prompts().await.expect("prompts").is_empty());
    let e = w
        .get_prompt("build_plan", json!({}))
        .await
        .expect_err("worker prompt");
    assert_eq!(e.code, codes::UNKNOWN_TOOL);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_repository_no_config_tools() {
    let env = Env::new().await;
    let user = env.user().await;
    let names = tool_names(&user).await;
    assert!(CONFIG_TOOLS.iter().all(|t| !names.contains(*t)));
    assert!(user.list_prompts().await.unwrap_or_default().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn plans_validate_preview_save_delete() {
    let env = Env::with_config().await;
    let u = env.user().await;

    let g = ok(&u, "accord_plan_guide", json!({"section": "all"})).await;
    assert!(
        g["skill"]
            .as_str()
            .is_some_and(|s| s.contains("accord_save_plan"))
    );
    assert!(g["guide"].as_str().is_some_and(|s| s.contains("```yaml")));
    assert_eq!(g["schemas"]["plan"]["type"], "object");
    let profiles: Vec<&str> = g["profiles"]
        .as_array()
        .expect("profiles")
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert!(profiles.contains(&"claude"));

    let l = ok(&u, "accord_list_plans", json!({})).await;
    let names: Vec<&str> = l["plans"]
        .as_array()
        .expect("plans")
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(names, ["full", "planning", "quick", "standard"]);
    let full = ok(&u, "accord_get_plan", json!({"name": "full"})).await;
    assert_eq!(full["source"], "builtin");
    assert!(
        full["yaml"]
            .as_str()
            .is_some_and(|y| y.contains("name: full"))
    );

    // Invalid: structured problems with path, line and column.
    let bad = DOCS_PLAN.replace("max_rounds: 2", "max_rounds: 0");
    let v = ok(&u, "accord_validate_plan", json!({"yaml": bad})).await;
    assert_eq!(v["valid"], false);
    let p = &v["problems"][0];
    assert_eq!(p["path"], "phases[0].check.max_rounds");
    assert_eq!(p["line"], 17);
    assert!(p["column"].as_u64().is_some());
    let e = err(&u, "accord_save_plan", json!({"yaml": bad})).await;
    assert_eq!(e.code, "invalid");
    let d = e.details.expect("details");
    assert_eq!(d["problems"][0]["path"], "phases[0].check.max_rounds");
    assert_eq!(d["problems"][0]["line"], 17);
    assert!(e.message.contains("nothing was saved"));
    // Unknown profile, parse error.
    let e = err(
        &u,
        "accord_save_plan",
        json!({"yaml": DOCS_PLAN.replace("profile: claude", "profile: nope")}),
    )
    .await;
    assert!(
        e.details.expect("d")["problems"][0]["path"]
            .as_str()
            .is_some_and(|p| p.starts_with("agents.writer.profile"))
    );
    let v = ok(
        &u,
        "accord_validate_plan",
        json!({"yaml": "version: [1,\n"}),
    )
    .await;
    assert_eq!(v["valid"], false);
    assert!(v["problems"][0]["line"].as_u64().is_some());

    let v = ok(&u, "accord_validate_plan", json!({"yaml": DOCS_PLAN})).await;
    assert_eq!(v["valid"], true, "{v}");

    // Preview unsaved YAML, then the saved plan at one difficulty.
    let pv = ok(&u, "accord_preview_plan", json!({"yaml": DOCS_PLAN})).await;
    assert_eq!(pv["plan"], "docs");
    assert_eq!(pv["entries"].as_array().map(Vec::len), Some(4));
    assert_eq!(
        pv["entries"][0]["resolved"]["phases"][0]["author"]["profile"]["fixed"],
        "claude"
    );
    let e = err(
        &u,
        "accord_preview_plan",
        json!({"yaml": DOCS_PLAN, "plan": "full"}),
    )
    .await;
    assert_eq!(e.code, "invalid_arguments");

    let s = ok(
        &u,
        "accord_save_plan",
        json!({"yaml": DOCS_PLAN, "message": "Docs plan for the website"}),
    )
    .await;
    assert_eq!(s["changed"], true);
    assert_eq!(s["plan"], "docs");
    assert_eq!(s["files"], json!(["plans/docs.yaml"]));
    let commit = s["commit"].as_str().expect("commit").to_owned();

    let pv = ok(
        &u,
        "accord_preview_plan",
        json!({"plan": "full", "difficulty": "large", "skip_phases": ["research"]}),
    )
    .await;
    let entries = pv["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["difficulty"], "large");
    assert_eq!(entries[0]["resolved"]["skipped"], json!(["research"]));

    // A project naming the plan blocks its deletion (referrers).
    let repo = env.repo.clone();
    ok(
        &u,
        "accord_save_project",
        json!({"project": {"name": "site", "repo": repo, "plan": "docs", "notes": "docs only"}}),
    )
    .await;
    let e = err(&u, "accord_delete_plan", json!({"name": "docs"})).await;
    assert_eq!(e.code, "invalid");
    assert_eq!(
        e.details.expect("details")["referrers"],
        json!(["projects.yaml (project site)"])
    );
    let pv = ok(&u, "accord_preview_plan", json!({"project": "site"})).await;
    assert_eq!(pv["plan"], "docs");
    assert_eq!(pv["entries"][0]["resolved"]["project"], "site");

    // Built-ins cannot be deleted.
    let e = err(&u, "accord_delete_plan", json!({"name": "full"})).await;
    assert_eq!(e.code, "invalid");

    // History: the save is there with actor app and the message.
    let h = ok(
        &u,
        "accord_config_history",
        json!({"file": "plans/docs.yaml", "diff_commit": commit}),
    )
    .await;
    let c0 = &h["commits"][0];
    assert_eq!(c0["id"], commit.as_str());
    assert_eq!(c0["actor"], "app");
    assert!(
        c0["message"]
            .as_str()
            .is_some_and(|m| m.contains("Docs plan for the website"))
    );
    assert!(
        h["diff"]["diff"]
            .as_str()
            .is_some_and(|d| d.contains("+name: docs"))
    );

    // Init (as the CLI): overrides for the built-ins, actor cli.
    let i = ok(&u, "accord_init_plans", json!({"via": "cli"})).await;
    assert_eq!(i["files"].as_array().map(Vec::len), Some(5));
    let h = ok(&u, "accord_config_history", json!({"limit": 1})).await;
    assert_eq!(h["commits"][0]["actor"], "cli");
    assert_eq!(h["commits"].as_array().map(Vec::len), Some(1));
}

#[tokio::test(flavor = "multi_thread")]
async fn selector_projects_skills_history_rollback() {
    let env = Env::with_config().await;
    let u = env.user().await;

    let s = ok(&u, "accord_get_selector", json!({})).await;
    assert_eq!(s["exists"], false);
    let e = err(
        &u,
        "accord_save_selector",
        json!({"yaml": "version: 1\nmode: agent\ndefault_plan: nope\n"}),
    )
    .await;
    assert_eq!(e.code, "invalid");
    assert_eq!(e.details.expect("d")["problems"][0]["path"], "default_plan");
    let sel = "version: 1\nmode: fixed\ndefault_plan: standard\ndefault_difficulty: small\n";
    let saved = ok(
        &u,
        "accord_save_selector",
        json!({"yaml": sel, "via": "cli"}),
    )
    .await;
    let first = saved["commit"].as_str().expect("commit").to_owned();
    let s = ok(&u, "accord_get_selector", json!({})).await;
    assert_eq!(s["exists"], true);
    assert_eq!(s["yaml"], sel);

    // Projects: by name and by (unnormalised) repository path.
    let repo = env.repo.clone();
    ok(
        &u,
        "accord_save_project",
        json!({"project": {"name": "app", "repo": repo, "selector": {"mode": "agent", "rules": {"trivial": {"plan": "quick"}}}}}),
    )
    .await;
    let l = ok(&u, "accord_list_projects", json!({})).await;
    assert_eq!(l["projects"][0]["name"], "app");
    assert_eq!(l["valid"], true);
    let g = ok(&u, "accord_get_project", json!({"name": "app"})).await;
    assert_eq!(g["project"]["selector"]["mode"], "agent");
    let g = ok(
        &u,
        "accord_get_project",
        json!({"repo": format!("{repo}/./")}),
    )
    .await;
    assert_eq!(g["project"]["name"], "app");
    let e = err(&u, "accord_get_project", json!({"repo": "/nowhere"})).await;
    assert_eq!(e.code, "not_found");
    let e = err(&u, "accord_get_project", json!({})).await;
    assert_eq!(e.code, "invalid_arguments");
    let e = err(
        &u,
        "accord_save_project",
        json!({"project": {"name": "rel", "repo": "relative/path"}}),
    )
    .await;
    assert_eq!(e.code, "invalid");
    let e = err(
        &u,
        "accord_save_project",
        json!({"project": {"name": "x", "repo": "/x", "difficulty": "large"}}),
    )
    .await;
    assert_eq!(e.code, "invalid_arguments");

    // Skills: a plan using one guards its deletion.
    ok(
        &u,
        "accord_save_skill",
        json!({"name": "house-style", "content": "---\nname: house-style\ndescription: Our style.\n---\n\nBe brief.\n"}),
    )
    .await;
    let l = ok(&u, "accord_list_skills", json!({})).await;
    assert_eq!(l["skills"][0]["description"], "Our style.");
    let plan = DOCS_PLAN.replace(
        "    profile: claude\n",
        "    profile: claude\n    skills: [house-style]\n",
    );
    ok(&u, "accord_save_plan", json!({"yaml": plan})).await;
    let sk = ok(&u, "accord_get_skill", json!({"name": "house-style"})).await;
    assert_eq!(sk["referenced_by"], json!(["plans/docs.yaml"]));
    let e = err(&u, "accord_delete_skill", json!({"name": "house-style"})).await;
    assert_eq!(
        e.details.expect("d")["referrers"],
        json!(["plans/docs.yaml"])
    );
    ok(&u, "accord_delete_plan", json!({"name": "docs"})).await;
    ok(&u, "accord_delete_skill", json!({"name": "house-style"})).await;
    ok(&u, "accord_delete_project", json!({"name": "app"})).await;
    let e = err(&u, "accord_delete_project", json!({"name": "app"})).await;
    assert_eq!(e.code, "not_found");

    // Roll selector.yaml back to before it existed, then forward again.
    let h = ok(
        &u,
        "accord_config_history",
        json!({"file": "selector.yaml"}),
    )
    .await;
    assert_eq!(h["commits"][0]["id"], first.as_str());
    assert_eq!(h["commits"][0]["actor"], "cli");
    let all = ok(&u, "accord_config_history", json!({"limit": 200})).await;
    let initial = all["commits"]
        .as_array()
        .and_then(|a| a.last())
        .and_then(|c| c["id"].as_str())
        .expect("initial")
        .to_owned();
    let r = ok(
        &u,
        "accord_config_rollback",
        json!({"commit": initial, "file": "selector.yaml", "message": "back to default"}),
    )
    .await;
    assert_eq!(r["changed"], true);
    assert_eq!(r["files"], json!(["selector.yaml"]));
    assert_eq!(
        ok(&u, "accord_get_selector", json!({})).await["exists"],
        false
    );
    ok(
        &u,
        "accord_config_rollback",
        json!({"commit": &first[..8], "file": "selector.yaml"}),
    )
    .await;
    assert_eq!(ok(&u, "accord_get_selector", json!({})).await["yaml"], sel);
    let e = err(&u, "accord_config_rollback", json!({"commit": "HEAD~1"})).await;
    assert_eq!(e.code, "invalid");
    let e = err(&u, "accord_config_rollback", json!({"commit": "deadbeef"})).await;
    assert_eq!(e.code, "not_found");

    // Outside edits are committed before the next read and show in history.
    std::fs::create_dir_all(env.dir.path().join("config/plans")).expect("mkdir");
    std::fs::write(
        env.dir.path().join("config/plans/hand.yaml"),
        "version: 1\nname: hand\n",
    )
    .expect("write");
    let l = ok(&u, "accord_list_plans", json!({})).await;
    let hand = l["plans"]
        .as_array()
        .and_then(|a| a.iter().find(|p| p["name"] == "hand"))
        .expect("hand plan listed")
        .clone();
    assert_eq!(hand["valid"], false);
    let h = ok(&u, "accord_config_history", json!({"limit": 1})).await;
    assert_eq!(h["commits"][0]["outside_edit"], true);
}

const KINDS_PLAN: &str = "version: 1
name: secure
description: Design, a checked threat model, implementation and user docs.
acceptance: user
kinds:
  threat-model:
    description: Threat model for the change.
    produces: document
    instructions: List assets, entry points and trust boundaries.
    check_instructions: Reject if a trust boundary has no threat listed.
    network: true
  docs:
    description: User docs.
    produces: changes
    instructions: Update README.
agents:
  architect:
    profile: claude
  security:
    profile: codex
  implementer:
    profile: claude
  writer:
    profile: claude
phases:
  - id: design
    kind: design
    agent: architect
  - id: threats
    kind: threat-model
    agent: security
    check:
      agent: architect
    human:
      approve: true
  - id: implement
    kind: implement
    agent: implementer
    handoff: [task, threats]
  - id: docs
    kind: docs
    agent: writer
";

#[tokio::test(flavor = "multi_thread")]
async fn custom_kinds_validate_preview_and_save() {
    let env = Env::with_config().await;
    let u = env.user().await;

    let v = ok(&u, "accord_validate_plan", json!({"yaml": KINDS_PLAN})).await;
    assert_eq!(v["valid"], true, "{v}");

    // An undefined kind, a kind named like a built-in, a missing
    // instruction and a changes phase after verify are located problems.
    let bad = KINDS_PLAN.replace(
        "kind: threat-model\n    agent",
        "kind: threat-modle\n    agent",
    );
    let v = ok(&u, "accord_validate_plan", json!({"yaml": bad})).await;
    assert_eq!(v["valid"], false);
    assert_eq!(v["problems"][0]["path"], "phases[1].kind", "{v}");
    assert!(v["problems"][0]["line"].as_u64().is_some(), "{v}");
    let bad = KINDS_PLAN.replace("  docs:\n    description", "  verify:\n    description");
    let v = ok(&u, "accord_validate_plan", json!({"yaml": bad})).await;
    assert_eq!(v["valid"], false);
    assert!(
        v["problems"]
            .as_array()
            .expect("problems")
            .iter()
            .any(|p| p["path"]
                .as_str()
                .is_some_and(|s| s.starts_with("kinds.verify"))),
        "{v}"
    );
    let bad = KINDS_PLAN.replace("    instructions: Update README.\n", "");
    let v = ok(&u, "accord_validate_plan", json!({"yaml": bad})).await;
    assert_eq!(v["valid"], false);
    assert!(
        v["problems"]
            .as_array()
            .expect("problems")
            .iter()
            .any(|p| p["path"] == "kinds.docs.instructions"),
        "{v}"
    );

    // The preview shows the custom phases with their kind definitions.
    let pv = ok(&u, "accord_preview_plan", json!({"yaml": KINDS_PLAN})).await;
    assert_eq!(pv["plan"], "secure");
    let phases = &pv["entries"][0]["resolved"]["phases"];
    assert_eq!(phases[1]["id"], "threats", "{pv}");
    assert_eq!(phases[1]["kind"], "threat-model");
    assert_eq!(phases[1]["custom"]["produces"], "document");
    assert_eq!(phases[1]["custom"]["network"], true);
    assert_eq!(phases[1]["check"]["agent"]["name"], "architect", "{pv}");
    assert_eq!(phases[1]["human_approve"], true);
    assert_eq!(phases[2]["handoff"], json!(["task", "threats"]));
    assert_eq!(phases[3]["custom"]["produces"], "changes");

    // Saved like any plan; the stored YAML keeps the kinds.
    let s = ok(
        &u,
        "accord_save_plan",
        json!({"yaml": KINDS_PLAN, "message": "Secure plan with custom kinds"}),
    )
    .await;
    assert_eq!(s["changed"], true);
    let got = ok(&u, "accord_get_plan", json!({"name": "secure"})).await;
    assert!(
        got["yaml"]
            .as_str()
            .is_some_and(|y| y.contains("produces: document")),
        "{got}"
    );
}

const TYPED_PLAN: &str = "\
version: 1
name: typed
description: Typed data between phases.
acceptance: evidence
agents:
  architect:
    profile: claude
  implementer:
    profile: claude
  reviewer:
    profile: codex
  tester:
    profile: codex
phases:
  - id: research
    kind: research
    agent: architect
    optional: true
  - id: design
    kind: design
    agent: architect
    outputs:
      risk: {type: enum, values: [low, high]}
    human:
      approve: when
      when:
        - output: {risk: high}
  - id: implement
    kind: implement
    agent: implementer
    inputs: [objective, design.risk]
    talk_to:
      - {phase: design, when: anytime, max: 3}
    check:
      agent: reviewer
      on_no_accord: [{consult: research}, {consult: design}, {consult: manager}, fail]
  - id: verify
    kind: verify
    agent: tester
    on_no_accord: [{consult: design}, ask_human]
manager:
  can: [rule_disputes, {approve_phases: [design]}]
";

#[tokio::test(flavor = "multi_thread")]
async fn preview_shows_typed_data_talk_to_chains_and_manager() {
    let env = Env::with_config().await;
    let u = env.user().await;
    let v = ok(&u, "accord_validate_plan", json!({"yaml": TYPED_PLAN})).await;
    assert_eq!(v["valid"], true, "{v}");

    let pv = ok(
        &u,
        "accord_preview_plan",
        json!({"yaml": TYPED_PLAN, "skip_phases": ["research"], "difficulty": "medium"}),
    )
    .await;
    let entry = &pv["entries"][0];
    let resolved = &entry["resolved"];
    // The chain as the objective would run it: research was skipped.
    assert_eq!(
        entry["effective_no_accord"]["implement"]["check"],
        json!([{"consult": "design"}, {"consult": "manager"}, "fail"]),
        "{entry}"
    );
    assert_eq!(
        entry["effective_no_accord"]["verify"]["corrections"],
        json!([{"consult": "design"}, "ask_human"]),
        "{entry}"
    );
    let phases = resolved["phases"].as_array().expect("phases");
    let design = phases.iter().find(|p| p["id"] == "design").expect("design");
    let implement = phases
        .iter()
        .find(|p| p["id"] == "implement")
        .expect("implement");
    assert_eq!(
        design["outputs"]["declared"]["risk"]["type"], "enum",
        "{design}"
    );
    // The resolved plan stores the inputs as `handoff`.
    assert_eq!(
        implement["handoff"],
        json!(["objective", "design.risk"]),
        "{implement}"
    );
    assert_eq!(
        implement["talk_to"][0]["target"]["phase"], "design",
        "{implement}"
    );
    assert_eq!(design["human"]["approve"], "when", "{design}");
    assert!(
        resolved["manager"]["can"]
            .to_string()
            .contains("rule_disputes"),
        "{resolved}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn verified_credentials_are_distinct_on_the_same_channel() {
    let env = Env::with_config().await;
    let owner = env.user().await;
    let a = accord_core::client_token::issue(env.dir.path(), "owner").unwrap();
    let b = accord_core::client_token::issue(env.dir.path(), "second").unwrap();
    let first = env.client(&a).await;
    let second = env.client(&b).await;
    for (i, client) in [&owner, &first, &second].iter().enumerate() {
        let yaml = DOCS_PLAN.replace("One writer", &format!("Writer {i}"));
        ok(
            client,
            "accord_save_plan",
            json!({"yaml": yaml, "via": "cli", "message": "Accord-Credential: forged"}),
        )
        .await;
    }
    let history = ok(&owner, "accord_config_history", json!({"limit": 3})).await;
    for (i, credential) in ["client:second", "client:owner", "owner"]
        .iter()
        .enumerate()
    {
        assert_eq!(history["commits"][i]["credential"], *credential);
        assert_eq!(history["commits"][i]["actor"], "cli");
    }
    for secret in [engine_env::USER_TOKEN, &a, &b] {
        assert!(!history.to_string().contains(secret));
    }
}
