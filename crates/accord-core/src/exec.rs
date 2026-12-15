//! Execution rows — personas, actors, caller identities, assignments, jobs,
//! attempts — and the application event log.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

use crate::error::Error;
use crate::json::is_zero_i64;
use crate::record::ArtifactRef;

string_enum! {
    /// A role: responsibilities and permitted actions. Distinct from a model
    /// profile (provider, model, settings) and from an [`Assignment`] (an agent
    /// instance: persona + profile + session + budget for one subject).
    pub enum Persona("persona") {
        /// The human owner.
        User = "user",
        /// The service itself.
        Coordinator = "coordinator",
        /// Writes the research brief.
        Researcher = "researcher",
        /// Writes the design; checks plans.
        Architect = "architect",
        /// Challenges the design baseline.
        Challenger = "challenger",
        /// Proposes the task plan.
        Planner = "planner",
        /// Implements tasks.
        Implementer = "implementer",
        /// Reviews task candidates.
        Reviewer = "reviewer",
        /// Builds the integrated candidate.
        Integrator = "integrator",
        /// System tester, always a fresh session.
        Tester = "tester",
        /// Judges an objective's difficulty so the selector can choose its
        /// plan (`select` jobs).
        Selector = "selector",
        /// Writes the document of a phase of a custom `document` kind
        /// (`custom` jobs).
        Author = "author",
        /// Judges the document of a phase of a custom `document` kind
        /// (`custom_check` jobs).
        Checker = "checker",
        /// The objective's manager: the point of contact between the user
        /// and the working agents (`manage` jobs). Never approves as a
        /// checker, records evidence, accepts, changes criteria or plans,
        /// or writes to a repository.
        Manager = "manager",
    }
}

/// The personas of custom `document` phases: the author and the checker.
/// (Custom `changes` phases run as implementer and reviewer.)
pub const CUSTOM_PERSONAS: [Persona; 2] = [Persona::Author, Persona::Checker];

/// The worker personas of the phase roles, in pipeline order (Go
/// `model.AgentPersonas`). The selector is an agent persona too but runs no
/// phase.
pub const AGENT_PERSONAS: [Persona; 8] = [
    Persona::Researcher,
    Persona::Architect,
    Persona::Challenger,
    Persona::Planner,
    Persona::Implementer,
    Persona::Reviewer,
    Persona::Integrator,
    Persona::Tester,
];

impl Persona {
    /// Whether this is a worker persona (not the user or the coordinator).
    pub const fn is_agent(self) -> bool {
        !matches!(self, Persona::User | Persona::Coordinator)
    }

    /// The persona of a phase role: the phase kind (`research`, `design`,
    /// `breakdown`, `implement`, `integrate`, `verify`; `select` for the
    /// selector) and whether the agent checks the author's result.
    pub fn of_role(kind: &str, checker: bool) -> Option<Persona> {
        Some(match (kind, checker) {
            ("research", false) => Persona::Researcher,
            ("design", false) | ("breakdown", true) => Persona::Architect,
            ("design", true) => Persona::Challenger,
            ("breakdown", false) => Persona::Planner,
            ("implement", false) => Persona::Implementer,
            ("implement", true) => Persona::Reviewer,
            ("integrate", false) => Persona::Integrator,
            ("verify", false) => Persona::Tester,
            ("select", false) => Persona::Selector,
            _ => return None,
        })
    }
}

/// Who authored a change, as recorded in history. Renders (and parses) as
/// `"user"`, `"coordinator"` or `"<persona>:<assignment_id>"`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Actor {
    /// The author's persona.
    pub persona: Persona,
    /// Authenticated client name, when using a named user credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// The author's assignment; empty for the user and the coordinator.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub assignment_id: String,
}

impl Actor {
    /// The user.
    pub fn user() -> Self {
        Actor {
            client: None,
            persona: Persona::User,
            assignment_id: String::new(),
        }
    }
    /// The verified credential label for user-authored configuration changes.
    pub fn credential(&self) -> Option<String> {
        (self.persona == Persona::User).then(|| match &self.client {
            Some(name) => format!("client:{name}"),
            None => "owner".into(),
        })
    }
    /// The coordinator (the service itself).
    pub fn coordinator() -> Self {
        Actor {
            client: None,
            persona: Persona::Coordinator,
            assignment_id: String::new(),
        }
    }
    /// An agent acting under an assignment.
    pub fn agent(persona: Persona, assignment_id: impl Into<String>) -> Self {
        Actor {
            client: None,
            persona,
            assignment_id: assignment_id.into(),
        }
    }
}

impl fmt::Display for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(name) = &self.client {
            write!(f, "user:client:{name}")
        } else if self.assignment_id.is_empty() {
            f.write_str(self.persona.as_str())
        } else {
            write!(f, "{}:{}", self.persona, self.assignment_id)
        }
    }
}

impl FromStr for Actor {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        if let Some(name) = s.strip_prefix("user:client:") {
            return Ok(Actor {
                client: Some(name.into()),
                ..Actor::user()
            });
        }
        let (p, a) = s.split_once(':').unwrap_or((s, ""));
        Ok(Actor {
            client: None,
            persona: p.parse()?,
            assignment_id: a.to_owned(),
        })
    }
}

/// The authenticated caller of a service request.
///
/// Replaces Go's `api.Credential` and the coordinator's credential
/// resolution: the user presents the user token; a worker presents its
/// attempt-scoped token, which resolves to the attempt and everything it
/// belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Identity {
    /// The owner (user token).
    User,
    /// A verified, owner-issued client credential.
    Client {
        /// Public credential name.
        name: String,
        /// Optional restriction on an owner-issued credential.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        viewer: Option<crate::client_token::Viewer>,
        /// Fingerprint of the grant that authenticated this request.
        #[serde(skip)]
        generation: String,
    },
    /// A worker attempt (attempt token, valid while the attempt is running).
    Attempt {
        /// The attempt's assignment.
        assignment_id: String,
        /// The assignment's persona.
        persona: Persona,
        /// The assignment's objective.
        objective_id: String,
        /// The job being attempted.
        job_id: String,
        /// The attempt.
        attempt_id: String,
    },
}

impl Identity {
    /// The read-only grant, if this is a restricted client.
    pub fn viewer(&self) -> Option<&crate::client_token::Viewer> {
        match self {
            Self::Client { viewer, .. } => viewer.as_ref(),
            _ => None,
        }
    }

    /// The caller's persona.
    pub fn persona(&self) -> Persona {
        match self {
            Identity::User | Identity::Client { .. } => Persona::User,
            Identity::Attempt { persona, .. } => *persona,
        }
    }

    /// The history actor for changes the caller makes.
    pub fn actor(&self) -> Actor {
        match self {
            Identity::Client { name, .. } => Actor {
                client: Some(name.clone()),
                ..Actor::user()
            },
            Identity::User => Actor::user(),
            Identity::Attempt {
                persona,
                assignment_id,
                ..
            } => Actor::agent(*persona, assignment_id.clone()),
        }
    }

    /// Stable actor key used for receipt hashes and replay across credential rotation.
    pub fn receipt_actor(&self) -> String {
        if self.is_user() {
            "user".into()
        } else {
            self.actor().to_string()
        }
    }

    /// Whether the caller is the user.
    pub fn is_user(&self) -> bool {
        matches!(self, Identity::User | Identity::Client { viewer: None, .. })
    }

    /// The objective an attempt is confined to; `None` for the user.
    pub fn objective_id(&self) -> Option<&str> {
        match self {
            Identity::User | Identity::Client { .. } => None,
            Identity::Attempt { objective_id, .. } => Some(objective_id),
        }
    }

    /// The assignment of an attempt; `None` for the user.
    pub fn assignment_id(&self) -> Option<&str> {
        match self {
            Identity::User | Identity::Client { .. } => None,
            Identity::Attempt { assignment_id, .. } => Some(assignment_id),
        }
    }

    /// The attempt; `None` for the user.
    pub fn attempt_id(&self) -> Option<&str> {
        match self {
            Identity::User | Identity::Client { .. } => None,
            Identity::Attempt { attempt_id, .. } => Some(attempt_id),
        }
    }

    /// The job of an attempt; `None` for the user.
    pub fn job_id(&self) -> Option<&str> {
        match self {
            Identity::User | Identity::Client { .. } => None,
            Identity::Attempt { job_id, .. } => Some(job_id),
        }
    }
}

string_enum! {
    /// Assignment states.
    pub enum AssignmentState("assignment state") {
        /// In use.
        Active = "active",
        /// No longer used.
        Released = "released",
    }
}

/// An agent instance. Assignments persist through retries: a retried job
/// reuses the same assignment (same provider, model, session).
///
/// Subject scoping: architect/challenger/researcher/planner/integrator are per
/// objective (`subject_id` = objective ID); implementer/reviewer are per task
/// (`subject_id` = task ID); the tester gets a new assignment per candidate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assignment {
    /// `asg_<16 hex>`.
    pub id: String,
    /// Objective.
    pub objective_id: String,
    /// Persona.
    pub persona: Persona,
    /// Subject (objective, task or candidate ID).
    pub subject_id: String,
    /// The plan's agent name this assignment runs as (empty for assignments
    /// made before plans).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent: String,
    /// Model profile name.
    pub profile: String,
    /// Provider name.
    pub provider: String,
    /// Model.
    #[serde(default)]
    pub model: String,
    /// Effort setting.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effort: String,
    /// Provider session, explicit.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// State.
    pub state: AssignmentState,
    /// Attempts consumed.
    #[serde(default)]
    pub attempts: i64,
    /// Cost so far.
    #[serde(default)]
    pub cost_usd: f64,
    /// Creation time.
    #[serde(with = "crate::timefmt::rfc3339")]
    pub created_at: OffsetDateTime,
}

string_enum! {
    /// A unit of schedulable work. One persona per kind ([`JobKind::persona`]).
    pub enum JobKind("job kind") {
        /// researcher → brief.
        Research = "research",
        /// architect → sections + baseline.
        Design = "design",
        /// challenger → verdict on baseline.
        Challenge = "challenge",
        /// planner → plan + tasks.
        Plan = "plan",
        /// architect → verdict on plan.
        PlanCheck = "plan_check",
        /// implementer → candidate commit in the task worktree.
        Implement = "implement",
        /// reviewer → verdict on the task candidate.
        Review = "review",
        /// integrator → runnable candidate.
        Integrate = "integrate",
        /// tester → evidence + findings.
        Verify = "verify",
        /// selector → difficulty judgement for plan selection.
        Select = "select",
        /// author → the document of a custom `document` phase.
        Custom = "custom",
        /// checker → verdict on the document of a custom `document` phase.
        CustomCheck = "custom_check",
        /// the author of a finished phase → one field an interface request
        /// added to its outputs (persona: the phase author's).
        Supply = "supply",
        /// the author of a phase → the answer to a consultation (or a
        /// ruling on a dispute), in its own session (persona: the phase
        /// author's).
        Consult = "consult",
        /// manager → a reply to the user, context for inbox items, a
        /// digest or a ruling (persona: manager).
        Manage = "manage",
    }
}

impl JobKind {
    /// The persona that performs this kind of job (Go `model.JobPersona`).
    pub const fn persona(self) -> Persona {
        match self {
            JobKind::Research => Persona::Researcher,
            JobKind::Design => Persona::Architect,
            JobKind::Challenge => Persona::Challenger,
            JobKind::Plan => Persona::Planner,
            JobKind::PlanCheck => Persona::Architect,
            JobKind::Implement => Persona::Implementer,
            JobKind::Review => Persona::Reviewer,
            JobKind::Integrate => Persona::Integrator,
            JobKind::Verify => Persona::Tester,
            JobKind::Select => Persona::Selector,
            JobKind::Custom => Persona::Author,
            JobKind::CustomCheck => Persona::Checker,
            // Nominal: a supply job runs on the supplying phase author's
            // assignment, whatever its persona.
            JobKind::Supply => Persona::Author,
            // Nominal: a consult job runs on the consulted phase author's
            // assignment, whatever its persona.
            JobKind::Consult => Persona::Author,
            JobKind::Manage => Persona::Manager,
        }
    }

    /// The ops that end an attempt of this kind successfully; see
    /// [`crate::ops::terminal_ops`].
    pub fn terminal_ops(self) -> &'static [crate::ops::Op] {
        crate::ops::terminal_ops(self)
    }
}

string_enum! {
    /// Job states.
    pub enum JobState("job state") {
        /// Waiting for a worker (or for `not_before`).
        Queued = "queued",
        /// An attempt is running.
        Running = "running",
        /// Its terminal report was accepted.
        Succeeded = "succeeded",
        /// Attempts exhausted or permanent error.
        Failed = "failed",
        /// Superseded, objective cancelled, etc.
        Cancelled = "cancelled",
        /// Parked: its agent waits for the answers its result depends on;
        /// re-queued (same session) when they arrive.
        Waiting = "waiting",
    }
}

/// A job. Created only by the coordinator, in the same transaction as the
/// change that made it necessary; `dedupe_key` makes creation idempotent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    /// `job_<16 hex>`.
    pub id: String,
    /// Objective.
    pub objective_id: String,
    /// Kind.
    pub kind: JobKind,
    /// Record the job acts on (task, baseline, plan, candidate, output,
    /// objective).
    pub subject_id: String,
    /// Revision of the subject when queued.
    #[serde(default)]
    pub subject_rev: i64,
    /// Round.
    #[serde(default)]
    pub round: i64,
    /// Unique, e.g. `"review:task_x:<commit>"`.
    pub dedupe_key: String,
    /// Assignment that performs it.
    pub assignment_id: String,
    /// State.
    pub state: JobState,
    /// Attempts started, in total.
    #[serde(default)]
    pub attempts: i64,
    /// New in the Rust port (`jobs.attempt_base`): the value of `attempts`
    /// when the user last retried the job. Attempts counted against
    /// `max_attempts` are `attempts - attempt_base`.
    #[serde(default)]
    pub attempt_base: i64,
    /// Attempt budget since the last user retry.
    pub max_attempts: i64,
    /// Attempts abandoned (service restart, lost lease) since the last user
    /// retry (`jobs.abandoned`). They do not count against `max_attempts`;
    /// at [`MAX_ABANDONED_PER_JOB`] the job fails instead of resuming again.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub abandoned: i64,
    /// Not to be started before this time (retry backoff).
    #[serde(with = "crate::timefmt::rfc3339")]
    pub not_before: OffsetDateTime,
    /// Kind-specific extra context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// Last error.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// Creation time.
    #[serde(with = "crate::timefmt::rfc3339")]
    pub created_at: OffsetDateTime,
    /// Last update.
    #[serde(with = "crate::timefmt::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Abandoned attempts a job may have since the last user retry: the one
/// that reaches this bound fails the job instead of re-queuing it, so a job
/// whose attempts keep being abandoned does not loop forever.
pub const MAX_ABANDONED_PER_JOB: i64 = 5;

impl Job {
    /// Attempts consumed since the last user retry; abandoned attempts are
    /// not counted.
    pub fn attempts_used(&self) -> i64 {
        self.attempts - self.attempt_base - self.abandoned
    }

    /// Whether the attempt budget since the last user retry is spent.
    pub fn attempts_exhausted(&self) -> bool {
        self.attempts_used() >= self.max_attempts
    }
}

string_enum! {
    /// Attempt states.
    pub enum AttemptState("attempt state") {
        /// The worker is running.
        Running = "running",
        /// Its terminal report was accepted.
        Succeeded = "succeeded",
        /// Failed.
        Failed = "failed",
        /// Owner died or lease expired; must be reconciled before retry.
        Uncertain = "uncertain",
        /// Reconciled: no durable effect, safe to retry.
        Abandoned = "abandoned",
        /// Ended waiting for answers (`accord_park`, or an exit with an
        /// open request that blocks the result); costs no attempt budget.
        Parked = "parked",
    }
}

/// One execution of a job by one worker process. Its `request_id` is fixed
/// when the attempt starts, so recovery can ask "was this attempt's report
/// accepted?".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    /// `att_<16 hex>` (see [`crate::ids::attempt_id`]).
    pub id: String,
    /// Job.
    pub job_id: String,
    /// 1-based attempt number.
    pub n: i64,
    /// State.
    pub state: AttemptState,
    /// Service instance ID that holds the lease.
    pub owner: String,
    /// Provider session.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    /// The attempt's pre-allocated request ID.
    pub request_id: String,
    /// Lease expiry.
    #[serde(with = "crate::timefmt::rfc3339")]
    pub lease_expires_at: OffsetDateTime,
    /// Start time.
    #[serde(with = "crate::timefmt::rfc3339")]
    pub started_at: OffsetDateTime,
    /// End time; `None` while running (Go's zero time, `omitzero`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::timefmt::option"
    )]
    pub ended_at: Option<OffsetDateTime>,
    /// Error.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// Cost.
    #[serde(default)]
    pub cost_usd: f64,
    /// Raw worker output, stored as an artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<ArtifactRef>,
    /// New in the Rust port: sha256 hex of the attempt's bearer token (see
    /// [`crate::ids::token_hash`]). Valid only while `running`. Never
    /// serialised.
    #[serde(skip)]
    pub token_hash: String,
}

/// One entry in the append-only application event log. `seq` is a strictly
/// increasing global sequence, gap-free per commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Sequence number.
    pub seq: i64,
    /// Objective scope.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub objective_id: String,
    /// Event type, one of [`EventType`]'s strings. Kept as a string so the
    /// log can carry types this build does not know; see [`Event::kind`].
    #[serde(rename = "type")]
    pub event_type: String,
    /// Record concerned.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub record_id: String,
    /// Its revision.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub record_rev: i64,
    /// Actor string.
    pub actor: String,
    /// Report request.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub request_id: String,
    /// Type-specific payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    /// When.
    #[serde(with = "crate::timefmt::rfc3339")]
    pub at: OffsetDateTime,
}

impl Event {
    /// The typed event type, if known.
    pub fn kind(&self) -> Option<EventType> {
        self.event_type.parse().ok()
    }
}

string_enum! {
    /// Event types.
    pub enum EventType("event type") {
        /// A record was created.
        RecordCreated = "record.created",
        /// A record got a new revision.
        RecordUpdated = "record.updated",
        /// An approval was reopened because its target changed.
        ApprovalReopened = "approval.reopened",
        /// A report was accepted.
        ReportAccepted = "report.accepted",
        /// An objective changed phase.
        PhaseChanged = "objective.phase",
        /// An objective changed state.
        StatusChanged = "objective.status",
        /// An assignment was created.
        AssignmentCreated = "assignment.created",
        /// A job was queued.
        JobQueued = "job.queued",
        /// A job attempt started.
        JobStarted = "job.started",
        /// A job succeeded.
        JobSucceeded = "job.succeeded",
        /// A job failed.
        JobFailed = "job.failed",
        /// A job was cancelled.
        JobCancelled = "job.cancelled",
        /// A job parked: its agent waits for answers.
        JobWaiting = "job.waiting",
        /// An attempt became uncertain.
        AttemptUncertain = "attempt.uncertain",
        /// An uncertain attempt was reconciled.
        AttemptReconciled = "attempt.reconciled",
        /// Something was escalated to the user.
        Escalated = "escalated",
        /// The service started.
        ServiceStarted = "service.started",
        /// The service woke from sleep.
        ServiceResumed = "service.resumed",
    }
}
