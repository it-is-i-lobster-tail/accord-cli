// Package model defines Accord's shared vocabulary: board records, execution
// rows, events and configuration. It has no dependencies on other Accord
// packages and contains no I/O. Every other package speaks these types.
package model

import (
	"encoding/json"
	"time"
)

// Kind names a class of board record.
type Kind string

const (
	KindObjective Kind = "objective"
	KindCriterion Kind = "criterion"
	KindBrief     Kind = "brief"    // research brief (key "brief", one per objective)
	KindSection   Kind = "section"  // design section, keyed by Section key
	KindBaseline  Kind = "baseline" // a complete design baseline: exact section + criterion revisions
	KindPlan      Kind = "plan"     // a task plan: exact task revisions against a baseline
	KindApproval  Kind = "approval" // approve/challenge bound to an exact revision or candidate commit
	KindTask      Kind = "task"
	KindFinding   Kind = "finding"
	KindEvidence  Kind = "evidence"
	KindQuestion  Kind = "question"
	KindCandidate Kind = "candidate" // integrated runnable candidate
	KindException Kind = "exception" // user-accepted named gap
)

// IDPrefix maps a kind to the prefix of its stable IDs ("obj_...", "crit_...").
var IDPrefix = map[Kind]string{
	KindObjective: "obj", KindCriterion: "crit", KindBrief: "brief", KindSection: "sec",
	KindBaseline: "base", KindPlan: "plan", KindApproval: "appr", KindTask: "task",
	KindFinding: "find", KindEvidence: "evid", KindQuestion: "q", KindCandidate: "cand",
	KindException: "exc",
}

// Record is the current state of one board record. Every accepted change
// produces a new immutable revision (Rev increments by exactly 1).
type Record struct {
	ID          string          `json:"id"`
	Kind        Kind            `json:"kind"`
	ObjectiveID string          `json:"objective_id"`  // for an objective record, its own ID
	Key         string          `json:"key,omitempty"` // optional natural key, unique per (objective, kind)
	Rev         int             `json:"rev"`
	State       string          `json:"state"`
	Data        json.RawMessage `json:"data"`
	CreatedAt   time.Time       `json:"created_at"`
	UpdatedAt   time.Time       `json:"updated_at"`
	UpdatedBy   string          `json:"updated_by"` // actor string, see Actor.String
}

// Revision is an immutable historical revision of a record.
type Revision struct {
	RecordID  string          `json:"record_id"`
	Rev       int             `json:"rev"`
	State     string          `json:"state"`
	Data      json.RawMessage `json:"data"`
	Actor     string          `json:"actor"`
	RequestID string          `json:"request_id"`
	EventSeq  int64           `json:"event_seq"`
	CreatedAt time.Time       `json:"created_at"`
}

// Ref pins an exact revision of a record.
type Ref struct {
	ID  string `json:"id"`
	Rev int    `json:"rev"`
}

// ---------------------------------------------------------------- objective

// Phase is where an objective is in the engineering loop.
type Phase string

const (
	PhaseResearch       Phase = "research"
	PhaseDesign         Phase = "design"
	PhasePlanning       Phase = "planning"
	PhaseImplementation Phase = "implementation"
	PhaseIntegration    Phase = "integration"
	PhaseVerification   Phase = "verification"
	PhaseDone           Phase = "done"
)

// Objective record states. These are deliberately distinct (design: "distinct
// states: waiting for input, blocked, paused, failed, completed").
const (
	ObjActive       = "active"
	ObjWaitingInput = "waiting_input" // an open question or escalation needs the user
	ObjBlocked      = "blocked"       // cannot proceed for a non-user reason (e.g. no independent provider)
	ObjPaused       = "paused"        // user paused
	ObjFailed       = "failed"        // budget exhausted or unrecoverable failure
	ObjCompleted    = "completed"     // ready, or ready with accepted exceptions
	ObjCancelled    = "cancelled"
)

// Readiness is the completion verdict for an objective.
type Readiness string

const (
	NotReady            Readiness = "not_ready"
	Ready               Readiness = "ready"
	ReadyWithExceptions Readiness = "ready_with_accepted_exceptions"
)

type Objective struct {
	Title        string    `json:"title"`
	Description  string    `json:"description"`
	RepoPath     string    `json:"repo_path"`   // existing local Git repository
	BaseBranch   string    `json:"base_branch"` // branch work starts from
	Phase        Phase     `json:"phase"`
	StatusReason string    `json:"status_reason,omitempty"`
	Readiness    Readiness `json:"readiness"`
	// Overrides is merged over the service Config for this objective.
	Overrides *ConfigOverrides `json:"overrides,omitempty"`
}

// ---------------------------------------------------------------- criterion

const (
	CritActive  = "active"
	CritRemoved = "removed" // only the user may remove
)

// Check levels, weakest to strongest. Agents may never downgrade Check.
const (
	CheckManual = "manual"
	CheckUnit   = "unit"
	CheckSystem = "system" // end-to-end / system check (default)
)

type Criterion struct {
	Text     string `json:"text"`
	Required bool   `json:"required"`
	Check    string `json:"check"` // CheckManual | CheckUnit | CheckSystem
}

// ---------------------------------------------------------------- research / design

type Source struct {
	Title string `json:"title"`
	URL   string `json:"url,omitempty"`
	Note  string `json:"note,omitempty"`
}

const (
	BriefCurrent     = "current"
	BriefInvalidated = "invalidated" // an assumption-routed finding sent the objective back to research
)

type Brief struct {
	Summary string   `json:"summary"`
	Body    string   `json:"body"`
	Sources []Source `json:"sources"`
}

const (
	SectionCurrent = "current"
	SectionRemoved = "removed"
)

type Section struct {
	Title string `json:"title"`
	Body  string `json:"body"`
}

const (
	BaselineProposed   = "proposed"   // architect approved; challenger verdict pending
	BaselineApproved   = "approved"   // architect and challenger approved this exact baseline
	BaselineChallenged = "challenged" // challenger challenged
	BaselineSuperseded = "superseded" // a member revision changed or a newer baseline exists
)

// Baseline is a complete design baseline: the exact revisions both design
// personas approve. It is immutable in content; only its state changes.
type Baseline struct {
	Round     int    `json:"round"`
	Sections  []Ref  `json:"sections"`
	Criteria  []Ref  `json:"criteria"`
	Brief     *Ref   `json:"brief,omitempty"`
	Rationale string `json:"rationale"`
}

const (
	PlanProposed   = "proposed"
	PlanApproved   = "approved"
	PlanChallenged = "challenged"
	PlanSuperseded = "superseded"
)

type Plan struct {
	Round    int   `json:"round"`
	Baseline Ref   `json:"baseline"`
	Tasks    []Ref `json:"tasks"`
}

// ---------------------------------------------------------------- approvals

const (
	VerdictApprove   = "approve"
	VerdictChallenge = "challenge"
)

const (
	ApprovalRecorded = "recorded"
	ApprovalReopened = "reopened" // target changed after this approval; content preserved
)

// Approval binds a verdict to an exact revision (and, for task candidates and
// integrated candidates, an exact commit). Challenges (dissent) are never
// deleted. An approval is "current" only while Target.Rev equals the target's
// current rev (and CandidateCommit equals the target's current commit).
type Approval struct {
	Target          Ref      `json:"target"`
	TargetKind      Kind     `json:"target_kind"` // baseline | plan | task | candidate
	CandidateCommit string   `json:"candidate_commit,omitempty"`
	Verdict         string   `json:"verdict"`
	Rationale       string   `json:"rationale"`
	Conditions      []string `json:"conditions,omitempty"`
	Persona         Persona  `json:"persona"`
	Provider        string   `json:"provider,omitempty"`
	AssignmentID    string   `json:"assignment_id,omitempty"`
}

// ---------------------------------------------------------------- tasks

const (
	TaskPlanned      = "planned"      // in a plan not yet approved
	TaskPending      = "pending"      // plan approved; waiting for deps or a worker
	TaskImplementing = "implementing" // implementer working (first pass or after changes requested)
	TaskInReview     = "in_review"    // candidate commit submitted, reviewer verdict pending
	TaskApproved     = "approved"     // reviewer approved the current candidate commit
	TaskBlocked      = "blocked"      // implementer reported a blocker / open question
	TaskEscalated    = "escalated"    // review cycles exhausted; needs the user
	TaskCancelled    = "cancelled"
)

type Task struct {
	Title           string   `json:"title"`
	Description     string   `json:"description"`
	Criteria        []string `json:"criteria"` // criterion IDs this task serves
	Deps            []string `json:"deps"`     // task IDs that must be approved first
	Tests           string   `json:"tests"`    // tests the implementer must add/run
	Branch          string   `json:"branch,omitempty"`
	Worktree        string   `json:"worktree,omitempty"`
	BaseCommit      string   `json:"base_commit,omitempty"`
	CandidateCommit string   `json:"candidate_commit,omitempty"`
	Summary         string   `json:"summary,omitempty"` // implementer's latest summary
	ReviewCycles    int      `json:"review_cycles"`
	Blocker         string   `json:"blocker,omitempty"`
	CorrectsFinding string   `json:"corrects_finding,omitempty"` // set on corrective tasks
}

// ---------------------------------------------------------------- findings

// Route sends a finding back to the earliest affected stage.
const (
	RouteCode       = "code"       // code bug -> corrective task
	RouteInterface  = "interface"  // interface/design problem -> architecture (design reopens)
	RouteAssumption = "assumption" // wrong assumption -> research
	RouteProduct    = "product"    // product ambiguity -> user question
)

const (
	SeverityBlocking    = "blocking"
	SeverityNonBlocking = "non_blocking"
)

const (
	FindingOpen      = "open"
	FindingRouted    = "routed"    // corrective work has been created
	FindingResolved  = "resolved"  // corrective work finished and verified
	FindingAccepted  = "accepted"  // covered by a user exception
	FindingDismissed = "dismissed" // user only
)

type Finding struct {
	Title            string   `json:"title"`
	Detail           string   `json:"detail"`
	Route            string   `json:"route"`
	Severity         string   `json:"severity"`
	Criteria         []string `json:"criteria,omitempty"`
	TaskID           string   `json:"task_id,omitempty"`
	CandidateID      string   `json:"candidate_id,omitempty"`
	Source           string   `json:"source"` // actor string
	CorrectiveTaskID string   `json:"corrective_task_id,omitempty"`
	QuestionID       string   `json:"question_id,omitempty"`
	Resolution       string   `json:"resolution,omitempty"`
}

// ---------------------------------------------------------------- evidence

const (
	ResultPass = "pass"
	ResultFail = "fail"
)

const EvidenceRecorded = "recorded"

type ArtifactRef struct {
	SHA256    string `json:"sha256"`
	Name      string `json:"name"`
	MediaType string `json:"media_type,omitempty"`
	Size      int64  `json:"size"`
}

// Evidence is immutable verification evidence for one criterion revision on
// one candidate. It is current only if Criterion.Rev is the criterion's
// current rev and CandidateID is the objective's current candidate.
type Evidence struct {
	Criterion       Ref           `json:"criterion"`
	CandidateID     string        `json:"candidate_id"`
	CandidateCommit string        `json:"candidate_commit"`
	Environment     string        `json:"environment"`
	Procedure       string        `json:"procedure"`
	Result          string        `json:"result"`
	Details         string        `json:"details,omitempty"`
	Artifacts       []ArtifactRef `json:"artifacts,omitempty"`
}

// ---------------------------------------------------------------- questions

const (
	QuestionOpen      = "open"
	QuestionAnswered  = "answered"
	QuestionWithdrawn = "withdrawn"
)

type Option struct {
	Key          string `json:"key"`
	Label        string `json:"label"`
	Consequences string `json:"consequences"`
}

type Answer struct {
	OptionKey string `json:"option_key,omitempty"`
	Text      string `json:"text,omitempty"`
}

// Question escalates a material ambiguity to the user before dependent work.
// Blocks lists the record IDs (tasks) whose work is blocked; empty means the
// whole objective waits.
type Question struct {
	Title          string   `json:"title"`
	Context        string   `json:"context"`
	Options        []Option `json:"options"`
	Recommendation string   `json:"recommendation"`
	Blocks         []string `json:"blocks,omitempty"`
	Source         string   `json:"source"`
	// Escalation is set on coordinator-generated questions:
	// "design_rounds" | "plan_rounds" | "review_cycles" | "product_finding" | "manual_model".
	Escalation string  `json:"escalation,omitempty"`
	SubjectID  string  `json:"subject_id,omitempty"`
	Answer     *Answer `json:"answer,omitempty"`
}

// ---------------------------------------------------------------- candidate / exception

const (
	CandidateBuilt       = "built"
	CandidateBuildFailed = "build_failed"
	CandidateSuperseded  = "superseded"
)

// TaskCommit is an approved task commit included in a candidate.
type TaskCommit struct {
	TaskID string `json:"task_id"`
	Rev    int    `json:"rev"`
	Commit string `json:"commit"`
}

type Candidate struct {
	Commit       string       `json:"commit"`
	Branch       string       `json:"branch"`
	Tasks        []TaskCommit `json:"tasks"`
	BuildCommand string       `json:"build_command"`
	Environment  string       `json:"environment"`
	BuildResult  string       `json:"build_result"` // pass | fail
	BuildLog     *ArtifactRef `json:"build_log,omitempty"`
	Notes        string       `json:"notes,omitempty"`
}

const (
	ExceptionAccepted = "accepted"
	ExceptionRevoked  = "revoked"
)

// Exception is the user's explicit acceptance of named gaps.
type Exception struct {
	Criteria  []string `json:"criteria,omitempty"` // criterion IDs accepted as unmet
	Findings  []string `json:"findings,omitempty"` // finding IDs accepted
	Rationale string   `json:"rationale"`
}
