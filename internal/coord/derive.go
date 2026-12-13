package coord

import (
	"encoding/json"
	"errors"
	"fmt"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// Escalation kinds (model.Question.Escalation) authored by the coordinator.
const (
	escDesignRounds     = "design_rounds"     // SubjectID = objective
	escPlanRounds       = "plan_rounds"       // SubjectID = objective
	escReviewCycles     = "review_cycles"     // SubjectID = task
	escCorrectionRounds = "correction_rounds" // SubjectID = objective
	escProduct          = "product_finding"   // SubjectID = finding
	escManualModel      = "manual_model"      // SubjectID = "<persona>/<assignment subject>"
	escJobFailed        = "job_failed"        // SubjectID = job
	escNoProgress       = "no_progress"       // SubjectID = job
	escTaskBlocked      = "task_blocked"      // SubjectID = task, Blocks = [task]
)

const (
	optContinue = "continue"
	optStop     = "stop"
	optRetry    = "retry"
)

// maxSettleIterations bounds the derive/advance fixpoint loop.
const maxSettleIterations = 64

// settle runs derivation and advance to a fixpoint, then stores the
// objective's phase, readiness, state and status reason.
func (w *wtx) settle() error {
	for iter := 0; ; iter++ {
		if err := w.supersede(); err != nil {
			return err
		}
		b, err := w.board()
		if err != nil {
			return err
		}
		changed, err := w.advanceOnce(b)
		if err != nil {
			return err
		}
		if !changed {
			break
		}
		if iter >= maxSettleIterations {
			w.c.log.Warn("coord: advance did not reach a fixpoint", "objective", w.objID)
			break
		}
	}
	return w.finalizeStatus()
}

// supersede reopens stale approvals and supersedes baselines/plans that are
// no longer current (or no longer the latest), to a fixpoint.
func (w *wtx) supersede() error {
	for iter := 0; iter < maxSettleIterations; iter++ {
		b, err := w.board()
		if err != nil {
			return err
		}
		did := false
		for _, a := range b.StaleApprovals() {
			_, why := b.ApprovalCurrency(a)
			r, err := w.update(a.Rec.ID, model.ApprovalReopened, nil, coordinatorActor)
			if err != nil {
				return err
			}
			if err := w.event(model.EvApprovalReopened, a.Rec.ID, r.Rev, coordinatorActor,
				map[string]any{"target": a.Data.Target, "target_kind": a.Data.TargetKind, "verdict": a.Data.Verdict, "reason": why}); err != nil {
				return err
			}
			did = true
		}
		lb, hasLB := b.LatestBaseline()
		for _, bl := range b.Baselines() {
			if bl.Rec.State == model.BaselineSuperseded {
				continue
			}
			if (hasLB && bl.Rec.ID != lb.Rec.ID) || !b.BaselineCurrent(bl) {
				if _, err := w.update(bl.Rec.ID, model.BaselineSuperseded, nil, coordinatorActor); err != nil {
					return err
				}
				did = true
			}
		}
		lp, hasLP := b.LatestPlan()
		for _, p := range b.Plans() {
			if p.Rec.State == model.PlanSuperseded {
				continue
			}
			if (hasLP && p.Rec.ID != lp.Rec.ID) || !b.PlanCurrent(p) {
				if _, err := w.update(p.Rec.ID, model.PlanSuperseded, nil, coordinatorActor); err != nil {
					return err
				}
				did = true
			}
		}
		if !did {
			return nil
		}
	}
	return nil
}

func sticky(state string) bool {
	return state == model.ObjPaused || state == model.ObjCancelled || state == model.ObjFailed
}

// finalizeStatus recomputes and stores phase, readiness, state and reason.
func (w *wtx) finalizeStatus() error {
	b, err := w.board()
	if err != nil {
		return err
	}
	r, od := b.Objective(), b.ObjectiveData()
	ready, _ := b.Readiness()
	phase := b.Phase()
	state, reason := r.State, od.StatusReason
	if !sticky(r.State) {
		open := b.OpenQuestions()
		active := false
		for _, j := range b.Jobs() {
			active = active || j.State == model.JobQueued || j.State == model.JobRunning
		}
		switch {
		case ready != model.NotReady:
			state, reason, phase = model.ObjCompleted, string(ready), model.PhaseDone
		case b.ObjectiveWideQuestionOpen() || (len(open) > 0 && !active):
			ids := make([]string, 0, len(open))
			for _, q := range open {
				ids = append(ids, q.Rec.ID)
			}
			state, reason = model.ObjWaitingInput, "waiting for your answer to "+strings.Join(ids, ", ")
		case w.blocked != "":
			state, reason = model.ObjBlocked, w.blocked
		default:
			state, reason = model.ObjActive, ""
		}
	}
	return w.setObjective(state, coordinatorActor, func(o *model.Objective) {
		o.Phase, o.Readiness, o.StatusReason = phase, ready, reason
	})
}

// advanceOnce performs at most one record-changing step of the workflow (or
// the job reconciliation) and reports whether records changed.
func (w *wtx) advanceOnce(b *board.Board) (bool, error) {
	if sticky(b.Objective().State) {
		return false, nil
	}
	if ready, _ := b.Readiness(); ready != model.NotReady {
		return false, w.cancelQueuedJobs("objective is complete")
	}
	for _, step := range []func(*board.Board) (bool, error){
		w.autoFindings, w.routeFindings, w.resolveFindings, w.taskQuestions,
	} {
		changed, err := step(b)
		if err != nil || changed {
			return changed, err
		}
	}
	if b.ObjectiveWideQuestionOpen() {
		return false, nil
	}
	return w.jobPhase(b)
}

// ---------------------------------------------------------------- questions

// escalate creates a coordinator question unless an open one with the same
// escalation and subject exists. Returns whether a record was created.
func (w *wtx) escalate(b *board.Board, q model.Question) (bool, error) {
	for _, o := range b.OpenQuestions() {
		if o.Data.Escalation == q.Escalation && o.Data.SubjectID == q.SubjectID {
			return false, nil
		}
	}
	q.Source = coordinatorActor
	if q.Options == nil {
		q.Options = []model.Option{}
	}
	r, err := w.create(w.derivedID(model.IDPrefix[model.KindQuestion]), model.KindQuestion, "", model.QuestionOpen, q, coordinatorActor)
	if err != nil {
		return false, err
	}
	if err := w.event(model.EvEscalated, r.ID, r.Rev, coordinatorActor,
		map[string]any{"escalation": q.Escalation, "subject_id": q.SubjectID}); err != nil {
		return false, err
	}
	return true, nil
}

func boundOptions(what string, n int) []model.Option {
	return []model.Option{
		{Key: optContinue, Label: fmt.Sprintf("Grant another %d %s", n, what),
			Consequences: fmt.Sprintf("Work continues; the limit is raised by %d %s.", n, what)},
		{Key: optStop, Label: "Stop and cancel the objective",
			Consequences: "The objective is cancelled; queued work is cancelled and nothing further runs."},
	}
}

func retryOptions() []model.Option {
	return []model.Option{
		{Key: optRetry, Label: "Retry the job", Consequences: "The job is queued again with a fresh attempt budget."},
		{Key: optStop, Label: "Stop and cancel the objective", Consequences: "The objective is cancelled."},
	}
}

// onAnswer applies the effect of a user's answer to a coordinator question.
func (w *wtx) onAnswer(qid string, q model.Question) error {
	key := ""
	if q.Answer != nil {
		key = q.Answer.OptionKey
	}
	if key == optStop {
		switch q.Escalation {
		case escDesignRounds, escPlanRounds, escReviewCycles, escCorrectionRounds, escJobFailed, escNoProgress, escTaskBlocked:
			return w.cancelObjective("stopped by user at question "+qid, w.actorString())
		}
	}
	switch q.Escalation {
	case "":
		return w.revisitAsker(q)
	case escReviewCycles:
		if t, err := w.tx.GetRecord(q.SubjectID); err == nil && t.State == model.TaskEscalated {
			_, err = w.update(t.ID, model.TaskImplementing, nil, w.actorString())
			return err
		}
	case escTaskBlocked:
		if t, err := w.tx.GetRecord(q.SubjectID); err == nil && t.State == model.TaskBlocked {
			d, err := decodeRec[model.Task](t)
			if err != nil {
				return err
			}
			d.Blocker = ""
			_, err = w.update(t.ID, model.TaskImplementing, d, w.actorString())
			return err
		}
	case escJobFailed, escNoProgress:
		if key == optRetry {
			j, err := w.tx.GetJob(q.SubjectID)
			if err != nil {
				return mapErr(err)
			}
			if j.State == model.JobFailed || j.State == model.JobSucceeded || j.State == model.JobCancelled {
				return w.requeueJob(j, true)
			}
		}
	case escProduct:
		if f, err := w.tx.GetRecord(q.SubjectID); err == nil && (f.State == model.FindingOpen || f.State == model.FindingRouted) {
			d, err := decodeRec[model.Finding](f)
			if err != nil {
				return err
			}
			d.Resolution = "answered by user (" + qid + "): " + answerText(q)
			_, err = w.update(f.ID, model.FindingResolved, d, coordinatorActor)
			return err
		}
	case escManualModel:
		per, subject, ok := strings.Cut(q.SubjectID, "/")
		if !ok {
			return api.Errorf(api.CodeInternal, "malformed manual_model subject %q", q.SubjectID)
		}
		_, err := w.createAssignment(model.Persona(per), subject, key)
		return err
	}
	return nil
}

// revisitAsker applies the rule for an answered worker question: the asking
// persona's stage job runs again with the answer while that stage's artifact
// is not yet approved; once it is approved the answer only flows into
// downstream prompts. When the asker's run produced no artifact, or the
// artifact is still awaiting the next stage's job, reconcile re-queues the
// asker's (or that) job because an answer arrived after its last attempt.
// When the run DID produce an unapproved artifact along with the question,
// that artifact is set aside here so a new round of the stage is wanted:
//
//	architect    proposed baseline superseded → design round n+1 (input carries the answers)
//	planner      proposed plan superseded → plan round n+1
//	implementer  task in_review → implementing → implement job again
//
// Challenger, reviewer and the architect's plan check produce verdicts: an
// approval means the artifact is approved, a challenge already re-runs the
// producing stage, and no verdict leaves their own job to be re-queued.
// A brief has no approval step (it is accepted when written) and candidates
// and evidence are records of fact, not proposals, so answers to questions
// from the researcher, integrator and tester flow downstream (a researcher
// question without a brief still re-runs research).
func (w *wtx) revisitAsker(q model.Question) error {
	per, asgID, _ := strings.Cut(q.Source, ":")
	b, err := w.board()
	if err != nil {
		return err
	}
	switch model.Persona(per) {
	case model.PersonaArchitect:
		if hasApprovedBaseline(b) {
			return nil
		}
		if lb, ok := b.LatestBaseline(); ok && lb.Rec.State == model.BaselineProposed {
			_, err := w.update(lb.Rec.ID, model.BaselineSuperseded, nil, coordinatorActor)
			return err
		}
	case model.PersonaPlanner:
		if hasApprovedPlan(b) {
			return nil
		}
		if lp, ok := b.LatestPlan(); ok && lp.Rec.State == model.PlanProposed {
			_, err := w.update(lp.Rec.ID, model.PlanSuperseded, nil, coordinatorActor)
			return err
		}
	case model.PersonaImplementer:
		a, err := w.tx.GetAssignment(asgID)
		if err != nil {
			return nil // unknown asker: nothing to revisit
		}
		if t, ok := b.TaskByID(a.SubjectID); ok && t.Rec.State == model.TaskInReview {
			_, err := w.update(t.Rec.ID, model.TaskImplementing, nil, coordinatorActor)
			return err
		}
	}
	return nil
}

func answerText(q model.Question) string {
	if q.Answer == nil {
		return ""
	}
	var parts []string
	if q.Answer.OptionKey != "" {
		label := q.Answer.OptionKey
		for _, o := range q.Options {
			if o.Key == q.Answer.OptionKey {
				label = o.Label
			}
		}
		parts = append(parts, label)
	}
	if q.Answer.Text != "" {
		parts = append(parts, q.Answer.Text)
	}
	return strings.Join(parts, " — ")
}

// taskQuestions raises the user question for escalated and blocked tasks.
func (w *wtx) taskQuestions(b *board.Board) (bool, error) {
	cfg, err := w.config()
	if err != nil {
		return false, err
	}
	for _, t := range b.LiveTasks() {
		switch t.Rec.State {
		case model.TaskEscalated:
			n := cfg.Limits.MaxReviewCycles
			if changed, err := w.escalate(b, model.Question{
				Title:   fmt.Sprintf("Task %q reached its review-cycle limit", t.Data.Title),
				Context: fmt.Sprintf("Task %s has been challenged in review %d times. The latest dissent is in the decisions view.", t.Rec.ID, t.Data.ReviewCycles),
				Options: boundOptions("review cycles", n), Recommendation: "Read the reviewer's latest challenge; continue if the remaining disagreement looks resolvable.",
				Escalation: escReviewCycles, SubjectID: t.Rec.ID,
			}); err != nil || changed {
				return changed, err
			}
		case model.TaskBlocked:
			if changed, err := w.escalate(b, model.Question{
				Title:   fmt.Sprintf("Task %q is blocked", t.Data.Title),
				Context: fmt.Sprintf("The implementer of task %s reported a blocker: %s", t.Rec.ID, t.Data.Blocker),
				Options: []model.Option{
					{Key: optContinue, Label: "Continue with my guidance", Consequences: "The task returns to implementation; your answer text is passed to the implementer."},
					{Key: optStop, Label: "Stop and cancel the objective", Consequences: "The objective is cancelled."},
				},
				Recommendation: "Answer with guidance that resolves the blocker.",
				Blocks:         []string{t.Rec.ID}, Escalation: escTaskBlocked, SubjectID: t.Rec.ID,
			}); err != nil || changed {
				return changed, err
			}
		}
	}
	return false, nil
}

// ---------------------------------------------------------------- findings

func (w *wtx) newFinding(f model.Finding) error {
	f.Source = coordinatorActor
	f.Severity = model.SeverityBlocking
	_, err := w.create(w.derivedID(model.IDPrefix[model.KindFinding]), model.KindFinding, "", model.FindingOpen, f, coordinatorActor)
	return err
}

// autoFindings: a build_failed candidate, or a failed required criterion
// with no blocking finding about it on that candidate, gets a
// coordinator-authored blocking code finding so a failing check always routes.
func (w *wtx) autoFindings(b *board.Board) (bool, error) {
	cands := b.Candidates()
	if len(cands) > 0 {
		c := cands[len(cands)-1]
		if c.Rec.State == model.CandidateBuildFailed {
			found := false
			for _, f := range b.Findings() {
				found = found || f.Data.CandidateID == c.Rec.ID
			}
			if !found {
				return true, w.newFinding(model.Finding{
					Title:  fmt.Sprintf("Build failed for candidate %s", c.Rec.ID),
					Detail: fmt.Sprintf("Integrated commit %s failed to build (command %q). %s", c.Data.Commit, c.Data.BuildCommand, c.Data.Notes),
					Route:  model.RouteCode, CandidateID: c.Rec.ID,
				})
			}
		}
	}
	cc, ok := b.CurrentCandidate()
	if !ok {
		return false, nil
	}
	for _, cs := range b.Acceptance() {
		if !cs.Required || cs.Status != board.StatusFailed || cs.Excepted {
			continue
		}
		found := false
		for _, f := range b.Findings() {
			found = found || (f.Data.CandidateID == cc.Rec.ID && f.Data.Severity == model.SeverityBlocking && contains(f.Data.Criteria, cs.CriterionID))
		}
		if found {
			continue
		}
		detail := cs.Reason
		if e, ok := b.EvidenceByID(cs.EvidenceID); ok && e.Data.Details != "" {
			detail += " " + e.Data.Details
		}
		return true, w.newFinding(model.Finding{
			Title:  fmt.Sprintf("Required criterion %s fails on candidate %s", cs.CriterionID, cc.Rec.ID),
			Detail: detail, Route: model.RouteCode, Criteria: []string{cs.CriterionID}, CandidateID: cc.Rec.ID,
		})
	}
	return false, nil
}

// routeFindings routes one open blocking finding not covered by an
// exception. Non-blocking findings stay open for the user.
func (w *wtx) routeFindings(b *board.Board) (bool, error) {
	cfg, err := w.config()
	if err != nil {
		return false, err
	}
	for _, f := range b.Findings() {
		if f.Rec.State != model.FindingOpen || f.Data.Severity != model.SeverityBlocking {
			continue
		}
		if _, ex := b.ExceptionCovering(f.Rec.ID); ex {
			continue
		}
		d := f.Data
		switch d.Route {
		case model.RouteCode:
			rounds := map[string]bool{}
			for _, g := range b.Findings() {
				if g.Data.Route == model.RouteCode && g.Data.CorrectiveTaskID != "" {
					rounds[correctionRound(g.Data, g.Rec.ID)] = true
				}
			}
			limit := cfg.Limits.MaxCorrectionRounds * (1 + grants(b, escCorrectionRounds, w.objID))
			if !rounds[correctionRound(d, f.Rec.ID)] && len(rounds) >= limit {
				changed, err := w.escalate(b, model.Question{
					Title:   "Correction rounds exhausted",
					Context: fmt.Sprintf("Verification has sent work back for correction %d times; finding %s (%q) needs another round.", len(rounds), f.Rec.ID, d.Title),
					Options: boundOptions("correction rounds", cfg.Limits.MaxCorrectionRounds), Recommendation: "Look at the failing criteria in the acceptance view; continue if the failures look fixable, or accept an exception.",
					Escalation: escCorrectionRounds, SubjectID: w.objID,
				})
				if err != nil || changed {
					return changed, err
				}
				continue
			}
			crits := append([]string{}, d.Criteria...)
			if len(crits) == 0 && d.TaskID != "" {
				if t, ok := b.TaskByID(d.TaskID); ok {
					crits = append(crits, t.Data.Criteria...)
				}
			}
			desc := d.Detail
			if d.CandidateID != "" {
				desc = fmt.Sprintf("%s\n\n(Found on candidate %s; build on top of it.)", d.Detail, d.CandidateID)
			}
			// The corrective worktree starts from the failing candidate's commit
			// (which already integrates every other task); the executor creates
			// the task branch at Task.BaseCommit when it is set.
			task := model.Task{Title: "Fix: " + d.Title, Description: desc, Criteria: crits, Deps: []string{},
				Tests: "Add or fix a test that reproduces the finding, then make it pass.", CorrectsFinding: f.Rec.ID,
				BaseCommit: correctionBase(b, d.CandidateID)}
			key := "fix-" + f.Rec.ID
			for n := 2; ; n++ {
				if _, err := w.tx.GetRecordByKey(w.objID, model.KindTask, key); err != nil {
					break
				}
				key = fmt.Sprintf("fix-%s-%d", f.Rec.ID, n)
			}
			tr, err := w.create(w.derivedID(model.IDPrefix[model.KindTask]), model.KindTask, key, model.TaskPending, task, coordinatorActor)
			if err != nil {
				return false, err
			}
			d.CorrectiveTaskID = tr.ID
		case model.RouteInterface:
			if err := w.supersedeDesign(b); err != nil {
				return false, err
			}
		case model.RouteAssumption:
			if br, ok := b.Brief(); ok && br.Rec.State == model.BriefCurrent {
				if _, err := w.update(br.Rec.ID, model.BriefInvalidated, nil, coordinatorActor); err != nil {
					return false, err
				}
			}
			if err := w.supersedeDesign(b); err != nil {
				return false, err
			}
		case model.RouteProduct:
			q := model.Question{
				Title:          "Product decision needed: " + d.Title,
				Context:        fmt.Sprintf("%s (finding %s, raised by %s)", d.Detail, f.Rec.ID, d.Source),
				Recommendation: "Answer in text; your answer is kept on the record and passed to the agents.",
				Escalation:     escProduct, SubjectID: f.Rec.ID, Source: coordinatorActor, Options: []model.Option{},
			}
			qr, err := w.create(w.derivedID(model.IDPrefix[model.KindQuestion]), model.KindQuestion, "", model.QuestionOpen, q, coordinatorActor)
			if err != nil {
				return false, err
			}
			if err := w.event(model.EvEscalated, qr.ID, qr.Rev, coordinatorActor, map[string]any{"escalation": escProduct, "subject_id": f.Rec.ID}); err != nil {
				return false, err
			}
			d.QuestionID = qr.ID
		}
		if _, err := w.update(f.Rec.ID, model.FindingRouted, d, coordinatorActor); err != nil {
			return false, err
		}
		return true, nil
	}
	return false, nil
}

// correctionBase is the commit a corrective task builds on: the commit of the
// candidate the finding was found on, else the newest built/build_failed
// candidate's, else "" (the executor then starts from the base branch head).
func correctionBase(b *board.Board, candidateID string) string {
	if c, ok := b.CandidateByID(candidateID); ok && c.Data.Commit != "" {
		return c.Data.Commit
	}
	cands := b.Candidates()
	for i := len(cands) - 1; i >= 0; i-- {
		c := cands[i]
		if (c.Rec.State == model.CandidateBuilt || c.Rec.State == model.CandidateBuildFailed) && c.Data.Commit != "" {
			return c.Data.Commit
		}
	}
	return ""
}

func correctionRound(f model.Finding, id string) string {
	if f.CandidateID != "" {
		return f.CandidateID
	}
	return id
}

// supersedeDesign supersedes every baseline that is not already superseded
// (coordinator obligation 3: the design is reopened).
func (w *wtx) supersedeDesign(b *board.Board) error {
	for _, bl := range b.Baselines() {
		if bl.Rec.State != model.BaselineSuperseded {
			if _, err := w.update(bl.Rec.ID, model.BaselineSuperseded, nil, coordinatorActor); err != nil {
				return err
			}
		}
	}
	return nil
}

// resolveFindings resolves routed findings whose corrective work is done.
func (w *wtx) resolveFindings(b *board.Board) (bool, error) {
	for _, f := range b.Findings() {
		if f.Rec.State != model.FindingRouted {
			continue
		}
		d := f.Data
		res := ""
		switch d.Route {
		case model.RouteCode:
			ct, ok := b.TaskByID(d.CorrectiveTaskID)
			if !ok || !b.TaskApproved(ct) {
				continue
			}
			cc, ok := b.CurrentCandidate()
			if !ok || cc.Rec.ID == d.CandidateID {
				continue
			}
			included := false
			for _, tc := range cc.Data.Tasks {
				included = included || tc.TaskID == ct.Rec.ID
			}
			if !included {
				continue
			}
			pass := true
			for _, cid := range d.Criteria {
				if cs, ok := b.CriterionAcceptance(cid); ok && cs.Status != board.StatusSatisfied {
					pass = false
				}
			}
			if !pass {
				continue
			}
			res = fmt.Sprintf("Corrective task %s approved; candidate %s includes it", ct.Rec.ID, cc.Rec.ID)
			if len(d.Criteria) > 0 {
				res += " and passes " + strings.Join(d.Criteria, ", ")
			}
		case model.RouteInterface, model.RouteAssumption:
			ab, ok := b.ApprovedBaseline()
			if !ok || !ab.Rec.CreatedAt.After(f.Rec.CreatedAt) {
				continue
			}
			res = fmt.Sprintf("Design baseline %s (round %d) was approved after this finding", ab.Rec.ID, ab.Data.Round)
		case model.RouteProduct:
			q, ok := b.QuestionByID(d.QuestionID)
			if !ok || q.Rec.State != model.QuestionAnswered {
				continue
			}
			res = "answered by user (" + q.Rec.ID + "): " + answerText(q.Data)
		default:
			continue
		}
		d.Resolution = res
		if _, err := w.update(f.Rec.ID, model.FindingResolved, d, coordinatorActor); err != nil {
			return false, err
		}
		return true, nil
	}
	return false, nil
}

// ---------------------------------------------------------------- jobs

// want is a job advance wants to exist.
type want struct {
	kind       model.JobKind
	subject    string
	subjectRev int
	round      int
	key        string
	asgSubject string
	fresh      bool // tester: a new assignment for every new verify job
	input      any
}

// answersFor lists answered questions naming id (Blocks or SubjectID),
// excluding job-retry escalations.
func answersFor(b *board.Board, id string) []map[string]any {
	var out []map[string]any
	for _, q := range b.Questions() {
		if q.Rec.State != model.QuestionAnswered || q.Data.Escalation == escJobFailed || q.Data.Escalation == escNoProgress {
			continue
		}
		if q.Data.SubjectID == id || contains(q.Data.Blocks, id) {
			out = append(out, map[string]any{"question_id": q.Rec.ID, "title": q.Data.Title, "answer": q.Data.Answer})
		}
	}
	return out
}

// objectiveAnswers lists answered objective-wide agent/product questions.
func objectiveAnswers(b *board.Board) []map[string]any {
	var out []map[string]any
	for _, q := range b.Questions() {
		if q.Rec.State == model.QuestionAnswered && len(q.Data.Blocks) == 0 &&
			(q.Data.Escalation == "" || q.Data.Escalation == escProduct) {
			out = append(out, map[string]any{"question_id": q.Rec.ID, "title": q.Data.Title, "answer": q.Data.Answer})
		}
	}
	return out
}

func taskSuffix(b *board.Board, taskID string) string {
	if n := len(answersFor(b, taskID)); n > 0 {
		return fmt.Sprintf(":a%d", n)
	}
	return ""
}

func challengesOf(b *board.Board, targetID string) []map[string]any {
	var out []map[string]any
	for _, a := range b.ApprovalsFor(targetID) {
		if a.Data.Verdict == model.VerdictChallenge {
			out = append(out, map[string]any{"approval_id": a.Rec.ID, "persona": a.Data.Persona,
				"rationale": a.Data.Rationale, "conditions": a.Data.Conditions, "commit": a.Data.CandidateCommit})
		}
	}
	return out
}

func findingsOf(b *board.Board, route string) []map[string]any {
	var out []map[string]any
	for _, f := range b.Findings() {
		if f.Data.Route == route && (f.Rec.State == model.FindingOpen || f.Rec.State == model.FindingRouted) {
			out = append(out, map[string]any{"finding_id": f.Rec.ID, "title": f.Data.Title, "detail": f.Data.Detail, "source": f.Data.Source})
		}
	}
	return out
}

// lastApprovedRound is the highest baseline round that the challenger (or
// the user) ever approved; design rounds are counted from there.
func lastApprovedRound(b *board.Board) int {
	n := 0
	for _, bl := range b.Baselines() {
		for _, a := range b.ApprovalsFor(bl.Rec.ID) {
			if a.Data.Verdict == model.VerdictApprove && (a.Data.Persona == model.PersonaChallenger || a.Data.Persona == model.PersonaUser) {
				n = max(n, bl.Data.Round)
			}
		}
	}
	return n
}

// researchRound is 1 + the number of times the brief was invalidated.
func (w *wtx) researchRound(b *board.Board) (int, error) {
	br, ok := b.Brief()
	if !ok {
		return 1, nil
	}
	revs, err := w.tx.Revisions(br.Rec.ID)
	if err != nil {
		return 0, err
	}
	n := 1
	for _, r := range revs {
		if r.State == model.BriefInvalidated {
			n++
		}
	}
	return n, nil
}

// jobPhase computes the jobs the board needs (per the Workflow section) and
// reconciles the job table with them. Steps that change records return
// early so the caller re-derives first.
func (w *wtx) jobPhase(b *board.Board) (bool, error) {
	cfg, err := w.config()
	if err != nil {
		return false, err
	}
	lim := cfg.Limits
	obj := w.objID
	var wants []want
	switch {
	case !b.HasCurrentBrief():
		round, err := w.researchRound(b)
		if err != nil {
			return false, err
		}
		wants = append(wants, want{kind: model.JobResearch, subject: obj, subjectRev: b.Objective().Rev, round: round,
			key: fmt.Sprintf("research:%s:%d", obj, round), asgSubject: obj,
			input: map[string]any{"round": round, "assumption_findings": findingsOf(b, model.RouteAssumption), "answers": objectiveAnswers(b)}})
	case !hasApprovedBaseline(b):
		lb, ok := b.LatestBaseline()
		if ok && lb.Rec.State == model.BaselineProposed {
			wants = append(wants, want{kind: model.JobChallenge, subject: lb.Rec.ID, subjectRev: lb.Rec.Rev, round: lb.Data.Round,
				key: "challenge:" + lb.Rec.ID, asgSubject: obj,
				input: map[string]any{"baseline": model.Ref{ID: lb.Rec.ID, Rev: lb.Rec.Rev}, "round": lb.Data.Round}})
			break
		}
		round := 1
		input := map[string]any{"answers": objectiveAnswers(b), "interface_findings": findingsOf(b, model.RouteInterface)}
		if ok {
			round = lb.Data.Round + 1
			input["previous_baseline"] = model.Ref{ID: lb.Rec.ID, Rev: lb.Rec.Rev}
			input["previous_rationale"] = lb.Data.Rationale
			input["challenges"] = challengesOf(b, lb.Rec.ID)
		}
		input["round"] = round
		done := round - 1 - lastApprovedRound(b)
		if done >= lim.MaxDesignRounds*(1+grants(b, escDesignRounds, obj)) {
			return w.escalate(b, model.Question{
				Title:   "Design rounds exhausted",
				Context: fmt.Sprintf("The architect and challenger have not converged after %d design rounds. Both positions are in the design and decisions views.", done),
				Options: boundOptions("design rounds", lim.MaxDesignRounds), Recommendation: "Read the latest challenge; continue if the disagreement looks resolvable, otherwise stop.",
				Escalation: escDesignRounds, SubjectID: obj,
			})
		}
		wants = append(wants, want{kind: model.JobDesign, subject: obj, subjectRev: b.Objective().Rev, round: round,
			key: fmt.Sprintf("design:%s:%d", obj, round), asgSubject: obj, input: input})
	case !hasApprovedPlan(b):
		ab, _ := b.ApprovedBaseline()
		lp, ok := b.LatestPlan()
		if ok && lp.Rec.State == model.PlanProposed && lp.Data.Baseline.ID == ab.Rec.ID {
			wants = append(wants, want{kind: model.JobPlanCheck, subject: lp.Rec.ID, subjectRev: lp.Rec.Rev, round: lp.Data.Round,
				key: "plan_check:" + lp.Rec.ID, asgSubject: obj,
				input: map[string]any{"plan": model.Ref{ID: lp.Rec.ID, Rev: lp.Rec.Rev}, "baseline": model.Ref{ID: ab.Rec.ID, Rev: ab.Rec.Rev}}})
			break
		}
		done := 0
		for _, p := range b.Plans() {
			if p.Data.Baseline.ID == ab.Rec.ID {
				done++
			}
		}
		if done >= lim.MaxPlanRounds*(1+grants(b, escPlanRounds, obj)) {
			return w.escalate(b, model.Question{
				Title:   "Plan rounds exhausted",
				Context: fmt.Sprintf("The planner and architect have not agreed on a plan after %d rounds.", done),
				Options: boundOptions("plan rounds", lim.MaxPlanRounds), Recommendation: "Read the architect's latest challenge; continue if it looks resolvable.",
				Escalation: escPlanRounds, SubjectID: obj,
			})
		}
		round := 1
		input := map[string]any{"baseline": model.Ref{ID: ab.Rec.ID, Rev: ab.Rec.Rev}, "answers": objectiveAnswers(b)}
		if ok {
			round = lp.Data.Round + 1
			if lp.Data.Baseline.ID == ab.Rec.ID {
				input["previous_plan"] = model.Ref{ID: lp.Rec.ID, Rev: lp.Rec.Rev}
				input["challenges"] = challengesOf(b, lp.Rec.ID)
			}
		}
		input["round"] = round
		wants = append(wants, want{kind: model.JobPlan, subject: obj, subjectRev: b.Objective().Rev, round: round,
			key: fmt.Sprintf("plan:%s:%d:%s", obj, round, ab.Rec.ID), asgSubject: obj, input: input})
	default:
		live := b.LiveTasks()
		allApproved := len(live) > 0
		for _, t := range live {
			if !b.TaskApproved(t) {
				allApproved = false
			}
			if b.TaskBlockedByQuestion(t.Rec.ID) {
				continue
			}
			ref := model.Ref{ID: t.Rec.ID, Rev: t.Rec.Rev}
			switch t.Rec.State {
			case model.TaskPending:
				ready := true
				for _, d := range t.Data.Deps {
					dt, ok := b.TaskByID(d)
					ready = ready && ok && b.TaskApproved(dt)
				}
				if !ready {
					continue
				}
				changed, err := w.startTask(b, t)
				if err != nil || changed {
					return changed, err
				}
			case model.TaskImplementing:
				input := map[string]any{"task": ref, "round": t.Data.ReviewCycles, "answers": answersFor(b, t.Rec.ID),
					"review_challenges": challengesOf(b, t.Rec.ID)}
				if t.Data.CorrectsFinding != "" {
					if f, ok := b.FindingByID(t.Data.CorrectsFinding); ok {
						input["corrects_finding"] = map[string]any{"finding_id": f.Rec.ID, "title": f.Data.Title, "detail": f.Data.Detail, "candidate_id": f.Data.CandidateID}
					}
				}
				wants = append(wants, want{kind: model.JobImplement, subject: t.Rec.ID, subjectRev: t.Rec.Rev, round: t.Data.ReviewCycles,
					key: fmt.Sprintf("implement:%s:%d%s", t.Rec.ID, t.Data.ReviewCycles, taskSuffix(b, t.Rec.ID)), asgSubject: t.Rec.ID, input: input})
			case model.TaskInReview:
				wants = append(wants, want{kind: model.JobReview, subject: t.Rec.ID, subjectRev: t.Rec.Rev, round: t.Data.ReviewCycles,
					key: fmt.Sprintf("review:%s:%s%s", t.Rec.ID, t.Data.CandidateCommit, taskSuffix(b, t.Rec.ID)), asgSubject: t.Rec.ID,
					input: map[string]any{"task": ref, "commit": t.Data.CandidateCommit, "round": t.Data.ReviewCycles, "answers": answersFor(b, t.Rec.ID)}})
			}
		}
		if allApproved {
			tcs := make([]model.TaskCommit, 0, len(live))
			sig := make([]string, 0, len(live))
			for _, t := range live {
				tcs = append(tcs, model.TaskCommit{TaskID: t.Rec.ID, Rev: t.Rec.Rev, Commit: t.Data.CandidateCommit})
				sig = append(sig, t.Rec.ID+"@"+t.Data.CandidateCommit)
			}
			sort.Strings(sig)
			if !candidateMatches(b, live) {
				wants = append(wants, want{kind: model.JobIntegrate, subject: obj, subjectRev: b.Objective().Rev,
					round: len(b.Candidates()) + 1,
					key:   fmt.Sprintf("integrate:%s:%s:%d", obj, hash16(strings.Join(sig, ",")), len(b.Candidates())), asgSubject: obj,
					input: map[string]any{"tasks": tcs}})
			} else if cc, ok := b.CurrentCandidate(); ok {
				var lacking, sigs []string
				needed := false
				for _, c := range b.ActiveCriteria() {
					current := false
					for _, e := range b.EvidenceFor(c.Rec.ID) {
						current = current || b.EvidenceCurrent(e)
					}
					if current {
						continue
					}
					lacking = append(lacking, c.Rec.ID)
					sigs = append(sigs, fmt.Sprintf("%s@%d", c.Rec.ID, c.Rec.Rev))
					needed = needed || c.Data.Required
				}
				if needed {
					_, od, err := w.objective()
					if err != nil {
						return false, err
					}
					wants = append(wants, want{kind: model.JobVerify, subject: cc.Rec.ID, subjectRev: cc.Rec.Rev, round: 1,
						key: fmt.Sprintf("verify:%s:%s", cc.Rec.ID, hash16(strings.Join(sigs, ","))), asgSubject: cc.Rec.ID, fresh: true,
						input: map[string]any{"candidate": model.Ref{ID: cc.Rec.ID, Rev: cc.Rec.Rev}, "commit": cc.Data.Commit,
							"criteria": lacking, "environment": verificationEnvName(od.Overrides)}})
				}
			}
		}
	}
	return w.reconcile(b, wants)
}

func hasApprovedBaseline(b *board.Board) bool { _, ok := b.ApprovedBaseline(); return ok }
func hasApprovedPlan(b *board.Board) bool     { _, ok := b.ApprovedPlan(); return ok }

// candidateMatches reports whether a non-superseded candidate (built or
// build_failed) integrates exactly the live tasks at their current commits.
func candidateMatches(b *board.Board, live []board.Task) bool {
	for _, c := range b.Candidates() {
		if c.Rec.State == model.CandidateSuperseded || len(c.Data.Tasks) != len(live) {
			continue
		}
		in := map[string]string{}
		for _, tc := range c.Data.Tasks {
			in[tc.TaskID] = tc.Commit
		}
		ok := true
		for _, t := range live {
			ok = ok && in[t.Rec.ID] == t.Data.CandidateCommit
		}
		if ok {
			return true
		}
	}
	return false
}

// startTask assigns implementer and reviewer (independent providers) and
// moves a pending task to implementing.
func (w *wtx) startTask(b *board.Board, t board.Task) (bool, error) {
	impl, st, err := w.ensureAssignment(b, model.PersonaImplementer, t.Rec.ID, "")
	if err != nil || st != asgReady {
		return st == asgAsked, err
	}
	_, st, err = w.ensureAssignment(b, model.PersonaReviewer, t.Rec.ID, impl.Provider)
	if err != nil || st != asgReady {
		return st == asgAsked, err
	}
	_, err = w.update(t.Rec.ID, model.TaskImplementing, nil, coordinatorActor)
	return err == nil, err
}

// reconcile makes the job table match wants: missing jobs are inserted
// (INSERT OR IGNORE by dedupe key), cancelled ones re-queued, succeeded ones
// re-queued only if the user answered a question since (else a no-progress
// escalation), and queued jobs nobody wants any more are cancelled.
func (w *wtx) reconcile(b *board.Board, wants []want) (bool, error) {
	cfg, err := w.config()
	if err != nil {
		return false, err
	}
	wanted := map[string]bool{}
	for _, wt := range wants {
		wanted[wt.key] = true
	}
	// Cancel unwanted queued jobs first so a replacement can take their place.
	jobs, err := w.tx.ListJobs(w.objID)
	if err != nil {
		return false, err
	}
	for _, j := range jobs {
		if j.State == model.JobQueued && !wanted[j.DedupeKey] {
			if err := w.setJobState(j, model.JobCancelled, "no longer needed"); err != nil {
				return false, err
			}
		}
	}
	changed := false
	for _, wt := range wants {
		j, err := w.tx.GetJobByDedupeKey(wt.key)
		if err != nil && !errors.Is(err, store.ErrNotFound) {
			return false, err
		}
		if err == nil {
			switch j.State {
			case model.JobCancelled:
				if err := w.requeueJob(j, true); err != nil {
					return false, err
				}
			case model.JobSucceeded:
				since, err := w.lastAttemptStart(j)
				if err != nil {
					return false, err
				}
				progressed, err := w.lastReportChanged(j)
				if err != nil {
					return false, err
				}
				used, err := attemptsUsed(w.tx, j)
				if err != nil {
					return false, err
				}
				// Re-run when the user answered since the last attempt, or when
				// the last report did change the board (e.g. it opened a finding
				// that was routed and has come back) and attempts remain.
				if answeredSince(b, since) || (progressed && used < j.MaxAttempts) {
					if err := w.requeueJob(j, false); err != nil {
						return false, err
					}
					continue
				}
				c, err := w.escalate(b, model.Question{
					Title: fmt.Sprintf("Job %s (%s) finished without making progress", j.ID, j.Kind),
					Context: fmt.Sprintf("The %s job for %s succeeded, but the board still needs the same work. The worker may have misunderstood the task.",
						j.Kind, j.SubjectID),
					Options: retryOptions(), Recommendation: "Retry once; if it happens again, look at the attempt log.",
					Escalation: escNoProgress, SubjectID: j.ID,
				})
				if err != nil {
					return false, err
				}
				changed = changed || c
			}
			continue
		}
		busy := false
		for _, o := range jobs {
			busy = busy || (o.State == model.JobRunning && o.Kind == wt.kind && o.SubjectID == wt.subject)
		}
		if busy {
			continue
		}
		var asg model.Assignment
		var st asgStatus
		if wt.fresh {
			asg, st, err = w.freshAssignment(b, model.JobPersona[wt.kind], wt.asgSubject)
		} else {
			asg, st, err = w.ensureAssignment(b, model.JobPersona[wt.kind], wt.asgSubject, w.exclusion(b, model.JobPersona[wt.kind], wt.asgSubject))
		}
		if err != nil {
			return false, err
		}
		if st == asgAsked {
			changed = true
		}
		if st != asgReady {
			continue
		}
		job := model.Job{ID: "job_" + hash16("job/"+wt.key), ObjectiveID: w.objID, Kind: wt.kind, SubjectID: wt.subject,
			SubjectRev: wt.subjectRev, Round: wt.round, DedupeKey: wt.key, AssignmentID: asg.ID, State: model.JobQueued,
			MaxAttempts: cfg.Limits.MaxAttemptsPerJob, NotBefore: w.c.now(), Input: mustJSON(wt.input)}
		inserted, err := w.tx.InsertJob(job)
		if err != nil {
			return false, err
		}
		if inserted {
			if err := w.event(model.EvJobQueued, wt.subject, wt.subjectRev, coordinatorActor,
				map[string]any{"job_id": job.ID, "kind": job.Kind, "dedupe_key": job.DedupeKey, "assignment_id": asg.ID, "round": job.Round}); err != nil {
				return false, err
			}
			w.noteJob(job.ID)
		}
	}
	return changed, nil
}

func jobBaseKey(jobID string) string { return "coord.job_attempt_base." + jobID }

// attemptsUsed is the number of attempts a job consumed since its last
// reset (user retry / escalation retry).
func attemptsUsed(tx *store.Tx, j model.Job) (int, error) {
	v, ok, err := tx.GetMeta(jobBaseKey(j.ID))
	if err != nil || !ok {
		return j.Attempts, err
	}
	base, _ := strconv.Atoi(v)
	return max(0, j.Attempts-base), nil
}

func answeredSince(b *board.Board, t time.Time) bool {
	for _, q := range b.Questions() {
		if q.Rec.State == model.QuestionAnswered && q.Data.Escalation != escJobFailed && q.Data.Escalation != escNoProgress &&
			q.Rec.UpdatedAt.After(t) {
			return true
		}
	}
	return false
}

// lastReportChanged reports whether the job's last attempt has an accepted
// report that changed at least one record.
func (w *wtx) lastReportChanged(j model.Job) (bool, error) {
	as, err := w.tx.ListAttemptsByJob(j.ID)
	if err != nil || len(as) == 0 {
		return false, err
	}
	_, _, raw, found, err := w.tx.GetReceipt(as[len(as)-1].RequestID)
	if err != nil || !found {
		return false, err
	}
	var r api.Receipt
	if err := json.Unmarshal(raw, &r); err != nil {
		return false, err
	}
	return len(r.Records) > 0, nil
}

func (w *wtx) lastAttemptStart(j model.Job) (time.Time, error) {
	as, err := w.tx.ListAttemptsByJob(j.ID)
	if err != nil {
		return time.Time{}, err
	}
	if len(as) == 0 {
		return j.UpdatedAt, nil
	}
	return as[len(as)-1].StartedAt, nil
}

// setJobState moves a job to a terminal state and emits the matching event.
func (w *wtx) setJobState(j model.Job, state, why string) error {
	j.State = state
	if why != "" && state != model.JobSucceeded {
		j.Error = why
	}
	if err := w.tx.UpdateJob(j); err != nil {
		return mapErr(err)
	}
	typ := map[string]string{model.JobCancelled: model.EvJobCancelled, model.JobFailed: model.EvJobFailed,
		model.JobSucceeded: model.EvJobSucceeded, model.JobQueued: model.EvJobQueued}[state]
	if typ == "" {
		return nil
	}
	return w.jobEvent(j, typ, why)
}

func (w *wtx) jobEvent(j model.Job, typ, why string) error {
	payload := map[string]any{"job_id": j.ID, "kind": j.Kind, "state": j.State, "attempts": j.Attempts}
	if why != "" {
		payload["reason"] = why
	}
	e := model.Event{ObjectiveID: j.ObjectiveID, Type: typ, RecordID: j.SubjectID, Actor: coordinatorActor,
		RequestID: w.reqID, Payload: mustJSON(payload)}
	_, err := w.tx.AppendEvent(e)
	return err
}

// requeueJob moves a job back to queued (now), optionally resetting its
// attempt count, and reactivates a released assignment.
func (w *wtx) requeueJob(j model.Job, resetAttempts bool) error {
	j.State, j.Error, j.NotBefore = model.JobQueued, "", w.c.now()
	if resetAttempts {
		// The scheduler numbers attempts N = max(job.Attempts, prior N)+1 and
		// stores N in job.Attempts, so a reset is recorded as a base: the
		// attempts consumed since the reset are job.Attempts - base.
		as, err := w.tx.ListAttemptsByJob(j.ID)
		if err != nil {
			return err
		}
		base := j.Attempts
		for _, a := range as {
			base = max(base, a.N)
		}
		if err := w.tx.SetMeta(jobBaseKey(j.ID), strconv.Itoa(base)); err != nil {
			return err
		}
		j.Attempts = 0
	}
	if err := w.tx.UpdateJob(j); err != nil {
		return mapErr(err)
	}
	if a, err := w.tx.GetAssignment(j.AssignmentID); err == nil && a.State != model.AssignmentActive {
		a.State = model.AssignmentActive
		if err := w.tx.UpdateAssignment(a); err != nil {
			return err
		}
	}
	w.noteJob(j.ID)
	return w.jobEvent(j, model.EvJobQueued, "re-queued")
}
