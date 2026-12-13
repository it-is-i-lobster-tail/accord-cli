package coord

import (
	"encoding/json"
	"testing"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

func TestPermissionMatrix(t *testing.T) {
	h := newHarness(t)
	h.create()
	creds := map[model.Persona]api.Credential{model.PersonaUser: {}}
	for _, p := range model.AgentPersonas {
		creds[p] = h.agent(p, h.obj, "claude")
	}
	seq := h.maxSeq()
	n := 0
	for op, allowed := range api.Permitted {
		ok := map[model.Persona]bool{}
		for _, p := range allowed {
			ok[p] = true
		}
		for per, cred := range creds {
			if ok[per] {
				continue
			}
			obj := h.obj
			if op == api.OpObjectiveCreate && per == model.PersonaUser {
				obj = ""
			}
			_, err := h.c.Report(h.ctx, cred, api.ReportRequest{RequestID: h.reqID(), ObjectiveID: obj,
				Changes: []api.Change{{Op: op, ID: h.critIDs()[0], Data: json.RawMessage(`{}`)}}})
			if api.CodeOf(err) != api.CodeForbidden {
				t.Errorf("%s by %s: want forbidden, got %v", op, per, err)
			}
			n++
		}
	}
	if n < 50 {
		t.Fatalf("only %d forbidden combinations exercised", n)
	}
	if h.maxSeq() != seq {
		t.Fatal("forbidden reports wrote events")
	}
}

func TestAuthentication(t *testing.T) {
	h := newHarness(t)
	h.create()
	j := h.queued()[0]
	good := h.cred(j.AssignmentID)
	rep := func(c api.Credential) error {
		_, err := h.c.Report(h.ctx, c, api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj,
			Changes: []api.Change{ch(api.OpBriefPut, model.Brief{Summary: "s"})}})
		return err
	}
	wantCode(t, rep(api.Credential{AssignmentID: j.AssignmentID, Token: "wrong"}), api.CodeUnauthorized)
	wantCode(t, rep(api.Credential{AssignmentID: j.AssignmentID}), api.CodeUnauthorized)
	wantCode(t, rep(api.Credential{AssignmentID: "asg_nope", Token: good.Token}), api.CodeUnauthorized)
	wantCode(t, rep(api.Credential{Token: good.Token}), api.CodeUnauthorized)
	_, err := h.c.Snapshot(h.ctx, api.Credential{AssignmentID: j.AssignmentID, Token: "x"}, api.SnapshotRequest{ObjectiveID: h.obj})
	wantCode(t, err, api.CodeUnauthorized)
	// Released assignments can no longer act.
	if err := h.db.Write(h.ctx, func(tx *store.Tx) error {
		a, _ := tx.GetAssignment(j.AssignmentID)
		a.State = model.AssignmentReleased
		return tx.UpdateAssignment(a)
	}); err != nil {
		t.Fatal(err)
	}
	wantCode(t, rep(good), api.CodeUnauthorized)
	// Backups are user-only.
	if _, err := h.c.Backup(h.ctx, good, ""); api.CodeOf(err) != api.CodeForbidden {
		t.Fatalf("agent backup: %v", err)
	}
}

func TestAgentOnAnotherObjective(t *testing.T) {
	h := newHarness(t)
	obj1 := h.create()
	cred := h.cred(h.queued()[0].AssignmentID)
	obj2 := h.create()
	_, err := h.c.Report(h.ctx, cred, api.ReportRequest{RequestID: h.reqID(), ObjectiveID: obj2,
		Changes: []api.Change{ch(api.OpBriefPut, model.Brief{Summary: "s"})}})
	wantCode(t, err, api.CodeForbidden)
	_, err = h.c.Snapshot(h.ctx, cred, api.SnapshotRequest{ObjectiveID: obj2})
	wantCode(t, err, api.CodeForbidden)
	_, err = h.c.View(h.ctx, cred, api.ViewRequest{ObjectiveID: obj2, View: api.ViewOverview})
	wantCode(t, err, api.CodeForbidden)
	_, err = h.c.GetRecord(h.ctx, cred, api.GetRecordRequest{ID: obj2})
	wantCode(t, err, api.CodeForbidden)
	_, err = h.c.Activity(h.ctx, cred, obj2)
	wantCode(t, err, api.CodeForbidden)
	objs, _ := h.c.ListObjectives(h.ctx, cred)
	if len(objs) != 1 || objs[0].ID != obj1 {
		t.Fatalf("agent sees objectives %v", objs)
	}
	all, _ := h.c.ListObjectives(h.ctx, api.Credential{})
	if len(all) != 2 {
		t.Fatalf("user sees %d objectives", len(all))
	}
	// Records of another objective cannot be touched by the user via this objective either.
	h.obj = obj1
	_, err = h.user(chID(api.OpCriterionRemove, "crit_"+hash16("x"), nil))
	wantCode(t, err, api.CodeNotFound)
}

func TestFinerApprovalRules(t *testing.T) {
	h := newHarness(t)
	h.create()
	ch1 := h.runUntil(model.JobChallenge)
	base := ch1.SubjectID
	arch := h.asg(h.jobsIn(model.JobSucceeded)[1].AssignmentID) // design job's architect
	// A challenger on the architect's provider is refused.
	same := h.agent(model.PersonaChallenger, h.obj, arch.Provider)
	_, err := h.c.Report(h.ctx, same, api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj, Changes: []api.Change{approveChange(h, base, "")}})
	wantCode(t, err, api.CodeForbidden)
	// The architect cannot approve the baseline through approval.submit.
	archCred := h.cred(arch.ID)
	_, err = h.c.Report(h.ctx, archCred, api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj, Changes: []api.Change{approveChange(h, base, "")}})
	wantCode(t, err, api.CodeForbidden)
	// A stale target rev is a conflict.
	stale := ch(api.OpApprovalSubmit, api.ApprovalSubmit{Target: model.Ref{ID: base, Rev: 99}, Verdict: model.VerdictApprove})
	_, err = h.c.Report(h.ctx, h.cred(ch1.AssignmentID), api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj, Changes: []api.Change{stale}})
	wantCode(t, err, api.CodeConflict)
	// Architects may not edit sections after the design is approved.
	rv := h.runUntil(model.JobReview)
	_, err = h.c.Report(h.ctx, archCred, api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj,
		Changes: []api.Change{ch(api.OpSectionPut, api.SectionPut{Key: "x", Title: "x", Body: "x"})}})
	wantCode(t, err, api.CodeGate)
	task := rv.SubjectID
	commit := h.taskData(task).CandidateCommit
	// A reviewer assignment for a different subject is not this task's reviewer.
	other := h.agent(model.PersonaReviewer, "task_other", "codex")
	_, err = h.c.Report(h.ctx, other, api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj, Changes: []api.Change{approveChange(h, task, commit)}})
	wantCode(t, err, api.CodeForbidden)
	// The real reviewer naming an older commit is refused.
	_, err = h.c.Report(h.ctx, h.cred(rv.AssignmentID), api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj, Changes: []api.Change{approveChange(h, task, "c0000")}})
	wantCode(t, err, api.CodeGate)
	// Reviewer is on the other provider than the implementer.
	impl, _ := findAsg(h, model.PersonaImplementer, task)
	if rva := h.asg(rv.AssignmentID); rva.Provider == impl.Provider {
		t.Fatalf("reviewer and implementer share provider %s", rva.Provider)
	}
	// Another task's implementer cannot submit this task.
	otherImpl := h.agent(model.PersonaImplementer, "task_other", "claude")
	_, err = h.c.Report(h.ctx, otherImpl, api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj,
		Changes: []api.Change{chID(api.OpTaskSubmit, task, api.TaskSubmit{CandidateCommit: "zzz"})}})
	wantCode(t, err, api.CodeForbidden)
	// Agents can never touch criteria (remove or lower the check).
	for _, c := range []api.Change{
		chID(api.OpCriterionRemove, h.critIDs()[0], nil),
		chID(api.OpCriterionUpdate, h.critIDs()[0], model.Criterion{Text: "weaker", Required: true, Check: model.CheckManual}),
		ch(api.OpCriterionAdd, model.Criterion{Text: "new"}),
	} {
		_, err = h.c.Report(h.ctx, h.cred(rv.AssignmentID), api.ReportRequest{RequestID: h.reqID(), ObjectiveID: h.obj, Changes: []api.Change{c}})
		wantCode(t, err, api.CodeForbidden)
	}
	if c := h.criteria()[0]; c.Data.Check != model.CheckSystem || c.Rec.Rev != 1 {
		t.Fatalf("criterion changed: %+v", c)
	}
	// The user may approve anything.
	h.mustUser(approveChange(h, task, commit))
	if st := h.rec(task).State; st != model.TaskApproved {
		t.Fatalf("task %s", st)
	}
}

func findAsg(h *harness, per model.Persona, subject string) (model.Assignment, bool) {
	for _, a := range h.activity().Assignments {
		if a.Persona == per && a.SubjectID == subject && a.State == model.AssignmentActive {
			return a, true
		}
	}
	return model.Assignment{}, false
}
