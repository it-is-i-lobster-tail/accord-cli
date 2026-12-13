mod common;

use accord_mcp::{codes, decode_result, run_stdio_bridge};
use common::*;
use rmcp::{
    ServiceExt,
    model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation},
    service::{RoleClient, RunningService, ServiceError},
};
use serde_json::json;

/// Start the bridge on in-memory pipes and connect an rmcp stdio-style
/// client to it.
async fn bridged(url: String, token: Option<&str>) -> RunningService<RoleClient, ClientConfig> {
    let (host_side, bridge_side) = tokio::io::duplex(64 * 1024);
    let (bridge_r, bridge_w) = tokio::io::split(bridge_side);
    let token = token.map(str::to_owned);
    tokio::spawn(async move {
        let r = run_stdio_bridge(url, token, bridge_r, bridge_w).await;
        eprintln!("bridge exited: {r:?}");
    });
    let (host_r, host_w) = tokio::io::split(host_side);
    ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("host", "1"),
    )
    .serve((host_r, host_w))
    .await
    .expect("stdio handshake with bridge")
}

fn call(name: &str, args: serde_json::Value) -> CallToolRequestParams {
    let mut p = CallToolRequestParams::new(name.to_owned());
    p.arguments = args.as_object().cloned();
    p
}

#[tokio::test]
async fn bridge_proxies_list_and_call() {
    let (_fake, srv, ct) = start().await;
    let host = bridged(srv.url.clone(), Some(REVIEWER_TOKEN)).await;

    let info = host.peer_info().unwrap();
    assert_eq!(info.server_info.as_ref().unwrap().name, "accord");
    assert_eq!(info.instructions.as_deref(), Some("Test instructions."));

    let mut tools: Vec<String> = host
        .list_all_tools()
        .await
        .unwrap()
        .iter()
        .map(|t| t.name.to_string())
        .collect();
    tools.sort();
    assert_eq!(tools, ["review_only", "whoami"]);

    let r = host.call_tool(call("whoami", json!({}))).await.unwrap();
    assert_eq!(decode_result(r).unwrap(), json!({"who": "reviewer"}));

    // Forbidden tool: the upstream JSON-RPC error is forwarded as-is.
    match host.call_tool(call("echo", json!({"x": 1}))).await {
        Err(ServiceError::McpError(e)) => {
            assert_eq!(e.code.0, -32602);
            assert_eq!(e.data.unwrap()["code"], "unknown_tool");
        }
        other => panic!("expected JSON-RPC error, got {other:?}"),
    }
    ct.cancel();
    let _ = srv.join.await;

    // Service gone: a clear tool error, not a hang or crash.
    let r = host.call_tool(call("whoami", json!({}))).await.unwrap();
    let err = decode_result(r).unwrap_err();
    assert_eq!(err.code, codes::UNAVAILABLE, "{err}");
    assert!(err.message.contains("unreachable"), "{err}");
}

#[tokio::test]
async fn bridge_reports_unreachable_service() {
    // Grab a free port and close it again.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let url = format!("http://127.0.0.1:{port}/mcp");
    let host = bridged(url, Some(USER_TOKEN)).await;
    assert_eq!(
        host.peer_info().unwrap().server_info.as_ref().unwrap().name,
        "accord"
    );
    let r = host.call_tool(call("echo", json!({"x": 1}))).await.unwrap();
    assert_eq!(r.is_error, Some(true));
    let err = decode_result(r).unwrap_err();
    assert_eq!(err.code, codes::UNAVAILABLE);
    assert!(err.message.contains(&port.to_string()), "{err}");
    match host.list_all_tools().await {
        Err(ServiceError::McpError(e)) => assert_eq!(e.data.unwrap()["code"], "unavailable"),
        other => panic!("expected JSON-RPC error, got {other:?}"),
    }
}

#[tokio::test]
async fn bridge_with_bad_token_reports_unauthorized() {
    let (_fake, srv, ct) = start().await;
    let host = bridged(srv.url.clone(), Some("wrong")).await;
    let r = host.call_tool(call("whoami", json!({}))).await.unwrap();
    assert_eq!(decode_result(r).unwrap_err().code, codes::UNAUTHORIZED);
    ct.cancel();
}

#[tokio::test]
async fn bridge_reconnects_after_service_restart() {
    let (_fake, srv, ct) = start().await;
    let addr = srv.local_addr;
    let host = bridged(srv.url.clone(), Some(USER_TOKEN)).await;
    let r = host.call_tool(call("whoami", json!({}))).await.unwrap();
    assert_eq!(decode_result(r).unwrap()["who"], "user");
    ct.cancel();
    let _ = srv.join.await;

    // Restart on the same address.
    let (_fake2, _srv2, ct2) = start_with(accord_mcp::HttpOptions {
        bind: addr,
        ..Default::default()
    })
    .await;
    let r = host.call_tool(call("whoami", json!({}))).await.unwrap();
    assert_eq!(decode_result(r).unwrap()["who"], "user");
    ct2.cancel();
}

#[tokio::test]
async fn tool_server_over_stdio_uses_fixed_identity() {
    let fake = std::sync::Arc::new(Fake::default());
    let (host_side, server_side) = tokio::io::duplex(64 * 1024);
    let server = accord_mcp::ToolServer::with_identity(fake, Who::Reviewer);
    tokio::spawn(async move {
        let (r, w) = tokio::io::split(server_side);
        if let Ok(running) = server.serve((r, w)).await {
            let _ = running.waiting().await;
        }
    });
    let (r, w) = tokio::io::split(host_side);
    let host = ClientConfig::new(ClientCapabilities::default(), Implementation::new("h", "1"))
        .serve((r, w))
        .await
        .unwrap();
    assert_eq!(host.list_all_tools().await.unwrap().len(), 2);
    let r = host.call_tool(call("whoami", json!({}))).await.unwrap();
    assert_eq!(decode_result(r).unwrap()["who"], "reviewer");
}
