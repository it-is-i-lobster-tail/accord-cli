//! The domain boundary: what the MCP layer needs from the engine.
//!
//! Everything crossing this boundary is plain data and generic JSON, so this
//! crate does not depend on the engine. The engine (or a test fake)
//! implements [`ToolBackend`].

use std::fmt;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One tool as advertised in `tools/list`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ToolDef {
    /// Tool name (`accord_board`, `submit_task`, ...).
    pub name: String,
    /// Human-readable title (sent as `title` and `annotations.title`).
    pub title: Option<String>,
    /// Description shown to the model.
    pub description: String,
    /// JSON Schema object for the arguments. A non-object value is replaced
    /// by `{"type":"object"}` when listed.
    pub input_schema: Value,
    /// `annotations.readOnlyHint`.
    pub read_only: bool,
    /// `annotations.destructiveHint` (only sent when `read_only` is false).
    pub destructive: bool,
    /// `annotations.idempotentHint` (only sent when `read_only` is false).
    pub idempotent: bool,
}

impl ToolDef {
    /// A mutating, non-destructive, non-idempotent tool.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
    ) -> Self {
        Self {
            name: name.into(),
            title: None,
            description: description.into(),
            input_schema,
            read_only: false,
            destructive: false,
            idempotent: false,
        }
    }

    /// Set the title.
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Mark the tool read-only.
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Mark the tool destructive.
    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    /// Mark the tool idempotent.
    pub fn idempotent(mut self) -> Self {
        self.idempotent = true;
        self
    }
}

/// One MCP prompt as advertised in `prompts/list`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PromptDef {
    /// Prompt name (`build_plan`).
    pub name: String,
    /// Human-readable title.
    pub title: Option<String>,
    /// What the prompt is for.
    pub description: String,
    /// Arguments: `(name, description, required)`.
    pub arguments: Vec<(String, String, bool)>,
}

/// The result of `prompts/get`: a description and one user message.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PromptText {
    /// Description of the rendered prompt.
    pub description: Option<String>,
    /// The text of the single user message.
    pub text: String,
}

/// `serverInfo` and `instructions` sent in the `initialize` result.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ServerMeta {
    pub name: String,
    pub version: String,
    pub title: Option<String>,
    pub instructions: Option<String>,
}

/// Authentication failed. Rendered as HTTP 401 with
/// `WWW-Authenticate: Bearer` and a JSON body `{code, message}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthError {
    pub message: String,
}

impl AuthError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
    /// No `Authorization: Bearer` header was supplied.
    pub fn missing() -> Self {
        Self::new("missing bearer token")
    }
    /// The token is unknown, expired or revoked.
    pub fn invalid() -> Self {
        Self::new("invalid or expired bearer token")
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AuthError {}

/// A tool-level error: `{code, message, details}`.
///
/// On the wire it is the body of an `isError: true` tool result (as
/// `structuredContent` and as compact JSON text). The [`crate::Client`]
/// decodes it back. Transport/protocol failures seen by the client are also
/// reported as `ToolError`s with the codes in [`codes`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolError {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Error codes produced by this crate itself (the engine adds its own,
/// e.g. `conflict`, `gate`, `not_found`).
pub mod codes {
    /// The tool does not exist or is not visible to this identity
    /// (JSON-RPC `-32602` error carrying this code in `data`).
    pub const UNKNOWN_TOOL: &str = "unknown_tool";
    /// The service could not be reached or the transport failed.
    pub const UNAVAILABLE: &str = "unavailable";
    /// HTTP 401: missing/invalid/expired token.
    pub const UNAUTHORIZED: &str = "unauthorized";
    /// The backend panicked or returned something unusable.
    pub const INTERNAL: &str = "internal";
    /// Unexpected protocol-level failure (JSON-RPC error without our data).
    pub const PROTOCOL: &str = "protocol_error";
}

impl ToolError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    /// The JSON body `{code, message, details?}`.
    pub fn to_value(&self) -> Value {
        let mut m = serde_json::Map::new();
        m.insert("code".into(), Value::String(self.code.clone()));
        m.insert("message".into(), Value::String(self.message.clone()));
        if let Some(d) = &self.details {
            m.insert("details".into(), d.clone());
        }
        Value::Object(m)
    }

    /// Decode `{code, message, details?}`; `None` if `v` is not that shape.
    pub fn from_value(v: &Value) -> Option<Self> {
        let o = v.as_object()?;
        Some(Self {
            code: o.get("code")?.as_str()?.to_owned(),
            message: o
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            details: o.get("details").filter(|d| !d.is_null()).cloned(),
        })
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ToolError {}

/// What the MCP layer needs from the engine.
///
/// The server calls [`authenticate`](Self::authenticate) on every HTTP
/// request (stateless transport), so it must be cheap (a hash lookup).
/// [`tools`](Self::tools) drives `tools/list` and is enforced on
/// `tools/call` before [`call`](Self::call) is invoked; `call` should still
/// apply its own permission checks (defence in depth).
///
/// `call` runs on its own tokio task: a client disconnect does not cancel
/// a mutation half-way.
#[async_trait]
pub trait ToolBackend: Send + Sync + 'static {
    type Identity: Clone + Send + Sync + 'static;

    /// Resolve a bearer token (`None` = no `Authorization` header) to an
    /// identity, or reject.
    async fn authenticate(&self, bearer: Option<&str>) -> Result<Self::Identity, AuthError>;

    /// Tools visible to this identity.
    fn tools(&self, who: &Self::Identity) -> Vec<ToolDef>;

    /// Execute a tool. `args` is always a JSON object (`{}` when omitted).
    /// A non-object `Ok` value is wrapped as `{"result": value}`.
    async fn call(&self, who: &Self::Identity, tool: &str, args: Value)
    -> Result<Value, ToolError>;

    /// Whether a disconnected client may drop the call future. A backend
    /// opting in must finish any already-started mutation independently.
    fn cancel_on_disconnect(&self, _tool: &str) -> bool {
        false
    }

    /// `serverInfo` / `instructions`.
    fn server_info(&self) -> ServerMeta;

    /// Whether the server advertises the prompts capability (default:
    /// no prompts).
    fn has_prompts(&self) -> bool {
        false
    }

    /// Prompts visible to this identity (default: none).
    fn prompts(&self, _who: &Self::Identity) -> Vec<PromptDef> {
        Vec::new()
    }

    /// Render prompt `name` with string arguments. The server only calls it
    /// for a prompt listed by [`prompts`](Self::prompts) for `who`.
    async fn get_prompt(
        &self,
        _who: &Self::Identity,
        name: &str,
        _args: serde_json::Map<String, Value>,
    ) -> Result<PromptText, ToolError> {
        Err(ToolError::new(
            codes::UNKNOWN_TOOL,
            format!("unknown prompt: {name}"),
        ))
    }
}
