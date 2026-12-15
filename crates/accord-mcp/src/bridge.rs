//! stdio ↔ Streamable HTTP bridge (`accord mcp`) for hosts that only speak
//! stdio.
//!
//! The bridge is an MCP server on the given reader/writer whose
//! `tools/list` and `tools/call` are forwarded to the HTTP service with the
//! bearer token. It connects lazily (at `initialize`, retried on later
//! requests) and reconnects after the service restarts. While the service is
//! unreachable, `tools/call` returns an `isError` result with code
//! `unavailable` and `tools/list` a JSON-RPC error saying so.
//!
//! With [`run_stdio_bridge_resolving`] the upstream is resolved again
//! (`endpoint.json`) before every request, and when it carries an instance
//! key the service's identity is checked ([`crate::verify_instance`])
//! before the token is sent: a stale URL that another process now serves
//! yields `unavailable`, never the token.

use std::{sync::Arc, time::Duration};

use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CacheScope, CallToolRequestParams, CallToolResponse, GetPromptRequestParams,
        GetPromptResponse, InitializeRequestParams, InitializeResult, ListPromptsResult,
        ListToolsResult, PaginatedRequestParams, ServerConfig,
    },
    service::{RequestContext, ServiceError},
};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{
    backend::{ServerMeta, ToolError, codes},
    client::{Client, service_error, unavailable},
    server::{error_result, server_config},
};

/// How long the bridge waits for the service when (re)connecting.
const CONNECT_DEADLINE: Duration = Duration::from_secs(10);

/// Errors that end [`run_stdio_bridge`].
#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
    #[error("stdio MCP handshake failed: {0}")]
    Handshake(String),
    #[error("stdio bridge task failed: {0}")]
    Join(String),
}

/// Where the bridge sends requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    /// The MCP URL.
    pub url: String,
    /// The bearer token.
    pub token: Option<String>,
    /// The service's `endpoint.json` instance key: when set, the service at
    /// `url` must prove it ([`crate::verify_instance`]) before each request.
    pub instance_key: Option<String>,
}

/// Resolves the [`Upstream`] before every request, so a service restarted
/// on another port is followed and a stopped one is noticed. An `Err` is
/// reported to the stdio host as-is (use code `unavailable`).
pub type EndpointResolver = Arc<dyn Fn() -> Result<Upstream, ToolError> + Send + Sync>;

struct Bridge {
    resolve: EndpointResolver,
    client: tokio::sync::Mutex<Option<(Arc<Client>, Upstream)>>,
    info: std::sync::Mutex<Option<ServerMeta>>,
}

impl Bridge {
    fn default_meta() -> ServerMeta {
        ServerMeta {
            name: "accord".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            title: Some("Accord".into()),
            instructions: None,
        }
    }

    /// The current upstream client, connecting if needed. The upstream is
    /// resolved and (with an instance key) verified on every call; a client
    /// for another upstream is dropped.
    async fn client(&self) -> Result<Arc<Client>, ToolError> {
        let mut slot = self.client.lock().await;
        let up = match (self.resolve)() {
            Ok(up) => up,
            Err(e) => {
                *slot = None;
                return Err(e);
            }
        };
        if let Some(key) = &up.instance_key
            && let Err(e) = crate::client::verify_instance(&up.url, key).await
        {
            *slot = None;
            return Err(e);
        }
        if let Some((c, cur)) = slot.as_ref()
            && *cur == up
            && !c.is_closed()
        {
            return Ok(c.clone());
        }
        *slot = None;
        let url = up.url.clone();
        let connect = Client::connect_as(
            &url,
            up.token.as_deref(),
            "accord-mcp-bridge",
            env!("CARGO_PKG_VERSION"),
        );
        let c = match tokio::time::timeout(CONNECT_DEADLINE, connect).await {
            Ok(r) => Arc::new(r?),
            Err(_) => return Err(unavailable(&url, &"timed out connecting")),
        };
        if let Some(meta) = c.server_info()
            && let Ok(mut info) = self.info.lock()
        {
            *info = Some(meta);
        }
        *slot = Some((c.clone(), up));
        Ok(c)
    }

    /// Forget the client after a transport failure so the next request
    /// reconnects.
    async fn reset(&self, failed: &Arc<Client>) {
        let mut slot = self.client.lock().await;
        if slot.as_ref().is_some_and(|(c, _)| Arc::ptr_eq(c, failed)) {
            *slot = None;
        }
    }
}

fn rpc_error(e: &ToolError) -> ErrorData {
    ErrorData::internal_error(e.message.clone(), Some(e.to_value()))
}

impl ServerHandler for Bridge {
    fn get_info(&self) -> ServerConfig {
        let meta = self
            .info
            .lock()
            .ok()
            .and_then(|i| i.clone())
            .unwrap_or_else(Self::default_meta);
        server_config(&meta, true)
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        // Try to reach the service now so serverInfo/instructions are the
        // real ones; failure is not fatal (calls report `unavailable`).
        if let Err(e) = self.client().await {
            tracing::warn!(error = %e, "accord service not reachable at initialize");
        }
        context.peer.set_peer_info(request.clone());
        self.negotiate_initialize(&request)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        // Listing is read-only: retry once on a fresh connection.
        let mut last = None;
        for _ in 0..2 {
            let c = self.client().await.map_err(|e| rpc_error(&e))?;
            match c.list_tools_service().await {
                Ok(tools) => {
                    return Ok(ListToolsResult::with_all_items(tools)
                        .with_cache_scope(CacheScope::Private)
                        .with_ttl_ms(0));
                }
                Err(ServiceError::McpError(e)) => return Err(e),
                Err(e) => {
                    self.reset(&c).await;
                    last = Some(service_error(c.url(), &e));
                }
            }
        }
        Err(rpc_error(&last.unwrap_or_else(|| {
            ToolError::new(codes::UNAVAILABLE, "accord service unreachable")
        })))
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let c = self.client().await.map_err(|e| rpc_error(&e))?;
        match c.list_prompts_service().await {
            Ok(prompts) => Ok(ListPromptsResult::with_all_items(prompts)
                .with_cache_scope(CacheScope::Private)
                .with_ttl_ms(0)),
            Err(ServiceError::McpError(e)) => Err(e),
            Err(e) => {
                self.reset(&c).await;
                Err(rpc_error(&service_error(c.url(), &e)))
            }
        }
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        let c = self.client().await.map_err(|e| rpc_error(&e))?;
        let mut params = GetPromptRequestParams::new(request.name.clone());
        if let Some(a) = request.arguments {
            params = params.with_arguments(a);
        }
        match c.get_prompt_service(params).await {
            Ok(r) => Ok(r.into()),
            Err(ServiceError::McpError(e)) => Err(e),
            Err(e) => {
                self.reset(&c).await;
                Err(rpc_error(&service_error(c.url(), &e)))
            }
        }
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let c = match self.client().await {
            Ok(c) => c,
            Err(mut e) => {
                if e.code == codes::UNAVAILABLE && e.details.is_none() {
                    e = e.with_details(Value::String(
                        "The call was not sent. Retrying it (with the SAME request_id, if it has \
                         one) is safe."
                            .into(),
                    ));
                }
                return Ok(error_result(&e).into());
            }
        };
        let mut params = CallToolRequestParams::new(request.name.clone());
        params.arguments = request.arguments;
        match c.call_service(params).await {
            Ok(result) => Ok(result.into()),
            Err(ServiceError::McpError(e)) => Err(e),
            Err(e) => {
                self.reset(&c).await;
                let mut err = service_error(c.url(), &e);
                if err.code == codes::UNAVAILABLE {
                    err = err.with_details(Value::String(
                        "The call may or may not have been applied. Retrying the identical call \
                         with the SAME request_id is safe."
                            .into(),
                    ));
                }
                Ok(error_result(&err).into())
            }
        }
    }
}

/// Run an MCP server on `stdin`/`stdout` that proxies to the Streamable
/// HTTP service at `url` with `bearer_token`. Returns when the stdio peer
/// closes the stream.
pub async fn run_stdio_bridge<R, W>(
    url: String,
    bearer_token: Option<String>,
    stdin: R,
    stdout: W,
) -> Result<(), BridgeError>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let resolve: EndpointResolver = Arc::new(move || {
        Ok(Upstream {
            url: url.clone(),
            token: bearer_token.clone(),
            instance_key: None,
        })
    });
    run_stdio_bridge_resolving(resolve, stdin, stdout).await
}

/// [`run_stdio_bridge`] with the upstream endpoint resolved before every
/// request: the bridge starts (and answers `initialize`) even when the
/// service is down, follows it to a new URL after a restart, and (given an
/// instance key) sends the token only to the service that proves it.
pub async fn run_stdio_bridge_resolving<R, W>(
    resolve: EndpointResolver,
    stdin: R,
    stdout: W,
) -> Result<(), BridgeError>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let bridge = Bridge {
        resolve,
        client: tokio::sync::Mutex::new(None),
        info: std::sync::Mutex::new(None),
    };
    let running = bridge
        .serve((stdin, stdout))
        .await
        .map_err(|e| BridgeError::Handshake(e.to_string()))?;
    running
        .waiting()
        .await
        .map_err(|e| BridgeError::Join(e.to_string()))?;
    Ok(())
}
