package model

import (
	"encoding/json"
	"time"
)

// Persona is a role: responsibilities and permitted actions. It is distinct
// from a ModelProfile (provider, model, settings) and from an Assignment (an
// agent instance: persona + profile + session + budget for one subject).
type Persona string

const (
	PersonaUser        Persona = "user"
	PersonaCoordinator Persona = "coordinator" // the service itself
	PersonaResearcher  Persona = "researcher"
	PersonaArchitect   Persona = "architect"
	PersonaChallenger  Persona = "challenger"
	PersonaPlanner     Persona = "planner"
	PersonaImplementer Persona = "implementer"
	PersonaReviewer    Persona = "reviewer"
	PersonaIntegrator  Persona = "integrator"
	PersonaTester      Persona = "tester" // system tester, always a fresh session
)

// AgentPersonas lists the worker personas in pipeline order.
var AgentPersonas = []Persona{
	PersonaResearcher, PersonaArchitect, PersonaChallenger, PersonaPlanner,
	PersonaImplementer, PersonaReviewer, PersonaIntegrator, PersonaTester,
}

// Actor identifies who submits a report. The user is identified by access to
// the owner-only Unix socket; agents by assignment ID + token.
type Actor struct {
	Persona      Persona `json:"persona"`
	AssignmentID string  `json:"assignment_id,omitempty"`
}

// String renders "user", "coordinator" or "<persona>:<assignment_id>".
func (a Actor) String() string {
	if a.AssignmentID == "" {
		return string(a.Persona)
	}
	return string(a.Persona) + ":" + a.AssignmentID
}

const (
	AssignmentActive   = "active"
	AssignmentReleased = "released"
)

// Assignment is an agent instance. Assignments persist through retries: a
// retried job reuses the same assignment (same provider, model, session).
// Subject scoping: architect/challenger/researcher/planner/integrator are
// per objective (SubjectID = objective ID); implementer/reviewer are per task
// (SubjectID = task ID); tester gets a new assignment per candidate.
type Assignment struct {
	ID          string    `json:"id"`
	ObjectiveID string    `json:"objective_id"`
	Persona     Persona   `json:"persona"`
	SubjectID   string    `json:"subject_id"`
	Profile     string    `json:"profile"` // model profile name
	Provider    string    `json:"provider"`
	Model       string    `json:"model"`
	Effort      string    `json:"effort,omitempty"`
	SessionID   string    `json:"session_id,omitempty"` // provider session, explicit
	TokenHash   string    `json:"-"`                    // sha256 of the bearer token; never serialized
	State       string    `json:"state"`
	Attempts    int       `json:"attempts"` // attempts consumed
	CostUSD     float64   `json:"cost_usd"`
	CreatedAt   time.Time `json:"created_at"`
}

// JobKind names a unit of schedulable work. One persona per kind.
type JobKind string

const (
	JobResearch  JobKind = "research"   // researcher  -> brief
	JobDesign    JobKind = "design"     // architect   -> sections + baseline
	JobChallenge JobKind = "challenge"  // challenger  -> verdict on baseline
	JobPlan      JobKind = "plan"       // planner     -> plan + tasks
	JobPlanCheck JobKind = "plan_check" // architect   -> verdict on plan
	JobImplement JobKind = "implement"  // implementer -> candidate commit in task worktree
	JobReview    JobKind = "review"     // reviewer    -> verdict on task candidate
	JobIntegrate JobKind = "integrate"  // integrator  -> runnable candidate
	JobVerify    JobKind = "verify"     // tester      -> evidence + findings
)

// JobPersona maps each job kind to the persona that performs it.
var JobPersona = map[JobKind]Persona{
	JobResearch: PersonaResearcher, JobDesign: PersonaArchitect, JobChallenge: PersonaChallenger,
	JobPlan: PersonaPlanner, JobPlanCheck: PersonaArchitect, JobImplement: PersonaImplementer,
	JobReview: PersonaReviewer, JobIntegrate: PersonaIntegrator, JobVerify: PersonaTester,
}

const (
	JobQueued    = "queued"
	JobRunning   = "running"
	JobSucceeded = "succeeded"
	JobFailed    = "failed"    // attempts exhausted or permanent error
	JobCancelled = "cancelled" // superseded, objective cancelled, etc.
)

// Job is created only by the coordinator, in the same transaction as the
// change that made it necessary. DedupeKey makes creation idempotent.
type Job struct {
	ID           string          `json:"id"`
	ObjectiveID  string          `json:"objective_id"`
	Kind         JobKind         `json:"kind"`
	SubjectID    string          `json:"subject_id"`  // record the job acts on (task, baseline, plan, candidate, objective)
	SubjectRev   int             `json:"subject_rev"` // revision of the subject when queued
	Round        int             `json:"round"`
	DedupeKey    string          `json:"dedupe_key"` // unique; e.g. "review:task_x:<commit>"
	AssignmentID string          `json:"assignment_id"`
	State        string          `json:"state"`
	Attempts     int             `json:"attempts"`
	MaxAttempts  int             `json:"max_attempts"`
	NotBefore    time.Time       `json:"not_before"`
	Input        json.RawMessage `json:"input,omitempty"` // kind-specific extra context
	Error        string          `json:"error,omitempty"`
	CreatedAt    time.Time       `json:"created_at"`
	UpdatedAt    time.Time       `json:"updated_at"`
}

const (
	AttemptRunning   = "running"
	AttemptSucceeded = "succeeded"
	AttemptFailed    = "failed"
	AttemptUncertain = "uncertain" // owner died or lease expired; must be reconciled before retry
	AttemptAbandoned = "abandoned" // reconciled: no durable effect, safe to retry
)

// Attempt is one execution of a job by one worker process. Its RequestID is
// fixed when the attempt starts, so the result report is idempotent and
// recovery can ask "was this attempt's report accepted?".
type Attempt struct {
	ID             string       `json:"id"`
	JobID          string       `json:"job_id"`
	N              int          `json:"n"`
	State          string       `json:"state"`
	Owner          string       `json:"owner"` // service instance ID that holds the lease
	SessionID      string       `json:"session_id,omitempty"`
	RequestID      string       `json:"request_id"`
	LeaseExpiresAt time.Time    `json:"lease_expires_at"`
	StartedAt      time.Time    `json:"started_at"`
	EndedAt        time.Time    `json:"ended_at,omitzero"`
	Error          string       `json:"error,omitempty"`
	CostUSD        float64      `json:"cost_usd"`
	Log            *ArtifactRef `json:"log,omitempty"` // raw worker output, stored as an artifact
}

// Event is one entry in the append-only application event log. Seq is a
// gap-free-per-commit, strictly increasing global sequence.
type Event struct {
	Seq         int64           `json:"seq"`
	ObjectiveID string          `json:"objective_id,omitempty"`
	Type        string          `json:"type"`
	RecordID    string          `json:"record_id,omitempty"`
	RecordRev   int             `json:"record_rev,omitempty"`
	Actor       string          `json:"actor"`
	RequestID   string          `json:"request_id,omitempty"`
	Payload     json.RawMessage `json:"payload,omitempty"`
	At          time.Time       `json:"at"`
}

// Event types.
const (
	EvRecordCreated     = "record.created"
	EvRecordUpdated     = "record.updated"
	EvApprovalReopened  = "approval.reopened"
	EvReportAccepted    = "report.accepted"
	EvPhaseChanged      = "objective.phase"
	EvStatusChanged     = "objective.status"
	EvAssignmentMade    = "assignment.created"
	EvJobQueued         = "job.queued"
	EvJobStarted        = "job.started"
	EvJobSucceeded      = "job.succeeded"
	EvJobFailed         = "job.failed"
	EvJobCancelled      = "job.cancelled"
	EvAttemptUncertain  = "attempt.uncertain"
	EvAttemptReconciled = "attempt.reconciled"
	EvEscalated         = "escalated"
	EvServiceStarted    = "service.started"
	EvServiceResumed    = "service.resumed" // woke from sleep
)
