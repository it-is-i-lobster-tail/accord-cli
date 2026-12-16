//! What an objective's resolved plan puts into a provider invocation and
//! its prompts: agent instructions, skills, handoff, provider tools granted
//! and denied, network, and the questions-forbidden rule.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use accord_core::JobKind;
use accord_core::ops::Op;
use accord_core::record::ObjectiveState;
use accord_mcp::{ToolBackend, tools::EngineBackend};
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
    install_as(fx, config_dir, "tooled", yaml);
}

fn install_as(fx: &Fx, config_dir: &Path, name: &str, yaml: &str) {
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
            name,
            accord_plan::PlanOrigin::User {
                path: format!("{name}.yaml").into(),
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
async fn named_manager_runs_with_pinned_skill_and_network() {
    let fx = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    let repo = Arc::new(
        accord_config::ConfigRepo::open(
            dir.path(),
            &fx.cfg,
            Arc::new(accord_core::TestClock::default()),
        )
        .unwrap(),
    );
    let by = accord_config::ChangeBy::new(accord_config::Actor::User);
    let original = "Original manager guidance.\n";
    repo.save_skill("greeting", original, &by).unwrap();
    repo.save_plan(
        "tooled",
        &format!("{PLAN}manager: {{agent: implementer, can: []}}\n"),
        &by,
    )
    .unwrap();
    fx.eng.set_plan_source(repo.clone());
    let obj = fx.create_plan("tooled");
    repo.save_skill("greeting", "Changed manager guidance.\n", &by)
        .unwrap();
    fx.eng
        .report(
            &accord_core::Identity::User,
            accord_core::ReportRequest {
                request_id: "ask-manager".into(),
                objective_id: obj,
                changes: vec![ch(
                    Op::ManagerAsk,
                    &accord_core::ops::ManagerAsk {
                        question: "Status?".into(),
                    },
                )],
                ..Default::default()
            },
        )
        .unwrap();
    play_all(&fx);
    fx.step_until("manager invoked", |fx| {
        !fx.calls_of(JobKind::Manage).is_empty()
    })
    .await;
    let manager = fx.calls_of(JobKind::Manage).remove(0);
    assert!(manager.inv.allow_network);
    assert!(manager.inv.system_prompt.contains(original.trim()));
    assert!(
        !manager
            .inv
            .system_prompt
            .contains("Changed manager guidance")
    );
    assert!(manager.inv.prompt.contains("the thin manager"));
    let job = manager.job.unwrap();
    let attempt = accord_core::ids::attempt_id(&job.id, job.attempts);
    let hashes = fx
        .eng
        .query(|tx| Ok(tx.get_meta(&format!("engine.skills.{attempt}"))?))
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&hashes).unwrap(),
        serde_json::json!({"greeting": accord_core::ids::sha256_hex(original)})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_research_uses_local_sources() {
    let fx = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    install_as(
        &fx,
        dir.path(),
        "offline",
        "version: 1
name: offline
description: Local research
acceptance: none
agents:
  researcher: {profile: claude, network: false}
phases:
  - {id: research, kind: research, agent: researcher}
",
    );
    fx.set_all(behave(|c: Ctx| async move {
        // Omit the brief on the first attempt so the scheduler resumes the session.
        if c.inv.resume {
            c.play().await.unwrap();
        }
        Ok(c.ok())
    }));
    let obj = fx.create_plan("offline");
    fx.step_until("research complete", |fx| {
        fx.obj_state(&obj) == ObjectiveState::Completed
    })
    .await;
    let calls = fx.calls_of(JobKind::Research);
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].inv.resume);
    assert!(calls[1].inv.resume);
    assert_eq!(calls[0].inv.session_id, calls[1].inv.session_id);
    for call in &calls {
        assert!(!call.inv.allow_network);
        assert!(call.inv.prompt.contains("Use local sources only."));
        assert!(!call.inv.prompt.contains("you have network access"));
    }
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

const KINDS_PLAN: &str = "version: 1
name: kinds
description: custom kinds
acceptance: none
kinds:
  threat-model:
    description: KIND-DESC-THREATS
    produces: document
    instructions: KIND-INSTR-THREATS
    check_instructions: KIND-CHECK-THREATS
    network: true
  docs:
    description: User docs.
    produces: changes
    instructions: KIND-INSTR-DOCS
agents:
  security:
    profile: claude
    instructions: AGENT-INSTR-SECURITY
    skills: [greeting]
  architect: {profile: codex}
  implementer: {profile: claude}
  reviewer: {profile: codex}
  writer: {profile: claude}
phases:
  - id: threats
    kind: threat-model
    agent: security
    check: {agent: architect}
  - id: notes
    kind: threat-model
    agent: security
    handoff: [objective]
  - id: implement
    kind: implement
    agent: implementer
    check: {agent: reviewer}
  - id: docs
    kind: docs
    agent: writer
    handoff: [objective, task, threats]
    check: {agent: reviewer}
";

/// The phase id a recorded call's job carries in its input.
fn call_phase(c: &Call) -> String {
    c.job
        .as_ref()
        .and_then(|j| j.input.as_ref())
        .and_then(|i| i["phase"].as_str())
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_kinds_reach_prompts_tools_and_workspaces() {
    let fx = Fx::new();
    let cfg_dir = tempfile::tempdir().unwrap();
    let plan = KINDS_PLAN.replace(
        "[objective, task, threats]",
        "[objective, task, threats.body]",
    );
    install_as(&fx, cfg_dir.path(), "kinds", &plan);
    fn threats_body() -> String {
        let prefix = "DOC-BODY-threats";
        format!("{prefix}{}", "x".repeat(64 * 1024 - prefix.len()))
    }
    fx.set_all(behave(|c: Ctx| async move {
        let job = c.job.as_ref().unwrap();
        if matches!(job.kind, JobKind::Implement | JobKind::Review) {
            let backend = EngineBackend::new(c.eng.clone(), "test");
            let who = backend
                .authenticate(Some(&c.inv.mcp.bearer_token))
                .await
                .unwrap();
            let checkin = backend
                .call(&who, "accord_checkin", serde_json::json!({}))
                .await
                .unwrap();
            let snapshot = &checkin["job"]["input"]["task_handoff"];
            assert_eq!(snapshot, &job.input.as_ref().unwrap()["task_handoff"]);
            assert_eq!(snapshot["version"], 1);
            assert_eq!(snapshot["task"]["source"]["id"], job.subject_id);
            assert_eq!(snapshot["task"]["source"]["rev"], job.subject_rev);
            assert_eq!(checkin["task_handoff_status"]["matches"], true);
            assert_eq!(checkin["task_handoff_status"]["legacy"], false);
            assert_eq!(c.inv.prompt.matches(&snapshot.to_string()).count(), 1);
            assert!(c.inv.prompt.contains(tools::TASK_HANDOFF_GUIDANCE));
            assert!(
                checkin["instructions"]
                    .as_str()
                    .unwrap()
                    .contains(tools::TASK_HANDOFF_GUIDANCE)
            );
            assert_eq!(checkin["inputs"]["threats"]["body"], threats_body());
            assert_eq!(checkin.to_string().matches(&threats_body()).count(), 1);
            assert!(!c.inv.prompt.contains("DOC-BODY-"));
            let source = &snapshot["inputs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|field| field["path"] == "inputs.threats.body")
                .unwrap()["source"];
            let document = backend
                .call(
                    &who,
                    "accord_record",
                    serde_json::json!({
                        "id":source["id"], "history":true
                    }),
                )
                .await
                .unwrap();
            assert_eq!(document["record"]["rev"], source["rev"]);
            assert_eq!(document["record"]["data"]["body"], threats_body());
            if job.kind == JobKind::Review {
                assert_eq!(snapshot["task"]["head"], checkin["job"]["input"]["commit"]);
                if snapshot["task"].get("data_source").is_some() {
                    assert!(checkin["task_submission"].is_object());
                }
            }
            let prompt_bytes = serde_json::to_vec(&c.inv.prompt).unwrap().len();
            let checkin_bytes = serde_json::to_vec(&checkin).unwrap().len();
            let input_bytes = serde_json::to_vec(&job.input).unwrap().len();
            eprintln!(
                "{} {} prompt={prompt_bytes} checkin={checkin_bytes} input={input_bytes}",
                job.kind, checkin["job"]["input"]["phase"]
            );
            assert!(prompt_bytes < 16 * 1024);
            assert!(checkin_bytes < threats_body().len() + 16 * 1024);
            assert!(input_bytes < 8 * 1024);
        }
        let result = if job.kind == JobKind::Custom
            && job
                .input
                .as_ref()
                .is_some_and(|input| input["phase"] == "threats")
        {
            c.report(vec![ch(
                Op::OutputSubmit,
                &accord_core::ops::OutputSubmit {
                    phase: String::new(),
                    title: "DOC-TITLE-threats".into(),
                    summary: "DOC-SUMMARY-threats".into(),
                    body: threats_body(),
                    data: Some(serde_json::json!({"marker": "DOC-DATA-threats"})),
                },
            )])
            .await
        } else {
            c.play().await
        };
        result.map_err(|e| ProviderError::Config(format!("{e:?}")))?;
        Ok(c.ok())
    }));
    let obj = fx.create_plan("kinds");
    let (stop, h) = fx.start();
    fx.wait_for("objective completed", 60, |fx| {
        fx.obj_state(&obj) == ObjectiveState::Completed
    })
    .await;
    stop.cancel();
    h.await.unwrap();

    // ---- the document author: kind and agent instructions, skills, the
    // output tool, a read-only checkout and the kind's network.
    let authors = fx.calls_of(JobKind::Custom);
    assert_eq!(authors.len(), 2, "one author run per document phase");
    let threats = authors.iter().find(|c| call_phase(c) == "threats").unwrap();
    let inv = &threats.inv;
    let sys = &inv.system_prompt;
    for want in [
        "KIND-DESC-THREATS",
        "KIND-INSTR-THREATS",
        "AGENT-INSTR-SECURITY",
        "SKILL-GREETING-BODY",
        tools::SUBMIT_OUTPUT.name,
    ] {
        assert!(
            sys.contains(want),
            "author system prompt lacks {want}: {sys}"
        );
    }
    assert!(!sys.contains("KIND-CHECK-THREATS"), "{sys}");
    assert!(!sys.contains(tools::SUBMIT_TASK.name), "{sys}");
    assert_eq!(inv.access, accord_provider::Access::ReadOnly);
    assert!(inv.allow_network, "the kind grants network");
    assert!(
        inv.prompt.contains("Make the tool greet."),
        "{}",
        inv.prompt
    );

    // ---- the checker: check instructions, the verdict tool, the document.
    let checks = fx.calls_of(JobKind::CustomCheck);
    assert_eq!(checks.len(), 1, "only the threats phase is checked");
    let inv = &checks[0].inv;
    let sys = &inv.system_prompt;
    assert!(sys.contains("KIND-CHECK-THREATS"), "{sys}");
    assert!(!sys.contains("KIND-INSTR-THREATS"), "{sys}");
    assert!(!sys.contains("AGENT-INSTR-SECURITY"), "{sys}");
    assert!(sys.contains(tools::SUBMIT_VERDICT.name), "{sys}");
    assert!(!sys.contains(tools::SUBMIT_OUTPUT.name), "{sys}");
    assert_eq!(inv.access, accord_provider::Access::ReadOnly);
    assert!(
        inv.allow_network,
        "the kind grants network to its checker too"
    );
    for want in ["DOC-TITLE-threats", "DOC-BODY-threats", "DOC-DATA-threats"] {
        assert!(
            inv.prompt.contains(want),
            "checker prompt lacks {want}: {}",
            inv.prompt
        );
    }

    // ---- an explicit handoff without the earlier phase leaves it out.
    let notes = authors.iter().find(|c| call_phase(c) == "notes").unwrap();
    assert!(
        !notes.inv.prompt.contains("DOC-BODY-threats"),
        "{}",
        notes.inv.prompt
    );

    // ---- implement receives compact previews and retrieves full bodies on check-in.
    let imps = fx.calls_of(JobKind::Implement);
    let work = imps.iter().find(|c| call_phase(c).is_empty()).unwrap();
    for want in [
        "Document of phase threats",
        "DOC-SUMMARY-threats",
        "DOC-DATA-threats",
        "Document of phase notes",
        "```json",
    ] {
        assert!(
            work.inv.prompt.contains(want),
            "implement prompt lacks {want}: {}",
            work.inv.prompt
        );
    }
    assert!(!work.inv.prompt.contains("DOC-BODY-threats"));
    assert!(!work.inv.allow_network);
    assert!(!work.inv.system_prompt.contains("KIND-INSTR-DOCS"));

    // ---- the changes phase runs as an implementer in a task worktree.
    let docs = imps.iter().find(|c| call_phase(c) == "docs").unwrap();
    let inv = &docs.inv;
    assert_eq!(inv.access, accord_provider::Access::WorkspaceWrite);
    assert!(
        inv.system_prompt.contains("KIND-INSTR-DOCS"),
        "{}",
        inv.system_prompt
    );
    assert!(inv.system_prompt.contains(tools::SUBMIT_TASK.name));
    assert!(!inv.system_prompt.contains(tools::SUBMIT_OUTPUT.name));
    assert!(!inv.allow_network, "the docs kind grants no network");
    // Its handoff lists threats only.
    assert!(!inv.prompt.contains("DOC-BODY-threats"));
    for unrelated in [
        "DOC-TITLE-threats",
        "DOC-SUMMARY-threats",
        "DOC-DATA-threats",
    ] {
        assert!(!inv.prompt.contains(unrelated), "unexpected {unrelated}");
    }
    assert!(!inv.prompt.contains("DOC-BODY-notes"), "{}", inv.prompt);
    let revs = fx.calls_of(JobKind::Review);
    let rev = revs.iter().find(|c| call_phase(c) == "docs").unwrap();
    assert!(rev.inv.system_prompt.contains(tools::SUBMIT_VERDICT.name));
    // Reviewed like a work task: the same kind of checkout.
    let work_rev = revs.iter().find(|c| call_phase(c).is_empty()).unwrap();
    assert_eq!(rev.inv.access, work_rev.inv.access);
    assert_ne!(rev.inv.work_dir, docs.inv.work_dir);

    // ---- both tasks were merged into the candidate.
    let b = fx.board(&obj);
    let tasks = b.tasks();
    assert_eq!(tasks.len(), 2, "the work task and the docs phase task");
    assert!(
        tasks
            .iter()
            .any(|t| t.data.phase == "docs" && t.rec.key == "phase-docs")
    );
    assert_eq!(b.candidates().len(), 1);
    assert_eq!(b.outputs().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn challenged_document_round_carries_the_previous_document_and_challenge() {
    let fx = Fx::new();
    let cfg_dir = tempfile::tempdir().unwrap();
    install_as(&fx, cfg_dir.path(), "kinds", KINDS_PLAN);
    let challenged = Arc::new(AtomicBool::new(false));
    let flag = challenged.clone();
    fx.set_all(behave(move |c: Ctx| {
        let flag = flag.clone();
        async move {
            let err = |e| ProviderError::Config(format!("{e:?}"));
            if c.kind == Some(JobKind::CustomCheck) && !flag.swap(true, Ordering::SeqCst) {
                let job = c.job.clone().unwrap();
                let b = c.eng.board(&job.objective_id).map_err(err)?;
                let target = b.record(&job.subject_id).unwrap().to_ref();
                let sub = accord_core::ops::ApprovalSubmit {
                    target,
                    candidate_commit: String::new(),
                    verdict: accord_core::record::Verdict::Challenge,
                    rationale: "CHALLENGE-RATIONALE-XYZ".into(),
                    conditions: vec!["CONDITION-XYZ".into()],
                };
                c.report(vec![ch(Op::ApprovalSubmit, &sub)])
                    .await
                    .map_err(err)?;
                return Ok(c.ok());
            }
            c.play().await.map_err(err)?;
            Ok(c.ok())
        }
    }));
    let obj = fx.create_plan("kinds");
    let (stop, h) = fx.start();
    fx.wait_for("objective completed", 60, |fx| {
        fx.obj_state(&obj) == ObjectiveState::Completed
    })
    .await;
    stop.cancel();
    h.await.unwrap();

    let threats: Vec<Call> = fx
        .calls_of(JobKind::Custom)
        .into_iter()
        .filter(|c| call_phase(c) == "threats")
        .collect();
    assert_eq!(
        threats.len(),
        2,
        "the challenged document is rewritten once"
    );
    let first = &threats[0].inv.prompt;
    assert!(!first.contains("Your previous document"), "{first}");
    let second = &threats[1].inv.prompt;
    for want in [
        "Your previous document",
        "DOC-BODY-threats",
        "Challenges to your previous document",
        "CHALLENGE-RATIONALE-XYZ",
        "CONDITION-XYZ",
    ] {
        assert!(second.contains(want), "second round lacks {want}: {second}");
    }
    // Two checks, each bound to the revision it judged.
    let checks = fx.calls_of(JobKind::CustomCheck);
    assert_eq!(checks.len(), 2);
    let b = fx.board(&obj);
    let out = b.output_for_phase("threats").unwrap();
    assert_eq!(out.data.round, 2);
    assert!(b.output_approved(out));
}

#[tokio::test(flavor = "multi_thread")]
async fn integration_rejection_prompt_is_scoped_to_the_replacement() {
    let fx = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    install(
        &fx,
        dir.path(),
        "version: 1
name: tooled
acceptance: none
agents: {worker: {profile: claude}}
phases:
  - {id: implement, kind: implement, agent: worker}
  - {id: assemble, kind: integrate, agent: worker, human: {approve: true}}
",
    );
    play_all(&fx);
    let obj = fx.create_plan("tooled");
    let feedback = [
        "preserve offline manifest XYZ",
        "rebuild translation catalog ABC",
    ];

    for (idx, expected) in feedback.iter().enumerate() {
        fx.step_until("integration awaiting approval", |fx| {
            !fx.board(&obj).open_questions().is_empty()
        })
        .await;
        let board = fx.board(&obj);
        let candidate = &board.current_candidate().unwrap().rec.id;
        let question = &board.open_questions()[0].rec.id;
        let invocations = fx.calls_of(JobKind::Integrate);
        let prompt = &invocations.last().unwrap().inv.prompt;
        for (prior, text) in feedback.iter().enumerate() {
            assert_eq!(prompt.contains(text), idx.checked_sub(1) == Some(prior));
        }
        fx.eng
            .report(
                &accord_core::Identity::User,
                accord_core::ReportRequest {
                    request_id: format!("reject-integration-{idx}"),
                    objective_id: obj.clone(),
                    changes: vec![ch_id(
                        Op::QuestionAnswer,
                        question,
                        &accord_core::record::Answer {
                            option_key: accord_board::OPT_REJECT.into(),
                            text: (*expected).into(),
                            ..Default::default()
                        },
                    )],
                    ..Default::default()
                },
            )
            .unwrap();
        fx.step_until("replacement integrator invoked", |fx| {
            fx.calls_of(JobKind::Integrate).len() > idx + 1
        })
        .await;
        let invocations = fx.calls_of(JobKind::Integrate);
        let retry = invocations.last().unwrap();
        assert!(retry.inv.prompt.contains(candidate));
        assert!(retry.inv.prompt.contains(expected));
        assert!(!retry.inv.prompt.contains(feedback[1 - idx]));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_task_resumes_with_late_answer_in_prompt_and_checkin() {
    use accord_core::{Identity, JobState, ReportRequest, record::Answer};
    use serde_json::json;

    let fx = Fx::new();
    let obj = fx.create(None);
    fx.step_until("implementation queued", |fx| {
        !fx.jobs_of(&obj, JobKind::Implement).is_empty()
    })
    .await;
    let mut legacy = fx.jobs_of(&obj, JobKind::Implement).remove(0);
    legacy
        .input
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("task_handoff");
    fx.eng.exec(|tx| Ok(tx.update_job(&legacy)?)).unwrap();
    fx.set_all(behave(|c: Ctx| async move {
        if c.kind == Some(JobKind::Implement) {
            let backend = EngineBackend::new(c.eng.clone(), "test");
            let who = backend
                .authenticate(Some(&c.inv.mcp.bearer_token))
                .await
                .unwrap();
            let checkin = backend
                .call(&who, "accord_checkin", json!({}))
                .await
                .unwrap();
            assert_eq!(checkin["task_handoff_status"]["legacy"], true);
            assert!(c.inv.prompt.contains("legacy job"));
            let snapshot = &checkin["job"]["input"]["task_handoff"];
            assert!(c.inv.prompt.contains(&snapshot.to_string()));
            if checkin["tickets"].as_array().unwrap().is_empty() {
                backend
                    .call(
                        &who,
                        "accord_ask_question",
                        json!({"title":"What language?", "context":"Greeting", "recommendation":"English", "blocks":"result"}),
                    )
                    .await
                    .unwrap();
                backend
                    .call(&who, "accord_park", json!({"done_so_far":"Tests ready"}))
                    .await
                    .unwrap();
                return Ok(c.ok());
            }
            let answer = &checkin["tickets"][0]["answer"];
            assert_eq!(answer["text"], "Italian");
            assert_eq!(answer["answered_by"], "user");
            assert!(!snapshot.to_string().contains("Italian"));
            assert_eq!(c.inv.prompt.matches("Italian").count(), 1);
            assert!(c.inv.prompt.contains("Tests ready"));
        }
        c.play().await.unwrap();
        Ok(c.ok())
    }));
    fx.step_until("task parked", |fx| {
        fx.job(&legacy.id).state == JobState::Waiting
    })
    .await;
    let question = fx.board(&obj).open_questions()[0].rec.id.clone();
    fx.eng
        .report(
            &Identity::User,
            ReportRequest {
                request_id: "late-legacy-answer".into(),
                objective_id: obj.clone(),
                changes: vec![ch_id(
                    Op::QuestionAnswer,
                    &question,
                    &Answer {
                        text: "Italian".into(),
                        ..Default::default()
                    },
                )],
                ..Default::default()
            },
        )
        .unwrap();
    fx.step_until("legacy task completed", |fx| {
        fx.obj_state(&obj) == ObjectiveState::Completed
    })
    .await;
    assert_eq!(fx.calls_of(JobKind::Implement).len(), 2);
    assert!(
        fx.job(&legacy.id)
            .input
            .unwrap()
            .get("task_handoff")
            .is_none()
    );
}
