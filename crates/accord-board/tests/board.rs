//! Board judgments: currency, acceptance, readiness, phase and views.

mod fixture;

use accord_board::{Approval, Board, CriterionStatus as S, GapKind, ViewName};
use accord_core::record::{
    self as model, Answer, ApprovalState, BaselineState, CandidateState, CheckResult,
    CriterionState, ExceptionState, FindingState, Kind, Phase, PlanState, QuestionState, Readiness,
    Ref, SectionState, Severity, TaskCommit, TaskState, Verdict,
};
use accord_core::{Code, JobKind, JobState, Persona};
use fixture::{Fx, count, gap_kinds, job, ready, want_status};
use serde_json::json;

const PASS: CheckResult = CheckResult::Pass;
const FAIL: CheckResult = CheckResult::Fail;

fn must_appr<'a>(b: &'a Board, id: &str) -> &'a Approval {
    b.approval_by_id(id)
        .unwrap_or_else(|| panic!("no approval {id}"))
}

fn must_task<'a>(b: &'a Board, id: &str) -> &'a accord_board::Task {
    b.task_by_id(id).unwrap_or_else(|| panic!("no task {id}"))
}

fn in_approvals(list: &[&Approval], id: &str) -> bool {
    list.iter().any(|a| a.rec.id == id)
}

fn ids(list: &[&Approval]) -> Vec<String> {
    list.iter().map(|a| a.rec.id.clone()).collect()
}

#[test]
fn board_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Board>();
}

#[test]
fn ready_happy_path() {
    let b = ready().board();
    let (r, gaps) = b.readiness();
    assert!(
        r == Readiness::Ready && gaps.is_empty(),
        "readiness {r} gaps {gaps:?}"
    );
    assert_eq!(b.phase(), Phase::Done);
    want_status(&b, "crit_a", S::Satisfied);
    want_status(&b, "crit_b", S::Satisfied);
    let cs = want_status(&b, "crit_opt", S::MissingEvidence); // optional: never blocks
    assert_eq!(cs.task_ids, vec!["task_1"]);
    let s = want_status(&b, "crit_a", S::Satisfied);
    assert_eq!(s.evidence_id.as_deref(), Some("evid_a1"));
    assert!(
        b.stale_approvals().is_empty(),
        "{:?}",
        ids(&b.stale_approvals())
    );
}

#[test]
fn load_errors() {
    type Mutation = fn(&mut accord_board::State);
    let cases: Vec<(&str, Mutation)> = vec![
        ("no objective", |s| s.objective.id.clear()),
        ("wrong kind", |s| s.objective.kind = Kind::Task),
        ("bad obj data", |s| s.objective.data = json!({"title": 5})),
        ("obj missing fields", |s| {
            s.objective.data = json!({"title": "x"})
        }),
        ("bad obj state", |s| s.objective.state = "widget".into()),
        ("malformed", |s| s.records[0].data = json!([1, 2])),
        ("null data", |s| s.records[0].data = serde_json::Value::Null),
        ("other obj", |s| s.records[0].objective_id = "obj_2".into()),
        ("duplicate", |s| {
            let r = s.records[0].clone();
            s.records.push(r);
        }),
        ("duplicate of objective id", |s| {
            s.records[0].id = "obj_1".into()
        }),
        // Kinds are a closed enum; the only kind Load does not accept in
        // Records is a second objective.
        ("unknown kind", |s| s.records[0].kind = Kind::Objective),
        ("empty id", |s| s.records[0].id.clear()),
        ("type mismatch", |s| {
            s.records[0].data = json!({"round": "x"});
            s.records[0].kind = Kind::Baseline;
        }),
        ("unknown state", |s| s.records[0].state = "widget".into()),
    ];
    for (name, mutate) in cases {
        let mut s = ready().state();
        mutate(&mut s);
        let err = Board::load(s)
            .err()
            .unwrap_or_else(|| panic!("{name}: want error"));
        assert_eq!(err.code, Code::Internal, "{name}: {err}");
        assert!(err.message.starts_with("board: "), "{name}: {err}");
    }
    // the objective also listed in records is tolerated
    let f = ready();
    let mut s = f.state();
    s.records.push(f.obj.clone());
    Board::load(s).expect("objective listed in records");
}

#[test]
fn accessors() {
    let b = ready().board();
    assert_eq!(b.criteria().len(), 3);
    assert_eq!(b.active_criteria().len(), 3);
    assert_eq!(b.tasks().len(), 2);
    assert_eq!(b.sections().len(), 2);
    assert_eq!(
        b.section_by_key("api").map(|s| s.data.title.as_str()),
        Some("Section api")
    );
    let br = b.brief().expect("brief");
    assert!(!br.data.summary.is_empty() && b.has_current_brief());
    assert_eq!(
        b.latest_baseline().map(|x| x.rec.id.as_str()),
        Some("base_1")
    );
    assert_eq!(b.latest_plan().map(|x| x.rec.id.as_str()), Some("plan_1"));
    assert_eq!(
        b.current_candidate().map(|x| x.rec.id.as_str()),
        Some("cand_1")
    );
    assert!(b.task_by_id("crit_a").is_none(), "lookup must check kind");
    assert_eq!(b.approvals_for("base_1").len(), 2);
    assert_eq!(b.evidence_for("crit_a").len(), 1);
    // records are ordered by created_at even though State listed them by ID desc
    let cr = b.criteria();
    assert_eq!(cr[0].rec.id, "crit_a");
    assert_eq!(cr[2].rec.id, "crit_opt");
    // typed state and generic lookups
    assert_eq!(must_task(&b, "task_1").state, TaskState::Approved);
    assert_eq!(b.kind_of("plan_1"), Some(Kind::Plan));
    assert_eq!(b.kind_of("obj_1"), Some(Kind::Objective));
    assert_eq!(b.record("obj_1").map(|r| r.kind), Some(Kind::Objective));
    assert_eq!(b.record("cand_1").map(|r| r.rev), Some(1));
    assert!(b.record("nope").is_none());
    assert_eq!(b.objective_data().title, "Add export");
    assert_eq!(b.cursor(), 42);
    assert_eq!(b.limits().max_design_rounds, 4);
    assert_eq!(b.attempts_for("job_1").len(), 1);
    assert!(b.attempts_for("job_2").is_empty());
    assert_eq!(
        b.assignment("asg_rev_1").map(|a| a.provider.as_str()),
        Some("codex")
    );
    // wrappers serialise as {record, data}
    let v = serde_json::to_value(must_task(&b, "task_1")).expect("encode");
    assert_eq!(v["record"]["id"], "task_1");
    assert_eq!(v["data"]["title"], "Title task_1");
}

// ---------------------------------------------------------------- approval currency

#[test]
fn approval_currency_state_only_transitions_keep_current() {
    let mut f = ready();
    let b = f.board();
    // base_1 went proposed(rev1) -> approved(rev2); approvals target rev 1.
    let a = must_appr(&b, "appr_arch_base_1");
    assert!(
        a.data.target.rev == 1 && f.rev("base_1") == 2 && b.approval_current(a),
        "baseline approval should survive state-only transition"
    );
    // task approved after review: rev moved past the approval's target rev.
    let r = must_appr(&b, "appr_rev_1");
    assert!(
        r.data.target.rev < f.rev("task_1") && b.approval_current(r),
        "task approval should survive in_review -> approved"
    );
    // a bookkeeping change on the task (summary) keeps it current
    f.mutate::<model::Task>("task_1", |d| d.summary = "done".into());
    let b = f.board();
    assert!(
        b.approval_current(must_appr(&b, "appr_rev_1")) && b.task_approved(must_task(&b, "task_1")),
        "summary change must not reopen"
    );
}

#[test]
fn approval_currency_stale() {
    type Mutation = fn(&mut Fx);
    let cases: Vec<(&str, &str, Mutation)> = vec![
        ("task new commit", "appr_rev_1", |f| {
            f.mutate_to::<model::Task>("task_1", TaskState::InReview, |d| {
                d.candidate_commit = "c1b".into()
            })
        }),
        ("task content change clears commit", "appr_rev_1", |f| {
            f.mutate_to::<model::Task>("task_1", TaskState::Pending, |d| {
                d.description = "new".into();
                d.candidate_commit.clear();
            })
        }),
        ("task back to pending", "appr_rev_1", |f| {
            f.set_state("task_1", TaskState::Pending)
        }),
        ("task cancelled", "appr_rev_1", |f| {
            f.set_state("task_1", TaskState::Cancelled)
        }),
        ("reopened state", "appr_rev_1", |f| {
            f.set_state("appr_rev_1", ApprovalState::Reopened)
        }),
        ("target rev from future", "appr_rev_1", |f| {
            f.mutate::<model::Approval>("appr_rev_1", |d| d.target.rev = 99)
        }),
        ("wrong target kind", "appr_rev_1", |f| {
            f.mutate::<model::Approval>("appr_rev_1", |d| d.target_kind = Kind::Plan)
        }),
        ("missing target", "appr_rev_1", |f| {
            f.mutate::<model::Approval>("appr_rev_1", |d| d.target.id = "task_zz".into())
        }),
        ("baseline superseded", "appr_arch_base_1", |f| {
            f.set_state("base_1", BaselineState::Superseded)
        }),
        ("section edited", "appr_chal_base_1", |f| {
            f.mutate::<model::Section>("sec_api", |d| d.body = "changed".into())
        }),
        ("section removed", "appr_chal_base_1", |f| {
            f.set_state("sec_storage", SectionState::Removed)
        }),
        ("section added", "appr_chal_base_1", |f| {
            f.section("auth");
        }),
        ("criterion revised", "appr_arch_base_1", |f| {
            f.mutate::<model::Criterion>("crit_a", |d| d.text = "stricter".into())
        }),
        ("criterion added", "appr_arch_base_1", |f| {
            f.crit("crit_new", false)
        }),
        ("plan superseded", "appr_arch_plan_1", |f| {
            f.set_state("plan_1", PlanState::Superseded)
        }),
        ("plan baseline changed", "appr_arch_plan_1", |f| {
            f.mutate::<model::Section>("sec_api", |d| d.body = "changed".into())
        }),
        ("plan gains unplanned task", "appr_arch_plan_1", |f| {
            f.task("task_x", &[], &["crit_a"])
        }),
    ];
    assert_eq!(cases.len(), 17);
    for (name, appr, mutate) in cases {
        let mut f = ready();
        {
            let b = f.board();
            assert!(
                b.approval_current(must_appr(&b, appr)),
                "{name}: precondition: current"
            );
        }
        mutate(&mut f);
        let b = f.board();
        let a = must_appr(&b, appr);
        let why = b
            .approval_currency(a)
            .err()
            .unwrap_or_else(|| panic!("{name}: want stale"));
        assert!(!why.is_empty(), "{name}: empty reason");
        if a.state == ApprovalState::Recorded {
            assert!(
                in_approvals(&b.stale_approvals(), appr),
                "{name}: missing from stale_approvals"
            );
        }
    }
}

#[test]
fn candidate_approval_currency() {
    let mut f = ready();
    f.approve(
        "appr_user_cand",
        Kind::Candidate,
        "cand_1",
        Persona::User,
        Verdict::Approve,
        "c-int-1",
    );
    f.approve(
        "appr_user_cand_bad",
        Kind::Candidate,
        "cand_1",
        Persona::User,
        Verdict::Approve,
        "other",
    );
    let b = f.board();
    assert!(b.approval_current(must_appr(&b, "appr_user_cand")));
    assert!(!b.approval_current(must_appr(&b, "appr_user_cand_bad")));
    f.set_state("cand_1", CandidateState::Superseded);
    let b = f.board();
    assert!(
        !b.approval_current(must_appr(&b, "appr_user_cand")),
        "superseded candidate approval must be stale"
    );
}

#[test]
fn reopened_approvals_after_section_change() {
    let mut f = ready();
    f.mutate::<model::Section>("sec_api", |d| d.body = "new interface".into());
    let b = f.board();
    let stale = b.stale_approvals();
    for id in ["appr_arch_base_1", "appr_chal_base_1", "appr_arch_plan_1"] {
        assert!(
            in_approvals(&stale, id),
            "{id} should be stale; stale={:?}",
            ids(&stale)
        );
    }
    // task approvals are commit-bound and stay current
    assert!(!in_approvals(&stale, "appr_rev_1") && !in_approvals(&stale, "appr_rev_2"));
    assert!(b.approved_baseline().is_none());
    assert_eq!(b.phase(), Phase::Design);
    let (r, gaps) = b.readiness();
    let k = gap_kinds(&gaps);
    assert!(
        r == Readiness::NotReady
            && count(&k, GapKind::Design) == 1
            && count(&k, GapKind::Plan) == 1,
        "readiness {r} gaps {gaps:?}"
    );
    // the decisions view shows them as not current with a reason
    let dv = b.decisions_view();
    let d = dv
        .approvals
        .iter()
        .find(|d| d.approval_id == "appr_chal_base_1")
        .expect("decision");
    assert!(!d.current && !d.stale_reason.is_empty(), "{d:?}");
    // once the engine flips them, they are no longer listed as stale
    let stale_ids = ids(&stale);
    for id in &stale_ids {
        f.set_state(id, ApprovalState::Reopened);
    }
    assert!(f.board().stale_approvals().is_empty());
}

// ---------------------------------------------------------------- baseline / plan

#[test]
fn approved_baseline_requires_both_personas() {
    let mut f = Fx::new();
    f.crit("crit_a", true);
    f.brief();
    f.section("api");
    f.propose_baseline("base_1", 1);
    f.set_state("base_1", BaselineState::Approved); // approved without a challenger verdict
    let b = f.board();
    assert!(b.baseline_current(b.baseline_by_id("base_1").expect("base_1")));
    assert!(
        b.approved_baseline().is_none(),
        "architect-only approval must not suffice"
    );
    // the user stands in for the challenger
    f.approve(
        "appr_user",
        Kind::Baseline,
        "base_1",
        Persona::User,
        Verdict::Approve,
        "",
    );
    assert_eq!(
        f.board()
            .approved_baseline()
            .map(|x| x.rec.id.clone())
            .as_deref(),
        Some("base_1"),
        "user approval should stand in for challenger"
    );
}

#[test]
fn user_alone_approves_baseline() {
    // A single user approval satisfies both the architect and challenger slots.
    let mut f = Fx::new();
    f.crit("crit_a", true);
    f.brief();
    f.section("api");
    f.propose_baseline("base_1", 1);
    f.set_state("appr_arch_base_1", ApprovalState::Reopened);
    f.approve(
        "appr_user",
        Kind::Baseline,
        "base_1",
        Persona::User,
        Verdict::Approve,
        "",
    );
    f.set_state("base_1", BaselineState::Approved);
    assert!(f.board().approved_baseline().is_some());
}

#[test]
fn approved_baseline_challenge_is_not_approval() {
    let mut f = Fx::new();
    f.crit("crit_a", true);
    f.brief();
    f.section("api");
    f.propose_baseline("base_1", 1);
    f.approve(
        "appr_chal_x",
        Kind::Baseline,
        "base_1",
        Persona::Challenger,
        Verdict::Challenge,
        "",
    );
    f.set_state("base_1", BaselineState::Approved); // even if the state were approved
    assert!(
        f.board().approved_baseline().is_none(),
        "challenge verdict must not count"
    );
}

#[test]
fn baseline_current() {
    let mut f = ready();
    let b = f.board();
    assert!(b.baseline_current(b.baseline_by_id("base_1").expect("base_1")));
    f.set_state("crit_opt", CriterionState::Removed);
    let b = f.board();
    assert!(
        !b.baseline_current(b.baseline_by_id("base_1").expect("base_1")),
        "removing a pinned criterion makes the baseline not current"
    );
}

#[test]
fn plan_currency_and_corrective_tasks() {
    let mut f = ready();
    // a corrective task outside the plan does not un-current the plan
    f.put(
        Kind::Task,
        "task_fix",
        "fix",
        TaskState::Pending,
        model::Task {
            title: "fix".into(),
            criteria: vec!["crit_a".into()],
            corrects_finding: "find_1".into(),
            ..Default::default()
        },
    );
    let b = f.board();
    assert_eq!(
        b.approved_plan().map(|p| p.rec.id.as_str()),
        Some("plan_1"),
        "plan should stay approved with a corrective task"
    );
    // but the corrective task is unapproved: implementation phase, crit_a missing work
    assert_eq!(b.phase(), Phase::Implementation);
    want_status(&b, "crit_a", S::MissingWork);
    assert!(
        b.current_candidate().is_none(),
        "candidate lacks the corrective task"
    );
    // a plan pinning a cancelled task is not current
    f.set_state("task_2", TaskState::Cancelled);
    let b = f.board();
    assert!(!b.plan_current(b.plan_by_id("plan_1").expect("plan_1")));
}

#[test]
fn approved_plan_needs_architect() {
    let mut f = ready();
    f.set_state("appr_arch_plan_1", ApprovalState::Reopened);
    let b = f.board();
    assert!(
        b.approved_plan().is_none(),
        "plan without current architect approval"
    );
    assert_eq!(b.phase(), Phase::Planning);
}

// ---------------------------------------------------------------- task / candidate / evidence

#[test]
fn task_approved() {
    let b = ready().board();
    assert!(b.task_approved(must_task(&b, "task_1")));
    // approved state but an approval by an implementer persona does not count
    let mut f2 = ready();
    f2.mutate::<model::Approval>("appr_rev_1", |d| d.persona = Persona::Implementer);
    let b2 = f2.board();
    assert!(
        !b2.task_approved(must_task(&b2, "task_1")),
        "non-reviewer approval must not count"
    );
    // a reviewer challenge is not approval
    let mut f3 = ready();
    f3.mutate::<model::Approval>("appr_rev_1", |d| d.verdict = Verdict::Challenge);
    let b3 = f3.board();
    assert!(
        !b3.task_approved(must_task(&b3, "task_1")),
        "challenge must not count"
    );
    // the user may approve in place of the reviewer
    let mut f4 = ready();
    f4.set_state("appr_rev_1", ApprovalState::Reopened);
    let commit = f4.data::<model::Task>("task_1").candidate_commit;
    f4.approve(
        "appr_user_t1",
        Kind::Task,
        "task_1",
        Persona::User,
        Verdict::Approve,
        &commit,
    );
    let b4 = f4.board();
    assert!(
        b4.task_approved(must_task(&b4, "task_1")),
        "user approval should count"
    );
}

#[test]
fn candidate_current() {
    type Mutation = fn(&mut Fx);
    let cases: Vec<(&str, Mutation)> = vec![
        ("build failed", |f| {
            f.set_state("cand_1", CandidateState::BuildFailed)
        }),
        ("superseded", |f| {
            f.set_state("cand_1", CandidateState::Superseded)
        }),
        ("missing task", |f| {
            f.mutate::<model::Candidate>("cand_1", |d| d.tasks.truncate(1))
        }),
        ("wrong commit", |f| {
            f.mutate::<model::Candidate>("cand_1", |d| d.tasks[0].commit = "zzz".into())
        }),
        ("extra task", |f| {
            f.mutate::<model::Candidate>("cand_1", |d| {
                d.tasks.push(TaskCommit {
                    task_id: "task_9".into(),
                    rev: 1,
                    commit: "x".into(),
                })
            })
        }),
        ("dup task", |f| {
            f.mutate::<model::Candidate>("cand_1", |d| d.tasks[1] = d.tasks[0].clone())
        }),
        ("task revised", |f| {
            f.mutate_to::<model::Task>("task_2", TaskState::InReview, |d| {
                d.candidate_commit = "c2b".into()
            })
        }),
        ("rev in future", |f| {
            f.mutate::<model::Candidate>("cand_1", |d| d.tasks[0].rev = 99)
        }),
    ];
    for (name, mutate) in cases {
        let mut f = ready();
        mutate(&mut f);
        let b = f.board();
        let c = b.candidate_by_id("cand_1").expect("cand_1");
        let why = b.candidate_currency(c).err();
        assert!(
            why.is_some_and(|w| !w.is_empty()),
            "{name}: want not current"
        );
        assert!(!b.candidate_current(c), "{name}");
        assert!(
            b.current_candidate().is_none(),
            "{name}: no current candidate expected"
        );
    }
    // cancelled tasks are excluded from the required set
    let mut f = ready();
    f.task("task_c", &[], &["crit_a"]);
    f.set_state("task_c", TaskState::Cancelled);
    assert!(
        f.board().current_candidate().is_some(),
        "cancelled task must not be required"
    );
}

#[test]
fn evidence_current() {
    let mut f = ready();
    let b = f.board();
    assert!(b.evidence_current(b.evidence_by_id("evid_a1").expect("evid")));
    // commit mismatch
    f.mutate::<model::Evidence>("evid_a1", |d| d.candidate_commit = "other".into());
    let b = f.board();
    assert!(
        !b.evidence_current(b.evidence_by_id("evid_a1").expect("evid")),
        "commit mismatch must be stale"
    );
}

// ---------------------------------------------------------------- acceptance statuses

#[test]
fn acceptance_blocked() {
    let mut f = ready();
    f.mutate_to::<model::Task>("task_2", TaskState::Blocked, |d| {
        d.blocker = "needs API key".into()
    });
    let b = f.board();
    let cs = want_status(&b, "crit_b", S::Blocked);
    assert!(
        cs.reason.contains("needs API key"),
        "reason {:?}",
        cs.reason
    );
    assert!(
        cs.reason
            .starts_with("Task task_2 (\"Title task_2\") is blocked"),
        "{}",
        cs.reason
    );
    // task_2 is no longer approved, so cand_1 no longer integrates approved work
    want_status(&b, "crit_a", S::MissingWork);

    let mut f = ready();
    f.set_state("task_1", TaskState::Escalated);
    let b = f.board();
    want_status(&b, "crit_a", S::Blocked);
    want_status(&b, "crit_opt", S::Blocked);

    // a question naming a linked task blocks the criterion
    let mut f = ready();
    f.question("q_1", &["task_2"]);
    let b = f.board();
    want_status(&b, "crit_b", S::Blocked);
    want_status(&b, "crit_a", S::Satisfied);
    // a question naming the criterion blocks it
    let mut f = ready();
    f.question("q_2", &["crit_a"]);
    want_status(&f.board(), "crit_a", S::Blocked);
    // a question whose subject is the criterion blocks it
    let mut f = ready();
    f.question("q_s", &["task_zz"]);
    f.mutate::<model::Question>("q_s", |d| d.subject_id = "crit_a".into());
    want_status(&f.board(), "crit_a", S::Blocked);
    // an objective-wide question does not flip criteria, but is a readiness gap
    let mut f = ready();
    f.question("q_3", &[]);
    let b = f.board();
    want_status(&b, "crit_a", S::Satisfied);
    let (r, gaps) = b.readiness();
    assert!(
        r == Readiness::NotReady && count(&gap_kinds(&gaps), GapKind::Question) == 1,
        "{r} {gaps:?}"
    );
    // a ticket that blocks nothing is neither a readiness gap nor
    // waiting input
    let mut f = ready();
    f.question("q_n", &[]);
    f.mutate::<model::Question>("q_n", |d| {
        d.ticket = Some(accord_core::record::Ticket {
            blocks: accord_core::record::TicketBlocks::Nothing,
            ..Default::default()
        })
    });
    let b = f.board();
    let (r, gaps) = b.readiness();
    assert!(r == Readiness::Ready && gaps.is_empty(), "{r} {gaps:?}");
    assert!(accord_board::blocks_nothing(b.open_questions()[0]));
    // answered questions don't block
    let mut f = ready();
    f.question("q_4", &["task_2"]);
    f.set_state("q_4", QuestionState::Answered);
    want_status(&f.board(), "crit_b", S::Satisfied);
}

#[test]
fn acceptance_missing_work() {
    // no linked task
    let mut f = ready();
    f.crit("crit_new", true);
    let cs = want_status(&f.board(), "crit_new", S::MissingWork);
    assert!(cs.task_ids.is_empty());
    // linked task not approved
    let mut f = ready();
    f.set_state("task_2", TaskState::Implementing);
    want_status(&f.board(), "crit_b", S::MissingWork);
    // no built candidate
    let mut f = ready();
    f.set_state("cand_1", CandidateState::BuildFailed);
    let b = f.board();
    want_status(&b, "crit_a", S::MissingWork);
    assert_eq!(b.phase(), Phase::Integration);
}

#[test]
fn acceptance_failed_newest_wins() {
    let mut f = ready();
    f.evidence("evid_a2", "crit_a", "cand_1", FAIL);
    let cs = want_status(&f.board(), "crit_a", S::Failed);
    assert_eq!(cs.evidence_id.as_deref(), Some("evid_a2"));
    // a newer pass after the fail -> satisfied
    f.evidence("evid_a3", "crit_a", "cand_1", PASS);
    want_status(&f.board(), "crit_a", S::Satisfied);
}

#[test]
fn acceptance_newest_tie_break_by_id() {
    let mut f = ready();
    f.evidence("evid_z", "crit_a", "cand_1", FAIL);
    f.evidence("evid_y", "crit_a", "cand_1", PASS);
    let at = f.rec("evid_z").created_at;
    f.rec("evid_y").created_at = at;
    let cs = want_status(&f.board(), "crit_a", S::Failed);
    assert_eq!(
        cs.evidence_id.as_deref(),
        Some("evid_z"),
        "tie must break by highest ID"
    );
}

#[test]
fn failing_evidence_beats_approvals() {
    let mut f = ready();
    f.evidence("evid_b2", "crit_b", "cand_1", FAIL);
    // every possible agreement: the user approves the candidate and the tasks again
    f.approve(
        "appr_user_cand",
        Kind::Candidate,
        "cand_1",
        Persona::User,
        Verdict::Approve,
        "c-int-1",
    );
    f.approve(
        "appr_user_t2",
        Kind::Task,
        "task_2",
        Persona::User,
        Verdict::Approve,
        "c2",
    );
    let b = f.board();
    want_status(&b, "crit_b", S::Failed);
    let (r, gaps) = b.readiness();
    assert_eq!(r, Readiness::NotReady);
    let g = &gaps[0];
    assert!(
        g.kind == GapKind::Criterion
            && g.record_id.as_deref() == Some("crit_b")
            && g.exceptable
            && g.exception_id.is_none(),
        "gap {g:?}"
    );
    assert_eq!(b.phase(), Phase::Verification);
    let next = b.overview().next;
    assert!(next.contains("crit_b"), "next {next:?}");
}

#[test]
fn stale_evidence_after_criterion_revision() {
    let mut f = ready();
    f.mutate::<model::Criterion>("crit_a", |d| {
        d.text = "export must also include headers".into()
    });
    let b = f.board();
    let cs = want_status(&b, "crit_a", S::StaleEvidence);
    assert_eq!(cs.rev, 2);
    want_status(&b, "crit_b", S::Satisfied);
    assert!(
        !b.evidence_current(b.evidence_by_id("evid_a1").expect("evid")),
        "evidence must be stale"
    );
    let (r, gaps) = b.readiness();
    let k = gap_kinds(&gaps);
    assert!(
        r == Readiness::NotReady
            && count(&k, GapKind::Criterion) == 1
            && count(&k, GapKind::Design) == 1,
        "{r} {gaps:?}"
    );
    // new evidence on the new rev restores satisfaction
    f.evidence("evid_a2", "crit_a", "cand_1", PASS);
    want_status(&f.board(), "crit_a", S::Satisfied);
}

#[test]
fn publishes_observed_verification_facts_for_current_revisions() {
    let mut f = ready();
    f.evidence("evid_opt", "crit_opt", "cand_1", FAIL);
    f.mutate::<model::Evidence>("evid_opt", |e| {
        e.command = Some("export --check".into());
        e.exit_code = Some(2);
    });
    let published = |f: &Fx| {
        let b = f.board();
        let verify = b.plan().unwrap().phase_by_id("verify").unwrap();
        b.phase_published(verify)["criteria"].clone()
    };
    let criteria = published(&f);
    assert_eq!(
        criteria["crit_opt"],
        json!({"command":"export --check","exit_code":2,"result":"fail"})
    );
    assert_eq!(
        criteria["crit_a"],
        json!({"command":null,"exit_code":null,"result":"pass"})
    );

    f.mutate::<model::Criterion>("crit_opt", |d| d.text.push_str(" with headers"));
    f.propose_baseline("base_2", 2);
    f.approve_baseline("base_2");
    f.plan("plan_2", 2, "base_2", &["task_1", "task_2"]);
    // Existing tasks already have approved commits.
    f.approve_plan("plan_2", &[]);
    f.recs.remove("published_verify");
    f.complete_verification();
    let criteria = published(&f);
    assert!(criteria.get("crit_a").is_some(), "{criteria}");
    assert!(criteria.get("crit_opt").is_none(), "{criteria}");
}

#[test]
fn stale_evidence_after_new_candidate() {
    let mut f = ready();
    f.set_state("cand_1", CandidateState::Superseded);
    f.candidate("cand_2", "c-int-2", &["task_1", "task_2"]);
    let b = f.board();
    assert_eq!(
        b.current_candidate().map(|c| c.rec.id.as_str()),
        Some("cand_2")
    );
    want_status(&b, "crit_a", S::StaleEvidence);
    want_status(&b, "crit_b", S::StaleEvidence);
    want_status(&b, "crit_opt", S::MissingEvidence);
    assert_eq!(b.phase(), Phase::Verification);
    // failing evidence on the OLD candidate is irrelevant once stale; a pass on the new one satisfies
    f.evidence("evid_a_old_fail", "crit_a", "cand_1", FAIL);
    f.evidence("evid_a_new", "crit_a", "cand_2", PASS);
    want_status(&f.board(), "crit_a", S::Satisfied);
}

#[test]
fn acceptance_priority_order() {
    // the enum order is the priority order
    assert!(S::ALL.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(
        S::ALL.map(S::as_str),
        [
            "blocked",
            "failed",
            "missing_work",
            "stale_evidence",
            "missing_evidence",
            "satisfied"
        ]
    );

    // blocked beats failed
    let mut f = ready();
    f.evidence("evid_a2", "crit_a", "cand_1", FAIL);
    f.set_state("task_1", TaskState::Blocked);
    want_status(&f.board(), "crit_a", S::Blocked);
    // failed beats missing_work: cand_1 is no longer current (task_1 is being
    // re-implemented) but it is still the newest built candidate and its
    // newest evidence fails, so the failure stays visible while the work is
    // pending.
    let mut f = ready();
    f.evidence("evid_a2", "crit_a", "cand_1", FAIL);
    f.set_state("task_1", TaskState::Implementing);
    let b = f.board();
    assert!(b.current_candidate().is_none());
    let cs = want_status(&b, "crit_a", S::Failed);
    assert!(
        cs.evidence_id.as_deref() == Some("evid_a2")
            && cs.reason.contains("cand_1")
            && !cs.reason.contains("Corrective task"),
        "{cs:?}"
    );
    assert_eq!(
        cs.reason,
        "The check failed on candidate cand_1/c-int-1 per evidence evid_a2: details of evid_a2."
    );
    // ... but a newer pass on that candidate does not turn into satisfied
    // while the work is unapproved: it is missing_work again.
    f.evidence("evid_a3", "crit_a", "cand_1", PASS);
    want_status(&f.board(), "crit_a", S::MissingWork);
    // a pending corrective task is named in the reason; it outranks missing_work
    let mut f = ready();
    f.evidence("evid_a2", "crit_a", "cand_1", FAIL);
    f.task("task_fix", &[], &["crit_a"]);
    f.mutate_to::<model::Task>("task_fix", TaskState::Implementing, |d| {
        d.corrects_finding = "find_1".into()
    });
    let cs = want_status(&f.board(), "crit_a", S::Failed);
    assert!(
        cs.reason
            .contains("Corrective task task_fix is in progress"),
        "reason {:?}",
        cs.reason
    );
    // once a newer candidate is recorded (cand_1 superseded), the old failure
    // is only stale history
    f.set_state("cand_1", CandidateState::Superseded);
    f.candidate("cand_2", "c-int-2", &["task_1", "task_2"]);
    want_status(&f.board(), "crit_a", S::MissingWork); // task_fix not approved / not included
    // build_failed newest candidate: no built candidate, missing_work
    let mut f = ready();
    f.evidence("evid_a2", "crit_a", "cand_1", FAIL);
    f.set_state("cand_1", CandidateState::BuildFailed);
    want_status(&f.board(), "crit_a", S::MissingWork);
    // failed beats stale (stale older evidence + current fail)
    let mut f = ready();
    f.set_state("cand_1", CandidateState::Superseded);
    f.candidate("cand_2", "c-int-2", &["task_1", "task_2"]);
    f.evidence("evid_a2", "crit_a", "cand_2", FAIL);
    want_status(&f.board(), "crit_a", S::Failed);
    // stale beats missing evidence: covered by the existence of any evidence
    let mut f = ready();
    f.set_state("cand_1", CandidateState::Superseded);
    f.candidate("cand_2", "c-int-2", &["task_1", "task_2"]);
    let b = f.board();
    want_status(&b, "crit_a", S::StaleEvidence);
    want_status(&b, "crit_opt", S::MissingEvidence);
}

#[test]
fn failed_on_stale_criterion_rev_is_not_failed() {
    // The failed rule only considers evidence for the CURRENT criterion rev.
    let mut f = ready();
    f.evidence("evid_a2", "crit_a", "cand_1", FAIL);
    f.mutate::<model::Criterion>("crit_a", |d| d.text = "v2".into());
    want_status(&f.board(), "crit_a", S::StaleEvidence);
}

#[test]
fn non_required_and_removed_criteria() {
    let mut f = ready();
    f.evidence("evid_opt", "crit_opt", "cand_1", FAIL);
    let b = f.board();
    want_status(&b, "crit_opt", S::Failed);
    let (r, gaps) = b.readiness();
    assert_eq!(
        r,
        Readiness::Ready,
        "optional failure must not block: {gaps:?}"
    );
    // removed criteria disappear from acceptance
    f.set_state("crit_opt", CriterionState::Removed);
    let b = f.board();
    assert_eq!(b.acceptance().len(), 2);
    assert!(
        b.criterion_acceptance("crit_opt").is_none(),
        "removed criterion evaluated"
    );
}

// ---------------------------------------------------------------- exceptions / readiness

#[test]
fn exception_covers_criterion_gap() {
    let mut f = ready();
    f.evidence("evid_b2", "crit_b", "cand_1", FAIL);
    f.exception("exc_1", &["crit_b"], &[]);
    let b = f.board();
    let cs = want_status(&b, "crit_b", S::Failed); // still reported failed
    assert!(
        cs.excepted && cs.exception_id.as_deref() == Some("exc_1"),
        "{cs:?}"
    );
    let (r, gaps) = b.readiness();
    assert!(
        r == Readiness::ReadyWithExceptions
            && gaps.len() == 1
            && gaps[0].exception_id.as_deref() == Some("exc_1"),
        "{r} {gaps:?}"
    );
    assert_eq!(b.phase(), Phase::Done);
    // revoked -> not ready again
    f.set_state("exc_1", ExceptionState::Revoked);
    assert_eq!(f.board().readiness().0, Readiness::NotReady);
}

#[test]
fn exception_covers_blocking_finding() {
    let mut f = ready();
    f.finding(
        "find_1",
        Severity::Blocking,
        FindingState::Routed,
        &["crit_a"],
    );
    f.finding("find_nb", Severity::NonBlocking, FindingState::Open, &[]);
    f.finding("find_done", Severity::Blocking, FindingState::Resolved, &[]);
    let b = f.board();
    assert_eq!(b.blocking_findings().len(), 1);
    assert_eq!(
        b.readiness().0,
        Readiness::NotReady,
        "blocking finding must block"
    );
    f.exception("exc_f", &[], &["find_1"]);
    assert_eq!(f.board().readiness().0, Readiness::ReadyWithExceptions);
}

#[test]
fn exception_cannot_cover_structural_gaps() {
    // unreviewed implementation
    let mut f = ready();
    f.set_state("task_2", TaskState::InReview);
    f.exception("exc_1", &["crit_a", "crit_b", "crit_opt"], &[]);
    let (r, gaps) = f.board().readiness();
    let k = gap_kinds(&gaps);
    assert!(
        r == Readiness::NotReady
            && count(&k, GapKind::Task) == 1
            && count(&k, GapKind::Candidate) == 1,
        "{r} {gaps:?}"
    );
    assert!(
        gaps.iter()
            .all(|g| g.kind != GapKind::Task || !g.exceptable),
        "task gap must not be exceptable"
    );
    // open question
    let mut f = ready();
    f.question("q_1", &["crit_b"]);
    f.exception("exc_1", &["crit_b"], &[]);
    assert_eq!(
        f.board().readiness().0,
        Readiness::NotReady,
        "question gap excepted"
    );
    // no approved design
    let mut f = ready();
    f.set_state("base_1", BaselineState::Superseded);
    f.exception("exc_1", &["crit_a", "crit_b"], &[]);
    assert_eq!(
        f.board().readiness().0,
        Readiness::NotReady,
        "design gap excepted"
    );
}

#[test]
fn readiness_enumerates_gaps() {
    let mut f = Fx::new();
    f.crit("crit_a", true);
    f.crit("crit_opt", false);
    let (r, gaps) = f.board().readiness();
    let k = gap_kinds(&gaps);
    assert!(
        r == Readiness::NotReady
            && count(&k, GapKind::Design) == 1
            && count(&k, GapKind::Plan) == 1
            && count(&k, GapKind::Candidate) == 1
            && count(&k, GapKind::Criterion) == 1,
        "{r} {gaps:?}"
    );
    assert!(gaps.iter().all(|g| !g.message.is_empty()), "empty message");
    assert!(GapKind::Criterion.exceptable() && GapKind::Finding.exceptable());
    assert!(!GapKind::Design.exceptable() && !GapKind::Question.exceptable());
}

// ---------------------------------------------------------------- phase

#[test]
fn phase_at_every_stage() {
    let mut f = Fx::new();
    f.crit("crit_a", true);
    let want = |f: &Fx, p: Phase| assert_eq!(f.board().phase(), p);
    want(&f, Phase::Research);
    f.brief();
    want(&f, Phase::Design);
    f.section("api");
    f.propose_baseline("base_1", 1);
    want(&f, Phase::Design);
    f.approve_baseline("base_1");
    want(&f, Phase::Planning);
    f.task("task_1", &[], &["crit_a"]);
    f.plan("plan_1", 1, "base_1", &["task_1"]);
    want(&f, Phase::Planning);
    f.approve_plan("plan_1", &["task_1"]);
    want(&f, Phase::Implementation);
    f.submit("task_1", "c1");
    want(&f, Phase::Implementation);
    f.review("task_1", "appr_rev_1");
    want(&f, Phase::Integration);
    f.candidate("cand_1", "ci1", &["task_1"]);
    want(&f, Phase::Verification);
    f.evidence("evid_1", "crit_a", "cand_1", PASS);
    want(&f, Phase::Verification);
    f.complete_verification();
    want(&f, Phase::Done);
    // an assumption finding invalidates the brief -> research again
    f.set_state("brief_1", "invalidated");
    want(&f, Phase::Research);
}

// ---------------------------------------------------------------- blocking helpers

#[test]
fn blocking_helpers() {
    let mut f = ready();
    f.question("q_task", &["task_2"]);
    f.question("q_crit", &["crit_a"]);
    let b = f.board();
    assert!(b.open_questions().len() == 2 && !b.objective_wide_question_open());
    // task_1 serves crit_a
    assert!(b.task_blocked_by_question("task_2") && b.task_blocked_by_question("task_1"));
    f.set_state("q_crit", QuestionState::Answered);
    assert!(
        !f.board().task_blocked_by_question("task_1"),
        "answered question"
    );
    f.question("q_all", &[]);
    assert!(f.board().objective_wide_question_open());
    for st in [
        FindingState::Accepted,
        FindingState::Dismissed,
        FindingState::Resolved,
    ] {
        f.finding(&format!("find_{st}"), Severity::Blocking, st, &[]);
    }
    f.finding("find_open", Severity::Blocking, FindingState::Open, &[]);
    let b = f.board();
    let bf = b.blocking_findings();
    assert!(bf.len() == 1 && bf[0].rec.id == "find_open", "{bf:?}");
}

// ---------------------------------------------------------------- views

fn all_boards() -> Vec<(&'static str, Board)> {
    let mut f = ready();
    f.evidence("evid_b2", "crit_b", "cand_1", FAIL);
    f.question("q_1", &["task_2"]);
    f.finding(
        "find_1",
        Severity::Blocking,
        FindingState::Routed,
        &["crit_b"],
    );
    f.exception("exc_1", &["crit_opt"], &[]);
    f.set_state("q_1", QuestionState::Answered);
    f.mutate::<model::Question>("q_1", |d| {
        d.answer = Some(Answer {
            option_key: "b".into(),
            text: String::new(),
            ..Default::default()
        })
    });
    f.question("q_2", &[]);
    f.jobs.push(job(
        "job_q",
        JobKind::Implement,
        "task_2",
        0,
        "",
        JobState::Queued,
        0,
        3,
    ));
    vec![
        ("ready", ready().board()),
        ("empty", Fx::new().board()),
        ("busy", f.board()),
    ]
}

fn busy() -> Board {
    all_boards()
        .into_iter()
        .find(|(n, _)| *n == "busy")
        .map(|(_, b)| b)
        .expect("busy")
}

#[test]
fn paused_overview_says_who_paused() {
    let paused = |reason: &str| {
        let mut s = ready().state();
        s.objective.state = "paused".into();
        s.objective.data["status_reason"] = json!(reason);
        Board::load(s).expect("load").overview().next
    };
    for by_user in ["", accord_board::PAUSED_BY_USER] {
        assert_eq!(
            paused(by_user),
            "Paused by you; resume the objective to continue."
        );
    }
    // Accord pauses an objective whose repository lost its trust grant: the
    // user did nothing, so the sentence carries the reason instead.
    assert_eq!(
        paused("/work/app is not a trusted repository."),
        "Paused: /work/app is not a trusted repository. Resume the objective to continue."
    );
}

#[test]
fn views_marshal() {
    for (bname, b) in all_boards() {
        for &name in ViewName::ALL {
            let mut v = b.view(name).to_value().expect("encode");
            assert_eq!(v["view"], name.as_str(), "{bname}/{name}");
            // These legacy tasks have no diff tied to their base and head.
            // Unknown files must remain distinct from a confirmed empty diff.
            if name == ViewName::Overview
                && let Some(tasks) = v
                    .pointer_mut("/published/implement/tasks")
                    .and_then(|tasks| tasks.as_object_mut())
            {
                for task in tasks.values_mut() {
                    assert_eq!(
                        task.as_object_mut().unwrap().remove("files"),
                        Some(serde_json::Value::Null)
                    );
                }
            }
            // The two optional command observations can also publish null.
            if name == ViewName::Overview
                && let Some(criteria) = v
                    .pointer_mut("/published/verify/criteria")
                    .and_then(|c| c.as_object_mut())
            {
                for evidence in criteria.values_mut() {
                    evidence.as_object_mut().unwrap().retain(|key, value| {
                        !(matches!(key.as_str(), "command" | "exit_code") && value.is_null())
                    });
                }
            }
            let raw = v.to_string();
            assert!(!raw.contains("null"), "{bname}/{name} contains null: {raw}");
            let via_name = b.view_named(name.as_str()).expect("view_named");
            assert_eq!(via_name, b.view(name));
        }
    }
    let err = ready()
        .board()
        .view_named("nope")
        .expect_err("unknown view");
    assert_eq!(err.code, Code::Invalid, "{err}");
}

#[test]
fn views_field_names() {
    // The JSON field names other components read.
    let b = busy();
    let ov = b.view(ViewName::Overview).to_value().expect("encode");
    for k in [
        "view",
        "objective_id",
        "rev",
        "title",
        "phase",
        "stored_phase",
        "state",
        "readiness",
        "criteria_by_status",
        "required_criteria",
        "open_questions",
        "blocking_findings",
        "jobs",
        "budget",
        "gaps",
        "next",
        "cursor",
    ] {
        assert!(ov.get(k).is_some(), "overview.{k}");
    }
    assert_eq!(ov["criteria_by_status"]["failed"], 1);
    assert_eq!(ov["criteria_by_status"]["blocked"], 0);
    assert_eq!(ov["budget"]["max_attempts"], 120);
    let gap_kinds: Vec<&str> = ov["gaps"]
        .as_array()
        .expect("gaps")
        .iter()
        .filter_map(|g| g["kind"].as_str())
        .collect();
    assert_eq!(gap_kinds, ["question", "criterion", "finding"]);
    assert_eq!(ov["gaps"][1]["record_id"], "crit_b");
    assert_eq!(ov["gaps"][1]["exceptable"], true);
    assert!(ov["gaps"][0].get("exception_id").is_none());
    let av = b.view(ViewName::Acceptance).to_value().expect("encode");
    assert_eq!(av["current_candidate_id"], "cand_1");
    let crit_b = &av["criteria"][1];
    assert_eq!(crit_b["criterion_id"], "crit_b");
    assert_eq!(crit_b["status"], "failed");
    assert_eq!(crit_b["evidence_id"], "evid_b2");
    assert_eq!(crit_b["evidence"]["id"], "evid_b2");
    assert_eq!(crit_b["evidence"]["at"], "2026-01-01T00:00:30Z");
    assert_eq!(crit_b["evidence_count"], 2);
    let wv = b.view(ViewName::Work).to_value().expect("encode");
    assert_eq!(wv["tasks"][0]["jobs"][0]["attempt_list"][0]["id"], "att_1");
    assert_eq!(wv["tasks"][0]["jobs"][0]["attempts"], "1/3");
    assert_eq!(wv["candidates"][0]["current"], true);
    let fv = b.view(ViewName::Findings).to_value().expect("encode");
    assert_eq!(fv["blocking_open"], 1);
    let dv = b.view(ViewName::Design).to_value().expect("encode");
    assert_eq!(dv["has_approved_current_design"], true);
    assert_eq!(dv["approved_baseline_id"], "base_1");
}

#[test]
fn overview_view() {
    let b = busy();
    let v = b.overview();
    assert!(
        v.title == "Add export" && v.cursor == 42 && v.readiness == Readiness::NotReady,
        "{v:?}"
    );
    assert!(
        v.criteria_by_status[&S::Failed] == 1
            && v.criteria_by_status[&S::Satisfied] == 1
            && v.required_criteria == 2,
        "counts {:?}",
        v.criteria_by_status
    );
    assert_eq!(v.criteria_by_status.len(), 6);
    assert!(
        v.open_questions.len() == 1
            && v.open_questions[0].blocked_work[0] == "whole objective"
            && v.open_questions[0].options.len() == 2,
        "questions {:?}",
        v.open_questions
    );
    assert_eq!(v.blocking_findings.len(), 1);
    assert_eq!(v.jobs.len(), 2, "jobs {:?}", v.jobs);
    assert!(
        v.budget.attempts == 3 && v.budget.cost_usd == 2.0 && v.budget.max_attempts == 120,
        "budget {:?}",
        v.budget
    );
    assert!(v.next.contains("q_2"), "next {:?}", v.next);
    // job persona/provider resolved through the assignment
    let mut rb = ready();
    rb.jobs[0].state = JobState::Running;
    let ov = rb.board().overview();
    let j = ov.jobs.iter().find(|j| j.id == "job_1").expect("job_1");
    assert!(
        j.provider == "claude" && j.persona == Persona::Implementer,
        "job {j:?}"
    );
}

#[test]
fn decisions_view_preserves_dissent() {
    let mut f = Fx::new();
    f.crit("crit_a", true);
    f.brief();
    f.section("api");
    f.propose_baseline("base_1", 1);
    f.approve(
        "appr_chal_1",
        Kind::Baseline,
        "base_1",
        Persona::Challenger,
        Verdict::Challenge,
        "",
    );
    f.mutate::<model::Approval>("appr_chal_1", |d| {
        d.rationale = "no error handling for partial writes".into();
        d.conditions = vec!["define retry semantics".into()];
    });
    f.set_state("base_1", BaselineState::Challenged);
    f.mutate::<model::Section>("sec_api", |d| d.body = "now with retries".into());
    f.set_state("base_1", BaselineState::Superseded);
    f.propose_baseline("base_2", 2);
    f.approve_baseline("base_2");
    let b = f.board();
    assert_eq!(
        b.approved_baseline().map(|x| x.rec.id.as_str()),
        Some("base_2")
    );
    let dv = b.decisions_view();
    assert_eq!(dv.challenges, 1);
    let d = dv
        .approvals
        .iter()
        .find(|d| d.approval_id == "appr_chal_1")
        .expect("challenge missing from decisions");
    assert!(
        d.verdict == Verdict::Challenge
            && d.rationale == "no error handling for partial writes"
            && d.conditions.len() == 1
            && !d.current
            && d.target == Ref::new("base_1", 1)
            && d.persona == Persona::Challenger
            && d.provider == "codex",
        "dissent {d:?}"
    );
    assert_eq!(d.target_title, "design baseline round 1");
    // the design view keeps the history with verdicts per baseline
    let dsv = b.design_view();
    assert!(
        dsv.baselines.len() == 2
            && dsv.baselines[0].id == "base_1"
            && dsv.baselines[0].round == "1/4"
            && dsv.baselines[0].verdicts.len() == 2
            && dsv.baselines[1].approved
            && dsv.has_approved_design,
        "design {:?}",
        dsv.baselines
    );
    assert!(dsv.sections[0].body == "now with retries" && dsv.brief.is_some());
}

#[test]
fn work_findings_acceptance_views() {
    let b = busy();
    let wv = b.work_view();
    let plan = wv.plan.as_ref().expect("plan");
    assert!(
        plan.approved
            && plan.round == "1/3"
            && wv.tasks.len() == 2
            && wv.current_candidate_id == "cand_1",
        "work {wv:?}"
    );
    let t1 = &wv.tasks[0];
    assert!(
        t1.implementer
            .as_ref()
            .is_some_and(|w| w.provider == "claude")
            && t1.reviewer.as_ref().is_some_and(|w| w.provider == "codex")
            && t1.review_cycles == "0/4"
            && t1.approved
            && t1.jobs.len() == 1
            && t1.jobs[0].attempt_list.len() == 1,
        "task {t1:?}"
    );
    assert!(
        wv.other_jobs.len() == 1 && wv.other_jobs[0].job.id == "job_2",
        "other jobs {:?}",
        wv.other_jobs
    );
    let fv = b.findings_view();
    assert!(
        fv.blocking == 1 && fv.groups.len() == 1 && fv.groups[0].state == FindingState::Routed,
        "findings {fv:?}"
    );
    let av = b.acceptance_view();
    assert!(
        av.readiness == Readiness::NotReady
            && av.criteria.len() == 3
            && av.candidate_id == "cand_1",
        "acceptance {av:?}"
    );
    for c in &av.criteria {
        match c.status.criterion_id.as_str() {
            "crit_b" => assert!(
                c.status.status == S::Failed
                    && c.evidence
                        .as_ref()
                        .is_some_and(|e| e.id == "evid_b2" && e.current)
                    && c.evidence_count == 2,
                "crit_b {c:?}"
            ),
            "crit_opt" => assert!(
                c.status.excepted && c.status.exception_id.as_deref() == Some("exc_1"),
                "crit_opt {c:?}"
            ),
            _ => {}
        }
    }
    // stale evidence is shown with current=false
    let mut f = ready();
    f.mutate::<model::Criterion>("crit_a", |d| d.text = "v2".into());
    let av = f.board().acceptance_view();
    let c = av
        .criteria
        .iter()
        .find(|c| c.status.criterion_id == "crit_a")
        .expect("crit_a");
    assert!(
        c.evidence.as_ref().is_some_and(|e| !e.current),
        "stale {c:?}"
    );
    // a failed verdict during corrective work rests on non-current evidence
    let mut f = ready();
    f.evidence("evid_a2", "crit_a", "cand_1", FAIL);
    f.set_state("task_1", TaskState::Implementing);
    let av = f.board().acceptance_view();
    let c = &av.criteria[0];
    assert!(
        c.status.status == S::Failed
            && c.evidence
                .as_ref()
                .is_some_and(|e| e.id == "evid_a2" && !e.current),
        "corrective {c:?}"
    );
    // the decisions view lists the answered question with its label
    let dv = b.decisions_view();
    assert!(
        dv.answered_questions.len() == 1
            && dv.answered_questions[0].answered_label == "Option B"
            && dv.exceptions.len() == 1,
        "decisions {dv:?}"
    );
}

#[test]
fn concurrent_reads() {
    let b = busy();
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                for &n in ViewName::ALL {
                    b.view(n).to_value().expect("encode");
                }
                b.readiness();
                b.stale_approvals();
            });
        }
    });
}

/// The overview's `plan_decisions` lists plan selections only; rulings
/// (decisions with another subject) belong to the decisions view.
#[test]
fn overview_plan_decisions_lists_plan_selections_only() {
    let mut f = ready();
    f.put(
        Kind::Decision,
        "dec_plan",
        "plan",
        "recorded",
        model::Decision {
            subject: "plan".into(),
            plan: "full".into(),
            difficulty: "medium".into(),
            ..Default::default()
        },
    );
    f.put(
        Kind::Decision,
        "dec_ruling",
        "ruling",
        "recorded",
        model::Decision {
            subject: "ruling".into(),
            rationale: "side with the reviewer".into(),
            ..Default::default()
        },
    );
    let ov = f.board().overview();
    let ids: Vec<&str> = ov.plan_decisions.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, vec!["dec_plan"]);
}

#[test]
fn stored_context_cannot_hide_or_answer_distinct_decisions() {
    let mut f = Fx::new();
    for id in [
        "approval_a",
        "approval_b",
        "ordinary",
        "duplicate",
        "other_options",
        "other_context",
    ] {
        f.question(id, &[]);
        f.rec(id).data["title"] = json!("Which separator?");
    }
    for id in ["approval_a", "approval_b"] {
        let question = &mut f.rec(id).data;
        question["escalation"] = json!("phase_approval");
        question["subject_id"] = json!(id);
    }
    f.rec("other_context").data["context"] = json!("For the audit log");
    f.rec("other_options").data["options"][0]["consequences"] = json!("does something else");
    for (target, merges) in [
        ("approval_a", vec!["approval_b", "ordinary"]),
        (
            "ordinary",
            vec!["approval_b", "duplicate", "other_options", "other_context"],
        ),
    ] {
        f.put(
            Kind::ManagerNote,
            &format!("note_{target}"),
            "",
            "recorded",
            json!({"kind":"context", "target":target, "merges":merges}),
        );
    }
    let b = f.board();
    assert!(!b.can_merge_questions("approval_a", "approval_b"));
    assert!(b.merged_open("approval_a").is_empty());
    let inbox = b.inbox();
    assert_eq!(inbox.len(), 5);
    for (q, item) in inbox {
        if q.rec.id == "ordinary" {
            assert_eq!(item.merged, ["duplicate"]);
        } else {
            assert!(item.merged.is_empty());
        }
    }
    let propagated = b.merged_open("ordinary");
    assert_eq!(propagated.len(), 1);
    assert_eq!(propagated[0].rec.id, "duplicate");
}

#[test]
fn context_replacements_keep_open_duplicates_reachable() {
    let mut f = Fx::new();
    for id in ["a", "b", "c"] {
        f.question(id, &[]);
        f.rec(id).data["title"] = json!("Which separator?");
    }
    let note = |f: &mut Fx, id, target, merges: &[&str]| {
        f.put(
            Kind::ManagerNote,
            id,
            "",
            "recorded",
            json!({"kind":"context","target":target,"merges":merges}),
        );
    };
    note(&mut f, "n1", "a", &["b"]);
    note(&mut f, "n2", "b", &["c"]);
    let board = f.board();
    assert!(board.merge_would_cycle("c", &["a".into()]));
    note(&mut f, "legacy_cycle", "c", &["a"]);
    let board = f.board();
    assert_eq!(board.inbox().len(), 1);
    assert_eq!(board.inbox()[0].1.merged, ["b", "c"]);
    assert_eq!(board.merged_open("a").len(), 2);
    note(&mut f, "n4", "a", &["c", "c"]);
    assert_eq!(f.board().merged_into("c").as_deref(), Some("a"));
    note(&mut f, "n5", "a", &[]);
    assert_eq!(f.board().inbox().len(), 3);
    note(&mut f, "n6", "b", &["c"]);
    f.rec("b").state = "answered".into();
    assert_eq!(f.board().inbox().len(), 2);
    f.rec("b").state = "open".into();
    assert_eq!(f.board().merged_into("c").as_deref(), Some("b"));
}
