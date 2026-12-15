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

/// Listens where a stale endpoint points: records every request head;
/// answers the instance probe with a wrong proof and anything else with a
/// 401, like another Accord service would.
async fn foreign_listener(
    addr: std::net::SocketAddr,
) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let l = tokio::net::TcpListener::bind(addr)
        .await
        .expect("take over the stale port");
    let rec = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let rec = rec.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&buf).into_owned();
                let body = if head.starts_with("GET /mcp/instance") {
                    ("200 OK", r#"{"proof":"0000"}"#)
                } else {
                    (
                        "401 Unauthorized",
                        r#"{"code":"unauthorized","message":"no"}"#,
                    )
                };
                rec.lock().unwrap().push(head);
                let resp = format!(
                    "HTTP/1.1 {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.0,
                    body.1.len(),
                    body.1
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
    seen
}

/// A bridge whose endpoint went stale (the service died without removing
/// `endpoint.json`) never sends the token to whatever took over the port:
/// the listener must prove the endpoint's instance key first, so the call
/// is `unavailable`. When a new service is published, the bridge follows.
#[tokio::test]
async fn bridge_never_sends_the_token_to_a_foreign_listener_on_a_stale_url() {
    use accord_mcp::{EndpointResolver, HttpOptions, Upstream, run_stdio_bridge_resolving};
    use std::sync::{Arc, Mutex};

    let opts = |key: &str| HttpOptions {
        instance_key: Some(key.into()),
        ..HttpOptions::default()
    };
    let (_fake, a, ct_a) = start_with(opts("key-a")).await;
    // The instance route proves the key for a nonce, without authentication.
    let probe = http()
        .get(format!("{}/instance?nonce=abcdef12", a.url))
        .send()
        .await
        .expect("probe");
    assert_eq!(probe.status(), 200);
    let v: serde_json::Value =
        serde_json::from_slice(&probe.bytes().await.expect("body")).expect("json");
    assert_eq!(
        v["proof"],
        accord_core::config::instance_proof("key-a", "abcdef12")
    );
    let bad = http()
        .get(format!("{}/instance?nonce=zz", a.url))
        .send()
        .await
        .expect("probe");
    assert_eq!(bad.status(), 400);

    // "endpoint.json", re-read by the bridge before every request.
    let endpoint = Arc::new(Mutex::new(Upstream {
        url: a.url.clone(),
        token: Some(USER_TOKEN.into()),
        instance_key: Some("key-a".into()),
    }));
    let ep = endpoint.clone();
    let resolve: EndpointResolver = Arc::new(move || Ok(ep.lock().unwrap().clone()));
    let (host_side, bridge_side) = tokio::io::duplex(64 * 1024);
    let (bridge_r, bridge_w) = tokio::io::split(bridge_side);
    tokio::spawn(run_stdio_bridge_resolving(resolve, bridge_r, bridge_w));
    let (host_r, host_w) = tokio::io::split(host_side);
    let host = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("host", "1"),
    )
    .serve((host_r, host_w))
    .await
    .expect("stdio handshake with bridge");
    let r = host.call_tool(call("whoami", json!({}))).await.unwrap();
    assert_eq!(decode_result(r).unwrap(), json!({"who": "user"}));

    // The service dies, its endpoint stays, another program takes the port.
    ct_a.cancel();
    let _ = a.join.await;
    let seen = foreign_listener(a.local_addr).await;
    for _ in 0..2 {
        let r = host.call_tool(call("whoami", json!({}))).await.unwrap();
        let err = decode_result(r).unwrap_err();
        assert_eq!(err.code, codes::UNAVAILABLE, "{err}");
        assert!(err.message.contains("not the accordd"), "{err}");
    }
    let heads = seen.lock().unwrap().clone();
    assert!(!heads.is_empty(), "the bridge did probe the stale URL");
    for h in &heads {
        assert!(
            h.starts_with("GET /mcp/instance?nonce="),
            "only the probe reached the foreign listener: {h}"
        );
        assert!(!h.contains(USER_TOKEN), "token leaked: {h}");
        assert!(
            !h.to_ascii_lowercase().contains("authorization"),
            "credential header sent: {h}"
        );
    }

    // A new service is published: the bridge follows it.
    let (_fake2, c, ct_c) = start_with(opts("key-c")).await;
    *endpoint.lock().unwrap() = Upstream {
        url: c.url.clone(),
        token: Some(USER_TOKEN.into()),
        instance_key: Some("key-c".into()),
    };
    let r = host.call_tool(call("whoami", json!({}))).await.unwrap();
    assert_eq!(decode_result(r).unwrap(), json!({"who": "user"}));
    ct_c.cancel();
}
