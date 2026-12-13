package e2e

import (
	"strings"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/test/e2e/scenario"
)

const longWait = 3 * time.Minute

// firstStart returns the earliest start time of an attempt of a job of kind.
func firstStart(a *api.Activity, kind model.JobKind) (time.Time, bool) {
	var best time.Time
	found := false
	jobs := map[string]model.Job{}
	for _, j := range a.Jobs {
		jobs[j.ID] = j
	}
	for _, at := range a.Attempts {
		if jobs[at.JobID].Kind != kind {
			continue
		}
		if !found || at.StartedAt.Before(best) {
			best, found = at.StartedAt, true
		}
	}
	return best, found
}

func assignmentsOf(a *api.Activity, persona model.Persona) []model.Assignment {
	var out []model.Assignment
	for _, x := range a.Assignments {
		if x.Persona == persona {
			out = append(out, x)
		}
	}
	return out
}

// TestMilestone3HappyPath runs the whole loop on a small repository and
// checks the loop's shape, independence rules, the untouched user checkout,
// the six board views and the acceptance evidence.
func TestMilestone3HappyPath(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.Scribble = true
	e := newEnv(t, sc, nil)
	before := e.repoState()
	obj := e.startObjective("kv toolkit", kvCriteria...)

	e.waitCompleted(longWait)

	ov := e.overview()
	if ov.State != model.ObjCompleted || ov.Readiness != model.Ready || ov.Phase != model.PhaseDone {
		t.Fatalf("final overview: state=%s readiness=%s phase=%s", ov.State, ov.Readiness, ov.Phase)
	}
	var objs []struct{ ID, State, Readiness string }
	e.getJSON(&objs, "objective", "list")
	if len(objs) != 1 || objs[0].State != "completed" || objs[0].Readiness != "ready" {
		t.Fatalf("objective list: %+v", objs)
	}

	act := e.activity()
	snap := e.snapshot()

	// ---- the loop ran in order
	order := []model.JobKind{model.JobResearch, model.JobDesign, model.JobChallenge, model.JobPlan, model.JobPlanCheck,
		model.JobImplement, model.JobReview, model.JobIntegrate, model.JobVerify}
	var prevKind model.JobKind
	var prevStart time.Time
	for _, k := range order {
		st, ok := firstStart(act, k)
		if !ok {
			t.Fatalf("no %s job ran", k)
		}
		if prevKind != "" && st.Before(prevStart) {
			t.Errorf("%s first started %s, before %s first started %s", k, st, prevKind, prevStart)
		}
		prevKind, prevStart = k, st
	}
	// Causality through the board's own records: integration starts only once
	// every task approval exists; verification only once the candidate exists.
	integStart, _ := firstStart(act, model.JobIntegrate)
	for _, ar := range recordsOf(snap, model.KindApproval) {
		if a := decode[model.Approval](ar); a.TargetKind == model.KindTask && integStart.Before(ar.CreatedAt) {
			t.Errorf("integration started %s before task approval %s (%s)", integStart, ar.ID, ar.CreatedAt)
		}
	}
	verStart, _ := firstStart(act, model.JobVerify)
	for _, c := range recordsOf(snap, model.KindCandidate) {
		if verStart.Before(c.CreatedAt) {
			t.Errorf("verification started %s before candidate %s existed (%s)", verStart, c.ID, c.CreatedAt)
		}
	}

	// ---- every job has recorded attempts and succeeded
	perJob := map[string][]model.Attempt{}
	for _, at := range act.Attempts {
		perJob[at.JobID] = append(perJob[at.JobID], at)
	}
	if len(act.Jobs) < 9 {
		t.Errorf("expected at least 9 jobs, got %d", len(act.Jobs))
	}
	for _, j := range act.Jobs {
		if j.State != model.JobSucceeded {
			t.Errorf("job %s (%s) is %s", j.ID, j.Kind, j.State)
		}
		ats := perJob[j.ID]
		if len(ats) == 0 || j.Attempts == 0 {
			t.Errorf("job %s (%s) has no recorded attempts (job.attempts=%d)", j.ID, j.Kind, j.Attempts)
			continue
		}
		last := ats[len(ats)-1]
		if last.State != model.AttemptSucceeded || last.RequestID == "" || last.Log == nil || last.Log.SHA256 == "" || last.SessionID == "" {
			t.Errorf("job %s last attempt not fully recorded: %+v", j.ID, last)
		}
	}

	// ---- provider independence
	arch, chal := assignmentsOf(act, model.PersonaArchitect), assignmentsOf(act, model.PersonaChallenger)
	if len(arch) != 1 || len(chal) != 1 {
		t.Fatalf("want one architect and one challenger assignment, got %d/%d", len(arch), len(chal))
	}
	if arch[0].Provider == chal[0].Provider {
		t.Errorf("architect and challenger share provider %s", arch[0].Provider)
	}
	for _, tl := range e.trace() {
		if tl.Job == "challenge" && tl.Provider == arch[0].Provider {
			t.Errorf("the challenge job actually ran on the architect's provider %s", tl.Provider)
		}
		if (tl.Job == "design" || tl.Job == "plan_check") && tl.Provider != arch[0].Provider {
			t.Errorf("%s ran on %s, architect is %s", tl.Job, tl.Provider, arch[0].Provider)
		}
	}
	tasks := recordsOf(snap, model.KindTask)
	if len(tasks) != 2 {
		t.Fatalf("want 2 tasks, got %d", len(tasks))
	}
	implProv := map[string]string{}
	for _, tk := range tasks {
		var impl, rev *model.Assignment
		for i := range act.Assignments {
			a := &act.Assignments[i]
			if a.SubjectID == tk.ID && a.Persona == model.PersonaImplementer {
				impl = a
			}
			if a.SubjectID == tk.ID && a.Persona == model.PersonaReviewer {
				rev = a
			}
		}
		if impl == nil || rev == nil {
			t.Fatalf("task %s lacks implementer/reviewer assignment", tk.ID)
		}
		if impl.Provider == rev.Provider {
			t.Errorf("task %s: reviewer and implementer both on %s", tk.ID, impl.Provider)
		}
		implProv[tk.Key] = impl.Provider
	}
	for _, tl := range e.trace() {
		if tl.Job == "review" && tl.Provider == implProv[tl.TaskKey] {
			t.Errorf("review of %s ran on its implementer's provider %s", tl.TaskKey, tl.Provider)
		}
		if tl.Job == "implement" && tl.Provider != implProv[tl.TaskKey] {
			t.Errorf("implement of %s ran on %s, assignment says %s", tl.TaskKey, tl.Provider, implProv[tl.TaskKey])
		}
	}

	// ---- dependency ordering: t2 started only after t1 was approved, on top of t1's work
	var t1, t2 model.Record
	for _, tk := range tasks {
		switch tk.Key {
		case "t1-writer":
			t1 = tk
		case "t2-reader":
			t2 = tk
		}
	}
	var t1Approved time.Time
	for _, ar := range recordsOf(snap, model.KindApproval) {
		a := decode[model.Approval](ar)
		if a.TargetKind == model.KindTask && a.Target.ID == t1.ID && a.Verdict == model.VerdictApprove {
			t1Approved = ar.CreatedAt
		}
	}
	if t1Approved.IsZero() {
		t.Fatalf("no approval recorded for %s", t1.ID)
	}
	var t2Start time.Time
	jobsByID := map[string]model.Job{}
	for _, j := range act.Jobs {
		jobsByID[j.ID] = j
	}
	for _, at := range act.Attempts {
		if j := jobsByID[at.JobID]; j.Kind == model.JobImplement && j.SubjectID == t2.ID && (t2Start.IsZero() || at.StartedAt.Before(t2Start)) {
			t2Start = at.StartedAt
		}
	}
	if t2Start.Before(t1Approved) {
		t.Errorf("t2 implementation started %s before t1 was approved %s", t2Start, t1Approved)
	}
	for _, tl := range e.traceFor("implement") {
		if tl.TaskKey == "t2-reader" && !contains(tl.Tree, "src/writer.sh") {
			t.Errorf("t2's worktree did not contain its dependency's work: %v", tl.Tree)
		}
	}

	// ---- tester ran in a fresh, new session
	verify := e.traceFor("verify")
	if len(verify) != 1 {
		t.Fatalf("want exactly one verification, got %d", len(verify))
	}
	seen := map[string]bool{}
	for _, tl := range e.trace() {
		if tl.Job != "verify" {
			seen[tl.Session] = true
		}
	}
	if verify[0].Resume || verify[0].Session == "" || seen[verify[0].Session] {
		t.Errorf("tester session not fresh: %+v", verify[0])
	}
	if verify[0].Leak {
		t.Errorf("the tester's prompt carried implementer/reviewer material")
	}
	if !strings.Contains(verify[0].WorkDir, "verify-") {
		t.Errorf("tester did not run in a verification worktree: %s", verify[0].WorkDir)
	}
	for _, tl := range e.traceFor("review") {
		if !strings.Contains(tl.WorkDir, "review-") || tl.Resume && tl.Round == 0 {
			t.Errorf("unexpected review trace %+v", tl)
		}
	}
	for _, tl := range e.traceFor("implement") {
		if !strings.Contains(tl.WorkDir, "task-") {
			t.Errorf("implementer ran outside a task worktree: %s", tl.WorkDir)
		}
	}

	// ---- the user's checkout is untouched; the work lives on accord/ branches
	after := e.repoState()
	if before != after {
		t.Errorf("user checkout changed:\nbefore %+v\nafter  %+v", before, after)
	}
	if after.Branch != "main" || after.Status != "" {
		t.Errorf("branch=%s status=%q", after.Branch, after.Status)
	}
	branches := e.git(e.repo, "for-each-ref", "--format=%(refname:short)", "refs/heads/")
	for _, want := range []string{"accord/" + obj + "/" + t1.ID, "accord/" + obj + "/" + t2.ID, "accord/" + obj + "/integration"} {
		if !containsLine(branches, want) {
			t.Errorf("branch %s missing; branches:\n%s", want, branches)
		}
	}
	cands := recordsOf(snap, model.KindCandidate)
	if len(cands) != 1 {
		t.Fatalf("want one candidate, got %d", len(cands))
	}
	cand := decode[model.Candidate](cands[0])
	if !strings.HasPrefix(cand.Branch, "accord/") || cands[0].State != model.CandidateBuilt || cand.BuildResult != model.ResultPass {
		t.Errorf("candidate: %+v state=%s", cand, cands[0].State)
	}
	if got := e.git(e.repo, "rev-parse", cand.Branch); got != cand.Commit {
		t.Errorf("candidate branch %s is at %s, candidate commit is %s", cand.Branch, got, cand.Commit)
	}
	if _, err := e.gitErr(e.repo, "cat-file", "-e", cand.Commit+":SCRIBBLE.txt"); err == nil {
		t.Errorf("a reviewer's/tester's scratch file reached the candidate")
	}
	for _, tk := range tasks {
		if _, err := e.gitErr(e.repo, "cat-file", "-e", decode[model.Task](tk).CandidateCommit+":SCRIBBLE.txt"); err == nil {
			t.Errorf("scratch file reached task %s", tk.Key)
		}
	}
	for _, f := range []string{"src/writer.sh", "src/reader.sh"} {
		if _, err := e.gitErr(e.repo, "cat-file", "-e", cand.Commit+":"+f); err != nil {
			t.Errorf("candidate lacks %s", f)
		}
		if _, err := e.gitErr(e.repo, "cat-file", "-e", "main:"+f); err == nil {
			t.Errorf("%s leaked onto main", f)
		}
	}
	if len(cand.Tasks) != 2 {
		t.Errorf("candidate tasks: %+v", cand.Tasks)
	}

	// ---- the six board views
	var design board.DesignView
	e.getJSON(&design, "board", obj, "design")
	if design.Brief == nil || len(design.Sections) < 2 || !design.HasApprovedDesign || design.ApprovedBaselineID == "" {
		t.Errorf("design view: %+v", design)
	}
	var decisions board.DecisionsView
	e.getJSON(&decisions, "board", obj, "decisions")
	personas := map[string]int{}
	for _, d := range decisions.Approvals {
		personas[d.Persona+"/"+d.TargetKind+"/"+d.Verdict]++
		if d.Rationale == "" {
			t.Errorf("approval %s has no rationale", d.ApprovalID)
		}
	}
	for _, want := range []string{"challenger/baseline/approve", "architect/plan/approve", "reviewer/task/approve"} {
		if personas[want] == 0 {
			t.Errorf("decisions view lacks %s: %v", want, personas)
		}
	}
	if personas["reviewer/task/approve"] != 2 {
		t.Errorf("want two reviewer approvals, got %v", personas)
	}
	wv := e.work()
	if wv.Plan == nil || !wv.Plan.Approved || len(wv.Tasks) != 2 || wv.CurrentCandidateID == "" || len(wv.Candidates) != 1 {
		t.Errorf("work view: %+v", wv)
	}
	for _, tk := range wv.Tasks {
		if !tk.Approved || tk.State != model.TaskApproved || tk.Implementer == nil || tk.Reviewer == nil || len(tk.Jobs) < 2 {
			t.Errorf("work view task %+v", tk)
		}
	}
	var fv board.FindingsView
	e.getJSON(&fv, "board", obj, "findings")
	if fv.Blocking != 0 || len(fv.Groups) != 0 {
		t.Errorf("findings view should be empty: %+v", fv)
	}

	// ---- acceptance: every criterion satisfied with full evidence
	acc := e.acceptance()
	if acc.Readiness != model.Ready || len(acc.Gaps) != 0 || len(acc.Criteria) != 3 || acc.CandidateID != cands[0].ID {
		t.Fatalf("acceptance view: %+v", acc)
	}
	var logSHA string
	for _, c := range acc.Criteria {
		if c.Status != board.StatusSatisfied || c.Evidence == nil {
			t.Errorf("criterion %s: status %s evidence %v", c.CriterionID, c.Status, c.Evidence)
			continue
		}
		ev := c.Evidence
		if ev.Result != model.ResultPass || !ev.Current || ev.CandidateID != cands[0].ID || ev.CandidateCommit != cand.Commit ||
			ev.Environment == "" || ev.Procedure == "" || len(ev.Artifacts) == 0 || ev.CriterionRev != c.Rev {
			t.Errorf("criterion %s evidence incomplete: %+v", c.CriterionID, ev)
			continue
		}
		logSHA = ev.Artifacts[0].SHA256
	}
	if logSHA == "" {
		t.Fatal("no evidence artifact")
	}
	logOut := e.must("artifact", "get", logSHA)
	if !strings.Contains(logOut, `"session_id"`) || !strings.Contains(logOut, `"final"`) {
		t.Errorf("worker log artifact looks wrong: %.300s", logOut)
	}
	// the dumped log must not contain an assignment token (64 hex chars) in a "token" context
	if strings.Contains(strings.ToLower(logOut), "token") {
		t.Errorf("worker log mentions a token: %.300s", logOut)
	}
}

func contains(list []string, s string) bool {
	for _, x := range list {
		if x == s {
			return true
		}
	}
	return false
}

func containsLine(text, line string) bool { return contains(strings.Split(text, "\n"), line) }

var _ = scenario.Research
