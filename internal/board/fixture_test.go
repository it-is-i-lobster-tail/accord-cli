package board

import (
	"encoding/json"
	"fmt"
	"sort"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// fx is a tiny DSL for building objective snapshots. Records get rev 1 on
// creation and +1 per change; created_at advances one second per record so
// ordering is deterministic.
type fx struct {
	t        *testing.T
	obj      model.Record
	recs     map[string]*model.Record
	clock    time.Time
	asg      []model.Assignment
	jobs     []model.Job
	attempts []model.Attempt
	n        int
}

const objID = "obj_1"

func newFx(t *testing.T) *fx {
	t.Helper()
	f := &fx{t: t, recs: map[string]*model.Record{}, clock: time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)}
	f.obj = model.Record{ID: objID, Kind: model.KindObjective, ObjectiveID: objID, Rev: 1, State: model.ObjActive,
		Data:      mustJSON(model.Objective{Title: "Add export", Phase: model.PhaseResearch, Readiness: model.NotReady}),
		CreatedAt: f.clock, UpdatedAt: f.clock, UpdatedBy: "user"}
	return f
}

func mustJSON(v any) json.RawMessage {
	b, err := json.Marshal(v)
	if err != nil {
		panic(err)
	}
	return b
}

func (f *fx) tick() time.Time { f.clock = f.clock.Add(time.Second); return f.clock }

func (f *fx) put(kind model.Kind, id, key, state string, data any) *model.Record {
	f.t.Helper()
	if _, dup := f.recs[id]; dup {
		f.t.Fatalf("fixture: duplicate %s", id)
	}
	now := f.tick()
	r := &model.Record{ID: id, Kind: kind, ObjectiveID: objID, Key: key, Rev: 1, State: state, Data: mustJSON(data),
		CreatedAt: now, UpdatedAt: now, UpdatedBy: "test"}
	f.recs[id] = r
	return r
}

func (f *fx) rec(id string) *model.Record {
	f.t.Helper()
	r, ok := f.recs[id]
	if !ok {
		f.t.Fatalf("fixture: no record %s", id)
	}
	return r
}

func (f *fx) rev(id string) int { return f.rec(id).Rev }

// setState is a state-only transition (rev++).
func (f *fx) setState(id, state string) {
	r := f.rec(id)
	r.State, r.Rev, r.UpdatedAt = state, r.Rev+1, f.tick()
}

// mut decodes a record's data, applies fn, re-encodes it (rev++). state ""
// keeps the state.
func mut[T any](f *fx, id, state string, fn func(*T)) {
	f.t.Helper()
	r := f.rec(id)
	var d T
	if err := json.Unmarshal(r.Data, &d); err != nil {
		f.t.Fatal(err)
	}
	fn(&d)
	r.Data = mustJSON(d)
	if state != "" {
		r.State = state
	}
	r.Rev++
	r.UpdatedAt = f.tick()
}

func (f *fx) state() State {
	var recs []model.Record
	for _, r := range f.recs {
		recs = append(recs, *r)
	}
	sort.Slice(recs, func(i, j int) bool { return recs[i].ID > recs[j].ID }) // deliberately unsorted by time
	lim := model.DefaultConfig().Limits
	return State{Objective: f.obj, Records: recs, Assignments: f.asg, Jobs: f.jobs, Attempts: f.attempts, Cursor: 42, Limits: lim}
}

func (f *fx) board() *Board {
	f.t.Helper()
	b, err := Load(f.state())
	if err != nil {
		f.t.Fatalf("Load: %v", err)
	}
	return b
}

// ---- domain helpers

func (f *fx) brief() {
	f.put(model.KindBrief, "brief_1", "brief", model.BriefCurrent, model.Brief{Summary: "CSV export is expected", Body: "long body",
		Sources: []model.Source{{Title: "issue 12", URL: "https://example.invalid/12"}}})
}

func (f *fx) section(key string) string {
	id := "sec_" + key
	f.put(model.KindSection, id, key, model.SectionCurrent, model.Section{Title: "Section " + key, Body: "Body of " + key})
	return id
}

func (f *fx) crit(id string, required bool) string {
	f.put(model.KindCriterion, id, "", model.CritActive, model.Criterion{Text: "criterion " + id, Required: required, Check: model.CheckSystem})
	return id
}

func (f *fx) approve(id string, kind model.Kind, target string, persona model.Persona, verdict, commit string) string {
	f.put(model.KindApproval, id, "", model.ApprovalRecorded, model.Approval{
		Target: model.Ref{ID: target, Rev: f.rev(target)}, TargetKind: kind, CandidateCommit: commit, Verdict: verdict,
		Rationale: fmt.Sprintf("%s says %s", persona, verdict), Persona: persona, Provider: providerOf(persona),
	})
	return id
}

func providerOf(p model.Persona) string {
	switch p {
	case model.PersonaChallenger, model.PersonaReviewer:
		return "codex"
	case model.PersonaUser:
		return ""
	}
	return "claude"
}

// proposeBaseline pins every current section and active criterion and records
// the architect's approval.
func (f *fx) proposeBaseline(id string, round int) {
	var secs, crits []model.Ref
	ids := make([]string, 0, len(f.recs))
	for k := range f.recs {
		ids = append(ids, k)
	}
	sort.Strings(ids)
	for _, k := range ids {
		r := f.recs[k]
		switch {
		case r.Kind == model.KindSection && r.State == model.SectionCurrent:
			secs = append(secs, model.Ref{ID: r.ID, Rev: r.Rev})
		case r.Kind == model.KindCriterion && r.State == model.CritActive:
			crits = append(crits, model.Ref{ID: r.ID, Rev: r.Rev})
		}
	}
	f.put(model.KindBaseline, id, "", model.BaselineProposed, model.Baseline{Round: round, Sections: secs, Criteria: crits,
		Brief: &model.Ref{ID: "brief_1", Rev: 1}, Rationale: "round rationale"})
	f.approve("appr_arch_"+id, model.KindBaseline, id, model.PersonaArchitect, model.VerdictApprove, "")
}

func (f *fx) approveBaseline(id string) {
	f.approve("appr_chal_"+id, model.KindBaseline, id, model.PersonaChallenger, model.VerdictApprove, "")
	f.setState(id, model.BaselineApproved)
}

func (f *fx) task(id string, deps []string, crits ...string) {
	f.put(model.KindTask, id, id, model.TaskPlanned, model.Task{Title: "Title " + id, Description: "desc", Criteria: crits, Deps: deps, Tests: "go test"})
}

func (f *fx) plan(id string, round int, baseline string, tasks ...string) {
	var refs []model.Ref
	for _, t := range tasks {
		refs = append(refs, model.Ref{ID: t, Rev: f.rev(t)})
	}
	f.put(model.KindPlan, id, "", model.PlanProposed, model.Plan{Round: round, Baseline: model.Ref{ID: baseline, Rev: f.rev(baseline)}, Tasks: refs})
}

func (f *fx) approvePlan(id string, tasks ...string) {
	f.approve("appr_arch_"+id, model.KindPlan, id, model.PersonaArchitect, model.VerdictApprove, "")
	f.setState(id, model.PlanApproved)
	for _, t := range tasks {
		f.setState(t, model.TaskPending)
	}
}

// submit moves a task to in_review with commit.
func (f *fx) submit(task, commit string) {
	f.setState(task, model.TaskImplementing)
	mut(f, task, model.TaskInReview, func(t *model.Task) { t.CandidateCommit = commit; t.Branch = "accord/" + task })
}

// review approves the task's current commit and flips it to approved.
func (f *fx) review(task, apprID string) {
	var d model.Task
	_ = json.Unmarshal(f.rec(task).Data, &d)
	f.approve(apprID, model.KindTask, task, model.PersonaReviewer, model.VerdictApprove, d.CandidateCommit)
	f.setState(task, model.TaskApproved)
}

func (f *fx) candidate(id, commit string, tasks ...string) {
	var tcs []model.TaskCommit
	for _, t := range tasks {
		var d model.Task
		_ = json.Unmarshal(f.rec(t).Data, &d)
		tcs = append(tcs, model.TaskCommit{TaskID: t, Rev: f.rev(t), Commit: d.CandidateCommit})
	}
	f.put(model.KindCandidate, id, "", model.CandidateBuilt, model.Candidate{Commit: commit, Branch: "accord/integration",
		Tasks: tcs, BuildCommand: "make", Environment: "default", BuildResult: "pass"})
}

func (f *fx) evidence(id, crit, cand, result string) {
	var c model.Candidate
	_ = json.Unmarshal(f.rec(cand).Data, &c)
	f.put(model.KindEvidence, id, "", model.EvidenceRecorded, model.Evidence{
		Criterion: model.Ref{ID: crit, Rev: f.rev(crit)}, CandidateID: cand, CandidateCommit: c.Commit,
		Environment: "default", Procedure: "run the export", Result: result, Details: "details of " + id,
	})
}

func (f *fx) question(id string, blocks ...string) {
	f.put(model.KindQuestion, id, "", model.QuestionOpen, model.Question{Title: "Question " + id, Context: "ctx",
		Options:        []model.Option{{Key: "a", Label: "Option A", Consequences: "does A"}, {Key: "b", Label: "Option B", Consequences: "does B"}},
		Recommendation: "a", Blocks: blocks, Source: "implementer:asg_1"})
}

func (f *fx) finding(id, severity, state string, crits ...string) {
	f.put(model.KindFinding, id, "", state, model.Finding{Title: "Finding " + id, Detail: "detail", Route: model.RouteCode,
		Severity: severity, Criteria: crits, Source: "tester:asg_t"})
}

func (f *fx) exception(id string, crits, finds []string) {
	f.put(model.KindException, id, "", model.ExceptionAccepted, model.Exception{Criteria: crits, Findings: finds, Rationale: "acceptable for v1"})
}

// ready builds a fully ready objective:
//
//	criteria: crit_a (required), crit_b (required), crit_opt (optional)
//	tasks:    task_1 -> crit_a, crit_opt ; task_2 (deps task_1) -> crit_b
//	cand_1 built at commit "c-int-1"; passing evidence for crit_a and crit_b.
func ready(t *testing.T) *fx {
	f := newFx(t)
	f.crit("crit_a", true)
	f.crit("crit_b", true)
	f.crit("crit_opt", false)
	f.brief()
	f.section("api")
	f.section("storage")
	f.proposeBaseline("base_1", 1)
	f.approveBaseline("base_1")
	f.task("task_1", nil, "crit_a", "crit_opt")
	f.task("task_2", []string{"task_1"}, "crit_b")
	f.plan("plan_1", 1, "base_1", "task_1", "task_2")
	f.approvePlan("plan_1", "task_1", "task_2")
	f.submit("task_1", "c1")
	f.review("task_1", "appr_rev_1")
	f.submit("task_2", "c2")
	f.review("task_2", "appr_rev_2")
	f.candidate("cand_1", "c-int-1", "task_1", "task_2")
	f.evidence("evid_a1", "crit_a", "cand_1", model.ResultPass)
	f.evidence("evid_b1", "crit_b", "cand_1", model.ResultPass)
	f.asg = []model.Assignment{
		{ID: "asg_impl_1", ObjectiveID: objID, Persona: model.PersonaImplementer, SubjectID: "task_1", Provider: "claude", Model: "opus", State: model.AssignmentActive, Attempts: 2, CostUSD: 1.5},
		{ID: "asg_rev_1", ObjectiveID: objID, Persona: model.PersonaReviewer, SubjectID: "task_1", Provider: "codex", Model: "gpt", State: model.AssignmentActive, Attempts: 1, CostUSD: 0.5},
	}
	f.jobs = []model.Job{
		{ID: "job_1", ObjectiveID: objID, Kind: model.JobImplement, SubjectID: "task_1", SubjectRev: 3, AssignmentID: "asg_impl_1", State: model.JobSucceeded, Attempts: 1, MaxAttempts: 3},
		{ID: "job_2", ObjectiveID: objID, Kind: model.JobVerify, SubjectID: "cand_1", AssignmentID: "asg_t", State: model.JobRunning, Attempts: 1, MaxAttempts: 3},
	}
	f.attempts = []model.Attempt{{ID: "att_1", JobID: "job_1", N: 1, State: model.AttemptSucceeded, RequestID: "r1", CostUSD: 1.0}}
	return f
}

func statusOf(t *testing.T, b *Board, crit string) CriterionStatus {
	t.Helper()
	cs, ok := b.CriterionAcceptance(crit)
	if !ok {
		t.Fatalf("criterion %s not active", crit)
	}
	return cs
}

func wantStatus(t *testing.T, b *Board, crit, want string) CriterionStatus {
	t.Helper()
	cs := statusOf(t, b, crit)
	if cs.Status != want {
		t.Fatalf("%s: status %s (%s), want %s", crit, cs.Status, cs.Reason, want)
	}
	if cs.Reason == "" {
		t.Fatalf("%s: empty reason", crit)
	}
	return cs
}

func gapKinds(gaps []Gap) map[string]int {
	m := map[string]int{}
	for _, g := range gaps {
		m[g.Kind]++
	}
	return m
}
