//! Area E (communication): the whole system as an app. The app authors a plan
//! with typed outputs/inputs, `talk_to`, a consultation chain, `human.when` and
//! a widened manager through the configuration tools only; validates,
//! previews, saves and makes it the project's default; then runs an objective
//! to completion with the fake worker, answering the inbox as the user, and
//! reads the story back from the board.

mod common;
mod comms;

use std::time::Duration;

use comms::*;
use serde_json::{Value, json};

use common::App;

const PLAN: &str = include_str!("journey_plan.yaml");

fn control() -> Value {
    json!({
        "data": {
            "research": {"sources_count": 3},
            "design": {"risk": "high", "breaking": false},
        },
        "verdicts": {"review": "challenge"},
        "rulings": {"design": "side_with_author"},
        "questions": {"implement": [
            {"title": "Which flavour?", "context": "The repository could go either way.", "recommendation": "v",
             "options": [{"key": "v", "label": "Vanilla"}, {"key": "c", "label": "Chocolate"}]}]},
        "consults": {
            "implement": [{"phase": "design", "question": "Is the overview section binding?", "context": "I am about to code it", "blocks": "result"}],
            "consult:design": [{"phase": "research", "question": "How many sources back the overview?", "blocks": "result"}],
        },
        "interface_requests": {"implement": [{
            "kind": "field", "from_phase": "design", "name": "owner", "field": {"type": "str"},
            "why": "the commit message names the owner", "without_it": "leave it out"}]},
    })
}

async fn journey(rig: &Rig, mut app: App) {
    let t = app.name();
    rig.fe.set_control(&control());

    // ---- 1. author: guide, validate, preview, save, project default.
    let guide = app.call("accord_plan_guide", json!({})).await;
    let guide = guide.ok("guide").clone();
    let text = guide["guide"].as_str().unwrap();
    for needle in ["outputs", "inputs", "talk_to", "manager", "human"] {
        assert!(text.contains(needle), "[{t}] the guide explains {needle}");
    }
    let v = app
        .call("accord_validate_plan", json!({"yaml": PLAN}))
        .await;
    let v = v.ok("validate");
    assert_eq!(v["valid"], true, "[{t}] {v}");
    // An invalid variant is refused with a path.
    let bad = PLAN.replace("design.risk, design.breaking", "design.nonexistent");
    let v = app.call("accord_validate_plan", json!({"yaml": bad})).await;
    let v = v.ok("validate bad");
    assert_eq!(v["valid"], false);
    assert!(
        v["problems"].to_string().contains("nonexistent"),
        "[{t}] {v}"
    );
    let saved = app
        .call(
            "accord_save_plan",
            json!({"yaml": bad, "message": "should be refused"}),
        )
        .await;
    assert_eq!(
        saved.code("saving invalid"),
        "invalid",
        "[{t}] {}",
        saved.body
    );

    // preview at every difficulty
    for diff in ["trivial", "small", "medium", "large"] {
        let p = app
            .call(
                "accord_preview_plan",
                json!({"yaml": PLAN, "difficulty": diff}),
            )
            .await;
        let p = p.ok("preview");
        let e = &p["entries"][0];
        assert_eq!(e["difficulty"], diff);
        let phases = e["resolved"]["phases"].as_array().unwrap();
        let ids: Vec<&str> = phases.iter().map(|x| x["id"].as_str().unwrap()).collect();
        assert_eq!(
            ids,
            ["research", "design", "implement", "verify"],
            "[{t}] {diff}"
        );
        let ph = |id: &str| phases.iter().find(|x| x["id"] == id).unwrap();
        assert_eq!(
            ph("research")["outputs"]["declared"]["sources_count"]["type"],
            "int",
            "[{t}] outputs are shown"
        );
        assert_eq!(
            ph("design")["outputs"]["declared"]["risk"]["values"],
            json!(["low", "high"])
        );
        let design_in = ph("design")
            .get("inputs")
            .or_else(|| ph("design").get("handoff"))
            .expect("inputs shown");
        assert_eq!(
            design_in,
            &json!(["objective", "criteria", "research.sources_count"]),
            "[{t}] inputs are shown"
        );
        assert_eq!(
            ph("design")["talk_to"][0]["target"]["phase"],
            "research",
            "[{t}] talk_to is shown"
        );
        assert_eq!(ph("implement")["talk_to"][0]["max"], 3);
        assert_eq!(ph("design")["human"]["approve"], "when");
        assert_eq!(
            ph("design")["human"]["when"][0]["output"]["risk"],
            json!(["high"]),
            "[{t}] human.when is shown"
        );
        // effective chain
        assert_eq!(
            e["effective_no_accord"]["implement"]["check"],
            json!([{"consult": "design"}, "ask_human"]),
            "[{t}]"
        );
        assert_eq!(
            e["effective_no_accord"]["verify"]["corrections"],
            json!([{"consult": "design"}, "ask_human"])
        );
        assert_eq!(e["effective_no_accord"]["design"]["check"], "ask_human");
        // manager
        let m = &e["resolved"]["manager"];
        assert_eq!(m["enabled"], true);
        assert_eq!(m["max_turns"], 50);
        assert_eq!(m["agent"]["name"], "mgr");
        assert_eq!(m["can"].as_array().unwrap().len(), 7);
        assert!(
            m["can"].to_string().contains("approve_phases")
                && m["can"].to_string().contains("rule_disputes"),
            "[{t}] {m}"
        );
    }
    // skipping a consulted phase passes the step over
    let p = app.call("accord_preview_plan", json!({"yaml": PLAN.replace("agent: researcher", "agent: researcher\n    optional: true"), "difficulty": "small", "skip_phases": ["research"]})).await;
    let p = p.ok("preview with skip");
    let ids: Vec<String> = p["entries"][0]["resolved"]["phases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| s(&x["id"]))
        .collect();
    assert_eq!(ids, ["design", "implement", "verify"], "[{t}] {p}");
    assert!(
        !p["entries"][0]["resolved"]["phases"][0]["handoff"]
            .to_string()
            .contains("research.sources_count"),
        "[{t}] inputs that name a skipped phase are dropped: {p}"
    );

    let before = config_commits(&rig.home());
    app.call("accord_save_plan", json!({"yaml": PLAN, "message": "Journey plan: typed data and a widened manager", "via": "app"})).await.ok("save");
    assert_eq!(
        config_commits(&rig.home()),
        before + 1,
        "[{t}] one commit per save"
    );
    let repo = rig.sb.trusted_repo(&rig.home()).await;
    app.call("accord_save_project", json!({"project": {"name": "journey", "repo": repo, "plan": "journey-full", "notes": "System test project"}, "message": "Make the journey plan the default here", "via": "app"})).await.ok("save project");
    let proj = app.call("accord_get_project", json!({"repo": repo})).await;
    assert_eq!(
        proj.ok("get project")["project"]["plan"],
        "journey-full",
        "[{t}] {}",
        proj.body
    );
    let list = app.call("accord_list_plans", json!({})).await;
    let list = list.ok("list plans").to_string();
    assert!(
        list.contains("journey-full") && list.contains("Typed data, consultations"),
        "[{t}] {list}"
    );

    // ---- 2. run an objective with no plan argument: the project default applies.
    let r = app
        .call("accord_start_objective", json!({
            "title": "Journey", "description": "Add the file; mind the owner.", "repo_path": repo,
            "criteria": [{"text": "the file exists"}], "request_id": format!("journey-{t}"),
        }))
        .await;
    let obj = r.ok("start")["objective_id"].as_str().unwrap().to_owned();
    let mut answered: Vec<(String, String)> = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        let (state, _, _) = rig.user.objective_state(&obj).await;
        if state == "completed" {
            break;
        }
        assert!(
            !matches!(state.as_str(), "failed" | "cancelled" | "blocked"),
            "[{t}] objective {state}: {}",
            rig.user.activity(&obj).await
        );
        assert!(
            std::time::Instant::now() < deadline,
            "[{t}] journey did not finish; open: {:?}; state {state}",
            app_questions(&mut app, &obj).await
        );
        for q in app_questions(&mut app, &obj).await {
            let esc = s(&q["escalation"]);
            let title = s(&q["title"]);
            let args = match esc.as_str() {
                "phase_approval" => json!({"option_key": "approve"}),
                "interface_request" => json!({"option_key": "add_and_save"}),
                "acceptance" => json!({"option_key": "accept"}),
                "review_cycles" | "design_rounds" | "correction_rounds" => {
                    json!({"option_key": "accept"})
                }
                "" => json!({"option_key": "v", "text": "plain is fine"}),
                other => panic!("[{t}] unexpected inbox item {other}: {q}"),
            };
            let o = answer(
                &mut app,
                q["id"].as_str().unwrap(),
                &format!("j-{t}-{}", q["id"].as_str().unwrap()),
                args,
            )
            .await;
            o.ok(&format!("answer {title}"));
            answered.push((
                if esc.is_empty() {
                    "agent_question".into()
                } else {
                    esc
                },
                title,
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    rig.user.wait_jobs_idle(&obj).await;
    let kinds: Vec<&str> = answered.iter().map(|(k, _)| k.as_str()).collect();
    for want in [
        "phase_approval",
        "agent_question",
        "interface_request",
        "review_cycles",
        "acceptance",
    ] {
        assert!(
            kinds.contains(&want),
            "[{t}] the user was asked for {want}: {answered:?}"
        );
    }
    assert_eq!(
        kinds.iter().filter(|k| **k == "agent_question").count(),
        1,
        "[{t}] {answered:?}"
    );
    assert_eq!(kinds.iter().filter(|k| **k == "acceptance").count(), 1);
    assert_eq!(
        kinds.last(),
        Some(&"acceptance"),
        "acceptance comes last: {answered:?}"
    );

    // ---- 3. the board tells the story.
    let ov = app
        .call(
            "accord_board",
            json!({"objective_id": obj, "view": "overview"}),
        )
        .await;
    let ov = ov.ok("overview").clone();
    assert_eq!(ov["state"], "completed");
    assert_eq!(ov["readiness"], "ready");
    assert_eq!(ov["plan"]["name"], "journey-full", "[{t}]");
    assert_eq!(
        ov["plan_decisions"][0]["source"], "project_default",
        "[{t}] the project default chose the plan: {}",
        ov["plan_decisions"]
    );
    // published data of every phase
    let pubd = &ov["published"];
    assert_eq!(pubd["research"]["sources_count"], 3, "[{t}] {pubd}");
    assert_eq!(pubd["design"]["risk"], "high");
    assert_eq!(pubd["design"]["breaking"], false);
    assert_eq!(
        pubd["design"]["owner"], "supplied owner",
        "[{t}] the supplied field is published: {pubd}"
    );
    let tasks = pubd["implement"]["tasks"].as_object().unwrap();
    assert_eq!(tasks.len(), 1);
    let task = tasks.values().next().unwrap();
    assert!(
        task["files"].as_array().unwrap().len() == 1 && task["head"].as_str().unwrap().len() >= 7
    );
    assert!(pubd["verify"]["criteria"].is_object(), "[{t}] {pubd}");
    // decisions: consultations (asker, target, who answered), the ruling, the manager
    let dv = app
        .call(
            "accord_board",
            json!({"objective_id": obj, "view": "decisions"}),
        )
        .await;
    let dv = dv.ok("decisions").clone();
    let cons = dv["consultations"].as_array().unwrap();
    assert_eq!(
        cons.len(),
        3,
        "[{t}] implement->design, design->research (onward), the dispute -> design: {}",
        dv["consultations"]
    );
    assert!(cons.iter().all(|c| c["state"] == "answered"), "{cons:?}");
    let targets: Vec<(String, String)> = cons
        .iter()
        .map(|c| (s(&c["asker_phase"]), s(&c["consulted"])))
        .collect();
    for want in [("implement", "design"), ("design", "research")] {
        assert!(
            targets
                .iter()
                .any(|(a, b)| (a.as_str(), b.as_str()) == want),
            "[{t}] consultation {want:?} in {targets:?}"
        );
    }
    assert!(
        cons.iter().any(|c| c["dispute"].is_object()),
        "[{t}] the review dispute went to the design phase: {cons:?}"
    );
    let rulings = dv["rulings"].as_array().unwrap();
    assert_eq!(rulings.len(), 1, "[{t}] one ruling: {rulings:?}");
    assert!(
        rulings[0].to_string().contains("side_with_author"),
        "{rulings:?}"
    );
    let mgr = dv["manager"].as_array().unwrap();
    let reqs: Vec<&Value> = mgr.iter().filter(|e| e["trigger"].is_string()).collect();
    assert!(
        !reqs.is_empty(),
        "[{t}] the widened manager was active: {mgr:?}"
    );
    for ph in ["research", "design", "implement"] {
        assert!(
            reqs.iter().any(|r| r["trigger"] == "phase_done"
                && r["refs"] == json!([ph])
                && r["state"] == "answered"),
            "[{t}] a digest after phase {ph}: {reqs:?}"
        );
    }
    assert!(
        reqs.iter()
            .any(|r| r["trigger"] == "inbox" && r["state"] == "answered"),
        "[{t}] inbox items were handed to the manager: {reqs:?}"
    );
    // Only requests overtaken by the end of the objective may have failed, and say why.
    for r in reqs.iter().filter(|r| r["state"] != "answered") {
        assert_eq!(r["state"], "failed", "[{t}] {r}");
        assert_eq!(r["failure"], "the objective is completed", "[{t}] {r}");
    }
    let answered_titles = dv["answered_questions"].to_string();
    assert!(
        answered_titles.contains("Which flavour?") && answered_titles.contains("owner"),
        "[{t}] {answered_titles}"
    );
    // work: nothing waiting any more; tickets all answered
    let wv = app
        .call("accord_board", json!({"objective_id": obj, "view": "work"}))
        .await;
    let wv = wv.ok("work").clone();
    assert!(
        wv["waiting_jobs"].is_null() || wv["waiting_jobs"] == json!([]),
        "[{t}] {wv}"
    );
    assert!(
        wv["tickets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|x| x["state"] != "open"),
        "{}",
        wv["tickets"]
    );
    // the configuration history: the plan, the project and the saved interface, by their authors
    let hist = app
        .call(
            "accord_config_history",
            json!({"file": "plans/journey-full.yaml"}),
        )
        .await;
    let hist = hist.ok("history").to_string();
    assert!(hist.contains("Journey plan: typed data"), "[{t}] {hist}");
    assert!(
        hist.contains(&obj),
        "[{t}] the saved interface names the objective: {hist}"
    );
    let plan_now = app
        .call("accord_get_plan", json!({"name": "journey-full"}))
        .await;
    assert!(
        plan_now.ok("get")["yaml"]
            .as_str()
            .unwrap()
            .contains("owner: {type: str}"),
        "[{t}] the user-approved field is in the plan file"
    );
    common::fsck(&rig.home());
    assert_eq!(common::status(&rig.home()), "");
    // no duplicates anywhere; the working agents were never re-run needlessly
    let events = rig.user.all_events(&obj).await;
    accord_systest::check_no_duplicate_records(&events);
    assert!(
        rig.runs_of("manage").len() >= 2,
        "[{t}] manager ran for digests"
    );
    let act = rig.user.activity(&obj).await;
    assert!(
        act["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|j| j["kind"] != "manage")
            .all(|j| j["state"] == "succeeded"),
        "[{t}] {}",
        act["jobs"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_authors_saves_defaults_and_runs_a_whole_objective_over_stdio() {
    let rig = Rig::new().await;
    let app = rig.stdio().await;
    journey(&rig, app).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_authors_saves_defaults_and_runs_a_whole_objective_over_http() {
    let rig = Rig::new().await;
    let app = App::Http(rig.d.api().await);
    journey(&rig, app).await;
}
