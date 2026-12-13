//! MCP client helper for the `accord` CLI, the stdio bridge and test workers.

use std::time::Duration;

use rmcp::{
    ServiceExt,
    model::{
        CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation,
        JsonObject, ProtocolVersion, Tool,
    },
    service::{ClientInitializeError, RoleClient, RunningService, ServiceError},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};

use crate::{
    backend::{ServerMeta, ToolDef, ToolError, codes},
    server::from_rmcp_tool,
};

/// How long connecting (TCP connect) may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// A connected MCP client (Streamable HTTP, bearer auth).
pub struct Client {
    service: RunningService<RoleClient, ClientConfig>,
    url: String,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").field("url", &self.url).finish()
    }
}

/// The reqwest client used for loopback MCP: never via a proxy (the
/// environment's `HTTPS_PROXY` must not capture loopback traffic), no
/// redirects, no idle pooling (rmcp's own default).
fn http_client() -> Result<reqwest::Client, ToolError> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0)
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .map_err(|e| ToolError::new(codes::INTERNAL, format!("build http client: {e}")))
}

impl Client {
    /// Connect and complete the MCP `initialize` handshake.
    ///
    /// Errors: `unauthorized` (HTTP 401), `unavailable` (cannot connect),
    /// `protocol_error` (anything else).
    pub async fn connect(url: &str, bearer: Option<&str>) -> Result<Client, ToolError> {
        Self::connect_as(url, bearer, "accord", env!("CARGO_PKG_VERSION")).await
    }

    /// [`connect`](Self::connect) with an explicit `clientInfo`.
    pub async fn connect_as(
        url: &str,
        bearer: Option<&str>,
        client_name: &str,
        client_version: &str,
    ) -> Result<Client, ToolError> {
        let mut cfg = StreamableHttpClientTransportConfig::with_uri(url.to_owned());
        if let Some(tok) = bearer {
            cfg = cfg.auth_header(tok.to_owned());
        }
        let transport = StreamableHttpClientTransport::with_client(http_client()?, cfg);
        let info = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new(client_name.to_owned(), client_version.to_owned()),
        )
        .with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE);
        let service = info
            .serve(transport)
            .await
            .map_err(|e| init_error(url, &e))?;
        Ok(Client {
            service,
            url: url.to_owned(),
        })
    }

    /// The URL this client is connected to.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// `serverInfo` and `instructions` from the handshake.
    pub fn server_info(&self) -> Option<ServerMeta> {
        let info = self.service.peer_info()?;
        let (name, version, title) = match &info.server_info {
            Some(i) => (i.name.clone(), i.version.clone(), i.title.clone()),
            None => (String::new(), String::new(), None),
        };
        Some(ServerMeta {
            name,
            version,
            title,
            instructions: info.instructions.clone(),
        })
    }

    /// Whether the underlying connection has terminated.
    pub fn is_closed(&self) -> bool {
        self.service.is_closed()
    }

    /// The tools visible to this client's identity.
    pub async fn list_tools(&self) -> Result<Vec<ToolDef>, ToolError> {
        Ok(self
            .list_rmcp_tools()
            .await?
            .iter()
            .map(from_rmcp_tool)
            .collect())
    }

    /// The raw rmcp tool list.
    pub async fn list_rmcp_tools(&self) -> Result<Vec<Tool>, ToolError> {
        self.list_tools_service()
            .await
            .map_err(|e| service_error(&self.url, &e))
    }

    pub(crate) async fn list_tools_service(&self) -> Result<Vec<Tool>, ServiceError> {
        self.service.list_all_tools().await
    }

    pub(crate) async fn call_service(
        &self,
        params: CallToolRequestParams,
    ) -> Result<CallToolResult, ServiceError> {
        self.service.call_tool(params).await
    }

    /// Call a tool. `args` must be a JSON object or null.
    ///
    /// `Ok` is the tool's structured content (or its text parsed as JSON);
    /// `Err` decodes the `{code, message, details}` convention, including
    /// JSON-RPC errors such as `unknown_tool`.
    pub async fn call(&self, tool: &str, args: Value) -> Result<Value, ToolError> {
        let result = self.call_raw(tool, args).await?;
        decode_result(result)
    }

    /// Call a tool and return the raw rmcp result.
    pub async fn call_raw(&self, tool: &str, args: Value) -> Result<CallToolResult, ToolError> {
        let arguments: Option<JsonObject> = match args {
            Value::Null => None,
            Value::Object(m) => Some(m),
            other => {
                return Err(ToolError::new(
                    "invalid_arguments",
                    format!("tool arguments must be a JSON object, got {other}"),
                ));
            }
        };
        let mut params = CallToolRequestParams::new(tool.to_owned());
        params.arguments = arguments;
        self.call_service(params)
            .await
            .map_err(|e| service_error(&self.url, &e))
    }

    /// Close the connection.
    pub async fn close(mut self) {
        let _ = self.service.close().await;
    }
}

/// Decode a tool result under the `{code, message, details}` convention.
pub fn decode_result(result: CallToolResult) -> Result<Value, ToolError> {
    let text = || {
        result
            .content
            .iter()
            .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let body = result
        .structured_content
        .clone()
        .or_else(|| serde_json::from_str::<Value>(&text()).ok());
    if result.is_error == Some(true) {
        return Err(body
            .as_ref()
            .and_then(ToolError::from_value)
            .unwrap_or_else(|| ToolError::new("tool_error", text())));
    }
    Ok(body.unwrap_or_else(|| Value::String(text())))
}

fn mcp_error(e: &rmcp::ErrorData) -> ToolError {
    e.data
        .as_ref()
        .and_then(ToolError::from_value)
        .unwrap_or_else(|| {
            ToolError::new(codes::PROTOCOL, e.message.to_string())
                .with_details(json!({ "rpc_code": e.code.0 }))
        })
}

pub(crate) fn service_error(url: &str, e: &ServiceError) -> ToolError {
    match e {
        ServiceError::McpError(err) => mcp_error(err),
        _ if e.is_authorization_required() => ToolError::new(
            codes::UNAUTHORIZED,
            format!("accord at {url} rejected the bearer token"),
        ),
        _ => unavailable(url, e),
    }
}

fn init_error(url: &str, e: &ClientInitializeError) -> ToolError {
    match e {
        ClientInitializeError::JsonRpcError(err) => mcp_error(err),
        _ if e.is_authorization_required() => ToolError::new(
            codes::UNAUTHORIZED,
            format!("accord at {url} rejected the bearer token"),
        ),
        _ => unavailable(url, e),
    }
}

pub(crate) fn unavailable(url: &str, e: &dyn std::fmt::Display) -> ToolError {
    ToolError::new(
        codes::UNAVAILABLE,
        format!("accord service at {url} is unreachable ({e}); is accordd running?"),
    )
}
