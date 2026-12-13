package mcp

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"sort"
	"strings"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// Ops are the user's typed operations over an api.Service. Each mutation
// builds one api.ReportRequest; updates to an existing record pin its
// current revision (ExpectedRev) unless the caller supplies one, so a
// concurrent change surfaces as api.CodeConflict instead of being
// overwritten. Both the MCP tools and the accord CLI use Ops.
type Ops struct {
	Service api.Service
	Cred    api.Credential // zero = the user
}

// Result is the outcome of a mutation. RequestID is always set (generated
// when the caller gave none), also when an error is returned, so the caller
// can retry the identical call safely after a transport failure.
type Result struct {
	RequestID string       `json:"request_id"`
	Receipt   *api.Receipt `json:"receipt,omitempty"`
}

// NewRequestID returns a fresh random request ID.
func NewRequestID() string {
	var b [12]byte
	if _, err := rand.Read(b[:]); err != nil {
		return fmt.Sprintf("req_%d", time.Now().UnixNano())
	}
	return "req_" + hex.EncodeToString(b[:])
}

func mustJSON(v any) json.RawMessage {
	if v == nil {
		return nil
	}
	b, err := json.Marshal(v)
	if err != nil {
		panic(err)
	}
	return b
}

// Report submits req, generating req.RequestID when empty.
func (o Ops) Report(ctx context.Context, req api.ReportRequest) (*Result, error) {
	if req.RequestID == "" {
		req.RequestID = NewRequestID()
	}
	res := &Result{RequestID: req.RequestID}
	rc, err := o.Service.Report(ctx, o.Cred, req)
	res.Receipt = rc
	return res, err
}

// Current fetches the current revision of a record.
func (o Ops) Current(ctx context.Context, id string) (model.Record, error) {
	if id == "" {
		return model.Record{}, api.Errorf(api.CodeInvalid, "record id is required")
	}
	rh, err := o.Service.GetRecord(ctx, o.Cred, api.GetRecordRequest{ID: id})
	if err != nil {
		return model.Record{}, err
	}
	return rh.Record, nil
}

// update applies op to existing record id, pinning expectedRev (fetched when nil).
func (o Ops) update(ctx context.Context, requestID, op, id string, expectedRev *int, data any, kind model.Kind) (*Result, error) {
	rec, err := o.Current(ctx, id)
	if err != nil {
		return &Result{RequestID: orNew(requestID)}, err
	}
	if kind != "" && rec.Kind != kind {
		return &Result{RequestID: orNew(requestID)}, api.Errorf(api.CodeInvalid, "%s is a %s, not a %s", id, rec.Kind, kind)
	}
	if expectedRev == nil {
		r := rec.Rev
		expectedRev = &r
	}
	return o.Report(ctx, api.ReportRequest{
		RequestID:   requestID,
		ObjectiveID: rec.ObjectiveID,
		Changes:     []api.Change{{Op: op, ID: id, ExpectedRev: expectedRev, Data: mustJSON(data)}},
	})
}

func orNew(id string) string {
	if id == "" {
		return NewRequestID()
	}
	return id
}

func (o Ops) create(ctx context.Context, requestID, objectiveID, op string, data any) (*Result, error) {
	if objectiveID == "" && op != api.OpObjectiveCreate {
		return &Result{RequestID: orNew(requestID)}, api.Errorf(api.CodeInvalid, "objective_id is required")
	}
	return o.Report(ctx, api.ReportRequest{
		RequestID: requestID, ObjectiveID: objectiveID,
		Changes: []api.Change{{Op: op, Data: mustJSON(data)}},
	})
}

// NormalizeCriterion fills defaults (check "system") and validates.
func NormalizeCriterion(c model.Criterion) (model.Criterion, error) {
	c.Text = strings.TrimSpace(c.Text)
	if c.Text == "" {
		return c, api.Errorf(api.CodeInvalid, "criterion text is required")
	}
	if c.Check == "" {
		c.Check = model.CheckSystem
	}
	switch c.Check {
	case model.CheckManual, model.CheckUnit, model.CheckSystem:
	default:
		return c, api.Errorf(api.CodeInvalid, "check must be manual, unit or system (got %q)", c.Check)
	}
	return c, nil
}

// StartObjective creates an objective with its acceptance criteria.
func (o Ops) StartObjective(ctx context.Context, requestID string, in api.ObjectiveCreate) (*Result, error) {
	bad := func(f string, a ...any) (*Result, error) {
		return &Result{RequestID: orNew(requestID)}, api.Errorf(api.CodeInvalid, f, a...)
	}
	if strings.TrimSpace(in.Title) == "" {
		return bad("title is required")
	}
	if strings.TrimSpace(in.RepoPath) == "" {
		return bad("repo_path is required")
	}
	if len(in.Criteria) == 0 {
		return bad("at least one acceptance criterion is required")
	}
	for i, c := range in.Criteria {
		nc, err := NormalizeCriterion(c)
		if err != nil {
			return bad("criterion %d: %s", i+1, err.(*api.Error).Message)
		}
		in.Criteria[i] = nc
	}
	return o.create(ctx, requestID, "", api.OpObjectiveCreate, in)
}

// AddCriterion adds an acceptance criterion to an objective.
func (o Ops) AddCriterion(ctx context.Context, requestID, objectiveID string, c model.Criterion) (*Result, error) {
	c, err := NormalizeCriterion(c)
	if err != nil {
		return &Result{RequestID: orNew(requestID)}, err
	}
	return o.create(ctx, requestID, objectiveID, api.OpCriterionAdd, c)
}

// CriterionPatch holds the fields to change; nil fields keep their value.
type CriterionPatch struct {
	Text     *string
	Required *bool
	Check    *string
}

// UpdateCriterion changes a criterion, keeping unspecified fields. The
// revision read to build the update is pinned unless expectedRev is given.
func (o Ops) UpdateCriterion(ctx context.Context, requestID, id string, expectedRev *int, p CriterionPatch) (*Result, error) {
	rec, err := o.Current(ctx, id)
	if err != nil {
		return &Result{RequestID: orNew(requestID)}, err
	}
	if rec.Kind != model.KindCriterion {
		return &Result{RequestID: orNew(requestID)}, api.Errorf(api.CodeInvalid, "%s is a %s, not a criterion", id, rec.Kind)
	}
	var c model.Criterion
	if err := json.Unmarshal(rec.Data, &c); err != nil {
		return &Result{RequestID: orNew(requestID)}, api.Errorf(api.CodeInternal, "decode criterion: %v", err)
	}
	if p.Text != nil {
		c.Text = *p.Text
	}
	if p.Required != nil {
		c.Required = *p.Required
	}
	if p.Check != nil {
		c.Check = *p.Check
	}
	if c, err = NormalizeCriterion(c); err != nil {
		return &Result{RequestID: orNew(requestID)}, err
	}
	if expectedRev == nil {
		r := rec.Rev
		expectedRev = &r
	}
	return o.Report(ctx, api.ReportRequest{
		RequestID: requestID, ObjectiveID: rec.ObjectiveID,
		Changes: []api.Change{{Op: api.OpCriterionUpdate, ID: id, ExpectedRev: expectedRev, Data: mustJSON(c)}},
	})
}

// RemoveCriterion removes a criterion (user only).
func (o Ops) RemoveCriterion(ctx context.Context, requestID, id string, expectedRev *int, reason string) (*Result, error) {
	return o.update(ctx, requestID, api.OpCriterionRemove, id, expectedRev, api.Reason{Reason: reason}, model.KindCriterion)
}

// AnswerQuestion answers an open question with an option key and/or text.
func (o Ops) AnswerQuestion(ctx context.Context, requestID, id string, expectedRev *int, ans model.Answer) (*Result, error) {
	fail := func(err error) (*Result, error) { return &Result{RequestID: orNew(requestID)}, err }
	if ans.OptionKey == "" && strings.TrimSpace(ans.Text) == "" {
		return fail(api.Errorf(api.CodeInvalid, "give option_key, text, or both"))
	}
	rec, err := o.Current(ctx, id)
	if err != nil {
		return fail(err)
	}
	if rec.Kind != model.KindQuestion {
		return fail(api.Errorf(api.CodeInvalid, "%s is a %s, not a question", id, rec.Kind))
	}
	var q model.Question
	_ = json.Unmarshal(rec.Data, &q)
	if ans.OptionKey != "" && len(q.Options) > 0 {
		var keys []string
		found := false
		for _, opt := range q.Options {
			keys = append(keys, opt.Key)
			found = found || opt.Key == ans.OptionKey
		}
		if !found {
			return fail(api.Errorf(api.CodeInvalid, "option_key %q is not one of the question's options: %s", ans.OptionKey, strings.Join(keys, ", ")))
		}
	}
	if expectedRev == nil {
		r := rec.Rev
		expectedRev = &r
	}
	return o.Report(ctx, api.ReportRequest{
		RequestID: requestID, ObjectiveID: rec.ObjectiveID,
		Changes: []api.Change{{Op: api.OpQuestionAnswer, ID: id, ExpectedRev: expectedRev, Data: mustJSON(ans)}},
	})
}

// Decision is the user's approve/challenge of an exact revision of a
// baseline, plan, task or candidate.
type Decision struct {
	TargetID        string
	TargetRev       int // required: the revision the user actually looked at
	Verdict         string
	Rationale       string
	Conditions      []string
	CandidateCommit string // defaults to the target's current commit (task/candidate) when TargetRev is current
}

// Decide records the user's verdict bound to Decision.TargetRev. If the
// target has moved on, it fails with CodeConflict without submitting.
func (o Ops) Decide(ctx context.Context, requestID string, d Decision) (*Result, error) {
	fail := func(err error) (*Result, error) { return &Result{RequestID: orNew(requestID)}, err }
	if d.Verdict != model.VerdictApprove && d.Verdict != model.VerdictChallenge {
		return fail(api.Errorf(api.CodeInvalid, "verdict must be approve or challenge"))
	}
	if d.TargetRev <= 0 {
		return fail(api.Errorf(api.CodeInvalid, "target_rev is required: the exact revision being judged"))
	}
	if strings.TrimSpace(d.Rationale) == "" {
		return fail(api.Errorf(api.CodeInvalid, "rationale is required"))
	}
	rec, err := o.Current(ctx, d.TargetID)
	if err != nil {
		return fail(err)
	}
	switch rec.Kind {
	case model.KindBaseline, model.KindPlan, model.KindTask, model.KindCandidate:
	default:
		return fail(api.Errorf(api.CodeInvalid, "%s is a %s; only a baseline, plan, task or candidate can be approved or challenged", d.TargetID, rec.Kind))
	}
	if rec.Rev != d.TargetRev {
		det := mustJSON(map[string]any{d.TargetID: map[string]int{"expected": d.TargetRev, "actual": rec.Rev}})
		return fail(&api.Error{Code: api.CodeConflict, Message: fmt.Sprintf("%s is now at rev %d, not rev %d", d.TargetID, rec.Rev, d.TargetRev), Details: det})
	}
	if d.CandidateCommit == "" {
		var c struct {
			CandidateCommit string `json:"candidate_commit"`
			Commit          string `json:"commit"`
		}
		_ = json.Unmarshal(rec.Data, &c)
		switch rec.Kind {
		case model.KindTask:
			d.CandidateCommit = c.CandidateCommit
		case model.KindCandidate:
			d.CandidateCommit = c.Commit
		}
	}
	return o.Report(ctx, api.ReportRequest{
		RequestID: requestID, ObjectiveID: rec.ObjectiveID,
		Expected: map[string]int{d.TargetID: d.TargetRev},
		Changes: []api.Change{{Op: api.OpApprovalSubmit, Data: mustJSON(api.ApprovalSubmit{
			Target: model.Ref{ID: d.TargetID, Rev: d.TargetRev}, CandidateCommit: d.CandidateCommit,
			Verdict: d.Verdict, Rationale: d.Rationale, Conditions: d.Conditions,
		})}},
	})
}

// AcceptException records the user's acceptance of named gaps.
func (o Ops) AcceptException(ctx context.Context, requestID, objectiveID string, e model.Exception) (*Result, error) {
	if len(e.Criteria) == 0 && len(e.Findings) == 0 {
		return &Result{RequestID: orNew(requestID)}, api.Errorf(api.CodeInvalid, "name at least one criterion or finding")
	}
	if strings.TrimSpace(e.Rationale) == "" {
		return &Result{RequestID: orNew(requestID)}, api.Errorf(api.CodeInvalid, "rationale is required")
	}
	return o.create(ctx, requestID, objectiveID, api.OpExceptionAccept, e)
}

// RevokeException revokes an accepted exception.
func (o Ops) RevokeException(ctx context.Context, requestID, id string, expectedRev *int, reason string) (*Result, error) {
	return o.update(ctx, requestID, api.OpExceptionRevoke, id, expectedRev, api.Reason{Reason: reason}, model.KindException)
}

// OpenFinding reports a finding as the user.
func (o Ops) OpenFinding(ctx context.Context, requestID, objectiveID string, f api.FindingOpen) (*Result, error) {
	fail := func(f string, a ...any) (*Result, error) {
		return &Result{RequestID: orNew(requestID)}, api.Errorf(api.CodeInvalid, f, a...)
	}
	if strings.TrimSpace(f.Title) == "" {
		return fail("title is required")
	}
	switch f.Route {
	case model.RouteCode, model.RouteInterface, model.RouteAssumption, model.RouteProduct:
	default:
		return fail("route must be code, interface, assumption or product")
	}
	if f.Severity == "" {
		f.Severity = model.SeverityBlocking
	}
	if f.Severity != model.SeverityBlocking && f.Severity != model.SeverityNonBlocking {
		return fail("severity must be blocking or non_blocking")
	}
	return o.create(ctx, requestID, objectiveID, api.OpFindingOpen, f)
}

// DismissFinding dismisses a finding (user only).
func (o Ops) DismissFinding(ctx context.Context, requestID, id string, expectedRev *int, reason string) (*Result, error) {
	return o.update(ctx, requestID, api.OpFindingDismiss, id, expectedRev, api.Reason{Reason: reason}, model.KindFinding)
}

// ResolveFinding marks a finding resolved (user only).
func (o Ops) ResolveFinding(ctx context.Context, requestID, id string, expectedRev *int, reason string) (*Result, error) {
	return o.update(ctx, requestID, api.OpFindingResolve, id, expectedRev, api.Reason{Reason: reason}, model.KindFinding)
}

// Control actions.
const (
	ActionPause    = "pause"
	ActionResume   = "resume"
	ActionCancel   = "cancel"
	ActionRetryJob = "retry_job"
)

// Control pauses, resumes or cancels an objective, or re-queues a job.
func (o Ops) Control(ctx context.Context, requestID, objectiveID, action, jobID, reason string, expectedRev *int) (*Result, error) {
	switch action {
	case ActionPause:
		return o.update(ctx, requestID, api.OpObjectivePause, objectiveID, expectedRev, api.Reason{Reason: reason}, model.KindObjective)
	case ActionResume:
		return o.update(ctx, requestID, api.OpObjectiveResume, objectiveID, expectedRev, nil, model.KindObjective)
	case ActionCancel:
		return o.update(ctx, requestID, api.OpObjectiveCancel, objectiveID, expectedRev, api.Reason{Reason: reason}, model.KindObjective)
	case ActionRetryJob:
		if jobID == "" {
			return &Result{RequestID: orNew(requestID)}, api.Errorf(api.CodeInvalid, "job_id is required for retry_job")
		}
		return o.create(ctx, requestID, objectiveID, api.OpJobRetry, api.JobRetry{JobID: jobID})
	default:
		return &Result{RequestID: orNew(requestID)}, api.Errorf(api.CodeInvalid, "action must be pause, resume, cancel or retry_job")
	}
}

// ObjectiveSummary is a compact objective listing entry.
type ObjectiveSummary struct {
	ID           string          `json:"id"`
	Rev          int             `json:"rev"`
	State        string          `json:"state"`
	Title        string          `json:"title"`
	Phase        model.Phase     `json:"phase"`
	Readiness    model.Readiness `json:"readiness"`
	StatusReason string          `json:"status_reason,omitempty"`
	RepoPath     string          `json:"repo_path"`
	BaseBranch   string          `json:"base_branch,omitempty"`
	UpdatedAt    time.Time       `json:"updated_at"`
}

// Objectives lists objectives as summaries.
func (o Ops) Objectives(ctx context.Context) ([]ObjectiveSummary, error) {
	recs, err := o.Service.ListObjectives(ctx, o.Cred)
	if err != nil {
		return nil, err
	}
	out := make([]ObjectiveSummary, 0, len(recs))
	for _, r := range recs {
		var ob model.Objective
		_ = json.Unmarshal(r.Data, &ob)
		out = append(out, ObjectiveSummary{
			ID: r.ID, Rev: r.Rev, State: r.State, Title: ob.Title, Phase: ob.Phase, Readiness: ob.Readiness,
			StatusReason: ob.StatusReason, RepoPath: ob.RepoPath, BaseBranch: ob.BaseBranch, UpdatedAt: r.UpdatedAt,
		})
	}
	return out, nil
}

// QuestionInfo is a question with its identity and revision.
type QuestionInfo struct {
	ID             string `json:"id"`
	Rev            int    `json:"rev"`
	State          string `json:"state"`
	ObjectiveID    string `json:"objective_id"`
	ObjectiveTitle string `json:"objective_title,omitempty"`
	model.Question
}

// Questions lists questions for one objective, or across every objective
// that is not completed or cancelled. Only open questions unless
// includeClosed.
func (o Ops) Questions(ctx context.Context, objectiveID string, includeClosed bool) ([]QuestionInfo, error) {
	type obj struct{ id, title string }
	var objs []obj
	if objectiveID != "" {
		objs = []obj{{id: objectiveID}}
	} else {
		sums, err := o.Objectives(ctx)
		if err != nil {
			return nil, err
		}
		for _, s := range sums {
			if s.State == model.ObjCompleted || s.State == model.ObjCancelled {
				continue
			}
			objs = append(objs, obj{s.ID, s.Title})
		}
	}
	out := []QuestionInfo{}
	for _, ob := range objs {
		snap, err := o.Service.Snapshot(ctx, o.Cred, api.SnapshotRequest{ObjectiveID: ob.id, Kinds: []model.Kind{model.KindQuestion}})
		if err != nil {
			return nil, err
		}
		for _, r := range snap.Records {
			if r.Kind != model.KindQuestion || (!includeClosed && r.State != model.QuestionOpen) {
				continue
			}
			qi := QuestionInfo{ID: r.ID, Rev: r.Rev, State: r.State, ObjectiveID: r.ObjectiveID, ObjectiveTitle: ob.title}
			_ = json.Unmarshal(r.Data, &qi.Question)
			out = append(out, qi)
		}
	}
	sort.SliceStable(out, func(i, j int) bool { return out[i].ObjectiveID < out[j].ObjectiveID })
	return out, nil
}
