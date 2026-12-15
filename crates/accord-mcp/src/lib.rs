//! Accord's MCP layer on the official `rmcp` SDK.
//!
//! - [`ToolBackend`]: the domain boundary (generic JSON), implemented by the
//!   engine.
//! - [`ToolServer`]: an rmcp `ServerHandler` with per-identity `tools/list`
//!   and `tools/call`.
//! - [`serve_http`]: stateless Streamable HTTP on loopback with bearer auth
//!   (HTTP 401 before MCP handling) and Host/Origin validation.
//! - [`run_stdio_bridge`]: a stdio MCP server proxying to the HTTP service.
//! - [`Client`]: a client helper decoding the `{code, message, details}`
//!   error convention.
//! - [`tools`]: Accord's tool surface — [`tools::EngineBackend`], the
//!   [`ToolBackend`] over an `accord_engine::Engine` (user tools for apps and
//!   the CLI, worker tools for attempt identities).

mod backend;
mod bridge;
mod client;
mod http;
mod server;
pub mod tools;

pub use backend::{
    AuthError, PromptDef, PromptText, ServerMeta, ToolBackend, ToolDef, ToolError, codes,
};
pub use bridge::{
    BridgeError, EndpointResolver, Upstream, run_stdio_bridge, run_stdio_bridge_resolving,
};
pub use client::{
    Client, check_local_url, decode_result, editor_session_url, set_editor_port, verify_instance,
};
pub use http::{
    BoundServer, HttpOptions, INSTANCE_ROUTE_SUFFIX, ServeError, router, serve_http,
    serve_http_with,
};
pub use server::{ToolServer, from_rmcp_tool, to_rmcp_tool};

/// Re-export of the rmcp version this crate is built on.
pub use rmcp;
