package store

import (
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"strings"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

const recordCols = `id, kind, objective_id, key, rev, state, data, created_at, updated_at, updated_by`

type scanner interface{ Scan(dest ...any) error }

func scanRecord(s scanner) (model.Record, error) {
	var (
		r                model.Record
		kind, data       string
		key              sql.NullString
		created, updated string
	)
	if err := s.Scan(&r.ID, &kind, &r.ObjectiveID, &key, &r.Rev, &r.State, &data, &created, &updated, &r.UpdatedBy); err != nil {
		return r, err
	}
	r.Kind = model.Kind(kind)
	r.Key = key.String
	r.Data = json.RawMessage(data)
	var err error
	if r.CreatedAt, err = parseTime(created); err != nil {
		return r, err
	}
	if r.UpdatedAt, err = parseTime(updated); err != nil {
		return r, err
	}
	return r, nil
}

func normJSON(data json.RawMessage) (string, error) {
	if len(data) == 0 {
		return "{}", nil
	}
	if !json.Valid(data) {
		return "", fmt.Errorf("store: record data is not valid JSON")
	}
	return string(data), nil
}

// CreateRecord inserts rec at rev 1 together with its revision row and a
// record.created event, atomically (within this tx). Required: ID, Kind,
// ObjectiveID (an objective record's ObjectiveID is its own ID), State. Empty
// Data is stored as {}. Rev, CreatedAt, UpdatedAt and UpdatedBy are set by the
// store (UpdatedBy = actor). Returns the stored record and the event seq.
// Returns ErrExists if the ID, or a non-empty (objective, kind, key), exists.
func (t *Tx) CreateRecord(rec model.Record, actor, requestID string) (model.Record, int64, error) {
	if err := t.writable(); err != nil {
		return model.Record{}, 0, err
	}
	if rec.ID == "" || rec.Kind == "" || rec.ObjectiveID == "" || rec.State == "" {
		return model.Record{}, 0, fmt.Errorf("store: CreateRecord: id, kind, objective_id and state are required")
	}
	data, err := normJSON(rec.Data)
	if err != nil {
		return model.Record{}, 0, err
	}
	var n int
	if err := t.queryRow(`SELECT COUNT(*) FROM records WHERE id = ?`, rec.ID).Scan(&n); err != nil {
		return model.Record{}, 0, err
	}
	if n > 0 {
		return model.Record{}, 0, fmt.Errorf("%w: record %s", ErrExists, rec.ID)
	}
	if rec.Key != "" {
		if err := t.queryRow(`SELECT COUNT(*) FROM records WHERE objective_id = ? AND kind = ? AND key = ?`,
			rec.ObjectiveID, string(rec.Kind), rec.Key).Scan(&n); err != nil {
			return model.Record{}, 0, err
		}
		if n > 0 {
			return model.Record{}, 0, fmt.Errorf("%w: record key %s/%s/%s", ErrExists, rec.ObjectiveID, rec.Kind, rec.Key)
		}
	}
	now := t.Now()
	rec.Rev = 1
	rec.Data = json.RawMessage(data)
	rec.CreatedAt, rec.UpdatedAt, rec.UpdatedBy = now, now, actor
	ts := fmtTime(now)
	if _, err := t.exec(`INSERT INTO records(`+recordCols+`) VALUES(?,?,?,?,?,?,?,?,?,?)`,
		rec.ID, string(rec.Kind), rec.ObjectiveID, nullStr(rec.Key), 1, rec.State, data, ts, ts, actor); err != nil {
		return model.Record{}, 0, err
	}
	seq, err := t.writeRevision(rec, model.EvRecordCreated, actor, requestID)
	if err != nil {
		return model.Record{}, 0, err
	}
	return rec, seq, nil
}

func (t *Tx) writeRevision(rec model.Record, evType, actor, requestID string) (int64, error) {
	payload, _ := json.Marshal(map[string]any{"kind": rec.Kind, "state": rec.State, "key": rec.Key})
	seq, err := t.AppendEvent(model.Event{
		ObjectiveID: rec.ObjectiveID, Type: evType, RecordID: rec.ID, RecordRev: rec.Rev,
		Actor: actor, RequestID: requestID, Payload: payload, At: rec.UpdatedAt,
	})
	if err != nil {
		return 0, err
	}
	if _, err := t.exec(`INSERT INTO revisions(record_id, rev, state, data, actor, request_id, event_seq, created_at)
		VALUES(?,?,?,?,?,?,?,?)`, rec.ID, rec.Rev, rec.State, string(rec.Data), actor, requestID, seq, fmtTime(rec.UpdatedAt)); err != nil {
		return 0, err
	}
	return seq, nil
}

// UpdateRecord writes rev+1 of record id with the given state and data,
// plus a revision row and a record.updated event. An empty state keeps the
// current state; nil/empty data keeps the current data. If expectedRev >= 0
// and differs from the current rev it returns *RevConflict and changes
// nothing; expectedRev < 0 skips the check. Returns ErrNotFound if id does
// not exist. Returns the new record and the event seq.
func (t *Tx) UpdateRecord(id string, expectedRev int, state string, data json.RawMessage, actor, requestID string) (model.Record, int64, error) {
	if err := t.writable(); err != nil {
		return model.Record{}, 0, err
	}
	cur, err := t.GetRecord(id)
	if err != nil {
		return model.Record{}, 0, err
	}
	if expectedRev >= 0 && expectedRev != cur.Rev {
		return model.Record{}, 0, &RevConflict{ID: id, Expected: expectedRev, Actual: cur.Rev}
	}
	if state != "" {
		cur.State = state
	}
	if len(data) > 0 {
		d, err := normJSON(data)
		if err != nil {
			return model.Record{}, 0, err
		}
		cur.Data = json.RawMessage(d)
	}
	now := t.Now()
	cur.Rev++
	cur.UpdatedAt, cur.UpdatedBy = now, actor
	res, err := t.exec(`UPDATE records SET rev = ?, state = ?, data = ?, updated_at = ?, updated_by = ? WHERE id = ? AND rev = ?`,
		cur.Rev, cur.State, string(cur.Data), fmtTime(now), actor, id, cur.Rev-1)
	if err != nil {
		return model.Record{}, 0, err
	}
	if n, _ := res.RowsAffected(); n != 1 {
		return model.Record{}, 0, &RevConflict{ID: id, Expected: cur.Rev - 1, Actual: -1}
	}
	seq, err := t.writeRevision(cur, model.EvRecordUpdated, actor, requestID)
	if err != nil {
		return model.Record{}, 0, err
	}
	return cur, seq, nil
}

// GetRecord returns the current record id, or ErrNotFound.
func (t *Tx) GetRecord(id string) (model.Record, error) {
	r, err := scanRecord(t.queryRow(`SELECT `+recordCols+` FROM records WHERE id = ?`, id))
	if errors.Is(err, sql.ErrNoRows) {
		return r, fmt.Errorf("%w: record %s", ErrNotFound, id)
	}
	return r, err
}

// GetRecordByKey returns the record with natural key (objectiveID, kind,
// key), or ErrNotFound.
func (t *Tx) GetRecordByKey(objectiveID string, kind model.Kind, key string) (model.Record, error) {
	r, err := scanRecord(t.queryRow(`SELECT `+recordCols+` FROM records WHERE objective_id = ? AND kind = ? AND key = ?`,
		objectiveID, string(kind), key))
	if errors.Is(err, sql.ErrNoRows) {
		return r, fmt.Errorf("%w: record key %s/%s/%s", ErrNotFound, objectiveID, kind, key)
	}
	return r, err
}

// ListRecords returns the current records of objectiveID ("" = all
// objectives), optionally restricted to kinds, ordered by (created_at, id).
func (t *Tx) ListRecords(objectiveID string, kinds ...model.Kind) ([]model.Record, error) {
	var (
		where []string
		args  []any
	)
	if objectiveID != "" {
		where = append(where, "objective_id = ?")
		args = append(args, objectiveID)
	}
	if len(kinds) > 0 {
		ph := make([]string, len(kinds))
		for i, k := range kinds {
			ph[i] = "?"
			args = append(args, string(k))
		}
		where = append(where, "kind IN ("+strings.Join(ph, ",")+")")
	}
	q := `SELECT ` + recordCols + ` FROM records`
	if len(where) > 0 {
		q += " WHERE " + strings.Join(where, " AND ")
	}
	q += " ORDER BY created_at, id"
	return t.listRecords(q, args...)
}

// ListObjectives returns all objective records ordered by (created_at, id).
func (t *Tx) ListObjectives() ([]model.Record, error) {
	return t.listRecords(`SELECT `+recordCols+` FROM records WHERE kind = ? ORDER BY created_at, id`, string(model.KindObjective))
}

func (t *Tx) listRecords(q string, args ...any) ([]model.Record, error) {
	rows, err := t.query(q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []model.Record{}
	for rows.Next() {
		r, err := scanRecord(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

const revisionCols = `record_id, rev, state, data, actor, request_id, event_seq, created_at`

func scanRevision(s scanner) (model.Revision, error) {
	var (
		r             model.Revision
		data, created string
	)
	if err := s.Scan(&r.RecordID, &r.Rev, &r.State, &data, &r.Actor, &r.RequestID, &r.EventSeq, &created); err != nil {
		return r, err
	}
	r.Data = json.RawMessage(data)
	var err error
	r.CreatedAt, err = parseTime(created)
	return r, err
}

// Revisions returns every revision of recordID in rev order (empty if the
// record does not exist).
func (t *Tx) Revisions(recordID string) ([]model.Revision, error) {
	rows, err := t.query(`SELECT `+revisionCols+` FROM revisions WHERE record_id = ? ORDER BY rev`, recordID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []model.Revision{}
	for rows.Next() {
		r, err := scanRevision(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

// GetRevision returns revision rev of record id, or ErrNotFound.
func (t *Tx) GetRevision(id string, rev int) (model.Revision, error) {
	r, err := scanRevision(t.queryRow(`SELECT `+revisionCols+` FROM revisions WHERE record_id = ? AND rev = ?`, id, rev))
	if errors.Is(err, sql.ErrNoRows) {
		return r, fmt.Errorf("%w: revision %s@%d", ErrNotFound, id, rev)
	}
	return r, err
}
