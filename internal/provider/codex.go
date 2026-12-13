package provider

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// codexProvider drives Codex's non-interactive mode. New session:
//
//	codex exec --json --color never -s <sandbox> -C <dir> --skip-git-repo-check
//	  -c sandbox_mode="<sandbox>" -c approval_policy="never"
//	  [-c sandbox_workspace_write.network_access=true] [-c web_search="live"]
//	  [-m M] [-c model_reasoning_effort="E"] -o <file> [--output-schema <file>]
//	  [cfg.Args] [inv.ExtraArgs] -
//
// Resume: the same exec-level options, then `resume <session-id>`, then
// --json -o --output-schema [args] -.
//
// Verified against `codex exec --help` / `codex exec resume --help` of
// codex-cli 0.177.4: exec, resume, --json, --color, -s/--sandbox
// {read-only,workspace-write}, -C/--cd, --skip-git-repo-check, -m, -c,
// -o/--output-last-message, --output-schema <FILE>, "-" = prompt on stdin.
// `resume` itself has no -s/-C: they are given before `resume` (clap accepts
// that; whether resume honours them is UNVERIFIED, hence the redundant
// -c sandbox_mode and the process working directory).
//
// UNVERIFIED (config keys exist as strings in the 0.177.4 binary; their
// value syntax is from documentation/memory): sandbox_mode, approval_policy,
// model_reasoning_effort, sandbox_workspace_write.network_access, and
// especially web_search="live".
//
// UNVERIFIED (event names exist in the binary; field layout from memory):
// the JSONL stream — {"type":"thread.started","thread_id"},
// {"type":"item.completed","item":{"type":"agent_message","text"}},
// {"type":"turn.completed","usage":{"input_tokens","cached_input_tokens",
// "output_tokens"}}, {"type":"turn.failed","error":{"message"}},
// {"type":"error","message"}.
//
// Differences from Claude: Codex cannot choose the session ID of a new
// session (Result.SessionID is the thread_id it assigns; Invocation.SessionID
// is ignored unless Resume) and has no per-command shell allowlist. Role
// restrictions are expressed through the sandbox mode (read-only vs
// workspace-write confined to WorkDir), network off unless AllowNetwork, and
// the shell policy is prepended to the prompt. Codex reports no USD cost:
// CostUSD stays 0. There is no appended-system-prompt flag, so SystemPrompt
// is prefixed to the prompt.
type codexProvider struct {
	name string
	cfg  model.ProviderConfig
}

func (p *codexProvider) Name() string { return p.name }

func codexSandbox(a Access) string {
	if a == AccessWorkspaceWrite {
		return "workspace-write"
	}
	return "read-only"
}

func tomlString(s string) string { return strconv.Quote(s) }

// codexArgs builds argv (without the binary). lastMsg / schemaFile are paths.
func (p *codexProvider) codexArgs(inv Invocation, lastMsg, schemaFile string) []string {
	sb := codexSandbox(inv.Access)
	args := []string{"exec", "--color", "never", "-s", sb, "--skip-git-repo-check"}
	if inv.WorkDir != "" {
		args = append(args, "-C", inv.WorkDir)
	}
	args = append(args,
		"-c", "sandbox_mode="+tomlString(sb),
		"-c", "approval_policy="+tomlString("never"),
	)
	if inv.AllowNetwork {
		if inv.Access == AccessWorkspaceWrite {
			args = append(args, "-c", "sandbox_workspace_write.network_access=true")
		}
		args = append(args, "-c", "web_search="+tomlString("live"))
	} else if inv.Access == AccessWorkspaceWrite {
		args = append(args, "-c", "sandbox_workspace_write.network_access=false")
	}
	if inv.Model != "" {
		args = append(args, "-m", inv.Model)
	}
	if inv.Effort != "" {
		args = append(args, "-c", "model_reasoning_effort="+tomlString(inv.Effort))
	}
	if inv.Resume && inv.SessionID != "" {
		args = append(args, "resume", inv.SessionID)
	}
	args = append(args, "--json", "-o", lastMsg)
	if schemaFile != "" {
		args = append(args, "--output-schema", schemaFile)
	}
	args = append(args, p.cfg.Args...)
	args = append(args, inv.ExtraArgs...)
	return append(args, "-")
}

func codexPrompt(inv Invocation) string {
	var b strings.Builder
	if s := strings.TrimSpace(inv.SystemPrompt); s != "" {
		b.WriteString(s)
		b.WriteString("\n\n")
	}
	b.WriteString(shellRulesText(inv))
	b.WriteString("\n---\n\n")
	b.WriteString(inv.Prompt)
	return b.String()
}

type codexEvent struct {
	Type     string `json:"type"`
	ThreadID string `json:"thread_id"`
	Message  string `json:"message"`
	Item     *struct {
		Type string `json:"type"`
		Text string `json:"text"`
	} `json:"item"`
	Usage *struct {
		InputTokens       int64 `json:"input_tokens"`
		CachedInputTokens int64 `json:"cached_input_tokens"`
		OutputTokens      int64 `json:"output_tokens"`
	} `json:"usage"`
	Error *struct {
		Message string `json:"message"`
	} `json:"error"`
}

// codexStream accumulates state from the JSONL events.
type codexStream struct {
	threadID     string
	lastMessage  string
	inputTokens  int64
	outputTokens int64
	errMsg       string
	turnFailed   bool
}

func (s *codexStream) line(b []byte) {
	b = bytes.TrimSpace(b)
	if len(b) == 0 || b[0] != '{' {
		return
	}
	var ev codexEvent
	if json.Unmarshal(b, &ev) != nil {
		return
	}
	switch ev.Type {
	case "thread.started":
		if ev.ThreadID != "" {
			s.threadID = ev.ThreadID
		}
	case "item.completed":
		if ev.Item != nil && ev.Item.Type == "agent_message" {
			s.lastMessage = ev.Item.Text
		}
	case "turn.completed":
		if ev.Usage != nil {
			// input_tokens already includes cached_input_tokens in Codex's
			// accounting; cached is informational.
			s.inputTokens += ev.Usage.InputTokens
			s.outputTokens += ev.Usage.OutputTokens
		}
	case "turn.failed":
		s.turnFailed = true
		if ev.Error != nil && ev.Error.Message != "" {
			s.errMsg = ev.Error.Message
		}
	case "error":
		if ev.Message != "" {
			s.errMsg = ev.Message
		}
	}
}

func (p *codexProvider) Run(ctx context.Context, inv Invocation) (*Result, error) {
	tmp, err := os.MkdirTemp("", "accord-codex-*")
	if err != nil {
		return nil, fmt.Errorf("provider: temp dir: %w", err)
	}
	defer os.RemoveAll(tmp)
	lastMsg := filepath.Join(tmp, "last-message.txt")
	schemaFile := ""
	if len(bytes.TrimSpace(inv.OutputSchema)) > 0 {
		schemaFile = filepath.Join(tmp, "output-schema.json")
		if err := os.WriteFile(schemaFile, inv.OutputSchema, 0o600); err != nil {
			return nil, fmt.Errorf("provider: write schema: %w", err)
		}
	}

	stream := &codexStream{}
	pr, err := runProcess(ctx, procSpec{
		binary:  p.cfg.Binary,
		args:    p.codexArgs(inv, lastMsg, schemaFile),
		dir:     inv.WorkDir,
		env:     buildEnv(os.Environ(), p.cfg.Env, inv.Env),
		stdin:   []byte(codexPrompt(inv)),
		logPath: inv.LogPath,
		timeout: inv.Timeout,
		onLine:  stream.line,
	})
	if pr == nil {
		return nil, err
	}
	res := &Result{
		SessionID:    stream.threadID,
		Final:        stream.lastMessage,
		InputTokens:  stream.inputTokens,
		OutputTokens: stream.outputTokens,
		Duration:     pr.duration,
		ExitCode:     pr.exitCode,
	}
	if res.SessionID == "" && inv.Resume {
		res.SessionID = inv.SessionID
	}
	if b, rerr := os.ReadFile(lastMsg); rerr == nil && len(bytes.TrimSpace(b)) > 0 {
		res.Final = string(b)
	}
	if out, xerr := ExtractJSON(res.Final); xerr == nil {
		res.Output = out
	}
	if err != nil {
		return res, err
	}
	if pr.exitCode != 0 || stream.turnFailed {
		return res, &ExitError{Code: pr.exitCode, Stderr: stderrTail(pr.stderr), Message: stream.errMsg}
	}
	if strings.TrimSpace(res.Final) == "" {
		return res, fmt.Errorf("%w: no agent message", ErrNoFinal)
	}
	return res, nil
}
