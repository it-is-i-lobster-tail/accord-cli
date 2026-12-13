//! What an objective's resolved plan puts into a provider invocation and
//! its prompts: agent instructions, skills, handoff, provider tools granted
//! and denied, network, and the questions-forbidden rule.

mod common;

use std::path::Path;

use accord_core::JobKind;
use accord_core::record::ObjectiveState;
use accord_provider::ProviderError;
use accord_sched::tools;
use common::*;

const PLAN: &str = "version: 1
name: tooled
description: tools, skills, handoff
acceptance: none
defaults: {questions: forbidden}
agents:
  implementer:
    profile: claude
    instructions: INSTR-IMPLEMENTER-XYZ
    tools: [\"Bash(cargo test:*)\"]
    tools_deny: [WebFetch]
    skills: [greeting]
    network: true
  reviewer:
    profile: codex
    instructions: INSTR-REVIEWER-XYZ
phases:
  - id: implement
    kind: implement
    agent: implementer
    check:
      agent: reviewer
      handoff: [task, diff]
";

fn install(fx: &Fx, config_dir: &Path, yaml: &str) {
    let skill = config_dir.join("skills").join("greeting");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "SKILL-GREETING-BODY: say hello politely.\n",
    )
    .unwrap();
    let src = fx.plan_source();
    let cfg = fx.cfg.clone();
    let dir = config_dir.to_path_buf();
    src.update(|snap| {
        let ctx = accord_plan::ConfigContext {
            config: &cfg,
            config_dir: Some(&dir),
        };
        let entry = accord_plan::PlanEntry::from_yaml(
            "tooled",
            accord_plan::PlanOrigin::User {
                path: "tooled.yaml".into(),
                overrides_builtin: false,
            },
            yaml.to_owned(),
            &ctx,
        );
        assert!(entry.is_valid(), "plan: {:?}", entry.problems);
        snap.library.insert(entry);
        snap.config_dir = Some(dir.clone());
    });
}

fn play_all(fx: &Fx) {
    fx.set_all(behave(|c: Ctx| async move {
        c.play()
            .await
            .map_err(|e| ProviderError::Config(format!("{e:?}")))?;
        Ok(c.ok())
    }));
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_reaches_invocation_and_prompts() {
    let fx = Fx::new();
    let cfg_dir = tempfile::tempdir().unwrap();
    install(&fx, cfg_dir.path(), PLAN);
    play_all(&fx);
    let obj = fx.create_plan("tooled");
    let (stop, h) = fx.start();
    fx.wait_for("objective completed", 60, |fx| {
        fx.obj_state(&obj) == ObjectiveState::Completed
    })
    .await;
    stop.cancel();
    h.await.unwrap();

    let imp = fx.calls_of(JobKind::Implement);
    assert_eq!(imp.len(), 1);
    let inv = &imp[0].inv;
    // Tools granted and denied reach the provider invocation.
    assert!(
        inv.tools.iter().any(|t| t == "Bash(cargo test:*)"),
        "{:?}",
        inv.tools
    );
    assert!(
        inv.tools_deny.iter().any(|t| t == "WebFetch"),
        "{:?}",
        inv.tools_deny
    );
    assert!(inv.allow_network, "the plan grants network");
    // The plan forbids questions: the tool is denied to the provider.
    assert!(
        inv.tools_deny
            .iter()
            .any(|t| t.ends_with(tools::ASK_QUESTION.name)),
        "{:?}",
        inv.tools_deny
    );
    let sys = &inv.system_prompt;
    assert!(sys.contains("INSTR-IMPLEMENTER-XYZ"), "{sys}");
    assert!(sys.contains("## Skills"), "{sys}");
    assert!(sys.contains("### greeting"));
    assert!(sys.contains("SKILL-GREETING-BODY"));
    assert!(!sys.contains(tools::ASK_QUESTION.name), "{sys}");
    assert!(sys.contains("forbids questions"), "{sys}");
    // Default handoff for implement: the objective is in the prompt.
    assert!(
        inv.prompt.contains("Make the tool greet."),
        "{}",
        inv.prompt
    );

    let rev = fx.calls_of(JobKind::Review);
    assert_eq!(rev.len(), 1);
    let inv = &rev[0].inv;
    let sys = &inv.system_prompt;
    assert!(sys.contains("INSTR-REVIEWER-XYZ"));
    assert!(!sys.contains("INSTR-IMPLEMENTER-XYZ"));
    assert!(!sys.contains("SKILL-GREETING-BODY"));
    assert!(inv.tools.is_empty(), "{:?}", inv.tools);
    assert!(!inv.allow_network);
    // The checker of the phase may not ask either.
    assert!(
        inv.tools_deny
            .iter()
            .any(|t| t.ends_with(tools::ASK_QUESTION.name)),
        "{:?}",
        inv.tools_deny
    );
    assert!(!sys.contains(tools::ASK_QUESTION.name), "{sys}");
    assert!(sys.contains("forbids questions"), "{sys}");
    // The check's handoff is task and diff only: no objective section.
    assert!(!inv.prompt.contains("## Objective"), "{}", inv.prompt);
    assert!(inv.prompt.contains("## Task"), "{}", inv.prompt);

    // No integrate phase: the service merged the approved task.
    assert!(fx.calls_of(JobKind::Integrate).is_empty());
    let b = fx.board(&obj);
    assert_eq!(b.candidates().len(), 1);
    assert_eq!(b.candidates()[0].rec.updated_by, "coordinator");
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_skill_fails_the_job() {
    let fx = Fx::new();
    let cfg_dir = tempfile::tempdir().unwrap();
    install(&fx, cfg_dir.path(), PLAN);
    play_all(&fx);
    let obj = fx.create_plan("tooled");
    // The skill disappears after the plan was resolved.
    std::fs::remove_dir_all(cfg_dir.path().join("skills")).unwrap();
    fx.step_until("implement failed", |fx| {
        fx.jobs_of(&obj, JobKind::Implement)
            .iter()
            .any(|j| j.state == accord_core::JobState::Failed)
    })
    .await;
    assert!(
        fx.calls_of(JobKind::Implement).is_empty(),
        "no provider launched"
    );
    let j = fx.jobs_of(&obj, JobKind::Implement).remove(0);
    assert!(j.error.contains("greeting"), "{}", j.error);
}

#[tokio::test(flavor = "multi_thread")]
async fn selector_job_is_read_only_and_reports_plan_select() {
    let fx = Fx::new();
    let sel = accord_plan::SelectorSpec::from_yaml(
        "version: 1
mode: agent
agent:
  profile: codex
  instructions: SELECTOR-INSTR-XYZ
rules:
  medium: {plan: standard}
",
    )
    .unwrap();
    fx.plan_source().update(|snap| snap.selector = sel);
    play_all(&fx);
    let obj = fx.create(None);
    fx.step_until("plan chosen", |fx| fx.board(&obj).plan().is_some())
        .await;
    let calls = fx.calls_of(JobKind::Select);
    assert_eq!(calls.len(), 1);
    let inv = &calls[0].inv;
    assert_eq!(inv.access, accord_provider::Access::ReadOnly);
    assert!(inv.system_prompt.contains(tools::SELECT_PLAN.name));
    assert!(inv.system_prompt.contains("SELECTOR-INSTR-XYZ"));
    assert!(!inv.system_prompt.contains(tools::ASK_QUESTION.name));
    assert_eq!(fx.prov("codex").calls().len(), 1);
    let b = fx.board(&obj);
    assert_eq!(b.plan().unwrap().plan, "standard");
}
