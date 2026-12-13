// Package board holds Accord's pure judgments over a snapshot of one
// objective: approval currency, baseline/plan/candidate/evidence currency,
// per-criterion acceptance, readiness, phase derivation and the six views.
//
// Everything here is a pure function of the State passed to Load: no I/O, no
// database, no clock. The coordinator uses the same functions both to render
// views and to make gate decisions, so a view can never disagree with a gate.
//
// Load decodes every record's Data exactly once; accessors return small typed
// wrappers ({Rec, Data}) so callers never re-decode JSON. A Board is
// read-only after Load and safe for concurrent use.
package board

import (
	"bytes"
	"encoding/json"
	"fmt"
	"sort"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// State is the snapshot a Board is computed from.
type State struct {
	Objective   model.Record
	Records     []model.Record // all records of the objective (any kind), current revisions
	Assignments []model.Assignment
	Jobs        []model.Job
	Attempts    []model.Attempt // optional
	Cursor      int64           // event seq the snapshot corresponds to
	Limits      model.Limits    // resolved limits (for showing rounds x/y)
}

// Typed wrappers: the current record plus its decoded Data.
type (
	Criterion struct {
		Rec  model.Record    `json:"record"`
		Data model.Criterion `json:"data"`
	}
	Brief struct {
		Rec  model.Record `json:"record"`
		Data model.Brief  `json:"data"`
	}
	Section struct {
		Rec  model.Record  `json:"record"`
		Data model.Section `json:"data"`
	}
	Baseline struct {
		Rec  model.Record   `json:"record"`
		Data model.Baseline `json:"data"`
	}
	Plan struct {
		Rec  model.Record `json:"record"`
		Data model.Plan   `json:"data"`
	}
	Approval struct {
		Rec  model.Record   `json:"record"`
		Data model.Approval `json:"data"`
	}
	Task struct {
		Rec  model.Record `json:"record"`
		Data model.Task   `json:"data"`
	}
	Finding struct {
		Rec  model.Record  `json:"record"`
		Data model.Finding `json:"data"`
	}
	Evidence struct {
		Rec  model.Record   `json:"record"`
		Data model.Evidence `json:"data"`
	}
	Question struct {
		Rec  model.Record   `json:"record"`
		Data model.Question `json:"data"`
	}
	Candidate struct {
		Rec  model.Record    `json:"record"`
		Data model.Candidate `json:"data"`
	}
	Exception struct {
		Rec  model.Record    `json:"record"`
		Data model.Exception `json:"data"`
	}
)

// Board is the decoded, indexed snapshot. Construct it with Load.
type Board struct {
	s      State
	obj    model.Objective
	byID   map[string]model.Record
	kindOf map[string]model.Kind

	criteria   []Criterion
	briefs     []Brief
	sections   []Section
	baselines  []Baseline
	plans      []Plan
	approvals  []Approval
	tasks      []Task
	findings   []Finding
	evidence   []Evidence
	questions  []Question
	candidates []Candidate
	exceptions []Exception

	idx         map[string]int // record ID -> index within its kind's slice
	assignments map[string]model.Assignment
	attemptsBy  map[string][]model.Attempt // job ID -> attempts (by N)
}

func decode[T any](r model.Record) (T, error) {
	var v T
	d := bytes.TrimSpace(r.Data)
	if len(d) == 0 || bytes.Equal(d, []byte("null")) {
		return v, fmt.Errorf("board: record %s (%s): empty data", r.ID, r.Kind)
	}
	if err := json.Unmarshal(d, &v); err != nil {
		return v, fmt.Errorf("board: record %s (%s): malformed data: %w", r.ID, r.Kind, err)
	}
	return v, nil
}

func less(a, b model.Record) bool {
	if !a.CreatedAt.Equal(b.CreatedAt) {
		return a.CreatedAt.Before(b.CreatedAt)
	}
	return a.ID < b.ID
}

// Load validates and decodes the snapshot. It fails if the objective record
// is missing or not an objective, if any record belongs to another objective,
// has an empty or duplicate ID, an unknown kind, or Data that does not decode
// into its kind's model type.
func Load(s State) (*Board, error) {
	o := s.Objective
	if o.ID == "" || o.Kind != model.KindObjective {
		return nil, fmt.Errorf("board: objective record missing or of kind %q", o.Kind)
	}
	obj, err := decode[model.Objective](o)
	if err != nil {
		return nil, err
	}
	b := &Board{
		s: s, obj: obj,
		byID:        map[string]model.Record{o.ID: o},
		kindOf:      map[string]model.Kind{o.ID: model.KindObjective},
		idx:         map[string]int{},
		assignments: map[string]model.Assignment{},
		attemptsBy:  map[string][]model.Attempt{},
	}
	recs := make([]model.Record, 0, len(s.Records))
	for _, r := range s.Records {
		if r.ID == o.ID && r.Kind == model.KindObjective {
			continue // tolerate the objective record also being listed
		}
		if r.ID == "" {
			return nil, fmt.Errorf("board: record of kind %q with empty ID", r.Kind)
		}
		if r.ObjectiveID != o.ID {
			return nil, fmt.Errorf("board: record %s belongs to objective %q, not %q", r.ID, r.ObjectiveID, o.ID)
		}
		if _, dup := b.byID[r.ID]; dup {
			return nil, fmt.Errorf("board: duplicate record ID %s", r.ID)
		}
		b.byID[r.ID] = r
		b.kindOf[r.ID] = r.Kind
		recs = append(recs, r)
	}
	sort.SliceStable(recs, func(i, j int) bool { return less(recs[i], recs[j]) })

	for _, r := range recs {
		var err error
		switch r.Kind {
		case model.KindCriterion:
			err = add(b, &b.criteria, r, func(r model.Record, d model.Criterion) Criterion { return Criterion{r, d} })
		case model.KindBrief:
			err = add(b, &b.briefs, r, func(r model.Record, d model.Brief) Brief { return Brief{r, d} })
		case model.KindSection:
			err = add(b, &b.sections, r, func(r model.Record, d model.Section) Section { return Section{r, d} })
		case model.KindBaseline:
			err = add(b, &b.baselines, r, func(r model.Record, d model.Baseline) Baseline { return Baseline{r, d} })
		case model.KindPlan:
			err = add(b, &b.plans, r, func(r model.Record, d model.Plan) Plan { return Plan{r, d} })
		case model.KindApproval:
			err = add(b, &b.approvals, r, func(r model.Record, d model.Approval) Approval { return Approval{r, d} })
		case model.KindTask:
			err = add(b, &b.tasks, r, func(r model.Record, d model.Task) Task { return Task{r, d} })
		case model.KindFinding:
			err = add(b, &b.findings, r, func(r model.Record, d model.Finding) Finding { return Finding{r, d} })
		case model.KindEvidence:
			err = add(b, &b.evidence, r, func(r model.Record, d model.Evidence) Evidence { return Evidence{r, d} })
		case model.KindQuestion:
			err = add(b, &b.questions, r, func(r model.Record, d model.Question) Question { return Question{r, d} })
		case model.KindCandidate:
			err = add(b, &b.candidates, r, func(r model.Record, d model.Candidate) Candidate { return Candidate{r, d} })
		case model.KindException:
			err = add(b, &b.exceptions, r, func(r model.Record, d model.Exception) Exception { return Exception{r, d} })
		default:
			err = fmt.Errorf("board: record %s has unknown kind %q", r.ID, r.Kind)
		}
		if err != nil {
			return nil, err
		}
	}
	for _, a := range s.Assignments {
		b.assignments[a.ID] = a
	}
	for _, at := range s.Attempts {
		b.attemptsBy[at.JobID] = append(b.attemptsBy[at.JobID], at)
	}
	for _, list := range b.attemptsBy {
		sort.SliceStable(list, func(i, j int) bool { return list[i].N < list[j].N })
	}
	return b, nil
}

func add[D any, W any](b *Board, dst *[]W, r model.Record, wrap func(model.Record, D) W) error {
	d, err := decode[D](r)
	if err != nil {
		return err
	}
	b.idx[r.ID] = len(*dst)
	*dst = append(*dst, wrap(r, d))
	return nil
}

func lookup[W any](b *Board, list []W, id string, kind model.Kind) (W, bool) {
	var zero W
	if b.kindOf[id] != kind {
		return zero, false
	}
	i, ok := b.idx[id]
	if !ok {
		return zero, false
	}
	return list[i], true
}

// ---------------------------------------------------------------- accessors

// Objective returns the objective record; ObjectiveData its decoded data.
func (b *Board) Objective() model.Record                  { return b.s.Objective }
func (b *Board) ObjectiveData() model.Objective           { return b.obj }
func (b *Board) Cursor() int64                            { return b.s.Cursor }
func (b *Board) Limits() model.Limits                     { return b.s.Limits }
func (b *Board) Assignments() []model.Assignment          { return b.s.Assignments }
func (b *Board) Jobs() []model.Job                        { return b.s.Jobs }
func (b *Board) Attempts() []model.Attempt                { return b.s.Attempts }
func (b *Board) AttemptsFor(jobID string) []model.Attempt { return b.attemptsBy[jobID] }

// Assignment looks up an assignment by ID.
func (b *Board) Assignment(id string) (model.Assignment, bool) {
	a, ok := b.assignments[id]
	return a, ok
}

// Record returns any record of the snapshot (including the objective) by ID.
func (b *Board) Record(id string) (model.Record, bool) {
	r, ok := b.byID[id]
	return r, ok
}

// All list accessors return records ordered by (created_at, id).

func (b *Board) Criteria() []Criterion   { return b.criteria }
func (b *Board) Sections() []Section     { return b.sections }
func (b *Board) Baselines() []Baseline   { return b.baselines }
func (b *Board) Plans() []Plan           { return b.plans }
func (b *Board) Approvals() []Approval   { return b.approvals }
func (b *Board) Tasks() []Task           { return b.tasks }
func (b *Board) Findings() []Finding     { return b.findings }
func (b *Board) Evidence() []Evidence    { return b.evidence }
func (b *Board) Questions() []Question   { return b.questions }
func (b *Board) Candidates() []Candidate { return b.candidates }
func (b *Board) Exceptions() []Exception { return b.exceptions }
func (b *Board) Briefs() []Brief         { return b.briefs }

func (b *Board) CriterionByID(id string) (Criterion, bool) {
	return lookup(b, b.criteria, id, model.KindCriterion)
}
func (b *Board) SectionByID(id string) (Section, bool) {
	return lookup(b, b.sections, id, model.KindSection)
}
func (b *Board) BaselineByID(id string) (Baseline, bool) {
	return lookup(b, b.baselines, id, model.KindBaseline)
}
func (b *Board) PlanByID(id string) (Plan, bool) { return lookup(b, b.plans, id, model.KindPlan) }
func (b *Board) ApprovalByID(id string) (Approval, bool) {
	return lookup(b, b.approvals, id, model.KindApproval)
}
func (b *Board) TaskByID(id string) (Task, bool) { return lookup(b, b.tasks, id, model.KindTask) }
func (b *Board) FindingByID(id string) (Finding, bool) {
	return lookup(b, b.findings, id, model.KindFinding)
}
func (b *Board) EvidenceByID(id string) (Evidence, bool) {
	return lookup(b, b.evidence, id, model.KindEvidence)
}
func (b *Board) QuestionByID(id string) (Question, bool) {
	return lookup(b, b.questions, id, model.KindQuestion)
}
func (b *Board) CandidateByID(id string) (Candidate, bool) {
	return lookup(b, b.candidates, id, model.KindCandidate)
}
func (b *Board) ExceptionByID(id string) (Exception, bool) {
	return lookup(b, b.exceptions, id, model.KindException)
}

// ActiveCriteria returns criteria in state active (removed ones are ignored
// everywhere in acceptance and readiness).
func (b *Board) ActiveCriteria() []Criterion {
	var out []Criterion
	for _, c := range b.criteria {
		if c.Rec.State == model.CritActive {
			out = append(out, c)
		}
	}
	return out
}

// CurrentSections returns sections not in state removed.
func (b *Board) CurrentSections() []Section {
	var out []Section
	for _, s := range b.sections {
		if s.Rec.State != model.SectionRemoved {
			out = append(out, s)
		}
	}
	return out
}

// SectionByKey returns the section with the given natural key.
func (b *Board) SectionByKey(key string) (Section, bool) {
	for _, s := range b.sections {
		if s.Rec.Key == key {
			return s, true
		}
	}
	return Section{}, false
}

// Brief returns the newest brief record (any state).
func (b *Board) Brief() (Brief, bool) {
	if len(b.briefs) == 0 {
		return Brief{}, false
	}
	return b.briefs[len(b.briefs)-1], true
}

// HasCurrentBrief reports whether the newest brief is in state current
// (an assumption-routed finding may invalidate it).
func (b *Board) HasCurrentBrief() bool {
	br, ok := b.Brief()
	return ok && br.Rec.State == model.BriefCurrent
}

func newestBy[W any](list []W, round func(W) int, rec func(W) model.Record) (W, bool) {
	var best W
	found := false
	for _, w := range list {
		if !found || round(w) > round(best) || (round(w) == round(best) && !less(rec(w), rec(best))) {
			best, found = w, true
		}
	}
	return best, found
}

// LatestBaseline returns the baseline with the highest round (ties: newest).
func (b *Board) LatestBaseline() (Baseline, bool) {
	return newestBy(b.baselines, func(x Baseline) int { return x.Data.Round }, func(x Baseline) model.Record { return x.Rec })
}

// LatestPlan returns the plan with the highest round (ties: newest).
func (b *Board) LatestPlan() (Plan, bool) {
	return newestBy(b.plans, func(x Plan) int { return x.Data.Round }, func(x Plan) model.Record { return x.Rec })
}

// ApprovalsFor returns every approval (any verdict/state) whose target is id.
func (b *Board) ApprovalsFor(targetID string) []Approval {
	var out []Approval
	for _, a := range b.approvals {
		if a.Data.Target.ID == targetID {
			out = append(out, a)
		}
	}
	return out
}

// EvidenceFor returns all evidence (current or stale) for a criterion ID.
func (b *Board) EvidenceFor(criterionID string) []Evidence {
	var out []Evidence
	for _, e := range b.evidence {
		if e.Data.Criterion.ID == criterionID {
			out = append(out, e)
		}
	}
	return out
}

// LinkedTasks returns the non-cancelled tasks that serve a criterion.
func (b *Board) LinkedTasks(criterionID string) []Task {
	var out []Task
	for _, t := range b.tasks {
		if t.Rec.State != model.TaskCancelled && contains(t.Data.Criteria, criterionID) {
			out = append(out, t)
		}
	}
	return out
}

// LiveTasks returns all non-cancelled tasks.
func (b *Board) LiveTasks() []Task {
	var out []Task
	for _, t := range b.tasks {
		if t.Rec.State != model.TaskCancelled {
			out = append(out, t)
		}
	}
	return out
}

// AcceptedExceptions returns exceptions in state accepted.
func (b *Board) AcceptedExceptions() []Exception {
	var out []Exception
	for _, e := range b.exceptions {
		if e.Rec.State == model.ExceptionAccepted {
			out = append(out, e)
		}
	}
	return out
}

// ExceptionCovering returns the newest accepted exception naming the given
// criterion or finding ID.
func (b *Board) ExceptionCovering(id string) (Exception, bool) {
	ex := b.AcceptedExceptions()
	for i := len(ex) - 1; i >= 0; i-- {
		if contains(ex[i].Data.Criteria, id) || contains(ex[i].Data.Findings, id) {
			return ex[i], true
		}
	}
	return Exception{}, false
}

func contains(list []string, s string) bool {
	for _, x := range list {
		if x == s {
			return true
		}
	}
	return false
}
