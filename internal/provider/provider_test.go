package provider

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// The test binary doubles as a fake CLI: when ACCORD_FAKE_CLI is set it
// records argv/stdin/env to ACCORD_FAKE_RECORD and prints canned output.
func TestMain(m *testing.M) {
	if mode := os.Getenv("ACCORD_FAKE_CLI"); mode != "" {
		os.Exit(fakeCLI(mode))
	}
	killGrace = time.Second
	os.Exit(m.Run())
}

type fakeRecord struct {
	Args  []string `json:"args"`
	Stdin string   `json:"stdin"`
	Env   []string `json:"env"`
	Dir   string   `json:"dir"`
}

func fakeCLI(mode string) int {
	stdin, _ := io.ReadAll(os.Stdin)
	dir, _ := os.Getwd()
	rec := fakeRecord{Args: os.Args[1:], Stdin: string(stdin), Env: os.Environ(), Dir: dir}
	b, _ := json.Marshal(rec)
	_ = os.WriteFile(os.Getenv("ACCORD_FAKE_RECORD"), b, 0o600)
	switch mode {
	case "claude-ok":
		fmt.Println(`{"type":"result","subtype":"success","is_error":false,"result":"done.\n` +
			"```json\\n{\\\"summary\\\":\\\"ok\\\",\\\"verdict\\\":\\\"approve\\\"}\\n```" +
			`","session_id":"sess-from-cli","total_cost_usd":0.25,"usage":{"input_tokens":10,"cache_creation_input_tokens":5,"cache_read_input_tokens":100,"output_tokens":7}}`)
	case "claude-structured":
		fmt.Println(`{"type":"result","subtype":"success","is_error":false,"result":"","session_id":"s2","total_cost_usd":0.1,"structured_output":{"summary":"structured"},"usage":{}}`)
	case "claude-error":
		fmt.Println(`{"type":"result","subtype":"error_max_turns","is_error":true,"result":"","session_id":"s3","total_cost_usd":0.5,"usage":{}}`)
		return 1
	case "claude-garbage":
		fmt.Println("not json at all")
	case "crash":
		fmt.Fprintln(os.Stderr, "boom: something broke")
		return 3
	case "codex-ok":
		last := ""
		for i, a := range os.Args {
			if a == "-o" && i+1 < len(os.Args) {
				last = os.Args[i+1]
			}
		}
		fmt.Println(`{"type":"thread.started","thread_id":"thread-123"}`)
		fmt.Println(`{"type":"turn.started"}`)
		fmt.Println(`{"type":"item.completed","item":{"id":"item_0","type":"reasoning","text":"thinking"}}`)
		fmt.Println(`{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"from stream"}}`)
		fmt.Println(`{"type":"turn.completed","usage":{"input_tokens":1000,"cached_input_tokens":800,"output_tokens":50}}`)
		if last != "" {
			_ = os.WriteFile(last, []byte(`Here: {"summary":"codex","verdict":"challenge"}`), 0o600)
		}
	case "codex-fail":
		fmt.Println(`{"type":"thread.started","thread_id":"thread-9"}`)
		fmt.Println(`{"type":"turn.failed","error":{"message":"rate limited"}}`)
		return 1
	case "script-envelope":
		fmt.Printf(`{"session_id":"script-sess","final":"result {\"summary\":\"s\"}","cost_usd":1.5,"input_tokens":3}`)
	case "script-plain":
		fmt.Print("plain text final\n{\"summary\":\"plain\"}\n")
	}
	return 0
}

type fake struct {
	t      *testing.T
	record string
}

func newFake(t *testing.T, kind, mode string) (Provider, *fake) {
	t.Helper()
	f := &fake{t: t, record: filepath.Join(t.TempDir(), "record.json")}
	p, err := New("p-"+kind, model.ProviderConfig{
		Kind:   kind,
		Binary: os.Args[0],
		Env:    map[string]string{"ACCORD_FAKE_CLI": mode, "ACCORD_FAKE_RECORD": f.record, "GORACE": "atexit_sleep_ms=0"},
	})
	if err != nil {
		t.Fatal(err)
	}
	return p, f
}

func (f *fake) get() fakeRecord {
	f.t.Helper()
	b, err := os.ReadFile(f.record)
	if err != nil {
		f.t.Fatalf("fake did not record: %v", err)
	}
	var r fakeRecord
	if err := json.Unmarshal(b, &r); err != nil {
		f.t.Fatal(err)
	}
	return r
}

func (r fakeRecord) env(k string) (string, bool) {
	for _, kv := range r.Env {
		if a, b, ok := strings.Cut(kv, "="); ok && a == k {
			return b, true
		}
	}
	return "", false
}

// flagValues returns the values following flag up to the next "--" option.
func flagValues(args []string, flag string) []string {
	i := slices.Index(args, flag)
	if i < 0 {
		return nil
	}
	var out []string
	for _, a := range args[i+1:] {
		if strings.HasPrefix(a, "--") {
			break
		}
		out = append(out, a)
	}
	return out
}

func flagValue(args []string, flag string) string {
	v := flagValues(args, flag)
	if len(v) == 0 {
		return ""
	}
	return v[0]
}

func TestClaudeNewSessionReadOnly(t *testing.T) {
	t.Setenv("ANTHROPIC_API_KEY", "sk-test")
	t.Setenv("ACCORD_UNRELATED_SECRET", "hunter2")
	p, f := newFake(t, "claude", "claude-ok")
	work := t.TempDir()
	logPath := filepath.Join(t.TempDir(), "logs", "run.log")
	res, err := p.Run(context.Background(), Invocation{
		SessionID: "11111111-2222-3333-4444-555555555555", WorkDir: work,
		Prompt: "do the thing", SystemPrompt: "You are the architect.",
		Model: "opus", Effort: "high", Access: AccessReadOnly,
		DenyShell:    []string{"rm -rf"},
		OutputSchema: json.RawMessage(`{ "type": "object" }`),
		Env:          map[string]string{"EXTRA": "1"},
		LogPath:      logPath,
	})
	if err != nil {
		t.Fatal(err)
	}
	r := f.get()
	a := r.Args
	if a[0] != "-p" || flagValue(a, "--output-format") != "json" {
		t.Fatalf("args: %q", a)
	}
	if flagValue(a, "--session-id") != "11111111-2222-3333-4444-555555555555" || slices.Contains(a, "--resume") {
		t.Fatalf("session args: %q", a)
	}
	if flagValue(a, "--model") != "opus" || flagValue(a, "--effort") != "high" {
		t.Fatalf("model args: %q", a)
	}
	if flagValue(a, "--permission-mode") != "dontAsk" || flagValue(a, "--json-schema") != `{"type":"object"}` {
		t.Fatalf("args: %q", a)
	}
	if sp := flagValue(a, "--append-system-prompt"); !strings.Contains(sp, "You are the architect.") || !strings.Contains(sp, "git push") {
		t.Fatalf("system prompt: %q", sp)
	}
	allowed, denied := flagValues(a, "--allowedTools"), flagValues(a, "--disallowedTools")
	for _, want := range []string{"Read", "Grep", "Glob", "Bash(git status:*)", "Bash(ls:*)"} {
		if !slices.Contains(allowed, want) {
			t.Errorf("allowed missing %q: %q", want, allowed)
		}
	}
	for _, bad := range []string{"Edit", "Write", "WebFetch"} {
		if slices.Contains(allowed, bad) {
			t.Errorf("read-only allowed %q", bad)
		}
	}
	for _, want := range []string{"Edit", "Write", "WebFetch", "WebSearch", "Bash(git push:*)", "Bash(rm -rf:*)", "Bash(npm publish:*)"} {
		if !slices.Contains(denied, want) {
			t.Errorf("denied missing %q: %q", want, denied)
		}
	}
	if r.Stdin != "do the thing" || slices.Contains(a, "do the thing") {
		t.Errorf("prompt must go on stdin only")
	}
	if r.Dir != work {
		t.Errorf("dir %q want %q", r.Dir, work)
	}
	if v, _ := r.env("ANTHROPIC_API_KEY"); v != "sk-test" {
		t.Errorf("auth env not passed")
	}
	if v, _ := r.env("EXTRA"); v != "1" {
		t.Errorf("inv.Env not passed")
	}
	if _, ok := r.env("ACCORD_UNRELATED_SECRET"); ok {
		t.Errorf("env not scrubbed")
	}
	if res.SessionID != "sess-from-cli" || res.CostUSD != 0.25 || res.InputTokens != 115 || res.OutputTokens != 7 {
		t.Errorf("result: %+v", res)
	}
	if string(res.Output) != `{"summary":"ok","verdict":"approve"}` {
		t.Errorf("output: %s", res.Output)
	}
	if !strings.HasPrefix(res.Final, "done.") {
		t.Errorf("final: %q", res.Final)
	}
	lb, err := os.ReadFile(logPath)
	if err != nil || !strings.Contains(string(lb), "sess-from-cli") {
		t.Errorf("log not teed: %v %q", err, lb)
	}
	if strings.Contains(string(lb), "sk-test") {
		t.Errorf("env value in log")
	}
}

func TestClaudeResumeWorkspaceWrite(t *testing.T) {
	p, f := newFake(t, "claude", "claude-structured")
	res, err := p.Run(context.Background(), Invocation{
		SessionID: "abc", Resume: true, WorkDir: t.TempDir(), Prompt: "again",
		Access: AccessWorkspaceWrite, AllowShell: []string{"go test", "git commit"},
		ExtraArgs: []string{"--verbose"},
	})
	if err != nil {
		t.Fatal(err)
	}
	a := f.get().Args
	if flagValue(a, "--resume") != "abc" || slices.Contains(a, "--session-id") {
		t.Fatalf("resume args: %q", a)
	}
	allowed, denied := flagValues(a, "--allowedTools"), flagValues(a, "--disallowedTools")
	for _, want := range []string{"Edit", "Write", "Bash(go test:*)", "Bash(git commit:*)"} {
		if !slices.Contains(allowed, want) {
			t.Errorf("allowed missing %q", want)
		}
	}
	if slices.Contains(denied, "Edit") || !slices.Contains(denied, "Bash(git push:*)") {
		t.Errorf("denied: %q", denied)
	}
	if a[len(a)-1] != "--verbose" {
		t.Errorf("extra args not last: %q", a)
	}
	if string(res.Output) != `{"summary":"structured"}` || res.SessionID != "s2" {
		t.Errorf("result %+v", res)
	}
}

func TestClaudeErrors(t *testing.T) {
	p, _ := newFake(t, "claude", "claude-error")
	res, err := p.Run(context.Background(), Invocation{WorkDir: t.TempDir(), Prompt: "x", Access: AccessReadOnly})
	var ee *ExitError
	if !errors.As(err, &ee) || ee.Code != 1 || !strings.Contains(ee.Message, "error_max_turns") {
		t.Fatalf("err = %v", err)
	}
	if res == nil || res.CostUSD != 0.5 || res.SessionID != "s3" {
		t.Fatalf("res = %+v", res)
	}

	p, _ = newFake(t, "claude", "claude-garbage")
	_, err = p.Run(context.Background(), Invocation{WorkDir: t.TempDir(), Prompt: "x"})
	if !errors.Is(err, ErrNoFinal) {
		t.Fatalf("err = %v", err)
	}

	p, _ = newFake(t, "claude", "crash")
	_, err = p.Run(context.Background(), Invocation{WorkDir: t.TempDir(), Prompt: "x"})
	if !errors.As(err, &ee) || ee.Code != 3 || !strings.Contains(ee.Stderr, "boom") {
		t.Fatalf("err = %v", err)
	}
}

func TestCodexNewAndResume(t *testing.T) {
	t.Setenv("OPENAI_API_KEY", "sk-openai")
	p, f := newFake(t, "codex", "codex-ok")
	work := t.TempDir()
	res, err := p.Run(context.Background(), Invocation{
		SessionID: "ignored-for-new", WorkDir: work, Prompt: "implement it",
		SystemPrompt: "You are the implementer.", Model: "gpt-5", Effort: "high",
		Access: AccessWorkspaceWrite, AllowShell: []string{"go test"},
		OutputSchema: json.RawMessage(`{"type":"object"}`),
	})
	if err != nil {
		t.Fatal(err)
	}
	r := f.get()
	a := r.Args
	if a[0] != "exec" || a[len(a)-1] != "-" || slices.Contains(a, "resume") {
		t.Fatalf("args %q", a)
	}
	idx := func(s string) int { return slices.Index(a, s) }
	if a[idx("-s")+1] != "workspace-write" || a[idx("-C")+1] != work || a[idx("-m")+1] != "gpt-5" {
		t.Fatalf("args %q", a)
	}
	for _, want := range []string{"--json", "--skip-git-repo-check", "-o", "--output-schema",
		`model_reasoning_effort="high"`, `approval_policy="never"`, `sandbox_mode="workspace-write"`,
		"sandbox_workspace_write.network_access=false"} {
		if !slices.Contains(a, want) {
			t.Errorf("missing %q in %q", want, a)
		}
	}
	if !strings.HasPrefix(r.Stdin, "You are the implementer.") || !strings.HasSuffix(r.Stdin, "implement it") ||
		!strings.Contains(r.Stdin, "go test") || !strings.Contains(r.Stdin, "git push") {
		t.Errorf("stdin %q", r.Stdin)
	}
	if v, _ := r.env("OPENAI_API_KEY"); v != "sk-openai" {
		t.Errorf("auth env missing")
	}
	if res.SessionID != "thread-123" || res.InputTokens != 1000 || res.OutputTokens != 50 {
		t.Errorf("res %+v", res)
	}
	if string(res.Output) != `{"summary":"codex","verdict":"challenge"}` {
		t.Errorf("output %s (final %q)", res.Output, res.Final)
	}

	// resume, read-only, network
	p, f = newFake(t, "codex", "codex-ok")
	res, err = p.Run(context.Background(), Invocation{
		SessionID: "thread-123", Resume: true, WorkDir: work, Prompt: "fix",
		Access: AccessReadOnly, AllowNetwork: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	a = f.get().Args
	ri := slices.Index(a, "resume")
	if ri < 0 || a[ri+1] != "thread-123" || slices.Index(a, "-s") > ri || a[slices.Index(a, "-s")+1] != "read-only" {
		t.Fatalf("resume args %q", a)
	}
	if slices.Index(a, "--json") < ri || slices.Contains(a, "--output-schema") || !slices.Contains(a, `web_search="live"`) {
		t.Fatalf("resume args %q", a)
	}
	if res.SessionID != "thread-123" {
		t.Errorf("session %q", res.SessionID)
	}
}

func TestCodexFailure(t *testing.T) {
	p, _ := newFake(t, "codex", "codex-fail")
	res, err := p.Run(context.Background(), Invocation{WorkDir: t.TempDir(), Prompt: "x", Access: AccessReadOnly})
	var ee *ExitError
	if !errors.As(err, &ee) || ee.Message != "rate limited" || ee.Code != 1 {
		t.Fatalf("err %v", err)
	}
	if res.SessionID != "thread-9" {
		t.Errorf("session %q", res.SessionID)
	}
}

func TestScriptEnvelopeAndPlain(t *testing.T) {
	p, f := newFake(t, "script", "script-envelope")
	work := t.TempDir()
	inv := Invocation{SessionID: "given", WorkDir: work, Prompt: "hello", Access: AccessReadOnly,
		Env: map[string]string{"TOKEN": "secret-value"}, Timeout: time.Minute}
	res, err := p.Run(context.Background(), inv)
	if err != nil {
		t.Fatal(err)
	}
	r := f.get()
	if v, _ := r.env("ACCORD_PROVIDER"); v != "p-script" {
		t.Errorf("ACCORD_PROVIDER = %q", v)
	}
	var got Invocation
	if err := json.Unmarshal([]byte(r.Stdin), &got); err != nil || got.Prompt != "hello" || got.WorkDir != work || got.SessionID != "given" {
		t.Errorf("stdin invocation %q: %v", r.Stdin, err)
	}
	if strings.Contains(r.Stdin, "secret-value") {
		t.Errorf("env leaked into stdin")
	}
	if res.SessionID != "script-sess" || res.CostUSD != 1.5 || res.InputTokens != 3 || string(res.Output) != `{"summary":"s"}` {
		t.Errorf("res %+v", res)
	}

	p, _ = newFake(t, "script", "script-plain")
	res, err = p.Run(context.Background(), inv)
	if err != nil {
		t.Fatal(err)
	}
	if res.SessionID != "given" || !strings.HasPrefix(res.Final, "plain text final") || string(res.Output) != `{"summary":"plain"}` {
		t.Errorf("res %+v", res)
	}

	p, _ = newFake(t, "script", "crash")
	_, err = p.Run(context.Background(), inv)
	var ee *ExitError
	if !errors.As(err, &ee) || ee.Code != 3 {
		t.Fatalf("err %v", err)
	}
}

func TestScriptEmptyOutput(t *testing.T) {
	p, err := New("s", model.ProviderConfig{Kind: "script", Binary: "/bin/sh", Args: []string{"-c", "true"}})
	if err != nil {
		t.Fatal(err)
	}
	_, err = p.Run(context.Background(), Invocation{WorkDir: t.TempDir()})
	if !errors.Is(err, ErrNoFinal) {
		t.Fatalf("err %v", err)
	}
}

func alive(pid int) bool { return syscall.Kill(pid, 0) == nil }

// sleeperScript backgrounds a grandchild, records its pid, ignores SIGTERM
// and sleeps — the whole group must still die.
func sleeperProvider(t *testing.T, pidFile string) Provider {
	t.Helper()
	script := fmt.Sprintf(`trap '' TERM; sleep 300 & echo $! > %q; sleep 300`, pidFile)
	p, err := New("s", model.ProviderConfig{Kind: "script", Binary: "/bin/sh", Args: []string{"-c", script}})
	if err != nil {
		t.Fatal(err)
	}
	return p
}

func waitPid(t *testing.T, pidFile string) int {
	t.Helper()
	for i := 0; i < 200; i++ {
		if b, err := os.ReadFile(pidFile); err == nil && len(strings.TrimSpace(string(b))) > 0 {
			pid, _ := strconv.Atoi(strings.TrimSpace(string(b)))
			return pid
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatal("no pid")
	return 0
}

func checkDead(t *testing.T, pid int) {
	t.Helper()
	for i := 0; i < 100; i++ {
		if !alive(pid) {
			return
		}
		time.Sleep(20 * time.Millisecond)
	}
	t.Errorf("grandchild %d still alive", pid)
}

func TestTimeoutKillsProcessGroup(t *testing.T) {
	pidFile := filepath.Join(t.TempDir(), "pid")
	p := sleeperProvider(t, pidFile)
	start := time.Now()
	res, err := p.Run(context.Background(), Invocation{WorkDir: t.TempDir(), Timeout: 500 * time.Millisecond})
	if !errors.Is(err, ErrTimeout) {
		t.Fatalf("err %v", err)
	}
	if res == nil {
		t.Fatal("nil result")
	}
	if d := time.Since(start); d > 15*time.Second {
		t.Errorf("took %s", d)
	}
	checkDead(t, waitPid(t, pidFile))
}

func TestCancelKillsProcessGroup(t *testing.T) {
	pidFile := filepath.Join(t.TempDir(), "pid")
	p := sleeperProvider(t, pidFile)
	ctx, cancel := context.WithCancel(context.Background())
	errc := make(chan error, 1)
	go func() {
		_, err := p.Run(ctx, Invocation{WorkDir: t.TempDir()})
		errc <- err
	}()
	pid := waitPid(t, pidFile)
	cancel()
	select {
	case err := <-errc:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("err %v", err)
		}
	case <-time.After(20 * time.Second):
		t.Fatal("Run did not return after cancel")
	}
	checkDead(t, pid)
}

func TestBinaryMissing(t *testing.T) {
	for _, bin := range []string{"accord-no-such-binary-xyz", "/nonexistent/claude"} {
		p, _ := New("c", model.ProviderConfig{Kind: "claude", Binary: bin})
		res, err := p.Run(context.Background(), Invocation{WorkDir: t.TempDir()})
		if !errors.Is(err, ErrBinaryMissing) || res != nil {
			t.Errorf("%s: err %v res %v", bin, err, res)
		}
	}
}

func TestNew(t *testing.T) {
	if _, err := New("x", model.ProviderConfig{Kind: "bogus"}); err == nil {
		t.Error("want error for unknown kind")
	}
	if _, err := New("x", model.ProviderConfig{Kind: "script"}); err == nil {
		t.Error("want error for script without binary")
	}
	p, err := New("cl", model.ProviderConfig{Kind: "claude"})
	if err != nil || p.Name() != "cl" {
		t.Errorf("%v %v", p, err)
	}
}

func TestExtractJSON(t *testing.T) {
	cases := []struct{ in, want string }{
		{`{"a":1}`, `{"a":1}`},
		{"Done!\n```json\n{\"a\": {\"b\": [1, 2]}}\n```\nThanks.", `{"a": {"b": [1, 2]}}`},
		{`first {"a":1} then {"b":"}{"} end`, `{"b":"}{"}`},
		{`unbalanced { oops {"ok":true}`, `{"ok":true}`},
		{`{"outer":{"inner":1}} trailing {bad`, `{"outer":{"inner":1}}`},
	}
	for _, c := range cases {
		got, err := ExtractJSON(c.in)
		if err != nil || string(got) != c.want {
			t.Errorf("ExtractJSON(%q) = %s, %v; want %s", c.in, got, err, c.want)
		}
	}
	for _, in := range []string{"", "no json", "[1,2]", "{not json}"} {
		if _, err := ExtractJSON(in); err == nil {
			t.Errorf("ExtractJSON(%q) want error", in)
		}
	}
}

func TestRedact(t *testing.T) {
	got := Redact("token abc123 and abc123 again; key=zz", "abc123", "", "zz")
	if got != "token [REDACTED] and [REDACTED] again; key=[REDACTED]" {
		t.Errorf("got %q", got)
	}
}

func TestBuffers(t *testing.T) {
	b := &boundedBuffer{max: 5}
	b.Write([]byte("abc"))
	b.Write([]byte("defg"))
	if string(b.Bytes()) != "abcde" || !b.truncated {
		t.Errorf("bounded %q %v", b.Bytes(), b.truncated)
	}
	tb := &tailBuffer{max: 4}
	tb.Write([]byte("abc"))
	tb.Write([]byte("def"))
	if tb.String() != "cdef" {
		t.Errorf("tail %q", tb.String())
	}
	tb.Write([]byte("0123456789"))
	if tb.String() != "6789" {
		t.Errorf("tail %q", tb.String())
	}
	var lines []string
	lw := &lineWriter{max: 8, fn: func(b []byte) { lines = append(lines, string(b)) }}
	lw.Write([]byte("ab\ncd"))
	lw.Write([]byte("e\r\nthis-line-is-too-long"))
	lw.Write([]byte("-still\nok\nlast"))
	lw.flush()
	if strings.Join(lines, "|") != "ab|cde|ok|last" {
		t.Errorf("lines %q", lines)
	}
}

func TestBuildEnv(t *testing.T) {
	env := buildEnv([]string{"PATH=/bin", "SECRET=x", "CLAUDE_CODE_ENTRYPOINT=cli", "CLAUDE_CONFIG_DIR=/c", "LC_ALL=C", "CODEX_HOME=/h"},
		map[string]string{"A": "1"}, map[string]string{"A": "2", "PATH": "/usr/bin"})
	want := []string{"A=2", "CLAUDE_CONFIG_DIR=/c", "CODEX_HOME=/h", "LC_ALL=C", "PATH=/usr/bin"}
	if !slices.Equal(env, want) {
		t.Errorf("env %q want %q", env, want)
	}
}
