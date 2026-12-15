//! Accord's service core: identities and permissions, the report protocol,
//! the workflow that derives jobs from the board, reads, and the
//! scheduler's write path (behaviour: docs/ARCHITECTURE.md).
//!
//! The [`Engine`] is the only way state changes: every mutation — a report
//! ([`Engine::report`]), an attempt outcome ([`Engine::finish_attempt`]), a
//! budget failure ([`Engine::budget_exhausted`]), a scheduler transaction
//! ([`Engine::exec`]) and a cursor ack ([`Engine::ack`]) — runs in exactly
//! one store write transaction, never nested. Reads use one read
//! transaction and never schedule work or write anything.
//!
//! After a write that appended events commits, the engine broadcasts a
//! [`Committed`] notice ([`Engine::subscribe`]); notices are never sent from
//! inside a transaction, never for a replayed or failed report.
//!
//! Modules:
//!
//! * [`permission`] — bearer tokens → [`Identity`], the op matrix, the finer
//!   approval / implementer / tester rules, read scope;
//! * [`validation`] — payload and gate rules;
//! * [`persona`] — role assignment and attempt tokens;
//! * [`workflow`] — derivation and `advance`;
//! * [`events`] — event pages, cursors and post-commit dispatch;
//! * [`report`] — the six-step check-in protocol;
//! * [`runtime`] — the scheduler's write path.
//!
//! # Sync and async
//!
//! The engine is synchronous: every method blocks on SQLite (and
//! [`Engine::report`] may run `git` for `objective.create`). From async code
//! call them inside `tokio::task::spawn_blocking`; [`Engine::report_async`],
//! [`Engine::authenticate_async`] and [`Engine::wait_events`] do that for
//! you.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod consult;
mod effects;
pub mod events;
mod manager;
pub mod permission;
pub mod persona;
pub mod plan;
mod reads;
pub mod report;
mod repository;
pub mod runtime;
pub mod tickets;
pub mod typed;
pub mod validation;
pub mod workflow;
#[doc(hidden)]
pub mod wtx;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use accord_core::config::Limits;
use accord_core::record::ArtifactRef;
use accord_core::service::{
    AckRequest, AckResponse, Activity, BackupResult, EventsPage, EventsRequest, GetRecordRequest,
    PutArtifactRequest, RecordWithHistory, Snapshot, SnapshotRequest, Status, ViewRequest,
};
use accord_core::timefmt::GO_ZERO;
use accord_core::{
    Clock, Config, Error, Event, EventType, Identity, Op, Receipt, Record, ReportRequest, Result,
    WorkspaceInspector,
};
use accord_store::{ReadTx, Store, WriteTx};
use serde_json::Value;
use time::OffsetDateTime;
use tokio::sync::broadcast;

pub use events::Committed;
pub use plan::{PlanSnapshot, PlanSource, SavePlan, StaticPlanSource};
pub use runtime::{AttemptOutcome, OutcomeKind};

/// An authorized worker check-in, captured at the board's event cursor.
pub struct WorkerCheckin {
    /// Board used to project typed inputs and communications.
    pub board: accord_board::Board,
    /// Current running job.
    pub job: accord_core::Job,
    /// The attempt's active assignment.
    pub assignment: accord_core::Assignment,
    /// Raw records in snapshot order, scoped to this job kind.
    pub records: Vec<Record>,
    /// Operations allowed by the job's phase.
    pub ops: Vec<Op>,
}

/// The StatusReason of an objective blocked because provider independence
/// cannot be satisfied.
pub const REASON_NO_INDEPENDENT_PROVIDER: &str = "no_independent_provider";

/// A callback reporting scheduler state for [`Engine::status`]:
/// `(scheduler_on, running_jobs)`.
pub type SchedulerInfo = Arc<dyn Fn() -> (bool, i64) + Send + Sync>;

/// Configures an [`Engine`].
#[derive(Clone)]
pub struct EngineOptions {
    /// The open store. Its clock should be `clock`.
    pub store: Store,
    /// The resolved service configuration (zero limits are filled from
    /// [`Config::default`]).
    pub config: Config,
    /// Build version (status, `service.started`).
    pub version: String,
    /// Unique service start that owns this engine's attempts. Empty generates an ID.
    pub instance: String,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// The owner's bearer token; empty disables user authentication.
    pub user_token: String,
    /// Observes worker worktrees; `None` trusts worker-supplied commits.
    pub inspector: Option<Arc<dyn WorkspaceInspector>>,
    /// The data directory (status, default backup location).
    pub data_dir: PathBuf,
}

/// The engine façade. Cheap to clone (an `Arc` inside); `Send` and `Sync`.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

/// Shared engine state.
pub(crate) struct Inner {
    effects: effects::Locks,
    pub(crate) store: Store,
    pub(crate) cfg: Config,
    pub(crate) version: String,
    pub(crate) instance: String,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) user_token: String,
    pub(crate) inspector: RwLock<Option<Arc<dyn WorkspaceInspector>>>,
    pub(crate) data_dir: PathBuf,
    pub(crate) started: OffsetDateTime,
    pub(crate) backup_lock: Mutex<()>,
    pub(crate) sched_info: Mutex<Option<SchedulerInfo>>,
    pub(crate) dispatch: broadcast::Sender<Committed>,
    /// Where plans, the selector and projects come from.
    pub(crate) plan_source: RwLock<Arc<dyn PlanSource>>,
    /// The plan of objectives created before plans (built-in default).
    pub(crate) legacy_plan: accord_plan::ResolvedPlan,
}

/// Capacity of the post-commit broadcast channel.
const DISPATCH_CAPACITY: usize = 256;

/// Fills zero limits from [`Config::default`] so a partially specified
/// config never yields zero bounds (which would escalate at once).
pub fn with_defaults(mut cfg: Config) -> Config {
    let d: Limits = Config::default().limits;
    let l = &mut cfg.limits;
    let set = |dst: &mut i64, v: i64| {
        if *dst <= 0 {
            *dst = v;
        }
    };
    set(&mut l.max_design_rounds, d.max_design_rounds);
    set(&mut l.max_plan_rounds, d.max_plan_rounds);
    set(&mut l.max_review_cycles, d.max_review_cycles);
    set(&mut l.max_correction_rounds, d.max_correction_rounds);
    set(&mut l.max_attempts_per_job, d.max_attempts_per_job);
    set(&mut l.max_concurrent_jobs, d.max_concurrent_jobs);
    set(&mut l.max_concurrent_provider, d.max_concurrent_provider);
    set(&mut l.max_objective_attempts, d.max_objective_attempts);
    let set_d = |dst: &mut accord_core::Duration, v: accord_core::Duration| {
        if dst.as_nanos() <= 0 {
            *dst = v;
        }
    };
    set_d(&mut l.job_timeout, d.job_timeout);
    set_d(&mut l.lease_duration, d.lease_duration);
    set_d(&mut l.retry_backoff_base, d.retry_backoff_base);
    set_d(&mut l.retry_backoff_max, d.retry_backoff_max);
    cfg
}

impl Inner {
    /// Runs `f` in one write transaction; after the commit, broadcasts the
    /// [`Committed`] notice `f` computed (if any).
    pub(crate) fn write<T>(
        &self,
        f: impl FnOnce(&mut WriteTx<'_>) -> Result<(T, Option<Committed>)>,
    ) -> Result<T> {
        let (v, c) = self.store.write(f)?;
        if let Some(c) = c {
            // No receivers is fine.
            let _ = self.dispatch.send(c);
        }
        Ok(v)
    }

    pub(crate) fn plan_source(&self) -> Arc<dyn PlanSource> {
        self.plan_source
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn inspector(&self) -> Option<Arc<dyn WorkspaceInspector>> {
        self.inspector
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Engine {
    /// Constructs an engine and appends a `service.started` event.
    pub fn new(o: EngineOptions) -> Result<Engine> {
        let (tx, _) = broadcast::channel(DISPATCH_CAPACITY);
        let started = o.clock.now();
        let cfg = with_defaults(o.config);
        let plan_source: Arc<dyn PlanSource> = Arc::new(StaticPlanSource::builtin(&cfg));
        let legacy_plan = accord_board::builtin_default_plan()?;
        let inner = Inner {
            effects: Default::default(),
            store: o.store,
            cfg,
            version: o.version,
            instance: if o.instance.is_empty() {
                accord_core::ids::new_instance_id()
            } else {
                o.instance
            },
            clock: o.clock,
            user_token: o.user_token,
            inspector: RwLock::new(o.inspector),
            data_dir: o.data_dir,
            started,
            backup_lock: Mutex::new(()),
            sched_info: Mutex::new(None),
            dispatch: tx,
            plan_source: RwLock::new(plan_source),
            legacy_plan,
        };
        let payload = payload_obj(&[
            ("version", Value::String(inner.version.clone())),
            ("instance", Value::String(inner.instance.clone())),
        ]);
        inner.write(|tx| {
            let start = tx.max_seq()?;
            tx.append_event(&Event {
                seq: 0,
                objective_id: String::new(),
                event_type: EventType::ServiceStarted.as_str().to_owned(),
                record_id: String::new(),
                record_rev: 0,
                actor: wtx::COORDINATOR.to_owned(),
                request_id: String::new(),
                payload: Some(payload),
                at: GO_ZERO,
            })?;
            Ok(((), events::committed(tx, start, "")?))
        })?;
        Ok(Engine {
            inner: Arc::new(inner),
        })
    }

    /// The resolved service configuration.
    pub fn config(&self) -> &Config {
        &self.inner.cfg
    }

    /// The service instance that owns workers launched for this engine.
    pub fn instance(&self) -> &str {
        &self.inner.instance
    }

    /// The store.
    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    /// The engine's current time.
    pub fn now(&self) -> OffsetDateTime {
        self.inner.clock.now()
    }

    /// Installs a callback [`Engine::status`] uses to report scheduler state.
    pub fn set_scheduler_info(&self, f: impl Fn() -> (bool, i64) + Send + Sync + 'static) {
        *self
            .inner
            .sched_info
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(f));
    }

    /// Replaces where plans, the selector and projects come from (the
    /// service installs its configuration repository). Objectives keep the
    /// plan they were resolved with.
    pub fn set_plan_source(&self, source: Arc<dyn PlanSource>) {
        *self
            .inner
            .plan_source
            .write()
            .unwrap_or_else(PoisonError::into_inner) = source;
    }

    /// The current plan configuration.
    pub fn skill_at(&self, name: &str, commit: &str) -> Result<Option<String>> {
        self.inner.plan_source().skill_at(name, commit)
    }

    /// The current plan library.
    pub fn plan_snapshot(&self) -> Result<PlanSnapshot> {
        self.inner.plan_source().loaded()
    }

    /// Replaces the workspace inspector (`None` trusts worker commits).
    pub fn set_inspector(&self, inspector: Option<Arc<dyn WorkspaceInspector>>) {
        *self
            .inner
            .inspector
            .write()
            .unwrap_or_else(PoisonError::into_inner) = inspector;
    }

    // ------------------------------------------------------------ identity

    /// Resolves a bearer token (`None` = no `Authorization` header) to an
    /// [`Identity`]. See [`permission`].
    pub fn authenticate(&self, bearer: Option<&str>) -> Result<Identity> {
        permission::authenticate(&self.inner, bearer)
    }

    /// [`Engine::authenticate`] on the blocking pool.
    pub async fn authenticate_async(&self, bearer: Option<String>) -> Result<Identity> {
        let eng = self.clone();
        spawn(move || eng.authenticate(bearer.as_deref())).await
    }

    /// The ops `who` may submit (the MCP layer's tool filter): for the user
    /// every op the matrix grants the user; for an attempt exactly its job
    /// kind's terminal ops plus `finding.open` and `question.ask` (plus
    /// `evidence.record` for verify). An attempt that can no longer act gets
    /// an empty list.
    pub fn allowed_ops(&self, who: &Identity) -> Vec<Op> {
        if who.viewer().is_some() {
            return Vec::new();
        }
        match who {
            Identity::User | Identity::Client { .. } => {
                permission::allowed_ops_for(accord_core::Persona::User, None)
            }
            Identity::Attempt { persona, .. } => {
                let found = self
                    .inner
                    .store
                    .read(|tx| -> Result<_> {
                        let j = permission::resolve(tx, who, self.instance())?
                            .ok_or_else(|| Error::unauthorized("worker identity required"))?
                            .job;
                        // A job outside any objective runs without a plan.
                        let plan = match tx.get_record(&j.objective_id) {
                            Ok(r) => {
                                let od = r.decode::<accord_core::record::Objective>()?;
                                plan::objective_plan(&od, &self.inner.legacy_plan)?
                            }
                            Err(e) if e.is_not_found() => None,
                            Err(e) => return Err(e.into()),
                        };
                        let phase = plan::job_phase_id(j.input.as_ref()).map(str::to_owned);
                        Ok((j.kind, plan, phase))
                    })
                    .ok();
                match found {
                    Some((k, plan, phase)) => permission::allowed_ops_in_plan(
                        plan.as_ref(),
                        *persona,
                        k,
                        phase.as_deref(),
                    ),
                    None => Vec::new(),
                }
            }
        }
    }

    // ------------------------------------------------------------ report

    /// The check-in protocol (see [`report`]).
    pub fn report(&self, who: &Identity, req: ReportRequest) -> Result<Receipt> {
        report::report(&self.inner, who, req, self.instance())
    }

    /// [`Engine::report`] on the blocking pool.
    pub async fn report_async(&self, who: Identity, req: ReportRequest) -> Result<Receipt> {
        let eng = self.clone();
        spawn(move || eng.report(&who, req)).await
    }

    /// The request ID of the first accepted report of `attempt_id` that
    /// contained a terminal op of its job kind, if any.
    pub fn attempt_terminal(&self, attempt_id: &str) -> Result<Option<String>> {
        self.inner
            .store
            .read(|tx| Ok(report::attempt_log(tx, attempt_id)?.terminal))
    }

    /// Whether a failed provider resume may launch again on this attempt.
    pub fn attempt_can_relaunch(&self, attempt_id: &str) -> Result<bool> {
        self.query(|tx| {
            let attempt = tx.get_attempt(attempt_id)?;
            let job = tx.get_job(&attempt.job_id)?;
            let log = report::attempt_log(tx, attempt_id)?;
            if attempt.owner != self.instance()
                || attempt.state != accord_core::AttemptState::Running
                || job.state != accord_core::JobState::Running
                || log.terminal.is_some()
                || log.parked.is_some()
            {
                return Ok(false);
            }
            let board = wtx::load_board(tx, &self.inner, &job.objective_id, false)?;
            Ok(
                board.objective_state() != accord_core::record::ObjectiveState::Cancelled
                    && board.open_result_tickets(&job.id).is_empty(),
            )
        })
    }

    // ------------------------------------------------------------ reads

    /// Captures all inputs to the worker check-in in one read transaction.
    pub fn worker_checkin(
        &self,
        who: &Identity,
        kinds: impl FnOnce(accord_core::JobKind) -> &'static [accord_core::record::Kind],
    ) -> Result<WorkerCheckin> {
        self.inner.store.read(|tx| {
            let mut agent = permission::resolve(tx, who, self.instance())?
                .ok_or_else(|| Error::unauthorized("worker check-in requires an attempt"))?;
            let objective = &agent.assignment.objective_id;
            let mut records = tx.list_records(objective, kinds(agent.job.kind))?;
            let board = wtx::load_board(tx, &self.inner, objective, false)?;
            workflow::refresh_job_answers(&board, &mut agent.job);
            if agent.job.kind == accord_core::JobKind::Verify {
                // A running job may have reported more evidence since launch.
                // Refresh just its work list, keeping the pinned handoff intact.
                let candidate = board
                    .current_candidate()
                    .filter(|c| c.rec.id == agent.job.subject_id);
                if let Some(candidate) = candidate
                    && let Some(input) = agent.job.input.as_mut()
                    && let Some(key) = input["verification_key"].as_str()
                    && board.verification_key(candidate).as_deref() == Some(key)
                {
                    input["criteria"] =
                        serde_json::json!(board.verification_criteria(candidate).remaining_ids());
                }
                records.retain(|record| {
                    record.kind != accord_core::Kind::Evidence
                        || candidate.is_some_and(|c| {
                            board
                                .evidence_by_id(&record.id)
                                .is_some_and(|e| board.evidence_current_for(e, c))
                        })
                });
            }
            let ops = permission::allowed_ops_in_plan(
                board.plan(),
                agent.assignment.persona,
                agent.job.kind,
                plan::job_phase_id(agent.job.input.as_ref()),
            );
            Ok(WorkerCheckin {
                board,
                records,
                ops,
                assignment: agent.assignment,
                job: agent.job,
            })
        })
    }

    /// An objective's records, assignments and jobs with the matching cursor.
    pub fn snapshot(&self, who: &Identity, req: SnapshotRequest) -> Result<Snapshot> {
        reads::snapshot(&self.inner, who, req)
    }

    /// Renders one of the six board views as JSON.
    pub fn view(&self, who: &Identity, req: ViewRequest) -> Result<Value> {
        reads::view(&self.inner, who, req)
    }

    /// Lists objective records (an agent sees only its own).
    pub fn list_objectives(&self, who: &Identity) -> Result<Vec<Record>> {
        reads::list_objectives(&self.inner, who)
    }

    /// A record and optionally its revisions.
    pub fn get_record(&self, who: &Identity, req: GetRecordRequest) -> Result<RecordWithHistory> {
        reads::get_record(&self.inner, who, req)
    }

    /// Authorized partial board for rendering the inbox only. Includes
    /// questions, context notes and asking jobs. None if no questions match.
    pub fn inbox_board(
        &self,
        who: &Identity,
        objective_id: &str,
        include_closed: bool,
    ) -> Result<Option<accord_board::Board>> {
        reads::inbox_board(&self.inner, who, objective_id, include_closed)
    }

    /// An objective's assignments, jobs and attempts.
    pub fn activity(&self, who: &Identity, objective_id: &str) -> Result<Activity> {
        reads::activity(&self.inner, who, objective_id)
    }

    /// Stores bytes content-addressed and indexes them.
    pub fn put_artifact(&self, who: &Identity, req: PutArtifactRequest) -> Result<ArtifactRef> {
        reads::put_artifact(&self.inner, who, req)
    }

    /// An artifact's bytes.
    pub fn get_artifact(&self, who: &Identity, sha256: &str) -> Result<Vec<u8>> {
        self.get_artifact_with_metadata(who, sha256)
            .map(|(bytes, _)| bytes)
    }

    /// Read an artifact and display metadata visible in the same grant.
    pub fn get_artifact_with_metadata(
        &self,
        who: &Identity,
        sha256: &str,
    ) -> Result<(Vec<u8>, ArtifactRef)> {
        reads::get_artifact(&self.inner, who, sha256)
    }

    /// Service health and counters.
    pub fn status(&self, who: &Identity) -> Result<Status> {
        reads::status(&self.inner, who)
    }

    /// A consistent snapshot into `dest_dir` (empty: `<data>/backups/<ts>`).
    /// User only.
    pub fn backup(&self, who: &Identity, dest_dir: &str) -> Result<BackupResult> {
        reads::backup(&self.inner, who, dest_dir)
    }

    /// Applies `retention.artifact_days`: deletes artifact blobs older than
    /// that many days that no record (current data or any revision) and no
    /// attempt log references (see `accord_store::Store::prune_artifacts`).
    /// Returns how many were deleted; does nothing when `artifact_days` is 0
    /// (keep forever). Run by `accordd` at start and then daily.
    pub fn prune_artifacts(&self) -> Result<usize> {
        reads::prune_artifacts(&self.inner)
    }

    // ------------------------------------------------------------ events

    /// Events after the consumer's cursor (or `after`), in a bounded page.
    /// Never writes.
    pub fn events(&self, who: &Identity, req: EventsRequest) -> Result<EventsPage> {
        events::events(&self.inner, who, &req)
    }

    /// Advances a consumer's cursor (monotonic, clamped to the newest event,
    /// scoped on first use).
    pub fn ack(&self, who: &Identity, req: AckRequest) -> Result<AckResponse> {
        events::ack(&self.inner, who, &req)
    }

    /// A receiver of post-commit notices.
    pub fn subscribe(&self) -> broadcast::Receiver<Committed> {
        self.inner.dispatch.subscribe()
    }

    /// Like [`Engine::events`], but when the page would be empty waits up
    /// to `timeout` for a commit and reads again. Returns an empty page on
    /// timeout.
    pub async fn wait_events(
        &self,
        who: &Identity,
        req: EventsRequest,
        timeout: std::time::Duration,
    ) -> Result<EventsPage> {
        events::wait_events(self.clone(), who.clone(), req, timeout).await
    }

    // ------------------------------------------------------------ runtime

    /// Runs `f` in one write transaction (the scheduler's single write
    /// path), then dispatches a [`Committed`] notice if events were
    /// appended. Inside `f`, use methods that accept the open transaction.
    pub fn exec<T>(&self, f: impl FnOnce(&mut WriteTx<'_>) -> Result<T>) -> Result<T> {
        runtime::exec(&self.inner, f)
    }

    /// Runs `f` in a read transaction.
    pub fn query<T>(&self, f: impl FnOnce(&ReadTx<'_>) -> Result<T>) -> Result<T> {
        self.inner.store.read(f)
    }

    /// The board of `objective_id` (with attempts), from one read
    /// transaction. For in-process use (scheduler prompts, tests); not
    /// identity-scoped.
    pub fn board(&self, objective_id: &str) -> Result<accord_board::Board> {
        self.inner
            .store
            .read(|tx| wtx::load_board(tx, &self.inner, objective_id, true))
    }

    /// The service config with the objective's overrides.
    pub fn objective_config(&self, objective_id: &str) -> Result<Config> {
        runtime::objective_config(&self.inner, objective_id)
    }

    /// Records an attempt's outcome and reconciles its job (see [`runtime`]).
    pub fn finish_attempt(&self, out: AttemptOutcome) -> Result<()> {
        runtime::finish_attempt(&self.inner, out)
    }

    /// Fails an objective whose attempt or cost budget is spent. Idempotent.
    pub fn budget_exhausted(&self, objective_id: &str, reason: &str) -> Result<()> {
        runtime::budget_exhausted(&self.inner, objective_id, reason)
    }

    /// Applies an exhausted budget inside the scheduler transaction that
    /// checked remaining demand, in-flight attempts and usage.
    pub fn budget_exhausted_in(
        &self,
        tx: &mut WriteTx<'_>,
        objective_id: &str,
        reason: &str,
    ) -> Result<()> {
        runtime::budget_exhausted_in(&self.inner, tx, objective_id, reason)
    }

    /// Issues a fresh bearer token for a running attempt in its own write
    /// transaction (see [`persona::issue_attempt_token`] for use inside
    /// [`Engine::exec`]).
    pub fn issue_attempt_token(&self, attempt_id: &str) -> Result<String> {
        self.inner
            .store
            .write(|tx| persona::issue_attempt_token(tx, attempt_id))
    }
}

/// Runs `f` on tokio's blocking pool.
pub(crate) async fn spawn<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::internal(format!("engine task failed: {e}")))?
}

fn payload_obj(pairs: &[(&str, Value)]) -> Value {
    Value::Object(
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    )
}
