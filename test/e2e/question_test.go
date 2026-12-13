package e2e

import (
	"strings"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/test/e2e/scenario"
)

const answerMarker = "USE-THE-EQUALS-SIGN"

func separatorQuestion(blocksTask bool) scenario.Question {
	return scenario.Question{
		Title:   "Which separator should the line format use?",
		Context: "The brief does not say whether lines are key=value or key: value.",
		Options: []scenario.Option{
			{Key: "equals", Label: "key=value", Consequences: "Matches shell assignment syntax; values may not contain newlines."},
			{Key: "colon", Label: "key: value", Consequences: "Matches HTTP headers; keys may not contain colons."},
		},
		Recommendation: "equals: it is the simplest to parse in sh.",
		BlocksTask:     blocksTask,
	}
}

// answeredDesignRound is the architect's revision once the separator question
// is answered: the design is revisited with the answer, no longer "pending".
func answeredDesignRound() scenario.DesignRound {
	return scenario.DesignRound{
		Sections: []scenario.Section{
			{Key: "overview", Title: "Overview", Body: "Writer and reader joined by a line format."},
			{Key: "format", Title: "Line format", Body: "One `key=value` pair per line, as the user decided."},
		},
		Rationale: "Revised with the user's separator decision.",
	}
}

// TestArchitectQuestionBlocksObjective: a design-time question with options
// stops the objective (waiting_input), nothing further is scheduled until the
// user answers, the answer is kept on the record and reaches later workers.
func TestArchitectQuestionBlocksObjective(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.Marker = answerMarker
	sc.Design = []scenario.DesignRound{{
		Sections: []scenario.Section{
			{Key: "overview", Title: "Overview", Body: "Writer and reader joined by a line format."},
			{Key: "format", Title: "Line format", Body: "Separator pending a user decision."},
		},
		Rationale: "Design proposed; the separator needs a decision.",
		Questions: []scenario.Question{separatorQuestion(false)},
	}, answeredDesignRound()}
	e := newEnv(t, sc, nil)
	obj := e.startObjective("kv toolkit", kvCriteria...)

	q := e.waitQuestion(longWait, nil)
	e.waitState(model.ObjWaitingInput, 30*time.Second)
	if q.Title == "" || len(q.Options) != 2 || q.Recommendation == "" || q.Options[0].Consequences == "" || q.State != model.QuestionOpen {
		t.Fatalf("question incomplete: %+v", q)
	}
	if !strings.HasPrefix(q.Source, "architect:") {
		t.Errorf("question source %q", q.Source)
	}
	ov := e.overview()
	if len(ov.OpenQuestions) != 1 || ov.OpenQuestions[0].ID != q.ID || len(ov.OpenQuestions[0].BlockedWork) == 0 || ov.OpenQuestions[0].BlockedWork[0] != "whole objective" {
		t.Errorf("overview open questions: %+v", ov.OpenQuestions)
	}
	if got := ov.StatusReason; !strings.Contains(got, q.ID) {
		t.Errorf("status reason %q should point at the question", got)
	}
	// Nothing proceeds while the question is open.
	time.Sleep(1500 * time.Millisecond)
	if n := len(e.traceFor("challenge")); n != 0 {
		t.Errorf("the challenger ran while the objective waits for the user")
	}
	for _, j := range e.activity().Jobs {
		if j.Kind != model.JobResearch && j.Kind != model.JobDesign {
			t.Errorf("job %s (%s) was created while waiting for the user", j.ID, j.Kind)
		}
	}
	if e.overview().State != model.ObjWaitingInput {
		t.Errorf("state changed while the question is open")
	}
	if all := e.questions(false); len(all) != 1 {
		t.Errorf("accord questions: %+v", all)
	}

	e.must("answer", q.ID, "--option", "equals", "--text", answerMarker)
	e.waitCompleted(longWait)

	qs := e.questions(true)
	if len(qs) != 1 || qs[0].State != model.QuestionAnswered || qs[0].Answer == nil || qs[0].Answer.OptionKey != "equals" || qs[0].Answer.Text != answerMarker {
		t.Errorf("answer not retained: %+v", qs)
	}
	if open := e.questions(false); len(open) != 0 {
		t.Errorf("question still open: %+v", open)
	}
	rec := e.history(q.ID)
	if len(rec.Revisions) != 2 || rec.Revisions[1].Actor != "user" || rec.Revisions[0].State != model.QuestionOpen {
		t.Errorf("question history: %+v", rec.Revisions)
	}
	// The answer reached the planner's prompt.
	for _, tl := range e.traceFor("plan") {
		if !tl.Marker {
			t.Errorf("the user's answer is missing from the plan prompt")
		}
	}
	if tl := e.traceFor("challenge"); len(tl) != 1 {
		t.Errorf("challenge ran %d times", len(tl))
	}
	// The baseline proposed together with the question was not challenged as
	// is: the architect revisited the design with the answer in its prompt, and
	// only the revised baseline went to the challenger.
	des := e.traceFor("design")
	if len(des) != 2 || des[0].Marker || !des[1].Marker {
		t.Errorf("design runs should be (question, revision with the answer): %+v", des)
	}
	if tl := e.traceFor("challenge"); len(tl) == 1 && !tl[0].Marker {
		t.Errorf("the user's answer is missing from the challenger's prompt")
	}
	var approved, superseded int
	for _, r := range recordsOf(e.snapshot(), model.KindBaseline) {
		switch r.State {
		case model.BaselineApproved:
			approved++
			if decode[model.Baseline](r).Round != 2 {
				t.Errorf("approved baseline round %d, want 2", decode[model.Baseline](r).Round)
			}
		case model.BaselineSuperseded:
			superseded++
		}
	}
	if approved != 1 || superseded != 1 {
		t.Errorf("baselines: approved=%d superseded=%d, want 1/1", approved, superseded)
	}
	var dec struct {
		AnsweredQuestions []struct {
			ID            string `json:"id"`
			AnsweredLabel string `json:"answered_label"`
		} `json:"answered_questions"`
	}
	e.getJSON(&dec, "board", obj, "decisions")
	if len(dec.AnsweredQuestions) != 1 || dec.AnsweredQuestions[0].ID != q.ID || dec.AnsweredQuestions[0].AnsweredLabel == "" {
		t.Errorf("decisions view lacks the answered question: %+v", dec)
	}
}

// TestUserAnswerReachesImplementers: a decision the user made on a design
// question (here the line separator) changes what must be built, so the
// implementers have to see it, not only the planner.
func TestUserAnswerReachesImplementers(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.Marker = answerMarker
	sc.Design = []scenario.DesignRound{{
		Sections:  []scenario.Section{{Key: "overview", Title: "Overview", Body: "Writer and reader joined by a line format."}},
		Rationale: "Design proposed; the separator needs a decision.",
		Questions: []scenario.Question{separatorQuestion(false)},
	}, answeredDesignRound()}
	e := newEnv(t, sc, nil)
	e.startObjective("kv toolkit", kvCriteria...)
	q := e.waitQuestion(longWait, nil)
	e.must("answer", q.ID, "--option", "equals", "--text", answerMarker)
	e.waitCompleted(longWait)
	impl := e.traceFor("implement")
	if len(impl) == 0 {
		t.Fatal("no implementers ran")
	}
	for _, tl := range impl {
		if !tl.Marker {
			t.Errorf("the user's answer %q (separator decision) is missing from the implementer's prompt for %s", answerMarker, tl.TaskKey)
		}
	}
	// Reviewers, the integrator and the tester (product answers are
	// requirements, even for fresh eyes) see it too.
	for _, job := range []string{"review", "integrate", "verify", "plan", "plan_check", "challenge"} {
		runs := e.traceFor(job)
		if len(runs) == 0 {
			t.Errorf("no %s runs", job)
		}
		for _, tl := range runs {
			if !tl.Marker {
				t.Errorf("the user's answer is missing from the %s prompt (%s)", job, tl.TaskKey)
			}
		}
	}
}

// TestImplementerBlockerBlocksDependents: an implementer that cannot proceed
// reports a blocker and a question; its task is blocked, the dependent task
// does not start, and after the user answers the flow completes.
func TestImplementerBlockerBlocksDependents(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.Marker = answerMarker
	sc.Implement["t1-writer"] = []scenario.ImplRound{
		{Blocker: "The task does not say which separator to emit.", Summary: "Blocked on the line format", Questions: []scenario.Question{separatorQuestion(true)}},
		sc.Implement["t1-writer"][0],
	}
	e := newEnv(t, sc, nil)
	obj := e.startObjective("kv toolkit", kvCriteria...)

	// The task becomes blocked and the user gets a question naming it.
	var blocked string
	e.waitUntil("t1 blocked", longWait, func() bool {
		var w = e.work()
		for _, tk := range w.Tasks {
			if tk.Key == "t1-writer" && tk.State == model.TaskBlocked {
				blocked = tk.ID
				return true
			}
		}
		return false
	})
	e.waitQuestion(30*time.Second, nil)
	qs := e.questions(false)
	if len(qs) == 0 {
		t.Fatal("no open question for the blocked task")
	}
	var ownQ *mcpQuestion
	for i, q := range qs {
		if q.Title == separatorQuestion(true).Title {
			ownQ = &qs[i]
		}
		if len(q.Options) < 2 || q.Recommendation == "" {
			t.Errorf("question %s lacks options/recommendation: %+v", q.ID, q)
		}
	}
	if ownQ == nil || len(ownQ.Blocks) != 1 || ownQ.Blocks[0] != blocked {
		t.Errorf("the worker's own question should block exactly its task: %+v", qs)
	}
	// Dependent work does not proceed.
	time.Sleep(1500 * time.Millisecond)
	w := e.work()
	for _, tk := range w.Tasks {
		if tk.Key == "t2-reader" && tk.State != model.TaskPending {
			t.Errorf("dependent task moved to %s while its dependency is blocked", tk.State)
		}
	}
	for _, tl := range e.trace() {
		if tl.TaskKey == "t2-reader" {
			t.Errorf("dependent task t2 had a worker run while t1 is blocked: %+v", tl)
		}
	}
	if ov := e.overview(); ov.State == model.ObjCompleted || ov.Readiness == model.Ready {
		t.Fatalf("ready with a blocked task")
	}
	var accBlocked []string
	for _, c := range e.acceptance().Criteria {
		if strings.HasPrefix(c.Text, "writer:") {
			accBlocked = append(accBlocked, c.Status)
		}
	}
	if len(accBlocked) != 1 || accBlocked[0] != "blocked" {
		t.Errorf("writer criterion status %v, want blocked", accBlocked)
	}

	// Answer every open question; the task resumes with the answer in its prompt.
	for deadline := time.Now().Add(30 * time.Second); time.Now().Before(deadline); {
		open := e.questions(false)
		if len(open) == 0 {
			break
		}
		for _, q := range open {
			key := q.Options[0].Key
			e.must("answer", q.ID, "--option", key, "--text", answerMarker)
		}
		time.Sleep(200 * time.Millisecond)
	}
	e.waitCompleted(longWait)

	for _, q := range e.questions(true) {
		if q.State != model.QuestionAnswered || q.Answer == nil || q.Answer.Text != answerMarker {
			t.Errorf("answer not retained on %s: %+v", q.ID, q)
		}
	}
	var t1runs []bool
	for _, tl := range e.traceFor("implement") {
		if tl.TaskKey == "t1-writer" {
			t1runs = append(t1runs, tl.Marker)
		}
	}
	if len(t1runs) != 2 || t1runs[0] || !t1runs[1] {
		t.Errorf("t1's runs should be (no answer, answer in prompt): %v", t1runs)
	}
	_ = obj
}
