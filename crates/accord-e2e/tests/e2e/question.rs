//! User questions: architect questions, answers reaching later workers and
//! implementer blockers.

use std::time::{Duration, Instant};

use accord_e2e::scenario::{DesignRound, ImplRound, QOption, Question, Section};

use crate::chk;
use crate::harness::*;
use crate::kv::*;

const ANSWER_MARKER: &str = "USE-THE-EQUALS-SIGN";

fn separator_question(blocks_task: bool) -> Question {
    Question {
        title: "Which separator should the line format use?".into(),
        context: "The brief does not say whether lines are key=value or key: value.".into(),
        options: vec![
            QOption {
                key: "equals".into(),
                label: "key=value".into(),
                consequences: "Matches shell assignment syntax; values may not contain newlines."
                    .into(),
            },
            QOption {
                key: "colon".into(),
                label: "key: value".into(),
                consequences: "Matches HTTP headers; keys may not contain colons.".into(),
            },
        ],
        recommendation: "equals: it is the simplest to parse in sh.".into(),
        blocks_task,
        ..Question::default()
    }
}

fn sections(format_body: &str) -> Vec<Section> {
    vec![
        Section {
            key: "overview".into(),
            title: "Overview".into(),
            body: "Writer and reader joined by a line format.".into(),
        },
        Section {
            key: "format".into(),
            title: "Line format".into(),
            body: format_body.into(),
        },
    ]
}

/// The architect's revision once the separator question is answered.
fn answered_design_round() -> DesignRound {
    DesignRound {
        sections: sections("One `key=value` pair per line, as the user decided."),
        rationale: "Revised with the user's separator decision.".into(),
        questions: vec![],
    }
}

fn question_scenario() -> accord_e2e::scenario::Scenario {
    let mut sc = kv_scenario();
    sc.marker = ANSWER_MARKER.into();
    sc.design = vec![
        DesignRound {
            sections: sections("Separator pending a user decision."),
            rationale: "Design proposed; the separator needs a decision.".into(),
            questions: vec![separator_question(false)],
        },
        answered_design_round(),
    ];
    sc
}

/// A design-time question with options (blocking the architect's result,
/// the default) parks the design job: its baseline is refused, the
/// objective waits (waiting_input), nothing further is scheduled until the
/// user answers; the answer resumes the same design job, is kept on the
/// record and reaches later workers.
#[test]
fn architect_question_blocks_objective() {
    let mut e = new_env(question_scenario());
    let crits = kv_criteria();
    let obj = e.start_objective("kv toolkit", &crit_args(&crits));
    let q = e.wait_question(LONG_WAIT, |_| true);
    e.wait_state("waiting_input", Duration::from_secs(30));
    let mut s = Soft::new();
    let qid = q.s("id").to_owned();
    chk!(
        s,
        !q.s("title").is_empty()
            && q.a("options").len() == 2
            && !q.s("recommendation").is_empty()
            && !q.a("options")[0].s("consequences").is_empty()
            && q.s("state") == "open",
        "question incomplete: {q}"
    );
    chk!(
        s,
        q.s("source").starts_with("architect:"),
        "question source {:?}",
        q.s("source")
    );
    let ov = e.overview();
    let oq = ov.a("open_questions");
    chk!(
        s,
        oq.len() == 1
            && oq[0].s("id") == qid
            && oq[0].a("blocked_work").first().and_then(|v| v.as_str()) == Some("whole objective"),
        "overview open questions: {}",
        ov["open_questions"]
    );
    chk!(
        s,
        ov.s("status_reason").contains(&qid),
        "status reason {:?} should point at the question",
        ov.s("status_reason")
    );
    // Nothing proceeds while the question is open.
    std::thread::sleep(Duration::from_millis(1500));
    chk!(
        s,
        e.trace_for("challenge").is_empty(),
        "the challenger ran while the objective waits for the user"
    );
    for j in e.activity().jobs {
        chk!(
            s,
            matches!(j.kind.as_str(), "research" | "design"),
            "job {} ({}) was created while waiting for the user",
            j.id,
            j.kind
        );
    }
    chk!(
        s,
        e.overview().s("state") == "waiting_input",
        "state changed while the question is open"
    );
    chk!(
        s,
        e.questions(false).len() == 1,
        "accord questions: {:?}",
        e.questions(false)
    );

    e.answer(&qid, "equals", Some(ANSWER_MARKER));
    e.wait_completed(LONG_WAIT);

    let qs = e.questions(true);
    chk!(
        s,
        qs.len() == 1
            && qs[0].s("state") == "answered"
            && qs[0]["answer"].s("option_key") == "equals"
            && qs[0]["answer"].s("text") == ANSWER_MARKER,
        "answer not retained: {qs:?}"
    );
    chk!(s, e.questions(false).is_empty(), "question still open");
    let rec = e.history(&qid);
    chk!(
        s,
        rec.revisions.len() == 2
            && rec.revisions[1].actor == "user"
            && rec.revisions[0].state == "open",
        "question history: {:?}",
        rec.revisions
            .iter()
            .map(|r| (r.actor.clone(), r.state.clone()))
            .collect::<Vec<_>>()
    );
    for tl in e.trace_for("plan") {
        chk!(
            s,
            tl.marker,
            "the user's answer is missing from the plan prompt"
        );
    }
    let ch = e.trace_for("challenge");
    chk!(s, ch.len() == 1, "challenge ran {} times", ch.len());
    // The baseline proposed with the question was refused (the question
    // blocks the result): the design job parked and resumed in the same
    // session with the answer in its prompt.
    let des = e.trace_for("design");
    chk!(
        s,
        des.len() == 2 && !des[0].marker && des[0].parked && des[1].marker && !des[1].parked,
        "design runs should be (question + park, resumed with the answer): {:?}",
        des.iter().map(|d| (d.marker, d.parked)).collect::<Vec<_>>()
    );
    if des.len() == 2 {
        chk!(
            s,
            des[1].resume && des[1].session == des[0].session,
            "the parked design job resumes its session"
        );
    }
    if ch.len() == 1 {
        chk!(
            s,
            ch[0].marker,
            "the user's answer is missing from the challenger's prompt"
        );
    }
    let snap = e.snapshot();
    let (mut approved, mut superseded) = (0, 0);
    for r in records_of(&snap, "baseline") {
        match r.state.as_str() {
            "approved" => {
                approved += 1;
                chk!(
                    s,
                    r.data.n("round") == 1,
                    "approved baseline round {}, want 1 (the parked round resumed)",
                    r.data.n("round")
                );
            }
            "superseded" => superseded += 1,
            _ => {}
        }
    }
    chk!(
        s,
        approved == 1 && superseded == 0,
        "baselines: approved={approved} superseded={superseded}, want 1/0"
    );
    let dec = e.view("decisions");
    let aq = dec.a("answered_questions");
    chk!(
        s,
        aq.len() == 1 && aq[0].s("id") == qid && !aq[0].s("answered_label").is_empty(),
        "decisions view lacks the answered question: {}",
        dec["answered_questions"]
    );
    let _ = obj;
    s.finish(&e);
}

/// A decision the user made on a design question changes what must be built,
/// so the implementers have to see it, not only the planner.
#[test]
fn user_answer_reaches_implementers() {
    let mut e = new_env(question_scenario());
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    let q = e.wait_question(LONG_WAIT, |_| true);
    e.answer(q.s("id"), "equals", Some(ANSWER_MARKER));
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let imp = e.trace_for("implement");
    chk!(s, !imp.is_empty(), "no implementers ran");
    for tl in &imp {
        chk!(
            s,
            tl.marker,
            "the user's answer is missing from the implementer's prompt for {}",
            tl.task_key
        );
    }
    // Reviewers, the integrator and the tester see it too (product answers
    // are requirements, even for fresh eyes).
    for job in [
        "review",
        "integrate",
        "verify",
        "plan",
        "plan_check",
        "challenge",
    ] {
        let runs = e.trace_for(job);
        chk!(s, !runs.is_empty(), "no {job} runs");
        for tl in runs {
            chk!(
                s,
                tl.marker,
                "the user's answer is missing from the {job} prompt ({})",
                tl.task_key
            );
        }
    }
    s.finish(&e);
}

/// An implementer that cannot proceed reports a blocker and a question; its
/// task is blocked, the dependent task does not start, and after the user
/// answers the flow completes.
#[test]
fn implementer_blocker_blocks_dependents() {
    let mut sc = kv_scenario();
    sc.marker = ANSWER_MARKER.into();
    let real = sc.implement["t1-writer"][0].clone();
    sc.implement.insert(
        "t1-writer".into(),
        vec![
            ImplRound {
                blocker: "The task does not say which separator to emit.".into(),
                summary: "Blocked on the line format".into(),
                questions: vec![separator_question(true)],
                ..ImplRound::default()
            },
            real,
        ],
    );
    let mut e = new_env(sc);
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    let mut s = Soft::new();

    let mut blocked = String::new();
    e.wait_until("t1 blocked", LONG_WAIT, || {
        let w = e.work();
        for tk in w.a("tasks") {
            if tk.s("key") == "t1-writer" && tk.s("state") == "blocked" {
                blocked = tk.s("id").to_owned();
                return true;
            }
        }
        false
    });
    e.wait_question(Duration::from_secs(30), |_| true);
    let qs = e.questions(false);
    chk!(s, !qs.is_empty(), "no open question for the blocked task");
    let want = separator_question(true).title;
    let mut own = None;
    for q in &qs {
        if q.s("title") == want {
            own = Some(q);
        }
        chk!(
            s,
            q.a("options").len() >= 2 && !q.s("recommendation").is_empty(),
            "question {} lacks options/recommendation",
            q.s("id")
        );
    }
    chk!(
        s,
        own.is_some_and(
            |q| q.a("blocks").len() == 1 && q.a("blocks")[0].as_str() == Some(blocked.as_str())
        ),
        "the worker's own question should block exactly its task: {qs:?}"
    );
    // Dependent work does not proceed.
    std::thread::sleep(Duration::from_millis(1500));
    for tk in e.work().a("tasks") {
        if tk.s("key") == "t2-reader" {
            chk!(
                s,
                tk.s("state") == "pending",
                "dependent task moved to {} while its dependency is blocked",
                tk.s("state")
            );
        }
    }
    for tl in e.trace() {
        chk!(
            s,
            tl.task_key != "t2-reader",
            "dependent task t2 had a worker run while t1 is blocked: {tl:?}"
        );
    }
    let ov = e.overview();
    chk!(
        s,
        ov.s("state") != "completed" && ov.s("readiness") != "ready",
        "ready with a blocked task"
    );
    let acc = e.acceptance();
    let st: Vec<&str> = acc
        .a("criteria")
        .iter()
        .filter(|c| c.s("text").starts_with("writer:"))
        .map(|c| c.s("status"))
        .collect();
    chk!(
        s,
        st == ["blocked"],
        "writer criterion status {st:?}, want blocked"
    );

    // Answer every open question; the task resumes with the answer in its prompt.
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let open = e.questions(false);
        if open.is_empty() {
            break;
        }
        for q in &open {
            let key = q.a("options")[0].s("key").to_owned();
            e.answer(q.s("id"), &key, Some(ANSWER_MARKER));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    e.wait_completed(LONG_WAIT);
    for q in e.questions(true) {
        chk!(
            s,
            q.s("state") == "answered" && q["answer"].s("text") == ANSWER_MARKER,
            "answer not retained on {}: {q}",
            q.s("id")
        );
    }
    let t1: Vec<bool> = e
        .trace_for("implement")
        .iter()
        .filter(|t| t.task_key == "t1-writer")
        .map(|t| t.marker)
        .collect();
    chk!(
        s,
        t1 == [false, true],
        "t1's runs should be (no answer, answer in prompt): {t1:?}"
    );
    s.finish(&e);
}
