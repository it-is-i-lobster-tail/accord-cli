//! The rmcp [`ServerHandler`] over a [`ToolBackend`]: per-identity
//! `tools/list` and `tools/call`.

use std::sync::Arc;

use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult,
        GetPromptRequestParams, GetPromptResponse, GetPromptResult, Implementation, JsonObject,
        ListPromptsResult, ListToolsResult, PaginatedRequestParams, Prompt, PromptArgument,
        PromptMessage, Role, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use serde_json::{Value, json};

use crate::backend::{PromptDef, PromptText, ServerMeta, ToolBackend, ToolDef, ToolError, codes};

/// The identity resolved by the HTTP auth layer, stored in the HTTP request
/// extensions (and so reachable from `RequestContext` through
/// `http::request::Parts`).
#[derive(Clone)]
pub(crate) struct Authenticated<I>(pub(crate) I);

/// An MCP server over a [`ToolBackend`].
///
/// The identity of each request is taken from the HTTP auth layer (see
/// [`crate::serve_http`]); when served over another transport (stdio,
/// in-memory) it falls back to the identity given to
/// [`ToolServer::with_identity`].
pub struct ToolServer<B: ToolBackend> {
    backend: Arc<B>,
    fixed: Option<B::Identity>,
}

impl<B: ToolBackend> Clone for ToolServer<B> {
    fn clone(&self) -> Self {
        Self {
            backend: self.backend.clone(),
            fixed: self.fixed.clone(),
        }
    }
}

impl<B: ToolBackend> ToolServer<B> {
    /// A server whose identity must come from the HTTP auth layer.
    pub fn new(backend: Arc<B>) -> Self {
        Self {
            backend,
            fixed: None,
        }
    }

    /// A server acting as `who` for every request that carries no
    /// HTTP-authenticated identity (stdio / in-process transports).
    pub fn with_identity(backend: Arc<B>, who: B::Identity) -> Self {
        Self {
            backend,
            fixed: Some(who),
        }
    }

    fn identity(&self, ctx: &RequestContext<RoleServer>) -> Result<B::Identity, ErrorData> {
        let from_http = ctx
            .extensions
            .get::<http::request::Parts>()
            .and_then(|p| p.extensions.get::<Authenticated<B::Identity>>())
            .map(|a| a.0.clone());
        from_http.or_else(|| self.fixed.clone()).ok_or_else(|| {
            ErrorData::invalid_request(
                "unauthenticated request",
                Some(ToolError::new(codes::UNAUTHORIZED, "unauthenticated request").to_value()),
            )
        })
    }
}

pub(crate) fn server_config(meta: &ServerMeta, prompts: bool) -> ServerConfig {
    let mut implementation = Implementation::new(meta.name.clone(), meta.version.clone());
    implementation.title = meta.title.clone();
    let caps = if prompts {
        ServerCapabilities::builder()
            .enable_tools()
            .enable_prompts()
            .build()
    } else {
        ServerCapabilities::builder().enable_tools().build()
    };
    let mut cfg = ServerConfig::new(caps).with_server_info(implementation);
    if let Some(instructions) = &meta.instructions {
        cfg = cfg.with_instructions(instructions.clone());
    }
    cfg
}

/// Convert a [`ToolDef`] into an rmcp [`Tool`].
pub fn to_rmcp_tool(def: &ToolDef) -> Tool {
    let schema: JsonObject = match &def.input_schema {
        Value::Object(m) => m.clone(),
        _ => {
            let mut m = JsonObject::new();
            m.insert("type".into(), Value::String("object".into()));
            m
        }
    };
    let mut ann = ToolAnnotations::new()
        .read_only(def.read_only)
        .open_world(false);
    if !def.read_only {
        ann = ann.destructive(def.destructive).idempotent(def.idempotent);
    }
    ann.title = def.title.clone();
    let mut tool = Tool::new(def.name.clone(), def.description.clone(), schema).annotate(ann);
    if let Some(t) = &def.title {
        tool = tool.with_title(t.clone());
    }
    tool
}

/// Convert an rmcp [`Tool`] back into a [`ToolDef`].
pub fn from_rmcp_tool(tool: &Tool) -> ToolDef {
    let ann = tool.annotations.clone().unwrap_or_default();
    ToolDef {
        name: tool.name.to_string(),
        title: tool.title.clone().or(ann.title),
        description: tool
            .description
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_default(),
        input_schema: Value::Object((*tool.input_schema).clone()),
        read_only: ann.read_only_hint.unwrap_or(false),
        destructive: ann.destructive_hint.unwrap_or(false),
        idempotent: ann.idempotent_hint.unwrap_or(false),
    }
}

/// Convert a [`PromptDef`] into an rmcp [`Prompt`].
pub(crate) fn to_rmcp_prompt(def: &PromptDef) -> Prompt {
    let args: Vec<PromptArgument> = def
        .arguments
        .iter()
        .map(|(n, d, r)| {
            PromptArgument::new(n.clone())
                .with_description(d.clone())
                .with_required(*r)
        })
        .collect();
    let mut p = Prompt::new(
        def.name.clone(),
        Some(def.description.clone()),
        (!args.is_empty()).then_some(args),
    );
    if let Some(t) = &def.title {
        p = p.with_title(t.clone());
    }
    p
}

/// Convert a [`PromptText`] into an rmcp [`GetPromptResult`].
pub(crate) fn to_rmcp_prompt_result(p: PromptText) -> GetPromptResult {
    let r = GetPromptResult::new(vec![PromptMessage::new_text(Role::User, p.text)]);
    match p.description {
        Some(d) => r.with_description(d),
        None => r,
    }
}

/// Render a successful backend value as a tool result: compact JSON text
/// plus `structuredContent` (always an object).
pub(crate) fn success_result(value: Value) -> CallToolResult {
    let value = match value {
        Value::Object(_) => value,
        other => json!({ "result": other }),
    };
    CallToolResult::structured(value)
}

/// Render a [`ToolError`] as an `isError: true` tool result.
pub(crate) fn error_result(err: &ToolError) -> CallToolResult {
    CallToolResult::structured_error(err.to_value())
}

pub(crate) fn unknown_tool_error(name: &str) -> ErrorData {
    let msg = format!("unknown tool or not permitted for this identity: {name}");
    ErrorData::invalid_params(
        msg.clone(),
        Some(
            ToolError::new(codes::UNKNOWN_TOOL, msg)
                .with_details(json!({ "tool": name }))
                .to_value(),
        ),
    )
}

impl<B: ToolBackend> ServerHandler for ToolServer<B> {
    fn get_info(&self) -> ServerConfig {
        server_config(&self.backend.server_info(), self.backend.has_prompts())
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let who = self.identity(&context)?;
        let prompts = self
            .backend
            .prompts(&who)
            .iter()
            .map(to_rmcp_prompt)
            .collect();
        Ok(ListPromptsResult::with_all_items(prompts)
            .with_cache_scope(CacheScope::Private)
            .with_ttl_ms(0))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        let who = self.identity(&context)?;
        if !self
            .backend
            .prompts(&who)
            .iter()
            .any(|p| p.name == request.name)
        {
            let msg = format!("unknown prompt: {}", request.name);
            return Err(ErrorData::invalid_params(
                msg.clone(),
                Some(ToolError::new(codes::UNKNOWN_TOOL, msg).to_value()),
            ));
        }
        let args = request.arguments.unwrap_or_default();
        match self.backend.get_prompt(&who, &request.name, args).await {
            Ok(p) => Ok(to_rmcp_prompt_result(p).into()),
            Err(e) => Err(ErrorData::invalid_params(
                e.message.clone(),
                Some(e.to_value()),
            )),
        }
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let who = self.identity(&context)?;
        let tools = self.backend.tools(&who).iter().map(to_rmcp_tool).collect();
        // The list differs per identity: never let it be shared.
        Ok(ListToolsResult::with_all_items(tools)
            .with_cache_scope(CacheScope::Private)
            .with_ttl_ms(0))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let who = self.identity(&context)?;
        let name = request.name.to_string();
        if !self.backend.tools(&who).iter().any(|t| t.name == name) {
            return Err(unknown_tool_error(&name));
        }
        let args = Value::Object(request.arguments.unwrap_or_default());
        // Shield ordinary mutations from a dropped transport. A backend
        // may opt in to cancellation for calls that own an idle wait.
        let backend = self.backend.clone();
        let task_name = name.clone();
        let cancel = context.ct.child_token();
        let _disconnect = cancel.clone().drop_guard();
        let joined = tokio::spawn(async move {
            let call = backend.call(&who, &task_name, args);
            if backend.cancel_on_disconnect(&task_name) {
                tokio::select! {
                    result = call => result,
                    _ = cancel.cancelled() => Err(ToolError::new(codes::UNAVAILABLE, "request cancelled")),
                }
            } else {
                call.await
            }
        }).await;
        let result = match joined {
            Ok(Ok(value)) => success_result(value),
            Ok(Err(err)) => error_result(&err),
            Err(join_err) => {
                tracing::error!(tool = %name, error = %join_err, "tool handler failed");
                error_result(&ToolError::new(
                    codes::INTERNAL,
                    format!("internal error in tool {name}"),
                ))
            }
        };
        Ok(result.into())
    }
}
