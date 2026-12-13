package provider

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"syscall"
	"time"
)

const (
	maxStdoutCapture = 64 << 20 // bytes of stdout kept in memory
	maxStderrTail    = 64 << 10 // bytes of stderr tail kept in memory
	exitErrStderr    = 8 << 10  // bytes of stderr tail put in ExitError
	maxLineLen       = 16 << 20 // longest JSONL line parsed
)

// killGrace is how long a process group gets between SIGTERM and SIGKILL,
// and how long Wait waits for stray children holding the output pipes.
var killGrace = 5 * time.Second

// passEnv are environment variables copied from the service's environment.
var passEnv = []string{
	"PATH", "HOME", "USER", "LOGNAME", "LANG", "TMPDIR", "TERM", "SHELL", "TZ",
	"XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME",
	// Reaching the model APIs from behind a proxy / custom CA.
	"HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY", "https_proxy", "http_proxy", "no_proxy",
	"SSL_CERT_FILE", "SSL_CERT_DIR", "NODE_EXTRA_CA_CERTS",
}

// passEnvPrefixes are prefixes of provider auth/config variables copied
// from the service's environment.
var passEnvPrefixes = []string{"LC_", "ANTHROPIC_", "CLAUDE_", "OPENAI_", "CODEX_"}

// dropEnv are variables that match a prefix above but describe the parent
// process (e.g. accordd itself running under Claude Code) and must not leak.
var dropEnv = map[string]bool{"CLAUDE_CODE_ENTRYPOINT": true, "CLAUDECODE": true}

// buildEnv returns the scrubbed environment: allowlisted service variables,
// then layers (later wins). Values are never logged.
func buildEnv(base []string, layers ...map[string]string) []string {
	m := map[string]string{}
	for _, kv := range base {
		k, v, ok := strings.Cut(kv, "=")
		if !ok || dropEnv[k] {
			continue
		}
		if envAllowed(k) {
			m[k] = v
		}
	}
	for _, l := range layers {
		for k, v := range l {
			m[k] = v
		}
	}
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	out := make([]string, 0, len(keys))
	for _, k := range keys {
		out = append(out, k+"="+m[k])
	}
	return out
}

func envAllowed(k string) bool {
	for _, p := range passEnv {
		if k == p {
			return true
		}
	}
	for _, p := range passEnvPrefixes {
		if strings.HasPrefix(k, p) {
			return true
		}
	}
	return false
}

type procSpec struct {
	binary  string
	args    []string
	dir     string
	env     []string
	stdin   []byte
	logPath string
	timeout time.Duration
	// onLine, when set, receives each stdout line (without the newline) as
	// it arrives; lines longer than maxLineLen are dropped. Called from one
	// goroutine.
	onLine func([]byte)
}

type procResult struct {
	stdout    []byte // first maxStdoutCapture bytes
	truncated bool   // stdout exceeded the capture bound
	stderr    string // tail
	exitCode  int
	duration  time.Duration
}

// runProcess runs spec in its own process group. It returns a non-nil
// procResult whenever the process was started. Errors: ErrBinaryMissing,
// ErrTimeout, the parent context's error, or a start/IO error. A non-zero
// exit is NOT an error here (exitCode carries it).
func runProcess(ctx context.Context, spec procSpec) (*procResult, error) {
	bin := spec.binary
	if !strings.ContainsRune(bin, filepath.Separator) {
		p, err := exec.LookPath(bin)
		if err != nil {
			return nil, fmt.Errorf("%w: %s: %v", ErrBinaryMissing, bin, err)
		}
		bin = p
	} else if _, err := os.Stat(bin); err != nil {
		return nil, fmt.Errorf("%w: %s: %v", ErrBinaryMissing, bin, err)
	}

	runCtx := ctx
	var cancel context.CancelFunc
	if spec.timeout > 0 {
		runCtx, cancel = context.WithTimeout(ctx, spec.timeout)
	} else {
		runCtx, cancel = context.WithCancel(ctx)
	}
	defer cancel()

	var logW io.Writer = io.Discard
	if spec.logPath != "" {
		if err := os.MkdirAll(filepath.Dir(spec.logPath), 0o700); err != nil {
			return nil, fmt.Errorf("provider: log dir: %w", err)
		}
		f, err := os.OpenFile(spec.logPath, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o600)
		if err != nil {
			return nil, fmt.Errorf("provider: open log: %w", err)
		}
		defer f.Close()
		logW = &lockedWriter{w: f}
	}

	stdout := &boundedBuffer{max: maxStdoutCapture}
	stderr := &tailBuffer{max: maxStderrTail}
	outW := []io.Writer{logW, stdout}
	var lines *lineWriter
	if spec.onLine != nil {
		lines = &lineWriter{fn: spec.onLine, max: maxLineLen}
		outW = append(outW, lines)
	}

	cmd := exec.CommandContext(runCtx, bin, spec.args...)
	cmd.Dir = spec.dir
	cmd.Env = spec.env
	cmd.Stdin = bytes.NewReader(spec.stdin)
	cmd.Stdout = io.MultiWriter(outW...)
	cmd.Stderr = io.MultiWriter(logW, stderr)
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	cmd.Cancel = func() error {
		// Ask the whole group to stop; WaitDelay escalates.
		if cmd.Process != nil {
			_ = syscall.Kill(-cmd.Process.Pid, syscall.SIGTERM)
		}
		return nil
	}
	// After the leader exits (or ctx is done), wait at most this long for
	// stray children holding the output pipes before closing them.
	cmd.WaitDelay = killGrace

	start := time.Now()
	if err := cmd.Start(); err != nil {
		if errors.Is(err, exec.ErrNotFound) || errors.Is(err, fs.ErrNotExist) || errors.Is(err, fs.ErrPermission) {
			return nil, fmt.Errorf("%w: %s: %v", ErrBinaryMissing, bin, err)
		}
		return nil, fmt.Errorf("provider: start %s: %w", bin, err)
	}
	pgid := cmd.Process.Pid

	// Escalate to SIGKILL for the whole group if it ignores SIGTERM.
	done := make(chan struct{})
	go func() {
		select {
		case <-done:
		case <-runCtx.Done():
			select {
			case <-done:
			case <-time.After(killGrace):
				_ = syscall.Kill(-pgid, syscall.SIGKILL)
			}
		}
	}()
	waitErr := cmd.Wait()
	close(done)
	if lines != nil {
		lines.flush() // output copying has finished once Wait returns
	}
	// Kill anything left in the group (backgrounded children of the worker).
	_ = syscall.Kill(-pgid, syscall.SIGKILL)

	res := &procResult{
		stdout:    stdout.Bytes(),
		truncated: stdout.truncated,
		stderr:    stderr.String(),
		exitCode:  -1,
		duration:  time.Since(start),
	}
	if cmd.ProcessState != nil {
		res.exitCode = cmd.ProcessState.ExitCode()
	}

	if ctx.Err() != nil {
		return res, ctx.Err()
	}
	if runCtx.Err() != nil {
		return res, fmt.Errorf("%w after %s", ErrTimeout, spec.timeout)
	}
	var ee *exec.ExitError
	switch {
	case waitErr == nil, errors.Is(waitErr, exec.ErrWaitDelay), errors.As(waitErr, &ee):
		return res, nil
	default:
		return res, fmt.Errorf("provider: wait: %w", waitErr)
	}
}

func stderrTail(s string) string {
	if len(s) > exitErrStderr {
		s = s[len(s)-exitErrStderr:]
	}
	return strings.TrimSpace(s)
}

type lockedWriter struct {
	mu sync.Mutex
	w  io.Writer
}

func (l *lockedWriter) Write(p []byte) (int, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	// Log write failures must not kill the run.
	_, _ = l.w.Write(p)
	return len(p), nil
}

// boundedBuffer keeps the first max bytes.
type boundedBuffer struct {
	buf       bytes.Buffer
	max       int
	truncated bool
}

func (b *boundedBuffer) Write(p []byte) (int, error) {
	n := len(p)
	if room := b.max - b.buf.Len(); room < len(p) {
		b.truncated = true
		if room > 0 {
			b.buf.Write(p[:room])
		}
		return n, nil
	}
	b.buf.Write(p)
	return n, nil
}

func (b *boundedBuffer) Bytes() []byte { return b.buf.Bytes() }

// tailBuffer keeps the last max bytes.
type tailBuffer struct {
	buf []byte
	max int
}

func (t *tailBuffer) Write(p []byte) (int, error) {
	n := len(p)
	if len(p) >= t.max {
		t.buf = append(t.buf[:0], p[len(p)-t.max:]...)
		return n, nil
	}
	t.buf = append(t.buf, p...)
	if over := len(t.buf) - t.max; over > 0 {
		t.buf = append(t.buf[:0], t.buf[over:]...)
	}
	return n, nil
}

func (t *tailBuffer) String() string { return string(t.buf) }

// lineWriter splits a stream into lines; overlong lines are dropped.
type lineWriter struct {
	fn       func([]byte)
	max      int
	partial  []byte
	skipping bool
}

func (l *lineWriter) Write(p []byte) (int, error) {
	n := len(p)
	for len(p) > 0 {
		i := bytes.IndexByte(p, '\n')
		if i < 0 {
			if !l.skipping {
				l.partial = append(l.partial, p...)
				if len(l.partial) > l.max {
					l.partial, l.skipping = l.partial[:0], true
				}
			}
			break
		}
		if !l.skipping {
			line := append(l.partial, p[:i]...)
			if len(line) <= l.max {
				l.fn(bytes.TrimRight(line, "\r"))
			}
		}
		l.partial, l.skipping = l.partial[:0], false
		p = p[i+1:]
	}
	return n, nil
}

// flush delivers a final unterminated line.
func (l *lineWriter) flush() {
	if !l.skipping && len(l.partial) > 0 {
		l.fn(l.partial)
	}
	l.partial = l.partial[:0]
}
