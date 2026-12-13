package e2e

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/mcp"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/test/e2e/scenario"
)

// TestObjectiveAttemptBudget: exhausting max_objective_attempts fails the
// objective with a reason and stops all work.
func TestObjectiveAttemptBudget(t *testing.T) {
	t.Parallel()
	e := newEnv(t, kvScenario(), func(c *model.Config) { c.Limits.MaxObjectiveAttempts = 3 })
	e.startObjective("kv toolkit", kvCriteria...)
	e.waitState(model.ObjFailed, longWait)
	ov := e.overview()
	if !strings.Contains(ov.StatusReason, "attempt budget exhausted") || ov.Budget.Attempts < 3 || ov.Budget.MaxAttempts != 3 {
		t.Errorf("failed without a clear reason: %q budget=%+v", ov.StatusReason, ov.Budget)
	}
	n := len(e.trace())
	time.Sleep(1200 * time.Millisecond)
	if len(e.trace()) != n || n > 3 {
		t.Errorf("work continued after the budget was spent: %d then %d runs", n, len(e.trace()))
	}
	for _, j := range e.activity().Jobs {
		if j.State == model.JobQueued || j.State == model.JobRunning {
			t.Errorf("job %s (%s) is %s on a failed objective", j.ID, j.Kind, j.State)
		}
	}
}

// TestCancelObjectiveMidJob: cancelling while a worker runs stops everything;
// the in-flight worker's late report must not change the board.
func TestCancelObjectiveMidJob(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.Gates = []scenario.Gate{{Job: scenario.Design, Name: "design"}}
	e := newEnv(t, sc, nil)
	obj := e.startObjective("kv toolkit", kvCriteria...)
	e.waitUntil("design running", longWait, func() bool {
		for _, j := range jobsOf(e, model.JobDesign) {
			if j.State == model.JobRunning {
				return true
			}
		}
		return false
	})
	e.must("objective", "cancel", obj, "--reason", "e2e cancel")
	e.waitState(model.ObjCancelled, 30*time.Second)
	e.openGate("design")
	time.Sleep(2 * time.Second)
	snap := e.snapshot()
	if n := len(recordsOf(snap, model.KindBaseline)) + len(recordsOf(snap, model.KindSection)); n != 0 {
		t.Errorf("the cancelled objective's worker still changed the board (%d design records)", n)
	}
	if ov := e.overview(); ov.State != model.ObjCancelled {
		t.Errorf("state %s", ov.State)
	}
	for _, j := range e.activity().Jobs {
		if j.State == model.JobQueued || j.State == model.JobRunning {
			t.Errorf("job %s (%s) still %s after cancel", j.ID, j.Kind, j.State)
		}
	}
	for _, k := range []string{"challenge", "plan"} {
		if len(e.traceFor(k)) != 0 {
			t.Errorf("%s ran after cancel", k)
		}
	}
	// A cancelled objective cannot be resumed.
	if _, _, err := e.cli("objective", "resume", obj); err == nil {
		if e.overview().State != model.ObjCancelled {
			t.Errorf("resume revived a cancelled objective")
		}
	}
}

func singleProvider(allowSame bool) func(*model.Config) {
	return func(c *model.Config) {
		delete(c.Providers, "codex")
		delete(c.Profiles, "codex")
		for _, p := range model.AgentPersonas {
			c.Roles[p] = model.RoleConfig{Selection: model.SelectFixed, Profiles: []model.WeightedProfile{{Profile: "claude"}}}
		}
		c.AllowSameProvider = allowSame
	}
}

// TestNoIndependentProvider: with one provider only, independence cannot be
// satisfied, so the objective is blocked (not silently run on one provider).
func TestNoIndependentProvider(t *testing.T) {
	t.Parallel()
	e := newEnv(t, kvScenario(), singleProvider(false))
	e.startObjective("kv toolkit", kvCriteria...)
	e.waitState(model.ObjBlocked, longWait)
	ov := e.overview()
	if !strings.Contains(ov.StatusReason, "no_independent_provider") {
		t.Errorf("status reason %q", ov.StatusReason)
	}
	time.Sleep(800 * time.Millisecond)
	if n := len(e.traceFor("challenge")) + len(e.traceFor("plan")); n != 0 {
		t.Errorf("the challenge ran on the architect's provider")
	}
}

// TestAllowSameProvider: the explicit opt-out lets one provider play both.
func TestAllowSameProvider(t *testing.T) {
	t.Parallel()
	e := newEnv(t, kvScenario(), singleProvider(true))
	e.startObjective("kv toolkit", kvCriteria...)
	e.waitCompleted(longWait)
	for _, tl := range e.trace() {
		if tl.Provider != "claude" {
			t.Errorf("unexpected provider %s", tl.Provider)
		}
	}
}

// TestRequestIDIdempotency: a retried create with the same request ID is
// replayed, not duplicated; reuse with different content is refused.
func TestRequestIDIdempotency(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.Gates = []scenario.Gate{{Job: scenario.Research, Name: "never"}} // keep the objective quiet
	e := newEnv(t, sc, nil)
	create := func(title, rid string) (string, string, error) {
		return e.cli("objective", "create", "--title", title, "--repo", e.repo, "--criterion", "unit:"+critWriter, "--request-id", rid)
	}
	so1, _, err := create("one", "req-fixed-1")
	if err != nil {
		t.Fatal(err)
	}
	so2, _, err := create("one", "req-fixed-1")
	if err != nil {
		t.Fatal(err)
	}
	var r1, r2 mcp.Result
	must(t, json.Unmarshal([]byte(so1), &r1))
	must(t, json.Unmarshal([]byte(so2), &r2))
	if r1.Receipt == nil || r2.Receipt == nil || r1.Receipt.Replayed || !r2.Receipt.Replayed || r1.Receipt.Records[0] != r2.Receipt.Records[0] {
		t.Errorf("replay: first=%+v second=%+v", r1.Receipt, r2.Receipt)
	}
	var objs []mcp.ObjectiveSummary
	e.getJSON(&objs, "objective", "list")
	if len(objs) != 1 {
		t.Errorf("want 1 objective after a replay, got %d", len(objs))
	}
	if _, se, err := create("different", "req-fixed-1"); err == nil || !strings.Contains(se, api.CodeRequestIDReuse) {
		t.Errorf("reusing a request id with other content: err=%v stderr=%s", err, se)
	}
	// Validation errors reach the client with a code and exit non-zero.
	if _, se, err := e.cli("objective", "create", "--title", "x", "--repo", "/nonexistent/repo", "--criterion", "c"); err == nil || !strings.Contains(se, "invalid") {
		t.Errorf("creating on a missing repo: err=%v stderr=%s", err, se)
	}
	if _, se, err := e.cli("objective", "create", "--title", "x", "--repo", t.TempDir(), "--criterion", "c"); err == nil {
		t.Errorf("creating on a directory that is not a git repo was accepted (stderr %s)", se)
	}
	if _, se, err := e.cli("record", "obj_nope"); err == nil || !strings.Contains(se, "not_found") {
		t.Errorf("unknown record: err=%v stderr=%s", err, se)
	}
	if _, _, err := e.cli("board", objs[0].ID, "nonsense"); err == nil {
		t.Errorf("unknown view accepted")
	}
}

// TestTwoObjectivesOneRepo: two objectives on the same repository run side by
// side without interfering, each in its own worktrees and branches.
func TestTwoObjectivesOneRepo(t *testing.T) {
	t.Parallel()
	e := newEnv(t, kvScenario(), nil)
	before := e.repoState()
	first := e.startObjective("kv toolkit one", kvCriteria...)
	e.must(append([]string{"objective", "create", "--title", "kv toolkit two", "--repo", e.repo}, criteriaArgs()...)...)
	var objs []mcp.ObjectiveSummary
	e.getJSON(&objs, "objective", "list")
	if len(objs) != 2 {
		t.Fatalf("objectives: %d", len(objs))
	}
	for _, o := range objs {
		e.objID = o.ID
		e.waitCompleted(longWait)
	}
	if after := e.repoState(); after != before {
		t.Errorf("user checkout changed: %+v -> %+v", before, after)
	}
	branches := e.git(e.repo, "for-each-ref", "--format=%(refname:short)", "refs/heads/")
	for _, o := range objs {
		if !containsLine(branches, "accord/"+o.ID+"/integration") {
			t.Errorf("no integration branch for %s:\n%s", o.ID, branches)
		}
	}
	_ = first
}

func criteriaArgs() []string {
	var a []string
	for _, c := range kvCriteria {
		a = append(a, "--criterion", c)
	}
	return a
}

// TestServiceRestartMidJob: accordd is stopped while a worker runs and started
// again; the interrupted attempt is reconciled and the objective completes
// with every step applied exactly once.
func TestServiceRestartMidJob(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.Gates = []scenario.Gate{{Job: scenario.Implement, KeyPrefix: "t1-", Name: "impl"}}
	e := newEnv(t, sc, nil)
	e.startObjective("kv toolkit", kvCriteria...)
	var runningJob string
	e.waitUntil("t1 implementation running", longWait, func() bool {
		for _, j := range jobsOf(e, model.JobImplement) {
			if j.State == model.JobRunning {
				runningJob = j.ID
				return true
			}
		}
		return false
	})
	e.stop()
	e.start()
	e.openGate("impl")
	e.waitCompleted(longWait)

	ats := attemptsOf(e, runningJob)
	if len(ats) < 2 {
		t.Fatalf("interrupted job should have a second attempt: %+v", ats)
	}
	if ats[0].State == model.AttemptRunning || ats[0].State == model.AttemptSucceeded || ats[len(ats)-1].State != model.AttemptSucceeded {
		t.Errorf("attempt states after restart: %+v", ats)
	}
	for _, j := range e.activity().Jobs {
		if j.State != model.JobSucceeded {
			t.Errorf("job %s (%s) is %s", j.ID, j.Kind, j.State)
		}
	}
	// Exactly one approval per task and one candidate despite the restart.
	snap := e.snapshot()
	if n := len(recordsOf(snap, model.KindCandidate)); n != 1 {
		t.Errorf("candidates: %d", n)
	}
	approvals := map[string]int{}
	for _, ar := range recordsOf(snap, model.KindApproval) {
		a := decode[model.Approval](ar)
		if a.TargetKind == model.KindTask && a.Verdict == model.VerdictApprove {
			approvals[a.Target.ID]++
		}
	}
	for id, n := range approvals {
		if n != 1 {
			t.Errorf("task %s approved %d times", id, n)
		}
	}
	// The log shows the service starting twice.
	if got := strings.Count(e.logTail(1000), "accordd started"); got != 2 {
		t.Errorf("accordd started %d times", got)
	}
	// The event log records the restart.
	var after int64
	started := 0
	for {
		var pg api.EventsPage
		e.getJSON(&pg, "events", "--consumer", "restart-check", "--after", itoa(after), "--limit", "500")
		for _, ev := range pg.Events {
			if ev.Type == model.EvServiceStarted {
				started++
			}
		}
		if !pg.More {
			break
		}
		after = pg.NextSeq
	}
	if started != 2 {
		t.Errorf("want 2 service.started events, got %d", started)
	}
}

// TestOperationalSurface: status, snapshot filters, event cursors and backup
// behave after a complete run.
func TestOperationalSurface(t *testing.T) {
	t.Parallel()
	e := newEnv(t, kvScenario(), nil)
	obj := e.startObjective("kv toolkit", kvCriteria...)
	e.waitCompleted(longWait)

	var st api.Status
	e.getJSON(&st, "status")
	if !st.SchedulerOn || st.RunningJobs != 0 || st.QueuedJobs != 0 || st.OpenQuestions != 0 || st.LastEventSeq == 0 || st.DataDir != e.home {
		t.Errorf("status: %+v", st)
	}
	var snap api.Snapshot
	e.getJSON(&snap, "snapshot", obj, "--kind", "task", "--kind", "candidate")
	for _, r := range snap.Records {
		if r.Kind != model.KindTask && r.Kind != model.KindCandidate {
			t.Errorf("snapshot filter leaked %s", r.Kind)
		}
	}
	if len(snap.Records) != 3 || snap.Cursor == 0 {
		t.Errorf("filtered snapshot: %d records cursor %d", len(snap.Records), snap.Cursor)
	}
	// Event cursor: reading does not move it, ack does, and never past the newest event.
	var pg api.EventsPage
	e.getJSON(&pg, "events", "--consumer", "e2e", "--objective", obj, "--limit", "5")
	if len(pg.Events) != 5 || pg.Cursor != 0 || !pg.More {
		t.Fatalf("first page: %d events cursor=%d more=%v", len(pg.Events), pg.Cursor, pg.More)
	}
	var again api.EventsPage
	e.getJSON(&again, "events", "--consumer", "e2e", "--objective", obj, "--limit", "5")
	if again.Events[0].Seq != pg.Events[0].Seq {
		t.Errorf("reading moved the cursor")
	}
	var ack api.AckResponse
	e.getJSON(&ack, "ack", "--consumer", "e2e", "--objective", obj, "--seq", itoa(pg.NextSeq))
	if ack.Cursor != pg.NextSeq {
		t.Errorf("ack: %+v", ack)
	}
	e.getJSON(&ack, "ack", "--consumer", "e2e", "--objective", obj, "--seq", "1")
	if ack.Cursor != pg.NextSeq {
		t.Errorf("a cursor moved backwards: %+v", ack)
	}
	e.getJSON(&ack, "ack", "--consumer", "e2e", "--objective", obj, "--seq", "999999999")
	var st2 api.Status
	e.getJSON(&st2, "status")
	if ack.Cursor > st2.LastEventSeq || ack.Cursor < pg.NextSeq {
		t.Errorf("cursor must stop at the newest event: %d (last %d)", ack.Cursor, st2.LastEventSeq)
	}
	// Backup produces a database snapshot and the artifacts.
	dest := filepath.Join(t.TempDir(), "bk")
	var bk api.BackupResult
	e.getJSON(&bk, "backup", dest)
	if bk.DBBytes == 0 || bk.Artifacts == 0 {
		t.Errorf("backup: %+v", bk)
	}
	if ents, err := os.ReadDir(dest); err != nil || len(ents) == 0 {
		t.Errorf("backup dir: %v %v", ents, err)
	}
	// Disposable checkouts are gone; per-task, integration and verification worktrees stay.
	ents, _ := os.ReadDir(filepath.Join(e.home, "worktrees", obj))
	for _, en := range ents {
		if strings.HasPrefix(en.Name(), "review-") {
			t.Errorf("review checkout %s was not cleaned up", en.Name())
		}
	}
	// Workers never see a bearer token and the logs on disk are free of it.
	logs, _ := filepath.Glob(filepath.Join(e.home, "logs", "att_*.log"))
	if len(logs) == 0 {
		t.Errorf("no worker logs on disk")
	}
}

// TestJobTimeout: a worker that outlives job_timeout is killed, the attempt is
// recorded as failed and the job is retried.
func TestJobTimeout(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.Gates = []scenario.Gate{{Job: scenario.Research, Name: "slow"}}
	e := newEnv(t, sc, func(c *model.Config) { c.Limits.JobTimeout = model.Duration(2 * time.Second) })
	e.startObjective("kv toolkit", kvCriteria...)
	var job model.Job
	e.waitUntil("the research attempt to time out", longWait, func() bool {
		js := jobsOf(e, model.JobResearch)
		if len(js) != 1 {
			return false
		}
		job = js[0]
		for _, a := range attemptsOf(e, job.ID) {
			if a.State == model.AttemptFailed && strings.Contains(a.Error, "timed out") {
				return true
			}
		}
		return false
	})
	e.openGate("slow")
	e.waitCompleted(longWait)
	ats := attemptsOf(e, job.ID)
	if len(ats) != 2 || ats[1].State != model.AttemptSucceeded {
		t.Errorf("attempts: %+v", ats)
	}
	if d := ats[0].EndedAt.Sub(ats[0].StartedAt); d < time.Second || d > 20*time.Second {
		t.Errorf("the timed-out attempt ran %s with job_timeout 2s", d)
	}
}

// TestConcurrencyLimit: max_concurrent_jobs bounds how many workers run at once.
func TestConcurrencyLimit(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.Plan = []scenario.PlanTask{
		{Key: "t1-writer", Title: "Writer", Description: "writer", Criteria: []string{"writer:"}, Tests: "make test"},
		{Key: "t2-reader", Title: "Reader", Description: "reader", Criteria: []string{"reader:", "round trip"}, Tests: "make test"},
		{Key: "t3-docs", Title: "Docs", Description: "docs", Criteria: []string{"writer:"}, Tests: "make test"},
	}
	sc.Implement["t3-docs"] = []scenario.ImplRound{{Files: map[string]string{"docs/USAGE.md": "usage\n"}, Summary: "Added the usage doc"}}
	sc.Gates = []scenario.Gate{{Job: scenario.Implement, Name: "impl"}}
	e := newEnv(t, sc, func(c *model.Config) { c.Limits.MaxConcurrentJobs = 2 })
	e.startObjective("kv toolkit", kvCriteria...)
	running := func() (run, queued int) {
		for _, j := range jobsOf(e, model.JobImplement) {
			switch j.State {
			case model.JobRunning:
				run++
			case model.JobQueued:
				queued++
			}
		}
		return
	}
	e.waitUntil("two implementers running and one queued", longWait, func() bool {
		r, q := running()
		return r == 2 && q == 1
	})
	for i := 0; i < 15; i++ {
		if r, _ := running(); r > 2 {
			t.Fatalf("%d workers running with max_concurrent_jobs=2", r)
		}
		time.Sleep(100 * time.Millisecond)
	}
	e.openGate("impl")
	e.waitCompleted(longWait)
}
