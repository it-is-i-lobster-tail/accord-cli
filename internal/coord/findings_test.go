package coord

import (
	"strings"
	"testing"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// failFirstVerify fails crit on the first verify job, filing a finding when
// route != "".
func failFirstVerify(crit func(h *harness) string, route string) behavior {
	n := 0
	return func(h *harness, j model.Job) []api.Change {
		n++
		if n > 1 {
			return verifyChanges(j, nil)
		}
		c := crit(h)
		out := verifyChanges(j, map[string]bool{c: true})
		if route != "" {
			out = append(out, ch(api.OpFindingOpen, api.FindingOpen{Title: "export drops the last row", Detail: "off by one",
				Route: route, Severity: model.SeverityBlocking, Criteria: []string{c}}))
		}
		return out
	}
}

func firstCrit(h *harness) string { return h.critIDs()[0] }

func TestCodeFindingCorrectionLoop(t *testing.T) {
	h := newHarness(t)
	h.on[model.JobVerify] = failFirstVerify(firstCrit, model.RouteCode)
	h.create()
	v1 := h.runUntil(model.JobVerify)
	h.runJob(v1)
	b := h.board()
	if len(b.Findings()) != 1 {
		t.Fatalf("findings %d", len(b.Findings()))
	}
	f := b.Findings()[0]
	if f.Rec.State != model.FindingRouted || f.Data.CorrectiveTaskID == "" || f.Data.CandidateID == "" {
		t.Fatalf("finding %+v %s", f.Data, f.Rec.State)
	}
	ct, _ := b.TaskByID(f.Data.CorrectiveTaskID)
	if ct.Data.CorrectsFinding != f.Rec.ID || len(ct.Data.Criteria) != 1 || ct.Data.Criteria[0] != h.critIDs()[0] {
		t.Fatalf("corrective task %+v", ct.Data)
	}
	// The corrective task builds on the failing candidate's commit.
	if c, _ := b.CandidateByID(f.Data.CandidateID); c.Data.Commit == "" || ct.Data.BaseCommit != c.Data.Commit {
		t.Fatalf("corrective task base %q, want candidate %s commit %q", ct.Data.BaseCommit, f.Data.CandidateID, c.Data.Commit)
	}
	// The failure stays visible while the corrective task is pending.
	if cs, _ := b.CriterionAcceptance(h.critIDs()[0]); cs.Status != board.StatusFailed || !strings.Contains(cs.Reason, ct.Rec.ID) {
		t.Fatalf("acceptance during correction: %s %q", cs.Status, cs.Reason)
	}
	if ov := h.overview(); ov.Phase != model.PhaseImplementation || ov.Readiness != model.NotReady {
		t.Fatalf("overview %s %s", ov.Phase, ov.Readiness)
	}
	before := len(h.ran)
	h.runAll()
	ran := h.ran[before:]
	want := []model.JobKind{model.JobImplement, model.JobReview, model.JobIntegrate, model.JobVerify}
	if len(ran) != len(want) {
		t.Fatalf("correction ran %v", ran)
	}
	for i := range want {
		if ran[i] != want[i] {
			t.Fatalf("correction ran %v", ran)
		}
	}
	b = h.board()
	f, _ = b.FindingByID(f.Rec.ID)
	if f.Rec.State != model.FindingResolved || f.Data.Resolution == "" {
		t.Fatalf("finding %s %q", f.Rec.State, f.Data.Resolution)
	}
	if v2 := h.jobsIn("")[len(h.jobsIn(""))-1]; v2.Kind != model.JobVerify || v2.AssignmentID == v1.AssignmentID {
		t.Fatal("second verify did not get a fresh tester assignment")
	}
	if st, od := h.objState(); st != model.ObjCompleted || od.Readiness != model.Ready {
		t.Fatalf("state %s readiness %s", st, od.Readiness)
	}
}

func TestFailWithoutFindingGetsCoordinatorFinding(t *testing.T) {
	h := newHarness(t)
	h.on[model.JobVerify] = failFirstVerify(firstCrit, "")
	h.create()
	h.runJob(h.runUntil(model.JobVerify))
	b := h.board()
	if len(b.Findings()) != 1 {
		t.Fatalf("findings %d", len(b.Findings()))
	}
	f := b.Findings()[0]
	if f.Data.Source != coordinatorActor || f.Data.Route != model.RouteCode || f.Data.Severity != model.SeverityBlocking ||
		len(f.Data.Criteria) != 1 || f.Rec.State != model.FindingRouted {
		t.Fatalf("finding %+v %s", f.Data, f.Rec.State)
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
}

func TestBuildFailedRoutes(t *testing.T) {
	h := newHarness(t)
	n := 0
	h.on[model.JobIntegrate] = func(h *harness, j model.Job) []api.Change {
		n++
		out := defaultBehavior[model.JobIntegrate](h, j)
		if n == 1 {
			var p api.CandidateRecord
			_ = decodeInto(out[0].Data, &p)
			p.BuildResult = "fail"
			out[0].Data = data(p)
		}
		return out
	}
	h.create()
	h.runJob(h.runUntil(model.JobIntegrate))
	b := h.board()
	if len(b.Findings()) != 1 || !strings.Contains(b.Findings()[0].Data.Title, "Build failed") || b.Findings()[0].Rec.State != model.FindingRouted {
		t.Fatalf("findings %+v", b.Findings())
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
	if f := h.board().Findings()[0]; f.Rec.State != model.FindingResolved {
		t.Fatalf("build finding %s", f.Rec.State)
	}
}

func TestInterfaceFindingReopensDesign(t *testing.T) {
	h := newHarness(t)
	n := 0
	h.on[model.JobReview] = func(h *harness, j model.Job) []api.Change {
		n++
		if n == 1 {
			return []api.Change{ch(api.OpFindingOpen, api.FindingOpen{Title: "API shape is wrong", Detail: "exporter needs a writer interface",
				Route: model.RouteInterface, Severity: model.SeverityBlocking, TaskID: j.SubjectID})}
		}
		return defaultBehavior[model.JobReview](h, j)
	}
	h.create()
	h.runJob(h.runUntil(model.JobReview))
	b := h.board()
	f := b.Findings()[0]
	if f.Rec.State != model.FindingRouted {
		t.Fatalf("finding %s", f.Rec.State)
	}
	if lb, _ := b.LatestBaseline(); lb.Rec.State != model.BaselineSuperseded {
		t.Fatalf("baseline %s", lb.Rec.State)
	}
	if ov := h.overview(); ov.Phase != model.PhaseDesign {
		t.Fatalf("phase %s", ov.Phase)
	}
	d := h.runUntil(model.JobDesign)
	in := jobInput(d)
	if fs, _ := in["interface_findings"].([]any); len(fs) != 1 {
		t.Fatalf("design input %v", in)
	}
	h.runAll()
	if f, _ := h.board().FindingByID(f.Rec.ID); f.Rec.State != model.FindingResolved {
		t.Fatalf("interface finding %s", f.Rec.State)
	}
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
}

func TestAssumptionFindingReopensResearch(t *testing.T) {
	h := newHarness(t)
	n := 0
	h.on[model.JobPlan] = func(h *harness, j model.Job) []api.Change {
		n++
		if n == 1 {
			return []api.Change{ch(api.OpFindingOpen, api.FindingOpen{Title: "Users want XLSX, not CSV", Detail: "brief assumed CSV",
				Route: model.RouteAssumption, Severity: model.SeverityBlocking})}
		}
		return defaultBehavior[model.JobPlan](h, j)
	}
	h.create()
	h.runJob(h.runUntil(model.JobPlan))
	b := h.board()
	if br, _ := b.Brief(); br.Rec.State != model.BriefInvalidated {
		t.Fatalf("brief %s", br.Rec.State)
	}
	if ov := h.overview(); ov.Phase != model.PhaseResearch {
		t.Fatalf("phase %s", ov.Phase)
	}
	q := h.queued()
	if len(q) != 1 || q[0].Kind != model.JobResearch || q[0].Round != 2 {
		t.Fatalf("queued %+v", q)
	}
	h.runAll()
	b = h.board()
	if f := b.Findings()[0]; f.Rec.State != model.FindingResolved {
		t.Fatalf("assumption finding %s", f.Rec.State)
	}
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
}

func TestProductFindingAsksUser(t *testing.T) {
	h := newHarness(t)
	n := 0
	h.on[model.JobDesign] = func(h *harness, j model.Job) []api.Change {
		n++
		if n == 1 {
			return []api.Change{ch(api.OpFindingOpen, api.FindingOpen{Title: "Which delimiter?", Detail: "comma or semicolon",
				Route: model.RouteProduct, Severity: model.SeverityBlocking})}
		}
		return defaultBehavior[model.JobDesign](h, j)
	}
	h.create()
	d := h.runUntil(model.JobDesign)
	h.runJob(d)
	qs := h.openQuestions()
	if len(qs) != 1 || qs[0].Data.Escalation != escProduct || len(qs[0].Data.Blocks) != 0 {
		t.Fatalf("questions %+v", qs)
	}
	if st, _ := h.objState(); st != model.ObjWaitingInput {
		t.Fatalf("state %s", st)
	}
	if len(h.queued()) != 0 {
		t.Fatal("work queued while the objective waits")
	}
	h.answer(qs[0].Rec.ID, model.Answer{Text: "comma"})
	b := h.board()
	f := b.Findings()[0]
	if f.Rec.State != model.FindingResolved || !strings.Contains(f.Data.Resolution, "comma") {
		t.Fatalf("finding %s %q", f.Rec.State, f.Data.Resolution)
	}
	q, _ := b.QuestionByID(qs[0].Rec.ID)
	if q.Data.Answer == nil || q.Data.Answer.Text != "comma" {
		t.Fatal("answer not retained")
	}
	// The design job (which succeeded without progress) is re-queued because the user answered.
	if j := h.job(d.ID); j.State != model.JobQueued {
		t.Fatalf("design job %s", j.State)
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
	var dec board.DecisionsView
	h.view(api.ViewDecisions, &dec)
	if len(dec.AnsweredQuestions) != 1 {
		t.Fatal("answered question missing from decisions view")
	}
}

func TestFailingCheckBeatsApprovals(t *testing.T) {
	h := newHarness(t)
	h.on[model.JobVerify] = func(h *harness, j model.Job) []api.Change {
		return verifyChanges(j, map[string]bool{h.critIDs()[0]: true})
	}
	h.create()
	h.runJob(h.runUntil(model.JobVerify))
	b := h.board()
	// The user dismisses the routed finding (retiring its corrective task),
	// then approves the candidate.
	f := b.Findings()[0]
	h.mustUser(chID(api.OpFindingDismiss, f.Rec.ID, api.Reason{Reason: "I like it"}))
	cand, ok := h.board().CurrentCandidate()
	if !ok {
		t.Fatal("no current candidate")
	}
	h.mustUser(approveChange(h, cand.Rec.ID, ""))
	b = h.board()
	if ct, _ := b.TaskByID(f.Data.CorrectiveTaskID); ct.Rec.State != model.TaskCancelled {
		t.Fatalf("corrective task %s", ct.Rec.State)
	}
	if r, _ := b.Readiness(); r != model.NotReady {
		t.Fatalf("readiness %s", r)
	}
	cs, _ := b.CriterionAcceptance(h.critIDs()[0])
	if cs.Status != board.StatusFailed {
		t.Fatalf("criterion %s", cs.Status)
	}
	if st, _ := h.objState(); st == model.ObjCompleted {
		t.Fatal("completed with a failing required criterion")
	}
	// No new finding is invented over the user's dismissal.
	if len(b.Findings()) != 1 {
		t.Fatalf("findings %d", len(b.Findings()))
	}
}

func TestExceptionPath(t *testing.T) {
	h := newHarness(t)
	h.on[model.JobVerify] = failFirstVerify(firstCrit, model.RouteCode)
	h.create()
	v := h.runUntil(model.JobVerify)
	h.runJob(v)
	b := h.board()
	f := b.Findings()[0]
	crit := h.critIDs()[0]
	exc := model.Exception{Criteria: []string{crit}, Findings: []string{f.Rec.ID}, Rationale: "good enough for now"}
	// An agent cannot accept an exception.
	tester := h.agent(model.PersonaTester, "x", "codex")
	_, err := h.c.Report(h.ctx, tester, api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj, Changes: []api.Change{ch(api.OpExceptionAccept, exc)}})
	wantCode(t, err, api.CodeForbidden)
	r := h.mustUser(ch(api.OpExceptionAccept, exc))
	excID := r.Records[0].ID
	st, od := h.objState()
	if st != model.ObjCompleted || od.Readiness != model.ReadyWithExceptions {
		t.Fatalf("state %s readiness %s", st, od.Readiness)
	}
	if len(h.queued()) != 0 {
		t.Fatal("jobs left queued on a completed objective")
	}
	// Revoking reopens: the finding is routed again with new corrective work.
	h.mustUser(chID(api.OpExceptionRevoke, excID, api.Reason{}))
	b = h.board()
	f2, _ := b.FindingByID(f.Rec.ID)
	if b.Objective().State == model.ObjCompleted || f2.Rec.State != model.FindingRouted || f2.Data.CorrectiveTaskID == f.Data.CorrectiveTaskID {
		t.Fatalf("after revoke: state %s finding %s task %s", b.Objective().State, f2.Rec.State, f2.Data.CorrectiveTaskID)
	}
	h.runAll()
	if st, od := h.objState(); st != model.ObjCompleted || od.Readiness != model.Ready {
		t.Fatalf("state %s readiness %s", st, od.Readiness)
	}
}

func TestNonBlockingFindingStaysOpen(t *testing.T) {
	h := newHarness(t)
	h.on[model.JobReview] = func(h *harness, j model.Job) []api.Change {
		return append(defaultBehavior[model.JobReview](h, j), ch(api.OpFindingOpen, api.FindingOpen{Title: "naming nit",
			Detail: "rename x", Route: model.RouteCode, Severity: model.SeverityNonBlocking}))
	}
	h.create()
	h.runAll()
	b := h.board()
	if len(b.Findings()) != 1 || b.Findings()[0].Rec.State != model.FindingOpen {
		t.Fatalf("findings %+v", b.Findings())
	}
	if len(b.LiveTasks()) != 1 {
		t.Fatal("non-blocking finding was routed")
	}
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
	var fv board.FindingsView
	h.view(api.ViewFindings, &fv)
	if len(fv.Groups) != 1 || fv.Groups[0].State != model.FindingOpen || fv.Blocking != 0 {
		t.Fatalf("findings view %+v", fv)
	}
}

func decodeInto(raw []byte, v any) error {
	return jsonUnmarshal(raw, v)
}
