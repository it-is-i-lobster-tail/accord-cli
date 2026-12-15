//! Accord's scheduler and executor, for workers that report over MCP
//! (behaviour: docs/ARCHITECTURE.md, "Scheduler and executor").
//!
//! The scheduler claims ready jobs, tracks attempts and leases, enforces
//! budgets and concurrency, detects system sleep and reconciles attempts
//! left behind by crashes. It never decides *what* work exists (only the
//! engine creates jobs) and never writes board records: every write goes
//! through [`Engine::exec`] (claims, leases, recovery bookkeeping) or
//! [`Engine::finish_attempt`] / [`Engine::budget_exhausted`].
//!
//! The executor, one tokio task per claimed attempt, prepares the workspace,
//! builds the prompt, launches the provider CLI with an MCP endpoint
//! pointing back at the service and the attempt's bearer token, and decides
//! the outcome from what the worker **reported** (its terminal report,
//! [`Engine::attempt_terminal`]), never from what it said.
//!
//! The engine, store and git are synchronous; every call runs on tokio's
//! blocking pool.
//!
//! Modules: [`tools`] (the MCP tool names prompts reference), `claim`,
//! `recovery`, `executor`, `workspace` (worktrees + the
//! [`WorkspaceInspector`]), `context`, `prompts`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod claim;
mod comms;
mod context;
mod executor;
mod planned;
mod prompts;
mod recovery;
pub mod tools;
mod workspace;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use accord_core::config::ProviderConfig;
use accord_core::{Clock, Error, EventType, Result, SystemClock, WorkspaceInspector};
use accord_engine::Engine;
use accord_provider::{Provider, ProviderError, ProviderSpec};
use time::OffsetDateTime;
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

pub use prompts::TRUST_BOUNDARY;
pub use workspace::{AUTHOR_EMAIL, IMPLEMENTER_AUTHOR, INTEGRATOR_AUTHOR};

/// The actor recorded on the execution events the scheduler appends
/// (`job.started`, `attempt.uncertain`, `attempt.reconciled`,
/// `service.resumed`): the scheduler is part of the service.
pub const EVENT_ACTOR: &str = "coordinator";

/// Default tick.
pub const DEFAULT_TICK: Duration = Duration::from_secs(2);

/// The smallest wall-clock gap between ticks that counts as a system sleep
/// (the threshold is `max(2 × tick, MIN_SLEEP_GAP)`).
pub const MIN_SLEEP_GAP: Duration = Duration::from_secs(30);

/// Stored worker logs are capped at this many bytes: the first and last
/// half are kept.
pub const MAX_LOG_BYTES: usize = 8 << 20;

/// Builds a provider by name.
pub type ProviderFactory = Arc<
    dyn Fn(&str, &ProviderConfig) -> std::result::Result<Arc<dyn Provider>, ProviderError>
        + Send
        + Sync,
>;

/// The default [`ProviderFactory`]: [`accord_provider::new_provider`].
pub fn default_providers() -> ProviderFactory {
    Arc::new(|name: &str, cfg: &ProviderConfig| {
        accord_provider::new_provider(
            name,
            &ProviderSpec {
                kind: cfg.kind.as_str().to_owned(),
                binary: cfg.binary.clone(),
                args: cfg.args.clone(),
                env: cfg.env.clone(),
            },
        )
    })
}

/// Configures a [`Scheduler`].
#[derive(Clone)]
pub struct SchedulerOptions {
    /// The engine (all reads and writes).
    pub engine: Engine,
    /// Worktrees under `<data_dir>/worktrees/<objective>/…`, worker logs
    /// under `<data_dir>/logs/`.
    pub data_dir: PathBuf,
    /// This service start; it owns the leases it takes. Empty: a fresh
    /// `inst_<uuid>`.
    pub instance: String,
    /// Tick interval (zero: [`DEFAULT_TICK`]).
    pub tick: Duration,
    /// The clock (leases, sleep detection, claims).
    pub clock: Arc<dyn Clock>,
    /// The service's own MCP endpoint, handed to workers.
    pub mcp_url: String,
    /// Builds providers (default [`default_providers`]); tests inject fakes.
    pub providers: Option<ProviderFactory>,
}

impl SchedulerOptions {
    /// Options with the defaults: a fresh instance ID, a 2s tick, the
    /// system clock and the real providers.
    pub fn new(engine: Engine, data_dir: impl Into<PathBuf>, mcp_url: impl Into<String>) -> Self {
        SchedulerOptions {
            engine,
            data_dir: data_dir.into(),
            instance: String::new(),
            tick: DEFAULT_TICK,
            clock: Arc::new(SystemClock),
            mcp_url: mcp_url.into(),
            providers: None,
        }
    }
}

/// An executor in flight.
struct Inflight {
    cancel: CancellationToken,
}

#[derive(Default)]
struct State {
    inflight: HashMap<String, Inflight>,
    /// Objectives already reported as over budget (until they claim again).
    budget_noted: HashSet<String>,
    /// Leftover workers of uncertain attempts that were sent SIGTERM, and
    /// when (see `recovery`).
    orphan_stops: HashMap<String, std::time::Instant>,
}

/// Claims jobs, runs one executor task per claimed attempt, keeps leases
/// alive, enforces budgets and concurrency, and reconciles attempts left
/// behind by crashes. See the crate documentation.
pub struct Scheduler {
    engine: Engine,
    instance: String,
    tick: Duration,
    clock: Arc<dyn Clock>,
    mcp_url: String,
    providers: ProviderFactory,
    layout: workspace::Layout,
    insp: Arc<workspace::InspectorState>,
    me: Weak<Scheduler>,
    /// Serializes ticks and recovery; holds the wall clock of the previous
    /// tick.
    tick_lock: tokio::sync::Mutex<Option<OffsetDateTime>>,
    state: Mutex<State>,
    running: watch::Sender<usize>,
    wake: Notify,
    healthy: AtomicBool,
    stopping: AtomicBool,
}

impl Scheduler {
    /// A scheduler with defaults applied.
    pub fn new(o: SchedulerOptions) -> Arc<Scheduler> {
        let instance = if o.instance.is_empty() {
            accord_core::ids::new_instance_id()
        } else {
            o.instance
        };
        let tick = if o.tick.is_zero() {
            DEFAULT_TICK
        } else {
            o.tick
        };
        let layout = workspace::Layout {
            data_dir: o.data_dir,
        };
        let insp = Arc::new(workspace::InspectorState::new(layout.clone()));
        let (running, _) = watch::channel(0);
        Arc::new_cyclic(|me| Scheduler {
            engine: o.engine,
            instance,
            tick,
            clock: o.clock,
            mcp_url: o.mcp_url,
            providers: o.providers.unwrap_or_else(default_providers),
            layout,
            insp,
            me: me.clone(),
            tick_lock: tokio::sync::Mutex::new(None),
            state: Mutex::new(State::default()),
            running,
            wake: Notify::new(),
            healthy: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
        })
    }

    /// This scheduler's instance ID (the owner of its leases).
    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// The [`WorkspaceInspector`] over this scheduler's worktrees, to be
    /// registered with [`Engine::set_inspector`]. It never calls back into
    /// the engine.
    pub fn inspector(self: &Arc<Self>) -> Arc<dyn WorkspaceInspector> {
        Arc::new(workspace::Inspector(self.insp.clone()))
    }

    /// True after a successful scheduling tick and until a failure or shutdown.
    pub fn healthy(&self) -> bool {
        self.healthy.load(Ordering::Acquire)
    }

    /// Recovers once, then ticks on the timer, on [`Scheduler::wake`] and on
    /// every engine commit notice until `shutdown` fires. On shutdown it
    /// stops claiming, cancels the provider runs and waits for the
    /// executors: their attempts are left `running` for the next start to
    /// reconcile.
    pub async fn run(self: &Arc<Self>, shutdown: CancellationToken) {
        self.stopping.store(false, Ordering::SeqCst);
        let mut commits = self.engine.subscribe();
        let mut commits_open = true;
        if !shutdown.is_cancelled()
            && let Err(e) = self.recover().await
        {
            tracing::error!(err = %e, "recovery failed");
            return;
        }
        let mut timer = tokio::time::interval(self.tick);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if shutdown.is_cancelled() {
                break;
            }
            let tick = self.tick_once().await;
            self.healthy.store(tick.is_ok(), Ordering::Release);
            if let Err(e) = tick {
                tracing::error!(err = %e, "tick failed");
            }
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = timer.tick() => {}
                () = self.wake.notified() => {}
                r = commits.recv(), if commits_open => {
                    if matches!(r, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                        commits_open = false;
                    }
                }
            }
        }
        self.healthy.store(false, Ordering::Release);
        self.stopping.store(true, Ordering::SeqCst);
        for c in self.lock().inflight.values() {
            c.cancel.cancel();
        }
        self.wait_idle().await;
    }

    /// Asks [`Scheduler::run`] to tick now.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Waits until no executor is in flight.
    pub async fn wait_idle(&self) {
        let mut rx = self.running.subscribe();
        let _ = rx.wait_for(|n| *n == 0).await;
    }

    /// The number of executors in flight.
    pub fn running(&self) -> usize {
        self.lock().inflight.len()
    }

    /// One tick: sleep detection, recovery of expired attempts, then
    /// claiming. Returns how many attempts it started.
    pub async fn tick_once(&self) -> Result<usize> {
        let mut last = self.tick_lock.lock().await;
        let now = self.clock.now();
        let mut first_err: Option<Error> = None;
        let mut note = |r: Result<()>| {
            if let Err(e) = r {
                tracing::warn!(err = %e, "tick step failed");
                first_err.get_or_insert(e);
            }
        };
        if let Some(prev) = *last {
            let gap = now - prev;
            if gap > time::Duration::try_from(self.sleep_threshold()).unwrap_or(time::Duration::MAX)
            {
                note(self.resumed(gap).await);
            }
        }
        *last = Some(now);
        note(self.stop_cancelled().await);
        note(self.recover_locked(false).await);
        let n = match self.claim().await {
            Ok(n) => n,
            Err(e) => {
                note(Err(e));
                0
            }
        };
        drop(last);
        match first_err {
            Some(e) => Err(e),
            None => Ok(n),
        }
    }

    /// Marks every running attempt that is not executing in this process as
    /// uncertain and reconciles all uncertain attempts. [`Scheduler::run`]
    /// calls it once at start.
    pub async fn recover(&self) -> Result<()> {
        let _g = self.tick_lock.lock().await;
        let eng = self.engine.clone();
        blocking(move || eng.recover_git()).await?;
        self.recover_locked(true).await
    }

    fn sleep_threshold(&self) -> Duration {
        (2 * self.tick).max(MIN_SLEEP_GAP)
    }

    /// Extends this instance's live leases by the observed gap instead of
    /// letting them expire, and records `service.resumed`.
    async fn resumed(&self, gap: time::Duration) -> Result<()> {
        let instance = self.instance.clone();
        let eng = self.engine.clone();
        let n = blocking(move || {
            eng.exec(|tx| {
                let n = tx.extend_leases(&instance, gap)?;
                let g = accord_core::Duration::from_nanos(
                    i64::try_from(gap.whole_nanoseconds()).unwrap_or(i64::MAX),
                );
                let payload = serde_json::json!({
                    "gap": g.to_string(),
                    "gap_seconds": gap.as_seconds_f64(),
                    "instance": instance,
                    "leases_extended": n,
                });
                tx.append_event(&sched_event("", EventType::ServiceResumed, "", payload))?;
                Ok(n)
            })
        })
        .await?;
        tracing::info!(gap = %gap, leases_extended = n, "resumed after sleep");
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stops the executors whose job the engine cancelled (a re-plan
    /// removed its role, ...) before they reported: their provider runs end
    /// now instead of at the next lease renewal, and recovery closes the
    /// attempts. Runs on every tick, i.e. on every engine commit notice.
    async fn stop_cancelled(&self) -> Result<()> {
        let live: Vec<(String, CancellationToken)> = self
            .lock()
            .inflight
            .iter()
            .filter(|(_, c)| !c.cancel.is_cancelled())
            .map(|(id, c)| (id.clone(), c.cancel.clone()))
            .collect();
        if live.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = live.iter().map(|(id, _)| id.clone()).collect();
        let eng = self.engine.clone();
        let cancelled: HashSet<String> = blocking(move || {
            let found: HashSet<String> = eng.query(|tx| {
                let mut out = HashSet::new();
                for id in ids {
                    if let Ok(a) = tx.get_attempt(&id)
                        && let Ok(j) = tx.get_job(&a.job_id)
                        && j.state == accord_core::JobState::Cancelled
                    {
                        out.insert(id);
                    }
                }
                Ok(out)
            })?;
            // A worker whose own accepted report ended its job (a selector
            // choosing the plan) is done: let it exit by itself.
            Ok(found
                .into_iter()
                .filter(|id| matches!(eng.attempt_terminal(id), Ok(None)))
                .collect())
        })
        .await?;
        for (id, cancel) in live {
            if cancelled.contains(&id) {
                tracing::info!(attempt = %id, "job cancelled; stopping its executor");
                cancel.cancel();
            }
        }
        Ok(())
    }

    fn inflight_ids(&self) -> HashSet<String> {
        self.lock().inflight.keys().cloned().collect()
    }

    fn publish_running(&self, st: &State) {
        self.running.send_replace(st.inflight.len());
    }
}

/// Runs `f` on tokio's blocking pool.
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::internal(format!("scheduler task failed: {e}")))?
}

/// Builds an execution event of the scheduler.
pub(crate) fn sched_event(
    objective_id: &str,
    typ: EventType,
    request_id: &str,
    payload: serde_json::Value,
) -> accord_core::Event {
    accord_core::Event {
        seq: 0,
        objective_id: objective_id.to_owned(),
        event_type: typ.as_str().to_owned(),
        record_id: String::new(),
        record_rev: 0,
        actor: EVENT_ACTOR.to_owned(),
        request_id: request_id.to_owned(),
        payload: Some(payload),
        at: accord_core::timefmt::GO_ZERO,
    }
}
