package board

import (
	"fmt"
	"strings"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// Views are JSON-marshalable structs meant to be read by an LLM in a chat app
// and relayed to the user. They carry IDs and revs (needed to act: answer a
// question, accept an exception, retry a job) plus short human strings. List
// views keep long bodies out; the design view is the one place section bodies
// appear.

// ViewNames lists the six views in display order.
var ViewNames = []string{api.ViewOverview, api.ViewDesign, api.ViewDecisions, api.ViewWork, api.ViewFindings, api.ViewAcceptance}

// View renders one of the six views by name.
func (b *Board) View(name string) (any, error) {
	switch name {
	case api.ViewOverview:
		return b.Overview(), nil
	case api.ViewDesign:
		return b.DesignView(), nil
	case api.ViewDecisions:
		return b.DecisionsView(), nil
	case api.ViewWork:
		return b.WorkView(), nil
	case api.ViewFindings:
		return b.FindingsView(), nil
	case api.ViewAcceptance:
		return b.AcceptanceView(), nil
	}
	return nil, api.Errorf(api.CodeInvalid, "unknown view %q (want one of %s)", name, strings.Join(ViewNames, ", "))
}

// ---------------------------------------------------------------- shared items

type RecordRef struct {
	ID    string `json:"id"`
	Rev   int    `json:"rev"`
	State string `json:"state,omitempty"`
}

func refOf(r model.Record) RecordRef { return RecordRef{ID: r.ID, Rev: r.Rev, State: r.State} }

type OptionItem struct {
	Key          string `json:"key"`
	Label        string `json:"label"`
	Consequences string `json:"consequences"`
}

type QuestionItem struct {
	ID             string        `json:"id"`
	Rev            int           `json:"rev"`
	State          string        `json:"state"`
	Title          string        `json:"title"`
	Context        string        `json:"context,omitempty"`
	Options        []OptionItem  `json:"options"`
	Recommendation string        `json:"recommendation,omitempty"`
	BlockedWork    []string      `json:"blocked_work"` // record IDs, or ["whole objective"]
	Escalation     string        `json:"escalation,omitempty"`
	SubjectID      string        `json:"subject_id,omitempty"`
	Source         string        `json:"source,omitempty"`
	Answer         *model.Answer `json:"answer,omitempty"`
	AnsweredLabel  string        `json:"answered_label,omitempty"`
}

func (b *Board) questionItem(q Question) QuestionItem {
	it := QuestionItem{
		ID: q.Rec.ID, Rev: q.Rec.Rev, State: q.Rec.State, Title: q.Data.Title, Context: q.Data.Context,
		Recommendation: q.Data.Recommendation, Escalation: q.Data.Escalation, SubjectID: q.Data.SubjectID,
		Source: q.Data.Source, Answer: q.Data.Answer, Options: []OptionItem{}, BlockedWork: []string{},
	}
	for _, o := range q.Data.Options {
		it.Options = append(it.Options, OptionItem(o))
		if q.Data.Answer != nil && q.Data.Answer.OptionKey == o.Key {
			it.AnsweredLabel = o.Label
		}
	}
	if len(q.Data.Blocks) == 0 {
		it.BlockedWork = append(it.BlockedWork, "whole objective")
	} else {
		it.BlockedWork = append(it.BlockedWork, q.Data.Blocks...)
	}
	return it
}

type FindingItem struct {
	ID               string   `json:"id"`
	Rev              int      `json:"rev"`
	State            string   `json:"state"`
	Title            string   `json:"title"`
	Detail           string   `json:"detail,omitempty"` // truncated
	Route            string   `json:"route"`
	Severity         string   `json:"severity"`
	Criteria         []string `json:"criteria,omitempty"`
	TaskID           string   `json:"task_id,omitempty"`
	CandidateID      string   `json:"candidate_id,omitempty"`
	Source           string   `json:"source,omitempty"`
	CorrectiveTaskID string   `json:"corrective_task_id,omitempty"`
	QuestionID       string   `json:"question_id,omitempty"`
	Resolution       string   `json:"resolution,omitempty"`
	ExceptionID      string   `json:"exception_id,omitempty"`
}

func (b *Board) findingItem(f Finding) FindingItem {
	it := FindingItem{
		ID: f.Rec.ID, Rev: f.Rec.Rev, State: f.Rec.State, Title: f.Data.Title, Detail: truncate(f.Data.Detail, 240),
		Route: f.Data.Route, Severity: f.Data.Severity, Criteria: f.Data.Criteria, TaskID: f.Data.TaskID,
		CandidateID: f.Data.CandidateID, Source: f.Data.Source, CorrectiveTaskID: f.Data.CorrectiveTaskID,
		QuestionID: f.Data.QuestionID, Resolution: truncate(f.Data.Resolution, 240),
	}
	if ex, ok := b.ExceptionCovering(f.Rec.ID); ok {
		it.ExceptionID = ex.Rec.ID
	}
	return it
}

type JobItem struct {
	ID           string `json:"id"`
	Kind         string `json:"kind"`
	State        string `json:"state"`
	SubjectID    string `json:"subject_id"`
	SubjectRev   int    `json:"subject_rev"`
	Round        int    `json:"round"`
	Attempts     string `json:"attempts"` // "n/max"
	Persona      string `json:"persona"`
	AssignmentID string `json:"assignment_id,omitempty"`
	Provider     string `json:"provider,omitempty"`
	Model        string `json:"model,omitempty"`
	NotBefore    string `json:"not_before,omitempty"`
	Error        string `json:"error,omitempty"`
}

func (b *Board) jobItem(j model.Job) JobItem {
	it := JobItem{
		ID: j.ID, Kind: string(j.Kind), State: j.State, SubjectID: j.SubjectID, SubjectRev: j.SubjectRev,
		Round: j.Round, Attempts: fmt.Sprintf("%d/%d", j.Attempts, j.MaxAttempts),
		Persona: string(model.JobPersona[j.Kind]), AssignmentID: j.AssignmentID, Error: truncate(j.Error, 200),
	}
	if a, ok := b.assignments[j.AssignmentID]; ok {
		it.Provider, it.Model = a.Provider, a.Model
		if a.Persona != "" {
			it.Persona = string(a.Persona)
		}
	}
	if j.State == model.JobQueued && !j.NotBefore.IsZero() {
		it.NotBefore = j.NotBefore.UTC().Format(time.RFC3339)
	}
	return it
}

type AttemptItem struct {
	ID      string  `json:"id"`
	N       int     `json:"n"`
	State   string  `json:"state"`
	Started string  `json:"started_at,omitempty"`
	Ended   string  `json:"ended_at,omitempty"`
	CostUSD float64 `json:"cost_usd"`
	Error   string  `json:"error,omitempty"`
	LogSHA  string  `json:"log_sha256,omitempty"`
}

func attemptItem(a model.Attempt) AttemptItem {
	it := AttemptItem{ID: a.ID, N: a.N, State: a.State, CostUSD: a.CostUSD, Error: truncate(a.Error, 200)}
	if !a.StartedAt.IsZero() {
		it.Started = a.StartedAt.UTC().Format(time.RFC3339)
	}
	if !a.EndedAt.IsZero() {
		it.Ended = a.EndedAt.UTC().Format(time.RFC3339)
	}
	if a.Log != nil {
		it.LogSHA = a.Log.SHA256
	}
	return it
}

func isActiveJob(j model.Job) bool { return j.State == model.JobQueued || j.State == model.JobRunning }

// ---------------------------------------------------------------- overview

type Budget struct {
	Attempts    int     `json:"attempts"`
	MaxAttempts int     `json:"max_attempts"`
	CostUSD     float64 `json:"cost_usd"`
	MaxCostUSD  float64 `json:"max_cost_usd"` // 0 = unlimited
}

type OverviewView struct {
	View             string          `json:"view"`
	ObjectiveID      string          `json:"objective_id"`
	Rev              int             `json:"rev"`
	Title            string          `json:"title"`
	Phase            model.Phase     `json:"phase"`        // derived from records
	StoredPhase      model.Phase     `json:"stored_phase"` // as recorded on the objective
	State            string          `json:"state"`
	StatusReason     string          `json:"status_reason,omitempty"`
	Readiness        model.Readiness `json:"readiness"`
	CriteriaByStatus map[string]int  `json:"criteria_by_status"` // active criteria
	RequiredCriteria int             `json:"required_criteria"`
	OpenQuestions    []QuestionItem  `json:"open_questions"`
	BlockingFindings []FindingItem   `json:"blocking_findings"`
	Jobs             []JobItem       `json:"jobs"` // queued and running
	Budget           Budget          `json:"budget"`
	Gaps             []Gap           `json:"gaps"`
	Next             string          `json:"next"`
	Cursor           int64           `json:"cursor"`
}

// Overview renders the overview view.
func (b *Board) Overview() OverviewView {
	o := b.s.Objective
	ready, gaps := b.Readiness()
	v := OverviewView{
		View: api.ViewOverview, ObjectiveID: o.ID, Rev: o.Rev, Title: b.obj.Title, Phase: b.Phase(),
		StoredPhase: b.obj.Phase, State: o.State, StatusReason: b.obj.StatusReason, Readiness: ready,
		CriteriaByStatus: map[string]int{}, OpenQuestions: []QuestionItem{}, BlockingFindings: []FindingItem{},
		Jobs: []JobItem{}, Gaps: gaps, Cursor: b.s.Cursor,
	}
	for _, s := range Statuses {
		v.CriteriaByStatus[s] = 0
	}
	for _, cs := range b.Acceptance() {
		v.CriteriaByStatus[cs.Status]++
		if cs.Required {
			v.RequiredCriteria++
		}
	}
	for _, q := range b.OpenQuestions() {
		v.OpenQuestions = append(v.OpenQuestions, b.questionItem(q))
	}
	for _, f := range b.BlockingFindings() {
		v.BlockingFindings = append(v.BlockingFindings, b.findingItem(f))
	}
	for _, j := range b.s.Jobs {
		if isActiveJob(j) {
			v.Jobs = append(v.Jobs, b.jobItem(j))
		}
	}
	v.Budget = b.budget()
	v.Next = b.next(v.Phase, ready)
	return v
}

// budget uses the best available accounting: the larger of the assignment
// totals and the attempt rows (attempts are optional in State).
func (b *Board) budget() Budget {
	bu := Budget{MaxAttempts: b.s.Limits.MaxObjectiveAttempts, MaxCostUSD: b.s.Limits.MaxObjectiveCostUSD}
	var n int
	var cost float64
	for _, a := range b.s.Assignments {
		n += a.Attempts
		cost += a.CostUSD
	}
	var cost2 float64
	for _, a := range b.s.Attempts {
		cost2 += a.CostUSD
	}
	bu.Attempts = max(n, len(b.s.Attempts))
	bu.CostUSD = max(cost, cost2)
	return bu
}

func (b *Board) activeJobOf(kind model.JobKind) (model.Job, bool) {
	for _, j := range b.s.Jobs {
		if j.Kind == kind && isActiveJob(j) {
			return j, true
		}
	}
	return model.Job{}, false
}

// next is one sentence on what happens next / what is needed from the user.
func (b *Board) next(phase model.Phase, ready model.Readiness) string {
	o := b.s.Objective
	switch o.State {
	case model.ObjCancelled:
		return "The objective is cancelled; nothing further will run."
	case model.ObjCompleted:
		if ready == model.ReadyWithExceptions {
			return "Complete with accepted exceptions; nothing further is needed."
		}
		return "Complete; every required criterion is satisfied on the current candidate."
	case model.ObjPaused:
		return "Paused by you; resume the objective to continue."
	case model.ObjFailed:
		return "Failed" + colon(b.obj.StatusReason) + "; retry the failed job or cancel the objective."
	case model.ObjBlocked:
		return "Blocked" + colon(b.obj.StatusReason) + "."
	}
	if qs := b.OpenQuestions(); len(qs) > 0 {
		titles := make([]string, 0, len(qs))
		for _, q := range qs {
			titles = append(titles, fmt.Sprintf("%s (%q)", q.Rec.ID, q.Data.Title))
		}
		return fmt.Sprintf("Waiting for your answer to %d question(s): %s.", len(qs), strings.Join(titles, ", "))
	}
	lim := b.s.Limits
	switch phase {
	case model.PhaseResearch:
		return "A researcher is preparing the research brief."
	case model.PhaseDesign:
		lb, ok := b.LatestBaseline()
		switch {
		case !ok:
			return fmt.Sprintf("The architect is drafting the design (round 1/%d).", lim.MaxDesignRounds)
		case lb.Rec.State == model.BaselineProposed:
			return fmt.Sprintf("The challenger is reviewing baseline %s rev %d (round %d/%d).", lb.Rec.ID, lb.Rec.Rev, lb.Data.Round, lim.MaxDesignRounds)
		default:
			return fmt.Sprintf("The architect is revising the design after baseline %s was %s (next round %d/%d).", lb.Rec.ID, lb.Rec.State, lb.Data.Round+1, lim.MaxDesignRounds)
		}
	case model.PhasePlanning:
		lp, ok := b.LatestPlan()
		switch {
		case !ok:
			return fmt.Sprintf("The planner is breaking the design into tasks (round 1/%d).", lim.MaxPlanRounds)
		case lp.Rec.State == model.PlanProposed:
			return fmt.Sprintf("The architect is checking plan %s rev %d.", lp.Rec.ID, lp.Rec.Rev)
		default:
			return fmt.Sprintf("The planner is revising the plan after %s was %s.", lp.Rec.ID, lp.Rec.State)
		}
	case model.PhaseImplementation:
		live := b.LiveTasks()
		var approved, review, impl int
		for _, t := range live {
			switch {
			case b.TaskApproved(t):
				approved++
			case t.Rec.State == model.TaskInReview:
				review++
			case t.Rec.State == model.TaskImplementing:
				impl++
			}
		}
		return fmt.Sprintf("Implementation: %d of %d tasks approved, %d in review, %d being implemented.", approved, len(live), review, impl)
	case model.PhaseIntegration:
		return "All tasks are approved; the integrator is building a runnable candidate."
	case model.PhaseVerification:
		var failed, lacking []string
		for _, cs := range b.Acceptance() {
			if !cs.Required {
				continue
			}
			switch cs.Status {
			case StatusFailed:
				failed = append(failed, cs.CriterionID)
			case StatusSatisfied:
			default:
				lacking = append(lacking, cs.CriterionID)
			}
		}
		if len(failed) > 0 {
			return fmt.Sprintf("Required criteria failed (%s); corrective work follows, or you may accept an exception.", strings.Join(failed, ", "))
		}
		if len(lacking) > 0 {
			return fmt.Sprintf("A tester is verifying %d required criteria lacking current evidence.", len(lacking))
		}
		if len(b.BlockingFindings()) > 0 {
			return "Blocking findings are being corrected before the objective can complete."
		}
		return "Verification is in progress."
	case model.PhaseDone:
		if ready == model.ReadyWithExceptions {
			return "Ready with accepted exceptions; the coordinator will mark the objective complete."
		}
		return "Ready; the coordinator will mark the objective complete."
	}
	return ""
}

// ---------------------------------------------------------------- design

type BriefItem struct {
	ID      string         `json:"id"`
	Rev     int            `json:"rev"`
	State   string         `json:"state"`
	Summary string         `json:"summary"`
	Sources []model.Source `json:"sources"`
}

type SectionItem struct {
	ID    string `json:"id"`
	Key   string `json:"key"`
	Rev   int    `json:"rev"`
	State string `json:"state"`
	Title string `json:"title"`
	Body  string `json:"body,omitempty"`
}

type VerdictItem struct {
	ApprovalID string   `json:"approval_id"`
	Persona    string   `json:"persona"`
	Provider   string   `json:"provider,omitempty"`
	Verdict    string   `json:"verdict"`
	Rationale  string   `json:"rationale"`
	Conditions []string `json:"conditions,omitempty"`
	TargetRev  int      `json:"target_rev"`
	Current    bool     `json:"current"`
	State      string   `json:"state"`
}

type BaselineItem struct {
	ID               string        `json:"id"`
	Rev              int           `json:"rev"`
	Round            string        `json:"round"` // "n/max"
	State            string        `json:"state"`
	Current          bool          `json:"current"`
	NotCurrentReason string        `json:"not_current_reason,omitempty"`
	Approved         bool          `json:"approved"` // the ApprovedBaseline
	Sections         []model.Ref   `json:"sections"`
	Criteria         []model.Ref   `json:"criteria"`
	Brief            *model.Ref    `json:"brief,omitempty"`
	Rationale        string        `json:"rationale"`
	Verdicts         []VerdictItem `json:"verdicts"`
}

type DesignView struct {
	View               string         `json:"view"`
	ObjectiveID        string         `json:"objective_id"`
	Brief              *BriefItem     `json:"brief,omitempty"`
	Sections           []SectionItem  `json:"sections"`         // current, with bodies
	RemovedSections    []SectionItem  `json:"removed_sections"` // no bodies
	Baselines          []BaselineItem `json:"baselines"`        // by round
	ApprovedBaselineID string         `json:"approved_baseline_id,omitempty"`
	HasApprovedDesign  bool           `json:"has_approved_current_design"`
	Cursor             int64          `json:"cursor"`
}

func (b *Board) verdicts(targetID string) []VerdictItem {
	out := []VerdictItem{}
	for _, a := range b.ApprovalsFor(targetID) {
		out = append(out, VerdictItem{
			ApprovalID: a.Rec.ID, Persona: string(a.Data.Persona), Provider: a.Data.Provider, Verdict: a.Data.Verdict,
			Rationale: a.Data.Rationale, Conditions: a.Data.Conditions, TargetRev: a.Data.Target.Rev,
			Current: b.ApprovalCurrent(a), State: a.Rec.State,
		})
	}
	return out
}

// DesignView renders the design view.
func (b *Board) DesignView() DesignView {
	v := DesignView{View: api.ViewDesign, ObjectiveID: b.s.Objective.ID, Sections: []SectionItem{},
		RemovedSections: []SectionItem{}, Baselines: []BaselineItem{}, Cursor: b.s.Cursor}
	if br, ok := b.Brief(); ok {
		src := br.Data.Sources
		if src == nil {
			src = []model.Source{}
		}
		v.Brief = &BriefItem{ID: br.Rec.ID, Rev: br.Rec.Rev, State: br.Rec.State, Summary: br.Data.Summary, Sources: src}
	}
	for _, s := range b.sections {
		it := SectionItem{ID: s.Rec.ID, Key: s.Rec.Key, Rev: s.Rec.Rev, State: s.Rec.State, Title: s.Data.Title}
		if s.Rec.State == model.SectionRemoved {
			v.RemovedSections = append(v.RemovedSections, it)
			continue
		}
		it.Body = s.Data.Body
		v.Sections = append(v.Sections, it)
	}
	ab, hasAB := b.ApprovedBaseline()
	if hasAB {
		v.ApprovedBaselineID, v.HasApprovedDesign = ab.Rec.ID, true
	}
	list := append([]Baseline(nil), b.baselines...)
	sortByRoundDesc(list, func(x Baseline) (int, model.Record) { return x.Data.Round, x.Rec })
	for i := len(list) - 1; i >= 0; i-- { // ascending by round
		bl := list[i]
		cur, why := b.baselineCurrency(bl)
		v.Baselines = append(v.Baselines, BaselineItem{
			ID: bl.Rec.ID, Rev: bl.Rec.Rev, Round: fmt.Sprintf("%d/%d", bl.Data.Round, b.s.Limits.MaxDesignRounds),
			State: bl.Rec.State, Current: cur, NotCurrentReason: why, Approved: hasAB && ab.Rec.ID == bl.Rec.ID,
			Sections: nonNilRefs(bl.Data.Sections), Criteria: nonNilRefs(bl.Data.Criteria), Brief: bl.Data.Brief,
			Rationale: bl.Data.Rationale, Verdicts: b.verdicts(bl.Rec.ID),
		})
	}
	return v
}

func nonNilRefs(r []model.Ref) []model.Ref {
	if r == nil {
		return []model.Ref{}
	}
	return r
}

// ---------------------------------------------------------------- decisions

type DecisionItem struct {
	ApprovalID      string    `json:"approval_id"`
	Rev             int       `json:"rev"`
	TargetKind      string    `json:"target_kind"`
	Target          model.Ref `json:"target"`
	TargetTitle     string    `json:"target_title,omitempty"`
	CandidateCommit string    `json:"candidate_commit,omitempty"`
	Verdict         string    `json:"verdict"`
	Persona         string    `json:"persona"`
	Provider        string    `json:"provider,omitempty"`
	Rationale       string    `json:"rationale"`
	Conditions      []string  `json:"conditions,omitempty"`
	State           string    `json:"state"` // recorded | reopened
	Current         bool      `json:"current"`
	StaleReason     string    `json:"stale_reason,omitempty"`
	At              string    `json:"at"`
}

type ExceptionItem struct {
	ID        string   `json:"id"`
	Rev       int      `json:"rev"`
	State     string   `json:"state"`
	Criteria  []string `json:"criteria,omitempty"`
	Findings  []string `json:"findings,omitempty"`
	Rationale string   `json:"rationale"`
}

type DecisionsView struct {
	View              string          `json:"view"`
	ObjectiveID       string          `json:"objective_id"`
	Approvals         []DecisionItem  `json:"approvals"`  // every approve and challenge, oldest first; dissent preserved
	Challenges        int             `json:"challenges"` // count of challenge verdicts (current or not)
	AnsweredQuestions []QuestionItem  `json:"answered_questions"`
	Exceptions        []ExceptionItem `json:"exceptions"`
	Cursor            int64           `json:"cursor"`
}

func (b *Board) titleOf(id string) string {
	switch b.kindOf[id] {
	case model.KindTask:
		t, _ := b.TaskByID(id)
		return t.Data.Title
	case model.KindBaseline:
		bl, _ := b.BaselineByID(id)
		return fmt.Sprintf("design baseline round %d", bl.Data.Round)
	case model.KindPlan:
		p, _ := b.PlanByID(id)
		return fmt.Sprintf("plan round %d", p.Data.Round)
	case model.KindCandidate:
		c, _ := b.CandidateByID(id)
		return "candidate " + short(c.Data.Commit)
	}
	return ""
}

// DecisionsView renders the decisions view.
func (b *Board) DecisionsView() DecisionsView {
	v := DecisionsView{View: api.ViewDecisions, ObjectiveID: b.s.Objective.ID, Approvals: []DecisionItem{},
		AnsweredQuestions: []QuestionItem{}, Exceptions: []ExceptionItem{}, Cursor: b.s.Cursor}
	for _, a := range b.approvals {
		cur, why := b.ApprovalCurrency(a)
		v.Approvals = append(v.Approvals, DecisionItem{
			ApprovalID: a.Rec.ID, Rev: a.Rec.Rev, TargetKind: string(a.Data.TargetKind), Target: a.Data.Target,
			TargetTitle: b.titleOf(a.Data.Target.ID), CandidateCommit: a.Data.CandidateCommit, Verdict: a.Data.Verdict,
			Persona: string(a.Data.Persona), Provider: a.Data.Provider, Rationale: a.Data.Rationale,
			Conditions: a.Data.Conditions, State: a.Rec.State, Current: cur, StaleReason: why,
			At: a.Rec.CreatedAt.UTC().Format(time.RFC3339),
		})
		if a.Data.Verdict == model.VerdictChallenge {
			v.Challenges++
		}
	}
	for _, q := range b.questions {
		if q.Rec.State == model.QuestionAnswered {
			v.AnsweredQuestions = append(v.AnsweredQuestions, b.questionItem(q))
		}
	}
	for _, e := range b.exceptions {
		v.Exceptions = append(v.Exceptions, ExceptionItem{ID: e.Rec.ID, Rev: e.Rec.Rev, State: e.Rec.State,
			Criteria: e.Data.Criteria, Findings: e.Data.Findings, Rationale: e.Data.Rationale})
	}
	return v
}

// ---------------------------------------------------------------- work

type PlanItem struct {
	ID       string        `json:"id"`
	Rev      int           `json:"rev"`
	Round    string        `json:"round"` // "n/max"
	State    string        `json:"state"`
	Baseline model.Ref     `json:"baseline"`
	Tasks    []model.Ref   `json:"tasks"`
	Current  bool          `json:"current"`
	Approved bool          `json:"approved"` // the ApprovedPlan
	Verdicts []VerdictItem `json:"verdicts"`
}

type WorkerItem struct {
	AssignmentID string `json:"assignment_id"`
	Provider     string `json:"provider"`
	Model        string `json:"model,omitempty"`
}

type TaskJobItem struct {
	JobItem
	AttemptList []AttemptItem `json:"attempt_list,omitempty"`
}

type TaskItem struct {
	ID              string        `json:"id"`
	Key             string        `json:"key,omitempty"`
	Rev             int           `json:"rev"`
	Title           string        `json:"title"`
	State           string        `json:"state"`
	Approved        bool          `json:"approved"` // approved at its current commit by a current review
	Deps            []string      `json:"deps"`
	Criteria        []string      `json:"criteria"`
	Branch          string        `json:"branch,omitempty"`
	CandidateCommit string        `json:"candidate_commit,omitempty"`
	ReviewCycles    string        `json:"review_cycles"` // "x/max"
	CorrectsFinding string        `json:"corrects_finding,omitempty"`
	Summary         string        `json:"summary,omitempty"` // truncated
	Implementer     *WorkerItem   `json:"implementer,omitempty"`
	Reviewer        *WorkerItem   `json:"reviewer,omitempty"`
	Blockers        []string      `json:"blockers"`
	Jobs            []TaskJobItem `json:"jobs"`
}

type CandidateItem struct {
	ID               string             `json:"id"`
	Rev              int                `json:"rev"`
	State            string             `json:"state"`
	Commit           string             `json:"commit"`
	Branch           string             `json:"branch,omitempty"`
	BuildCommand     string             `json:"build_command,omitempty"`
	BuildResult      string             `json:"build_result"`
	Environment      string             `json:"environment"`
	Tasks            []model.TaskCommit `json:"tasks"`
	Current          bool               `json:"current"`
	NotCurrentReason string             `json:"not_current_reason,omitempty"`
	BuildLogSHA      string             `json:"build_log_sha256,omitempty"`
}

type WorkView struct {
	View               string          `json:"view"`
	ObjectiveID        string          `json:"objective_id"`
	Plan               *PlanItem       `json:"plan,omitempty"` // latest plan
	Tasks              []TaskItem      `json:"tasks"`
	Candidates         []CandidateItem `json:"candidates"`
	CurrentCandidateID string          `json:"current_candidate_id,omitempty"`
	OtherJobs          []TaskJobItem   `json:"other_jobs"` // jobs whose subject is not a task
	Cursor             int64           `json:"cursor"`
}

func (b *Board) worker(p model.Persona, taskID string) *WorkerItem {
	var best *model.Assignment
	for i := range b.s.Assignments {
		a := &b.s.Assignments[i]
		if a.Persona != p || a.SubjectID != taskID {
			continue
		}
		if best == nil || (a.State == model.AssignmentActive && best.State != model.AssignmentActive) ||
			(a.State == best.State && a.CreatedAt.After(best.CreatedAt)) {
			best = a
		}
	}
	if best == nil {
		return nil
	}
	return &WorkerItem{AssignmentID: best.ID, Provider: best.Provider, Model: best.Model}
}

func (b *Board) taskJob(j model.Job) TaskJobItem {
	it := TaskJobItem{JobItem: b.jobItem(j)}
	for _, a := range b.attemptsBy[j.ID] {
		it.AttemptList = append(it.AttemptList, attemptItem(a))
	}
	return it
}

func (b *Board) taskBlockers(t Task) []string {
	out := []string{}
	if t.Data.Blocker != "" {
		out = append(out, "blocker: "+truncate(t.Data.Blocker, 200))
	}
	if t.Rec.State == model.TaskEscalated {
		out = append(out, fmt.Sprintf("escalated after %d review cycles; needs your decision", t.Data.ReviewCycles))
	}
	for _, d := range t.Data.Deps {
		dt, ok := b.TaskByID(d)
		switch {
		case !ok:
			out = append(out, fmt.Sprintf("dependency %s does not exist", d))
		case !b.TaskApproved(dt):
			out = append(out, fmt.Sprintf("waiting for dependency %s (%s)", d, dt.Rec.State))
		}
	}
	for _, q := range b.QuestionsBlockingTask(t.Rec.ID) {
		out = append(out, fmt.Sprintf("open question %s: %s", q.Rec.ID, q.Data.Title))
	}
	if b.ObjectiveWideQuestionOpen() {
		out = append(out, "an objective-wide question is open; no new work starts until it is answered")
	}
	return out
}

// WorkView renders the work view.
func (b *Board) WorkView() WorkView {
	v := WorkView{View: api.ViewWork, ObjectiveID: b.s.Objective.ID, Tasks: []TaskItem{},
		Candidates: []CandidateItem{}, OtherJobs: []TaskJobItem{}, Cursor: b.s.Cursor}
	if lp, ok := b.LatestPlan(); ok {
		ap, hasAP := b.ApprovedPlan()
		v.Plan = &PlanItem{ID: lp.Rec.ID, Rev: lp.Rec.Rev, Round: fmt.Sprintf("%d/%d", lp.Data.Round, b.s.Limits.MaxPlanRounds),
			State: lp.Rec.State, Baseline: lp.Data.Baseline, Tasks: nonNilRefs(lp.Data.Tasks), Current: b.PlanCurrent(lp),
			Approved: hasAP && ap.Rec.ID == lp.Rec.ID, Verdicts: b.verdicts(lp.Rec.ID)}
	}
	jobsBySubject := map[string][]model.Job{}
	for _, j := range b.s.Jobs {
		jobsBySubject[j.SubjectID] = append(jobsBySubject[j.SubjectID], j)
	}
	for _, t := range b.tasks {
		it := TaskItem{
			ID: t.Rec.ID, Key: t.Rec.Key, Rev: t.Rec.Rev, Title: t.Data.Title, State: t.Rec.State,
			Approved: b.TaskApproved(t), Deps: nonNil(t.Data.Deps), Criteria: nonNil(t.Data.Criteria),
			Branch: t.Data.Branch, CandidateCommit: t.Data.CandidateCommit,
			ReviewCycles:    fmt.Sprintf("%d/%d", t.Data.ReviewCycles, b.s.Limits.MaxReviewCycles),
			CorrectsFinding: t.Data.CorrectsFinding, Summary: truncate(t.Data.Summary, 240),
			Implementer: b.worker(model.PersonaImplementer, t.Rec.ID), Reviewer: b.worker(model.PersonaReviewer, t.Rec.ID),
			Jobs: []TaskJobItem{},
		}
		if t.Rec.State != model.TaskCancelled && !it.Approved {
			it.Blockers = b.taskBlockers(t)
		} else {
			it.Blockers = []string{}
		}
		for _, j := range jobsBySubject[t.Rec.ID] {
			it.Jobs = append(it.Jobs, b.taskJob(j))
		}
		v.Tasks = append(v.Tasks, it)
	}
	for _, j := range b.s.Jobs {
		if b.kindOf[j.SubjectID] != model.KindTask {
			v.OtherJobs = append(v.OtherJobs, b.taskJob(j))
		}
	}
	cc, hasCC := b.CurrentCandidate()
	if hasCC {
		v.CurrentCandidateID = cc.Rec.ID
	}
	for _, c := range b.candidates {
		cur, why := b.candidateCurrency(c)
		it := CandidateItem{ID: c.Rec.ID, Rev: c.Rec.Rev, State: c.Rec.State, Commit: c.Data.Commit, Branch: c.Data.Branch,
			BuildCommand: c.Data.BuildCommand, BuildResult: c.Data.BuildResult, Environment: c.Data.Environment,
			Tasks: c.Data.Tasks, Current: cur && hasCC && cc.Rec.ID == c.Rec.ID, NotCurrentReason: why}
		if it.Tasks == nil {
			it.Tasks = []model.TaskCommit{}
		}
		if cur && !it.Current {
			it.NotCurrentReason = "a newer current candidate exists"
		}
		if c.Data.BuildLog != nil {
			it.BuildLogSHA = c.Data.BuildLog.SHA256
		}
		v.Candidates = append(v.Candidates, it)
	}
	return v
}

func nonNil(s []string) []string {
	if s == nil {
		return []string{}
	}
	return s
}

// ---------------------------------------------------------------- findings

type FindingGroup struct {
	State    string        `json:"state"`
	Findings []FindingItem `json:"findings"`
}

type FindingsView struct {
	View        string         `json:"view"`
	ObjectiveID string         `json:"objective_id"`
	Blocking    int            `json:"blocking_open"` // open/routed blocking findings
	Groups      []FindingGroup `json:"groups"`        // open, routed, resolved, accepted, dismissed, then any other state
	Cursor      int64          `json:"cursor"`
}

// FindingsView renders the findings view.
func (b *Board) FindingsView() FindingsView {
	v := FindingsView{View: api.ViewFindings, ObjectiveID: b.s.Objective.ID, Blocking: len(b.BlockingFindings()),
		Groups: []FindingGroup{}, Cursor: b.s.Cursor}
	order := []string{model.FindingOpen, model.FindingRouted, model.FindingResolved, model.FindingAccepted, model.FindingDismissed}
	groups := map[string][]FindingItem{}
	for _, f := range b.findings {
		if !contains(order, f.Rec.State) {
			order = append(order, f.Rec.State)
		}
		groups[f.Rec.State] = append(groups[f.Rec.State], b.findingItem(f))
	}
	for _, s := range order {
		if len(groups[s]) > 0 {
			v.Groups = append(v.Groups, FindingGroup{State: s, Findings: groups[s]})
		}
	}
	return v
}

// ---------------------------------------------------------------- acceptance

type EvidenceItem struct {
	ID              string              `json:"id"`
	CriterionRev    int                 `json:"criterion_rev"`
	CandidateID     string              `json:"candidate_id"`
	CandidateCommit string              `json:"candidate_commit"`
	Environment     string              `json:"environment"`
	Procedure       string              `json:"procedure"` // truncated
	Result          string              `json:"result"`
	Details         string              `json:"details,omitempty"` // truncated
	Artifacts       []model.ArtifactRef `json:"artifacts,omitempty"`
	Current         bool                `json:"current"`
	At              string              `json:"at"`
}

type AcceptanceItem struct {
	CriterionStatus
	// Evidence is the evidence the verdict rests on (failed/satisfied), or the
	// newest stale evidence when the status is stale_evidence. A failed verdict
	// during corrective work rests on evidence that is no longer current.
	Evidence      *EvidenceItem `json:"evidence,omitempty"`
	EvidenceCount int           `json:"evidence_count"`
}

type AcceptanceView struct {
	View        string           `json:"view"`
	ObjectiveID string           `json:"objective_id"`
	Readiness   model.Readiness  `json:"readiness"`
	Gaps        []Gap            `json:"gaps"`
	Criteria    []AcceptanceItem `json:"criteria"`
	CandidateID string           `json:"current_candidate_id,omitempty"`
	Cursor      int64            `json:"cursor"`
}

func (b *Board) evidenceItem(e Evidence, current bool) *EvidenceItem {
	return &EvidenceItem{
		ID: e.Rec.ID, CriterionRev: e.Data.Criterion.Rev, CandidateID: e.Data.CandidateID,
		CandidateCommit: e.Data.CandidateCommit, Environment: e.Data.Environment,
		Procedure: truncate(e.Data.Procedure, 400), Result: e.Data.Result, Details: truncate(e.Data.Details, 400),
		Artifacts: e.Data.Artifacts, Current: current, At: e.Rec.CreatedAt.UTC().Format(time.RFC3339),
	}
}

// AcceptanceView renders the acceptance view.
func (b *Board) AcceptanceView() AcceptanceView {
	ready, gaps := b.Readiness()
	v := AcceptanceView{View: api.ViewAcceptance, ObjectiveID: b.s.Objective.ID, Readiness: ready, Gaps: gaps,
		Criteria: []AcceptanceItem{}, Cursor: b.s.Cursor}
	if cc, ok := b.CurrentCandidate(); ok {
		v.CandidateID = cc.Rec.ID
	}
	for _, cs := range b.Acceptance() {
		it := AcceptanceItem{CriterionStatus: cs}
		all := b.EvidenceFor(cs.CriterionID)
		it.EvidenceCount = len(all)
		if cs.EvidenceID != "" {
			// failed may rest on the newest built candidate while corrective
			// work keeps it from being current: report currency honestly.
			e, _ := b.EvidenceByID(cs.EvidenceID)
			it.Evidence = b.evidenceItem(e, b.EvidenceCurrent(e))
		} else if len(all) > 0 {
			newest := all[0]
			for _, e := range all[1:] {
				if newerEvidence(e, newest) {
					newest = e
				}
			}
			it.Evidence = b.evidenceItem(newest, b.EvidenceCurrent(newest))
		}
		v.Criteria = append(v.Criteria, it)
	}
	return v
}
