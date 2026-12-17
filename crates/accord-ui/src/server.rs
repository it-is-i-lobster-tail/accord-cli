//! The axum router: JSON API under `/ui/api`, the embedded app under `/ui`.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    assets,
    backend::{BackendError, ConfigBackend},
    types::{ChangeNote, PreviewRequest},
};

/// Verifies a bearer token; returns the principal's display name (used as
/// the commit author) or `None` to refuse.
pub type TokenVerifier = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
type SessionIssuer = Arc<dyn Fn(&str) -> Option<(String, u64)> + Send + Sync>;

/// Optional daemon control. Only the owner can change the editor listener.
#[async_trait::async_trait]
pub trait EditorPort: Send + Sync {
    /// None while the editor shares the MCP listener.
    fn separate_port(&self) -> Option<u16>;
    /// Return the port actually bound, preserving the prior listener on failure.
    async fn change(&self, owner: &str, port: u16) -> Result<u16, StatusCode>;
}

/// Authentication and request-origin policy for the web editor.
#[derive(Clone)]
pub struct UiAuth {
    verifier: TokenVerifier,
    ports: Option<std::sync::Weak<dyn EditorPort>>,
    session_issuer: Option<SessionIssuer>,
    allowed_hosts: Vec<String>,
    allowed_origins: Vec<String>,
}

impl std::fmt::Debug for UiAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiAuth")
            .field("allowed_hosts", &self.allowed_hosts)
            .field("allowed_origins", &self.allowed_origins)
            .finish_non_exhaustive()
    }
}

impl UiAuth {
    /// Use the daemon's own verifier. The verifier must compare in constant
    /// time ([`constant_time_eq`] helps).
    pub fn new(verifier: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        Self {
            verifier: Arc::new(verifier),
            ports: None,
            session_issuer: None,
            allowed_hosts: Vec::new(),
            allowed_origins: Vec::new(),
        }
    }

    /// Accept exactly one token, compared in constant time.
    pub fn single_token(token: impl Into<String>, principal: impl Into<String>) -> Self {
        let token = token.into();
        let principal = principal.into();
        Self::new(move |candidate| {
            constant_time_eq(candidate.as_bytes(), token.as_bytes()).then(|| principal.clone())
        })
    }

    /// Enable POST /ui/api/session. Only an owner credential may return a
    /// fresh editor token and its lifetime in seconds.
    pub fn with_session_issuer(
        mut self,
        issue: impl Fn(&str) -> Option<(String, u64)> + Send + Sync + 'static,
    ) -> Self {
        self.session_issuer = Some(Arc::new(issue));
        self
    }

    /// Allow the daemon to move the web editor independently of MCP.
    pub fn with_ports(mut self, ports: std::sync::Weak<dyn EditorPort>) -> Self {
        self.ports = Some(ports);
        self
    }

    /// Accept an extra `Host` (`name` or `name:port`) besides loopback, e.g.
    /// a tunnel hostname.
    pub fn allow_host(mut self, host: impl Into<String>) -> Self {
        self.allowed_hosts.push(host.into().to_ascii_lowercase());
        self
    }

    /// Accept an extra `Origin` (with scheme) besides the request's own host.
    pub fn allow_origin(mut self, origin: impl Into<String>) -> Self {
        self.allowed_origins
            .push(origin.into().to_ascii_lowercase());
        self
    }

    fn host_allowed(&self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        let name = strip_port(&host);
        matches!(name, "localhost" | "127.0.0.1" | "[::1]")
            || self
                .allowed_hosts
                .iter()
                .any(|h| *h == host || h.as_str() == name)
    }

    fn origin_allowed(&self, origin: &str, host: &str) -> bool {
        let origin = origin.to_ascii_lowercase();
        let host = host.to_ascii_lowercase();
        origin == format!("http://{host}")
            || origin == format!("https://{host}")
            || self.allowed_origins.contains(&origin)
    }
}

fn strip_port(host: &str) -> &str {
    if host.starts_with('[') {
        return match host.find(']') {
            Some(end) => &host[..=end],
            None => host,
        };
    }
    match host.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name,
        _ => host,
    }
}

/// Compare two byte strings in time independent of where they differ and of
/// their lengths (both are hashed first).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let ha = Sha256::digest(a);
    let hb = Sha256::digest(b);
    let mut diff = 0u8;
    for (x, y) in ha.iter().zip(hb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// The authenticated principal of an API request.
#[derive(Debug, Clone)]
struct Principal(String);

#[derive(Clone)]
struct AppState {
    updates: Arc<crate::updates::Updates>,
    backend: Arc<dyn ConfigBackend>,
    auth: UiAuth,
}

/// Content-Security-Policy of every `/ui` response: same-origin only, no
/// inline script or style, no framing.
pub const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; font-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// The web editor's router: mount it at the root of the daemon's loopback
/// server (it serves `/ui`, `/ui/` and everything below).
pub fn router(backend: Arc<dyn ConfigBackend>, auth: UiAuth) -> Router {
    let mut session_route = get(session);
    if auth.session_issuer.is_some() {
        session_route = session_route.post(issue_session);
    }
    let state = AppState {
        backend,
        auth,
        updates: Arc::default(),
    };
    let api = Router::new()
        .route("/session", session_route)
        .route("/update", get(update))
        .route("/port/{port}", post(change_port))
        .route("/plans", get(list_plans))
        .route("/plans/validate", post(validate_plan))
        .route("/plans/preview", post(preview_plan))
        .route(
            "/plans/{name}",
            get(get_plan).put(save_plan).delete(delete_plan),
        )
        .route("/selector", get(get_selector).put(save_selector))
        .route("/selector/validate", post(validate_selector))
        .route("/choose-folder", post(choose_folder))
        .route("/projects", get(get_projects).put(save_projects))
        .route("/projects/validate", post(validate_projects))
        .route(
            "/projects/{name}",
            axum::routing::put(save_project).delete(delete_project),
        )
        .route("/status", get(status))
        .route(
            "/tools",
            get(|| async { ok(accord_core::tools::local_tools()) }),
        )
        .route(
            "/tools/status",
            post(|| async { ok(crate::local_tools::inspect().await) }),
        )
        .route("/skills", get(list_skills))
        .route(
            "/skills/{name}",
            get(get_skill).put(save_skill).delete(delete_skill),
        )
        .route("/profiles", get(list_profiles))
        .route("/schema", get(schema))
        .route("/usage", get(usage))
        .route("/history", get(history))
        .route("/history/{commit}/diff", get(diff))
        .route("/history/{commit}/rollback", post(rollback))
        .fallback(api_not_found)
        .layer(middleware::from_fn_with_state(state.clone(), api_guard))
        .with_state(state.clone());

    Router::new()
        .nest("/ui/api", api)
        .route("/ui", get(|| async { Redirect::permanent("/ui/") }))
        .route("/ui/", get(index))
        .route("/ui/index.html", get(index))
        .route("/ui/assets/{*file}", get(asset))
        .layer(middleware::from_fn_with_state(state, outer_guard))
}

// ---------------------------------------------------------------- middleware

fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "code": code, "message": message }))).into_response()
}

fn set_security_headers(headers: &mut HeaderMap) {
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
}

/// Every `/ui` request: Host must be loopback (DNS-rebinding protection);
/// every response gets the security headers.
async fn outer_guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned);
    let mut resp = match host {
        Some(h) if state.auth.host_allowed(&h) => next.run(req).await,
        Some(_) => error_response(StatusCode::FORBIDDEN, "forbidden", "Host not allowed"),
        None => error_response(StatusCode::BAD_REQUEST, "bad_request", "missing Host"),
    };
    set_security_headers(resp.headers_mut());
    resp
}

/// `/ui/api`: same-origin only, bearer token required, never cached.
async fn api_guard(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let mut resp = match check_api_request(&state.auth, &req) {
        Ok(principal) => {
            req.extensions_mut().insert(Principal(principal));
            next.run(req).await
        }
        Err(resp) => resp,
    };
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    resp
}

#[allow(clippy::result_large_err)]
fn check_api_request(auth: &UiAuth, req: &Request) -> Result<String, Response> {
    let headers = req.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default();
    let state_changing = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if let Some(origin) = headers.get(header::ORIGIN) {
        let ok = origin
            .to_str()
            .map(|o| auth.origin_allowed(o, host))
            .unwrap_or(false);
        if !ok {
            return Err(error_response(
                StatusCode::FORBIDDEN,
                "forbidden",
                "cross-origin request refused",
            ));
        }
    }
    if state_changing
        && headers
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("cross-site"))
    {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "forbidden",
            "cross-site request refused",
        ));
    }
    let unauthorized = |msg: &str| {
        let mut r = error_response(StatusCode::UNAUTHORIZED, "unauthorized", msg);
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"accord\""),
        );
        r
    };
    let Some(value) = headers.get(header::AUTHORIZATION) else {
        return Err(unauthorized("sign in: missing bearer token"));
    };
    let Some(token) = bearer(value) else {
        return Err(unauthorized(
            "Authorization header must be 'Bearer <token>'",
        ));
    };
    (auth.verifier)(token).ok_or_else(|| unauthorized("the token is not valid"))
}

fn bearer(value: &HeaderValue) -> Option<&str> {
    value
        .to_str()
        .ok()
        .and_then(|v| v.trim().split_once(' '))
        .filter(|(scheme, tok)| scheme.eq_ignore_ascii_case("bearer") && !tok.trim().is_empty())
        .map(|(_, tok)| tok.trim())
}

// ------------------------------------------------------------------- static

async fn index() -> Response {
    asset_response("index.html")
}

async fn asset(Path(file): Path<String>) -> Response {
    asset_response(&file)
}

fn asset_response(file: &str) -> Response {
    match assets::get(file) {
        Some((body, mime)) => {
            let mut resp = body.into_response();
            let headers = resp.headers_mut();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            resp
        }
        None => error_response(StatusCode::NOT_FOUND, "not_found", "no such file"),
    }
}

// ---------------------------------------------------------------------- API

struct ApiError(BackendError);

impl From<BackendError> for ApiError {
    fn from(e: BackendError) -> Self {
        Self(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self.0 {
            BackendError::NotFound(_) => StatusCode::NOT_FOUND,
            BackendError::Invalid { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            BackendError::BadRequest(_) => StatusCode::BAD_REQUEST,
            BackendError::Conflict(_) => StatusCode::CONFLICT,
            BackendError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let mut body = json!({ "code": self.0.code(), "message": self.0.to_string() });
        if let BackendError::Invalid { problems, .. } = &self.0 {
            body["problems"] = json!(problems);
        }
        (status, Json(body)).into_response()
    }
}

type ApiResult = Result<Response, ApiError>;

fn ok<T: serde::Serialize>(v: T) -> ApiResult {
    Ok(Json(v).into_response())
}

async fn api_not_found() -> Response {
    error_response(StatusCode::NOT_FOUND, "not_found", "no such API route")
}

/// Plan and skill names: lowercase letters, digits, `-` and `_`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
}

fn check_name(name: &str) -> Result<(), ApiError> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(BackendError::BadRequest(format!(
            "invalid name {name:?}: use lowercase letters, digits, '-' and '_'"
        ))
        .into())
    }
}

fn check_commit(id: &str) -> Result<(), ApiError> {
    if (4..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(BackendError::BadRequest(format!("invalid commit id {id:?}")).into())
    }
}

fn check_file(file: Option<&str>) -> Result<(), ApiError> {
    match file {
        Some(f)
            if f.is_empty()
                || f.starts_with('/')
                || f.contains('\\')
                || f.split('/')
                    .any(|seg| seg.is_empty() || seg == "." || seg == "..") =>
        {
            Err(BackendError::BadRequest(format!("invalid file path {f:?}")).into())
        }
        _ => Ok(()),
    }
}

fn note(
    principal: &Principal,
    message: Option<String>,
    expected_sha256: Option<String>,
) -> ChangeNote {
    ChangeNote {
        expected_sha256,
        author: principal.0.clone(),
        via: "web editor".into(),
        message: message
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct YamlBody {
    yaml: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveBody {
    expected_sha256: Option<String>,
    yaml: String,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillBody {
    expected_sha256: Option<String>,
    markdown: String,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectBody {
    expected_sha256: Option<String>,
    project: serde_json::Value,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct MessageQuery {
    expected_sha256: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileQuery {
    #[serde(default)]
    file: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RollbackBody {
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

async fn session(Extension(p): Extension<Principal>) -> ApiResult {
    ok(json!({ "principal": p.0 }))
}

async fn update(State(s): State<AppState>) -> ApiResult {
    let available = s.updates.available().await;
    let release_url = available.as_ref().map(|version| {
        format!("https://github.com/it-is-i-lobster-tail/accord-cli/releases/tag/v{version}")
    });
    ok(json!({ "available": available, "release_url": release_url }))
}

async fn change_port(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(port): Path<std::num::NonZeroU16>,
) -> Response {
    let Some(control) = s.auth.ports.as_ref().and_then(std::sync::Weak::upgrade) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(owner) = headers.get(header::AUTHORIZATION).and_then(bearer) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    match control.change(owner, port.get()).await {
        Ok(actual) => actual.to_string().into_response(),
        Err(status) => status.into_response(),
    }
}

async fn issue_session(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(issue) = &s.auth.session_issuer
        && let Some(owner) = headers.get(header::AUTHORIZATION).and_then(bearer)
        && let Some((token, expires_in)) = issue(owner)
    {
        let mut grant = json!({ "token": token, "expires_in": expires_in });
        if let Some(port) = s
            .auth
            .ports
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .and_then(|p| p.separate_port())
        {
            grant["port"] = json!(port);
        }
        return Json(grant).into_response();
    }
    error_response(
        StatusCode::FORBIDDEN,
        "forbidden",
        "only the owner may issue an editor session",
    )
}

async fn list_plans(State(s): State<AppState>) -> ApiResult {
    ok(s.backend.list_plans().await?)
}

async fn get_plan(State(s): State<AppState>, Path(name): Path<String>) -> ApiResult {
    check_name(&name)?;
    ok(s.backend.get_plan(&name).await?)
}

async fn validate_plan(State(s): State<AppState>, Json(b): Json<YamlBody>) -> ApiResult {
    ok(s.backend.validate_plan(&b.yaml).await?)
}

async fn preview_plan(State(s): State<AppState>, Json(b): Json<PreviewRequest>) -> ApiResult {
    if b.yaml.is_some() == b.name.is_some() {
        return Err(BackendError::BadRequest("give exactly one of yaml and name".into()).into());
    }
    if let Some(name) = &b.name {
        check_name(name)?;
    }
    ok(s.backend.preview_plan(b).await?)
}

async fn save_plan(
    State(s): State<AppState>,
    Extension(p): Extension<Principal>,
    Path(name): Path<String>,
    Json(b): Json<SaveBody>,
) -> ApiResult {
    check_name(&name)?;
    ok(s.backend
        .save_plan(&name, &b.yaml, note(&p, b.message, b.expected_sha256))
        .await?)
}

async fn delete_plan(
    State(s): State<AppState>,
    Extension(p): Extension<Principal>,
    Path(name): Path<String>,
    Query(q): Query<MessageQuery>,
) -> ApiResult {
    check_name(&name)?;

    ok(s.backend
        .delete_plan(&name, note(&p, q.message, q.expected_sha256))
        .await?)
}

async fn get_selector(State(s): State<AppState>) -> ApiResult {
    let mut doc = json!(s.backend.get_selector().await?);
    let starter = accord_plan::SelectorSpec::from_yaml(accord_plan::builtin::SELECTOR_EXAMPLE)
        .map_err(|_| BackendError::Internal("Invalid built-in selector".into()))?;
    doc["starter"] = json!(starter);
    ok(doc)
}

async fn validate_selector(State(s): State<AppState>, Json(b): Json<YamlBody>) -> ApiResult {
    ok(s.backend.validate_selector(&b.yaml).await?)
}

async fn save_selector(
    State(s): State<AppState>,
    Extension(p): Extension<Principal>,
    Json(b): Json<SaveBody>,
) -> ApiResult {
    ok(s.backend
        .save_selector(&b.yaml, note(&p, b.message, b.expected_sha256))
        .await?)
}

async fn choose_folder() -> ApiResult {
    ok(json!({ "path": crate::folder::choose().await? }))
}

async fn get_projects(State(s): State<AppState>) -> ApiResult {
    let mut doc = json!(s.backend.get_projects().await?);
    doc["folder_picker"] = json!(crate::folder::available());
    ok(doc)
}

async fn validate_projects(State(s): State<AppState>, Json(b): Json<YamlBody>) -> ApiResult {
    ok(s.backend.validate_projects(&b.yaml).await?)
}

async fn save_projects(
    State(s): State<AppState>,
    Extension(p): Extension<Principal>,
    Json(b): Json<SaveBody>,
) -> ApiResult {
    ok(s.backend
        .save_projects(&b.yaml, note(&p, b.message, b.expected_sha256))
        .await?)
}

async fn save_project(
    State(s): State<AppState>,
    Extension(p): Extension<Principal>,
    Path(name): Path<String>,
    Json(b): Json<ProjectBody>,
) -> ApiResult {
    check_name(&name)?;
    if !b.project.is_object() {
        return Err(BackendError::BadRequest("project must be an object".into()).into());
    }
    ok(s.backend
        .save_project(&name, b.project, note(&p, b.message, b.expected_sha256))
        .await?)
}

async fn delete_project(
    State(s): State<AppState>,
    Extension(p): Extension<Principal>,
    Path(name): Path<String>,
    Query(q): Query<MessageQuery>,
) -> ApiResult {
    check_name(&name)?;
    ok(s.backend
        .delete_project(&name, note(&p, q.message, q.expected_sha256))
        .await?)
}

async fn status(State(s): State<AppState>) -> ApiResult {
    ok(s.backend.status().await?)
}

async fn list_skills(State(s): State<AppState>) -> ApiResult {
    ok(s.backend.list_skills().await?)
}

async fn get_skill(State(s): State<AppState>, Path(name): Path<String>) -> ApiResult {
    check_name(&name)?;
    ok(s.backend.get_skill(&name).await?)
}

async fn save_skill(
    State(s): State<AppState>,
    Extension(p): Extension<Principal>,
    Path(name): Path<String>,
    Json(b): Json<SkillBody>,
) -> ApiResult {
    check_name(&name)?;
    ok(s.backend
        .save_skill(&name, &b.markdown, note(&p, b.message, b.expected_sha256))
        .await?)
}

async fn delete_skill(
    State(s): State<AppState>,
    Extension(p): Extension<Principal>,
    Path(name): Path<String>,
    Query(q): Query<MessageQuery>,
) -> ApiResult {
    check_name(&name)?;

    ok(s.backend
        .delete_skill(&name, note(&p, q.message, q.expected_sha256))
        .await?)
}

async fn list_profiles(State(s): State<AppState>) -> ApiResult {
    ok(s.backend.list_profiles().await?)
}

async fn schema(State(s): State<AppState>) -> ApiResult {
    ok(s.backend.schema().await?)
}

#[derive(Deserialize)]
struct UsageQuery {
    objective: Option<String>,
    #[serde(default)]
    after: i64,
}

async fn usage(State(s): State<AppState>, Query(q): Query<UsageQuery>) -> ApiResult {
    if q.after < 0 || q.objective.as_deref() == Some("") {
        return Err(BackendError::BadRequest("Invalid activity query".into()).into());
    }
    ok(s.backend.usage(q.objective, q.after).await?)
}

async fn history(State(s): State<AppState>, Query(q): Query<FileQuery>) -> ApiResult {
    check_file(q.file.as_deref())?;
    ok(s.backend.history(q.file.as_deref()).await?)
}

async fn diff(
    State(s): State<AppState>,
    Path(commit): Path<String>,
    Query(q): Query<FileQuery>,
) -> ApiResult {
    check_commit(&commit)?;
    check_file(q.file.as_deref())?;
    ok(s.backend.diff(&commit, q.file.as_deref()).await?)
}

async fn rollback(
    State(s): State<AppState>,
    Extension(p): Extension<Principal>,
    Path(commit): Path<String>,
    Json(b): Json<RollbackBody>,
) -> ApiResult {
    check_commit(&commit)?;
    check_file(b.file.as_deref())?;
    ok(s.backend
        .rollback(&commit, b.file.as_deref(), note(&p, b.message, None))
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ports() {
        assert_eq!(strip_port("localhost:8080"), "localhost");
        assert_eq!(strip_port("[::1]:9"), "[::1]");
        assert_eq!(strip_port("[::1]"), "[::1]");
        assert_eq!(strip_port("example.com"), "example.com");
    }

    #[test]
    fn constant_time() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }

    #[test]
    fn names() {
        assert!(valid_name("full"));
        assert!(valid_name("my-plan_2"));
        assert!(!valid_name("-x"));
        assert!(!valid_name("Full"));
        assert!(!valid_name("../x"));
        assert!(!valid_name(""));
    }
}
