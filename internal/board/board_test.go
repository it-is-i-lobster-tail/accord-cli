package board

import (
	"encoding/json"
	"strings"
	"testing"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

func TestReadyHappyPath(t *testing.T) {
	b := ready(t).board()
	r, gaps := b.Readiness()
	if r != model.Ready || len(gaps) != 0 {
		t.Fatalf("readiness %s gaps %+v", r, gaps)
	}
	if p := b.Phase(); p != model.PhaseDone {
		t.Fatalf("phase %s", p)
	}
	wantStatus(t, b, "crit_a", StatusSatisfied)
	wantStatus(t, b, "crit_b", StatusSatisfied)
	cs := wantStatus(t, b, "crit_opt", StatusMissingEvidence) // optional: never blocks
	if strings.Join(cs.TaskIDs, ",") != "task_1" {
		t.Fatalf("task ids %v", cs.TaskIDs)
	}
	if s := wantStatus(t, b, "crit_a", StatusSatisfied); s.EvidenceID != "evid_a1" {
		t.Fatalf("evidence id %q", s.EvidenceID)
	}
	if len(b.StaleApprovals()) != 0 {
		t.Fatalf("stale approvals %+v", b.StaleApprovals())
	}
}

func TestLoadErrors(t *testing.T) {
	cases := map[string]func(s *State){
		"no objective": func(s *State) { s.Objective = model.Record{} },
		"wrong kind":   func(s *State) { s.Objective.Kind = model.KindTask },
		"bad obj data": func(s *State) { s.Objective.Data = json.RawMessage(`{"title":`) },
		"malformed":    func(s *State) { s.Records[0].Data = json.RawMessage(`[1,2]`) },
		"empty data":   func(s *State) { s.Records[0].Data = nil },
		"null data":    func(s *State) { s.Records[0].Data = json.RawMessage(`null`) },
		"other obj":    func(s *State) { s.Records[0].ObjectiveID = "obj_2" },
		"duplicate":    func(s *State) { s.Records = append(s.Records, s.Records[0]) },
		"unknown kind": func(s *State) { s.Records[0].Kind = "widget" },
		"empty id":     func(s *State) { s.Records[0].ID = "" },
		"type mismatch": func(s *State) {
			s.Records[0].Data = json.RawMessage(`{"round":"x"}`)
			s.Records[0].Kind = model.KindBaseline
		},
	}
	for name, mutate := range cases {
		t.Run(name, func(t *testing.T) {
			s := ready(t).state()
			mutate(&s)
			if _, err := Load(s); err == nil {
				t.Fatal("want error")
			}
		})
	}
	// objective also listed in Records is tolerated
	f := ready(t)
	s := f.state()
	s.Records = append(s.Records, f.obj)
	if _, err := Load(s); err != nil {
		t.Fatal(err)
	}
}

func TestAccessors(t *testing.T) {
	b := ready(t).board()
	if len(b.Criteria()) != 3 || len(b.ActiveCriteria()) != 3 || len(b.Tasks()) != 2 || len(b.Sections()) != 2 {
		t.Fatal("counts")
	}
	if s, ok := b.SectionByKey("api"); !ok || s.Data.Title != "Section api" {
		t.Fatal("section by key")
	}
	if br, ok := b.Brief(); !ok || br.Data.Summary == "" || !b.HasCurrentBrief() {
		t.Fatal("brief")
	}
	if lb, ok := b.LatestBaseline(); !ok || lb.Rec.ID != "base_1" {
		t.Fatal("latest baseline")
	}
	if lp, ok := b.LatestPlan(); !ok || lp.Rec.ID != "plan_1" {
		t.Fatal("latest plan")
	}
	if c, ok := b.CurrentCandidate(); !ok || c.Rec.ID != "cand_1" {
		t.Fatal("current candidate")
	}
	if _, ok := b.TaskByID("crit_a"); ok {
		t.Fatal("lookup must check kind")
	}
	if len(b.ApprovalsFor("base_1")) != 2 || len(b.EvidenceFor("crit_a")) != 1 {
		t.Fatal("approvals/evidence for")
	}
	// records are ordered by created_at even though State listed them by ID desc
	cr := b.Criteria()
	if cr[0].Rec.ID != "crit_a" || cr[2].Rec.ID != "crit_opt" {
		t.Fatalf("order %s %s", cr[0].Rec.ID, cr[2].Rec.ID)
	}
}

// ---------------------------------------------------------------- approval currency

func TestApprovalCurrencyStateOnlyTransitionsKeepCurrent(t *testing.T) {
	f := ready(t)
	b := f.board()
	// base_1 went proposed(rev1) -> approved(rev2); approvals target rev 1.
	a, _ := b.ApprovalByID("appr_arch_base_1")
	if a.Data.Target.Rev != 1 || f.rev("base_1") != 2 || !b.ApprovalCurrent(a) {
		t.Fatalf("baseline approval should survive state-only transition")
	}
	// task approved after review: rev moved past the approval's target rev.
	r, _ := b.ApprovalByID("appr_rev_1")
	if r.Data.Target.Rev >= f.rev("task_1") || !b.ApprovalCurrent(r) {
		t.Fatalf("task approval should survive in_review -> approved")
	}
	// bookkeeping change on the task (summary) keeps it current
	mut(f, "task_1", "", func(d *model.Task) { d.Summary = "done" })
	b = f.board()
	r, _ = b.ApprovalByID("appr_rev_1")
	if !b.ApprovalCurrent(r) || !b.TaskApproved(mustTask(t, b, "task_1")) {
		t.Fatal("summary change must not reopen")
	}
}

func mustTask(t *testing.T, b *Board, id string) Task {
	t.Helper()
	x, ok := b.TaskByID(id)
	if !ok {
		t.Fatalf("no task %s", id)
	}
	return x
}

func TestApprovalCurrencyStale(t *testing.T) {
	cases := map[string]struct {
		appr   string
		mutate func(f *fx)
	}{
		"task new commit": {"appr_rev_1", func(f *fx) {
			mut(f, "task_1", model.TaskInReview, func(d *model.Task) { d.CandidateCommit = "c1b" })
		}},
		"task content change clears commit": {"appr_rev_1", func(f *fx) {
			mut(f, "task_1", model.TaskPending, func(d *model.Task) { d.Description = "new"; d.CandidateCommit = "" })
		}},
		"task back to pending": {"appr_rev_1", func(f *fx) { f.setState("task_1", model.TaskPending) }},
		"task cancelled":       {"appr_rev_1", func(f *fx) { f.setState("task_1", model.TaskCancelled) }},
		"reopened state":       {"appr_rev_1", func(f *fx) { f.setState("appr_rev_1", model.ApprovalReopened) }},
		"target rev from future": {"appr_rev_1", func(f *fx) {
			mut(f, "appr_rev_1", "", func(d *model.Approval) { d.Target.Rev = 99 })
		}},
		"wrong target kind": {"appr_rev_1", func(f *fx) {
			mut(f, "appr_rev_1", "", func(d *model.Approval) { d.TargetKind = model.KindPlan })
		}},
		"missing target": {"appr_rev_1", func(f *fx) {
			mut(f, "appr_rev_1", "", func(d *model.Approval) { d.Target.ID = "task_zz" })
		}},
		"baseline superseded": {"appr_arch_base_1", func(f *fx) { f.setState("base_1", model.BaselineSuperseded) }},
		"section edited": {"appr_chal_base_1", func(f *fx) {
			mut(f, "sec_api", "", func(d *model.Section) { d.Body = "changed" })
		}},
		"section removed": {"appr_chal_base_1", func(f *fx) { f.setState("sec_storage", model.SectionRemoved) }},
		"section added":   {"appr_chal_base_1", func(f *fx) { f.section("auth") }},
		"criterion revised": {"appr_arch_base_1", func(f *fx) {
			mut(f, "crit_a", "", func(d *model.Criterion) { d.Text = "stricter" })
		}},
		"criterion added": {"appr_arch_base_1", func(f *fx) { f.crit("crit_new", false) }},
		"plan superseded": {"appr_arch_plan_1", func(f *fx) { f.setState("plan_1", model.PlanSuperseded) }},
		"plan baseline changed": {"appr_arch_plan_1", func(f *fx) {
			mut(f, "sec_api", "", func(d *model.Section) { d.Body = "changed" })
		}},
		"plan gains unplanned task": {"appr_arch_plan_1", func(f *fx) { f.task("task_x", nil, "crit_a") }},
	}
	for name, c := range cases {
		t.Run(name, func(t *testing.T) {
			f := ready(t)
			if b := f.board(); !b.ApprovalCurrent(mustAppr(t, b, c.appr)) {
				t.Fatal("precondition: current")
			}
			c.mutate(f)
			b := f.board()
			a := mustAppr(t, b, c.appr)
			ok, why := b.ApprovalCurrency(a)
			if ok || why == "" {
				t.Fatalf("want stale with reason, got %v %q", ok, why)
			}
			if a.Rec.State == model.ApprovalRecorded && !inApprovals(b.StaleApprovals(), c.appr) {
				t.Fatal("missing from StaleApprovals")
			}
		})
	}
}

func mustAppr(t *testing.T, b *Board, id string) Approval {
	t.Helper()
	a, ok := b.ApprovalByID(id)
	if !ok {
		t.Fatalf("no approval %s", id)
	}
	return a
}

func inApprovals(list []Approval, id string) bool {
	for _, a := range list {
		if a.Rec.ID == id {
			return true
		}
	}
	return false
}

func TestCandidateApprovalCurrency(t *testing.T) {
	f := ready(t)
	f.approve("appr_user_cand", model.KindCandidate, "cand_1", model.PersonaUser, model.VerdictApprove, "c-int-1")
	f.approve("appr_user_cand_bad", model.KindCandidate, "cand_1", model.PersonaUser, model.VerdictApprove, "other")
	b := f.board()
	if !b.ApprovalCurrent(mustAppr(t, b, "appr_user_cand")) || b.ApprovalCurrent(mustAppr(t, b, "appr_user_cand_bad")) {
		t.Fatal("candidate approval commit binding")
	}
	f.setState("cand_1", model.CandidateSuperseded)
	b = f.board()
	if b.ApprovalCurrent(mustAppr(t, b, "appr_user_cand")) {
		t.Fatal("superseded candidate approval must be stale")
	}
}

func TestReopenedApprovalsAfterSectionChange(t *testing.T) {
	f := ready(t)
	mut(f, "sec_api", "", func(d *model.Section) { d.Body = "new interface" })
	b := f.board()
	stale := b.StaleApprovals()
	for _, id := range []string{"appr_arch_base_1", "appr_chal_base_1", "appr_arch_plan_1"} {
		if !inApprovals(stale, id) {
			t.Fatalf("%s should be stale; stale=%v", id, ids(stale))
		}
	}
	// task approvals are commit-bound and stay current
	if inApprovals(stale, "appr_rev_1") || inApprovals(stale, "appr_rev_2") {
		t.Fatal("task approvals must remain current")
	}
	if _, ok := b.ApprovedBaseline(); ok {
		t.Fatal("no approved baseline after section change")
	}
	if b.Phase() != model.PhaseDesign {
		t.Fatalf("phase %s", b.Phase())
	}
	r, gaps := b.Readiness()
	if r != model.NotReady || gapKinds(gaps)[GapDesign] != 1 || gapKinds(gaps)[GapPlan] != 1 {
		t.Fatalf("readiness %s gaps %+v", r, gaps)
	}
	// decisions view shows them as not current with a reason
	dv := b.DecisionsView()
	for _, d := range dv.Approvals {
		if d.ApprovalID == "appr_chal_base_1" && (d.Current || d.StaleReason == "") {
			t.Fatalf("decision %+v", d)
		}
	}
	// once the coordinator flips them, they are no longer listed as stale
	for _, a := range stale {
		f.setState(a.Rec.ID, model.ApprovalReopened)
	}
	if n := len(f.board().StaleApprovals()); n != 0 {
		t.Fatalf("stale after reopen: %d", n)
	}
}

func ids(as []Approval) []string {
	var out []string
	for _, a := range as {
		out = append(out, a.Rec.ID)
	}
	return out
}

// ---------------------------------------------------------------- baseline / plan

func TestApprovedBaselineRequiresBothPersonas(t *testing.T) {
	f := newFx(t)
	f.crit("crit_a", true)
	f.brief()
	f.section("api")
	f.proposeBaseline("base_1", 1)
	f.setState("base_1", model.BaselineApproved) // state approved without challenger verdict
	b := f.board()
	if !b.BaselineCurrent(mustBaseline(t, b, "base_1")) {
		t.Fatal("baseline should be current")
	}
	if _, ok := b.ApprovedBaseline(); ok {
		t.Fatal("architect-only approval must not suffice")
	}
	// user stands in for the challenger
	f.approve("appr_user", model.KindBaseline, "base_1", model.PersonaUser, model.VerdictApprove, "")
	if bl, ok := f.board().ApprovedBaseline(); !ok || bl.Rec.ID != "base_1" {
		t.Fatal("user approval should stand in for challenger")
	}
}

func TestApprovedBaselineChallengeIsNotApproval(t *testing.T) {
	f := newFx(t)
	f.crit("crit_a", true)
	f.brief()
	f.section("api")
	f.proposeBaseline("base_1", 1)
	f.approve("appr_chal_x", model.KindBaseline, "base_1", model.PersonaChallenger, model.VerdictChallenge, "")
	f.setState("base_1", model.BaselineApproved) // even if state were approved
	if _, ok := f.board().ApprovedBaseline(); ok {
		t.Fatal("challenge verdict must not count as approval")
	}
}

func mustBaseline(t *testing.T, b *Board, id string) Baseline {
	t.Helper()
	x, ok := b.BaselineByID(id)
	if !ok {
		t.Fatalf("no baseline %s", id)
	}
	return x
}

func TestBaselineCurrent(t *testing.T) {
	f := ready(t)
	b := f.board()
	if !b.BaselineCurrent(mustBaseline(t, b, "base_1")) {
		t.Fatal("current")
	}
	f.setState("crit_opt", model.CritRemoved)
	b = f.board()
	if b.BaselineCurrent(mustBaseline(t, b, "base_1")) {
		t.Fatal("removing a pinned criterion makes the baseline not current")
	}
}

func TestPlanCurrencyAndCorrectiveTasks(t *testing.T) {
	f := ready(t)
	// a corrective task outside the plan does not un-current the plan
	f.put(model.KindTask, "task_fix", "fix", model.TaskPending, model.Task{Title: "fix", Criteria: []string{"crit_a"}, CorrectsFinding: "find_1"})
	b := f.board()
	if p, ok := b.ApprovedPlan(); !ok || p.Rec.ID != "plan_1" {
		t.Fatal("plan should stay approved with a corrective task")
	}
	// but the corrective task is unapproved: implementation phase, crit_a missing work
	if b.Phase() != model.PhaseImplementation {
		t.Fatalf("phase %s", b.Phase())
	}
	wantStatus(t, b, "crit_a", StatusMissingWork)
	if _, ok := b.CurrentCandidate(); ok {
		t.Fatal("candidate lacks the corrective task")
	}
	// plan pins a cancelled task -> not current
	f.setState("task_2", model.TaskCancelled)
	b = f.board()
	if b.PlanCurrent(mustPlan(t, b, "plan_1")) {
		t.Fatal("plan with cancelled pinned task is not current")
	}
}

func mustPlan(t *testing.T, b *Board, id string) Plan {
	t.Helper()
	x, ok := b.PlanByID(id)
	if !ok {
		t.Fatalf("no plan %s", id)
	}
	return x
}

func TestApprovedPlanNeedsArchitect(t *testing.T) {
	f := ready(t)
	f.setState("appr_arch_plan_1", model.ApprovalReopened)
	b := f.board()
	if _, ok := b.ApprovedPlan(); ok {
		t.Fatal("plan without current architect approval")
	}
	if b.Phase() != model.PhasePlanning {
		t.Fatalf("phase %s", b.Phase())
	}
}

// ---------------------------------------------------------------- task / candidate / evidence

func TestTaskApproved(t *testing.T) {
	f := ready(t)
	b := f.board()
	if !b.TaskApproved(mustTask(t, b, "task_1")) {
		t.Fatal("approved")
	}
	// approved state but approval by an implementer persona does not count
	f2 := ready(t)
	mut(f2, "appr_rev_1", "", func(d *model.Approval) { d.Persona = model.PersonaImplementer })
	b2 := f2.board()
	if b2.TaskApproved(mustTask(t, b2, "task_1")) {
		t.Fatal("non-reviewer approval must not count")
	}
	// a reviewer challenge is not approval
	f3 := ready(t)
	mut(f3, "appr_rev_1", "", func(d *model.Approval) { d.Verdict = model.VerdictChallenge })
	b3 := f3.board()
	if b3.TaskApproved(mustTask(t, b3, "task_1")) {
		t.Fatal("challenge must not count")
	}
	// user may approve in place of the reviewer
	f4 := ready(t)
	f4.setState("appr_rev_1", model.ApprovalReopened)
	var d model.Task
	_ = json.Unmarshal(f4.rec("task_1").Data, &d)
	f4.approve("appr_user_t1", model.KindTask, "task_1", model.PersonaUser, model.VerdictApprove, d.CandidateCommit)
	b4 := f4.board()
	if !b4.TaskApproved(mustTask(t, b4, "task_1")) {
		t.Fatal("user approval should count")
	}
}

func TestCandidateCurrent(t *testing.T) {
	cases := map[string]func(f *fx){
		"build failed": func(f *fx) { f.setState("cand_1", model.CandidateBuildFailed) },
		"superseded":   func(f *fx) { f.setState("cand_1", model.CandidateSuperseded) },
		"missing task": func(f *fx) { mut(f, "cand_1", "", func(d *model.Candidate) { d.Tasks = d.Tasks[:1] }) },
		"wrong commit": func(f *fx) { mut(f, "cand_1", "", func(d *model.Candidate) { d.Tasks[0].Commit = "zzz" }) },
		"extra task": func(f *fx) {
			mut(f, "cand_1", "", func(d *model.Candidate) {
				d.Tasks = append(d.Tasks, model.TaskCommit{TaskID: "task_9", Rev: 1, Commit: "x"})
			})
		},
		"dup task":      func(f *fx) { mut(f, "cand_1", "", func(d *model.Candidate) { d.Tasks[1] = d.Tasks[0] }) },
		"task revised":  func(f *fx) { mut(f, "task_2", model.TaskInReview, func(d *model.Task) { d.CandidateCommit = "c2b" }) },
		"rev in future": func(f *fx) { mut(f, "cand_1", "", func(d *model.Candidate) { d.Tasks[0].Rev = 99 }) },
	}
	for name, m := range cases {
		t.Run(name, func(t *testing.T) {
			f := ready(t)
			m(f)
			b := f.board()
			c, _ := b.CandidateByID("cand_1")
			if b.CandidateCurrent(c) {
				t.Fatal("want not current")
			}
			if _, ok := b.CurrentCandidate(); ok {
				t.Fatal("no current candidate expected")
			}
		})
	}
	// cancelled tasks are excluded from the required set
	f := ready(t)
	f.task("task_c", nil, "crit_a")
	f.setState("task_c", model.TaskCancelled)
	if _, ok := f.board().CurrentCandidate(); !ok {
		t.Fatal("cancelled task must not be required")
	}
}

func TestEvidenceCurrent(t *testing.T) {
	f := ready(t)
	b := f.board()
	e, _ := b.EvidenceByID("evid_a1")
	if !b.EvidenceCurrent(e) {
		t.Fatal("current")
	}
	// commit mismatch
	mut(f, "evid_a1", "", func(d *model.Evidence) { d.CandidateCommit = "other" })
	b = f.board()
	e, _ = b.EvidenceByID("evid_a1")
	if b.EvidenceCurrent(e) {
		t.Fatal("commit mismatch must be stale")
	}
}

// ---------------------------------------------------------------- acceptance statuses

func TestAcceptanceBlocked(t *testing.T) {
	f := ready(t)
	mut(f, "task_2", model.TaskBlocked, func(d *model.Task) { d.Blocker = "needs API key" })
	b := f.board()
	cs := wantStatus(t, b, "crit_b", StatusBlocked)
	if !strings.Contains(cs.Reason, "needs API key") {
		t.Fatalf("reason %q", cs.Reason)
	}
	// task_2 is no longer approved, so cand_1 no longer integrates approved work
	wantStatus(t, b, "crit_a", StatusMissingWork)

	f = ready(t)
	f.setState("task_1", model.TaskEscalated)
	b = f.board()
	wantStatus(t, b, "crit_a", StatusBlocked)
	wantStatus(t, b, "crit_opt", StatusBlocked)

	// a question naming a linked task blocks the criterion
	f = ready(t)
	f.question("q_1", "task_2")
	b = f.board()
	wantStatus(t, b, "crit_b", StatusBlocked)
	wantStatus(t, b, "crit_a", StatusSatisfied)
	// a question naming the criterion blocks it
	f = ready(t)
	f.question("q_2", "crit_a")
	wantStatus(t, f.board(), "crit_a", StatusBlocked)
	// an objective-wide question does not flip criteria, but is a readiness gap
	f = ready(t)
	f.question("q_3")
	b = f.board()
	wantStatus(t, b, "crit_a", StatusSatisfied)
	if r, gaps := b.Readiness(); r != model.NotReady || gapKinds(gaps)[GapQuestion] != 1 {
		t.Fatalf("%s %+v", r, gaps)
	}
	// answered questions don't block
	f = ready(t)
	f.question("q_4", "task_2")
	f.setState("q_4", model.QuestionAnswered)
	wantStatus(t, f.board(), "crit_b", StatusSatisfied)
}

func TestAcceptanceMissingWork(t *testing.T) {
	// no linked task
	f := ready(t)
	f.crit("crit_new", true)
	b := f.board()
	cs := wantStatus(t, b, "crit_new", StatusMissingWork)
	if len(cs.TaskIDs) != 0 {
		t.Fatal("no tasks")
	}
	// linked task not approved
	f = ready(t)
	f.setState("task_2", model.TaskImplementing)
	wantStatus(t, f.board(), "crit_b", StatusMissingWork)
	// no built candidate
	f = ready(t)
	f.setState("cand_1", model.CandidateBuildFailed)
	b = f.board()
	wantStatus(t, b, "crit_a", StatusMissingWork)
	if b.Phase() != model.PhaseIntegration {
		t.Fatalf("phase %s", b.Phase())
	}
}

func TestAcceptanceFailedNewestWins(t *testing.T) {
	f := ready(t)
	f.evidence("evid_a2", "crit_a", "cand_1", model.ResultFail)
	b := f.board()
	cs := wantStatus(t, b, "crit_a", StatusFailed)
	if cs.EvidenceID != "evid_a2" {
		t.Fatalf("evidence %s", cs.EvidenceID)
	}
	// newer pass after fail -> satisfied
	f.evidence("evid_a3", "crit_a", "cand_1", model.ResultPass)
	wantStatus(t, f.board(), "crit_a", StatusSatisfied)
}

func TestAcceptanceNewestTieBreakByID(t *testing.T) {
	f := ready(t)
	f.evidence("evid_z", "crit_a", "cand_1", model.ResultFail)
	f.evidence("evid_y", "crit_a", "cand_1", model.ResultPass)
	f.rec("evid_y").CreatedAt = f.rec("evid_z").CreatedAt
	cs := wantStatus(t, f.board(), "crit_a", StatusFailed)
	if cs.EvidenceID != "evid_z" {
		t.Fatalf("tie must break by highest ID, got %s", cs.EvidenceID)
	}
}

func TestFailingEvidenceBeatsApprovals(t *testing.T) {
	f := ready(t)
	f.evidence("evid_b2", "crit_b", "cand_1", model.ResultFail)
	// every possible agreement: user approves the candidate and the tasks again
	f.approve("appr_user_cand", model.KindCandidate, "cand_1", model.PersonaUser, model.VerdictApprove, "c-int-1")
	f.approve("appr_user_t2", model.KindTask, "task_2", model.PersonaUser, model.VerdictApprove, "c2")
	b := f.board()
	wantStatus(t, b, "crit_b", StatusFailed)
	r, gaps := b.Readiness()
	if r != model.NotReady {
		t.Fatalf("readiness %s", r)
	}
	if g := gaps[0]; g.Kind != GapCriterion || g.RecordID != "crit_b" || !g.Exceptable || g.ExceptionID != "" {
		t.Fatalf("gap %+v", g)
	}
	if b.Phase() != model.PhaseVerification {
		t.Fatalf("phase %s", b.Phase())
	}
	if n := b.Overview().Next; !strings.Contains(n, "crit_b") {
		t.Fatalf("next %q", n)
	}
}

func TestStaleEvidenceAfterCriterionRevision(t *testing.T) {
	f := ready(t)
	mut(f, "crit_a", "", func(d *model.Criterion) { d.Text = "export must also include headers" })
	b := f.board()
	cs := wantStatus(t, b, "crit_a", StatusStaleEvidence)
	if cs.Rev != 2 {
		t.Fatalf("rev %d", cs.Rev)
	}
	wantStatus(t, b, "crit_b", StatusSatisfied)
	e, _ := b.EvidenceByID("evid_a1")
	if b.EvidenceCurrent(e) {
		t.Fatal("evidence must be stale")
	}
	r, gaps := b.Readiness()
	k := gapKinds(gaps)
	if r != model.NotReady || k[GapCriterion] != 1 || k[GapDesign] != 1 {
		t.Fatalf("%s %+v", r, gaps)
	}
	// new evidence on the new rev restores satisfaction
	f.evidence("evid_a2", "crit_a", "cand_1", model.ResultPass)
	wantStatus(t, f.board(), "crit_a", StatusSatisfied)
}

func TestStaleEvidenceAfterNewCandidate(t *testing.T) {
	f := ready(t)
	f.setState("cand_1", model.CandidateSuperseded)
	f.candidate("cand_2", "c-int-2", "task_1", "task_2")
	b := f.board()
	if c, _ := b.CurrentCandidate(); c.Rec.ID != "cand_2" {
		t.Fatal("cand_2 current")
	}
	wantStatus(t, b, "crit_a", StatusStaleEvidence)
	wantStatus(t, b, "crit_b", StatusStaleEvidence)
	wantStatus(t, b, "crit_opt", StatusMissingEvidence)
	if b.Phase() != model.PhaseVerification {
		t.Fatalf("phase %s", b.Phase())
	}
	// failing evidence on the OLD candidate is irrelevant once stale; passing on new satisfies
	f.evidence("evid_a_old_fail", "crit_a", "cand_1", model.ResultFail)
	f.evidence("evid_a_new", "crit_a", "cand_2", model.ResultPass)
	wantStatus(t, f.board(), "crit_a", StatusSatisfied)
}

func TestAcceptancePriorityOrder(t *testing.T) {
	// blocked beats failed
	f := ready(t)
	f.evidence("evid_a2", "crit_a", "cand_1", model.ResultFail)
	f.setState("task_1", model.TaskBlocked)
	wantStatus(t, f.board(), "crit_a", StatusBlocked)
	// failed beats missing_work: cand_1 is no longer current (task_1 is being
	// re-implemented) but it is still the newest built candidate and its newest
	// evidence fails, so the failure stays visible while the work is pending.
	f = ready(t)
	f.evidence("evid_a2", "crit_a", "cand_1", model.ResultFail)
	f.setState("task_1", model.TaskImplementing)
	cs := wantStatus(t, f.board(), "crit_a", StatusFailed)
	if cs.EvidenceID != "evid_a2" || !strings.Contains(cs.Reason, "cand_1") || strings.Contains(cs.Reason, "Corrective task") {
		t.Fatalf("%+v", cs)
	}
	// ... but a newer pass on that candidate does not turn into satisfied while
	// the work is unapproved: it is missing_work again.
	f.evidence("evid_a3", "crit_a", "cand_1", model.ResultPass)
	wantStatus(t, f.board(), "crit_a", StatusMissingWork)
	// a pending corrective task is named in the reason; it outranks missing_work
	f = ready(t)
	f.evidence("evid_a2", "crit_a", "cand_1", model.ResultFail)
	f.task("task_fix", nil, "crit_a")
	mut(f, "task_fix", model.TaskImplementing, func(d *model.Task) { d.CorrectsFinding = "find_1" })
	cs = wantStatus(t, f.board(), "crit_a", StatusFailed)
	if !strings.Contains(cs.Reason, "Corrective task task_fix is in progress") {
		t.Fatalf("reason %q", cs.Reason)
	}
	// once a newer candidate is recorded (cand_1 superseded), the old failure is
	// only stale history
	f.setState("cand_1", model.CandidateSuperseded)
	f.candidate("cand_2", "c-int-2", "task_1", "task_2")
	wantStatus(t, f.board(), "crit_a", StatusMissingWork) // task_fix not approved / not included
	// build_failed newest candidate: no built candidate, missing_work
	f = ready(t)
	f.evidence("evid_a2", "crit_a", "cand_1", model.ResultFail)
	f.setState("cand_1", model.CandidateBuildFailed)
	wantStatus(t, f.board(), "crit_a", StatusMissingWork)
	// failed beats stale (stale older evidence + current fail)
	f = ready(t)
	f.setState("cand_1", model.CandidateSuperseded)
	f.candidate("cand_2", "c-int-2", "task_1", "task_2")
	f.evidence("evid_a2", "crit_a", "cand_2", model.ResultFail)
	wantStatus(t, f.board(), "crit_a", StatusFailed)
	// stale beats missing evidence: covered by the existence of any evidence
	f = ready(t)
	f.setState("cand_1", model.CandidateSuperseded)
	f.candidate("cand_2", "c-int-2", "task_1", "task_2")
	b := f.board()
	wantStatus(t, b, "crit_a", StatusStaleEvidence)
	wantStatus(t, b, "crit_opt", StatusMissingEvidence)
}

func TestNonRequiredAndRemovedCriteria(t *testing.T) {
	f := ready(t)
	f.evidence("evid_opt", "crit_opt", "cand_1", model.ResultFail)
	b := f.board()
	wantStatus(t, b, "crit_opt", StatusFailed)
	if r, gaps := b.Readiness(); r != model.Ready {
		t.Fatalf("optional failure must not block: %s %+v", r, gaps)
	}
	// removed criteria disappear from acceptance
	f.setState("crit_opt", model.CritRemoved)
	b = f.board()
	if len(b.Acceptance()) != 2 {
		t.Fatalf("acceptance %d", len(b.Acceptance()))
	}
	if _, ok := b.CriterionAcceptance("crit_opt"); ok {
		t.Fatal("removed criterion evaluated")
	}
}

// ---------------------------------------------------------------- exceptions / readiness

func TestExceptionCoversCriterionGap(t *testing.T) {
	f := ready(t)
	f.evidence("evid_b2", "crit_b", "cand_1", model.ResultFail)
	f.exception("exc_1", []string{"crit_b"}, nil)
	b := f.board()
	cs := wantStatus(t, b, "crit_b", StatusFailed) // still reported failed
	if !cs.Excepted || cs.ExceptionID != "exc_1" {
		t.Fatalf("%+v", cs)
	}
	r, gaps := b.Readiness()
	if r != model.ReadyWithExceptions || len(gaps) != 1 || gaps[0].ExceptionID != "exc_1" {
		t.Fatalf("%s %+v", r, gaps)
	}
	if b.Phase() != model.PhaseDone {
		t.Fatalf("phase %s", b.Phase())
	}
	// revoked -> not ready again
	f.setState("exc_1", model.ExceptionRevoked)
	if r, _ := f.board().Readiness(); r != model.NotReady {
		t.Fatalf("revoked: %s", r)
	}
}

func TestExceptionCoversBlockingFinding(t *testing.T) {
	f := ready(t)
	f.finding("find_1", model.SeverityBlocking, model.FindingRouted, "crit_a")
	f.finding("find_nb", model.SeverityNonBlocking, model.FindingOpen)
	f.finding("find_done", model.SeverityBlocking, model.FindingResolved)
	b := f.board()
	if len(b.BlockingFindings()) != 1 {
		t.Fatalf("blocking %d", len(b.BlockingFindings()))
	}
	if r, _ := b.Readiness(); r != model.NotReady {
		t.Fatal("blocking finding must block")
	}
	f.exception("exc_f", nil, []string{"find_1"})
	if r, _ := f.board().Readiness(); r != model.ReadyWithExceptions {
		t.Fatalf("finding excepted: %s", r)
	}
}

func TestExceptionCannotCoverStructuralGaps(t *testing.T) {
	// unreviewed implementation
	f := ready(t)
	f.setState("task_2", model.TaskInReview)
	f.exception("exc_1", []string{"crit_a", "crit_b", "crit_opt"}, nil)
	b := f.board()
	r, gaps := b.Readiness()
	k := gapKinds(gaps)
	if r != model.NotReady || k[GapTask] != 1 || k[GapCandidate] != 1 {
		t.Fatalf("%s %+v", r, gaps)
	}
	for _, g := range gaps {
		if g.Kind == GapTask && g.Exceptable {
			t.Fatal("task gap must not be exceptable")
		}
	}
	// open question
	f = ready(t)
	f.question("q_1", "crit_b")
	f.exception("exc_1", []string{"crit_b"}, nil)
	if r, _ := f.board().Readiness(); r != model.NotReady {
		t.Fatalf("question gap excepted: %s", r)
	}
	// no approved design
	f = ready(t)
	f.setState("base_1", model.BaselineSuperseded)
	f.exception("exc_1", []string{"crit_a", "crit_b"}, nil)
	if r, _ := f.board().Readiness(); r != model.NotReady {
		t.Fatalf("design gap excepted: %s", r)
	}
}

func TestReadinessEnumeratesGaps(t *testing.T) {
	f := newFx(t)
	f.crit("crit_a", true)
	f.crit("crit_opt", false)
	b := f.board()
	r, gaps := b.Readiness()
	k := gapKinds(gaps)
	if r != model.NotReady || k[GapDesign] != 1 || k[GapPlan] != 1 || k[GapCandidate] != 1 || k[GapCriterion] != 1 {
		t.Fatalf("%s %+v", r, gaps)
	}
	for _, g := range gaps {
		if g.Message == "" {
			t.Fatal("empty message")
		}
	}
}

// ---------------------------------------------------------------- phase

func TestPhaseAtEveryStage(t *testing.T) {
	f := newFx(t)
	f.crit("crit_a", true)
	want := func(p model.Phase) {
		t.Helper()
		if got := f.board().Phase(); got != p {
			t.Fatalf("phase %s, want %s", got, p)
		}
	}
	want(model.PhaseResearch)
	f.brief()
	want(model.PhaseDesign)
	f.section("api")
	f.proposeBaseline("base_1", 1)
	want(model.PhaseDesign)
	f.approveBaseline("base_1")
	want(model.PhasePlanning)
	f.task("task_1", nil, "crit_a")
	f.plan("plan_1", 1, "base_1", "task_1")
	want(model.PhasePlanning)
	f.approvePlan("plan_1", "task_1")
	want(model.PhaseImplementation)
	f.submit("task_1", "c1")
	want(model.PhaseImplementation)
	f.review("task_1", "appr_rev_1")
	want(model.PhaseIntegration)
	f.candidate("cand_1", "ci1", "task_1")
	want(model.PhaseVerification)
	f.evidence("evid_1", "crit_a", "cand_1", model.ResultPass)
	want(model.PhaseDone)
	// assumption finding invalidates the brief -> research again
	f.setState("brief_1", "invalidated")
	want(model.PhaseResearch)
}

// ---------------------------------------------------------------- blocking helpers

func TestBlockingHelpers(t *testing.T) {
	f := ready(t)
	f.question("q_task", "task_2")
	f.question("q_crit", "crit_a")
	b := f.board()
	if len(b.OpenQuestions()) != 2 || b.ObjectiveWideQuestionOpen() {
		t.Fatal("questions")
	}
	if !b.TaskBlockedByQuestion("task_2") || !b.TaskBlockedByQuestion("task_1") { // task_1 serves crit_a
		t.Fatal("task blocked by question")
	}
	f.setState("q_crit", model.QuestionAnswered)
	b = f.board()
	if b.TaskBlockedByQuestion("task_1") {
		t.Fatal("answered question")
	}
	f.question("q_all")
	if !f.board().ObjectiveWideQuestionOpen() {
		t.Fatal("objective-wide")
	}
	for _, st := range []string{model.FindingAccepted, model.FindingDismissed, model.FindingResolved} {
		f.finding("find_"+st, model.SeverityBlocking, st)
	}
	f.finding("find_open", model.SeverityBlocking, model.FindingOpen)
	bf := f.board().BlockingFindings()
	if len(bf) != 1 || bf[0].Rec.ID != "find_open" {
		t.Fatalf("blocking findings %+v", bf)
	}
}

// ---------------------------------------------------------------- views

func allBoards(t *testing.T) map[string]*Board {
	out := map[string]*Board{"ready": ready(t).board(), "empty": newFx(t).board()}
	f := ready(t)
	f.evidence("evid_b2", "crit_b", "cand_1", model.ResultFail)
	f.question("q_1", "task_2")
	f.finding("find_1", model.SeverityBlocking, model.FindingRouted, "crit_b")
	f.exception("exc_1", []string{"crit_opt"}, nil)
	f.setState("q_1", model.QuestionAnswered)
	mut(f, "q_1", "", func(d *model.Question) { d.Answer = &model.Answer{OptionKey: "b"} })
	f.question("q_2")
	f.jobs = append(f.jobs, model.Job{ID: "job_q", Kind: model.JobImplement, SubjectID: "task_2", State: model.JobQueued, MaxAttempts: 3})
	out["busy"] = f.board()
	return out
}

func TestViewsMarshal(t *testing.T) {
	for bname, b := range allBoards(t) {
		for _, name := range ViewNames {
			v, err := b.View(name)
			if err != nil {
				t.Fatalf("%s/%s: %v", bname, name, err)
			}
			raw, err := json.Marshal(v)
			if err != nil {
				t.Fatalf("%s/%s: %v", bname, name, err)
			}
			var m map[string]any
			if err := json.Unmarshal(raw, &m); err != nil || m["view"] != name {
				t.Fatalf("%s/%s: view field %v err %v", bname, name, m["view"], err)
			}
			if strings.Contains(string(raw), "null") && bname != "empty" {
				// lists should be [] rather than null for LLM readers
				for _, k := range []string{`"gaps":null`, `"approvals":null`, `"tasks":null`, `"criteria":null`, `"open_questions":null`} {
					if strings.Contains(string(raw), k) {
						t.Fatalf("%s/%s contains %s", bname, name, k)
					}
				}
			}
		}
	}
	if _, err := ready(t).board().View("nope"); api.CodeOf(err) != api.CodeInvalid {
		t.Fatalf("unknown view: %v", err)
	}
}

func TestOverviewView(t *testing.T) {
	b := allBoards(t)["busy"]
	v := b.Overview()
	if v.Title != "Add export" || v.Cursor != 42 || v.Readiness != model.NotReady {
		t.Fatalf("%+v", v)
	}
	if v.CriteriaByStatus[StatusFailed] != 1 || v.CriteriaByStatus[StatusSatisfied] != 1 || v.RequiredCriteria != 2 {
		t.Fatalf("counts %+v", v.CriteriaByStatus)
	}
	if len(v.OpenQuestions) != 1 || v.OpenQuestions[0].BlockedWork[0] != "whole objective" || len(v.OpenQuestions[0].Options) != 2 {
		t.Fatalf("questions %+v", v.OpenQuestions)
	}
	if len(v.BlockingFindings) != 1 {
		t.Fatal("blocking findings")
	}
	if len(v.Jobs) != 2 {
		t.Fatalf("jobs %+v", v.Jobs)
	}
	if v.Budget.Attempts != 3 || v.Budget.CostUSD != 2.0 || v.Budget.MaxAttempts != 120 {
		t.Fatalf("budget %+v", v.Budget)
	}
	if !strings.Contains(v.Next, "q_2") {
		t.Fatalf("next %q", v.Next)
	}
	// job persona/provider resolved through the assignment
	rb := ready(t)
	rb.jobs[0].State = model.JobRunning
	for _, j := range rb.board().Overview().Jobs {
		if j.ID == "job_1" && (j.Provider != "claude" || j.Persona != "implementer") {
			t.Fatalf("job %+v", j)
		}
	}
}

func TestDecisionsViewPreservesDissent(t *testing.T) {
	f := newFx(t)
	f.crit("crit_a", true)
	f.brief()
	f.section("api")
	f.proposeBaseline("base_1", 1)
	f.approve("appr_chal_1", model.KindBaseline, "base_1", model.PersonaChallenger, model.VerdictChallenge, "")
	mut(f, "appr_chal_1", "", func(d *model.Approval) {
		d.Rationale = "no error handling for partial writes"
		d.Conditions = []string{"define retry semantics"}
	})
	f.setState("base_1", model.BaselineChallenged)
	mut(f, "sec_api", "", func(d *model.Section) { d.Body = "now with retries" })
	f.setState("base_1", model.BaselineSuperseded)
	f.proposeBaseline("base_2", 2)
	f.approveBaseline("base_2")
	b := f.board()
	if bl, ok := b.ApprovedBaseline(); !ok || bl.Rec.ID != "base_2" {
		t.Fatal("base_2 approved")
	}
	dv := b.DecisionsView()
	if dv.Challenges != 1 {
		t.Fatalf("challenges %d", dv.Challenges)
	}
	var found bool
	for _, d := range dv.Approvals {
		if d.ApprovalID == "appr_chal_1" {
			found = true
			if d.Verdict != model.VerdictChallenge || d.Rationale != "no error handling for partial writes" ||
				len(d.Conditions) != 1 || d.Current || d.Target != (model.Ref{ID: "base_1", Rev: 1}) || d.Persona != "challenger" || d.Provider != "codex" {
				t.Fatalf("dissent %+v", d)
			}
		}
	}
	if !found {
		t.Fatal("challenge missing from decisions")
	}
	// design view keeps the history with verdicts per baseline
	dsv := b.DesignView()
	if len(dsv.Baselines) != 2 || dsv.Baselines[0].ID != "base_1" || dsv.Baselines[0].Round != "1/4" ||
		len(dsv.Baselines[0].Verdicts) != 2 || !dsv.Baselines[1].Approved || !dsv.HasApprovedDesign {
		t.Fatalf("design %+v", dsv.Baselines)
	}
	if dsv.Sections[0].Body != "now with retries" || dsv.Brief == nil {
		t.Fatal("design sections/brief")
	}
}

func TestWorkFindingsAcceptanceViews(t *testing.T) {
	b := allBoards(t)["busy"]
	wv := b.WorkView()
	if wv.Plan == nil || !wv.Plan.Approved || wv.Plan.Round != "1/3" || len(wv.Tasks) != 2 || wv.CurrentCandidateID != "cand_1" {
		t.Fatalf("work %+v", wv)
	}
	t1 := wv.Tasks[0]
	if t1.Implementer == nil || t1.Implementer.Provider != "claude" || t1.Reviewer == nil || t1.Reviewer.Provider != "codex" ||
		t1.ReviewCycles != "0/4" || !t1.Approved || len(t1.Jobs) != 1 || len(t1.Jobs[0].AttemptList) != 1 {
		t.Fatalf("task %+v", t1)
	}
	if len(wv.OtherJobs) != 1 || wv.OtherJobs[0].ID != "job_2" {
		t.Fatalf("other jobs %+v", wv.OtherJobs)
	}
	fv := b.FindingsView()
	if fv.Blocking != 1 || len(fv.Groups) != 1 || fv.Groups[0].State != model.FindingRouted {
		t.Fatalf("findings %+v", fv)
	}
	av := b.AcceptanceView()
	if av.Readiness != model.NotReady || len(av.Criteria) != 3 || av.CandidateID != "cand_1" {
		t.Fatalf("acceptance %+v", av)
	}
	for _, c := range av.Criteria {
		switch c.CriterionID {
		case "crit_b":
			if c.Status != StatusFailed || c.Evidence == nil || c.Evidence.ID != "evid_b2" || !c.Evidence.Current || c.EvidenceCount != 2 {
				t.Fatalf("crit_b %+v", c)
			}
		case "crit_opt":
			if !c.Excepted || c.ExceptionID != "exc_1" {
				t.Fatalf("crit_opt %+v", c)
			}
		}
	}
	// stale evidence is shown with current=false
	f := ready(t)
	mut(f, "crit_a", "", func(d *model.Criterion) { d.Text = "v2" })
	for _, c := range f.board().AcceptanceView().Criteria {
		if c.CriterionID == "crit_a" && (c.Evidence == nil || c.Evidence.Current) {
			t.Fatalf("stale %+v", c)
		}
	}
	// decisions view lists the answered question with its label
	dv := b.DecisionsView()
	if len(dv.AnsweredQuestions) != 1 || dv.AnsweredQuestions[0].AnsweredLabel != "Option B" || len(dv.Exceptions) != 1 {
		t.Fatalf("decisions %+v", dv)
	}
}

func TestConcurrentReads(t *testing.T) {
	b := allBoards(t)["busy"]
	done := make(chan struct{})
	for i := 0; i < 8; i++ {
		go func() {
			defer func() { done <- struct{}{} }()
			for _, n := range ViewNames {
				if _, err := b.View(n); err != nil {
					t.Error(err)
				}
			}
			b.Readiness()
			b.StaleApprovals()
		}()
	}
	for i := 0; i < 8; i++ {
		<-done
	}
}
