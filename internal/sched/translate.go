package sched

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"strings"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// invalidOutputPrefix marks attempt errors caused by unusable worker output;
// the next attempt's prompt quotes the reason back to the worker.
const invalidOutputPrefix = "invalid worker output: "

// errNoChanges is a retryable implement/integrate failure.
var errNoChanges = errors.New("no changes produced: the task worktree HEAD equals its base commit")

// parseOutput decodes and validates the worker's final JSON object for the
// job's persona. Errors are meant to be shown to the worker on retry.
func parseOutput(jc *jobContext, raw json.RawMessage) (*api.WorkerOutput, error) {
	if len(bytes.TrimSpace(raw)) == 0 {
		return nil, errors.New("the final message contained no JSON object")
	}
	var out api.WorkerOutput
	if err := json.Unmarshal(raw, &out); err != nil {
		return nil, fmt.Errorf("the final JSON object does not match the schema: %v", err)
	}
	var problems []string
	bad := func(format string, a ...any) { problems = append(problems, fmt.Sprintf(format, a...)) }
	if strings.TrimSpace(out.Summary) == "" {
		bad("summary is required")
	}
	if out.Verdict != "" && out.Verdict != model.VerdictApprove && out.Verdict != model.VerdictChallenge {
		bad("unknown verdict %q (want approve or challenge)", out.Verdict)
	}
	for i, f := range out.Findings {
		if strings.TrimSpace(f.Title) == "" {
			bad("findings[%d].title is required", i)
		}
		switch f.Route {
		case model.RouteCode, model.RouteInterface, model.RouteAssumption, model.RouteProduct:
		default:
			bad("findings[%d].route %q must be code, interface, assumption or product", i, f.Route)
		}
		if f.Severity != model.SeverityBlocking && f.Severity != model.SeverityNonBlocking {
			bad("findings[%d].severity %q must be blocking or non_blocking", i, f.Severity)
		}
		for _, c := range f.Criteria {
			if r, ok := jc.ix.get(c); !ok || r.Kind != model.KindCriterion {
				bad("findings[%d] names unknown criterion %q", i, c)
			}
		}
	}
	for i, q := range out.Questions {
		if strings.TrimSpace(q.Title) == "" {
			bad("questions[%d].title is required", i)
		}
		if len(q.Options) < 2 {
			bad("questions[%d] needs at least two options", i)
		}
		for j, o := range q.Options {
			if o.Key == "" || o.Label == "" {
				bad("questions[%d].options[%d] needs key and label", i, j)
			}
		}
		if strings.TrimSpace(q.Recommendation) == "" {
			bad("questions[%d].recommendation is required", i)
		}
	}

	switch jc.job.Kind {
	case model.JobResearch:
		if out.Brief == nil || strings.TrimSpace(out.Brief.Summary) == "" {
			bad("brief with a summary is required")
		}
	case model.JobDesign:
		current := map[string]bool{}
		for _, r := range jc.ix.kind(model.KindSection, model.SectionCurrent) {
			current[r.Key] = true
		}
		seen := map[string]bool{}
		for i, s := range out.Sections {
			switch {
			case strings.TrimSpace(s.Key) == "":
				bad("sections[%d].key is required", i)
			case seen[s.Key]:
				bad("section key %q appears twice", s.Key)
			}
			if strings.TrimSpace(s.Title) == "" || strings.TrimSpace(s.Body) == "" {
				bad("sections[%d] needs title and body", i)
			}
			seen[s.Key] = true
			current[s.Key] = true
		}
		for _, k := range out.RemoveSections {
			if seen[k] {
				bad("section %q is both put and removed", k)
			} else if !current[k] {
				bad("remove_sections names unknown section %q", k)
			}
			delete(current, k)
		}
		if len(current) == 0 {
			bad("the design needs at least one section")
		}
		if strings.TrimSpace(out.Rationale) == "" {
			bad("rationale is required")
		}
	case model.JobChallenge, model.JobPlanCheck, model.JobReview:
		if out.Verdict == "" {
			bad("verdict is required (approve or challenge)")
		}
	case model.JobPlan:
		validatePlan(jc, out.Tasks, bad)
	case model.JobIntegrate:
		if out.BuildResult != model.ResultPass && out.BuildResult != model.ResultFail {
			bad("build_result %q must be pass or fail", out.BuildResult)
		}
		if strings.TrimSpace(out.BuildCommand) == "" {
			bad("build_command is required")
		}
	case model.JobVerify:
		if len(out.Evidence) == 0 && len(out.Findings) == 0 && len(out.Questions) == 0 {
			bad("record evidence for at least one criterion (or report findings/questions explaining why none could be verified)")
		}
		seen := map[string]bool{}
		for i, e := range out.Evidence {
			r, ok := jc.ix.get(e.CriterionID)
			switch {
			case !ok || r.Kind != model.KindCriterion:
				bad("evidence[%d].criterion_id %q is not a criterion ID", i, e.CriterionID)
			case r.State != model.CritActive:
				bad("evidence[%d]: criterion %s is not active", i, e.CriterionID)
			case seen[e.CriterionID]:
				bad("criterion %s has more than one evidence item", e.CriterionID)
			}
			seen[e.CriterionID] = true
			if e.Result != model.ResultPass && e.Result != model.ResultFail {
				bad("evidence[%d].result %q must be pass or fail", i, e.Result)
			}
			if strings.TrimSpace(e.Procedure) == "" {
				bad("evidence[%d].procedure is required", i)
			}
		}
	}
	if len(problems) > 0 {
		return nil, errors.New(strings.Join(problems, "; "))
	}
	return &out, nil
}

func validatePlan(jc *jobContext, tasks []api.PlanTask, bad func(string, ...any)) {
	if len(tasks) == 0 {
		bad("at least one task is required")
		return
	}
	keys := map[string]bool{}
	for i, t := range tasks {
		switch {
		case strings.TrimSpace(t.Key) == "":
			bad("tasks[%d].key is required", i)
		case keys[t.Key]:
			bad("task key %q appears twice", t.Key)
		}
		keys[t.Key] = true
		if strings.TrimSpace(t.Title) == "" {
			bad("tasks[%d].title is required", i)
		}
	}
	covered := map[string]bool{}
	deps := map[string][]string{}
	for _, t := range tasks {
		for _, c := range t.Criteria {
			r, ok := jc.ix.get(c)
			if !ok || r.Kind != model.KindCriterion || r.State != model.CritActive {
				bad("task %q references unknown or inactive criterion %q", t.Key, c)
			}
			covered[c] = true
		}
		for _, d := range t.Deps {
			if !keys[d] {
				bad("task %q depends on unknown task key %q", t.Key, d)
			}
		}
		deps[t.Key] = t.Deps
	}
	for _, r := range jc.activeCriteria() {
		if decode[model.Criterion](r).Required && !covered[r.ID] {
			bad("required criterion %s is not covered by any task", r.ID)
		}
	}
	state := map[string]int{}
	var visit func(k string) bool
	visit = func(k string) bool {
		if state[k] == 1 {
			return false
		}
		if state[k] == 2 {
			return true
		}
		state[k] = 1
		for _, d := range deps[k] {
			if keys[d] && !visit(d) {
				return false
			}
		}
		state[k] = 2
		return true
	}
	for _, t := range tasks {
		if !visit(t.Key) {
			bad("task dependencies contain a cycle (at %q)", t.Key)
			break
		}
	}
}

func change(op, id string, expectedRev *int, data any) api.Change {
	b, err := json.Marshal(data)
	if err != nil {
		panic(err)
	}
	return api.Change{Op: op, ID: id, ExpectedRev: expectedRev, Data: b}
}

func intp(n int) *int { return &n }

// hasBlocking reports whether any finding is blocking.
func hasBlocking(fs []api.FindingOpen) bool {
	for _, f := range fs {
		if f.Severity == model.SeverityBlocking {
			return true
		}
	}
	return false
}

// approval builds an approval.submit, downgrading approve to challenge when
// the same output carries blocking findings: agreement never overrides a
// failing check (invariant 8).
func approval(target model.Record, commit string, out *api.WorkerOutput) api.Change {
	verdict := out.Verdict
	rationale := out.Rationale
	if strings.TrimSpace(rationale) == "" {
		rationale = out.Summary
	}
	if verdict == model.VerdictApprove && hasBlocking(out.Findings) {
		verdict = model.VerdictChallenge
		rationale += "\n\n[Accord: verdict downgraded from approve to challenge because the same review reported blocking findings.]"
	}
	return change(api.OpApprovalSubmit, "", nil, api.ApprovalSubmit{
		Target:          model.Ref{ID: target.ID, Rev: target.Rev},
		CandidateCommit: commit,
		Verdict:         verdict,
		Rationale:       rationale,
		Conditions:      out.Conditions,
	})
}

// buildReport translates validated worker output into ONE report under the
// attempt's request ID. Commits come from the worktree, never from the
// worker. Expected pins the revisions of the records that were judged.
func buildReport(jc *jobContext, out *api.WorkerOutput, logRef *model.ArtifactRef) (api.ReportRequest, error) {
	req := api.ReportRequest{
		RequestID:        jc.attempt.RequestID,
		ObjectiveID:      jc.job.ObjectiveID,
		Expected:         map[string]int{},
		LastProcessedSeq: jc.snap.Cursor,
		Note:             out.Summary,
	}
	expect := func(r *model.Record) {
		if r != nil {
			req.Expected[r.ID] = r.Rev
		}
	}
	add := func(c api.Change) { req.Changes = append(req.Changes, c) }

	findings := out.Findings
	questions := out.Questions

	switch jc.job.Kind {
	case model.JobResearch:
		br := *out.Brief
		if br.Sources == nil {
			br.Sources = []model.Source{}
		}
		expect(jc.ix.latest(model.KindBrief, model.BriefCurrent))
		add(change(api.OpBriefPut, "", nil, br))

	case model.JobDesign:
		for _, r := range jc.ix.kind(model.KindSection, model.SectionCurrent) {
			r := r
			expect(&r)
		}
		for _, s := range out.Sections {
			add(change(api.OpSectionPut, "", nil, s))
		}
		for _, k := range out.RemoveSections {
			add(change(api.OpSectionRemove, "", nil, api.SectionRemove{Key: k}))
		}
		add(change(api.OpBaselinePropose, "", nil, api.BaselinePropose{Rationale: out.Rationale}))

	case model.JobChallenge:
		expect(jc.baseline)
		add(approval(*jc.baseline, "", out))

	case model.JobPlan:
		expect(jc.baseline)
		add(change(api.OpPlanPropose, "", nil, api.PlanPropose{Tasks: out.Tasks}))

	case model.JobPlanCheck:
		expect(jc.plan)
		add(approval(*jc.plan, "", out))

	case model.JobImplement:
		if strings.TrimSpace(out.Blocker) != "" {
			add(change(api.OpTaskBlock, jc.task.ID, intp(jc.task.Rev), api.Reason{Reason: out.Blocker}))
			break
		}
		head := jc.ws.head
		prev := decode[model.Task](*jc.task).CandidateCommit
		if head == "" || head == jc.ws.base {
			return req, errNoChanges
		}
		if head == prev {
			return req, fmt.Errorf("no new changes produced: HEAD %s is the candidate already reviewed", head)
		}
		add(change(api.OpTaskSubmit, jc.task.ID, intp(jc.task.Rev), api.TaskSubmit{CandidateCommit: head, Summary: out.Summary, BaseCommit: jc.ws.base, Branch: jc.ws.branch}))
		questions = defaultBlocks(questions, jc.task.ID)

	case model.JobReview:
		expect(jc.task)
		add(approval(*jc.task, jc.ws.commit, out))
		questions = defaultBlocks(questions, jc.task.ID)

	case model.JobIntegrate:
		for _, tc := range jc.ws.approved {
			req.Expected[tc.TaskID] = tc.Rev
		}
		env := out.Environment
		if strings.TrimSpace(env) == "" {
			env = jc.ws.envName
		}
		add(change(api.OpCandidateRecord, "", nil, api.CandidateRecord{
			Commit: jc.ws.head, Branch: jc.ws.branch, Tasks: jc.ws.approved,
			BuildCommand: out.BuildCommand, Environment: env, BuildResult: out.BuildResult,
			BuildLog: logRef, Notes: out.Summary,
		}))

	case model.JobVerify:
		expect(jc.candidate)
		for _, e := range out.Evidence {
			crit, _ := jc.ix.get(e.CriterionID)
			req.Expected[crit.ID] = crit.Rev
			e.CriterionRev = crit.Rev
			e.CandidateID = jc.candidate.ID
			if strings.TrimSpace(e.Environment) == "" {
				e.Environment = jc.ws.envName
			}
			if logRef != nil {
				e.Artifacts = append(append([]model.ArtifactRef{}, e.Artifacts...), *logRef)
			}
			add(change(api.OpEvidenceRecord, "", nil, e))
		}

	default:
		return req, fmt.Errorf("unsupported job kind %q", jc.job.Kind)
	}

	for _, f := range findings {
		if f.TaskID == "" && jc.task != nil {
			f.TaskID = jc.task.ID
		}
		if f.Criteria == nil {
			f.Criteria = []string{}
		}
		add(change(api.OpFindingOpen, "", nil, f))
	}
	for _, q := range questions {
		add(change(api.OpQuestionAsk, "", nil, q))
	}
	if len(req.Expected) == 0 {
		req.Expected = nil
	}
	return req, nil
}

// defaultBlocks makes task-scoped questions block their task rather than
// the whole objective when the worker did not say otherwise.
func defaultBlocks(qs []api.QuestionAsk, taskID string) []api.QuestionAsk {
	out := make([]api.QuestionAsk, len(qs))
	for i, q := range qs {
		if len(q.Blocks) == 0 {
			q.Blocks = []string{taskID}
		}
		out[i] = q
	}
	return out
}
