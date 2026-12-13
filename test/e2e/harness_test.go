package e2e

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/mcp"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/test/e2e/scenario"
)

var bins struct{ accordd, accord, fake string }

func TestMain(m *testing.M) {
	dir, err := os.MkdirTemp("", "accord-e2e-bin-")
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	bins.accordd = filepath.Join(dir, "accordd")
	bins.accord = filepath.Join(dir, "accord")
	bins.fake = filepath.Join(dir, "fakeworker")
	for out, pkg := range map[string]string{bins.accordd: "./cmd/accordd", bins.accord: "./cmd/accord", bins.fake: "./test/e2e/fakeworker"} {
		cmd := exec.Command("go", "build", "-o", out, pkg)
		cmd.Dir = "../.."
		if b, err := cmd.CombinedOutput(); err != nil {
			fmt.Fprintf(os.Stderr, "go build %s: %v\n%s\n", pkg, err, b)
			os.RemoveAll(dir)
			os.Exit(1)
		}
	}
	code := m.Run()
	os.RemoveAll(dir)
	os.Exit(code)
}

// ------------------------------------------------------------------ environment

// env is one accordd instance with its data dir, a git repository to work on
// and a fake-worker scenario.
type env struct {
	t        *testing.T
	root     string
	home     string
	repo     string
	scPath   string
	logPath  string
	cmd      *exec.Cmd
	done     chan struct{}
	objID    string
	baseCfg  model.Config
	gitEnv   []string
	scenario *scenario.Scenario
}

// newEnv writes config + scenario, creates the repository, starts accordd.
// mut may adjust the configuration before it is written.
func newEnv(t *testing.T, sc *scenario.Scenario, mut func(*model.Config)) *env {
	t.Helper()
	root := t.TempDir()
	e := &env{t: t, root: root, home: filepath.Join(root, "home"), repo: filepath.Join(root, "repo"),
		scPath: filepath.Join(root, "scn", "scenario.json"), logPath: filepath.Join(root, "accordd.log"), scenario: sc}
	userHome := filepath.Join(root, "userhome")
	for _, d := range []string{e.home, userHome} {
		must(t, os.MkdirAll(d, 0o700))
	}
	must(t, os.WriteFile(filepath.Join(userHome, "gitconfig"), nil, 0o644))
	e.gitEnv = []string{"HOME=" + userHome, "GIT_CONFIG_GLOBAL=" + filepath.Join(userHome, "gitconfig"), "GIT_CONFIG_NOSYSTEM=1",
		"GIT_TERMINAL_PROMPT=0", "PATH=" + os.Getenv("PATH")}
	must(t, sc.Write(e.scPath))
	must(t, os.MkdirAll(filepath.Join(scenario.StateDir(e.scPath), "gates"), 0o755))

	cfg := model.DefaultConfig()
	cfg.Providers = map[string]model.ProviderConfig{}
	cfg.Profiles = map[string]model.ModelProfile{}
	for _, p := range []string{"claude", "codex"} {
		cfg.Providers[p] = model.ProviderConfig{Kind: "script", Binary: bins.fake, Args: []string{"--provider", p},
			Env: map[string]string{scenario.EnvVar: e.scPath}}
		cfg.Profiles[p] = model.ModelProfile{Provider: p}
	}
	cfg.Limits.JobTimeout = model.Duration(5 * time.Minute)
	if mut != nil {
		mut(&cfg)
	}
	e.baseCfg = cfg
	b, err := json.MarshalIndent(cfg, "", "  ")
	must(t, err)
	must(t, os.WriteFile(filepath.Join(e.home, "config.json"), b, 0o600))

	e.makeRepo()
	e.start()
	return e
}

func must(t testing.TB, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}

func (e *env) start() {
	t := e.t
	logf, err := os.OpenFile(e.logPath, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
	must(t, err)
	e.cmd = exec.Command(bins.accordd, "--home", e.home, "--tick", "100ms")
	e.cmd.Env = append(append([]string{}, e.gitEnv...), "ACCORD_HOME="+e.home)
	e.cmd.Stdout, e.cmd.Stderr = logf, logf
	must(t, e.cmd.Start())
	e.done = make(chan struct{})
	go func() { e.cmd.Wait(); logf.Close(); close(e.done) }()
	t.Cleanup(e.stop)
	deadline := time.Now().Add(15 * time.Second)
	for {
		if _, _, err := e.cli("status"); err == nil {
			return
		}
		select {
		case <-e.done:
			t.Fatalf("accordd exited at startup:\n%s", e.logTail(40))
		default:
		}
		if time.Now().After(deadline) {
			t.Fatalf("accordd did not come up:\n%s", e.logTail(40))
		}
		time.Sleep(50 * time.Millisecond)
	}
}

func (e *env) stop() {
	if e.cmd == nil || e.cmd.Process == nil {
		return
	}
	select {
	case <-e.done:
	default:
		_ = e.cmd.Process.Signal(syscall.SIGTERM)
		select {
		case <-e.done:
		case <-time.After(15 * time.Second):
			_ = e.cmd.Process.Kill()
			<-e.done
		}
	}
	if e.t.Failed() && os.Getenv("ACCORD_E2E_VERBOSE") != "" {
		e.t.Logf("accordd log:\n%s", e.logTail(80))
	}
}

func (e *env) logTail(n int) string {
	b, _ := os.ReadFile(e.logPath)
	lines := strings.Split(strings.TrimRight(string(b), "\n"), "\n")
	if len(lines) > n {
		lines = lines[len(lines)-n:]
	}
	return strings.Join(lines, "\n")
}

// ------------------------------------------------------------------ CLI access

// cli runs the accord client against this instance.
func (e *env) cli(args ...string) (string, string, error) {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, bins.accord, args...)
	cmd.Env = append(append([]string{}, e.gitEnv...), "ACCORD_HOME="+e.home)
	var so, se bytes.Buffer
	cmd.Stdout, cmd.Stderr = &so, &se
	err := cmd.Run()
	return so.String(), se.String(), err
}

func (e *env) must(args ...string) string {
	e.t.Helper()
	so, se, err := e.cli(args...)
	if err != nil {
		e.t.Fatalf("accord %s: %v\nstdout: %s\nstderr: %s", strings.Join(args, " "), err, so, se)
	}
	return so
}

func (e *env) getJSON(v any, args ...string) {
	e.t.Helper()
	out := e.must(args...)
	if err := json.Unmarshal([]byte(out), v); err != nil {
		e.t.Fatalf("accord %s: bad JSON: %v\n%s", strings.Join(args, " "), err, out)
	}
}

// tryJSON is getJSON without failing; it reports success.
func (e *env) tryJSON(v any, args ...string) bool {
	so, _, err := e.cli(args...)
	return err == nil && json.Unmarshal([]byte(so), v) == nil
}

func (e *env) overview() board.OverviewView {
	e.t.Helper()
	var v board.OverviewView
	e.getJSON(&v, "board", e.objID, "overview")
	return v
}

func (e *env) acceptance() board.AcceptanceView {
	e.t.Helper()
	var v board.AcceptanceView
	e.getJSON(&v, "board", e.objID, "acceptance")
	return v
}

func (e *env) work() board.WorkView {
	e.t.Helper()
	var v board.WorkView
	e.getJSON(&v, "board", e.objID, "work")
	return v
}

func (e *env) snapshot() *api.Snapshot {
	e.t.Helper()
	var s api.Snapshot
	e.getJSON(&s, "snapshot", e.objID)
	return &s
}

func (e *env) activity() *api.Activity {
	e.t.Helper()
	var a api.Activity
	e.getJSON(&a, "activity", e.objID)
	return &a
}

func (e *env) questions(all bool) []mcpQuestion {
	e.t.Helper()
	args := []string{"questions", e.objID}
	if all {
		args = append(args, "--all")
	}
	var qs []mcpQuestion
	e.getJSON(&qs, args...)
	return qs
}

type mcpQuestion = mcp.QuestionInfo

// trace returns the fake workers' trace, in completion order.
func (e *env) trace() []scenario.TraceLine {
	b, _ := os.ReadFile(scenario.TraceFile(e.scPath))
	var out []scenario.TraceLine
	for _, l := range strings.Split(strings.TrimSpace(string(b)), "\n") {
		if l == "" {
			continue
		}
		var tl scenario.TraceLine
		if err := json.Unmarshal([]byte(l), &tl); err != nil {
			e.t.Fatalf("bad trace line %q: %v", l, err)
		}
		out = append(out, tl)
	}
	return out
}

func (e *env) traceFor(job string) []scenario.TraceLine {
	var out []scenario.TraceLine
	for _, tl := range e.trace() {
		if tl.Job == job && tl.Mode == "ok" {
			out = append(out, tl)
		}
	}
	return out
}

func (e *env) openGate(name string) {
	must(e.t, os.WriteFile(filepath.Join(scenario.StateDir(e.scPath), "gates", name), []byte("open"), 0o644))
}

// ------------------------------------------------------------------ objective

// startObjective creates the objective with the given criteria
// (parseCriterion syntax) and returns its ID.
func (e *env) startObjective(title string, criteria ...string) string {
	e.t.Helper()
	args := []string{"objective", "create", "--title", title, "--description", "Build a tiny key=value toolkit in shell.", "--repo", e.repo}
	for _, c := range criteria {
		args = append(args, "--criterion", c)
	}
	e.must(args...)
	var objs []mcp.ObjectiveSummary
	e.getJSON(&objs, "objective", "list")
	if len(objs) != 1 {
		e.t.Fatalf("want 1 objective, got %d", len(objs))
	}
	e.objID = objs[0].ID
	return e.objID
}

// ------------------------------------------------------------------ waiting & diagnostics

// waitUntil polls cond every 100ms until it is true; on timeout the test
// fails with a diagnostic dump.
func (e *env) waitUntil(what string, timeout time.Duration, cond func() bool) {
	e.t.Helper()
	deadline := time.Now().Add(timeout)
	for {
		if cond() {
			return
		}
		if time.Now().After(deadline) {
			e.t.Fatalf("timed out after %s waiting for: %s\n%s", timeout, what, e.diagnostics())
		}
		time.Sleep(100 * time.Millisecond)
	}
}

func (e *env) waitState(state string, timeout time.Duration) {
	e.t.Helper()
	e.waitUntil("objective state "+state, timeout, func() bool {
		var v board.OverviewView
		return e.tryJSON(&v, "board", e.objID, "overview") && v.State == state
	})
}

func (e *env) waitCompleted(timeout time.Duration) {
	e.t.Helper()
	e.waitUntil("objective completed", timeout, func() bool {
		var v board.OverviewView
		if !e.tryJSON(&v, "board", e.objID, "overview") {
			return false
		}
		switch v.State {
		case model.ObjFailed, model.ObjCancelled:
			e.t.Fatalf("objective went %s (%s)\n%s", v.State, v.StatusReason, e.diagnostics())
		case model.ObjWaitingInput:
			e.t.Fatalf("objective is waiting for input unexpectedly\n%s", e.diagnostics())
		}
		return v.State == model.ObjCompleted
	})
}

func (e *env) waitQuestion(timeout time.Duration, pred func(mcpQuestion) bool) mcpQuestion {
	e.t.Helper()
	var found mcpQuestion
	e.waitUntil("an open question", timeout, func() bool {
		var qs []mcpQuestion
		if !e.tryJSON(&qs, "questions", e.objID) {
			return false
		}
		for _, q := range qs {
			if pred == nil || pred(q) {
				found = q
				return true
			}
		}
		return false
	})
	return found
}

func (e *env) diagnostics() string {
	var b strings.Builder
	so, se, err := e.cli("--pretty", "board", e.objID, "overview")
	fmt.Fprintf(&b, "---- accord board overview (err=%v)\n%s%s\n", err, so, se)
	so, se, err = e.cli("--pretty", "activity", e.objID)
	if len(so) > 6000 {
		so = so[:3000] + "\n...\n" + so[len(so)-3000:]
	}
	fmt.Fprintf(&b, "---- accord activity (err=%v)\n%s%s\n", err, so, se)
	fmt.Fprintf(&b, "---- fake worker trace\n")
	for _, tl := range e.trace() {
		fmt.Fprintf(&b, "  %s/%s %s session=%s resume=%v key=%s mode=%s verdict=%s result=%s\n", tl.Job, tl.Provider, tl.Persona, tl.Session, tl.Resume, tl.TaskKey, tl.Mode, tl.Verdict, tl.Result)
	}
	fmt.Fprintf(&b, "---- accordd log (tail)\n%s\n", e.logTail(60))
	return b.String()
}

// ------------------------------------------------------------------ git

func (e *env) git(dir string, args ...string) string {
	e.t.Helper()
	out, err := e.gitErr(dir, args...)
	if err != nil {
		e.t.Fatalf("git %s: %v\n%s", strings.Join(args, " "), err, out)
	}
	return out
}

func (e *env) gitErr(dir string, args ...string) (string, error) {
	cmd := exec.Command("git", args...)
	cmd.Dir = dir
	cmd.Env = e.gitEnv
	out, err := cmd.CombinedOutput()
	return strings.TrimSpace(string(out)), err
}

// repoState captures what the user can see of their checkout.
type repoState struct{ Head, Branch, Status, MainTree string }

func (e *env) repoState() repoState {
	return repoState{
		Head:     e.git(e.repo, "rev-parse", "HEAD"),
		Branch:   e.git(e.repo, "rev-parse", "--abbrev-ref", "HEAD"),
		Status:   e.git(e.repo, "status", "--porcelain"),
		MainTree: e.git(e.repo, "ls-tree", "-r", "HEAD"),
	}
}

// ------------------------------------------------------------------ record helpers

func decode[T any](r model.Record) T {
	var v T
	if err := json.Unmarshal(r.Data, &v); err != nil {
		panic(fmt.Sprintf("decode %s %s: %v", r.Kind, r.ID, err))
	}
	return v
}

func recordsOf(s *api.Snapshot, kind model.Kind) []model.Record {
	var out []model.Record
	for _, r := range s.Records {
		if r.Kind == kind {
			out = append(out, r)
		}
	}
	sort.SliceStable(out, func(i, j int) bool { return out[i].CreatedAt.Before(out[j].CreatedAt) })
	return out
}

func (e *env) history(id string) *api.RecordWithHistory {
	e.t.Helper()
	var r api.RecordWithHistory
	e.getJSON(&r, "record", id, "--history")
	return &r
}
