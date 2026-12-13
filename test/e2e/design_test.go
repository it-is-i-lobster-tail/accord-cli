package e2e

import (
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/test/e2e/scenario"
)

// TestDualDesignApproval: the challenger challenges round 1 and approves
// round 2. The architect gets the challenge, the dissent stays visible after
// the later approval, and only the approved baseline unlocks planning.
func TestDualDesignApproval(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.ChallengerVerdicts = []string{model.VerdictChallenge, model.VerdictApprove}
	e := newEnv(t, sc, nil)
	obj := e.startObjective("kv toolkit", kvCriteria...)
	e.waitCompleted(longWait)

	var design board.DesignView
	e.getJSON(&design, "board", obj, "design")
	if len(design.Baselines) != 2 {
		t.Fatalf("want 2 baselines (challenged, approved), got %d: %+v", len(design.Baselines), design.Baselines)
	}
	b1, b2 := design.Baselines[0], design.Baselines[1]
	// Round 1 was challenged; once the architect proposes round 2 it is marked superseded.
	if (b1.State != model.BaselineChallenged && b1.State != model.BaselineSuperseded) || b2.State != model.BaselineApproved || !b2.Approved || b1.Approved {
		t.Errorf("baseline states: %s / %s", b1.State, b2.State)
	}
	if design.ApprovedBaselineID != b2.ID || !design.HasApprovedDesign {
		t.Errorf("approved baseline = %q, want %s", design.ApprovedBaselineID, b2.ID)
	}
	if !hasVerdict(b1.Verdicts, "challenger", model.VerdictChallenge) || !hasVerdict(b1.Verdicts, "architect", model.VerdictApprove) {
		t.Errorf("round-1 verdicts (architect approve + challenger challenge expected): %+v", b1.Verdicts)
	}
	if !hasVerdict(b2.Verdicts, "challenger", model.VerdictApprove) || !hasVerdict(b2.Verdicts, "architect", model.VerdictApprove) {
		t.Errorf("round-2 verdicts (both approve expected): %+v", b2.Verdicts)
	}

	var dec board.DecisionsView
	e.getJSON(&dec, "board", obj, "decisions")
	if dec.Challenges < 1 {
		t.Errorf("dissent lost: decisions view reports %d challenges", dec.Challenges)
	}
	var dissent *board.DecisionItem
	for i, d := range dec.Approvals {
		if d.Persona == "challenger" && d.Verdict == model.VerdictChallenge {
			dissent = &dec.Approvals[i]
		}
	}
	if dissent == nil {
		t.Fatalf("decisions view lacks the challenge: %+v", dec.Approvals)
	}
	if dissent.Rationale == "" || len(dissent.Conditions) == 0 || dissent.TargetKind != string(model.KindBaseline) {
		t.Errorf("dissent not preserved in full: %+v", dissent)
	}
	if dissent.Current {
		t.Errorf("the superseded challenge must not count as current")
	}
	if dissent.Target.ID != b1.ID {
		t.Errorf("dissent targets %s, want the challenged baseline %s", dissent.Target.ID, b1.ID)
	}

	// The architect was shown the challenge, the second design revised the sections.
	d := e.traceFor("design")
	if len(d) != 2 || d[0].Result != "challenges_in_prompt=false" || d[1].Result != "challenges_in_prompt=true" {
		t.Errorf("design trace: %+v", d)
	}
	if got := len(e.traceFor("challenge")); got != 2 {
		t.Errorf("want 2 challenge runs, got %d", got)
	}
	// Planning only started after the approving challenge.
	act := e.activity()
	planStart, _ := firstStart(act, model.JobPlan)
	snap := e.snapshot()
	for _, ar := range recordsOf(snap, model.KindApproval) {
		a := decode[model.Approval](ar)
		if a.TargetKind == model.KindBaseline && a.Persona == model.PersonaChallenger && a.Verdict == model.VerdictApprove && planStart.Before(ar.CreatedAt) {
			t.Errorf("planning started before the challenger approved")
		}
	}
	// Persisted roles: one architect and one challenger assignment across the rounds.
	if len(assignmentsOf(act, model.PersonaArchitect)) != 1 || len(assignmentsOf(act, model.PersonaChallenger)) != 1 {
		t.Errorf("design roles were re-assigned between rounds")
	}
}

func hasVerdict(vs []board.VerdictItem, persona, verdict string) bool {
	for _, v := range vs {
		if v.Persona == persona && v.Verdict == verdict {
			return true
		}
	}
	return false
}

func smallDesignRounds(max int) func(*model.Config) {
	return func(c *model.Config) { c.Limits.MaxDesignRounds = max }
}

func alwaysChallenge() *scenario.Scenario {
	sc := kvScenario()
	sc.ChallengerVerdicts = []string{model.VerdictChallenge}
	return sc
}

func awaitDesignEscalation(t *testing.T, e *env) mcpQuestion {
	t.Helper()
	q := e.waitQuestion(60*time.Second, func(q mcpQuestion) bool { return q.Escalation == "design_rounds" })
	e.waitState(model.ObjWaitingInput, 30*time.Second)
	if q.Title == "" || q.Context == "" || len(q.Options) < 2 || q.Recommendation == "" {
		t.Fatalf("escalation question incomplete: %+v", q)
	}
	keys := map[string]bool{}
	for _, o := range q.Options {
		if o.Label == "" || o.Consequences == "" {
			t.Errorf("option %q lacks label or consequences: %+v", o.Key, o)
		}
		keys[o.Key] = true
	}
	if !keys["continue"] || !keys["stop"] {
		t.Errorf("want continue and stop options, got %v", keys)
	}
	return q
}

// TestDesignEscalationStop: a challenger that never approves exhausts the
// design rounds; the objective waits for the user; `stop` cancels it.
func TestDesignEscalationStop(t *testing.T) {
	t.Parallel()
	e := newEnv(t, alwaysChallenge(), smallDesignRounds(2))
	e.startObjective("kv toolkit", kvCriteria...)
	q := awaitDesignEscalation(t, e)

	// Bounded: exactly max_design_rounds design and challenge runs, then nothing more.
	time.Sleep(1500 * time.Millisecond)
	if n := len(e.traceFor("design")); n != 2 {
		t.Errorf("design ran %d times, limit is 2", n)
	}
	if n := len(e.traceFor("challenge")); n != 2 {
		t.Errorf("challenge ran %d times, want 2", n)
	}
	if e.overview().State != model.ObjWaitingInput {
		t.Errorf("objective should wait for the user")
	}
	// Both positions stay visible.
	var dec board.DecisionsView
	e.getJSON(&dec, "board", e.objID, "decisions")
	if dec.Challenges != 2 {
		t.Errorf("want both challenges visible, got %d", dec.Challenges)
	}

	e.must("answer", q.ID, "--option", "stop")
	e.waitState(model.ObjCancelled, 30*time.Second)
	time.Sleep(700 * time.Millisecond)
	if n := len(e.traceFor("design")); n != 2 {
		t.Errorf("work continued after stop: %d design runs", n)
	}
	for _, j := range e.activity().Jobs {
		if j.State == model.JobQueued || j.State == model.JobRunning {
			t.Errorf("job %s (%s) still %s after stop", j.ID, j.Kind, j.State)
		}
	}
	qs := e.questions(true)
	if len(qs) != 1 || qs[0].State != model.QuestionAnswered || qs[0].Answer == nil || qs[0].Answer.OptionKey != "stop" {
		t.Errorf("answer not retained on the question: %+v", qs)
	}
}

// TestDesignEscalationContinue: answering continue grants another batch of
// rounds and the loop completes once the challenger approves.
func TestDesignEscalationContinue(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.ChallengerVerdicts = []string{model.VerdictChallenge, model.VerdictChallenge, model.VerdictApprove}
	e := newEnv(t, sc, smallDesignRounds(2))
	e.startObjective("kv toolkit", kvCriteria...)
	q := awaitDesignEscalation(t, e)
	if n := len(e.traceFor("design")); n != 2 {
		t.Fatalf("design ran %d times before escalating", n)
	}
	e.must("answer", q.ID, "--option", "continue", "--text", "one more try")
	e.waitCompleted(longWait)
	if n := len(e.traceFor("design")); n != 3 {
		t.Errorf("design ran %d times, want 3", n)
	}
	qs := e.questions(true)
	if len(qs) != 1 || qs[0].Answer == nil || qs[0].Answer.OptionKey != "continue" || qs[0].Answer.Text != "one more try" || qs[0].State != model.QuestionAnswered {
		t.Errorf("answer not retained: %+v", qs)
	}
	var dec board.DecisionsView
	e.getJSON(&dec, "board", e.objID, "decisions")
	if dec.Challenges != 2 || len(dec.AnsweredQuestions) != 1 {
		t.Errorf("decisions view: challenges=%d answered=%d", dec.Challenges, len(dec.AnsweredQuestions))
	}
}
