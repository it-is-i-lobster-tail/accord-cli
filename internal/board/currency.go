package board

import (
	"fmt"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// # Approval currency (Invariant 7)
//
// A record's Rev increments on every change, including state-only
// transitions the coordinator makes itself (baseline proposed→approved, task
// in_review→approved, …). Comparing a.Target.Rev to the target's current Rev
// with == would therefore make every approval stale the moment the
// coordinator acts on it. Instead approvals bind to the target's CONTENT, and
// content identity is defined per target kind as follows. This is the only
// place the rule is implemented; the coordinator must not re-implement it.
//
// An approval a is current ⇔ all of:
//
//  1. a's record state is "recorded";
//  2. the target record exists, its kind equals a.TargetKind;
//  3. 1 ≤ a.Target.Rev ≤ target.Rev (the approval judged a revision of this
//     record that exists; the coordinator's gate already required
//     a.Target.Rev == target.Rev at submission time);
//  4. the target's content is unchanged since that revision, decided per kind:
//     - baseline: content-immutable by contract. Current while the baseline is
//     not superseded AND BaselineCurrent holds (every pinned section and
//     criterion revision is still the current one and the pinned sets equal
//     the current sets). A section.put/remove or criterion update/remove thus
//     reopens the approvals at once — even before the coordinator flips the
//     baseline to superseded.
//     - plan: content-immutable. Current while the plan is not superseded AND
//     PlanCurrent holds.
//     - task: bound to the commit. a.CandidateCommit must be non-empty and
//     equal the task's current CandidateCommit, and the task must not be
//     planned/pending/cancelled (states in which no submitted commit is under
//     judgment). COORDINATOR OBLIGATION: any change to a task's content
//     (Title, Description, Criteria, Deps, Tests) must clear or replace its
//     CandidateCommit (or be a new task record) — the work has to be redone
//     anyway — so that the change reopens its approvals here. State-only
//     transitions and bookkeeping fields (Summary, ReviewCycles, Branch,
//     Worktree, Blocker) keep approvals current.
//     - candidate: content-immutable. Current while the candidate is not
//     superseded and (if a.CandidateCommit is set) it equals the
//     candidate's Commit.
//
// The verdict does not matter for currency: a current challenge is current
// dissent. Persona requirements (who must approve what) are applied by the
// gate judgments (ApprovedBaseline, ApprovedPlan, TaskApproved), not here.
// Stale approvals keep their content; the coordinator flips them to
// "reopened" (see StaleApprovals).

// ApprovalCurrent reports whether an approval is current (see the rule above).
func (b *Board) ApprovalCurrent(a Approval) bool {
	ok, _ := b.ApprovalCurrency(a)
	return ok
}

// ApprovalCurrency is ApprovalCurrent plus a human reason when not current.
func (b *Board) ApprovalCurrency(a Approval) (bool, string) {
	if a.Rec.State != model.ApprovalRecorded {
		return false, fmt.Sprintf("approval is %s", a.Rec.State)
	}
	t := a.Data.Target
	tr, ok := b.byID[t.ID]
	if !ok {
		return false, fmt.Sprintf("target %s no longer exists", t.ID)
	}
	if tr.Kind != a.Data.TargetKind {
		return false, fmt.Sprintf("target %s is a %s, approval says %s", t.ID, tr.Kind, a.Data.TargetKind)
	}
	if t.Rev < 1 || t.Rev > tr.Rev {
		return false, fmt.Sprintf("approval targets rev %d but %s is at rev %d", t.Rev, t.ID, tr.Rev)
	}
	switch tr.Kind {
	case model.KindBaseline:
		bl, _ := b.BaselineByID(t.ID)
		if ok, why := b.baselineCurrency(bl); !ok {
			return false, "baseline changed: " + why
		}
	case model.KindPlan:
		p, _ := b.PlanByID(t.ID)
		if ok, why := b.planCurrency(p); !ok {
			return false, "plan changed: " + why
		}
	case model.KindTask:
		tk, _ := b.TaskByID(t.ID)
		switch tk.Rec.State {
		case model.TaskPlanned, model.TaskPending, model.TaskCancelled:
			return false, fmt.Sprintf("task %s is %s", t.ID, tk.Rec.State)
		}
		if a.Data.CandidateCommit == "" {
			return false, "approval names no candidate commit"
		}
		if a.Data.CandidateCommit != tk.Data.CandidateCommit {
			return false, fmt.Sprintf("approved commit %s but task is now at %s",
				short(a.Data.CandidateCommit), orNone(short(tk.Data.CandidateCommit)))
		}
	case model.KindCandidate:
		c, _ := b.CandidateByID(t.ID)
		if c.Rec.State == model.CandidateSuperseded {
			return false, fmt.Sprintf("candidate %s is superseded", t.ID)
		}
		if a.Data.CandidateCommit != "" && a.Data.CandidateCommit != c.Data.Commit {
			return false, fmt.Sprintf("approved commit %s but candidate is %s", short(a.Data.CandidateCommit), short(c.Data.Commit))
		}
	default:
		return false, fmt.Sprintf("records of kind %s cannot be approved", tr.Kind)
	}
	return true, ""
}

// StaleApprovals returns approvals in state recorded that are no longer
// current. The coordinator flips each to "reopened" (content preserved).
func (b *Board) StaleApprovals() []Approval {
	var out []Approval
	for _, a := range b.approvals {
		if a.Rec.State == model.ApprovalRecorded && !b.ApprovalCurrent(a) {
			out = append(out, a)
		}
	}
	return out
}

// currentApprovals returns current approve-verdict approvals of target id.
func (b *Board) currentApprovals(id string) []Approval {
	var out []Approval
	for _, a := range b.ApprovalsFor(id) {
		if a.Data.Verdict == model.VerdictApprove && b.ApprovalCurrent(a) {
			out = append(out, a)
		}
	}
	return out
}

func hasPersona(as []Approval, ps ...model.Persona) bool {
	for _, a := range as {
		for _, p := range ps {
			if a.Data.Persona == p {
				return true
			}
		}
	}
	return false
}

// ---------------------------------------------------------------- baseline

// BaselineCurrent reports whether a baseline still describes the current
// design: it is not superseded, pins ≥1 section, every pinned section is
// current (not removed) at exactly the pinned rev and the pinned section set
// equals the set of current sections, and every pinned criterion is active at
// exactly the pinned rev and the pinned criterion set equals the active
// criteria. The pinned brief is NOT compared: per the gate rules a changed
// brief supersedes a baseline only via an assumption-routed finding, which the
// coordinator expresses by superseding the baseline.
func (b *Board) BaselineCurrent(bl Baseline) bool {
	ok, _ := b.baselineCurrency(bl)
	return ok
}

func (b *Board) baselineCurrency(bl Baseline) (bool, string) {
	if bl.Rec.ID == "" {
		return false, "no such baseline"
	}
	if bl.Rec.State == model.BaselineSuperseded {
		return false, "baseline is superseded"
	}
	if len(bl.Data.Sections) == 0 {
		return false, "baseline pins no sections"
	}
	cur := map[string]int{}
	for _, s := range b.CurrentSections() {
		cur[s.Rec.ID] = s.Rec.Rev
	}
	if ok, why := pinsMatch("section", bl.Data.Sections, cur); !ok {
		return false, why
	}
	cur = map[string]int{}
	for _, c := range b.ActiveCriteria() {
		cur[c.Rec.ID] = c.Rec.Rev
	}
	return pinsMatch("criterion", bl.Data.Criteria, cur)
}

func pinsMatch(what string, pins []model.Ref, cur map[string]int) (bool, string) {
	seen := map[string]bool{}
	for _, p := range pins {
		if seen[p.ID] {
			return false, fmt.Sprintf("%s %s pinned twice", what, p.ID)
		}
		seen[p.ID] = true
		rev, ok := cur[p.ID]
		if !ok {
			return false, fmt.Sprintf("pinned %s %s is removed or missing", what, p.ID)
		}
		if rev != p.Rev {
			return false, fmt.Sprintf("%s %s pinned at rev %d, now rev %d", what, p.ID, p.Rev, rev)
		}
	}
	for _, id := range sortedKeys(cur) {
		if !seen[id] {
			return false, fmt.Sprintf("%s %s is not pinned", what, id)
		}
	}
	return true, ""
}

// ApprovedBaseline returns the latest baseline (highest round first) that is
// in state approved, BaselineCurrent, and has current approve-verdict
// approvals from the architect (or the user) and from the challenger (or the
// user). A single user approval satisfies both slots.
func (b *Board) ApprovedBaseline() (Baseline, bool) {
	list := append([]Baseline(nil), b.baselines...)
	sortByRoundDesc(list, func(x Baseline) (int, model.Record) { return x.Data.Round, x.Rec })
	for _, bl := range list {
		if b.baselineApproved(bl) {
			return bl, true
		}
	}
	return Baseline{}, false
}

func (b *Board) baselineApproved(bl Baseline) bool {
	if bl.Rec.State != model.BaselineApproved || !b.BaselineCurrent(bl) {
		return false
	}
	as := b.currentApprovals(bl.Rec.ID)
	return hasPersona(as, model.PersonaArchitect, model.PersonaUser) &&
		hasPersona(as, model.PersonaChallenger, model.PersonaUser)
}

// ---------------------------------------------------------------- plan

// PlanCurrent reports whether a plan still matches the board: it is not
// superseded; its baseline exists, 1 ≤ Baseline.Rev ≤ the baseline's rev, and
// that baseline is BaselineCurrent; every pinned task exists with
// 1 ≤ Ref.Rev ≤ its current rev (task revs move with state, so only
// existence and order are checked; task content changes are caught via the
// commit, see the approval rule); and the pinned task IDs equal the set of
// non-cancelled tasks that are not corrective tasks (CorrectsFinding empty).
// Corrective tasks are created by the coordinator outside any plan.
// COORDINATOR OBLIGATION: tasks of an earlier plan that are not carried over
// must be cancelled.
func (b *Board) PlanCurrent(p Plan) bool {
	ok, _ := b.planCurrency(p)
	return ok
}

func (b *Board) planCurrency(p Plan) (bool, string) {
	if p.Rec.ID == "" {
		return false, "no such plan"
	}
	if p.Rec.State == model.PlanSuperseded {
		return false, "plan is superseded"
	}
	bl, ok := b.BaselineByID(p.Data.Baseline.ID)
	if !ok {
		return false, fmt.Sprintf("baseline %s does not exist", p.Data.Baseline.ID)
	}
	if p.Data.Baseline.Rev < 1 || p.Data.Baseline.Rev > bl.Rec.Rev {
		return false, fmt.Sprintf("plan pins baseline rev %d, baseline is at rev %d", p.Data.Baseline.Rev, bl.Rec.Rev)
	}
	if ok, why := b.baselineCurrency(bl); !ok {
		return false, "its baseline is not current: " + why
	}
	pinned := map[string]bool{}
	for _, r := range p.Data.Tasks {
		if pinned[r.ID] {
			return false, fmt.Sprintf("task %s pinned twice", r.ID)
		}
		pinned[r.ID] = true
		t, ok := b.TaskByID(r.ID)
		if !ok {
			return false, fmt.Sprintf("pinned task %s does not exist", r.ID)
		}
		if t.Rec.State == model.TaskCancelled {
			return false, fmt.Sprintf("pinned task %s is cancelled", r.ID)
		}
		if r.Rev < 1 || r.Rev > t.Rec.Rev {
			return false, fmt.Sprintf("task %s pinned at rev %d, task is at rev %d", r.ID, r.Rev, t.Rec.Rev)
		}
	}
	for _, t := range b.LiveTasks() {
		if t.Data.CorrectsFinding == "" && !pinned[t.Rec.ID] {
			return false, fmt.Sprintf("task %s is not in the plan", t.Rec.ID)
		}
	}
	return true, ""
}

// ApprovedPlan returns the latest plan (highest round first) that is in state
// approved, PlanCurrent, built on the ApprovedBaseline, and has a current
// approve-verdict approval from the architect or the user.
func (b *Board) ApprovedPlan() (Plan, bool) {
	ab, ok := b.ApprovedBaseline()
	if !ok {
		return Plan{}, false
	}
	list := append([]Plan(nil), b.plans...)
	sortByRoundDesc(list, func(x Plan) (int, model.Record) { return x.Data.Round, x.Rec })
	for _, p := range list {
		if p.Rec.State != model.PlanApproved || p.Data.Baseline.ID != ab.Rec.ID || !b.PlanCurrent(p) {
			continue
		}
		if hasPersona(b.currentApprovals(p.Rec.ID), model.PersonaArchitect, model.PersonaUser) {
			return p, true
		}
	}
	return Plan{}, false
}

// ---------------------------------------------------------------- task

// TaskApproved reports whether a task is in state approved with a non-empty
// CandidateCommit AND has a current approve-verdict approval from a reviewer
// (or the user) for exactly that commit.
func (b *Board) TaskApproved(t Task) bool {
	if t.Rec.State != model.TaskApproved || t.Data.CandidateCommit == "" {
		return false
	}
	for _, a := range b.currentApprovals(t.Rec.ID) {
		if (a.Data.Persona == model.PersonaReviewer || a.Data.Persona == model.PersonaUser) &&
			a.Data.CandidateCommit == t.Data.CandidateCommit {
			return true
		}
	}
	return false
}

// ---------------------------------------------------------------- candidate

// CandidateCurrent reports whether a candidate is in state built and its
// Tasks list matches exactly the set of non-cancelled tasks, each of which is
// TaskApproved, listed once with Commit equal to the task's current
// CandidateCommit and 1 ≤ Rev ≤ the task's current rev.
func (b *Board) CandidateCurrent(c Candidate) bool {
	ok, _ := b.candidateCurrency(c)
	return ok
}

func (b *Board) candidateCurrency(c Candidate) (bool, string) {
	if c.Rec.State != model.CandidateBuilt {
		return false, fmt.Sprintf("candidate is %s", c.Rec.State)
	}
	listed := map[string]model.TaskCommit{}
	for _, tc := range c.Data.Tasks {
		if _, dup := listed[tc.TaskID]; dup {
			return false, fmt.Sprintf("task %s listed twice", tc.TaskID)
		}
		listed[tc.TaskID] = tc
	}
	live := b.LiveTasks()
	for _, t := range live {
		tc, ok := listed[t.Rec.ID]
		if !ok {
			return false, fmt.Sprintf("task %s is not included", t.Rec.ID)
		}
		if !b.TaskApproved(t) {
			return false, fmt.Sprintf("task %s is not approved at its current commit", t.Rec.ID)
		}
		if tc.Commit != t.Data.CandidateCommit {
			return false, fmt.Sprintf("includes task %s at %s, approved commit is %s", t.Rec.ID, short(tc.Commit), short(t.Data.CandidateCommit))
		}
		if tc.Rev < 1 || tc.Rev > t.Rec.Rev {
			return false, fmt.Sprintf("includes task %s at rev %d, task is at rev %d", t.Rec.ID, tc.Rev, t.Rec.Rev)
		}
	}
	if len(listed) != len(live) {
		for _, tc := range c.Data.Tasks {
			if t, ok := b.TaskByID(tc.TaskID); !ok || t.Rec.State == model.TaskCancelled {
				return false, fmt.Sprintf("includes task %s which is missing or cancelled", tc.TaskID)
			}
		}
	}
	return true, ""
}

// CurrentCandidate returns the newest candidate that is CandidateCurrent.
func (b *Board) CurrentCandidate() (Candidate, bool) {
	for i := len(b.candidates) - 1; i >= 0; i-- {
		if b.CandidateCurrent(b.candidates[i]) {
			return b.candidates[i], true
		}
	}
	return Candidate{}, false
}

// ---------------------------------------------------------------- evidence

// EvidenceCurrent reports whether evidence is for the current revision of an
// active criterion AND for the current candidate (ID and commit).
func (b *Board) EvidenceCurrent(e Evidence) bool {
	cand, ok := b.CurrentCandidate()
	return ok && b.evidenceCurrentFor(e, cand)
}

func (b *Board) evidenceCurrentFor(e Evidence, cand Candidate) bool {
	c, ok := b.CriterionByID(e.Data.Criterion.ID)
	if !ok || c.Rec.State != model.CritActive || c.Rec.Rev != e.Data.Criterion.Rev {
		return false
	}
	return cand.Rec.ID != "" && e.Data.CandidateID == cand.Rec.ID && e.Data.CandidateCommit == cand.Data.Commit
}
