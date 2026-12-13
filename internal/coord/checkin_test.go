package coord

import (
	"encoding/json"
	"fmt"
	"reflect"
	"sync"
	"testing"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

func TestSnapshotConsistentWithCursor(t *testing.T) {
	h := newHarness(t)
	h.create()
	s, err := h.c.Snapshot(h.ctx, api.Credential{}, api.SnapshotRequest{ObjectiveID: h.obj})
	if err != nil {
		t.Fatal(err)
	}
	if s.Cursor != h.maxSeq() {
		t.Fatalf("cursor %d, newest %d", s.Cursor, h.maxSeq())
	}
	// Every record revision in the snapshot has an event at or before the cursor.
	evs, err := h.c.Events(h.ctx, api.Credential{}, api.EventsRequest{Consumer: "app", ObjectiveID: h.obj, Limit: 500})
	if err != nil {
		t.Fatal(err)
	}
	seen := map[string]int{}
	for _, e := range evs.Events {
		if e.RecordID != "" && e.RecordRev > seen[e.RecordID] && (e.Type == model.EvRecordCreated || e.Type == model.EvRecordUpdated) {
			seen[e.RecordID] = e.RecordRev
		}
		if e.Seq > s.Cursor {
			t.Fatalf("event %d beyond snapshot cursor %d", e.Seq, s.Cursor)
		}
	}
	for _, r := range s.Records {
		if seen[r.ID] != r.Rev {
			t.Fatalf("record %s at rev %d, events show %d", r.ID, r.Rev, seen[r.ID])
		}
	}
	if len(s.Jobs) != 1 || len(s.Assignments) != 1 {
		t.Fatalf("snapshot jobs %d assignments %d", len(s.Jobs), len(s.Assignments))
	}
	// Kind filter.
	s2, _ := h.c.Snapshot(h.ctx, api.Credential{}, api.SnapshotRequest{ObjectiveID: h.obj, Kinds: []model.Kind{model.KindCriterion}})
	if len(s2.Records) != 2 {
		t.Fatalf("criteria %d", len(s2.Records))
	}
}

func TestCursorsIndependentMonotonicClamped(t *testing.T) {
	h := newHarness(t)
	h.create()
	newest := h.maxSeq()
	a, err := h.c.Ack(h.ctx, api.Credential{}, api.AckRequest{Consumer: "a", ObjectiveID: h.obj, Seq: 3})
	if err != nil || a.Cursor != 3 {
		t.Fatalf("ack a: %v %v", a, err)
	}
	b, _ := h.c.Ack(h.ctx, api.Credential{}, api.AckRequest{Consumer: "b", ObjectiveID: h.obj, Seq: 1})
	if b.Cursor != 1 {
		t.Fatalf("b cursor %d", b.Cursor)
	}
	// Monotonic: a lower ack does not move a back.
	a, _ = h.c.Ack(h.ctx, api.Credential{}, api.AckRequest{Consumer: "a", ObjectiveID: h.obj, Seq: 2})
	if a.Cursor != 3 {
		t.Fatalf("cursor moved back to %d", a.Cursor)
	}
	// Clamped to the newest event.
	a, _ = h.c.Ack(h.ctx, api.Credential{}, api.AckRequest{Consumer: "a", ObjectiveID: h.obj, Seq: newest + 1000})
	if a.Cursor != newest {
		t.Fatalf("cursor %d not clamped to %d", a.Cursor, newest)
	}
	pa, _ := h.c.Events(h.ctx, api.Credential{}, api.EventsRequest{Consumer: "a", ObjectiveID: h.obj})
	pb, _ := h.c.Events(h.ctx, api.Credential{}, api.EventsRequest{Consumer: "b", ObjectiveID: h.obj})
	if len(pa.Events) != 0 || pa.Cursor != newest {
		t.Fatalf("a page %+v", pa)
	}
	if pb.Cursor != 1 || len(pb.Events) == 0 || pb.Events[0].Seq <= 1 {
		t.Fatalf("b page cursor %d events %d", pb.Cursor, len(pb.Events))
	}
	// Scope is fixed at creation.
	if _, err := h.c.Events(h.ctx, api.Credential{}, api.EventsRequest{Consumer: "a"}); api.CodeOf(err) != api.CodeInvalid {
		t.Fatalf("scope change: %v", err)
	}
	// Ack via report is monotonic too and reported on the receipt.
	r, err := h.c.Report(h.ctx, api.Credential{}, api.ReportRequest{RequestID: "ack-1", ObjectiveID: h.obj, Consumer: "b",
		LastProcessedSeq: 2, Changes: []api.Change{ch(api.OpCriterionAdd, model.Criterion{Text: "x"})}})
	if err != nil || r.Cursor != 2 {
		t.Fatalf("report ack: %+v %v", r, err)
	}
	// Agent cursor: only its own consumer.
	j := h.queued()[0]
	cred := h.cred(j.AssignmentID)
	if _, err := h.c.Events(h.ctx, cred, api.EventsRequest{Consumer: "a"}); api.CodeOf(err) != api.CodeForbidden {
		t.Fatalf("agent other consumer: %v", err)
	}
	ap, err := h.c.Events(h.ctx, cred, api.EventsRequest{Consumer: j.AssignmentID})
	if err != nil || len(ap.Events) == 0 {
		t.Fatalf("agent events: %v", err)
	}
	for _, e := range ap.Events {
		if e.ObjectiveID != h.obj {
			t.Fatalf("agent saw event of objective %q", e.ObjectiveID)
		}
	}
}

func TestEventsPagingAndServiceEvents(t *testing.T) {
	h := newHarness(t)
	h.create()
	h.runUntil(model.JobPlan)
	all, err := h.c.Events(h.ctx, api.Credential{}, api.EventsRequest{Consumer: "all", Limit: 1000})
	if err != nil {
		t.Fatal(err)
	}
	if len(all.Events) > maxEventsLimit {
		t.Fatalf("page of %d exceeds max", len(all.Events))
	}
	hasService := false
	for _, e := range all.Events {
		hasService = hasService || (e.ObjectiveID == "" && e.Type == model.EvServiceStarted)
	}
	if !hasService {
		t.Fatal("unscoped consumer did not see service.started")
	}
	scoped, _ := h.c.Events(h.ctx, api.Credential{}, api.EventsRequest{Consumer: "scoped", ObjectiveID: h.obj, Limit: 1000})
	for _, e := range scoped.Events {
		if e.ObjectiveID == "" {
			t.Fatal("scoped consumer saw a service-wide event")
		}
	}
	// Bounded pages walk the log without gaps or repeats.
	var seqs []int64
	var after int64
	for {
		p, err := h.c.Events(h.ctx, api.Credential{}, api.EventsRequest{Consumer: "pager", ObjectiveID: h.obj, After: &after, Limit: 7})
		if err != nil {
			t.Fatal(err)
		}
		if len(p.Events) > 7 {
			t.Fatalf("page %d > limit", len(p.Events))
		}
		for _, e := range p.Events {
			seqs = append(seqs, e.Seq)
		}
		after = p.NextSeq
		if !p.More {
			break
		}
	}
	var want []int64
	for _, e := range scoped.Events {
		want = append(want, e.Seq)
	}
	if !reflect.DeepEqual(seqs, want) {
		t.Fatalf("paged %v want %v", seqs, want)
	}
	def, _ := h.c.Events(h.ctx, api.Credential{}, api.EventsRequest{Consumer: "d", ObjectiveID: h.obj})
	if len(scoped.Events) > defaultEventsLimit && len(def.Events) != defaultEventsLimit {
		t.Fatalf("default limit not applied: %d", len(def.Events))
	}
}

func TestDuplicateRequestReplays(t *testing.T) {
	h := newHarness(t)
	h.create()
	req := api.ReportRequest{RequestID: "dup-1", ObjectiveID: h.obj, Changes: []api.Change{
		ch(api.OpCriterionAdd, model.Criterion{Text: "Works offline", Required: false})}}
	r1, err := h.c.Report(h.ctx, api.Credential{}, req)
	if err != nil {
		t.Fatal(err)
	}
	seq, jobs := h.maxSeq(), h.jobCount()
	nrec := len(h.board().Criteria())
	// Same content with an ack: replayed, nothing new written except the ack.
	req2 := req
	req2.Consumer, req2.LastProcessedSeq = "app", 2
	r2, err := h.c.Report(h.ctx, api.Credential{}, req2)
	if err != nil {
		t.Fatal(err)
	}
	if !r2.Replayed || r2.FirstSeq != r1.FirstSeq || r2.LastSeq != r1.LastSeq || !reflect.DeepEqual(r2.Records, r1.Records) {
		t.Fatalf("replay %+v vs %+v", r2, r1)
	}
	if r2.Cursor != 2 {
		t.Fatalf("replay ack cursor %d", r2.Cursor)
	}
	if h.maxSeq() != seq || h.jobCount() != jobs || len(h.board().Criteria()) != nrec {
		t.Fatal("replay wrote something")
	}
	// Different content under the same ID.
	req3 := req
	req3.Note = "changed"
	if _, err := h.c.Report(h.ctx, api.Credential{}, req3); api.CodeOf(err) != api.CodeRequestIDReuse {
		t.Fatalf("reuse: %v", err)
	}
	// Map key order in payloads does not matter (canonical hash).
	req4 := req
	req4.Changes = []api.Change{{Op: api.OpCriterionAdd, Data: json.RawMessage(`{"required":false,"check":"", "text":"Works offline"}`)}}
	r4, err := h.c.Report(h.ctx, api.Credential{}, req4)
	if err != nil || !r4.Replayed {
		t.Fatalf("canonical replay: %+v %v", r4, err)
	}
}

func TestConflictingEdits(t *testing.T) {
	h := newHarness(t)
	h.create()
	crit := h.critIDs()[0]
	rev := h.rec(crit).Rev
	mk := func(id, text string) api.ReportRequest {
		return api.ReportRequest{RequestID: id, ObjectiveID: h.obj, Expected: map[string]int{crit: rev},
			Changes: []api.Change{chID(api.OpCriterionUpdate, crit, model.Criterion{Text: text, Required: true})}}
	}
	if _, err := h.c.Report(h.ctx, api.Credential{}, mk("edit-a", "A")); err != nil {
		t.Fatal(err)
	}
	seq := h.maxSeq()
	_, err := h.c.Report(h.ctx, api.Credential{}, mk("edit-b", "B"))
	wantCode(t, err, api.CodeConflict)
	var det map[string]map[string]int
	if err := json.Unmarshal(err.(*api.Error).Details, &det); err != nil {
		t.Fatal(err)
	}
	if det[crit]["expected"] != rev || det[crit]["actual"] != rev+1 {
		t.Fatalf("details %v", det)
	}
	if h.maxSeq() != seq {
		t.Fatal("conflict wrote events")
	}
	// Per-change expected rev conflicts too.
	er := rev
	_, err = h.c.Report(h.ctx, api.Credential{}, api.ReportRequest{RequestID: "edit-c", ObjectiveID: h.obj,
		Changes: []api.Change{{Op: api.OpCriterionUpdate, ID: crit, ExpectedRev: &er, Data: data(model.Criterion{Text: "C"})}}})
	wantCode(t, err, api.CodeConflict)
	// Re-read and resubmit with a new request ID.
	rev = h.rec(crit).Rev
	if _, err := h.c.Report(h.ctx, api.Credential{}, mk("edit-b2", "B")); err != nil {
		t.Fatal(err)
	}
	if c, _ := decodeRec[model.Criterion](h.rec(crit)); c.Text != "B" {
		t.Fatalf("text %q", c.Text)
	}
}

func TestAtomicRollback(t *testing.T) {
	h := newHarness(t)
	h.create()
	seq, jobs := h.maxSeq(), h.jobCount()
	before, _ := h.c.Snapshot(h.ctx, api.Credential{}, api.SnapshotRequest{ObjectiveID: h.obj})
	_, err := h.c.Report(h.ctx, api.Credential{}, api.ReportRequest{RequestID: "atomic-1", ObjectiveID: h.obj, Consumer: "app",
		LastProcessedSeq: 2, Changes: []api.Change{
			ch(api.OpCriterionAdd, model.Criterion{Text: "one"}),
			ch(api.OpCriterionAdd, model.Criterion{Text: "two"}),
			ch(api.OpCriterionAdd, model.Criterion{Text: "three", Check: "bogus"}),
		}})
	wantCode(t, err, api.CodeInvalid)
	after, _ := h.c.Snapshot(h.ctx, api.Credential{}, api.SnapshotRequest{ObjectiveID: h.obj})
	if h.maxSeq() != seq || h.jobCount() != jobs || len(after.Records) != len(before.Records) {
		t.Fatal("failed report left a trace")
	}
	err = h.db.Read(h.ctx, func(tx *store.Tx) error {
		if _, _, _, found, _ := tx.GetReceipt("atomic-1"); found {
			t.Error("receipt stored for a failed report")
		}
		if _, _, found, _ := tx.GetCursor("app"); found {
			t.Error("cursor ack applied for a failed report")
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	// The request ID is still usable.
	if _, err := h.c.Report(h.ctx, api.Credential{}, api.ReportRequest{RequestID: "atomic-1", ObjectiveID: h.obj,
		Changes: []api.Change{ch(api.OpCriterionAdd, model.Criterion{Text: "one"})}}); err != nil {
		t.Fatal(err)
	}
}

func TestReadsNeverSchedule(t *testing.T) {
	h := newHarness(t)
	h.create()
	h.runUntil(model.JobPlan)
	// Make the board "want" things a read could be tempted to schedule:
	// cancel the queued plan job behind advance's back.
	if err := h.db.Write(h.ctx, func(tx *store.Tx) error {
		j, err := tx.GetJob(h.queued()[0].ID)
		if err != nil {
			return err
		}
		j.State = model.JobCancelled
		return tx.UpdateJob(j)
	}); err != nil {
		t.Fatal(err)
	}
	seq, jobs := h.maxSeq(), h.jobCount()
	u := api.Credential{}
	for i := 0; i < 5; i++ {
		_, _ = h.c.Snapshot(h.ctx, u, api.SnapshotRequest{ObjectiveID: h.obj})
		_, _ = h.c.Events(h.ctx, u, api.EventsRequest{Consumer: "r", ObjectiveID: h.obj})
		for _, v := range []string{api.ViewOverview, api.ViewDesign, api.ViewDecisions, api.ViewWork, api.ViewFindings, api.ViewAcceptance} {
			if _, err := h.c.View(h.ctx, u, api.ViewRequest{ObjectiveID: h.obj, View: v}); err != nil {
				t.Fatal(err)
			}
		}
		_, _ = h.c.ListObjectives(h.ctx, u)
		_, _ = h.c.GetRecord(h.ctx, u, api.GetRecordRequest{ID: h.obj, History: true})
		_, _ = h.c.Activity(h.ctx, u, h.obj)
		_, _ = h.c.Status(h.ctx, u)
		_, _ = h.c.GetArtifact(h.ctx, u, "00")
		_, _ = h.c.ObjectiveConfig(h.ctx, h.obj)
		_, _ = h.c.Ack(h.ctx, u, api.AckRequest{Consumer: "r", ObjectiveID: h.obj, Seq: 1})
	}
	if h.maxSeq() != seq || h.jobCount() != jobs || len(h.queued()) != 0 {
		t.Fatalf("reads scheduled work: seq %d->%d jobs %d->%d", seq, h.maxSeq(), jobs, h.jobCount())
	}
	if _, err := h.c.View(h.ctx, u, api.ViewRequest{ObjectiveID: h.obj, View: "nope"}); api.CodeOf(err) != api.CodeInvalid {
		t.Fatalf("bad view: %v", err)
	}
}

func TestRestartKeepsState(t *testing.T) {
	h := newHarness(t)
	h.create()
	h.runUntil(model.JobChallenge)
	req := api.ReportRequest{RequestID: "restart-1", ObjectiveID: h.obj, Consumer: "app", LastProcessedSeq: 5,
		Changes: []api.Change{ch(api.OpCriterionAdd, model.Criterion{Text: "persist"})}}
	r1, err := h.c.Report(h.ctx, api.Credential{}, req)
	if err != nil {
		t.Fatal(err)
	}
	snap1, _ := h.c.Snapshot(h.ctx, api.Credential{}, api.SnapshotRequest{ObjectiveID: h.obj})
	q1 := h.queued()
	h.reopen()
	snap2, _ := h.c.Snapshot(h.ctx, api.Credential{}, api.SnapshotRequest{ObjectiveID: h.obj})
	if !reflect.DeepEqual(snap1.Records, snap2.Records) || !reflect.DeepEqual(snap1.Jobs, snap2.Jobs) {
		t.Fatal("records/jobs changed across restart")
	}
	if snap2.Cursor != snap1.Cursor+1 { // + service.started
		t.Fatalf("cursor %d -> %d", snap1.Cursor, snap2.Cursor)
	}
	p, _ := h.c.Events(h.ctx, api.Credential{}, api.EventsRequest{Consumer: "app"})
	if p.Cursor != 5 {
		t.Fatalf("cursor after restart %d", p.Cursor)
	}
	r2, err := h.c.Report(h.ctx, api.Credential{}, req)
	if err != nil || !r2.Replayed || r2.LastSeq != r1.LastSeq {
		t.Fatalf("replay after restart: %+v %v", r2, err)
	}
	if q2 := h.queued(); !reflect.DeepEqual(q1, q2) {
		t.Fatalf("queued jobs changed: %v vs %v", q1, q2)
	}
	// Credentials still work (token secret persisted) and the flow continues.
	h.runAll()
	if st, _ := h.objState(); st != model.ObjCompleted {
		t.Fatalf("state %s", st)
	}
}

func TestObjectiveCreateValidation(t *testing.T) {
	h := newHarness(t)
	mk := func(p api.ObjectiveCreate) error {
		_, err := h.c.Report(h.ctx, api.Credential{}, api.ReportRequest{RequestID: h.reqID(), Changes: []api.Change{ch(api.OpObjectiveCreate, p)}})
		return err
	}
	crit := []model.Criterion{{Text: "x", Required: true}}
	wantCode(t, mk(api.ObjectiveCreate{Title: "t", RepoPath: t.TempDir(), Criteria: crit}), api.CodeInvalid) // not a repo
	wantCode(t, mk(api.ObjectiveCreate{Title: "t", RepoPath: h.repo}), api.CodeInvalid)                      // no criteria
	wantCode(t, mk(api.ObjectiveCreate{Title: "t", RepoPath: h.repo, Criteria: crit, BaseBranch: "nope"}), api.CodeInvalid)
	wantCode(t, mk(api.ObjectiveCreate{Title: "t", RepoPath: h.repo, Criteria: []model.Criterion{{Text: "x", Check: "vibes"}}}), api.CodeInvalid)
	r, err := h.c.Report(h.ctx, api.Credential{}, api.ReportRequest{RequestID: "create-ok", Changes: []api.Change{
		ch(api.OpObjectiveCreate, api.ObjectiveCreate{Title: "t", RepoPath: h.repo, Criteria: crit})}})
	if err != nil {
		t.Fatal(err)
	}
	if r.ObjectiveID == "" || r.ObjectiveID != "obj_"+hash16("create-ok/0/0") {
		t.Fatalf("objective id %q", r.ObjectiveID)
	}
	h.obj = r.ObjectiveID
	_, od := h.objState()
	if od.BaseBranch != "main" || od.Phase != model.PhaseResearch {
		t.Fatalf("objective %+v", od)
	}
	if c := h.criteria()[0]; c.Data.Check != model.CheckSystem {
		t.Fatalf("default check %q", c.Data.Check)
	}
}

func TestConcurrentReports(t *testing.T) {
	h := newHarness(t)
	h.create()
	var wg sync.WaitGroup
	errs := make(chan error, 20)
	for i := 0; i < 20; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			_, err := h.c.Report(h.ctx, api.Credential{}, api.ReportRequest{RequestID: fmt.Sprintf("conc-%d", i), ObjectiveID: h.obj,
				Changes: []api.Change{ch(api.OpCriterionAdd, model.Criterion{Text: fmt.Sprintf("c%d", i)})}})
			errs <- err
			_, _ = h.c.View(h.ctx, api.Credential{}, api.ViewRequest{ObjectiveID: h.obj, View: api.ViewOverview})
		}(i)
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		if err != nil {
			t.Fatal(err)
		}
	}
	if n := len(h.criteria()); n != 22 {
		t.Fatalf("criteria %d", n)
	}
	if q := h.queued(); len(q) != 1 {
		t.Fatalf("queued %d (dedupe failed)", len(q))
	}
}
