//! Consultation between phases and disputes ruled along `on_no_accord`
//! chains (docs/PLANS.md "Who a phase may talk to"), through real
//! processes.

use std::time::Duration;

use accord_e2e::scenario::{ConsultAsk, ConsultReply, ManagerRun, Scenario};
use serde_json::json;

use crate::adv::*;
use crate::chk;
use crate::harness::*;
use crate::kv::*;
use crate::support::phase_ids;

// ------------------------------------------------------------------ talk_to

const TALK_PLAN: &str = r#"version: 1
name: talk
description: Consultation targets.
acceptance: none
kinds:
  doc: {description: A document., produces: document, instructions: Write it.}
@AGENTS@
phases:
  - {id: s1, kind: doc, agent: security}
  - {id: s2, kind: doc, agent: writer}
  - {id: s3, kind: doc, agent: security}
  - id: s4
    kind: doc
    agent: writer
    talk_to:
      - {phase: s3, when: anytime, max: 1}
      - {phase: s2, when: no_accord}
"#;

fn consultations(e: &Env) -> Vec<accord_core::Record> {
    records_of(&e.snapshot(), "consultation")
        .into_iter()
        .cloned()
        .collect()
}

/// 5a. A phase consults only the `anytime` targets of its `talk_to`, at most
///     `max` times; a `no_accord` target, an unlisted phase, itself and a
///     phase with no `talk_to` at all are refused (the tool is not even
///     offered to the latter).
#[test]
fn consultation_targets_and_max_follow_talk_to() {
    let mut sc = kv_scenario();
    // (A request with identical arguments is a replay, so each differs.)
    let q = |name: &str, phase: &str| json!({"phase": phase, "question": format!("What do you think? ({name})"), "blocks": "nothing"});
    for (name, phase) in [
        ("ok", "s3"),
        ("again", "s3"),
        ("no_accord_only", "s2"),
        ("unlisted", "s1"),
        ("itself", "s4"),
        ("ghost", "ghost"),
    ] {
        sc.raw_calls.push(probe(
            name,
            "custom",
            "s4",
            "accord_consult",
            q(name, phase),
        ));
    }
    // s3 has no talk_to: the tool is not offered and a call fails.
    sc.raw_calls.push(probe(
        "s3_consults",
        "custom",
        "s3",
        "accord_consult",
        q("s3_consults", "s2"),
    ));
    let mut e = new_env(sc);
    e.plan_save("talk", &TALK_PLAN.replace("@AGENTS@", AGENTS));
    e.start_plan("talk", Some("talk"), None, &[]);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let s4 = custom_runs(&e, "s4");
    chk!(s, s4.len() == 1, "s4 runs: {}", s4.len());
    if let Some(t) = s4.first() {
        chk!(
            s,
            contains(&t.tools, "accord_consult"),
            "s4 must be offered accord_consult: {:?}",
            t.tools
        );
        chk!(
            s,
            raw(t, "ok").is_some_and(|r| r.ok),
            "an allowed consult was refused: {:?}",
            raw(t, "ok")
        );
        for n in ["again", "no_accord_only", "unlisted", "itself", "ghost"] {
            chk!(
                s,
                raw(t, n).is_some_and(|r| !r.ok),
                "{n} must be refused: {:?}",
                raw(t, n)
            );
        }
        chk!(
            s,
            raw(t, "again").is_some_and(|r| r.message.contains("at most 1")),
            "the max bound is named: {:?}",
            raw(t, "again").map(|r| &r.message)
        );
    }
    let s3 = custom_runs(&e, "s3");
    if let Some(t) = s3.first() {
        chk!(
            s,
            !contains(&t.tools, "accord_consult"),
            "s3 has no talk_to but is offered the tool: {:?}",
            t.tools
        );
        chk!(
            s,
            raw(t, "s3_consults").is_some_and(|r| !r.ok),
            "s3 consulted: {:?}",
            raw(t, "s3_consults")
        );
    }
    let cons = consultations(&e);
    chk!(
        s,
        cons.len() == 1
            && cons[0].data.s("target") == "s3"
            && cons[0].data.s("asker_phase") == "s4",
        "exactly one consultation s4 -> s3: {:?}",
        cons.iter().map(|c| &c.data).collect::<Vec<_>>()
    );
    s.finish(&e);
}

/// 5b. Plans whose communication rules cannot work are refused at save:
///     a target that is not earlier, the phase itself, a repeated target,
///     the reserved id `manager`, a `consult: manager` without
///     `rule_disputes` or with a disabled manager, a `human` entry with
///     `questions: forbidden`, nothing after `ask_human`, an unknown phase.
#[test]
fn communication_rules_that_cannot_work_are_refused_at_save() {
    let e = new_env(kv_scenario());
    let base = TALK_PLAN.replace("@AGENTS@", AGENTS);
    let bad: Vec<(&str, String, &str)> = vec![
        (
            "later",
            base.replace(
                "  - {id: s1, kind: doc, agent: security}",
                "  - {id: s1, kind: doc, agent: security, talk_to: [{phase: s2, when: anytime}]}",
            ),
            "s2",
        ),
        (
            "itself",
            base.replace(
                "  - {id: s1, kind: doc, agent: security}",
                "  - {id: s1, kind: doc, agent: security, talk_to: [{phase: s1, when: anytime}]}",
            ),
            "s1",
        ),
        (
            "repeated",
            base.replace(
                "      - {phase: s2, when: no_accord}",
                "      - {phase: s3, when: no_accord}",
            ),
            "s3",
        ),
        (
            "manager_id",
            base.replace(
                "  - {id: s1, kind: doc, agent: security}",
                "  - {id: manager, kind: doc, agent: security}",
            ),
            "manager",
        ),
        (
            "unknown",
            base.replace("{phase: s2, when: no_accord}", "{phase: nobody, when: no_accord}"),
            "nobody",
        ),
        (
            "human_but_forbidden",
            base.replace(
                "  - {id: s1, kind: doc, agent: security}",
                "  - {id: s1, kind: doc, agent: security, questions: forbidden, talk_to: [{human: true}]}",
            ),
            "human",
        ),
        (
            "consult_manager_without_ability",
            consult_plan("[{consult: manager}, ask_human]", "manager:\n  can: []\n"),
            "rule_disputes",
        ),
        (
            "consult_manager_manager_off",
            consult_plan("[{consult: manager}, ask_human]", "manager: {enabled: false}\n"),
            "manager",
        ),
        (
            "after_ask_human",
            consult_plan("[ask_human, {consult: design}]", ""),
            "ask_human",
        ),
        (
            "consult_later_phase",
            consult_plan("[{consult: verify}, ask_human]", ""),
            "verify",
        ),
        (
            "consult_itself",
            consult_plan("[{consult: implement}, ask_human]", ""),
            "implement",
        ),
        (
            "consult_twice",
            consult_plan("[{consult: design}, {consult: design}, ask_human]", ""),
            "design",
        ),
        (
            "manager_forbidden_ability",
            consult_plan("[ask_human]", "manager:\n  can: [accept_objective]\n"),
            "never",
        ),
        (
            "manager_approve_unknown_phase",
            consult_plan("[ask_human]", "manager:\n  can: [{approve_phases: [ghost]}]\n"),
            "ghost",
        ),
        (
            "manager_disabled_with_settings",
            consult_plan("[ask_human]", "manager: {enabled: false, can: [digest]}\n"),
            "enabled",
        ),
        (
            "ability_twice",
            consult_plan("[ask_human]", "manager:\n  can: [digest, digest]\n"),
            "digest",
        ),
    ];
    for (name, yaml, needle) in &bad {
        let r = e.plan_save_raw(
            &format!("bad_{name}"),
            &yaml.replace("name: talk", &format!("name: bad_{name}")),
        );
        let all = format!("{}{}", r.out, r.err);
        assert!(!r.ok, "{name}: the plan was saved\n{all}");
        assert!(
            all.contains(needle),
            "{name}: the refusal does not mention {needle:?}: {all}"
        );
    }
    let names: Vec<String> = e
        .plan_list()
        .iter()
        .map(|p| p.s("name").to_owned())
        .collect();
    for (name, _, _) in &bad {
        assert!(
            !names.contains(&format!("bad_{name}")),
            "bad_{name} is listed: {names:?}"
        );
    }
}

// ------------------------------------------------------------------ onward and depth

const DEEP_PLAN: &str = r#"version: 1
name: deep
description: A consultation chain deeper than the limit.
acceptance: none
kinds:
  doc: {description: A document., produces: document, instructions: Write it.}
@AGENTS@
phases:
  - {id: p1, kind: doc, agent: security}
  - {id: p2, kind: doc, agent: writer, talk_to: [{phase: p1, when: anytime}]}
  - {id: p3, kind: doc, agent: security, talk_to: [{phase: p2, when: anytime}]}
  - {id: p4, kind: doc, agent: writer, talk_to: [{phase: p3, when: anytime}]}
  - {id: p5, kind: doc, agent: security, talk_to: [{phase: p4, when: anytime}]}
"#;

fn onward(phase: &str) -> ConsultReply {
    ConsultReply {
        answer: format!("answer-of-{phase}"),
        onward: None,
        ..Default::default()
    }
}

/// 5c. A consulted agent consults onward under its own phase's rules (it may
///     not reach a phase its own `talk_to` does not list); the original
///     asker keeps waiting; three deep is the limit and the fourth link goes
///     to the user as a question (the consultation reads `redirected`).
#[test]
fn onward_consultation_follows_the_targets_rules_and_stops_three_deep() {
    let mut sc = kv_scenario();
    sc.consults.insert(
        "p5".into(),
        vec![ConsultAsk {
            phase: "p4".into(),
            question: "Question from p5".into(),
            ..Default::default()
        }],
    );
    for (p, next) in [("p4", "p3"), ("p3", "p2"), ("p2", "p1")] {
        sc.consult_replies.insert(
            p.into(),
            vec![ConsultReply {
                answer: format!("answer-of-{p}"),
                onward: Some(ConsultAsk {
                    phase: next.into(),
                    question: format!("Question from {p}"),
                    ..Default::default()
                }),
                ..Default::default()
            }],
        );
    }
    sc.consult_replies.insert("p1".into(), vec![onward("p1")]);
    // p4, answering p5, may not reach p2: its own talk_to lists only p3.
    sc.raw_calls.push(probe(
        "p4_skips_a_level",
        "consult",
        "p4",
        "accord_consult",
        json!({"phase": "p2", "question": "can I?", "blocks": "nothing"}),
    ));
    let mut e = new_env(sc);
    e.plan_save("deep", &DEEP_PLAN.replace("@AGENTS@", AGENTS));
    e.start_plan("deep", Some("deep"), None, &[]);
    let q = e.wait_question(LONG_WAIT, |q| {
        q.s("title").starts_with("Consultation chain too deep")
    });
    let mut s = Soft::new();
    let cons = consultations(&e);
    let by = |from: &str, to: &str| {
        cons.iter()
            .find(|c| c.data.s("asker_phase") == from && c.data.s("target") == to)
            .cloned()
    };
    for (from, to) in [("p5", "p4"), ("p4", "p3"), ("p3", "p2")] {
        chk!(
            s,
            by(from, to).is_some_and(|c| c.state == "open" || c.state == "answered"),
            "consultation {from} -> {to}: {:?}",
            by(from, to).map(|c| c.state)
        );
    }
    chk!(
        s,
        by("p2", "p1").is_some_and(|c| c.state == "redirected" && c.data.a("chain").len() == 4),
        "p2 -> p1 must be redirected to the user (chain deeper than 3): {:?}",
        by("p2", "p1").map(|c| (c.state, c.data))
    );
    chk!(
        s,
        q.s("escalation").is_empty() || !q.s("id").is_empty(),
        "the user's question: {q}"
    );
    // The p5 author waits: its job is parked, nothing has completed.
    chk!(
        s,
        e.overview().s("state") != "completed",
        "the objective completed while its consultation is unanswered"
    );
    // The user answers in the chain's place; everything unwinds.
    e.must_cli(&["answer", q.s("id"), "--text", "Take the first option."]);
    e.wait_completed(LONG_WAIT);
    let cons = consultations(&e);
    chk!(
        s,
        cons.iter().filter(|c| c.state == "answered").count() == 3,
        "three answered consultations: {:?}",
        cons.iter()
            .map(|c| (&c.data["asker_phase"], &c.data["target"], &c.state))
            .collect::<Vec<_>>()
    );
    // The skip-a-level probe was refused under p4's own rules.
    let p4 = e
        .trace_for("consult")
        .into_iter()
        .find(|t| !t.workdir.is_empty() && raw(t, "p4_skips_a_level").is_some());
    chk!(
        s,
        p4.as_ref()
            .and_then(|t| raw(t, "p4_skips_a_level"))
            .is_some_and(|r| !r.ok),
        "p4 reached p2 although its talk_to lists only p3: {:?}",
        p4.as_ref().and_then(|t| raw(t, "p4_skips_a_level"))
    );
    s.finish(&e);
}

// ------------------------------------------------------------------ disputes

fn consult_plan(chain: &str, manager: &str) -> String {
    let mut y = format!(
        r#"version: 1
name: talk
description: Disputes at the review.
acceptance: evidence
@AGENTS@
phases:
  - {{id: research, kind: research, agent: researcher, optional: true}}
  - id: design
    kind: design
    agent: architect
    check: {{agent: challenger}}
    talk_to: [{{phase: research, when: anytime}}]
  - {{id: breakdown, kind: breakdown, agent: planner, check: {{agent: architect}}}}
  - id: implement
    kind: implement
    agent: implementer
    check:
      agent: reviewer
      max_rounds: 1
      on_no_accord: {chain}
  - {{id: integrate, kind: integrate, agent: integrator}}
  - {{id: verify, kind: verify, agent: tester}}
"#
    )
    .replace("@AGENTS@", AGENTS);
    y.push_str(manager);
    y
}

fn note_round(n: usize) -> accord_e2e::scenario::ImplRound {
    round(
        &[
            ("src/writer.sh", WRITER_SH),
            ("tests/test_writer.sh", WRITER_TEST),
            ("NOTES.md", &format!("attempt {n}\n")),
        ],
        &format!("Attempt {n}"),
    )
}

/// The reviewer of t1-writer never approves; the implementer submits a
/// different commit each time.
fn dispute_scenario(ruling: &str) -> Scenario {
    let mut sc = kv_scenario();
    sc.review_verdicts
        .insert("t1-writer".into(), vec!["challenge".into()]);
    sc.implement
        .insert("t1-writer".into(), (1..=5).map(note_round).collect());
    sc.consult_replies.insert(
        "design".into(),
        vec![ConsultReply {
            answer: "RULING-TEXT-OF-DESIGN".into(),
            ruling: ruling.into(),
            ..Default::default()
        }],
    );
    sc.consult_replies.insert(
        "research".into(),
        vec![ConsultReply {
            answer: "RULING-TEXT-OF-RESEARCH".into(),
            ruling: ruling.into(),
            ..Default::default()
        }],
    );
    sc
}

fn disputes(e: &Env) -> Vec<accord_core::Record> {
    let mut v: Vec<_> = consultations(e)
        .into_iter()
        .filter(|c| !c.data["dispute"].is_null())
        .collect();
    v.sort_by_key(|c| c.created_at);
    v
}

fn writer_runs(e: &Env, job: &str) -> Vec<accord_e2e::scenario::TraceLine> {
    e.trace_for(job)
        .into_iter()
        .filter(|t| t.task_key == "t1-writer")
        .collect()
}

/// Waits for the chain to run out: the escalation question of the review
/// cycles is open and nothing else runs.
fn wait_chain_end(e: &Env) -> serde_json::Value {
    let q = e.wait_question(LONG_WAIT, |q| {
        !q.s("escalation").is_empty()
            && !matches!(q.s("escalation"), "phase_approval" | "interface_request")
    });
    e.wait_state("waiting_input", Duration::from_secs(60));
    q
}

fn ruling_case(ruling: &str) {
    let mut e = Env::new(dispute_scenario(ruling), |_| {});
    e.plan_save(
        "talk",
        &consult_plan("[{consult: design}, {consult: research}, ask_human]", ""),
    );
    e.start_plan("disp", Some("talk"), None, &[]);
    let q = wait_chain_end(&e);
    let mut s = Soft::new();
    let d = disputes(&e);
    chk!(
        s,
        d.len() == 2
            && d[0].data.s("target") == "design"
            && d[1].data.s("target") == "research"
            && d.iter()
                .all(|c| c.state == "answered" && c.data.s("ruling") == ruling),
        "two disputes, design then research, ruled {ruling}: {:?}",
        d.iter()
            .map(|c| (&c.data["target"], &c.state, &c.data["ruling"]))
            .collect::<Vec<_>>()
    );
    // Exactly one more round per ruling: 3 reviews and 3 submissions.
    let (impls, revs) = (writer_runs(&e, "implement"), writer_runs(&e, "review"));
    chk!(
        s,
        revs.len() == 3,
        "reviews of t1-writer: {} (rounds 1, +1, +1)",
        revs.len()
    );
    chk!(s, impls.len() == 3, "implementer runs: {}", impls.len());
    // Both sides are handed the ruling.
    if impls.len() == 3 {
        chk!(
            s,
            !impls[0].prompt.contains("RULING-TEXT"),
            "the first run cannot know a ruling"
        );
        chk!(
            s,
            impls[1].prompt.contains("RULING-TEXT-OF-DESIGN"),
            "implementer round 2 lacks the design's ruling"
        );
        chk!(
            s,
            impls[2].prompt.contains("RULING-TEXT-OF-RESEARCH")
                && impls[2].prompt.contains("RULING-TEXT-OF-DESIGN"),
            "implementer round 3 lacks the rulings"
        );
    }
    if revs.len() == 3 {
        chk!(
            s,
            revs[1].prompt.contains("RULING-TEXT-OF-DESIGN"),
            "reviewer round 2 lacks the design's ruling"
        );
    }
    // Each ruling is a decision on the board.
    let dv = e.view("decisions");
    chk!(
        s,
        dv.a("rulings").len() == 2,
        "decisions view rulings: {}",
        dv["rulings"]
    );
    // The consulted author answers in its own session (resumed), read-only.
    let design_sess: Vec<_> = e
        .trace_for("design")
        .iter()
        .map(|t| t.session.clone())
        .collect();
    let cons = e.trace_for("consult");
    chk!(
        s,
        cons.len() == 2
            && cons[0].persona == "architect"
            && cons[0].resume
            && design_sess.contains(&cons[0].session),
        "the design author answers in its own session: {:?} vs {design_sess:?}",
        cons.iter()
            .map(|t| (&t.persona, t.resume, &t.session))
            .collect::<Vec<_>>()
    );
    // The chain ended in the user; the task is escalated, not approved.
    chk!(s, !q.s("escalation").is_empty(), "the user is asked: {q}");
    let snap = e.snapshot();
    let tasks = records_of(&snap, "task");
    chk!(
        s,
        tasks
            .iter()
            .any(|t| t.key == "t1-writer" && t.state != "approved"),
        "t1-writer must not be approved: {:?}",
        tasks.iter().map(|t| (&t.key, &t.state)).collect::<Vec<_>>()
    );
    chk!(
        s,
        e.overview().s("state") == "waiting_input",
        "overview state"
    );
    s.finish(&e);
}

/// 5d. The user's chain `[{consult: design}, {consult: research}, ask_human]`
///     with each kind of ruling: every ruling adds exactly one round, is
///     recorded as a decision, reaches both sides, and the next step applies
///     in order, ending in the user.
#[test]
fn ruling_side_with_the_author_adds_one_round_then_the_next_step() {
    ruling_case("side_with_author");
}

#[test]
fn ruling_side_with_the_checker_adds_one_round_then_the_next_step() {
    ruling_case("side_with_checker");
}

#[test]
fn ruling_guidance_adds_one_round_then_the_next_step() {
    ruling_case("guidance");
}

/// 5e. A step naming a phase that was skipped for this objective is passed
///     over: with `research` skipped the design rules once and the next
///     exhaustion goes straight to the user.
#[test]
fn a_chain_step_for_a_skipped_phase_is_passed_over() {
    let mut e = Env::new(dispute_scenario("guidance"), |_| {});
    e.plan_save(
        "talk",
        &consult_plan("[{consult: research}, {consult: design}, ask_human]", ""),
    );
    e.start_plan("disp", Some("talk"), None, &["research"]);
    let _ = wait_chain_end(&e);
    let mut s = Soft::new();
    let ov = e.overview();
    chk!(
        s,
        !phase_ids(&ov).contains(&"research".to_owned()),
        "research ran: {:?}",
        phase_ids(&ov)
    );
    let d = disputes(&e);
    chk!(
        s,
        d.len() == 1 && d[0].data.s("target") == "design",
        "only the design rules: {:?}",
        d.iter().map(|c| &c.data["target"]).collect::<Vec<_>>()
    );
    chk!(
        s,
        writer_runs(&e, "review").len() == 2,
        "reviews: {}",
        writer_runs(&e, "review").len()
    );
    s.finish(&e);
}

/// 5f. `{consult: manager}` with `rule_disputes`: the manager rules (a
///     manage job), one more round runs, then the user is asked.
#[test]
fn the_manager_rules_a_dispute_when_the_plan_gives_it_that_ability() {
    let mut sc = dispute_scenario("guidance");
    sc.manager = vec![ManagerRun {
        rule: "side_with_checker".into(),
        ..Default::default()
    }];
    let mut e = Env::new(sc, |_| {});
    e.plan_save(
        "talk",
        &consult_plan(
            "[{consult: manager}, ask_human]",
            "manager:\n  can: [rule_disputes]\n",
        ),
    );
    e.start_plan("disp", Some("talk"), None, &[]);
    let _ = wait_chain_end(&e);
    let mut s = Soft::new();
    let d = disputes(&e);
    chk!(
        s,
        d.len() == 1
            && d[0].data.s("target") == "manager"
            && d[0].state == "answered"
            && d[0].data.s("ruling") == "side_with_checker",
        "one dispute ruled by the manager: {:?}",
        d.iter()
            .map(|c| (&c.data["target"], &c.state, &c.data["ruling"]))
            .collect::<Vec<_>>()
    );
    chk!(
        s,
        writer_runs(&e, "review").len() == 2,
        "reviews: {}",
        writer_runs(&e, "review").len()
    );
    let m = e.trace_for("manage");
    chk!(
        s,
        m.len() == 1 && m[0].manager.iter().any(|x| x.starts_with("ruled:")),
        "manager runs: {:?}",
        m.iter().map(|t| &t.manager).collect::<Vec<_>>()
    );
    chk!(
        s,
        e.trace_for("consult").is_empty(),
        "no phase author was consulted"
    );
    s.finish(&e);
}

/// 5g. A manager that cannot rule (its run fails): the dispute is marked
///     redirected and the next step runs, so the user is still asked and
///     nothing waits on the manager.
#[test]
fn a_manager_that_cannot_rule_passes_the_dispute_on() {
    let mut sc = dispute_scenario("guidance");
    sc.crashes.push(accord_e2e::scenario::Crash {
        job: "manage".into(),
        key_prefix: String::new(),
        times: 0,
        mode: "exit".into(),
    });
    let mut e = Env::new(sc, |_| {});
    e.plan_save(
        "talk",
        &consult_plan(
            "[{consult: manager}, ask_human]",
            "manager:\n  can: [rule_disputes]\n",
        ),
    );
    e.start_plan("disp", Some("talk"), None, &[]);
    let q = wait_chain_end(&e);
    let mut s = Soft::new();
    let d = disputes(&e);
    chk!(
        s,
        d.len() == 1 && d[0].state == "redirected",
        "the dispute is redirected: {:?}",
        d.iter()
            .map(|c| (&c.data["target"], &c.state))
            .collect::<Vec<_>>()
    );
    chk!(s, !q.s("escalation").is_empty(), "the user is asked: {q}");
    s.finish(&e);
}

// ------------------------------------------------------------------ rulings never override evidence

/// A verify dispute: the round-trip check fails and the corrective task
/// changes nothing that matters.
fn evidence_scenario(fixes: bool) -> Scenario {
    let mut sc = crate::defect::defect_scenario();
    let real_fix = sc.implement.get("fix-*").cloned().unwrap_or_default();
    let note = |t: &str| {
        round(
            &[("NOTES.md", &format!("{t} {{task_key}}\n"))],
            &format!("{t}; no code change"),
        )
    };
    let mut rounds = vec![note("tried")];
    if fixes {
        rounds.extend(real_fix);
    } else {
        rounds.push(note("tried again"));
        rounds.push(note("tried yet again"));
    }
    sc.implement.insert("fix-*".into(), rounds);
    sc.consult_replies.insert(
        "design".into(),
        vec![ConsultReply {
            answer: "The author is right, the tester is wrong.".into(),
            ruling: "side_with_author".into(),
            ..Default::default()
        }],
    );
    sc
}

/// 5h. A ruling can never complete an objective whose required criterion
///     has failing evidence: the design sides with the implementer, the
///     tester's check still fails, so the objective waits for the user and
///     the criterion stays failing.
#[test]
fn a_ruling_never_completes_an_objective_with_failing_evidence() {
    let mut e = Env::new(evidence_scenario(false), |c| {
        c.limits.max_correction_rounds = 1
    });
    e.plan_save(
        "talk",
        &consult_plan("[ask_human]", "").replace(
            "  - {id: verify, kind: verify, agent: tester}",
            "  - {id: verify, kind: verify, agent: tester, on_no_accord: [{consult: design}, ask_human]}",
        ),
    );
    let crits = kv_criteria();
    e.start_objective_with_plan("kv", &crit_args(&crits), "talk");
    let q = e.wait_question(LONG_WAIT, |q| q.s("escalation") == "correction_rounds");
    e.wait_state("waiting_input", Duration::from_secs(60));
    let mut s = Soft::new();
    let d = disputes(&e);
    chk!(
        s,
        d.len() == 1 && d[0].state == "answered" && d[0].data.s("ruling") == "side_with_author",
        "one ruling: {:?}",
        d.iter()
            .map(|c| (&c.state, &c.data["ruling"]))
            .collect::<Vec<_>>()
    );
    chk!(
        s,
        e.overview().s("state") == "waiting_input",
        "the objective must wait for the user: {}",
        e.overview().s("state")
    );
    let acc = e.acceptance();
    let failing = acc.to_string().contains("\"fail\"");
    chk!(
        s,
        failing,
        "the acceptance view shows no failing criterion: {acc}"
    );
    chk!(s, !q.s("id").is_empty(), "a question is open: {q}");
    // The user can still stop it; the ruling never completed anything.
    chk!(
        s,
        e.trace_for("verify").len() == 3,
        "verifications: {}",
        e.trace_for("verify").len()
    );
    s.finish(&e);
}

impl Env {
    /// Starts an objective (`accord objective start`) with the given plan.
    pub fn start_objective_with_plan(&mut self, title: &str, criteria: &[&str], plan: &str) {
        let repo = self.repo.display().to_string();
        let mut args = vec![
            "objective",
            "start",
            "--title",
            title,
            "--description",
            "Build a tiny key=value toolkit in shell.",
            "--repo",
            &repo,
            "--plan",
            plan,
        ];
        for c in criteria {
            args.extend(["--criterion", c]);
        }
        let out = self.json(&args);
        self.obj = out.s("objective_id").to_owned();
    }
}
