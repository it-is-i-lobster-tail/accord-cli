package sched

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/provider"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/worktree"
)

var researchOut = map[string]any{"summary": "s", "brief": map[string]any{"summary": "S", "body": "B", "sources": []any{}}}

// gate is a provider behaviour that blocks until released (or cancelled).
type gate struct {
	release chan struct{}
	started chan string
	once    sync.Once
}

func newGate() *gate { return &gate{release: make(chan struct{}), started: make(chan string, 100)} }

func (g *gate) open() { g.once.Do(func() { close(g.release) }) }

func (g *gate) run(out map[string]any) func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
	return func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
		g.started <- inv.WorkDir
		select {
		case <-g.release:
			return result(inv, out), nil
		case <-ctx.Done():
			return &provider.Result{SessionID: inv.SessionID}, ctx.Err()
		}
	}
}

func (f *fixture) setLimits(fn func(l *model.Limits)) {
	f.rt.mu.Lock()
	fn(&f.rt.cfg.Limits)
	f.rt.mu.Unlock()
}

func TestClaimRespectsGlobalAndProviderLimits(t *testing.T) {
	f := newFixture(t)
	f.setLimits(func(l *model.Limits) { l.MaxConcurrentJobs = 3; l.MaxConcurrentProvider = 2 })
	g := newGate()
	defer g.open()
	for _, p := range f.provs {
		p.set(g.run(researchOut))
	}
	for i := 0; i < 3; i++ {
		f.assignment(fmt.Sprintf("asg_c%d", i), model.PersonaResearcher, f.obj, "claude")
		f.job(fmt.Sprintf("job_c%d", i), model.JobResearch, f.obj, fmt.Sprintf("asg_c%d", i))
	}
	for i := 0; i < 2; i++ {
		f.assignment(fmt.Sprintf("asg_x%d", i), model.PersonaResearcher, f.obj, "codex")
		f.job(fmt.Sprintf("job_x%d", i), model.JobResearch, f.obj, fmt.Sprintf("asg_x%d", i))
	}
	ctx := context.Background()
	n, err := f.s.TickOnce(ctx)
	if err != nil || n != 3 {
		t.Fatalf("first tick claimed %d (%v), want 3", n, err)
	}
	// claude limit 2 reached, global 3 reached: the remaining claude job
	// and the second codex job wait.
	if got := f.getJob("job_c2").State; got != model.JobQueued {
		t.Errorf("third claude job %s, want queued", got)
	}
	if got := f.getJob("job_x0").State; got != model.JobRunning {
		t.Errorf("codex job %s, want running", got)
	}
	if n, _ := f.s.TickOnce(ctx); n != 0 {
		t.Errorf("second tick claimed %d while at the limit", n)
	}
	if f.s.Running() != 3 {
		t.Errorf("running = %d", f.s.Running())
	}
	g.open()
	f.s.Wait()
	if n := f.tick(); n != 2 {
		t.Errorf("after release claimed %d, want 2", n)
	}
}

func TestClaimRespectsObjectiveStateAndWorkspace(t *testing.T) {
	for _, st := range []struct {
		state string
		want  int
	}{
		{model.ObjActive, 1}, {model.ObjWaitingInput, 1}, {model.ObjPaused, 0}, {model.ObjBlocked, 0},
		{model.ObjFailed, 0}, {model.ObjCompleted, 0}, {model.ObjCancelled, 0},
	} {
		t.Run(st.state, func(t *testing.T) {
			f := newFixture(t)
			f.provs["claude"].set(returns(researchOut))
			f.update(f.obj, st.state, nil)
			f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
			f.job("job_r", model.JobResearch, f.obj, "asg_r")
			if n := f.tick(); n != st.want {
				t.Errorf("claimed %d, want %d", n, st.want)
			}
		})
	}

	t.Run("same task worktree", func(t *testing.T) {
		f := newFixture(t)
		g := newGate()
		defer g.open()
		f.provs["claude"].set(g.run(map[string]any{"summary": "s", "blocker": "x"}))
		f.record(model.KindTask, "task_1", "t1", model.TaskImplementing, model.Task{Title: "T"})
		f.assignment("asg_i", model.PersonaImplementer, "task_1", "claude")
		f.job("job_i1", model.JobImplement, "task_1", "asg_i")
		f.job("job_i2", model.JobImplement, "task_1", "asg_i")
		n, _ := f.s.TickOnce(context.Background())
		if n != 1 {
			t.Fatalf("claimed %d jobs for one task worktree", n)
		}
		if n, _ := f.s.TickOnce(context.Background()); n != 0 {
			t.Fatalf("claimed a second job for a busy worktree")
		}
		g.open()
		f.s.Wait()
	})
}

func TestBudgetExhaustedIsReportedNotClaimed(t *testing.T) {
	f := newFixture(t)
	f.setLimits(func(l *model.Limits) { l.MaxObjectiveAttempts = 1 })
	f.provs["claude"].set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
		return nil, provider.ErrTimeout
	})
	f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
	f.job("job_r", model.JobResearch, f.obj, "asg_r")
	if n := f.tick(); n != 1 {
		t.Fatalf("claimed %d", n)
	}
	if f.getJob("job_r").State != model.JobQueued {
		t.Fatal("job not re-queued after the timeout")
	}
	for i := 0; i < 2; i++ {
		if n := f.tick(); n != 0 {
			t.Fatalf("claimed %d beyond the attempt budget", n)
		}
	}
	if len(f.rt.budget) != 1 || !strings.Contains(f.rt.budget[0], "obj_1: attempt budget exhausted") {
		t.Errorf("budget reports = %v", f.rt.budget)
	}

	t.Run("cost", func(t *testing.T) {
		f := newFixture(t)
		f.setLimits(func(l *model.Limits) { l.MaxObjectiveCostUSD = 0.005 })
		f.provs["claude"].set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
			return &provider.Result{SessionID: inv.SessionID, CostUSD: 0.01}, &provider.ExitError{Code: 1}
		})
		f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
		f.job("job_r", model.JobResearch, f.obj, "asg_r")
		f.tick()
		if n := f.tick(); n != 0 {
			t.Fatal("claimed beyond the cost budget")
		}
		if len(f.rt.budget) != 1 || !strings.Contains(f.rt.budget[0], "cost budget") {
			t.Errorf("budget reports = %v", f.rt.budget)
		}
	})
}

func TestImplementNoChangesIsRetry(t *testing.T) {
	f := newFixture(t)
	f.record(model.KindTask, "task_1", "t1", model.TaskImplementing, model.Task{Title: "T"})
	f.assignment("asg_i", model.PersonaImplementer, "task_1", "claude")
	f.job("job_i", model.JobImplement, "task_1", "asg_i")
	f.provs["claude"].set(returns(map[string]any{"summary": "did nothing"}))
	f.tick()
	fin := f.rt.lastFinish(t)
	if fin.Kind != OutcomeRetry || !strings.Contains(fin.Error, "no changes produced") {
		t.Fatalf("finish = %+v", fin)
	}
	if len(f.rt.reports) != 0 {
		t.Fatal("a report was submitted")
	}
	// A blocker is reported even without changes.
	f.provs["claude"].set(returns(map[string]any{"summary": "stuck", "blocker": "need a decision"}))
	f.tick()
	req := f.rt.lastReport(t)
	if ops(req)[0] != api.OpTaskBlock || changeData[api.Reason](t, req.Changes[0]).Reason != "need a decision" {
		t.Fatalf("report = %+v", req)
	}
}

func TestIntegrateMergesInDependencyOrder(t *testing.T) {
	f := newFixture(t)
	c1 := f.commitOnBranch("t1", "one.txt", "1\n", "")
	c2 := f.commitOnBranch("t2", "two.txt", "2\n", c1) // t2 builds on t1
	c3 := f.commitOnBranch("t3", "three.txt", "3\n", "")
	// Created in reverse dependency order: task_2 (deps task_1) first.
	f.record(model.KindTask, "task_2", "k2", model.TaskApproved, model.Task{Title: "T2", Deps: []string{"task_1"}, CandidateCommit: c2})
	f.record(model.KindTask, "task_3", "k3", model.TaskApproved, model.Task{Title: "T3", CandidateCommit: c3})
	f.record(model.KindTask, "task_1", "k1", model.TaskApproved, model.Task{Title: "T1", CandidateCommit: c1})
	f.record(model.KindTask, "task_x", "kx", model.TaskCancelled, model.Task{Title: "X", CandidateCommit: "0000"})
	f.assignment("asg_int", model.PersonaIntegrator, f.obj, "claude")
	f.job("job_int", model.JobIntegrate, f.obj, "asg_int")
	out := map[string]any{"summary": "ok", "build_command": "make", "build_result": "pass", "environment": "mac"}
	f.provs["claude"].set(returns(out))
	f.tick()
	if fin := f.rt.lastFinish(t); fin.Kind != OutcomeSucceeded {
		t.Fatalf("finish = %+v", fin)
	}
	cr := changeData[api.CandidateRecord](t, f.rt.lastReport(t).Changes[0])
	var order []string
	for _, tc := range cr.Tasks {
		order = append(order, tc.TaskID)
	}
	if strings.Join(order, ",") != "task_1,task_2,task_3" {
		t.Errorf("merge order %v", order)
	}
	dir := filepath.Join(f.dataDir, "worktrees", "obj_1", "integration")
	msgs := git(t, dir, "log", "--first-parent", "--format=%s", f.base+"..HEAD")
	want := "accord: merge " + c3 + "\naccord: merge " + c2 + "\naccord: merge " + c1
	if msgs != want {
		t.Errorf("first-parent history:\n%s\nwant:\n%s", msgs, want)
	}
	inv := f.provs["claude"].lastCall(t)
	if !strings.Contains(inv.Prompt, "No conflicts.") {
		t.Error("integrator prompt lacks merge status")
	}

	t.Run("missing task commit", func(t *testing.T) {
		f.provs["claude"].set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
			git(t, inv.WorkDir, "reset", "-q", "--hard", c1) // drops task_2 and task_3
			return result(inv, out), nil
		})
		f.write(func(tx *store.Tx) error {
			_, err := tx.InsertJob(model.Job{ID: "job_int2", ObjectiveID: f.obj, Kind: model.JobIntegrate, SubjectID: f.obj,
				DedupeKey: "int2", AssignmentID: "asg_int", State: model.JobQueued, MaxAttempts: 3})
			return err
		})
		n := len(f.rt.reports)
		f.tick()
		fin := f.rt.lastFinish(t)
		if fin.Kind != OutcomeRetry || !strings.Contains(fin.Error, "does not contain approved task commits") ||
			!strings.Contains(fin.Error, "task_2@"+c2) {
			t.Fatalf("finish = %+v", fin)
		}
		if len(f.rt.reports) != n {
			t.Fatal("report submitted for an incomplete integration")
		}
	})

	t.Run("conflict left to integrator", func(t *testing.T) {
		g := newFixture(t)
		a := g.commitOnBranch("ca", "a.txt", "A\n", "")
		b := g.commitOnBranch("cb", "a.txt", "B\n", "")
		g.record(model.KindTask, "task_a", "ka", model.TaskApproved, model.Task{Title: "A", CandidateCommit: a})
		g.record(model.KindTask, "task_b", "kb", model.TaskApproved, model.Task{Title: "B", CandidateCommit: b})
		g.assignment("asg_int", model.PersonaIntegrator, g.obj, "claude")
		g.job("job_int", model.JobIntegrate, g.obj, "asg_int")
		g.provs["claude"].set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
			if !strings.Contains(inv.Prompt, "CONFLICT: task task_b commit "+b) {
				t.Errorf("prompt lacks the conflict:\n%s", inv.Prompt)
			}
			// Resolve: merge b keeping both.
			tryCmd(inv.WorkDir, "git", "-c", "user.name=I", "-c", "user.email=i@x", "merge", "--no-edit", b) // conflicts
			writeFile(t, filepath.Join(inv.WorkDir, "a.txt"), "A\nB\n")
			return result(inv, out), nil
		})
		g.tick()
		if fin := g.rt.lastFinish(t); fin.Kind != OutcomeSucceeded {
			t.Fatalf("finish = %+v", fin)
		}
	})
}

// tryCmd runs a command and ignores failure (used where a failure is expected).
func tryCmd(dir string, name string, args ...string) string {
	cmd := exec.Command(name, args...)
	cmd.Dir = dir
	out, _ := cmd.CombinedOutput()
	return string(out)
}

func TestVerifyRunsEnvironmentSetup(t *testing.T) {
	f := newFixture(t)
	b := seedBoard(f)
	f.rt.cfg.VerificationEnvs["staging"] = model.VerificationEnv{
		Description: "STAGING-ENV", Setup: []string{"echo prepared > setup.txt", "test -f a1.txt"}, Env: map[string]string{"ACCORD_TEST_ENV": "1"},
	}
	obj := decode[model.Objective](f.getRecord(f.obj))
	obj.Overrides = &model.ConfigOverrides{VerificationEnv: "staging"}
	f.update(f.obj, "", obj)
	f.job("job_v", model.JobVerify, "cand_1", "asg_test")
	f.provs["codex"].set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
		if _, err := os.Stat(filepath.Join(inv.WorkDir, "setup.txt")); err != nil {
			t.Error("setup did not run in the verify worktree before launch")
		}
		if inv.Env["ACCORD_TEST_ENV"] != "1" {
			t.Errorf("env not passed: %v", inv.Env)
		}
		return result(inv, map[string]any{"summary": "v", "evidence": []any{
			map[string]any{"criterion_id": "crit_a", "environment": "", "procedure": "p", "result": "fail", "details": "d"},
		}}), nil
	})
	f.tick()
	if fin := f.rt.lastFinish(t); fin.Kind != OutcomeSucceeded {
		t.Fatalf("finish = %+v", fin)
	}
	inv := f.provs["codex"].lastCall(t)
	if !strings.Contains(inv.Prompt, "STAGING-ENV") {
		t.Error("prompt lacks the environment description")
	}
	if e := changeData[api.EvidenceRecord](t, f.rt.lastReport(t).Changes[0]); e.Environment != "staging" {
		t.Errorf("evidence env %q", e.Environment)
	}
	_ = b

	t.Run("setup failure", func(t *testing.T) {
		f.rt.cfg.VerificationEnvs["staging"] = model.VerificationEnv{Setup: []string{"echo broken-setup; exit 3"}}
		calls := len(f.provs["codex"].invocations())
		f.job("job_v2", model.JobVerify, "cand_1", "asg_test")
		f.tick()
		fin := f.rt.lastFinish(t)
		if fin.Kind != OutcomeRetry || !strings.Contains(fin.Error, "broken-setup") {
			t.Fatalf("finish = %+v", fin)
		}
		if len(f.provs["codex"].invocations()) != calls {
			t.Fatal("provider launched despite failed setup")
		}
	})
}

func TestTesterPromptHasNoReviewJudgement(t *testing.T) {
	f := newFixture(t)
	seedBoard(f)
	f.job("job_v", model.JobVerify, "cand_1", "asg_test")
	f.provs["codex"].set(returns(map[string]any{"summary": "v", "evidence": []any{
		map[string]any{"criterion_id": "crit_b", "environment": "x", "procedure": "p", "result": "pass", "details": ""},
	}}))
	f.tick()
	inv := f.provs["codex"].lastCall(t)
	all := inv.Prompt + inv.SystemPrompt
	for _, banned := range []string{"REVIEW-VERDICT-XYZ", "REVIEW-CONDITION-XYZ", "IMPL-SUMMARY", "INTEGRATOR-NOTES-XYZ", "Task A", "task_a", "approve"} {
		if strings.Contains(inv.Prompt, banned) {
			t.Errorf("tester prompt contains %q", banned)
		}
	}
	for _, want := range []string{"crit_a", "crit_b", "prints hello", "cand_1"} {
		if !strings.Contains(all, want) {
			t.Errorf("tester prompt lacks %q", want)
		}
	}
}

func TestInvalidOutputRetriesWithFeedback(t *testing.T) {
	f := newFixture(t)
	seedBoard(f)
	f.job("job_c", model.JobChallenge, "base_2", "asg_chal")
	f.provs["codex"].set(returns(map[string]any{"summary": "hmm", "verdict": "maybe"}))
	f.tick()
	fin := f.rt.lastFinish(t)
	if fin.Kind != OutcomeRetry || !strings.Contains(fin.Error, `unknown verdict "maybe"`) {
		t.Fatalf("finish = %+v", fin)
	}
	f.provs["codex"].set(returns(map[string]any{"summary": "ok", "verdict": "challenge", "rationale": "r", "conditions": []string{"c"}}))
	f.tick()
	if fin := f.rt.lastFinish(t); fin.Kind != OutcomeSucceeded {
		t.Fatalf("second finish = %+v", fin)
	}
	inv := f.provs["codex"].lastCall(t)
	if !strings.Contains(inv.Prompt, "Your previous output was invalid because") || !strings.Contains(inv.Prompt, `unknown verdict "maybe"`) {
		t.Errorf("retry prompt lacks feedback:\n%s", inv.Prompt)
	}
	as := f.attempts("job_c")
	if len(as) != 2 || as[0].RequestID == as[1].RequestID {
		t.Errorf("attempts = %+v", as)
	}
	if f.rt.lastReport(t).RequestID != as[1].RequestID {
		t.Error("report does not use the second attempt's request ID")
	}

	t.Run("no JSON", func(t *testing.T) {
		f.job("job_c2", model.JobChallenge, "base_2", "asg_chal")
		f.provs["codex"].set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
			return &provider.Result{SessionID: inv.SessionID, Final: "I approve."}, nil
		})
		f.tick()
		if fin := f.rt.lastFinish(t); fin.Kind != OutcomeRetry || !strings.Contains(fin.Error, invalidOutputPrefix) {
			t.Fatalf("finish = %+v", fin)
		}
	})
}

func TestApproveWithBlockingFindingIsDowngraded(t *testing.T) {
	f := newFixture(t)
	seedBoard(f)
	f.job("job_r", model.JobReview, "task_c", "asg_rev")
	f.provs["codex"].set(returns(map[string]any{"summary": "lgtm", "verdict": "approve", "rationale": "fine",
		"findings": []any{map[string]any{"title": "tests fail", "detail": "d", "route": "code", "severity": "blocking"}}}))
	f.tick()
	req := f.rt.lastReport(t)
	a := changeData[api.ApprovalSubmit](t, req.Changes[0])
	if a.Verdict != model.VerdictChallenge || !strings.Contains(a.Rationale, "downgraded") {
		t.Errorf("approval = %+v", a)
	}
	if fo := changeData[api.FindingOpen](t, req.Changes[1]); fo.TaskID != "task_c" {
		t.Errorf("finding task = %q", fo.TaskID)
	}
}

func TestReportErrorsMapToOutcomes(t *testing.T) {
	for _, tc := range []struct {
		err      error
		kind     OutcomeKind
		wantCode string
	}{
		{api.Errorf(api.CodeConflict, "stale"), OutcomeRejected, api.CodeConflict},
		{api.Errorf(api.CodeGate, "phase"), OutcomeRejected, api.CodeGate},
		{api.Errorf(api.CodeForbidden, "no"), OutcomeRejected, api.CodeForbidden},
		{api.Errorf(api.CodeInvalid, "bad"), OutcomeRejected, api.CodeInvalid},
		{errors.New("socket closed"), OutcomeRetry, ""},
	} {
		t.Run(tc.err.Error(), func(t *testing.T) {
			f := newFixture(t)
			f.rt.reportErr = func(api.ReportRequest) error { return tc.err }
			f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
			f.job("job_r", model.JobResearch, f.obj, "asg_r")
			f.provs["claude"].set(returns(researchOut))
			f.tick()
			fin := f.rt.lastFinish(t)
			if fin.Kind != tc.kind || fin.ErrorCode != tc.wantCode {
				t.Fatalf("finish = %+v", fin)
			}
		})
	}
}

func TestProviderErrorsMapToOutcomes(t *testing.T) {
	for _, tc := range []struct {
		name string
		err  error
		kind OutcomeKind
	}{
		{"timeout", fmt.Errorf("%w after 1m", provider.ErrTimeout), OutcomeRetry},
		{"exit", &provider.ExitError{Code: 2, Stderr: "boom"}, OutcomeRetry},
		{"nofinal", provider.ErrNoFinal, OutcomeRetry},
		{"binary", fmt.Errorf("%w: claude", provider.ErrBinaryMissing), OutcomeFailed},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newFixture(t)
			f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
			f.job("job_r", model.JobResearch, f.obj, "asg_r")
			f.provs["claude"].set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
				return &provider.Result{SessionID: "sess-from-cli", CostUSD: 0.5}, tc.err
			})
			f.tick()
			fin := f.rt.lastFinish(t)
			if fin.Kind != tc.kind || fin.SessionID != "sess-from-cli" || fin.CostUSD != 0.5 || fin.Log == nil {
				t.Fatalf("finish = %+v", fin)
			}
		})
	}
}

func TestResumeFailureFallsBackToFreshSession(t *testing.T) {
	f := newFixture(t)
	f.assignment("asg_r", model.PersonaResearcher, f.obj, "codex")
	f.write(func(tx *store.Tx) error {
		a, _ := tx.GetAssignment("asg_r")
		a.SessionID = "old-session"
		return tx.UpdateAssignment(a)
	})
	f.job("job_r", model.JobResearch, f.obj, "asg_r")
	f.provs["codex"].set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
		if inv.Resume {
			return &provider.Result{SessionID: inv.SessionID}, &provider.ExitError{Code: 1, Message: "no such session"}
		}
		r := result(inv, researchOut)
		r.SessionID = "codex-thread-1"
		return r, nil
	})
	f.tick()
	calls := f.provs["codex"].invocations()
	if len(calls) != 2 || !calls[0].Resume || calls[0].SessionID != "old-session" || calls[1].Resume || calls[1].SessionID == "old-session" {
		t.Fatalf("calls = %+v", calls)
	}
	if fin := f.rt.lastFinish(t); fin.Kind != OutcomeSucceeded || fin.SessionID != "codex-thread-1" {
		t.Fatalf("finish = %+v", fin)
	}
}

func TestHeartbeatRenewsLease(t *testing.T) {
	f := newFixture(t, func(o *Options) { o.Now = time.Now })
	f.setLimits(func(l *model.Limits) { l.LeaseDuration = model.Duration(300 * time.Millisecond) })
	g := newGate()
	defer g.open()
	f.provs["claude"].set(g.run(researchOut))
	f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
	f.job("job_r", model.JobResearch, f.obj, "asg_r")
	if n, _ := f.s.TickOnce(context.Background()); n != 1 {
		t.Fatal("not claimed")
	}
	<-g.started
	first := f.attempts("job_r")[0].LeaseExpiresAt
	time.Sleep(450 * time.Millisecond) // past the original lease
	a := f.attempts("job_r")[0]
	if !a.LeaseExpiresAt.After(first) || a.State != model.AttemptRunning {
		t.Fatalf("lease not renewed: %v -> %v (%s)", first, a.LeaseExpiresAt, a.State)
	}
	// A tick must not treat our live attempt as expired.
	if _, err := f.s.TickOnce(context.Background()); err != nil {
		t.Fatal(err)
	}
	if len(f.events(model.EvAttemptUncertain)) != 0 {
		t.Fatal("live attempt marked uncertain")
	}
	g.open()
	f.s.Wait()
	if fin := f.rt.lastFinish(t); fin.Kind != OutcomeSucceeded {
		t.Fatalf("finish = %+v", fin)
	}
}

func TestLeaseLostCancelsExecutor(t *testing.T) {
	f := newFixture(t, func(o *Options) { o.Now = time.Now })
	f.setLimits(func(l *model.Limits) { l.LeaseDuration = model.Duration(150 * time.Millisecond) })
	cancelled := make(chan struct{})
	started := make(chan struct{})
	f.provs["claude"].set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
		close(started)
		<-ctx.Done()
		close(cancelled)
		return &provider.Result{SessionID: inv.SessionID}, ctx.Err()
	})
	f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
	f.job("job_r", model.JobResearch, f.obj, "asg_r")
	f.s.TickOnce(context.Background())
	<-started
	// Another instance takes the attempt over.
	f.write(func(tx *store.Tx) error {
		a := f.attemptsTx(tx, "job_r")[0]
		a.Owner = "inst_other"
		return tx.UpdateAttempt(a)
	})
	select {
	case <-cancelled:
	case <-time.After(5 * time.Second):
		t.Fatal("executor not cancelled after losing its lease")
	}
	f.s.Wait()
	if len(f.rt.finished()) != 0 {
		t.Fatalf("FinishAttempt called after the lease was lost: %+v", f.rt.finished())
	}
}

func (f *fixture) attemptsTx(tx *store.Tx, job string) []model.Attempt {
	as, err := tx.ListAttemptsByJob(job)
	if err != nil {
		f.t.Fatal(err)
	}
	return as
}

func TestShutdownLeavesAttemptRunning(t *testing.T) {
	f := newFixture(t)
	g := newGate()
	defer g.open()
	f.provs["claude"].set(g.run(researchOut))
	f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
	f.job("job_r", model.JobResearch, f.obj, "asg_r")
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error)
	go func() { done <- f.s.Run(ctx) }()
	<-g.started
	cancel()
	select {
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Run did not return")
	}
	if f.s.Running() != 0 {
		t.Fatal("executors still running after Run returned")
	}
	a := f.attempts("job_r")[0]
	if a.State != model.AttemptRunning || len(f.rt.finished()) != 0 {
		t.Fatalf("attempt %s, finishes %v", a.State, f.rt.finished())
	}
	if f.getJob("job_r").State != model.JobRunning {
		t.Fatal("job not left running")
	}
}

func TestSleepGapExtendsLeases(t *testing.T) {
	f := newFixture(t)
	g := newGate()
	defer g.open()
	f.provs["claude"].set(g.run(researchOut))
	f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
	f.job("job_r", model.JobResearch, f.obj, "asg_r")
	f.s.TickOnce(context.Background())
	<-g.started
	before := f.attempts("job_r")[0].LeaseExpiresAt
	f.clock.Add(10 * time.Minute) // the machine slept
	if _, err := f.s.TickOnce(context.Background()); err != nil {
		t.Fatal(err)
	}
	a := f.attempts("job_r")[0]
	if d := a.LeaseExpiresAt.Sub(before); d < 10*time.Minute {
		t.Fatalf("lease extended by %v", d)
	}
	evs := f.events(model.EvServiceResumed)
	if len(evs) != 1 || !strings.Contains(string(evs[0].Payload), `"gap":"10m`) {
		t.Fatalf("service.resumed events = %+v", evs)
	}
	if a.State != model.AttemptRunning || len(f.events(model.EvAttemptUncertain)) != 0 {
		t.Fatal("sleep treated as lease expiry")
	}
	// A small gap is not a sleep.
	f.clock.Add(time.Second)
	f.s.TickOnce(context.Background())
	if len(f.events(model.EvServiceResumed)) != 1 {
		t.Fatal("short gap treated as sleep")
	}
	g.open()
	f.s.Wait()
}

// crashedAttempt seeds a job that was running under a dead instance.
func (f *fixture) crashedAttempt(jobID string, kind model.JobKind, subject, asg, session string) model.Attempt {
	f.t.Helper()
	f.job(jobID, kind, subject, asg)
	id := attemptID(jobID, 1)
	a := model.Attempt{ID: id, JobID: jobID, N: 1, State: model.AttemptRunning, Owner: "inst_dead", SessionID: session,
		RequestID: requestIDFor(id), LeaseExpiresAt: f.clock.Now().Add(time.Hour)}
	f.write(func(tx *store.Tx) error {
		j, _ := tx.GetJob(jobID)
		j.State, j.Attempts = model.JobRunning, 1
		if err := tx.UpdateJob(j); err != nil {
			return err
		}
		return tx.CreateAttempt(a)
	})
	return a
}

func TestRecoveryWithReceiptSucceeds(t *testing.T) {
	f := newFixture(t)
	f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
	a := f.crashedAttempt("job_r", model.JobResearch, f.obj, "asg_r", "sess-1")
	f.write(func(tx *store.Tx) error { return tx.PutReceipt(a.RequestID, "researcher:asg_r", "h", []byte(`{}`)) })
	if err := f.s.Recover(context.Background()); err != nil {
		t.Fatal(err)
	}
	fin := f.rt.lastFinish(t)
	if fin.Kind != OutcomeSucceeded || fin.AttemptID != a.ID {
		t.Fatalf("finish = %+v", fin)
	}
	if len(f.events(model.EvAttemptUncertain)) != 1 {
		t.Error("no attempt.uncertain event")
	}
	rec := f.events(model.EvAttemptReconciled)
	if len(rec) != 1 || !strings.Contains(string(rec[0].Payload), `"decision":"succeeded"`) {
		t.Errorf("reconciled events = %+v", rec)
	}
	if len(f.provs["claude"].invocations()) != 0 {
		t.Error("recovery launched a worker")
	}
}

func TestRecoveryWithoutReceiptKeepsCommitsAndResumes(t *testing.T) {
	f := newFixture(t)
	f.record(model.KindTask, "task_1", "t1", model.TaskImplementing, model.Task{Title: "T1"})
	f.assignment("asg_i", model.PersonaImplementer, "task_1", "claude")
	// The dead instance had prepared the worktree and the worker committed.
	repo, _ := worktree.Open(f.repo)
	dir := f.s.taskDir(f.obj, "task_1")
	if err := repo.EnsureTask(dir, "accord/obj_1/task_1", f.base); err != nil {
		t.Fatal(err)
	}
	if err := f.s.writeTaskBase(f.obj, "task_1", f.base); err != nil {
		t.Fatal(err)
	}
	writeFile(t, filepath.Join(dir, "work.txt"), "done before the crash\n")
	git(t, dir, "add", "-A")
	git(t, dir, "commit", "-q", "-m", "worker commit")
	workerCommit := git(t, dir, "rev-parse", "HEAD")
	a := f.crashedAttempt("job_i", model.JobImplement, "task_1", "asg_i", "sess-crashed")

	if err := f.s.Recover(context.Background()); err != nil {
		t.Fatal(err)
	}
	fin := f.rt.lastFinish(t)
	wantErr := "worktree HEAD moved from " + f.base + " to " + workerCommit + "; commits kept, session will resume"
	if fin.Kind != OutcomeAbandoned || !strings.Contains(fin.Error, wantErr) || fin.SessionID != "sess-crashed" {
		t.Fatalf("finish = %+v", fin)
	}
	if git(t, dir, "rev-parse", "HEAD") != workerCommit {
		t.Fatal("recovery discarded worktree commits")
	}
	rec := f.events(model.EvAttemptReconciled)
	if len(rec) != 1 || !strings.Contains(string(rec[0].Payload), "abandoned") {
		t.Fatalf("reconciled = %+v", rec)
	}
	if as := f.attempts("job_i"); as[0].State != model.AttemptAbandoned || as[0].ID != a.ID {
		t.Fatalf("attempt = %+v", as[0])
	}

	// The retry resumes the same session in the same worktree, and submits
	// the commit made before the crash even though the worker adds nothing.
	f.provs["claude"].set(returns(map[string]any{"summary": "already done"}))
	if n := f.tick(); n != 1 {
		t.Fatalf("retry not claimed (%d)", n)
	}
	inv := f.provs["claude"].lastCall(t)
	if !inv.Resume || inv.SessionID != "sess-crashed" || inv.WorkDir != dir {
		t.Fatalf("retry invocation resume=%v session=%q dir=%q", inv.Resume, inv.SessionID, inv.WorkDir)
	}
	if !strings.Contains(inv.Prompt, "commits kept") {
		t.Error("retry prompt does not mention the previous attempt's outcome")
	}
	sub := changeData[api.TaskSubmit](t, f.rt.lastReport(t).Changes[0])
	if sub.CandidateCommit != workerCommit {
		t.Fatalf("submitted %s, want %s", sub.CandidateCommit, workerCommit)
	}
}

func TestExpiredLeaseOfOtherInstanceReconciledOnTick(t *testing.T) {
	f := newFixture(t)
	f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
	f.crashedAttempt("job_r", model.JobResearch, f.obj, "asg_r", "")
	f.provs["claude"].set(returns(researchOut))
	// Lease still valid: a tick leaves it alone.
	f.s.TickOnce(context.Background())
	f.s.Wait()
	if len(f.rt.finished()) != 0 {
		t.Fatal("reconciled an attempt with a live lease")
	}
	f.clock.Add(2 * time.Hour)
	f.s.lastTick = time.Time{} // not a sleep: the other instance's lease simply expired
	f.tick()
	fins := f.rt.finished()
	if len(fins) < 1 || fins[0].Kind != OutcomeAbandoned {
		t.Fatalf("finishes = %+v", fins)
	}
	// Reconciled before the retry ran.
	if len(fins) != 2 || fins[1].Kind != OutcomeSucceeded {
		t.Fatalf("retry after reconciliation: %+v", fins)
	}
}

func TestTokenNeverStored(t *testing.T) {
	f := newFixture(t)
	f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
	f.job("job_r", model.JobResearch, f.obj, "asg_r")
	var logPath string
	f.provs["claude"].set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
		tok := f.rt.token("asg_r")
		if tok == "" {
			t.Fatal("credential not issued before launch")
		}
		logPath = inv.LogPath
		if err := os.WriteFile(inv.LogPath, []byte("leaked "+tok+" in output\n"), 0o600); err != nil {
			t.Fatal(err)
		}
		return &provider.Result{SessionID: inv.SessionID}, &provider.ExitError{Code: 1, Message: "error mentioning " + tok}
	})
	f.tick()
	tok := f.rt.token("asg_r")
	fin := f.rt.lastFinish(t)
	if strings.Contains(fin.Error, tok) || !strings.Contains(fin.Error, "[REDACTED]") {
		t.Errorf("error not redacted: %q", fin.Error)
	}
	art, err := f.db.Artifacts.Get(fin.Log.SHA256)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(art), tok) || !strings.Contains(string(art), "[REDACTED]") {
		t.Errorf("artifact not redacted: %q", art)
	}
	disk, _ := os.ReadFile(logPath)
	if strings.Contains(string(disk), tok) {
		t.Error("on-disk log not redacted")
	}
}

func TestLogCappedHeadAndTail(t *testing.T) {
	f := newFixture(t)
	f.assignment("asg_r", model.PersonaResearcher, f.obj, "claude")
	f.job("job_r", model.JobResearch, f.obj, "asg_r")
	f.provs["claude"].set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
		big := "HEAD-MARK" + strings.Repeat("x", maxLogBytes) + "TAIL-MARK"
		os.WriteFile(inv.LogPath, []byte(big), 0o600)
		return result(inv, researchOut), nil
	})
	f.tick()
	fin := f.rt.lastFinish(t)
	art, _ := f.db.Artifacts.Get(fin.Log.SHA256)
	if len(art) > maxLogBytes+200 || !strings.HasPrefix(string(art), "HEAD-MARK") || !strings.HasSuffix(string(art), "TAIL-MARK") ||
		!strings.Contains(string(art), "bytes omitted") {
		t.Errorf("log of %d bytes not capped with head and tail", len(art))
	}
}

func TestStaleSubjectIsRejected(t *testing.T) {
	f := newFixture(t)
	seedBoard(f)
	f.update("base_2", model.BaselineSuperseded, nil)
	f.job("job_c", model.JobChallenge, "base_2", "asg_chal")
	f.tick()
	fin := f.rt.lastFinish(t)
	if fin.Kind != OutcomeRejected || fin.ErrorCode != api.CodeGate {
		t.Fatalf("finish = %+v", fin)
	}
	if len(f.provs["codex"].invocations()) != 0 {
		t.Fatal("worker launched for a stale job")
	}
}

func TestPlanValidation(t *testing.T) {
	f := newFixture(t)
	seedBoard(f)
	f.job("job_p", model.JobPlan, f.obj, "asg_plan")
	f.provs["claude"].set(returns(map[string]any{"summary": "p", "tasks": []any{
		map[string]any{"key": "t1", "title": "T1", "criteria": []string{"crit_a", "crit_zzz"}, "deps": []string{"t9"}},
	}}))
	f.tick()
	fin := f.rt.lastFinish(t)
	for _, want := range []string{`unknown or inactive criterion "crit_zzz"`, `unknown task key "t9"`, "crit_b is not covered"} {
		if !strings.Contains(fin.Error, want) {
			t.Errorf("error %q lacks %q", fin.Error, want)
		}
	}
}

// assertStrictSchema checks every object level lists all properties as
// required and forbids additional properties (strict structured output).
func assertStrictSchema(t *testing.T, raw json.RawMessage) {
	t.Helper()
	var v any
	if err := json.Unmarshal(raw, &v); err != nil {
		t.Fatal(err)
	}
	var walk func(path string, v any)
	walk = func(path string, v any) {
		m, ok := v.(map[string]any)
		if !ok {
			return
		}
		if m["type"] == "object" {
			props, _ := m["properties"].(map[string]any)
			req, _ := m["required"].([]any)
			if m["additionalProperties"] != false || len(req) != len(props) {
				t.Errorf("%s: not strict (%d props, %d required)", path, len(props), len(req))
			}
			for k, p := range props {
				walk(path+"."+k, p)
			}
		}
		if items, ok := m["items"]; ok {
			walk(path+"[]", items)
		}
	}
	walk("$", v)
}
