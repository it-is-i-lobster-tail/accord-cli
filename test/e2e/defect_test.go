package e2e

import (
	"encoding/json"
	"strings"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/test/e2e/scenario"
)

// defectScenario: a writer emitting key=value and a reader parsing "key: value".
// Each passes its own unit checks and its reviewer approves; only the
// end-to-end round-trip check can see the incompatibility.
func defectScenario() *scenario.Scenario {
	return &scenario.Scenario{
		Plan: []scenario.PlanTask{
			{Key: "t1-writer", Title: "Writer", Description: "Implement src/writer.sh and its test.", Criteria: []string{"writer:"}, Tests: "make test"},
			{Key: "t2-reader", Title: "Reader", Description: "Implement src/reader.sh and its test.", Criteria: []string{"reader:", "round trip"}, Tests: "make test"},
		},
		Implement: map[string][]scenario.ImplRound{
			"t1-writer": {{Files: map[string]string{"src/writer.sh": writerSh, "tests/test_writer.sh": writerTest}, Summary: "Added the writer"}},
			"t2-reader": {{Files: map[string]string{"src/reader.sh": readerColon, "tests/test_reader.sh": readerColonTest}, Summary: "Added the reader"}},
			// The corrective task: build on the failing candidate, make the reader accept both forms.
			"fix-*": {{Files: map[string]string{"src/reader.sh": readerBoth, "tests/test_reader.sh": readerBothTest},
				Summary: "Reader now accepts key=value as emitted by the writer"}},
		},
		Checks: []scenario.Check{
			{Match: "writer:", Command: checkWriter},
			{Match: "reader:", Command: readerCheck(": ")},
			{Match: "round trip", Command: checkRound},
		},
		OpenFindings: true,
	}
}

func critStatus(v board.AcceptanceView, textPrefix string) board.AcceptanceItem {
	for _, c := range v.Criteria {
		if strings.HasPrefix(c.Text, textPrefix) {
			return c
		}
	}
	return board.AcceptanceItem{}
}

// TestMilestone4CrossComponentDefect: all tasks pass their own checks and are
// approved, the system check fails, the failure is routed to a corrective
// task, a new candidate is built, verification is rerun against it, and the
// history of the failure stays intact.
func TestMilestone4CrossComponentDefect(t *testing.T) {
	t.Parallel()
	sc := defectScenario()
	sc.Gates = []scenario.Gate{
		{Job: scenario.Implement, KeyPrefix: "fix-", Name: "fix"},
		{Job: scenario.Verify, Skip: 1, Name: "verify2"},
	}
	e := newEnv(t, sc, nil)
	obj := e.startObjective("kv toolkit", kvCriteria...)

	// ---- Phase A: cand1 fails verification; the fix task is held at its gate.
	var accA board.AcceptanceView
	var workA board.WorkView
	e.waitUntil("failing round-trip evidence and a corrective task implementing", longWait, func() bool {
		if !e.tryJSON(&accA, "board", obj, "acceptance") || !e.tryJSON(&workA, "board", obj, "work") {
			return false
		}
		if ev := critStatus(accA, "round trip").Evidence; ev == nil || ev.Result != model.ResultFail {
			return false
		}
		for _, tk := range workA.Tasks {
			if tk.CorrectsFinding != "" && tk.State == model.TaskImplementing {
				return true
			}
		}
		return false
	})
	st := e.overview()
	if st.State != model.ObjActive || st.Readiness == model.Ready {
		t.Fatalf("objective must not be ready while a required criterion fails: state=%s readiness=%s", st.State, st.Readiness)
	}
	if accA.Readiness == model.Ready || len(accA.Gaps) == 0 {
		t.Errorf("acceptance says ready despite the failure: %+v", accA)
	}
	// While the corrective task is unfinished the failure stays visible: the
	// criterion reads failed (not missing_work), naming the failing candidate and
	// the corrective task in progress.
	rt := critStatus(accA, "round trip")
	if rt.Status != board.StatusFailed {
		t.Errorf("round-trip criterion status %s during the fix, want failed", rt.Status)
	}
	if len(workA.Candidates) == 0 || !strings.Contains(rt.Reason, workA.Candidates[0].ID) || !strings.Contains(rt.Reason, "Corrective task") {
		t.Errorf("failed reason should name the failing candidate and the corrective task: %q", rt.Reason)
	}
	if rt.Evidence == nil || rt.Evidence.Result != model.ResultFail || rt.Evidence.Procedure == "" || rt.Evidence.CandidateCommit == "" || len(rt.Evidence.Artifacts) == 0 {
		t.Errorf("failed criterion lacks its failing evidence: %+v", rt.Evidence)
	}
	for _, p := range []string{"writer:", "reader:"} {
		if c := critStatus(accA, p); c.Status == board.StatusSatisfied || c.Evidence == nil || c.Evidence.Result != model.ResultPass {
			t.Errorf("%s criterion on the superseded-to-be candidate: %s %+v", p, c.Status, c.Evidence)
		}
	}
	// Everything the reviewers saw was approved, yet the objective is not done.
	approved := 0
	var cand1 string
	for _, tk := range workA.Tasks {
		if tk.CorrectsFinding == "" {
			if !tk.Approved {
				t.Errorf("original task %s not approved", tk.Key)
			}
			approved++
		}
	}
	if approved != 2 || len(workA.Candidates) != 1 || workA.Candidates[0].BuildResult != model.ResultPass {
		t.Errorf("work view at failure: tasks approved=%d candidates=%+v", approved, workA.Candidates)
	}
	cand1 = workA.Candidates[0].ID
	// Blocking code finding routed to the corrective task.
	var fvA board.FindingsView
	e.getJSON(&fvA, "board", obj, "findings")
	if fvA.Blocking != 1 || len(fvA.Groups) != 1 || fvA.Groups[0].State != model.FindingRouted {
		t.Fatalf("findings view at failure: %+v", fvA)
	}
	fnd := fvA.Groups[0].Findings[0]
	if fnd.Route != model.RouteCode || fnd.Severity != model.SeverityBlocking || fnd.CorrectiveTaskID == "" ||
		len(fnd.Criteria) != 1 || fnd.Criteria[0] != rt.CriterionID || fnd.CandidateID != cand1 {
		t.Errorf("finding: %+v (candidate %s, criterion %s)", fnd, cand1, rt.CriterionID)
	}
	var fixTask board.TaskItem
	for _, tk := range workA.Tasks {
		if tk.ID == fnd.CorrectiveTaskID {
			fixTask = tk
		}
	}
	if fixTask.CorrectsFinding != fnd.ID || len(fixTask.Criteria) == 0 || fixTask.Implementer == nil || fixTask.Reviewer == nil ||
		fixTask.Implementer.Provider == fixTask.Reviewer.Provider {
		t.Errorf("corrective task: %+v", fixTask)
	}
	failEvidenceID := rt.Evidence.ID
	e.openGate("fix")

	// ---- Phase B: candidate 2 exists but has not been verified: old evidence is stale, not counted.
	var accB board.AcceptanceView
	e.waitUntil("a second candidate awaiting verification", longWait, func() bool {
		if !e.tryJSON(&accB, "board", obj, "acceptance") {
			return false
		}
		return accB.CandidateID != "" && accB.CandidateID != cand1
	})
	for _, c := range accB.Criteria {
		if c.Status != board.StatusStaleEvidence {
			t.Errorf("criterion %q is %s on the new unverified candidate; want stale_evidence", c.Text, c.Status)
		}
		if c.Evidence == nil || c.Evidence.Current || c.Evidence.CandidateID != cand1 {
			t.Errorf("criterion %q should show only the old candidate's evidence as not current: %+v", c.Text, c.Evidence)
		}
	}
	if accB.Readiness == model.Ready || e.overview().State == model.ObjCompleted {
		t.Errorf("must not be ready on stale evidence")
	}
	e.openGate("verify2")

	// ---- Phase C: reverified, ready.
	e.waitCompleted(longWait)
	acc := e.acceptance()
	if acc.Readiness != model.Ready || len(acc.Gaps) != 0 || acc.CandidateID == cand1 || acc.CandidateID != accB.CandidateID {
		t.Fatalf("final acceptance: %+v", acc)
	}
	for _, c := range acc.Criteria {
		if c.Status != board.StatusSatisfied || c.Evidence == nil || c.Evidence.Result != model.ResultPass || !c.Evidence.Current ||
			c.Evidence.CandidateID != acc.CandidateID || c.EvidenceCount != 2 {
			t.Errorf("final criterion %q: status=%s count=%d evidence=%+v", c.Text, c.Status, c.EvidenceCount, c.Evidence)
		}
	}
	ov := e.overview()
	if ov.State != model.ObjCompleted || ov.Readiness != model.Ready {
		t.Errorf("final: %s/%s", ov.State, ov.Readiness)
	}

	// Candidates: the old one superseded, the new one includes the corrective task.
	snap := e.snapshot()
	cands := recordsOf(snap, model.KindCandidate)
	if len(cands) != 2 {
		t.Fatalf("want 2 candidates, got %d", len(cands))
	}
	c1, c2 := decode[model.Candidate](cands[0]), decode[model.Candidate](cands[1])
	if cands[0].ID != cand1 || cands[0].State != model.CandidateSuperseded || cands[1].State != model.CandidateBuilt || c1.Commit == c2.Commit {
		t.Errorf("candidates: %s/%s %s/%s", cands[0].ID, cands[0].State, cands[1].ID, cands[1].State)
	}
	if len(c1.Tasks) != 2 || len(c2.Tasks) != 3 {
		t.Errorf("candidate tasks: %d then %d", len(c1.Tasks), len(c2.Tasks))
	}
	hasFix := false
	for _, tc := range c2.Tasks {
		hasFix = hasFix || tc.TaskID == fnd.CorrectiveTaskID
	}
	if !hasFix {
		t.Errorf("candidate 2 does not include the corrective task %s", fnd.CorrectiveTaskID)
	}
	// The corrective task was independently reviewed (different provider, approved on a real passing make test).
	for _, tl := range e.traceFor("review") {
		if strings.HasPrefix(tl.TaskKey, "fix-") && tl.Verdict != model.VerdictApprove {
			t.Errorf("fix review verdict %s", tl.Verdict)
		}
		if strings.HasPrefix(tl.TaskKey, "fix-") && tl.Provider == fixTask.Implementer.Provider {
			t.Errorf("fix reviewed by its own provider")
		}
	}
	// Verification ran twice, each time in a new session.
	ver := e.traceFor("verify")
	if len(ver) != 2 || ver[0].Session == ver[1].Session || ver[0].Resume || ver[1].Resume {
		t.Errorf("verify runs: %+v", ver)
	}
	if got := len(assignmentsOf(e.activity(), model.PersonaTester)); got != 2 {
		t.Errorf("want a new tester assignment per candidate, got %d", got)
	}
	if !strings.Contains(ver[0].Result, "=fail") || strings.Contains(ver[1].Result, "=fail") {
		t.Errorf("verify results should go from failing to passing: %q then %q", ver[0].Result, ver[1].Result)
	}

	// ---- History is intact.
	f := e.history(fnd.ID)
	if f.Record.State != model.FindingResolved || len(f.Revisions) < 3 {
		t.Errorf("finding history: state=%s revisions=%d", f.Record.State, len(f.Revisions))
	}
	var states []string
	for _, r := range f.Revisions {
		states = append(states, r.State)
	}
	if strings.Join(states, ",") != "open,routed,resolved" {
		t.Errorf("finding revisions: %v", states)
	}
	if res := decode[model.Finding](f.Record).Resolution; !strings.Contains(res, fnd.CorrectiveTaskID) {
		t.Errorf("resolution does not name the corrective task: %q", res)
	}
	var fvB board.FindingsView
	e.getJSON(&fvB, "board", obj, "findings")
	if fvB.Blocking != 0 || len(fvB.Groups) != 1 || fvB.Groups[0].State != model.FindingResolved {
		t.Errorf("final findings view: %+v", fvB)
	}
	ev := e.history(failEvidenceID)
	if ev.Record.State != model.EvidenceRecorded || len(ev.Revisions) != 1 {
		t.Errorf("evidence must be immutable and kept: %+v", ev.Record)
	}
	if d := decode[model.Evidence](ev.Record); d.Result != model.ResultFail || d.CandidateID != cand1 {
		t.Errorf("the failing evidence changed: %+v", d)
	}
	evidence := recordsOf(snap, model.KindEvidence)
	if len(evidence) != 6 {
		t.Errorf("want 6 evidence records (3 criteria x 2 candidates), got %d", len(evidence))
	}
	fails := 0
	for _, r := range evidence {
		if decode[model.Evidence](r).Result == model.ResultFail {
			fails++
		}
	}
	if fails != 1 {
		t.Errorf("want exactly one failing evidence record, got %d", fails)
	}
	// Event log still tells the story.
	types := map[string]int{}
	var after int64
	for {
		var pg api.EventsPage
		e.getJSON(&pg, "events", "--consumer", "e2e-reader", "--objective", obj, "--after", itoa(after), "--limit", "500")
		for _, ev := range pg.Events {
			types[ev.Type]++
			if ev.RecordID == failEvidenceID && ev.Type != model.EvRecordCreated {
				t.Errorf("failing evidence has an unexpected event %s", ev.Type)
			}
		}
		if !pg.More {
			break
		}
		after = pg.NextSeq
	}
	for _, want := range []string{model.EvRecordCreated, model.EvRecordUpdated, model.EvJobQueued, model.EvJobStarted, model.EvJobSucceeded, model.EvReportAccepted, model.EvAssignmentMade} {
		if types[want] == 0 {
			t.Errorf("event log lacks %s: %v", want, types)
		}
	}
	// Jobs: every job succeeded; the run created 2 verify and 2 integrate jobs.
	kinds := map[model.JobKind]int{}
	for _, j := range e.activity().Jobs {
		kinds[j.Kind]++
		if j.State != model.JobSucceeded {
			t.Errorf("job %s (%s) %s", j.ID, j.Kind, j.State)
		}
	}
	if kinds[model.JobVerify] != 2 || kinds[model.JobIntegrate] != 2 || kinds[model.JobImplement] != 3 || kinds[model.JobReview] != 3 {
		t.Errorf("job kinds: %v", kinds)
	}
}

func itoa(n int64) string {
	b, _ := json.Marshal(n)
	return string(b)
}

// TestCorrectiveTaskBuildsOnCandidate: the corrective task's prompt tells the
// implementer to "build on top of" the failing candidate, so its worktree must
// start from the candidate's code (and implementers may not `git merge`).
func TestCorrectiveTaskBuildsOnCandidate(t *testing.T) {
	t.Parallel()
	e := newEnv(t, defectScenario(), nil)
	e.startObjective("kv toolkit", kvCriteria...)
	e.waitUntil("the corrective task's implementer to have run", longWait, func() bool {
		for _, tl := range e.traceFor("implement") {
			if strings.HasPrefix(tl.TaskKey, "fix-") {
				return true
			}
		}
		return false
	})
	for _, tl := range e.traceFor("implement") {
		if !strings.HasPrefix(tl.TaskKey, "fix-") {
			continue
		}
		for _, f := range []string{"src/writer.sh", "src/reader.sh"} {
			if !contains(tl.Tree, f) {
				t.Errorf("corrective task worktree starts without %s (tracked files: %v); its prompt says to build on the candidate, "+
					"and implementers are not allowed to git merge it themselves", f, tl.Tree)
			}
		}
	}
	_ = time.Second
}
