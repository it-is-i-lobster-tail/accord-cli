//! Consultations and dispute chains (docs/PLANS.md, "Who a phase may talk
//! to"): a phase's agent consults the author of a phase its plan names in
//! `talk_to` (when: anytime, bounded by `max`); a consult job answers in
//! the target author's assignment; chains never revisit a phase and stop
//! at MAX_CONSULT_DEPTH; when a check runs out of rounds the effective
//! `on_no_accord` chain runs: a consulted phase rules, both sides get one
//! more round, then the next step.

mod common;

use accord_core::ops::{ConsultAnswer, ConsultRequest, InterfaceRequest};
use accord_core::record::{
    Answer, Consultation, ConsultationState, Escalation, Kind, ObjectiveState, Ruling, TicketBlocks,
};
use accord_core::{Change, Code, Job, JobKind, JobState, Op, ReportRequest};
use accord_engine::OutcomeKind;
use common::*;

fn consult(phase: &str, q: &str, blocks: Option<TicketBlocks>) -> Change {
    ch(
        Op::ConsultRequest,
        &ConsultRequest {
            phase: phase.into(),
            question: q.into(),
            context: "ctx".into(),
            ticket_blocks: blocks,
            part: if blocks == Some(TicketBlocks::Part) {
                "the parser".into()
            } else {
                String::new()
            },
        },
    )
}

fn report(
    h: &mut Harness,
    c: &Claimed,
    changes: Vec<Change>,
) -> Result<accord_core::Receipt, accord_core::Error> {
    let rid = h.req_id();
    h.eng.report(
        &c.who,
        ReportRequest {
            request_id: rid,
            objective_id: h.obj.clone(),
            changes,
            ..Default::default()
        },
    )
}

fn consultations(h: &Harness) -> Vec<accord_board::Consultation> {
    h.board().consultations().to_vec()
}

fn queued_of(h: &Harness, k: JobKind) -> Vec<Job> {
    h.queued().into_iter().filter(|j| j.kind == k).collect()
}

fn first_job(h: &Harness, k: JobKind) -> Job {
    h.jobs_in(None)
        .into_iter()
        .find(|j| j.kind == k)
        .expect("job of kind")
}

#[test]
fn implementer_consults_the_architect_and_resumes_with_the_answer() {
    let mut h = Harness::new("consult_implementer_architect");
    h.create(vec![]);
    let imp = h.run_until(JobKind::Implement);
    let c = h.claim(&imp.id);
    let r = report(&mut h, &c, vec![consult("design", "Which encoding?", None)]).expect("consult");
    let cid = r.records[0].id.clone();
    let cons = h.board().consultation_by_id(&cid).cloned().expect("record");
    assert_eq!(cons.state, ConsultationState::Open);
    assert_eq!(cons.data.asker_phase, "implement");
    assert_eq!(cons.data.target, "design");
    assert_eq!(cons.data.chain, vec!["implement".to_owned()]);
    let t = h.board().job_tickets(&imp.id);
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].kind, "consultation");
    assert_eq!(t[0].blocks, TicketBlocks::Result);
    // The consult job runs in the design author's assignment (its session).
    let cj = queued_of(&h, JobKind::Consult);
    assert_eq!(cj.len(), 1);
    let design = first_job(&h, JobKind::Design);
    assert_eq!(cj[0].assignment_id, design.assignment_id);
    assert_eq!(job_input(&cj[0])["consultation"], cid.as_str());
    // A result-blocking ticket: the submit is refused; park.
    let submit = default_behavior(&mut h, &imp);
    let e = want_code(report(&mut h, &c, submit), Code::Gate);
    assert_eq!(e.details.expect("details")["park"], true);
    h.finish(&c, OutcomeKind::Retry, "parked", "");
    assert_eq!(h.job(&imp.id).state, JobState::Waiting);
    // The architect answers; the implementer resumes in the same job.
    h.run_job(&cj[0]).expect("answer");
    let cons = h.board().consultation_by_id(&cid).cloned().expect("record");
    assert_eq!(cons.state, ConsultationState::Answered);
    assert!(cons.data.answer.starts_with("fake answer"));
    assert!(
        cons.data.ruling.is_none(),
        "a plain consultation has no ruling"
    );
    assert_eq!(h.job(&imp.id).state, JobState::Queued);
    assert_eq!(h.board().job_tickets(&imp.id)[0].status, "answered");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn consulting_needs_a_talk_to_target() {
    let mut h = Harness::new("consult_needs_talk_to");
    h.create(vec![]);
    let j = h.queued()[0].clone();
    assert_eq!(j.kind, JobKind::Research);
    let c = h.claim(&j.id);
    // Research names no talk_to: the op is not even offered.
    want_code(
        report(&mut h, &c, vec![consult("design", "q", None)]),
        Code::Forbidden,
    );
    h.finish(&c, OutcomeKind::Failed, "", "");
    // The implementer may consult design but not research.
    let mut h = Harness::new("consult_wrong_target");
    h.create(vec![]);
    let imp = h.run_until(JobKind::Implement);
    let c = h.claim(&imp.id);
    want_code(
        report(&mut h, &c, vec![consult("research", "q", None)]),
        Code::Forbidden,
    );
    assert!(consultations(&h).is_empty());
}

#[test]
fn a_consultation_never_approves_anything() {
    let mut h = Harness::new("consult_no_approval");
    h.create(vec![]);
    let imp = h.run_until(JobKind::Implement);
    let c = h.claim(&imp.id);
    report(
        &mut h,
        &c,
        vec![consult("design", "q", Some(TicketBlocks::Nothing))],
    )
    .expect("consult");
    let cj = queued_of(&h, JobKind::Consult)[0].clone();
    let who = h.claim(&cj.id).who;
    // A consulted agent has no approval or write ops.
    let task = imp.subject_id.clone();
    want_code(
        h.report_as(&who, vec![approve_change(&h, &task, "c0001")]),
        Code::Forbidden,
    );
}

#[test]
fn consultations_are_bounded_by_max() {
    let mut h = Harness::new("consult_max");
    h.add_full_variant("max1", |y| {
        y.replacen(
            "{phase: design, when: anytime, max: 3}",
            "{phase: design, when: anytime, max: 1}",
            1,
        )
    });
    h.create_with(vec![], Some("max1"), None, None)
        .expect("create");
    let imp = h.run_until(JobKind::Implement);
    let c = h.claim(&imp.id);
    report(
        &mut h,
        &c,
        vec![consult("design", "one", Some(TicketBlocks::Nothing))],
    )
    .expect("first");
    want_code(
        report(
            &mut h,
            &c,
            vec![consult("design", "two", Some(TicketBlocks::Nothing))],
        ),
        Code::Invalid,
    );
    assert_eq!(consultations(&h).len(), 1);
}

#[test]
fn a_skipped_phase_cannot_be_consulted() {
    let mut h = Harness::new("consult_skipped");
    h.create_with(vec![], Some("full"), None, Some(vec!["research".into()]))
        .expect("create");
    let d = h.run_until(JobKind::Design);
    let c = h.claim(&d.id);
    want_code(
        report(&mut h, &c, vec![consult("research", "q", None)]),
        Code::Forbidden,
    );
}

#[test]
fn a_consulted_agent_consults_onward_under_its_own_rules() {
    let mut h = Harness::new("consult_onward");
    h.create(vec![]);
    let imp = h.run_until(JobKind::Implement);
    let c = h.claim(&imp.id);
    let r = report(&mut h, &c, vec![consult("design", "q1", None)]).expect("consult");
    let first = r.records[0].id.clone();
    h.finish(&c, OutcomeKind::Retry, "parked", "");
    assert_eq!(h.job(&imp.id).state, JobState::Waiting);
    // The architect consults research (design's own talk_to) before
    // answering; its own ticket blocks its answer: it parks.
    let cj = queued_of(&h, JobKind::Consult)[0].clone();
    let cc = h.claim(&cj.id);
    let r = report(&mut h, &cc, vec![consult("research", "q2", None)]).expect("onward");
    let second = r.records[0].id.clone();
    let s = h.board().consultation_by_id(&second).cloned().expect("rec");
    assert_eq!(
        s.data.chain,
        vec!["implement".to_owned(), "design".to_owned()]
    );
    assert_eq!(s.data.parent, first);
    assert_eq!(s.data.asker_phase, "design");
    // The chain cannot come back to implement (nor design).
    want_code(
        report(&mut h, &cc, vec![consult("design", "q3", None)]),
        Code::Forbidden,
    );
    let answer = ch(
        Op::ConsultAnswer,
        &ConsultAnswer {
            answer: "a".into(),
            ..Default::default()
        },
    );
    let e = want_code(report(&mut h, &cc, vec![answer]), Code::Gate);
    assert_eq!(e.details.expect("details")["park"], true);
    h.finish(&cc, OutcomeKind::Retry, "parked", "");
    assert_eq!(h.job(&cj.id).state, JobState::Waiting);
    // Research's consult job runs in the researcher's assignment.
    let rj = queued_of(&h, JobKind::Consult);
    assert_eq!(rj.len(), 1);
    assert_eq!(
        rj[0].assignment_id,
        first_job(&h, JobKind::Research).assignment_id
    );
    h.run_job(&rj[0]).expect("research answers");
    // The architect resumes, answers; then the implementer resumes.
    assert_eq!(h.job(&cj.id).state, JobState::Queued);
    h.run_job(&h.job(&cj.id)).expect("architect answers");
    let f = h.board().consultation_by_id(&first).cloned().expect("rec");
    assert_eq!(f.state, ConsultationState::Answered);
    assert_eq!(h.job(&imp.id).state, JobState::Queued);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

/// A chain record fabricated past what valid plans allow (talk_to only
/// reaches earlier phases, so cycles and deep chains need a forged
/// parent): the engine refuses a revisit and redirects a deep chain to
/// the user.
fn forged_consult_job(h: &mut Harness, chain: &[&str]) -> (Job, Claimed) {
    h.create(vec![]);
    let imp = h.run_until(JobKind::Implement);
    let c = h.claim(&imp.id);
    let r = report(
        h,
        &c,
        vec![consult("design", "q", Some(TicketBlocks::Nothing))],
    )
    .expect("consult");
    let cid = r.records[0].id.clone();
    let mut d: Consultation = h
        .board()
        .consultation_by_id(&cid)
        .expect("rec")
        .data
        .clone();
    d.chain = chain.iter().map(|s| (*s).to_owned()).collect();
    let rec = h.rec(&cid);
    let _ = &rec.state;
    h.eng
        .exec(|tx| {
            let v = serde_json::to_value(&d).expect("json");
            tx.update_record(&rec.id, None, "", Some(&v), "test", "forge")
                .map(|_| ())
                .map_err(Into::into)
        })
        .expect("forge");
    let cj = queued_of(h, JobKind::Consult)[0].clone();
    let cc = h.claim(&cj.id);
    (cj, cc)
}

#[test]
fn a_chain_cannot_visit_a_phase_twice() {
    let mut h = Harness::new("consult_cycle");
    let (_, cc) = forged_consult_job(&mut h, &["research", "implement", "design"]);
    let e = want_code(
        report(&mut h, &cc, vec![consult("research", "again", None)]),
        Code::Invalid,
    );
    assert!(e.message.contains("twice"), "{}", e.message);
}

#[test]
fn a_chain_deeper_than_the_limit_goes_to_the_user() {
    assert_eq!(accord_plan::MAX_CONSULT_DEPTH, 3);
    let mut h = Harness::new("consult_depth");
    let (cj, cc) = forged_consult_job(&mut h, &["a", "b", "c", "design"]);
    let r = report(&mut h, &cc, vec![consult("research", "deep", None)]).expect("redirect");
    let cons: Vec<_> = consultations(&h)
        .into_iter()
        .filter(|c| c.data.target == "research")
        .collect();
    assert_eq!(cons.len(), 1);
    assert_eq!(cons[0].state, ConsultationState::Redirected);
    let qid = cons[0].data.redirected_to.clone();
    assert!(r.records.iter().any(|x| x.id == qid));
    let q = h
        .board()
        .question_by_id(&qid)
        .cloned()
        .expect("user question");
    assert!(q.data.title.contains("too deep"));
    // No consult job for research; the ticket is the user's question.
    assert_eq!(queued_of(&h, JobKind::Consult).len(), 0);
    let t = h.board().job_tickets(&cj.id);
    assert!(t.iter().any(|t| t.id == qid && t.status == "open"));
    h.finish(&cc, OutcomeKind::Retry, "parked", "");
    assert_eq!(h.job(&cj.id).state, JobState::Waiting);
    h.answer(
        &qid,
        Answer {
            text: "use UTF-8".into(),
            ..Default::default()
        },
    );
    assert_eq!(h.job(&cj.id).state, JobState::Queued);
}

// ---------------------------------------------------------------- disputes

fn always_challenge_reviews(h: &mut Harness) {
    h.on.insert(
        JobKind::Review,
        Box::new(|h: &mut Harness, j: &Job| {
            let commit = h.task_data(&j.subject_id).candidate_commit;
            vec![challenge_change(h, &j.subject_id, &commit, "not convinced")]
        }),
    );
}

fn one_task_plan(h: &mut Harness) {
    h.on.insert(
        JobKind::Plan,
        Box::new(|h: &mut Harness, _j: &Job| {
            let mut tasks = h.default_plan();
            tasks.truncate(1);
            vec![ch(
                Op::PlanPropose,
                &accord_core::ops::PlanPropose { data: None, tasks },
            )]
        }),
    );
}

fn escalations(h: &Harness, e: Escalation) -> usize {
    h.open_questions()
        .iter()
        .filter(|q| q.data.escalation == Some(e))
        .count()
}

fn run_dispute(name: &str, ruling: Ruling) -> Harness {
    let mut h = Harness::new(name);
    one_task_plan(&mut h);
    always_challenge_reviews(&mut h);
    h.on.insert(
        JobKind::Consult,
        Box::new(move |h: &mut Harness, j: &Job| {
            let cid = job_input(j)["consultation"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let c = h.board().consultation_by_id(&cid).cloned().expect("rec");
            let d = c.data.dispute.clone().expect("dispute");
            assert_eq!(d.phase, "implement");
            assert!(d.author_position.contains("Task"), "{}", d.author_position);
            assert!(
                d.checker_position.contains("not convinced"),
                "{}",
                d.checker_position
            );
            vec![ch(
                Op::ConsultAnswer,
                &ConsultAnswer {
                    answer: format!("ruled {ruling}"),
                    ruling: Some(ruling),
                    ..Default::default()
                },
            )]
        }),
    );
    h.create(vec![]);
    h.run_all();
    h
}

#[test]
fn review_dispute_is_ruled_by_the_architect_then_one_more_round_then_the_user() {
    for ruling in [
        Ruling::SideWithAuthor,
        Ruling::SideWithChecker,
        Ruling::Guidance,
    ] {
        let h = run_dispute(&format!("dispute_review_{ruling}"), ruling);
        let b = h.board();
        let rulings = b.rulings_for_phase("implement");
        assert_eq!(rulings.len(), 1, "{ruling}");
        assert_eq!(rulings[0]["ruling"], ruling.as_str());
        assert_eq!(rulings[0]["consulted"], "design");
        // The ruling is recorded as a decision.
        let did = rulings[0]["decision"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let dec = b.decision_by_id(&did).cloned().expect("decision");
        assert_eq!(dec.data.subject, "ruling");
        // Exactly one more round (2 cycles + 1), then the user: no accord
        // again → next step (ask_human).
        let reviews = h.ran.iter().filter(|k| **k == JobKind::Review).count();
        assert_eq!(reviews, 3, "{ruling}");
        assert_eq!(escalations(&h, Escalation::ReviewCycles), 1, "{ruling}");
        assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
        // The consult job ran in the architect's assignment.
        let cj = first_job(&h, JobKind::Consult);
        assert_eq!(
            cj.assignment_id,
            first_job(&h, JobKind::Design).assignment_id
        );
        // human.when: consulted sees the dispute.
        let plan = b.plan().expect("plan");
        let ph = plan.phase_by_id("implement").expect("phase");
        assert!(b.phase_consulted(ph));
    }
}

#[test]
fn a_dispute_without_a_ruling_is_refused() {
    let mut h = Harness::new("dispute_needs_ruling");
    one_task_plan(&mut h);
    always_challenge_reviews(&mut h);
    h.create(vec![]);
    let cj = h.run_until(JobKind::Consult);
    let c = h.claim(&cj.id);
    want_code(
        report(
            &mut h,
            &c,
            vec![ch(
                Op::ConsultAnswer,
                &ConsultAnswer {
                    answer: "no ruling".into(),
                    ..Default::default()
                },
            )],
        ),
        Code::Invalid,
    );
}

#[test]
fn a_chain_step_naming_an_absent_phase_falls_through() {
    let mut h = Harness::new("dispute_absent_phase");
    h.add_full_variant("research-rules", |y| {
        y.replacen(
            "on_no_accord: [{consult: design}, ask_human]\n  - id: integrate",
            "on_no_accord: [{consult: research}, ask_human]\n  - id: integrate",
            1,
        )
    });
    one_task_plan(&mut h);
    always_challenge_reviews(&mut h);
    h.create_with(
        vec![],
        Some("research-rules"),
        None,
        Some(vec!["research".into()]),
    )
    .expect("create");
    h.run_all();
    assert!(consultations(&h).is_empty(), "research is skipped");
    assert_eq!(escalations(&h, Escalation::ReviewCycles), 1);
    assert_eq!(
        h.ran.iter().filter(|k| **k == JobKind::Review).count(),
        2,
        "no extra round without a ruling"
    );
}

#[test]
fn a_ruling_never_passes_a_failing_check() {
    let mut h = Harness::new("dispute_failing_check");
    one_task_plan(&mut h);
    h.on.insert(
        JobKind::Verify,
        Box::new(|h: &mut Harness, j: &Job| {
            let crits = h.crit_ids();
            verify_changes(j, &crits)
        }),
    );
    h.on.insert(
        JobKind::Consult,
        Box::new(|_h: &mut Harness, _j: &Job| {
            vec![ch(
                Op::ConsultAnswer,
                &ConsultAnswer {
                    answer: "the implementer is right".into(),
                    ruling: Some(Ruling::SideWithAuthor),
                    ..Default::default()
                },
            )]
        }),
    );
    h.create(vec![]);
    h.run_all();
    let b = h.board();
    assert_eq!(b.rulings_for_phase("verify").len(), 1);
    assert_ne!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
    assert_eq!(escalations(&h, Escalation::CorrectionRounds), 1);
}

#[test]
fn human_when_consulted_gates_only_a_consulted_phase() {
    for consults in [true, false] {
        let mut h = Harness::new(&format!("human_when_consulted_{consults}"));
        h.add_full_variant("gated", |y| {
            y.replacen(
                "    check:\n      agent: challenger",
                "    human:\n      approve: when\n      when:\n        - consulted: true\n    check:\n      agent: challenger",
                1,
            )
        });
        if consults {
            let mut asked = false;
            h.on.insert(
                JobKind::Design,
                Box::new(move |h: &mut Harness, j: &Job| {
                    let mut v = Vec::new();
                    if !asked {
                        asked = true;
                        v.push(consult("research", "why CSV?", Some(TicketBlocks::Nothing)));
                    }
                    v.extend(default_behavior(h, j));
                    v
                }),
            );
        }
        h.create_with(vec![], Some("gated"), None, None)
            .expect("create");
        h.run_all();
        let gated = h
            .open_questions()
            .iter()
            .filter(|q| q.data.escalation == Some(Escalation::PhaseApproval))
            .count();
        assert_eq!(gated, usize::from(consults), "consults={consults}");
    }
}

#[test]
fn an_accepted_talk_to_request_enables_consulting() {
    let mut h = Harness::new("consult_after_talk_to_request");
    h.create(vec![]);
    let j = h.run_until(JobKind::Plan);
    let c = h.claim(&j.id);
    want_code(
        report(&mut h, &c, vec![consult("design", "q", None)]),
        Code::Forbidden,
    );
    report(
        &mut h,
        &c,
        vec![ch(
            Op::InterfaceRequest,
            &InterfaceRequest {
                kind: "talk_to".into(),
                target: "design".into(),
                when: "anytime".into(),
                max: 1,
                why: "the design leaves the split open".into(),
                without_it: "guess".into(),
                ticket_blocks: Some(TicketBlocks::Nothing),
                ..Default::default()
            },
        )],
    )
    .expect("request");
    let qid = h
        .open_questions()
        .iter()
        .find(|q| q.data.escalation == Some(Escalation::InterfaceRequest))
        .map(|q| q.rec.id.clone())
        .expect("interface question");
    h.answer(
        &qid,
        Answer {
            option_key: accord_board::OPT_ADD.into(),
            ..Default::default()
        },
    );
    // The same attempt (the plan was amended for this objective) may now
    // consult the architect.
    report(
        &mut h,
        &c,
        vec![consult(
            "design",
            "how many tasks?",
            Some(TicketBlocks::Nothing),
        )],
    )
    .expect("consult after the request was accepted");
    assert_eq!(queued_of(&h, JobKind::Consult).len(), 1);
    let _ = Kind::Consultation;
}
