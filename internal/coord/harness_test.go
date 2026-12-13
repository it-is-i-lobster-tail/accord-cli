package coord

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"sync"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/sched"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// ---------------------------------------------------------------- clock

// fakeClock is strictly increasing (1ms per reading) so record ordering by
// created_at is deterministic; Advance jumps forward.
type fakeClock struct {
	mu sync.Mutex
	t  time.Time
}

func newClock() *fakeClock { return &fakeClock{t: time.Date(2026, 3, 1, 9, 0, 0, 0, time.UTC)} }

func (c *fakeClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.t = c.t.Add(time.Millisecond)
	return c.t
}

func (c *fakeClock) Advance(d time.Duration) {
	c.mu.Lock()
	c.t = c.t.Add(d)
	c.mu.Unlock()
}

// ---------------------------------------------------------------- config

// testConfig has two script providers so provider independence is exercised.
func testConfig() model.Config {
	cfg := model.DefaultConfig()
	cfg.Providers = map[string]model.ProviderConfig{
		"claude": {Kind: "script", Binary: "/bin/true"},
		"codex":  {Kind: "script", Binary: "/bin/true"},
	}
	cfg.Limits.MaxDesignRounds = 2
	cfg.Limits.MaxPlanRounds = 2
	cfg.Limits.MaxReviewCycles = 2
	cfg.Limits.MaxCorrectionRounds = 2
	cfg.Limits.MaxAttemptsPerJob = 3
	return cfg
}

// singleProviderConfig has only claude.
func singleProviderConfig() model.Config {
	cfg := testConfig()
	delete(cfg.Providers, "codex")
	delete(cfg.Profiles, "codex")
	one := []model.WeightedProfile{{Profile: "claude"}}
	for p, rc := range cfg.Roles {
		rc.Profiles = one
		cfg.Roles[p] = rc
	}
	return cfg
}

// ---------------------------------------------------------------- harness

// behavior returns the changes a persona's worker reports for a job.
type behavior func(h *harness, j model.Job) []api.Change

type harness struct {
	t        *testing.T
	ctx      context.Context
	dir      string
	repo     string
	cfg      model.Config
	clock    *fakeClock
	db       *store.DB
	c        *Coordinator
	obj      string
	n        int
	on       map[model.JobKind]behavior
	commits  int
	commitCh int
	planFn   func(h *harness) []api.PlanTask
	ran      []model.JobKind
}

func newHarness(t *testing.T) *harness { return newHarnessCfg(t, testConfig()) }

func newHarnessCfg(t *testing.T, cfg model.Config) *harness {
	t.Helper()
	h := &harness{t: t, ctx: context.Background(), dir: t.TempDir(), cfg: cfg, clock: newClock(), on: map[model.JobKind]behavior{}}
	h.repo = gitRepo(t)
	h.open()
	return h
}

func (h *harness) open() {
	h.t.Helper()
	db, err := store.Open(h.dir)
	if err != nil {
		h.t.Fatal(err)
	}
	db.Now = h.clock.Now
	c, err := New(Options{DB: db, Config: h.cfg, Version: "test", Instance: "inst-1", Now: h.clock.Now})
	if err != nil {
		h.t.Fatal(err)
	}
	h.db, h.c = db, c
	h.t.Cleanup(func() { _ = db.Close() })
}

// reopen closes the DB and starts a new Coordinator on the same data dir.
func (h *harness) reopen() {
	h.t.Helper()
	if err := h.db.Close(); err != nil {
		h.t.Fatal(err)
	}
	h.open()
}

func gitRepo(t *testing.T) string {
	t.Helper()
	dir := filepath.Join(t.TempDir(), "repo")
	run := func(args ...string) {
		cmd := exec.Command("git", append([]string{"-c", "user.email=t@example.invalid", "-c", "user.name=t"}, args...)...)
		cmd.Dir = filepath.Dir(dir)
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v\n%s", args, err, out)
		}
	}
	run("init", "-q", "-b", "main", dir)
	run("-C", dir, "commit", "-q", "--allow-empty", "-m", "init")
	return dir
}

func (h *harness) reqID() string {
	h.n++
	return fmt.Sprintf("req-%s-%d", h.t.Name(), h.n)
}

func data(v any) json.RawMessage { return mustJSON(v) }

func ch(op string, v any) api.Change {
	c := api.Change{Op: op}
	if v != nil {
		c.Data = data(v)
	}
	return c
}

func chID(op, id string, v any) api.Change {
	c := ch(op, v)
	c.ID = id
	return c
}

// user submits a report as the user.
func (h *harness) user(changes ...api.Change) (*api.Receipt, error) {
	return h.c.Report(h.ctx, api.Credential{}, api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj, Changes: changes})
}

func (h *harness) mustUser(changes ...api.Change) *api.Receipt {
	h.t.Helper()
	r, err := h.user(changes...)
	if err != nil {
		h.t.Fatalf("user report: %v", err)
	}
	return r
}

func defaultCriteria() []model.Criterion {
	return []model.Criterion{
		{Text: "CSV export works end to end", Required: true, Check: model.CheckSystem},
		{Text: "Export has unit tests", Required: true, Check: model.CheckUnit},
	}
}

// create creates the objective (and runs nothing).
func (h *harness) create(crits ...model.Criterion) string {
	h.t.Helper()
	if len(crits) == 0 {
		crits = defaultCriteria()
	}
	r, err := h.c.Report(h.ctx, api.Credential{}, api.ReportRequest{RequestID: h.reqID(), Changes: []api.Change{
		ch(api.OpObjectiveCreate, api.ObjectiveCreate{Title: "Add CSV export", Description: "d", RepoPath: h.repo, Criteria: crits}),
	}})
	if err != nil {
		h.t.Fatalf("objective.create: %v", err)
	}
	h.obj = r.ObjectiveID
	return h.obj
}

func (h *harness) board() *board.Board {
	h.t.Helper()
	var b *board.Board
	if err := h.db.Read(h.ctx, func(tx *store.Tx) (err error) {
		b, err = loadBoard(tx, h.cfg, h.obj, true)
		return err
	}); err != nil {
		h.t.Fatal(err)
	}
	return b
}

func (h *harness) objState() (string, model.Objective) {
	b := h.board()
	return b.Objective().State, b.ObjectiveData()
}

func (h *harness) activity() *api.Activity {
	h.t.Helper()
	a, err := h.c.Activity(h.ctx, api.Credential{}, h.obj)
	if err != nil {
		h.t.Fatal(err)
	}
	return a
}

func (h *harness) jobsIn(state string) []model.Job {
	var out []model.Job
	for _, j := range h.activity().Jobs {
		if state == "" || j.State == state {
			out = append(out, j)
		}
	}
	return out
}

func (h *harness) queued() []model.Job { return h.jobsIn(model.JobQueued) }

func (h *harness) queuedKinds() []string {
	var out []string
	for _, j := range h.queued() {
		out = append(out, string(j.Kind))
	}
	sort.Strings(out)
	return out
}

func (h *harness) job(id string) model.Job {
	h.t.Helper()
	for _, j := range h.activity().Jobs {
		if j.ID == id {
			return j
		}
	}
	h.t.Fatalf("no job %s", id)
	return model.Job{}
}

func (h *harness) asg(id string) model.Assignment {
	h.t.Helper()
	for _, a := range h.activity().Assignments {
		if a.ID == id {
			return a
		}
	}
	h.t.Fatalf("no assignment %s", id)
	return model.Assignment{}
}

func (h *harness) cred(assignmentID string) api.Credential {
	h.t.Helper()
	c, err := h.c.Credential(h.ctx, assignmentID)
	if err != nil {
		h.t.Fatalf("credential %s: %v", assignmentID, err)
	}
	return c
}

// agent creates (white-box) an extra active assignment for persona.
func (h *harness) agent(per model.Persona, subject, provider string) api.Credential {
	h.t.Helper()
	id := fmt.Sprintf("asg_test_%s_%s_%d", per, provider, h.n)
	h.n++
	err := h.db.Write(h.ctx, func(tx *store.Tx) error {
		return tx.CreateAssignment(model.Assignment{ID: id, ObjectiveID: h.obj, Persona: per, SubjectID: subject,
			Profile: provider, Provider: provider, TokenHash: h.c.initialTokenHash(id), State: model.AssignmentActive})
	})
	if err != nil {
		h.t.Fatal(err)
	}
	return h.cred(id)
}

// claim mimics the scheduler's claim: attempt N = max(job.Attempts, prior N)+1.
func (h *harness) claim(j model.Job) model.Attempt {
	h.t.Helper()
	var at model.Attempt
	err := h.c.Exec(h.ctx, func(tx *store.Tx) error {
		j, err := tx.GetJob(j.ID)
		if err != nil {
			return err
		}
		if j.State != model.JobQueued {
			return fmt.Errorf("job %s is %s", j.ID, j.State)
		}
		prior, err := tx.ListAttemptsByJob(j.ID)
		if err != nil {
			return err
		}
		n := j.Attempts
		for _, p := range prior {
			n = max(n, p.N)
		}
		n++
		now := tx.Now()
		at = model.Attempt{ID: fmt.Sprintf("att_%s_%d", j.ID, n), JobID: j.ID, N: n, State: model.AttemptRunning, Owner: "inst-1",
			RequestID: fmt.Sprintf("attreq_%s_%d", j.ID, n), LeaseExpiresAt: now.Add(time.Minute), StartedAt: now}
		if err := tx.CreateAttempt(at); err != nil {
			return err
		}
		j.State, j.Attempts = model.JobRunning, n
		return tx.UpdateJob(j)
	})
	if err != nil {
		h.t.Fatalf("claim: %v", err)
	}
	return at
}

func (h *harness) finish(at model.Attempt, kind sched.OutcomeKind, msg, code string) {
	h.t.Helper()
	if err := h.c.FinishAttempt(h.ctx, sched.AttemptOutcome{AttemptID: at.ID, Kind: kind, Error: msg, ErrorCode: code,
		SessionID: "sess-" + at.JobID, CostUSD: 0.01}); err != nil {
		h.t.Fatalf("FinishAttempt: %v", err)
	}
}

// runJob plays the job's persona: claim, report, finish. Returns the report error.
func (h *harness) runJob(j model.Job) error {
	h.t.Helper()
	at := h.claim(j)
	beh := h.on[j.Kind]
	if beh == nil {
		beh = defaultBehavior[j.Kind]
	}
	changes := beh(h, j)
	_, err := h.c.Report(h.ctx, h.cred(j.AssignmentID), api.ReportRequest{RequestID: at.RequestID, ObjectiveID: h.obj, Changes: changes,
		Note: "worker " + string(j.Kind)})
	h.ran = append(h.ran, j.Kind)
	if err != nil {
		h.finish(at, sched.OutcomeRejected, err.Error(), api.CodeOf(err))
		return err
	}
	h.finish(at, sched.OutcomeSucceeded, "", "")
	return nil
}

// step runs the oldest queued job; false if none.
func (h *harness) step() (model.Job, error, bool) {
	q := h.queued()
	if len(q) == 0 {
		return model.Job{}, nil, false
	}
	return q[0], h.runJob(q[0]), true
}

// runAll runs queued jobs until none remain; fails on any rejected report.
func (h *harness) runAll() {
	h.t.Helper()
	for i := 0; i < 200; i++ {
		j, err, ok := h.step()
		if !ok {
			return
		}
		if err != nil {
			h.t.Fatalf("job %s (%s) rejected: %v", j.ID, j.Kind, err)
		}
	}
	h.t.Fatal("runAll: too many jobs")
}

// runUntil runs queued jobs until the next queued job is of kind k (not run).
func (h *harness) runUntil(k model.JobKind) model.Job {
	h.t.Helper()
	for i := 0; i < 200; i++ {
		q := h.queued()
		if len(q) == 0 {
			h.t.Fatalf("runUntil %s: no queued jobs (ran %v)", k, h.ran)
		}
		for _, j := range q {
			if j.Kind == k {
				return j
			}
		}
		if err := h.runJob(q[0]); err != nil {
			h.t.Fatalf("job %s rejected: %v", q[0].Kind, err)
		}
	}
	h.t.Fatal("runUntil: too many jobs")
	return model.Job{}
}

func (h *harness) view(name string, v any) {
	h.t.Helper()
	raw, err := h.c.View(h.ctx, api.Credential{}, api.ViewRequest{ObjectiveID: h.obj, View: name})
	if err != nil {
		h.t.Fatal(err)
	}
	if err := json.Unmarshal(raw, v); err != nil {
		h.t.Fatal(err)
	}
}

func (h *harness) overview() board.OverviewView {
	var v board.OverviewView
	h.view(api.ViewOverview, &v)
	return v
}

func (h *harness) acceptance() board.AcceptanceView {
	var v board.AcceptanceView
	h.view(api.ViewAcceptance, &v)
	return v
}

func (h *harness) rec(id string) model.Record {
	h.t.Helper()
	r, err := h.c.GetRecord(h.ctx, api.Credential{}, api.GetRecordRequest{ID: id})
	if err != nil {
		h.t.Fatal(err)
	}
	return r.Record
}

func (h *harness) criteria() []board.Criterion { return h.board().ActiveCriteria() }

func (h *harness) critIDs() []string {
	var out []string
	for _, c := range h.criteria() {
		out = append(out, c.Rec.ID)
	}
	return out
}

func (h *harness) openQuestions() []board.Question { return h.board().OpenQuestions() }

func (h *harness) answer(qid string, a model.Answer) {
	h.t.Helper()
	h.mustUser(chID(api.OpQuestionAnswer, qid, a))
}

func wantCode(t *testing.T, err error, code string) {
	t.Helper()
	if api.CodeOf(err) != code {
		t.Fatalf("want error code %q, got %v", code, err)
	}
}

func (h *harness) maxSeq() int64 {
	var s int64
	_ = h.db.Read(h.ctx, func(tx *store.Tx) (err error) { s, err = tx.MaxSeq(); return err })
	return s
}

func (h *harness) jobCount() int {
	var n int
	_ = h.db.Read(h.ctx, func(tx *store.Tx) (err error) { n, err = tx.CountJobs(""); return err })
	return n
}

// ---------------------------------------------------------------- default behaviours

func targetRef(h *harness, id string) model.Ref {
	r := h.rec(id)
	return model.Ref{ID: r.ID, Rev: r.Rev}
}

func approveChange(h *harness, id, commit string) api.Change {
	return ch(api.OpApprovalSubmit, api.ApprovalSubmit{Target: targetRef(h, id), CandidateCommit: commit,
		Verdict: model.VerdictApprove, Rationale: "looks right"})
}

func challengeChange(h *harness, id, commit, why string) api.Change {
	return ch(api.OpApprovalSubmit, api.ApprovalSubmit{Target: targetRef(h, id), CandidateCommit: commit,
		Verdict: model.VerdictChallenge, Rationale: why, Conditions: []string{"fix it"}})
}

func jobInput(j model.Job) map[string]any {
	var m map[string]any
	_ = json.Unmarshal(j.Input, &m)
	return m
}

func (h *harness) taskData(id string) model.Task {
	t, _ := decodeRec[model.Task](h.rec(id))
	return t
}

func (h *harness) defaultPlan() []api.PlanTask {
	if h.planFn != nil {
		return h.planFn(h)
	}
	return []api.PlanTask{{Key: "export", Title: "Implement export", Description: "write it", Criteria: h.critIDs(), Tests: "go test"}}
}

var defaultBehavior = map[model.JobKind]behavior{
	model.JobResearch: func(h *harness, j model.Job) []api.Change {
		return []api.Change{ch(api.OpBriefPut, model.Brief{Summary: "CSV is expected", Body: "body",
			Sources: []model.Source{{Title: "issue"}}})}
	},
	model.JobDesign: func(h *harness, j model.Job) []api.Change {
		round := int(jobInput(j)["round"].(float64))
		return []api.Change{
			ch(api.OpSectionPut, api.SectionPut{Key: "overview", Title: "Overview", Body: fmt.Sprintf("design round %d", round)}),
			ch(api.OpBaselinePropose, api.BaselinePropose{Rationale: fmt.Sprintf("round %d rationale", round)}),
		}
	},
	model.JobChallenge: func(h *harness, j model.Job) []api.Change {
		return []api.Change{approveChange(h, j.SubjectID, "")}
	},
	model.JobPlan: func(h *harness, j model.Job) []api.Change {
		return []api.Change{ch(api.OpPlanPropose, api.PlanPropose{Tasks: h.defaultPlan()})}
	},
	model.JobPlanCheck: func(h *harness, j model.Job) []api.Change {
		return []api.Change{approveChange(h, j.SubjectID, "")}
	},
	model.JobImplement: func(h *harness, j model.Job) []api.Change {
		h.commits++
		return []api.Change{chID(api.OpTaskSubmit, j.SubjectID, api.TaskSubmit{
			CandidateCommit: fmt.Sprintf("c%04d", h.commits), Summary: "done", BaseCommit: "base0", Branch: "accord/" + j.SubjectID})}
	},
	model.JobReview: func(h *harness, j model.Job) []api.Change {
		return []api.Change{approveChange(h, j.SubjectID, h.taskData(j.SubjectID).CandidateCommit)}
	},
	model.JobIntegrate: func(h *harness, j model.Job) []api.Change {
		var in struct {
			Tasks []model.TaskCommit `json:"tasks"`
		}
		_ = json.Unmarshal(j.Input, &in)
		h.commitCh++
		return []api.Change{ch(api.OpCandidateRecord, api.CandidateRecord{Commit: fmt.Sprintf("int%03d", h.commitCh), Branch: "accord/int",
			Tasks: in.Tasks, BuildCommand: "make", Environment: "default", BuildResult: "pass"})}
	},
	model.JobVerify: func(h *harness, j model.Job) []api.Change {
		return verifyChanges(j, nil)
	},
}

// verifyChanges records evidence for every criterion in the job input; fail
// names criteria that fail.
func verifyChanges(j model.Job, fail map[string]bool) []api.Change {
	var in struct {
		Criteria []string `json:"criteria"`
	}
	_ = json.Unmarshal(j.Input, &in)
	var out []api.Change
	for _, c := range in.Criteria {
		res := model.ResultPass
		if fail[c] {
			res = model.ResultFail
		}
		out = append(out, ch(api.OpEvidenceRecord, api.EvidenceRecord{CriterionID: c, Environment: "default",
			Procedure: "run the export", Result: res, Details: "details " + res}))
	}
	return out
}

func isCode(err error, code string) bool { return api.CodeOf(err) == code }

func jsonUnmarshal(b []byte, v any) error { return json.Unmarshal(b, v) }

func readDirNames(dir string) ([]string, error) {
	ents, err := os.ReadDir(dir)
	var out []string
	for _, e := range ents {
		out = append(out, e.Name())
	}
	return out, err
}
