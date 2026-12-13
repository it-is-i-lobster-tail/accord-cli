package coord

import (
	"strings"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/sched"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// ---------------------------------------------------------------- questions

func TestAgentQuestionBlocksTask(t *testing.T) {
	h := newHarness(t)
	h.planFn = func(h *harness) []api.PlanTask {
		ids := h.critIDs()
		return []api.PlanTask{
			{Key: "a", Title: "A", Criteria: ids[:1], Tests: "t"},
			{Key: "b", Title: "B", Criteria: ids[1:], Tests: "t"},
		}
	}
	asked := false
	h.on[model.JobImplement] = func(h *harness, j model.Job) []api.Change {
		if tk := h.rec(j.SubjectID); tk.Key == "a" && !asked {
			asked = true
			return []api.Change{ch(api.OpQuestionAsk, api.QuestionAsk{Title: "Quote all fields?", Context: "RFC 4180 is ambiguous",
				Options:        []model.Option{{Key: "yes", Label: "Quote all"}, {Key: "no", Label: "Minimal quoting"}},
				Recommendation: "no", Blocks: []string{j.SubjectID}})}
		}
		return defaultBehavior[model.JobImplement](h, j)
	}
	h.create()
	h.runAll()
	qs := h.openQuestions()
	if len(qs) != 1 {
		t.Fatalf("questions %d", len(qs))
	}
	taskA := qs[0].Data.Blocks[0]
	b := h.board()
	for _, tk := range b.Tasks() {
		want := model.TaskApproved
		if tk.Rec.ID == taskA {
			want = model.TaskImplementing
		}
		if tk.Rec.State != want {
			t.Fatalf("task %s (%s) is %s, want %s", tk.Rec.ID, tk.Rec.Key, tk.Rec.State, want)
		}
	}
	if st, _ := h.objState(); st != model.ObjWaitingInput {
		t.Fatalf("state %s (only the user can unblock)", st)
	}
	h.answer(qs[0].Rec.ID, model.Answer{OptionKey: "no", Text: "minimal is fine"})
	q := h.queued()
	if len(q) != 1 || q[0].Kind != model.JobImplement || q[0].SubjectID != taskA || !strings.HasSuffix(q[0].DedupeKey, ":a1") {
		t.Fatalf("after answer queued %+v", q)
	}
	if ans, _ := jobInput(q[0])["answers"].([]any); len(ans) != 1 {
		t.Fatalf("implement input lacks the answer: %s", q[0].Input)
	}
	qr, _ := decodeRec[model.Question](h.rec(qs[0].Rec.ID))
	if qr.Answer == nil || qr.Answer.OptionKey != "no" || qr.Answer.Text != "minimal is fine" {
		t.Fatalf("answer not retained: %+v", qr.Answer)
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
	// Answering twice is a gate error.
	_, err := h.user(chID(api.OpQuestionAnswer, qs[0].Rec.ID, model.Answer{Text: "again"}))
	wantCode(t, err, api.CodeGate)
}

func TestObjectiveWideQuestionHoldsAllWork(t *testing.T) {
	h := newHarness(t)
	once := false
	h.on[model.JobResearch] = func(h *harness, j model.Job) []api.Change {
		out := defaultBehavior[model.JobResearch](h, j)
		if !once {
			once = true
			out = append(out, ch(api.OpQuestionAsk, api.QuestionAsk{Title: "Target which users?", Context: "c"}))
		}
		return out
	}
	h.create()
	h.runJob(h.queued()[0])
	if st, _ := h.objState(); st != model.ObjWaitingInput {
		t.Fatalf("state %s", st)
	}
	if len(h.queued()) != 0 {
		t.Fatal("design job queued while an objective-wide question is open")
	}
	h.answer(h.openQuestions()[0].Rec.ID, model.Answer{Text: "power users"})
	if q := h.queued(); len(q) != 1 || q[0].Kind != model.JobDesign {
		t.Fatalf("queued %+v", q)
	}
	if ans, _ := jobInput(h.queued()[0])["answers"].([]any); len(ans) != 1 {
		t.Fatal("design input lacks the objective-wide answer")
	}
}

func TestTaskBlockRaisesQuestion(t *testing.T) {
	h := newHarness(t)
	blocked := false
	h.on[model.JobImplement] = func(h *harness, j model.Job) []api.Change {
		if !blocked {
			blocked = true
			return []api.Change{chID(api.OpTaskBlock, j.SubjectID, api.Reason{Reason: "no test fixtures available"})}
		}
		return defaultBehavior[model.JobImplement](h, j)
	}
	h.create()
	h.runAll()
	qs := h.openQuestions()
	if len(qs) != 1 || qs[0].Data.Escalation != escTaskBlocked || len(qs[0].Data.Blocks) != 1 || qs[0].Data.Source != coordinatorActor {
		t.Fatalf("questions %+v", qs)
	}
	task := qs[0].Data.Blocks[0]
	if h.rec(task).State != model.TaskBlocked {
		t.Fatal("task not blocked")
	}
	h.answer(qs[0].Rec.ID, model.Answer{Text: "generate fixtures in testdata/"})
	if h.rec(task).State != model.TaskImplementing || h.taskData(task).Blocker != "" {
		t.Fatal("task did not return to implementing")
	}
	q := h.queued()
	if len(q) != 1 || q[0].Kind != model.JobImplement {
		t.Fatalf("queued %+v", q)
	}
	if !strings.Contains(string(q[0].Input), "generate fixtures") {
		t.Fatalf("implement input lacks the answer: %s", q[0].Input)
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
}

func TestManualModelSelection(t *testing.T) {
	cfg := testConfig()
	cfg.Roles[model.PersonaResearcher] = model.RoleConfig{Selection: model.SelectManual,
		Profiles: []model.WeightedProfile{{Profile: "claude"}, {Profile: "codex"}}}
	h := newHarnessCfg(t, cfg)
	h.create()
	qs := h.openQuestions()
	if len(qs) != 1 || qs[0].Data.Escalation != escManualModel || len(qs[0].Data.Options) != 2 {
		t.Fatalf("questions %+v", qs)
	}
	if len(h.queued()) != 0 {
		t.Fatal("job queued before the model was chosen")
	}
	_, err := h.user(chID(api.OpQuestionAnswer, qs[0].Rec.ID, model.Answer{Text: "whatever"}))
	wantCode(t, err, api.CodeInvalid)
	h.answer(qs[0].Rec.ID, model.Answer{OptionKey: "codex"})
	q := h.queued()
	if len(q) != 1 || h.asg(q[0].AssignmentID).Profile != "codex" {
		t.Fatalf("queued %+v", q)
	}
}

// ---------------------------------------------------------------- FinishAttempt

func TestRetryBackoffAndExhaustion(t *testing.T) {
	h := newHarness(t)
	h.create()
	j := h.queued()[0]
	var gaps []time.Duration
	for i := 0; i < 2; i++ {
		at := h.claim(h.job(j.ID))
		h.finish(at, sched.OutcomeRetry, "invalid worker output: no JSON", "")
		nj := h.job(j.ID)
		if nj.State != model.JobQueued || nj.Error != "invalid worker output: no JSON" {
			t.Fatalf("retry %d: %+v", i, nj)
		}
		gaps = append(gaps, nj.NotBefore.Sub(at.StartedAt))
	}
	if gaps[0] < 15*time.Second || gaps[0] > 16*time.Second || gaps[1] < 30*time.Second || gaps[1] > 31*time.Second {
		t.Fatalf("backoff gaps %v", gaps)
	}
	at := h.claim(h.job(j.ID))
	h.finish(at, sched.OutcomeRetry, "provider exploded", "")
	nj := h.job(j.ID)
	if nj.State != model.JobFailed || nj.Error != "provider exploded" {
		t.Fatalf("exhausted job %+v", nj)
	}
	qs := h.openQuestions()
	if len(qs) != 1 || qs[0].Data.Escalation != escJobFailed || qs[0].Data.SubjectID != j.ID {
		t.Fatalf("questions %+v", qs)
	}
	if st, _ := h.objState(); st != model.ObjWaitingInput {
		t.Fatalf("state %s", st)
	}
	// FinishAttempt is idempotent.
	seq := h.maxSeq()
	h.finish(at, sched.OutcomeRetry, "again", "")
	if h.maxSeq() != seq {
		t.Fatal("second FinishAttempt wrote events")
	}
	// Answer retry: the job is queued with a fresh attempt budget and can run.
	h.answer(qs[0].Rec.ID, model.Answer{OptionKey: optRetry})
	nj = h.job(j.ID)
	if nj.State != model.JobQueued || nj.Attempts != 0 {
		t.Fatalf("after retry answer %+v", nj)
	}
	at = h.claim(nj)
	h.finish(at, sched.OutcomeRetry, "flaky", "")
	if nj := h.job(j.ID); nj.State != model.JobQueued {
		t.Fatalf("attempt budget not reset: %+v", nj)
	}
	if st, _ := h.objState(); st != model.ObjActive {
		t.Fatalf("state %s", st)
	}
}

func TestJobRetryOp(t *testing.T) {
	h := newHarness(t)
	h.create()
	j := h.queued()[0]
	h.finish(h.claim(j), sched.OutcomeFailed, "binary not found", "")
	if h.job(j.ID).State != model.JobFailed || len(h.openQuestions()) != 1 {
		t.Fatal("permanent failure not escalated")
	}
	// An agent cannot retry; the user can, and the escalation is cleared.
	_, err := h.c.Report(h.ctx, h.cred(j.AssignmentID), api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj,
		Changes: []api.Change{ch(api.OpJobRetry, api.JobRetry{JobID: j.ID})}})
	wantCode(t, err, api.CodeForbidden)
	stale := 1
	h.mustUser(api.Change{Op: api.OpJobRetry, ExpectedRev: &stale, Data: data(api.JobRetry{JobID: j.ID})}) // advisory expected rev
	if h.job(j.ID).State != model.JobQueued || len(h.openQuestions()) != 0 {
		t.Fatal("job.retry did not requeue / clear the escalation")
	}
	_, err = h.user(ch(api.OpJobRetry, api.JobRetry{JobID: j.ID}))
	wantCode(t, err, api.CodeGate)
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
}

func TestRejectedRequeueOrCancel(t *testing.T) {
	h := newHarness(t)
	h.create()
	// Still needed: re-queued.
	cj := h.runUntil(model.JobChallenge)
	h.finish(h.claim(cj), sched.OutcomeRejected, "conflict: stale", api.CodeConflict)
	if j := h.job(cj.ID); j.State != model.JobQueued {
		t.Fatalf("still-needed rejected job %s", j.State)
	}
	// No longer needed: the user decided the baseline meanwhile -> cancelled.
	at := h.claim(h.job(cj.ID))
	h.mustUser(approveChange(h, cj.SubjectID, ""))
	h.finish(at, sched.OutcomeRejected, "gate: baseline is approved", api.CodeGate)
	if j := h.job(cj.ID); j.State != model.JobCancelled || j.Error == "" {
		t.Fatalf("unneeded rejected job %+v", j)
	}
	if q := h.queued(); len(q) != 1 || q[0].Kind != model.JobPlan {
		t.Fatalf("queued %+v", q)
	}
	// Abandoned: re-queued at once, same assignment.
	pj := h.queued()[0]
	h.finish(h.claim(pj), sched.OutcomeAbandoned, "lease expired", "")
	if j := h.job(pj.ID); j.State != model.JobQueued || j.AssignmentID != pj.AssignmentID {
		t.Fatalf("abandoned %+v", j)
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
}

func TestBudgetExhausted(t *testing.T) {
	h := newHarness(t)
	h.create()
	h.runUntil(model.JobChallenge)
	if err := h.c.BudgetExhausted(h.ctx, h.obj, "attempt budget exhausted: 120 of 120"); err != nil {
		t.Fatal(err)
	}
	st, od := h.objState()
	if st != model.ObjFailed || !strings.Contains(od.StatusReason, "attempt budget") {
		t.Fatalf("state %s %q", st, od.StatusReason)
	}
	if len(h.queued()) != 0 {
		t.Fatal("queued jobs survived")
	}
	seq := h.maxSeq()
	if err := h.c.BudgetExhausted(h.ctx, h.obj, "again"); err != nil || h.maxSeq() != seq {
		t.Fatalf("not idempotent: %v", err)
	}
	// Agents are gated; the user can still retry, which reactivates the objective.
	cj := h.jobsIn(model.JobCancelled)[0]
	_, err := h.c.Report(h.ctx, h.cred(cj.AssignmentID), api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj,
		Changes: []api.Change{approveChange(h, cj.SubjectID, "")}})
	wantCode(t, err, api.CodeGate)
	h.mustUser(ch(api.OpJobRetry, api.JobRetry{JobID: cj.ID}))
	if st, _ := h.objState(); st != model.ObjActive {
		t.Fatalf("state %s", st)
	}
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
}

func TestPauseResumeCancel(t *testing.T) {
	h := newHarness(t)
	h.create()
	stale := 1
	h.mustUser(api.Change{Op: api.OpObjectivePause, ExpectedRev: &stale, Data: data(api.Reason{Reason: "lunch"})})
	if st, od := h.objState(); st != model.ObjPaused || od.StatusReason != "lunch" {
		t.Fatalf("state %s %q", st, od.StatusReason)
	}
	// While paused, findings/changes do not advance.
	h.mustUser(ch(api.OpCriterionAdd, model.Criterion{Text: "more"}))
	if st, _ := h.objState(); st != model.ObjPaused {
		t.Fatalf("state %s", st)
	}
	_, err := h.user(ch(api.OpObjectivePause, nil))
	wantCode(t, err, api.CodeGate)
	h.mustUser(api.Change{Op: api.OpObjectiveResume, ExpectedRev: &stale})
	if st, _ := h.objState(); st != model.ObjActive {
		t.Fatalf("state %s", st)
	}
	// Cancel: queued jobs cancelled; a running attempt's later report is gated.
	j := h.queued()[0]
	at := h.claim(j)
	h.mustUser(api.Change{Op: api.OpObjectiveCancel, ExpectedRev: &stale, Data: data(api.Reason{Reason: "changed my mind"})})
	_, err = h.c.Report(h.ctx, h.cred(j.AssignmentID), api.ReportRequest{RequestID: at.RequestID, ObjectiveID: h.obj,
		Changes: defaultBehavior[model.JobResearch](h, j)})
	wantCode(t, err, api.CodeGate)
	h.finish(at, sched.OutcomeRejected, err.Error(), api.CodeGate)
	if nj := h.job(j.ID); nj.State != model.JobCancelled {
		t.Fatalf("job %s", nj.State)
	}
	if st, _ := h.objState(); st != model.ObjCancelled {
		t.Fatalf("state %s", st)
	}
}

func TestStatusBackupAndArtifacts(t *testing.T) {
	h := newHarness(t)
	h.create()
	h.c.SetSchedulerInfo(func() (bool, int) { return true, 2 })
	st, err := h.c.Status(h.ctx, api.Credential{})
	if err != nil || !st.SchedulerOn || st.RunningJobs != 2 || st.QueuedJobs != 1 || st.Version != "test" || st.LastEventSeq != h.maxSeq() {
		t.Fatalf("status %+v %v", st, err)
	}
	ref, err := h.c.PutArtifact(h.ctx, api.Credential{}, api.PutArtifactRequest{Name: "log.txt", Content: []byte("hello")})
	if err != nil {
		t.Fatal(err)
	}
	b, err := h.c.GetArtifact(h.ctx, h.cred(h.queued()[0].AssignmentID), ref.SHA256)
	if err != nil || string(b) != "hello" {
		t.Fatalf("artifact %q %v", b, err)
	}
	h.cfg.Retention.KeepBackups = 2
	h.c.cfg.Retention.KeepBackups = 2
	var last string
	for i := 0; i < 3; i++ {
		h.clock.Advance(time.Second)
		r, err := h.c.Backup(h.ctx, api.Credential{}, "")
		if err != nil {
			t.Fatal(err)
		}
		last = r.Dir
	}
	db, err := store.Open(last)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	var n int
	_ = db.Read(h.ctx, func(tx *store.Tx) (err error) { n, err = tx.CountJobs(""); return err })
	if n != 1 {
		t.Fatalf("backup jobs %d", n)
	}
	ents, _ := readDirNames(h.dir + "/backups")
	if len(ents) != 2 {
		t.Fatalf("backups kept %v", ents)
	}
}
