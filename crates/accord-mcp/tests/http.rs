mod common;

use std::{net::SocketAddr, time::Duration};

use accord_mcp::{Client, HttpOptions, ServeError, codes, serve_http};
use common::*;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn names(tools: &[accord_mcp::ToolDef]) -> Vec<String> {
    let mut v: Vec<String> = tools.iter().map(|t| t.name.clone()).collect();
    v.sort();
    v
}

#[tokio::test]
async fn tools_list_is_filtered_per_identity_and_enforced_on_call() {
    let (_fake, srv, ct) = start().await;
    let user = Client::connect(&srv.url, Some(USER_TOKEN)).await.unwrap();
    let rev = Client::connect(&srv.url, Some(REVIEWER_TOKEN))
        .await
        .unwrap();

    assert_eq!(
        names(&user.list_tools().await.unwrap()),
        ["echo", "fail", "scalar", "slow", "whoami"]
    );
    assert_eq!(
        names(&rev.list_tools().await.unwrap()),
        ["review_only", "whoami"]
    );

    // Not in the reviewer's list => rejected before the backend sees it.
    let err = rev.call("echo", json!({"x": 1})).await.unwrap_err();
    assert_eq!(err.code, codes::UNKNOWN_TOOL);
    assert_eq!(err.details, Some(json!({"tool": "echo"})));
    let err = user.call("review_only", json!({})).await.unwrap_err();
    assert_eq!(err.code, codes::UNKNOWN_TOOL);
    let err = user.call("nope", Value::Null).await.unwrap_err();
    assert_eq!(err.code, codes::UNKNOWN_TOOL);

    // Server info and instructions come through.
    let info = user.server_info().unwrap();
    assert_eq!(info.name, "accord");
    assert_eq!(info.instructions.as_deref(), Some("Test instructions."));
    ct.cancel();
}

#[tokio::test]
async fn tool_metadata_round_trips() {
    let (_fake, srv, ct) = start().await;
    let user = Client::connect(&srv.url, Some(USER_TOKEN)).await.unwrap();
    let tools = user.list_tools().await.unwrap();
    let whoami = tools.iter().find(|t| t.name == "whoami").unwrap();
    assert!(whoami.read_only);
    assert_eq!(whoami.title.as_deref(), Some("Who am I"));
    let fail = tools.iter().find(|t| t.name == "fail").unwrap();
    assert!(!fail.read_only && fail.destructive && !fail.idempotent);
    let echo = tools.iter().find(|t| t.name == "echo").unwrap();
    assert_eq!(echo.input_schema["required"], json!(["x"]));
    ct.cancel();
}

#[tokio::test]
async fn missing_or_invalid_token_is_401() {
    let (_fake, srv, ct) = start().await;
    let (status, body) = post(&srv.url, INIT, None, &[]).await;
    assert_eq!(status, 401, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["code"], "unauthorized");
    let (status, _) = post(&srv.url, INIT, Some("wrong"), &[]).await;
    assert_eq!(status, 401);
    let (status, _) = post(
        &srv.url,
        INIT,
        None,
        &[("authorization", "Basic Zm9vOmJhcg==")],
    )
    .await;
    assert_eq!(status, 401);

    // www-authenticate is present (clients rely on it to classify the 401).
    let resp = http()
        .post(&srv.url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(INIT)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 401);
    assert!(resp.headers().contains_key("www-authenticate"));

    let err = Client::connect(&srv.url, Some("wrong")).await.unwrap_err();
    assert_eq!(err.code, codes::UNAUTHORIZED, "{err}");
    let err = Client::connect(&srv.url, None).await.unwrap_err();
    assert_eq!(err.code, codes::UNAUTHORIZED, "{err}");

    // Valid token: handshake works over raw HTTP, stateless (no session id).
    let resp = http()
        .post(&srv.url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .bearer_auth(USER_TOKEN)
        .body(INIT)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert!(!resp.headers().contains_key("mcp-session-id"));
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );
    let v: Value = serde_json::from_str(&resp.text().await.unwrap()).unwrap();
    assert_eq!(v["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(v["result"]["serverInfo"]["name"], "accord");
    ct.cancel();
}

#[tokio::test]
async fn happy_call_and_wire_shape() {
    let (_fake, srv, ct) = start().await;
    let user = Client::connect(&srv.url, Some(USER_TOKEN)).await.unwrap();
    let v = user.call("echo", json!({"x": 7})).await.unwrap();
    assert_eq!(v, json!({"echo": {"x": 7}}));
    // Non-object results are wrapped.
    assert_eq!(
        user.call("scalar", Value::Null).await.unwrap(),
        json!({"result": 42})
    );

    // Raw wire: compact JSON text + structuredContent; annotations.
    let call = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"echo","arguments":{"x":1}}}"#;
    let (status, body) = post(&srv.url, call, Some(USER_TOKEN), &[]).await;
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["content"][0]["type"], "text");
    assert_eq!(v["result"]["content"][0]["text"], r#"{"echo":{"x":1}}"#);
    assert_eq!(v["result"]["structuredContent"], json!({"echo": {"x": 1}}));
    assert_eq!(v["result"]["isError"], false);

    let list = r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#;
    let (status, body) = post(&srv.url, list, Some(USER_TOKEN), &[]).await;
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let tools = v["result"]["tools"].as_array().unwrap();
    let whoami = tools.iter().find(|t| t["name"] == "whoami").unwrap();
    assert_eq!(whoami["annotations"]["readOnlyHint"], true);
    assert_eq!(whoami["title"], "Who am I");
    assert_eq!(whoami["inputSchema"]["type"], "object");
    ct.cancel();
}

#[tokio::test]
async fn tool_errors_and_rpc_errors_are_mapped() {
    let (_fake, srv, ct) = start().await;
    let user = Client::connect(&srv.url, Some(USER_TOKEN)).await.unwrap();
    let err = user.call("fail", json!({})).await.unwrap_err();
    assert_eq!(err.code, "conflict");
    assert_eq!(err.message, "record changed");
    assert_eq!(err.details, Some(json!({"rev": 3})));

    // Wire: isError result carrying {code,message,details}.
    let call = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"fail"}}"#;
    let (_, body) = post(&srv.url, call, Some(USER_TOKEN), &[]).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["isError"], true);
    assert_eq!(
        v["result"]["structuredContent"],
        json!({"code":"conflict","message":"record changed","details":{"rev":3}})
    );

    // Unknown tool: a JSON-RPC error (-32602) with our data.
    let call = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"review_only"}}"#;
    let (_, body) = post(&srv.url, call, Some(USER_TOKEN), &[]).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -32602, "{body}");
    assert_eq!(v["error"]["data"]["code"], "unknown_tool");

    // Non-object arguments are refused client-side.
    let err = user.call("echo", json!([1])).await.unwrap_err();
    assert_eq!(err.code, "invalid_arguments");
    ct.cancel();
}

#[tokio::test]
async fn bad_host_or_origin_is_rejected() {
    let (_fake, srv, ct) = start_with(HttpOptions {
        allowed_hosts: vec!["tunnel.example".into()],
        allowed_origins: vec!["https://claude.ai".into()],
        ..HttpOptions::default()
    })
    .await;
    let tok = Some(USER_TOKEN);
    let (s, _) = post(&srv.url, INIT, tok, &[("host", "evil.example")]).await;
    assert_eq!(s, 403);
    let (s, _) = post(&srv.url, INIT, tok, &[("host", "tunnel.example")]).await;
    assert_eq!(s, 200);
    let (s, _) = post(&srv.url, INIT, tok, &[("origin", "https://evil.example")]).await;
    assert_eq!(s, 403);
    let (s, _) = post(&srv.url, INIT, tok, &[("origin", "http://localhost:3000")]).await;
    assert_eq!(s, 200);
    let (s, _) = post(&srv.url, INIT, tok, &[("origin", "https://claude.ai")]).await;
    assert_eq!(s, 200);
    let (s, _) = post(&srv.url, INIT, tok, &[("origin", "null")]).await;
    assert_eq!(s, 403);
    ct.cancel();
}

#[tokio::test]
async fn concurrent_sessions_do_not_leak_identity() {
    let (_fake, srv, ct) = start().await;
    let mut tasks = Vec::new();
    for i in 0..24u64 {
        let url = srv.url.clone();
        tasks.push(tokio::spawn(async move {
            let (tok, want) = if i % 2 == 0 {
                (USER_TOKEN, "user")
            } else {
                (REVIEWER_TOKEN, "reviewer")
            };
            let c = Client::connect(&url, Some(tok)).await.unwrap();
            for j in 0..5u64 {
                let v = c
                    .call("whoami", json!({"delay_ms": (i * 7 + j * 3) % 20}))
                    .await
                    .unwrap();
                assert_eq!(v["who"], want);
            }
            let n = c.list_tools().await.unwrap().len();
            assert_eq!(n, if want == "user" { 5 } else { 2 });
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    ct.cancel();
}

#[tokio::test]
async fn non_loopback_bind_is_refused() {
    let fake = std::sync::Arc::new(Fake::default());
    let opts = HttpOptions {
        bind: SocketAddr::from(([0, 0, 0, 0], 0)),
        ..HttpOptions::default()
    };
    let err = serve_http(fake, opts, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(err, ServeError::NonLoopback(_)));
}

#[tokio::test]
async fn graceful_shutdown_finishes_in_flight_and_stops_listening() {
    let (fake, srv, ct) = start().await;
    let user = Client::connect(&srv.url, Some(USER_TOKEN)).await.unwrap();
    let slow = tokio::spawn(async move { user.call("slow", json!({})).await });
    tokio::time::timeout(Duration::from_secs(5), fake.slow_started.notified())
        .await
        .expect("request reached backend");
    ct.cancel();
    let joined = tokio::time::timeout(Duration::from_secs(5), srv.join)
        .await
        .expect("server stops")
        .unwrap();
    assert!(joined.is_ok());
    // The backend work always completes (it runs on its own task).
    assert_eq!(fake.completed.lock().unwrap().as_slice(), ["slow"]);
    // ... and its response is delivered (graceful drain).
    assert_eq!(slow.await.unwrap().unwrap(), json!({"done": true}));

    let err = Client::connect(&srv.url, Some(USER_TOKEN))
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::UNAVAILABLE, "{err}");
}
#[tokio::test]
async fn shutdown_does_not_wait_for_a_connection_stalled_mid_request() {
    use tokio::io::AsyncWriteExt;

    let (_fake, srv, ct) = start_with(HttpOptions {
        shutdown_grace: Duration::from_millis(200),
        ..HttpOptions::default()
    })
    .await;
    // A client that sends part of a request head and then goes quiet is never
    // idle from the server's point of view.
    let mut stalled = tokio::net::TcpStream::connect(srv.local_addr)
        .await
        .unwrap();
    stalled
        .write_all(b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .await
        .unwrap();
    stalled.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    ct.cancel();
    let joined = tokio::time::timeout(Duration::from_secs(5), srv.join)
        .await
        .expect("server stops although a client holds a connection open")
        .unwrap();
    assert!(joined.is_ok());
    // The listener is gone even though the stalled socket is still open.
    let err = Client::connect(&srv.url, Some(USER_TOKEN))
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::UNAVAILABLE, "{err}");
    drop(stalled);
}

#[test]
fn owner_connections_only_accept_numeric_loopback_addresses() {
    for good in ["http://127.0.0.1:7337/mcp", "http://[::1]:7337/mcp"] {
        accord_mcp::check_local_url(good).unwrap();
    }
    for bad in [
        "https://example.invalid/mcp",
        "http://localhost/mcp",
        "http://192.0.2.12/mcp",
        "http://name@127.0.0.1/mcp",
        "http://127.0.0.1/mcp?credential=private",
    ] {
        let error = accord_mcp::check_local_url(bad).unwrap_err();
        assert!(!error.message.contains("private"));
    }
}
