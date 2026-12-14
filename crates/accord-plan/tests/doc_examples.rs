//! Every YAML example in the documents users and models read (README,
//! docs/PLANS.md, the authoring guide, the plan-authoring skill) is either a
//! whole file that validates, or a fragment marked as such on its first line
//! whose elisions are YAML comments. A `manager:` fragment must be valid
//! when pasted into a plan as it is.

use accord_plan::{FnContext, PlanLibrary, ValidationContext, validate_plan_yaml};

const DOCS: &[(&str, &str)] = &[
    ("README.md", include_str!("../../../README.md")),
    ("docs/PLANS.md", include_str!("../../../docs/PLANS.md")),
    ("crates/accord-plan/GUIDE.md", include_str!("../GUIDE.md")),
    (
        "skills/accord-plan-author/SKILL.md",
        include_str!("../../../skills/accord-plan-author/SKILL.md"),
    ),
];

/// Every profile and skill a document names exists; `codex…` profiles are
/// on another provider than the rest.
fn ctx() -> impl ValidationContext {
    FnContext {
        profile: |name: &str| {
            Some(if name.starts_with("codex") {
                "codex".to_owned()
            } else {
                "claude".to_owned()
            })
        },
        skill: |_: &str| true,
    }
}

/// `(document, line of the fence, block text)` of every fenced YAML block.
fn blocks() -> Vec<(&'static str, usize, String)> {
    let mut out = Vec::new();
    for (doc, text) in DOCS {
        let mut cur: Option<(usize, String)> = None;
        for (i, line) in text.lines().enumerate() {
            let t = line.trim_start();
            match &mut cur {
                None if t.starts_with("```yaml") => cur = Some((i + 1, String::new())),
                Some((at, body)) if t.starts_with("```") => {
                    out.push((*doc, *at, std::mem::take(body)));
                    cur = None;
                }
                Some((_, body)) => {
                    body.push_str(line);
                    body.push('\n');
                }
                None => {}
            }
        }
    }
    out
}

fn first_line(b: &str) -> &str {
    b.lines().find(|l| !l.trim().is_empty()).unwrap_or_default()
}

const MINIMAL: &str = "version: 1
name: pasted
description: d
use_when: u
acceptance: none
agents:
  dev: {profile: claude}
phases:
  - {id: design, kind: design, agent: dev}
  - {id: implement, kind: implement, agent: dev}
";

#[test]
fn every_yaml_example_is_valid_or_a_marked_fragment() {
    let all = blocks();
    assert!(all.len() > 15, "found only {} YAML blocks", all.len());
    let ctx = ctx();
    let library = PlanLibrary::builtin(&ctx);
    let mut bad = Vec::new();
    for (doc, at, b) in &all {
        let place = format!("{doc}:{at}");
        if let Err(e) = serde_saphyr::from_str::<serde_json::Value>(b) {
            bad.push(format!("{place}: not YAML: {e}"));
            continue;
        }
        let head = first_line(b);
        let is_plan = head.starts_with("version: 1") && b.contains("\nphases:");
        if is_plan {
            let v = validate_plan_yaml(b, None, &ctx);
            if !v.problems.is_empty() {
                bad.push(format!("{place}: invalid plan: {:?}", v.problems));
            }
        } else if head.starts_with("version: 1") && b.contains("\nmode:") {
            let v = accord_plan::validate_selector_yaml(b, &library, &ctx);
            if !v.problems.is_empty() {
                bad.push(format!("{place}: invalid selector: {:?}", v.problems));
            }
        } else if head.starts_with("version: 1") && b.contains("\nprojects:") {
            // A projects file names repositories on the reader's machine.
        } else if !head.to_ascii_lowercase().starts_with("# fragment") {
            bad.push(format!(
                "{place}: neither a whole file nor marked `# Fragment …` on its first line"
            ));
        } else if b.lines().any(|l| l.trim() == "..." || l.trim() == "…") {
            bad.push(format!("{place}: an elision that is not a YAML comment"));
        } else if b.lines().any(|l| l.starts_with("manager:")) {
            let pasted = format!("{MINIMAL}{b}");
            let v = validate_plan_yaml(&pasted, None, &ctx);
            if !v.problems.is_empty() {
                bad.push(format!(
                    "{place}: the manager example is not valid as pasted: {:?}",
                    v.problems
                ));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
