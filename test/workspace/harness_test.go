// Package workspace holds black-box system tests of the Accord workspace:
// they build the real accordd and accord binaries, run real accordd processes
// on temporary homes and talk to them only through the Unix-socket client
// (internal/rpc), the accord CLI and the accord MCP wrapper. Nothing here
// imports the coordinator, scheduler or store.
package workspace

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/rpc"
)

var (
	accorddBin string
	accordBin  string
	fakeBin    string
)

func TestMain(m *testing.M) {
	code := func() int {
		_, file, _, _ := runtime.Caller(0)
		root := filepath.Join(filepath.Dir(file), "..", "..")
		dir, err := os.MkdirTemp("", "accord-wsbin")
		if err != nil {
			fmt.Fprintln(os.Stderr, "mkdtemp:", err)
			return 2
		}
		defer os.RemoveAll(dir)
		for _, b := range []struct {
			out *string
			pkg string
		}{
			{&accorddBin, "./cmd/accordd"},
			{&accordBin, "./cmd/accord"},
			{&fakeBin, "./test/workspace/fakeworker"},
		} {
			*b.out = filepath.Join(dir, filepath.Base(b.pkg))
			cmd := exec.Command("go", "build", "-o", *b.out, b.pkg)
			cmd.Dir = root
			if out, err := cmd.CombinedOutput(); err != nil {
				fmt.Fprintf(os.Stderr, "go build %s: %v\n%s\n", b.pkg, err, out)
				return 2
			}
		}
		return m.Run()
	}()
	os.Exit(code)
}

// ---------------------------------------------------------------- temp dirs

// shortTemp returns a fresh temp directory with a short path (Unix socket
// paths are limited to ~100 bytes) that is removed when the test ends.
func shortTemp(t *testing.T) string {
	t.Helper()
	dir, err := os.MkdirTemp("", "acw")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(dir) })
	return dir
}

func gitEnv() []string {
	return append(os.Environ(),
		"GIT_AUTHOR_NAME=Test", "GIT_AUTHOR_EMAIL=test@example.com",
		"GIT_COMMITTER_NAME=Test", "GIT_COMMITTER_EMAIL=test@example.com",
		"GIT_CONFIG_GLOBAL=/dev/null", "GIT_CONFIG_SYSTEM=/dev/null",
	)
}

// newRepo creates a temp git repository with one commit on branch main.
func newRepo(t *testing.T) string {
	t.Helper()
	dir := shortTemp(t)
	run := func(args ...string) {
		cmd := exec.Command("git", args...)
		cmd.Dir = dir
		cmd.Env = gitEnv()
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("git %v: %v\n%s", args, err, out)
		}
	}
	run("init", "-q", "-b", "main")
	if err := os.WriteFile(filepath.Join(dir, "README.md"), []byte("# demo\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	run("add", "-A")
	run("commit", "-q", "-m", "initial")
	return dir
}

// ---------------------------------------------------------------- daemon

type daemon struct {
	t       *testing.T
	home    string
	sock    string
	args    []string
	logPath string

	mu   sync.Mutex
	cmd  *exec.Cmd
	done chan struct{}
	cl   *rpc.Client
}

// newHome returns an empty short data directory.
func newHome(t *testing.T) string { return filepath.Join(shortTemp(t), "h") }

// startDaemon starts accordd on home ("" = a fresh home) with a fast
// scheduler tick plus extra flags, and waits until it answers.
func startDaemon(t *testing.T, home string, extra ...string) *daemon {
	t.Helper()
	if home == "" {
		home = newHome(t)
	}
	d := &daemon{t: t, home: home, sock: filepath.Join(home, "accord.sock"), args: extra,
		logPath: filepath.Join(shortTemp(t), "accordd.log")}
	d.start()
	t.Cleanup(d.stop)
	return d
}

func (d *daemon) start() {
	d.t.Helper()
	logf, err := os.OpenFile(d.logPath, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o600)
	if err != nil {
		d.t.Fatal(err)
	}
	defer logf.Close()
	args := append([]string{"--home", d.home, "--tick", "100ms"}, d.args...)
	cmd := exec.Command(accorddBin, args...)
	cmd.Stderr = logf
	cmd.Stdout = logf
	cmd.Env = gitEnv()
	if err := cmd.Start(); err != nil {
		d.t.Fatal(err)
	}
	done := make(chan struct{})
	go func() { cmd.Wait(); close(done) }()
	d.mu.Lock()
	d.cmd, d.done = cmd, done
	d.mu.Unlock()
	deadline := time.Now().Add(20 * time.Second)
	for time.Now().Before(deadline) {
		select {
		case <-done:
			d.t.Fatalf("accordd exited during startup (%v); log:\n%s", cmd.ProcessState, d.log())
		default:
		}
		if cl, err := rpc.Dial(d.socketPath()); err == nil {
			_, err := cl.Status(context.Background(), api.Credential{})
			if err == nil {
				d.mu.Lock()
				d.cl = cl
				d.mu.Unlock()
				return
			}
			cl.Close()
		}
		time.Sleep(20 * time.Millisecond)
	}
	d.t.Fatalf("accordd did not become ready; log:\n%s", d.log())
}

// socketPath is where the daemon listens: <home>/accord.sock unless the home
// path is too long, in which case accordd records the real path in
// <home>/socket.path.
func (d *daemon) socketPath() string {
	if b, err := os.ReadFile(filepath.Join(d.home, "socket.path")); err == nil {
		if s := strings.TrimSpace(string(b)); s != "" {
			return s
		}
	}
	return filepath.Join(d.home, "accord.sock")
}

// execAccordd builds (without starting) an accordd command on home.
func execAccordd(home string, extra ...string) *exec.Cmd {
	cmd := exec.Command(accorddBin, append([]string{"--home", home}, extra...)...)
	cmd.Env = gitEnv()
	return cmd
}

func (d *daemon) log() string {
	b, _ := os.ReadFile(d.logPath)
	return string(b)
}

// C returns the daemon's shared RPC client.
func (d *daemon) C() *rpc.Client {
	d.mu.Lock()
	defer d.mu.Unlock()
	return d.cl
}

// dial opens an independent client connection pool.
func (d *daemon) dial() *rpc.Client {
	d.t.Helper()
	cl, err := rpc.Dial(d.socketPath())
	if err != nil {
		d.t.Fatalf("dial %s: %v", d.socketPath(), err)
	}
	d.t.Cleanup(func() { cl.Close() })
	return cl
}

func (d *daemon) pid() int {
	d.mu.Lock()
	defer d.mu.Unlock()
	return d.cmd.Process.Pid
}

func (d *daemon) alive() bool {
	d.mu.Lock()
	done := d.done
	d.mu.Unlock()
	if done == nil {
		return false
	}
	select {
	case <-done:
		return false
	default:
		return true
	}
}

// waitExit waits for the process to exit and returns its state.
func (d *daemon) waitExit(timeout time.Duration) (*os.ProcessState, bool) {
	d.mu.Lock()
	done, cmd := d.done, d.cmd
	d.mu.Unlock()
	select {
	case <-done:
		return cmd.ProcessState, true
	case <-time.After(timeout):
		return nil, false
	}
}

// kill9 SIGKILLs the daemon (no cleanup runs) and waits for it to be gone.
func (d *daemon) kill9() {
	d.t.Helper()
	d.mu.Lock()
	cmd, cl := d.cmd, d.cl
	d.mu.Unlock()
	if cmd == nil || !d.alive() {
		return
	}
	cmd.Process.Signal(syscall.SIGKILL)
	if _, ok := d.waitExit(10 * time.Second); !ok {
		d.t.Fatal("accordd did not die after SIGKILL")
	}
	if cl != nil {
		cl.Close()
	}
}

// term sends SIGTERM and waits (up to timeout) for a graceful exit.
func (d *daemon) term(timeout time.Duration) (*os.ProcessState, bool) {
	d.t.Helper()
	d.mu.Lock()
	cmd := d.cmd
	d.mu.Unlock()
	cmd.Process.Signal(syscall.SIGTERM)
	st, ok := d.waitExit(timeout)
	if ok {
		d.mu.Lock()
		if d.cl != nil {
			d.cl.Close()
		}
		d.mu.Unlock()
	}
	return st, ok
}

// restart starts a new accordd process on the same home (the old one must be
// dead).
func (d *daemon) restart(extra ...string) {
	d.t.Helper()
	if d.alive() {
		d.t.Fatal("restart: previous accordd still alive")
	}
	if extra != nil {
		d.args = extra
	}
	d.start()
}

func (d *daemon) stop() {
	d.mu.Lock()
	cmd, cl := d.cmd, d.cl
	d.mu.Unlock()
	if cmd == nil || !d.alive() {
		return
	}
	cmd.Process.Signal(syscall.SIGTERM)
	if _, ok := d.waitExit(15 * time.Second); !ok {
		cmd.Process.Signal(syscall.SIGKILL)
		d.waitExit(5 * time.Second)
	}
	if cl != nil {
		cl.Close()
	}
}

// ---------------------------------------------------------------- api helpers

var ctx = context.Background()

func mustJSON(v any) json.RawMessage {
	b, err := json.Marshal(v)
	if err != nil {
		panic(err)
	}
	return b
}

func intp(n int) *int { return &n }

// createObjective creates an objective through the client and returns its ID.
func createObjective(t *testing.T, c *rpc.Client, repo, requestID string, criteria ...string) (string, *api.Receipt) {
	t.Helper()
	if requestID == "" {
		requestID = "create-" + fmt.Sprint(time.Now().UnixNano())
	}
	oc := api.ObjectiveCreate{Title: "Objective " + requestID, Description: "system test objective", RepoPath: repo}
	for _, text := range criteria {
		oc.Criteria = append(oc.Criteria, model.Criterion{Text: text, Required: true, Check: model.CheckSystem})
	}
	rc, err := c.Report(ctx, api.Credential{}, api.ReportRequest{
		RequestID: requestID,
		Changes:   []api.Change{{Op: api.OpObjectiveCreate, Data: mustJSON(oc)}},
	})
	if err != nil {
		t.Fatalf("objective.create: %v", err)
	}
	if rc.ObjectiveID == "" {
		t.Fatalf("objective.create returned no objective id: %+v", rc)
	}
	return rc.ObjectiveID, rc
}

func addCriterion(c *rpc.Client, obj, requestID, text string) (*api.Receipt, error) {
	return c.Report(ctx, api.Credential{}, api.ReportRequest{
		RequestID: requestID, ObjectiveID: obj,
		Changes: []api.Change{{Op: api.OpCriterionAdd, Data: mustJSON(model.Criterion{Text: text, Required: true, Check: model.CheckSystem})}},
	})
}

func updateCriterion(c *rpc.Client, obj, id, requestID, text string, expRev int) (*api.Receipt, error) {
	return c.Report(ctx, api.Credential{}, api.ReportRequest{
		RequestID: requestID, ObjectiveID: obj,
		Changes: []api.Change{{Op: api.OpCriterionUpdate, ID: id, ExpectedRev: intp(expRev),
			Data: mustJSON(model.Criterion{Text: text, Required: true, Check: model.CheckSystem})}},
	})
}

func openFinding(c *rpc.Client, obj, requestID, title string) (*api.Receipt, error) {
	return c.Report(ctx, api.Credential{}, api.ReportRequest{
		RequestID: requestID, ObjectiveID: obj,
		Changes: []api.Change{{Op: api.OpFindingOpen, Data: mustJSON(api.FindingOpen{
			Title: title, Detail: "detail", Route: model.RouteCode, Severity: model.SeverityNonBlocking, Criteria: []string{},
		})}},
	})
}

// allEvents pages through every event of an objective scope ("" = all) with
// an explicit After position (never touching any cursor).
func allEvents(t testing.TB, c *rpc.Client, scope string) []model.Event {
	t.Helper()
	var out []model.Event
	var after int64
	for {
		a := after
		pg, err := c.Events(ctx, api.Credential{}, api.EventsRequest{Consumer: "test:allevents", ObjectiveID: scope, After: &a, Limit: 500})
		if err != nil {
			t.Fatalf("events: %v", err)
		}
		out = append(out, pg.Events...)
		if !pg.More || len(pg.Events) == 0 {
			return out
		}
		after = pg.NextSeq
	}
}

func snapshot(t testing.TB, c *rpc.Client, obj string) *api.Snapshot {
	t.Helper()
	s, err := c.Snapshot(ctx, api.Credential{}, api.SnapshotRequest{ObjectiveID: obj})
	if err != nil {
		t.Fatalf("snapshot %s: %v", obj, err)
	}
	return s
}

func status(t testing.TB, c *rpc.Client) *api.Status {
	t.Helper()
	s, err := c.Status(ctx, api.Credential{})
	if err != nil {
		t.Fatalf("status: %v", err)
	}
	return s
}

func recordsOfKind(s *api.Snapshot, k model.Kind) []model.Record {
	var out []model.Record
	for _, r := range s.Records {
		if r.Kind == k {
			out = append(out, r)
		}
	}
	return out
}

// expectCode asserts err is an api.Error with the given code.
func expectCode(t testing.TB, err error, code string) *api.Error {
	t.Helper()
	if err == nil {
		t.Fatalf("expected error %q, got success", code)
	}
	var ae *api.Error
	if !errors.As(err, &ae) {
		t.Fatalf("expected api error %q, got %T: %v", code, err, err)
	}
	if ae.Code != code {
		t.Fatalf("expected error code %q, got %q (%s)", code, ae.Code, ae.Message)
	}
	return ae
}

func waitFor(t testing.TB, timeout time.Duration, what string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for {
		if cond() {
			return
		}
		if time.Now().After(deadline) {
			t.Fatalf("timed out after %v waiting for %s", timeout, what)
		}
		time.Sleep(50 * time.Millisecond)
	}
}

// ---------------------------------------------------------------- consistency

// checkSnapshotMatchesEvents verifies a snapshot against the event log: the
// set of records and their revisions must be exactly what the record events up
// to snap.Cursor describe.
func checkSnapshotMatchesEvents(snap *api.Snapshot, events []model.Event) error {
	want := map[string]int{}
	for _, e := range events {
		if e.Seq > snap.Cursor {
			break
		}
		if (e.Type == model.EvRecordCreated || e.Type == model.EvRecordUpdated) && e.RecordID != "" {
			if e.RecordRev > want[e.RecordID] {
				want[e.RecordID] = e.RecordRev
			}
		}
	}
	got := map[string]int{}
	for _, r := range snap.Records {
		got[r.ID] = r.Rev
	}
	var problems []string
	for id, rev := range want {
		g, ok := got[id]
		if !ok {
			problems = append(problems, fmt.Sprintf("record %s (rev %d per events) missing from snapshot", id, rev))
		} else if g != rev {
			problems = append(problems, fmt.Sprintf("record %s rev %d in snapshot, %d per events", id, g, rev))
		}
	}
	for id, rev := range got {
		if _, ok := want[id]; !ok {
			problems = append(problems, fmt.Sprintf("record %s (rev %d) in snapshot but no event up to cursor %d creates it", id, rev, snap.Cursor))
		}
	}
	if len(problems) > 0 {
		if len(problems) > 5 {
			problems = append(problems[:5], fmt.Sprintf("... and %d more", len(problems)-5))
		}
		return fmt.Errorf("snapshot at cursor %d does not match event log: %s", snap.Cursor, strings.Join(problems, "; "))
	}
	return nil
}

// ---------------------------------------------------------------- CLI

type cliResult struct {
	Stdout, Stderr string
	Code           int
}

// runCLI runs `accord --home home args...`.
func runCLI(t testing.TB, home string, args ...string) cliResult {
	t.Helper()
	return runCLIIn(t, home, nil, nil, args...)
}

func runCLIEnv(t testing.TB, home string, env []string, args ...string) cliResult {
	t.Helper()
	return runCLIIn(t, home, nil, env, args...)
}

func runCLIIn(t testing.TB, home string, stdin io.Reader, env []string, args ...string) cliResult {
	t.Helper()
	full := append([]string{"--home", home}, args...)
	cmd := exec.Command(accordBin, full...)
	cmd.Env = append(gitEnv(), env...)
	cmd.Stdin = stdin
	var so, se bytes.Buffer
	cmd.Stdout, cmd.Stderr = &so, &se
	err := cmd.Run()
	code := 0
	if err != nil {
		var ee *exec.ExitError
		if errors.As(err, &ee) {
			code = ee.ExitCode()
		} else {
			t.Fatalf("run accord %v: %v", args, err)
		}
	}
	return cliResult{so.String(), se.String(), code}
}

func (r cliResult) json(t testing.TB, v any) {
	t.Helper()
	if err := json.Unmarshal([]byte(strings.TrimSpace(r.Stdout)), v); err != nil {
		t.Fatalf("cli stdout is not JSON: %v\nstdout: %s\nstderr: %s", err, r.Stdout, r.Stderr)
	}
}

// ---------------------------------------------------------------- fake worker config

type fakeEnv struct {
	dir     string // control directory
	control string // control.json path
}

// writeFakeWorkerConfig writes config.json into home with two script
// providers ("claude" and "codex") that run the fake worker, and returns the
// control handle.
func writeFakeWorkerConfig(t *testing.T, home string) *fakeEnv {
	t.Helper()
	if err := os.MkdirAll(home, 0o700); err != nil {
		t.Fatal(err)
	}
	fe := &fakeEnv{dir: shortTemp(t)}
	fe.control = filepath.Join(fe.dir, "control.json")
	fe.setControl(t, map[string]any{})
	prov := func() map[string]any {
		return map[string]any{"kind": "script", "binary": fakeBin, "env": map[string]string{"ACCORD_FAKE_CONTROL": fe.control}}
	}
	cfg := map[string]any{
		"providers": map[string]any{"claude": prov(), "codex": prov()},
	}
	b, _ := json.MarshalIndent(cfg, "", "  ")
	if err := os.WriteFile(filepath.Join(home, "config.json"), b, 0o600); err != nil {
		t.Fatal(err)
	}
	return fe
}

func (fe *fakeEnv) setControl(t testing.TB, v map[string]any) {
	t.Helper()
	b, _ := json.Marshal(v)
	tmp := fe.control + ".tmp"
	if err := os.WriteFile(tmp, b, 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(tmp, fe.control); err != nil {
		t.Fatal(err)
	}
}

type workerRun struct {
	Kind     string `json:"kind"`
	PID      int    `json:"pid"`
	Provider string `json:"provider"`
	Session  string `json:"session"`
	Resume   bool   `json:"resume"`
	WorkDir  string `json:"work_dir"`
}

func (fe *fakeEnv) runs(t testing.TB) []workerRun {
	t.Helper()
	b, err := os.ReadFile(filepath.Join(fe.dir, "runs.jsonl"))
	if err != nil {
		return nil
	}
	var out []workerRun
	sc := bufio.NewScanner(bytes.NewReader(b))
	for sc.Scan() {
		var r workerRun
		if json.Unmarshal(sc.Bytes(), &r) == nil {
			out = append(out, r)
		}
	}
	return out
}

func (fe *fakeEnv) runsOf(t testing.TB, kind string) int {
	n := 0
	for _, r := range fe.runs(t) {
		if r.Kind == kind {
			n++
		}
	}
	return n
}

// hungPID returns the pid of the worker hung on kind, or 0.
func (fe *fakeEnv) hungPID(kind string) int {
	b, err := os.ReadFile(filepath.Join(fe.dir, "hung-"+kind+".pid"))
	if err != nil {
		return 0
	}
	var pid int
	fmt.Sscan(string(b), &pid)
	return pid
}

func processAlive(pid int) bool {
	if pid <= 0 {
		return false
	}
	// A zombie still answers signal 0; read the state from /proc instead.
	b, err := os.ReadFile(fmt.Sprintf("/proc/%d/stat", pid))
	if err != nil {
		return false
	}
	s := string(b)
	if i := strings.LastIndex(s, ")"); i >= 0 && i+2 < len(s) {
		return s[i+2] != 'Z' && s[i+2] != 'X'
	}
	return true
}

func killProcess(pid int) {
	if pid > 0 {
		syscall.Kill(-pid, syscall.SIGKILL) // its process group (the provider sets Setpgid)
		syscall.Kill(pid, syscall.SIGKILL)
	}
}

// objectiveState returns state, phase and readiness of an objective record.
func objectiveState(t testing.TB, c *rpc.Client, obj string) (state string, phase model.Phase, readiness model.Readiness) {
	t.Helper()
	rh, err := c.GetRecord(ctx, api.Credential{}, api.GetRecordRequest{ID: obj})
	if err != nil {
		t.Fatalf("get objective: %v", err)
	}
	var o model.Objective
	if err := json.Unmarshal(rh.Record.Data, &o); err != nil {
		t.Fatalf("decode objective: %v", err)
	}
	return rh.Record.State, o.Phase, o.Readiness
}

func waitObjectiveCompleted(t testing.TB, c *rpc.Client, obj string, timeout time.Duration) {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for {
		st, phase, ready := objectiveState(t, c, obj)
		if st == model.ObjCompleted {
			if ready != model.Ready {
				t.Fatalf("objective completed with readiness %q", ready)
			}
			return
		}
		switch st {
		case model.ObjFailed, model.ObjCancelled, model.ObjBlocked:
			t.Fatalf("objective ended in state %s (phase %s)", st, phase)
		}
		if time.Now().After(deadline) {
			act, _ := c.Activity(ctx, api.Credential{}, obj)
			dump, _ := json.Marshal(act)
			t.Fatalf("objective not completed after %v: state=%s phase=%s\nactivity: %s", timeout, st, phase, dump)
		}
		time.Sleep(100 * time.Millisecond)
	}
}
