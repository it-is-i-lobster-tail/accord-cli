//! Communication between agents, the manager and the user (docs/PLANS.md,
//! "Who a phase may talk to" and "Manager"), through real processes:
//! disputes ruled by a consulted phase (which consults onward), the chain
//! running out to the user's inbox, requests that block part of the work
//! or its result (parking and resuming in the same session), asking the
//! manager while work runs, and a widened manager answering from the
//! record and approving a listed phase.

use std::time::Duration;

use accord_e2e::scenario::{ConsultAsk, ConsultReply, Gate, ImplRound, ManagerRun, Question};
use serde_json::Value;

use crate::chk;
use crate::defect::defect_scenario;
use crate::harness::*;
use crate::kv::*;

fn note_round(note: &str) -> ImplRound {
    ImplRound {
        files: [("NOTES.md".to_owned(), format!("{note} {{task_key}}\n"))].into(),
        summary: format!("{note}; no code change"),
        ..ImplRound::default()
    }
}

/// The defect scenario (the tester's round-trip check fails on the first
/// candidate) where the first corrective run changes nothing that matters.
/// `fixes` decides whether the corrective run after the ruling fixes the
/// reader. The architect, consulted on the dispute, first consults the
/// researcher.
fn dispute_scenario(fixes: bool) -> accord_e2e::scenario::Scenario {
    let mut sc = defect_scenario();
    let real_fix = sc.implement.get("fix-*").cloned().unwrap_or_default();
    let mut rounds = vec![note_round("tried")];
    if fixes {
        rounds.extend(real_fix);
    } else {
        rounds.push(note_round("tried again"));
    }
    sc.implement.insert("fix-*".into(), rounds);
    sc.consult_replies.insert(
        "design".into(),
        vec![ConsultReply {
            answer: "The tester is right: the reader must accept what the writer emits.".into(),
            ruling: "side_with_checker".into(),
            onward: Some(ConsultAsk {
                phase: "research".into(),
                question: "Which separator does the repository already use?".into(),
                ..ConsultAsk::default()
            }),
        }],
    );
    sc.consult_replies.insert(
        "research".into(),
        vec![ConsultReply {
            answer: "The repository uses key=value throughout.".into(),
            ..ConsultReply::default()
        }],
    );
    sc
}

/// Waits for completion, tolerating `waiting_input` on the way (an open
/// question that blocks part of the work, or one the manager answers).
fn wait_done(e: &Env) {
    e.wait_until("objective completed", LONG_WAIT, || {
        e.try_json(&["board", &e.obj, "overview"])
            .is_some_and(|v| v.s("state") == "completed")
    });
    e.settle_trace(true);
}

fn one_correction(c: &mut accord_core::Config) {
    c.limits.max_correction_rounds = 1;
}

fn consultations(e: &Env) -> Vec<accord_core::Record> {
    records_of(&e.snapshot(), "consultation")
        .into_iter()
        .cloned()
        .collect()
}

/// 1. The implementer and the tester cannot agree (the correction bound
///    runs out): the full plan's chain consults the architect, who consults
///    the researcher before ruling; the ruling is recorded as a decision,
///    both sides get one more round, and that round resolves it.
#[test]
fn dispute_ruled_by_the_architect_after_consulting_research() {
    let mut e = Env::new(dispute_scenario(true), one_correction);
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let cons = consultations(&e);
    let dispute: Vec<_> = cons
        .iter()
        .filter(|c| !c.data["dispute"].is_null())
        .collect();
    chk!(
        s,
        dispute.len() == 1
            && dispute[0].state == "answered"
            && dispute[0].data.s("target") == "design"
            && dispute[0].data.s("ruling") == "side_with_checker"
            && dispute[0].data["dispute"].s("phase") == "verify",
        "one dispute in verify, ruled by design: {:?}",
        dispute.iter().map(|c| &c.data).collect::<Vec<_>>()
    );
    let onward: Vec<_> = cons
        .iter()
        .filter(|c| c.data.s("target") == "research")
        .collect();
    chk!(
        s,
        onward.len() == 1
            && onward[0].state == "answered"
            && onward[0].data.s("asker_phase") == "design"
            && onward[0].data.a("chain").len() == 2,
        "the architect consulted research once: {:?}",
        onward.iter().map(|c| &c.data).collect::<Vec<_>>()
    );
    // The ruling is a decision.
    let did = dispute
        .first()
        .map(|c| c.data.s("decision").to_owned())
        .unwrap_or_default();
    let decisions: Vec<_> = records_of(&e.snapshot(), "decision")
        .into_iter()
        .filter(|d| d.id == did && d.data.s("subject") == "ruling")
        .cloned()
        .collect();
    chk!(s, decisions.len() == 1, "ruling decision {did} not found");
    let dv = e.view("decisions");
    chk!(
        s,
        dv.a("rulings").len() == 1 && dv.a("consultations").len() == 2,
        "decisions view: rulings {} consultations {}",
        dv.a("rulings").len(),
        dv.a("consultations").len()
    );
    // Consult jobs run in the consulted authors' sessions; the architect's
    // run parked on its onward consultation and resumed in the same session.
    let consult_runs = e.trace_for("consult");
    let design_runs: Vec<_> = consult_runs
        .iter()
        .filter(|t| t.persona == "architect")
        .collect();
    chk!(
        s,
        design_runs.len() == 2 && design_runs[0].parked && design_runs[1].resume,
        "architect consult runs: {:?}",
        design_runs
            .iter()
            .map(|t| (t.parked, t.resume, &t.session))
            .collect::<Vec<_>>()
    );
    if design_runs.len() == 2 {
        chk!(
            s,
            design_runs[0].session == design_runs[1].session,
            "the architect resumed in another session"
        );
    }
    // Exactly one more round: three verifications.
    let ver = e.trace_for("verify");
    chk!(
        s,
        ver.len() == 3,
        "want 3 verifications (2 before the ruling, 1 after), got {}",
        ver.len()
    );
    s.finish(&e);
}

/// 2. The chain runs out: the round after the ruling also ends without
///    accord, so the next step (`ask_human`) puts the question in the
///    manager's inbox, with what it blocks and the original request.
#[test]
fn exhausted_chain_asks_the_human_through_the_inbox() {
    let mut e = Env::new(dispute_scenario(false), one_correction);
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    let q = e.wait_question(LONG_WAIT, |q| q.s("escalation") == "correction_rounds");
    e.wait_state("waiting_input", Duration::from_secs(30));
    let mut s = Soft::new();
    let inbox = &q["inbox"];
    chk!(
        s,
        !inbox.s("blocks").is_empty() && inbox["original"].is_object(),
        "inbox entry carries what it blocks and the original request: {q}"
    );
    let rulings = e.view("decisions");
    chk!(
        s,
        rulings.a("rulings").len() == 1,
        "the architect ruled once before the user was asked: {}",
        rulings["rulings"]
    );
    chk!(
        s,
        e.trace_for("verify").len() == 3,
        "verifications: {}",
        e.trace_for("verify").len()
    );
    s.finish(&e);
}

fn ask(title: &str, blocks: &str, part: &str) -> Question {
    Question {
        title: title.into(),
        context: "The brief leaves it open.".into(),
        recommendation: "Pick the simplest.".into(),
        blocks: blocks.into(),
        part: part.into(),
        ..Question::default()
    }
}

/// 3. A question that blocks only part of the work lets the implementer
///    submit; its answer reaches the next run of that job at check-in. A
///    question that blocks the result parks the job (no attempt charged);
///    the answer resumes it in the same session, and it submits.
#[test]
fn part_blocking_flows_on_and_result_blocking_parks_and_resumes() {
    let mut sc = kv_scenario();
    let writer = sc.implement.get("t1-writer").cloned().unwrap_or_default();
    let mut w0 = writer.first().cloned().unwrap_or_default();
    w0.questions = vec![ask("Document the writer's flags?", "part", "docs")];
    // The writer keeps working; it checks in again (once the test has
    // answered) before it submits.
    w0.then_gate = "writer-checkin".into();
    sc.implement.insert("t1-writer".into(), vec![w0]);
    let reader = sc.implement.get("t2-reader").cloned().unwrap_or_default();
    let mut r0 = reader.first().cloned().unwrap_or_default();
    r0.questions = vec![ask("Should the reader skip blank lines?", "result", "")];
    sc.implement.insert("t2-reader".into(), vec![r0]);
    let mut e = new_env(sc);
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    let mut s = Soft::new();
    let part = e.wait_question(LONG_WAIT, |q| q.s("title").starts_with("Document"));
    chk!(
        s,
        part["inbox"].s("blocks") == "part",
        "the part question is grouped as part: {part}"
    );
    e.must_cli(&["answer", part.s("id"), "--text", "Yes, a usage line."]);
    e.open_gate("writer-checkin");
    let result = e.wait_question(LONG_WAIT, |q| q.s("title").starts_with("Should the reader"));
    chk!(
        s,
        result["inbox"].s("blocks") == "result",
        "the result question is grouped first as result: {result}"
    );
    // The reader's job parked.
    e.wait_until("the reader job waits", Duration::from_secs(60), || {
        e.jobs_of("implement")
            .iter()
            .any(|j| j.state.as_str() == "waiting")
    });
    e.must_cli(&["answer", result.s("id"), "--text", "Yes, skip them."]);
    wait_done(&e);
    let runs = e.trace_for("implement");
    let writer_runs: Vec<_> = runs.iter().filter(|t| t.task_key == "t1-writer").collect();
    chk!(
        s,
        writer_runs.len() == 1
            && !writer_runs[0].parked
            && writer_runs[0].tickets_after.contains("Yes, a usage line."),
        "the writer kept working with its part question open, saw the answer at check-in and submitted: {:?}",
        writer_runs
            .iter()
            .map(|t| (t.parked, &t.tickets_after))
            .collect::<Vec<_>>()
    );
    let reader_runs: Vec<_> = runs.iter().filter(|t| t.task_key == "t2-reader").collect();
    chk!(
        s,
        reader_runs.len() == 2
            && reader_runs[0].parked
            && reader_runs[1].resume
            && reader_runs[0].session == reader_runs[1].session
            && reader_runs[1].tickets.contains("Yes, skip them."),
        "the reader parked and resumed in its session with the answer: {:?}",
        reader_runs
            .iter()
            .map(|t| (t.parked, t.resume, &t.session, &t.tickets))
            .collect::<Vec<_>>()
    );
    for j in e.jobs_of("implement") {
        chk!(
            s,
            j.attempts_used() == 1,
            "job {} used {} attempts (parking charges none)",
            j.id,
            j.attempts_used()
        );
    }
    s.finish(&e);
}

/// 4. Asking the manager while an agent works: the reply comes from the
///    manager's own run (its own slot); the working agent is not
///    interrupted.
#[test]
fn asking_the_manager_interrupts_no_worker() {
    let mut sc = kv_scenario();
    sc.manager = vec![ManagerRun {
        reply: "MANAGER-STATUS: the writer is being implemented.".into(),
        ..ManagerRun::default()
    }];
    sc.gates.push(Gate {
        job: "implement".into(),
        key_prefix: "t1-writer".into(),
        skip: 0,
        name: "hold-writer".into(),
    });
    let mut e = new_env(sc);
    let crits = kv_criteria();
    let obj = e.start_objective("kv toolkit", &crit_args(&crits));
    e.wait_until("the writer is running", LONG_WAIT, || {
        e.jobs_of("implement")
            .iter()
            .any(|j| j.state.as_str() == "running")
    });
    let held: Vec<accord_core::Job> = e
        .jobs_of("implement")
        .into_iter()
        .filter(|j| j.state.as_str() == "running")
        .collect();
    let mut s = Soft::new();
    let r = e.json(&["ask", &obj, "How far along are we?", "--wait", "45"]);
    chk!(
        s,
        r.s("status") == "answered" && r.s("answer").contains("MANAGER-STATUS"),
        "manager reply: {r}"
    );
    for j in &held {
        let now: Vec<_> = e.attempts_of(&j.id);
        chk!(
            s,
            now.len() == 1 && now[0].state.as_str() == "running",
            "job {} was disturbed: {:?}",
            j.id,
            now.iter().map(|a| a.state).collect::<Vec<_>>()
        );
    }
    let mgr = e.trace_for("manage");
    chk!(
        s,
        mgr.len() == 1 && mgr[0].persona == "manager",
        "one manager run: {:?}",
        mgr.iter().map(|t| &t.persona).collect::<Vec<_>>()
    );
    // Fetching the ticket again returns the same reply.
    let again = e.json(&["ask", &obj, "And now?", "--wait", "0"]);
    chk!(
        s,
        !again.s("ticket").is_empty(),
        "a ticket comes back at once: {again}"
    );
    e.open_gate("hold-writer");
    e.wait_completed(LONG_WAIT);
    s.finish(&e);
}

/// 5. A widened manager (`answer_from_record`, `approve_phases: [design]`)
///    answers the implementer's question from the record (marked as the
///    manager's, citing a criterion) and gives the design approval the plan
///    requires, without the user.
#[test]
fn widened_manager_answers_from_the_record_and_approves_design() {
    let mut sc = kv_scenario();
    sc.manager = vec![ManagerRun {
        answer_from_record: true,
        approve_phases: true,
        ..ManagerRun::default()
    }];
    let writer = sc.implement.get("t1-writer").cloned().unwrap_or_default();
    let mut w0 = writer.first().cloned().unwrap_or_default();
    w0.questions = vec![ask("Which separator does the writer emit?", "result", "")];
    sc.implement.insert("t1-writer".into(), vec![w0]);
    let mut e = new_env(sc);
    let full = include_str!("../../../accord-plan/plans/full.yaml");
    let yaml = full.replacen("name: full", "name: managed", 1).replacen(
        "    check:\n      agent: challenger",
        "    human: {approve: always}\n    check:\n      agent: challenger",
        1,
    ) + "\nmanager:\n  can: [answer_from_record, {approve_phases: [design]}]\n";
    e.plan_save("managed", &yaml);
    e.start_plan("kv toolkit", Some("managed"), None, &[]);
    // The objective waits on the approval until the manager gives it.
    wait_done(&e);
    let mut s = Soft::new();
    let qs = e.questions(true);
    let approval: Vec<&Value> = qs
        .iter()
        .filter(|q| q.s("escalation") == "phase_approval")
        .collect();
    chk!(
        s,
        approval.len() == 1 && approval[0]["manager"].s("ability") == "approve_phases",
        "the design approval was the manager's: {approval:?}"
    );
    let agent: Vec<&Value> = qs
        .iter()
        .filter(|q| q.s("title").starts_with("Which separator"))
        .collect();
    chk!(
        s,
        agent.len() == 1
            && agent[0]["manager"].s("ability") == "answer_from_record"
            && !agent[0]["manager"].a("based_on").is_empty(),
        "the agent question was answered from the record: {agent:?}"
    );
    let notes = e.view("decisions");
    let abilities: Vec<String> = notes
        .a("manager")
        .iter()
        .map(|n| n.s("ability").to_owned())
        .collect();
    chk!(
        s,
        contains(&abilities, "approve_phases") && contains(&abilities, "answer_from_record"),
        "manager activity records each ability: {abilities:?}"
    );
    s.finish(&e);
}
