// Package api is Accord's tool contract: the one typed surface shared by the
// Unix-socket client, the MCP wrapper, the scheduler/executor and tests.
// The coordinator implements Service; internal/rpc carries it over the socket.
//
// There is exactly one mutation path: Report. Every write to the workspace is
// a report (request ID + expected revisions + changes) validated and applied
// atomically by the coordinator.
package api

import (
	"context"
	"encoding/json"
	"fmt"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// Service is the coordinator's contract.
type Service interface {
	// Report validates identity, permissions and expected revisions, then
	// commits accepted changes, history entries and resulting jobs atomically.
	// Same RequestID + same content returns the prior receipt (Replayed=true).
	// Same RequestID + different content fails with CodeRequestIDReuse.
	// A stale expected revision fails with CodeConflict and changes nothing.
	Report(ctx context.Context, cred Credential, req ReportRequest) (*Receipt, error)

	// Snapshot returns a consistent view of an objective's records together
	// with the event cursor that matches it (single read transaction).
	// Reading never schedules work and never moves a cursor.
	Snapshot(ctx context.Context, cred Credential, req SnapshotRequest) (*Snapshot, error)

	// Events returns ordered events after the consumer's cursor (or After if
	// set) in a bounded page. It does NOT advance the cursor.
	Events(ctx context.Context, cred Credential, req EventsRequest) (*EventsPage, error)

	// Ack advances the consumer's cursor after successful processing. A
	// cursor never moves backwards and never past the newest event.
	Ack(ctx context.Context, cred Credential, req AckRequest) (*AckResponse, error)

	// View renders one of the six board views as JSON (see internal/board).
	View(ctx context.Context, cred Credential, req ViewRequest) (json.RawMessage, error)

	ListObjectives(ctx context.Context, cred Credential) ([]model.Record, error)
	GetRecord(ctx context.Context, cred Credential, req GetRecordRequest) (*RecordWithHistory, error)

	// Activity lists jobs, attempts and assignments for an objective.
	Activity(ctx context.Context, cred Credential, objectiveID string) (*Activity, error)

	// PutArtifact stores bytes content-addressed; GetArtifact returns them.
	PutArtifact(ctx context.Context, cred Credential, req PutArtifactRequest) (*model.ArtifactRef, error)
	GetArtifact(ctx context.Context, cred Credential, sha256 string) ([]byte, error)

	// Status reports service health, version, instance and scheduler state.
	Status(ctx context.Context, cred Credential) (*Status, error)
	// Backup writes a consistent DB snapshot + artifacts into one directory.
	Backup(ctx context.Context, cred Credential, destDir string) (*BackupResult, error)
}

// Credential authenticates a caller. Empty AssignmentID means the user (the
// socket is owner-only, 0600). Agents present their assignment ID and token.
type Credential struct {
	AssignmentID string `json:"assignment_id,omitempty"`
	Token        string `json:"token,omitempty"`
}

// ------------------------------------------------------------------ report

type ReportRequest struct {
	RequestID   string `json:"request_id"`             // unique per logical report; required
	ObjectiveID string `json:"objective_id,omitempty"` // empty only for objective.create
	// Expected pins record revisions the report was computed against, in
	// addition to each Change's own ExpectedRev. Any mismatch => CodeConflict.
	Expected map[string]int `json:"expected,omitempty"`
	Changes  []Change       `json:"changes"`
	// LastProcessedSeq acknowledges events for the reporter's own cursor
	// (consumer ID = assignment ID, or Consumer for the user). 0 = no ack.
	LastProcessedSeq int64  `json:"last_processed_seq,omitempty"`
	Consumer         string `json:"consumer,omitempty"`
	Note             string `json:"note,omitempty"` // free-text summary kept in history
}

// Change is one typed operation. Data is the op's payload (types below).
type Change struct {
	Op string `json:"op"`
	// ID targets an existing record. For creations it must be empty: the
	// coordinator assigns IDs deterministically from RequestID + change index
	// so that replays are stable.
	ID          string          `json:"id,omitempty"`
	ExpectedRev *int            `json:"expected_rev,omitempty"`
	Data        json.RawMessage `json:"data,omitempty"`
}

// Operations. The persona permission matrix is in Permitted.
const (
	OpObjectiveCreate = "objective.create" // ObjectiveCreate
	OpObjectiveUpdate = "objective.update" // ObjectiveUpdate
	OpObjectivePause  = "objective.pause"  // Reason
	OpObjectiveResume = "objective.resume" // none
	OpObjectiveCancel = "objective.cancel" // Reason
	OpCriterionAdd    = "criterion.add"    // model.Criterion
	OpCriterionUpdate = "criterion.update" // model.Criterion (ID required)
	OpCriterionRemove = "criterion.remove" // Reason (ID required)
	OpBriefPut        = "brief.put"        // model.Brief
	OpSectionPut      = "section.put"      // SectionPut
	OpSectionRemove   = "section.remove"   // SectionRemove
	OpBaselinePropose = "baseline.propose" // BaselinePropose; pins all current sections + criteria
	OpPlanPropose     = "plan.propose"     // PlanPropose
	OpApprovalSubmit  = "approval.submit"  // ApprovalSubmit
	OpTaskSubmit      = "task.submit"      // TaskSubmit (ID required)
	OpTaskBlock       = "task.block"       // Reason (ID required)
	OpCandidateRecord = "candidate.record" // CandidateRecord
	OpEvidenceRecord  = "evidence.record"  // EvidenceRecord
	OpFindingOpen     = "finding.open"     // FindingOpen
	OpFindingResolve  = "finding.resolve"  // Reason (ID required)
	OpFindingDismiss  = "finding.dismiss"  // Reason (ID required)
	OpQuestionAsk     = "question.ask"     // QuestionAsk
	OpQuestionAnswer  = "question.answer"  // model.Answer (ID required)
	OpExceptionAccept = "exception.accept" // model.Exception
	OpExceptionRevoke = "exception.revoke" // Reason (ID required)
	OpJobRetry        = "job.retry"        // JobRetry: user re-queues a failed/escalated job
)

// Permitted is the persona permission matrix, enforced by the coordinator on
// every change. PersonaCoordinator is internal and may do anything.
// Agents can never add, update or remove criteria, dismiss findings, accept
// exceptions or answer questions.
var Permitted = map[string][]model.Persona{
	OpObjectiveCreate: {model.PersonaUser},
	OpObjectiveUpdate: {model.PersonaUser},
	OpObjectivePause:  {model.PersonaUser},
	OpObjectiveResume: {model.PersonaUser},
	OpObjectiveCancel: {model.PersonaUser},
	OpCriterionAdd:    {model.PersonaUser},
	OpCriterionUpdate: {model.PersonaUser},
	OpCriterionRemove: {model.PersonaUser},
	OpBriefPut:        {model.PersonaResearcher},
	OpSectionPut:      {model.PersonaArchitect},
	OpSectionRemove:   {model.PersonaArchitect},
	OpBaselinePropose: {model.PersonaArchitect},
	OpPlanPropose:     {model.PersonaPlanner},
	// approval.submit is further restricted by target kind:
	// baseline -> challenger, user; plan -> architect, user;
	// task -> reviewer (must be the task's reviewer assignment), user;
	// candidate -> user.
	OpApprovalSubmit:  {model.PersonaChallenger, model.PersonaArchitect, model.PersonaReviewer, model.PersonaUser},
	OpTaskSubmit:      {model.PersonaImplementer}, // must be the task's implementer assignment
	OpTaskBlock:       {model.PersonaImplementer},
	OpCandidateRecord: {model.PersonaIntegrator},
	OpEvidenceRecord:  {model.PersonaTester},
	OpFindingOpen: {model.PersonaUser, model.PersonaResearcher, model.PersonaArchitect, model.PersonaChallenger,
		model.PersonaPlanner, model.PersonaImplementer, model.PersonaReviewer, model.PersonaIntegrator, model.PersonaTester},
	OpFindingResolve: {model.PersonaUser},
	OpFindingDismiss: {model.PersonaUser},
	OpQuestionAsk: {model.PersonaResearcher, model.PersonaArchitect, model.PersonaChallenger,
		model.PersonaPlanner, model.PersonaImplementer, model.PersonaReviewer, model.PersonaIntegrator, model.PersonaTester},
	OpQuestionAnswer:  {model.PersonaUser},
	OpExceptionAccept: {model.PersonaUser},
	OpExceptionRevoke: {model.PersonaUser},
	OpJobRetry:        {model.PersonaUser},
}

// ---- change payloads

type ObjectiveCreate struct {
	Title       string                 `json:"title"`
	Description string                 `json:"description"`
	RepoPath    string                 `json:"repo_path"`
	BaseBranch  string                 `json:"base_branch,omitempty"` // default: repo's current branch
	Criteria    []model.Criterion      `json:"criteria"`
	Overrides   *model.ConfigOverrides `json:"overrides,omitempty"`
}

type ObjectiveUpdate struct {
	Title       *string                `json:"title,omitempty"`
	Description *string                `json:"description,omitempty"`
	Overrides   *model.ConfigOverrides `json:"overrides,omitempty"`
}

type Reason struct {
	Reason string `json:"reason,omitempty"`
}

type SectionPut struct {
	Key   string `json:"key"` // natural key; creates or updates
	Title string `json:"title"`
	Body  string `json:"body"`
}

type SectionRemove struct {
	Key string `json:"key"`
}

type BaselinePropose struct {
	Rationale string `json:"rationale"`
}

type PlanTask struct {
	Key         string   `json:"key"` // plan-local key, used by Deps; becomes the task record key
	Title       string   `json:"title"`
	Description string   `json:"description"`
	Criteria    []string `json:"criteria"` // criterion IDs
	Deps        []string `json:"deps"`     // keys of other tasks in this plan
	Tests       string   `json:"tests"`
}

type PlanPropose struct {
	Tasks []PlanTask `json:"tasks"`
}

type ApprovalSubmit struct {
	Target          model.Ref `json:"target"` // exact revision being judged
	CandidateCommit string    `json:"candidate_commit,omitempty"`
	Verdict         string    `json:"verdict"` // approve | challenge
	Rationale       string    `json:"rationale"`
	Conditions      []string  `json:"conditions,omitempty"`
}

type TaskSubmit struct {
	CandidateCommit string `json:"candidate_commit"`
	Summary         string `json:"summary"`
	// BaseCommit and Branch are reported by the executor (which owns the
	// task worktree); the coordinator stores them on the task and rejects a
	// candidate equal to the base.
	BaseCommit string `json:"base_commit,omitempty"`
	Branch     string `json:"branch,omitempty"`
}

type CandidateRecord struct {
	Commit       string             `json:"commit"`
	Branch       string             `json:"branch"`
	Tasks        []model.TaskCommit `json:"tasks"`
	BuildCommand string             `json:"build_command"`
	Environment  string             `json:"environment"`
	BuildResult  string             `json:"build_result"`
	BuildLog     *model.ArtifactRef `json:"build_log,omitempty"`
	Notes        string             `json:"notes,omitempty"`
}

type EvidenceRecord struct {
	CriterionID string `json:"criterion_id"`
	// CriterionRev and CandidateID default to the current ones; if given they
	// must be current (stale evidence is rejected at write time).
	CriterionRev int                 `json:"criterion_rev,omitempty"`
	CandidateID  string              `json:"candidate_id,omitempty"`
	Environment  string              `json:"environment"`
	Procedure    string              `json:"procedure"`
	Result       string              `json:"result"`
	Details      string              `json:"details,omitempty"`
	Artifacts    []model.ArtifactRef `json:"artifacts,omitempty"`
}

type FindingOpen struct {
	Title    string   `json:"title"`
	Detail   string   `json:"detail"`
	Route    string   `json:"route"`    // code | interface | assumption | product
	Severity string   `json:"severity"` // blocking | non_blocking
	Criteria []string `json:"criteria,omitempty"`
	TaskID   string   `json:"task_id,omitempty"`
}

type QuestionAsk struct {
	Title          string         `json:"title"`
	Context        string         `json:"context"`
	Options        []model.Option `json:"options"`
	Recommendation string         `json:"recommendation"`
	Blocks         []string       `json:"blocks,omitempty"`
}

type JobRetry struct {
	JobID string `json:"job_id"`
}

// Receipt is the durable outcome of an accepted report.
type Receipt struct {
	RequestID   string      `json:"request_id"`
	ObjectiveID string      `json:"objective_id"`
	Accepted    bool        `json:"accepted"`
	Replayed    bool        `json:"replayed,omitempty"` // true when returned for a duplicate request
	FirstSeq    int64       `json:"first_seq"`          // first event written by this report
	LastSeq     int64       `json:"last_seq"`           // last event written by this report
	Records     []model.Ref `json:"records"`            // resulting revisions, in change order (then derived)
	Jobs        []string    `json:"jobs,omitempty"`     // job IDs queued as a result
	Cursor      int64       `json:"cursor,omitempty"`   // reporter's cursor after the ack
}

// ------------------------------------------------------------------ reads

type SnapshotRequest struct {
	ObjectiveID string       `json:"objective_id"`
	Kinds       []model.Kind `json:"kinds,omitempty"` // empty = all
}

type Snapshot struct {
	ObjectiveID string             `json:"objective_id"`
	Cursor      int64              `json:"cursor"` // newest event seq visible in this snapshot
	Records     []model.Record     `json:"records"`
	Assignments []model.Assignment `json:"assignments"`
	Jobs        []model.Job        `json:"jobs"`
}

type EventsRequest struct {
	Consumer    string `json:"consumer"`               // cursor name; for agents must equal their assignment ID
	ObjectiveID string `json:"objective_id,omitempty"` // scope; fixed when the cursor is first created
	After       *int64 `json:"after,omitempty"`        // explicit position (read-only peek); default: the cursor
	Limit       int    `json:"limit,omitempty"`        // default 100, max 500
}

type EventsPage struct {
	Events  []model.Event `json:"events"`
	Cursor  int64         `json:"cursor"`   // consumer's acknowledged position (unchanged by this call)
	NextSeq int64         `json:"next_seq"` // seq of the last event in this page (ack this after processing)
	More    bool          `json:"more"`
}

type AckRequest struct {
	Consumer    string `json:"consumer"`
	ObjectiveID string `json:"objective_id,omitempty"`
	Seq         int64  `json:"seq"`
}

type AckResponse struct {
	Cursor int64 `json:"cursor"`
}

// View names.
const (
	ViewOverview   = "overview"
	ViewDesign     = "design"
	ViewDecisions  = "decisions"
	ViewWork       = "work"
	ViewFindings   = "findings"
	ViewAcceptance = "acceptance"
)

type ViewRequest struct {
	ObjectiveID string `json:"objective_id"`
	View        string `json:"view"`
}

type GetRecordRequest struct {
	ID      string `json:"id"`
	History bool   `json:"history,omitempty"`
}

type RecordWithHistory struct {
	Record    model.Record     `json:"record"`
	Revisions []model.Revision `json:"revisions,omitempty"`
}

type Activity struct {
	Assignments []model.Assignment `json:"assignments"`
	Jobs        []model.Job        `json:"jobs"`
	Attempts    []model.Attempt    `json:"attempts"`
}

type PutArtifactRequest struct {
	Name      string `json:"name"`
	MediaType string `json:"media_type,omitempty"`
	Content   []byte `json:"content"` // base64 in JSON
}

type Status struct {
	Version       string `json:"version"`
	Instance      string `json:"instance"`
	DataDir       string `json:"data_dir"`
	StartedAt     string `json:"started_at"`
	SchedulerOn   bool   `json:"scheduler_on"`
	RunningJobs   int    `json:"running_jobs"`
	QueuedJobs    int    `json:"queued_jobs"`
	OpenQuestions int    `json:"open_questions"`
	LastEventSeq  int64  `json:"last_event_seq"`
}

type BackupResult struct {
	Dir       string `json:"dir"`
	DBBytes   int64  `json:"db_bytes"`
	Artifacts int    `json:"artifacts"`
}

// ------------------------------------------------------------------ errors

// Error codes. Errors cross the socket as {code, message, details}.
const (
	CodeInvalid        = "invalid"      // malformed request or payload
	CodeUnauthorized   = "unauthorized" // bad assignment/token
	CodeForbidden      = "forbidden"    // persona may not perform this op
	CodeNotFound       = "not_found"
	CodeConflict       = "conflict"         // expected revision mismatch; reconcile and resubmit with a NEW request ID
	CodeRequestIDReuse = "request_id_reuse" // same request ID, different content
	CodeGate           = "gate"             // a phase gate or state machine rule forbids the change now
	CodeInternal       = "internal"
)

type Error struct {
	Code    string `json:"code"`
	Message string `json:"message"`
	// Details: for CodeConflict, map of record ID -> {"expected":n,"actual":m}.
	Details json.RawMessage `json:"details,omitempty"`
}

func (e *Error) Error() string { return fmt.Sprintf("%s: %s", e.Code, e.Message) }

func Errorf(code, format string, a ...any) *Error {
	return &Error{Code: code, Message: fmt.Sprintf(format, a...)}
}

// CodeOf returns the code of an *Error (possibly wrapped), or "" otherwise.
func CodeOf(err error) string {
	for err != nil {
		if e, ok := err.(*Error); ok {
			return e.Code
		}
		u, ok := err.(interface{ Unwrap() error })
		if !ok {
			return ""
		}
		err = u.Unwrap()
	}
	return ""
}
