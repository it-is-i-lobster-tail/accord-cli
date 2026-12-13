package board

import (
	"fmt"
	"sort"
	"strings"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// Acceptance statuses, in priority order (first match wins).
const (
	StatusBlocked         = "blocked"
	StatusFailed          = "failed"
	StatusMissingWork     = "missing_work"
	StatusStaleEvidence   = "stale_evidence"
	StatusMissingEvidence = "missing_evidence"
	StatusSatisfied       = "satisfied"
)

// Statuses lists the acceptance statuses in priority order.
var Statuses = []string{StatusBlocked, StatusFailed, StatusMissingWork, StatusStaleEvidence, StatusMissingEvidence, StatusSatisfied}

// CriterionStatus is the acceptance verdict for one active criterion.
type CriterionStatus struct {
	CriterionID string   `json:"criterion_id"`
	Rev         int      `json:"rev"`
	Text        string   `json:"text"`
	Required    bool     `json:"required"`
	Check       string   `json:"check"`
	Status      string   `json:"status"`
	Reason      string   `json:"reason"`
	TaskIDs     []string `json:"task_ids"`
	// EvidenceID is the newest current evidence the verdict rests on (set for
	// failed and satisfied).
	EvidenceID string `json:"evidence_id,omitempty"`
	// Excepted is true when an accepted exception names this criterion.
	Excepted    bool   `json:"excepted"`
	ExceptionID string `json:"exception_id,omitempty"`
}

// Acceptance evaluates every active criterion (removed criteria are ignored),
// in criterion creation order, against the table in ARCHITECTURE.md:
//
//	blocked          a linked task is blocked/escalated, or an open question blocks it
//	failed           newest evidence (current criterion rev) on the newest
//	                 non-superseded built candidate is fail, even while
//	                 corrective work makes that candidate no longer current
//	missing_work     no linked task, a linked task not approved, or no current built candidate
//	stale_evidence   evidence exists but none is current
//	missing_evidence integrated, no evidence at all
//	satisfied        newest current evidence is pass
//
// Linked tasks are non-cancelled tasks listing the criterion (corrective
// tasks included). A question blocks a criterion when it is open and its
// Blocks or SubjectID names the criterion or a linked task; objective-wide
// questions (empty Blocks) are reported as a readiness gap of their own and do
// not flip every criterion to blocked. "Newest" evidence = highest created_at,
// then highest ID. A fail on newest current evidence is failed regardless of
// approvals or older passes (Invariant 8).
func (b *Board) Acceptance() []CriterionStatus {
	cand, hasCand := b.CurrentCandidate()
	out := []CriterionStatus{}
	for _, c := range b.ActiveCriteria() {
		out = append(out, b.criterionStatus(c, cand, hasCand))
	}
	return out
}

// CriterionAcceptance evaluates one criterion (false if not active).
func (b *Board) CriterionAcceptance(id string) (CriterionStatus, bool) {
	c, ok := b.CriterionByID(id)
	if !ok || c.Rec.State != model.CritActive {
		return CriterionStatus{}, false
	}
	cand, hasCand := b.CurrentCandidate()
	return b.criterionStatus(c, cand, hasCand), true
}

func (b *Board) criterionStatus(c Criterion, cand Candidate, hasCand bool) CriterionStatus {
	id := c.Rec.ID
	cs := CriterionStatus{
		CriterionID: id, Rev: c.Rec.Rev, Text: c.Data.Text, Required: c.Data.Required,
		Check: c.Data.Check, TaskIDs: []string{},
	}
	if ex, ok := b.ExceptionCovering(id); ok {
		cs.Excepted, cs.ExceptionID = true, ex.Rec.ID
	}
	linked := b.LinkedTasks(id)
	for _, t := range linked {
		cs.TaskIDs = append(cs.TaskIDs, t.Rec.ID)
	}
	set := func(status, reason string) CriterionStatus {
		cs.Status, cs.Reason = status, reason
		return cs
	}

	// blocked
	var why []string
	for _, t := range linked {
		switch t.Rec.State {
		case model.TaskBlocked:
			why = append(why, fmt.Sprintf("task %s (%q) is blocked%s", t.Rec.ID, t.Data.Title, colon(t.Data.Blocker)))
		case model.TaskEscalated:
			why = append(why, fmt.Sprintf("task %s (%q) is escalated to you after %d review cycles", t.Rec.ID, t.Data.Title, t.Data.ReviewCycles))
		}
	}
	for _, q := range b.OpenQuestions() {
		if b.questionBlocksCriterion(q, id, linked) {
			why = append(why, fmt.Sprintf("open question %s (%q) blocks it", q.Rec.ID, q.Data.Title))
		}
	}
	if len(why) > 0 {
		return set(StatusBlocked, capitalize(strings.Join(why, "; "))+".")
	}

	// failed: the newest evidence for the current criterion rev on the newest
	// non-superseded built candidate is a fail. Candidates are superseded only
	// by a newer candidate.record, so no newer built candidate (with or without
	// passing evidence) can exist; while corrective work is pending that
	// candidate is no longer current, but the failure stays visible.
	if lc, ok := b.latestBuiltCandidate(); ok {
		var newest Evidence
		found := false
		for _, e := range b.EvidenceFor(id) {
			if b.evidenceCurrentFor(e, lc) && (!found || newerEvidence(e, newest)) {
				newest, found = e, true
			}
		}
		if found && newest.Data.Result == model.ResultFail {
			cs.EvidenceID = newest.Rec.ID
			reason := fmt.Sprintf("The check failed on candidate %s/%s per evidence %s%s.",
				lc.Rec.ID, short(lc.Data.Commit), newest.Rec.ID, colon(truncate(newest.Data.Details, 160)))
			var fixes []string
			for _, t := range linked {
				if t.Data.CorrectsFinding != "" && !b.TaskApproved(t) {
					fixes = append(fixes, t.Rec.ID)
				}
			}
			if len(fixes) > 0 {
				reason += fmt.Sprintf(" Corrective task %s is in progress.", strings.Join(fixes, ", "))
			}
			return set(StatusFailed, reason)
		}
	}

	// missing_work
	if len(linked) == 0 {
		return set(StatusMissingWork, "No task serves this criterion.")
	}
	var notApproved []string
	for _, t := range linked {
		if !b.TaskApproved(t) {
			notApproved = append(notApproved, fmt.Sprintf("%s (%s)", t.Rec.ID, t.Rec.State))
		}
	}
	if len(notApproved) > 0 {
		return set(StatusMissingWork, "Not yet approved at its current commit: task "+strings.Join(notApproved, ", task ")+".")
	}
	if !hasCand {
		return set(StatusMissingWork, "Linked tasks are approved but no current built candidate integrates them.")
	}

	// evidence
	all := b.EvidenceFor(id)
	var cur []Evidence
	for _, e := range all {
		if b.evidenceCurrentFor(e, cand) {
			cur = append(cur, e)
		}
	}
	if len(cur) > 0 {
		newest := cur[0]
		for _, e := range cur[1:] {
			if newerEvidence(e, newest) {
				newest = e
			}
		}
		cs.EvidenceID = newest.Rec.ID
		where := fmt.Sprintf("candidate %s (commit %s)", cand.Rec.ID, short(cand.Data.Commit))
		if newest.Data.Result == model.ResultPass {
			return set(StatusSatisfied, fmt.Sprintf("Passed on %s per evidence %s.", where, newest.Rec.ID))
		}
		// Unreachable in practice (the current candidate is the newest built
		// one, handled above); kept so a non-pass never reads satisfied.
		return set(StatusFailed, fmt.Sprintf("Newest current evidence %s on %s is %q%s.",
			newest.Rec.ID, where, newest.Data.Result, colon(truncate(newest.Data.Details, 160))))
	}
	if len(all) > 0 {
		return set(StatusStaleEvidence, fmt.Sprintf("%d evidence record(s) exist but none is for criterion rev %d on current candidate %s.",
			len(all), c.Rec.Rev, cand.Rec.ID))
	}
	return set(StatusMissingEvidence, fmt.Sprintf("Work is integrated in candidate %s but no evidence has been recorded.", cand.Rec.ID))
}

// latestBuiltCandidate returns the newest candidate that is built (not
// superseded or build_failed), current or not.
func (b *Board) latestBuiltCandidate() (Candidate, bool) {
	for i := len(b.candidates) - 1; i >= 0; i-- {
		if b.candidates[i].Rec.State == model.CandidateBuilt {
			return b.candidates[i], true
		}
	}
	return Candidate{}, false
}

// newerEvidence orders by created_at, then ID.
func newerEvidence(a, b Evidence) bool {
	if !a.Rec.CreatedAt.Equal(b.Rec.CreatedAt) {
		return a.Rec.CreatedAt.After(b.Rec.CreatedAt)
	}
	return a.Rec.ID > b.Rec.ID
}

func (b *Board) questionBlocksCriterion(q Question, critID string, linked []Task) bool {
	names := func(id string) bool { return contains(q.Data.Blocks, id) || q.Data.SubjectID == id }
	if names(critID) {
		return true
	}
	for _, t := range linked {
		if names(t.Rec.ID) {
			return true
		}
	}
	return false
}

// ---------------------------------------------------------------- blocking helpers

// OpenQuestions returns questions in state open.
func (b *Board) OpenQuestions() []Question {
	var out []Question
	for _, q := range b.questions {
		if q.Rec.State == model.QuestionOpen {
			out = append(out, q)
		}
	}
	return out
}

// ObjectiveWideQuestionOpen reports whether an open question has empty
// Blocks (the whole objective waits; advance creates no new jobs).
func (b *Board) ObjectiveWideQuestionOpen() bool {
	for _, q := range b.OpenQuestions() {
		if len(q.Data.Blocks) == 0 {
			return true
		}
	}
	return false
}

// TaskBlockedByQuestion reports whether an open question names the task (in
// Blocks or as SubjectID) or names one of the criteria the task serves.
// Objective-wide questions are NOT counted; check ObjectiveWideQuestionOpen.
func (b *Board) TaskBlockedByQuestion(taskID string) bool {
	return len(b.QuestionsBlockingTask(taskID)) > 0
}

// QuestionsBlockingTask returns the open questions TaskBlockedByQuestion sees.
func (b *Board) QuestionsBlockingTask(taskID string) []Question {
	t, _ := b.TaskByID(taskID)
	var out []Question
	for _, q := range b.OpenQuestions() {
		hit := contains(q.Data.Blocks, taskID) || q.Data.SubjectID == taskID
		for _, c := range t.Data.Criteria {
			hit = hit || contains(q.Data.Blocks, c)
		}
		if hit {
			out = append(out, q)
		}
	}
	return out
}

// BlockingFindings returns findings of severity blocking in state open or
// routed (i.e. not resolved, accepted or dismissed).
func (b *Board) BlockingFindings() []Finding {
	var out []Finding
	for _, f := range b.findings {
		if f.Data.Severity == model.SeverityBlocking &&
			(f.Rec.State == model.FindingOpen || f.Rec.State == model.FindingRouted) {
			out = append(out, f)
		}
	}
	return out
}

// ---------------------------------------------------------------- readiness

// Gap kinds. Only criterion and finding gaps can be covered by an exception.
const (
	GapDesign    = "design"    // no current approved baseline
	GapPlan      = "plan"      // no current approved plan
	GapTask      = "task"      // a non-cancelled task is not approved at its current commit
	GapCandidate = "candidate" // no current built candidate
	GapQuestion  = "question"  // an open question
	GapCriterion = "criterion" // a required active criterion is not satisfied
	GapFinding   = "finding"   // an open/routed blocking finding
)

// Gap is one reason the objective is not ready.
type Gap struct {
	Kind     string `json:"kind"`
	RecordID string `json:"record_id,omitempty"`
	Message  string `json:"message"`
	// Exceptable is true for criterion and finding gaps only.
	Exceptable bool `json:"exceptable"`
	// ExceptionID names the accepted exception covering this gap, if any.
	ExceptionID string `json:"exception_id,omitempty"`
}

// Readiness computes the completion verdict and enumerates every gap:
//
//	ready ⇔ no gaps;
//	ready_with_accepted_exceptions ⇔ every gap is a criterion or finding gap
//	  named by an accepted exception;
//	not_ready otherwise.
//
// Structural gaps (design, plan, task, candidate, question) can never be
// excepted. Non-required criteria never produce gaps; removed criteria are
// ignored. A failing required criterion is always a gap: no approval can
// remove it, only an explicit user exception can cover it (and then the
// verdict is ready_with_accepted_exceptions, never ready).
func (b *Board) Readiness() (model.Readiness, []Gap) {
	gaps := []Gap{}
	if _, ok := b.ApprovedBaseline(); !ok {
		msg := "No approved current design baseline."
		if lb, ok := b.LatestBaseline(); ok {
			msg = fmt.Sprintf("No approved current design baseline (latest %s round %d is %s).", lb.Rec.ID, lb.Data.Round, lb.Rec.State)
			if lb.Rec.State == model.BaselineApproved && !b.BaselineCurrent(lb) {
				_, why := b.baselineCurrency(lb)
				msg = fmt.Sprintf("Approved baseline %s is no longer current: %s.", lb.Rec.ID, why)
			}
		}
		gaps = append(gaps, Gap{Kind: GapDesign, Message: msg})
	}
	if _, ok := b.ApprovedPlan(); !ok {
		msg := "No approved current plan."
		if lp, ok := b.LatestPlan(); ok {
			msg = fmt.Sprintf("No approved current plan (latest %s round %d is %s).", lp.Rec.ID, lp.Data.Round, lp.Rec.State)
		}
		gaps = append(gaps, Gap{Kind: GapPlan, Message: msg})
	}
	for _, t := range b.LiveTasks() {
		if !b.TaskApproved(t) {
			gaps = append(gaps, Gap{Kind: GapTask, RecordID: t.Rec.ID,
				Message: fmt.Sprintf("Task %s (%q) is %s, not approved at its current commit.", t.Rec.ID, t.Data.Title, t.Rec.State)})
		}
	}
	if _, ok := b.CurrentCandidate(); !ok {
		gaps = append(gaps, Gap{Kind: GapCandidate, Message: "No current built candidate integrating every approved task."})
	}
	for _, q := range b.OpenQuestions() {
		gaps = append(gaps, Gap{Kind: GapQuestion, RecordID: q.Rec.ID, Message: fmt.Sprintf("Open question %s: %s", q.Rec.ID, q.Data.Title)})
	}
	for _, cs := range b.Acceptance() {
		if !cs.Required || cs.Status == StatusSatisfied {
			continue
		}
		gaps = append(gaps, Gap{Kind: GapCriterion, RecordID: cs.CriterionID, Exceptable: true, ExceptionID: cs.ExceptionID,
			Message: fmt.Sprintf("Required criterion %s is %s: %s", cs.CriterionID, cs.Status, cs.Reason)})
	}
	for _, f := range b.BlockingFindings() {
		g := Gap{Kind: GapFinding, RecordID: f.Rec.ID, Exceptable: true,
			Message: fmt.Sprintf("Blocking %s finding %s (%q) is %s.", f.Data.Route, f.Rec.ID, f.Data.Title, f.Rec.State)}
		if ex, ok := b.ExceptionCovering(f.Rec.ID); ok {
			g.ExceptionID = ex.Rec.ID
		}
		gaps = append(gaps, g)
	}
	if len(gaps) == 0 {
		return model.Ready, gaps
	}
	for _, g := range gaps {
		if !g.Exceptable || g.ExceptionID == "" {
			return model.NotReady, gaps
		}
	}
	return model.ReadyWithExceptions, gaps
}

// Phase derives the phase from the records:
//
//	research        no current brief
//	design          no ApprovedBaseline
//	planning        no ApprovedPlan
//	implementation  some non-cancelled task is not TaskApproved
//	integration     no CurrentCandidate
//	verification    Readiness is not_ready
//	done            otherwise
func (b *Board) Phase() model.Phase {
	if !b.HasCurrentBrief() {
		return model.PhaseResearch
	}
	if _, ok := b.ApprovedBaseline(); !ok {
		return model.PhaseDesign
	}
	if _, ok := b.ApprovedPlan(); !ok {
		return model.PhasePlanning
	}
	for _, t := range b.LiveTasks() {
		if !b.TaskApproved(t) {
			return model.PhaseImplementation
		}
	}
	if _, ok := b.CurrentCandidate(); !ok {
		return model.PhaseIntegration
	}
	if r, _ := b.Readiness(); r == model.NotReady {
		return model.PhaseVerification
	}
	return model.PhaseDone
}

// ---------------------------------------------------------------- small helpers

func short(commit string) string {
	if len(commit) > 12 {
		return commit[:12]
	}
	return commit
}

func orNone(s string) string {
	if s == "" {
		return "(none)"
	}
	return s
}

func colon(s string) string {
	if s == "" {
		return ""
	}
	return ": " + s
}

func capitalize(s string) string {
	if s == "" {
		return s
	}
	return strings.ToUpper(s[:1]) + s[1:]
}

// truncate shortens s to at most n runes, adding "…" when cut.
func truncate(s string, n int) string {
	s = strings.TrimSpace(s)
	r := []rune(s)
	if len(r) <= n {
		return s
	}
	return strings.TrimSpace(string(r[:n-1])) + "…"
}

func sortedKeys[V any](m map[string]V) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

func sortByRoundDesc[W any](list []W, key func(W) (int, model.Record)) {
	sort.SliceStable(list, func(i, j int) bool {
		ri, a := key(list[i])
		rj, c := key(list[j])
		if ri != rj {
			return ri > rj
		}
		return less(c, a)
	})
}
