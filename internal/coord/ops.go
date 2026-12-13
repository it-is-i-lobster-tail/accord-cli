package coord

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"sort"
	"strings"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// permit checks the persona permission matrix.
func (w *wtx) permit(op string) error {
	allowed, ok := api.Permitted[op]
	if !ok {
		return api.Errorf(api.CodeInvalid, "unknown op %q", op)
	}
	if w.actor.Persona == model.PersonaCoordinator {
		return nil
	}
	for _, p := range allowed {
		if p == w.actor.Persona {
			return nil
		}
	}
	return api.Errorf(api.CodeForbidden, "persona %s may not perform %s", w.actor.Persona, op)
}

func (w *wtx) apply(i int, ch api.Change) error {
	if err := w.permit(ch.Op); err != nil {
		return err
	}
	switch ch.Op {
	case api.OpObjectiveCreate:
		return api.Errorf(api.CodeInvalid, "objective.create must be the only change in its report")
	case api.OpObjectiveUpdate:
		return w.opObjectiveUpdate(ch)
	case api.OpObjectivePause:
		return w.opObjectivePause(ch)
	case api.OpObjectiveResume:
		return w.opObjectiveResume(ch)
	case api.OpObjectiveCancel:
		return w.opObjectiveCancel(ch)
	case api.OpCriterionAdd:
		return w.opCriterionAdd(i, ch)
	case api.OpCriterionUpdate:
		return w.opCriterionUpdate(ch)
	case api.OpCriterionRemove:
		return w.opCriterionRemove(ch)
	case api.OpBriefPut:
		return w.opBriefPut(i, ch)
	case api.OpSectionPut:
		return w.opSectionPut(i, ch)
	case api.OpSectionRemove:
		return w.opSectionRemove(ch)
	case api.OpBaselinePropose:
		return w.opBaselinePropose(i, ch)
	case api.OpPlanPropose:
		return w.opPlanPropose(i, ch)
	case api.OpApprovalSubmit:
		return w.opApprovalSubmit(i, ch)
	case api.OpTaskSubmit:
		return w.opTaskSubmit(ch)
	case api.OpTaskBlock:
		return w.opTaskBlock(ch)
	case api.OpCandidateRecord:
		return w.opCandidateRecord(i, ch)
	case api.OpEvidenceRecord:
		return w.opEvidenceRecord(i, ch)
	case api.OpFindingOpen:
		return w.opFindingOpen(i, ch)
	case api.OpFindingResolve:
		return w.opFindingClose(ch, model.FindingResolved)
	case api.OpFindingDismiss:
		return w.opFindingClose(ch, model.FindingDismissed)
	case api.OpQuestionAsk:
		return w.opQuestionAsk(i, ch)
	case api.OpQuestionAnswer:
		return w.opQuestionAnswer(ch)
	case api.OpExceptionAccept:
		return w.opExceptionAccept(i, ch)
	case api.OpExceptionRevoke:
		return w.opExceptionRevoke(ch)
	case api.OpJobRetry:
		return w.opJobRetry(ch)
	}
	return api.Errorf(api.CodeInvalid, "unknown op %q", ch.Op)
}

// ---------------------------------------------------------------- helpers

// decodePayload strictly decodes a change payload (unknown fields rejected).
// Empty data decodes to the zero value.
func decodePayload[T any](ch api.Change) (T, error) {
	var v T
	d := bytes.TrimSpace(ch.Data)
	if len(d) == 0 || bytes.Equal(d, []byte("null")) {
		return v, nil
	}
	dec := json.NewDecoder(bytes.NewReader(d))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&v); err != nil {
		return v, api.Errorf(api.CodeInvalid, "invalid %s payload: %v", ch.Op, err)
	}
	if dec.More() {
		return v, api.Errorf(api.CodeInvalid, "invalid %s payload: trailing data", ch.Op)
	}
	return v, nil
}

func requireNoID(ch api.Change) error {
	if ch.ID != "" {
		return api.Errorf(api.CodeInvalid, "%s creates a record; id must be empty", ch.Op)
	}
	return nil
}

// target loads the record a change names, checking kind and objective.
func (w *wtx) target(ch api.Change, kind model.Kind) (model.Record, error) {
	if ch.ID == "" {
		return model.Record{}, api.Errorf(api.CodeInvalid, "%s requires an id", ch.Op)
	}
	r, err := w.tx.GetRecord(ch.ID)
	if err != nil {
		return r, mapErr(err)
	}
	if r.ObjectiveID != w.objID {
		return r, api.Errorf(api.CodeForbidden, "record %s belongs to another objective", ch.ID)
	}
	if r.Kind != kind {
		return r, api.Errorf(api.CodeInvalid, "record %s is a %s, not a %s", ch.ID, r.Kind, kind)
	}
	return r, nil
}

func (w *wtx) objectiveTarget(ch api.Change) error {
	if ch.ID != "" && ch.ID != w.objID {
		return api.Errorf(api.CodeInvalid, "%s targets the report's objective; id must be empty or %s", ch.Op, w.objID)
	}
	return nil
}

func blank(s string) bool { return strings.TrimSpace(s) == "" }

func validateCriterion(cr *model.Criterion) error {
	if blank(cr.Text) {
		return api.Errorf(api.CodeInvalid, "criterion text is required")
	}
	if cr.Check == "" {
		cr.Check = model.CheckSystem
	}
	switch cr.Check {
	case model.CheckManual, model.CheckUnit, model.CheckSystem:
	default:
		return api.Errorf(api.CodeInvalid, "criterion check %q is not one of manual, unit, system", cr.Check)
	}
	return nil
}

var shaRe = regexp.MustCompile(`^[0-9a-f]{64}$`)

func validateArtifact(ref *model.ArtifactRef) error {
	if ref == nil {
		return nil
	}
	if !shaRe.MatchString(ref.SHA256) {
		return api.Errorf(api.CodeInvalid, "artifact sha256 %q is not 64 lowercase hex characters", ref.SHA256)
	}
	return nil
}

// grants counts the "continue" answers given to escalation esc for subject.
func grants(b *board.Board, esc, subject string) int {
	n := 0
	for _, q := range b.Questions() {
		if q.Rec.State == model.QuestionAnswered && q.Data.Escalation == esc && q.Data.SubjectID == subject &&
			q.Data.Answer != nil && q.Data.Answer.OptionKey == optContinue {
			n++
		}
	}
	return n
}

// ---------------------------------------------------------------- objective

// gitRepoInfo validates that path is inside a git work tree and returns the
// top-level directory and the base branch (default: the current branch).
func gitRepoInfo(path, branch string) (string, string, error) {
	if blank(path) {
		return "", "", api.Errorf(api.CodeInvalid, "repo_path is required")
	}
	abs, err := filepath.Abs(path)
	if err != nil {
		return "", "", api.Errorf(api.CodeInvalid, "repo_path: %v", err)
	}
	if st, err := os.Stat(abs); err != nil || !st.IsDir() {
		return "", "", api.Errorf(api.CodeInvalid, "repo_path %s is not an existing directory", abs)
	}
	git := func(args ...string) (string, error) {
		cmd := exec.Command("git", append([]string{"-C", abs}, args...)...)
		cmd.Env = append(os.Environ(), "GIT_TERMINAL_PROMPT=0", "LC_ALL=C")
		out, err := cmd.Output()
		return strings.TrimSpace(string(out)), err
	}
	top, err := git("rev-parse", "--show-toplevel")
	if err != nil || top == "" {
		return "", "", api.Errorf(api.CodeInvalid, "repo_path %s is not a git repository", abs)
	}
	if branch == "" {
		b, err := git("symbolic-ref", "--short", "-q", "HEAD")
		if err != nil || b == "" {
			return "", "", api.Errorf(api.CodeInvalid, "repository %s has a detached HEAD; specify base_branch", top)
		}
		return top, b, nil
	}
	if strings.HasPrefix(branch, "-") || strings.ContainsAny(branch, " \t\n") {
		return "", "", api.Errorf(api.CodeInvalid, "invalid base_branch %q", branch)
	}
	if _, err := git("rev-parse", "--verify", "--quiet", branch+"^{commit}"); err != nil {
		return "", "", api.Errorf(api.CodeInvalid, "base_branch %q does not exist in %s", branch, top)
	}
	return top, branch, nil
}

func (w *wtx) opObjectiveCreate(i int, ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.ObjectiveCreate](ch)
	if err != nil {
		return err
	}
	if blank(p.Title) {
		return api.Errorf(api.CodeInvalid, "title is required")
	}
	if len(p.Criteria) == 0 {
		return api.Errorf(api.CodeInvalid, "at least one criterion is required")
	}
	for k := range p.Criteria {
		if err := validateCriterion(&p.Criteria[k]); err != nil {
			return err
		}
	}
	if err := w.c.validateOverrides(p.Overrides); err != nil {
		return err
	}
	top, branch, err := gitRepoInfo(p.RepoPath, p.BaseBranch)
	if err != nil {
		return err
	}
	id := w.changeID(model.KindObjective, i, 0)
	w.objID = id
	od := model.Objective{Title: strings.TrimSpace(p.Title), Description: p.Description, RepoPath: top, BaseBranch: branch,
		Phase: model.PhaseResearch, Readiness: model.NotReady, Overrides: p.Overrides}
	if _, err := w.create(id, model.KindObjective, "", model.ObjActive, od, w.actorString()); err != nil {
		return err
	}
	for k, cr := range p.Criteria {
		if _, err := w.create(w.changeID(model.KindCriterion, i, k+1), model.KindCriterion, "", model.CritActive, cr, w.actorString()); err != nil {
			return err
		}
	}
	return nil
}

func (w *wtx) opObjectiveUpdate(ch api.Change) error {
	if err := w.objectiveTarget(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.ObjectiveUpdate](ch)
	if err != nil {
		return err
	}
	if p.Title != nil && blank(*p.Title) {
		return api.Errorf(api.CodeInvalid, "title must not be empty")
	}
	if err := w.c.validateOverrides(p.Overrides); err != nil {
		return err
	}
	return w.setObjective("", w.actorString(), func(o *model.Objective) {
		if p.Title != nil {
			o.Title = strings.TrimSpace(*p.Title)
		}
		if p.Description != nil {
			o.Description = *p.Description
		}
		if p.Overrides != nil {
			o.Overrides = p.Overrides
		}
	})
}

func (w *wtx) opObjectivePause(ch api.Change) error {
	if err := w.objectiveTarget(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.Reason](ch)
	if err != nil {
		return err
	}
	r, _, err := w.objective()
	if err != nil {
		return err
	}
	switch r.State {
	case model.ObjActive, model.ObjWaitingInput, model.ObjBlocked:
	default:
		return api.Errorf(api.CodeGate, "cannot pause an objective that is %s", r.State)
	}
	reason := p.Reason
	if reason == "" {
		reason = "paused by user"
	}
	return w.setObjective(model.ObjPaused, w.actorString(), func(o *model.Objective) { o.StatusReason = reason })
}

func (w *wtx) opObjectiveResume(ch api.Change) error {
	if err := w.objectiveTarget(ch); err != nil {
		return err
	}
	if _, err := decodePayload[api.Reason](ch); err != nil {
		return err
	}
	r, _, err := w.objective()
	if err != nil {
		return err
	}
	if r.State != model.ObjPaused && r.State != model.ObjFailed {
		return api.Errorf(api.CodeGate, "cannot resume an objective that is %s", r.State)
	}
	return w.setObjective(model.ObjActive, w.actorString(), func(o *model.Objective) { o.StatusReason = "" })
}

func (w *wtx) opObjectiveCancel(ch api.Change) error {
	if err := w.objectiveTarget(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.Reason](ch)
	if err != nil {
		return err
	}
	reason := p.Reason
	if reason == "" {
		reason = "cancelled by user"
	}
	return w.cancelObjective(reason, w.actorString())
}

// cancelObjective moves the objective to cancelled and cancels its queued
// jobs. Running attempts finish, but their reports are rejected (gate).
func (w *wtx) cancelObjective(reason, actor string) error {
	if err := w.setObjective(model.ObjCancelled, actor, func(o *model.Objective) { o.StatusReason = reason }); err != nil {
		return err
	}
	return w.cancelQueuedJobs("objective cancelled: " + reason)
}

func (w *wtx) cancelQueuedJobs(why string) error {
	jobs, err := w.tx.ListJobs(w.objID)
	if err != nil {
		return err
	}
	for _, j := range jobs {
		if j.State == model.JobQueued {
			if err := w.setJobState(j, model.JobCancelled, why); err != nil {
				return err
			}
		}
	}
	return nil
}

// ---------------------------------------------------------------- criteria

func (w *wtx) opCriterionAdd(i int, ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	cr, err := decodePayload[model.Criterion](ch)
	if err != nil {
		return err
	}
	if err := validateCriterion(&cr); err != nil {
		return err
	}
	_, err = w.create(w.changeID(model.KindCriterion, i, 0), model.KindCriterion, "", model.CritActive, cr, w.actorString())
	return err
}

func (w *wtx) opCriterionUpdate(ch api.Change) error {
	r, err := w.target(ch, model.KindCriterion)
	if err != nil {
		return err
	}
	if r.State != model.CritActive {
		return api.Errorf(api.CodeGate, "criterion %s is %s", r.ID, r.State)
	}
	cr, err := decodePayload[model.Criterion](ch)
	if err != nil {
		return err
	}
	if err := validateCriterion(&cr); err != nil {
		return err
	}
	_, err = w.update(r.ID, "", cr, w.actorString())
	return err
}

func (w *wtx) opCriterionRemove(ch api.Change) error {
	r, err := w.target(ch, model.KindCriterion)
	if err != nil {
		return err
	}
	if _, err := decodePayload[api.Reason](ch); err != nil {
		return err
	}
	if r.State != model.CritActive {
		return api.Errorf(api.CodeGate, "criterion %s is already %s", r.ID, r.State)
	}
	_, err = w.update(r.ID, model.CritRemoved, nil, w.actorString())
	return err
}

// ---------------------------------------------------------------- research / design

func (w *wtx) opBriefPut(i int, ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	br, err := decodePayload[model.Brief](ch)
	if err != nil {
		return err
	}
	if blank(br.Summary) {
		return api.Errorf(api.CodeInvalid, "brief summary is required")
	}
	for _, s := range br.Sources {
		if blank(s.Title) {
			return api.Errorf(api.CodeInvalid, "every brief source needs a title")
		}
	}
	if br.Sources == nil {
		br.Sources = []model.Source{}
	}
	ex, err := w.tx.GetRecordByKey(w.objID, model.KindBrief, "brief")
	if err == nil {
		_, err = w.update(ex.ID, model.BriefCurrent, br, w.actorString())
		return err
	}
	_, err = w.create(w.changeID(model.KindBrief, i, 0), model.KindBrief, "brief", model.BriefCurrent, br, w.actorString())
	return err
}

// gateDesign: section and baseline changes are allowed only while the phase
// is design (a current brief exists and there is no approved current baseline).
func gateDesign(b *board.Board) error {
	if !b.HasCurrentBrief() {
		return api.Errorf(api.CodeGate, "design changes need a current research brief (phase is research)")
	}
	if ab, ok := b.ApprovedBaseline(); ok {
		return api.Errorf(api.CodeGate, "the design is approved (baseline %s); design changes are allowed only while design is open", ab.Rec.ID)
	}
	return nil
}

func (w *wtx) opSectionPut(i int, ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.SectionPut](ch)
	if err != nil {
		return err
	}
	if blank(p.Key) || blank(p.Title) {
		return api.Errorf(api.CodeInvalid, "section key and title are required")
	}
	b, err := w.board()
	if err != nil {
		return err
	}
	if err := gateDesign(b); err != nil {
		return err
	}
	data := model.Section{Title: p.Title, Body: p.Body}
	if s, ok := b.SectionByKey(p.Key); ok {
		if s.Rec.State == model.SectionCurrent && s.Data == data {
			return nil // unchanged: no new revision, approvals stay current
		}
		_, err = w.update(s.Rec.ID, model.SectionCurrent, data, w.actorString())
		return err
	}
	_, err = w.create(w.changeID(model.KindSection, i, 0), model.KindSection, p.Key, model.SectionCurrent, data, w.actorString())
	return err
}

func (w *wtx) opSectionRemove(ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.SectionRemove](ch)
	if err != nil {
		return err
	}
	if blank(p.Key) {
		return api.Errorf(api.CodeInvalid, "section key is required")
	}
	b, err := w.board()
	if err != nil {
		return err
	}
	if err := gateDesign(b); err != nil {
		return err
	}
	s, ok := b.SectionByKey(p.Key)
	if !ok || s.Rec.State == model.SectionRemoved {
		return api.Errorf(api.CodeNotFound, "no current section with key %q", p.Key)
	}
	_, err = w.update(s.Rec.ID, model.SectionRemoved, nil, w.actorString())
	return err
}

func (w *wtx) opBaselinePropose(i int, ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.BaselinePropose](ch)
	if err != nil {
		return err
	}
	if blank(p.Rationale) {
		return api.Errorf(api.CodeInvalid, "baseline rationale is required")
	}
	b, err := w.board()
	if err != nil {
		return err
	}
	if err := gateDesign(b); err != nil {
		return err
	}
	bl := model.Baseline{Round: 1, Rationale: p.Rationale, Sections: []model.Ref{}, Criteria: []model.Ref{}}
	if lb, ok := b.LatestBaseline(); ok {
		bl.Round = lb.Data.Round + 1
	}
	for _, s := range b.CurrentSections() {
		bl.Sections = append(bl.Sections, model.Ref{ID: s.Rec.ID, Rev: s.Rec.Rev})
	}
	if len(bl.Sections) == 0 {
		return api.Errorf(api.CodeGate, "a baseline needs at least one section")
	}
	for _, c := range b.ActiveCriteria() {
		bl.Criteria = append(bl.Criteria, model.Ref{ID: c.Rec.ID, Rev: c.Rec.Rev})
	}
	if br, ok := b.Brief(); ok {
		bl.Brief = &model.Ref{ID: br.Rec.ID, Rev: br.Rec.Rev}
	}
	rec, err := w.create(w.changeID(model.KindBaseline, i, 0), model.KindBaseline, "", model.BaselineProposed, bl, w.actorString())
	if err != nil {
		return err
	}
	appr := model.Approval{Target: model.Ref{ID: rec.ID, Rev: rec.Rev}, TargetKind: model.KindBaseline,
		Verdict: model.VerdictApprove, Rationale: p.Rationale, Persona: w.actor.Persona}
	if w.asg != nil {
		appr.Provider, appr.AssignmentID = w.asg.Provider, w.asg.ID
	}
	_, err = w.create(w.changeID(model.KindApproval, i, 1), model.KindApproval, "", model.ApprovalRecorded, appr, w.actorString())
	return err
}

// ---------------------------------------------------------------- planning

const reservedKeySep = "~r"

// planKey is the planner's key of a task record (records recreated under a
// taken key carry a "~r<round>" suffix).
func planKey(recKey string) string {
	if i := strings.Index(recKey, reservedKeySep); i >= 0 {
		return recKey[:i]
	}
	return recKey
}

func sortedCopy(s []string) []string {
	out := append([]string{}, s...)
	sort.Strings(out)
	return out
}

func sameSet(a, b []string) bool {
	x, y := sortedCopy(a), sortedCopy(b)
	if len(x) != len(y) {
		return false
	}
	for i := range x {
		if x[i] != y[i] {
			return false
		}
	}
	return true
}

func sameTaskContent(a, b model.Task) bool {
	return a.Title == b.Title && a.Description == b.Description && a.Tests == b.Tests &&
		sameSet(a.Criteria, b.Criteria) && sameSet(a.Deps, b.Deps)
}

func (w *wtx) opPlanPropose(i int, ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.PlanPropose](ch)
	if err != nil {
		return err
	}
	b, err := w.board()
	if err != nil {
		return err
	}
	ab, ok := b.ApprovedBaseline()
	if !ok {
		return api.Errorf(api.CodeGate, "planning requires a current approved design baseline")
	}
	if ap, ok := b.ApprovedPlan(); ok {
		return api.Errorf(api.CodeGate, "plan %s is already approved and current", ap.Rec.ID)
	}
	if len(p.Tasks) == 0 {
		return api.Errorf(api.CodeInvalid, "a plan needs at least one task")
	}
	byKey := map[string]api.PlanTask{}
	for _, t := range p.Tasks {
		if blank(t.Key) || strings.Contains(t.Key, reservedKeySep) {
			return api.Errorf(api.CodeInvalid, "every task needs a key (not containing %q)", reservedKeySep)
		}
		if _, dup := byKey[t.Key]; dup {
			return api.Errorf(api.CodeInvalid, "duplicate task key %q", t.Key)
		}
		if blank(t.Title) {
			return api.Errorf(api.CodeInvalid, "task %q needs a title", t.Key)
		}
		for _, cid := range t.Criteria {
			c, ok := b.CriterionByID(cid)
			if !ok || c.Rec.State != model.CritActive {
				return api.Errorf(api.CodeInvalid, "task %q names criterion %s which is not an active criterion", t.Key, cid)
			}
		}
		byKey[t.Key] = t
	}
	for _, t := range p.Tasks {
		for _, d := range t.Deps {
			if _, ok := byKey[d]; !ok || d == t.Key {
				return api.Errorf(api.CodeInvalid, "task %q depends on %q which is not another task in the plan", t.Key, d)
			}
		}
	}
	for _, c := range b.ActiveCriteria() {
		if !c.Data.Required {
			continue
		}
		covered := false
		for _, t := range p.Tasks {
			covered = covered || contains(t.Criteria, c.Rec.ID)
		}
		if !covered {
			return api.Errorf(api.CodeGate, "required criterion %s (%q) is not covered by any task", c.Rec.ID, c.Data.Text)
		}
	}
	// Topological order (Kahn, stable by plan order); a leftover means a cycle.
	order := make([]api.PlanTask, 0, len(p.Tasks))
	placed := map[string]bool{}
	for len(order) < len(p.Tasks) {
		progress := false
		for _, t := range p.Tasks {
			if placed[t.Key] {
				continue
			}
			ready := true
			for _, d := range t.Deps {
				ready = ready && placed[d]
			}
			if ready {
				order = append(order, t)
				placed[t.Key] = true
				progress = true
			}
		}
		if !progress {
			return api.Errorf(api.CodeInvalid, "task dependencies contain a cycle")
		}
	}
	round := 1
	if lp, ok := b.LatestPlan(); ok {
		round = lp.Data.Round + 1
	}
	// Existing candidates for carry-over: the newest live non-corrective task per planner key.
	existing := map[string]board.Task{}
	usedKeys := map[string]bool{}
	for _, t := range b.Tasks() {
		usedKeys[t.Rec.Key] = true
		if t.Rec.State == model.TaskCancelled || t.Data.CorrectsFinding != "" {
			continue
		}
		existing[planKey(t.Rec.Key)] = t
	}
	idByKey := map[string]string{}
	kept := map[string]bool{}
	refs := make([]model.Ref, 0, len(order))
	for k, pt := range order {
		deps := make([]string, 0, len(pt.Deps))
		for _, d := range pt.Deps {
			deps = append(deps, idByKey[d])
		}
		crits := append([]string{}, pt.Criteria...)
		content := model.Task{Title: pt.Title, Description: pt.Description, Criteria: crits, Deps: deps, Tests: pt.Tests}
		if ex, ok := existing[pt.Key]; ok && sameTaskContent(ex.Data, content) {
			idByKey[pt.Key] = ex.Rec.ID
			kept[ex.Rec.ID] = true
			refs = append(refs, model.Ref{ID: ex.Rec.ID, Rev: ex.Rec.Rev})
			continue
		}
		key := pt.Key
		for n := 0; usedKeys[key]; n++ {
			key = fmt.Sprintf("%s%s%d", pt.Key, reservedKeySep, round)
			if n > 0 {
				key = fmt.Sprintf("%s.%d", key, n)
			}
		}
		usedKeys[key] = true
		rec, err := w.create(w.changeID(model.KindTask, i, k+1), model.KindTask, key, model.TaskPlanned, content, w.actorString())
		if err != nil {
			return err
		}
		idByKey[pt.Key] = rec.ID
		refs = append(refs, model.Ref{ID: rec.ID, Rev: rec.Rev})
	}
	// Coordinator obligation: tasks of earlier plans that are not carried over are cancelled.
	for _, t := range b.LiveTasks() {
		if t.Data.CorrectsFinding == "" && !kept[t.Rec.ID] {
			if _, err := w.update(t.Rec.ID, model.TaskCancelled, nil, coordinatorActor); err != nil {
				return err
			}
		}
	}
	plan := model.Plan{Round: round, Baseline: model.Ref{ID: ab.Rec.ID, Rev: ab.Rec.Rev}, Tasks: refs}
	_, err = w.create(w.changeID(model.KindPlan, i, 0), model.KindPlan, "", model.PlanProposed, plan, w.actorString())
	return err
}

// ---------------------------------------------------------------- approvals

func (w *wtx) opApprovalSubmit(i int, ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.ApprovalSubmit](ch)
	if err != nil {
		return err
	}
	if p.Verdict != model.VerdictApprove && p.Verdict != model.VerdictChallenge {
		return api.Errorf(api.CodeInvalid, "verdict must be approve or challenge")
	}
	if p.Verdict == model.VerdictChallenge && blank(p.Rationale) {
		return api.Errorf(api.CodeInvalid, "a challenge needs a rationale")
	}
	if p.Target.ID == "" {
		return api.Errorf(api.CodeInvalid, "approval target id is required")
	}
	tr, err := w.tx.GetRecord(p.Target.ID)
	if err != nil {
		return mapErr(err)
	}
	if tr.ObjectiveID != w.objID {
		return api.Errorf(api.CodeForbidden, "record %s belongs to another objective", tr.ID)
	}
	if p.Target.Rev != tr.Rev {
		return conflictErr(map[string][2]int{tr.ID: {p.Target.Rev, tr.Rev}})
	}
	b, err := w.board()
	if err != nil {
		return err
	}
	cfg, err := w.config()
	if err != nil {
		return err
	}
	per := w.actor.Persona
	appr := model.Approval{Target: model.Ref{ID: tr.ID, Rev: tr.Rev}, TargetKind: tr.Kind, Verdict: p.Verdict,
		Rationale: p.Rationale, Conditions: p.Conditions, Persona: per}
	if w.asg != nil {
		appr.Provider, appr.AssignmentID = w.asg.Provider, w.asg.ID
	}
	approve := p.Verdict == model.VerdictApprove
	var after func() error
	switch tr.Kind {
	case model.KindBaseline:
		if per != model.PersonaChallenger && per != model.PersonaUser {
			return api.Errorf(api.CodeForbidden, "baseline verdicts are the challenger's (or yours)")
		}
		if lb, ok := b.LatestBaseline(); !ok || lb.Rec.ID != tr.ID {
			return api.Errorf(api.CodeGate, "baseline %s is not the latest baseline", tr.ID)
		}
		if tr.State != model.BaselineProposed {
			return api.Errorf(api.CodeGate, "baseline %s is %s, not proposed", tr.ID, tr.State)
		}
		if per == model.PersonaChallenger && !cfg.AllowSameProvider {
			for _, a := range b.ApprovalsFor(tr.ID) {
				if a.Data.Persona == model.PersonaArchitect && a.Data.Provider != "" && a.Data.Provider == w.asg.Provider {
					return api.Errorf(api.CodeForbidden, "the challenger must use a different provider than the architect (%s)", a.Data.Provider)
				}
			}
		}
		state := model.BaselineChallenged
		if approve {
			state = model.BaselineApproved
		}
		after = func() error { _, err := w.update(tr.ID, state, nil, w.actorString()); return err }
	case model.KindPlan:
		if per != model.PersonaArchitect && per != model.PersonaUser {
			return api.Errorf(api.CodeForbidden, "plan verdicts are the architect's (or yours)")
		}
		if lp, ok := b.LatestPlan(); !ok || lp.Rec.ID != tr.ID {
			return api.Errorf(api.CodeGate, "plan %s is not the latest plan", tr.ID)
		}
		if tr.State != model.PlanProposed {
			return api.Errorf(api.CodeGate, "plan %s is %s, not proposed", tr.ID, tr.State)
		}
		pl, _ := b.PlanByID(tr.ID)
		after = func() error {
			if !approve {
				_, err := w.update(tr.ID, model.PlanChallenged, nil, w.actorString())
				return err
			}
			if _, err := w.update(tr.ID, model.PlanApproved, nil, w.actorString()); err != nil {
				return err
			}
			for _, ref := range pl.Data.Tasks {
				if t, ok := b.TaskByID(ref.ID); ok && t.Rec.State == model.TaskPlanned {
					if _, err := w.update(t.Rec.ID, model.TaskPending, nil, w.actorString()); err != nil {
						return err
					}
				}
			}
			return nil
		}
	case model.KindTask:
		t, _ := b.TaskByID(tr.ID)
		if per == model.PersonaReviewer {
			if w.asg.SubjectID != t.Rec.ID {
				return api.Errorf(api.CodeForbidden, "only task %s's reviewer may judge it", t.Rec.ID)
			}
		} else if per != model.PersonaUser {
			return api.Errorf(api.CodeForbidden, "task verdicts are the task reviewer's (or yours)")
		}
		if t.Rec.State != model.TaskInReview {
			return api.Errorf(api.CodeGate, "task %s is %s, not in_review", t.Rec.ID, t.Rec.State)
		}
		if p.CandidateCommit == "" || p.CandidateCommit != t.Data.CandidateCommit {
			return api.Errorf(api.CodeGate, "approval names commit %q but task %s's candidate commit is %q",
				p.CandidateCommit, t.Rec.ID, t.Data.CandidateCommit)
		}
		if per == model.PersonaReviewer && !cfg.AllowSameProvider {
			if impl, err := w.tx.FindAssignment(w.objID, model.PersonaImplementer, t.Rec.ID); err == nil && impl.Provider == w.asg.Provider {
				return api.Errorf(api.CodeForbidden, "the reviewer must use a different provider than the implementer (%s)", impl.Provider)
			}
		}
		appr.CandidateCommit = p.CandidateCommit
		after = func() error {
			if approve {
				_, err := w.update(t.Rec.ID, model.TaskApproved, nil, w.actorString())
				return err
			}
			d := t.Data
			d.ReviewCycles++
			state := model.TaskImplementing
			if d.ReviewCycles >= cfg.Limits.MaxReviewCycles*(1+grants(b, escReviewCycles, t.Rec.ID)) {
				state = model.TaskEscalated
			}
			_, err := w.update(t.Rec.ID, state, d, w.actorString())
			return err
		}
	case model.KindCandidate:
		if per != model.PersonaUser {
			return api.Errorf(api.CodeForbidden, "candidate verdicts are yours")
		}
		c, _ := b.CandidateByID(tr.ID)
		appr.CandidateCommit = c.Data.Commit
		if p.CandidateCommit != "" && p.CandidateCommit != c.Data.Commit {
			return api.Errorf(api.CodeGate, "approval names commit %q but candidate %s is %q", p.CandidateCommit, c.Rec.ID, c.Data.Commit)
		}
	default:
		return api.Errorf(api.CodeInvalid, "records of kind %s cannot be approved", tr.Kind)
	}
	if _, err := w.create(w.changeID(model.KindApproval, i, 0), model.KindApproval, "", model.ApprovalRecorded, appr, w.actorString()); err != nil {
		return err
	}
	if after != nil {
		return after()
	}
	return nil
}

// ---------------------------------------------------------------- tasks

func (w *wtx) implementerOf(ch api.Change) (board.Task, error) {
	r, err := w.target(ch, model.KindTask)
	if err != nil {
		return board.Task{}, err
	}
	if w.asg != nil && w.asg.SubjectID != r.ID {
		return board.Task{}, api.Errorf(api.CodeForbidden, "only task %s's implementer may act on it", r.ID)
	}
	t, err := decodeRec[model.Task](r)
	if err != nil {
		return board.Task{}, err
	}
	return board.Task{Rec: r, Data: t}, nil
}

func (w *wtx) opTaskSubmit(ch api.Change) error {
	t, err := w.implementerOf(ch)
	if err != nil {
		return err
	}
	p, err := decodePayload[api.TaskSubmit](ch)
	if err != nil {
		return err
	}
	if t.Rec.State != model.TaskImplementing {
		return api.Errorf(api.CodeGate, "task %s is %s, not implementing", t.Rec.ID, t.Rec.State)
	}
	if blank(p.CandidateCommit) {
		return api.Errorf(api.CodeInvalid, "candidate_commit is required")
	}
	d := t.Data
	if p.BaseCommit != "" {
		d.BaseCommit = strings.TrimSpace(p.BaseCommit)
	}
	if p.Branch != "" {
		d.Branch = p.Branch
	}
	if d.BaseCommit != "" && strings.TrimSpace(p.CandidateCommit) == d.BaseCommit {
		return api.Errorf(api.CodeGate, "candidate commit equals the task's base commit; nothing was committed")
	}
	d.CandidateCommit, d.Summary = strings.TrimSpace(p.CandidateCommit), p.Summary
	_, err = w.update(t.Rec.ID, model.TaskInReview, d, w.actorString())
	return err
}

func (w *wtx) opTaskBlock(ch api.Change) error {
	t, err := w.implementerOf(ch)
	if err != nil {
		return err
	}
	p, err := decodePayload[api.Reason](ch)
	if err != nil {
		return err
	}
	if blank(p.Reason) {
		return api.Errorf(api.CodeInvalid, "a blocker needs a reason")
	}
	if t.Rec.State != model.TaskImplementing {
		return api.Errorf(api.CodeGate, "task %s is %s, not implementing", t.Rec.ID, t.Rec.State)
	}
	d := t.Data
	d.Blocker = p.Reason
	_, err = w.update(t.Rec.ID, model.TaskBlocked, d, w.actorString())
	return err
}

// ---------------------------------------------------------------- integration / verification

func (w *wtx) opCandidateRecord(i int, ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.CandidateRecord](ch)
	if err != nil {
		return err
	}
	if blank(p.Commit) {
		return api.Errorf(api.CodeInvalid, "commit is required")
	}
	if p.BuildResult != "pass" && p.BuildResult != "fail" {
		return api.Errorf(api.CodeInvalid, "build_result must be pass or fail")
	}
	if err := validateArtifact(p.BuildLog); err != nil {
		return err
	}
	b, err := w.board()
	if err != nil {
		return err
	}
	live := b.LiveTasks()
	if len(live) == 0 {
		return api.Errorf(api.CodeGate, "there are no tasks to integrate")
	}
	listed := map[string]model.TaskCommit{}
	for _, tc := range p.Tasks {
		if _, dup := listed[tc.TaskID]; dup {
			return api.Errorf(api.CodeInvalid, "task %s listed twice", tc.TaskID)
		}
		listed[tc.TaskID] = tc
	}
	tasks := make([]model.TaskCommit, 0, len(live))
	for _, t := range live {
		if !b.TaskApproved(t) {
			return api.Errorf(api.CodeGate, "task %s is %s, not approved at its current commit", t.Rec.ID, t.Rec.State)
		}
		tc, ok := listed[t.Rec.ID]
		if !ok {
			return api.Errorf(api.CodeGate, "approved task %s is not included", t.Rec.ID)
		}
		if tc.Commit != t.Data.CandidateCommit {
			return api.Errorf(api.CodeGate, "task %s is listed at %q but its approved commit is %q", t.Rec.ID, tc.Commit, t.Data.CandidateCommit)
		}
		if tc.Rev == 0 {
			tc.Rev = t.Rec.Rev
		}
		if tc.Rev < 1 || tc.Rev > t.Rec.Rev {
			return api.Errorf(api.CodeInvalid, "task %s listed at rev %d, task is at rev %d", t.Rec.ID, tc.Rev, t.Rec.Rev)
		}
		tasks = append(tasks, tc)
		delete(listed, t.Rec.ID)
	}
	for id := range listed {
		return api.Errorf(api.CodeGate, "candidate lists %s which is not a live task", id)
	}
	_, od, err := w.objective()
	if err != nil {
		return err
	}
	env := p.Environment
	if env == "" {
		env = verificationEnvName(od.Overrides)
	}
	for _, c := range b.Candidates() {
		if c.Rec.State != model.CandidateSuperseded {
			if _, err := w.update(c.Rec.ID, model.CandidateSuperseded, nil, w.actorString()); err != nil {
				return err
			}
		}
	}
	state := model.CandidateBuilt
	if p.BuildResult == "fail" {
		state = model.CandidateBuildFailed
	}
	cand := model.Candidate{Commit: strings.TrimSpace(p.Commit), Branch: p.Branch, Tasks: tasks, BuildCommand: p.BuildCommand,
		Environment: env, BuildResult: p.BuildResult, BuildLog: p.BuildLog, Notes: p.Notes}
	_, err = w.create(w.changeID(model.KindCandidate, i, 0), model.KindCandidate, "", state, cand, w.actorString())
	return err
}

func (w *wtx) opEvidenceRecord(i int, ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.EvidenceRecord](ch)
	if err != nil {
		return err
	}
	if p.Result != model.ResultPass && p.Result != model.ResultFail {
		return api.Errorf(api.CodeInvalid, "result must be pass or fail")
	}
	if blank(p.Procedure) {
		return api.Errorf(api.CodeInvalid, "procedure is required")
	}
	for k := range p.Artifacts {
		if err := validateArtifact(&p.Artifacts[k]); err != nil {
			return err
		}
	}
	b, err := w.board()
	if err != nil {
		return err
	}
	c, ok := b.CriterionByID(p.CriterionID)
	if !ok {
		return api.Errorf(api.CodeNotFound, "criterion %q not found", p.CriterionID)
	}
	if c.Rec.State != model.CritActive {
		return api.Errorf(api.CodeGate, "criterion %s is %s", c.Rec.ID, c.Rec.State)
	}
	if p.CriterionRev != 0 && p.CriterionRev != c.Rec.Rev {
		return api.Errorf(api.CodeGate, "criterion %s is at rev %d, not %d (stale evidence is rejected)", c.Rec.ID, c.Rec.Rev, p.CriterionRev)
	}
	cand, ok := b.CurrentCandidate()
	if !ok {
		return api.Errorf(api.CodeGate, "there is no current built candidate")
	}
	if p.CandidateID != "" && p.CandidateID != cand.Rec.ID {
		return api.Errorf(api.CodeGate, "candidate %s is not the current built candidate (%s)", p.CandidateID, cand.Rec.ID)
	}
	if w.asg != nil && w.asg.SubjectID != cand.Rec.ID {
		return api.Errorf(api.CodeForbidden, "this tester assignment is for candidate %s, not %s", w.asg.SubjectID, cand.Rec.ID)
	}
	env := p.Environment
	if env == "" {
		env = cand.Data.Environment
	}
	ev := model.Evidence{Criterion: model.Ref{ID: c.Rec.ID, Rev: c.Rec.Rev}, CandidateID: cand.Rec.ID,
		CandidateCommit: cand.Data.Commit, Environment: env, Procedure: p.Procedure, Result: p.Result,
		Details: p.Details, Artifacts: p.Artifacts}
	_, err = w.create(w.changeID(model.KindEvidence, i, 0), model.KindEvidence, "", model.EvidenceRecorded, ev, w.actorString())
	return err
}

// ---------------------------------------------------------------- findings

func validRoute(r string) bool {
	switch r {
	case model.RouteCode, model.RouteInterface, model.RouteAssumption, model.RouteProduct:
		return true
	}
	return false
}

func (w *wtx) opFindingOpen(i int, ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.FindingOpen](ch)
	if err != nil {
		return err
	}
	if blank(p.Title) {
		return api.Errorf(api.CodeInvalid, "finding title is required")
	}
	if !validRoute(p.Route) {
		return api.Errorf(api.CodeInvalid, "route must be code, interface, assumption or product")
	}
	if p.Severity != model.SeverityBlocking && p.Severity != model.SeverityNonBlocking {
		return api.Errorf(api.CodeInvalid, "severity must be blocking or non_blocking")
	}
	b, err := w.board()
	if err != nil {
		return err
	}
	for _, cid := range p.Criteria {
		if c, ok := b.CriterionByID(cid); !ok || c.Rec.State != model.CritActive {
			return api.Errorf(api.CodeInvalid, "criterion %s is not an active criterion", cid)
		}
	}
	if p.TaskID != "" {
		if _, ok := b.TaskByID(p.TaskID); !ok {
			return api.Errorf(api.CodeInvalid, "task %s does not exist", p.TaskID)
		}
	}
	f := model.Finding{Title: p.Title, Detail: p.Detail, Route: p.Route, Severity: p.Severity, Criteria: p.Criteria,
		TaskID: p.TaskID, Source: w.actorString()}
	if cand, ok := b.CurrentCandidate(); ok {
		f.CandidateID = cand.Rec.ID
	}
	_, err = w.create(w.changeID(model.KindFinding, i, 0), model.KindFinding, "", model.FindingOpen, f, w.actorString())
	return err
}

// opFindingClose resolves or dismisses a finding (user only). A corrective
// task that is not yet approved becomes moot and is cancelled; an open
// product question is withdrawn.
func (w *wtx) opFindingClose(ch api.Change, state string) error {
	r, err := w.target(ch, model.KindFinding)
	if err != nil {
		return err
	}
	p, err := decodePayload[api.Reason](ch)
	if err != nil {
		return err
	}
	if r.State != model.FindingOpen && r.State != model.FindingRouted {
		return api.Errorf(api.CodeGate, "finding %s is %s", r.ID, r.State)
	}
	f, err := decodeRec[model.Finding](r)
	if err != nil {
		return err
	}
	f.Resolution = p.Reason
	if f.Resolution == "" {
		f.Resolution = state + " by user"
	}
	if _, err := w.update(r.ID, state, f, w.actorString()); err != nil {
		return err
	}
	return w.retireFindingWork(f)
}

func (w *wtx) retireFindingWork(f model.Finding) error {
	if f.CorrectiveTaskID != "" {
		t, err := w.tx.GetRecord(f.CorrectiveTaskID)
		if err == nil && t.State != model.TaskApproved && t.State != model.TaskCancelled {
			if _, err := w.update(t.ID, model.TaskCancelled, nil, coordinatorActor); err != nil {
				return err
			}
		}
	}
	if f.QuestionID != "" {
		q, err := w.tx.GetRecord(f.QuestionID)
		if err == nil && q.State == model.QuestionOpen {
			if _, err := w.update(q.ID, model.QuestionWithdrawn, nil, coordinatorActor); err != nil {
				return err
			}
		}
	}
	return nil
}

// ---------------------------------------------------------------- questions

func validateOptions(opts []model.Option) error {
	seen := map[string]bool{}
	for _, o := range opts {
		if blank(o.Key) || blank(o.Label) {
			return api.Errorf(api.CodeInvalid, "every option needs a key and a label")
		}
		if seen[o.Key] {
			return api.Errorf(api.CodeInvalid, "duplicate option key %q", o.Key)
		}
		seen[o.Key] = true
	}
	return nil
}

func (w *wtx) opQuestionAsk(i int, ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	p, err := decodePayload[api.QuestionAsk](ch)
	if err != nil {
		return err
	}
	if blank(p.Title) {
		return api.Errorf(api.CodeInvalid, "question title is required")
	}
	if err := validateOptions(p.Options); err != nil {
		return err
	}
	for _, id := range p.Blocks {
		r, err := w.tx.GetRecord(id)
		if err != nil || r.ObjectiveID != w.objID || (r.Kind != model.KindTask && r.Kind != model.KindCriterion) {
			return api.Errorf(api.CodeInvalid, "blocks: %s is not a task or criterion of this objective", id)
		}
	}
	q := model.Question{Title: p.Title, Context: p.Context, Options: p.Options, Recommendation: p.Recommendation,
		Blocks: p.Blocks, Source: w.actorString()}
	if q.Options == nil {
		q.Options = []model.Option{}
	}
	_, err = w.create(w.changeID(model.KindQuestion, i, 0), model.KindQuestion, "", model.QuestionOpen, q, w.actorString())
	return err
}

func (w *wtx) opQuestionAnswer(ch api.Change) error {
	r, err := w.target(ch, model.KindQuestion)
	if err != nil {
		return err
	}
	ans, err := decodePayload[model.Answer](ch)
	if err != nil {
		return err
	}
	if r.State != model.QuestionOpen {
		return api.Errorf(api.CodeGate, "question %s is %s", r.ID, r.State)
	}
	q, err := decodeRec[model.Question](r)
	if err != nil {
		return err
	}
	if ans.OptionKey == "" && blank(ans.Text) {
		return api.Errorf(api.CodeInvalid, "an answer needs an option_key or text")
	}
	if ans.OptionKey != "" {
		ok := false
		for _, o := range q.Options {
			ok = ok || o.Key == ans.OptionKey
		}
		if !ok {
			return api.Errorf(api.CodeInvalid, "option %q is not one of the question's options", ans.OptionKey)
		}
	} else if q.Escalation != "" && len(q.Options) > 0 && q.Escalation != escTaskBlocked && q.Escalation != escProduct {
		return api.Errorf(api.CodeInvalid, "this escalation needs one of its option keys")
	}
	q.Answer = &ans
	if _, err := w.update(r.ID, model.QuestionAnswered, q, w.actorString()); err != nil {
		return err
	}
	return w.onAnswer(r.ID, q)
}

// ---------------------------------------------------------------- exceptions

func (w *wtx) opExceptionAccept(i int, ch api.Change) error {
	if err := requireNoID(ch); err != nil {
		return err
	}
	ex, err := decodePayload[model.Exception](ch)
	if err != nil {
		return err
	}
	if len(ex.Criteria) == 0 && len(ex.Findings) == 0 {
		return api.Errorf(api.CodeInvalid, "an exception must name at least one criterion or finding")
	}
	if blank(ex.Rationale) {
		return api.Errorf(api.CodeInvalid, "an exception needs a rationale")
	}
	b, err := w.board()
	if err != nil {
		return err
	}
	for _, id := range ex.Criteria {
		if c, ok := b.CriterionByID(id); !ok || c.Rec.State != model.CritActive {
			return api.Errorf(api.CodeInvalid, "criterion %s is not an active criterion", id)
		}
	}
	for _, id := range ex.Findings {
		if _, ok := b.FindingByID(id); !ok {
			return api.Errorf(api.CodeInvalid, "finding %s does not exist", id)
		}
	}
	if _, err := w.create(w.changeID(model.KindException, i, 0), model.KindException, "", model.ExceptionAccepted, ex, w.actorString()); err != nil {
		return err
	}
	// Accepted findings need no corrective work: retire unapproved corrective tasks.
	for _, id := range ex.Findings {
		f, _ := b.FindingByID(id)
		if f.Rec.State == model.FindingRouted && f.Data.CorrectiveTaskID != "" {
			if err := w.retireFindingWork(model.Finding{CorrectiveTaskID: f.Data.CorrectiveTaskID}); err != nil {
				return err
			}
		}
	}
	return nil
}

func (w *wtx) opExceptionRevoke(ch api.Change) error {
	r, err := w.target(ch, model.KindException)
	if err != nil {
		return err
	}
	if _, err := decodePayload[api.Reason](ch); err != nil {
		return err
	}
	if r.State != model.ExceptionAccepted {
		return api.Errorf(api.CodeGate, "exception %s is %s", r.ID, r.State)
	}
	if _, err := w.update(r.ID, model.ExceptionRevoked, nil, w.actorString()); err != nil {
		return err
	}
	ex, err := decodeRec[model.Exception](r)
	if err != nil {
		return err
	}
	b, err := w.board()
	if err != nil {
		return err
	}
	// A routed finding whose corrective task was retired goes back to open so
	// that it is routed again.
	for _, id := range ex.Findings {
		f, ok := b.FindingByID(id)
		if !ok || f.Rec.State != model.FindingRouted || f.Data.CorrectiveTaskID == "" {
			continue
		}
		if _, still := b.ExceptionCovering(id); still {
			continue
		}
		if t, ok := b.TaskByID(f.Data.CorrectiveTaskID); ok && t.Rec.State == model.TaskCancelled {
			d := f.Data
			d.CorrectiveTaskID = ""
			if _, err := w.update(f.Rec.ID, model.FindingOpen, d, coordinatorActor); err != nil {
				return err
			}
		}
	}
	return nil
}

// ---------------------------------------------------------------- jobs

func (w *wtx) opJobRetry(ch api.Change) error {
	p, err := decodePayload[api.JobRetry](ch)
	if err != nil {
		return err
	}
	id := p.JobID
	if id == "" {
		id = ch.ID
	}
	if id == "" {
		return api.Errorf(api.CodeInvalid, "job_id is required")
	}
	j, err := w.tx.GetJob(id)
	if err != nil {
		return mapErr(err)
	}
	if j.ObjectiveID != w.objID {
		return api.Errorf(api.CodeForbidden, "job %s belongs to another objective", id)
	}
	if j.State != model.JobFailed && j.State != model.JobCancelled {
		return api.Errorf(api.CodeGate, "job %s is %s; only failed or cancelled jobs can be retried", id, j.State)
	}
	if err := w.requeueJob(j, true); err != nil {
		return err
	}
	if err := w.clearJobEscalations(j.ID, "retried via job.retry"); err != nil {
		return err
	}
	r, _, err := w.objective()
	if err != nil {
		return err
	}
	if r.State == model.ObjFailed {
		return w.setObjective(model.ObjActive, w.actorString(), func(o *model.Objective) { o.StatusReason = "" })
	}
	return nil
}

// clearJobEscalations answers open job_failed / no_progress questions about
// a job with "retry".
func (w *wtx) clearJobEscalations(jobID, text string) error {
	qs, err := w.tx.ListRecords(w.objID, model.KindQuestion)
	if err != nil {
		return err
	}
	for _, r := range qs {
		if r.State != model.QuestionOpen {
			continue
		}
		q, err := decodeRec[model.Question](r)
		if err != nil {
			return err
		}
		if (q.Escalation == escJobFailed || q.Escalation == escNoProgress) && q.SubjectID == jobID {
			q.Answer = &model.Answer{OptionKey: optRetry, Text: text}
			if _, err := w.update(r.ID, model.QuestionAnswered, q, coordinatorActor); err != nil {
				return err
			}
		}
	}
	return nil
}
