package coord

import (
	"reflect"
	"strings"
	"testing"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// Milestone 2/3: the full happy path with two dependent tasks.
func TestHappyPath(t *testing.T) {
	h := newHarness(t)
	h.planFn = func(h *harness) []api.PlanTask {
		ids := h.critIDs()
		return []api.PlanTask{
			{Key: "core", Title: "Core export", Description: "d", Criteria: ids[:1], Tests: "go test"},
			{Key: "tests", Title: "Export tests", Description: "d", Criteria: ids[1:], Deps: []string{"core"}, Tests: "go test"},
		}
	}
	h.create()
	if got := h.queuedKinds(); !reflect.DeepEqual(got, []string{"research"}) {
		t.Fatalf("after create queued %v", got)
	}
	phases := []model.Phase{h.overview().Phase}
	record := func() {
		p := h.overview().StoredPhase
		if phases[len(phases)-1] != p {
			phases = append(phases, p)
		}
	}
	// Run job by job, checking invariants along the way.
	sawDepWait := false
	for i := 0; i < 100; i++ {
		q := h.queued()
		if len(q) == 0 {
			break
		}
		j := q[0]
		if j.Kind == model.JobImplement {
			b := h.board()
			tk, _ := b.TaskByID(j.SubjectID)
			for _, d := range tk.Data.Deps {
				dt, _ := b.TaskByID(d)
				if !b.TaskApproved(dt) {
					t.Fatalf("task %s started before its dependency %s was approved", j.SubjectID, d)
				}
			}
			if tk.Rec.Key == "core" {
				// While core is being implemented, tests must still be pending.
				for _, x := range b.Tasks() {
					if x.Rec.Key == "tests" && x.Rec.State == model.TaskPending {
						sawDepWait = true
					}
				}
			}
		}
		if err := h.runJob(j); err != nil {
			t.Fatalf("%s rejected: %v", j.Kind, err)
		}
		record()
		ov := h.overview()
		if ov.Phase != ov.StoredPhase {
			t.Fatalf("stored phase %s != derived %s", ov.StoredPhase, ov.Phase)
		}
	}
	if !sawDepWait {
		t.Fatal("dependent task was not observed waiting")
	}
	want := []model.Phase{model.PhaseResearch, model.PhaseDesign, model.PhasePlanning, model.PhaseImplementation,
		model.PhaseIntegration, model.PhaseVerification, model.PhaseDone}
	if !reflect.DeepEqual(phases, want) {
		t.Fatalf("phase sequence %v, want %v", phases, want)
	}
	wantRan := []model.JobKind{model.JobResearch, model.JobDesign, model.JobChallenge, model.JobPlan, model.JobPlanCheck,
		model.JobImplement, model.JobReview, model.JobImplement, model.JobReview, model.JobIntegrate, model.JobVerify}
	if !reflect.DeepEqual(h.ran, wantRan) {
		t.Fatalf("ran %v\nwant %v", h.ran, wantRan)
	}
	ov := h.overview()
	if ov.State != model.ObjCompleted || ov.Readiness != model.Ready || ov.Phase != model.PhaseDone {
		t.Fatalf("overview %+v", ov)
	}
	acc := h.acceptance()
	for _, c := range acc.Criteria {
		if c.Status != board.StatusSatisfied {
			t.Fatalf("criterion %s is %s", c.CriterionID, c.Status)
		}
	}
	if len(acc.Gaps) != 0 {
		t.Fatalf("gaps %v", acc.Gaps)
	}
	// Task submit stored base commit and branch.
	for _, tk := range h.board().Tasks() {
		if tk.Data.BaseCommit != "base0" || !strings.HasPrefix(tk.Data.Branch, "accord/") {
			t.Fatalf("task %s base/branch not stored: %+v", tk.Rec.ID, tk.Data)
		}
	}
	// No jobs left, every job succeeded.
	for _, j := range h.jobsIn("") {
		if j.State != model.JobSucceeded {
			t.Fatalf("job %s (%s) is %s", j.ID, j.Kind, j.State)
		}
	}
}

func TestOverviewAtStages(t *testing.T) {
	h := newHarness(t)
	h.create()
	ov := h.overview()
	if ov.Phase != model.PhaseResearch || ov.State != model.ObjActive || len(ov.Jobs) != 1 {
		t.Fatalf("initial overview %+v", ov)
	}
	h.runUntil(model.JobChallenge)
	if ov := h.overview(); ov.Phase != model.PhaseDesign {
		t.Fatalf("phase %s", ov.Phase)
	}
	h.runUntil(model.JobIntegrate)
	acc := h.acceptance()
	for _, c := range acc.Criteria {
		if c.Status != board.StatusMissingWork {
			t.Fatalf("before integration %s is %s", c.CriterionID, c.Status)
		}
	}
	h.runUntil(model.JobVerify)
	acc = h.acceptance()
	for _, c := range acc.Criteria {
		if c.Status != board.StatusMissingEvidence {
			t.Fatalf("before verify %s is %s", c.CriterionID, c.Status)
		}
	}
	if acc.CandidateID == "" {
		t.Fatal("no current candidate")
	}
	h.runAll()
	if acc := h.acceptance(); acc.Readiness != model.Ready {
		t.Fatalf("readiness %s", acc.Readiness)
	}
}
