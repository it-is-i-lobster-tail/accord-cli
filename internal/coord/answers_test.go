package coord

import (
	"strings"
	"testing"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// The rule tested here: answering a question asked by persona P re-runs P's
// stage job with the answer while that stage's artifact is not approved; once
// it is approved, the answer only flows into downstream jobs.

func wideQuestion(title string) api.Change {
	return ch(api.OpQuestionAsk, api.QuestionAsk{Title: title, Context: "ambiguous",
		Options:        []model.Option{{Key: "eq", Label: "key=value", Consequences: "shell style"}, {Key: "colon", Label: "key: value", Consequences: "header style"}},
		Recommendation: "eq"})
}

// askOnce wraps the default behaviour of kind, adding an objective-wide
// question the first time (and, when withArtifact is false, nothing else).
func askOnce(h *harness, kind model.JobKind, title string, withArtifact bool) {
	asked := false
	h.on[kind] = func(h *harness, j model.Job) []api.Change {
		out := defaultBehavior[kind](h, j)
		if asked {
			return out
		}
		asked = true
		if !withArtifact {
			out = nil
		}
		return append(out, wideQuestion(title))
	}
}

func answersInInput(j model.Job, qid string) bool {
	ans, _ := jobInput(j)["answers"].([]any)
	for _, a := range ans {
		if m, ok := a.(map[string]any); ok && m["question_id"] == qid {
			return true
		}
	}
	return false
}

func (h *harness) waitingWithOneQuestion() string {
	h.t.Helper()
	if st, _ := h.objState(); st != model.ObjWaitingInput {
		h.t.Fatalf("state %s, want waiting_input", st)
	}
	if q := h.queued(); len(q) != 0 {
		h.t.Fatalf("jobs queued while an objective-wide question is open: %v", h.queuedKinds())
	}
	qs := h.openQuestions()
	if len(qs) != 1 {
		h.t.Fatalf("open questions %d", len(qs))
	}
	return qs[0].Rec.ID
}

func countKind(kinds []model.JobKind, k model.JobKind) int {
	n := 0
	for _, x := range kinds {
		if x == k {
			n++
		}
	}
	return n
}

func TestArchitectQuestionWithBaselineRevisitsDesign(t *testing.T) {
	h := newHarness(t)
	askOnce(h, model.JobDesign, "Which separator?", true)
	h.create()
	h.runJob(h.runUntil(model.JobDesign))
	b := h.board()
	lb, ok := b.LatestBaseline()
	if !ok || lb.Rec.State != model.BaselineProposed || lb.Data.Round != 1 {
		t.Fatalf("baseline after round 1: %+v", lb.Rec)
	}
	qid := h.waitingWithOneQuestion()

	h.answer(qid, model.Answer{OptionKey: "eq", Text: "use equals"})
	b = h.board()
	if bl, _ := b.BaselineByID(lb.Rec.ID); bl.Rec.State != model.BaselineSuperseded {
		t.Fatalf("the baseline proposed with the question is %s, want superseded (design revisited)", bl.Rec.State)
	}
	q := h.queued()
	if len(q) != 1 || q[0].Kind != model.JobDesign || q[0].Round != 2 {
		t.Fatalf("after the answer: %v", h.queuedKinds())
	}
	in := jobInput(q[0])
	if !answersInInput(q[0], qid) || in["previous_baseline"] == nil {
		t.Fatalf("design round 2 input lacks the answer or the previous baseline: %s", q[0].Input)
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
	if countKind(h.ran, model.JobDesign) != 2 || countKind(h.ran, model.JobChallenge) != 1 {
		t.Fatalf("ran %v: want 2 design rounds and 1 challenge (of the revised baseline only)", h.ran)
	}
	ab, _ := h.board().ApprovedBaseline()
	if ab.Data.Round != 2 {
		t.Fatalf("approved baseline round %d", ab.Data.Round)
	}
}

func TestArchitectQuestionWithoutBaselineRerunsDesign(t *testing.T) {
	h := newHarness(t)
	askOnce(h, model.JobDesign, "Which separator?", false)
	h.create()
	d1 := h.runUntil(model.JobDesign)
	h.runJob(d1)
	if _, ok := h.board().LatestBaseline(); ok {
		t.Fatal("no baseline expected")
	}
	qid := h.waitingWithOneQuestion()
	h.answer(qid, model.Answer{OptionKey: "colon"})
	// The job's input is fixed when it is inserted; the re-run's prompt is
	// built from the snapshot and carries the answer (see sched prompts).
	q := h.queued()
	if len(q) != 1 || q[0].ID != d1.ID {
		t.Fatalf("the same design job should re-run after the answer: %v", h.queuedKinds())
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
}

func TestPlannerQuestionWithPlanRevisitsPlan(t *testing.T) {
	h := newHarness(t)
	askOnce(h, model.JobPlan, "Split export by format?", true)
	h.create()
	h.runJob(h.runUntil(model.JobPlan))
	lp, ok := h.board().LatestPlan()
	if !ok || lp.Rec.State != model.PlanProposed {
		t.Fatalf("plan after round 1: %+v", lp.Rec)
	}
	qid := h.waitingWithOneQuestion()
	h.answer(qid, model.Answer{OptionKey: "eq"})
	if p, _ := h.board().PlanByID(lp.Rec.ID); p.Rec.State != model.PlanSuperseded {
		t.Fatalf("plan proposed with the question is %s, want superseded", p.Rec.State)
	}
	q := h.queued()
	if len(q) != 1 || q[0].Kind != model.JobPlan || q[0].Round != 2 || !answersInInput(q[0], qid) {
		t.Fatalf("after the answer: %v %s", h.queuedKinds(), q[0].Input)
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
	if countKind(h.ran, model.JobPlan) != 2 || countKind(h.ran, model.JobPlanCheck) != 1 {
		t.Fatalf("ran %v", h.ran)
	}
}

// The architect's question at plan check comes after its own artifact (the
// baseline) was approved: the answer flows downstream, the design is not
// reopened.
func TestArchitectQuestionAfterApprovalFlowsDownstream(t *testing.T) {
	h := newHarness(t)
	askOnce(h, model.JobPlanCheck, "Ship CSV only?", true)
	h.create()
	h.runJob(h.runUntil(model.JobPlanCheck))
	if _, ok := h.board().ApprovedPlan(); !ok {
		t.Fatal("plan check approved the plan")
	}
	qid := h.waitingWithOneQuestion()
	h.answer(qid, model.Answer{OptionKey: "eq"})
	b := h.board()
	if len(b.Baselines()) != 1 || len(b.Plans()) != 1 {
		t.Fatalf("baselines %d plans %d: an approved stage must not be revisited", len(b.Baselines()), len(b.Plans()))
	}
	if _, ok := b.ApprovedBaseline(); !ok {
		t.Fatal("baseline no longer approved")
	}
	for _, k := range h.queuedKinds() {
		if k != string(model.JobImplement) {
			t.Fatalf("after the answer queued %v, want only implementation", h.queuedKinds())
		}
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
	if countKind(h.ran, model.JobDesign) != 1 || countKind(h.ran, model.JobPlan) != 1 {
		t.Fatalf("ran %v", h.ran)
	}
}

// The challenger approved and asked: the baseline is approved, so the answer
// goes into the planner's input and the design is not revisited.
func TestChallengerQuestionWithApprovalFlowsDownstream(t *testing.T) {
	h := newHarness(t)
	askOnce(h, model.JobChallenge, "Support Excel quirks?", true)
	h.create()
	h.runJob(h.runUntil(model.JobChallenge))
	qid := h.waitingWithOneQuestion()
	h.answer(qid, model.Answer{OptionKey: "colon", Text: "no quirks"})
	q := h.queued()
	if len(q) != 1 || q[0].Kind != model.JobPlan || !answersInInput(q[0], qid) {
		t.Fatalf("after the answer: %v", h.queuedKinds())
	}
	h.runAll()
	if countKind(h.ran, model.JobDesign) != 1 {
		t.Fatalf("ran %v", h.ran)
	}
}

// An implementer that submitted and asked an objective-wide question gets its
// task back: the implement job re-runs (with the answer) before any review.
func TestImplementerQuestionAfterSubmitRevisitsTask(t *testing.T) {
	h := newHarness(t)
	askOnce(h, model.JobImplement, "Quote all fields?", true)
	h.create()
	impl := h.runUntil(model.JobImplement)
	h.runJob(impl)
	if tk := h.rec(impl.SubjectID); tk.State != model.TaskInReview {
		t.Fatalf("task %s", tk.State)
	}
	qid := h.waitingWithOneQuestion()
	h.answer(qid, model.Answer{OptionKey: "eq"})
	if tk := h.rec(impl.SubjectID); tk.State != model.TaskImplementing {
		t.Fatalf("task %s after the answer, want implementing", tk.State)
	}
	q := h.queued()
	if len(q) != 1 || q[0].Kind != model.JobImplement || q[0].SubjectID != impl.SubjectID {
		t.Fatalf("after the answer: %v", h.queuedKinds())
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
	if countKind(h.ran, model.JobImplement) != 2 || countKind(h.ran, model.JobReview) != 1 {
		t.Fatalf("ran %v", h.ran)
	}
}

// Escalation answers are process decisions, not worker questions: answering
// one never revisits an artifact.
func TestEscalationAnswerDoesNotRevisit(t *testing.T) {
	h := newHarness(t)
	h.on[model.JobChallenge] = func(h *harness, j model.Job) []api.Change {
		return []api.Change{challengeChange(h, j.SubjectID, "", "not convinced")}
	}
	h.create()
	h.runAll()
	qs := h.openQuestions()
	if len(qs) != 1 || qs[0].Data.Escalation != escDesignRounds {
		t.Fatalf("questions %+v", qs)
	}
	before := len(h.board().Baselines())
	h.answer(qs[0].Rec.ID, model.Answer{OptionKey: optContinue})
	if n := len(h.board().Baselines()); n != before {
		t.Fatalf("baselines changed on an escalation answer: %d -> %d", before, n)
	}
	if q := h.queued(); len(q) != 1 || q[0].Kind != model.JobDesign || strings.Contains(string(q[0].Input), qs[0].Rec.ID) {
		t.Fatalf("after continue: %v %s", h.queuedKinds(), q[0].Input)
	}
}
