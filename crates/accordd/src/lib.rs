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
//!    `<data>/endpoint.json` `{url, pid}`;
//! 6. start the scheduler (see [`start_scheduler`], the one integration
//!    point), unless `--no-scheduler`.
//!
//! On shutdown the HTTP server drains in-flight requests, the scheduler
//! winds down, `endpoint.json` is removed and the lock is released.
//!
//! # Bind address
//!
//! Without `--bind`, `accordd` listens on `127.0.0.1:7337` ([`DEFAULT_PORT`])
//! and, if that port is taken, on a free port chosen by the OS. An explicit
//! `--bind` is used as given (port 0 = any free port) and failing to bind it
//! is an error. Clients never assume the port: they read `endpoint.json`.

#![forbid(unsafe_code)]

use std::fs::File;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use accord_core::{Clock, SystemClock, config, ids};
use accord_engine::{Engine, EngineOptions};
use accord_mcp::tools::EngineBackend;
use accord_mcp::{HttpOptions, ServeError, serve_http};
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

// SCHEDULER: integration point. This is the only place the scheduler is
// constructed and started. When `accord-sched` is ready, add it to
// crates/accordd/Cargo.toml and replace the body below with:
//
//     let s = accord_sched::Scheduler::new(accord_sched::SchedulerOptions {
//         engine: cx.engine.clone(),
//         data_dir: cx.data_dir,
//         instance: cx.instance,
//         tick: cx.tick,
//         clock: cx.clock,
//         mcp_url: cx.mcp_url,
//         providers: None,
//     });
//     cx.engine.set_inspector(Some(s.inspector()));
//     let info = s.clone();
//     cx.engine.set_scheduler_info(move || (true, info.running()));
//     Some(tokio::spawn(async move {
//         if let Err(e) = s.run(cx.shutdown).await {
//             tracing::error!(error = %e, "scheduler stopped");
//         }
//     }))
//
// `--no-scheduler` never calls this function.
/// Starts the scheduler; returns its task, awaited on shutdown.
pub fn start_scheduler(cx: SchedulerContext) -> Option<JoinHandle<()>> {
    tracing::warn!(
        tick = ?cx.tick,
        mcp_url = %cx.mcp_url,
        data_dir = %cx.data_dir.display(),
        instance = %cx.instance,
        "this build has no scheduler linked in; serving the tools without background workers"
    );
    let _ = (&cx.clock, &cx.shutdown);
    cx.engine.set_scheduler_info(|| (false, 0));
    None
}

/// A started service.
pub struct Service {
    url: String,
    data_dir: PathBuf,
    engine: Engine,
    instance: String,
    shutdown: CancellationToken,
    server: JoinHandle<std::io::Result<()>>,
    scheduler: Option<JoinHandle<()>>,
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
    b.create(dir)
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
    /// Starts the service (steps 1–6 of the crate docs). The service runs
    /// until `shutdown` is cancelled; then call [`Service::wait`].
    pub async fn start(args: &Args, shutdown: CancellationToken) -> Result<Service, DaemonError> {
        let data_dir =
            std::path::absolute(args.data_dir()).map_err(io_setup("data directory".to_owned()))?;
        create_private_dir(&data_dir).map_err(io_setup(data_dir.display().to_string()))?;
        for sub in ["logs", "worktrees", "backups"] {
            let d = data_dir.join(sub);
            create_private_dir(&d).map_err(io_setup(d.display().to_string()))?;
        }
        let lock = lock(&data_dir)?;

        let cfg = config::load(&data_dir).map_err(|e| DaemonError::Config(e.message))?;
        cfg.validate().map_err(|e| DaemonError::Config(e.message))?;
        let user_token = config::ensure_user_token(&data_dir).map_err(setup("user token"))?;

        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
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

        let backend = Arc::new(EngineBackend::new(engine.clone(), VERSION));
        // Cancelled with `shutdown`, or by us if start-up fails after the
        // listener is up.
        let shutdown = shutdown.child_token();
        let opts = |bind: SocketAddr| HttpOptions {
            bind,
            allowed_hosts: args.allow_host.clone(),
            allowed_origins: args.allow_origin.clone(),
            ..HttpOptions::default()
        };
        let bound = match args.bind {
            Some(b) => serve_http(backend.clone(), opts(b), shutdown.clone()).await?,
            None => {
                let preferred = SocketAddr::from(([127, 0, 0, 1], DEFAULT_PORT));
                match serve_http(backend.clone(), opts(preferred), shutdown.clone()).await {
                    Ok(b) => b,
                    Err(ServeError::Bind { source, .. })
                        if source.kind() == std::io::ErrorKind::AddrInUse =>
                    {
                        tracing::info!(
                            port = DEFAULT_PORT,
                            "default port in use; picking a free port"
                        );
                        let any = SocketAddr::from(([127, 0, 0, 1], 0));
                        serve_http(backend.clone(), opts(any), shutdown.clone()).await?
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        };
        if let Err(e) = config::write_endpoint(
            &data_dir,
            &config::Endpoint {
                url: bound.url.clone(),
                pid: std::process::id(),
            },
        ) {
            shutdown.cancel();
            return Err(setup("endpoint file")(e));
        }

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
            data_dir,
            engine,
            instance,
            shutdown,
            server: bound.join,
            scheduler,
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
            () = self.shutdown.cancelled() => {}
            r = &mut self.server => {
                result = match r {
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
        if let Some(s) = self.scheduler.take()
            && tokio::time::timeout(SCHEDULER_GRACE, s).await.is_err()
        {
            tracing::warn!("scheduler did not stop in time");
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
