package sched

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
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
)

// ------------------------------------------------------------------ fake runtime

// fakeRuntime implements Runtime over a real store.DB. Unused api.Service
// methods panic (nil embedded interface).
type fakeRuntime struct {
	api.Service
	db  *store.DB
	cfg model.Config

	mu        sync.Mutex
	reports   []api.ReportRequest
	creds     []api.Credential
	finishes  []AttemptOutcome
	tokens    map[string]string // assignment -> latest token
	budget    []string
	reportErr func(req api.ReportRequest) error
	nTok      int
}

func (r *fakeRuntime) Exec(ctx context.Context, fn func(tx *store.Tx) error) error {
	return r.db.Write(ctx, fn)
}
func (r *fakeRuntime) Query(ctx context.Context, fn func(tx *store.Tx) error) error {
	return r.db.Read(ctx, fn)
}

func (r *fakeRuntime) Credential(ctx context.Context, assignmentID string) (api.Credential, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.nTok++
	tok := fmt.Sprintf("SECRET-TOKEN-%s-%d", assignmentID, r.nTok)
	r.tokens[assignmentID] = tok
	return api.Credential{AssignmentID: assignmentID, Token: tok}, nil
}

func (r *fakeRuntime) token(asg string) string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.tokens[asg]
}

func (r *fakeRuntime) ObjectiveConfig(ctx context.Context, objectiveID string) (model.Config, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.cfg, nil
}

func (r *fakeRuntime) Snapshot(ctx context.Context, cred api.Credential, req api.SnapshotRequest) (*api.Snapshot, error) {
	snap := &api.Snapshot{ObjectiveID: req.ObjectiveID}
	err := r.db.Read(ctx, func(tx *store.Tx) error {
		var err error
		if snap.Records, err = tx.ListRecords(req.ObjectiveID); err != nil {
			return err
		}
		if snap.Assignments, err = tx.ListAssignments(req.ObjectiveID); err != nil {
			return err
		}
		if snap.Jobs, err = tx.ListJobs(req.ObjectiveID); err != nil {
			return err
		}
		snap.Cursor, err = tx.MaxSeq()
		return err
	})
	return snap, err
}

func (r *fakeRuntime) Report(ctx context.Context, cred api.Credential, req api.ReportRequest) (*api.Receipt, error) {
	r.mu.Lock()
	r.reports = append(r.reports, req)
	r.creds = append(r.creds, cred)
	fn := r.reportErr
	r.mu.Unlock()
	if fn != nil {
		if err := fn(req); err != nil {
			return nil, err
		}
	}
	rc := &api.Receipt{RequestID: req.RequestID, ObjectiveID: req.ObjectiveID, Accepted: true}
	err := r.db.Write(ctx, func(tx *store.Tx) error {
		if _, _, _, found, err := tx.GetReceipt(req.RequestID); err != nil || found {
			rc.Replayed = found
			return err
		}
		b, _ := json.Marshal(rc)
		return tx.PutReceipt(req.RequestID, "agent:"+cred.AssignmentID, "hash", b)
	})
	return rc, err
}

func (r *fakeRuntime) PutArtifact(ctx context.Context, cred api.Credential, req api.PutArtifactRequest) (*model.ArtifactRef, error) {
	ref, err := r.db.Artifacts.Put(req.Name, req.MediaType, req.Content)
	if err != nil {
		return nil, err
	}
	return &ref, r.db.Write(ctx, func(tx *store.Tx) error { return tx.PutArtifactMeta(ref) })
}

func (r *fakeRuntime) FinishAttempt(ctx context.Context, out AttemptOutcome) error {
	r.mu.Lock()
	r.finishes = append(r.finishes, out)
	r.mu.Unlock()
	return r.db.Write(ctx, func(tx *store.Tx) error {
		a, err := tx.GetAttempt(out.AttemptID)
		if err != nil {
			return err
		}
		switch out.Kind {
		case OutcomeSucceeded:
			a.State = model.AttemptSucceeded
		case OutcomeAbandoned:
			a.State = model.AttemptAbandoned
		default:
			a.State = model.AttemptFailed
		}
		a.EndedAt = tx.Now()
		a.Error, a.SessionID, a.CostUSD, a.Log = out.Error, out.SessionID, out.CostUSD, out.Log
		if err := tx.UpdateAttempt(a); err != nil {
			return err
		}
		j, err := tx.GetJob(a.JobID)
		if err != nil {
			return err
		}
		j.Error = out.Error
		switch out.Kind {
		case OutcomeSucceeded:
			j.State = model.JobSucceeded
		case OutcomeFailed:
			j.State = model.JobFailed
		default:
			if j.Attempts >= j.MaxAttempts {
				j.State = model.JobFailed
			} else {
				j.State = model.JobQueued
				j.NotBefore = time.Time{}
			}
		}
		if err := tx.UpdateJob(j); err != nil {
			return err
		}
		asg, err := tx.GetAssignment(j.AssignmentID)
		if err != nil {
			return err
		}
		if out.SessionID != "" {
			asg.SessionID = out.SessionID
		}
		asg.Attempts++
		asg.CostUSD += out.CostUSD
		return tx.UpdateAssignment(asg)
	})
}

func (r *fakeRuntime) BudgetExhausted(ctx context.Context, objectiveID, reason string) error {
	r.mu.Lock()
	r.budget = append(r.budget, objectiveID+": "+reason)
	r.mu.Unlock()
	return nil
}

func (r *fakeRuntime) lastReport(t *testing.T) api.ReportRequest {
	t.Helper()
	r.mu.Lock()
	defer r.mu.Unlock()
	if len(r.reports) == 0 {
		t.Fatalf("no report submitted (finishes: %+v)", r.finishes)
	}
	return r.reports[len(r.reports)-1]
}

func (r *fakeRuntime) finished() []AttemptOutcome {
	r.mu.Lock()
	defer r.mu.Unlock()
	return append([]AttemptOutcome(nil), r.finishes...)
}

func (r *fakeRuntime) lastFinish(t *testing.T) AttemptOutcome {
	t.Helper()
	f := r.finished()
	if len(f) == 0 {
		t.Fatal("no FinishAttempt call")
	}
	return f[len(f)-1]
}

// ------------------------------------------------------------------ fake provider

type fakeProvider struct {
	name  string
	mu    sync.Mutex
	calls []provider.Invocation
	fn    func(ctx context.Context, inv provider.Invocation) (*provider.Result, error)
}

func (p *fakeProvider) Name() string { return p.name }

func (p *fakeProvider) Run(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
	p.mu.Lock()
	p.calls = append(p.calls, inv)
	fn := p.fn
	p.mu.Unlock()
	if inv.LogPath != "" {
		_ = os.MkdirAll(filepath.Dir(inv.LogPath), 0o700)
		_ = os.WriteFile(inv.LogPath, []byte("fake worker log for "+p.name+"\n"), 0o600)
	}
	if fn == nil {
		return result(inv, map[string]any{"summary": "nothing"}), nil
	}
	return fn(ctx, inv)
}

func (p *fakeProvider) set(fn func(ctx context.Context, inv provider.Invocation) (*provider.Result, error)) {
	p.mu.Lock()
	p.fn = fn
	p.mu.Unlock()
}

func (p *fakeProvider) invocations() []provider.Invocation {
	p.mu.Lock()
	defer p.mu.Unlock()
	return append([]provider.Invocation(nil), p.calls...)
}

func (p *fakeProvider) lastCall(t *testing.T) provider.Invocation {
	t.Helper()
	c := p.invocations()
	if len(c) == 0 {
		t.Fatal("provider not called")
	}
	return c[len(c)-1]
}

// result returns a successful Result whose output is v.
func result(inv provider.Invocation, v any) *provider.Result {
	b, _ := json.Marshal(v)
	return &provider.Result{SessionID: inv.SessionID, Final: string(b), Output: b, CostUSD: 0.01}
}

func returns(v any) func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
	return func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
		return result(inv, v), nil
	}
}

// ------------------------------------------------------------------ fixture

type fakeClock struct {
	mu sync.Mutex
	t  time.Time
}

func (c *fakeClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.t
}

func (c *fakeClock) Add(d time.Duration) {
	c.mu.Lock()
	c.t = c.t.Add(d)
	c.mu.Unlock()
}

type fixture struct {
	t       *testing.T
	db      *store.DB
	rt      *fakeRuntime
	s       *Scheduler
	dataDir string
	repo    string
	base    string // initial commit on main
	obj     string
	provs   map[string]*fakeProvider
	clock   *fakeClock
	opts    Options
}

func git(t *testing.T, dir string, args ...string) string {
	t.Helper()
	cmd := exec.Command("git", append([]string{"-C", dir, "-c", "user.name=T", "-c", "user.email=t@x", "-c", "commit.gpgSign=false"}, args...)...)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("git %v: %v\n%s", args, err, out)
	}
	return strings.TrimSpace(string(out))
}

func writeFile(t *testing.T, path, content string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
}

func testConfig() model.Config {
	cfg := model.DefaultConfig()
	cfg.Providers = map[string]model.ProviderConfig{
		"claude": {Kind: "script", Binary: "/nonexistent/claude"},
		"codex":  {Kind: "script", Binary: "/nonexistent/codex"},
	}
	cfg.Limits.MaxConcurrentJobs = 10
	cfg.Limits.MaxConcurrentProvider = 10
	cfg.Limits.MaxAttemptsPerJob = 3
	cfg.Limits.JobTimeout = model.Duration(time.Minute)
	cfg.Limits.LeaseDuration = model.Duration(2 * time.Minute)
	return cfg
}

func newFixture(t *testing.T, mutate ...func(*Options)) *fixture {
	t.Helper()
	t.Setenv("HOME", t.TempDir())
	t.Setenv("GIT_CONFIG_NOSYSTEM", "1")
	root := t.TempDir()
	repo := filepath.Join(root, "repo")
	if err := os.MkdirAll(repo, 0o755); err != nil {
		t.Fatal(err)
	}
	git(t, repo, "init", "-q", "-b", "main")
	writeFile(t, filepath.Join(repo, "a.txt"), "hello\n")
	git(t, repo, "add", "-A")
	git(t, repo, "commit", "-q", "-m", "init")
	base := git(t, repo, "rev-parse", "HEAD")

	db, err := store.Open(filepath.Join(root, "data"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { db.Close() })
	rt := &fakeRuntime{db: db, cfg: testConfig(), tokens: map[string]string{}}
	f := &fixture{
		t: t, db: db, rt: rt, dataDir: filepath.Join(root, "data"), repo: repo, base: base, obj: "obj_1",
		provs: map[string]*fakeProvider{"claude": {name: "claude"}, "codex": {name: "codex"}},
		clock: &fakeClock{t: time.Now().UTC()},
	}
	f.opts = Options{
		Runtime: rt,
		Providers: func(name string, cfg model.ProviderConfig) (provider.Provider, error) {
			p, ok := f.provs[name]
			if !ok {
				return nil, fmt.Errorf("no fake provider %q", name)
			}
			return p, nil
		},
		DataDir:  f.dataDir,
		Instance: "inst_test",
		Tick:     50 * time.Millisecond,
		Now:      f.clock.Now,
		Logger:   slog.New(slog.NewTextHandler(io.Discard, nil)),
	}
	for _, m := range mutate {
		m(&f.opts)
	}
	f.s = New(f.opts)
	f.record(model.KindObjective, f.obj, "", model.ObjActive, model.Objective{
		Title: "Add greeting", Description: "Make the tool greet.", RepoPath: repo, BaseBranch: "main",
		Phase: model.PhaseResearch, Readiness: model.NotReady,
	})
	f.record(model.KindCriterion, "crit_a", "", model.CritActive, model.Criterion{Text: "prints hello", Required: true, Check: model.CheckSystem})
	f.record(model.KindCriterion, "crit_b", "", model.CritActive, model.Criterion{Text: "has tests", Required: true, Check: model.CheckUnit})
	return f
}

func (f *fixture) write(fn func(tx *store.Tx) error) {
	f.t.Helper()
	if err := f.db.Write(context.Background(), fn); err != nil {
		f.t.Fatal(err)
	}
}

func (f *fixture) record(kind model.Kind, id, key, state string, data any) model.Record {
	f.t.Helper()
	b, _ := json.Marshal(data)
	var rec model.Record
	f.write(func(tx *store.Tx) error {
		var err error
		rec, _, err = tx.CreateRecord(model.Record{ID: id, Kind: kind, ObjectiveID: f.obj, Key: key, State: state, Data: b}, "user", "seed:"+id)
		return err
	})
	return rec
}

func (f *fixture) update(id, state string, data any) model.Record {
	f.t.Helper()
	var b []byte
	if data != nil {
		b, _ = json.Marshal(data)
	}
	var rec model.Record
	f.write(func(tx *store.Tx) error {
		var err error
		rec, _, err = tx.UpdateRecord(id, -1, state, b, "user", fmt.Sprintf("seed:%s:%d", id, time.Now().UnixNano()))
		return err
	})
	return rec
}

func (f *fixture) getRecord(id string) model.Record {
	f.t.Helper()
	var rec model.Record
	if err := f.db.Read(context.Background(), func(tx *store.Tx) error {
		var err error
		rec, err = tx.GetRecord(id)
		return err
	}); err != nil {
		f.t.Fatal(err)
	}
	return rec
}

func (f *fixture) assignment(id string, persona model.Persona, subject, prov string) {
	f.t.Helper()
	f.write(func(tx *store.Tx) error {
		return tx.CreateAssignment(model.Assignment{
			ID: id, ObjectiveID: f.obj, Persona: persona, SubjectID: subject, Profile: prov, Provider: prov,
			TokenHash: "x", State: model.AssignmentActive,
		})
	})
}

func (f *fixture) job(id string, kind model.JobKind, subject, asg string) {
	f.t.Helper()
	f.write(func(tx *store.Tx) error {
		_, err := tx.InsertJob(model.Job{
			ID: id, ObjectiveID: f.obj, Kind: kind, SubjectID: subject, DedupeKey: "dk:" + id,
			AssignmentID: asg, State: model.JobQueued, MaxAttempts: 3,
		})
		return err
	})
}

func (f *fixture) getJob(id string) model.Job {
	f.t.Helper()
	var j model.Job
	if err := f.db.Read(context.Background(), func(tx *store.Tx) error {
		var err error
		j, err = tx.GetJob(id)
		return err
	}); err != nil {
		f.t.Fatal(err)
	}
	return j
}

func (f *fixture) attempts(jobID string) []model.Attempt {
	f.t.Helper()
	var as []model.Attempt
	if err := f.db.Read(context.Background(), func(tx *store.Tx) error {
		var err error
		as, err = tx.ListAttemptsByJob(jobID)
		return err
	}); err != nil {
		f.t.Fatal(err)
	}
	return as
}

func (f *fixture) events(typ string) []model.Event {
	f.t.Helper()
	var out []model.Event
	if err := f.db.Read(context.Background(), func(tx *store.Tx) error {
		evs, _, err := tx.EventsAfter("", 0, 10000)
		for _, e := range evs {
			if e.Type == typ {
				out = append(out, e)
			}
		}
		return err
	}); err != nil {
		f.t.Fatal(err)
	}
	return out
}

// tick runs one tick and waits for the executors it started.
func (f *fixture) tick() int {
	f.t.Helper()
	n, err := f.s.TickOnce(context.Background())
	if err != nil {
		f.t.Fatalf("tick: %v", err)
	}
	f.s.Wait()
	return n
}

// commitOnBranch creates branch from main with one commit writing file.
func (f *fixture) commitOnBranch(branch, file, content string, from string) string {
	f.t.Helper()
	if from == "" {
		from = f.base
	}
	wt := filepath.Join(f.t.TempDir(), "wt")
	git(f.t, f.repo, "worktree", "add", "-q", "-b", branch, wt, from)
	writeFile(f.t, filepath.Join(wt, file), content)
	git(f.t, wt, "add", "-A")
	git(f.t, wt, "commit", "-q", "-m", "task "+branch)
	head := git(f.t, wt, "rev-parse", "HEAD")
	git(f.t, f.repo, "worktree", "remove", "--force", wt)
	return head
}

func ops(req api.ReportRequest) []string {
	var out []string
	for _, c := range req.Changes {
		out = append(out, c.Op)
	}
	return out
}

func changeData[T any](t *testing.T, c api.Change) T {
	t.Helper()
	var v T
	if err := json.Unmarshal(c.Data, &v); err != nil {
		t.Fatalf("decode %s: %v", c.Op, err)
	}
	return v
}
