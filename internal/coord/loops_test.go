package coord

import (
	"reflect"
	"strings"
	"testing"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/sched"
)

func challengeOnce(why string) behavior {
	n := 0
	return func(h *harness, j model.Job) []api.Change {
		n++
		if n == 1 {
			return []api.Change{challengeChange(h, j.SubjectID, "", why)}
		}
		return []api.Change{approveChange(h, j.SubjectID, "")}
	}
}

func alwaysChallenge(h *harness, j model.Job) []api.Change {
	commit := ""
	if j.Kind == model.JobReview {
		commit = h.taskData(j.SubjectID).CandidateCommit
	}
	return []api.Change{challengeChange(h, j.SubjectID, commit, "still wrong")}
}

func TestDesignLoopCarriesRationale(t *testing.T) {
	h := newHarness(t)
	h.on[model.JobChallenge] = challengeOnce("missing error handling")
	h.create()
	d1 := h.runUntil(model.JobDesign)
	h.runJob(d1)
	h.runJob(h.runUntil(model.JobChallenge)) // challenged
	d2 := h.runUntil(model.JobDesign)
	in := jobInput(d2)
	if in["round"].(float64) != 2 {
		t.Fatalf("round %v", in["round"])
	}
	chs, _ := in["challenges"].([]any)
	if len(chs) != 1 || !strings.Contains(chs[0].(map[string]any)["rationale"].(string), "missing error handling") {
		t.Fatalf("design input does not carry the rationale: %v", in)
	}
	if d2.AssignmentID != d1.AssignmentID {
		t.Fatal("architect assignment changed between rounds")
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
	var dec board.DecisionsView
	h.view(api.ViewDecisions, &dec)
	found := false
	for _, a := range dec.Approvals {
		if a.Verdict == model.VerdictChallenge && a.Rationale == "missing error handling" {
			found = true
			if a.State != model.ApprovalReopened || a.Current {
				t.Fatalf("old dissent state %s current %v", a.State, a.Current)
			}
		}
	}
	if !found || dec.Challenges != 1 {
		t.Fatalf("dissent not preserved: %+v", dec)
	}
	var dv board.DesignView
	h.view(api.ViewDesign, &dv)
	if len(dv.Baselines) != 2 || dv.Baselines[0].State != model.BaselineSuperseded || !dv.Baselines[1].Approved {
		t.Fatalf("design view baselines %+v", dv.Baselines)
	}
	// Plan check ran on the same architect assignment.
	for _, j := range h.jobsIn("") {
		if j.Kind == model.JobPlanCheck && j.AssignmentID != d1.AssignmentID {
			t.Fatal("plan_check used a different architect assignment")
		}
	}
}

func TestDesignRoundsEscalation(t *testing.T) {
	for _, answer := range []string{optContinue, optStop} {
		t.Run(answer, func(t *testing.T) {
			h := newHarness(t)
			h.on[model.JobChallenge] = alwaysChallenge
			h.create()
			h.runAll() // two rounds, both challenged -> escalation
			qs := h.openQuestions()
			if len(qs) != 1 || qs[0].Data.Escalation != escDesignRounds || qs[0].Data.SubjectID != h.obj {
				t.Fatalf("questions %+v", qs)
			}
			if st, od := h.objState(); st != model.ObjWaitingInput || !strings.Contains(od.StatusReason, qs[0].Rec.ID) {
				t.Fatalf("state %s %q", st, od.StatusReason)
			}
			if len(h.queued()) != 0 {
				t.Fatal("jobs queued while escalated")
			}
			if len(qs[0].Data.Options) != 2 || qs[0].Data.Recommendation == "" {
				t.Fatalf("escalation options %+v", qs[0].Data)
			}
			h.answer(qs[0].Rec.ID, model.Answer{OptionKey: answer})
			if answer == optStop {
				if st, _ := h.objState(); st != model.ObjCancelled {
					t.Fatalf("state %s", st)
				}
				if len(h.queued()) != 0 {
					t.Fatal("jobs queued after stop")
				}
				// Nothing more is accepted.
				_, err := h.user(ch(api.OpCriterionAdd, model.Criterion{Text: "x"}))
				wantCode(t, err, api.CodeGate)
				return
			}
			q := h.queued()
			if len(q) != 1 || q[0].Kind != model.JobDesign || q[0].Round != 3 {
				t.Fatalf("after continue queued %+v", q)
			}
			if st, _ := h.objState(); st != model.ObjActive {
				t.Fatalf("state %s", st)
			}
			// The grant persists: rounds 3 and 4 run, then escalate again.
			h.runAll()
			qs = h.openQuestions()
			if len(qs) != 1 || qs[0].Data.Escalation != escDesignRounds {
				t.Fatalf("second escalation %+v", qs)
			}
			if lb, _ := h.board().LatestBaseline(); lb.Data.Round != 4 {
				t.Fatalf("latest round %d", lb.Data.Round)
			}
		})
	}
}

func TestPersistedRoles(t *testing.T) {
	h := newHarness(t)
	h.on[model.JobReview] = func() behavior {
		n := 0
		return func(h *harness, j model.Job) []api.Change {
			n++
			commit := h.taskData(j.SubjectID).CandidateCommit
			if n == 1 {
				return []api.Change{challengeChange(h, j.SubjectID, commit, "add tests")}
			}
			return []api.Change{approveChange(h, j.SubjectID, commit)}
		}
	}()
	h.create()
	impl1 := h.runUntil(model.JobImplement)
	// Retry with backoff keeps the assignment.
	at := h.claim(impl1)
	h.finish(at, sched.OutcomeRetry, "provider timeout", "")
	j := h.job(impl1.ID)
	if j.State != model.JobQueued || !j.NotBefore.After(at.StartedAt) || j.Error != "provider timeout" {
		t.Fatalf("retry: %+v", j)
	}
	if a := h.activity().Attempts; a[len(a)-1].Error != "provider timeout" {
		t.Fatal("attempt error not stored")
	}
	if a := h.asg(impl1.AssignmentID); a.Attempts != 1 || a.SessionID == "" {
		t.Fatalf("assignment usage %+v", a)
	}
	h.runJob(h.job(impl1.ID))
	rv := h.runUntil(model.JobReview)
	h.runJob(rv) // challenge
	impl2 := h.runUntil(model.JobImplement)
	if impl2.AssignmentID != impl1.AssignmentID || impl2.Round != 1 || impl2.ID == impl1.ID {
		t.Fatalf("round 2 implement %+v vs %+v", impl2, impl1)
	}
	in := jobInput(impl2)
	if rc, _ := in["review_challenges"].([]any); len(rc) != 1 {
		t.Fatalf("implement input lacks review feedback: %v", in)
	}
	h.runJob(impl2)
	rv2 := h.runUntil(model.JobReview)
	if rv2.AssignmentID != rv.AssignmentID {
		t.Fatal("reviewer assignment changed")
	}
	if h.asg(rv.AssignmentID).Provider == h.asg(impl1.AssignmentID).Provider {
		t.Fatal("reviewer on the implementer's provider")
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
	// Challenger on the other provider than the architect.
	var arch, chal string
	for _, a := range h.activity().Assignments {
		switch a.Persona {
		case model.PersonaArchitect:
			arch = a.Provider
		case model.PersonaChallenger:
			chal = a.Provider
		}
	}
	if arch == "" || arch == chal {
		t.Fatalf("architect %q challenger %q", arch, chal)
	}
}

func TestDeterministicAssignments(t *testing.T) {
	run := func() []string {
		h := newHarness(t)
		h.create()
		h.runAll()
		var out []string
		for _, a := range h.activity().Assignments {
			out = append(out, a.ID+":"+string(a.Persona)+":"+a.Provider)
		}
		return out
	}
	a, b := run(), run()
	if !reflect.DeepEqual(a, b) {
		t.Fatalf("assignments differ:\n%v\n%v", a, b)
	}
}

func TestNoIndependentProvider(t *testing.T) {
	h := newHarnessCfg(t, singleProviderConfig())
	h.create()
	h.runAll()
	st, od := h.objState()
	if st != model.ObjBlocked || od.StatusReason != ReasonNoIndependentProvider {
		t.Fatalf("state %s reason %q", st, od.StatusReason)
	}
	for _, j := range h.jobsIn("") {
		if j.Kind == model.JobChallenge {
			t.Fatal("a challenge job was created without an independent provider")
		}
	}
	if ov := h.overview(); !strings.Contains(ov.Next, ReasonNoIndependentProvider) {
		t.Fatalf("overview next %q", ov.Next)
	}
	// AllowSameProvider unblocks it.
	cfg := singleProviderConfig()
	cfg.AllowSameProvider = true
	h2 := newHarnessCfg(t, cfg)
	h2.create()
	h2.runAll()
	if st, _ := h2.objState(); st != model.ObjCompleted {
		t.Fatalf("allow_same_provider: state %s", st)
	}
}

func TestReviewCyclesEscalation(t *testing.T) {
	h := newHarness(t)
	h.on[model.JobReview] = alwaysChallenge
	h.create()
	h.runAll() // two challenges -> escalated
	b := h.board()
	tk := b.Tasks()[0]
	if tk.Rec.State != model.TaskEscalated || tk.Data.ReviewCycles != 2 {
		t.Fatalf("task %s cycles %d", tk.Rec.State, tk.Data.ReviewCycles)
	}
	qs := h.openQuestions()
	if len(qs) != 1 || qs[0].Data.Escalation != escReviewCycles || qs[0].Data.SubjectID != tk.Rec.ID {
		t.Fatalf("questions %+v", qs)
	}
	if acc := h.acceptance(); acc.Criteria[0].Status != board.StatusBlocked {
		t.Fatalf("criterion %s", acc.Criteria[0].Status)
	}
	h.answer(qs[0].Rec.ID, model.Answer{OptionKey: optContinue})
	q := h.queued()
	if len(q) != 1 || q[0].Kind != model.JobImplement || q[0].Round != 2 {
		t.Fatalf("after continue %+v", q)
	}
	delete(h.on, model.JobReview)
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
}

func TestApprovalsReopenOnCriterionEdit(t *testing.T) {
	h := newHarness(t)
	h.create()
	h.runAll()
	b := h.board()
	ab, _ := b.ApprovedBaseline()
	crit := h.critIDs()[0]
	h.mustUser(chID(api.OpCriterionUpdate, crit, model.Criterion{Text: "CSV export works end to end, with headers", Required: true}))
	b = h.board()
	if st := b.Objective().State; st != model.ObjActive {
		t.Fatalf("completed objective not reopened: %s", st)
	}
	if bl, _ := b.BaselineByID(ab.Rec.ID); bl.Rec.State != model.BaselineSuperseded {
		t.Fatalf("baseline %s", bl.Rec.State)
	}
	for _, a := range b.ApprovalsFor(ab.Rec.ID) {
		if a.Rec.State != model.ApprovalReopened || a.Data.Rationale == "" {
			t.Fatalf("approval %s state %s", a.Rec.ID, a.Rec.State)
		}
	}
	if ov := h.overview(); ov.Phase != model.PhaseDesign || ov.StoredPhase != model.PhaseDesign || ov.Readiness != model.NotReady {
		t.Fatalf("overview phase %s stored %s readiness %s", ov.Phase, ov.StoredPhase, ov.Readiness)
	}
	cs, _ := b.CriterionAcceptance(crit)
	if cs.Status != board.StatusStaleEvidence {
		t.Fatalf("edited criterion %s", cs.Status)
	}
	if q := h.queued(); len(q) != 1 || q[0].Kind != model.JobDesign {
		t.Fatalf("queued %+v", q)
	}
	// The cycle completes again: tasks are carried over (still approved), only verification reruns.
	before := len(h.ran)
	h.runAll()
	ran := h.ran[before:]
	want := []model.JobKind{model.JobDesign, model.JobChallenge, model.JobPlan, model.JobPlanCheck, model.JobVerify}
	if !reflect.DeepEqual(ran, want) {
		t.Fatalf("re-run %v want %v", ran, want)
	}
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
	if n := len(h.board().LiveTasks()); n != 1 {
		t.Fatalf("live tasks %d", n)
	}
}

func TestAddCriterionReopensCompleted(t *testing.T) {
	h := newHarness(t)
	h.create()
	h.runAll()
	h.mustUser(ch(api.OpCriterionAdd, model.Criterion{Text: "Export streams large files", Required: true}))
	if st, od := h.objState(); st != model.ObjActive || od.Readiness != model.NotReady || od.Phase != model.PhaseDesign {
		t.Fatalf("state %s %+v", st, od)
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
	// The new criterion is covered by a (recreated) task; the old task was cancelled.
	b := h.board()
	if len(b.LiveTasks()) != 1 || len(b.Tasks()) != 2 {
		t.Fatalf("tasks live %d total %d", len(b.LiveTasks()), len(b.Tasks()))
	}
}
