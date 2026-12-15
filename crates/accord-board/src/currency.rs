//! Approval currency and baseline / plan / task / candidate / evidence
//! currency.
//!
//! # Approval currency (Invariant 7)
//!
//! A record's rev increments on every change, including state-only
//! transitions the engine makes itself (baseline proposed→approved, task
//! in_review→approved, …). Comparing `a.target.rev` to the target's current
//! rev with `==` would therefore make every approval stale the moment the
//! engine acts on it. Instead approvals bind to the target's CONTENT, and
//! content identity is defined per target kind as follows. This is the only
//! place the rule is implemented; the engine must not re-implement it.
//!
//! An approval `a` is current ⇔ all of:
//!
//! 1. `a`'s record state is `recorded`;
//! 2. the target record exists and its kind equals `a.target_kind`;
//! 3. `1 ≤ a.target.rev ≤ target.rev` (the approval judged a revision of this
//!    record that exists; the gate already required `a.target.rev ==
//!    target.rev` at submission time);
//! 4. the target's content is unchanged since that revision, decided per
//!    kind:
//!    - **baseline**: content-immutable by contract. Current while the
//!      baseline is not superseded AND [`Board::baseline_current`] holds
//!      (every pinned section and criterion revision is still the current one
//!      and the pinned sets equal the current sets). A section put/remove or
//!      criterion update/remove thus reopens the approvals at once — even
//!      before the engine flips the baseline to superseded.
//!    - **plan**: content-immutable. Current while the plan is not superseded
//!      AND [`Board::plan_current`] holds.
//!    - **task**: bound to the commit. `a.candidate_commit` must be non-empty
//!      and equal the task's current `candidate_commit`, and the task must not
//!      be planned / pending / cancelled (states in which no submitted commit
//!      is under judgment). ENGINE OBLIGATION: any change to a task's content
//!      (title, description, criteria, deps, tests) must clear or replace its
//!      `candidate_commit` (or be a new task record) — the work has to be
//!      redone anyway — so that the change reopens its approvals here.
//!      State-only transitions and bookkeeping fields (summary,
//!      review_cycles, branch, worktree, blocker) keep approvals current.
//!    - **candidate**: content-immutable. Current while the candidate is not
//!      superseded and (if `a.candidate_commit` is set) it equals the
//!      candidate's commit.
//!
//! The verdict does not matter for currency: a current challenge is current
//! dissent. Persona requirements (who must approve what) are applied by the
//! gate judgments ([`Board::approved_baseline`], [`Board::approved_plan`],
//! [`Board::task_approved`]), not here. Stale approvals keep their content;
//! the engine flips them to `reopened` (see [`Board::stale_approvals`]).

use std::collections::{BTreeMap, HashMap, HashSet};

use accord_core::Persona;
use accord_core::record::{
    ApprovalState, BaselineState, BuildResult, CandidateState, CriterionState, Kind, PlanState,
    Ref, TaskCommit, TaskState, Verdict,
};

use crate::board::{
    Approval, Baseline, Board, Candidate, Criterion, Evidence, Plan, Task, by_round_desc,
};
use crate::text::{or_none, short};

/// A currency check: `Ok(())` when current, otherwise the human reason.
type Currency = Result<(), String>;

/// The tester's workload in board order for a particular candidate.
pub struct VerificationCriteria<'a> {
    /// Active criteria without current evidence.
    pub remaining: Vec<&'a Criterion>,
    /// Active criteria already checked, regardless of pass or fail.
    pub verified: Vec<&'a Criterion>,
}

impl<'a> VerificationCriteria<'a> {
    /// The ordered IDs used in a verify job's input.
    pub fn remaining_ids(&self) -> Vec<&'a str> {
        self.remaining.iter().map(|c| c.rec.id.as_str()).collect()
    }
}

fn has_persona(list: &[&Approval], personas: &[Persona]) -> bool {
    list.iter().any(|a| personas.contains(&a.data.persona))
}

fn pins_match(what: &str, pins: &[Ref], cur: &BTreeMap<&str, i64>) -> Currency {
    let mut seen: HashSet<&str> = HashSet::new();
    for p in pins {
        if !seen.insert(p.id.as_str()) {
            return Err(format!("{what} {} pinned twice", p.id));
        }
        let Some(&rev) = cur.get(p.id.as_str()) else {
            return Err(format!("pinned {what} {} is removed or missing", p.id));
        };
        if rev != p.rev {
            return Err(format!(
                "{what} {} pinned at rev {}, now rev {rev}",
                p.id, p.rev
            ));
        }
    }
    // BTreeMap iterates in sorted key order, like Go's sortedKeys.
    if let Some(id) = cur.keys().find(|id| !seen.contains(*id)) {
        return Err(format!("{what} {id} is not pinned"));
    }
    Ok(())
}

impl Board {
    // ------------------------------------------------------------ approvals

    /// Whether an approval is current (see the module docs for the rule).
    pub fn approval_current(&self, a: &Approval) -> bool {
        self.approval_currency(a).is_ok()
    }

    /// [`Board::approval_current`] with a human reason when not current.
    pub fn approval_currency(&self, a: &Approval) -> Result<(), String> {
        if a.state != ApprovalState::Recorded {
            return Err(format!("approval is {}", a.state));
        }
        let t = &a.data.target;
        let Some(tr) = self.record(&t.id) else {
            return Err(format!("target {} no longer exists", t.id));
        };
        if tr.kind != a.data.target_kind {
            return Err(format!(
                "target {} is a {}, approval says {}",
                t.id, tr.kind, a.data.target_kind
            ));
        }
        if t.rev < 1 || t.rev > tr.rev {
            return Err(format!(
                "approval targets rev {} but {} is at rev {}",
                t.rev, t.id, tr.rev
            ));
        }
        match tr.kind {
            Kind::Baseline => {
                if let Some(bl) = self.baseline_by_id(&t.id) {
                    self.baseline_currency(bl)
                        .map_err(|why| format!("baseline changed: {why}"))?;
                }
            }
            Kind::Plan => {
                if let Some(p) = self.plan_by_id(&t.id) {
                    self.plan_currency(p)
                        .map_err(|why| format!("plan changed: {why}"))?;
                }
            }
            Kind::Task => {
                if let Some(tk) = self.task_by_id(&t.id) {
                    if matches!(
                        tk.state,
                        TaskState::Planned | TaskState::Pending | TaskState::Cancelled
                    ) {
                        return Err(format!("task {} is {}", t.id, tk.state));
                    }
                    if a.data.candidate_commit.is_empty() {
                        return Err("approval names no candidate commit".to_owned());
                    }
                    if a.data.candidate_commit != tk.data.candidate_commit {
                        return Err(format!(
                            "approved commit {} but task is now at {}",
                            short(&a.data.candidate_commit),
                            or_none(short(&tk.data.candidate_commit))
                        ));
                    }
                }
            }
            Kind::Candidate => {
                if let Some(c) = self.candidate_by_id(&t.id) {
                    if c.state == CandidateState::Superseded {
                        return Err(format!("candidate {} is superseded", t.id));
                    }
                    if !a.data.candidate_commit.is_empty()
                        && a.data.candidate_commit != c.data.commit
                    {
                        return Err(format!(
                            "approved commit {} but candidate is {}",
                            short(&a.data.candidate_commit),
                            short(&c.data.commit)
                        ));
                    }
                }
            }
            Kind::Output => {
                if let Some(o) = self.output_by_id(&t.id)
                    && t.rev < o.data.submitted_rev
                {
                    return Err(format!(
                        "approval judged rev {} but output {} was resubmitted at rev {}",
                        t.rev, t.id, o.data.submitted_rev
                    ));
                }
            }
            other => return Err(format!("records of kind {other} cannot be approved")),
        }
        Ok(())
    }

    // ------------------------------------------------------------ output

    /// Whether a custom phase's output is accepted: state approved with a
    /// current approve-verdict approval from its checker, the user or the
    /// coordinator.
    pub fn output_approved(&self, o: &crate::board::Output) -> bool {
        o.state == accord_core::record::OutputState::Approved
            && has_persona(
                &self.current_approvals(&o.rec.id),
                &[Persona::Checker, Persona::User, Persona::Coordinator],
            )
    }

    /// Approvals in state `recorded` that are no longer current. The engine
    /// flips each to `reopened` (content preserved).
    pub fn stale_approvals(&self) -> Vec<&Approval> {
        self.approvals
            .iter()
            .filter(|a| a.state == ApprovalState::Recorded && !self.approval_current(a))
            .collect()
    }

    /// Current approve-verdict approvals of a target.
    fn current_approvals(&self, id: &str) -> Vec<&Approval> {
        self.approvals_for(id)
            .into_iter()
            .filter(|a| a.data.verdict == Verdict::Approve && self.approval_current(a))
            .collect()
    }

    // ------------------------------------------------------------ baseline

    /// Whether a baseline still describes the current design: it is not
    /// superseded, pins ≥ 1 section, every pinned section is current (not
    /// removed) at exactly the pinned rev and the pinned section set equals
    /// the set of current sections, and every pinned criterion is active at
    /// exactly the pinned rev and the pinned criterion set equals the active
    /// criteria. The pinned brief is NOT compared: per the gate rules a
    /// changed brief supersedes a baseline only via an assumption-routed
    /// finding, which the engine expresses by superseding the baseline.
    pub fn baseline_current(&self, bl: &Baseline) -> bool {
        self.baseline_currency(bl).is_ok()
    }

    /// [`Board::baseline_current`] with a human reason when not current.
    pub fn baseline_currency(&self, bl: &Baseline) -> Result<(), String> {
        if bl.state == BaselineState::Superseded {
            return Err("baseline is superseded".to_owned());
        }
        if bl.data.sections.is_empty() {
            return Err("baseline pins no sections".to_owned());
        }
        let cur: BTreeMap<&str, i64> = self
            .current_sections()
            .into_iter()
            .map(|s| (s.rec.id.as_str(), s.rec.rev))
            .collect();
        pins_match("section", &bl.data.sections, &cur)?;
        let cur: BTreeMap<&str, i64> = self
            .active_criteria()
            .into_iter()
            .map(|c| (c.rec.id.as_str(), c.rec.rev))
            .collect();
        pins_match("criterion", &bl.data.criteria, &cur)
    }

    /// The latest baseline (highest round first) that is in state approved,
    /// [`Board::baseline_current`], and has current approve-verdict approvals
    /// from the architect (or the user) and from the challenger (or the
    /// user). A single user approval satisfies both slots.
    pub fn approved_baseline(&self) -> Option<&Baseline> {
        by_round_desc(&self.baselines, |x| x.data.round, |x| &x.rec)
            .into_iter()
            .find(|bl| self.baseline_approved(bl))
    }

    fn baseline_approved(&self, bl: &Baseline) -> bool {
        if bl.state != BaselineState::Approved || !self.baseline_current(bl) {
            return false;
        }
        let list = self.current_approvals(&bl.rec.id);
        // The coordinator approves in a role the plan leaves without an
        // agent ("no check in plan") or when it accepts a result.
        has_persona(
            &list,
            &[Persona::Architect, Persona::User, Persona::Coordinator],
        ) && has_persona(
            &list,
            &[Persona::Challenger, Persona::User, Persona::Coordinator],
        )
    }

    // ------------------------------------------------------------ plan

    /// Whether a plan still matches the board: it is not superseded; its
    /// baseline exists, `1 ≤ baseline.rev ≤` the baseline's rev, and that
    /// baseline is [`Board::baseline_current`]; every pinned task exists with
    /// `1 ≤ rev ≤` its current rev (task revs move with state, so only
    /// existence and order are checked; task content changes are caught via
    /// the commit, see the approval rule); and the pinned task IDs equal the
    /// set of non-cancelled tasks that are not corrective tasks
    /// (`corrects_finding` empty). Corrective tasks are created by the engine
    /// outside any plan. ENGINE OBLIGATION: tasks of an earlier plan that are
    /// not carried over must be cancelled.
    pub fn plan_current(&self, p: &Plan) -> bool {
        self.plan_currency(p).is_ok()
    }

    /// [`Board::plan_current`] with a human reason when not current.
    pub fn plan_currency(&self, p: &Plan) -> Result<(), String> {
        if p.state == PlanState::Superseded {
            return Err("plan is superseded".to_owned());
        }
        // Without a design phase tasks are not bound to a baseline.
        let binds_baseline = self.binds_baseline();
        if binds_baseline {
            let pin = &p.data.baseline;
            let Some(bl) = self.baseline_by_id(&pin.id) else {
                return Err(format!("baseline {} does not exist", pin.id));
            };
            if pin.rev < 1 || pin.rev > bl.rec.rev {
                return Err(format!(
                    "plan pins baseline rev {}, baseline is at rev {}",
                    pin.rev, bl.rec.rev
                ));
            }
            self.baseline_currency(bl)
                .map_err(|why| format!("its baseline is not current: {why}"))?;
        }
        let mut pinned: HashSet<&str> = HashSet::new();
        let mut covered = HashSet::new();
        for r in &p.data.tasks {
            if !pinned.insert(r.id.as_str()) {
                return Err(format!("task {} pinned twice", r.id));
            }
            let Some(t) = self.task_by_id(&r.id) else {
                return Err(format!("pinned task {} does not exist", r.id));
            };
            if t.state == TaskState::Cancelled {
                return Err(format!("pinned task {} is cancelled", r.id));
            }
            if !binds_baseline {
                covered.extend(t.data.criteria.iter().map(String::as_str));
            }
            if r.rev < 1 || r.rev > t.rec.rev {
                return Err(format!(
                    "task {} pinned at rev {}, task is at rev {}",
                    r.id, r.rev, t.rec.rev
                ));
            }
        }
        // A design baseline already pins every active criterion. Without
        // one, an added requirement must still invalidate an incomplete
        // plan before readiness or phase_done can skip implementation.
        if !binds_baseline
            && let Some(c) = self
                .active_criteria()
                .into_iter()
                .find(|c| c.data.required && !covered.contains(c.rec.id.as_str()))
        {
            return Err(format!(
                "no planned task covers required criterion {}",
                c.rec.id
            ));
        }
        if let Some(t) = self.live_tasks().into_iter().find(|t| {
            t.data.corrects_finding.is_empty()
                && t.data.phase.is_empty()
                && !pinned.contains(t.rec.id.as_str())
        }) {
            return Err(format!("task {} is not in the plan", t.rec.id));
        }
        Ok(())
    }

    /// The latest plan (highest round first) that is in state approved,
    /// [`Board::plan_current`], built on the [`Board::approved_baseline`],
    /// and has a current approve-verdict approval from the architect or the
    /// user.
    pub fn approved_plan(&self) -> Option<&Plan> {
        let ab = if self.binds_baseline() {
            Some(self.approved_baseline()?.rec.id.as_str())
        } else {
            None
        };
        by_round_desc(&self.plans, |x| x.data.round, |x| &x.rec)
            .into_iter()
            .find(|p| {
                p.state == PlanState::Approved
                    && ab.is_none_or(|id| p.data.baseline.id == id)
                    && self.plan_current(p)
                    && has_persona(
                        &self.current_approvals(&p.rec.id),
                        &[Persona::Architect, Persona::User, Persona::Coordinator],
                    )
            })
    }

    /// Whether plans pin a design baseline: the plan has a design phase
    /// (always while selecting, so nothing is judged without one).
    pub fn binds_baseline(&self) -> bool {
        self.plan()
            .is_none_or(|p| p.has(accord_plan::PhaseKind::Design))
    }

    // ------------------------------------------------------------ task

    /// Whether a task is in state approved with a non-empty
    /// `candidate_commit` AND has a current approve-verdict approval from a
    /// reviewer (or the user) for exactly that commit.
    pub fn task_approved(&self, t: &Task) -> bool {
        if t.state != TaskState::Approved || t.data.candidate_commit.is_empty() {
            return false;
        }
        self.current_approvals(&t.rec.id).iter().any(|a| {
            matches!(
                a.data.persona,
                Persona::Reviewer | Persona::User | Persona::Coordinator
            ) && a.data.candidate_commit == t.data.candidate_commit
        })
    }

    // ------------------------------------------------------------ candidate

    /// Whether the integration outcome meets the plan's build requirement.
    /// Verification can still target this candidate while corrective tasks
    /// are underway, so this check does not compare the live task list.
    pub fn candidate_integrated(&self, c: &Candidate) -> bool {
        match (c.state, c.data.build_result) {
            (CandidateState::Built, BuildResult::Pass) => true,
            (CandidateState::Merged, BuildResult::Skipped) => self
                .plan()
                .is_some_and(|p| !p.has(accord_plan::PhaseKind::Integrate)),
            _ => false,
        }
    }

    /// Whether a candidate is integrated and its task list matches
    /// exactly the set of non-cancelled tasks, each of which is
    /// [`Board::task_approved`], listed once with commit equal to the task's
    /// current `candidate_commit` and `1 ≤ rev ≤` the task's current rev.
    pub fn candidate_current(&self, c: &Candidate) -> bool {
        self.candidate_currency(c).is_ok()
    }

    /// [`Board::candidate_current`] with a human reason when not current.
    pub fn candidate_currency(&self, c: &Candidate) -> Result<(), String> {
        if !self.candidate_integrated(c) {
            if c.state == CandidateState::Merged {
                return Err("no passing build was recorded for the integration phase".into());
            }
            return Err(format!("candidate is {}", c.state));
        }
        let mut listed: HashMap<&str, &TaskCommit> = HashMap::new();
        for tc in &c.data.tasks {
            if listed.insert(tc.task_id.as_str(), tc).is_some() {
                return Err(format!("task {} listed twice", tc.task_id));
            }
        }
        let live = self.live_tasks();
        for t in &live {
            let Some(tc) = listed.get(t.rec.id.as_str()) else {
                return Err(format!("task {} is not included", t.rec.id));
            };
            if !self.task_approved(t) {
                return Err(format!(
                    "task {} is not approved at its current commit",
                    t.rec.id
                ));
            }
            if tc.commit != t.data.candidate_commit {
                return Err(format!(
                    "includes task {} at {}, approved commit is {}",
                    t.rec.id,
                    short(&tc.commit),
                    short(&t.data.candidate_commit)
                ));
            }
            if tc.rev < 1 || tc.rev > t.rec.rev {
                return Err(format!(
                    "includes task {} at rev {}, task is at rev {}",
                    t.rec.id, tc.rev, t.rec.rev
                ));
            }
        }
        if listed.len() != live.len() {
            for tc in &c.data.tasks {
                if self
                    .task_by_id(&tc.task_id)
                    .is_none_or(|t| t.state == TaskState::Cancelled)
                {
                    return Err(format!(
                        "includes task {} which is missing or cancelled",
                        tc.task_id
                    ));
                }
            }
        }
        Ok(())
    }

    /// The newest candidate that is [`Board::candidate_current`].
    pub fn current_candidate(&self) -> Option<&Candidate> {
        self.candidates
            .iter()
            .rev()
            .find(|c| self.candidate_current(c))
    }

    // ------------------------------------------------------------ evidence

    /// Split the active criteria using the same evidence rule for scheduling,
    /// the launch prompt and live check-in. Partial reports leave the
    /// verification snapshot intact while reducing the remaining work.
    pub fn verification_criteria(&self, candidate: &Candidate) -> VerificationCriteria<'_> {
        let checked: HashSet<_> = self
            .evidence()
            .iter()
            .filter(|e| self.evidence_current_for(e, candidate))
            .map(|e| e.data.criterion.id.as_str())
            .collect();
        let (verified, remaining) = self
            .active_criteria()
            .into_iter()
            .partition(|c| checked.contains(c.rec.id.as_str()));
        VerificationCriteria {
            remaining,
            verified,
        }
    }

    /// Whether evidence is for the current revision of an active criterion
    /// AND for the current candidate (ID and commit).
    pub fn evidence_current(&self, e: &Evidence) -> bool {
        self.current_candidate()
            .is_some_and(|cand| self.evidence_current_for(e, cand))
    }

    /// Whether this evidence matches the candidate, criterion revision and environment.
    pub fn evidence_current_for(&self, e: &Evidence, cand: &Candidate) -> bool {
        let Some(c) = self.criterion_by_id(&e.data.criterion.id) else {
            return false;
        };
        c.state == CriterionState::Active
            && c.rec.rev == e.data.criterion.rev
            && e.data.candidate_id == cand.rec.id
            && e.data.candidate_commit == cand.data.commit
            && e.data.environment_key == self.verification_env_key()
    }
}
