//! Typed data through the tools: `data` on a terminal tool (validation
//! errors with every problem), `accord_checkin`'s `inputs` / `outputs` /
//! `interface_requests`, `accord_request_interface` (already available,
//! raised), answering an `interface_request` question with each option
//! key, and the supply job's `accord_supply_field`.

mod engine_env;

use std::sync::Arc;

use accord_core::{JobKind, JobState};
use accord_engine::OutcomeKind;
use accord_mcp::Client;
use engine_env::{Claimed, Env};
use serde_json::{Value, json};

const PLAN: &str = "version: 1
name: typed
description: typed data through tools
acceptance: none
agents:
  security: {profile: claude}
  writer: {profile: claude}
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
      risk_level: {type: enum, values: [low, high]}
  - id: notes
    kind: notes
    agent: writer
  - id: implement
    kind: implement
    agent: implementer
    check: {agent: reviewer}
";

fn install(env: &Env) {
    install_plan(env, PLAN);
}

fn install_plan(env: &Env, yaml: &str) {
    let src = Arc::new(accord_engine::StaticPlanSource::builtin(
        &engine_env::test_config(),
    ));
    let cfg = engine_env::test_config();
    src.update(|snap| {
        let ctx = accord_plan::ConfigContext {
            config: &cfg,
            config_dir: None,
        };
        let entry = accord_plan::PlanEntry::from_yaml(
            "typed",
            accord_plan::PlanOrigin::User {
                path: "typed.yaml".into(),
                overrides_builtin: false,
            },
            yaml.to_owned(),
            &ctx,
        );
        assert!(entry.is_valid(), "{:?}", entry.problems);
        snap.library.insert(entry);
    });
    env.eng.set_plan_source(src);
}

async fn start(env: &Env, user: &Client) -> String {
    let r = Env::call(
        user,
        "accord_start_objective",
        json!({
            "title": "Typed",
            "description": "d",
            "repo_path": env.repo,
            "criteria": [{"text": "it works"}],
            "plan": "typed",
        }),
    )
    .await;
    r["objective_id"].as_str().expect("objective_id").to_owned()
}

fn next_job(env: &Env, obj: &str, kind: JobKind) -> Claimed {
    let j = env
        .queued(obj)
        .into_iter()
        .find(|j| j.kind == kind)
        .unwrap_or_else(|| panic!("no queued {kind}: {:?}", env.queued(obj)));
    env.claim(&j.id)
}

fn interface_question(env: &Env, obj: &str) -> Value {
    let b = env.eng.board(obj).expect("board");
    let q = b
        .open_questions()
        .into_iter()
        .find(|q| q.data.escalation == Some(accord_core::record::Escalation::InterfaceRequest))
        .expect("interface question");
    json!({"id": q.rec.id, "options": q.data.options.iter().map(|o| o.key.clone()).collect::<Vec<_>>()})
}

#[tokio::test(flavor = "multi_thread")]
async fn existing_interface_rights_explain_every_path_and_missing_values() {
    let env = Env::new().await;
    install_plan(
        &env,
        "version: 1
name: typed
acceptance: none
agents:
  author: {profile: claude}
kinds:
  notes: {produces: document, instructions: Write change notes.}
phases:
  - {id: breakdown, kind: breakdown, agent: author}
  - id: implement
    kind: implement
    agent: author
    outputs:
      owner: {type: str, required: false}
  - id: notes
    kind: notes
    agent: author
    inputs: [implement]
    talk_to: [{phase: implement, when: anytime}]
",
    );
    let user = env.user().await;
    let obj = start(&env, &user).await;
    let planner = next_job(&env, &obj, JobKind::Plan);
    let criterion = env.eng.board(&obj).unwrap().active_criteria()[0]
        .rec
        .id
        .clone();
    Env::call(
        &env.client(&planner.token).await,
        "accord_submit_plan",
        json!({
            "tasks":[
                {"key":"alpha","title":"A","description":"first","criteria":[criterion]},
                {"key":"beta","title":"B","description":"second","criteria":[criterion]}
            ]
        }),
    )
    .await;
    env.finish(&planner, OutcomeKind::Succeeded);
    let mut expected = Vec::new();
    for n in 1..=2 {
        let worker = next_job(&env, &obj, JobKind::Implement);
        let task = &worker.job.subject_id;
        expected.push(format!("inputs.implement.tasks.{task}.head"));
        env.inspector.set_task(
            &obj,
            task,
            accord_core::ObservedCommit {
                head: format!("c{n:04}"),
                base: "base0".into(),
                branch: format!("accord/{task}"),
            },
        );
        Env::call(
            &env.client(&worker.token).await,
            "accord_submit_task",
            json!({"summary":"done"}),
        )
        .await;
        env.finish(&worker, OutcomeKind::Succeeded);
    }
    let notes = next_job(&env, &obj, JobKind::Custom);
    let client = env.client(&notes.token).await;
    let request = |name: &str, kind: &str| {
        json!({
            "kind":"field", "from_phase":"implement", "name":name, "field":{"type":kind}, "why":"notes"
        })
    };
    let heads = Env::call(
        &client,
        "accord_request_interface",
        request("head", "commit"),
    )
    .await;
    expected.sort();
    assert_eq!(heads["availability"], "published");
    assert_eq!(heads["paths"], json!(expected));
    assert_eq!(heads["path"], heads["paths"][0]);
    let checkin = Env::call(&client, "accord_checkin", json!({})).await;
    for path in expected {
        assert!(heads["next"].as_str().unwrap().contains(&path));
        assert!(
            path.split('.')
                .try_fold(&checkin, |v, key| v.get(key))
                .is_some()
        );
    }
    let absent = Env::call(&client, "accord_request_interface", request("owner", "str")).await;
    assert_eq!(absent["availability"], "not_published");
    assert_eq!(absent["paths"], json!([]));
    assert!(absent["path"].is_null());
    assert!(
        absent["next"]
            .as_str()
            .unwrap()
            .contains("published no value")
    );
    let talk = Env::call(
        &client,
        "accord_request_interface",
        json!({
            "kind":"talk_to", "target":"implement", "why":"clarify details"
        }),
    )
    .await;
    assert_eq!(talk["availability"], "consultation");
    assert_eq!(talk["path"], "talk_to");
    assert!(talk["next"].as_str().unwrap().contains("accord_consult"));
    assert!(env.eng.board(&obj).unwrap().open_questions().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn typed_data_through_the_tools() {
    let env = Env::new().await;
    install(&env);
    let user = env.user().await;
    let obj = start(&env, &user).await;

    // ---- threats: declared outputs in checkin; invalid data refused.
    let c = next_job(&env, &obj, JobKind::Custom);
    let w = env.client(&c.token).await;
    let ci = Env::call(&w, "accord_checkin", json!({})).await;
    assert_eq!(
        ci["outputs"]["declared"]["risk_level"]["type"], "enum",
        "{ci}"
    );
    assert!(
        ci["outputs"]["builtin"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == "title")),
        "{ci}"
    );
    let e = w
        .call(
            "accord_submit_output",
            json!({"title": "T", "summary": "S", "body": "B", "data": {"risk_level": "huge", "extra": 1, "title": "x"}}),
        )
        .await
        .expect_err("invalid data");
    assert_eq!(e.code, "validation", "{e:?}");
    let probs = e.details.clone().unwrap_or_default()["problems"].clone();
    let paths: Vec<&str> = probs
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["path"].as_str())
        .collect();
    for p in ["data.risk_level", "data.extra", "data.title"] {
        assert!(paths.contains(&p), "{p} in {paths:?}");
    }
    assert!(e.message.contains("details.problems"), "{}", e.message);
    Env::call(
        &w,
        "accord_submit_output",
        json!({"title": "T", "summary": "S", "body": "B", "data": {"risk_level": "high"}}),
    )
    .await;
    env.finish(&c, OutcomeKind::Succeeded);

    // ---- notes: inputs in checkin; already available; a raised request.
    let c = next_job(&env, &obj, JobKind::Custom);
    let w = env.client(&c.token).await;
    let ci = Env::call(&w, "accord_checkin", json!({})).await;
    assert_eq!(ci["inputs"]["threats"]["risk_level"], "high", "{ci}");
    assert_eq!(ci["inputs"]["threats"]["title"], "T", "{ci}");
    assert!(
        ci["interface_requests"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    let r = Env::call(
        &w,
        "accord_request_interface",
        json!({"kind": "field", "from_phase": "threats", "name": "risk_level",
               "field": {"type": "enum", "values": ["low", "high"]}, "why": "w"}),
    )
    .await;
    assert_eq!(r["already_available"], true, "{r}");
    assert_eq!(r["path"], "inputs.threats.risk_level", "{r}");
    let e = w
        .call(
            "accord_request_interface",
            json!({"kind": "field", "from_phase": "implement", "name": "x", "field": {"type": "str"}, "why": "w"}),
        )
        .await
        .expect_err("later phase");
    assert_eq!(e.code, "validation", "{e:?}");
    let r = Env::call(
        &w,
        "accord_request_interface",
        json!({"kind": "field", "from_phase": "threats", "name": "owner",
               "field": {"type": "str"}, "why": "name the owner", "without_it": "omit it"}),
    )
    .await;
    assert_eq!(r["accepted"], true, "{r}");
    env.finish(&c, OutcomeKind::Succeeded);

    // ---- the user answers directly; a value of the wrong type is refused.
    let q = interface_question(&env, &obj);
    let qid = q["id"].as_str().unwrap().to_owned();
    for k in ["add", "add_and_save", "answer", "decline"] {
        let has = q["options"].as_array().unwrap().iter().any(|o| o == k);
        // No plan file can be saved for this static plan source? It can.
        assert!(has || k == "add_and_save", "option {k}: {q}");
    }
    let e = user
        .call(
            "accord_answer_question",
            json!({"question_id": qid, "option_key": "answer", "value": 7}),
        )
        .await
        .expect_err("wrong type");
    assert_eq!(e.code, "invalid", "{e:?}");
    Env::call(
        &user,
        "accord_answer_question",
        json!({"question_id": qid, "option_key": "answer", "value": "team-blue"}),
    )
    .await;
    // The asker runs again and sees the value and the outcome.
    let c = next_job(&env, &obj, JobKind::Custom);
    let w = env.client(&c.token).await;
    let ci = Env::call(&w, "accord_checkin", json!({})).await;
    assert_eq!(ci["inputs"]["threats"]["owner"], "team-blue", "{ci}");
    let reqs = ci["interface_requests"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(reqs.len(), 1, "{ci}");
    assert_eq!(reqs[0]["outcome"], "answered");
    assert_eq!(reqs[0]["path"], "inputs.threats.owner");
    assert_eq!(reqs[0]["paths"], json!(["inputs.threats.owner"]));

    // ---- a second request answered "add": a supply job on threats.
    let r = Env::call(
        &w,
        "accord_request_interface",
        json!({"kind": "field", "from_phase": "threats", "name": "tracker",
               "field": {"type": "url"}, "why": "link the tracker"}),
    )
    .await;
    assert_eq!(r["accepted"], true, "{r}");
    env.finish(&c, OutcomeKind::Succeeded);
    let qid = interface_question(&env, &obj)["id"]
        .as_str()
        .unwrap()
        .to_owned();
    Env::call(
        &user,
        "accord_answer_question",
        json!({"question_id": qid, "option_key": "add"}),
    )
    .await;
    let s = next_job(&env, &obj, JobKind::Supply);
    let w = env.client(&s.token).await;
    let names: Vec<String> = w
        .list_tools()
        .await
        .expect("tools")
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert!(
        names.iter().any(|n| n == "accord_supply_field"),
        "{names:?}"
    );
    assert!(
        !names.iter().any(|n| n == "accord_request_interface"),
        "{names:?}"
    );
    assert!(
        !names.iter().any(|n| n == "accord_submit_output"),
        "{names:?}"
    );
    let ci = Env::call(&w, "accord_checkin", json!({})).await;
    assert_eq!(ci["terminal_tools"], json!(["accord_supply_field"]), "{ci}");
    assert_eq!(ci["job"]["input"]["name"], "tracker");
    assert_eq!(ci["inputs"]["threats"]["risk_level"], "high", "{ci}");
    let e = w
        .call(
            "accord_supply_field",
            json!({"name": "tracker", "value": "nope"}),
        )
        .await
        .expect_err("not a url");
    assert_eq!(e.code, "validation", "{e:?}");
    Env::call(
        &w,
        "accord_supply_field",
        json!({"name": "tracker", "value": "https://tracker.example/1"}),
    )
    .await;
    env.finish(&s, OutcomeKind::Succeeded);
    // The record exposes the published data.
    let b = env.eng.board(&obj).expect("board");
    let p = b.published_for("threats").expect("published");
    let rec = Env::call(&user, "accord_record", json!({"id": p.rec.id})).await;
    assert_eq!(
        rec["record"]["data"]["supplied"]["tracker"], "https://tracker.example/1",
        "{rec}"
    );
    assert!(
        env.jobs(&obj, Some(JobState::Queued))
            .iter()
            .any(|j| j.kind == JobKind::Custom)
    );

    // ---- a talk_to request carries its `max` into the proposed change.
    let c = next_job(&env, &obj, JobKind::Custom);
    let w = env.client(&c.token).await;
    let r = Env::call(
        &w,
        "accord_request_interface",
        json!({"kind": "talk_to", "target": "threats", "max": 2, "why": "ask about threats"}),
    )
    .await;
    assert_eq!(r["accepted"], true, "{r}");
    let qid = interface_question(&env, &obj)["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let rec = Env::call(&user, "accord_record", json!({"id": qid})).await;
    let req = &rec["record"]["data"]["interface"]["request"];
    assert_eq!(req["max"], 2, "{rec}");
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_document_fields_in_checkin() {
    let env = Env::new().await;
    install(&env);
    let user = env.user().await;
    let obj = start(&env, &user).await;
    let author = next_job(&env, &obj, JobKind::Custom);
    let worker = env.client(&author.token).await;
    let approved_body = "x".repeat(64 * 1024);
    Env::call(
        &worker,
        "accord_submit_output",
        json!({"title": "T", "summary": "S", "body": approved_body, "data": {"risk_level": "high"}}),
    )
    .await;
    env.finish(&author, OutcomeKind::Succeeded);

    let board = env.eng.board(&obj).unwrap();
    let output = board.output_for_phase("threats").unwrap();
    let mut legacy = output.data.clone();
    legacy.data = Some(json!({
        "title": "legacy title",
        "summary": "legacy summary",
        "body": "legacy body",
        "risk_level": "high",
    }));
    env.eng
        .exec(|tx| {
            tx.update_record(
                &output.rec.id,
                Some(output.rec.rev),
                "",
                Some(&serde_json::to_value(legacy).unwrap()),
                "user",
                &accord_core::ids::new_request_id(),
            )?;
            Ok(())
        })
        .unwrap();

    let consumer = next_job(&env, &obj, JobKind::Custom);
    let worker = env.client(&consumer.token).await;
    let checkin = Env::call(&worker, "accord_checkin", json!({})).await;
    assert_eq!(
        checkin["inputs"]["threats"],
        json!({"title": "T", "summary": "S", "body": approved_body, "risk_level": "high"})
    );
    let documents = checkin["records"].as_array().unwrap();
    let output = documents
        .iter()
        .find(|record| record["kind"] == "output")
        .unwrap();
    assert_eq!(
        output["data"]["data"],
        json!({"risk_level": "high"}),
        "{output}"
    );
}
