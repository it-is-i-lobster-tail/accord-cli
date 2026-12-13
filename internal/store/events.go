package store

import (
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// DefaultEventsLimit is used by EventsAfter when limit <= 0.
const DefaultEventsLimit = 1000

// AppendEvent appends e to the event log and returns its seq (e.Seq is
// ignored). A zero e.At is set to the DB clock. Type and Actor are required.
func (t *Tx) AppendEvent(e model.Event) (int64, error) {
	if err := t.writable(); err != nil {
		return 0, err
	}
	if e.Type == "" || e.Actor == "" {
		return 0, fmt.Errorf("store: AppendEvent: type and actor are required")
	}
	if len(e.Payload) > 0 && !json.Valid(e.Payload) {
		return 0, fmt.Errorf("store: AppendEvent: payload is not valid JSON")
	}
	if e.At.IsZero() {
		e.At = t.Now()
	}
	res, err := t.exec(`INSERT INTO events(objective_id, type, record_id, record_rev, actor, request_id, payload, at)
		VALUES(?,?,?,?,?,?,?,?)`, e.ObjectiveID, e.Type, e.RecordID, e.RecordRev, e.Actor, e.RequestID,
		nullJSON(e.Payload), fmtTime(e.At))
	if err != nil {
		return 0, err
	}
	return res.LastInsertId()
}

// MaxSeq returns the newest event seq visible in this tx (0 if none).
func (t *Tx) MaxSeq() (int64, error) {
	var seq int64
	err := t.queryRow(`SELECT COALESCE(MAX(seq), 0) FROM events`).Scan(&seq)
	return seq, err
}

// EventsAfter returns events with seq > after, ascending, for objectiveID
// ("" = all events), at most limit (<= 0 means DefaultEventsLimit). more
// reports whether further matching events exist beyond the returned page.
func (t *Tx) EventsAfter(objectiveID string, after int64, limit int) ([]model.Event, bool, error) {
	if limit <= 0 {
		limit = DefaultEventsLimit
	}
	q := `SELECT seq, objective_id, type, record_id, record_rev, actor, request_id, payload, at FROM events WHERE seq > ?`
	args := []any{after}
	if objectiveID != "" {
		q += ` AND objective_id = ?`
		args = append(args, objectiveID)
	}
	q += ` ORDER BY seq LIMIT ?`
	args = append(args, limit+1)
	rows, err := t.query(q, args...)
	if err != nil {
		return nil, false, err
	}
	defer rows.Close()
	out := []model.Event{}
	for rows.Next() {
		var (
			e       model.Event
			payload sql.NullString
			at      string
		)
		if err := rows.Scan(&e.Seq, &e.ObjectiveID, &e.Type, &e.RecordID, &e.RecordRev, &e.Actor, &e.RequestID, &payload, &at); err != nil {
			return nil, false, err
		}
		e.Payload = rawJSON(payload)
		if e.At, err = parseTime(at); err != nil {
			return nil, false, err
		}
		out = append(out, e)
	}
	if err := rows.Err(); err != nil {
		return nil, false, err
	}
	more := len(out) > limit
	if more {
		out = out[:limit]
	}
	return out, more, nil
}

// ---------------------------------------------------------------- receipts

// GetReceipt looks up the receipt for requestID. found is false (and err
// nil) if there is none.
func (t *Tx) GetReceipt(requestID string) (actor, contentHash string, receiptJSON []byte, found bool, err error) {
	var rec string
	err = t.queryRow(`SELECT actor, content_hash, receipt FROM receipts WHERE request_id = ?`, requestID).
		Scan(&actor, &contentHash, &rec)
	if errors.Is(err, sql.ErrNoRows) {
		return "", "", nil, false, nil
	}
	if err != nil {
		return "", "", nil, false, err
	}
	return actor, contentHash, []byte(rec), true, nil
}

// PutReceipt stores the receipt for requestID. Returns ErrExists if one is
// already stored (receipts are written once).
func (t *Tx) PutReceipt(requestID, actor, contentHash string, receiptJSON []byte) error {
	if err := t.writable(); err != nil {
		return err
	}
	if requestID == "" {
		return fmt.Errorf("store: PutReceipt: empty request_id")
	}
	if !json.Valid(receiptJSON) {
		return fmt.Errorf("store: PutReceipt: receipt is not valid JSON")
	}
	res, err := t.exec(`INSERT OR IGNORE INTO receipts(request_id, actor, content_hash, receipt, created_at) VALUES(?,?,?,?,?)`,
		requestID, actor, contentHash, string(receiptJSON), fmtTime(t.Now()))
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return fmt.Errorf("%w: receipt %s", ErrExists, requestID)
	}
	return nil
}

// ---------------------------------------------------------------- cursors

// GetCursor returns consumer's cursor. found is false (err nil) if missing.
func (t *Tx) GetCursor(consumer string) (objectiveID string, lastSeq int64, found bool, err error) {
	err = t.queryRow(`SELECT objective_id, last_seq FROM cursors WHERE consumer = ?`, consumer).Scan(&objectiveID, &lastSeq)
	if errors.Is(err, sql.ErrNoRows) {
		return "", 0, false, nil
	}
	if err != nil {
		return "", 0, false, err
	}
	return objectiveID, lastSeq, true, nil
}

// AdvanceCursor sets consumer's cursor to max(last, min(seq, MaxSeq)) and
// returns the resulting position. A missing cursor is created with scope
// objectiveID ("" = all objectives) and last = 0 before advancing, so
// AdvanceCursor(c, obj, 0) just ensures the cursor exists. If the cursor
// exists with a different scope it returns ErrCursorScope and changes
// nothing. Never moves a cursor backwards.
func (t *Tx) AdvanceCursor(consumer, objectiveID string, seq int64) (int64, error) {
	if err := t.writable(); err != nil {
		return 0, err
	}
	if consumer == "" {
		return 0, fmt.Errorf("store: AdvanceCursor: empty consumer")
	}
	scope, last, found, err := t.GetCursor(consumer)
	if err != nil {
		return 0, err
	}
	if found && scope != objectiveID {
		return 0, fmt.Errorf("%w: consumer %s has scope %q, not %q", ErrCursorScope, consumer, scope, objectiveID)
	}
	newest, err := t.MaxSeq()
	if err != nil {
		return 0, err
	}
	next := min(seq, newest)
	if next < last {
		next = last
	}
	if next < 0 {
		next = 0
	}
	now := fmtTime(t.Now())
	if !found {
		_, err = t.exec(`INSERT INTO cursors(consumer, objective_id, last_seq, updated_at) VALUES(?,?,?,?)`,
			consumer, objectiveID, next, now)
	} else if next != last {
		_, err = t.exec(`UPDATE cursors SET last_seq = ?, updated_at = ? WHERE consumer = ?`, next, now, consumer)
	}
	if err != nil {
		return 0, err
	}
	return next, nil
}
