//! Dual design approval and the design-round escalation.

use std::time::Duration;

use accord_core::Config;
use accord_core::Persona;
use serde_json::Value;

use crate::chk;
use crate::happy::first_start;
use crate::harness::*;
use crate::kv::*;

fn has_verdict(vs: &[Value], persona: &str, verdict: &str) -> bool {
    vs.iter()
        .any(|v| v.s("persona") == persona && v.s("verdict") == verdict)
}

/// The challenger challenges round 1 and approves round 2. The architect gets
/// the challenge, the dissent stays visible after the later approval, and only
/// the approved baseline unlocks planning.
#[test]
fn dual_design_approval() {
    let mut sc = kv_scenario();
    sc.challenger_verdicts = vec!["challenge".into(), "approve".into()];
    let mut e = new_env(sc);
    let crits = kv_criteria();
    let obj = e.start_objective("kv toolkit", &crit_args(&crits));
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();

    let design = e.view("design");
    let bl = design.a("baselines");
    assert_eq!(
        bl.len(),
        2,
        "want 2 baselines (challenged, approved): {design}"
    );
    let (b1, b2) = (&bl[0], &bl[1]);
    // Round 1 was challenged; once the architect proposes round 2 it is marked superseded.
    chk!(
        s,
        (b1.s("state") == "challenged" || b1.s("state") == "superseded")
            && b2.s("state") == "approved"
            && b2.b("approved")
            && !b1.b("approved"),
        "baseline states: {} / {}",
        b1.s("state"),
        b2.s("state")
    );
    chk!(
        s,
        design.s("approved_baseline_id") == b2.s("id") && design.b("has_approved_current_design"),
        "approved baseline = {:?}, want {}",
        design.s("approved_baseline_id"),
        b2.s("id")
    );
    chk!(
        s,
        has_verdict(b1.a("verdicts"), "challenger", "challenge")
            && has_verdict(b1.a("verdicts"), "architect", "approve"),
        "round-1 verdicts (architect approve + challenger challenge expected): {}",
        b1["verdicts"]
    );
    chk!(
        s,
        has_verdict(b2.a("verdicts"), "challenger", "approve")
            && has_verdict(b2.a("verdicts"), "architect", "approve"),
        "round-2 verdicts (both approve expected): {}",
        b2["verdicts"]
    );

    let dec = e.view("decisions");
    chk!(
        s,
        dec.n("challenges") >= 1,
        "dissent lost: decisions view reports {} challenges",
        dec.n("challenges")
    );
    let dissent = dec
        .a("approvals")
        .iter()
        .find(|d| d.s("persona") == "challenger" && d.s("verdict") == "challenge");
    match dissent {
        None => s.push(format!(
            "decisions view lacks the challenge: {}",
            dec["approvals"]
        )),
        Some(d) => {
            chk!(
                s,
                !d.s("rationale").is_empty()
                    && !d.a("conditions").is_empty()
                    && d.s("target_kind") == "baseline",
                "dissent not preserved in full: {d}"
            );
            chk!(
                s,
                !d.b("current"),
                "the superseded challenge must not count as current"
            );
            chk!(
                s,
                d["target"].s("id") == b1.s("id"),
                "dissent targets {}, want the challenged baseline {}",
                d["target"].s("id"),
                b1.s("id")
            );
        }
    }

    // The architect was shown the challenge; the second design revised the sections.
    let d = e.trace_for("design");
    chk!(
        s,
        d.len() == 2
            && d[0].result == "challenges_in_prompt=false"
            && d[1].result == "challenges_in_prompt=true",
        "design trace: {d:?}"
    );
    chk!(
        s,
        e.trace_for("challenge").len() == 2,
        "want 2 challenge runs"
    );
    // Planning only started after the approving challenge.
    let act = e.activity();
    let plan_start = first_start(&act, "plan").expect("plan ran");
    let snap = e.snapshot();
    for ar in records_of(&snap, "approval") {
        if ar.data.s("target_kind") == "baseline"
            && ar.data.s("persona") == "challenger"
            && ar.data.s("verdict") == "approve"
        {
            chk!(
                s,
                plan_start >= ar.created_at,
                "planning started before the challenger approved"
            );
        }
    }
    // Persisted roles: one architect and one challenger assignment across the rounds.
    chk!(
        s,
        assignments_of(&act, Persona::Architect).len() == 1
            && assignments_of(&act, Persona::Challenger).len() == 1,
        "design roles were re-assigned between rounds"
    );
    let _ = obj;
    s.finish(&e);
}

fn small_design_rounds(max: i64) -> impl FnOnce(&mut Config) {
    move |c| c.limits.max_design_rounds = max
}

fn always_challenge() -> accord_e2e::scenario::Scenario {
    let mut sc = kv_scenario();
    sc.challenger_verdicts = vec!["challenge".into()];
    sc
}

fn await_design_escalation(e: &Env) -> Value {
    let q = e.wait_question(Duration::from_secs(60), |q| {
        q.s("escalation") == "design_rounds"
    });
    e.wait_state("waiting_input", Duration::from_secs(30));
    let mut s = Soft::new();
    chk!(
        s,
        !q.s("title").is_empty()
            && !q.s("context").is_empty()
            && q.a("options").len() >= 2
            && !q.s("recommendation").is_empty(),
        "escalation question incomplete: {q}"
    );
    let mut keys = Vec::new();
    for o in q.a("options") {
        chk!(
            s,
            !o.s("label").is_empty() && !o.s("consequences").is_empty(),
            "option {:?} lacks label or consequences: {o}",
            o.s("key")
        );
        keys.push(o.s("key").to_owned());
    }
    chk!(
        s,
        contains(&keys, "continue") && contains(&keys, "stop"),
        "want continue and stop options, got {keys:?}"
    );
    s.finish(e);
    q
}

/// A challenger that never approves exhausts the design rounds; the objective
/// waits for the user; `stop` cancels it.
#[test]
fn design_escalation_stop() {
    let mut e = Env::new(always_challenge(), small_design_rounds(2));
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    let q = await_design_escalation(&e);
    let mut s = Soft::new();

    // Bounded: exactly max_design_rounds design and challenge runs, then nothing more.
    std::thread::sleep(Duration::from_millis(1500));
    chk!(
        s,
        e.trace_for("design").len() == 2,
        "design ran {} times, limit is 2",
        e.trace_for("design").len()
    );
    chk!(
        s,
        e.trace_for("challenge").len() == 2,
        "challenge ran {} times, want 2",
        e.trace_for("challenge").len()
    );
    chk!(
        s,
        e.overview().s("state") == "waiting_input",
        "objective should wait for the user"
    );
    // Both positions stay visible.
    let dec = e.view("decisions");
    chk!(
        s,
        dec.n("challenges") == 2,
        "want both challenges visible, got {}",
        dec.n("challenges")
    );

    e.answer(q.s("id"), "stop", None);
    e.wait_state("cancelled", Duration::from_secs(30));
    std::thread::sleep(Duration::from_millis(700));
    chk!(
        s,
        e.trace_for("design").len() == 2,
        "work continued after stop: {} design runs",
        e.trace_for("design").len()
    );
    for j in e.activity().jobs {
        chk!(
            s,
            !matches!(j.state.as_str(), "queued" | "running"),
            "job {} ({}) still {} after stop",
            j.id,
            j.kind,
            j.state
        );
    }
    let qs = e.questions(true);
    chk!(
        s,
        qs.len() == 1
            && qs[0].s("state") == "answered"
            && qs[0]["answer"].s("option_key") == "stop",
        "answer not retained on the question: {qs:?}"
    );
    s.finish(&e);
}

/// Answering `continue` grants another batch of rounds and the loop completes
/// once the challenger approves.
#[test]
fn design_escalation_continue() {
    let mut sc = kv_scenario();
    sc.challenger_verdicts = vec!["challenge".into(), "challenge".into(), "approve".into()];
    let mut e = Env::new(sc, small_design_rounds(2));
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    let q = await_design_escalation(&e);
    assert_eq!(
        e.trace_for("design").len(),
        2,
        "design ran a different number of times before escalating"
    );
    e.answer(q.s("id"), "continue", Some("one more try"));
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    chk!(
        s,
        e.trace_for("design").len() == 3,
        "design ran {} times, want 3",
        e.trace_for("design").len()
    );
    let qs = e.questions(true);
    chk!(
        s,
        qs.len() == 1
            && qs[0]["answer"].s("option_key") == "continue"
            && qs[0]["answer"].s("text") == "one more try"
            && qs[0].s("state") == "answered",
        "answer not retained: {qs:?}"
    );
    let dec = e.view("decisions");
    chk!(
        s,
        dec.n("challenges") == 2 && dec.a("answered_questions").len() == 1,
        "decisions view: challenges={} answered={}",
        dec.n("challenges"),
        dec.a("answered_questions").len()
    );
    s.finish(&e);
}
