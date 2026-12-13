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

// scriptProvider runs `cfg.Binary cfg.Args... inv.ExtraArgs...` in WorkDir
// with the Invocation as JSON on stdin and ACCORD_PROVIDER=<name> in the
// environment. stdout should be the envelope
//
//	{"session_id": "...", "final": "...", "cost_usd": 0.0,
//	 "input_tokens": 0, "output_tokens": 0}
//
// where final is the final message text (it may itself contain JSON). If
// stdout is not such an envelope (a JSON object with a "final" key), all of
// stdout is the final message. This is the deterministic provider used by
// end-to-end tests and demos, and an extension point for other CLIs.
type scriptProvider struct {
	name string
	cfg  model.ProviderConfig
}

func (p *scriptProvider) Name() string { return p.name }

// ScriptEnvelope is the stdout format of a script provider.
type ScriptEnvelope struct {
	SessionID    string  `json:"session_id"`
	Final        *string `json:"final"`
	CostUSD      float64 `json:"cost_usd"`
	InputTokens  int64   `json:"input_tokens"`
	OutputTokens int64   `json:"output_tokens"`
}

func (p *scriptProvider) Run(ctx context.Context, inv Invocation) (*Result, error) {
	in, err := json.Marshal(inv)
	if err != nil {
		return nil, fmt.Errorf("provider: encode invocation: %w", err)
	}
	pr, err := runProcess(ctx, procSpec{
		binary:  p.cfg.Binary,
		args:    append(append([]string{}, p.cfg.Args...), inv.ExtraArgs...),
		dir:     inv.WorkDir,
		env:     buildEnv(os.Environ(), p.cfg.Env, inv.Env, map[string]string{"ACCORD_PROVIDER": p.name}),
		stdin:   in,
		logPath: inv.LogPath,
		timeout: inv.Timeout,
	})
	if pr == nil {
		return nil, err
	}
	res := &Result{SessionID: inv.SessionID, Duration: pr.duration, ExitCode: pr.exitCode}
	out := bytes.TrimSpace(pr.stdout)
	var env ScriptEnvelope
	if len(out) > 0 && out[0] == '{' && json.Unmarshal(out, &env) == nil && env.Final != nil {
		res.Final = *env.Final
		if env.SessionID != "" {
			res.SessionID = env.SessionID
		}
		res.CostUSD = env.CostUSD
		res.InputTokens = env.InputTokens
		res.OutputTokens = env.OutputTokens
	} else {
		res.Final = string(out)
	}
	if x, xerr := ExtractJSON(res.Final); xerr == nil {
		res.Output = x
	}
	if err != nil {
		return res, err
	}
	if pr.exitCode != 0 {
		return res, &ExitError{Code: pr.exitCode, Stderr: stderrTail(pr.stderr)}
	}
	if pr.truncated {
		return res, fmt.Errorf("%w: stdout exceeded %d bytes", ErrNoFinal, maxStdoutCapture)
	}
	if strings.TrimSpace(res.Final) == "" {
		return res, fmt.Errorf("%w: empty output", ErrNoFinal)
	}
	return res, nil
}
