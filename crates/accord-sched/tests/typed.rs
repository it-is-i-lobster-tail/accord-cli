//! Typed data in prompts and invocations: the declared outputs section, the
//! `inputs` JSON object, the interface-request tool (and its absence where
//! the plan turns it off), the outcome of a request in the asker's next
//! prompt, and the supply job's prompt, tool and read-only checkout.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use accord_core::ops::{InterfaceRequest, Op, OutputSubmit};
use accord_core::record::{Answer, Escalation, ObjectiveState};
use accord_core::{Identity, JobKind, ReportRequest};
use accord_provider::ProviderError;
use accord_sched::tools;
use common::*;
use serde_json::json;

const PLAN: &str = "version: 1
name: typed
description: typed data in prompts
acceptance: none
agents:
  security: {profile: claude}
  writer: {profile: claude}
  checker: {profile: codex}
  implementer: {profile: claude}
  reviewer: {profile: codex}
kinds:
  threat-model:
    produces: document
    instructions: List the threats.
  notes:
    produces: document
    instructions: Write release notes.
phases:
  - id: threats
    kind: threat-model
    agent: security
    outputs:
      risk_level: {type: enum, values: [low, high], description: RISK-DESC-XYZ}
  - id: notes
    kind: notes
    agent: writer
    check: {agent: checker}
  - id: implement
    kind: implement
    agent: implementer
    inputs: [objective, criteria, threats.risk_level]
    max_interface_requests: 0
    check: {agent: reviewer}
";

fn install(fx: &Fx, dir: &Path) {
    let src = fx.plan_source();
    let cfg = fx.cfg.clone();
    let dir = dir.to_path_buf();
    src.update(|snap| {
        let ctx = accord_plan::ConfigContext {
            config: &cfg,
            config_dir: Some(&dir),
        };
        let entry = accord_plan::PlanEntry::from_yaml(
            "typed",
            accord_plan::PlanOrigin::User {
                path: "typed.yaml".into(),
                overrides_builtin: false,
            },
            PLAN.to_owned(),
            &ctx,
        );
        assert!(entry.is_valid(), "plan: {:?}", entry.problems);
        snap.library.insert(entry);
        snap.config_dir = Some(dir.clone());
    });
}

fn call_phase(c: &Call) -> String {
    c.job
        .as_ref()
        .and_then(|j| j.input.as_ref())
        .and_then(|i| i["phase"].as_str())
        .unwrap_or_default()
        .to_owned()
}

fn ch<T: serde::Serialize>(op: Op, v: &T) -> accord_core::Change {
    accord_core::Change {
        op,
        id: String::new(),
        expected_rev: None,
        data: Some(serde_json::to_value(v).unwrap()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn typed_data_reaches_prompts_tools_and_supply_jobs() {
    let fx = Fx::new();
    let cfg_dir = tempfile::tempdir().unwrap();
    install(&fx, cfg_dir.path());
    let asked = Arc::new(AtomicBool::new(false));
    let a2 = asked.clone();
    fx.set_all(behave(move |c: Ctx| {
        let asked = a2.clone();
        async move {
            let phase = c
                .job
                .as_ref()
                .and_then(|j| j.input.as_ref())
                .and_then(|i| i["phase"].as_str())
                .unwrap_or_default()
                .to_owned();
            let err = |e: accord_core::Error| ProviderError::Config(format!("{e:?}"));
            match (c.kind, phase.as_str()) {
                (Some(JobKind::Custom), "threats") => {
                    c.report(vec![ch(
                        Op::OutputSubmit,
                        &OutputSubmit {
                            phase: String::new(),
                            title: "T".into(),
                            summary: "S".into(),
                            body: "B".into(),
                            data: Some(json!({"risk_level": "high"})),
                        },
                    )])
                    .await
                    .map_err(err)?;
                }
                (Some(JobKind::Custom), "notes") if !asked.swap(true, Ordering::SeqCst) => {
                    c.report(vec![ch(
                        Op::InterfaceRequest,
                        &InterfaceRequest {
                            kind: "field".into(),
                            from_phase: "threats".into(),
                            name: "owner".into(),
                            field: Some(json!({"type": "str"})),
                            why: "WHY-OWNER-XYZ".into(),
                            without_it: "leave it out".into(),
                            ..Default::default()
                        },
                    )])
                    .await
                    .map_err(err)?;
                    // The request blocks the result (the default): the
                    // author parks instead of submitting.
                    c.report(vec![ch(
                        Op::JobPark,
                        &accord_core::ops::JobPark {
                            done_so_far: "notes drafted without the owner".into(),
                            waiting_on: Vec::new(),
                        },
                    )])
                    .await
                    .map_err(err)?;
                }
                _ => {
                    c.play().await.map_err(err)?;
                }
            }
            Ok(c.ok())
        }
    }));
    let obj = fx.create_plan("typed");
    let (stop, h) = fx.start();
    fx.wait_for("interface request raised", 60, |fx| {
        fx.board(&obj)
            .open_questions()
            .iter()
            .any(|q| q.data.escalation == Some(Escalation::InterfaceRequest))
    })
    .await;
    let q = fx
        .board(&obj)
        .open_questions()
        .into_iter()
        .find(|q| q.data.escalation == Some(Escalation::InterfaceRequest))
        .cloned()
        .unwrap();
    assert!(
        q.data.context.contains("WHY-OWNER-XYZ"),
        "{}",
        q.data.context
    );
    fx.eng
        .report(
            &Identity::User,
            ReportRequest {
                request_id: "typed-answer-1".into(),
                objective_id: obj.clone(),
                changes: vec![accord_core::Change {
                    op: Op::QuestionAnswer,
                    id: q.rec.id.clone(),
                    expected_rev: None,
                    data: Some(
                        serde_json::to_value(Answer {
                            option_key: "add".into(),
                            ..Default::default()
                        })
                        .unwrap(),
                    ),
                }],
                ..Default::default()
            },
        )
        .expect("answer");
    fx.wait_for("objective completed", 60, |fx| {
        fx.obj_state(&obj) == ObjectiveState::Completed
    })
    .await;
    stop.cancel();
    h.await.unwrap();

    // ---- the threats author: declared outputs and the data argument.
    let authors = fx.calls_of(JobKind::Custom);
    let threats = authors.iter().find(|c| call_phase(c) == "threats").unwrap();
    let p = &threats.inv.prompt;
    assert!(p.contains("## Outputs you must publish"), "{p}");
    assert!(p.contains("RISK-DESC-XYZ"), "{p}");
    assert!(p.contains("risk_level"), "{p}");
    let sys = &threats.inv.system_prompt;
    assert!(sys.contains(tools::REQUEST_INTERFACE.name), "{sys}");
    assert!(sys.contains("data}"), "{sys}");

    // ---- the notes author, second run: the outcome and the new field.
    let notes: Vec<&Call> = authors
        .iter()
        .filter(|c| call_phase(c) == "notes")
        .collect();
    assert_eq!(notes.len(), 2, "the asker ran again after the supply job");
    let p1 = &notes[0].inv.prompt;
    assert!(p1.contains("## Inputs"), "{p1}");
    assert!(p1.contains("\"risk_level\": \"high\""), "{p1}");
    assert!(!p1.contains("SUPPLIED-VALUE"), "{p1}");
    let p2 = &notes[1].inv.prompt;
    assert!(p2.contains("## Your interface requests"), "{p2}");
    assert!(p2.contains("inputs.threats.owner"), "{p2}");
    assert!(p2.contains("SUPPLIED-VALUE"), "{p2}");
    assert!(
        notes[1].inv.session_id.is_some(),
        "the asker resumes its session with the outcome"
    );

    // ---- the supply job: its own prompt, tool and a read-only checkout,
    // on the threats author's agent.
    let sup = fx.calls_of(JobKind::Supply);
    assert_eq!(sup.len(), 1);
    let inv = &sup[0].inv;
    assert_eq!(inv.access, accord_provider::Access::ReadOnly);
    assert!(
        inv.system_prompt.contains(tools::SUPPLY_FIELD.name),
        "{}",
        inv.system_prompt
    );
    assert!(!inv.system_prompt.contains(tools::REQUEST_INTERFACE.name));
    assert!(!inv.system_prompt.contains(tools::SUBMIT_OUTPUT.name));
    assert!(inv.prompt.contains("`owner`"), "{}", inv.prompt);
    assert!(inv.prompt.contains("WHY-OWNER-XYZ"), "{}", inv.prompt);
    assert!(
        inv.prompt.contains("What phase threats published"),
        "{}",
        inv.prompt
    );
    let sup_job = sup[0].job.as_ref().unwrap();
    let threats_job = threats.job.as_ref().unwrap();
    assert_eq!(
        sup_job.assignment_id, threats_job.assignment_id,
        "the author's session"
    );

    // ---- implement: explicit inputs as JSON; the tool is off (max 0).
    let imps = fx.calls_of(JobKind::Implement);
    let inv = &imps[0].inv;
    assert!(inv.prompt.contains("```json"), "{}", inv.prompt);
    assert!(inv.prompt.contains("\"inputs\""), "{}", inv.prompt);
    assert!(
        inv.prompt.contains("\"risk_level\": \"high\""),
        "{}",
        inv.prompt
    );
    assert!(
        !inv.prompt.contains("SUPPLIED-VALUE"),
        "explicit inputs only: {}",
        inv.prompt
    );
    assert!(!inv.system_prompt.contains(tools::REQUEST_INTERFACE.name));
    assert!(
        inv.tools_deny
            .iter()
            .any(|t| t.ends_with(tools::REQUEST_INTERFACE.name)),
        "{:?}",
        inv.tools_deny
    );
    // Its reviewer gets everything earlier (no explicit check inputs).
    let revs = fx.calls_of(JobKind::Review);
    assert!(
        revs[0].inv.prompt.contains("\"risk_level\": \"high\""),
        "{}",
        revs[0].inv.prompt
    );
    assert!(
        revs[0].inv.prompt.contains("\"owner\": \"SUPPLIED-VALUE\""),
        "{}",
        revs[0].inv.prompt
    );

    // ---- published data on the board.
    let b = fx.board(&obj);
    let all = b.all_published();
    assert_eq!(all["threats"]["owner"], "SUPPLIED-VALUE", "{all}");
    assert_eq!(all["threats"]["risk_level"], "high", "{all}");
}
