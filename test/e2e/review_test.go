package e2e

import (
	"strings"
	"testing"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

const writerShV2 = `#!/bin/sh
# usage: writer.sh key value [key value ...]  -> one key=value line per pair
# (v2: documented and stops on an odd trailing argument)
while [ $# -ge 2 ]; do
  printf '%s=%s\n' "$1" "$2"
  shift 2
done
`

// TestIndependentReviewLoop: the reviewer challenges the first candidate, the
// implementer fixes it in the same assignment and (resumed) session, the same
// reviewer approves the new commit.
func TestIndependentReviewLoop(t *testing.T) {
	t.Parallel()
	sc := kvScenario()
	sc.ReviewVerdicts = map[string][]string{"t1-writer": {model.VerdictChallenge, model.VerdictApprove}}
	sc.Implement["t1-writer"] = append(sc.Implement["t1-writer"], scenarioImplFix())
	e := newEnv(t, sc, nil)
	obj := e.startObjective("kv toolkit", kvCriteria...)
	e.waitCompleted(longWait)

	act := e.activity()
	snap := e.snapshot()
	var t1 model.Record
	for _, tk := range recordsOf(snap, model.KindTask) {
		if tk.Key == "t1-writer" {
			t1 = tk
		}
	}
	task := decode[model.Task](t1)
	if task.ReviewCycles != 1 || t1.State != model.TaskApproved {
		t.Fatalf("t1: state=%s review_cycles=%d", t1.State, task.ReviewCycles)
	}

	// Persisted roles: exactly one implementer and one reviewer assignment for the task.
	var impls, revs []model.Assignment
	for _, a := range act.Assignments {
		if a.SubjectID == t1.ID && a.Persona == model.PersonaImplementer {
			impls = append(impls, a)
		}
		if a.SubjectID == t1.ID && a.Persona == model.PersonaReviewer {
			revs = append(revs, a)
		}
	}
	if len(impls) != 1 || len(revs) != 1 {
		t.Fatalf("want one implementer and one reviewer assignment for the task, got %d/%d", len(impls), len(revs))
	}
	if impls[0].Provider == revs[0].Provider {
		t.Errorf("implementer and reviewer share provider %s", impls[0].Provider)
	}
	// Every job of the task used those same assignments, in every cycle.
	jobKinds := map[model.JobKind]int{}
	for _, j := range act.Jobs {
		if j.SubjectID != t1.ID {
			continue
		}
		jobKinds[j.Kind]++
		want := impls[0].ID
		if j.Kind == model.JobReview {
			want = revs[0].ID
		}
		if j.AssignmentID != want {
			t.Errorf("job %s (%s round %d) used assignment %s, want %s", j.ID, j.Kind, j.Round, j.AssignmentID, want)
		}
	}
	if jobKinds[model.JobImplement] != 2 || jobKinds[model.JobReview] != 2 {
		t.Errorf("t1 jobs: %v (want 2 implement + 2 review)", jobKinds)
	}

	// The fixing implementer resumed the very same session with the feedback in its prompt.
	var runs []int
	impl := e.traceFor("implement")
	var first, second = -1, -1
	for i, tl := range impl {
		if tl.TaskKey == "t1-writer" {
			runs = append(runs, i)
		}
	}
	if len(runs) != 2 {
		t.Fatalf("t1 implement runs: %d", len(runs))
	}
	first, second = runs[0], runs[1]
	if impl[first].Resume || !impl[second].Resume || impl[first].Session != impl[second].Session || impl[first].Session == "" {
		t.Errorf("implementer sessions: first=%+v second=%+v", impl[first], impl[second])
	}
	if impl[first].Feedback || !impl[second].Feedback {
		t.Errorf("only the second run should see review feedback: %v %v", impl[first].Feedback, impl[second].Feedback)
	}
	if impl[first].WorkDir != impl[second].WorkDir {
		t.Errorf("fix happened in a different worktree: %s vs %s", impl[first].WorkDir, impl[second].WorkDir)
	}
	// The reviewer judged two distinct commits, with the persisted assignment.
	var verdicts []string
	for _, tl := range e.traceFor("review") {
		if tl.TaskKey == "t1-writer" {
			verdicts = append(verdicts, tl.Verdict)
			if tl.Provider != revs[0].Provider {
				t.Errorf("review ran on %s, assignment says %s", tl.Provider, revs[0].Provider)
			}
		}
	}
	if strings.Join(verdicts, ",") != "challenge,approve" {
		t.Errorf("review verdicts: %v", verdicts)
	}

	// Approvals are bound to exact commits: challenge on commit 1, approve on commit 2.
	var chCommit, apCommit string
	for _, ar := range recordsOf(snap, model.KindApproval) {
		a := decode[model.Approval](ar)
		if a.Target.ID != t1.ID {
			continue
		}
		if a.AssignmentID != revs[0].ID {
			t.Errorf("approval %s by assignment %s, want %s", ar.ID, a.AssignmentID, revs[0].ID)
		}
		if a.Verdict == model.VerdictChallenge {
			chCommit = a.CandidateCommit
		} else {
			apCommit = a.CandidateCommit
		}
	}
	if chCommit == "" || apCommit == "" || chCommit == apCommit || apCommit != task.CandidateCommit {
		t.Errorf("approval commits: challenge=%s approve=%s task candidate=%s", chCommit, apCommit, task.CandidateCommit)
	}
	var dec board.DecisionsView
	e.getJSON(&dec, "board", obj, "decisions")
	var sawChallenge bool
	for _, d := range dec.Approvals {
		if d.TargetKind == "task" && d.Target.ID == t1.ID && d.Verdict == model.VerdictChallenge {
			sawChallenge = true
			if d.Current || d.CandidateCommit != chCommit || len(d.Conditions) == 0 {
				t.Errorf("challenge item: %+v", d)
			}
		}
	}
	if !sawChallenge {
		t.Errorf("review challenge missing from the decisions view")
	}
	// The integrated candidate contains the fixed commit only.
	cands := recordsOf(snap, model.KindCandidate)
	if len(cands) != 1 {
		t.Fatalf("candidates: %d", len(cands))
	}
	for _, tc := range decode[model.Candidate](cands[0]).Tasks {
		if tc.TaskID == t1.ID && tc.Commit != apCommit {
			t.Errorf("candidate integrates %s, not the approved %s", tc.Commit, apCommit)
		}
	}
	w := e.work()
	for _, tk := range w.Tasks {
		if tk.Key == "t1-writer" && tk.ReviewCycles != "1/4" {
			t.Errorf("work view review cycles %q", tk.ReviewCycles)
		}
	}
}
