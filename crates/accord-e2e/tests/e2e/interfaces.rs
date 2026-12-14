//! Interface requests (docs/PLANS.md "Asking for a new interface"), probed
//! through real processes: the four answers, saving to the plan file,
//! refusals that never reach the user, the per-phase bound, supply jobs on
//! finished phases and a `talk_to` request followed by a real consultation.

use serde_json::{Value, json};

use crate::adv::*;
use crate::chk;
use crate::harness::*;
use crate::kv::*;

const IFC_PLAN: &str = r#"# keep: header comment
version: 1
name: ifc
description: Interface requests.
acceptance: none
kinds:
  audit: {description: An audit., produces: document, instructions: Audit.}
  notes: {description: Notes., produces: document, instructions: Notes.}
@AGENTS@
phases:
  # keep: the audit comes first
  - id: audit
    kind: audit
    agent: security
    outputs:
      risk: {type: enum, values: [low, high]}   # keep: risk comment
@AUDIT_EXTRA@
  - id: notes
    kind: notes
    agent: writer
    inputs: [objective, audit.risk]
@NOTES_EXTRA@
"#;

fn ifc_plan(name: &str, audit_extra: &str, notes_extra: &str, defaults: &str) -> String {
    let mut s = IFC_PLAN
        .replace("@AGENTS@", AGENTS)
        .replace("name: ifc", &format!("name: {name}"))
        .replace("@AUDIT_EXTRA@", audit_extra)
        .replace("@NOTES_EXTRA@", notes_extra);
    if !defaults.is_empty() {
        s = s.replace(
            "acceptance: none\n",
            &format!("acceptance: none\n{defaults}\n"),
        );
    }
    s
}

fn owner_request(name: &str) -> Value {
    json!({"kind": "field", "from_phase": "audit", "name": name,
           "field": {"type": "str", "description": "who owns the risk"},
           "why": "the notes name the owner of the risk",
           "without_it": "leave the owner out"})
}

fn base_scenario() -> accord_e2e::scenario::Scenario {
    let mut sc = kv_scenario();
    // First try carries `owner` (accepted only once the field is declared).
    sc.custom_data.insert(
        "audit".into(),
        vec![
            json!({"risk": "high", "owner": "AUDIT-OWNER"}),
            json!({"risk": "high"}),
        ],
    );
    sc.supply_values
        .insert("owner".into(), json!("SUPPLIED-OWNER"));
    sc
}

fn config_log(e: &Env) -> Vec<String> {
    e.git(&e.config_dir(), &["log", "--format=%H%x1f%s%x1f%b%x1e"])
        .split('\u{1e}')
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .collect()
}

fn plan_file(e: &Env, name: &str) -> String {
    must(
        std::fs::read_to_string(e.config_dir().join("plans").join(format!("{name}.yaml"))),
        "read plan file",
    )
}

fn ifc_questions(e: &Env) -> Vec<Value> {
    e.questions(true)
        .into_iter()
        .filter(|q| q.s("escalation") == "interface_request")
        .collect()
}

fn wait_ifc(e: &Env) -> Value {
    e.wait_question(LONG_WAIT, |q| q.s("escalation") == "interface_request")
}

/// 4a. "Add for this objective": the resolved plan of this objective is
///     amended (a supply job publishes the value on the finished phase),
///     the plan file and the configuration history are untouched, and a
///     NEW objective does not have the field.
#[test]
fn add_for_this_objective_leaves_the_file_and_later_objectives_alone() {
    let mut sc = base_scenario();
    sc.interface_requests
        .insert("notes".into(), vec![owner_request("owner")]);
    let mut e = new_env(sc);
    let yaml = ifc_plan("ifc_add", "", "", "");
    e.plan_save("ifc_add", &yaml);
    let before_file = plan_file(&e, "ifc_add");
    let before_log = config_log(&e).len();
    e.start_plan("one", Some("ifc_add"), None, &[]);
    let q = wait_ifc(&e);
    let keys = Env::option_keys(&q);
    let mut s = Soft::new();
    for k in ["add", "add_and_save", "answer", "decline"] {
        chk!(s, contains(&keys, k), "option {k} in {keys:?}");
    }
    chk!(
        s,
        q["interface"].s("diff").contains("owner") && q.s("context").contains("```diff"),
        "the question shows the YAML diff: {q}"
    );
    e.answer(q.s("id"), "add", None);
    e.wait_completed(LONG_WAIT);
    // Plan file and history untouched.
    chk!(
        s,
        plan_file(&e, "ifc_add") == before_file,
        "the plan file changed"
    );
    chk!(
        s,
        config_log(&e).len() == before_log,
        "a commit was made for 'add'"
    );
    // The finished phase was not redone: one audit run plus one supply job.
    chk!(
        s,
        custom_runs(&e, "audit").len() == 1,
        "audit ran {} times",
        custom_runs(&e, "audit").len()
    );
    let sup = e.trace_for("supply");
    chk!(
        s,
        sup.len() == 1 && sup[0].result == "field=owner",
        "supply runs: {}",
        sup.len()
    );
    let ov = e.overview();
    chk!(
        s,
        ov["published"]["audit"]["owner"] == "SUPPLIED-OWNER",
        "published audit: {}",
        ov["published"]["audit"]
    );
    chk!(
        s,
        ov["plan"]["amendments"].as_array().is_some_and(|a| a
            .iter()
            .any(|c| c["change"] == "output" && c["name"] == "owner")),
        "amendments: {}",
        ov["plan"]["amendments"]
    );
    // A new objective on the same plan has no such field: its audit refuses
    // `owner` and the author falls back to the data without it.
    e.start_plan("two", Some("ifc_add"), None, &[]);
    e.wait_completed(LONG_WAIT);
    let ov2 = e.overview();
    chk!(
        s,
        ov2["published"]["audit"].get("owner").is_none()
            && ov2["plan"]["amendments"]
                .as_array()
                .is_none_or(|a| a.is_empty()),
        "a new objective must not have the field: {}",
        ov2["published"]["audit"]
    );
    let audit_runs = custom_runs(&e, "audit");
    chk!(
        s,
        audit_runs
            .last()
            .is_some_and(|t| t.refusals.len() == 1 && t.refusals[0].contains("data.owner")),
        "second objective's audit should have `owner` refused: {:?}",
        audit_runs.last().map(|t| &t.refusals)
    );
    s.finish(&e);
}

/// 4b. "Add and save": the plan file is changed in place (its comments
///     kept), committed in the configuration repository naming the objective
///     and asking phase, and a NEW objective has the field.
#[test]
fn add_and_save_commits_in_place_and_a_new_objective_has_the_field() {
    let mut sc = base_scenario();
    sc.interface_requests
        .insert("notes".into(), vec![owner_request("owner")]);
    let mut e = new_env(sc);
    e.plan_save("ifc_save", &ifc_plan("ifc_save", "", "", ""));
    let before_log = config_log(&e).len();
    e.start_plan("one", Some("ifc_save"), None, &[]);
    let q = wait_ifc(&e);
    let save = q
        .a("options")
        .iter()
        .find(|o| o.s("key") == "add_and_save")
        .cloned()
        .unwrap_or_default();
    let mut s = Soft::new();
    chk!(
        s,
        save.s("consequences").contains("in place")
            && !save.s("consequences").contains("comments are lost"),
        "the question must say the file is edited in place: {save}"
    );
    e.answer(q.s("id"), "add_and_save", None);
    e.wait_completed(LONG_WAIT);

    let log = config_log(&e);
    chk!(
        s,
        log.len() == before_log + 1,
        "one commit expected, log has {} (was {before_log})",
        log.len()
    );
    let newest = log.first().cloned().unwrap_or_default();
    chk!(
        s,
        newest.contains(&e.obj) && newest.contains("notes") && newest.contains("owner"),
        "the commit message must name the objective, the asking phase and the field: {newest}"
    );
    let file = plan_file(&e, "ifc_save");
    for keep in [
        "# keep: header comment",
        "# keep: the audit comes first",
        "# keep: risk comment",
    ] {
        chk!(
            s,
            file.contains(keep),
            "the saved plan lost the comment {keep:?}:\n{file}"
        );
    }
    chk!(
        s,
        file.contains("owner"),
        "the saved plan has no owner field:\n{file}"
    );
    let valid = e.json(&["plan", "show", "ifc_save", "--json"]);
    chk!(
        s,
        valid["problems"].as_array().is_none_or(|p| p.is_empty()),
        "saved plan invalid: {valid}"
    );
    // The answer's explicit-inputs side: notes lists its inputs, so the
    // saved plan also lists audit.owner there.
    chk!(
        s,
        file.contains("audit.owner"),
        "the asker's inputs entry is missing:\n{file}"
    );

    // A NEW objective: the audit now must publish `owner`, notes receives it.
    e.start_plan("two", Some("ifc_save"), None, &[]);
    e.wait_completed(LONG_WAIT);
    let ov2 = e.overview();
    chk!(
        s,
        ov2["published"]["audit"]["owner"] == "AUDIT-OWNER",
        "new objective publishes owner: {}",
        ov2["published"]["audit"]
    );
    let notes = custom_runs(&e, "notes");
    if let Some(t) = notes.last() {
        let c = trace_inputs(t);
        chk!(
            s,
            c["audit"]["owner"] == "AUDIT-OWNER",
            "notes of the new objective: {c}"
        );
    }
    chk!(
        s,
        e.trace_for("supply").len() == 1,
        "the new objective needs no supply job (one in total): {}",
        e.trace_for("supply").len()
    );
    s.finish(&e);
}

/// 4c. A flow-style layout cannot be edited in place: the question says the
///     file is rewritten and the comments lost; saving does what it says.
#[test]
fn add_and_save_says_when_the_file_is_rewritten_and_comments_are_lost() {
    let mut sc = base_scenario();
    sc.interface_requests
        .insert("notes".into(), vec![owner_request("owner")]);
    let mut e = new_env(sc);
    // Everything on one line per phase, outputs in flow style.
    let yaml = ifc_plan("ifc_flow", "", "", "").replace(
        "  - id: audit\n    kind: audit\n    agent: security\n    outputs:\n      risk: {type: enum, values: [low, high]}   # keep: risk comment\n",
        "  - {id: audit, kind: audit, agent: security, outputs: {risk: {type: enum, values: [low, high]}}}\n",
    );
    e.plan_save("ifc_flow", &yaml);
    e.start_plan("one", Some("ifc_flow"), None, &[]);
    let q = wait_ifc(&e);
    let opts = q.a("options");
    let save = opts.iter().find(|o| o.s("key") == "add_and_save");
    let mut s = Soft::new();
    let Some(save) = save else {
        s.push(format!(
            "add_and_save not offered for a flow-style plan: {q}"
        ));
        s.finish(&e);
        return;
    };
    let says_lost = save.s("consequences").contains("comments are lost");
    e.answer(q.s("id"), "add_and_save", None);
    e.wait_completed(LONG_WAIT);
    let file = plan_file(&e, "ifc_flow");
    let kept = file.contains("# keep: header comment");
    chk!(
        s,
        says_lost != kept,
        "the question said comments are lost = {says_lost}, the file keeps them = {kept}:\n{file}"
    );
    chk!(
        s,
        file.contains("owner"),
        "the saved plan has no owner:\n{file}"
    );
    s.finish(&e);
}

/// 4d. "Answer directly": the user supplies the value once; no plan change,
///     no commit, the asker reads it from its inputs. A wrong value is
///     refused and the question stays open.
#[test]
fn answer_directly_gives_the_value_once_and_changes_no_plan() {
    let mut sc = base_scenario();
    sc.interface_requests.insert(
        "notes".into(),
        vec![
            json!({"kind": "field", "from_phase": "audit", "name": "level",
                    "field": {"type": "enum", "values": ["a", "b"]},
                    "why": "need the level", "without_it": "guess"}),
        ],
    );
    let mut e = new_env(sc);
    e.plan_save("ifc_ans", &ifc_plan("ifc_ans", "", "", ""));
    let before_log = config_log(&e).len();
    e.start_plan("one", Some("ifc_ans"), None, &[]);
    let q = wait_ifc(&e);
    let mut s = Soft::new();
    // A value outside the enum is refused; the question stays open.
    let bad = e.cli(&["answer", q.s("id"), "--option", "answer", "--text", "zzz"]);
    chk!(
        s,
        !bad.ok,
        "a value outside the field's enum was accepted: {} {}",
        bad.out,
        bad.err
    );
    chk!(
        s,
        e.questions(false).iter().any(|x| x.s("id") == q.s("id")),
        "the question closed after a refused answer"
    );
    e.answer(q.s("id"), "answer", Some("b"));
    e.wait_completed(LONG_WAIT);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["amendments"]
            .as_array()
            .is_none_or(|a| a.is_empty()),
        "answering directly changed the plan: {}",
        ov["plan"]["amendments"]
    );
    chk!(s, config_log(&e).len() == before_log, "a commit was made");
    chk!(
        s,
        e.trace_for("supply").is_empty(),
        "no supply job for a direct answer"
    );
    let notes = custom_runs(&e, "notes");
    chk!(s, notes.len() == 2, "notes runs: {}", notes.len());
    if let Some(t) = notes.last() {
        chk!(
            s,
            t.prompt.contains("answered directly") && t.prompt.contains("inputs.audit.level"),
            "the prompt should point at inputs.audit.level"
        );
        let c = trace_inputs(t);
        chk!(
            s,
            c["audit"]["level"] == "b",
            "the direct answer is in the check-in inputs: {c}"
        );
    }
    s.finish(&e);
}

/// 4e. "Decline" with text: the text reaches the agent; repeating the same
///     request is refused and never asks the user again.
#[test]
fn decline_hands_the_text_over_and_a_repeat_is_refused() {
    let mut sc = base_scenario();
    sc.interface_requests
        .insert("notes".into(), vec![owner_request("owner")]);
    // The second (resumed) run repeats the request.
    sc.raw_calls.push(probe(
        "repeat",
        "custom",
        "notes",
        "accord_request_interface",
        owner_request("owner"),
    ));
    if let Some(c) = sc.raw_calls.last_mut() {
        c.run = 1;
    }
    let mut e = new_env(sc);
    e.plan_save("ifc_dec", &ifc_plan("ifc_dec", "", "", ""));
    e.start_plan("one", Some("ifc_dec"), None, &[]);
    let q = wait_ifc(&e);
    e.answer(
        q.s("id"),
        "decline",
        Some("No owners in this repository, leave it out."),
    );
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let notes = custom_runs(&e, "notes");
    chk!(s, notes.len() == 2, "notes runs: {}", notes.len());
    if let Some(t) = notes.last() {
        chk!(
            s,
            t.prompt.contains("No owners in this repository") && t.prompt.contains("declined"),
            "the decline text must reach the agent"
        );
        match raw(t, "repeat") {
            Some(r) => chk!(
                s,
                !r.ok && r.message.contains("declined"),
                "a repeat of a declined request must be refused: {r:?}"
            ),
            None => s.push("no outcome for the repeat".into()),
        }
    }
    chk!(
        s,
        ifc_questions(&e).len() == 1,
        "the repeat reached the user: {} interface questions",
        ifc_questions(&e).len()
    );
    chk!(
        s,
        e.trace_for("supply").is_empty(),
        "no supply after a decline"
    );
    s.finish(&e);
}

/// 4f. Refused requests never reach the user (unknown phase, a later phase
///     supplying an earlier one, a name taken with another type, a bad
///     declaration, a talk_to to the phase itself), "already available" does
///     not either and does not count; the bound counts only requests that
///     reached the user (default 3): the fourth is refused.
#[test]
fn refused_and_redundant_requests_never_reach_the_user_and_the_bound_holds() {
    let mut sc = base_scenario();
    let field = |name: &str| owner_request(name);
    let mut reqs = vec![
        // unknown supplying phase
        json!({"kind": "field", "from_phase": "ghost", "name": "x", "field": {"type": "str"}, "why": "w"}),
        // a later phase cannot supply an earlier one (audit asks notes)
        json!({"kind": "field", "from_phase": "notes", "name": "x", "field": {"type": "str"}, "why": "w"}),
        // `risk` is already an enum: same name, another type
        json!({"kind": "field", "from_phase": "audit", "name": "risk", "field": {"type": "int"}, "why": "w"}),
        // a broken declaration
        json!({"kind": "field", "from_phase": "audit", "name": "x", "field": {"type": "enum"}, "why": "w"}),
        // no reason
        json!({"kind": "field", "from_phase": "audit", "name": "x", "field": {"type": "str"}, "why": " "}),
        // talk_to to the asking phase itself
        json!({"kind": "talk_to", "target": "notes", "why": "w"}),
        // already published with the same type
        json!({"kind": "field", "from_phase": "audit", "name": "risk",
               "field": {"type": "enum", "values": ["low", "high"]}, "why": "w"}),
    ];
    // Three that reach the user, then the fourth.
    reqs.push(field("owner_a"));
    reqs.push(field("owner_b"));
    reqs.push(field("owner_c"));
    reqs.push(field("owner_d"));
    sc.interface_requests.insert("notes".into(), reqs);
    let mut e = new_env(sc);
    e.plan_save("ifc_bound", &ifc_plan("ifc_bound", "", "", ""));
    e.start_plan("one", Some("ifc_bound"), None, &[]);
    let _ = wait_ifc(&e);
    // Three questions are open; decline them all to let notes finish.
    e.wait_until("three interface questions", LONG_WAIT, || {
        ifc_questions(&e).len() == 3
    });
    for q in e.questions(false) {
        if q.s("escalation") == "interface_request" {
            e.answer(q.s("id"), "decline", None);
        }
    }
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let notes = custom_runs(&e, "notes");
    let t = notes.first();
    let out: Vec<String> = t.map(|t| t.interface.clone()).unwrap_or_default();
    chk!(s, out.len() == 11, "11 outcomes expected, got {out:?}");
    if out.len() == 11 {
        for (i, what) in [
            "unknown phase",
            "later phase supplies an earlier one",
            "same name another type",
            "broken declaration",
            "no reason",
            "talk_to to itself",
        ]
        .iter()
        .enumerate()
        {
            chk!(s, out[i].starts_with("error:"), "{what}: {}", out[i]);
        }
        chk!(
            s,
            out[6].starts_with("already_available:"),
            "already available: {}",
            out[6]
        );
        for (i, o) in out.iter().enumerate().skip(7).take(3) {
            chk!(s, o == "accepted", "request {i} should reach the user: {o}");
        }
        chk!(
            s,
            out[10].starts_with("error:"),
            "the fourth request exceeds the bound: {}",
            out[10]
        );
    }
    chk!(
        s,
        ifc_questions(&e).len() == 3,
        "only the three valid requests reach the user, got {}",
        ifc_questions(&e).len()
    );
    s.finish(&e);
}

/// 4g. `max_interface_requests: 0` turns the tool off for the phase: it is
///     not offered and a call is refused.
#[test]
fn max_interface_requests_zero_turns_the_tool_off() {
    let mut sc = base_scenario();
    sc.interface_requests
        .insert("notes".into(), vec![owner_request("owner")]);
    let mut e = new_env(sc);
    let yaml = ifc_plan("ifc_off", "", "", "defaults:\n  max_interface_requests: 0");
    e.plan_save("ifc_off", &yaml);
    e.start_plan("one", Some("ifc_off"), None, &[]);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let notes = custom_runs(&e, "notes");
    chk!(s, notes.len() == 1, "notes ran {} times", notes.len());
    if let Some(t) = notes.first() {
        chk!(
            s,
            !contains(&t.tools, "accord_request_interface"),
            "the tool is still offered: {:?}",
            t.tools
        );
        chk!(
            s,
            t.interface.len() == 1 && t.interface[0].starts_with("error:"),
            "the call must be refused: {:?}",
            t.interface
        );
    }
    chk!(s, ifc_questions(&e).is_empty(), "the user was asked");
    s.finish(&e);
}

/// 4h. A request for a `talk_to` entry: before it is added the consultation
///     is refused; after "add" the same agent consults the phase and gets an
///     answer. A request for a target already reachable is "already
///     available"; one with a different `when` is refused.
#[test]
fn a_talk_to_request_then_a_real_consultation() {
    let mut sc = base_scenario();
    let consult = json!({"phase": "audit", "question": "Which endpoint is the riskiest?", "blocks": "result"});
    sc.interface_requests.insert(
        "notes".into(),
        vec![
            json!({"kind": "talk_to", "target": "audit", "when": "anytime",
                    "why": "I need to ask the auditor", "without_it": "guess"}),
        ],
    );
    // Run 0: consulting is not yet possible; run 1 (after "add"): it is.
    sc.raw_calls.push(probe(
        "consult_before",
        "custom",
        "notes",
        "accord_consult",
        consult.clone(),
    ));
    let mut after = probe(
        "consult_after",
        "custom",
        "notes",
        "accord_consult",
        consult,
    );
    after.run = 1;
    sc.raw_calls.push(after);
    sc.consult_replies.insert(
        "audit".into(),
        vec![accord_e2e::scenario::ConsultReply {
            answer: "The upload endpoint is the riskiest.".into(),
            ..Default::default()
        }],
    );
    let mut e = new_env(sc);
    e.plan_save("ifc_talk", &ifc_plan("ifc_talk", "", "", ""));
    e.start_plan("one", Some("ifc_talk"), None, &[]);
    e.wait_until("an interface question or an end", LONG_WAIT, || {
        !ifc_questions(&e).is_empty()
            || e.try_json(&["board", &e.obj, "overview"])
                .is_some_and(|v| v.s("state") == "completed")
    });
    let q = ifc_questions(&e).first().cloned().unwrap_or_else(|| {
        let outs: Vec<_> = custom_runs(&e, "notes")
            .iter()
            .map(|t| (t.interface.clone(), t.raw.clone()))
            .collect();
        panic!("the talk_to request never reached the user: {outs:?}")
    });
    let mut s = Soft::new();
    chk!(
        s,
        q.s("title").to_lowercase().contains("consult"),
        "title: {}",
        q.s("title")
    );
    e.answer(q.s("id"), "add", None);
    // The consultation now runs and parks notes until the auditor answers.
    e.wait_completed(LONG_WAIT);
    let notes = custom_runs(&e, "notes");
    chk!(s, notes.len() >= 2, "notes runs: {}", notes.len());
    if let Some(t) = notes.first() {
        chk!(
            s,
            raw(t, "consult_before").is_some_and(|r| !r.ok),
            "a consultation before the talk_to was added must be refused: {:?}",
            raw(t, "consult_before")
        );
    }
    let second = notes.get(1);
    chk!(
        s,
        second.is_some_and(|t| raw(t, "consult_after").is_some_and(|r| r.ok)),
        "the consultation after 'add' was refused: {:?}",
        second.and_then(|t| raw(t, "consult_after"))
    );
    let cons = records_of(&e.snapshot(), "consultation")
        .into_iter()
        .filter(|c| c.data.s("target") == "audit" && c.data.s("asker_phase") == "notes")
        .cloned()
        .collect::<Vec<_>>();
    chk!(
        s,
        cons.len() == 1 && cons[0].state == "answered",
        "one answered consultation notes -> audit: {:?}",
        cons.iter().map(|c| (&c.state, &c.data)).collect::<Vec<_>>()
    );
    chk!(
        s,
        e.trace_for("consult").len() == 1,
        "consult jobs: {}",
        e.trace_for("consult").len()
    );
    let last = notes.last();
    chk!(
        s,
        last.is_some_and(|t| t.tickets.contains("upload endpoint")),
        "the answer reached the asker's check-in: {:?}",
        last.map(|t| &t.tickets)
    );
    s.finish(&e);
}

/// 4i. A `talk_to` request for a target the asker already reaches with
///     `when: anytime` (or with the same `when`) changes nothing: "already
///     available", the user is not asked. One with a different `when` is
///     refused (also without asking the user).
#[test]
fn talk_to_requests_that_change_nothing_or_conflict_do_not_ask_the_user() {
    // Reachable `anytime`: any `when` is covered.
    let mut sc = base_scenario();
    sc.interface_requests.insert(
        "notes".into(),
        vec![
            json!({"kind": "talk_to", "target": "audit", "when": "anytime", "why": "again"}),
            json!({"kind": "talk_to", "target": "audit", "when": "no_accord", "why": "also"}),
        ],
    );
    let mut e = new_env(sc);
    let yaml = ifc_plan(
        "ifc_has_talk",
        "",
        "    talk_to:\n      - {phase: audit, when: anytime, max: 2}",
        "",
    );
    e.plan_save("ifc_has_talk", &yaml);
    e.start_plan("one", Some("ifc_has_talk"), None, &[]);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let out = custom_runs(&e, "notes")
        .first()
        .map(|t| t.interface.clone())
        .unwrap_or_default();
    chk!(
        s,
        out.len() == 2 && out.iter().all(|o| o.starts_with("already_available")),
        "anytime already reaches the target: {out:?}"
    );
    chk!(s, ifc_questions(&e).is_empty(), "the user was asked");
    s.finish(&e);
    drop(e);

    // Reachable only `no_accord`: the same `when` changes nothing, a
    // different one (`anytime`) is refused.
    let mut sc = base_scenario();
    sc.interface_requests.insert(
        "notes".into(),
        vec![
            json!({"kind": "talk_to", "target": "audit", "when": "no_accord", "why": "same"}),
            json!({"kind": "talk_to", "target": "audit", "when": "anytime", "why": "different"}),
        ],
    );
    let mut e = new_env(sc);
    let yaml = ifc_plan(
        "ifc_noacc",
        "",
        "    talk_to:\n      - {phase: audit, when: no_accord}",
        "",
    );
    e.plan_save("ifc_noacc", &yaml);
    e.start_plan("one", Some("ifc_noacc"), None, &[]);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let out = custom_runs(&e, "notes")
        .first()
        .map(|t| t.interface.clone())
        .unwrap_or_default();
    chk!(
        s,
        out.len() == 2 && out[0].starts_with("already_available") && out[1].starts_with("error:"),
        "same when: nothing to change; different when: refused: {out:?}"
    );
    chk!(s, ifc_questions(&e).is_empty(), "the user was asked");
    s.finish(&e);
}

/// 4j. A supply job on a finished phase does not reopen it or drop its
///     approvals (the phase needs the user's approval, which stands).
#[test]
fn a_supply_job_does_not_reopen_the_finished_phase_or_drop_its_approval() {
    let mut sc = base_scenario();
    sc.interface_requests
        .insert("notes".into(), vec![owner_request("owner")]);
    let mut e = new_env(sc);
    let yaml = ifc_plan("ifc_sup", "    human: {approve: always}\n", "", "");
    e.plan_save("ifc_sup", &yaml);
    e.start_plan("one", Some("ifc_sup"), None, &[]);
    let appr = e.wait_question(LONG_WAIT, |q| q.s("escalation") == "phase_approval");
    e.answer(appr.s("id"), "approve", None);
    let q = wait_ifc(&e);
    let out_before = records_of(&e.snapshot(), "output")
        .into_iter()
        .find(|o| o.key == "audit")
        .map(|o| {
            (
                o.rev,
                o.state.clone(),
                o.data.n("round"),
                o.data.n("accepted_round"),
            )
        });
    e.answer(q.s("id"), "add", None);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let out_after = records_of(&e.snapshot(), "output")
        .into_iter()
        .find(|o| o.key == "audit")
        .map(|o| {
            (
                o.rev,
                o.state.clone(),
                o.data.n("round"),
                o.data.n("accepted_round"),
            )
        });
    chk!(
        s,
        out_before == out_after,
        "the audit output changed: {out_before:?} -> {out_after:?}"
    );
    chk!(
        s,
        custom_runs(&e, "audit").len() == 1,
        "audit author ran again"
    );
    let approvals: Vec<_> = e
        .questions(true)
        .into_iter()
        .filter(|q| {
            q.s("escalation") == "phase_approval" && q.s("subject_id").starts_with("audit:")
        })
        .collect();
    chk!(
        s,
        approvals.len() == 1 && approvals[0].s("state") == "answered",
        "audit approvals: {:?}",
        approvals
            .iter()
            .map(|q| (q.s("state"), q.s("subject_id")))
            .collect::<Vec<_>>()
    );
    chk!(
        s,
        e.trace_for("supply").len() == 1,
        "supply runs: {}",
        e.trace_for("supply").len()
    );
    chk!(
        s,
        e.overview()["published"]["audit"]["owner"] == "SUPPLIED-OWNER",
        "published: {}",
        e.overview()["published"]["audit"]
    );
    s.finish(&e);
}
