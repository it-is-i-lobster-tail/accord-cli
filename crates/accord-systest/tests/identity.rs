//! Area B: identity and isolation. The only credential is a bearer token;
//! the service is reachable on loopback only; one service per data
//! directory.

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use accord_mcp::Client;
use accord_systest::{Daemon, Sandbox, StdioMcp, cli, cli_env, http, records_of};
use serde_json::{Value, json};

fn mode(p: &std::path::Path) -> u32 {
    std::fs::metadata(p)
        .unwrap_or_else(|e| panic!("stat {}: {e}", p.display()))
        .permissions()
        .mode()
        & 0o777
}

fn init_params() -> Value {
    json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_or_wrong_token_is_http_401() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let (addr, tok) = (d.addr(), d.token());
    let short = &tok[..5];
    let cases: Vec<(&str, Vec<(&str, String)>)> = vec![
        ("missing", vec![]),
        ("wrong", vec![("Authorization", "Bearer nope".into())]),
        (
            "wrong scheme",
            vec![("Authorization", format!("Basic {tok}"))],
        ),
        ("token alone", vec![("Authorization", tok.clone())]),
        ("empty bearer", vec![("Authorization", "Bearer ".into())]),
        (
            "prefix of the token",
            vec![("Authorization", format!("Bearer {short}"))],
        ),
        (
            "token plus suffix",
            vec![("Authorization", format!("Bearer {tok}x"))],
        ),
    ];
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": init_params()})
        .to_string();
    for (name, hdr) in cases {
        let mut h: Vec<(&str, &str)> = vec![
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
        ];
        for (k, v) in &hdr {
            h.push((k, v.as_str()));
        }
        let r = http::request(&addr, "POST", "/mcp", None, &h, Some(&body)).await;
        assert_eq!(r.status, 401, "{name}: status {} body {}", r.status, r.body);
        assert!(
            r.header("www-authenticate")
                .is_some_and(|v| v.starts_with("Bearer")),
            "{name}: WWW-Authenticate {:?}",
            r.header("www-authenticate")
        );
        assert!(!r.body.contains(&tok), "{name}: response leaks the token");
    }
    // Every verb and path is guarded, not only POST /mcp.
    for (m, p) in [
        ("GET", "/mcp"),
        ("DELETE", "/mcp"),
        ("POST", "/other"),
        ("GET", "/"),
    ] {
        let r = http::request(&addr, m, p, None, &[], None).await;
        assert_eq!(r.status, 401, "{m} {p} without a token: {}", r.status);
    }
    // The token works (control).
    let r = http::rpc(&addr, Some(&tok), "ping", json!({}), &[]).await;
    assert_eq!(
        r.status, 200,
        "ping with the user token: {} {}",
        r.status, r.body
    );
    // Through the client helper: no token and a wrong token are `unauthorized`.
    let e = Client::connect(&d.url(), None)
        .await
        .expect_err("connect without token");
    assert_eq!(e.code, "unauthorized", "{e}");
    let e = Client::connect(&d.url(), Some("0123456789abcdef"))
        .await
        .expect_err("wrong token");
    assert_eq!(e.code, "unauthorized", "{e}");
    // A forged attempt-shaped token is no better.
    let e = Client::connect(&d.url(), Some("att_0000000000000000.deadbeef"))
        .await
        .expect_err("forged");
    assert_eq!(e.code, "unauthorized", "{e}");
    // The user token never shows up in the service log.
    assert!(
        !d.log().contains(&tok),
        "the user token is in the accordd log"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn named_clients_rotate_and_revoke_without_interrupting_other_clients() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    async fn issue(home: &std::path::Path, name: &str) -> String {
        let result = cli(home, &["client", "issue", name]).await;
        assert_eq!(result.code, 0, "{}", result.stderr);
        let token = result.json()["token"].as_str().unwrap().to_owned();
        assert!(!result.stderr.contains(&token));
        token
    }
    let first = issue(&home, "first").await;
    let other = issue(&home, "second").await;
    let client = Client::connect(&d.url(), Some(&first)).await.unwrap();
    client.call("accord_status", json!({})).await.unwrap();
    let list = cli(&home, &["client", "list"]).await;
    assert_eq!(list.json(), json!({"clients":["first", "second"]}));
    assert_ne!(first, d.token());
    assert_ne!(first, other);
    let bearer = format!("Bearer {first}");
    for method in ["GET", "POST"] {
        let response = http::request(
            &d.addr(),
            method,
            "/ui/api/session",
            None,
            &[("Authorization", &bearer)],
            None,
        )
        .await;
        assert_eq!(response.status, 401);
    }
    let bogus = cli_env(
        &home,
        &[("ACCORD_TOKEN", &first)],
        &["client", "issue", "third"],
    )
    .await;
    assert_eq!(bogus.code, 2);
    assert!(!bogus.stderr.contains(&first));

    let replacement = issue(&home, "first").await;
    assert_ne!(first, replacement);
    assert!(client.call("accord_status", json!({})).await.is_err());
    drop(client);
    d.kill9().await;
    d.restart(&["--no-scheduler"]).await;
    for token in [&other, &replacement] {
        let r = http::rpc(&d.addr(), Some(token), "ping", json!({}), &[]).await;
        assert_eq!(r.status, 200);
    }
    for expected in [true, false] {
        let result = cli(&home, &["client", "revoke", "first"]).await;
        assert_eq!(result.json(), json!({"name":"first","revoked":expected}));
    }
    for (token, status) in [
        (&first, 401),
        (&replacement, 401),
        (&other, 200),
        (&d.token(), 200),
    ] {
        let r = http::rpc(&d.addr(), Some(token), "ping", json!({}), &[]).await;
        assert_eq!(r.status, status);
        assert!(!d.log().contains(token));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blank_credentials_are_rejected_before_discovery_or_autostart() {
    let sb = Sandbox::new();
    let home = sb.home();
    for command in ["status", "mcp", "ui"] {
        for value in ["", " \t "] {
            for result in [
                cli(&home, &["--token", value, command]).await,
                cli_env(&home, &[("ACCORD_TOKEN", value)], &[command]).await,
            ] {
                assert_eq!(result.code, 2, "{command}: {}", result.stderr);
                assert!(result.stderr.contains("must not be blank"));
                assert!(result.stdout.is_empty());
            }
        }
    }
    assert!(!home.join("user.token").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn implicit_owner_requires_a_matching_endpoint_with_instance_proof() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let unknown = format!("http://{}/mcp", listener.local_addr().unwrap());
    for command in ["status", "ui"] {
        let denied = cli(&home, &["--url", &unknown, command]).await;
        assert_eq!(denied.code, 3);
        assert!(denied.stderr.contains("explicit client token"));
        assert!(!denied.stderr.contains(&d.token()));
    }
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let mut bridge = StdioMcp::spawn(&sb, &home);
    bridge.handshake().await;
    bridge.tool("accord_status", json!({})).await.ok("initial");
    assert_eq!(cli(&home, &["--url", &d.url(), "status"]).await.code, 0);

    // Older endpoint files omit the instance key. No cached connection
    // should keep using an implicit token once proof becomes unavailable.
    let legacy = json!({"url": d.url(), "pid": d.pid()});
    std::fs::write(home.join("endpoint.json"), legacy.to_string()).unwrap();
    for command in ["status", "ui"] {
        let denied = cli(&home, &[command]).await;
        assert_eq!(denied.code, 3);
        assert!(denied.stderr.contains("restart accordd"));
    }
    let err = bridge.tool("accord_status", json!({})).await;
    assert_eq!(err.err().0, "unavailable");
    assert!(err.err().1.contains("restart accordd"));
    let manual = cli_env(
        &home,
        &[("ACCORD_TOKEN", &d.token())],
        &["--url", &d.url(), "status"],
    )
    .await;
    assert_eq!(manual.code, 0, "{}", manual.stderr);

    d.kill9().await;
    d.restart(&["--no-scheduler"]).await;
    bridge
        .tool("accord_status", json!({}))
        .await
        .ok("after restart");
    assert_eq!(cli(&home, &["--url", &d.url(), "status"]).await.code, 0);
    assert!(bridge.close().await.unwrap().success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_credentials_never_act_as_the_user() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let api = d.api().await;
    let (obj, _) = api
        .start_objective(&sb.trusted_repo(&d.home).await, "perm-seed", &["seed"])
        .await;
    assert_eq!(cli(&d.home, &["status"]).await.code, 0);
    let issued = cli(&d.home, &["client", "issue", "reader", "--read-only"]).await;
    let viewer = issued.json()["token"].as_str().unwrap().to_owned();
    let r = cli_env(
        &d.home,
        &[("ACCORD_TOKEN", &viewer)],
        &["criterion", "add", "--objective", &obj, "--text", "sneaky"],
    )
    .await;
    assert_ne!(r.code, 0);
    assert!(!r.stderr.contains(&viewer));
    let r = cli_env(
        &d.home,
        &[("ACCORD_TOKEN", &viewer)],
        &["--token", "", "status"],
    )
    .await;
    assert_eq!(r.code, 2);
    assert!(!r.stderr.contains(&viewer));
    // The CLI honours ACCORD_TOKEN; a bogus one must never fall back to the
    // user token in <home>/user.token.
    let r = cli_env(&d.home, &[("ACCORD_TOKEN", "abc")], &["status"]).await;
    assert!(
        r.code == 1 && r.stderr.contains("unauthorized"),
        "bogus token: code={} stderr={:?}",
        r.code,
        r.stderr
    );
    let r = cli_env(
        &d.home,
        &[("ACCORD_TOKEN", "abc")],
        &["criterion", "add", "--objective", &obj, "--text", "sneaky"],
    )
    .await;
    assert!(
        r.code == 1 && r.stderr.contains("unauthorized"),
        "mutation with a bogus token: code={} stderr={:?}",
        r.code,
        r.stderr
    );
    let r = cli(&d.home, &["--token", "also-wrong", "status"]).await;
    assert!(
        r.code == 1 && r.stderr.contains("unauthorized"),
        "--token also-wrong: code={} stderr={:?}",
        r.code,
        r.stderr
    );
    let snap = api.snapshot(&obj).await;
    assert!(
        !records_of(&snap, "criterion")
            .iter()
            .any(|c| c["data"]["text"] == "sneaky"),
        "a bogus identity added a criterion"
    );
    // A bad token also must not read the backup tool or artifacts.
    let e = Client::connect(&d.url(), Some("abc"))
        .await
        .expect_err("bogus");
    assert_eq!(e.code, "unauthorized");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn data_directory_and_secrets_are_private() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let api = d.api().await;
    // Create some content so artifacts/ and the database have files.
    api.ok(
        "accord_put_artifact",
        json!({"name": "n.txt", "content": "hello"}),
    )
    .await;
    assert_eq!(mode(&d.home), 0o700, "data dir mode");
    assert_eq!(mode(&d.home.join("user.token")), 0o600, "user.token mode");
    assert_eq!(
        mode(&d.home.join("endpoint.json")),
        0o600,
        "endpoint.json mode"
    );
    for sub in ["artifacts", "logs", "worktrees", "backups"] {
        assert_eq!(
            mode(&d.home.join(sub)) & 0o077,
            0,
            "{sub}/ is accessible to others"
        );
    }
    assert_eq!(
        mode(&d.home.join("accord.lock")) & 0o077,
        0,
        "accord.lock is accessible to others"
    );
    let tok = d.token();
    assert!(
        tok.len() >= 32 && tok.chars().all(|c| c.is_ascii_graphic()),
        "user token looks weak: {} chars",
        tok.len()
    );
    // The endpoint file names this very process and the URL that works.
    let (url, pid) = d.endpoint().expect("endpoint.json");
    assert_eq!(pid, d.pid(), "endpoint.json pid");
    assert!(
        url.starts_with("http://127.0.0.1:") && url.ends_with("/mcp"),
        "endpoint url {url}"
    );
    // A fresh start on the same home keeps the token (clients keep working).
    drop(api);
    let mut d = d;
    d.kill9().await;
    d.restart(&["--no-scheduler"]).await;
    assert_eq!(d.token(), tok, "the user token changed across a restart");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn existing_loose_home_is_tightened_to_0700() {
    let sb = Sandbox::new();
    let home = sb.home();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
    let d = Daemon::start(&home, &["--no-scheduler"]).await;
    assert_eq!(
        mode(&d.home),
        0o700,
        "an existing data directory with mode 0755 holds user.token and the database; accordd must tighten it to 0700"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_and_origin_headers_are_validated() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let (addr, tok) = (d.addr(), d.token());
    let port = addr.rsplit(':').next().unwrap().to_owned();
    // Foreign Host (DNS rebinding) even with a valid token.
    for host in [
        "evil.example",
        &format!("evil.example:{port}"),
        "localhost.evil.example",
        "169.254.169.254",
    ] {
        let r = http::request(
            &addr,
            "POST",
            "/mcp",
            Some(host),
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json, text/event-stream"),
                ("Authorization", &format!("Bearer {tok}")),
            ],
            Some(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#),
        )
        .await;
        assert_eq!(r.status, 403, "Host {host:?}: status {}", r.status);
    }
    // Loopback names are fine.
    for host in [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        "127.0.0.1".to_owned(),
        "localhost".to_owned(),
    ] {
        let r = http::request(
            &addr,
            "POST",
            "/mcp",
            Some(&host),
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json, text/event-stream"),
                ("Authorization", &format!("Bearer {tok}")),
            ],
            Some(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#),
        )
        .await;
        assert_eq!(
            r.status, 200,
            "Host {host:?}: status {} {}",
            r.status, r.body
        );
    }
    // A browser page on another origin cannot talk to the service, token or not.
    for origin in [
        "https://evil.example",
        "http://evil.example:3000",
        "null",
        "http://localhost.evil.example",
        "https://claude.ai",
    ] {
        let r = http::rpc(&addr, Some(&tok), "ping", json!({}), &[("Origin", origin)]).await;
        assert_eq!(
            r.status, 403,
            "Origin {origin:?} with a valid token: status {}",
            r.status
        );
        let r = http::rpc(&addr, None, "ping", json!({}), &[("Origin", origin)]).await;
        assert!(
            r.status == 401 || r.status == 403,
            "Origin {origin:?} without a token: status {}",
            r.status
        );
    }
    // Loopback pages are fine; requests without an Origin (CLI clients) too.
    for origin in ["http://localhost:5173", "http://127.0.0.1:8080"] {
        let r = http::rpc(&addr, Some(&tok), "ping", json!({}), &[("Origin", origin)]).await;
        assert_eq!(
            r.status, 200,
            "loopback Origin {origin:?}: status {}",
            r.status
        );
    }
    let r = http::request(
        &addr,
        "OPTIONS",
        "/mcp",
        None,
        &[("Origin", "https://evil.example")],
        None,
    )
    .await;
    assert!(
        r.status >= 400,
        "CORS preflight from a foreign origin got {}",
        r.status
    );

    // Allow-listing is explicit: a tunnel host/origin only with the flags.
    let sb2 = Sandbox::new();
    let t = Daemon::start(
        &sb2.home(),
        &[
            "--no-scheduler",
            "--allow-host",
            "my-tunnel.example.com",
            "--allow-origin",
            "https://claude.ai",
        ],
    )
    .await;
    let (taddr, ttok) = (t.addr(), t.token());
    let r = http::request(
        &taddr,
        "POST",
        "/mcp",
        Some("my-tunnel.example.com"),
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("Authorization", &format!("Bearer {ttok}")),
            ("Origin", "https://claude.ai"),
        ],
        Some(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#),
    )
    .await;
    assert_eq!(
        r.status, 200,
        "allowed tunnel host/origin: {} {}",
        r.status, r.body
    );
    let r = http::request(
        &taddr,
        "POST",
        "/mcp",
        Some("other.example.com"),
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("Authorization", &format!("Bearer {ttok}")),
        ],
        Some(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#),
    )
    .await;
    assert_eq!(r.status, 403, "unlisted host: {}", r.status);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_protocol_hygiene() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let (addr, tok) = (d.addr(), d.token());
    let auth = format!("Bearer {tok}");
    let hdr = [
        ("Content-Type", "application/json"),
        ("Accept", "application/json, text/event-stream"),
        ("Authorization", auth.as_str()),
    ];
    // GET (no server-initiated stream), PUT: 405.
    let r = http::request(
        &addr,
        "GET",
        "/mcp",
        None,
        &[("Authorization", &auth), ("Accept", "text/event-stream")],
        None,
    )
    .await;
    assert_eq!(r.status, 405, "GET: {}", r.status);
    let r = http::request(&addr, "PUT", "/mcp", None, &hdr, Some("{}")).await;
    assert_eq!(r.status, 405, "PUT: {}", r.status);
    // Another path is 404 (after authentication).
    let r = http::request(&addr, "POST", "/other", None, &hdr, Some("{}")).await;
    assert_eq!(r.status, 404, "wrong path: {}", r.status);
    // Wrong content type.
    let r = http::request(
        &addr,
        "POST",
        "/mcp",
        None,
        &[
            ("Content-Type", "text/plain"),
            ("Accept", "application/json, text/event-stream"),
            ("Authorization", &auth),
        ],
        Some(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#),
    )
    .await;
    assert_eq!(r.status, 415, "text/plain body: {}", r.status);
    // Malformed JSON is a JSON-RPC parse error.
    let r = http::request(&addr, "POST", "/mcp", None, &hdr, Some("{not json")).await;
    let v: Value = serde_json::from_str(&r.body).unwrap_or(Value::Null);
    assert!(
        r.status == 400 && v["error"]["code"] == -32700,
        "malformed JSON: {} {}",
        r.status,
        r.body
    );
    // initialize works and describes the server; the service is stateless.
    let r = http::rpc(&addr, Some(&tok), "initialize", init_params(), &[]).await;
    assert_eq!(r.status, 200, "initialize: {} {}", r.status, r.body);
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["result"]["serverInfo"]["name"], "accord", "{v}");
    assert!(
        v["result"]["capabilities"]["tools"].is_object(),
        "no tools capability: {v}"
    );
    assert!(
        v["result"]["instructions"]
            .as_str()
            .is_some_and(|s| s.contains("accord_")),
        "no instructions: {v}"
    );
    // A sessionless call needs no prior initialize.
    let r = http::rpc(&addr, Some(&tok), "tools/list", json!({}), &[]).await;
    let v: Value = serde_json::from_str(&r.body).unwrap_or(Value::Null);
    assert!(
        r.status == 200
            && v["result"]["tools"]
                .as_array()
                .is_some_and(|t| t.len() > 10),
        "sessionless tools/list: {} {}",
        r.status,
        r.body
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn non_loopback_bind_is_refused() {
    let sb = Sandbox::new();
    let home = sb.home();
    for addr in ["0.0.0.0:0", "192.0.2.1:0", "[::]:0", "0.0.0.0:7337"] {
        let mut cmd = tokio::process::Command::new(&accord_systest::bins().accordd);
        cmd.arg("--home")
            .arg(&home)
            .args(["--bind", addr, "--no-scheduler"])
            .kill_on_drop(true);
        let out = tokio::time::timeout(Duration::from_secs(10), cmd.output())
            .await
            .unwrap_or_else(|_| {
                panic!("--bind {addr}: accordd kept running on a non-loopback address")
            })
            .expect("run accordd");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !out.status.success(),
            "--bind {addr}: accordd exited 0:\n{text}"
        );
        assert!(
            text.contains("loopback"),
            "--bind {addr}: message does not say why:\n{text}"
        );
        assert!(
            !home.join("endpoint.json").exists(),
            "--bind {addr}: an endpoint file was written"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_daemon_on_the_same_home_refuses_whatever_its_bind() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let api = d.api().await;
    let (obj, _) = api
        .start_objective(&sb.trusted_repo(&d.home).await, "second-seed", &["seed"])
        .await;
    let (pid, endpoint, token) = (d.pid(), d.endpoint().unwrap(), d.token());
    let instance = api.status().await["instance"].clone();
    let same_addr = d.addr();
    let variants: Vec<Vec<&str>> = vec![
        vec![],
        vec!["--no-scheduler"],
        vec!["--bind", "127.0.0.1:0"],
        vec!["--bind", "127.0.0.1:0", "--no-scheduler"],
        vec!["--bind", "127.0.0.1:43999"],
        vec!["--bind", &same_addr],
    ];
    for extra in variants {
        let (code, out) = d.run_second(&extra, Duration::from_secs(5)).await;
        assert!(
            matches!(code, Some(c) if c != 0),
            "a second accordd with {extra:?} on the same home did not refuse (exit {code:?}):\n{out}"
        );
        assert!(
            out.contains("already"),
            "second accordd {extra:?} gave no useful message:\n{out}"
        );
    }
    // The first one is undisturbed: same process, same endpoint, still serving and writable.
    assert!(d.alive() && d.pid() == pid, "first accordd died");
    assert_eq!(
        d.endpoint().unwrap(),
        endpoint,
        "endpoint.json was rewritten by a refused second daemon"
    );
    assert_eq!(d.token(), token, "user.token changed");
    let cl = d.api().await;
    assert_eq!(
        cl.status().await["instance"],
        instance,
        "served by a different instance"
    );
    cl.add_criterion(&obj, "after-second", "still works")
        .await
        .expect("write after the second daemon's attempt");
    assert_eq!(mode(&d.home.join("endpoint.json")), 0o600);
    // A restart after a hard kill still works (the lock died with the process).
    drop((api, cl));
    d.kill9().await;
    d.restart(&["--no-scheduler"]).await;
    d.api().await.status().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_cleans_up_and_clients_see_not_running() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &[]).await;
    let ep = d.home.join("endpoint.json");
    assert!(ep.exists());
    let t0 = std::time::Instant::now();
    let st = d
        .term(Duration::from_secs(20))
        .await
        .expect("accordd did not exit on SIGTERM");
    eprintln!("graceful stop took {:?}", t0.elapsed());
    let _ = st; // the exit status is asserted by `sigterm_exits_zero_even_under_cpu_load`
    assert!(
        !ep.exists(),
        "endpoint.json left behind after a graceful stop"
    );
    assert!(
        d.log().contains("accordd stopped"),
        "no stop message in the log:\n{}",
        d.log()
    );
    let r = cli(&d.home, &["status"]).await;
    assert!(
        r.code == 3 && r.stderr.contains("not running"),
        "CLI against a stopped service: code={} stderr={:?}",
        r.code,
        r.stderr
    );
    // The home is reusable.
    d.restart(&["--no-scheduler"]).await;
    assert_eq!(cli(&d.home, &["status"]).await.code, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn killed_daemon_leaves_a_stale_endpoint_that_clients_report_as_unreachable() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    d.kill9().await;
    assert!(
        d.home.join("endpoint.json").exists(),
        "kill -9 cannot clean up"
    );
    let r = cli(&d.home, &["status"]).await;
    assert!(
        r.code == 3 && (r.stderr.contains("not running") || r.stderr.contains("unreachable")),
        "CLI against a dead service: code={} stderr={:?}",
        r.code,
        r.stderr
    );
    // A new service replaces the stale endpoint.
    d.restart(&["--no-scheduler"]).await;
    assert_eq!(cli(&d.home, &["status"]).await.code, 0);
}

/// A graceful stop must exit 0 (launchd and shells treat anything else as a
/// crash). A race between "shutdown requested" and "the HTTP server task
/// finished" makes `accordd` report `HTTP server stopped unexpectedly` and
/// exit 1 on a plain SIGTERM; CPU contention makes it likely, so this test
/// provides some.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_exits_zero_even_under_cpu_load() {
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hogs: Vec<_> = (0..8)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            })
        })
        .collect();
    let sb = Sandbox::new();
    let mut bad = Vec::new();
    for i in 0..12 {
        let mut d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
        let api = d.api().await;
        api.status().await;
        drop(api);
        let st = d
            .term(Duration::from_secs(20))
            .await
            .expect("accordd did not exit on SIGTERM");
        if !st.success() {
            bad.push(format!(
                "run {i}: {st}; last log line: {}",
                d.log().lines().last().unwrap_or("")
            ));
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for h in hogs {
        let _ = h.join();
    }
    assert!(
        bad.is_empty(),
        "SIGTERM did not exit 0 in {} of 12 runs:\n{}",
        bad.len(),
        bad.join("\n")
    );
}
