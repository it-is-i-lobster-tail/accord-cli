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

mod backend;
mod bridge;
mod client;
mod http;
mod server;

pub use backend::{AuthError, ServerMeta, ToolBackend, ToolDef, ToolError, codes};
pub use bridge::{BridgeError, run_stdio_bridge};
pub use client::{Client, decode_result};
pub use http::{BoundServer, HttpOptions, ServeError, router, serve_http};
pub use server::{ToolServer, from_rmcp_tool, to_rmcp_tool};

/// Re-export of the rmcp version this crate is built on.
pub use rmcp;
