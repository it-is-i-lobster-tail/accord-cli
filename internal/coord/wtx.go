package coord

import (
	"bytes"
	"encoding/json"
	"fmt"
	"strconv"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// wtx is the state of one coordinator write transaction.
type wtx struct {
	c     *Coordinator
	tx    *store.Tx
	reqID string
	actor model.Actor
	asg   *model.Assignment // reporting agent's assignment (nil for the user / coordinator)
	objID string

	derived int // counter for coordinator-authored record/sub IDs
	refs    []model.Ref
	refSeen map[string]int
	jobs    []string

	blocked string // set by advance when a required assignment is impossible
}

func (c *Coordinator) newW(tx *store.Tx, reqID string) *wtx {
	return &wtx{c: c, tx: tx, reqID: reqID, refSeen: map[string]int{}}
}

func (w *wtx) actorString() string { return w.actor.String() }

// changeID is the deterministic ID of the sub-th record created by change i.
func (w *wtx) changeID(kind model.Kind, i, sub int) string {
	return model.IDPrefix[kind] + "_" + hash16(w.reqID+"/"+strconv.Itoa(i)+"/"+strconv.Itoa(sub))
}

// derivedID is the deterministic ID of the next coordinator-authored record
// (or assignment/job sub-object) in this transaction.
func (w *wtx) derivedID(prefix string) string {
	w.derived++
	return prefix + "_" + hash16(w.reqID+"/derive/"+strconv.Itoa(w.derived))
}

func (w *wtx) noteRef(r model.Record) {
	if i, ok := w.refSeen[r.ID]; ok {
		w.refs[i].Rev = r.Rev
		return
	}
	w.refSeen[r.ID] = len(w.refs)
	w.refs = append(w.refs, model.Ref{ID: r.ID, Rev: r.Rev})
}

func (w *wtx) noteJob(id string) {
	if !contains(w.jobs, id) {
		w.jobs = append(w.jobs, id)
	}
}

// create inserts a record of the current objective.
func (w *wtx) create(id string, kind model.Kind, key, state string, data any, actor string) (model.Record, error) {
	rec := model.Record{ID: id, Kind: kind, ObjectiveID: w.objID, Key: key, State: state, Data: mustJSON(data)}
	if kind == model.KindObjective {
		rec.ObjectiveID = id
	}
	r, _, err := w.tx.CreateRecord(rec, actor, w.reqID)
	if err != nil {
		return r, mapErr(err)
	}
	w.noteRef(r)
	return r, nil
}

// update writes a new revision. data nil keeps the data; state "" keeps the state.
func (w *wtx) update(id string, state string, data any, actor string) (model.Record, error) {
	var raw json.RawMessage
	if data != nil {
		raw = mustJSON(data)
	}
	r, _, err := w.tx.UpdateRecord(id, -1, state, raw, actor, w.reqID)
	if err != nil {
		return r, mapErr(err)
	}
	w.noteRef(r)
	return r, nil
}

// event appends an application event for the current objective.
func (w *wtx) event(typ, recordID string, rev int, actor string, payload any) error {
	e := model.Event{ObjectiveID: w.objID, Type: typ, RecordID: recordID, RecordRev: rev, Actor: actor, RequestID: w.reqID}
	if payload != nil {
		e.Payload = mustJSON(payload)
	}
	_, err := w.tx.AppendEvent(e)
	return err
}

// board loads the current objective's board from inside the transaction.
func (w *wtx) board() (*board.Board, error) {
	return loadBoard(w.tx, w.c.cfg, w.objID, false)
}

// loadBoard builds a board for objectiveID from tx.
func loadBoard(tx *store.Tx, cfg model.Config, objectiveID string, withAttempts bool) (*board.Board, error) {
	obj, err := tx.GetRecord(objectiveID)
	if err != nil {
		return nil, err
	}
	if obj.Kind != model.KindObjective {
		return nil, fmt.Errorf("%w: objective %s", store.ErrNotFound, objectiveID)
	}
	recs, err := tx.ListRecords(objectiveID)
	if err != nil {
		return nil, err
	}
	asg, err := tx.ListAssignments(objectiveID)
	if err != nil {
		return nil, err
	}
	jobs, err := tx.ListJobs(objectiveID)
	if err != nil {
		return nil, err
	}
	var attempts []model.Attempt
	if withAttempts {
		for _, j := range jobs {
			as, err := tx.ListAttemptsByJob(j.ID)
			if err != nil {
				return nil, err
			}
			attempts = append(attempts, as...)
		}
	}
	seq, err := tx.MaxSeq()
	if err != nil {
		return nil, err
	}
	var od model.Objective
	_ = json.Unmarshal(obj.Data, &od)
	lim := resolveConfig(cfg, od.Overrides).Limits
	return board.Load(board.State{Objective: obj, Records: recs, Assignments: asg, Jobs: jobs, Attempts: attempts,
		Cursor: seq, Limits: lim})
}

// objective returns the current objective record and its decoded data.
func (w *wtx) objective() (model.Record, model.Objective, error) {
	r, err := w.tx.GetRecord(w.objID)
	if err != nil {
		return r, model.Objective{}, mapErr(err)
	}
	var od model.Objective
	if err := json.Unmarshal(r.Data, &od); err != nil {
		return r, od, err
	}
	return r, od, nil
}

func (w *wtx) config() (model.Config, error) {
	_, od, err := w.objective()
	if err != nil {
		return model.Config{}, err
	}
	return resolveConfig(w.c.cfg, od.Overrides), nil
}

// setObjective writes the objective record if its state or data changes and
// emits objective.phase / objective.status events on change only.
func (w *wtx) setObjective(state string, actor string, mutate func(*model.Objective)) error {
	cur, od, err := w.objective()
	if err != nil {
		return err
	}
	before := mustJSON(od)
	old := od
	if mutate != nil {
		mutate(&od)
	}
	if state == "" {
		state = cur.State
	}
	after := mustJSON(od)
	if state == cur.State && bytes.Equal(before, after) {
		return nil
	}
	r, err := w.update(w.objID, state, od, actor)
	if err != nil {
		return err
	}
	if old.Phase != od.Phase {
		if err := w.event(model.EvPhaseChanged, w.objID, r.Rev, actor, map[string]any{"from": old.Phase, "to": od.Phase}); err != nil {
			return err
		}
	}
	if cur.State != state || old.StatusReason != od.StatusReason {
		if err := w.event(model.EvStatusChanged, w.objID, r.Rev, actor,
			map[string]any{"from": cur.State, "to": state, "reason": od.StatusReason}); err != nil {
			return err
		}
	}
	return nil
}

// decodeRec decodes a record's data into T.
func decodeRec[T any](r model.Record) (T, error) {
	var v T
	err := json.Unmarshal(r.Data, &v)
	return v, err
}
