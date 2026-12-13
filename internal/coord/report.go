package coord

import (
	"bytes"
	"context"
	"encoding/json"
	"sort"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// contentHash is sha256 over canonical JSON of {actor, objective_id,
// expected, changes, note}. Ack fields (LastProcessedSeq, Consumer) are
// excluded. Canonical: every JSON object's keys sorted (encoding/json sorts
// map keys), payloads re-encoded from their decoded form, numbers kept as
// written, empty maps/payloads normalised to null.
func contentHash(actor string, req api.ReportRequest) (string, error) {
	type canonChange struct {
		Op          string `json:"op"`
		ID          string `json:"id"`
		ExpectedRev *int   `json:"expected_rev"`
		Data        any    `json:"data"`
	}
	changes := make([]canonChange, 0, len(req.Changes))
	for i, ch := range req.Changes {
		var data any
		if d := bytes.TrimSpace(ch.Data); len(d) > 0 {
			dec := json.NewDecoder(bytes.NewReader(d))
			dec.UseNumber()
			if err := dec.Decode(&data); err != nil {
				return "", api.Errorf(api.CodeInvalid, "change %d: data is not valid JSON: %v", i, err)
			}
			if dec.More() {
				return "", api.Errorf(api.CodeInvalid, "change %d: trailing data after JSON value", i)
			}
		}
		changes = append(changes, canonChange{Op: ch.Op, ID: ch.ID, ExpectedRev: ch.ExpectedRev, Data: data})
	}
	var expected map[string]int
	if len(req.Expected) > 0 {
		expected = req.Expected
	}
	body := map[string]any{
		"actor": actor, "objective_id": req.ObjectiveID, "expected": expected, "changes": changes, "note": req.Note,
	}
	b, err := json.Marshal(body)
	if err != nil {
		return "", err
	}
	return sha256Hex(b), nil
}

// Report implements the check-in protocol (ARCHITECTURE.md) in one write
// transaction: authenticate, idempotency, expected revisions, apply each
// change (permission, validation, gate), derive + advance, then the
// report.accepted event, receipt and cursor ack. Any error rolls back
// everything.
func (c *Coordinator) Report(ctx context.Context, cred api.Credential, req api.ReportRequest) (*api.Receipt, error) {
	if req.RequestID == "" {
		return nil, api.Errorf(api.CodeInvalid, "request_id is required")
	}
	var (
		out      *api.Receipt
		replayed bool
	)
	err := c.db.Write(ctx, func(tx *store.Tx) error {
		out, replayed = nil, false
		w := c.newW(tx, req.RequestID)
		// 1. Authenticate.
		actor, asg, err := authenticate(tx, cred)
		if err != nil {
			return err
		}
		w.actor, w.asg = actor, asg
		if asg != nil && req.ObjectiveID != asg.ObjectiveID {
			return api.Errorf(api.CodeForbidden, "assignment %s belongs to objective %s", asg.ID, asg.ObjectiveID)
		}
		if asg != nil && req.Consumer != "" && req.Consumer != asg.ID {
			return api.Errorf(api.CodeForbidden, "an agent may only use the consumer named by its assignment ID")
		}
		// 2. Idempotency.
		hash, err := contentHash(actor.String(), req)
		if err != nil {
			return err
		}
		_, storedHash, storedJSON, found, err := tx.GetReceipt(req.RequestID)
		if err != nil {
			return err
		}
		if found {
			if storedHash != hash {
				return api.Errorf(api.CodeRequestIDReuse, "request_id %s was already used for different content", req.RequestID)
			}
			var r api.Receipt
			if err := json.Unmarshal(storedJSON, &r); err != nil {
				return err
			}
			r.Replayed = true
			w.objID = r.ObjectiveID
			cur, err := w.ack(req, r.ObjectiveID)
			if err != nil {
				return err
			}
			if cur >= 0 {
				r.Cursor = cur
			}
			out, replayed = &r, true
			return nil
		}
		startSeq, err := tx.MaxSeq()
		if err != nil {
			return err
		}
		// The persona matrix does not depend on board state: check it first so
		// a forbidden op is reported as forbidden whatever its payload.
		for i, ch := range req.Changes {
			if err := w.permit(ch.Op); err != nil {
				return withChangeIndex(err, i, ch.Op)
			}
		}
		// Objective resolution.
		if err := w.resolveObjective(req); err != nil {
			return err
		}
		if len(req.Changes) == 1 && req.Changes[0].Op == api.OpObjectiveCreate {
			if err := w.permit(req.Changes[0].Op); err != nil {
				return err
			}
			if err := w.opObjectiveCreate(0, req.Changes[0]); err != nil {
				return err
			}
		} else {
			// 3. Expected revisions, all checked before anything is applied.
			if err := w.checkExpected(req); err != nil {
				return err
			}
			if err := w.gateObjectiveState(); err != nil {
				return err
			}
			// 4. Apply each change.
			for i, ch := range req.Changes {
				if err := w.apply(i, ch); err != nil {
					return withChangeIndex(err, i, ch.Op)
				}
			}
		}
		// 5. Derive and advance.
		if err := w.settle(); err != nil {
			return err
		}
		// 6. report.accepted, ack, receipt.
		if err := w.event(model.EvReportAccepted, "", 0, actor.String(),
			map[string]any{"changes": len(req.Changes), "note": req.Note, "records": len(w.refs), "jobs": len(w.jobs)}); err != nil {
			return err
		}
		lastSeq, err := tx.MaxSeq()
		if err != nil {
			return err
		}
		r := &api.Receipt{RequestID: req.RequestID, ObjectiveID: w.objID, Accepted: true,
			FirstSeq: startSeq + 1, LastSeq: lastSeq, Records: w.refs, Jobs: w.jobs}
		if r.Records == nil {
			r.Records = []model.Ref{}
		}
		cur, err := w.ack(req, w.objID)
		if err != nil {
			return err
		}
		if cur >= 0 {
			r.Cursor = cur
		}
		b, err := json.Marshal(r)
		if err != nil {
			return err
		}
		if err := tx.PutReceipt(req.RequestID, actor.String(), hash, b); err != nil {
			return err
		}
		out = r
		return nil
	})
	if err != nil {
		return nil, mapErr(err)
	}
	if !replayed {
		c.committed(out.ObjectiveID)
	}
	return out, nil
}

func withChangeIndex(err error, i int, op string) error {
	e, ok := mapErr(err).(*api.Error)
	if !ok {
		return err
	}
	cp := *e
	cp.Message = "change " + itoa(i) + " (" + op + "): " + e.Message
	return &cp
}

func itoa(i int) string {
	b, _ := json.Marshal(i)
	return string(b)
}

// resolveObjective validates the request's objective and sets w.objID.
func (w *wtx) resolveObjective(req api.ReportRequest) error {
	creates := 0
	for _, ch := range req.Changes {
		if ch.Op == api.OpObjectiveCreate {
			creates++
		}
	}
	if creates > 0 {
		if creates != 1 || len(req.Changes) != 1 {
			return api.Errorf(api.CodeInvalid, "objective.create must be the only change in its report")
		}
		if req.ObjectiveID != "" {
			return api.Errorf(api.CodeInvalid, "objective.create must not name an objective_id")
		}
		if len(req.Expected) > 0 {
			return api.Errorf(api.CodeInvalid, "objective.create takes no expected revisions")
		}
		return nil
	}
	if req.ObjectiveID == "" {
		return api.Errorf(api.CodeInvalid, "objective_id is required")
	}
	r, err := w.tx.GetRecord(req.ObjectiveID)
	if err != nil {
		return mapErr(err)
	}
	if r.Kind != model.KindObjective {
		return api.Errorf(api.CodeNotFound, "objective %s not found", req.ObjectiveID)
	}
	w.objID = r.ID
	return nil
}

// advisoryExpected lists user controls whose Change.ExpectedRev is ignored:
// they race with the coordinator's own phase/status updates and must never
// fail with a conflict.
var advisoryExpected = map[string]bool{
	api.OpObjectivePause: true, api.OpObjectiveResume: true, api.OpObjectiveCancel: true, api.OpJobRetry: true,
}

// checkExpected verifies Expected and every Change.ExpectedRev against the
// records as they are before the report; mismatches yield one conflict with
// details for every stale record.
func (w *wtx) checkExpected(req api.ReportRequest) error {
	want := map[string]int{}
	ids := []string{}
	add := func(id string, rev int) error {
		if prev, ok := want[id]; ok && prev != rev {
			return api.Errorf(api.CodeInvalid, "record %s is expected at two different revisions (%d, %d)", id, prev, rev)
		}
		if _, ok := want[id]; !ok {
			ids = append(ids, id)
		}
		want[id] = rev
		return nil
	}
	for id, rev := range req.Expected {
		if err := add(id, rev); err != nil {
			return err
		}
	}
	for i, ch := range req.Changes {
		if ch.ExpectedRev == nil || advisoryExpected[ch.Op] {
			continue
		}
		if ch.ID == "" {
			return api.Errorf(api.CodeInvalid, "change %d: expected_rev requires an id", i)
		}
		if err := add(ch.ID, *ch.ExpectedRev); err != nil {
			return err
		}
	}
	sort.Strings(ids)
	stale := map[string][2]int{}
	for _, id := range ids {
		r, err := w.tx.GetRecord(id)
		if err != nil {
			return mapErr(err)
		}
		if r.ObjectiveID != w.objID {
			return api.Errorf(api.CodeForbidden, "record %s belongs to another objective", id)
		}
		if r.Rev != want[id] {
			stale[id] = [2]int{want[id], r.Rev}
		}
	}
	if len(stale) > 0 {
		return conflictErr(stale)
	}
	return nil
}

// gateObjectiveState rejects changes to cancelled objectives (anyone) and to
// failed objectives (agents). The user may still act on a failed objective
// (retry a job, resume, cancel, adjust).
func (w *wtx) gateObjectiveState() error {
	r, err := w.tx.GetRecord(w.objID)
	if err != nil {
		return mapErr(err)
	}
	switch r.State {
	case model.ObjCancelled:
		return api.Errorf(api.CodeGate, "objective %s is cancelled", w.objID)
	case model.ObjFailed:
		if w.asg != nil {
			return api.Errorf(api.CodeGate, "objective %s has failed; agent reports are no longer accepted", w.objID)
		}
	}
	return nil
}

// ack applies the reporter's cursor ack. Returns the cursor position, or -1
// when the reporter has no consumer.
func (w *wtx) ack(req api.ReportRequest, objectiveID string) (int64, error) {
	consumer, scope := req.Consumer, objectiveID
	if w.asg != nil {
		consumer, scope = w.asg.ID, w.asg.ObjectiveID
	} else if consumer != "" {
		// The user's cursor keeps the scope it was created with; a cursor
		// first created by a report ack is unscoped (all objectives).
		scope = ""
		if s, _, found, err := w.tx.GetCursor(consumer); err != nil {
			return 0, err
		} else if found {
			scope = s
		}
	}
	if consumer == "" {
		return -1, nil
	}
	if req.LastProcessedSeq <= 0 {
		_, last, found, err := w.tx.GetCursor(consumer)
		if err != nil {
			return 0, err
		}
		if !found {
			return -1, nil
		}
		return last, nil
	}
	pos, err := w.tx.AdvanceCursor(consumer, scope, req.LastProcessedSeq)
	if err != nil {
		return 0, mapErr(err)
	}
	return pos, nil
}
