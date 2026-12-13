package sched

import (
	"encoding/json"
	"fmt"
	"sort"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// jobContext is everything an executor knows about its job: the snapshot it
// was computed from (with its cursor), the resolved subject records and the
// prepared workspace. Prompt building and report translation are pure
// functions of it.
type jobContext struct {
	job     model.Job
	attempt model.Attempt
	asg     model.Assignment
	cfg     model.Config
	persona model.Persona

	snap *api.Snapshot
	ix   *snapIndex

	objRec model.Record
	obj    model.Objective

	// Subject records (set per job kind).
	task      *model.Record // implement, review
	baseline  *model.Record // challenge: the baseline judged; others: the current approved baseline
	plan      *model.Record // plan_check
	candidate *model.Record // verify

	// feedback describes the previous attempt's failure (e.g. invalid output).
	feedback string

	// lookup returns a historical revision when a pinned ref is not the
	// current revision in the snapshot. May be nil.
	lookup func(id string, rev int) (model.Revision, error)

	ws *workspace
}

// snapIndex indexes a snapshot's records.
type snapIndex struct {
	byID   map[string]model.Record
	byKind map[model.Kind][]model.Record // snapshot order (created_at, id)
}

func newSnapIndex(snap *api.Snapshot) *snapIndex {
	ix := &snapIndex{byID: map[string]model.Record{}, byKind: map[model.Kind][]model.Record{}}
	for _, r := range snap.Records {
		ix.byID[r.ID] = r
		ix.byKind[r.Kind] = append(ix.byKind[r.Kind], r)
	}
	return ix
}

func (ix *snapIndex) get(id string) (model.Record, bool) {
	r, ok := ix.byID[id]
	return r, ok
}

func (ix *snapIndex) kind(k model.Kind, states ...string) []model.Record {
	if len(states) == 0 {
		return ix.byKind[k]
	}
	var out []model.Record
	for _, r := range ix.byKind[k] {
		for _, s := range states {
			if r.State == s {
				out = append(out, r)
				break
			}
		}
	}
	return out
}

// decode unmarshals a record's data; malformed data yields the zero value.
func decode[T any](r model.Record) T {
	var v T
	_ = json.Unmarshal(r.Data, &v)
	return v
}

func decodeRaw[T any](data json.RawMessage) T {
	var v T
	_ = json.Unmarshal(data, &v)
	return v
}

func roundOf(r model.Record) int {
	switch r.Kind {
	case model.KindBaseline:
		return decode[model.Baseline](r).Round
	case model.KindPlan:
		return decode[model.Plan](r).Round
	}
	return 0
}

// latest returns the newest record of kind (highest round, then creation
// order) among the given states (all if none), or nil.
func (ix *snapIndex) latest(k model.Kind, states ...string) *model.Record {
	rs := ix.kind(k, states...)
	if len(rs) == 0 {
		return nil
	}
	best := 0
	for i := range rs {
		if roundOf(rs[i]) >= roundOf(rs[best]) {
			best = i
		}
	}
	r := rs[best]
	return &r
}

// activeCriteria returns the objective's active criteria in creation order.
func (jc *jobContext) activeCriteria() []model.Record {
	return jc.ix.kind(model.KindCriterion, model.CritActive)
}

// approvalsFor returns the approvals targeting id (any rev), oldest first.
func (jc *jobContext) approvalsFor(id string) []model.Approval {
	var out []model.Approval
	for _, r := range jc.ix.kind(model.KindApproval) {
		a := decode[model.Approval](r)
		if a.Target.ID == id {
			out = append(out, a)
		}
	}
	return out
}

// resolve returns the state and data of ref's exact revision: from the
// snapshot when it is current, otherwise through lookup.
func (jc *jobContext) resolve(ref model.Ref) (model.Record, bool) {
	r, ok := jc.ix.get(ref.ID)
	if ok && r.Rev == ref.Rev {
		return r, true
	}
	if jc.lookup != nil {
		if rev, err := jc.lookup(ref.ID, ref.Rev); err == nil {
			out := r
			out.ID, out.Rev, out.State, out.Data = ref.ID, rev.Rev, rev.State, rev.Data
			return out, true
		}
	}
	return r, ok // best effort: the current revision
}

// tasksInPlanOrder returns non-cancelled tasks ordered by dependencies
// (deps first), ties broken by creation order.
func topoTasks(tasks []model.Record) ([]model.Record, error) {
	pos := map[string]int{}
	for i, t := range tasks {
		pos[t.ID] = i
	}
	state := map[string]int{} // 0 new, 1 visiting, 2 done
	var out []model.Record
	var visit func(i int) error
	visit = func(i int) error {
		t := tasks[i]
		switch state[t.ID] {
		case 1:
			return fmt.Errorf("dependency cycle at task %s", t.ID)
		case 2:
			return nil
		}
		state[t.ID] = 1
		deps := append([]string(nil), decode[model.Task](t).Deps...)
		sort.Slice(deps, func(a, b int) bool { return pos[deps[a]] < pos[deps[b]] })
		for _, d := range deps {
			if j, ok := pos[d]; ok {
				if err := visit(j); err != nil {
					return err
				}
			}
		}
		state[t.ID] = 2
		out = append(out, t)
		return nil
	}
	for i := range tasks {
		if err := visit(i); err != nil {
			return nil, err
		}
	}
	return out, nil
}
