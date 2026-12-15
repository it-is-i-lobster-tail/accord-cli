//! The scheduler's write path: questions, retries, abandonment, budgets,
//! pause/resume/cancel, status, backups and artifacts.

mod common;

use accord_core::ops::{JobRetry, PlanTask, QuestionAsk, Reason};
use accord_core::record::{
    Answer, CheckLevel, Criterion, Escalation, ObjectiveState, Question, QuestionOption, TaskState,
};
use accord_core::service::PutArtifactRequest;
use accord_core::{
    Change, Code, Duration, Error, Identity, Job, JobKind, JobState, MAX_ABANDONED_PER_JOB, Op,
    ReportRequest,
};
use accord_engine::OutcomeKind;
use accord_engine::workflow::OPT_RETRY;
use accord_store::Store;
use common::*;

fn opt(key: &str) -> Answer {
    Answer {
        option_key: key.into(),
        ..Default::default()
    }
}

fn text(t: &str) -> Answer {
    Answer {
        text: t.into(),
        ..Default::default()
    }
}

fn with_rev(mut c: Change, rev: i64) -> Change {
    c.expected_rev = Some(rev);
    c
}

// ---------------------------------------------------------------- questions

/// A question an implementer asks (blocking its result, the default)
/// parks its own job only: the other task is implemented, reviewed and
/// approved meanwhile, and the answer resumes the same job.
#[test]
fn agent_question_parks_its_task_while_others_continue() {
    let mut h = Harness::new("agent_question_parks_its_task_while_others_continue");
    h.plan_fn = Some(|h| {
        let ids = h.crit_ids();
        let t = |key: &str, title: &str, crits: &[String]| PlanTask {
            key: key.into(),
            title: title.into(),
            description: String::new(),
            criteria: crits.to_vec(),
            deps: vec![],
            tests: "t".into(),
        };
        vec![t("a", "A", &ids[..1]), t("b", "B", &ids[1..])]
    });
    let mut asked = false;
    h.on.insert(
        JobKind::Implement,
        Box::new(move |h: &mut Harness, j: &Job| {
            if h.rec(&j.subject_id).key == "a" && !asked {
                asked = true;
                let q = QuestionAsk {
                    title: "Quote all fields?".into(),
                    context: "RFC 4180 is ambiguous".into(),
                    options: vec![
                        QuestionOption {
                            key: "yes".into(),
                            label: "Quote all".into(),
                            ..Default::default()
                        },
                        QuestionOption {
                            key: "no".into(),
                            label: "Minimal quoting".into(),
                            ..Default::default()
                        },
                    ],
                    recommendation: "no".into(),
                    blocks: vec![j.subject_id.clone()],
                    ..Default::default()
                };
                return vec![ch(Op::QuestionAsk, &q)];
            }
            default_behavior(h, j)
        }),
    );
    h.create(vec![]);
    h.run_all();
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    let task_a = qs[0].data.blocks[0].clone();
    for tk in h.board().tasks() {
        let want = if tk.rec.id == task_a {
            TaskState::Implementing
        } else {
            TaskState::Approved
        };
        assert_eq!(tk.state, want, "task {} ({})", tk.rec.id, tk.rec.key);
    }
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
    let qid = qs[0].rec.id.clone();
    h.answer(
        &qid,
        Answer {
            option_key: "no".into(),
            text: "minimal is fine".into(),
            ..Default::default()
        },
    );
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Implement);
    assert_eq!(q[0].subject_id, task_a);
    assert!(
        q[0].dedupe_key.ends_with(":0"),
        "the parked job itself resumes: dedupe {}",
        q[0].dedupe_key
    );
    assert_eq!(q[0].attempts_used(), 0, "parking used no attempt");
    let tickets = h.board().job_tickets(&q[0].id);
    assert_eq!(tickets.len(), 1);
    assert_eq!(
        tickets[0].answer.as_ref().expect("answer")["option_key"],
        "no"
    );
    let qr: Question = h.rec(&qid).decode().expect("question");
    let a = qr.answer.expect("answer");
    assert_eq!(a.option_key, "no");
    assert_eq!(a.text, "minimal is fine");
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    want_code(
        h.user(vec![ch_id(Op::QuestionAnswer, &qid, &text("again"))]),
        Code::Gate,
    );
}

/// An agent's question no longer holds the whole objective: it holds its
/// own job's result (the default). Research parks without a brief, so
/// design (which needs it) waits; the answer resumes research.
#[test]
fn research_question_parks_research_and_design_waits_for_the_brief() {
    let mut h = Harness::new("research_question_parks_research_and_design_waits_for_the_brief");
    let mut once = false;
    h.on.insert(
        JobKind::Research,
        Box::new(move |h: &mut Harness, j: &Job| {
            let mut out = default_behavior(h, j);
            if !once {
                once = true;
                out.push(ch(
                    Op::QuestionAsk,
                    &QuestionAsk {
                        title: "Target which users?".into(),
                        context: "c".into(),
                        options: vec![],
                        recommendation: String::new(),
                        blocks: vec![],
                        ..Default::default()
                    },
                ));
            }
            out
        }),
    );
    h.create(vec![]);
    let j = h.queued()[0].clone();
    h.run_job(&j).expect("research");
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
    assert!(h.queued().is_empty());
    let qid = h.open_questions()[0].rec.id.clone();
    h.answer(&qid, text("power users"));
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].id, j.id, "research resumes");
    h.run_job(&q[0]).expect("research again");
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Design);
}

/// A question that blocks nothing lets the asker submit and the objective
/// go on while it is open.
#[test]
fn agent_question_blocking_nothing_does_not_hold_the_objective() {
    let mut h = Harness::new("agent_question_blocking_nothing_does_not_hold_the_objective");
    let mut once = false;
    h.on.insert(
        JobKind::Research,
        Box::new(move |h: &mut Harness, j: &Job| {
            let mut out = default_behavior(h, j);
            if !once {
                once = true;
                out.push(ch(
                    Op::QuestionAsk,
                    &QuestionAsk {
                        title: "Target which users?".into(),
                        context: "c".into(),
                        ticket_blocks: Some(accord_core::record::TicketBlocks::Nothing),
                        ..Default::default()
                    },
                ));
            }
            out
        }),
    );
    h.create(vec![]);
    let j = h.queued()[0].clone();
    h.run_job(&j).expect("research");
    assert_eq!(h.obj_state().0, ObjectiveState::Active);
    assert_eq!(h.queued_kinds(), vec!["design"]);
    assert_eq!(h.open_questions().len(), 1);
    h.run_all();
    // A question that blocks nothing holds neither readiness nor
    // completion: the objective completes with it still open.
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(count_kind(&h.ran, JobKind::Research), 1);
    assert_eq!(h.open_questions().len(), 1);
}

#[test]
fn task_block_raises_question() {
    let mut h = Harness::new("task_block_raises_question");
    let mut blocked = false;
    h.on.insert(
        JobKind::Implement,
        Box::new(move |h: &mut Harness, j: &Job| {
            if !blocked {
                blocked = true;
                return vec![ch_id(
                    Op::TaskBlock,
                    &j.subject_id,
                    &Reason {
                        reason: "no test fixtures available".into(),
                    },
                )];
            }
            default_behavior(h, j)
        }),
    );
    h.create(vec![]);
    h.run_all();
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::TaskBlocked));
    assert_eq!(qs[0].data.blocks.len(), 1);
    assert_eq!(qs[0].data.source, "coordinator");
    let task = qs[0].data.blocks[0].clone();
    assert_eq!(h.rec(&task).state, TaskState::Blocked.as_str());
    let qid = qs[0].rec.id.clone();
    h.answer(&qid, text("generate fixtures in testdata/"));
    assert_eq!(h.rec(&task).state, TaskState::Implementing.as_str());
    assert!(h.task_data(&task).blocker.is_empty());
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Implement);
    assert!(job_input(&q[0]).to_string().contains("generate fixtures"));
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn manual_model_selection() {
    // The plan's researcher profile is `ask` (formerly roles.researcher
    // with selection manual over claude and codex).
    let mut h = Harness::with_config("manual_model_selection", test_config());
    h.add_full_variant("ask-research", |y| {
        y.replacen(
            "description: Writes the research brief.\n    profile: claude",
            "description: Writes the research brief.\n    profile: ask",
            1,
        )
    });
    h.create_with(vec![], Some("ask-research"), None, None)
        .expect("create");
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::ManualModel));
    assert_eq!(qs[0].data.options.len(), 2);
    assert!(h.queued().is_empty());
    let qid = qs[0].rec.id.clone();
    want_code(
        h.user(vec![ch_id(Op::QuestionAnswer, &qid, &text("whatever"))]),
        Code::Invalid,
    );
    h.answer(&qid, opt("codex"));
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(h.asg(&q[0].assignment_id).profile, "codex");
}

// ---------------------------------------------------------------- finish_attempt

#[test]
fn retry_backoff_and_exhaustion() {
    let mut h = Harness::new("retry_backoff_and_exhaustion");
    h.create(vec![]);
    let j = h.queued()[0].clone();
    let mut gaps = vec![];
    for i in 0..2 {
        let c = h.claim(&j.id);
        h.finish(&c, OutcomeKind::Retry, "invalid worker output: no JSON", "");
        let nj = h.job(&j.id);
        assert_eq!(nj.state, JobState::Queued, "retry {i}");
        assert_eq!(nj.error, "invalid worker output: no JSON");
        gaps.push(nj.not_before - c.attempt.started_at);
    }
    let s = time::Duration::seconds;
    assert!(
        gaps[0] >= s(15) && gaps[0] <= s(16) && gaps[1] >= s(30) && gaps[1] <= s(31),
        "backoff gaps {gaps:?}"
    );
    let c = h.claim(&j.id);
    h.finish(&c, OutcomeKind::Retry, "provider exploded", "");
    let nj = h.job(&j.id);
    assert_eq!(nj.state, JobState::Failed);
    assert_eq!(nj.error, "provider exploded");
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::JobFailed));
    assert_eq!(qs[0].data.subject_id, j.id);
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
    // finish_attempt is idempotent.
    let seq = h.max_seq();
    h.finish(&c, OutcomeKind::Retry, "again", "");
    assert_eq!(h.max_seq(), seq, "second finish_attempt wrote events");
    // Answer retry: queued with a fresh attempt budget.
    let qid = qs[0].rec.id.clone();
    h.answer(&qid, opt(OPT_RETRY));
    let nj = h.job(&j.id);
    assert_eq!(nj.state, JobState::Queued);
    assert_eq!(nj.attempts_used(), 0);
    let c = h.claim(&j.id);
    h.finish(&c, OutcomeKind::Retry, "flaky", "");
    assert_eq!(h.job(&j.id).state, JobState::Queued, "budget not reset");
    assert_eq!(h.obj_state().0, ObjectiveState::Active);
}

#[test]
fn abandoned_attempts_spare_the_budget_but_are_bounded() {
    let mut h = Harness::new("abandoned_attempts_spare_the_budget_but_are_bounded");
    h.create(vec![]);
    let j = h.queued()[0].clone();
    assert!(
        j.max_attempts < MAX_ABANDONED_PER_JOB,
        "test needs a small budget"
    );
    // More abandonments than the attempt budget: still re-queued at once,
    // and the budget is untouched.
    for i in 1..MAX_ABANDONED_PER_JOB {
        let c = h.claim(&j.id);
        h.finish(&c, OutcomeKind::Abandoned, "lease expired", "");
        let nj = h.job(&j.id);
        assert_eq!(nj.state, JobState::Queued, "abandon {i}");
        assert_eq!(nj.abandoned, i);
        assert_eq!(nj.attempts_used(), 0, "abandon {i} used the budget");
    }
    // An ordinary retry still counts.
    let c = h.claim(&j.id);
    h.finish(&c, OutcomeKind::Retry, "flaky", "");
    assert_eq!(h.job(&j.id).attempts_used(), 1);
    // The bound: the next abandonment fails the job with a clear reason.
    let c = h.claim(&j.id);
    h.finish(&c, OutcomeKind::Abandoned, "service restarted", "");
    let nj = h.job(&j.id);
    assert_eq!(nj.state, JobState::Failed);
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::JobFailed));
    assert!(
        qs[0].data.context.contains(&format!(
            "attempt abandoned {MAX_ABANDONED_PER_JOB} times (service restarts or lost leases)"
        )),
        "{}",
        qs[0].data.context
    );
    // A user retry resets both counts.
    h.answer(&qs[0].rec.id.clone(), opt(OPT_RETRY));
    let nj = h.job(&j.id);
    assert_eq!(nj.state, JobState::Queued);
    assert_eq!((nj.abandoned, nj.attempts_used()), (0, 0));
    let c = h.claim(&j.id);
    h.finish(&c, OutcomeKind::Abandoned, "lease expired", "");
    assert_eq!(h.job(&j.id).state, JobState::Queued);
}

#[test]
fn job_retry_op() {
    let mut h = Harness::new("job_retry_op");
    h.create(vec![]);
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    h.finish(&c, OutcomeKind::Failed, "binary not found", "");
    assert_eq!(h.job(&j.id).state, JobState::Failed);
    assert_eq!(h.open_questions().len(), 1);
    // An agent cannot retry; the user can, and the escalation is cleared.
    let who = h.agent_on(&j.assignment_id, JobKind::Research);
    let req = ReportRequest {
        request_id: h.req_id(),
        objective_id: h.obj.clone(),
        changes: vec![ch(
            Op::JobRetry,
            &JobRetry {
                job_id: j.id.clone(),
            },
        )],
        ..Default::default()
    };
    want_code(h.eng.report(&who, req), Code::Forbidden);
    // Advisory expected rev.
    h.must_user(vec![with_rev(
        ch(
            Op::JobRetry,
            &JobRetry {
                job_id: j.id.clone(),
            },
        ),
        1,
    )]);
    assert_eq!(h.job(&j.id).state, JobState::Queued);
    assert!(h.open_questions().is_empty());
    want_code(
        h.user(vec![ch(
            Op::JobRetry,
            &JobRetry {
                job_id: j.id.clone(),
            },
        )]),
        Code::Gate,
    );
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn rejected_requeue_or_cancel() {
    let mut h = Harness::new("rejected_requeue_or_cancel");
    h.create(vec![]);
    let cj = h.run_until(JobKind::Challenge);
    let c = h.claim(&cj.id);
    h.finish(&c, OutcomeKind::Rejected, "conflict: stale", "conflict");
    assert_eq!(h.job(&cj.id).state, JobState::Queued);
    // No longer needed: the user decided the baseline meanwhile.
    let c = h.claim(&cj.id);
    let a = approve_change(&h, &cj.subject_id, "");
    h.must_user(vec![a]);
    h.finish(
        &c,
        OutcomeKind::Rejected,
        "gate: baseline is approved",
        "gate",
    );
    let j = h.job(&cj.id);
    assert_eq!(j.state, JobState::Cancelled);
    assert!(!j.error.is_empty());
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Plan);
    // Abandoned: re-queued at once, same assignment.
    let pj = q[0].clone();
    let c = h.claim(&pj.id);
    h.finish(&c, OutcomeKind::Abandoned, "lease expired", "");
    let j = h.job(&pj.id);
    assert_eq!(j.state, JobState::Queued);
    assert_eq!(j.assignment_id, pj.assignment_id);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn budget_exhausted() {
    let mut h = Harness::new("budget_exhausted");
    h.create(vec![]);
    h.run_until(JobKind::Challenge);
    h.eng
        .budget_exhausted(&h.obj, "attempt budget exhausted: 120 of 120")
        .expect("budget");
    let (st, od) = h.obj_state();
    assert_eq!(st, ObjectiveState::Failed);
    assert!(od.status_reason.contains("attempt budget"));
    assert!(h.queued().is_empty());
    let seq = h.max_seq();
    h.eng.budget_exhausted(&h.obj, "again").expect("again");
    assert_eq!(h.max_seq(), seq, "not idempotent");
    // Agents are gated; the user can still retry, which reactivates.
    let cj = h.jobs_in(Some(JobState::Cancelled))[0].clone();
    let who = h.agent_on(&cj.assignment_id, JobKind::Challenge);
    let a = approve_change(&h, &cj.subject_id, "");
    want_code(h.report_as(&who, vec![a]), Code::Gate);
    h.must_user(vec![ch(
        Op::JobRetry,
        &JobRetry {
            job_id: cj.id.clone(),
        },
    )]);
    assert_eq!(h.obj_state().0, ObjectiveState::Active);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn pause_resume_cancel() {
    let mut h = Harness::new("pause_resume_cancel");
    h.create(vec![]);
    h.must_user(vec![with_rev(
        ch(
            Op::ObjectivePause,
            &Reason {
                reason: "lunch".into(),
            },
        ),
        1,
    )]);
    let (st, od) = h.obj_state();
    assert_eq!(st, ObjectiveState::Paused);
    assert_eq!(od.status_reason, "lunch");
    h.must_user(vec![ch(
        Op::CriterionAdd,
        &Criterion {
            text: "more".into(),
            required: false,
            check: CheckLevel::default(),
        },
    )]);
    assert_eq!(h.obj_state().0, ObjectiveState::Paused);
    want_code(h.user(vec![ch_nil(Op::ObjectivePause)]), Code::Gate);
    h.must_user(vec![with_rev(ch_nil(Op::ObjectiveResume), 1)]);
    assert_eq!(h.obj_state().0, ObjectiveState::Active);
    // Cancel: queued jobs cancelled; a running attempt's later report is gated.
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    h.must_user(vec![with_rev(
        ch(
            Op::ObjectiveCancel,
            &Reason {
                reason: "changed my mind".into(),
            },
        ),
        1,
    )]);
    let changes = default_behavior(&mut h, &j);
    let req = ReportRequest {
        request_id: c.attempt.request_id.clone(),
        objective_id: h.obj.clone(),
        changes,
        ..Default::default()
    };
    assert_eq!(h.job(&j.id).state, JobState::Cancelled);
    let e: Error = want_code(h.eng.report(&c.who, req), Code::Unauthorized);
    h.finish(&c, OutcomeKind::Rejected, &e.message, "unauthorized");
    assert_eq!(h.job(&j.id).state, JobState::Cancelled);
    assert_eq!(h.obj_state().0, ObjectiveState::Cancelled);
}

#[test]
fn an_objective_can_read_its_upload_but_quoting_the_digest_does_not_grant_access() {
    let mut h = Harness::new("artifact_scope");
    h.create(vec![]);
    let first = h.claim(&h.queued()[0].id);
    let artifact = h
        .eng
        .put_artifact(
            &first.who,
            PutArtifactRequest {
                name: "private.txt".into(),
                media_type: "text/plain".into(),
                content: b"inside".to_vec(),
            },
        )
        .unwrap();
    assert_eq!(
        h.eng.get_artifact(&first.who, &artifact.sha256).unwrap(),
        b"inside"
    );
    let legacy = format!("engine.upload.{}.{}", h.obj, artifact.sha256);
    h.eng.exec(|tx| Ok(tx.set_meta(&legacy, "1")?)).unwrap();
    let (content, metadata) = h
        .eng
        .get_artifact_with_metadata(&first.who, &artifact.sha256)
        .unwrap();
    assert_eq!(content, b"inside");
    assert!(metadata.name.is_empty() && metadata.media_type.is_empty());
    h.create(vec![crit(
        &format!("Check digest {}", artifact.sha256),
        true,
    )]);
    let second = h.claim(&h.queued()[0].id);
    let err = h
        .eng
        .get_artifact(&second.who, &artifact.sha256)
        .unwrap_err();
    assert_eq!(err.code, Code::NotFound);
}

#[test]
fn status_counts_current_questions_independently_of_closed_history() {
    let mut h = Harness::new("status_history");
    let obj = h.create(vec![]);
    let mut q = h.rec(&obj);
    q.kind = accord_core::Kind::Question;
    q.key.clear();
    q.data = serde_json::json!({"title":"Check?", "context":"x".repeat(2048)});
    q.state = "answered".into();
    let step: usize = if std::env::var_os("ACCORD_TEST_LARGE_HISTORY").is_some() {
        10_000
    } else {
        100
    };
    let status = || h.eng.status(&Identity::User).unwrap().open_questions;
    for n in [0, step, 2 * step] {
        h.eng
            .exec(|tx| {
                for i in n.saturating_sub(step)..n {
                    q.id = format!("old_{i}");
                    tx.create_record(q.clone(), "test", "history")?;
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(status(), 0);
        let mut timings = [std::time::Duration::ZERO; 7];
        for t in &mut timings {
            let start = std::time::Instant::now();
            assert_eq!(status(), 0);
            *t = start.elapsed();
        }
        timings.sort_unstable();
        eprintln!("{n} closed questions, median warm status {:?}", timings[3]);
    }
    h.eng
        .exec(|tx| {
            q.state = "open".into();
            for id in ["q_1", "q_2"] {
                q.id = id.into();
                tx.create_record(q.clone(), "test", "ask")?;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(status(), 2);
    for (id, state, left) in [("q_1", "answered", 1), ("q_2", "withdrawn", 0)] {
        h.eng
            .exec(|tx| Ok(tx.update_record(id, None, state, None, "test", "close")?))
            .unwrap();
        assert_eq!(status(), left);
    }
}

#[test]
fn status_backup_and_artifacts() {
    let mut cfg = test_config();
    cfg.retention.keep_backups = 2;
    let mut h = Harness::with_config("status_backup_and_artifacts", cfg);
    h.create(vec![]);
    h.eng.set_scheduler_info(|| (true, 2));
    let st = h.eng.status(&Identity::User).expect("status");
    assert!(st.scheduler_on);
    assert_eq!(st.running_jobs, 2);
    assert_eq!(st.queued_jobs, 1);
    assert_eq!(st.version, "test");
    assert_eq!(st.last_event_seq, h.max_seq());
    let r = h
        .eng
        .put_artifact(
            &Identity::User,
            PutArtifactRequest {
                name: "log.txt".into(),
                media_type: String::new(),
                content: b"hello".to_vec(),
            },
        )
        .expect("put");
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    assert_eq!(
        h.eng.get_artifact(&Identity::User, &r.sha256).expect("get"),
        b"hello"
    );
    // An agent reads only artifacts its own objective refers to.
    let e = h
        .eng
        .get_artifact(&c.who, &r.sha256)
        .expect_err("not in the objective");
    assert_eq!(e.code, accord_core::Code::NotFound);
    let mut last = String::new();
    for _ in 0..3 {
        h.clock.advance(Duration::from_secs(1));
        last = h.eng.backup(&Identity::User, "").expect("backup").dir;
    }
    let clk: std::sync::Arc<dyn accord_core::Clock> = h.clock.clone();
    let db = Store::open(&last, clk).expect("open backup");
    let n = db
        .read(|tx| -> Result<i64, Error> { Ok(tx.count_jobs(None)?) })
        .expect("count");
    assert_eq!(n, 1);
    let ents = std::fs::read_dir(h.dir.path().join("backups"))
        .expect("backups dir")
        .count();
    assert_eq!(ents, 2);
}

#[test]
fn backup_retention_preserves_custom_names_and_handles_clock_rollback() {
    let mut cfg = test_config();
    cfg.retention.keep_backups = 1;
    let mut h = Harness::with_config("backup_retention", cfg);
    h.create(vec![]);
    let parent = h.dir.path().join("backups");
    let verify = |dir: &str| {
        let dir = std::path::Path::new(dir);
        assert_eq!(
            std::fs::read_to_string(dir.join(".accord-complete")).unwrap(),
            "accord-backup-v1\n"
        );
        assert!(dir.join(accord_store::DB_FILE).is_file());
        let db = Store::open(dir, h.clock.clone()).unwrap();
        assert_eq!(
            db.read(|tx| -> Result<i64, Error> { Ok(tx.count_jobs(None)?) })
                .unwrap(),
            1
        );
    };
    for name in ["z-last", "a-new"] {
        let path = parent.join(name);
        let result = h
            .eng
            .backup(&Identity::User, path.to_str().unwrap())
            .unwrap();
        verify(&result.dir);
    }
    h.clock.advance(Duration::from_secs(3600));
    let future = h.eng.backup(&Identity::User, "").unwrap();
    verify(&future.dir);
    h.clock.advance(Duration::from_secs(-3600));
    let earlier = h.eng.backup(&Identity::User, "").unwrap();
    assert!(earlier.dir < future.dir);
    verify(&earlier.dir);
    assert!(!std::path::Path::new(&future.dir).exists());
    for name in ["a-new", "z-last"] {
        verify(parent.join(name).to_str().unwrap());
    }
}

#[test]
fn backup_retention_preserves_timestamp_named_explicit_backup() {
    let mut cfg = test_config();
    cfg.retention.keep_backups = 1;
    let mut h = Harness::with_config("backup_explicit_timestamp", cfg);
    h.create(vec![]);
    let custom = h.dir.path().join("backups").join("20000101T000000.000Z");
    h.eng
        .backup(&Identity::User, custom.to_str().unwrap())
        .unwrap();
    h.eng.backup(&Identity::User, "").unwrap();
    assert!(custom.join(".accord-complete").is_file());
    assert!(custom.join(accord_store::DB_FILE).is_file());
    let db = Store::open(&custom, h.clock.clone()).unwrap();
    assert_eq!(
        db.read(|tx| -> Result<i64, Error> { Ok(tx.count_jobs(None)?) })
            .unwrap(),
        1
    );
}

#[test]
fn only_explicit_checkpoint_resume_rebinds_provider_launch_settings() {
    let mut h = Harness::new("checkpoint_rebind");
    h.create(vec![]);
    let a = h.asg(&h.queued()[0].assignment_id);
    let marker = format!("engine.restored.{}", h.obj);
    let key = format!("engine.launch.{}", a.id);
    let original = h.eng.query(|tx| Ok(tx.get_meta(&key)?)).unwrap();
    h.must_user(vec![ch_nil(Op::ObjectivePause)]);
    let p = h.cfg.providers.get_mut(&a.provider).unwrap();
    p.binary = "/new/user/worker".into();
    p.env.insert("MODEL_GATEWAY".into(), "new".into());
    h.reopen();
    h.must_user(vec![ch_nil(Op::ObjectiveResume)]);
    assert_eq!(h.eng.query(|tx| Ok(tx.get_meta(&key)?)).unwrap(), original);
    h.must_user(vec![ch_nil(Op::ObjectivePause)]);
    h.store
        .write(|tx| -> accord_store::Result<()> {
            let mut row = tx.get_assignment(&a.id)?;
            row.session_id = "old-machine-session".into();
            tx.update_assignment(&row)?;
            tx.set_meta(&marker, "paused")
        })
        .unwrap();
    h.must_user(vec![ch_nil(Op::ObjectiveResume)]);
    let updated = h.eng.query(|tx| Ok(tx.get_meta(&key)?)).unwrap();
    assert_ne!(updated, original);
    assert_eq!(
        updated,
        Some(accord_engine::persona::launch_fingerprint(&h.cfg, &a.profile).unwrap())
    );
    assert!(
        h.eng
            .query(|tx| Ok(tx.get_meta(&marker)?))
            .unwrap()
            .is_none()
    );
    assert!(h.asg(&a.id).session_id.is_empty());
}

#[test]
fn checkpoint_resume_keeps_mismatched_or_unknown_identity_paused() {
    for changed in [
        "family", "provider", "profile", "model", "effort", "unknown",
    ] {
        let mut h = Harness::new("checkpoint_identity_mismatch");
        h.create(vec![]);
        let a = h.asg(&h.queued()[0].assignment_id);
        h.must_user(vec![ch_nil(Op::ObjectivePause)]);
        let marker = format!("engine.restored.{}", h.obj);
        let key = format!("engine.launch.{}", a.id);
        let fingerprint = h.eng.query(|tx| Ok(tx.get_meta(&key)?)).unwrap();
        h.store
            .write(|tx| -> accord_store::Result<()> {
                tx.set_meta(&marker, "paused")?;
                if changed == "unknown" {
                    tx.remove_meta(&format!("engine.provider_kind.{}", a.id))?;
                }
                Ok(())
            })
            .unwrap();
        match changed {
            "family" => {
                h.cfg.providers.get_mut(&a.provider).unwrap().kind =
                    accord_core::config::ProviderKind::Script
            }
            "provider" => h.cfg.profiles.get_mut(&a.profile).unwrap().provider = "unrelated".into(),
            "profile" => {
                h.cfg.profiles.remove(&a.profile);
            }
            "model" => h.cfg.profiles.get_mut(&a.profile).unwrap().model = "other".into(),
            "effort" => h.cfg.profiles.get_mut(&a.profile).unwrap().effort = "other".into(),
            _ => h.cfg.providers.get_mut(&a.provider).unwrap().binary = "/new/user/worker".into(),
        }
        h.reopen();
        let err = h.user(vec![ch_nil(Op::ObjectiveResume)]).unwrap_err();
        assert_eq!(err.code, Code::Gate, "{changed}");
        assert!(err.message.contains(&a.id), "{changed}: {err}");
        assert_eq!(h.obj_state().0, ObjectiveState::Paused);
        assert!(
            h.eng
                .query(|tx| Ok(tx.get_meta(&marker)?))
                .unwrap()
                .is_some()
        );
        assert_eq!(
            h.eng.query(|tx| Ok(tx.get_meta(&key)?)).unwrap(),
            fingerprint
        );
    }
}
