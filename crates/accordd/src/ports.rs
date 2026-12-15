//! Keep MCP and the scheduler alive while switching the editor listener.
use accord_core::{config, ids};
use accord_ui::EditorPort;
use axum::{
    Router,
    extract::Request,
    http::{Method, StatusCode},
    middleware::{self, Next},
    response::Response,
};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU16, Ordering},
};
use tokio::{net::TcpListener, sync::Mutex};
use tokio_util::sync::CancellationToken;

pub fn candidates(start: u16) -> impl Iterator<Item = u16> {
    (start..=u16::MAX).take(1000)
}

pub struct Ports {
    path: PathBuf,
    owner_hash: String,
    shutdown: CancellationToken,
    app: OnceLock<Router>,
    tasks: tokio_util::task::TaskTracker,
    pub shared: OnceLock<SocketAddr>,
    separate: AtomicU16,
    active: Mutex<Option<CancellationToken>>,
}

impl Ports {
    pub fn new(home: &std::path::Path, owner: &str, shutdown: CancellationToken) -> Arc<Self> {
        Arc::new(Self {
            path: home.join(config::UI_PORT_FILE),
            owner_hash: ids::token_hash(owner),
            shutdown,
            app: OnceLock::new(),
            tasks: tokio_util::task::TaskTracker::new(),
            shared: OnceLock::new(),
            separate: AtomicU16::new(0),
            active: Mutex::new(None),
        })
    }

    // The MCP address remains the authenticated discovery/control endpoint.
    pub fn shared_router(self: &Arc<Self>, app: Router) -> Router {
        let _ = self.app.set(app.clone());
        let ports = self.clone();
        app.layer(middleware::from_fn(move |req: Request, next: Next| {
            let moved = ports.separate_port().is_some();
            async move {
                if moved
                    && !(req.method() == Method::POST
                        && (req.uri().path() == "/ui/api/session"
                            || req.uri().path().starts_with("/ui/api/port/")))
                {
                    return Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(axum::body::Body::empty())
                        .unwrap();
                }
                next.run(req).await
            }
        }))
    }

    pub async fn restore(&self, addr: SocketAddr) -> Result<(), String> {
        let _ = self.shared.set(addr);
        match std::fs::read_to_string(&self.path) {
            Ok(value) => {
                let port = value
                    .trim()
                    .parse::<std::num::NonZeroU16>()
                    .map_err(|_| "invalid ui-port")?;
                self.switch(port.get(), false).await?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        Ok(())
    }

    pub async fn drain(&self) {
        self.tasks.close();
        self.tasks.wait().await;
    }

    async fn switch(&self, preferred: u16, save: bool) -> Result<u16, String> {
        let mut active = self.active.lock().await;
        if self.shutdown.is_cancelled() {
            return Err("service shutting down".into());
        }
        let shared = *self.shared.get().ok_or("service starting")?;
        let current = self.separate_port().unwrap_or(shared.port());
        for port in candidates(preferred) {
            let listener = if port == current || port == shared.port() {
                None
            } else {
                match TcpListener::bind((shared.ip(), port)).await {
                    Ok(listener) => Some(listener),
                    Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
                    Err(e) => return Err(e.to_string()),
                }
            };
            if save {
                config::write_file_atomic(&self.path, preferred.to_string().as_bytes())
                    .map_err(|e| e.message)?;
            }
            if port == current {
                return Ok(port);
            }
            let next = listener.map(|listener| {
                let token = self.shutdown.child_token();
                let stop = token.clone();
                let app = self.app.get().expect("editor initialized").clone();
                self.tasks.spawn(async move {
                    if let Err(e) = axum::serve(listener, app)
                        .with_graceful_shutdown(stop.cancelled_owned())
                        .await
                    {
                        tracing::error!(error = %e, "editor listener failed");
                    }
                });
                token
            });
            self.separate
                .store(if next.is_some() { port } else { 0 }, Ordering::Release);
            if let Some(old) = std::mem::replace(&mut *active, next) {
                old.cancel();
            }
            return Ok(port);
        }
        Err(format!(
            "no free editor port in {preferred}..={}",
            preferred.saturating_add(999)
        ))
    }
}

#[async_trait::async_trait]
impl EditorPort for Ports {
    fn separate_port(&self) -> Option<u16> {
        let port = self.separate.load(Ordering::Acquire);
        (port != 0).then_some(port)
    }

    async fn change(&self, owner: &str, port: u16) -> Result<u16, StatusCode> {
        if !ids::token_matches(owner, &self.owner_hash) {
            return Err(StatusCode::FORBIDDEN);
        }
        self.switch(port, true).await.map_err(|e| {
            tracing::warn!(error = %e, "could not move editor");
            StatusCode::CONFLICT
        })
    }
}

#[test]
fn search_is_bounded_and_does_not_wrap() {
    assert_eq!(candidates(7337).count(), 1000);
    assert_eq!(candidates(7337).last(), Some(8336));
    assert_eq!(candidates(65534).collect::<Vec<_>>(), [65534, 65535]);
}
