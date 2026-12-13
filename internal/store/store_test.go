package store

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

var ctx = context.Background()

func openTest(t *testing.T) *DB {
	t.Helper()
	db, err := Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { db.Close() })
	return db
}

func mustWrite(t *testing.T, db *DB, fn func(tx *Tx) error) {
	t.Helper()
	if err := db.Write(ctx, fn); err != nil {
		t.Fatal(err)
	}
}

func mustRead(t *testing.T, db *DB, fn func(tx *Tx) error) {
	t.Helper()
	if err := db.Read(ctx, fn); err != nil {
		t.Fatal(err)
	}
}

func objRec(id string) model.Record {
	return model.Record{ID: id, Kind: model.KindObjective, ObjectiveID: id, State: "active", Data: json.RawMessage(`{"title":"t"}`)}
}

func TestOpenSchemaVersionAndPragmas(t *testing.T) {
	db := openTest(t)
	mustRead(t, db, func(tx *Tx) error {
		v, ok, err := tx.GetMeta("schema_version")
		if err != nil || !ok || v != "1" {
			t.Fatalf("schema_version = %q %v %v", v, ok, err)
		}
		var mode string
		if err := tx.queryRow("PRAGMA journal_mode").Scan(&mode); err != nil || mode != "wal" {
			t.Fatalf("journal_mode %q %v", mode, err)
		}
		var fk int
		if err := tx.queryRow("PRAGMA foreign_keys").Scan(&fk); err != nil || fk != 1 {
			t.Fatalf("foreign_keys %d %v", fk, err)
		}
		return nil
	})
	if _, err := os.Stat(filepath.Join(db.Dir, ArtifactsDir)); err != nil {
		t.Fatal(err)
	}
}

func TestCreateUpdateConflict(t *testing.T) {
	db := openTest(t)
	fixed := time.Date(2026, 1, 2, 3, 4, 5, 600, time.UTC)
	db.Now = func() time.Time { return fixed }

	var seq1, seq2 int64
	mustWrite(t, db, func(tx *Tx) error {
		r, s, err := tx.CreateRecord(objRec("obj_1"), "user", "req1")
		if err != nil {
			return err
		}
		if r.Rev != 1 || !r.CreatedAt.Equal(fixed) || r.UpdatedBy != "user" {
			t.Fatalf("bad created record %+v", r)
		}
		seq1 = s
		r, s, err = tx.UpdateRecord("obj_1", 1, "paused", json.RawMessage(`{"title":"u"}`), "user", "req2")
		if err != nil {
			return err
		}
		if r.Rev != 2 || r.State != "paused" || string(r.Data) != `{"title":"u"}` {
			t.Fatalf("bad updated %+v", r)
		}
		seq2 = s
		return nil
	})
	if seq2 != seq1+1 {
		t.Fatalf("seqs %d %d", seq1, seq2)
	}

	tests := []struct {
		name     string
		expected int
		wantErr  bool
		wantRev  int
	}{
		{"stale rev", 1, true, 0},
		{"future rev", 5, true, 0},
		{"matching rev", 2, false, 3},
		{"no check", -1, false, 4},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			err := db.Write(ctx, func(tx *Tx) error {
				r, _, err := tx.UpdateRecord("obj_1", tc.expected, "", nil, "user", "r-"+tc.name)
				if err == nil && r.Rev != tc.wantRev {
					t.Fatalf("rev %d want %d", r.Rev, tc.wantRev)
				}
				if err == nil && (r.State != "paused" || string(r.Data) != `{"title":"u"}`) {
					t.Fatalf("empty state/data should keep current: %+v", r)
				}
				return err
			})
			var rc *RevConflict
			if tc.wantErr {
				if !errors.As(err, &rc) || rc.ID != "obj_1" || rc.Expected != tc.expected {
					t.Fatalf("want RevConflict, got %v", err)
				}
			} else if err != nil {
				t.Fatal(err)
			}
		})
	}

	mustRead(t, db, func(tx *Tx) error {
		revs, err := tx.Revisions("obj_1")
		if err != nil {
			return err
		}
		if len(revs) != 4 {
			t.Fatalf("revisions %d", len(revs))
		}
		for i, r := range revs {
			if r.Rev != i+1 || r.EventSeq == 0 {
				t.Fatalf("revision %d: %+v", i, r)
			}
		}
		if revs[0].State != "active" || string(revs[0].Data) != `{"title":"t"}` || revs[0].RequestID != "req1" {
			t.Fatalf("rev1 not preserved: %+v", revs[0])
		}
		r2, err := tx.GetRevision("obj_1", 2)
		if err != nil || r2.State != "paused" || r2.EventSeq != seq2 {
			t.Fatalf("GetRevision %+v %v", r2, err)
		}
		if _, err := tx.GetRevision("obj_1", 9); !errors.Is(err, ErrNotFound) {
			t.Fatalf("want ErrNotFound, got %v", err)
		}
		if _, err := tx.GetRecord("nope"); !errors.Is(err, ErrNotFound) {
			t.Fatalf("want ErrNotFound, got %v", err)
		}
		evs, more, err := tx.EventsAfter("obj_1", 0, 0)
		if err != nil || more || len(evs) != 4 {
			t.Fatalf("events %d %v %v", len(evs), more, err)
		}
		if evs[0].Type != model.EvRecordCreated || evs[1].Type != model.EvRecordUpdated || evs[1].RecordRev != 2 || evs[0].RequestID != "req1" {
			t.Fatalf("bad events %+v", evs)
		}
		return nil
	})
	mustWrite(t, db, func(tx *Tx) error {
		if _, _, err := tx.UpdateRecord("nope", -1, "x", nil, "user", "r"); !errors.Is(err, ErrNotFound) {
			t.Fatalf("want ErrNotFound, got %v", err)
		}
		return nil
	})
}

func TestKeyUniquenessAndLists(t *testing.T) {
	db := openTest(t)
	var tick int64
	base := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	db.Now = func() time.Time { return base.Add(time.Duration(atomic.AddInt64(&tick, 1)) * time.Millisecond) }
	mustWrite(t, db, func(tx *Tx) error {
		for _, id := range []string{"obj_b", "obj_a"} {
			if _, _, err := tx.CreateRecord(objRec(id), "user", "r"+id); err != nil {
				return err
			}
		}
		sec := model.Record{ID: "sec_1", Kind: model.KindSection, ObjectiveID: "obj_a", Key: "api", State: "active"}
		if _, _, err := tx.CreateRecord(sec, "architect:a1", "r1"); err != nil {
			return err
		}
		dup := sec
		dup.ID = "sec_2"
		if _, _, err := tx.CreateRecord(dup, "architect:a1", "r1"); !errors.Is(err, ErrExists) {
			t.Fatalf("dup key: %v", err)
		}
		if _, _, err := tx.CreateRecord(sec, "architect:a1", "r1"); !errors.Is(err, ErrExists) {
			t.Fatalf("dup id: %v", err)
		}
		other := dup
		other.ObjectiveID = "obj_b" // same key, other objective: fine
		if _, _, err := tx.CreateRecord(other, "architect:a1", "r1"); err != nil {
			return err
		}
		crit := model.Record{ID: "crit_1", Kind: model.KindCriterion, ObjectiveID: "obj_a", State: "active"}
		if _, _, err := tx.CreateRecord(crit, "user", "r2"); err != nil {
			return err
		}
		return nil
	})
	mustRead(t, db, func(tx *Tx) error {
		r, err := tx.GetRecordByKey("obj_a", model.KindSection, "api")
		if err != nil || r.ID != "sec_1" || string(r.Data) != "{}" {
			t.Fatalf("by key %+v %v", r, err)
		}
		if _, err := tx.GetRecordByKey("obj_a", model.KindSection, "zz"); !errors.Is(err, ErrNotFound) {
			t.Fatal(err)
		}
		objs, _ := tx.ListObjectives()
		if len(objs) != 2 || objs[0].ID != "obj_b" || objs[1].ID != "obj_a" {
			t.Fatalf("objectives %+v", objs)
		}
		all, _ := tx.ListRecords("obj_a")
		if len(all) != 3 || all[0].ID != "obj_a" || all[1].ID != "sec_1" || all[2].ID != "crit_1" {
			t.Fatalf("list %+v", all)
		}
		some, _ := tx.ListRecords("obj_a", model.KindCriterion, model.KindObjective)
		if len(some) != 2 {
			t.Fatalf("list kinds %+v", some)
		}
		every, _ := tx.ListRecords("")
		if len(every) != 5 {
			t.Fatalf("list all %d", len(every))
		}
		return nil
	})
}

func TestRollbackLeavesNothing(t *testing.T) {
	db := openTest(t)
	boom := errors.New("boom")
	err := db.Write(ctx, func(tx *Tx) error {
		if _, _, err := tx.CreateRecord(objRec("obj_1"), "user", "r"); err != nil {
			return err
		}
		if _, err := tx.AppendEvent(model.Event{Type: "x", Actor: "user"}); err != nil {
			return err
		}
		if err := tx.PutReceipt("r", "user", "h", []byte(`{}`)); err != nil {
			return err
		}
		if _, err := tx.AdvanceCursor("c", "", 2); err != nil {
			return err
		}
		return boom
	})
	if !errors.Is(err, boom) {
		t.Fatalf("got %v", err)
	}
	func() {
		defer func() {
			if recover() == nil {
				t.Fatal("expected panic")
			}
		}()
		_ = db.Write(ctx, func(tx *Tx) error {
			if _, _, err := tx.CreateRecord(objRec("obj_2"), "user", "r2"); err != nil {
				return err
			}
			panic("kaboom")
		})
	}()
	mustRead(t, db, func(tx *Tx) error {
		recs, _ := tx.ListRecords("")
		seq, _ := tx.MaxSeq()
		revs, _ := tx.Revisions("obj_1")
		_, _, _, found, _ := tx.GetReceipt("r")
		_, _, cfound, _ := tx.GetCursor("c")
		if len(recs) != 0 || seq != 0 || len(revs) != 0 || found || cfound {
			t.Fatalf("rollback left data: recs=%d seq=%d revs=%d receipt=%v cursor=%v", len(recs), seq, len(revs), found, cfound)
		}
		return nil
	})
	// The DB is still usable after the panic.
	mustWrite(t, db, func(tx *Tx) error {
		_, _, err := tx.CreateRecord(objRec("obj_3"), "user", "r3")
		return err
	})
}

func TestReadTxRejectsWrites(t *testing.T) {
	db := openTest(t)
	mustRead(t, db, func(tx *Tx) error {
		if _, _, err := tx.CreateRecord(objRec("obj_1"), "user", "r"); !errors.Is(err, ErrReadOnly) {
			t.Fatalf("CreateRecord: %v", err)
		}
		if _, err := tx.AppendEvent(model.Event{Type: "x", Actor: "u"}); !errors.Is(err, ErrReadOnly) {
			t.Fatalf("AppendEvent: %v", err)
		}
		if err := tx.SetMeta("a", "b"); !errors.Is(err, ErrReadOnly) {
			t.Fatalf("SetMeta: %v", err)
		}
		if _, err := tx.AdvanceCursor("c", "", 1); !errors.Is(err, ErrReadOnly) {
			t.Fatalf("AdvanceCursor: %v", err)
		}
		// Connection-level backstop.
		if _, err := tx.exec(`INSERT INTO meta(key, value) VALUES('x','y')`); err == nil {
			t.Fatal("raw insert succeeded on read connection")
		}
		return nil
	})
}

func TestImmutabilityTriggers(t *testing.T) {
	db := openTest(t)
	mustWrite(t, db, func(tx *Tx) error {
		_, _, err := tx.CreateRecord(objRec("obj_1"), "user", "r")
		return err
	})
	for _, q := range []string{
		`UPDATE revisions SET state = 'x'`,
		`DELETE FROM revisions`,
		`UPDATE events SET type = 'x'`,
		`DELETE FROM events`,
	} {
		t.Run(q, func(t *testing.T) {
			err := db.Write(ctx, func(tx *Tx) error {
				_, err := tx.exec(q)
				return err
			})
			if err == nil || !(strings.Contains(err.Error(), "immutable") || strings.Contains(err.Error(), "append-only")) {
				t.Fatalf("want trigger abort, got %v", err)
			}
		})
	}
}

func TestReadSnapshotConsistency(t *testing.T) {
	db := openTest(t)
	stop := make(chan struct{})
	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		for i := 0; i < 400; i++ {
			select {
			case <-stop:
				return
			default:
			}
			err := db.Write(ctx, func(tx *Tx) error {
				_, _, err := tx.CreateRecord(objRec(fmt.Sprintf("obj_%06d", i)), "user", fmt.Sprintf("r%d", i))
				return err
			})
			if err != nil {
				t.Error(err)
				return
			}
		}
	}()
	for i := 0; i < 200; i++ {
		mustRead(t, db, func(tx *Tx) error {
			recs, err := tx.ListObjectives()
			if err != nil {
				return err
			}
			time.Sleep(50 * time.Microsecond) // let the writer commit in between
			seq, err := tx.MaxSeq()
			if err != nil {
				return err
			}
			// Each create writes exactly one event.
			if int64(len(recs)) != seq {
				t.Fatalf("inconsistent snapshot: %d records, max seq %d", len(recs), seq)
			}
			return nil
		})
	}
	close(stop)
	wg.Wait()
}

func TestCursors(t *testing.T) {
	db := openTest(t)
	mustWrite(t, db, func(tx *Tx) error {
		for i := 0; i < 5; i++ {
			if _, err := tx.AppendEvent(model.Event{Type: "x", Actor: "user", ObjectiveID: "obj_1"}); err != nil {
				return err
			}
		}
		return nil
	})
	steps := []struct {
		consumer, scope string
		seq             int64
		want            int64
		wantErr         error
	}{
		{"a", "obj_1", 2, 2, nil},
		{"a", "obj_1", 1, 2, nil},  // monotonic
		{"a", "obj_1", 99, 5, nil}, // clamped to max seq
		{"a", "obj_1", 3, 5, nil},  // still monotonic
		{"a", "", 5, 0, ErrCursorScope},
		{"a", "obj_2", 5, 0, ErrCursorScope},
		{"b", "", 0, 0, nil}, // independent, created at 0
		{"b", "", -3, 0, nil},
		{"b", "", 4, 4, nil},
	}
	for i, s := range steps {
		var got int64
		err := db.Write(ctx, func(tx *Tx) (err error) {
			got, err = tx.AdvanceCursor(s.consumer, s.scope, s.seq)
			return err
		})
		if s.wantErr != nil {
			if !errors.Is(err, s.wantErr) {
				t.Fatalf("step %d: want %v got %v", i, s.wantErr, err)
			}
			continue
		}
		if err != nil || got != s.want {
			t.Fatalf("step %d: got %d %v, want %d", i, got, err, s.want)
		}
	}
	mustRead(t, db, func(tx *Tx) error {
		scope, last, found, err := tx.GetCursor("a")
		if err != nil || !found || scope != "obj_1" || last != 5 {
			t.Fatalf("cursor a: %q %d %v %v", scope, last, found, err)
		}
		_, last, _, _ = tx.GetCursor("b")
		if last != 4 {
			t.Fatalf("cursor b: %d", last)
		}
		return nil
	})
}

func TestEventsPagingAndScope(t *testing.T) {
	db := openTest(t)
	mustWrite(t, db, func(tx *Tx) error {
		for i := 0; i < 10; i++ {
			obj := "obj_1"
			if i%2 == 1 {
				obj = "obj_2"
			}
			if _, err := tx.AppendEvent(model.Event{Type: "x", Actor: "user", ObjectiveID: obj, Payload: json.RawMessage(`{"i":1}`)}); err != nil {
				return err
			}
		}
		if _, err := tx.AppendEvent(model.Event{Type: "x", Actor: "user", Payload: json.RawMessage(`{bad`)}); err == nil {
			t.Fatal("invalid payload accepted")
		}
		return nil
	})
	mustRead(t, db, func(tx *Tx) error {
		evs, more, err := tx.EventsAfter("obj_1", 0, 3)
		if err != nil || !more || len(evs) != 3 || evs[0].Seq != 1 || evs[2].Seq != 5 || string(evs[0].Payload) != `{"i":1}` {
			t.Fatalf("page1 %+v %v %v", evs, more, err)
		}
		evs, more, _ = tx.EventsAfter("obj_1", 5, 3)
		if more || len(evs) != 2 || evs[0].Seq != 7 {
			t.Fatalf("page2 %+v %v", evs, more)
		}
		evs, more, _ = tx.EventsAfter("", 8, 0)
		if more || len(evs) != 2 {
			t.Fatalf("all %+v", evs)
		}
		return nil
	})
}

func TestReceipts(t *testing.T) {
	db := openTest(t)
	mustWrite(t, db, func(tx *Tx) error {
		if err := tx.PutReceipt("req1", "user", "hash1", []byte(`{"request_id":"req1"}`)); err != nil {
			return err
		}
		if err := tx.PutReceipt("req1", "user", "hash2", []byte(`{}`)); !errors.Is(err, ErrExists) {
			t.Fatalf("dup receipt: %v", err)
		}
		return nil
	})
	mustRead(t, db, func(tx *Tx) error {
		actor, h, rj, found, err := tx.GetReceipt("req1")
		if err != nil || !found || actor != "user" || h != "hash1" || string(rj) != `{"request_id":"req1"}` {
			t.Fatalf("receipt %q %q %q %v %v", actor, h, rj, found, err)
		}
		_, _, _, found, err = tx.GetReceipt("nope")
		if found || err != nil {
			t.Fatalf("missing receipt %v %v", found, err)
		}
		return nil
	})
}

func seedExec(t *testing.T, db *DB) {
	t.Helper()
	mustWrite(t, db, func(tx *Tx) error {
		a := model.Assignment{ID: "asg_1", ObjectiveID: "obj_1", Persona: model.PersonaImplementer, SubjectID: "task_1",
			Profile: "p", Provider: "claude", TokenHash: "th", State: model.AssignmentActive}
		return tx.CreateAssignment(a)
	})
}

func TestAssignments(t *testing.T) {
	db := openTest(t)
	seedExec(t, db)
	mustWrite(t, db, func(tx *Tx) error {
		if err := tx.CreateAssignment(model.Assignment{ID: "asg_1", ObjectiveID: "o", Persona: "x", State: "active"}); !errors.Is(err, ErrExists) {
			t.Fatalf("dup: %v", err)
		}
		a, err := tx.FindAssignment("obj_1", model.PersonaImplementer, "task_1")
		if err != nil || a.ID != "asg_1" || a.TokenHash != "th" {
			t.Fatalf("find %+v %v", a, err)
		}
		a.SessionID, a.Attempts, a.CostUSD, a.State = "sess", 2, 1.5, model.AssignmentReleased
		if err := tx.UpdateAssignment(a); err != nil {
			return err
		}
		if _, err := tx.FindAssignment("obj_1", model.PersonaImplementer, "task_1"); !errors.Is(err, ErrNotFound) {
			t.Fatalf("released should not be found: %v", err)
		}
		g, err := tx.GetAssignment("asg_1")
		if err != nil || g.SessionID != "sess" || g.Attempts != 2 || g.CostUSD != 1.5 {
			t.Fatalf("get %+v %v", g, err)
		}
		l, _ := tx.ListAssignments("obj_1")
		if len(l) != 1 {
			t.Fatalf("list %d", len(l))
		}
		if err := tx.UpdateAssignment(model.Assignment{ID: "zz"}); !errors.Is(err, ErrNotFound) {
			t.Fatalf("update missing %v", err)
		}
		return nil
	})
}

func TestJobsAndAttempts(t *testing.T) {
	db := openTest(t)
	now := time.Date(2026, 6, 1, 12, 0, 0, 0, time.UTC)
	db.Now = func() time.Time { return now }
	seedExec(t, db)
	mk := func(id, key string, nb time.Time) model.Job {
		return model.Job{ID: id, ObjectiveID: "obj_1", Kind: model.JobImplement, SubjectID: "task_1", DedupeKey: key,
			AssignmentID: "asg_1", State: model.JobQueued, MaxAttempts: 3, NotBefore: nb, Input: json.RawMessage(`{"a":1}`)}
	}
	mustWrite(t, db, func(tx *Tx) error {
		ok, err := tx.InsertJob(mk("job_1", "implement:task_1:0", time.Time{}))
		if err != nil || !ok {
			t.Fatalf("insert %v %v", ok, err)
		}
		ok, err = tx.InsertJob(mk("job_1b", "implement:task_1:0", time.Time{}))
		if err != nil || ok {
			t.Fatalf("dedupe %v %v", ok, err)
		}
		// Sub-second not_before must compare correctly against now.
		if ok, err = tx.InsertJob(mk("job_2", "k2", now.Add(500*time.Millisecond))); err != nil || !ok {
			t.Fatal(err)
		}
		if ok, err = tx.InsertJob(mk("job_3", "k3", now.Add(-time.Hour))); err != nil || !ok {
			t.Fatal(err)
		}
		bad := mk("job_4", "k4", time.Time{})
		bad.AssignmentID = "missing"
		if _, err := tx.InsertJob(bad); err == nil {
			t.Fatal("foreign key not enforced")
		}
		return nil
	})
	mustRead(t, db, func(tx *Tx) error {
		c, err := tx.ClaimableJobs(now, 10)
		if err != nil || len(c) != 2 || c[0].ID != "job_1" || c[1].ID != "job_3" {
			t.Fatalf("claimable %+v %v", c, err)
		}
		c, _ = tx.ClaimableJobs(now.Add(time.Second), 0)
		if len(c) != 3 {
			t.Fatalf("claimable later %d", len(c))
		}
		c, _ = tx.ClaimableJobs(now.Add(time.Second), 1)
		if len(c) != 1 {
			t.Fatalf("limit %d", len(c))
		}
		n, _ := tx.CountJobs(model.JobQueued)
		if n != 3 {
			t.Fatalf("count %d", n)
		}
		j, err := tx.GetJobByDedupeKey("implement:task_1:0")
		if err != nil || j.ID != "job_1" || string(j.Input) != `{"a":1}` || !j.CreatedAt.Equal(now) {
			t.Fatalf("by key %+v %v", j, err)
		}
		return nil
	})

	log := &model.ArtifactRef{SHA256: strings.Repeat("ab", 32), Name: "log", Size: 3}
	mustWrite(t, db, func(tx *Tx) error {
		j, _ := tx.GetJob("job_1")
		j.State, j.Attempts, j.Error = model.JobRunning, 1, "e"
		if err := tx.UpdateJob(j); err != nil {
			return err
		}
		a := model.Attempt{ID: "att_1", JobID: "job_1", N: 1, State: model.AttemptRunning, Owner: "inst1",
			RequestID: "areq1", LeaseExpiresAt: now.Add(time.Minute)}
		if err := tx.CreateAttempt(a); err != nil {
			return err
		}
		a2 := a
		a2.ID = "att_x"
		if err := tx.CreateAttempt(a2); !errors.Is(err, ErrExists) {
			t.Fatalf("dup attempt %v", err)
		}
		if err := tx.RenewLease("att_1", "inst1", now.Add(2*time.Minute)); err != nil {
			return err
		}
		if err := tx.RenewLease("att_1", "other", now.Add(3*time.Minute)); !errors.Is(err, ErrLeaseLost) {
			t.Fatalf("lease other owner %v", err)
		}
		if err := tx.RenewLease("att_zz", "inst1", now); !errors.Is(err, ErrNotFound) {
			t.Fatalf("lease missing %v", err)
		}
		if n, err := tx.ExtendLeases("inst1", time.Minute); err != nil || n != 1 {
			t.Fatalf("extend %d %v", n, err)
		}
		got, _ := tx.GetAttempt("att_1")
		if !got.LeaseExpiresAt.Equal(now.Add(3*time.Minute)) || !got.EndedAt.IsZero() || got.Log != nil {
			t.Fatalf("attempt %+v", got)
		}
		got.State, got.EndedAt, got.CostUSD, got.Log, got.SessionID = model.AttemptSucceeded, now, 0.25, log, "s1"
		if err := tx.UpdateAttempt(got); err != nil {
			return err
		}
		if err := tx.RenewLease("att_1", "inst1", now); !errors.Is(err, ErrLeaseLost) {
			t.Fatalf("lease after end %v", err)
		}
		b := model.Attempt{ID: "att_2", JobID: "job_3", N: 1, State: model.AttemptRunning, Owner: "inst1", RequestID: "areq2", CostUSD: 0.5}
		return tx.CreateAttempt(b)
	})
	mustRead(t, db, func(tx *Tx) error {
		a, err := tx.GetAttemptByRequestID("areq1")
		if err != nil || a.State != model.AttemptSucceeded || a.Log == nil || *a.Log != *log || !a.EndedAt.Equal(now) || a.SessionID != "s1" {
			t.Fatalf("attempt %+v %v", a, err)
		}
		l, _ := tx.ListAttemptsByJob("job_1")
		r, _ := tx.ListAttemptsByState(model.AttemptRunning)
		if len(l) != 1 || len(r) != 1 || r[0].ID != "att_2" {
			t.Fatalf("lists %d %d", len(l), len(r))
		}
		n, cost, err := tx.ObjectiveUsage("obj_1")
		if err != nil || n != 2 || cost != 0.75 {
			t.Fatalf("usage %d %v %v", n, cost, err)
		}
		j, _ := tx.GetJob("job_1")
		if j.State != model.JobRunning || j.Attempts != 1 || j.Error != "e" {
			t.Fatalf("job %+v", j)
		}
		js, _ := tx.ListJobsByState(model.JobRunning)
		all, _ := tx.ListJobs("obj_1")
		if len(js) != 1 || len(all) != 3 {
			t.Fatalf("job lists %d %d", len(js), len(all))
		}
		return nil
	})
}

func TestArtifacts(t *testing.T) {
	db := openTest(t)
	ref, err := db.PutArtifact(ctx, "out.txt", "text/plain", []byte("hello"))
	if err != nil {
		t.Fatal(err)
	}
	if ref.SHA256 != "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824" || ref.Size != 5 {
		t.Fatalf("ref %+v", ref)
	}
	if ref2, err := db.Artifacts.Put("again", "", []byte("hello")); err != nil || ref2.SHA256 != ref.SHA256 {
		t.Fatalf("idempotent put %+v %v", ref2, err)
	}
	b, err := db.Artifacts.Get(ref.SHA256)
	if err != nil || string(b) != "hello" {
		t.Fatalf("get %q %v", b, err)
	}
	if db.Artifacts.Path(ref.SHA256) != filepath.Join(db.Dir, "artifacts", "2c", ref.SHA256) {
		t.Fatal(db.Artifacts.Path(ref.SHA256))
	}
	if _, err := db.Artifacts.Get(strings.Repeat("0", 64)); !errors.Is(err, ErrNotFound) {
		t.Fatalf("missing: %v", err)
	}
	if _, err := db.Artifacts.Get("../../etc/passwd"); err == nil {
		t.Fatal("path traversal accepted")
	}
	mustRead(t, db, func(tx *Tx) error {
		m, err := tx.GetArtifactMeta(ref.SHA256)
		if err != nil || m.Name != "out.txt" || m.MediaType != "text/plain" || m.Size != 5 {
			t.Fatalf("meta %+v %v", m, err)
		}
		return nil
	})

	src := filepath.Join(t.TempDir(), "big.log")
	big := strings.Repeat("log line\n", 10000)
	if err := os.WriteFile(src, []byte(big), 0o600); err != nil {
		t.Fatal(err)
	}
	fref, err := db.Artifacts.PutFile(src, "", "text/plain")
	if err != nil || fref.Size != int64(len(big)) || fref.Name != "big.log" {
		t.Fatalf("putfile %+v %v", fref, err)
	}
	orphan, _ := db.Artifacts.Put("orphan", "", []byte("orphan"))
	inRec, _ := db.Artifacts.Put("rec", "", []byte("in record"))

	// Reference inRec from a record, fref from an attempt log.
	seedExec(t, db)
	mustWrite(t, db, func(tx *Tx) error {
		data, _ := json.Marshal(map[string]any{"artifacts": []model.ArtifactRef{inRec}})
		rec := model.Record{ID: "evid_1", Kind: model.KindEvidence, ObjectiveID: "obj_1", State: "recorded", Data: data}
		if _, _, err := tx.CreateRecord(rec, "tester:x", "r"); err != nil {
			return err
		}
		if _, err := tx.InsertJob(model.Job{ID: "job_1", ObjectiveID: "obj_1", Kind: "verify", DedupeKey: "k", AssignmentID: "asg_1", State: "queued", MaxAttempts: 1}); err != nil {
			return err
		}
		return tx.CreateAttempt(model.Attempt{ID: "att_1", JobID: "job_1", N: 1, State: "running", RequestID: "q", Log: &fref})
	})
	// Nothing is old enough yet.
	if n, err := db.PruneArtifacts(ctx, time.Now().Add(-time.Hour)); err != nil || n != 0 {
		t.Fatalf("prune young %d %v", n, err)
	}
	n, err := db.PruneArtifacts(ctx, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	// ref ("hello") and orphan are unreferenced.
	if n != 2 || db.Artifacts.Has(orphan.SHA256) || db.Artifacts.Has(ref.SHA256) {
		t.Fatalf("prune removed %d", n)
	}
	if !db.Artifacts.Has(inRec.SHA256) || !db.Artifacts.Has(fref.SHA256) {
		t.Fatal("referenced artifact pruned")
	}
	mustRead(t, db, func(tx *Tx) error {
		if _, err := tx.GetArtifactMeta(ref.SHA256); !errors.Is(err, ErrNotFound) {
			t.Fatalf("index not pruned: %v", err)
		}
		return nil
	})
}

func populate(t *testing.T, db *DB) model.ArtifactRef {
	t.Helper()
	ref, err := db.PutArtifact(ctx, "a.txt", "text/plain", []byte("artifact body"))
	if err != nil {
		t.Fatal(err)
	}
	seedExec(t, db)
	mustWrite(t, db, func(tx *Tx) error {
		data, _ := json.Marshal(map[string]any{"log": ref})
		if _, _, err := tx.CreateRecord(model.Record{ID: "obj_1", Kind: model.KindObjective, ObjectiveID: "obj_1", State: "active", Data: data}, "user", "r1"); err != nil {
			return err
		}
		if _, _, err := tx.UpdateRecord("obj_1", 1, "paused", nil, "user", "r2"); err != nil {
			return err
		}
		if err := tx.PutReceipt("r2", "user", "h", []byte(`{"ok":true}`)); err != nil {
			return err
		}
		if _, err := tx.AdvanceCursor("asg_1", "obj_1", 99); err != nil {
			return err
		}
		_, err := tx.InsertJob(model.Job{ID: "job_1", ObjectiveID: "obj_1", Kind: "implement", DedupeKey: "k", AssignmentID: "asg_1", State: "queued", MaxAttempts: 2})
		return err
	})
	return ref
}

func verifyPopulated(t *testing.T, db *DB, ref model.ArtifactRef) {
	t.Helper()
	mustRead(t, db, func(tx *Tx) error {
		r, err := tx.GetRecord("obj_1")
		if err != nil || r.Rev != 2 || r.State != "paused" {
			t.Fatalf("record %+v %v", r, err)
		}
		revs, _ := tx.Revisions("obj_1")
		seq, _ := tx.MaxSeq()
		_, _, _, found, _ := tx.GetReceipt("r2")
		_, last, cfound, _ := tx.GetCursor("asg_1")
		j, jerr := tx.GetJob("job_1")
		a, aerr := tx.GetAssignment("asg_1")
		if len(revs) != 2 || seq != 2 || !found || !cfound || last != 2 || jerr != nil || j.MaxAttempts != 2 || aerr != nil || a.TokenHash != "th" {
			t.Fatalf("revs=%d seq=%d receipt=%v cursor=%v/%d job=%v asg=%v", len(revs), seq, found, cfound, last, jerr, aerr)
		}
		if _, err := tx.GetArtifactMeta(ref.SHA256); err != nil {
			t.Fatal(err)
		}
		return nil
	})
	b, err := db.Artifacts.Get(ref.SHA256)
	if err != nil || string(b) != "artifact body" {
		t.Fatalf("artifact %q %v", b, err)
	}
}

func TestReopenRetainsEverything(t *testing.T) {
	dir := t.TempDir()
	db, err := Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	ref := populate(t, db)
	if err := db.Close(); err != nil {
		t.Fatal(err)
	}
	db2, err := Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	defer db2.Close()
	verifyPopulated(t, db2, ref)
	// Seq continues after restart.
	mustWrite(t, db2, func(tx *Tx) error {
		seq, err := tx.AppendEvent(model.Event{Type: model.EvServiceStarted, Actor: "coordinator"})
		if err != nil || seq != 3 {
			t.Fatalf("seq after reopen %d %v", seq, err)
		}
		return nil
	})
}

func TestBackupRestorable(t *testing.T) {
	db := openTest(t)
	ref := populate(t, db)
	parent := t.TempDir()
	dest := filepath.Join(parent, BackupDirName(time.Now()))
	size, n, err := db.Backup(ctx, dest)
	if err != nil || size == 0 || n != 1 {
		t.Fatalf("backup %d %d %v", size, n, err)
	}
	if _, _, err := db.Backup(ctx, dest); err == nil {
		t.Fatal("backup into non-empty dir succeeded")
	}
	// Writes after the backup don't show up in it.
	mustWrite(t, db, func(tx *Tx) error {
		_, _, err := tx.UpdateRecord("obj_1", 2, "active", nil, "user", "r3")
		return err
	})
	b, err := Open(dest)
	if err != nil {
		t.Fatal(err)
	}
	defer b.Close()
	verifyPopulated(t, b, ref)

	// PruneBackups keeps the newest N.
	for _, name := range []string{"20260101T000000.000Z", "20260102T000000.000Z"} {
		if _, _, err := db.Backup(ctx, filepath.Join(parent, name)); err != nil {
			t.Fatal(err)
		}
	}
	os.Mkdir(filepath.Join(parent, "not-a-backup"), 0o700)
	removed, err := PruneBackups(parent, 1)
	if err != nil || len(removed) != 2 {
		t.Fatalf("prune backups %v %v", removed, err)
	}
	if _, err := os.Stat(dest); err != nil {
		t.Fatal("newest backup removed")
	}
	if _, err := os.Stat(filepath.Join(parent, "not-a-backup")); err != nil {
		t.Fatal("non-backup removed")
	}
}

func TestConcurrentWritersAndReaders(t *testing.T) {
	db := openTest(t)
	const workers, per = 8, 25
	var wg sync.WaitGroup
	errs := make(chan error, workers*per*2)
	for w := 0; w < workers; w++ {
		wg.Add(2)
		go func(w int) {
			defer wg.Done()
			for i := 0; i < per; i++ {
				err := db.Write(ctx, func(tx *Tx) error {
					id := fmt.Sprintf("obj_%d_%d", w, i)
					if _, _, err := tx.CreateRecord(objRec(id), "user", id); err != nil {
						return err
					}
					_, err := tx.AdvanceCursor(fmt.Sprintf("c%d", w), "", 1<<40)
					return err
				})
				if err != nil {
					errs <- err
				}
			}
		}(w)
		go func() {
			defer wg.Done()
			for i := 0; i < per; i++ {
				if err := db.Read(ctx, func(tx *Tx) error {
					_, _, err := tx.EventsAfter("", 0, 50)
					return err
				}); err != nil {
					errs <- err
				}
			}
		}()
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Fatal(err)
	}
	mustRead(t, db, func(tx *Tx) error {
		seq, _ := tx.MaxSeq()
		if seq != workers*per {
			t.Fatalf("seq %d", seq)
		}
		return nil
	})
}

func TestTimeFormatSortable(t *testing.T) {
	a := fmtTime(time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC))
	b := fmtTime(time.Date(2026, 1, 1, 0, 0, 0, 500, time.UTC))
	if !(a < b) {
		t.Fatalf("%s !< %s", a, b)
	}
	p, err := parseTime(b)
	if err != nil || p.Nanosecond() != 500 {
		t.Fatal(p, err)
	}
}
