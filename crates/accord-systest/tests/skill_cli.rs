//! Area D: the shipped plan-authoring skill: `accord skill show|install|export`,
//! the zip, the front matter, and the tool names the skill and the guide
//! mention against the real `tools/list`.

mod common;

use std::collections::BTreeSet;
use std::path::PathBuf;

use accord_systest::{Daemon, Sandbox, cli, cli_env};
use common::{App, mode};
use serde_json::json;

fn workspace_skill() -> String {
    let p =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../skills/accord-plan-author/SKILL.md");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// `accord_*` words of a text.
fn tool_words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .map(|w| w.trim_end_matches('_'))
        .filter(|w| w.starts_with("accord_") && w.len() > 7)
        .map(str::to_owned)
        .collect()
}

/// Front matter fields of a SKILL.md as (name, description), validating the
/// shape Claude's skill loader needs.
fn front_matter(text: &str) -> (String, String) {
    let rest = text.strip_prefix("---\n").expect("starts with ---");
    let (fm, _body) = rest.split_once("\n---\n").expect("closing ---");
    let mut name = String::new();
    let mut desc = String::new();
    for l in fm.lines() {
        if let Some(v) = l.strip_prefix("name:") {
            name = v.trim().to_owned();
        } else if let Some(v) = l.strip_prefix("description:") {
            desc = v.trim().to_owned();
        } else {
            assert!(
                l.starts_with(' ') || l.is_empty(),
                "unexpected front matter line {l:?}"
            );
        }
    }
    (name, desc)
}

/// Tools only attempt identities see (the scheduler's tool table).
const WORKER_TOOLS: &[&str] = &[
    "accord_answer_consult",
    "accord_ask_question",
    "accord_block_task",
    "accord_checkin",
    "accord_complete_verification",
    "accord_consult",
    "accord_manager_answer",
    "accord_manager_approve",
    "accord_manager_guide",
    "accord_manager_note",
    "accord_manager_reply",
    "accord_park",
    "accord_propose_design",
    "accord_record_candidate",
    "accord_record_evidence",
    "accord_request_interface",
    "accord_select_plan",
    "accord_submit_brief",
    "accord_submit_output",
    "accord_submit_plan",
    "accord_submit_task",
    "accord_submit_verdict",
    "accord_supply_field",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn show_install_and_export() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let skill = workspace_skill();

    // show: exactly the file, with no service needed (stop it first)
    let r = cli(&home, &["skill", "show"]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout.trim_end(), skill.trim_end());
    let (name, desc) = front_matter(&skill);
    assert_eq!(name, "accord-plan-author");
    assert!(
        !desc.is_empty() && desc.len() <= 1024,
        "description length {}",
        desc.len()
    );
    assert!(name.len() <= 64 && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'));

    // install into a temp dir
    let dir = sb.dir("skills");
    let target = dir.join("accord-plan-author/SKILL.md");
    let r = cli(&home, &["skill", "install", "--dir", dir.to_str().unwrap()]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let j = r.json();
    assert_eq!(j["installed"], target.display().to_string());
    assert_eq!(j["changed"], true);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), skill);
    // again: unchanged
    let r = cli(&home, &["skill", "install", "--dir", dir.to_str().unwrap()]).await;
    assert_eq!(
        (r.code, r.json()["changed"].clone()),
        (0, json!(false)),
        "{}",
        r.stderr
    );
    // a different file is not overwritten without --force
    std::fs::write(&target, "my own edits\n").unwrap();
    let r = cli(&home, &["skill", "install", "--dir", dir.to_str().unwrap()]).await;
    assert_ne!(
        r.code, 0,
        "install overwrote a different file: {}",
        r.stdout
    );
    assert!(r.stderr.contains("--force"), "{}", r.stderr);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "my own edits\n");
    let r = cli(
        &home,
        &[
            "skill",
            "install",
            "--dir",
            dir.to_str().unwrap(),
            "--force",
        ],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), skill);
    // the default directory is ~/.claude/skills
    let fake_home = sb.dir("userhome");
    let r = cli_env(
        &home,
        &[("HOME", fake_home.to_str().unwrap())],
        &["skill", "install"],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        std::fs::read_to_string(fake_home.join(".claude/skills/accord-plan-author/SKILL.md"))
            .unwrap(),
        skill
    );
    // a path that is a file
    let f = sb.path("afile");
    std::fs::write(&f, "x").unwrap();
    let r = cli(&home, &["skill", "install", "--dir", f.to_str().unwrap()]).await;
    assert_ne!(r.code, 0);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "x");

    // export: a zip that unzip -t accepts, with the right layout
    let zip = sb.path("skill.zip");
    let r = cli(&home, &["skill", "export", "--out", zip.to_str().unwrap()]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let j = r.json();
    assert_eq!(j["contains"], json!(["accord-plan-author/SKILL.md"]));
    assert_eq!(
        j["bytes"].as_u64().unwrap(),
        std::fs::metadata(&zip).unwrap().len()
    );
    let t = std::process::Command::new("unzip")
        .arg("-t")
        .arg(&zip)
        .output()
        .expect("unzip");
    assert!(
        t.status.success(),
        "unzip -t: {}{}",
        String::from_utf8_lossy(&t.stdout),
        String::from_utf8_lossy(&t.stderr)
    );
    assert!(String::from_utf8_lossy(&t.stdout).contains("No errors detected"));
    let l = std::process::Command::new("unzip")
        .arg("-Z1")
        .arg(&zip)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&l.stdout).trim(),
        "accord-plan-author/SKILL.md"
    );
    let x = std::process::Command::new("unzip")
        .arg("-p")
        .arg(&zip)
        .arg("accord-plan-author/SKILL.md")
        .output()
        .unwrap();
    assert!(x.status.success());
    let extracted = String::from_utf8(x.stdout).unwrap();
    assert_eq!(
        extracted, skill,
        "the zip's SKILL.md differs from the shipped one"
    );
    let (n2, d2) = front_matter(&extracted);
    assert_eq!((n2.as_str(), d2.as_str()), (name.as_str(), desc.as_str()));
    // the same through python's zipfile (a second, independent reader)
    let py = std::process::Command::new("python3")
        .args(["-I", "-c", "import sys,zipfile; z=zipfile.ZipFile(sys.argv[1]); assert z.testzip() is None; print(','.join(z.namelist()))"])
        .arg(&zip)
        .output()
        .unwrap();
    assert!(
        py.status.success(),
        "{}",
        String::from_utf8_lossy(&py.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&py.stdout).trim(),
        "accord-plan-author/SKILL.md"
    );
    // the export is private, and exporting twice is stable
    assert_eq!(mode(&zip) & 0o077, 0, "export mode {:o}", mode(&zip));
    let first = std::fs::read(&zip).unwrap();
    let r = cli(&home, &["skill", "export", "--out", zip.to_str().unwrap()]).await;
    assert_eq!(r.code, 0);
    assert_eq!(
        std::fs::read(&zip).unwrap(),
        first,
        "export is deterministic"
    );
    // an unwritable destination fails with a message
    let r = cli(
        &home,
        &["skill", "export", "--out", "/nonexistent-dir/x.zip"],
    )
    .await;
    assert_ne!(r.code, 0);
    assert!(!r.stderr.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn skill_and_guide_name_only_tools_that_exist() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let mut app = App::Http(d.api().await);
    let tools = app.tools().await;
    let mut exist: BTreeSet<String> = tools
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect();
    // Worker tools are real but never listed for the user identity; the guide
    // names some of them when it explains what a phase's agent submits.
    exist.extend(WORKER_TOOLS.iter().map(|t| (*t).to_owned()));

    let skill = workspace_skill();
    let guide = app.call("accord_plan_guide", json!({})).await;
    let guide = guide.ok("guide").clone();
    let prompt = app.prompt("build_plan", json!({})).await;
    assert!(
        prompt.starts_with(skill.trim_end()),
        "build_plan serves the skill text"
    );
    assert_eq!(
        guide["skill"].as_str().unwrap(),
        skill,
        "the guide serves the skill text"
    );

    let mut texts: Vec<(String, String)> = vec![
        ("SKILL.md".into(), skill.clone()),
        (
            "guide.guide".into(),
            guide["guide"].as_str().unwrap().to_owned(),
        ),
        (
            "guide.next".into(),
            guide["next"].as_str().unwrap().to_owned(),
        ),
        ("build_plan prompt".into(), prompt),
    ];
    for t in &tools {
        let n = t["name"].as_str().unwrap();
        texts.push((
            format!("description of {n}"),
            t["description"].as_str().unwrap_or_default().to_owned(),
        ));
        for (k, v) in t["inputSchema"]["properties"]
            .as_object()
            .into_iter()
            .flatten()
        {
            if let Some(s) = v["description"].as_str() {
                texts.push((format!("{n}.{k}"), s.to_owned()));
            }
        }
    }
    // results of the authoring tools carry hints too
    for (tool, args) in [
        ("accord_validate_plan", json!({"yaml": "version: 1\n"})),
        ("accord_list_plans", json!({})),
        ("accord_get_selector", json!({})),
    ] {
        let r = app.call(tool, args).await;
        texts.push((format!("result of {tool}"), r.body.to_string()));
    }
    let bad = app
        .call("accord_save_plan", json!({"yaml": "version: 1\n"}))
        .await;
    texts.push((
        "error of accord_save_plan".into(),
        bad.body["message"].as_str().unwrap_or_default().to_owned(),
    ));
    let mut dangling = Vec::new();
    for (where_, text) in &texts {
        for w in tool_words(text) {
            if !exist.contains(&w) {
                dangling.push(format!("{where_}: {w}"));
            }
        }
    }
    assert!(
        dangling.is_empty(),
        "text mentions tools that do not exist: {dangling:#?}"
    );
}

#[test]
fn skill_names_every_tool_of_the_authoring_workflow() {
    let skill = workspace_skill();
    // The skill is how a model learns the workflow: every tool of that
    // workflow must be named in it (the guide response is no substitute for
    // the tool that reads or removes a thing).
    let in_skill = tool_words(&skill);
    let must: &[(&str, &str)] = &[
        ("accord_get_plan", "to read and edit an existing plan"),
        (
            "accord_list_projects",
            "to see which repositories already have defaults",
        ),
        ("accord_delete_project", "to undo a project default"),
        (
            "accord_list_skills",
            "plans may reference skills; a model must know what exists",
        ),
        (
            "accord_save_skill",
            "plans may reference skills; a model must be able to create one",
        ),
        ("accord_get_skill", "to read an existing skill"),
        ("accord_delete_skill", "to remove a skill"),
    ];
    let missing: Vec<String> = must
        .iter()
        .filter(|(t, _)| !in_skill.contains(*t))
        .map(|(t, why)| format!("{t} ({why})"))
        .collect();
    assert!(missing.is_empty(), "SKILL.md never mentions: {missing:#?}");
}
