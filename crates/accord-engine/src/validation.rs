//! Payload validation and the gate rules of every op (ARCHITECTURE.md,
//! "Gate rules").
//!
//! These functions are pure (or, for `objective.create`, only inspect the
//! repository): they look at a [`Board`], the target record and the decoded
//! payload and either reject the change with the right error code or return
//! what the applier (`report::ops`) must write. Who may act is decided by
//! [`crate::permission`]; this module decides whether the change is
//! well-formed and allowed *now*.
//!
//! Rules new in the Rust port:
//!
//! * `task.submit` / `candidate.record` take the commit, base and branch
//!   from the [`accord_core::WorkspaceInspector`] when one is configured;
//!   worker-supplied values are ignored. A submission whose observed HEAD
//!   equals its base is rejected (nothing was committed).
//! * An `approve` from an attempt that also opened a blocking finding (in
//!   the same report or an earlier report of the same attempt) is
//!   downgraded to a `challenge`, with a note in the rationale: agreement
//!   never overrides a failing check.
//! * `verify.complete` is accepted only when the attempt recorded evidence
//!   for every required active criterion that lacks current evidence, or
//!   explains each uncovered one with a finding or question naming it (an
//!   objective-wide question explains all of them).
//! * A verify attempt's evidence, `verify.complete` and findings bind to the
//!   integrated candidate named by the job, even if corrective work has
//!   changed the live task set.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::process::Command;

use accord_board::Board;
use accord_core::config::{Config, ConfigOverrides};
use accord_core::ops::{
    ApprovalSubmit, BaselinePropose, CandidateRecord, EvidenceRecord, FindingOpen, ObjectiveCreate,
    ObjectiveUpdate, OutputSubmit, PlanPropose, PlanTask, QuestionAsk, SectionPut, TaskSubmit,
};
use accord_core::record::{
    Answer, ArtifactRef, Baseline, BaselineState, Brief, Candidate, CandidateState, CheckResult,
    Criterion, CriterionState, Escalation, Evidence, Exception, Finding, FindingState, Kind,
    ObjectiveState, Output, OutputState, Plan, PlanState, Question, QuestionOption, QuestionState,
    Severity, Task, TaskCommit, TaskState, Verdict,
};
use accord_core::{Error, JobState, ObservedCommit, Persona, Ref, Result};

use crate::permission;

/// Whether `s` is empty after trimming.
pub(crate) fn blank(s: &str) -> bool {
    s.trim().is_empty()
}

/// The suffix of task keys recreated under a taken key (`"<key>~r<round>"`).
pub(crate) const RESERVED_KEY_SEP: &str = "~r";

// ---------------------------------------------------------------- objective

/// `criterion.add` / `criterion.update` and each `objective.create`
/// criterion: text is required (the check level is an enum, defaulting to
/// `system`).
pub fn criterion(cr: &Criterion) -> Result<()> {
    if blank(&cr.text) {
        return Err(Error::invalid("criterion text is required"));
    }
    Ok(())
}

/// Per-objective overrides against the service config.
pub fn overrides(cfg: &Config, ov: Option<&ConfigOverrides>) -> Result<()> {
    cfg.validate_overrides(ov)
}

/// `objective.create`: title, at least one valid criterion, valid overrides.
/// The repository is checked by [`repo_info`].
pub fn objective_create(cfg: &Config, p: &ObjectiveCreate) -> Result<()> {
    if blank(&p.title) {
        return Err(Error::invalid("title is required"));
    }
    if p.criteria.is_empty() {
        return Err(Error::invalid("at least one criterion is required"));
    }
    p.criteria.iter().try_for_each(criterion)?;
    overrides(cfg, p.overrides.as_ref())
}

/// `objective.update`: a title, if given, must not be blank.
pub fn objective_update(cfg: &Config, p: &ObjectiveUpdate) -> Result<()> {
    if p.title.as_deref().is_some_and(blank) {
        return Err(Error::invalid("title must not be empty"));
    }
    overrides(cfg, p.overrides.as_ref())
}

/// Validates that `path` is inside a git work tree and returns its top-level
/// directory and the base branch (default: the current branch).
pub fn repo_info(path: &str, branch: &str) -> Result<(String, String)> {
    if blank(path) {
        return Err(Error::invalid("repo_path is required"));
    }
    let abs = std::path::absolute(Path::new(path))
        .map_err(|e| Error::invalid(format!("repo_path: {e}")))?;
    if !abs.is_dir() {
        return Err(Error::invalid(format!(
            "repo_path {} is not an existing directory",
            abs.display()
        )));
    }
    let git = |args: &[&str]| -> Option<String> {
        let mut cmd = Command::new("git");
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_COMMON_DIR",
            "GIT_NAMESPACE",
        ] {
            cmd.env_remove(key);
        }
        let out = cmd
            .arg("-C")
            .arg(&abs)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let top = git(&["rev-parse", "--show-toplevel"])
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            Error::invalid(format!(
                "repo_path {} is not a git repository",
                abs.display()
            ))
        })?;
    if branch.is_empty() {
        let b = git(&["symbolic-ref", "--short", "-q", "HEAD"])
            .filter(|b| !b.is_empty())
            .ok_or_else(|| {
                Error::invalid(format!(
                    "repository {top} has a detached HEAD; specify base_branch"
                ))
            })?;
        return Ok((top, b));
    }
    if branch.starts_with('-') || branch.contains([' ', '\t', '\n']) {
        return Err(Error::invalid(format!("invalid base_branch {branch:?}")));
    }
    if git(&[
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("{branch}^{{commit}}"),
    ])
    .is_none()
    {
        return Err(Error::invalid(format!(
            "base_branch {branch:?} does not exist in {top}"
        )));
    }
    Ok((top, branch.to_owned()))
}

/// `objective.pause`: only an active, waiting or blocked objective.
pub fn pause(state: ObjectiveState) -> Result<()> {
    match state {
        ObjectiveState::Active | ObjectiveState::WaitingInput | ObjectiveState::Blocked => Ok(()),
        s => Err(Error::gate(format!(
            "cannot pause an objective that is {s}"
        ))),
    }
}

/// `objective.resume`: only a paused or failed objective.
pub fn resume(state: ObjectiveState) -> Result<()> {
    match state {
        ObjectiveState::Paused | ObjectiveState::Failed => Ok(()),
        s => Err(Error::gate(format!(
            "cannot resume an objective that is {s}"
        ))),
    }
}

/// Changes to a cancelled objective are refused (anyone); to a failed one,
/// agent changes are (the user may still retry, resume, cancel, adjust).
pub fn objective_open(objective_id: &str, state: ObjectiveState, agent: bool) -> Result<()> {
    match state {
        ObjectiveState::Cancelled => Err(Error::gate(format!(
            "objective {objective_id} is cancelled"
        ))),
        ObjectiveState::Failed if agent => Err(Error::gate(format!(
            "objective {objective_id} has failed; agent reports are no longer accepted"
        ))),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------- research / design

/// `brief.put`: a summary and titled sources.
pub fn brief(br: &Brief) -> Result<()> {
    if blank(&br.summary) {
        return Err(Error::invalid("brief summary is required"));
    }
    if br.sources.iter().any(|s| blank(&s.title)) {
        return Err(Error::invalid("every brief source needs a title"));
    }
    Ok(())
}

/// Section and baseline changes are allowed only while the phase is design
/// (a current brief exists and there is no approved current baseline).
pub fn gate_design(b: &Board) -> Result<()> {
    let research = b
        .plan()
        .is_none_or(|p| p.has(accord_plan::PhaseKind::Research));
    if research && !b.has_current_brief() {
        return Err(Error::gate(
            "design changes need a current research brief (phase is research)",
        ));
    }
    if let Some(ab) = b.approved_baseline() {
        return Err(Error::gate(format!(
            "the design is approved (baseline {}); design changes are allowed only while design is open",
            ab.rec.id
        )));
    }
    Ok(())
}

/// `section.put`: key and title required, design open.
pub fn section_put(b: &Board, p: &SectionPut) -> Result<()> {
    if blank(&p.key) || blank(&p.title) {
        return Err(Error::invalid("section key and title are required"));
    }
    gate_design(b)
}

/// `section.remove`: the key must name a current section; returns its ID.
pub fn section_remove(b: &Board, key: &str) -> Result<String> {
    if blank(key) {
        return Err(Error::invalid("section key is required"));
    }
    gate_design(b)?;
    match b.section_by_key(key) {
        Some(s) if s.state != accord_core::record::SectionState::Removed => Ok(s.rec.id.clone()),
        _ => Err(Error::not_found(format!(
            "no current section with key {key:?}"
        ))),
    }
}

/// `baseline.propose`: pins every current section, every active criterion
/// and the brief. At least one section is required.
pub fn baseline_propose(b: &Board, p: &BaselinePropose) -> Result<Baseline> {
    if blank(&p.rationale) {
        return Err(Error::invalid("baseline rationale is required"));
    }
    gate_design(b)?;
    let sections: Vec<Ref> = b
        .current_sections()
        .iter()
        .map(|s| s.rec.to_ref())
        .collect();
    if sections.is_empty() {
        return Err(Error::gate("a baseline needs at least one section"));
    }
    Ok(Baseline {
        round: b.latest_baseline().map_or(1, |lb| lb.data.round + 1),
        sections,
        criteria: b.active_criteria().iter().map(|c| c.rec.to_ref()).collect(),
        brief: b.brief().map(|br| br.rec.to_ref()),
        rationale: p.rationale.clone(),
    })
}

// ---------------------------------------------------------------- planning

/// The planner's key of a task record (records recreated under a taken key
/// carry a `"~r<round>"` suffix).
pub(crate) fn plan_key(rec_key: &str) -> &str {
    rec_key
        .find(RESERVED_KEY_SEP)
        .map_or(rec_key, |i| &rec_key[..i])
}

fn same_set(a: &[String], b: &[String]) -> bool {
    let (mut x, mut y) = (a.to_vec(), b.to_vec());
    x.sort();
    y.sort();
    x == y
}

fn same_task_content(a: &Task, b: &Task) -> bool {
    a.title == b.title
        && a.description == b.description
        && a.tests == b.tests
        && same_set(&a.criteria, &b.criteria)
        && same_set(&a.deps, &b.deps)
}

/// One task of an accepted plan, in dependency order.
#[derive(Debug, Clone)]
pub enum PlanEntry {
    /// An earlier task with the same key and content is carried over.
    Keep(Ref),
    /// A new task record: its record key, content (deps still plan keys) and
    /// its index in the topological order.
    New {
        /// Record key (unique per objective).
        key: String,
        /// The planner's key.
        plan_key: String,
        /// Content; `deps` holds plan keys, resolved by the applier.
        content: Box<Task>,
        /// Position in the topological order (seeds the record ID).
        index: usize,
    },
}

/// What an accepted `plan.propose` writes.
#[derive(Debug, Clone)]
pub struct PlanDecision {
    /// Planning round.
    pub round: i64,
    /// The approved baseline planned against.
    pub baseline: Ref,
    /// Tasks in topological order, with their plan keys.
    pub entries: Vec<(String, PlanEntry)>,
    /// Live non-corrective tasks of earlier plans that are not carried over.
    pub cancel: Vec<String>,
}

/// `plan.propose`: requires a current approved baseline and no approved
/// current plan; every active required criterion covered; deps acyclic and
/// within the plan. Earlier tasks with the same key and content are carried
/// over; the other live non-corrective tasks are cancelled.
pub fn plan_propose(b: &Board, p: &PlanPropose) -> Result<PlanDecision> {
    let ab = b.approved_baseline();
    if ab.is_none() && b.binds_baseline() {
        return Err(Error::gate(
            "planning requires a current approved design baseline",
        ));
    }
    if let Some(ap) = b.approved_plan() {
        return Err(Error::gate(format!(
            "plan {} is already approved and current",
            ap.rec.id
        )));
    }
    if p.tasks.is_empty() {
        return Err(Error::invalid("a plan needs at least one task"));
    }
    let mut by_key: HashMap<&str, &PlanTask> = HashMap::new();
    for t in &p.tasks {
        if blank(&t.key) || t.key.contains(RESERVED_KEY_SEP) {
            return Err(Error::invalid(format!(
                "every task needs a key (not containing {RESERVED_KEY_SEP:?})"
            )));
        }
        if by_key.contains_key(t.key.as_str()) {
            return Err(Error::invalid(format!("duplicate task key {:?}", t.key)));
        }
        if blank(&t.title) {
            return Err(Error::invalid(format!("task {:?} needs a title", t.key)));
        }
        for cid in &t.criteria {
            if b.criterion_by_id(cid)
                .is_none_or(|c| c.state != CriterionState::Active)
            {
                return Err(Error::invalid(format!(
                    "task {:?} names criterion {cid} which is not an active criterion",
                    t.key
                )));
            }
        }
        by_key.insert(&t.key, t);
    }
    for t in &p.tasks {
        for d in &t.deps {
            if !by_key.contains_key(d.as_str()) || d == &t.key {
                return Err(Error::invalid(format!(
                    "task {:?} depends on {d:?} which is not another task in the plan",
                    t.key
                )));
            }
        }
    }
    for c in b.active_criteria() {
        if c.data.required && !p.tasks.iter().any(|t| t.criteria.contains(&c.rec.id)) {
            return Err(Error::gate(format!(
                "required criterion {} ({:?}) is not covered by any task",
                c.rec.id, c.data.text
            )));
        }
    }
    // Topological order (Kahn, stable by plan order); a leftover means a cycle.
    let mut order: Vec<&PlanTask> = Vec::with_capacity(p.tasks.len());
    let mut placed: BTreeSet<&str> = BTreeSet::new();
    while order.len() < p.tasks.len() {
        let mut progress = false;
        for t in &p.tasks {
            if placed.contains(t.key.as_str()) {
                continue;
            }
            if t.deps.iter().all(|d| placed.contains(d.as_str())) {
                order.push(t);
                placed.insert(&t.key);
                progress = true;
            }
        }
        if !progress {
            return Err(Error::invalid("task dependencies contain a cycle"));
        }
    }
    let round = b.latest_plan().map_or(1, |lp| lp.data.round + 1);
    // Carry-over candidates: the newest live non-corrective task per planner key.
    let mut existing: HashMap<String, &accord_board::Task> = HashMap::new();
    let mut used_keys: BTreeSet<String> = BTreeSet::new();
    for t in b.tasks() {
        used_keys.insert(t.rec.key.clone());
        if t.state == TaskState::Cancelled || !t.data.corrects_finding.is_empty() {
            continue;
        }
        existing.insert(plan_key(&t.rec.key).to_owned(), t);
    }
    let mut id_by_key: HashMap<String, String> = HashMap::new();
    let mut kept: BTreeSet<String> = BTreeSet::new();
    let mut entries = Vec::with_capacity(order.len());
    for (k, pt) in order.iter().enumerate() {
        // Deps compare by ID for carry-over: resolve the ones already kept.
        let dep_ids: Vec<String> = pt
            .deps
            .iter()
            .map(|d| id_by_key.get(d).cloned().unwrap_or_default())
            .collect();
        let content = Task {
            title: pt.title.clone(),
            description: pt.description.clone(),
            criteria: pt.criteria.clone(),
            deps: dep_ids,
            tests: pt.tests.clone(),
            ..Default::default()
        };
        if let Some(ex) = existing.get(&pt.key)
            && same_task_content(&ex.data, &content)
        {
            id_by_key.insert(pt.key.clone(), ex.rec.id.clone());
            kept.insert(ex.rec.id.clone());
            entries.push((pt.key.clone(), PlanEntry::Keep(ex.rec.to_ref())));
            continue;
        }
        let mut key = pt.key.clone();
        let mut n = 0;
        while used_keys.contains(&key) {
            key = format!("{}{RESERVED_KEY_SEP}{round}", pt.key);
            if n > 0 {
                key = format!("{key}.{n}");
            }
            n += 1;
        }
        used_keys.insert(key.clone());
        // A new record's ID is only known to the applier; placeholder until
        // then (dependents of a new task are never carried over, because a
        // carried-over task's deps are existing IDs).
        id_by_key.insert(pt.key.clone(), format!("\u{0}new:{}", pt.key));
        entries.push((
            pt.key.clone(),
            PlanEntry::New {
                key,
                plan_key: pt.key.clone(),
                content: Box::new(Task {
                    deps: pt.deps.clone(),
                    ..content
                }),
                index: k,
            },
        ));
    }
    let cancel = b
        .live_tasks()
        .into_iter()
        .filter(|t| t.data.corrects_finding.is_empty() && !kept.contains(&t.rec.id))
        .map(|t| t.rec.id.clone())
        .collect();
    Ok(PlanDecision {
        round,
        baseline: ab.map(|a| a.rec.to_ref()).unwrap_or_default(),
        entries,
        cancel,
    })
}

/// The plan record a [`PlanDecision`] produces, given the task refs.
pub fn plan_record(d: &PlanDecision, tasks: Vec<Ref>) -> Plan {
    Plan {
        round: d.round,
        baseline: d.baseline.clone(),
        tasks,
    }
}

// ---------------------------------------------------------------- approvals

/// What an accepted approval does besides recording itself.
#[derive(Debug, Clone)]
pub enum ApprovalEffect {
    /// The baseline moves to this state.
    Baseline(String, BaselineState),
    /// The plan is approved and its planned tasks become pending.
    PlanApproved(String, Vec<String>),
    /// The plan is challenged.
    PlanChallenged(String),
    /// The task is approved.
    TaskApproved(String),
    /// The task goes back (implementing, or escalated at the bound) with
    /// these data.
    TaskChallenged(String, TaskState, Box<Task>),
    /// A custom phase's document is approved in this round.
    OutputApproved(String, i64),
    /// A custom phase's document is challenged.
    OutputChallenged(String),
    /// Nothing (candidate verdicts are records only).
    None,
}

/// The caller of a change, for validation.
#[derive(Debug, Clone, Copy)]
pub struct Caller<'a> {
    /// The caller's persona.
    pub persona: Persona,
    /// The reporting assignment (agents only).
    pub assignment: Option<&'a accord_core::Assignment>,
    /// For a verify attempt: the candidate its job is for (the job's
    /// subject). Evidence, findings and `verify.complete` of the attempt
    /// bind to it, not to whatever candidate is current.
    pub verifies: Option<&'a str>,
}

/// The candidate a tester change binds to: the verify job's subject (which
/// must still be integrated), else the current integrated candidate.
fn tester_candidate<'b>(b: &'b Board, who: Caller<'_>) -> Result<&'b accord_board::Candidate> {
    let Some(id) = who.verifies else {
        return b
            .current_candidate()
            .ok_or_else(|| Error::gate("there is no current integrated candidate"));
    };
    let Some(c) = b.candidate_by_id(id) else {
        return Err(Error::not_found(format!(
            "candidate {id} of this verification not found"
        )));
    };
    if !b.candidate_integrated(c) {
        return Err(Error::gate(format!(
            "candidate {id} of this verification cannot be verified in state {}",
            c.state
        )));
    }
    Ok(c)
}

/// Whether evidence is for the current revision of an active criterion and
/// for `cand` (ID and commit).
fn evidence_current_on(
    b: &Board,
    e: &accord_board::Evidence,
    cand: &accord_board::Candidate,
) -> bool {
    b.criterion_by_id(&e.data.criterion.id).is_some_and(|c| {
        c.state == CriterionState::Active
            && c.rec.rev == e.data.criterion.rev
            && e.data.candidate_id == cand.rec.id
            && e.data.candidate_commit == cand.data.commit
    })
}

/// `approval.submit`: target at its current rev, the right judge for the
/// target kind, and the target in a judgeable state. `review_grants` is the
/// number of `continue` answers to `review_cycles` escalations for the task.
/// `downgrade` (blocking findings of the same attempt) turns an approve into
/// a challenge.
pub fn approval_submit(
    b: &Board,
    cfg: &Config,
    who: Caller<'_>,
    mut p: ApprovalSubmit,
    downgrade: &[String],
    review_grants: i64,
) -> Result<(accord_core::record::Approval, ApprovalEffect)> {
    if p.verdict == Verdict::Challenge && blank(&p.rationale) {
        return Err(Error::invalid("a challenge needs a rationale"));
    }
    if p.target.id.is_empty() {
        return Err(Error::invalid("approval target id is required"));
    }
    let Some(tr) = b.record(&p.target.id) else {
        return Err(Error::not_found(format!(
            "record {} not found",
            p.target.id
        )));
    };
    if p.target.rev != tr.rev {
        let mut m = BTreeMap::new();
        m.insert(
            tr.id.clone(),
            accord_core::error::ConflictDetail {
                expected: p.target.rev,
                actual: tr.rev,
            },
        );
        return Err(Error::conflict_revisions(
            "stale expected revision(s); re-read and resubmit with a new request ID",
            &m,
        ));
    }
    permission::check_approval(b, cfg, who.persona, who.assignment, tr.kind, &tr.id)?;
    if p.verdict == Verdict::Approve && who.assignment.is_some() && !downgrade.is_empty() {
        p.verdict = Verdict::Challenge;
        let note = format!(
            "[downgraded to challenge: this attempt opened blocking finding(s) {}; agreement never overrides a failing check]",
            downgrade.join(", ")
        );
        p.rationale = if blank(&p.rationale) {
            note
        } else {
            format!("{} {note}", p.rationale)
        };
    }
    let approve = p.verdict == Verdict::Approve;
    let mut appr = accord_core::record::Approval {
        target: tr.to_ref(),
        target_kind: tr.kind,
        candidate_commit: String::new(),
        verdict: p.verdict,
        rationale: p.rationale.clone(),
        conditions: p.conditions.clone(),
        persona: who.persona,
        provider: String::new(),
        assignment_id: String::new(),
    };
    if let Some(a) = who.assignment {
        appr.provider = a.provider.clone();
        appr.assignment_id = a.id.clone();
    }
    let effect = match tr.kind {
        Kind::Baseline => {
            if b.latest_baseline().is_none_or(|lb| lb.rec.id != tr.id) {
                return Err(Error::gate(format!(
                    "baseline {} is not the latest baseline",
                    tr.id
                )));
            }
            if tr.state != BaselineState::Proposed.as_str() {
                return Err(Error::gate(format!(
                    "baseline {} is {}, not proposed",
                    tr.id, tr.state
                )));
            }
            let st = if approve {
                BaselineState::Approved
            } else {
                BaselineState::Challenged
            };
            ApprovalEffect::Baseline(tr.id.clone(), st)
        }
        Kind::Plan => {
            if b.latest_plan().is_none_or(|lp| lp.rec.id != tr.id) {
                return Err(Error::gate(format!(
                    "plan {} is not the latest plan",
                    tr.id
                )));
            }
            if tr.state != PlanState::Proposed.as_str() {
                return Err(Error::gate(format!(
                    "plan {} is {}, not proposed",
                    tr.id, tr.state
                )));
            }
            if approve {
                let tasks = b
                    .plan_by_id(&tr.id)
                    .map(|pl| {
                        pl.data
                            .tasks
                            .iter()
                            .filter(|r| {
                                b.task_by_id(&r.id)
                                    .is_some_and(|t| t.state == TaskState::Planned)
                            })
                            .map(|r| r.id.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                ApprovalEffect::PlanApproved(tr.id.clone(), tasks)
            } else {
                ApprovalEffect::PlanChallenged(tr.id.clone())
            }
        }
        Kind::Task => {
            let Some(t) = b.task_by_id(&tr.id) else {
                return Err(Error::not_found(format!("task {} not found", tr.id)));
            };
            if t.state != TaskState::InReview {
                return Err(Error::gate(format!(
                    "task {} is {}, not in_review",
                    t.rec.id, t.state
                )));
            }
            if p.candidate_commit.is_empty() || p.candidate_commit != t.data.candidate_commit {
                return Err(Error::gate(format!(
                    "approval names commit {:?} but task {}'s candidate commit is {:?}",
                    p.candidate_commit, t.rec.id, t.data.candidate_commit
                )));
            }
            appr.candidate_commit = p.candidate_commit.clone();
            if approve {
                ApprovalEffect::TaskApproved(t.rec.id.clone())
            } else {
                let mut d = t.data.clone();
                d.review_cycles += 1;
                let bound = b.task_round_limit(t) * (1 + review_grants)
                    + crate::consult::ruled(b, Escalation::ReviewCycles.as_str(), &t.rec.id);
                let st = if d.review_cycles >= bound {
                    TaskState::Escalated
                } else {
                    TaskState::Implementing
                };
                ApprovalEffect::TaskChallenged(t.rec.id.clone(), st, Box::new(d))
            }
        }
        Kind::Output => {
            let Some(o) = b.output_by_id(&tr.id) else {
                return Err(Error::not_found(format!("output {} not found", tr.id)));
            };
            if o.state != OutputState::Proposed {
                return Err(Error::gate(format!(
                    "output {} is {}, not proposed",
                    o.rec.id, o.state
                )));
            }
            if approve {
                ApprovalEffect::OutputApproved(o.rec.id.clone(), o.data.round)
            } else {
                ApprovalEffect::OutputChallenged(o.rec.id.clone())
            }
        }
        Kind::Candidate => {
            let Some(c) = b.candidate_by_id(&tr.id) else {
                return Err(Error::not_found(format!("candidate {} not found", tr.id)));
            };
            if !p.candidate_commit.is_empty() && p.candidate_commit != c.data.commit {
                return Err(Error::gate(format!(
                    "approval names commit {:?} but candidate {} is {:?}",
                    p.candidate_commit, c.rec.id, c.data.commit
                )));
            }
            appr.candidate_commit = c.data.commit.clone();
            ApprovalEffect::None
        }
        other => {
            return Err(Error::invalid(format!(
                "records of kind {other} cannot be approved"
            )));
        }
    };
    Ok((appr, effect))
}

// ---------------------------------------------------------------- outputs

/// `output.submit`: the document of the custom `document` phase `phase`
/// (the submitting job's): title and body; `data`, if any, a JSON object;
/// `p.phase`, if given, names the job's phase. The phase's document must
/// not be proposed (under check) or approved. Returns the new document
/// (round and submitted revision set) and the existing record to update,
/// if any.
pub fn output_submit(
    b: &Board,
    phase: &accord_plan::ResolvedPhase,
    p: &OutputSubmit,
) -> Result<(Output, Option<Ref>)> {
    if !phase.is_document() {
        return Err(Error::invalid(format!(
            "phase {} does not produce a document",
            phase.id
        )));
    }
    if !p.phase.is_empty() && p.phase != phase.id {
        return Err(Error::invalid(format!(
            "this job is for phase {}, not {}",
            phase.id, p.phase
        )));
    }
    if blank(&p.title) {
        return Err(Error::invalid("a document needs a title"));
    }
    if blank(&p.body) {
        return Err(Error::invalid("a document needs a body"));
    }
    if p.data.as_ref().is_some_and(|v| !v.is_object()) {
        return Err(Error::invalid("data must be a JSON object"));
    }
    let existing = b.output_for_phase(&phase.id);
    let (round, rev, accepted) = match existing {
        None => (1, 1, 0),
        Some(o) => {
            if matches!(o.state, OutputState::Proposed | OutputState::Approved) {
                return Err(Error::gate(format!(
                    "phase {}'s document {} is {}; nothing to submit now",
                    phase.id, o.rec.id, o.state
                )));
            }
            (o.data.round + 1, o.rec.rev + 1, o.data.accepted_round)
        }
    };
    let out = Output {
        phase: phase.id.clone(),
        title: p.title.trim().to_owned(),
        summary: p.summary.clone(),
        body: p.body.clone(),
        data: p.data.clone(),
        round,
        submitted_rev: rev,
        accepted_round: accepted,
    };
    Ok((out, existing.map(|o| o.rec.to_ref())))
}

// ---------------------------------------------------------------- tasks

/// `task.submit`: the task must be implementing; the commit is the observed
/// HEAD when an inspector is configured (worker values ignored), else the
/// payload's; it must be non-empty and differ from the base commit.
pub fn task_submit(
    t: &accord_board::Task,
    p: &TaskSubmit,
    observed: Option<&ObservedCommit>,
) -> Result<Task> {
    if t.state != TaskState::Implementing {
        return Err(Error::gate(format!(
            "task {} is {}, not implementing",
            t.rec.id, t.state
        )));
    }
    let (commit, base, branch) = match observed {
        Some(o) => (o.head.trim(), o.base.trim(), o.branch.as_str()),
        None => (
            p.candidate_commit.trim(),
            p.base_commit.trim(),
            p.branch.as_str(),
        ),
    };
    if commit.is_empty() {
        return Err(Error::invalid("candidate_commit is required"));
    }
    let mut d = t.data.clone();
    if !base.is_empty() {
        d.base_commit = base.to_owned();
    }
    if !branch.is_empty() {
        d.branch = branch.to_owned();
    }
    if !d.base_commit.is_empty() && commit == d.base_commit {
        return Err(Error::gate(
            "candidate commit equals the task's base commit; nothing was committed",
        ));
    }
    d.candidate_commit = commit.to_owned();
    d.summary = p.summary.clone();
    Ok(d)
}

/// `task.block`: a reason; the task must be implementing.
pub fn task_block(t: &accord_board::Task, reason: &str) -> Result<Task> {
    if blank(reason) {
        return Err(Error::invalid("a blocker needs a reason"));
    }
    if t.state != TaskState::Implementing {
        return Err(Error::gate(format!(
            "task {} is {}, not implementing",
            t.rec.id, t.state
        )));
    }
    let mut d = t.data.clone();
    reason.clone_into(&mut d.blocker);
    Ok(d)
}

// ---------------------------------------------------------------- integration / verification

fn artifact(r: &ArtifactRef) -> Result<()> {
    let ok = r.sha256.len() == 64
        && r.sha256
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
    if !ok {
        return Err(Error::invalid(format!(
            "artifact sha256 {:?} is not 64 lowercase hex characters",
            r.sha256
        )));
    }
    Ok(())
}

/// What an accepted `candidate.record` writes.
#[derive(Debug, Clone)]
pub struct CandidateDecision {
    /// The new candidate.
    pub candidate: Candidate,
    /// Its state (built or build_failed).
    pub state: CandidateState,
    /// Earlier candidates to supersede.
    pub supersede: Vec<String>,
}

/// Check before observing the integration worktree, which can commit changes.
pub(crate) fn require_build_command(p: &CandidateRecord) -> Result<()> {
    if blank(&p.build_command) {
        return Err(Error::invalid(
            "build_command is required to record a build result",
        ));
    }
    Ok(())
}

/// `candidate.record`: every live task approved at its current commit and
/// listed at that commit; nothing else listed. The commit and branch are the
/// observed integration HEAD when an inspector is configured.
pub fn candidate_record(
    b: &Board,
    p: &CandidateRecord,
    observed: Option<&ObservedCommit>,
    default_env: &str,
) -> Result<CandidateDecision> {
    require_build_command(p)?;
    let (commit, branch) = match observed {
        Some(o) => (o.head.trim().to_owned(), o.branch.clone()),
        None => (p.commit.trim().to_owned(), p.branch.clone()),
    };
    if commit.is_empty() {
        return Err(Error::invalid("commit is required"));
    }
    if let Some(l) = &p.build_log {
        artifact(l)?;
    }
    let live = b.live_tasks();
    if live.is_empty() {
        return Err(Error::gate("there are no tasks to integrate"));
    }
    let mut listed: BTreeMap<&str, &TaskCommit> = BTreeMap::new();
    for tc in &p.tasks {
        if listed.insert(&tc.task_id, tc).is_some() {
            return Err(Error::invalid(format!("task {} listed twice", tc.task_id)));
        }
    }
    let mut tasks = Vec::with_capacity(live.len());
    for t in &live {
        if !b.task_approved(t) {
            return Err(Error::gate(format!(
                "task {} is {}, not approved at its current commit",
                t.rec.id, t.state
            )));
        }
        let Some(tc) = listed.remove(t.rec.id.as_str()) else {
            return Err(Error::gate(format!(
                "approved task {} is not included",
                t.rec.id
            )));
        };
        if tc.commit != t.data.candidate_commit {
            return Err(Error::gate(format!(
                "task {} is listed at {:?} but its approved commit is {:?}",
                t.rec.id, tc.commit, t.data.candidate_commit
            )));
        }
        let mut tc = tc.clone();
        if tc.rev == 0 {
            tc.rev = t.rec.rev;
        }
        if tc.rev < 1 || tc.rev > t.rec.rev {
            return Err(Error::invalid(format!(
                "task {} listed at rev {}, task is at rev {}",
                t.rec.id, tc.rev, t.rec.rev
            )));
        }
        tasks.push(tc);
    }
    if let Some(id) = listed.keys().next() {
        return Err(Error::gate(format!(
            "candidate lists {id} which is not a live task"
        )));
    }
    let environment = if p.environment.is_empty() {
        default_env.to_owned()
    } else {
        p.environment.clone()
    };
    let state = if p.build_result == CheckResult::Fail {
        CandidateState::BuildFailed
    } else {
        CandidateState::Built
    };
    Ok(CandidateDecision {
        candidate: Candidate {
            commit,
            branch,
            tasks,
            build_command: p.build_command.clone(),
            environment,
            build_result: p.build_result.into(),
            build_log: p.build_log.clone(),
            notes: p.notes.clone(),
        },
        state,
        supersede: b
            .candidates()
            .iter()
            .filter(|c| c.state != CandidateState::Superseded)
            .map(|c| c.rec.id.clone())
            .collect(),
    })
}

/// `evidence.record`: an active criterion at its current rev, the current
/// integrated candidate (the tester's own), a procedure.
pub fn evidence_record(b: &Board, who: Caller<'_>, p: &EvidenceRecord) -> Result<Evidence> {
    if blank(&p.procedure) {
        return Err(Error::invalid("procedure is required"));
    }
    p.artifacts.iter().try_for_each(artifact)?;
    let Some(c) = b.criterion_by_id(&p.criterion_id) else {
        return Err(Error::not_found(format!(
            "criterion {:?} not found",
            p.criterion_id
        )));
    };
    if c.state != CriterionState::Active {
        return Err(Error::gate(format!(
            "criterion {} is {}",
            c.rec.id, c.state
        )));
    }
    if p.criterion_rev != 0 && p.criterion_rev != c.rec.rev {
        return Err(Error::gate(format!(
            "criterion {} is at rev {}, not {} (stale evidence is rejected)",
            c.rec.id, c.rec.rev, p.criterion_rev
        )));
    }
    let cand = tester_candidate(b, who)?;
    if !p.candidate_id.is_empty() && p.candidate_id != cand.rec.id {
        return Err(Error::gate(format!(
            "candidate {} is not the candidate under verification ({})",
            p.candidate_id, cand.rec.id
        )));
    }
    permission::check_tester(who.assignment, &cand.rec.id)?;
    let environment = if p.environment.is_empty() {
        cand.data.environment.clone()
    } else {
        p.environment.clone()
    };
    Ok(Evidence {
        criterion: c.rec.to_ref(),
        candidate_id: cand.rec.id.clone(),
        candidate_commit: cand.data.commit.clone(),
        environment,
        procedure: p.procedure.clone(),
        result: p.result,
        details: p.details.clone(),
        artifacts: p.artifacts.clone(),
    })
}

/// `verify.complete`: the tester's terminal op. `created` lists the records
/// the attempt created (this report included). Accepted when every required
/// active criterion lacking current evidence before this attempt has
/// evidence from this attempt, or is named by a finding or question of this
/// attempt (an objective-wide question explains all).
pub fn verify_complete(b: &Board, who: Caller<'_>, created: &[String]) -> Result<()> {
    let cand = tester_candidate(b, who)?;
    permission::check_tester(who.assignment, &cand.rec.id)?;
    let mine = |id: &String| created.contains(id);
    let mut evidenced: BTreeSet<&str> = BTreeSet::new();
    let mut explained: BTreeSet<&str> = BTreeSet::new();
    let mut wide = false;
    for e in b
        .evidence()
        .iter()
        .filter(|e| mine(&e.rec.id) && evidence_current_on(b, e, cand))
    {
        evidenced.insert(&e.data.criterion.id);
    }
    for f in b.findings().iter().filter(|f| mine(&f.rec.id)) {
        explained.extend(f.data.criteria.iter().map(String::as_str));
    }
    for q in b.questions().iter().filter(|q| mine(&q.rec.id)) {
        wide |= q.data.blocks.is_empty();
        explained.extend(q.data.blocks.iter().map(String::as_str));
    }
    let mut missing = Vec::new();
    for c in b.active_criteria() {
        if !c.data.required || evidenced.contains(c.rec.id.as_str()) {
            continue;
        }
        let earlier = b
            .evidence_for(&c.rec.id)
            .iter()
            .any(|e| !mine(&e.rec.id) && evidence_current_on(b, e, cand));
        if earlier || wide || explained.contains(c.rec.id.as_str()) {
            continue;
        }
        missing.push(c.rec.id.clone());
    }
    if !missing.is_empty() {
        return Err(Error::gate(format!(
            "verification is incomplete: record evidence for {} or explain each with a finding or question",
            missing.join(", ")
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------- findings, questions, exceptions

/// `finding.open`: title; active criteria; an existing task. The finding's
/// candidate is the one a verify attempt is for (`who.verifies`), else the
/// current integrated candidate (if any).
pub fn finding_open(b: &Board, who: Caller<'_>, p: &FindingOpen, source: &str) -> Result<Finding> {
    if blank(&p.title) {
        return Err(Error::invalid("finding title is required"));
    }
    for cid in &p.criteria {
        if b.criterion_by_id(cid)
            .is_none_or(|c| c.state != CriterionState::Active)
        {
            return Err(Error::invalid(format!(
                "criterion {cid} is not an active criterion"
            )));
        }
    }
    if !p.task_id.is_empty() && b.task_by_id(&p.task_id).is_none() {
        return Err(Error::invalid(format!("task {} does not exist", p.task_id)));
    }
    if !p.phase.is_empty()
        && !b
            .plan()
            .and_then(|pl| pl.phase_by_id(&p.phase))
            .is_some_and(|ph| ph.kind.is_custom())
    {
        return Err(Error::invalid(format!(
            "phase {:?} is not a custom phase of the objective's plan",
            p.phase
        )));
    }
    Ok(Finding {
        title: p.title.clone(),
        detail: p.detail.clone(),
        route: p.route,
        severity: p.severity,
        criteria: p.criteria.clone(),
        task_id: p.task_id.clone(),
        phase: p.phase.clone(),
        candidate_id: match who.verifies {
            Some(id) => id.to_owned(),
            None => b
                .current_candidate()
                .map(|c| c.rec.id.clone())
                .unwrap_or_default(),
        },
        source: source.to_owned(),
        corrective_task_id: String::new(),
        question_id: String::new(),
        resolution: String::new(),
    })
}

/// `finding.resolve` / `finding.dismiss`: the finding must be open or routed.
pub fn finding_close(f: &accord_board::Finding) -> Result<()> {
    if !matches!(f.state, FindingState::Open | FindingState::Routed) {
        return Err(Error::gate(format!("finding {} is {}", f.rec.id, f.state)));
    }
    Ok(())
}

/// Question options: key and label, unique keys.
pub fn options(opts: &[QuestionOption]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for o in opts {
        if blank(&o.key) || blank(&o.label) {
            return Err(Error::invalid("every option needs a key and a label"));
        }
        if !seen.insert(o.key.as_str()) {
            return Err(Error::invalid(format!("duplicate option key {:?}", o.key)));
        }
    }
    Ok(())
}

/// `question.ask`: title; either no options (a free-text question) or at
/// least two (one option is not a choice); and `blocks` naming tasks or
/// criteria of this objective (empty = objective-wide).
pub fn question_ask(b: &Board, p: &QuestionAsk, source: &str) -> Result<Question> {
    if blank(&p.title) {
        return Err(Error::invalid("question title is required"));
    }
    if p.options.len() == 1 {
        return Err(Error::invalid(
            "a question needs at least two options, or none for a free-text answer",
        ));
    }
    options(&p.options)?;
    for id in &p.blocks {
        if !matches!(b.kind_of(id), Some(Kind::Task | Kind::Criterion)) {
            return Err(Error::invalid(format!(
                "blocks: {id} is not a task or criterion of this objective"
            )));
        }
    }
    Ok(Question {
        title: p.title.clone(),
        context: p.context.clone(),
        options: p.options.clone(),
        recommendation: p.recommendation.clone(),
        blocks: p.blocks.clone(),
        source: source.to_owned(),
        escalation: None,
        subject_id: String::new(),
        answer: None,
        interface: None,
        ticket: None,
        manager: None,
    })
}

/// `question.ask` with `insist`: the insisted ticket is an agent question
/// of the same job that the manager answered from the record.
pub fn insist_on(b: &Board, ticket: &str, job_id: &str) -> Result<()> {
    let Some(q) = b.question_by_id(ticket) else {
        return Err(Error::invalid(format!(
            "insist: {ticket} is not a question of this objective"
        )));
    };
    if q.data.ticket.as_ref().is_none_or(|t| t.job_id != job_id) {
        return Err(Error::invalid(format!(
            "insist: {ticket} is not one of your requests"
        )));
    }
    if q.data.manager.is_none() {
        return Err(Error::invalid(format!(
            "insist: {ticket} was not answered by the manager; the user answers it"
        )));
    }
    Ok(())
}

/// `question.answer`: an open question; an option key that exists, or text
/// (escalations with options need a key, except blocked-task and product
/// questions, which take guidance text).
pub fn question_answer(q: &accord_board::Question, ans: &Answer) -> Result<()> {
    if q.state != QuestionState::Open {
        return Err(Error::gate(format!("question {} is {}", q.rec.id, q.state)));
    }
    let esc = q.data.escalation;
    let plan_choice = esc == Some(Escalation::PlanSelection)
        && (!ans.plan.is_empty() || !ans.difficulty.is_empty() || ans.skip_phases.is_some());
    if ans.option_key.is_empty() && blank(&ans.text) && !plan_choice {
        return Err(Error::invalid("an answer needs an option_key or text"));
    }
    if esc != Some(Escalation::PlanSelection)
        && (!ans.plan.is_empty() || !ans.difficulty.is_empty() || ans.skip_phases.is_some())
    {
        return Err(Error::invalid(
            "plan, difficulty and skip_phases answer plan_selection questions only",
        ));
    }
    if !ans.option_key.is_empty() {
        if !q.data.options.iter().any(|o| o.key == ans.option_key) {
            return Err(Error::invalid(format!(
                "option {:?} is not one of the question's options",
                ans.option_key
            )));
        }
    } else if let Some(esc) = q.data.escalation
        && !q.data.options.is_empty()
        && !plan_choice
        && !matches!(
            esc,
            Escalation::TaskBlocked
                | Escalation::ProductFinding
                | Escalation::DesignRounds
                | Escalation::PlanRounds
                | Escalation::ReviewCycles
                | Escalation::CorrectionRounds
                | Escalation::PhaseApproval
                | Escalation::Acceptance
        )
    {
        return Err(Error::invalid(
            "this escalation needs one of its option keys",
        ));
    }
    Ok(())
}

/// `exception.accept`: names active criteria and/or existing findings, with
/// a rationale.
pub fn exception_accept(b: &Board, ex: &Exception) -> Result<()> {
    if ex.criteria.is_empty() && ex.findings.is_empty() {
        return Err(Error::invalid(
            "an exception must name at least one criterion or finding",
        ));
    }
    if blank(&ex.rationale) {
        return Err(Error::invalid("an exception needs a rationale"));
    }
    for id in &ex.criteria {
        if b.criterion_by_id(id)
            .is_none_or(|c| c.state != CriterionState::Active)
        {
            return Err(Error::invalid(format!(
                "criterion {id} is not an active criterion"
            )));
        }
    }
    for id in &ex.findings {
        if b.finding_by_id(id).is_none() {
            return Err(Error::invalid(format!("finding {id} does not exist")));
        }
    }
    Ok(())
}

/// `job.retry`: a failed or cancelled job of this objective.
pub fn job_retry(job: &accord_core::Job, objective_id: &str) -> Result<()> {
    if job.objective_id != objective_id {
        return Err(Error::forbidden(format!(
            "job {} belongs to another objective",
            job.id
        )));
    }
    if job.state != JobState::Failed && job.state != JobState::Cancelled {
        return Err(Error::gate(format!(
            "job {} is {}; only failed or cancelled jobs can be retried",
            job.id, job.state
        )));
    }
    Ok(())
}

/// Whether a change is a blocking `finding.open` (read leniently: the
/// payload is validated when applied).
pub(crate) fn is_blocking_finding(ch: &accord_core::Change) -> Option<String> {
    if ch.op != accord_core::Op::FindingOpen {
        return None;
    }
    let d = ch.data.as_ref()?;
    (d.get("severity")?.as_str()? == Severity::Blocking.as_str()).then(|| {
        d.get("title")
            .and_then(|t| t.as_str())
            .map_or_else(|| "(untitled)".to_owned(), |t| format!("{t:?}"))
    })
}
