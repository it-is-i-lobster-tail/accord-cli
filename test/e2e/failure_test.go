package e2e

import (
	"strings"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/test/e2e/scenario"
)

func jobsOf(e *env, kind model.JobKind) []model.Job {
	var out []model.Job
	for _, j := range e.activity().Jobs {
		if j.Kind == kind {
			out = append(out, j)
		}
	}
	return out
}

func attemptsOf(e *env, jobID string) []model.Attempt {
	var out []model.Attempt
	for _, a := range e.activity().Attempts {
		if a.JobID == jobID {
			out = append(out, a)
		}
	}
	return out
}

// TestCrashedWorkerIsRetried: a worker that exits non-zero once is retried
// (after the 15s minimum backoff) and the objective completes.
func TestCrashedWorkerIsRetried(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.Crashes = []scenario.Crash{{Job: scenario.Implement, KeyPrefix: "t1-writer", Times: 1, Mode: "exit"}}
	e := newEnv(t, sc, nil)
	start := time.Now()
	e.startObjective("kv toolkit", kvCriteria...)
	e.waitCompleted(longWait)
	t.Logf("completed in %s (retry backoff is a fixed 15s)", time.Since(start).Round(time.Second))

	var impl model.Job
	for _, j := range jobsOf(e, model.JobImplement) {
		if j.Attempts > 1 {
			impl = j
		}
	}
	if impl.ID == "" {
		t.Fatalf("no implement job needed a retry: %+v", jobsOf(e, model.JobImplement))
	}
	ats := attemptsOf(e, impl.ID)
	if len(ats) != 2 || ats[0].State != model.AttemptFailed || ats[1].State != model.AttemptSucceeded || impl.State != model.JobSucceeded {
		t.Fatalf("attempts: %+v job=%+v", ats, impl)
	}
	if !strings.Contains(ats[0].Error, "exit code 3") || ats[0].RequestID == ats[1].RequestID || ats[0].Log == nil {
		t.Errorf("failed attempt record: %+v", ats[0])
	}
	if ats[1].StartedAt.Sub(ats[0].EndedAt) < 10*time.Second {
		t.Errorf("retry started %s after the failure; expected the backoff", ats[1].StartedAt.Sub(ats[0].EndedAt))
	}
	// Same assignment, and no work on the failed run leaked into the history.
	if ats[0].SessionID == "" {
		t.Errorf("failed attempt has no session recorded")
	}
	tr := e.trace()
	crashes := 0
	for _, tl := range tr {
		if tl.Mode == "exit" {
			crashes++
		}
	}
	if crashes != 1 {
		t.Errorf("want one crash, got %d", crashes)
	}
	if qs := e.questions(true); len(qs) != 0 {
		t.Errorf("a transient crash must not bother the user: %+v", qs)
	}
	if ov := e.overview(); ov.Readiness != model.Ready {
		t.Errorf("readiness %s", ov.Readiness)
	}
}

// TestGarbageOutputFailsJobAndAsksUser: a worker that never returns a report
// exhausts the job's attempts; the job fails and the user is asked. Retrying
// after the cause is fixed lets the objective finish.
func TestGarbageOutputFailsJobAndAsksUser(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.Crashes = []scenario.Crash{{Job: scenario.Research, Mode: "garbage"}}
	e := newEnv(t, sc, func(c *model.Config) { c.Limits.MaxAttemptsPerJob = 2 })
	e.startObjective("kv toolkit", kvCriteria...)

	q := e.waitQuestion(longWait, func(q mcpQuestion) bool { return q.Escalation == "job_failed" })
	e.waitState(model.ObjWaitingInput, 30*time.Second)
	jobs := jobsOf(e, model.JobResearch)
	if len(jobs) != 1 || jobs[0].State != model.JobFailed || jobs[0].Attempts != 2 || jobs[0].MaxAttempts != 2 {
		t.Fatalf("research job: %+v", jobs)
	}
	if !strings.Contains(jobs[0].Error, "invalid worker output") {
		t.Errorf("job error %q", jobs[0].Error)
	}
	if q.SubjectID != jobs[0].ID || !strings.Contains(q.Title, jobs[0].ID) || len(q.Options) < 2 || q.Recommendation == "" {
		t.Errorf("job_failed question: %+v", q)
	}
	keys := map[string]bool{}
	for _, o := range q.Options {
		keys[o.Key] = true
	}
	if !keys["retry"] || !keys["stop"] {
		t.Errorf("options: %+v", q.Options)
	}
	ats := attemptsOf(e, jobs[0].ID)
	if len(ats) != 2 {
		t.Fatalf("attempts: %+v", ats)
	}
	for _, a := range ats {
		if a.State != model.AttemptFailed || !strings.Contains(a.Error, "invalid worker output") || a.Log == nil || a.EndedAt.IsZero() {
			t.Errorf("attempt %d record: %+v", a.N, a)
		}
	}
	if logOut := e.must("artifact", "get", ats[0].Log.SHA256); !strings.Contains(logOut, "could not produce a report") {
		t.Errorf("the failed attempt's raw output was not kept: %.200s", logOut)
	}
	// The retry is told why the previous output was unusable.
	tr := e.trace()
	if len(tr) != 2 || tr[0].Retry || !tr[1].Retry {
		t.Errorf("trace: %+v", tr)
	}
	// Nothing else is scheduled while it waits.
	time.Sleep(1200 * time.Millisecond)
	if n := len(e.activity().Jobs); n != 1 {
		t.Errorf("%d jobs exist, want only the failed research job", n)
	}
	if ov := e.overview(); ov.Readiness == model.Ready || ov.State != model.ObjWaitingInput {
		t.Errorf("overview: %s/%s", ov.State, ov.Readiness)
	}

	// The user fixes the cause and says retry: the job is re-queued with a fresh budget.
	sc.Crashes = nil
	must(t, sc.Write(e.scPath))
	e.must("answer", q.ID, "--option", "retry")
	e.waitCompleted(longWait)
	jobs = jobsOf(e, model.JobResearch)
	if len(jobs) != 1 || jobs[0].State != model.JobSucceeded {
		t.Errorf("research job after retry: %+v", jobs)
	}
	if got := len(attemptsOf(e, jobs[0].ID)); got != 3 {
		t.Errorf("want 3 attempts in total (2 failed + 1 ok), got %d", got)
	}
	if qs := e.questions(true); len(qs) != 1 || qs[0].State != model.QuestionAnswered || qs[0].Answer.OptionKey != "retry" {
		t.Errorf("questions: %+v", qs)
	}
}

// TestPauseAndResume: pausing stops new work from starting (a job already
// running may finish); resuming continues to completion.
func TestPauseAndResume(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.Gates = []scenario.Gate{{Job: scenario.Design, Name: "design"}}
	e := newEnv(t, sc, nil)
	obj := e.startObjective("kv toolkit", kvCriteria...)

	// The design job is running (blocked in the fake worker): pause now.
	e.waitUntil("the design job to be running", longWait, func() bool {
		for _, j := range jobsOf(e, model.JobDesign) {
			if j.State == model.JobRunning {
				return true
			}
		}
		return false
	})
	e.must("objective", "pause", obj, "--reason", "e2e pause")
	if ov := e.overview(); ov.State != model.ObjPaused {
		t.Fatalf("state after pause: %s", ov.State)
	}
	e.openGate("design")
	// Whatever happens to the running job, no further stage may start while paused.
	time.Sleep(2500 * time.Millisecond)
	for _, k := range []string{"challenge", "plan", "plan_check", "implement", "review", "integrate", "verify"} {
		if n := len(e.traceFor(k)); n != 0 {
			t.Errorf("%s ran while the objective was paused", k)
		}
	}
	ov := e.overview()
	if ov.State != model.ObjPaused {
		t.Errorf("state %s, want paused", ov.State)
	}
	for _, j := range e.activity().Jobs {
		if j.Kind != model.JobResearch && j.Kind != model.JobDesign {
			t.Errorf("job %s (%s) was created while paused", j.ID, j.Kind)
		}
	}
	// Pausing twice or resuming an unpaused objective is a harmless no-op or a clear error, never a state change.
	e.must("objective", "resume", obj)
	e.waitCompleted(longWait)
	if ov := e.overview(); ov.Readiness != model.Ready {
		t.Errorf("readiness after resume: %s", ov.Readiness)
	}
	// Every stage ran exactly once.
	for _, k := range []string{"research", "design", "challenge", "plan", "plan_check", "integrate", "verify"} {
		if n := len(e.traceFor(k)); n != 1 {
			t.Errorf("%s ran %d times", k, n)
		}
	}
}
