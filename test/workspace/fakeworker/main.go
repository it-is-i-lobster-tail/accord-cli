// Command fakeworker is a deterministic stand-in for a worker CLI, used by the
// workspace system tests through Accord's "script" provider kind. It reads the
// provider.Invocation JSON on stdin, works out which job it was given from the
// prompt, and answers with the script envelope
//
//	{"session_id": "...", "final": "<api.WorkerOutput JSON>"}
//
// It is "always competent": research, design, challenge, plan, plan check,
// implement (writes and leaves one file for the executor to commit), review,
// integrate and verify all succeed with approvals/passes.
//
// Behaviour is steered by a control file named in $ACCORD_FAKE_CONTROL, which
// is re-read on every run:
//
//	{
//	  "hang_kinds": ["research"],   // run blocks forever (after writing hung-<kind>.pid)
//	  "ask_in":     "research",     // raise one user question, once per control dir
//	  "delay_ms":   0               // sleep before answering
//	}
//
// Every run appends a JSON line to <control dir>/runs.jsonl.
package main

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

type invocation struct {
	SessionID    string `json:"session_id"`
	Resume       bool   `json:"resume"`
	WorkDir      string `json:"work_dir"`
	Prompt       string `json:"prompt"`
	SystemPrompt string `json:"system_prompt"`
}

type control struct {
	HangKinds []string `json:"hang_kinds"`
	AskIn     string   `json:"ask_in"`
	DelayMS   int      `json:"delay_ms"`
}

var (
	critRe = regexp.MustCompile(`(?m)^- (crit_[0-9a-f]+) \(rev \d+`)
	taskRe = regexp.MustCompile(`Implement task (task_[0-9a-f]+)`)
)

func kindOf(prompt string) string {
	_, task, _ := strings.Cut(prompt, "# Your task\n\n")
	switch {
	case strings.HasPrefix(task, "Research what is needed"):
		return "research"
	case strings.HasPrefix(task, "Write or revise the design"):
		return "design"
	case strings.HasPrefix(task, "Independently challenge design baseline"):
		return "challenge"
	case strings.HasPrefix(task, "Break the approved design baseline"):
		return "plan"
	case strings.HasPrefix(task, "Check task plan"):
		return "plan_check"
	case strings.HasPrefix(task, "Implement task"):
		return "implement"
	case strings.HasPrefix(task, "Review commit"):
		return "review"
	case strings.HasPrefix(task, "Accord has merged"):
		return "integrate"
	case strings.HasPrefix(task, "Verify candidate"):
		return "verify"
	}
	return "unknown"
}

func fatal(format string, a ...any) {
	fmt.Fprintf(os.Stderr, "fakeworker: "+format+"\n", a...)
	os.Exit(1)
}

func main() {
	var inv invocation
	if err := json.NewDecoder(os.Stdin).Decode(&inv); err != nil {
		fatal("decode invocation: %v", err)
	}
	kind := kindOf(inv.Prompt)

	var ctl control
	ctlPath := os.Getenv("ACCORD_FAKE_CONTROL")
	ctlDir := filepath.Dir(ctlPath)
	if ctlPath != "" {
		if b, err := os.ReadFile(ctlPath); err == nil {
			_ = json.Unmarshal(b, &ctl)
		}
	}
	if ctlPath != "" {
		line, _ := json.Marshal(map[string]any{
			"kind": kind, "pid": os.Getpid(), "provider": os.Getenv("ACCORD_PROVIDER"),
			"session": inv.SessionID, "resume": inv.Resume, "work_dir": inv.WorkDir,
			"at": time.Now().UTC().Format(time.RFC3339Nano),
		})
		f, err := os.OpenFile(filepath.Join(ctlDir, "runs.jsonl"), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o644)
		if err == nil {
			f.Write(append(line, '\n'))
			f.Close()
		}
	}
	for _, k := range ctl.HangKinds {
		if k == kind {
			pidFile := filepath.Join(ctlDir, "hung-"+kind+".pid")
			_ = os.WriteFile(pidFile, []byte(fmt.Sprint(os.Getpid())), 0o644)
			for {
				time.Sleep(time.Hour)
			}
		}
	}
	if ctl.DelayMS > 0 {
		time.Sleep(time.Duration(ctl.DelayMS) * time.Millisecond)
	}

	crits := []string{}
	for _, m := range critRe.FindAllStringSubmatch(inv.Prompt, -1) {
		crits = append(crits, m[1])
	}

	out := api.WorkerOutput{Summary: "fakeworker " + kind + " done"}
	switch kind {
	case "research":
		out.Brief = &model.Brief{Summary: "The repository is tiny.", Body: "Fake research body.", Sources: []model.Source{}}
	case "design":
		out.Sections = []api.SectionPut{{Key: "overview", Title: "Overview", Body: "Do the thing, then check it."}}
		out.Rationale = "Meets every criterion by doing the thing."
	case "challenge", "plan_check", "review":
		out.Verdict = model.VerdictApprove
		out.Rationale = "Looks right."
	case "plan":
		out.Tasks = []api.PlanTask{{
			Key: "t1", Title: "Do the thing", Description: "Add the file.",
			Criteria: crits, Deps: []string{}, Tests: "none",
		}}
	case "implement":
		id := "task"
		if m := taskRe.FindStringSubmatch(inv.Prompt); m != nil {
			id = m[1]
		}
		if err := os.WriteFile(filepath.Join(inv.WorkDir, id+".txt"), []byte("implemented by fakeworker\n"), 0o644); err != nil {
			fatal("write change: %v", err)
		}
	case "integrate":
		out.BuildCommand = "true"
		out.BuildResult = model.ResultPass
		out.Environment = "fakeworker"
	case "verify":
		for _, c := range crits {
			out.Evidence = append(out.Evidence, api.EvidenceRecord{
				CriterionID: c, Environment: "fakeworker", Procedure: "pretend to run it", Result: model.ResultPass, Details: "observed OK",
			})
		}
	default:
		fatal("cannot tell what job this is from the prompt")
	}

	if ctl.AskIn == kind {
		// Once per control dir: an O_EXCL marker file decides who asks.
		marker := filepath.Join(ctlDir, "asked-"+kind)
		if f, err := os.OpenFile(marker, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o644); err == nil {
			f.Close()
			out.Questions = []api.QuestionAsk{{
				Title:   "Which flavour?",
				Context: "The repository could go either way.",
				Options: []model.Option{
					{Key: "vanilla", Label: "Vanilla", Consequences: "boring but safe"},
					{Key: "chocolate", Label: "Chocolate", Consequences: "tastier"},
				},
				Recommendation: "vanilla: safest",
			}}
		}
	}

	final, err := json.Marshal(out)
	if err != nil {
		fatal("encode output: %v", err)
	}
	env := map[string]any{"session_id": inv.SessionID, "final": string(final)}
	if err := json.NewEncoder(os.Stdout).Encode(env); err != nil {
		fatal("write envelope: %v", err)
	}
}
