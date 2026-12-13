package e2e

import (
	"context"
	"encoding/json"
	"strings"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/rpc"
	"github.com/it-is-i-lobster-tail/accord-cli/test/e2e/scenario"
)

// socket returns the service socket path as the client resolves it.
func (e *env) socket() string {
	for _, l := range strings.Split(e.must("config", "path"), "\n") {
		if rest, ok := strings.CutPrefix(l, "socket:"); ok {
			return strings.TrimSpace(rest)
		}
	}
	e.t.Fatal("no socket line in `accord config path`")
	return ""
}

// persistentFailureScenario: every task is approved, but the tester's real
// round-trip check keeps failing (the corrective task changes nothing that
// matters) and the tester opens no finding of its own, so the coordinator has
// to notice the failing evidence itself.
func persistentFailureScenario() *scenario.Scenario {
	sc := defectScenario()
	sc.OpenFindings = false
	sc.Implement["fix-*"] = []scenario.ImplRound{{MergeIntegration: true, Files: map[string]string{"NOTES.md": "tried; still failing\n"},
		Summary: "Investigated; no code change fixes the round trip yet"}}
	return sc
}

// driveToFailedEscalation runs until the correction bound is exhausted: all
// work approved, candidate 2 built and failing, the user asked what to do.
func driveToFailedEscalation(t *testing.T) (*env, board.AcceptanceView, mcpQuestion) {
	e := newEnv(t, persistentFailureScenario(), func(c *model.Config) { c.Limits.MaxCorrectionRounds = 1 })
	obj := e.startObjective("kv toolkit", kvCriteria...)
	q := e.waitQuestion(longWait, func(q mcpQuestion) bool { return q.Escalation == "correction_rounds" })
	e.waitState(model.ObjWaitingInput, 30*time.Second)
	acc := e.acceptance()
	if rt := critStatus(acc, "round trip"); rt.Status != board.StatusFailed {
		t.Fatalf("round-trip criterion is %s, want failed\n%s", rt.Status, e.diagnostics())
	}
	_ = obj
	return e, acc, q
}

// TestFailedCheckBlocksReadinessDespiteApprovals: with all tasks approved and
// a built candidate, a persistently failing required criterion keeps the
// objective not ready and `failed`; the correction bound escalates to the user.
func TestFailedCheckBlocksReadinessDespiteApprovals(t *testing.T) {
	t.Parallel()
	e, acc, q := driveToFailedEscalation(t)
	obj := e.objID
	rt := critStatus(acc, "round trip")
	if rt.Evidence == nil || rt.Evidence.Result != model.ResultFail || !rt.Evidence.Current || rt.Evidence.Procedure == "" || rt.EvidenceCount != 2 {
		t.Fatalf("failed criterion must rest on current failing evidence (2 runs): %+v count=%d", rt.Evidence, rt.EvidenceCount)
	}
	for _, p := range []string{"writer:", "reader:"} {
		if c := critStatus(acc, p); c.Status != board.StatusSatisfied {
			t.Errorf("%s criterion is %s", p, c.Status)
		}
	}
	w := e.work()
	if len(w.Tasks) != 3 {
		t.Errorf("want original 2 tasks + 1 corrective, got %d", len(w.Tasks))
	}
	for _, tk := range w.Tasks {
		if !tk.Approved || tk.State != model.TaskApproved {
			t.Errorf("task %s should be approved: %+v", tk.Key, tk)
		}
	}
	if w.CurrentCandidateID == "" {
		t.Errorf("no current candidate")
	}
	ov := e.overview()
	if ov.State == model.ObjCompleted || ov.Readiness == model.Ready || acc.Readiness == model.Ready {
		t.Fatalf("approved work with a failing required check is not ready: %s/%s", ov.State, ov.Readiness)
	}
	if len(q.Options) < 2 || q.Recommendation == "" {
		t.Errorf("escalation question incomplete: %+v", q)
	}
	kinds := map[string]bool{}
	for _, g := range acc.Gaps {
		kinds[g.Kind] = true
		if g.Kind == "criterion" && (g.RecordID != rt.CriterionID || !g.Exceptable) {
			t.Errorf("criterion gap: %+v", g)
		}
	}
	if !kinds["criterion"] || !kinds["finding"] || !kinds["question"] {
		t.Errorf("gaps should include the failing criterion, the findings and the open question: %+v", acc.Gaps)
	}
	// The coordinator must not loop on its own while waiting for the user.
	time.Sleep(1500 * time.Millisecond)
	for _, j := range e.activity().Jobs {
		if j.State == model.JobQueued || j.State == model.JobRunning {
			t.Errorf("unexpected pending job %s (%s)", j.ID, j.Kind)
		}
	}
	if n := len(e.traceFor("verify")); n != 2 {
		t.Errorf("want 2 verifications (candidates 1 and 2), got %d", n)
	}
	var fv board.FindingsView
	e.getJSON(&fv, "board", obj, "findings")
	if fv.Blocking != 2 {
		t.Errorf("want 2 blocking findings (one per failed candidate), got %d: %+v", fv.Blocking, fv.Groups)
	}
}

// TestAcceptedExceptionPath: only the user's explicit exception turns a
// failing required criterion into ready_with_accepted_exceptions, and agent
// credentials cannot produce one.
func TestAcceptedExceptionPath(t *testing.T) {
	t.Parallel()
	e, acc, q := driveToFailedEscalation(t)
	obj := e.objID
	rt := critStatus(acc, "round trip")
	act := e.activity()

	// --- agent-driven attempts to accept an exception are refused
	cli, err := rpc.Dial(e.socket())
	if err != nil {
		t.Fatal(err)
	}
	defer cli.Close()
	exceptionReq := func(id string) api.ReportRequest {
		d, _ := json.Marshal(model.Exception{Criteria: []string{rt.CriterionID}, Rationale: "agent says it is fine"})
		return api.ReportRequest{RequestID: id, ObjectiveID: obj, Changes: []api.Change{{Op: api.OpExceptionAccept, Data: d}}}
	}
	var testerAsg model.Assignment
	for _, a := range act.Assignments {
		if a.Persona == model.PersonaTester {
			testerAsg = a
		}
	}
	for name, cred := range map[string]api.Credential{
		"bogus token":           {AssignmentID: testerAsg.ID, Token: "deadbeef"},
		"assignment, no token":  {AssignmentID: testerAsg.ID},
		"token, no assignment":  {Token: "deadbeef"},
		"unknown assignment":    {AssignmentID: "asg_doesnotexist", Token: "x"},
		"integrator no secrets": {AssignmentID: firstAssignment(act, model.PersonaIntegrator), Token: ""},
	} {
		_, err := cli.Report(context.Background(), cred, exceptionReq("req-agent-"+strings.ReplaceAll(name, " ", "-")))
		if err == nil {
			t.Errorf("%s: exception.accept was accepted", name)
		} else if api.CodeOf(err) != api.CodeUnauthorized && api.CodeOf(err) != api.CodeForbidden {
			t.Errorf("%s: want unauthorized/forbidden, got %v", name, err)
		}
	}
	if ov := e.overview(); ov.State == model.ObjCompleted || ov.Readiness != model.NotReady {
		t.Fatalf("agent path changed readiness: %s/%s", ov.State, ov.Readiness)
	}
	// Findings cannot be dismissed or questions answered by agents either (same gate).
	if _, err := cli.Report(context.Background(), api.Credential{AssignmentID: testerAsg.ID, Token: "x"},
		api.ReportRequest{RequestID: "req-agent-2", ObjectiveID: obj, Changes: []api.Change{{Op: api.OpObjectiveCancel, ID: obj}}}); err == nil {
		t.Errorf("an agent cancelled the objective")
	}

	// --- the user's explicit, named exception does. It must name the criterion AND
	// every blocking finding; the open escalation question must be answered too.
	if _, se, err := e.cli("exception", "accept", "--objective", obj, "--criterion", "crit_nonexistent", "--rationale", "x"); err == nil {
		t.Errorf("exception for an unknown criterion was accepted (stderr %s)", se)
	}
	if _, _, err := e.cli("exception", "accept", "--objective", obj, "--criterion", rt.CriterionID); err == nil {
		t.Errorf("exception without a rationale was accepted")
	}
	e.must("exception", "accept", "--objective", obj, "--criterion", rt.CriterionID, "--rationale", "Round trip is out of scope for this release; reader and writer are used independently.")
	if ov := e.overview(); ov.Readiness != model.NotReady || ov.State == model.ObjCompleted {
		t.Fatalf("excepting only the criterion must not be enough (findings and the question remain): %s/%s", ov.State, ov.Readiness)
	}
	var fv board.FindingsView
	e.getJSON(&fv, "board", obj, "findings")
	args := []string{"exception", "accept", "--objective", obj, "--rationale", "Known failing check, accepted for this release."}
	for _, g := range fv.Groups {
		for _, f := range g.Findings {
			if f.Severity == model.SeverityBlocking {
				args = append(args, "--finding", f.ID)
			}
		}
	}
	e.must(args...)
	// Structural gaps (the open question) can never be excepted.
	if ov := e.overview(); ov.Readiness != model.NotReady {
		t.Fatalf("an open question must still block readiness: %s", ov.Readiness)
	}
	e.must("answer", q.ID, "--option", "continue", "--text", "Accepting the failure instead; no more correction rounds.")
	e.waitState(model.ObjCompleted, 30*time.Second)
	ov := e.overview()
	if ov.Readiness != model.ReadyWithExceptions {
		t.Fatalf("readiness %s, want %s\n%s", ov.Readiness, model.ReadyWithExceptions, e.diagnostics())
	}
	if n := len(e.traceFor("implement")); n != 3 {
		t.Errorf("continuing must not start more corrective work for excepted findings: %d implement runs", n)
	}
	acc = e.acceptance()
	if acc.Readiness != model.ReadyWithExceptions {
		t.Errorf("acceptance readiness %s", acc.Readiness)
	}
	rt = critStatus(acc, "round trip")
	if rt.Status != board.StatusFailed || !rt.Excepted || rt.ExceptionID == "" || rt.Evidence == nil || rt.Evidence.Result != model.ResultFail {
		t.Errorf("the criterion must still read failed, but excepted: %+v", rt)
	}
	for _, g := range acc.Gaps {
		if g.ExceptionID == "" {
			t.Errorf("gap not covered by an exception: %+v", g)
		}
	}
	var dec board.DecisionsView
	e.getJSON(&dec, "board", obj, "decisions")
	if len(dec.Exceptions) != 2 || len(dec.AnsweredQuestions) != 1 {
		t.Errorf("decisions view: %d exceptions, %d answered questions", len(dec.Exceptions), len(dec.AnsweredQuestions))
	}
	rec := e.history(rt.ExceptionID)
	if len(rec.Revisions) != 1 || rec.Revisions[0].Actor != "user" {
		t.Errorf("exception must be recorded as the user's act: %+v", rec.Revisions)
	}
	if ov.State != model.ObjCompleted {
		t.Errorf("state %s", ov.State)
	}

	// --- revoking the criterion's exception reopens the gap
	e.must("exception", "revoke", rt.ExceptionID, "--reason", "changed my mind")
	e.waitUntil("readiness to drop after revoking the exception", 30*time.Second, func() bool {
		return e.overview().Readiness == model.NotReady
	})
	if ov := e.overview(); ov.State == model.ObjCompleted {
		t.Errorf("objective stays completed after an exception it relied on was revoked: %s/%s", ov.State, ov.Readiness)
	}
}

func firstAssignment(a *api.Activity, p model.Persona) string {
	for _, x := range a.Assignments {
		if x.Persona == p {
			return x.ID
		}
	}
	return ""
}
