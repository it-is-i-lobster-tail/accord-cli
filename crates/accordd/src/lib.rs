//! `accordd`, the Accord service, as a library so it can be driven from
//! tests: [`Service::start`] does everything up to serving, [`Service::wait`]
//! serves until the shutdown token is cancelled and cleans up, [`run`] is
//! both.
//!
//! Start-up order:
//!
//! 1. resolve the data directory (`--home`, else `$ACCORD_HOME`, else the
//!    platform default) and create it and its `logs/`, `worktrees/`,
//!    `backups/` subdirectories;
//! 2. take an exclusive lock on `<data>/accord.lock` — a second instance on
//!    the same data directory refuses to start whatever its bind address;
//! 3. load and validate `config.json`; ensure `user.token` (0600);
//! 4. open the store and build the engine;
//! 5. serve MCP over loopback Streamable HTTP and write
//!    `<data>/endpoint.json` `{url, pid, instance_key}` (a fresh secret
//!    the service proves on `<url>/instance` so clients never send a token
//!    to another process on a stale URL);
//! 6. start artifact retention when `retention.artifact_days` > 0 (prune
//!    now, then every [`ARTIFACT_PRUNE_INTERVAL`]; see
//!    [`start_artifact_retention`]), even with `--no-scheduler`;
//! 7. start the scheduler (see [`start_scheduler`], the one integration
//!    point), unless `--no-scheduler`.
//!
//! On shutdown the HTTP server drains in-flight requests, the scheduler
//! winds down, `endpoint.json` is removed and the lock is released.
//!
//! # Bind address
//!
//! Without `--bind`, `accordd` listens on `127.0.0.1:7337` ([`DEFAULT_PORT`])
//! and tries up to 999 successive ports if occupied. An explicit
//! `--bind` is used as given (port 0 = any free port) and failing to bind it
//! is an error. Clients never assume the port: they read `endpoint.json`.

#![forbid(unsafe_code)]

pub mod config_repo;
mod ports;
pub mod ui;
use accord_ui::EditorPort;

use std::fs::File;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use accord_config::ConfigRepo;
use accord_core::{Clock, SystemClock, config, ids};
use accord_engine::{Engine, EngineOptions};
use accord_mcp::tools::EngineBackend;
use accord_mcp::{HttpOptions, ServeError, serve_http_with};
use accord_store::Store;
use clap::Parser;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// The build version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The port tried first when `--bind` is not given.
pub const DEFAULT_PORT: u16 = 7337;

/// How long the scheduler gets to wind down after the server has stopped.
const SCHEDULER_GRACE: StdDuration = StdDuration::from_secs(10);

/// How often artifact retention (`retention.artifact_days`) is applied
/// after the prune at start-up.
pub const ARTIFACT_PRUNE_INTERVAL: StdDuration = StdDuration::from_secs(24 * 60 * 60);

/// Applies artifact retention now and then every `every` until `shutdown`
/// (nothing when `retention.artifact_days` is 0). Failures are logged and
/// retried at the next interval.
pub fn start_artifact_retention(
    engine: Engine,
    every: StdDuration,
    shutdown: CancellationToken,
) -> Option<JoinHandle<()>> {
    if engine.config().retention.artifact_days <= 0 {
        return None;
    }
    Some(tokio::spawn(async move {
        loop {
            let eng = engine.clone();
            match tokio::task::spawn_blocking(move || eng.prune_artifacts()).await {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!(error = %e.message, "artifact retention"),
                Err(e) => tracing::warn!(error = %e, "artifact retention task"),
            }
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = tokio::time::sleep(every) => {}
            }
        }
    }))
}

/// Command-line arguments.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "accordd",
    version,
    about = "The Accord service: serves Accord's MCP tools on loopback HTTP and runs the agents' scheduler."
)]
pub struct Args {
    /// Data directory (default: $ACCORD_HOME or the platform default).
    #[arg(long, value_name = "DIR")]
    pub home: Option<PathBuf>,
    /// Listen address (loopback only). Default: 127.0.0.1:7337, or a free
    /// port if 7337 is taken. Port 0 picks a free port.
    #[arg(long, value_name = "ADDR")]
    pub bind: Option<SocketAddr>,
    /// Extra accepted Host header (e.g. a tunnel hostname); repeatable.
    #[arg(long = "allow-host", value_name = "HOST")]
    pub allow_host: Vec<String>,
    /// Extra accepted Origin (e.g. https://claude.ai); repeatable.
    #[arg(long = "allow-origin", value_name = "ORIGIN")]
    pub allow_origin: Vec<String>,
    /// Serve the tools but run no background workers.
    #[arg(long)]
    pub no_scheduler: bool,
    /// Scheduler tick interval (Go duration syntax, e.g. 2s, 500ms).
    #[arg(long, value_name = "DUR", default_value = "2s")]
    pub tick: accord_core::Duration,
    /// Debug logging.
    #[arg(short = 'v', long)]
    pub verbose: bool,
}

impl Args {
    /// Arguments for a data directory with everything else defaulted.
    pub fn for_home(home: impl Into<PathBuf>) -> Args {
        Args {
            home: Some(home.into()),
            bind: None,
            allow_host: Vec::new(),
            allow_origin: Vec::new(),
            no_scheduler: false,
            tick: accord_core::Duration::from_secs(2),
            verbose: false,
        }
    }

    /// The data directory these arguments select.
    pub fn data_dir(&self) -> PathBuf {
        match &self.home {
            Some(h) if !h.as_os_str().is_empty() => h.clone(),
            _ => config::data_dir(),
        }
    }
}

/// Why the service could not start or stopped with an error.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// Another `accordd` holds the data directory's lock.
    #[error("another accordd is already serving {0}")]
    AlreadyRunning(PathBuf),
    /// Invalid configuration.
    #[error("config: {0}")]
    Config(String),
    /// The listener could not be set up.
    #[error("listen: {0}")]
    Serve(#[from] ServeError),
    /// Anything else during start-up or shutdown.
    #[error("{0}")]
    Setup(String),
}

fn setup(what: &str) -> impl Fn(accord_core::Error) -> DaemonError + '_ {
    move |e| DaemonError::Setup(format!("{what}: {}", e.message))
}

fn io_setup(what: String) -> impl Fn(std::io::Error) -> DaemonError {
    move |e| DaemonError::Setup(format!("{what}: {e}"))
}

/// Everything the scheduler is built from (see [`start_scheduler`]).
pub struct SchedulerContext {
    /// The engine (the scheduler's only write path).
    pub engine: Engine,
    /// The data directory (worktrees, logs).
    pub data_dir: PathBuf,
    /// This service instance's ID (attempt ownership, recovery).
    pub instance: String,
    /// Tick interval.
    pub tick: StdDuration,
    /// The clock the engine uses.
    pub clock: Arc<dyn Clock>,
    /// The MCP URL workers are pointed at.
    pub mcp_url: String,
    /// Cancelled when the service shuts down.
    pub shutdown: CancellationToken,
}

// SCHEDULER: the only place the scheduler is constructed and started.
// `--no-scheduler` never calls this function.
/// Starts the scheduler; returns its task, awaited on shutdown.
pub fn start_scheduler(cx: SchedulerContext) -> Option<JoinHandle<()>> {
    let s = accord_sched::Scheduler::new(accord_sched::SchedulerOptions {
        engine: cx.engine.clone(),
        data_dir: cx.data_dir,
        instance: cx.instance,
        tick: cx.tick,
        clock: cx.clock,
        mcp_url: cx.mcp_url,
        providers: None,
    });
    // Commits are observed from the worktrees, never taken from workers.
    cx.engine.set_inspector(Some(s.inspector()));
    let info = Arc::downgrade(&s);
    cx.engine.set_scheduler_info(move || {
        info.upgrade().map_or((false, 0), |s| {
            (s.healthy(), i64::try_from(s.running()).unwrap_or(i64::MAX))
        })
    });
    Some(tokio::spawn(async move {
        let shutdown = cx.shutdown;
        let stop = shutdown.clone();
        let result = tokio::spawn(async move { s.run(stop).await }).await;
        if !shutdown.is_cancelled() {
            tracing::error!(?result, "scheduler stopped unexpectedly");
            shutdown.cancel();
        }
    }))
}

/// A started service.
pub struct Service {
    url: String,
    ports: Arc<ports::Ports>,
    data_dir: PathBuf,
    engine: Engine,
    instance: String,
    shutdown: CancellationToken,
    server: JoinHandle<std::io::Result<()>>,
    scheduler: Option<JoinHandle<()>>,
    retention: Option<JoinHandle<()>>,
    config_repo: ConfigRepo,
    _lock: File,
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Service")
            .field("url", &self.url)
            .field("data_dir", &self.data_dir)
            .field("instance", &self.instance)
            .finish()
    }
}

/// Creates `dir` (and parents) with mode 0700 on Unix.
fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)?;
    // DirBuilder's mode only applies to directories it creates; an existing
    // data directory must be tightened too (the database is not 0600).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Takes the exclusive data-directory lock.
fn lock(data_dir: &std::path::Path) -> Result<File, DaemonError> {
    let path = config::lock_file(data_dir);
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let f = opts
        .open(&path)
        .map_err(io_setup(path.display().to_string()))?;
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(DaemonError::AlreadyRunning(data_dir.to_path_buf()))
        }
        Err(std::fs::TryLockError::Error(e)) => {
            Err(DaemonError::Setup(format!("lock {}: {e}", path.display())))
        }
    }
}

impl Service {
    /// Starts the service (steps 1–7 of the crate docs). The service runs
    /// until `shutdown` is cancelled; then call [`Service::wait`].
    pub async fn start(args: &Args, shutdown: CancellationToken) -> Result<Service, DaemonError> {
        let data_dir =
            std::path::absolute(args.data_dir()).map_err(io_setup("data directory".to_owned()))?;
        accord_core::storage::check_home(&data_dir).map_err(setup("data directory"))?;
        Store::check_compatibility(&data_dir)
            .map_err(|e| DaemonError::Setup(format!("check database: {e}")))?;
        create_private_dir(&data_dir).map_err(io_setup(data_dir.display().to_string()))?;
        let lock = lock(&data_dir)?;
        if data_dir
            .join(config::RESTORE_MARKER)
            .try_exists()
            .map_err(io_setup("restore marker".to_owned()))?
        {
            return Err(DaemonError::Setup("Incomplete checkpoint restore. Keep this directory for inspection and retry in a fresh home.".into()));
        }
        for sub in ["logs", "worktrees", "backups"] {
            let d = data_dir.join(sub);
            create_private_dir(&d).map_err(io_setup(d.display().to_string()))?;
        }
        let cfg = config::load(&data_dir).map_err(|e| DaemonError::Config(e.message))?;
        cfg.validate().map_err(|e| DaemonError::Config(e.message))?;
        let user_token = config::ensure_user_token(&data_dir).map_err(setup("user token"))?;

        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        // <data>/config: plans, selector, projects, skills (one Git repo).
        let (config_repo, start_sync) = config_repo::open(&data_dir, &cfg, clock.clone())?;
        let ui_cfg = cfg.clone();
        let ui_token = user_token.clone();
        let store = Store::open(&data_dir, clock.clone())
            .map_err(|e| DaemonError::Setup(format!("open store: {e}")))?;
        let instance = ids::new_instance_id();
        let engine = Engine::new(EngineOptions {
            store,
            config: cfg,
            version: VERSION.to_owned(),
            instance: instance.clone(),
            clock: clock.clone(),
            user_token,
            inspector: None,
            data_dir: data_dir.clone(),
        })
        .map_err(setup("engine"))?;
        // Objectives choose their plan from the configuration repository
        // under <data>/config (plans, selector, projects, skills).
        engine.set_plan_source(Arc::new(config_repo.clone()));
        let backend =
            Arc::new(EngineBackend::new(engine.clone(), VERSION).with_config(config_repo.clone()));
        let shutdown = shutdown.child_token();
        let ports = ports::Ports::new(&data_dir, &ui_token, shutdown.clone());
        let ui = ui::router(
            ui::RepoBackend::new(
                config_repo.clone(),
                &ui_cfg,
                start_sync,
                engine.store().clone(),
            ),
            ui_token,
            &args.allow_host,
            &args.allow_origin,
            Arc::downgrade(&(ports.clone() as Arc<dyn EditorPort>)),
        );
        let ui = ports.shared_router(ui);
        // Proves to clients that read endpoint.json that this process is the
        // one it names (see `accord_mcp::verify_instance`).
        let instance_key = ids::random_hex(32);
        let opts = |bind: SocketAddr| HttpOptions {
            bind,
            allowed_hosts: args.allow_host.clone(),
            allowed_origins: args.allow_origin.clone(),
            instance_key: Some(instance_key.clone()),
            ..HttpOptions::default()
        };
        let mut defaults =
            ports::candidates(DEFAULT_PORT).map(|port| SocketAddr::from(([127, 0, 0, 1], port)));
        let mut addr = args.bind.unwrap_or_else(|| defaults.next().unwrap());
        let bound = loop {
            match serve_http_with(backend.clone(), opts(addr), shutdown.clone(), ui.clone()).await {
                Ok(bound) => break bound,
                Err(ServeError::Bind { source, .. })
                    if args.bind.is_none() && source.kind() == std::io::ErrorKind::AddrInUse =>
                {
                    addr = defaults.next().ok_or_else(|| {
                        DaemonError::Setup("all 1000 default ports are busy".into())
                    })?;
                }
                Err(e) => return Err(e.into()),
            }
        };
        if let Err(e) = ports.restore(bound.local_addr).await {
            shutdown.cancel();
            return Err(DaemonError::Setup(format!("editor port: {e}")));
        }
        if let Err(e) = config::write_endpoint(
            &data_dir,
            &config::Endpoint {
                url: bound.url.clone(),
                pid: std::process::id(),
                instance_key: instance_key.clone(),
            },
        ) {
            shutdown.cancel();
            return Err(setup("endpoint file")(e));
        }

        let retention =
            start_artifact_retention(engine.clone(), ARTIFACT_PRUNE_INTERVAL, shutdown.clone());

        let scheduler = if args.no_scheduler {
            engine.set_scheduler_info(|| (false, 0));
            None
        } else {
            start_scheduler(SchedulerContext {
                engine: engine.clone(),
                data_dir: data_dir.clone(),
                instance: instance.clone(),
                tick: args.tick.to_std(),
                clock,
                mcp_url: bound.url.clone(),
                shutdown: shutdown.clone(),
            })
        };

        tracing::info!(
            version = VERSION,
            instance = %instance,
            data = %data_dir.display(),
            url = %bound.url,
            scheduler = scheduler.is_some(),
            "accordd started"
        );
        Ok(Service {
            url: bound.url,
            ports,
            data_dir,
            engine,
            instance,
            shutdown,
            server: bound.join,
            scheduler,
            retention,
            config_repo,
            _lock: lock,
        })
    }

    /// The MCP endpoint URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The data directory.
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// The engine.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// The configuration repository (`<data>/config`), shared with the MCP
    /// tools and the web editor; the engine's plan source.
    pub fn config_repo(&self) -> &ConfigRepo {
        &self.config_repo
    }

    /// The web editor's URL (`http://<addr>/ui/`).
    pub fn ui_url(&self) -> String {
        let mut addr = *self.ports.shared.get().expect("service started");
        if let Some(port) = self.ports.separate_port() {
            addr.set_port(port);
        }
        format!("http://{addr}/ui/")
    }

    /// This instance's ID.
    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// Serves until the shutdown token is cancelled (or the server fails),
    /// then drains, stops the scheduler, removes `endpoint.json` and
    /// releases the lock.
    pub async fn wait(mut self) -> Result<(), DaemonError> {
        let mut result = Ok(());
        tokio::select! {
            biased;
            () = self.shutdown.cancelled() => {}
            r = &mut self.server => {
                result = match r {
                    // The server finishing as shutdown begins is the normal race.
                    Ok(Ok(())) if self.shutdown.is_cancelled() => Ok(()),
                    Ok(Ok(())) => Err(DaemonError::Setup("HTTP server stopped unexpectedly".into())),
                    Ok(Err(e)) => Err(DaemonError::Setup(format!("HTTP server: {e}"))),
                    Err(e) => Err(DaemonError::Setup(format!("HTTP server task: {e}"))),
                };
                self.shutdown.cancel();
            }
        }
        if !self.server.is_finished() {
            match (&mut self.server).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::warn!(error = %e, "HTTP server shutdown"),
                Err(e) => tracing::warn!(error = %e, "HTTP server task"),
            }
        }
        self.ports.drain().await;
        if let Some(s) = self.scheduler.take()
            && tokio::time::timeout(SCHEDULER_GRACE, s).await.is_err()
        {
            tracing::warn!("scheduler did not stop in time");
        }
        if let Some(r) = self.retention.take() {
            // Cancelled with the shutdown token; a prune in progress finishes.
            let _ = tokio::time::timeout(SCHEDULER_GRACE, r).await;
        }
        // Remove the endpoint only if it is still ours.
        if config::read_endpoint(&self.data_dir).is_ok_and(|ep| ep.url == self.url)
            && let Err(e) = config::remove_endpoint(&self.data_dir)
        {
            tracing::warn!(error = %e, "remove endpoint file");
        }
        tracing::info!("accordd stopped");
        result
    }
}

/// Starts the service and serves until `shutdown` is cancelled.
pub async fn run(args: Args, shutdown: CancellationToken) -> Result<(), DaemonError> {
    Service::start(&args, shutdown).await?.wait().await
}

/// Completes on SIGINT or SIGTERM (Ctrl-C elsewhere).
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
