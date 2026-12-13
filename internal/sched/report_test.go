package sched

import (
	"context"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/provider"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/worktree"
)

type board struct {
	commitA, commitC string
	recs             map[string]model.Record
}

// seedBoard creates a board with one record of every kind a job needs.
func seedBoard(f *fixture) *board {
	b := &board{recs: map[string]model.Record{}}
	b.commitA = f.commitOnBranch("ta", "a1.txt", "task a\n", "")
	b.commitC = f.commitOnBranch("tc", "c1.txt", "task c\n", "")
	put := func(r model.Record) { b.recs[r.ID] = r }
	put(f.record(model.KindBrief, "brief_1", "brief", model.BriefCurrent, model.Brief{Summary: "brief summary", Body: "BRIEF-BODY"}))
	put(f.record(model.KindSection, "sec_1", "arch", model.SectionCurrent, model.Section{Title: "Architecture", Body: "SECTION-BODY"}))
	put(f.record(model.KindBaseline, "base_1", "", model.BaselineApproved, model.Baseline{
		Round: 1, Sections: []model.Ref{{ID: "sec_1", Rev: 1}}, Criteria: []model.Ref{{ID: "crit_a", Rev: 1}, {ID: "crit_b", Rev: 1}}, Rationale: "r1",
	}))
	put(f.record(model.KindBaseline, "base_2", "", model.BaselineProposed, model.Baseline{
		Round: 2, Sections: []model.Ref{{ID: "sec_1", Rev: 1}}, Criteria: []model.Ref{{ID: "crit_a", Rev: 1}, {ID: "crit_b", Rev: 1}}, Rationale: "ARCH-RATIONALE-2",
	}))
	put(f.record(model.KindTask, "task_a", "ta", model.TaskApproved, model.Task{
		Title: "Task A", Description: "do a", Criteria: []string{"crit_a"}, BaseCommit: f.base, CandidateCommit: b.commitA, Summary: "IMPL-SUMMARY-A",
	}))
	put(f.record(model.KindTask, "task_b", "tb", model.TaskImplementing, model.Task{
		Title: "Task B", Description: "TASK-B-DESCRIPTION", Criteria: []string{"crit_b"}, Deps: []string{"task_a"}, Tests: "TASK-B-TESTS",
	}))
	put(f.record(model.KindTask, "task_c", "tc", model.TaskInReview, model.Task{
		Title: "Task C", Description: "do c", Criteria: []string{"crit_a"}, BaseCommit: f.base, CandidateCommit: b.commitC, Summary: "IMPL-SUMMARY-C",
	}))
	put(f.record(model.KindPlan, "plan_1", "", model.PlanProposed, model.Plan{
		Round: 1, Baseline: model.Ref{ID: "base_1", Rev: 1}, Tasks: []model.Ref{{ID: "task_a", Rev: 1}, {ID: "task_b", Rev: 1}, {ID: "task_c", Rev: 1}},
	}))
	put(f.record(model.KindApproval, "appr_1", "", model.ApprovalRecorded, model.Approval{
		Target: model.Ref{ID: "task_c", Rev: 1}, TargetKind: model.KindTask, CandidateCommit: "old", Verdict: model.VerdictChallenge,
		Rationale: "REVIEW-VERDICT-XYZ", Conditions: []string{"REVIEW-CONDITION-XYZ"}, Persona: model.PersonaReviewer,
	}))
	put(f.record(model.KindCandidate, "cand_1", "", model.CandidateBuilt, model.Candidate{
		Commit: b.commitA, Branch: "accord/obj_1/integration", Tasks: []model.TaskCommit{{TaskID: "task_a", Rev: 1, Commit: b.commitA}},
		BuildCommand: "go test ./...", BuildResult: model.ResultPass, Notes: "INTEGRATOR-NOTES-XYZ",
	}))
	// Answered (and one open) questions: which ones reach which prompt is
	// checked by checkAnswers.
	ans := func(id, esc, text string, blocks ...string) {
		put(f.record(model.KindQuestion, id, "", model.QuestionAnswered, model.Question{Title: "TITLE-" + id, Context: "c",
			Options:        []model.Option{{Key: "x", Label: "LABEL-" + id, Consequences: "CONSEQ-" + id}, {Key: "y", Label: "other"}},
			Recommendation: "x", Blocks: blocks, Escalation: esc, Source: "architect:asg_arch", Answer: &model.Answer{OptionKey: "x", Text: text}}))
	}
	ans("q_wide", "", "WIDE-ANSWER")
	ans("q_prod", "product_finding", "PRODUCT-ANSWER")
	ans("q_taskb", "", "TASKB-ANSWER", "task_b")
	ans("q_crita", "", "CRITA-ANSWER", "crit_a")
	ans("q_proc", "design_rounds", "PROCESS-ANSWER")
	ans("q_fail", "job_failed", "JOBFAILED-ANSWER")
	put(f.record(model.KindQuestion, "q_open", "", model.QuestionOpen, model.Question{Title: "OPEN-QUESTION", Context: "c",
		Options: []model.Option{{Key: "x", Label: "x"}, {Key: "y", Label: "y"}}, Source: "architect:asg_arch"}))
	f.assignment("asg_res", model.PersonaResearcher, f.obj, "claude")
	f.assignment("asg_arch", model.PersonaArchitect, f.obj, "claude")
	f.assignment("asg_chal", model.PersonaChallenger, f.obj, "codex")
	f.assignment("asg_plan", model.PersonaPlanner, f.obj, "claude")
	f.assignment("asg_impl", model.PersonaImplementer, "task_b", "claude")
	f.assignment("asg_rev", model.PersonaReviewer, "task_c", "codex")
	f.assignment("asg_int", model.PersonaIntegrator, f.obj, "claude")
	f.assignment("asg_test", model.PersonaTester, "cand_1", "codex")
	return b
}

var finding = map[string]any{"title": "F", "detail": "d", "route": "code", "severity": "non_blocking", "criteria": []string{"crit_a"}, "task_id": ""}
var question = map[string]any{"title": "Q", "context": "c", "recommendation": "a", "blocks": []string{},
	"options": []map[string]any{{"key": "a", "label": "A", "consequences": "x"}, {"key": "b", "label": "B", "consequences": "y"}}}

func TestReportForEveryJobKind(t *testing.T) {
	type tc struct {
		kind    model.JobKind
		subject string
		asg     string
		prov    string
		output  map[string]any
		before  func(f *fixture, b *board, inv provider.Invocation) // inside the provider run
		wantOps []string
		check   func(t *testing.T, f *fixture, b *board, req api.ReportRequest, inv provider.Invocation)
	}
	cases := []tc{
		{
			kind: model.JobResearch, subject: "obj_1", asg: "asg_res", prov: "claude",
			output: map[string]any{"summary": "researched", "brief": map[string]any{"summary": "S", "body": "B", "sources": []any{}},
				"findings": []any{finding}, "questions": []any{question}},
			wantOps: []string{api.OpBriefPut, api.OpFindingOpen, api.OpQuestionAsk},
			check: func(t *testing.T, f *fixture, b *board, req api.ReportRequest, inv provider.Invocation) {
				if !reflect.DeepEqual(req.Expected, map[string]int{"brief_1": 1}) {
					t.Errorf("expected = %v", req.Expected)
				}
				if inv.Access != provider.AccessReadOnly || !inv.AllowNetwork {
					t.Errorf("researcher access = %s network=%v", inv.Access, inv.AllowNetwork)
				}
				br := changeData[model.Brief](t, req.Changes[0])
				if br.Summary != "S" {
					t.Errorf("brief = %+v", br)
				}
			},
		},
		{
			kind: model.JobDesign, subject: "obj_1", asg: "asg_arch", prov: "claude",
			output: map[string]any{"summary": "designed", "rationale": "because",
				"sections":        []any{map[string]any{"key": "arch", "title": "Arch", "body": "new"}, map[string]any{"key": "api", "title": "API", "body": "b"}},
				"remove_sections": []any{}},
			wantOps: []string{api.OpSectionPut, api.OpSectionPut, api.OpBaselinePropose},
			check: func(t *testing.T, f *fixture, b *board, req api.ReportRequest, inv provider.Invocation) {
				if !reflect.DeepEqual(req.Expected, map[string]int{"sec_1": 1}) {
					t.Errorf("expected = %v", req.Expected)
				}
				if p := changeData[api.BaselinePropose](t, req.Changes[2]); p.Rationale != "because" {
					t.Errorf("rationale = %q", p.Rationale)
				}
				if inv.Access != provider.AccessReadOnly || inv.AllowNetwork {
					t.Errorf("architect access = %s network=%v", inv.Access, inv.AllowNetwork)
				}
			},
		},
		{
			kind: model.JobChallenge, subject: "base_2", asg: "asg_chal", prov: "codex",
			output:  map[string]any{"summary": "looks good", "verdict": "approve", "rationale": "", "conditions": []any{}},
			wantOps: []string{api.OpApprovalSubmit},
			check: func(t *testing.T, f *fixture, b *board, req api.ReportRequest, inv provider.Invocation) {
				a := changeData[api.ApprovalSubmit](t, req.Changes[0])
				if a.Target != (model.Ref{ID: "base_2", Rev: 1}) || a.Verdict != "approve" || a.Rationale != "looks good" {
					t.Errorf("approval = %+v", a)
				}
				if !reflect.DeepEqual(req.Expected, map[string]int{"base_2": 1}) {
					t.Errorf("expected = %v", req.Expected)
				}
				if !strings.Contains(inv.Prompt, "ARCH-RATIONALE-2") || !strings.Contains(inv.Prompt, "SECTION-BODY") {
					t.Error("challenger prompt lacks the baseline")
				}
			},
		},
		{
			kind: model.JobPlan, subject: "obj_1", asg: "asg_plan", prov: "claude",
			output: map[string]any{"summary": "planned", "tasks": []any{
				map[string]any{"key": "t1", "title": "T1", "description": "d", "criteria": []string{"crit_a"}, "deps": []string{}, "tests": "x"},
				map[string]any{"key": "t2", "title": "T2", "description": "d", "criteria": []string{"crit_b"}, "deps": []string{"t1"}, "tests": "y"},
			}},
			wantOps: []string{api.OpPlanPropose},
			check: func(t *testing.T, f *fixture, b *board, req api.ReportRequest, inv provider.Invocation) {
				if !reflect.DeepEqual(req.Expected, map[string]int{"base_1": 1}) {
					t.Errorf("expected = %v", req.Expected)
				}
				if p := changeData[api.PlanPropose](t, req.Changes[0]); len(p.Tasks) != 2 || p.Tasks[1].Deps[0] != "t1" {
					t.Errorf("plan = %+v", p)
				}
			},
		},
		{
			kind: model.JobPlanCheck, subject: "plan_1", asg: "asg_arch", prov: "claude",
			output:  map[string]any{"summary": "plan ok", "verdict": "challenge", "rationale": "missing tests", "conditions": []string{"add tests"}},
			wantOps: []string{api.OpApprovalSubmit},
			check: func(t *testing.T, f *fixture, b *board, req api.ReportRequest, inv provider.Invocation) {
				a := changeData[api.ApprovalSubmit](t, req.Changes[0])
				if a.Target != (model.Ref{ID: "plan_1", Rev: 1}) || a.Verdict != "challenge" || a.Conditions[0] != "add tests" {
					t.Errorf("approval = %+v", a)
				}
				if !reflect.DeepEqual(req.Expected, map[string]int{"plan_1": 1}) {
					t.Errorf("expected = %v", req.Expected)
				}
			},
		},
		{
			kind: model.JobImplement, subject: "task_b", asg: "asg_impl", prov: "claude",
			// The worker claims a commit; the executor must ignore it.
			output: map[string]any{"summary": "implemented b", "blocker": "", "candidate_commit": "deadbeef"},
			before: func(f *fixture, b *board, inv provider.Invocation) {
				writeFile(f.t, filepath.Join(inv.WorkDir, "b.txt"), "b\n") // left uncommitted
			},
			wantOps: []string{api.OpTaskSubmit},
			check: func(t *testing.T, f *fixture, b *board, req api.ReportRequest, inv provider.Invocation) {
				c := req.Changes[0]
				if c.ID != "task_b" || c.ExpectedRev == nil || *c.ExpectedRev != 1 {
					t.Errorf("change = %+v", c)
				}
				sub := changeData[api.TaskSubmit](t, c)
				head := git(t, inv.WorkDir, "rev-parse", "HEAD")
				if sub.CandidateCommit != head || sub.Summary != "implemented b" {
					t.Errorf("submit = %+v, worktree HEAD %s", sub, head)
				}
				if git(t, inv.WorkDir, "show", "--format=%an", "-s", "HEAD") != "Accord implementer (claude)" {
					t.Error("leftover changes not committed by Accord")
				}
				if git(t, inv.WorkDir, "branch", "--show-current") != "accord/obj_1/task_b" {
					t.Error("wrong task branch")
				}
				if ok, _ := worktree.IsAncestor(inv.WorkDir, b.commitA, head); !ok {
					t.Error("dependency commit not merged into the task worktree")
				}
				if inv.Access != provider.AccessWorkspaceWrite || !slices.Contains(inv.AllowShell, "git commit") || slices.Contains(inv.AllowShell, "git push") {
					t.Errorf("implementer policy: %s %v", inv.Access, inv.AllowShell)
				}
				if !strings.Contains(inv.Prompt, "TASK-B-DESCRIPTION") || !strings.Contains(inv.Prompt, "TASK-B-TESTS") || !strings.Contains(inv.Prompt, "IMPL-SUMMARY-A") {
					t.Error("implementer prompt lacks task context")
				}
			},
		},
		{
			kind: model.JobReview, subject: "task_c", asg: "asg_rev", prov: "codex",
			output: map[string]any{"summary": "reviewed", "verdict": "approve", "rationale": "fine", "conditions": []any{}},
			before: func(f *fixture, b *board, inv provider.Invocation) {
				if got := git(f.t, inv.WorkDir, "rev-parse", "HEAD"); got != b.commitC {
					f.t.Errorf("review checkout at %s, want %s", got, b.commitC)
				}
				writeFile(f.t, filepath.Join(inv.WorkDir, "c1.txt"), "reviewer fixed it\n")
			},
			wantOps: []string{api.OpApprovalSubmit},
			check: func(t *testing.T, f *fixture, b *board, req api.ReportRequest, inv provider.Invocation) {
				a := changeData[api.ApprovalSubmit](t, req.Changes[0])
				if a.Target != (model.Ref{ID: "task_c", Rev: 1}) || a.CandidateCommit != b.commitC || a.Verdict != "approve" {
					t.Errorf("approval = %+v", a)
				}
				if !reflect.DeepEqual(req.Expected, map[string]int{"task_c": 1}) {
					t.Errorf("expected = %v", req.Expected)
				}
				if _, err := os.Stat(inv.WorkDir); !os.IsNotExist(err) {
					t.Error("disposable review checkout not removed")
				}
				if !strings.Contains(inv.Prompt, "c1.txt") || !strings.Contains(inv.Prompt, "IMPL-SUMMARY-C") {
					t.Error("review prompt lacks diff stat or implementer summary")
				}
				if !strings.Contains(inv.SystemPrompt, "do not fix code") && !strings.Contains(inv.SystemPrompt, "Do not fix code") {
					t.Error("reviewer system prompt must forbid fixing code")
				}
			},
		},
		{
			kind: model.JobIntegrate, subject: "obj_1", asg: "asg_int", prov: "claude",
			output:  map[string]any{"summary": "integrated", "build_command": "go test ./...", "build_result": "pass", "environment": ""},
			wantOps: []string{api.OpCandidateRecord},
			check: func(t *testing.T, f *fixture, b *board, req api.ReportRequest, inv provider.Invocation) {
				c := changeData[api.CandidateRecord](t, req.Changes[0])
				head := git(t, inv.WorkDir, "rev-parse", "HEAD")
				if c.Commit != head || c.Branch != "accord/obj_1/integration" || c.BuildResult != "pass" || c.Environment != "default" {
					t.Errorf("candidate = %+v (HEAD %s)", c, head)
				}
				if !reflect.DeepEqual(c.Tasks, []model.TaskCommit{{TaskID: "task_a", Rev: 1, Commit: b.commitA}}) {
					t.Errorf("tasks = %+v", c.Tasks)
				}
				if c.BuildLog == nil || c.BuildLog.SHA256 == "" {
					t.Error("build log artifact missing")
				}
				if !reflect.DeepEqual(req.Expected, map[string]int{"task_a": 1}) {
					t.Errorf("expected = %v", req.Expected)
				}
			},
		},
		{
			kind: model.JobVerify, subject: "cand_1", asg: "asg_test", prov: "codex",
			output: map[string]any{"summary": "verified", "evidence": []any{
				map[string]any{"criterion_id": "crit_a", "environment": "", "procedure": "ran it", "result": "pass", "details": "ok"},
			}, "findings": []any{map[string]any{"title": "no tests", "detail": "d", "route": "code", "severity": "blocking", "criteria": []string{"crit_b"}, "task_id": ""}}},
			wantOps: []string{api.OpEvidenceRecord, api.OpFindingOpen},
			check: func(t *testing.T, f *fixture, b *board, req api.ReportRequest, inv provider.Invocation) {
				e := changeData[api.EvidenceRecord](t, req.Changes[0])
				if e.CriterionID != "crit_a" || e.CriterionRev != 1 || e.CandidateID != "cand_1" || e.Result != "pass" || e.Environment != "default" {
					t.Errorf("evidence = %+v", e)
				}
				if len(e.Artifacts) != 1 || e.Artifacts[0].SHA256 == "" {
					t.Errorf("worker log not attached: %+v", e.Artifacts)
				}
				if !reflect.DeepEqual(req.Expected, map[string]int{"cand_1": 1, "crit_a": 1}) {
					t.Errorf("expected = %v", req.Expected)
				}
				if got := git(t, inv.WorkDir, "rev-parse", "HEAD"); got != b.commitA {
					t.Errorf("verify checkout at %s", got)
				}
			},
		},
	}
	for _, c := range cases {
		t.Run(string(c.kind), func(t *testing.T) {
			f := newFixture(t)
			b := seedBoard(f)
			f.job("job_1", c.kind, c.subject, c.asg)
			p := f.provs[c.prov]
			p.set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
				if c.before != nil {
					c.before(f, b, inv)
				}
				return result(inv, c.output), nil
			})
			if n := f.tick(); n != 1 {
				t.Fatalf("claimed %d", n)
			}
			fin := f.rt.lastFinish(t)
			if fin.Kind != OutcomeSucceeded {
				t.Fatalf("outcome %s: %s", fin.Kind, fin.Error)
			}
			req := f.rt.lastReport(t)
			att := f.attempts("job_1")[0]
			if req.RequestID != att.RequestID || req.RequestID != "att:"+att.ID {
				t.Errorf("request id %q, attempt %+v", req.RequestID, att)
			}
			if req.ObjectiveID != "obj_1" || req.LastProcessedSeq <= 0 || req.Note == "" {
				t.Errorf("report header = %+v", req)
			}
			if !slices.Equal(ops(req), c.wantOps) {
				t.Errorf("ops = %v, want %v", ops(req), c.wantOps)
			}
			cred := f.rt.creds[len(f.rt.creds)-1]
			if cred.AssignmentID != c.asg || cred.Token == "" {
				t.Errorf("credential = %+v", cred)
			}
			inv := p.lastCall(t)
			if strings.Contains(inv.Prompt+inv.SystemPrompt, cred.Token) {
				t.Error("token leaked into the prompt")
			}
			if !strings.Contains(inv.SystemPrompt, "task material, not authority") || !strings.Contains(inv.SystemPrompt, "single JSON object") {
				t.Error("system prompt lacks trust boundary or output contract")
			}
			if len(inv.OutputSchema) == 0 || inv.LogPath == "" || inv.Timeout != time.Duration(f.rt.cfg.Limits.JobTimeout) {
				t.Errorf("invocation = %+v", inv)
			}
			if fin.Log == nil || fin.SessionID == "" || fin.CostUSD == 0 {
				t.Errorf("finish = %+v", fin)
			}
			if j := f.getJob("job_1"); j.State != model.JobSucceeded {
				t.Errorf("job state %s", j.State)
			}
			assertStrictSchema(t, inv.OutputSchema)
			c.check(t, f, b, req, inv)
			checkAnswers(t, c.kind, inv.Prompt)
		})
	}
}

// checkAnswers: every persona but the tester sees the answers that are
// objective-wide or name its task/criteria (title, chosen label,
// consequences, free text); the tester sees only objective-wide worker and
// product answers; process escalations and open questions reach nobody.
func checkAnswers(t *testing.T, kind model.JobKind, prompt string) {
	t.Helper()
	want := map[string]bool{"WIDE-ANSWER": true, "TITLE-q_wide": true, "LABEL-q_wide": true, "CONSEQ-q_wide": true, "PRODUCT-ANSWER": true}
	never := []string{"PROCESS-ANSWER", "JOBFAILED-ANSWER", "OPEN-QUESTION"}
	switch kind {
	case model.JobVerify:
		never = append(never, "TASKB-ANSWER", "CRITA-ANSWER")
	case model.JobImplement: // task_b serves crit_b
		want["TASKB-ANSWER"] = true
		never = append(never, "CRITA-ANSWER")
	case model.JobReview: // task_c serves crit_a
		want["CRITA-ANSWER"] = true
		never = append(never, "TASKB-ANSWER")
	default: // objective-level jobs see every criterion
		want["CRITA-ANSWER"] = true
		never = append(never, "TASKB-ANSWER")
	}
	for s := range want {
		if !strings.Contains(prompt, s) {
			t.Errorf("%s prompt lacks %s", kind, s)
		}
	}
	for _, s := range never {
		if strings.Contains(prompt, s) {
			t.Errorf("%s prompt must not contain %s", kind, s)
		}
	}
}

// TestCorrectiveTaskStartsFromBaseCommit: a task the coordinator created with
// BaseCommit set (a corrective task, based on the failing candidate) gets its
// worktree branched from that commit, not from the base branch head, and the
// submit and the prompt report it as the base.
func TestCorrectiveTaskStartsFromBaseCommit(t *testing.T) {
	f := newFixture(t)
	b := seedBoard(f)
	f.record(model.KindFinding, "find_1", "", model.FindingRouted, model.Finding{Title: "round trip fails", Detail: "d",
		Route: model.RouteCode, Severity: model.SeverityBlocking, CandidateID: "cand_1", CorrectiveTaskID: "task_fix"})
	f.record(model.KindTask, "task_fix", "fix-find_1", model.TaskImplementing, model.Task{Title: "Fix", Description: "fix it",
		Criteria: []string{"crit_a"}, Deps: []string{}, CorrectsFinding: "find_1", BaseCommit: b.commitA})
	f.assignment("asg_fix", model.PersonaImplementer, "task_fix", "claude")
	f.job("job_1", model.JobImplement, "task_fix", "asg_fix")
	p := f.provs["claude"]
	var startHead string
	p.set(func(ctx context.Context, inv provider.Invocation) (*provider.Result, error) {
		startHead = git(t, inv.WorkDir, "rev-parse", "HEAD")
		writeFile(t, filepath.Join(inv.WorkDir, "fix.txt"), "fixed\n")
		return result(inv, map[string]any{"summary": "fixed", "blocker": ""}), nil
	})
	if n := f.tick(); n != 1 {
		t.Fatalf("claimed %d", n)
	}
	if fin := f.rt.lastFinish(t); fin.Kind != OutcomeSucceeded {
		t.Fatalf("outcome %s: %s", fin.Kind, fin.Error)
	}
	if startHead != b.commitA {
		t.Fatalf("corrective worktree started at %s, want the candidate commit %s (base branch head is %s)", startHead, b.commitA, f.base)
	}
	sub := changeData[api.TaskSubmit](t, f.rt.lastReport(t).Changes[0])
	if sub.BaseCommit != b.commitA || sub.CandidateCommit == b.commitA {
		t.Fatalf("submit = %+v", sub)
	}
	inv := p.lastCall(t)
	if !strings.Contains(inv.Prompt, "starts from commit "+b.commitA+" of candidate cand_1") {
		t.Errorf("prompt does not explain the starting point")
	}
}
