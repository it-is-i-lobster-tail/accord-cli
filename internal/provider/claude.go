package provider

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"strings"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// claudeProvider drives Claude Code's print mode:
//
//	claude -p --output-format json (--session-id U | --resume U)
//	  [--model M] [--effort E] [--append-system-prompt S] [--json-schema J]
//	  --permission-mode dontAsk --permission-prompts none
//	  --allowedTools T... --disallowedTools T... [cfg.Args] [inv.ExtraArgs]
//
// with the prompt on stdin. Every flag above was verified against
// `claude --help` of Claude Code 2.1.346.
//
// Permissions: dontAsk + "nobody answers prompts" means any tool use not
// pre-approved by --allowedTools is denied, and --disallowedTools wins over
// everything. Bash rules use the prefix form "Bash(<prefix>:*)".
type claudeProvider struct {
	name string
	cfg  model.ProviderConfig
}

func (p *claudeProvider) Name() string { return p.name }

// readOnlyBash are the shell prefixes a read-only persona may always run.
// (No `find`: it can -delete / -exec.)
var readOnlyBash = []string{
	"ls", "cat", "head", "tail", "wc", "grep", "rg", "pwd", "tree", "file", "stat", "diff",
	"git status", "git log", "git diff", "git show", "git ls-files", "git rev-parse",
	"git blame", "git grep", "git cat-file",
}

func bashRule(prefix string) string { return "Bash(" + prefix + ":*)" }

// claudeArgs builds the argv (without the binary).
func (p *claudeProvider) claudeArgs(inv Invocation) []string {
	args := []string{"-p", "--output-format", "json"}
	if inv.SessionID != "" {
		if inv.Resume {
			args = append(args, "--resume", inv.SessionID)
		} else {
			args = append(args, "--session-id", inv.SessionID)
		}
	}
	if inv.Model != "" {
		args = append(args, "--model", inv.Model)
	}
	if inv.Effort != "" {
		args = append(args, "--effort", inv.Effort)
	}
	if sp := claudeSystemPrompt(inv); sp != "" {
		args = append(args, "--append-system-prompt", sp)
	}
	if len(bytes.TrimSpace(inv.OutputSchema)) > 0 {
		args = append(args, "--json-schema", string(compactJSON(inv.OutputSchema)))
	}
	args = append(args, "--permission-mode", "dontAsk", "--permission-prompts", "none")

	allowed, denied := claudeToolRules(inv)
	// Variadic options: each is followed by another option, so they never
	// swallow later arguments (the prompt goes on stdin, never as argv).
	args = append(args, "--allowedTools")
	args = append(args, allowed...)
	args = append(args, "--disallowedTools")
	args = append(args, denied...)
	args = append(args, p.cfg.Args...)
	args = append(args, inv.ExtraArgs...)
	return args
}

func claudeSystemPrompt(inv Invocation) string {
	parts := []string{}
	if s := strings.TrimSpace(inv.SystemPrompt); s != "" {
		parts = append(parts, s)
	}
	parts = append(parts, shellRulesText(inv))
	return strings.Join(parts, "\n\n")
}

// claudeToolRules maps Access / AllowShell / DenyShell / AllowNetwork to
// Claude Code permission rules.
func claudeToolRules(inv Invocation) (allowed, denied []string) {
	allowed = []string{"Read", "Grep", "Glob", "TodoWrite"}
	if inv.Access == AccessWorkspaceWrite {
		allowed = append(allowed, "Edit", "Write", "NotebookEdit")
	} else {
		denied = append(denied, "Edit", "Write", "NotebookEdit")
	}
	shell := append(append([]string{}, readOnlyBash...), inv.AllowShell...)
	seen := map[string]bool{}
	for _, s := range shell {
		s = strings.TrimSpace(s)
		if s == "" || seen[s] {
			continue
		}
		seen[s] = true
		allowed = append(allowed, bashRule(s))
	}
	if inv.AllowNetwork {
		allowed = append(allowed, "WebFetch", "WebSearch")
	} else {
		denied = append(denied, "WebFetch", "WebSearch")
	}
	for _, d := range denyPrefixes(inv) {
		denied = append(denied, bashRule(d))
	}
	return allowed, denied
}

func compactJSON(raw json.RawMessage) []byte {
	var b bytes.Buffer
	if err := json.Compact(&b, raw); err != nil {
		return bytes.TrimSpace(raw)
	}
	return b.Bytes()
}

// claudeJSON is the single result object of `--output-format json`.
type claudeJSON struct {
	Type             string          `json:"type"`
	Subtype          string          `json:"subtype"`
	IsError          bool            `json:"is_error"`
	Result           string          `json:"result"`
	SessionID        string          `json:"session_id"`
	TotalCostUSD     float64         `json:"total_cost_usd"`
	StructuredOutput json.RawMessage `json:"structured_output"`
	Errors           []string        `json:"errors"`
	Usage            struct {
		InputTokens              int64 `json:"input_tokens"`
		CacheCreationInputTokens int64 `json:"cache_creation_input_tokens"`
		CacheReadInputTokens     int64 `json:"cache_read_input_tokens"`
		OutputTokens             int64 `json:"output_tokens"`
	} `json:"usage"`
}

func (p *claudeProvider) Run(ctx context.Context, inv Invocation) (*Result, error) {
	env := buildEnv(os.Environ(), p.cfg.Env, inv.Env)
	pr, err := runProcess(ctx, procSpec{
		binary:  p.cfg.Binary,
		args:    p.claudeArgs(inv),
		dir:     inv.WorkDir,
		env:     env,
		stdin:   []byte(inv.Prompt),
		logPath: inv.LogPath,
		timeout: inv.Timeout,
	})
	if pr == nil {
		return nil, err
	}
	res := &Result{SessionID: inv.SessionID, Duration: pr.duration, ExitCode: pr.exitCode}
	cj, perr := parseClaudeJSON(pr.stdout)
	if perr == nil {
		applyClaude(res, cj)
	}
	if err != nil {
		return res, err
	}
	if perr != nil {
		if pr.exitCode != 0 {
			return res, &ExitError{Code: pr.exitCode, Stderr: stderrTail(pr.stderr)}
		}
		if pr.truncated {
			perr = fmt.Errorf("stdout exceeded %d bytes", maxStdoutCapture)
		}
		return res, fmt.Errorf("%w: %v", ErrNoFinal, perr)
	}
	if cj.IsError || pr.exitCode != 0 {
		msg := cj.Result
		if msg == "" {
			msg = strings.Join(append([]string{cj.Subtype}, cj.Errors...), ": ")
		}
		return res, &ExitError{Code: pr.exitCode, Stderr: stderrTail(pr.stderr), Message: msg}
	}
	if strings.TrimSpace(res.Final) == "" && res.Output == nil {
		return res, fmt.Errorf("%w: empty result", ErrNoFinal)
	}
	return res, nil
}

// parseClaudeJSON accepts the single result object, tolerating stray
// non-JSON lines around it (and a stream-json transcript, whose last
// "result" object is used).
func parseClaudeJSON(out []byte) (*claudeJSON, error) {
	out = bytes.TrimSpace(out)
	if len(out) == 0 {
		return nil, fmt.Errorf("no output")
	}
	var cj claudeJSON
	if err := json.Unmarshal(out, &cj); err == nil && (cj.Type == "result" || cj.SessionID != "" || cj.Result != "") {
		return &cj, nil
	}
	lines := bytes.Split(out, []byte("\n"))
	for i := len(lines) - 1; i >= 0; i-- {
		var c claudeJSON
		if json.Unmarshal(bytes.TrimSpace(lines[i]), &c) == nil && c.Type == "result" {
			return &c, nil
		}
	}
	return nil, fmt.Errorf("unrecognized claude output")
}

func applyClaude(res *Result, cj *claudeJSON) {
	if cj.SessionID != "" {
		res.SessionID = cj.SessionID
	}
	res.Final = cj.Result
	res.CostUSD = cj.TotalCostUSD
	res.InputTokens = cj.Usage.InputTokens + cj.Usage.CacheCreationInputTokens + cj.Usage.CacheReadInputTokens
	res.OutputTokens = cj.Usage.OutputTokens
	if so := bytes.TrimSpace(cj.StructuredOutput); len(so) > 0 && so[0] == '{' {
		res.Output = append(json.RawMessage(nil), so...)
		if strings.TrimSpace(res.Final) == "" {
			res.Final = string(so)
		}
	} else if out, err := ExtractJSON(cj.Result); err == nil {
		res.Output = out
	}
}
