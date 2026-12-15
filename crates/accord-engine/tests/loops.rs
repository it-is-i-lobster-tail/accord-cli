//! Bounded loops: design, plan, review and correction rounds and their
//! escalations.

mod common;

use accord_board::CriterionStatus;
use accord_core::config::ProviderKind;
use accord_core::ops::ObjectiveSetPlan;
use accord_core::record::CheckLevel;
use accord_core::record::{
    Answer, ApprovalState, BaselineState, Criterion, Escalation, ObjectiveState, Phase, Readiness,
    TaskState, Verdict,
};
use accord_core::{AssignmentState, Config, Job, JobKind, JobState, Op, Persona};
use accord_engine::workflow::{OPT_CONTINUE, OPT_STOP};
use accord_engine::{OutcomeKind, REASON_NO_INDEPENDENT_PROVIDER};
use common::*;

fn challenge_once(why: &'static str) -> Behavior {
    let mut n = 0;
    Box::new(move |h: &mut Harness, j: &Job| {
        n += 1;
        if n == 1 {
            vec![challenge_change(h, &j.subject_id, "", why)]
        } else {
            vec![approve_change(h, &j.subject_id, "")]
        }
    })
}

fn always_challenge() -> Behavior {
    Box::new(|h: &mut Harness, j: &Job| {
        let commit = if j.kind == JobKind::Review {
            h.task_data(&j.subject_id).candidate_commit
        } else {
            String::new()
        };
        vec![challenge_change(h, &j.subject_id, &commit, "still wrong")]
    })
}

fn answer_opt(key: &str) -> Answer {
    Answer {
        option_key: key.into(),
        ..Default::default()
    }
}

#[test]
fn design_loop_carries_rationale() {
    let mut h = Harness::new("design_loop_carries_rationale");
    h.on.insert(JobKind::Challenge, challenge_once("missing error handling"));
    h.create(vec![]);
    let d1 = h.run_until(JobKind::Design);
    h.run_job(&d1).expect("design");
    let c = h.run_until(JobKind::Challenge);
    h.run_job(&c).expect("challenge");
    let d2 = h.run_until(JobKind::Design);
    let input = job_input(&d2);
    assert_eq!(input["round"], 2);
    let chs = input["challenges"].as_array().expect("challenges");
    assert_eq!(chs.len(), 1);
    assert!(
        chs[0]["rationale"]
            .as_str()
            .unwrap_or_default()
            .contains("missing error handling"),
        "input {input}"
    );
    assert_eq!(d2.assignment_id, d1.assignment_id);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let dec = h.board().decisions_view();
    let mut found = false;
    for a in &dec.approvals {
        if a.verdict == Verdict::Challenge && a.rationale == "missing error handling" {
            found = true;
            assert_eq!(a.state, ApprovalState::Reopened);
            assert!(!a.current);
        }
    }
    assert!(found && dec.challenges == 1, "dissent not preserved");
    let dv = h.board().design_view();
    assert_eq!(dv.baselines.len(), 2);
    assert_eq!(dv.baselines[0].state, BaselineState::Superseded);
    assert!(dv.baselines[1].approved);
    for j in h.jobs_in(None) {
        if j.kind == JobKind::PlanCheck {
            assert_eq!(j.assignment_id, d1.assignment_id);
        }
    }
}

#[test]
fn design_rounds_escalation() {
    for answer in [OPT_CONTINUE, OPT_STOP] {
        let mut h = Harness::new(&format!("design_rounds_escalation_{answer}"));
        h.on.insert(JobKind::Challenge, always_challenge());
        h.create(vec![]);
        h.run_all();
        let qs = h.open_questions();
        assert_eq!(qs.len(), 1);
        assert_eq!(qs[0].data.escalation, Some(Escalation::DesignRounds));
        assert_eq!(qs[0].data.subject_id, h.obj);
        let (st, od) = h.obj_state();
        assert_eq!(st, ObjectiveState::WaitingInput);
        assert!(od.status_reason.contains(&qs[0].rec.id));
        assert!(h.queued().is_empty());
        // PLANS.md: continue (N more rounds), accept the latest, stop.
        assert_eq!(qs[0].data.options.len(), 3);
        let keys: Vec<&str> = qs[0].data.options.iter().map(|o| o.key.as_str()).collect();
        assert!(
            keys.contains(&OPT_CONTINUE) && keys.contains(&OPT_STOP),
            "{keys:?}"
        );
        assert!(!qs[0].data.recommendation.is_empty());
        let qid = qs[0].rec.id.clone();
        h.answer(&qid, answer_opt(answer));
        if answer == OPT_STOP {
            assert_eq!(h.obj_state().0, ObjectiveState::Cancelled);
            assert!(h.queued().is_empty());
            let r = h.user(vec![ch(
                Op::CriterionAdd,
                &Criterion {
                    text: "x".into(),
                    required: false,
                    check: CheckLevel::default(),
                },
            )]);
            want_code(r, accord_core::Code::Gate);
            continue;
        }
        let q = h.queued();
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].kind, JobKind::Design);
        assert_eq!(q[0].round, 3);
        assert_eq!(h.obj_state().0, ObjectiveState::Active);
        h.run_all();
        let qs = h.open_questions();
        assert_eq!(qs.len(), 1);
        assert_eq!(qs[0].data.escalation, Some(Escalation::DesignRounds));
        assert_eq!(h.board().latest_baseline().expect("baseline").data.round, 4);
    }
}

#[test]
fn persisted_roles() {
    let mut h = Harness::new("persisted_roles");
    let mut n = 0;
    h.on.insert(
        JobKind::Review,
        Box::new(move |h: &mut Harness, j: &Job| {
            n += 1;
            let commit = h.task_data(&j.subject_id).candidate_commit;
            if n == 1 {
                vec![challenge_change(h, &j.subject_id, &commit, "add tests")]
            } else {
                vec![approve_change(h, &j.subject_id, &commit)]
            }
        }),
    );
    h.create(vec![]);
    let impl1 = h.run_until(JobKind::Implement);
    let c = h.claim(&impl1.id);
    h.finish(&c, OutcomeKind::Retry, "provider timeout", "");
    let j = h.job(&impl1.id);
    assert_eq!(j.state, JobState::Queued);
    assert!(j.not_before > c.attempt.started_at);
    assert_eq!(j.error, "provider timeout");
    let atts = h.activity().attempts;
    assert_eq!(atts.last().expect("attempt").error, "provider timeout");
    let a = h.asg(&impl1.assignment_id);
    assert_eq!(a.attempts, 1);
    assert!(!a.session_id.is_empty());
    let j = h.job(&impl1.id);
    h.run_job(&j).expect("implement");
    let rv = h.run_until(JobKind::Review);
    h.run_job(&rv).expect("review challenge");
    let impl2 = h.run_until(JobKind::Implement);
    assert_eq!(impl2.assignment_id, impl1.assignment_id);
    assert_eq!(impl2.round, 1);
    assert_ne!(impl2.id, impl1.id);
    let input = job_input(&impl2);
    assert_eq!(
        input["review_challenges"].as_array().map(Vec::len),
        Some(1),
        "input {input}"
    );
    h.run_job(&impl2).expect("implement 2");
    let rv2 = h.run_until(JobKind::Review);
    assert_eq!(rv2.assignment_id, rv.assignment_id);
    assert_ne!(
        h.asg(&rv.assignment_id).provider,
        h.asg(&impl1.assignment_id).provider
    );
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let (mut arch, mut chal) = (String::new(), String::new());
    for a in h.activity().assignments {
        match a.persona {
            Persona::Architect => arch = a.provider,
            Persona::Challenger => chal = a.provider,
            _ => {}
        }
    }
    assert!(
        !arch.is_empty() && arch != chal,
        "architect {arch} challenger {chal}"
    );
}

#[test]
fn deterministic_assignments() {
    let run = || {
        let mut h = Harness::new("deterministic_assignments");
        h.create(vec![]);
        h.run_all();
        h.activity()
            .assignments
            .iter()
            .map(|a| format!("{}:{}:{}", a.id, a.persona, a.provider))
            .collect::<Vec<_>>()
    };
    assert_eq!(run(), run());
}

#[test]
fn no_independent_provider() {
    let mut h = Harness::with_config("no_independent_provider", single_provider_config());
    h.create(vec![]);
    h.run_all();
    let (st, od) = h.obj_state();
    assert_eq!(st, ObjectiveState::Blocked);
    assert_eq!(od.status_reason, REASON_NO_INDEPENDENT_PROVIDER);
    assert!(h.jobs_in(None).iter().all(|j| j.kind != JobKind::Challenge));
    assert!(h.overview().next.contains(REASON_NO_INDEPENDENT_PROVIDER));
    let mut cfg = single_provider_config();
    cfg.allow_same_provider = true;
    let mut h2 = Harness::with_config("no_independent_provider_allowed", cfg);
    h2.create(vec![]);
    h2.run_all();
    assert_eq!(h2.obj_state().0, ObjectiveState::Completed);
}

fn provider_alias(cfg: &mut Config, source: &str, alias: &str, binary: &str) {
    let mut provider = cfg.providers[source].clone();
    provider.binary = binary.into();
    cfg.providers.insert(alias.into(), provider);
    let mut profile = cfg.profiles[source].clone();
    profile.provider = alias.into();
    cfg.profiles.insert(alias.into(), profile);
}

#[test]
fn two_live_provider_aliases_do_not_count_as_independent_checkers() {
    for (kind, allow_same_provider, completes) in [
        (ProviderKind::Claude, false, false),
        (ProviderKind::Claude, true, true),
        (ProviderKind::Script, false, true),
    ] {
        let mut cfg = test_config();
        cfg.allow_same_provider = allow_same_provider;
        let provider = cfg.providers.get_mut("claude").unwrap();
        provider.kind = kind;
        provider.binary = "/local/workers/first".into();
        let alias_binary = if kind == ProviderKind::Script {
            // Script identities stay independent even with the same executable.
            "/local/workers/first"
        } else {
            "/local/workers/second"
        };
        provider_alias(&mut cfg, "claude", "other-profile", alias_binary);
        let mut h = Harness::with_config("provider_aliases", cfg);
        h.add_plan(
            "aliases",
            "version: 1
name: aliases
acceptance: none
agents:
  author: {profile: claude}
  checker: {profile: other-profile}
phases:
  - id: design
    kind: design
    agent: author
    check: {agent: checker, independent_provider: true}
",
        );
        h.create_with(vec![], Some("aliases"), None, None).unwrap();
        h.run_all();
        if completes {
            assert_eq!(h.obj_state().0, ObjectiveState::Completed);
            let checker = h.find_asg(Persona::Challenger, &h.obj).expect("checker");
            assert_eq!(checker.provider, "other-profile");
        } else {
            let (state, data) = h.obj_state();
            assert_eq!(state, ObjectiveState::Blocked);
            assert_eq!(data.status_reason, REASON_NO_INDEPENDENT_PROVIDER);
            assert!(
                h.jobs_in(None)
                    .iter()
                    .all(|job| job.kind != JobKind::Challenge)
            );
        }
    }
}

#[test]
fn a_replan_reselects_a_reviewer_who_now_shares_the_authors_provider_family() {
    let mut cfg = test_config();
    provider_alias(
        &mut cfg,
        "codex",
        "codex-checker",
        "/local/workers/codex-checker",
    );
    let mut h = Harness::with_config("replan_provider_family", cfg);
    for (name, author) in [("original", "claude"), ("replanned", "codex")] {
        h.add_plan(
            name,
            &format!(
                "version: 1
name: {name}
acceptance: none
agents:
  author: {{profile: {author}}}
  checker: {{profile: [codex-checker, claude]}}
phases:
  - id: implement
    kind: implement
    agent: author
    check: {{agent: checker, independent_provider: true}}
"
            ),
        );
    }
    h.create_with(vec![], Some("original"), None, None).unwrap();
    let authored = h.run_until(JobKind::Implement);
    assert_eq!(h.asg(&authored.assignment_id).provider, "claude");
    h.run_job(&authored).expect("first implementation");
    let checked = h.run_until(JobKind::Review);
    assert_eq!(h.asg(&checked.assignment_id).provider, "codex-checker");
    h.on.insert(JobKind::Review, always_challenge());
    h.run_job(&checked).expect("review asks for changes");
    h.on.remove(&JobKind::Review);

    h.must_user(vec![ch_id(
        Op::ObjectiveSetPlan,
        &h.obj,
        &ObjectiveSetPlan {
            plan: Some("replanned".into()),
            reason: "change the implementer's profile".into(),
            ..Default::default()
        },
    )]);
    let reworked = h.run_until(JobKind::Implement);
    assert_eq!(h.asg(&reworked.assignment_id).provider, "codex");
    h.run_job(&reworked).expect("replacement implementation");
    let review = h.run_until(JobKind::Review);
    assert_ne!(review.assignment_id, checked.assignment_id);
    assert_eq!(h.asg(&review.assignment_id).provider, "claude");
    assert_eq!(
        h.asg(&checked.assignment_id).state,
        AssignmentState::Released
    );
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn running_implementation_reassigns_only_after_its_attempt_ends() {
    let mut h = Harness::new("running_implementation_reassigns");
    for profile in ["claude", "codex"] {
        h.add_plan(
            profile,
            &format!(
                "version: 1
name: {profile}
acceptance: none
agents:
  author: {{profile: {profile}}}
phases:
  - id: implement
    kind: implement
    agent: author
"
            ),
        );
    }
    h.create_with(vec![], Some("claude"), None, None).unwrap();
    let job = h.run_until(JobKind::Implement);
    let old = h.claim(&job.id);
    let changes = default_behavior(&mut h, &job);
    h.must_user(vec![ch_id(
        Op::ObjectiveSetPlan,
        &h.obj,
        &ObjectiveSetPlan {
            plan: Some("codex".into()),
            ..Default::default()
        },
    )]);
    assert_eq!(h.job(&job.id).state, JobState::Cancelled);
    assert_eq!(h.job(&job.id).assignment_id, job.assignment_id);
    want_code(
        h.report_as(&old.who, changes.clone()),
        accord_core::Code::Unauthorized,
    );

    h.finish(&old, OutcomeKind::Abandoned, "", "");
    let queued = h.queued();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].id, job.id);
    assert_eq!(h.asg(&queued[0].assignment_id).provider, "codex");
    h.run_job(&queued[0]).expect("replacement publishes");
    assert_eq!(h.job(&job.id).attempts, 2);
    want_code(
        h.report_as(&old.who, changes),
        accord_core::Code::Unauthorized,
    );
}

#[test]
fn review_cycles_escalation() {
    let mut h = Harness::new("review_cycles_escalation");
    h.on.insert(JobKind::Review, always_challenge());
    h.create(vec![]);
    h.run_all();
    let b = h.board();
    let tk = b.tasks()[0].clone();
    assert_eq!(tk.state, TaskState::Escalated);
    // The full plan's chain: the architect rules first (one more round),
    // then the user is asked.
    assert_eq!(tk.data.review_cycles, 3);
    assert_eq!(b.rulings_for_phase("implement").len(), 1);
    let qs = h.open_questions();
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0].data.escalation, Some(Escalation::ReviewCycles));
    assert_eq!(qs[0].data.subject_id, tk.rec.id);
    assert_eq!(
        h.acceptance().criteria[0].status.status,
        CriterionStatus::Blocked
    );
    let qid = qs[0].rec.id.clone();
    h.answer(&qid, answer_opt(OPT_CONTINUE));
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Implement);
    assert_eq!(q[0].round, 3);
    h.on.remove(&JobKind::Review);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn approvals_reopen_on_criterion_edit() {
    let mut h = Harness::new("approvals_reopen_on_criterion_edit");
    h.create(vec![]);
    h.run_all();
    let ab = h.board().approved_baseline().expect("baseline").clone();
    let crit = h.crit_ids()[0].clone();
    h.must_user(vec![ch_id(
        Op::CriterionUpdate,
        &crit,
        &Criterion {
            text: "CSV export works end to end, with headers".into(),
            required: true,
            check: CheckLevel::default(),
        },
    )]);
    let b = h.board();
    assert_eq!(b.objective_state(), ObjectiveState::Active);
    assert_eq!(
        b.baseline_by_id(&ab.rec.id).expect("bl").state,
        BaselineState::Superseded
    );
    for a in b.approvals_for(&ab.rec.id) {
        assert_eq!(a.state, ApprovalState::Reopened);
        assert!(!a.data.rationale.is_empty());
    }
    let ov = h.overview();
    assert_eq!(ov.phase, Phase::Design);
    assert_eq!(ov.stored_phase, Phase::Design);
    assert_eq!(ov.readiness, Readiness::NotReady);
    assert_eq!(
        b.criterion_acceptance(&crit).expect("acc").status,
        CriterionStatus::StaleEvidence
    );
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].kind, JobKind::Design);
    let before = h.ran.len();
    h.run_all();
    use JobKind::*;
    assert_eq!(
        h.ran[before..],
        [Design, Challenge, Plan, PlanCheck, Verify]
    );
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(h.board().live_tasks().len(), 1);
}

#[test]
fn add_criterion_reopens_completed() {
    let mut h = Harness::new("add_criterion_reopens_completed");
    h.create(vec![]);
    h.run_all();
    h.must_user(vec![ch(
        Op::CriterionAdd,
        &Criterion {
            text: "Export streams large files".into(),
            required: true,
            check: CheckLevel::default(),
        },
    )]);
    let (st, od) = h.obj_state();
    assert_eq!(st, ObjectiveState::Active);
    assert_eq!(od.readiness, Readiness::NotReady);
    assert_eq!(od.phase, Phase::Design);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    let b = h.board();
    assert_eq!(b.live_tasks().len(), 1);
    assert_eq!(b.tasks().len(), 2);
}

#[test]
fn checker_uses_recorded_author_family_after_restart() {
    for (keep_family, change_author, allowed) in [
        (true, true, true),
        (false, false, true),
        (false, true, false),
    ] {
        let mut h = Harness::new("historical_author_family");
        h.create(vec![]);
        let checker = h.run_until(JobKind::Challenge);
        let author = h.find_asg(Persona::Architect, &h.obj).unwrap();
        let checker_kind = h.cfg.providers[&h.asg(&checker.assignment_id).provider].kind;
        assert_ne!(h.cfg.providers[&author.provider].kind, checker_kind);
        if !keep_family {
            h.store
                .write(|tx| tx.remove_meta(&format!("engine.provider_kind.{}", author.id)))
                .unwrap();
        }
        if change_author {
            h.cfg.providers.get_mut(&author.provider).unwrap().kind = checker_kind;
        }
        h.reopen();
        let result = h.run_job(&checker);
        if allowed {
            result.unwrap();
        } else {
            want_code(result, accord_core::error::Code::Forbidden);
        }
    }
}

#[test]
fn repurposing_an_author_alias_cannot_unblock_a_same_family_checker() {
    let mut cfg = test_config();
    provider_alias(&mut cfg, "claude", "checker-alias", "/local/checker");
    let mut h = Harness::with_config("reopen_same_family_checker", cfg);
    h.add_plan(
        "aliases",
        "version: 1
name: aliases
acceptance: none
agents:
  author: {profile: claude}
  checker: {profile: checker-alias}
phases:
  - id: design
    kind: design
    agent: author
    check: {agent: checker, independent_provider: true}
",
    );
    h.create_with(vec![], Some("aliases"), None, None).unwrap();
    h.run_all();
    assert_eq!(
        h.obj_state().1.status_reason,
        REASON_NO_INDEPENDENT_PROVIDER
    );
    h.cfg.providers.get_mut("claude").unwrap().kind = ProviderKind::Codex;
    h.reopen();
    h.must_user(vec![ch(
        Op::ObjectivePause,
        &accord_core::ops::Reason {
            reason: "pause".into(),
        },
    )]);
    h.must_user(vec![ch_nil(Op::ObjectiveResume)]);
    assert_eq!(
        h.obj_state().1.status_reason,
        REASON_NO_INDEPENDENT_PROVIDER
    );
    assert!(h.queued().iter().all(|j| j.kind != JobKind::Challenge));
}

#[test]
fn independent_checks_follow_the_submission_across_a_replan() {
    for (phase, work, check) in [
        ("implement", JobKind::Implement, JobKind::Review),
        ("breakdown", JobKind::Plan, JobKind::PlanCheck),
        ("notes", JobKind::Custom, JobKind::CustomCheck),
        ("design", JobKind::Design, JobKind::Challenge),
    ] {
        let mut cfg = test_config();
        provider_alias(&mut cfg, "claude", "claude-alias", "/test/alternate-claude");
        let mut h = Harness::with_config(phase, cfg);
        for (name, author, checker) in [
            ("before", "claude", "codex"),
            ("after", "codex", "claude-alias"),
        ] {
            let implement = if phase == "implement" {
                ""
            } else {
                "  - {id: implement, kind: implement, agent: worker}\n"
            };
            h.add_plan(
                name,
                &format!(
                    "version: 1
name: {name}
acceptance: none
agents:
  worker: {{profile: {author}}}
  critic: {{profile: {checker}}}
kinds:
  notes: {{produces: document, instructions: Write notes.}}
phases:
  - id: {phase}
    kind: {phase}
    agent: worker
    check: {{agent: critic, independent_provider: true}}
{implement}"
                ),
            );
        }
        h.create_with(vec![], Some("before"), None, None).unwrap();
        let submission = h.run_until(work);
        h.run_job(&submission).unwrap();
        let queued = h.run_until(check);
        h.must_user(vec![ch_id(
            Op::ObjectiveSetPlan,
            &h.obj,
            &ObjectiveSetPlan {
                plan: Some("after".into()),
                ..Default::default()
            },
        )]);
        assert_eq!(
            h.asg(&submission.assignment_id).state,
            AssignmentState::Released
        );
        assert!(h.queued().iter().all(|j| j.kind != check), "{phase}");
        assert_eq!(
            h.obj_state().1.status_reason,
            REASON_NO_INDEPENDENT_PROVIDER,
            "{phase}"
        );
        // Restore an eligible checker after the producing assignment was released.
        h.must_user(vec![ch_id(
            Op::ObjectiveSetPlan,
            &h.obj,
            &ObjectiveSetPlan {
                plan: Some("before".into()),
                ..Default::default()
            },
        )]);
        let resumed = h.run_until(check);
        assert_eq!(resumed.subject_rev, queued.subject_rev);
        let checker = h.asg(&resumed.assignment_id);
        assert_eq!(checker.provider, "codex");
        let claim = h.claim(&resumed.id);
        let author_family = format!("engine.provider_kind.{}", submission.assignment_id);
        let checker_family = format!("engine.provider_kind.{}", checker.id);
        let commit = if check == JobKind::Review {
            h.task_data(&resumed.subject_id).candidate_commit
        } else {
            String::new()
        };
        let approval = approve_change(&h, &resumed.subject_id, &commit);
        for (author_kind, checker_kind) in [("claude", "claude"), ("unknown", "codex")] {
            h.store
                .write(|tx| {
                    tx.set_meta(&author_family, author_kind)?;
                    tx.set_meta(&checker_family, checker_kind)
                })
                .unwrap();
            want_code(
                accord_engine::permission::check_checker_job(
                    &h.board(),
                    &h.cfg,
                    &resumed,
                    &checker,
                ),
                accord_core::error::Code::Forbidden,
            );
            want_code(
                h.report_as(&claim.who, vec![approval.clone()]),
                accord_core::error::Code::Forbidden,
            );
        }
        h.store
            .write(|tx| tx.set_meta(&author_family, "claude"))
            .unwrap();
        h.report_as(&claim.who, vec![approval])
            .expect("independent checker can approve");
        h.finish(&claim, OutcomeKind::Succeeded, "", "");
    }
}
