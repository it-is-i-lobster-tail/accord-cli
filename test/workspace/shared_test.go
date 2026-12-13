package workspace

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/rpc"
)

// Milestone 2, "shared workspace": the guarantees several independent clients
// (apps, CLI, agents) rely on when they share one accordd.

// ---------------------------------------------------------------- consistent snapshots

func TestSnapshotsAreConsistentUnderConcurrentWrites(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	repo := newRepo(t)
	objA, _ := createObjective(t, d.C(), repo, "", "criterion zero")
	objB, _ := createObjective(t, d.C(), repo, "", "noise objective")

	const writers, perWriter, readers = 6, 20, 3
	var snapMu sync.Mutex
	var snaps []*api.Snapshot
	stop := make(chan struct{})
	var wgR, wgW sync.WaitGroup
	for r := 0; r < readers; r++ {
		wgR.Add(1)
		cl := d.dial()
		go func() {
			defer wgR.Done()
			for {
				select {
				case <-stop:
					return
				default:
				}
				s, err := cl.Snapshot(ctx, api.Credential{}, api.SnapshotRequest{ObjectiveID: objA})
				if err != nil {
					t.Errorf("snapshot: %v", err)
					return
				}
				snapMu.Lock()
				if len(snaps) < 600 {
					snaps = append(snaps, s)
				}
				snapMu.Unlock()
			}
		}()
	}
	for w := 0; w < writers; w++ {
		wgW.Add(1)
		cl := d.dial()
		go func(w int) {
			defer wgW.Done()
			for i := 0; i < perWriter; i++ {
				rid := fmt.Sprintf("w%d-%d", w, i)
				rc, err := addCriterion(cl, objA, rid+"-add", "criterion "+rid)
				if err != nil {
					t.Errorf("add %s: %v", rid, err)
					return
				}
				ref := rc.Records[0]
				if _, err := updateCriterion(cl, objA, ref.ID, rid+"-upd", "criterion "+rid+" (edited)", ref.Rev); err != nil {
					t.Errorf("update %s: %v", rid, err)
					return
				}
				if i%3 == 0 {
					if _, err := openFinding(cl, objA, rid+"-find", "finding "+rid); err != nil {
						t.Errorf("finding %s: %v", rid, err)
						return
					}
				}
				if _, err := addCriterion(cl, objB, rid+"-noise", "noise "+rid); err != nil {
					t.Errorf("noise %s: %v", rid, err)
					return
				}
			}
		}(w)
	}
	wgW.Wait()
	close(stop)
	wgR.Wait()
	if t.Failed() {
		return
	}

	events := allEvents(t, d.C(), objA)
	cursors := map[int64]bool{}
	for i, s := range snaps {
		cursors[s.Cursor] = true
		if err := checkSnapshotMatchesEvents(s, events); err != nil {
			t.Fatalf("snapshot #%d torn: %v", i, err)
		}
	}
	t.Logf("%d snapshots checked, %d distinct cursors", len(snaps), len(cursors))
	if len(cursors) < 5 {
		t.Errorf("only %d distinct snapshot cursors observed; the test did not overlap reads with writes", len(cursors))
	}
	final := snapshot(t, d.C(), objA)
	if err := checkSnapshotMatchesEvents(final, events); err != nil {
		t.Fatalf("final snapshot: %v", err)
	}
	crits := recordsOfKind(final, model.KindCriterion)
	if want := 1 + writers*perWriter; len(crits) != want {
		t.Errorf("criteria: got %d want %d", len(crits), want)
	}
	for _, c := range crits {
		var cr model.Criterion
		json.Unmarshal(c.Data, &cr)
		if strings.HasPrefix(cr.Text, "criterion w") && c.Rev != 2 {
			t.Errorf("criterion %q at rev %d, want 2", cr.Text, c.Rev)
		}
	}
}

// ---------------------------------------------------------------- independent cursors

func TestIndependentCursorsAndReadOnlyReads(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	c := d.C()
	repo := newRepo(t)
	objA, _ := createObjective(t, c, repo, "", "A zero")
	objB, _ := createObjective(t, c, repo, "", "B zero")
	for i := 0; i < 11; i++ {
		if _, err := addCriterion(c, objA, fmt.Sprintf("a-%d", i), fmt.Sprintf("A criterion %d", i)); err != nil {
			t.Fatal(err)
		}
	}
	for i := 0; i < 6; i++ {
		if _, err := addCriterion(c, objB, fmt.Sprintf("b-%d", i), fmt.Sprintf("B criterion %d", i)); err != nil {
			t.Fatal(err)
		}
	}
	user := api.Credential{}
	const claude, gpt = "app:claude", "app:chatgpt"
	ev := func(consumer, scope string, limit int) *api.EventsPage {
		t.Helper()
		pg, err := c.Events(ctx, user, api.EventsRequest{Consumer: consumer, ObjectiveID: scope, Limit: limit})
		if err != nil {
			t.Fatalf("events(%s,%s): %v", consumer, scope, err)
		}
		return pg
	}
	strictlyIncreasing := func(es []model.Event) {
		t.Helper()
		for i := 1; i < len(es); i++ {
			if es[i].Seq <= es[i-1].Seq {
				t.Fatalf("events not strictly ordered: seq %d then %d", es[i-1].Seq, es[i].Seq)
			}
		}
	}

	// A bounded first page.
	p1 := ev(claude, objA, 5)
	if len(p1.Events) != 5 || !p1.More || p1.Cursor != 0 {
		t.Fatalf("page1: %d events more=%v cursor=%d", len(p1.Events), p1.More, p1.Cursor)
	}
	if p1.NextSeq != p1.Events[4].Seq {
		t.Errorf("next_seq %d != last event seq %d", p1.NextSeq, p1.Events[4].Seq)
	}
	strictlyIncreasing(p1.Events)
	for _, e := range p1.Events {
		if e.ObjectiveID != objA {
			t.Fatalf("scoped consumer saw event of objective %q: %+v", e.ObjectiveID, e)
		}
	}
	// Reading never moves the cursor: the same page comes back.
	p1b := ev(claude, objA, 5)
	if !reflect.DeepEqual(p1.Events, p1b.Events) || p1b.Cursor != 0 {
		t.Fatalf("re-reading without ack changed the result (cursor %d)", p1b.Cursor)
	}

	// A different consumer has its own position and scope.
	g1 := ev(gpt, objB, 4)
	if g1.Cursor != 0 || len(g1.Events) != 4 || !g1.More {
		t.Fatalf("chatgpt page: cursor=%d n=%d more=%v", g1.Cursor, len(g1.Events), g1.More)
	}
	for _, e := range g1.Events {
		if e.ObjectiveID != objB {
			t.Fatalf("chatgpt saw an event of %q", e.ObjectiveID)
		}
	}

	// Ack moves only that consumer.
	r, err := c.Ack(ctx, user, api.AckRequest{Consumer: claude, ObjectiveID: objA, Seq: p1.NextSeq})
	if err != nil || r.Cursor != p1.NextSeq {
		t.Fatalf("ack: %v %+v", err, r)
	}
	if g := ev(gpt, objB, 4); g.Cursor != 0 || !reflect.DeepEqual(g.Events, g1.Events) {
		t.Fatalf("acking app:claude moved app:chatgpt (cursor %d)", g.Cursor)
	}
	p2 := ev(claude, objA, 5)
	if p2.Cursor != p1.NextSeq || p2.Events[0].Seq <= p1.NextSeq {
		t.Fatalf("page 2 should start after seq %d: cursor=%d first=%d", p1.NextSeq, p2.Cursor, p2.Events[0].Seq)
	}

	// Acks never go backwards.
	r, err = c.Ack(ctx, user, api.AckRequest{Consumer: claude, ObjectiveID: objA, Seq: 1})
	if err != nil || r.Cursor != p1.NextSeq {
		t.Fatalf("backwards ack changed the cursor: %v %+v", err, r)
	}
	// ... nor past the newest event.
	st := status(t, c)
	r, err = c.Ack(ctx, user, api.AckRequest{Consumer: "app:overshoot", Seq: 1 << 40})
	if err != nil || r.Cursor != st.LastEventSeq {
		t.Fatalf("overshooting ack: cursor %v err %v, want clamp to %d", r, err, st.LastEventSeq)
	}

	// The objective scope is fixed when the cursor is created.
	_, err = c.Events(ctx, user, api.EventsRequest{Consumer: claude, ObjectiveID: objB})
	expectCode(t, err, api.CodeInvalid)
	_, err = c.Events(ctx, user, api.EventsRequest{Consumer: claude})
	expectCode(t, err, api.CodeInvalid)
	_, err = c.Ack(ctx, user, api.AckRequest{Consumer: claude, ObjectiveID: objB, Seq: 3})
	expectCode(t, err, api.CodeInvalid)
	_, err = c.Events(ctx, user, api.EventsRequest{Consumer: "app:ghost", ObjectiveID: "obj_doesnotexist"})
	expectCode(t, err, api.CodeNotFound)
	_, err = c.Events(ctx, user, api.EventsRequest{})
	expectCode(t, err, api.CodeInvalid)

	// Page claude to the end acking each page: no gaps, no duplicates.
	var got []int64
	for _, e := range p1.Events {
		got = append(got, e.Seq)
	}
	for pages := 0; ; pages++ {
		if pages > 100 {
			t.Fatal("paging does not terminate")
		}
		pg := ev(claude, objA, 5)
		if len(pg.Events) == 0 {
			if pg.More {
				t.Fatal("empty page claims more")
			}
			break
		}
		if len(pg.Events) > 5 {
			t.Fatalf("limit ignored: %d events", len(pg.Events))
		}
		strictlyIncreasing(pg.Events)
		for _, e := range pg.Events {
			got = append(got, e.Seq)
		}
		ar, err := c.Ack(ctx, user, api.AckRequest{Consumer: claude, ObjectiveID: objA, Seq: pg.NextSeq})
		if err != nil || ar.Cursor != pg.NextSeq {
			t.Fatalf("ack page: %v %+v", err, ar)
		}
		if !pg.More {
			break
		}
	}
	var want []int64
	for _, e := range allEvents(t, c, objA) {
		want = append(want, e.Seq)
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("paged sequence differs from the full log:\n got %v\nwant %v", got, want)
	}
	// chatgpt is still at 0, with its own objective's events only.
	if g := ev(gpt, objB, 500); g.Cursor != 0 || len(g.Events) < 7 {
		t.Fatalf("chatgpt cursor moved or lost events: cursor=%d n=%d", g.Cursor, len(g.Events))
	}

	// Service-wide events (service.started) are for unscoped consumers only.
	all := ev("app:all", "", 500)
	sawStart := false
	for _, e := range all.Events {
		if e.Type == model.EvServiceStarted {
			sawStart = true
		}
	}
	if !sawStart {
		t.Error("unscoped consumer did not see service.started")
	}
	for _, e := range allEvents(t, c, objA) {
		if e.Type == model.EvServiceStarted || e.ObjectiveID != objA {
			t.Errorf("objective-scoped log contains foreign event %+v", e)
		}
	}
	// An explicit After is a peek that leaves the cursor alone.
	after := int64(0)
	pk, err := c.Events(ctx, user, api.EventsRequest{Consumer: gpt, ObjectiveID: objB, After: &after, Limit: 2})
	if err != nil || pk.Cursor != 0 || len(pk.Events) != 2 {
		t.Fatalf("peek: %v %+v", err, pk)
	}

	// Reading never schedules work or appends events.
	before := status(t, c)
	actBefore, _ := c.Activity(ctx, user, objA)
	for i := 0; i < 3; i++ {
		ev(claude, objA, 10)
		ev(gpt, objB, 10)
		snapshot(t, c, objA)
		for _, v := range []string{api.ViewOverview, api.ViewDesign, api.ViewDecisions, api.ViewWork, api.ViewFindings, api.ViewAcceptance} {
			if _, err := c.View(ctx, user, api.ViewRequest{ObjectiveID: objA, View: v}); err != nil {
				t.Fatalf("view %s: %v", v, err)
			}
		}
		if _, err := c.GetRecord(ctx, user, api.GetRecordRequest{ID: objA, History: true}); err != nil {
			t.Fatal(err)
		}
		if _, err := c.ListObjectives(ctx, user); err != nil {
			t.Fatal(err)
		}
		if _, err := c.Activity(ctx, user, objA); err != nil {
			t.Fatal(err)
		}
		runCLI(t, d.home, "board", objA, "acceptance")
	}
	afterSt := status(t, c)
	actAfter, _ := c.Activity(ctx, user, objA)
	if before.LastEventSeq != afterSt.LastEventSeq || before.QueuedJobs != afterSt.QueuedJobs || before.RunningJobs != afterSt.RunningJobs {
		t.Errorf("reads changed the workspace: before %+v after %+v", before, afterSt)
	}
	if !reflect.DeepEqual(actBefore, actAfter) {
		t.Errorf("reads changed activity")
	}
}

func TestCLIEventsAckAndCursors(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	repo := newRepo(t)
	obj, _ := createObjective(t, d.C(), repo, "", "first")
	for i := 0; i < 6; i++ {
		addCriterion(d.C(), obj, fmt.Sprint("r", i), fmt.Sprint("crit ", i))
	}
	var pg1 api.EventsPage
	r := runCLI(t, d.home, "events", "--consumer", "cli:one", "--objective", obj, "--limit", "3", "--ack")
	if r.Code != 0 {
		t.Fatalf("events: %+v", r)
	}
	r.json(t, &pg1)
	if len(pg1.Events) != 3 || !pg1.More || pg1.Cursor != 0 {
		t.Fatalf("page 1: %+v", pg1)
	}
	if !strings.Contains(r.Stderr, fmt.Sprintf("acknowledged through seq %d", pg1.NextSeq)) {
		t.Errorf("stderr does not confirm the ack: %q", r.Stderr)
	}
	var pg2 api.EventsPage
	r = runCLI(t, d.home, "events", "--consumer", "cli:one", "--objective", obj, "--limit", "3")
	r.json(t, &pg2)
	if pg2.Cursor != pg1.NextSeq || pg2.Events[0].Seq <= pg1.NextSeq {
		t.Fatalf("second page does not follow the first: %+v", pg2)
	}
	// Without --ack the cursor stays put.
	var pg2b api.EventsPage
	runCLI(t, d.home, "events", "--consumer", "cli:one", "--objective", obj, "--limit", "3").json(t, &pg2b)
	if !reflect.DeepEqual(pg2, pg2b) {
		t.Errorf("repeating events without --ack changed the page")
	}
	// ack is monotonic.
	var ar api.AckResponse
	runCLI(t, d.home, "ack", "--consumer", "cli:one", "--objective", obj, "--seq", "0").json(t, &ar)
	if ar.Cursor != pg1.NextSeq {
		t.Errorf("ack 0 moved the cursor backwards to %d", ar.Cursor)
	}
	// The scope is sticky; CLI surfaces the error with a nonzero exit code.
	r = runCLI(t, d.home, "events", "--consumer", "cli:one")
	if r.Code != 1 || !strings.Contains(r.Stderr, "invalid") {
		t.Errorf("scope mismatch via CLI: code=%d stderr=%q", r.Code, r.Stderr)
	}
}

// ---------------------------------------------------------------- duplicate requests

func TestDuplicateRequestsApplyOnce(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	repo := newRepo(t)
	obj, _ := createObjective(t, d.C(), repo, "", "base")

	const clientsN = 5
	var cls []*rpc.Client
	for i := 0; i < clientsN; i++ {
		cls = append(cls, d.dial())
	}
	for round := 0; round < 8; round++ {
		rid := fmt.Sprintf("dup-%d", round)
		text := fmt.Sprintf("duplicated criterion %d", round)
		start := make(chan struct{})
		rcs := make([]*api.Receipt, clientsN)
		errs := make([]error, clientsN)
		var wg sync.WaitGroup
		for i := range cls {
			wg.Add(1)
			go func(i int) {
				defer wg.Done()
				<-start
				rcs[i], errs[i] = addCriterion(cls[i], obj, rid, text)
			}(i)
		}
		close(start)
		wg.Wait()
		replayed := 0
		for i := range cls {
			if errs[i] != nil {
				t.Fatalf("round %d client %d: %v", round, i, errs[i])
			}
			if rcs[i].Replayed {
				replayed++
			}
			a, b := *rcs[0], *rcs[i]
			a.Replayed, b.Replayed = false, false
			if !reflect.DeepEqual(a, b) {
				t.Fatalf("round %d: receipts differ:\n%+v\n%+v", round, a, b)
			}
		}
		if replayed != clientsN-1 {
			t.Fatalf("round %d: %d of %d receipts replayed, want exactly %d", round, replayed, clientsN, clientsN-1)
		}
		snap := snapshot(t, d.C(), obj)
		n := 0
		for _, r := range recordsOfKind(snap, model.KindCriterion) {
			var c model.Criterion
			json.Unmarshal(r.Data, &c)
			if c.Text == text {
				n++
				if r.Rev != 1 {
					t.Errorf("duplicate application bumped the revision to %d", r.Rev)
				}
			}
		}
		if n != 1 {
			t.Fatalf("round %d: %d criteria with text %q, want 1", round, n, text)
		}
		created := 0
		for _, e := range allEvents(t, d.C(), obj) {
			if e.RequestID == rid && e.Type == model.EvRecordCreated {
				created++
			}
		}
		if created != 1 {
			t.Fatalf("round %d: %d record.created events for the request, want 1", round, created)
		}
	}

	// Same ID, different content.
	_, err := addCriterion(d.C(), obj, "dup-0", "something else entirely")
	expectCode(t, err, api.CodeRequestIDReuse)
	// ... also when the same text goes to a different objective.
	obj2, _ := createObjective(t, d.C(), repo, "", "second")
	_, err = addCriterion(d.C(), obj2, "dup-0", "duplicated criterion 0")
	expectCode(t, err, api.CodeRequestIDReuse)

	// objective.create duplicated concurrently creates one objective.
	before, _ := d.C().ListObjectives(ctx, api.Credential{})
	start := make(chan struct{})
	ids := make([]string, 3)
	var wg sync.WaitGroup
	for i := 0; i < 3; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			<-start
			oc := api.ObjectiveCreate{Title: "dup objective", Description: "d", RepoPath: repo,
				Criteria: []model.Criterion{{Text: "c", Required: true, Check: model.CheckSystem}}}
			rc, err := cls[i].Report(ctx, api.Credential{}, api.ReportRequest{RequestID: "create-dup",
				Changes: []api.Change{{Op: api.OpObjectiveCreate, Data: mustJSON(oc)}}})
			if err != nil {
				t.Errorf("create dup: %v", err)
				return
			}
			ids[i] = rc.ObjectiveID
		}(i)
	}
	close(start)
	wg.Wait()
	after, _ := d.C().ListObjectives(ctx, api.Credential{})
	if len(after) != len(before)+1 || ids[0] == "" || ids[0] != ids[1] || ids[1] != ids[2] {
		t.Errorf("concurrent duplicate objective.create: %d -> %d objectives, ids %v", len(before), len(after), ids)
	}

	// A replay still applies the (monotonic) cursor ack. (A cursor created by
	// a report ack is unscoped, see coord's ack.)
	ackRep := func(rid string, seq int64) *api.Receipt {
		rc, err := d.C().Report(ctx, api.Credential{}, api.ReportRequest{
			RequestID: rid, ObjectiveID: obj, Consumer: "app:replayer", LastProcessedSeq: seq,
			Changes: []api.Change{{Op: api.OpCriterionAdd, Data: mustJSON(model.Criterion{Text: "ack carrier", Required: true, Check: model.CheckSystem})}},
		})
		if err != nil {
			t.Fatalf("report with ack: %v", err)
		}
		return rc
	}
	cursorOf := func() int64 {
		pg, err := d.C().Events(ctx, api.Credential{}, api.EventsRequest{Consumer: "app:replayer", Limit: 1})
		if err != nil {
			t.Fatalf("events: %v", err)
		}
		return pg.Cursor
	}
	ackRep("ack-carrier", 4)
	if c := cursorOf(); c != 4 {
		t.Fatalf("report ack: cursor %d, want 4", c)
	}
	if rc := ackRep("ack-carrier", 6); !rc.Replayed {
		t.Error("replay not flagged")
	}
	if c := cursorOf(); c != 6 {
		t.Errorf("replayed report did not apply its ack: cursor %d, want 6", c)
	}
	ackRep("ack-carrier", 2)
	if c := cursorOf(); c != 6 {
		t.Errorf("replayed report moved the cursor backwards: %d", c)
	}
}

func TestDuplicateRequestsViaCLI(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	repo := newRepo(t)
	type res struct {
		RequestID    string `json:"request_id"`
		ObjectiveID  string `json:"objective_id"`
		Receipt      api.Receipt
		ReceiptCrits []string
	}
	create := func(rid, title string) cliResult {
		return runCLI(t, d.home, "objective", "create", "--title", title, "--repo", repo, "--criterion", "it works", "--request-id", rid)
	}
	r1 := create("cli-create-1", "CLI objective")
	if r1.Code != 0 {
		t.Fatalf("create: %+v", r1)
	}
	var o1, o2 res
	r1.json(t, &o1)
	r2 := create("cli-create-1", "CLI objective")
	if r2.Code != 0 {
		t.Fatalf("replayed create: %+v", r2)
	}
	r2.json(t, &o2)
	if o1.RequestID != "cli-create-1" || o2.RequestID != "cli-create-1" || o1.Receipt.ObjectiveID != o2.Receipt.ObjectiveID {
		t.Fatalf("create replay: %+v / %+v", o1, o2)
	}
	if o1.Receipt.Replayed || !o2.Receipt.Replayed {
		t.Errorf("replayed flags: first=%v second=%v", o1.Receipt.Replayed, o2.Receipt.Replayed)
	}
	if objs, _ := d.C().ListObjectives(ctx, api.Credential{}); len(objs) != 1 {
		t.Errorf("%d objectives after a replayed create", len(objs))
	}
	if r := create("cli-create-1", "A different title"); r.Code != 1 || !strings.Contains(r.Stderr, "request_id_reuse") {
		t.Errorf("reuse via CLI: code=%d stderr=%q", r.Code, r.Stderr)
	}
	obj := o1.Receipt.ObjectiveID
	add := func(rid, text string) cliResult {
		return runCLI(t, d.home, "criterion", "add", "--objective", obj, "--text", text, "--request-id", rid)
	}
	if r := add("cli-c1", "cli dup"); r.Code != 0 {
		t.Fatalf("%+v", r)
	}
	var again res
	r := add("cli-c1", "cli dup")
	r.json(t, &again)
	if r.Code != 0 || !again.Receipt.Replayed {
		t.Errorf("replayed criterion add: %+v", r)
	}
	r = add("cli-c1", "other text")
	if r.Code != 1 || !strings.Contains(r.Stderr, "request_id_reuse") || !strings.Contains(r.Stderr, "request_id: cli-c1") {
		t.Errorf("reuse: code=%d stderr=%q", r.Code, r.Stderr)
	}
	n := map[string]int{}
	for _, rec := range recordsOfKind(snapshot(t, d.C(), obj), model.KindCriterion) {
		var c model.Criterion
		json.Unmarshal(rec.Data, &c)
		n[c.Text]++
	}
	if n["cli dup"] != 1 || n["other text"] != 0 {
		t.Errorf("criteria after CLI duplicates: %v", n)
	}
	// Without --request-id one is generated and printed; two runs are two changes.
	var g1, g2 res
	runCLI(t, d.home, "criterion", "add", "--objective", obj, "--text", "generated").json(t, &g1)
	runCLI(t, d.home, "criterion", "add", "--objective", obj, "--text", "generated").json(t, &g2)
	if g1.RequestID == "" || g1.RequestID == g2.RequestID {
		t.Errorf("generated request ids: %q %q", g1.RequestID, g2.RequestID)
	}
}

// ---------------------------------------------------------------- conflicting edits

func TestConflictingEditsExactlyOneWins(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	repo := newRepo(t)
	obj, _ := createObjective(t, d.C(), repo, "", "seed")
	rc, err := addCriterion(d.C(), obj, "c-seed", "contested")
	if err != nil {
		t.Fatal(err)
	}
	cid := rc.Records[0].ID
	a, b := d.dial(), d.dial()
	rev := 1
	var history []string
	for round := 0; round < 8; round++ {
		start := make(chan struct{})
		var wg sync.WaitGroup
		var errA, errB error
		textA, textB := fmt.Sprintf("A wins round %d", round), fmt.Sprintf("B wins round %d", round)
		wg.Add(2)
		go func() {
			defer wg.Done()
			<-start
			_, errA = updateCriterion(a, obj, cid, fmt.Sprintf("ua-%d", round), textA, rev)
		}()
		go func() {
			defer wg.Done()
			<-start
			_, errB = updateCriterion(b, obj, cid, fmt.Sprintf("ub-%d", round), textB, rev)
		}()
		close(start)
		wg.Wait()
		if (errA == nil) == (errB == nil) {
			t.Fatalf("round %d: want exactly one winner, got errA=%v errB=%v", round, errA, errB)
		}
		loser, winnerText := errA, textA
		if errA == nil {
			loser = errB
		} else {
			winnerText = textB
		}
		ae := expectCode(t, loser, api.CodeConflict)
		var det map[string]map[string]int
		if err := json.Unmarshal(ae.Details, &det); err != nil || det[cid] == nil {
			t.Fatalf("conflict details %s: %v", ae.Details, err)
		}
		if det[cid]["expected"] != rev || det[cid]["actual"] != rev+1 {
			t.Fatalf("conflict details %v, want expected=%d actual=%d", det[cid], rev, rev+1)
		}
		cur, err := d.C().GetRecord(ctx, api.Credential{}, api.GetRecordRequest{ID: cid})
		if err != nil || cur.Record.Rev != rev+1 {
			t.Fatalf("after the race: %v rev=%d", err, cur.Record.Rev)
		}
		var cr model.Criterion
		json.Unmarshal(cur.Record.Data, &cr)
		if cr.Text != winnerText {
			t.Fatalf("record holds %q, want the winner's %q", cr.Text, winnerText)
		}
		// Re-read and retry with a NEW request ID succeeds.
		retryText := fmt.Sprintf("retry after round %d", round)
		if _, err := updateCriterion(d.C(), obj, cid, fmt.Sprintf("retry-%d", round), retryText, cur.Record.Rev); err != nil {
			t.Fatalf("retry after conflict: %v", err)
		}
		rev = cur.Record.Rev + 1
		history = append(history, winnerText, retryText)
	}
	full, err := d.C().GetRecord(ctx, api.Credential{}, api.GetRecordRequest{ID: cid, History: true})
	if err != nil {
		t.Fatal(err)
	}
	if len(full.Revisions) != rev || full.Record.Rev != rev {
		t.Fatalf("history has %d revisions, record rev %d, want %d", len(full.Revisions), full.Record.Rev, rev)
	}
	reqs := map[string]bool{}
	for i, r := range full.Revisions {
		if r.Rev != i+1 {
			t.Errorf("revision %d has rev %d", i+1, r.Rev)
		}
		if reqs[r.RequestID] {
			t.Errorf("request %s produced two revisions", r.RequestID)
		}
		reqs[r.RequestID] = true
		if i > 0 {
			var cr model.Criterion
			json.Unmarshal(r.Data, &cr)
			if cr.Text != history[i-1] {
				t.Errorf("revision %d text %q, want %q (the loser's edit must never appear)", r.Rev, cr.Text, history[i-1])
			}
		}
	}

	// A stale pin in the Expected map conflicts too.
	_, err = d.C().Report(ctx, api.Credential{}, api.ReportRequest{
		RequestID: "stale-map", ObjectiveID: obj, Expected: map[string]int{cid: 1},
		Changes: []api.Change{{Op: api.OpCriterionAdd, Data: mustJSON(model.Criterion{Text: "never", Required: true, Check: model.CheckSystem})}},
	})
	ae := expectCode(t, err, api.CodeConflict)
	if !strings.Contains(string(ae.Details), cid) {
		t.Errorf("conflict details do not name %s: %s", cid, ae.Details)
	}

	// Same via the CLI: nonzero exit, details and hint on stderr, request ID retained.
	cli := runCLI(t, d.home, "criterion", "update", cid, "--text", "from cli", "--expected-rev", "1", "--request-id", "cli-stale")
	if cli.Code != 1 || !strings.Contains(cli.Stderr, "conflict") || !strings.Contains(cli.Stderr, `"expected":1`) ||
		!strings.Contains(cli.Stderr, `"actual"`) || !strings.Contains(cli.Stderr, "request_id: cli-stale") {
		t.Errorf("CLI conflict output: code=%d stderr=%q", cli.Code, cli.Stderr)
	}
	cli = runCLI(t, d.home, "criterion", "update", cid, "--text", "from cli", "--request-id", "cli-fresh")
	if cli.Code != 0 {
		t.Errorf("CLI update at the current revision failed: %+v", cli)
	}
}

func TestFailedReportLeavesNothingBehind(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	c := d.C()
	repo := newRepo(t)
	obj, _ := createObjective(t, c, repo, "", "seed")
	rc, _ := addCriterion(c, obj, "c-seed", "existing")
	cid := rc.Records[0].ID
	good := func(text string) api.Change {
		return api.Change{Op: api.OpCriterionAdd, Data: mustJSON(model.Criterion{Text: text, Required: true, Check: model.CheckSystem})}
	}
	cases := []struct {
		name string
		code string
		last api.Change
	}{
		{"invalid payload", api.CodeInvalid, api.Change{Op: api.OpCriterionAdd, Data: mustJSON(model.Criterion{Text: "  ", Required: true})}},
		{"unknown op", api.CodeInvalid, api.Change{Op: "criterion.explode"}},
		{"stale expected_rev", api.CodeConflict, api.Change{Op: api.OpCriterionUpdate, ID: cid, ExpectedRev: intp(99),
			Data: mustJSON(model.Criterion{Text: "x", Required: true, Check: model.CheckSystem})}},
		{"persona not permitted", api.CodeForbidden, api.Change{Op: api.OpBriefPut, Data: mustJSON(model.Brief{Summary: "s", Body: "b"})}},
		{"bad finding route", api.CodeInvalid, api.Change{Op: api.OpFindingOpen, Data: mustJSON(api.FindingOpen{Title: "t", Route: "nonsense", Severity: "blocking"})}},
		{"unknown record", api.CodeNotFound, api.Change{Op: api.OpCriterionUpdate, ID: "crit_nope", ExpectedRev: intp(1),
			Data: mustJSON(model.Criterion{Text: "x", Required: true, Check: model.CheckSystem})}},
	}
	for i, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			beforeSnap := snapshot(t, c, obj)
			beforeSt := status(t, c)
			rid := fmt.Sprintf("multi-%d", i)
			_, err := c.Report(ctx, api.Credential{}, api.ReportRequest{RequestID: rid, ObjectiveID: obj,
				Changes: []api.Change{good(rid + " first"), good(rid + " second"), tc.last}})
			if err == nil {
				t.Fatal("multi-change report with an invalid last change was accepted")
			}
			if code := api.CodeOf(err); code != tc.code {
				t.Logf("note: error code %q (expected %q): %v", code, tc.code, err)
			}
			afterSnap := snapshot(t, c, obj)
			afterSt := status(t, c)
			if !reflect.DeepEqual(beforeSnap.Records, afterSnap.Records) {
				t.Errorf("records changed by a failed report: %d -> %d", len(beforeSnap.Records), len(afterSnap.Records))
			}
			if beforeSt.LastEventSeq != afterSt.LastEventSeq {
				t.Errorf("events were appended by a failed report: seq %d -> %d", beforeSt.LastEventSeq, afterSt.LastEventSeq)
			}
			if !reflect.DeepEqual(beforeSnap.Jobs, afterSnap.Jobs) {
				t.Errorf("jobs changed by a failed report")
			}
			// No receipt was stored: the same request ID with different content
			// is not a "reuse" and is applied normally.
			rc, err := c.Report(ctx, api.Credential{}, api.ReportRequest{RequestID: rid, ObjectiveID: obj,
				Changes: []api.Change{good(rid + " fixed")}})
			if err != nil {
				t.Fatalf("resubmitting the request ID with corrected content: %v", err)
			}
			if rc.Replayed {
				t.Error("resubmission was treated as a replay: a receipt was left behind by the failed report")
			}
		})
	}
}

// ---------------------------------------------------------------- permissions over the wire

func TestPermissionsOverTheWire(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	c := d.C()
	repo := newRepo(t)
	obj, _ := createObjective(t, c, repo, "", "seed")

	fake := api.Credential{AssignmentID: "asg_madeup", Token: "0123456789abcdef"}
	_, err := c.Report(ctx, fake, api.ReportRequest{RequestID: "fake-1", ObjectiveID: obj,
		Changes: []api.Change{{Op: api.OpFindingOpen, Data: mustJSON(api.FindingOpen{Title: "t", Route: "code", Severity: "blocking", Criteria: []string{}})}}})
	expectCode(t, err, api.CodeUnauthorized)
	_, err = c.Snapshot(ctx, fake, api.SnapshotRequest{ObjectiveID: obj})
	expectCode(t, err, api.CodeUnauthorized)
	_, err = c.Events(ctx, fake, api.EventsRequest{Consumer: "asg_madeup", ObjectiveID: obj})
	expectCode(t, err, api.CodeUnauthorized)
	_, err = c.Ack(ctx, fake, api.AckRequest{Consumer: "asg_madeup", Seq: 1})
	expectCode(t, err, api.CodeUnauthorized)
	_, err = c.Status(ctx, fake)
	expectCode(t, err, api.CodeUnauthorized)
	_, err = c.GetArtifact(ctx, fake, strings.Repeat("0", 64))
	expectCode(t, err, api.CodeUnauthorized)
	// Backup refuses any agent identity outright (forbidden or unauthorized).
	if _, err = c.Backup(ctx, fake, filepath.Join(shortTemp(t), "bk")); api.CodeOf(err) != api.CodeForbidden && api.CodeOf(err) != api.CodeUnauthorized {
		t.Errorf("backup with a made-up identity: %v", err)
	}
	// A token with no assignment is not the user either.
	_, err = c.Snapshot(ctx, api.Credential{Token: "x"}, api.SnapshotRequest{ObjectiveID: obj})
	expectCode(t, err, api.CodeUnauthorized)
	// Nothing was written by any of the above.
	for _, e := range allEvents(t, c, obj) {
		if strings.Contains(e.Actor, "madeup") {
			t.Errorf("event authored by the made-up assignment: %+v", e)
		}
	}

	// An agent identity in the environment is honoured by the accord CLI too
	// (rpc.Dial's default credential): a bogus one must never fall back to
	// user powers.
	r := runCLIEnv(t, d.home, []string{"ACCORD_ASSIGNMENT=asg_madeup", "ACCORD_TOKEN=abc"}, "status")
	if r.Code != 1 || !strings.Contains(r.Stderr, "unauthorized") {
		t.Errorf("accord CLI with a made-up agent identity: code=%d stderr=%q, want unauthorized", r.Code, r.Stderr)
	}
	r = runCLIEnv(t, d.home, []string{"ACCORD_ASSIGNMENT=asg_madeup", "ACCORD_TOKEN=abc"}, "criterion", "add", "--objective", obj, "--text", "sneaky")
	if r.Code != 1 || !strings.Contains(r.Stderr, "unauthorized") {
		t.Errorf("mutation with a made-up agent identity: code=%d stderr=%q", r.Code, r.Stderr)
	}
	for _, rec := range recordsOfKind(snapshot(t, c, obj), model.KindCriterion) {
		if strings.Contains(string(rec.Data), "sneaky") {
			t.Error("a made-up agent identity added a criterion")
		}
	}

	// Socket file: 0600 inside a 0700 directory.
	st, err := os.Stat(d.socketPath())
	if err != nil {
		t.Fatal(err)
	}
	if st.Mode()&os.ModeSocket == 0 || st.Mode().Perm() != 0o600 {
		t.Errorf("socket mode %v, want a socket with 0600", st.Mode())
	}
	dst, _ := os.Stat(filepath.Dir(d.socketPath()))
	if dst.Mode().Perm()&0o077 != 0 {
		t.Errorf("socket directory mode %v is accessible to others", dst.Mode().Perm())
	}
}

func TestSocketDirectoryIsTightenedTo0700(t *testing.T) {
	home := newHome(t)
	if err := os.MkdirAll(home, 0o755); err != nil {
		t.Fatal(err)
	}
	os.Chmod(home, 0o755)
	startDaemon(t, home, "--no-scheduler")
	st, err := os.Stat(home)
	if err != nil {
		t.Fatal(err)
	}
	if st.Mode().Perm() != 0o700 {
		t.Errorf("data/socket directory left at %v, want 0700", st.Mode().Perm())
	}
}

func TestLongHomePathFallsBackToShortSocket(t *testing.T) {
	base := shortTemp(t)
	home := filepath.Join(base, strings.Repeat("a-very-long-directory-name-", 5), "Application Support", "Accord")
	d := startDaemon(t, home, "--no-scheduler")
	sock := d.socketPath()
	if sock == filepath.Join(home, "accord.sock") {
		t.Fatalf("socket %q is inside a home whose path is too long for sockaddr_un", sock)
	}
	if len(sock) > 100 {
		t.Errorf("fallback socket path is still %d bytes", len(sock))
	}
	st, err := os.Stat(sock)
	if err != nil || st.Mode().Perm() != 0o600 {
		t.Errorf("fallback socket: %v %v", st, err)
	}
	if dst, err := os.Stat(filepath.Dir(sock)); err != nil || dst.Mode().Perm() != 0o700 {
		t.Errorf("fallback socket dir: %v %v", dst, err)
	}
	// The CLI finds it again from the home alone (via socket.path).
	r := runCLI(t, home, "status")
	if r.Code != 0 {
		t.Fatalf("accord status --home <long home>: %+v", r)
	}
	var s api.Status
	r.json(t, &s)
	if s.DataDir != home {
		t.Errorf("status reports data dir %q, want %q", s.DataDir, home)
	}
	// A second daemon on that home is refused as well.
	out, err := execAccordd(home, "--no-scheduler").CombinedOutput()
	if err == nil || !strings.Contains(string(out), "already") {
		t.Errorf("second daemon on the long home: err=%v out=%s", err, out)
	}
	d.stop()
	if _, err := os.Stat(sock); err == nil {
		t.Error("fallback socket left behind after stop")
	}
}

func TestSecondDaemonOnSameHomeRefusesToStart(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	repo := newRepo(t)
	obj, _ := createObjective(t, d.C(), repo, "", "seed")
	pidBefore := d.pid()
	startedBefore := status(t, d.C()).Instance

	for _, extra := range [][]string{{"--no-scheduler"}, {}} {
		cmd := execAccordd(d.home, extra...)
		out, err := cmd.CombinedOutput()
		if err == nil {
			t.Fatalf("a second accordd on the same home exited 0:\n%s", out)
		}
		if !strings.Contains(string(out), "already") {
			t.Errorf("second accordd gave no useful message: %s", out)
		}
	}
	// The first one is undisturbed: socket still its own, still serving, still writable.
	if !d.alive() || d.pid() != pidBefore {
		t.Fatal("first accordd died")
	}
	cl := d.dial()
	if got := status(t, cl).Instance; got != startedBefore {
		t.Errorf("socket now served by a different instance: %s vs %s", got, startedBefore)
	}
	if _, err := addCriterion(cl, obj, "after-second", "still works"); err != nil {
		t.Errorf("write after the second daemon's attempt: %v", err)
	}
	if st, err := os.Stat(d.socketPath()); err != nil || st.Mode().Perm() != 0o600 {
		t.Errorf("socket after second attempt: %v %v", st, err)
	}
}

// A second daemon pointed at the same home through a different --socket would
// open the same database, run a second scheduler and a second set of writers.
func TestSecondDaemonOnSameHomeWithOtherSocketRefusesToStart(t *testing.T) {
	d := startDaemon(t, "", "--no-scheduler")
	other := filepath.Join(shortTemp(t), "other.sock")
	cmd := execAccordd(d.home, "--no-scheduler", "--socket", other)
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	exited := make(chan error, 1)
	go func() { exited <- cmd.Wait() }()
	select {
	case err := <-exited:
		if err == nil {
			t.Error("second accordd exited 0")
		}
	case <-time.After(3 * time.Second):
		cmd.Process.Kill()
		<-exited
		t.Errorf("a second accordd with --socket %s started on home %s while the first is running: two writers on one workspace", other, d.home)
	}
}

func TestStoppedDaemonCleansUpAndClientsSeeNotRunning(t *testing.T) {
	d := startDaemon(t, "")
	st, ok := d.term(20 * time.Second)
	if !ok {
		t.Fatal("accordd did not exit on SIGTERM")
	}
	if !st.Success() {
		t.Errorf("SIGTERM exit status %v", st)
	}
	if _, err := os.Stat(d.socketPath()); err == nil {
		t.Error("socket file left behind after a graceful stop")
	}
	if !strings.Contains(d.log(), "accordd stopped") {
		t.Errorf("no stop message in log:\n%s", d.log())
	}
	r := runCLI(t, d.home, "status")
	if r.Code != 3 || !strings.Contains(r.Stderr, "not running") {
		t.Errorf("CLI against a stopped daemon: code=%d stderr=%q (want exit 3 'not running')", r.Code, r.Stderr)
	}
}
