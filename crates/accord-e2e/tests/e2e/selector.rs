//! The selector (agent, ask, confirm), per-project defaults and the
//! precedence of the ways a plan is chosen, plus restarts of the service in
//! the middle of a selection and of a quick-plan implementation.

use std::time::Duration;

use accord_e2e::scenario::job;
use serde_json::json;

use crate::chk;
use crate::harness::*;
use crate::support::*;

/// `mode: agent` with the usual rules. `extra` is appended verbatim.
fn agent_selector(confirm: &str, extra: &str) -> String {
    format!(
        "version: 1
mode: agent
default_plan: full
default_difficulty: medium
agent:
  profile: claude
  instructions: SELECTOR-INSTR-MARK judge by blast radius
confirm: {confirm}
rules:
  trivial: {{plan: quick}}
  small: {{plan: standard}}
  medium: {{plan: full}}
  large: {{plan: full}}
{extra}"
    )
}

fn counts(e: &Env, kind: &str) -> usize {
    e.job_counts().get(kind).copied().unwrap_or(0)
}

fn selecting(e: &Env) -> bool {
    let ov = e.overview();
    ov.get("plan").is_none() && ov["phase"] == "selecting"
}

/// Answers the acceptance question of a quick-plan objective and waits for
/// completion.
fn accept_and_complete(e: &Env) {
    let q = e.wait_escalation("acceptance");
    e.answer(q.s("id"), "accept", None);
    e.wait_completed(LONG_WAIT);
}

// ------------------------------------------------------------------ 4. selector agent

/// `mode: agent`: the first job is `select` and nothing else runs until it
/// reports; `trivial` maps to `quick` by the rules, not by the agent.
#[test]
fn selector_agent_first_and_trivial_maps_to_quick() {
    let mut sc = plan_scenario();
    sc.select_difficulty = "trivial".into();
    sc.gates = vec![gate(job::SELECT, "sel")];
    let mut e = new_env(sc);
    let mut s = Soft::new();
    e.selector_save(&agent_selector("never", ""));
    e.start_plan("agent picks", None, None, &[]);
    e.wait_until("the select job is running", LONG_WAIT, || {
        e.jobs_of("select")
            .iter()
            .any(|j| j.state.as_str() == "running")
    });
    chk!(
        s,
        e.job_counts() == [("select".to_owned(), 1)].into() && selecting(&e),
        "before the selector reports: jobs {:?}, overview {}",
        e.job_counts(),
        e.overview()
    );
    std::thread::sleep(Duration::from_millis(700));
    chk!(
        s,
        e.job_counts() == [("select".to_owned(), 1)].into() && e.trace().is_empty(),
        "nothing else may run before the selector reports: {:?}",
        e.job_counts()
    );
    let asg = e.assignment_of("selector");
    chk!(
        s,
        asg.as_ref().is_some_and(|a| a.1 == "claude"),
        "selector assignment {asg:?}"
    );
    e.open_gate("sel");
    accept_and_complete(&e);

    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "quick"
            && ov["plan"]["difficulty"] == "trivial"
            && ov["plan"]["source"] == "selector_agent"
            && phase_ids(&ov) == ["implement"],
        "plan after the report: {}",
        ov["plan"]
    );
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1
            && dec[0]["source"] == "selector_agent"
            && dec[0]["plan"] == "quick"
            && dec[0]["rationale"]
                .as_str()
                .unwrap_or("")
                .contains("Judged by the fake selector"),
        "decision {dec:?}"
    );
    chk!(
        s,
        e.kind_order() == ["select", "implement"],
        "job order {:?}",
        e.kind_order()
    );
    let sel = e.runs(job::SELECT);
    chk!(s, sel.len() == 1, "select runs {}", sel.len());
    if let Some(t) = sel.first() {
        chk!(
            s,
            t.tools.iter().any(|x| x == "accord_select_plan")
                && !t.tools.iter().any(|x| x == "accord_ask_question")
                && !t.tools.iter().any(|x| x == "accord_submit_task")
                && !t.tools.iter().any(|x| x == "accord_report_finding"),
            "the selector sees only its own tool: {:?}",
            t.tools
        );
        chk!(
            s,
            t.prompt.contains("SELECTOR-INSTR-MARK"),
            "selector instructions reach the selector:\n{}",
            t.prompt
        );
    }
    s.finish(&e);
}

/// The fake selector says `large`: the rules map it to `full`, which runs
/// its whole pipeline after the select job.
#[test]
fn selector_agent_large_maps_to_full() {
    let mut sc = plan_scenario();
    sc.select_difficulty = "large".into();
    let mut e = new_env(sc);
    let mut s = Soft::new();
    e.selector_save(&agent_selector("never", ""));
    e.start_plan("agent says large", None, None, &[]);
    e.wait_completed(LONG_WAIT);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "full"
            && ov["plan"]["difficulty"] == "large"
            && ov["plan"]["source"] == "selector_agent",
        "plan {}",
        ov["plan"]
    );
    chk!(
        s,
        e.kind_order()
            == [
                "select",
                "research",
                "design",
                "challenge",
                "plan",
                "plan_check",
                "implement",
                "review",
                "integrate",
                "verify"
            ],
        "job order {:?}",
        e.kind_order()
    );
    chk!(s, counts(&e, "select") == 1, "one select job");
    s.finish(&e);
}

const LEVELS: &str = "version: 1
name: levels
description: agents follow the difficulty
acceptance: none
agents:
  implementer:
    profile: {default: claude-fast, large: claude-max}
  reviewer:
    profile: {default: codex-fast, large: codex-max}
phases:
  - id: implement
    kind: implement
    agent: implementer
    check: {agent: reviewer, independent_provider: true}
";

const PROFILES: &[(&str, &str, &str, &str)] = &[
    ("claude-fast", "claude", "m-fast", "low"),
    ("claude-max", "claude", "m-max", "high"),
    ("codex-fast", "codex", "cx-fast", "low"),
    ("codex-max", "codex", "cx-max", "high"),
];

/// A plan whose agents map profiles by difficulty launches the mapped
/// profile (provider and model), and `agent_levels: false` pins every agent
/// to its `default`.
#[test]
fn agent_levels_follow_the_selected_difficulty() {
    let mut sc = plan_scenario();
    sc.select_difficulty = "small".into();
    let mut e = Env::new(sc, with_profiles(PROFILES));
    let mut s = Soft::new();
    e.plan_save("levels", LEVELS);
    let selector = |levels: bool| {
        agent_selector("never", "")
            .replace("default_plan: full", "default_plan: levels")
            .replace("rules:", &format!("agent_levels: {levels}\nrules:"))
            .replace("plan: quick", "plan: levels")
            .replace("plan: standard", "plan: levels")
            .replace("plan: full", "plan: levels")
    };
    e.selector_save(&selector(true));

    let launch = |e: &Env, n: usize| {
        let i = e.runs(job::IMPLEMENT);
        let r = e.runs(job::REVIEW);
        (
            i.get(n)
                .map(|t| (t.provider.clone(), t.model.clone(), t.effort.clone())),
            r.get(n)
                .map(|t| (t.provider.clone(), t.model.clone(), t.effort.clone())),
        )
    };
    let tup = |p: &str, m: &str, f: &str| Some((p.to_owned(), m.to_owned(), f.to_owned()));

    // small -> the `default` entries
    e.start_plan("small", None, None, &[]);
    e.wait_completed(LONG_WAIT);
    let (i, r) = launch(&e, 0);
    chk!(
        s,
        i == tup("claude", "m-fast", "low") && r == tup("codex", "cx-fast", "low"),
        "small: implementer {i:?} reviewer {r:?}"
    );
    chk!(
        s,
        e.overview()["plan"]["difficulty"] == "small"
            && e.assignment_of("implementer").map(|a| a.1).as_deref() == Some("claude-fast")
            && e.assignment_of("reviewer").map(|a| a.1).as_deref() == Some("codex-fast"),
        "small: profiles of the assignments {:?} {:?}",
        e.assignment_of("implementer"),
        e.assignment_of("reviewer")
    );

    // large -> the `large` entries
    e.sc.select_difficulty = "large".into();
    e.rewrite_scenario();
    e.start_plan("large", None, None, &[]);
    e.wait_completed(LONG_WAIT);
    let (i, r) = launch(&e, 1);
    chk!(
        s,
        i == tup("claude", "m-max", "high") && r == tup("codex", "cx-max", "high"),
        "large: implementer {i:?} reviewer {r:?}"
    );
    chk!(
        s,
        e.overview()["plan"]["difficulty"] == "large"
            && e.assignment_of("implementer").map(|a| a.1).as_deref() == Some("claude-max")
            && e.assignment_of("reviewer").map(|a| a.1).as_deref() == Some("codex-max"),
        "large: profiles of the assignments {:?} {:?}",
        e.assignment_of("implementer"),
        e.assignment_of("reviewer")
    );

    // large with agent_levels: false -> back to the defaults
    e.selector_save(&selector(false));
    e.start_plan("large, no levels", None, None, &[]);
    e.wait_completed(LONG_WAIT);
    let (i, r) = launch(&e, 2);
    chk!(
        s,
        i == tup("claude", "m-fast", "low") && r == tup("codex", "cx-fast", "low"),
        "agent_levels false: implementer {i:?} reviewer {r:?}"
    );
    chk!(
        s,
        e.overview()["plan"]["difficulty"] == "large",
        "difficulty is still large"
    );
    s.finish(&e);
}

// ------------------------------------------------------------------ 8. selector skips

/// The selector agent may skip phases the plan marks `optional`, and only
/// when the selector allows it; a refused report leaves the selection
/// pending (recoverable with a re-plan).
#[test]
fn selector_agent_skips_only_optional_phases() {
    let mut sc = plan_scenario();
    sc.select_difficulty = "medium".into();
    sc.select_skip = vec!["research".into()];
    let mut e = new_env(sc);
    let mut s = Soft::new();
    e.selector_save(&agent_selector("never", ""));

    // optional phase: allowed
    e.start_plan("skip research", None, None, &[]);
    e.wait_completed(LONG_WAIT);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "full" && ov["plan"]["skipped"] == json!(["research"]),
        "optional skip: {}",
        ov["plan"]
    );
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1
            && dec[0]["source"] == "selector_agent"
            && dec[0]["skipped"] == json!(["research"]),
        "decision {dec:?}"
    );
    chk!(
        s,
        counts(&e, "research") == 0 && e.kind_order()[..2] == ["select", "design"],
        "jobs {:?}",
        e.kind_order()
    );

    // a phase that is not optional: refused, nothing is resolved
    e.sc.select_skip = vec!["design".into()];
    e.rewrite_scenario();
    let errors = |e: &Env| {
        e.trace()
            .iter()
            .filter(|t| t.job == "select" && t.mode.starts_with("error:"))
            .count()
    };
    let before = errors(&e);
    e.start_plan("skip design", None, None, &[]);
    e.wait_until("the select attempt is refused", LONG_WAIT, || {
        errors(&e) > before
    });
    let refused = e
        .trace()
        .into_iter()
        .rfind(|t| t.job == "select" && t.mode.starts_with("error:"))
        .expect("refused select run");
    chk!(
        s,
        refused.mode.contains("not optional") && refused.mode.contains("design"),
        "the refusal names the phase: {}",
        refused.mode
    );
    chk!(
        s,
        selecting(&e) && counts(&e, "design") == 0 && counts(&e, "challenge") == 0,
        "nothing runs on a refused selection: jobs {:?}, overview {}",
        e.job_counts(),
        e.overview()["phase"]
    );
    // The user recovers by choosing a plan.
    e.must_cli(&["objective", "plan", &e.obj, "--plan", "quick"]);
    chk!(
        s,
        e.overview()["plan"]["name"] == "quick",
        "re-plan resolves the pending selection: {}",
        e.overview()["plan"]
    );
    accept_and_complete(&e);

    // may_skip_optional: false refuses even an optional phase
    e.sc.select_skip = vec!["research".into()];
    e.rewrite_scenario();
    e.selector_save(&agent_selector("never", "may_skip_optional: false\n"));
    let seen = errors(&e);
    e.start_plan("no skips allowed", None, None, &[]);
    e.wait_until("the second refusal", LONG_WAIT, || errors(&e) > seen);
    let msg = e
        .trace()
        .into_iter()
        .rfind(|t| t.job == "select" && t.mode.starts_with("error:"))
        .map(|t| t.mode)
        .unwrap_or_default();
    chk!(
        s,
        msg.contains("may not skip") && selecting(&e),
        "may_skip_optional false: {msg}; selecting={}",
        selecting(&e)
    );
    s.finish(&e);
}

// ------------------------------------------------------------------ 5. confirm

/// `confirm: always`: the selection becomes a question; nothing runs until
/// it is answered; `accept` runs the proposal.
#[test]
fn confirm_always_accept_the_proposal() {
    let mut sc = plan_scenario();
    sc.select_difficulty = "trivial".into();
    let mut e = new_env(sc);
    let mut s = Soft::new();
    e.selector_save(&agent_selector("always", ""));
    e.start_plan("confirm", None, None, &[]);
    let q = e.wait_escalation("plan_selection");
    e.wait_waiting();
    let keys = Env::option_keys(&q);
    chk!(
        s,
        keys.first().map(String::as_str) == Some("accept")
            && ["plan:full", "plan:planning", "plan:quick", "plan:standard"]
                .iter()
                .all(|k| keys.contains(&(*k).to_owned())),
        "options {keys:?}"
    );
    chk!(
        s,
        q.s("recommendation") == "accept"
            && q.s("context").contains("quick")
            && q.s("context").contains("trivial"),
        "the proposal is explained: {q}"
    );
    chk!(
        s,
        e.job_counts() == [("select".to_owned(), 1)].into() && selecting(&e),
        "only the selection has run: {:?}",
        e.job_counts()
    );
    e.answer(q.s("id"), "accept", None);
    accept_and_complete(&e);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "quick" && ov["plan"]["source"] == "selector_agent",
        "plan {}",
        ov["plan"]
    );
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1
            && dec[0]["source"] == "selector_agent"
            && dec[0]["rationale"]
                .as_str()
                .unwrap_or("")
                .contains("confirmed by the user"),
        "decision {dec:?}"
    );
    chk!(
        s,
        e.kind_order() == ["select", "implement"] && counts(&e, "select") == 1,
        "jobs {:?}",
        e.kind_order()
    );
    s.finish(&e);
}

/// `confirm: always`: the user answers with a different plan.
#[test]
fn confirm_always_answer_with_another_plan() {
    let mut sc = plan_scenario();
    sc.select_difficulty = "small".into();
    let mut e = new_env(sc);
    let mut s = Soft::new();
    e.selector_save(&agent_selector("always", ""));
    e.start_plan("confirm", None, None, &[]);
    let q = e.wait_escalation("plan_selection");
    chk!(
        s,
        q.s("context").contains("standard"),
        "the proposal is standard: {q}"
    );
    e.answer(q.s("id"), "plan:quick", None);
    accept_and_complete(&e);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "quick"
            && ov["plan"]["source"] == "user"
            && phase_ids(&ov) == ["implement"],
        "plan {}",
        ov["plan"]
    );
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1 && dec[0]["plan"] == "quick" && dec[0]["source"] == "user",
        "decision {dec:?}"
    );
    chk!(
        s,
        counts(&e, "design") == 0 && counts(&e, "implement") == 1,
        "the rejected proposal never ran: {:?}",
        e.job_counts()
    );
    s.finish(&e);
}

// ------------------------------------------------------------------ 6. ask

/// `mode: ask`: a question first, nothing runs; the answer picks plan and
/// difficulty (also through a difficulty alone, which applies the rules).
#[test]
fn ask_mode_answer_picks_plan_and_difficulty() {
    let mut e = new_env(plan_scenario());
    let mut s = Soft::new();
    e.selector_save(
        "version: 1\nmode: ask\ndefault_plan: full\nrules:\n  trivial: {plan: quick}\n  small: {plan: standard}\n",
    );

    // plan + difficulty
    e.start_plan("ask", None, None, &[]);
    let q = e.wait_escalation("plan_selection");
    e.wait_waiting();
    let keys = Env::option_keys(&q);
    chk!(
        s,
        ["plan:full", "plan:planning", "plan:quick", "plan:standard"]
            .iter()
            .all(|k| keys.contains(&(*k).to_owned())),
        "options {keys:?}"
    );
    chk!(
        s,
        e.job_counts().is_empty() && selecting(&e) && e.overview()["state"] == "waiting_input",
        "nothing runs before the answer: {:?} {}",
        e.job_counts(),
        e.overview()
    );
    let r = e.user_call(
        "accord_answer_question",
        json!({"question_id": q.s("id"), "plan": "quick", "difficulty": "small"}),
    );
    chk!(s, r.is_ok(), "answer: {r:?}");
    accept_and_complete(&e);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "quick"
            && ov["plan"]["difficulty"] == "small"
            && ov["plan"]["source"] == "user",
        "plan {}",
        ov["plan"]
    );
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1 && dec[0]["source"] == "user" && dec[0]["difficulty"] == "small",
        "decision {dec:?}"
    );

    // difficulty alone: the selector's rule for it chooses the plan
    e.start_plan("ask difficulty", None, None, &[]);
    let q = e.wait_escalation("plan_selection");
    let r = e.user_call(
        "accord_answer_question",
        json!({"question_id": q.s("id"), "difficulty": "trivial"}),
    );
    chk!(s, r.is_ok(), "answer: {r:?}");
    accept_and_complete(&e);
    chk!(
        s,
        e.overview()["plan"]["name"] == "quick" && e.overview()["plan"]["difficulty"] == "trivial",
        "plan {}",
        e.overview()["plan"]
    );

    // plan + skip: the skip is applied
    e.start_plan("ask skip", None, None, &[]);
    let q = e.wait_escalation("plan_selection");
    let r = e.user_call(
        "accord_answer_question",
        json!({"question_id": q.s("id"), "plan": "full", "skip_phases": ["research"]}),
    );
    chk!(s, r.is_ok(), "answer: {r:?}");
    e.wait_until("the design starts", LONG_WAIT, || counts(&e, "design") > 0);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["skipped"] == json!(["research"]) && counts(&e, "research") == 0,
        "skip from the answer: {} {:?}",
        ov["plan"],
        e.job_counts()
    );
    e.must_cli(&["objective", "cancel", &e.obj]);
    s.finish(&e);
}

// ------------------------------------------------------------------ 7. precedence

fn tiny(name: &str, description: &str) -> String {
    format!(
        "version: 1
name: {name}
description: {description}
acceptance: none
agents:
  implementer: {{profile: claude}}
phases:
  - id: implement
    kind: implement
    agent: implementer
"
    )
}

/// Project default > selector; explicit start options > both; the decision
/// names its source each time. A project that matches another repository does
/// not apply.
#[test]
fn project_default_and_explicit_precedence() {
    let mut sc = plan_scenario();
    sc.select_difficulty = "small".into();
    let mut e = new_env(sc);
    let mut s = Soft::new();
    e.plan_save("pa", &tiny("pa", "plan a"));
    e.plan_save("pb", &tiny("pb", "plan b"));
    // The selector is an agent: without a project it would run `select`.
    e.selector_save(
        "version: 1
mode: agent
default_plan: pb
rules:
  small: {plan: pb}
",
    );
    let repo = must(e.repo.canonicalize(), "canonical repo");
    let set = e.project_set("demo", &repo, Some("pa"), None);
    chk!(s, set.s("commit").len() >= 7, "project set: {set}");
    let shown = e.json(&["project", "show", "demo"]);
    chk!(s, shown["project"]["plan"] == "pa", "project show: {shown}");

    // 1. the project's default beats the selector (no select job)
    e.start_plan("by project", None, None, &[]);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "pa"
            && ov["plan"]["source"] == "project_default"
            && ov["plan"]["project"] == "demo",
        "project default: {}",
        ov["plan"]
    );
    e.wait_completed(LONG_WAIT);
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1
            && dec[0]["source"] == "project_default"
            && dec[0]["rationale"].as_str().unwrap_or("").contains("demo"),
        "project decision {dec:?}"
    );
    chk!(
        s,
        counts(&e, "select") == 0 && counts(&e, "implement") == 1,
        "jobs {:?}",
        e.job_counts()
    );

    // 2. an explicit plan beats the project and the selector
    e.start_plan("explicit", Some("pb"), None, &[]);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "pb" && ov["plan"]["source"] == "user",
        "explicit plan: {}",
        ov["plan"]
    );
    e.wait_completed(LONG_WAIT);
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1 && dec[0]["source"] == "user" && dec[0]["plan"] == "pb",
        "explicit decision {dec:?}"
    );
    chk!(s, counts(&e, "select") == 0, "no selector job");

    // 3. a difficulty alone also skips the selector; the project's plan stays
    e.start_plan("explicit difficulty", None, Some("small"), &[]);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "pa"
            && ov["plan"]["difficulty"] == "small"
            && ov["plan"]["source"] == "user",
        "difficulty only: {}",
        ov["plan"]
    );
    e.wait_completed(LONG_WAIT);
    chk!(s, counts(&e, "select") == 0, "no selector job");

    // 4. a project without a plan but with a selector override: the project's
    // selector applies (fixed, plan pb), not the global agent
    let sel_file = "mode: fixed\ndefault_plan: pb\n";
    e.project_set("demo", &repo, Some(""), Some(sel_file));
    e.start_plan("project selector", None, None, &[]);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "pb" && ov["plan"]["project"] == "demo" && counts(&e, "select") == 0,
        "project selector override: {}",
        ov["plan"]
    );
    e.wait_completed(LONG_WAIT);
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1 && dec[0]["source"] != "user" && dec[0]["source"] != "selector_agent",
        "decision of a project selector: {dec:?}"
    );

    // 5. a project on another repository does not apply: the agent selects
    e.project_set("demo", &repo, Some("pa"), None);
    let other = e.root.join("other-repo");
    let src = e.repo.display().to_string();
    let dst = other.display().to_string();
    e.git(&e.root, &["clone", "-q", &src, &dst]);
    e.json(&["trust", "grant", &dst]);
    e.start_plan_in(&other, "elsewhere", None, None, &[]);
    e.wait_completed(LONG_WAIT);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "pb"
            && ov["plan"]["source"] == "selector_agent"
            && ov.get("plan").is_some_and(|p| p.get("project").is_none()),
        "another repository is not the project's: {}",
        ov["plan"]
    );
    chk!(s, counts(&e, "select") == 1, "the selector ran for it");
    s.finish(&e);
}

// ------------------------------------------------------------------ 16. restarts

/// The service restarts while the selector's proposal waits for
/// confirmation: the question and the selection survive, nothing is selected
/// twice, and the answer continues the objective.
#[test]
fn restart_during_selector_confirmation() {
    let mut sc = plan_scenario();
    sc.select_difficulty = "trivial".into();
    let mut e = new_env(sc);
    let mut s = Soft::new();
    e.selector_save(&agent_selector("always", ""));
    e.start_plan("restart confirm", None, None, &[]);
    let q = e.wait_escalation("plan_selection");
    e.wait_waiting();
    e.stop();
    e.start();
    let q2 = e.wait_escalation("plan_selection");
    chk!(
        s,
        q2.s("id") == q.s("id") && Env::option_keys(&q2) == Env::option_keys(&q),
        "the same question after the restart: {q} vs {q2}"
    );
    std::thread::sleep(Duration::from_millis(800));
    chk!(
        s,
        e.job_counts() == [("select".to_owned(), 1)].into()
            && selecting(&e)
            && e.overview()["state"] == "waiting_input"
            && e.runs(job::SELECT).len() == 1,
        "state after the restart: jobs {:?} {}",
        e.job_counts(),
        e.overview()
    );
    e.answer(q.s("id"), "accept", None);
    accept_and_complete(&e);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "quick" && ov["plan"]["source"] == "selector_agent",
        "plan {}",
        ov["plan"]
    );
    chk!(
        s,
        e.decisions().len() == 1 && counts(&e, "select") == 1 && counts(&e, "implement") == 1,
        "decisions {} jobs {:?}",
        e.decisions().len(),
        e.job_counts()
    );
    s.finish(&e);
}

/// The service restarts while a quick plan's implementer runs: the attempt is
/// reconciled, the plan and its decision are untouched, the work finishes once
/// and the acceptance question still gates completion.
#[test]
fn restart_during_quick_implement() {
    let mut sc = plan_scenario();
    sc.gates = vec![gate(job::IMPLEMENT, "impl")];
    let mut e = new_env(sc);
    let mut s = Soft::new();
    e.start_plan("restart quick", Some("quick"), None, &[]);
    let mut running = String::new();
    e.wait_until("the implementation is running", LONG_WAIT, || {
        if let Some(j) = e
            .jobs_of("implement")
            .iter()
            .find(|j| j.state.as_str() == "running")
        {
            running = j.id.clone();
            return true;
        }
        false
    });
    let before = e.overview()["plan"].clone();
    e.stop();
    e.start();
    chk!(
        s,
        e.overview()["plan"] == before && e.decisions().len() == 1,
        "plan and decision survive the restart: {} / {}",
        e.overview()["plan"],
        e.decisions().len()
    );
    e.open_gate("impl");
    let q = e.wait_escalation("acceptance");
    e.wait_waiting();
    let ats = e.attempts_of(&running);
    chk!(
        s,
        ats.len() >= 2
            && ats.last().is_some_and(|a| a.state.as_str() == "succeeded")
            && ats
                .first()
                .is_some_and(|a| !matches!(a.state.as_str(), "running" | "succeeded")),
        "attempts of the interrupted job: {:?}",
        ats.iter().map(|a| a.state.as_str()).collect::<Vec<_>>()
    );
    let snap = e.snapshot();
    chk!(
        s,
        counts(&e, "implement") == 1
            && records_of(&snap, "task").len() == 1
            && records_of(&snap, "candidate").len() == 1
            && records_of(&snap, "approval")
                .iter()
                .filter(|a| a.data.s("target_kind") == "task")
                .count()
                == 1,
        "one job, task, task approval and candidate: {:?} tasks={} cands={} approvals={:?}",
        e.job_counts(),
        records_of(&snap, "task").len(),
        records_of(&snap, "candidate").len(),
        records_of(&snap, "approval")
            .iter()
            .map(|a| &a.data)
            .collect::<Vec<_>>()
    );
    chk!(
        s,
        e.overview()["state"] == "waiting_input" && e.overview()["plan"] == before,
        "state {} after the work",
        e.overview()["state"]
    );
    e.answer(q.s("id"), "accept", None);
    e.wait_completed(LONG_WAIT);
    chk!(
        s,
        e.overview()["state"] == "completed" && e.decisions().len() == 1,
        "final state {}",
        e.overview()["state"]
    );
    s.finish(&e);
}
