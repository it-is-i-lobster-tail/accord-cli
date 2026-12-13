package workspace

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// ---------------------------------------------------------------- plain restart recovery

type sentReport struct {
	req api.ReportRequest
	rc  *api.Receipt
}

func TestKill9RestartKeepsEverything(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	c := d.C()
	repo := newRepo(t)
	obj, createRc := createObjective(t, c, repo, "create-1", "first criterion", "second criterion")
	var sent []sentReport
	send := func(req api.ReportRequest) *api.Receipt {
		t.Helper()
		rc, err := c.Report(ctx, api.Credential{}, req)
		if err != nil {
			t.Fatalf("report %s: %v", req.RequestID, err)
		}
		sent = append(sent, sentReport{req, rc})
		return rc
	}
	critReq := func(rid, text string) api.ReportRequest {
		return api.ReportRequest{RequestID: rid, ObjectiveID: obj,
			Changes: []api.Change{{Op: api.OpCriterionAdd, Data: mustJSON(model.Criterion{Text: text, Required: true, Check: model.CheckSystem})}}}
	}
	rc := send(critReq("k9-add", "added before the crash"))
	cid := rc.Records[0].ID
	for i := 0; i < 3; i++ {
		send(api.ReportRequest{RequestID: fmt.Sprint("k9-upd-", i), ObjectiveID: obj,
			Changes: []api.Change{{Op: api.OpCriterionUpdate, ID: cid, ExpectedRev: intp(1 + i),
				Data: mustJSON(model.Criterion{Text: fmt.Sprint("edit ", i), Required: true, Check: model.CheckSystem})}}})
	}
	if _, err := openFinding(c, obj, "k9-find", "a finding"); err != nil {
		t.Fatal(err)
	}
	// Cursors: one acked through the API, one through a report.
	st0 := status(t, c)
	if _, err := c.Ack(ctx, api.Credential{}, api.AckRequest{Consumer: "app:claude", ObjectiveID: obj, Seq: st0.LastEventSeq - 2}); err != nil {
		t.Fatal(err)
	}
	ackReq := critReq("k9-ack", "carries an ack")
	ackReq.Consumer, ackReq.LastProcessedSeq = "app:reporter", 5
	send(ackReq)
	art, err := c.PutArtifact(ctx, api.Credential{}, api.PutArtifactRequest{Name: "notes.txt", MediaType: "text/plain", Content: []byte("durable notes\n")})
	if err != nil {
		t.Fatal(err)
	}

	snapBefore := snapshot(t, c, obj)
	eventsBefore := allEvents(t, c, "")
	histBefore, _ := c.GetRecord(ctx, api.Credential{}, api.GetRecordRequest{ID: cid, History: true})
	cursorClaude := func() int64 {
		pg, err := d.C().Events(ctx, api.Credential{}, api.EventsRequest{Consumer: "app:claude", ObjectiveID: obj, Limit: 1})
		if err != nil {
			t.Fatal(err)
		}
		return pg.Cursor
	}
	claudeBefore := cursorClaude()
	reporterBefore, _ := c.Events(ctx, api.Credential{}, api.EventsRequest{Consumer: "app:reporter", Limit: 1})
	objsBefore, _ := c.ListObjectives(ctx, api.Credential{})
	maxBefore := eventsBefore[len(eventsBefore)-1].Seq

	d.kill9()
	d.restart("--no-scheduler")
	c = d.C()

	snapAfter := snapshot(t, c, obj)
	if !reflect.DeepEqual(snapBefore.Records, snapAfter.Records) {
		t.Errorf("records changed across kill -9 + restart")
	}
	if !reflect.DeepEqual(snapBefore.Jobs, snapAfter.Jobs) || !reflect.DeepEqual(snapBefore.Assignments, snapAfter.Assignments) {
		t.Errorf("jobs/assignments changed across restart")
	}
	if objsAfter, _ := c.ListObjectives(ctx, api.Credential{}); !reflect.DeepEqual(objsBefore, objsAfter) {
		t.Errorf("objective list changed")
	}
	histAfter, _ := c.GetRecord(ctx, api.Credential{}, api.GetRecordRequest{ID: cid, History: true})
	if !reflect.DeepEqual(histBefore, histAfter) || len(histAfter.Revisions) != 4 {
		t.Errorf("record history changed or incomplete (%d revisions)", len(histAfter.Revisions))
	}
	eventsAfter := allEvents(t, c, "")
	if len(eventsAfter) <= len(eventsBefore) || !reflect.DeepEqual(eventsBefore, eventsAfter[:len(eventsBefore)]) {
		t.Fatalf("event history is not an unchanged prefix of the log after restart")
	}
	newEv := eventsAfter[len(eventsBefore):]
	if newEv[0].Type != model.EvServiceStarted || newEv[0].Seq <= maxBefore {
		t.Errorf("first event after restart is %s seq %d (previous max %d), want service.started", newEv[0].Type, newEv[0].Seq, maxBefore)
	}
	starts := 0
	for _, e := range eventsAfter {
		if e.Type == model.EvServiceStarted {
			starts++
		}
	}
	if starts != 2 {
		t.Errorf("%d service.started events, want 2", starts)
	}
	if got := cursorClaude(); got != claudeBefore || got == 0 {
		t.Errorf("app:claude cursor %d after restart, was %d", got, claudeBefore)
	}
	if got, _ := c.Events(ctx, api.Credential{}, api.EventsRequest{Consumer: "app:reporter", Limit: 1}); got.Cursor != reporterBefore.Cursor || got.Cursor != 5 {
		t.Errorf("report-acked cursor %d after restart, was %d", got.Cursor, reporterBefore.Cursor)
	}
	if b, err := c.GetArtifact(ctx, api.Credential{}, art.SHA256); err != nil || string(b) != "durable notes\n" {
		t.Errorf("artifact after restart: %q %v", b, err)
	}

	// Receipts survived: replaying every old request returns the original.
	for _, s := range sent {
		rc, err := c.Report(ctx, api.Credential{}, s.req)
		if err != nil {
			t.Fatalf("replay %s: %v", s.req.RequestID, err)
		}
		if !rc.Replayed {
			t.Errorf("replay of %s after restart was applied again", s.req.RequestID)
		}
		a, b := *rc, *s.rc
		a.Replayed, b.Replayed = false, false
		a.Cursor, b.Cursor = 0, 0
		if !reflect.DeepEqual(a, b) {
			t.Errorf("replayed receipt for %s differs:\n%+v\n%+v", s.req.RequestID, a, b)
		}
	}
	oc := api.ObjectiveCreate{Title: "Objective create-1", Description: "system test objective", RepoPath: repo,
		Criteria: []model.Criterion{{Text: "first criterion", Required: true, Check: model.CheckSystem}, {Text: "second criterion", Required: true, Check: model.CheckSystem}}}
	rcAgain, err := c.Report(ctx, api.Credential{}, api.ReportRequest{RequestID: "create-1", Changes: []api.Change{{Op: api.OpObjectiveCreate, Data: mustJSON(oc)}}})
	if err != nil || !rcAgain.Replayed || rcAgain.ObjectiveID != createRc.ObjectiveID {
		t.Errorf("objective.create replay after restart: %+v %v", rcAgain, err)
	}
	_, err = c.Report(ctx, api.Credential{}, critReq("k9-add", "different content"))
	expectCode(t, err, api.CodeRequestIDReuse)
	if n := len(snapshot(t, c, obj).Records); n != len(snapAfter.Records) {
		t.Errorf("replays created records: %d -> %d", len(snapAfter.Records), n)
	}

	// New work continues the sequence; no seq is ever reused.
	rc2, err := addCriterion(c, obj, "after-restart", "written after the crash")
	if err != nil {
		t.Fatal(err)
	}
	if rc2.FirstSeq <= newEv[len(newEv)-1].Seq {
		t.Errorf("new report starts at seq %d, after restart log ended at %d", rc2.FirstSeq, newEv[len(newEv)-1].Seq)
	}
	seen := map[int64]bool{}
	var prev int64
	for _, e := range allEvents(t, c, "") {
		if seen[e.Seq] || e.Seq <= prev {
			t.Fatalf("event seq %d duplicated or out of order (previous %d)", e.Seq, prev)
		}
		seen[e.Seq], prev = true, e.Seq
	}
	if err := checkSnapshotMatchesEvents(snapshot(t, c, obj), allEvents(t, c, obj)); err != nil {
		t.Error(err)
	}
}

func TestKill9DuringWritesIsAtomicAndRetriesAreSafe(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	repo := newRepo(t)
	obj, _ := createObjective(t, d.C(), repo, "", "seed")

	const writers = 6
	type attempt struct {
		rid   string
		acked *api.Receipt
	}
	var mu sync.Mutex
	var attempts []attempt
	text := func(rid string) string { return "storm " + rid }
	var wg sync.WaitGroup
	started := make(chan struct{}, writers)
	for w := 0; w < writers; w++ {
		wg.Add(1)
		cl := d.dial()
		go func(w int) {
			defer wg.Done()
			started <- struct{}{}
			for i := 0; ; i++ {
				rid := fmt.Sprintf("storm-%d-%d", w, i)
				mu.Lock()
				attempts = append(attempts, attempt{rid: rid})
				idx := len(attempts) - 1
				mu.Unlock()
				rc, err := addCriterion(cl, obj, rid, text(rid))
				if err != nil {
					return // the daemon went away mid-request: outcome unknown
				}
				mu.Lock()
				attempts[idx].acked = rc
				mu.Unlock()
			}
		}(w)
	}
	for i := 0; i < writers; i++ {
		<-started
	}
	waitFor(t, 20*time.Second, "some acknowledged writes", func() bool {
		mu.Lock()
		defer mu.Unlock()
		n := 0
		for _, a := range attempts {
			if a.acked != nil {
				n++
			}
		}
		return n >= 40
	})
	d.kill9()
	wg.Wait()
	d.restart("--no-scheduler")
	c := d.C()

	if err := checkSnapshotMatchesEvents(snapshot(t, c, obj), allEvents(t, c, obj)); err != nil {
		t.Fatalf("after crash: %v", err)
	}
	acked, unknown := 0, 0
	for _, a := range attempts {
		rc, err := addCriterion(c, obj, a.rid, text(a.rid))
		if err != nil {
			t.Fatalf("retrying %s after restart: %v", a.rid, err)
		}
		if a.acked != nil {
			acked++
			if !rc.Replayed {
				t.Errorf("acknowledged request %s was lost by the crash (retry was applied afresh)", a.rid)
			}
			if !reflect.DeepEqual(rc.Records, a.acked.Records) || rc.FirstSeq != a.acked.FirstSeq {
				t.Errorf("receipt for %s changed across the crash: %+v vs %+v", a.rid, rc, a.acked)
			}
		} else {
			unknown++
		}
	}
	t.Logf("%d acknowledged, %d in-flight at the kill", acked, unknown)
	snap := snapshot(t, c, obj)
	n := 0
	seen := map[string]int{}
	for _, r := range recordsOfKind(snap, model.KindCriterion) {
		var cr model.Criterion
		json.Unmarshal(r.Data, &cr)
		if strings.HasPrefix(cr.Text, "storm ") {
			n++
			seen[cr.Text]++
		}
	}
	if n != len(attempts) {
		t.Errorf("%d storm criteria, want exactly one per request id (%d)", n, len(attempts))
	}
	for txt, k := range seen {
		if k != 1 {
			t.Errorf("%q exists %d times", txt, k)
		}
	}
	if err := checkSnapshotMatchesEvents(snap, allEvents(t, c, obj)); err != nil {
		t.Error(err)
	}
}

func TestSIGTERMThenRestartKeepsData(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	repo := newRepo(t)
	obj, _ := createObjective(t, d.C(), repo, "", "seed")
	for i := 0; i < 5; i++ {
		if _, err := addCriterion(d.C(), obj, fmt.Sprint("t-", i), fmt.Sprint("crit ", i)); err != nil {
			t.Fatal(err)
		}
	}
	before := snapshot(t, d.C(), obj)
	t0 := time.Now()
	st, ok := d.term(15 * time.Second)
	if !ok || !st.Success() {
		t.Fatalf("SIGTERM: exited=%v state=%v\n%s", ok, st, d.log())
	}
	t.Logf("graceful stop took %v", time.Since(t0))
	d.restart("--no-scheduler")
	after := snapshot(t, d.C(), obj)
	if !reflect.DeepEqual(before.Records, after.Records) {
		t.Error("records changed across graceful restart")
	}
	if _, err := addCriterion(d.C(), obj, "t-0", "crit 0"); err != nil {
		t.Errorf("replay after graceful restart: %v", err)
	}
}

// ---------------------------------------------------------------- restart with work in flight

// inflightFixture starts accordd with the fake workers configured and an
// objective whose worker of the given kind is told to hang.
type inflightFixture struct {
	t    *testing.T
	home string
	fe   *fakeEnv
	d    *daemon
	repo string
	obj  string
}

func newInflight(t *testing.T, hangKind string) *inflightFixture {
	t.Helper()
	home := newHome(t)
	fe := writeFakeWorkerConfig(t, home)
	fe.setControl(t, map[string]any{"hang_kinds": []string{hangKind}})
	d := startDaemon(t, home)
	repo := newRepo(t)
	obj, _ := createObjective(t, d.C(), repo, "", "the thing works")
	f := &inflightFixture{t: t, home: home, fe: fe, d: d, repo: repo, obj: obj}
	waitFor(t, 30*time.Second, "a "+hangKind+" attempt running inside the hung worker", func() bool {
		return f.runningAttempt(hangKind) != nil && fe.hungPID(hangKind) > 0
	})
	return f
}

func (f *inflightFixture) activity() *api.Activity {
	act, err := f.d.C().Activity(ctx, api.Credential{}, f.obj)
	if err != nil {
		f.t.Fatalf("activity: %v", err)
	}
	return act
}

func (f *inflightFixture) job(id string) model.Job {
	for _, j := range f.activity().Jobs {
		if j.ID == id {
			return j
		}
	}
	f.t.Fatalf("job %s not found", id)
	return model.Job{}
}

func (f *inflightFixture) runningAttempt(kind string) *model.Attempt {
	act, err := f.d.C().Activity(ctx, api.Credential{}, f.obj)
	if err != nil {
		return nil
	}
	for _, a := range act.Attempts {
		if a.State != model.AttemptRunning {
			continue
		}
		for _, j := range act.Jobs {
			if j.ID == a.JobID && string(j.Kind) == kind {
				a := a
				return &a
			}
		}
	}
	return nil
}

// crash SIGKILLs accordd and the hung worker, then lets the worker succeed.
func (f *inflightFixture) crash(kind string) {
	f.t.Helper()
	pid := f.fe.hungPID(kind)
	f.d.kill9()
	killProcess(pid)
	waitFor(f.t, 10*time.Second, "the hung worker to die", func() bool { return !processAlive(pid) })
	os.Remove(filepath.Join(f.fe.dir, "hung-"+kind+".pid"))
	f.fe.setControl(f.t, map[string]any{})
}

func eventsOfType(es []model.Event, typ string) []model.Event {
	var out []model.Event
	for _, e := range es {
		if e.Type == typ {
			out = append(out, e)
		}
	}
	return out
}

func payloadOf(t testing.TB, e model.Event) map[string]any {
	t.Helper()
	var m map[string]any
	if err := json.Unmarshal(e.Payload, &m); err != nil {
		t.Fatalf("payload of %s: %v", e.Type, err)
	}
	return m
}

// checkNoDuplicateRecords asserts the event log never creates the same record
// twice and never accepts the same request ID twice.
func checkNoDuplicateRecords(t testing.TB, events []model.Event) {
	t.Helper()
	created := map[string]bool{}
	accepted := map[string]bool{}
	for _, e := range events {
		switch e.Type {
		case model.EvRecordCreated:
			if created[e.RecordID] {
				t.Errorf("record %s created twice", e.RecordID)
			}
			created[e.RecordID] = true
		case model.EvReportAccepted:
			if accepted[e.RequestID] {
				t.Errorf("request %s accepted twice (seq %d)", e.RequestID, e.Seq)
			}
			accepted[e.RequestID] = true
		}
	}
}

func TestRestartWithWorkerHungMidAttempt(t *testing.T) {
	f := newInflight(t, "research")
	c := f.d.C()
	att := *f.runningAttempt("research")
	st := status(t, c)
	if !st.SchedulerOn || st.RunningJobs != 1 {
		t.Errorf("status while a worker is hung: %+v", st)
	}
	if recs := recordsOfKind(snapshot(t, c, f.obj), model.KindBrief); len(recs) != 0 {
		t.Fatalf("a brief exists before any worker finished: %+v", recs)
	}

	// A real assignment with the wrong token is still unauthorized.
	var asgID string
	for _, a := range f.activity().Assignments {
		asgID = a.ID
	}
	if asgID == "" {
		t.Fatal("no assignment while a worker runs")
	}
	for _, tok := range []string{"", "wrong-token", att.RequestID} {
		_, err := c.Snapshot(ctx, api.Credential{AssignmentID: asgID, Token: tok}, api.SnapshotRequest{ObjectiveID: f.obj})
		ae := expectCode(t, err, api.CodeUnauthorized)
		if strings.Contains(ae.Message, "token_hash") {
			t.Errorf("error leaks token material: %s", ae.Message)
		}
	}
	_, err := c.Report(ctx, api.Credential{AssignmentID: asgID, Token: "guess"}, api.ReportRequest{
		RequestID: "forged", ObjectiveID: f.obj,
		Changes: []api.Change{{Op: api.OpBriefPut, Data: mustJSON(model.Brief{Summary: "forged", Body: "x", Sources: []model.Source{}})}}})
	expectCode(t, err, api.CodeUnauthorized)

	f.crash("research")
	f.d.restart()
	c = f.d.C()

	waitFor(t, 30*time.Second, "the brief to be recorded after recovery", func() bool {
		return len(recordsOfKind(snapshot(t, c, f.obj), model.KindBrief)) > 0
	})
	waitObjectiveCompleted(t, c, f.obj, 90*time.Second)

	events := allEvents(t, c, f.obj)
	checkNoDuplicateRecords(t, events)
	var unc, rec *model.Event
	for _, e := range events {
		e := e
		p := map[string]any{}
		json.Unmarshal(e.Payload, &p)
		if p["attempt_id"] == att.ID {
			switch e.Type {
			case model.EvAttemptUncertain:
				unc = &e
			case model.EvAttemptReconciled:
				rec = &e
			}
		}
	}
	if unc == nil || rec == nil {
		t.Fatalf("attempt %s: uncertain=%v reconciled=%v events", att.ID, unc != nil, rec != nil)
	}
	if unc.Seq >= rec.Seq {
		t.Errorf("reconciled (seq %d) before uncertain (seq %d)", rec.Seq, unc.Seq)
	}
	if p := payloadOf(t, *rec); p["decision"] != "abandoned" {
		t.Errorf("reconcile decision %v, want abandoned (no receipt, nothing durable): %v", p["decision"], p)
	}
	if n := len(eventsOfType(events, model.EvAttemptUncertain)); n != 1 {
		t.Errorf("%d attempt.uncertain events, want 1", n)
	}

	act := f.activity()
	var attempts []model.Attempt
	for _, a := range act.Attempts {
		if a.JobID == att.JobID {
			attempts = append(attempts, a)
		}
	}
	if len(attempts) != 2 {
		t.Fatalf("research job has %d attempts: %+v", len(attempts), attempts)
	}
	first, second := attempts[0], attempts[1]
	if first.N > second.N {
		first, second = second, first
	}
	if first.ID != att.ID || first.State != model.AttemptAbandoned || second.State != model.AttemptSucceeded {
		t.Errorf("attempt states: %s=%s, %s=%s; want abandoned then succeeded", first.ID, first.State, second.ID, second.State)
	}
	if first.RequestID == second.RequestID {
		t.Errorf("both attempts share request id %s", first.RequestID)
	}
	if first.SessionID != second.SessionID {
		t.Errorf("retry did not reuse the session: %s vs %s", first.SessionID, second.SessionID)
	}
	if j := f.job(att.JobID); j.State != model.JobSucceeded || j.Attempts != 2 {
		t.Errorf("research job: state=%s attempts=%d", j.State, j.Attempts)
	}

	// Exactly one brief, written by the second attempt's request.
	snap := snapshot(t, c, f.obj)
	briefs := recordsOfKind(snap, model.KindBrief)
	if len(briefs) != 1 || briefs[0].Rev != 1 {
		t.Fatalf("briefs after recovery: %+v", briefs)
	}
	h, _ := c.GetRecord(ctx, api.Credential{}, api.GetRecordRequest{ID: briefs[0].ID, History: true})
	if len(h.Revisions) != 1 || h.Revisions[0].RequestID != second.RequestID {
		t.Errorf("brief history %+v, want one revision from request %s", h.Revisions, second.RequestID)
	}
	runs := f.fe.runs(t)
	var research []workerRun
	for _, r := range runs {
		if r.Kind == "research" {
			research = append(research, r)
		}
	}
	if len(research) != 2 {
		t.Fatalf("research worker ran %d times, want 2 (the hung one and one retry)", len(research))
	}
	if research[0].Session != research[1].Session || !research[1].Resume {
		t.Errorf("the retry should resume the interrupted session: first=%+v retry=%+v", research[0], research[1])
	}
	// The whole loop still produced exactly one of everything.
	for _, k := range []model.Kind{model.KindBrief, model.KindPlan, model.KindCandidate} {
		if n := len(recordsOfKind(snap, k)); n != 1 {
			t.Errorf("%d %s records, want 1", n, k)
		}
	}
	for _, j := range snap.Jobs {
		if j.State != model.JobSucceeded {
			t.Errorf("job %s (%s) ended %s: %s", j.ID, j.Kind, j.State, j.Error)
		}
	}
}

func TestRestartDoesNotRerunSucceededJobs(t *testing.T) {
	f := newInflight(t, "design")
	c := f.d.C()
	researchJob := ""
	for _, j := range f.activity().Jobs {
		if j.Kind == model.JobResearch {
			researchJob = j.ID
			if j.State != model.JobSucceeded || j.Attempts != 1 {
				t.Fatalf("research job before the crash: %+v", j)
			}
		}
	}
	briefs := recordsOfKind(snapshot(t, c, f.obj), model.KindBrief)
	if researchJob == "" || len(briefs) != 1 {
		t.Fatalf("expected a finished research job and one brief before the crash (job %q, %d briefs)", researchJob, len(briefs))
	}
	hist0, _ := c.GetRecord(ctx, api.Credential{}, api.GetRecordRequest{ID: briefs[0].ID, History: true})

	f.crash("design")
	f.d.restart()
	c = f.d.C()
	waitObjectiveCompleted(t, c, f.obj, 90*time.Second)

	if n := f.fe.runsOf(t, "research"); n != 1 {
		t.Errorf("research worker ran %d times; the succeeded job was re-run after the restart", n)
	}
	if j := f.job(researchJob); j.State != model.JobSucceeded || j.Attempts != 1 {
		t.Errorf("research job after restart: %+v", j)
	}
	events := allEvents(t, c, f.obj)
	checkNoDuplicateRecords(t, events)
	starts := 0
	for _, e := range eventsOfType(events, model.EvJobStarted) {
		if payloadOf(t, e)["job_id"] == researchJob {
			starts++
		}
	}
	if starts != 1 {
		t.Errorf("research job started %d times", starts)
	}
	hist1, _ := c.GetRecord(ctx, api.Credential{}, api.GetRecordRequest{ID: briefs[0].ID, History: true})
	if !reflect.DeepEqual(hist0, hist1) {
		t.Errorf("the brief changed across the restart: %+v -> %+v", hist0.Revisions, hist1.Revisions)
	}
	// Only the interrupted design attempt was reconciled.
	rec := eventsOfType(events, model.EvAttemptReconciled)
	if len(rec) != 1 {
		t.Errorf("%d attempt.reconciled events, want 1", len(rec))
	}
	if n := f.fe.runsOf(t, "design"); n != 2 {
		t.Errorf("design ran %d times, want 2", n)
	}
}

func TestSIGTERMWithWorkerInFlightLeavesNoStrayWorker(t *testing.T) {
	f := newInflight(t, "research")
	pid := f.fe.hungPID("research")
	att := *f.runningAttempt("research")
	t0 := time.Now()
	st, ok := f.d.term(25 * time.Second)
	if !ok {
		t.Fatalf("accordd did not stop on SIGTERM with a worker in flight:\n%s", f.d.log())
	}
	t.Logf("stop with a worker in flight took %v (exit %v)", time.Since(t0), st)
	if !st.Success() {
		t.Errorf("exit status %v", st)
	}
	waitFor(t, 10*time.Second, "the hung worker to be stopped with the daemon", func() bool { return !processAlive(pid) })
	if !strings.Contains(f.d.log(), "left running for recovery") {
		t.Errorf("log does not mention the attempt being left for recovery:\n%s", f.d.log())
	}
	os.Remove(filepath.Join(f.fe.dir, "hung-research.pid"))
	f.fe.setControl(t, map[string]any{})
	f.d.restart()
	waitObjectiveCompleted(t, f.d.C(), f.obj, 90*time.Second)
	events := allEvents(t, f.d.C(), f.obj)
	checkNoDuplicateRecords(t, events)
	found := false
	for _, e := range eventsOfType(events, model.EvAttemptReconciled) {
		if payloadOf(t, e)["attempt_id"] == att.ID {
			found = true
		}
	}
	if !found {
		t.Error("the attempt interrupted by SIGTERM was never reconciled")
	}
	if n := len(recordsOfKind(snapshot(t, f.d.C(), f.obj), model.KindBrief)); n != 1 {
		t.Errorf("%d briefs", n)
	}
}

// ---------------------------------------------------------------- backup

func copyDir(t *testing.T, src, dst string) {
	t.Helper()
	if out, err := exec.Command("cp", "-a", src, dst).CombinedOutput(); err != nil {
		t.Fatalf("cp -a %s %s: %v\n%s", src, dst, err, out)
	}
}

func countFiles(dir string) int {
	n := 0
	filepath.Walk(dir, func(p string, info os.FileInfo, err error) error {
		if err == nil && info.Mode().IsRegular() {
			n++
		}
		return nil
	})
	return n
}

func TestBackupHoldsDatabaseAndArtifactsTogether(t *testing.T) {
	home := newHome(t)
	writeFakeWorkerConfig(t, home)
	d := startDaemon(t, home)
	c := d.C()
	repo := newRepo(t)
	obj, _ := createObjective(t, c, repo, "", "works end to end")
	waitObjectiveCompleted(t, c, obj, 90*time.Second)
	note, err := c.PutArtifact(ctx, api.Credential{}, api.PutArtifactRequest{Name: "note.txt", MediaType: "text/plain", Content: []byte("hello from before the backup\n")})
	if err != nil {
		t.Fatal(err)
	}

	bk := filepath.Join(shortTemp(t), "backup")
	r := runCLI(t, d.home, "backup", bk)
	if r.Code != 0 {
		t.Fatalf("backup: %+v", r)
	}
	var res api.BackupResult
	r.json(t, &res)
	if res.Dir != bk {
		t.Errorf("backup dir %q, want %q", res.Dir, bk)
	}
	st, err := os.Stat(filepath.Join(bk, "accord.sqlite3"))
	if err != nil || st.Size() != res.DBBytes || st.Size() == 0 {
		t.Fatalf("backup database: %v size=%v result=%+v", err, st, res)
	}
	if n := countFiles(filepath.Join(bk, "artifacts")); n != res.Artifacts || n == 0 {
		t.Errorf("backup has %d artifact files, result says %d", n, res.Artifacts)
	}
	// A backup never goes into a directory that already has content.
	if r := runCLI(t, d.home, "backup", bk); r.Code == 0 {
		t.Errorf("second backup into a non-empty directory succeeded")
	}
	// Every artifact the live workspace references is in the backup.
	refs := map[string]bool{note.SHA256: true}
	act, _ := c.Activity(ctx, api.Credential{}, obj)
	for _, a := range act.Attempts {
		if a.Log != nil {
			refs[a.Log.SHA256] = true
		}
	}
	for sha := range refs {
		if _, err := os.Stat(filepath.Join(bk, "artifacts", sha[:2], sha)); err != nil {
			t.Errorf("artifact %s referenced by the workspace is not in the backup: %v", sha, err)
		}
	}

	// Restore: a copy of the backup is a complete workspace.
	restored := filepath.Join(shortTemp(t), "restored")
	copyDir(t, bk, restored)
	d2 := startDaemon(t, restored, "--no-scheduler")
	c2 := d2.C()
	objs1, _ := c.ListObjectives(ctx, api.Credential{})
	objs2, _ := c2.ListObjectives(ctx, api.Credential{})
	if !reflect.DeepEqual(objs1, objs2) || len(objs2) != 1 {
		t.Fatalf("restored objectives differ:\n%+v\n%+v", objs1, objs2)
	}
	s1, s2 := snapshot(t, c, obj), snapshot(t, c2, obj)
	if !reflect.DeepEqual(s1.Records, s2.Records) || !reflect.DeepEqual(s1.Jobs, s2.Jobs) || !reflect.DeepEqual(s1.Assignments, s2.Assignments) {
		t.Errorf("restored snapshot differs from the original")
	}
	if !reflect.DeepEqual(allEvents(t, c, obj), allEvents(t, c2, obj)) {
		t.Errorf("restored event log differs")
	}
	for sha := range refs {
		b1, err1 := c.GetArtifact(ctx, api.Credential{}, sha)
		b2, err2 := c2.GetArtifact(ctx, api.Credential{}, sha)
		if err1 != nil || err2 != nil || !bytes.Equal(b1, b2) {
			t.Errorf("artifact %s: original %v / restored %v", sha, err1, err2)
		}
	}
	for _, v := range []string{api.ViewOverview, api.ViewWork, api.ViewAcceptance} {
		v1, _ := c.View(ctx, api.Credential{}, api.ViewRequest{ObjectiveID: obj, View: v})
		v2, err := c2.View(ctx, api.Credential{}, api.ViewRequest{ObjectiveID: obj, View: v})
		if err != nil || !jsonEqualIgnoring(v1, v2, "cursor") {
			t.Errorf("view %s differs after restore (%v)", v, err)
		}
	}
	// The restored workspace is writable and independent.
	if _, err := addCriterion(c2, obj, "post-restore", "added after restoring"); err != nil {
		t.Errorf("write to the restored workspace: %v", err)
	}
	if n1, n2 := len(snapshot(t, c, obj).Records), len(snapshot(t, c2, obj).Records); n2 != n1+1 {
		t.Errorf("records: original %d, restored+1 %d", n1, n2)
	}
}

// jsonEqualIgnoring compares two JSON objects ignoring the named top-level
// keys (views carry the global event cursor, which a restore advances by the
// new service.started event).
func jsonEqualIgnoring(a, b json.RawMessage, keys ...string) bool {
	var x, y map[string]any
	if json.Unmarshal(a, &x) != nil || json.Unmarshal(b, &y) != nil {
		return false
	}
	for _, k := range keys {
		delete(x, k)
		delete(y, k)
	}
	return reflect.DeepEqual(x, y)
}

func TestBackupDuringWritesIsConsistent(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	repo := newRepo(t)
	obj, _ := createObjective(t, d.C(), repo, "", "seed")
	stop := make(chan struct{})
	var wg sync.WaitGroup
	for w := 0; w < 4; w++ {
		wg.Add(1)
		cl := d.dial()
		go func(w int) {
			defer wg.Done()
			for i := 0; ; i++ {
				select {
				case <-stop:
					return
				default:
				}
				rid := fmt.Sprintf("bk-%d-%d", w, i)
				rc, err := addCriterion(cl, obj, rid, rid)
				if err != nil {
					t.Errorf("write: %v", err)
					return
				}
				updateCriterion(cl, obj, rc.Records[0].ID, rid+"-u", rid+" edited", rc.Records[0].Rev)
			}
		}(w)
	}
	waitFor(t, 20*time.Second, "writes to start", func() bool { return status(t, d.C()).LastEventSeq > 30 })
	var dirs []string
	for i := 0; i < 3; i++ {
		bk := filepath.Join(shortTemp(t), "bk")
		if r := runCLI(t, d.home, "backup", bk); r.Code != 0 {
			t.Fatalf("backup %d: %+v", i, r)
		}
		dirs = append(dirs, bk)
		time.Sleep(50 * time.Millisecond)
	}
	close(stop)
	wg.Wait()
	for i, bk := range dirs {
		d2 := startDaemon(t, bk, "--no-scheduler")
		c2 := d2.C()
		events := allEvents(t, c2, obj)
		snap := snapshot(t, c2, obj)
		if err := checkSnapshotMatchesEvents(snap, events); err != nil {
			t.Errorf("backup %d is internally inconsistent: %v", i, err)
		}
		// Each criterion's second revision never appears without its first.
		for _, r := range recordsOfKind(snap, model.KindCriterion) {
			h, err := c2.GetRecord(ctx, api.Credential{}, api.GetRecordRequest{ID: r.ID, History: true})
			if err != nil || len(h.Revisions) != r.Rev {
				t.Errorf("backup %d record %s: rev %d with %d revisions (%v)", i, r.ID, r.Rev, len(h.Revisions), err)
			}
		}
		d2.stop()
	}
}
