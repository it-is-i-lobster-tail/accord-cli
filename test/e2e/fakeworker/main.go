// Command fakeworker is the deterministic worker CLI used by the e2e tests as
// the binary of the "script" provider. It reads an Invocation (JSON) on
// stdin, works out which persona and job it is playing from the prompts,
// behaves like a competent worker driven by a scenario file, and prints the
// script envelope {"session_id","final","cost_usd"} on stdout whose final is
// an api.WorkerOutput JSON object.
//
// It does real work where it matters: implementers write files in their task
// worktree, reviewers/integrators/testers run the project's own checks and
// report what the exit status says.
package main

import (
	"bytes"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/test/e2e/scenario"
)

type invocation struct {
	SessionID    string `json:"session_id"`
	Resume       bool   `json:"resume"`
	WorkDir      string `json:"work_dir"`
	Prompt       string `json:"prompt"`
	SystemPrompt string `json:"system_prompt"`
	Access       string `json:"access"`
}

type worker struct {
	inv      invocation
	sc       *scenario.Scenario
	scPath   string
	provider string
	job      string
	persona  string
	taskID   string
	taskKey  string
	objID    string
	crits    []crit
	trace    scenario.TraceLine
}

type crit struct {
	ID, Text string
	Required bool
}

func main() {
	prov := flag.String("provider", os.Getenv("ACCORD_PROVIDER"), "provider name")
	flag.Parse()
	w := &worker{provider: *prov}
	if err := w.run(); err != nil {
		fmt.Fprintln(os.Stderr, "fakeworker:", err)
		os.Exit(2)
	}
}

func (w *worker) run() error {
	in, err := io.ReadAll(os.Stdin)
	if err != nil {
		return err
	}
	if err := json.Unmarshal(in, &w.inv); err != nil {
		return fmt.Errorf("decode invocation: %w", err)
	}
	w.scPath = os.Getenv(scenario.EnvVar)
	if w.scPath == "" {
		return fmt.Errorf("%s is not set", scenario.EnvVar)
	}
	if w.sc, err = scenario.Load(w.scPath); err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Join(scenario.StateDir(w.scPath), "counters"), 0o755); err != nil {
		return err
	}
	if err := w.classify(); err != nil {
		return err
	}
	w.trace = scenario.TraceLine{Job: w.job, Persona: w.persona, Provider: w.provider, Session: w.inv.SessionID,
		Resume: w.inv.Resume, WorkDir: w.inv.WorkDir, TaskID: w.taskID, TaskKey: w.taskKey}
	if w.job == scenario.Verify {
		w.trace.Leak = strings.Contains(w.inv.Prompt, "task_") || strings.Contains(w.inv.Prompt, "Implementer's summary") ||
			strings.Contains(w.inv.Prompt, "Added the ") || strings.Contains(w.inv.Prompt, "Approved tasks")
	}
	if w.sc.Scribble && (w.job == scenario.Review || w.job == scenario.Verify) {
		_ = os.WriteFile(filepath.Join(w.inv.WorkDir, "SCRIBBLE.txt"), []byte("not part of the change\n"), 0o644)
	}
	w.trace.Retry = strings.Contains(w.inv.Prompt, "\n## Previous attempt\n")
	w.trace.Marker = w.sc.Marker != "" && strings.Contains(w.inv.Prompt, w.sc.Marker)
	if w.job == scenario.Implement {
		w.trace.Tree = w.gitLsFiles()
	}

	w.waitGates()
	if mode := w.crashMode(); mode != "" {
		w.trace.Mode = mode
		w.writeTrace()
		switch mode {
		case "exit":
			fmt.Fprintln(os.Stderr, "fakeworker: simulated crash")
			os.Exit(3)
		default:
			fmt.Println("I am sorry, I could not produce a report. {not json")
			return nil
		}
	}
	w.trace.Mode = "ok"

	out, err := w.perform()
	if err != nil {
		return err
	}
	w.writeTrace()
	b, err := json.Marshal(out)
	if err != nil {
		return err
	}
	env := map[string]any{"session_id": w.inv.SessionID, "final": string(b), "cost_usd": 0.01}
	return json.NewEncoder(os.Stdout).Encode(env)
}

// ------------------------------------------------------------------ classify

var (
	rePersona = regexp.MustCompile(`You are the (system tester|researcher|architect|challenger|planner|implementer|reviewer|integrator)`)
	reCrit    = regexp.MustCompile(`(?m)^- (crit_[0-9a-f]+) \(rev \d+, (required|optional), check: \w+\): (.*)$`)
	reTask    = regexp.MustCompile(`ID: (task_[0-9a-f]+) \(rev \d+, key ([^,]*), state \w+\)`)
	reObj     = regexp.MustCompile(`ID: (obj_[0-9a-f]+) \(rev \d+\)`)
)

func (w *worker) classify() error {
	m := rePersona.FindStringSubmatch(w.inv.SystemPrompt)
	if m == nil {
		return fmt.Errorf("cannot tell the persona from the system prompt")
	}
	w.persona = strings.ReplaceAll(m[1], "system ", "")
	switch w.persona {
	case "researcher":
		w.job = scenario.Research
	case "architect":
		if strings.Contains(w.inv.Prompt, "Check task plan") {
			w.job = scenario.PlanCheck
		} else {
			w.job = scenario.Design
		}
	case "challenger":
		w.job = scenario.Challenge
	case "planner":
		w.job = scenario.Plan
	case "implementer":
		w.job = scenario.Implement
	case "reviewer":
		w.job = scenario.Review
	case "integrator":
		w.job = scenario.Integrate
	case "tester":
		w.job = scenario.Verify
	}
	if m := reObj.FindStringSubmatch(w.inv.Prompt); m != nil {
		w.objID = m[1]
	}
	if m := reTask.FindStringSubmatch(w.inv.Prompt); m != nil {
		w.taskID, w.taskKey = m[1], m[2]
	}
	seen := map[string]bool{}
	for _, m := range reCrit.FindAllStringSubmatch(w.inv.Prompt, -1) {
		if seen[m[1]] {
			continue
		}
		seen[m[1]] = true
		w.crits = append(w.crits, crit{ID: m[1], Required: m[2] == "required", Text: strings.TrimSpace(m[3])})
	}
	return nil
}

// ------------------------------------------------------------------ state

// counter returns how many times name was taken before and increments it.
func (w *worker) counter(name string) int {
	dir := scenario.StateDir(w.scPath)
	lk, err := os.OpenFile(filepath.Join(dir, "lock"), os.O_CREATE|os.O_RDWR, 0o644)
	if err != nil {
		return 0
	}
	defer lk.Close()
	_ = syscall.Flock(int(lk.Fd()), syscall.LOCK_EX)
	defer syscall.Flock(int(lk.Fd()), syscall.LOCK_UN)
	p := filepath.Join(dir, "counters", strings.NewReplacer("/", "_", ":", "_").Replace(name))
	n := 0
	if b, err := os.ReadFile(p); err == nil {
		n, _ = strconv.Atoi(strings.TrimSpace(string(b)))
	}
	_ = os.WriteFile(p, []byte(strconv.Itoa(n+1)), 0o644)
	return n
}

func (w *worker) writeTrace() {
	f, err := os.OpenFile(scenario.TraceFile(w.scPath), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
	if err != nil {
		return
	}
	defer f.Close()
	b, _ := json.Marshal(w.trace)
	_, _ = f.Write(append(b, '\n'))
}

func (w *worker) waitGates() {
	for i, g := range w.sc.Gates {
		if g.Job != w.job || !strings.HasPrefix(w.taskKey, g.KeyPrefix) {
			continue
		}
		if n := w.counter(fmt.Sprintf("gate-%d", i)); n < g.Skip {
			continue
		}
		p := filepath.Join(scenario.StateDir(w.scPath), "gates", g.Name)
		deadline := time.Now().Add(5 * time.Minute)
		for time.Now().Before(deadline) {
			if _, err := os.Stat(p); err == nil {
				break
			}
			time.Sleep(50 * time.Millisecond)
		}
	}
}

func (w *worker) crashMode() string {
	for i, c := range w.sc.Crashes {
		if c.Job != w.job || !strings.HasPrefix(w.taskKey, c.KeyPrefix) {
			continue
		}
		n := w.counter(fmt.Sprintf("crash-%d", i))
		if c.Times == 0 || n < c.Times {
			return c.Mode
		}
	}
	return ""
}

// pick returns list[min(n, len-1)] or def when the list is empty.
func pick[T any](list []T, n int, def T) T {
	if len(list) == 0 {
		return def
	}
	if n >= len(list) {
		n = len(list) - 1
	}
	return list[n]
}

func lookupKey[T any](m map[string]T, key string) (T, bool) {
	if v, ok := m[key]; ok {
		return v, true
	}
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	for _, k := range keys {
		if strings.HasSuffix(k, "*") && strings.HasPrefix(key, strings.TrimSuffix(k, "*")) {
			return m[k], true
		}
	}
	var zero T
	return zero, false
}

// ------------------------------------------------------------------ helpers

func sh(dir, cmdline string) (string, int) {
	cmd := exec.Command("sh", "-c", cmdline)
	cmd.Dir = dir
	var buf bytes.Buffer
	cmd.Stdout, cmd.Stderr = &buf, &buf
	err := cmd.Run()
	code := 0
	if err != nil {
		code = -1
		if ee, ok := err.(*exec.ExitError); ok {
			code = ee.ExitCode()
		}
	}
	return buf.String(), code
}

func tailOf(s string, n int) string {
	s = strings.TrimSpace(s)
	if len(s) > n {
		return "..." + s[len(s)-n:]
	}
	return s
}

func (w *worker) gitLsFiles() []string {
	out, code := sh(w.inv.WorkDir, "git ls-files")
	if code != 0 {
		return nil
	}
	var files []string
	for _, l := range strings.Split(strings.TrimSpace(out), "\n") {
		if l != "" {
			files = append(files, l)
		}
	}
	return files
}

func (w *worker) critIDs(subs []string) ([]string, error) {
	var ids []string
	for _, s := range subs {
		found := false
		for _, c := range w.crits {
			if strings.Contains(strings.ToLower(c.Text), strings.ToLower(s)) {
				ids = append(ids, c.ID)
				found = true
			}
		}
		if !found {
			return nil, fmt.Errorf("scenario criterion substring %q matches no criterion in the prompt", s)
		}
	}
	return ids, nil
}

func toQuestions(qs []scenario.Question, taskID string) []api.QuestionAsk {
	var out []api.QuestionAsk
	for _, q := range qs {
		qa := api.QuestionAsk{Title: q.Title, Context: q.Context, Recommendation: q.Recommendation}
		for _, o := range q.Options {
			qa.Options = append(qa.Options, model.Option{Key: o.Key, Label: o.Label, Consequences: o.Consequences})
		}
		if q.BlocksTask && taskID != "" {
			qa.Blocks = []string{taskID}
		}
		out = append(out, qa)
	}
	return out
}

// ------------------------------------------------------------------ jobs

func (w *worker) perform() (*api.WorkerOutput, error) {
	switch w.job {
	case scenario.Research:
		return w.research()
	case scenario.Design:
		return w.design()
	case scenario.Challenge:
		return w.challenge()
	case scenario.Plan:
		return w.plan()
	case scenario.PlanCheck:
		return w.planCheck()
	case scenario.Implement:
		return w.implement()
	case scenario.Review:
		return w.review()
	case scenario.Integrate:
		return w.integrate()
	case scenario.Verify:
		return w.verify()
	}
	return nil, fmt.Errorf("unknown job %q", w.job)
}

func (w *worker) research() (*api.WorkerOutput, error) {
	files := w.gitLsFiles()
	sum := w.sc.ResearchSummary
	if sum == "" {
		sum = "Small shell project built and tested with make; tests live in tests/ and run through tests/run.sh."
	}
	return &api.WorkerOutput{
		Summary: "Researched the repository: " + strconv.Itoa(len(files)) + " tracked files.",
		Brief: &model.Brief{Summary: sum, Body: "Tracked files:\n- " + strings.Join(files, "\n- ") +
			"\n\nBuild: `make build`. Tests: `make test`.", Sources: []model.Source{}},
	}, nil
}

func (w *worker) design() (*api.WorkerOutput, error) {
	n := w.counter("design")
	w.trace.Round = n + 1
	def := scenario.DesignRound{
		Sections: []scenario.Section{
			{Key: "overview", Title: "Overview", Body: "Two shell components, a writer and a reader, joined by a line format."},
			{Key: "format", Title: "Line format", Body: "One `key=value` pair per line."},
		},
		Rationale: "Small components with a shared line format; every criterion is checked by running the tools.",
	}
	r := pick(w.sc.Design, n, def)
	w.trace.Result = fmt.Sprintf("challenges_in_prompt=%v", strings.Contains(w.inv.Prompt, "Challenges to the previous baseline"))
	out := &api.WorkerOutput{Summary: fmt.Sprintf("Design round %d", n+1), Rationale: r.Rationale}
	for _, s := range r.Sections {
		body := s.Body
		if n > 0 {
			body += fmt.Sprintf("\n\n(Revised in design round %d.)", n+1)
		}
		out.Sections = append(out.Sections, api.SectionPut{Key: s.Key, Title: s.Title, Body: body})
	}
	out.Questions = toQuestions(r.Questions, "")
	return out, nil
}

func (w *worker) challenge() (*api.WorkerOutput, error) {
	n := w.counter("challenge")
	w.trace.Round = n + 1
	v := pick(w.sc.ChallengerVerdicts, n, model.VerdictApprove)
	w.trace.Verdict = v
	out := &api.WorkerOutput{Summary: "Challenged the baseline", Verdict: v}
	if v == model.VerdictChallenge {
		out.Rationale = fmt.Sprintf("Round %d: the error handling and the interface between components are not specified well enough.", n+1)
		out.Conditions = []string{"Specify what each component does with a malformed line", "State how the format is verified end to end"}
	} else {
		out.Rationale = fmt.Sprintf("Round %d: the design is complete and checkable.", n+1)
	}
	return out, nil
}

func (w *worker) plan() (*api.WorkerOutput, error) {
	n := w.counter("plan")
	w.trace.Round = n + 1
	out := &api.WorkerOutput{Summary: "Planned the work"}
	for _, t := range w.sc.Plan {
		ids, err := w.critIDs(t.Criteria)
		if err != nil {
			return nil, err
		}
		out.Tasks = append(out.Tasks, api.PlanTask{Key: t.Key, Title: t.Title, Description: t.Description,
			Criteria: ids, Deps: append([]string{}, t.Deps...), Tests: t.Tests})
	}
	return out, nil
}

func (w *worker) planCheck() (*api.WorkerOutput, error) {
	n := w.counter("plan_check")
	v := pick(w.sc.PlanCheckVerdict, n, model.VerdictApprove)
	w.trace.Verdict = v
	out := &api.WorkerOutput{Summary: "Checked the plan against the design", Verdict: v, Rationale: "plan check " + v}
	if v == model.VerdictChallenge {
		out.Conditions = []string{"Split the tasks differently"}
	}
	return out, nil
}

func (w *worker) implement() (*api.WorkerOutput, error) {
	idx := w.counter("implement:" + w.taskID)
	w.trace.Round = idx
	rounds, ok := lookupKey(w.sc.Implement, w.taskKey)
	if !ok {
		return nil, fmt.Errorf("scenario has no implement entry for task key %q", w.taskKey)
	}
	r := pick(rounds, idx, scenario.ImplRound{})
	w.trace.Feedback = strings.Contains(w.inv.Prompt, "Review feedback on earlier candidates")
	dir := w.inv.WorkDir
	out := &api.WorkerOutput{Summary: r.Summary}
	if r.Blocker != "" {
		out.Blocker = r.Blocker
		if out.Summary == "" {
			out.Summary = "Blocked"
		}
		out.Questions = toQuestions(r.Questions, w.taskID)
		return out, nil
	}
	if r.MergeIntegration {
		branch := "accord/" + w.objID + "/integration"
		if o, code := sh(dir, "git -c user.name=fake -c user.email=fake@localhost -c commit.gpgsign=false merge --no-edit "+branch); code != 0 {
			return nil, fmt.Errorf("merging %s failed: %s", branch, o)
		}
	}
	for p, content := range r.Files {
		full := filepath.Join(dir, p)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			return nil, err
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			return nil, err
		}
	}
	for _, p := range r.Delete {
		_ = os.Remove(filepath.Join(dir, p))
	}
	testOut, code := sh(dir, "make test")
	res := "make test passed"
	if code != 0 {
		res = "make test FAILED: " + tailOf(testOut, 400)
	}
	w.trace.Result = res
	if !r.NoCommit {
		sh(dir, "git add -A && git -c user.name=fake -c user.email=fake@localhost -c commit.gpgsign=false commit -q -m 'fake worker: "+w.taskKey+"'")
	}
	if out.Summary == "" {
		out.Summary = "Implemented task " + w.taskKey
	}
	out.Summary += " (" + res + ")"
	out.Questions = toQuestions(r.Questions, w.taskID)
	return out, nil
}

func (w *worker) review() (*api.WorkerOutput, error) {
	idx := w.counter("review:" + w.taskID)
	w.trace.Round = idx
	testOut, code := sh(w.inv.WorkDir, "make test")
	out := &api.WorkerOutput{}
	if code != 0 {
		w.trace.Verdict = model.VerdictChallenge
		out.Summary = "Tests fail in the checkout"
		out.Verdict = model.VerdictChallenge
		out.Rationale = "make test fails: " + tailOf(testOut, 400)
		out.Conditions = []string{"Make `make test` pass"}
		return out, nil
	}
	verdicts, _ := lookupKey(w.sc.ReviewVerdicts, w.taskKey)
	v := pick(verdicts, idx, model.VerdictApprove)
	w.trace.Verdict = v
	out.Verdict = v
	out.Summary = "Reviewed " + w.taskKey + ": " + v
	if v == model.VerdictChallenge {
		out.Rationale = fmt.Sprintf("Review %d: the change needs more work (add the edge-case handling)", idx+1)
		out.Conditions = []string{"Handle values containing spaces"}
	} else {
		out.Rationale = "make test passes and the change matches the task"
	}
	return out, nil
}

var reConflict = regexp.MustCompile(`(?m)^CONFLICT: task \S+ commit ([0-9a-f]+) conflicts in: (.*)$`)

func (w *worker) integrate() (*api.WorkerOutput, error) {
	dir := w.inv.WorkDir
	git := "git -c user.name=fake -c user.email=fake@localhost -c commit.gpgsign=false "
	for _, m := range reConflict.FindAllStringSubmatch(w.inv.Prompt, -1) {
		// Resolve by taking the later task's version of the conflicting files.
		sh(dir, git+"merge --no-edit "+m[1])
		for _, f := range strings.Split(m[2], ",") {
			f = strings.TrimSpace(f)
			sh(dir, "git checkout --theirs -- '"+f+"' && git add -- '"+f+"'")
		}
		sh(dir, git+"commit -q --no-edit")
	}
	cmdline := "make build && make test"
	o, code := sh(dir, cmdline)
	res := model.ResultPass
	if code != 0 {
		res = model.ResultFail
	}
	w.trace.Result = res
	return &api.WorkerOutput{Summary: "Integrated: " + tailOf(o, 200), BuildCommand: cmdline, BuildResult: res,
		Environment: "fake-linux (sh, make)"}, nil
}

func (w *worker) verify() (*api.WorkerOutput, error) {
	n := w.counter("verify")
	w.trace.Round = n + 1
	out := &api.WorkerOutput{Summary: "Verified the candidate by running each criterion's check"}
	var results []string
	for _, c := range w.crits {
		cmdline := ""
		for _, ch := range w.sc.Checks {
			if strings.Contains(strings.ToLower(c.Text), strings.ToLower(ch.Match)) {
				cmdline = ch.Command
				break
			}
		}
		if cmdline == "" {
			cmdline = "make test"
		}
		o, code := sh(w.inv.WorkDir, cmdline)
		res := model.ResultPass
		if code != 0 {
			res = model.ResultFail
		}
		results = append(results, c.ID+"="+res)
		out.Evidence = append(out.Evidence, api.EvidenceRecord{
			CriterionID: c.ID, Environment: "fake-linux (fresh worktree of the candidate)",
			Procedure: "cd <candidate worktree> && " + cmdline, Result: res,
			Details: fmt.Sprintf("exit status %d; output: %s", code, tailOf(o, 300)),
		})
		if res == model.ResultFail && w.sc.OpenFindings {
			out.Findings = append(out.Findings, api.FindingOpen{
				Title:    "Check fails: " + c.Text,
				Detail:   fmt.Sprintf("`%s` exits %d on the candidate. Output: %s", cmdline, code, tailOf(o, 300)),
				Route:    model.RouteCode,
				Severity: model.SeverityBlocking,
				Criteria: []string{c.ID},
			})
		}
	}
	w.trace.Result = strings.Join(results, ",")
	return out, nil
}
