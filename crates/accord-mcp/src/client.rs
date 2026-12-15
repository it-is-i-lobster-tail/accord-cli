//! MCP client helper for the `accord` CLI, the stdio bridge and test workers.

use std::time::Duration;

use rmcp::{
    ServiceExt,
    model::{
        CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig,
        GetPromptRequestParams, GetPromptResult, Implementation, JsonObject, Prompt,
        ProtocolVersion, Tool,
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

/// Restrict both endpoint discovery and explicit overrides to local HTTP.
/// Validate before sending the instance challenge or a credential.
pub fn check_local_url(url: &str) -> Result<(), ToolError> {
    let valid = reqwest::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "http"
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && u.host_str().is_some_and(|host| {
                host.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
            })
    });
    if !valid {
        return Err(ToolError::new(
            "invalid_arguments",
            "use a loopback HTTP URL with a numeric address, such as http://127.0.0.1:7337/mcp",
        ));
    }
    Ok(())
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
        check_local_url(url)?;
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

    /// The prompts visible to this client's identity (raw rmcp prompts).
    pub async fn list_prompts(&self) -> Result<Vec<Prompt>, ToolError> {
        self.list_prompts_service()
            .await
            .map_err(|e| service_error(&self.url, &e))
    }

    /// `prompts/get`: the text of the prompt's messages, joined.
    pub async fn get_prompt(&self, name: &str, args: Value) -> Result<String, ToolError> {
        let mut params = GetPromptRequestParams::new(name.to_owned());
        if let Value::Object(m) = args {
            params = params.with_arguments(m);
        }
        let r = self
            .get_prompt_service(params)
            .await
            .map_err(|e| service_error(&self.url, &e))?;
        Ok(r.messages
            .iter()
            .filter_map(|m| m.content.as_text().map(|t| t.text.clone()))
            .collect::<Vec<_>>()
            .join("\n\n"))
    }

    pub(crate) async fn list_prompts_service(&self) -> Result<Vec<Prompt>, ServiceError> {
        self.service.list_all_prompts().await
    }

    pub(crate) async fn get_prompt_service(
        &self,
        params: GetPromptRequestParams,
    ) -> Result<GetPromptResult, ServiceError> {
        self.service.get_prompt(params).await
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

/// Checks, without sending any credential, that the service at `url` knows
/// `instance_key` (the `instance_key` of `endpoint.json`): it must answer a
/// fresh nonce on `<url>/instance` with
/// [`accord_core::config::instance_proof`]. Anything else — nothing
/// listening, another program, another Accord service that took over a
/// stale port — is `unavailable`, so a token is never sent to it.
pub async fn verify_instance(url: &str, instance_key: &str) -> Result<(), ToolError> {
    check_local_url(url)?;
    let nonce = accord_core::ids::random_hex(16);
    let probe = format!(
        "{}{}?nonce={nonce}",
        url.trim_end_matches('/'),
        crate::http::INSTANCE_ROUTE_SUFFIX
    );
    let stale = |why: &str| {
        ToolError::new(
            codes::UNAVAILABLE,
            format!(
                "the service at {url} is not the accordd of this data directory ({why}); is accordd running?"
            ),
        )
    };
    let resp = tokio::time::timeout(CONNECT_TIMEOUT, http_client()?.get(&probe).send())
        .await
        .map_err(|_| unavailable(url, &"timed out"))?
        .map_err(|e| unavailable(url, &e))?;
    if !resp.status().is_success() {
        return Err(stale(&format!("instance check answered {}", resp.status())));
    }
    let body = tokio::time::timeout(CONNECT_TIMEOUT, resp.bytes())
        .await
        .map_err(|_| unavailable(url, &"timed out"))?
        .map_err(|e| unavailable(url, &e))?;
    let proof = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("proof").and_then(Value::as_str).map(str::to_owned));
    if proof.as_deref() != Some(accord_core::config::instance_proof(instance_key, &nonce).as_str())
    {
        return Err(stale("wrong instance proof"));
    }
    Ok(())
}

/// Move the local editor without restarting the MCP server or workers.
pub async fn set_editor_port(
    url: &str,
    owner: &str,
    key: Option<&str>,
    port: u16,
) -> Result<u16, ToolError> {
    check_local_url(url)?;
    if let Some(key) = key {
        verify_instance(url, key).await?;
    }
    let mut endpoint = reqwest::Url::parse(url)
        .map_err(|_| ToolError::new(codes::PROTOCOL, "invalid editor endpoint URL"))?;
    endpoint.set_path(&format!("/ui/api/port/{port}"));
    let mut response = http_client()?
        .post(endpoint)
        .timeout(CONNECT_TIMEOUT)
        .bearer_auth(owner)
        .send()
        .await
        .map_err(|e| unavailable(url, &e))?;
    match response.status() {
        reqwest::StatusCode::OK => {}
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
            return Err(ToolError::new(
                codes::UNAUTHORIZED,
                "changing the editor port requires the owner token",
            ));
        }
        reqwest::StatusCode::CONFLICT => {
            return Err(ToolError::new(
                codes::PROTOCOL,
                format!(
                    "cannot bind or save an editor port in {port}..={}, check the daemon logs",
                    port.saturating_add(999)
                ),
            ));
        }
        _ => {
            return Err(ToolError::new(
                codes::PROTOCOL,
                "cannot change editor port, check that accordd is up to date",
            ));
        }
    }
    let invalid = || ToolError::new(codes::PROTOCOL, "invalid editor port response");
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| invalid())? {
        if body.len() + chunk.len() > 5 {
            return Err(invalid());
        }
        body.extend_from_slice(&chunk);
    }
    std::str::from_utf8(&body)
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|n| *n >= port && *n - port < 1000)
        .ok_or_else(invalid)
}

/// Exchange an owner credential for a short-lived editor link on the local
/// daemon. Endpoint discovery supplies an instance key for the usual probe.
pub async fn editor_session_url(
    url: &str,
    owner: &str,
    instance_key: Option<&str>,
) -> Result<String, ToolError> {
    check_local_url(url)?;
    if let Some(key) = instance_key {
        verify_instance(url, key).await?;
    }
    let mut endpoint = reqwest::Url::parse(url)
        .map_err(|_| ToolError::new(codes::PROTOCOL, "invalid editor endpoint URL"))?;
    endpoint.set_path("/ui/api/session");
    let mut resp = http_client()?
        .post(endpoint.clone())
        .timeout(CONNECT_TIMEOUT)
        .bearer_auth(owner)
        .send()
        .await
        .map_err(|e| unavailable(url, &e))?;
    match resp.status() {
        reqwest::StatusCode::OK => {}
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
            return Err(ToolError::new(
                codes::UNAUTHORIZED,
                "opening an editor session requires the daemon's owner token",
            ));
        }
        status => {
            return Err(ToolError::new(
                codes::PROTOCOL,
                format!(
                    "editor session request returned {status}; check that accordd is running the same version as accord"
                ),
            ));
        }
    }

    let invalid = || ToolError::new(codes::PROTOCOL, "invalid editor session response");
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| invalid())? {
        if body.len() + chunk.len() > 4096 {
            return Err(invalid());
        }
        body.extend_from_slice(&chunk);
    }
    let grant: Value = serde_json::from_slice(&body).map_err(|_| invalid())?;
    let token = grant
        .get("token")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    if token == owner
        || token.len() != 67
        || !token
            .strip_prefix("ui_")
            .is_some_and(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(invalid());
    }
    if let Some(port) = grant.get("port") {
        let port = port
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or_else(invalid)?;
        endpoint.set_port(Some(port)).map_err(|_| invalid())?;
    }
    endpoint.set_path("/ui/");
    endpoint.set_fragment(Some(&format!("token={token}")));
    Ok(endpoint.into())
}

pub(crate) fn unavailable(url: &str, e: &dyn std::fmt::Display) -> ToolError {
    ToolError::new(
        codes::UNAVAILABLE,
        format!("accord service at {url} is unreachable ({e}); is accordd running?"),
    )
}
