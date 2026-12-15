//! Streamable HTTP transport on loopback with bearer authentication.

use std::{future::IntoFuture, io, net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use serde_json::json;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::{
    backend::{AuthError, ToolBackend, codes},
    server::{Authenticated, ToolServer},
};

/// Options for [`serve_http`].
#[derive(Debug, Clone)]
pub struct HttpOptions {
    /// Listen address. Must be loopback unless `allow_non_loopback`.
    /// Port 0 picks a free port (see [`BoundServer::local_addr`]).
    pub bind: SocketAddr,
    /// Endpoint path, default `/mcp`.
    pub path: String,
    /// Extra accepted `Host` values (`name` or `name:port`) besides
    /// `localhost`, `127.0.0.1` and `::1` — e.g. a tunnel hostname.
    pub allowed_hosts: Vec<String>,
    /// Extra accepted `Origin` values (with scheme; `:*` = any port) besides
    /// loopback `http://` origins. Requests without `Origin` (CLI clients)
    /// are always accepted; any other `Origin` is refused with 403.
    pub allowed_origins: Vec<String>,
    /// Reserved for embedded servers. The Accord daemon stays on loopback.
    pub allow_non_loopback: bool,
    /// After `shutdown` is cancelled, in-flight requests get this long to
    /// finish before their responses are cut off (default 10s). Connections
    /// still open one second later are dropped, so a stalled client cannot
    /// hold the server open.
    pub shutdown_grace: Duration,
    /// This service start's secret (`endpoint.json` `instance_key`). When
    /// set, `GET <path>/instance?nonce=<hex>` answers, without
    /// authentication, `{"proof": instance_proof(key, nonce)}` so clients
    /// can check who listens at a URL before sending a token.
    pub instance_key: Option<String>,
}

/// After the grace period cut off in-flight responses, connections get this
/// long to close before the server stops waiting for them.
const SHUTDOWN_CLOSE_MARGIN: Duration = Duration::from_secs(1);

/// Appended to the endpoint path for the instance proof route.
pub const INSTANCE_ROUTE_SUFFIX: &str = "/instance";

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            path: "/mcp".into(),
            allowed_hosts: Vec::new(),
            allowed_origins: Vec::new(),
            allow_non_loopback: false,
            shutdown_grace: Duration::from_secs(10),
            instance_key: None,
        }
    }
}

/// A running HTTP server.
#[derive(Debug)]
pub struct BoundServer {
    /// The actual bound address (resolves port 0).
    pub local_addr: SocketAddr,
    /// `http://<local_addr><path>`, the URL to give clients.
    pub url: String,
    /// Completes after `shutdown` is cancelled and in-flight requests have
    /// finished, or shortly after `shutdown_grace` if a connection stays open.
    pub join: JoinHandle<io::Result<()>>,
}

/// Errors from [`serve_http`].
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error(
        "refusing to listen on non-loopback address {0}. Bind 127.0.0.1 and use the local harness for remote sessions"
    )]
    NonLoopback(SocketAddr),
    #[error("invalid endpoint path {0:?}: must start with '/'")]
    BadPath(String),
    #[error("bind {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: io::Error,
    },
}

const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];
const LOOPBACK_ORIGINS: [&str; 3] = ["http://localhost:*", "http://127.0.0.1:*", "http://[::1]:*"];

/// Build the rmcp transport config: stateless, JSON responses, DNS-rebinding
/// protection on.
pub(crate) fn rmcp_config(
    opts: &HttpOptions,
    shutdown: &CancellationToken,
) -> StreamableHttpServerConfig {
    let hosts = LOOPBACK_HOSTS
        .iter()
        .map(|s| (*s).to_owned())
        .chain(opts.allowed_hosts.iter().cloned());
    let origins = LOOPBACK_ORIGINS
        .iter()
        .map(|s| (*s).to_owned())
        .chain(opts.allowed_origins.iter().cloned());
    StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_allowed_hosts(hosts)
        .with_allowed_origins(origins)
        .enforce_origin_validation()
        .with_cancellation_token(shutdown.child_token())
}

/// The axum router serving `backend` at `opts.path`, with the bearer auth
/// layer. Exposed for embedding into a larger router; [`serve_http`] is the
/// usual entry point. Cancelling `shutdown` ends in-flight MCP responses
/// immediately (rmcp semantics); `serve_http` cancels it only after draining.
pub fn router<B: ToolBackend>(
    backend: Arc<B>,
    opts: &HttpOptions,
    shutdown: &CancellationToken,
) -> Router {
    let factory_backend = backend.clone();
    let service = StreamableHttpService::new(
        move || Ok(ToolServer::new(factory_backend.clone())),
        Arc::new(NeverSessionManager::default()),
        rmcp_config(opts, shutdown),
    );
    let mcp = Router::new()
        .route_service(&opts.path, service)
        .layer(middleware::from_fn_with_state(backend, auth_layer::<B>));
    let Some(key) = opts.instance_key.clone() else {
        return mcp;
    };
    // Not behind the auth layer: it is how a client decides whether to send
    // its token at all. It reveals nothing but a proof for the given nonce.
    let hosts: Arc<Vec<String>> = Arc::new(opts.allowed_hosts.clone());
    let key: Arc<str> = key.into();
    mcp.route(
        &format!("{}{INSTANCE_ROUTE_SUFFIX}", opts.path),
        get(move |req: Request| {
            let (key, hosts) = (key.clone(), hosts.clone());
            async move { instance_route(&key, &hosts, &req) }
        }),
    )
}

/// `GET <path>/instance?nonce=<8–128 hex>` → `{"proof": …}`.
fn instance_route(key: &str, extra_hosts: &[String], req: &Request) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default();
    if !host_allowed(host, extra_hosts) {
        return (StatusCode::FORBIDDEN, "forbidden host").into_response();
    }
    let nonce = req
        .uri()
        .query()
        .unwrap_or_default()
        .split('&')
        .find_map(|kv| kv.strip_prefix("nonce="))
        .unwrap_or_default();
    if !(8..=128).contains(&nonce.len()) || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return (
            StatusCode::BAD_REQUEST,
            "nonce must be 8-128 hex characters",
        )
            .into_response();
    }
    let body = json!({ "proof": accord_core::config::instance_proof(key, nonce) }).to_string();
    let mut resp = (StatusCode::OK, body).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

/// Whether a `Host` header names loopback or one of `extra` (`name` or
/// `name:port`).
fn host_allowed(host: &str, extra: &[String]) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or_default()
    } else {
        host.rsplit_once(':').map_or(host, |(n, _)| n)
    };
    LOOPBACK_HOSTS.contains(&name) || extra.iter().any(|h| h == host || h == name)
}

/// Serve `backend` over Streamable HTTP until `shutdown` is cancelled.
pub async fn serve_http<B: ToolBackend>(
    backend: Arc<B>,
    opts: HttpOptions,
    shutdown: CancellationToken,
) -> Result<BoundServer, ServeError> {
    serve_http_with(backend, opts, shutdown, Router::new()).await
}

/// [`serve_http`] with `extra` routes merged into the same server (e.g. the
/// web editor at `/ui`). `extra` brings its own authentication and Host
/// checks; it must not use the MCP endpoint's paths.
pub async fn serve_http_with<B: ToolBackend>(
    backend: Arc<B>,
    opts: HttpOptions,
    shutdown: CancellationToken,
    extra: Router,
) -> Result<BoundServer, ServeError> {
    if !opts.allow_non_loopback && !opts.bind.ip().is_loopback() {
        return Err(ServeError::NonLoopback(opts.bind));
    }
    if !opts.path.starts_with('/') {
        return Err(ServeError::BadPath(opts.path));
    }
    let listener = tokio::net::TcpListener::bind(opts.bind)
        .await
        .map_err(|source| ServeError::Bind {
            addr: opts.bind,
            source,
        })?;
    let local_addr = listener.local_addr().map_err(|source| ServeError::Bind {
        addr: opts.bind,
        source,
    })?;
    // rmcp's own token aborts in-flight responses when cancelled, so it is
    // cancelled only after axum has drained (or the grace period expired).
    let rmcp_ct = CancellationToken::new();
    // Paths `extra` does not serve fall through to the MCP router, so every
    // unknown path stays behind the bearer check (401, not 404).
    let app = extra.fallback_service(router(backend, &opts, &rmcp_ct));
    let url = format!("http://{local_addr}{}", opts.path);
    let grace = opts.shutdown_grace;
    let join = tokio::spawn(async move {
        let serve = axum::serve(listener, app)
            .with_graceful_shutdown(shutdown.clone().cancelled_owned())
            .into_future();
        // axum's graceful shutdown waits for every open connection, and a
        // connection that never finishes sending its request head is never
        // idle. Without a deadline one stalled client keeps the server (and
        // the daemon behind it) alive for as long as it holds the socket.
        let deadline = {
            let rmcp_ct = rmcp_ct.clone();
            async move {
                shutdown.cancelled().await;
                tokio::time::sleep(grace).await;
                rmcp_ct.cancel();
                tokio::time::sleep(SHUTDOWN_CLOSE_MARGIN).await;
            }
        };
        let result = tokio::select! {
            result = serve => result,
            () = deadline => {
                tracing::warn!(
                    "connections still open after the shutdown grace period; no longer waiting for them"
                );
                Ok(())
            }
        };
        rmcp_ct.cancel();
        result
    });
    Ok(BoundServer {
        local_addr,
        url,
        join,
    })
}

/// Extract the bearer token. `Ok(None)` = no Authorization header;
/// `Err` = a header that is not `Bearer <token>`.
fn bearer_token(req: &Request) -> Result<Option<String>, AuthError> {
    let Some(value) = req.headers().get(header::AUTHORIZATION) else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .map_err(|_| AuthError::new("malformed Authorization header"))?;
    let (scheme, token) = value
        .trim()
        .split_once(' ')
        .ok_or_else(|| AuthError::new("Authorization header must be 'Bearer <token>'"))?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.trim().is_empty() {
        return Err(AuthError::new(
            "Authorization header must be 'Bearer <token>'",
        ));
    }
    Ok(Some(token.trim().to_owned()))
}

async fn auth_layer<B: ToolBackend>(
    State(backend): State<Arc<B>>,
    mut req: Request,
    next: Next,
) -> Response {
    let who = match bearer_token(&req) {
        Ok(tok) => backend.authenticate(tok.as_deref()).await,
        Err(e) => Err(e),
    };
    match who {
        Ok(who) => {
            req.extensions_mut().insert(Authenticated(who));
            next.run(req).await
        }
        Err(e) => unauthorized(&e),
    }
}

fn unauthorized(e: &AuthError) -> Response {
    let body = json!({ "code": codes::UNAUTHORIZED, "message": e.message }).to_string();
    let mut resp = (StatusCode::UNAUTHORIZED, body).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Bearer realm=\"accord\""),
    );
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}
