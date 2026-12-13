// Package provider launches worker CLIs (Claude Code, Codex, or a
// user-supplied script) as non-interactive background processes and
// translates their output into a Result.
//
// Every adapter shares the same process handling (see process.go): a
// scrubbed environment, its own process group that is killed as a whole on
// cancellation or timeout, raw output teed to Invocation.LogPath, and bounded
// in-memory capture. Adapters never write environment values anywhere.
package provider

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// Provider launches one non-interactive worker CLI run.
type Provider interface {
	Name() string
	// Run launches one non-interactive CLI run and blocks until it exits or
	// ctx is cancelled (then the whole process group is killed).
	//
	// Whenever the process was started, Run returns a non-nil *Result (with
	// whatever could be parsed: session ID, cost, tokens, exit code) even if
	// it also returns an error, so callers can record cost and session.
	Run(ctx context.Context, inv Invocation) (*Result, error)
}

// Access is the filesystem access a run gets.
type Access string

const (
	AccessReadOnly       Access = "read_only"
	AccessWorkspaceWrite Access = "workspace_write"
)

// Invocation describes one worker run. The JSON form is what the script
// provider receives on stdin.
type Invocation struct {
	SessionID    string            `json:"session_id,omitempty"` // explicit session ID to create (when the CLI supports choosing it) or resume
	Resume       bool              `json:"resume,omitempty"`     // resume SessionID instead of starting fresh
	WorkDir      string            `json:"work_dir"`
	Prompt       string            `json:"prompt"`
	SystemPrompt string            `json:"system_prompt,omitempty"` // appended system prompt where supported, else prefixed to the prompt
	Model        string            `json:"model,omitempty"`
	Effort       string            `json:"effort,omitempty"`
	Access       Access            `json:"access"`
	AllowNetwork bool              `json:"allow_network,omitempty"` // researcher only
	AllowShell   []string          `json:"allow_shell,omitempty"`   // allowed shell command prefixes, e.g. "go test"
	DenyShell    []string          `json:"deny_shell,omitempty"`    // denied prefixes; adapters additionally hard-deny HardDenyShell
	ExtraArgs    []string          `json:"extra_args,omitempty"`
	Env          map[string]string `json:"-"`                       // added to the scrubbed environment; never serialized
	OutputSchema json.RawMessage   `json:"output_schema,omitempty"` // JSON schema for the final message
	LogPath      string            `json:"log_path,omitempty"`      // raw stdout/stderr is teed here
	Timeout      time.Duration     `json:"timeout,omitempty"`
}

// Result is the outcome of one run.
type Result struct {
	SessionID    string          `json:"session_id,omitempty"`
	Final        string          `json:"final,omitempty"`  // final assistant message text
	Output       json.RawMessage `json:"output,omitempty"` // JSON object extracted from Final (or the CLI's structured output); nil if none
	CostUSD      float64         `json:"cost_usd,omitempty"`
	InputTokens  int64           `json:"input_tokens,omitempty"`
	OutputTokens int64           `json:"output_tokens,omitempty"`
	Duration     time.Duration   `json:"duration"`
	ExitCode     int             `json:"exit_code"`
}

var (
	// ErrTimeout: the run exceeded Invocation.Timeout and was killed.
	ErrTimeout = errors.New("provider: run timed out")
	// ErrBinaryMissing: the CLI binary could not be found or executed.
	ErrBinaryMissing = errors.New("provider: binary not found")
	// ErrNoFinal: the CLI exited successfully but produced no parseable
	// final message (empty, unparseable envelope, or truncated output).
	// Note a final message without a JSON object is NOT ErrNoFinal; it
	// yields Result.Output == nil and the caller decides.
	ErrNoFinal = errors.New("provider: run produced no parseable final message")
)

// ExitError reports a CLI that exited non-zero, or that exited zero but
// reported an error in its own output (Code is then the real exit code,
// possibly 0, and Message carries the CLI's error text).
type ExitError struct {
	Code    int
	Stderr  string // tail of stderr
	Message string // provider-reported error, if any
}

func (e *ExitError) Error() string {
	var b strings.Builder
	fmt.Fprintf(&b, "provider: exit code %d", e.Code)
	if e.Message != "" {
		b.WriteString(": ")
		b.WriteString(oneLine(e.Message, 300))
	}
	if e.Stderr != "" {
		b.WriteString(" (stderr: ")
		b.WriteString(oneLine(e.Stderr, 300))
		b.WriteString(")")
	}
	return b.String()
}

func oneLine(s string, max int) string {
	s = strings.TrimSpace(strings.ReplaceAll(s, "\n", " | "))
	if len(s) > max {
		s = "…" + s[len(s)-max:]
	}
	return s
}

// HardDenyShell are command prefixes every adapter denies regardless of the
// Invocation: no persona may push, publish or deploy.
var HardDenyShell = []string{
	"git push",
	"git remote add", "git remote set-url",
	"gh pr create", "gh pr merge", "gh release", "gh repo",
	"npm publish", "yarn publish", "pnpm publish",
	"cargo publish", "gem push", "twine upload", "poetry publish",
	"docker push",
}

// New builds the provider named name from its configuration, by cfg.Kind.
func New(name string, cfg model.ProviderConfig) (Provider, error) {
	switch cfg.Kind {
	case "claude":
		if cfg.Binary == "" {
			cfg.Binary = "claude"
		}
		return &claudeProvider{name: name, cfg: cfg}, nil
	case "codex":
		if cfg.Binary == "" {
			cfg.Binary = "codex"
		}
		return &codexProvider{name: name, cfg: cfg}, nil
	case "script":
		if cfg.Binary == "" {
			return nil, fmt.Errorf("provider %q: script provider needs a binary", name)
		}
		return &scriptProvider{name: name, cfg: cfg}, nil
	default:
		return nil, fmt.Errorf("provider %q: unknown kind %q (want claude, codex or script)", name, cfg.Kind)
	}
}

// ExtractJSON returns the last top-level JSON object in text. It tolerates
// ```json fences and prose before, between and after objects. Objects nested
// inside a later-matched object are not considered separately.
func ExtractJSON(final string) (json.RawMessage, error) {
	data := []byte(final)
	var last []byte
	for i := 0; i < len(data); {
		j := bytes.IndexByte(data[i:], '{')
		if j < 0 {
			break
		}
		start := i + j
		dec := json.NewDecoder(bytes.NewReader(data[start:]))
		var raw json.RawMessage
		if err := dec.Decode(&raw); err == nil {
			last = raw
			i = start + int(dec.InputOffset())
			continue
		}
		i = start + 1
	}
	if last == nil {
		return nil, errors.New("provider: no JSON object in final message")
	}
	out := make(json.RawMessage, len(last))
	copy(out, last)
	return out, nil
}

// Redact replaces every non-empty secret in s with "[REDACTED]".
func Redact(s string, secrets ...string) string {
	for _, sec := range secrets {
		if sec == "" {
			continue
		}
		s = strings.ReplaceAll(s, sec, "[REDACTED]")
	}
	return s
}

// shellPrefixes returns deny prefixes: inv.DenyShell plus HardDenyShell, deduplicated.
func denyPrefixes(inv Invocation) []string {
	seen := map[string]bool{}
	var out []string
	for _, p := range append(append([]string{}, inv.DenyShell...), HardDenyShell...) {
		p = strings.TrimSpace(p)
		if p == "" || seen[p] {
			continue
		}
		seen[p] = true
		out = append(out, p)
	}
	return out
}

// shellRulesText renders the shell policy as prompt text, for CLIs that
// cannot enforce a per-command allowlist (codex) and as a reminder for all.
func shellRulesText(inv Invocation) string {
	var b strings.Builder
	b.WriteString("Shell command policy (enforced by Accord; violations fail the run):\n")
	if inv.Access == AccessReadOnly {
		b.WriteString("- The filesystem is read-only for you: do not create, modify or delete files.\n")
	}
	if len(inv.AllowShell) > 0 {
		b.WriteString("- You may run only these commands (prefixes): " + strings.Join(inv.AllowShell, "; ") + "\n")
		if inv.Access == AccessReadOnly {
			b.WriteString("- plus read-only inspection commands (ls, cat, grep, git status/log/diff/show).\n")
		}
	} else if inv.Access == AccessReadOnly {
		b.WriteString("- Only read-only inspection commands (ls, cat, grep, git status/log/diff/show).\n")
	}
	b.WriteString("- Never run: " + strings.Join(denyPrefixes(inv), "; ") + "\n")
	if !inv.AllowNetwork {
		b.WriteString("- No network access.\n")
	}
	return b.String()
}
