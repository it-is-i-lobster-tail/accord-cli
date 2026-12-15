//! Area C: identity and safety of the configuration surface: workers never
//! see it, no token means 401, the web editor's origin policy and headers,
//! injection attempts through tools, CLI and `/ui/api` leave the repository
//! untouched, and the repository is private and local.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use accord_systest::{Api, Daemon, Sandbox, cli, http, wait_until};
use common::{App, cfg, cgit, commit_count, fsck, head, mode, status, tiny_plan};
use serde_json::{Value, json};

const CONFIG_TOOLS: &[&str] = &[
    "accord_plan_guide",
    "accord_list_plans",
    "accord_get_plan",
    "accord_validate_plan",
    "accord_preview_plan",
    "accord_save_plan",
    "accord_delete_plan",
    "accord_init_plans",
    "accord_get_selector",
    "accord_save_selector",
    "accord_list_projects",
    "accord_get_project",
    "accord_save_project",
    "accord_delete_project",
    "accord_list_skills",
    "accord_get_skill",
    "accord_save_skill",
    "accord_delete_skill",
    "accord_config_history",
    "accord_config_rollback",
    "accord_set_plan",
];

fn auth(tok: &str) -> String {
    format!("Bearer {tok}")
}

/// One request to `/ui/...` with the token (unless `tok` is None).
async fn ui(
    d: &Daemon,
    method: &str,
    path: &str,
    tok: Option<&str>,
    extra: &[(&str, &str)],
    body: Option<&str>,
) -> http::Resp {
    let a = tok.map(auth);
    let mut h: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
    if let Some(a) = a.as_deref() {
        h.push(("Authorization", a));
    }
    h.extend_from_slice(extra);
    http::request(&d.addr(), method, path, None, &h, body).await
}

// ------------------------------------------------------------------ workers

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_sees_and_can_call_no_authoring_tool() {
    let sb = Sandbox::new();
    let (d, fe) = Daemon::start_with_fake(&sb, &[]).await;
    fe.set_control(&json!({"hang_kinds": ["research"], "dump_token": true}));
    let user = d.api().await;
    user.start_objective(
        &sb.trusted_repo(&d.home).await,
        "cfg-worker",
        &["a criterion"],
    )
    .await;
    wait_until(Duration::from_secs(30), "a worker token", || {
        let fe = &fe;
        async move {
            fe.token_of("research")
                .is_some_and(|t| !t.trim().is_empty())
        }
    })
    .await;
    let wtoken = fe.token_of("research").unwrap().trim().to_owned();
    let worker = Api::connect(&d.url(), &wtoken).await;

    let tools: Vec<String> = worker
        .0
        .list_rmcp_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    for t in CONFIG_TOOLS {
        assert!(!tools.iter().any(|n| n == t), "worker sees {t}");
    }
    let prompts = worker.0.list_prompts().await.unwrap();
    assert!(
        !prompts.iter().any(|p| p.name == "build_plan"),
        "a worker must not be offered the build_plan prompt"
    );
    assert!(worker.0.get_prompt("build_plan", json!({})).await.is_err());
    // the user does see both
    assert!(
        user.0
            .list_prompts()
            .await
            .unwrap()
            .iter()
            .any(|p| p.name == "build_plan")
    );

    let h0 = head(&d.home);
    let repo = sb.repo();
    for (tool, args) in [
        ("accord_plan_guide", json!({})),
        ("accord_list_plans", json!({})),
        ("accord_get_plan", json!({"name": "full"})),
        ("accord_validate_plan", json!({"yaml": tiny_plan("w", "w")})),
        ("accord_preview_plan", json!({"plan": "full"})),
        ("accord_save_plan", json!({"yaml": tiny_plan("w", "w")})),
        ("accord_delete_plan", json!({"name": "full"})),
        ("accord_init_plans", json!({"force": true})),
        ("accord_get_selector", json!({})),
        (
            "accord_save_selector",
            json!({"yaml": "version: 1\nmode: fixed\ndefault_plan: quick\n"}),
        ),
        ("accord_list_projects", json!({})),
        (
            "accord_save_project",
            json!({"project": {"name": "w", "repo": repo}}),
        ),
        ("accord_delete_project", json!({"name": "w"})),
        ("accord_save_skill", json!({"name": "w", "content": "x"})),
        ("accord_delete_skill", json!({"name": "w"})),
        ("accord_config_history", json!({})),
        ("accord_config_rollback", json!({"commit": h0})),
        (
            "accord_set_plan",
            json!({"objective_id": "obj_x", "plan": "quick"}),
        ),
    ] {
        let e = worker.err(tool, args).await;
        assert_eq!(e.code, "unknown_tool", "{tool}: {} {}", e.code, e.message);
    }
    assert_eq!(head(&d.home), h0, "a worker changed the configuration");
    assert_eq!(status(&d.home), "");
    drop(fe);
}

// ------------------------------------------------------------------ tokens

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_token_is_401_and_static_pages_hold_no_secret() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler", "-v"]).await;
    let (addr, tok) = (d.addr(), d.token());
    let key = std::fs::read_to_string(d.home.join("endpoint.json"))
        .unwrap()
        .split("\"instance_key\":\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .unwrap_or("")
        .to_owned();

    // /mcp
    for bearer in [None, Some("nope"), Some("")] {
        let r = http::rpc(&addr, bearer, "tools/list", json!({}), &[]).await;
        assert_eq!(r.status, 401, "/mcp with {bearer:?}: {}", r.body);
    }
    // /ui/api: every route and method without a valid token
    let routes = [
        ("GET", "/ui/api/session"),
        ("POST", "/ui/api/session"),
        ("GET", "/ui/api/plans"),
        ("GET", "/ui/api/plans/full"),
        ("PUT", "/ui/api/plans/full"),
        ("DELETE", "/ui/api/plans/full"),
        ("POST", "/ui/api/plans/validate"),
        ("POST", "/ui/api/plans/preview"),
        ("GET", "/ui/api/selector"),
        ("PUT", "/ui/api/selector"),
        ("GET", "/ui/api/projects"),
        ("PUT", "/ui/api/projects"),
        ("PUT", "/ui/api/projects/x"),
        ("DELETE", "/ui/api/projects/x"),
        ("GET", "/ui/api/skills"),
        ("PUT", "/ui/api/skills/x"),
        ("GET", "/ui/api/profiles"),
        ("GET", "/ui/api/schema"),
        ("GET", "/ui/api/status"),
        ("GET", "/ui/api/history"),
        ("GET", "/ui/api/history/abcd/diff"),
        ("POST", "/ui/api/history/abcd/rollback"),
        ("GET", "/ui/api/no-such-route"),
    ];
    for (m, p) in routes {
        for t in [None, Some("wrong-token"), Some(&tok[..tok.len() - 1])] {
            let r = ui(&d, m, p, t, &[], Some("{}")).await;
            assert_eq!(r.status, 401, "{m} {p} with {t:?}: {}", r.body);
            assert_eq!(r.header("cache-control"), Some("no-store"), "{m} {p}");
            assert!(!r.body.contains(&tok));
        }
    }
    // a token in the URL does not authenticate (it would be logged)
    let r = ui(
        &d,
        "GET",
        &format!("/ui/api/plans?token={tok}&access_token={tok}"),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.body);
    let r = ui(
        &d,
        "GET",
        "/ui/api/plans",
        None,
        &[("Cookie", &format!("token={tok}"))],
        None,
    )
    .await;
    assert_eq!(r.status, 401);
    // with the token it works, and never cached
    let r = ui(&d, "GET", "/ui/api/plans", Some(&tok), &[], None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.header("cache-control"), Some("no-store"));

    // static pages: public, secret-free, with the security headers
    let index = ui(&d, "GET", "/ui/", None, &[], None).await;
    assert_eq!(index.status, 200);
    let mut seen = vec!["/ui/".to_owned()];
    let mut queue: Vec<String> = Vec::new();
    let refs = |body: &str, base: &str| -> Vec<String> {
        let mut out = Vec::new();
        for part in body.split(['"', '\'']) {
            if (part.starts_with("./") || part.starts_with("assets/"))
                && (part.ends_with(".js") || part.ends_with(".css") || part.ends_with(".svg"))
            {
                let p = part.trim_start_matches("./");
                out.push(if p.starts_with("assets/") {
                    format!("/ui/{p}")
                } else {
                    format!("{base}{p}")
                });
            }
        }
        out
    };
    queue.extend(refs(&index.body, "/ui/assets/"));
    let mut pages = vec![index];
    while let Some(p) = queue.pop() {
        if seen.contains(&p) {
            continue;
        }
        seen.push(p.clone());
        let r = ui(&d, "GET", &p, None, &[], None).await;
        assert_eq!(r.status, 200, "{p}");
        queue.extend(refs(&r.body, "/ui/assets/"));
        pages.push(r);
    }
    assert!(seen.len() >= 8, "found only {seen:?}");
    let home = d.home.display().to_string();
    for (i, r) in pages.iter().enumerate() {
        let what = &seen[i.min(seen.len() - 1)];
        assert!(!r.body.contains(&tok), "{what} contains the token");
        assert!(
            !key.is_empty() && !r.body.contains(&key),
            "{what} contains the instance key"
        );
        assert!(
            !r.body.contains(&home),
            "{what} contains the data directory"
        );
        assert_eq!(
            r.header("x-content-type-options"),
            Some("nosniff"),
            "{what}"
        );
        assert_eq!(r.header("referrer-policy"), Some("no-referrer"), "{what}");
        assert_eq!(
            r.header("permissions-policy"),
            Some("camera=(), microphone=(), geolocation=()"),
            "{what}"
        );
        let csp = r
            .header("content-security-policy")
            .unwrap_or_else(|| panic!("{what}: no CSP"));
        assert!(
            !csp.contains("unsafe-inline") && !csp.contains("unsafe-eval"),
            "{csp}"
        );
        assert!(
            csp.contains("default-src 'none'") && csp.contains("frame-ancestors 'none'"),
            "{csp}"
        );
        assert!(r.header("x-frame-options").is_some(), "{what}");
    }
    // the page carries no inline script or style, so the strict CSP works
    let idx = &pages[0].body;
    assert!(
        !idx.contains("<script>") && !idx.contains(" style=") && !idx.contains("onclick="),
        "inline code in index.html"
    );
    // path traversal against the static handler
    for p in [
        "/ui/assets/../../user.token",
        "/ui/assets/%2e%2e/%2e%2e/user.token",
        "/ui/assets/..%2f..%2fuser.token",
        "/ui/assets//etc/passwd",
        "/ui/assets/%00",
        "/ui/assets/nope.js",
    ] {
        let r = ui(&d, "GET", p, None, &[], None).await;
        assert!(
            matches!(r.status, 400 | 404),
            "{p}: {} {}",
            r.status,
            r.body
        );
        assert!(
            !r.body.contains(&tok) && !r.body.contains("root:"),
            "{p} leaked"
        );
    }
    // Authenticated requests keep the owner token out of the verbose log.
    let log = d.log();
    assert!(!log.is_empty(), "-v should produce a log");
    assert!(
        !log.contains(&tok),
        "accordd -v log contains the user token"
    );
    assert!(
        !log.contains(&tok[..16]),
        "accordd -v log contains part of the token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn editor_session_can_edit_but_cannot_mint_or_call_mcp_and_dies_on_restart() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &["--no-scheduler", "-v"]).await;
    let (addr, owner) = (d.addr(), d.token());
    let session_path = "/ui/api/session";

    let issued = ui(&d, "POST", session_path, Some(&owner), &[], None).await;
    assert_eq!(issued.status, 200);
    assert_eq!(issued.header("cache-control"), Some("no-store"));
    let issued: Value = serde_json::from_str(&issued.body).expect("issuance response");
    assert_eq!(issued["expires_in"], 3600);
    let issued_token = issued["token"].as_str().expect("issued editor token");
    assert!(!issued_token.is_empty() && issued_token != owner);

    let output = cli(&d.home, &["ui"]).await;
    assert_eq!(output.code, 0, "accord ui failed");
    let session = output
        .stdout
        .trim()
        .strip_prefix(&format!("http://{addr}/ui/#token="))
        .expect("accord ui must print a loopback link with a token fragment");
    assert!(
        !session.is_empty()
            && session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "expected a URL-safe editor token"
    );
    assert!(
        session != issued_token,
        "each issuance must use a new token"
    );
    assert!(
        !output.stdout.contains(&owner),
        "stdout leaked the owner token"
    );
    assert!(
        !output.stderr.contains(&owner),
        "stderr leaked the owner token"
    );
    assert!(
        !output.stderr.contains(session),
        "stderr leaked the editor token"
    );

    let r = ui(&d, "GET", session_path, Some(session), &[], None).await;
    assert_eq!(r.status, 200, "editor sign-in failed");
    let plan_path = "/ui/api/plans/editor-session";
    let yaml = tiny_plan("editor-session", "saved through a scoped session");
    let plan = json!({"yaml": yaml}).to_string();
    let r = ui(&d, "PUT", plan_path, Some(session), &[], Some(&plan)).await;
    assert_eq!(r.status, 200, "editor save failed: {}", r.body);
    let r = ui(&d, "GET", plan_path, Some(&owner), &[], None).await;
    assert_eq!(r.status, 200, "owner could not read the editor's save");
    let saved: Value = serde_json::from_str(&r.body).expect("plan document");
    assert_eq!(saved["yaml"], yaml);
    let r = ui(&d, "POST", session_path, Some(session), &[], None).await;
    assert_eq!(r.status, 403, "an editor token cannot mint a session");
    let r = http::rpc(&addr, Some(session), "tools/list", json!({}), &[]).await;
    assert_eq!(r.status, 401, "an editor token cannot authenticate to MCP");
    let r = http::rpc(&addr, Some(&owner), "tools/list", json!({}), &[]).await;
    assert_eq!(r.status, 200, "the owner can still authenticate to MCP");
    let log = d.log();
    assert!(!log.contains(session), "the daemon logged the editor token");
    assert!(
        !log.contains(issued_token),
        "the daemon logged an issued token"
    );

    assert!(d.term(Duration::from_secs(10)).await.is_some());
    d.restart(&["--no-scheduler"]).await;
    for token in [session, issued_token] {
        let r = ui(&d, "GET", session_path, Some(token), &[], None).await;
        assert_eq!(r.status, 401, "editor tokens must expire on restart");
        let r = ui(&d, "GET", plan_path, Some(token), &[], None).await;
        assert_eq!(r.status, 401, "stale editor tokens must not read plans");
    }
    let r = ui(&d, "GET", plan_path, Some(&owner), &[], None).await;
    assert_eq!(r.status, 200, "the owner can still read after restart");
    let saved: Value = serde_json::from_str(&r.body).expect("restored plan document");
    assert_eq!(saved["yaml"], yaml);
    let r = ui(&d, "POST", session_path, Some(&owner), &[], None).await;
    assert_eq!(r.status, 200, "the owner can mint a new editor session");
    let fresh: Value = serde_json::from_str(&r.body).expect("fresh issuance response");
    let fresh = fresh["token"].as_str().expect("fresh editor token");
    assert!(fresh != session && fresh != issued_token);
    let r = ui(&d, "GET", session_path, Some(fresh), &[], None).await;
    assert_eq!(r.status, 200, "a fresh editor token works after restart");
}

// ------------------------------------------------------------------ origin

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ui_api_refuses_foreign_host_origin_and_cross_site_posts() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let (addr, tok) = (d.addr(), d.token());
    let port = addr.rsplit(':').next().unwrap().to_owned();
    let n = commit_count(&d.home);
    let a = auth(&tok);
    let plan = serde_json::to_string(&json!({"yaml": tiny_plan("csrf", "x")})).unwrap();

    // foreign Host: DNS rebinding, with a valid token, for static and API
    for host in [
        "evil.example",
        &format!("evil.example:{port}"),
        "localhost.evil.example",
        "169.254.169.254",
        &format!("127.0.0.1.evil.example:{port}"),
    ] {
        for (method, path) in [
            ("GET", "/ui/api/plans"),
            ("POST", "/ui/api/session"),
            ("GET", "/ui/"),
            ("GET", "/ui/assets/app.js"),
        ] {
            let r = http::request(
                &addr,
                method,
                path,
                Some(host),
                &[("Authorization", &a)],
                None,
            )
            .await;
            assert_eq!(r.status, 403, "Host {host} {path}: {}", r.body);
            assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
        }
    }
    // loopback names work
    for host in [format!("127.0.0.1:{port}"), format!("localhost:{port}")] {
        let r = http::request(
            &addr,
            "GET",
            "/ui/api/session",
            Some(&host),
            &[("Authorization", &a)],
            None,
        )
        .await;
        assert_eq!(r.status, 200, "Host {host}: {}", r.body);
    }
    // foreign / null Origin, read and write
    for origin in [
        "http://evil.example",
        "https://evil.example",
        "null",
        &format!("http://127.0.0.1.evil.example:{port}"),
        &format!("http://localhost:{}", port.parse::<u32>().unwrap() + 1),
    ] {
        for (m, p, b) in [
            ("GET", "/ui/api/plans", None),
            ("POST", "/ui/api/session", None),
            ("PUT", "/ui/api/plans/csrf", Some(plan.as_str())),
            ("POST", "/ui/api/plans/validate", Some(plan.as_str())),
        ] {
            let r = http::request(
                &addr,
                m,
                p,
                None,
                &[
                    ("Authorization", &a),
                    ("Origin", origin),
                    ("Content-Type", "application/json"),
                ],
                b,
            )
            .await;
            assert_eq!(r.status, 403, "{m} {p} Origin {origin}: {}", r.body);
        }
    }
    // same-origin works
    let r = http::request(
        &addr,
        "GET",
        "/ui/api/plans",
        None,
        &[("Authorization", &a), ("Origin", &format!("http://{addr}"))],
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    // a browser-marked cross-site write is refused even without Origin
    for sfs in ["cross-site", "Cross-Site"] {
        let r = http::request(
            &addr,
            "PUT",
            "/ui/api/plans/csrf",
            None,
            &[
                ("Authorization", &a),
                ("Sec-Fetch-Site", sfs),
                ("Content-Type", "application/json"),
            ],
            Some(&plan),
        )
        .await;
        assert_eq!(r.status, 403, "Sec-Fetch-Site {sfs}: {}", r.body);
    }
    let r = http::request(
        &addr,
        "POST",
        "/ui/api/history/abcd/rollback",
        None,
        &[("Authorization", &a), ("Sec-Fetch-Site", "cross-site")],
        Some("{}"),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.body);
    // a "simple" cross-site form post (text/plain) has no token and so fails
    let r = http::request(
        &addr,
        "POST",
        "/ui/api/plans/csrf",
        None,
        &[
            ("Content-Type", "text/plain"),
            ("Origin", "http://evil.example"),
        ],
        Some(&plan),
    )
    .await;
    assert!(matches!(r.status, 401 | 403 | 404 | 405), "{}", r.status);
    // the MCP endpoint refuses a foreign Origin as well
    let r = http::rpc(
        &addr,
        Some(&tok),
        "tools/list",
        json!({}),
        &[("Origin", "http://evil.example")],
    )
    .await;
    assert_eq!(r.status, 403, "/mcp foreign Origin: {}", r.body);

    assert_eq!(
        commit_count(&d.home),
        n,
        "a refused request changed the configuration"
    );
    assert!(!cfg(&d.home).join("plans/csrf.yaml").exists());
    assert_eq!(status(&d.home), "");
}

// ------------------------------------------------------------------ injection

/// Names that must never be accepted as a plan, skill or project file name.
fn bad_names() -> Vec<String> {
    let mut v: Vec<String> = [
        "../evil",
        "../../evil",
        "..",
        ".",
        "/etc/passwd",
        "/tmp/evil",
        "a/b",
        "a\\b",
        "plans/../../evil",
        "",
        " ",
        "A",
        "Upper",
        "a b",
        "a\nb",
        "a\0b",
        "--option",
        "-rf",
        ".hidden",
        "_x",
        "-x",
        "a.yaml",
        "a:b",
        "a;b",
        "$(touch evil)",
        "`x`",
        "é",
        "x%2fy",
        "..%2f..%2fevil",
        "CON ",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    v.push("a".repeat(65));
    v.push("a".repeat(300));
    v
}

/// Files outside `<home>/config` that an escaped write would create or touch.
fn canaries(home: &Path) -> Vec<std::path::PathBuf> {
    [
        "evil.yaml",
        "evil",
        "evil.md",
        "SKILL.md",
        "x.yaml",
        "user.yaml",
    ]
    .iter()
    .map(|n| home.join(n))
    .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn injection_through_tools_leaves_the_repository_untouched() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let mut app = App::Http(d.api().await);
    // a legitimate state to protect
    app.call("accord_save_plan", json!({"yaml": tiny_plan("keep", "v1")}))
        .await
        .ok("keep");
    let (h0, n0) = (head(&home), commit_count(&home));
    let top0: Vec<_> = std::fs::read_dir(&home)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    let victim = home.join("evil.yaml");
    std::fs::write(&victim, "precious").unwrap();
    let unchanged = |what: &str| {
        assert_eq!(head(&home), h0, "{what}: HEAD moved");
        assert_eq!(status(&home), "", "{what}: work tree dirty");
        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "precious",
            "{what}: a file outside the repository was written"
        );
        for c in canaries(&home) {
            if c != victim {
                assert!(!c.exists(), "{what}: {} was created", c.display());
            }
        }
        let outside = sb.path("evil.yaml");
        assert!(!outside.exists(), "{what}: escaped into the sandbox root");
    };

    for name in bad_names() {
        let n = name.as_str();
        let plan_yaml = tiny_plan("ok", "inj");
        // name argument vs YAML name, and YAML whose own name is hostile
        let hostile_yaml = tiny_plan("ok", "inj").replace(
            "name: ok",
            &format!("name: {}", serde_json::to_string(n).unwrap()),
        );
        // a blank `name` argument means "use the YAML's name" (documented)
        let named = if n.trim().is_empty() {
            json!({"yaml": hostile_yaml})
        } else {
            json!({"yaml": plan_yaml, "name": n})
        };
        for (tool, args) in [
            ("accord_save_plan", named),
            ("accord_save_plan", json!({"yaml": hostile_yaml})),
            ("accord_get_plan", json!({"name": n})),
            ("accord_delete_plan", json!({"name": n})),
            (
                "accord_save_skill",
                json!({"name": n, "content": "---\nname: x\ndescription: d\n---\nbody"}),
            ),
            ("accord_get_skill", json!({"name": n})),
            ("accord_delete_skill", json!({"name": n})),
            ("accord_delete_project", json!({"name": n})),
        ] {
            let r = app.call(tool, args.clone()).await;
            assert!(r.is_error, "{tool} {args} was accepted: {}", r.body);
            unchanged(&format!("{tool} name={n:?}"));
        }
        if !n.trim().is_empty() {
            let r = app.call("accord_preview_plan", json!({"plan": n})).await;
            assert!(r.is_error, "preview of plan {n:?} accepted");
            unchanged(&format!("preview {n:?}"));
        }
        let r = app
            .call(
                "accord_save_project",
                json!({"project": {"name": n, "repo": sb.repo()}}),
            )
            .await;
        assert!(r.is_error, "project named {n:?} accepted: {}", r.body);
        unchanged(&format!("project {n:?}"));
    }
    // file / commit parameters
    let bad_files = [
        "../evil",
        "../../etc/passwd",
        "/etc/passwd",
        "plans/../../accord.sqlite3",
        "plans/../selector.yaml",
        "plans//keep.yaml",
        "plans/keep.yaml/",
        "./plans/keep.yaml",
        "--output=evil.yaml",
        "-p",
        ".git/config",
        ".git/HEAD",
        "plans",
        "plans/x y.yaml",
        "plans/.keep.yaml",
        "skills/../plans/keep.yaml",
        "plans/keep.yaml\0",
        "*",
        ":(top)plans",
    ];
    let bad_commits = [
        "--output=evil.yaml",
        "--output",
        "-h",
        "--help",
        "-1",
        "HEAD",
        "main",
        "HEAD~1",
        "@",
        "ab",
        "xyz",
        "g00d",
        "dead beef",
        "head",
        "--end-of-options",
        "0000000000000000000000000000000000000000000000000000000000000000000000000",
        "abcd;touch evil",
        "abcd\n--output=evil.yaml",
        "ABCDEF12 ",
        "../abcd",
        "abcd..abcd",
        "abcd^{tree}",
    ];
    for f in bad_files {
        let r = app.call("accord_config_history", json!({"file": f})).await;
        assert!(r.is_error, "history file {f:?} accepted: {}", r.body);
        unchanged(&format!("history file {f:?}"));
        let r = app
            .call("accord_config_rollback", json!({"commit": h0, "file": f}))
            .await;
        assert!(r.is_error, "rollback file {f:?} accepted: {}", r.body);
        unchanged(&format!("rollback file {f:?}"));
    }
    for c in bad_commits {
        let r = app
            .call("accord_config_history", json!({"diff_commit": c}))
            .await;
        assert!(r.is_error, "diff_commit {c:?} accepted: {}", r.body);
        unchanged(&format!("diff {c:?}"));
        let r = app
            .call("accord_config_rollback", json!({"commit": c}))
            .await;
        assert!(r.is_error, "rollback commit {c:?} accepted: {}", r.body);
        let r2 = app
            .call(
                "accord_config_rollback",
                json!({"commit": c, "file": "plans/keep.yaml"}),
            )
            .await;
        assert!(
            r2.is_error,
            "rollback file+commit {c:?} accepted: {}",
            r2.body
        );
        unchanged(&format!("rollback commit {c:?}"));
    }
    // a hex id that exists nowhere
    let r = app
        .call(
            "accord_config_rollback",
            json!({"commit": "0123456789abcdef"}),
        )
        .await;
    assert_eq!(r.code("unknown hex commit"), "not_found");
    // project repo paths that are not absolute / weird
    for repo in ["relative", "", "~/x", "../x", "-rf"] {
        let r = app
            .call(
                "accord_save_project",
                json!({"project": {"name": "pp", "repo": repo}}),
            )
            .await;
        assert!(r.is_error, "project repo {repo:?} accepted: {}", r.body);
    }
    unchanged("project repos");
    let top1: Vec<_> = std::fs::read_dir(&home)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .filter(|n| n != "evil.yaml")
        .collect();
    assert_eq!(
        top1.len() + 1,
        top0.len() + 1,
        "files appeared in the data directory: {top1:?}"
    );
    assert_eq!(commit_count(&home), n0);
    fsck(&home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hostile_yaml_is_refused_cleanly() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let mut app = App::Http(d.api().await);
    app.call("accord_save_plan", json!({"yaml": tiny_plan("keep", "v1")}))
        .await
        .ok("keep");
    let n0 = commit_count(&home);

    // alias bomb ("billion laughs"): 9 levels of 10-fold aliasing
    let mut bomb = String::from("a0: &a0 [lol, lol, lol, lol, lol, lol, lol, lol, lol, lol]\n");
    for i in 1..9 {
        let prev = format!("*a{}", i - 1);
        let items = vec![prev; 10].join(", ");
        bomb.push_str(&format!("a{i}: &a{i} [{items}]\n"));
    }
    let with_bomb = |placement: &str| -> String {
        match placement {
            "top-level" => format!("{}{bomb}", tiny_plan("keep", "bomb")),
            "description" => {
                tiny_plan("keep", "bomb")
                    .replace("description: Tiny plan bomb.", "description: *a8")
                    + &bomb.replace("a0: &a0", "x0: &a0")
            }
            _ => format!("{bomb}{}", tiny_plan("keep", "bomb")),
        }
    };
    let huge = "x".repeat(2 * 1024 * 1024 + 1);
    let deep = "[".repeat(200_000);
    let deep_map = "a: ".repeat(100_000) + "1";
    let cases: Vec<(&str, String)> = vec![
        ("alias bomb first", with_bomb("first")),
        ("alias bomb top-level", with_bomb("top-level")),
        ("alias bomb in description", with_bomb("description")),
        (
            "2 MiB yaml",
            format!("{}# {huge}\n", tiny_plan("keep", "big")),
        ),
        (
            "2 MiB scalar",
            tiny_plan("keep", "big").replace("Tiny plan big.", &huge),
        ),
        ("deeply nested flow", deep.clone()),
        ("deeply nested map", deep_map),
        (
            "NUL byte",
            tiny_plan("keep", "nul").replace("Tiny plan nul.", "bad\0byte"),
        ),
        ("NUL in name", tiny_plan("keep\0x", "nul")),
        (
            "BOM and control chars",
            format!("\u{feff}{}\u{1}", tiny_plan("keep", "bom")),
        ),
        (
            "tag injection",
            tiny_plan("keep", "tag").replace(
                "Tiny plan tag.",
                "!!python/object/apply:os.system [touch evil]",
            ),
        ),
        (
            "merge key flood",
            "<<: &a {x: 1}\nb:\n  <<: *a\n".repeat(1000),
        ),
        ("only a comment", "# nothing\n".to_owned()),
        ("a list", "- 1\n- 2\n".to_owned()),
        (
            "multi-document",
            format!(
                "{}---\n{}",
                tiny_plan("keep", "d1"),
                tiny_plan("keep", "d2")
            ),
        ),
    ];
    for (what, yaml) in &cases {
        let h0 = head(&home);
        let t0 = Instant::now();
        let v = app
            .call("accord_validate_plan", json!({"yaml": yaml}))
            .await;
        let took = t0.elapsed();
        assert!(d.alive(), "{what}: the daemon died on validate");
        assert!(
            took < Duration::from_secs(20),
            "{what}: validate took {took:?}"
        );
        let refused = v.is_error || v.body["valid"] == json!(false);
        assert!(
            refused || *what == "multi-document",
            "{what}: validate said valid: {}",
            v.body.to_string().chars().take(300).collect::<String>()
        );
        let t0 = Instant::now();
        let s = app
            .call("accord_save_plan", json!({"yaml": yaml, "name": "keep"}))
            .await;
        assert!(d.alive(), "{what}: the daemon died on save");
        assert!(
            t0.elapsed() < Duration::from_secs(20),
            "{what}: save took {:?}",
            t0.elapsed()
        );
        if *what != "multi-document" {
            assert!(
                s.is_error,
                "{what}: save accepted: {}",
                s.body.to_string().chars().take(300).collect::<String>()
            );
        }
        if s.is_error {
            assert_eq!(head(&home), h0, "{what}: HEAD moved by a refused save");
            assert_eq!(status(&home), "", "{what}: dirty work tree");
        }
        // preview of unsaved hostile yaml
        let t0 = Instant::now();
        let _ = app.call("accord_preview_plan", json!({"yaml": yaml})).await;
        assert!(d.alive(), "{what}: the daemon died on preview");
        assert!(
            t0.elapsed() < Duration::from_secs(20),
            "{what}: preview took {:?}",
            t0.elapsed()
        );
        // the same through the selector and the skill
        let _ = app
            .call("accord_save_selector", json!({"yaml": yaml}))
            .await;
        assert!(d.alive(), "{what}: the daemon died on selector save");
        // a skill is free Markdown: only its size may be refused here (NUL: own test)
        let sk = app
            .call("accord_save_skill", json!({"name": "sk", "content": yaml}))
            .await;
        assert!(d.alive(), "{what}: the daemon died on skill save");
        if yaml.len() > 256 * 1024 {
            assert!(
                sk.is_error,
                "{what}: skill save accepted {} bytes / NUL: {}",
                yaml.len(),
                sk.body.to_string().chars().take(200).collect::<String>()
            );
        }
        // restore the baseline after anything legitimately accepted
        if head(&home) != h0 {
            let r = app
                .call("accord_config_rollback", json!({"commit": h0}))
                .await;
            r.ok("restore");
        }
        let _ = what;
    }
    #[cfg(target_os = "macos")]
    let rss_kib: u64 = {
        let out = std::process::Command::new("/bin/ps")
            .args(["-p", &d.pid().to_string(), "-o", "rss="])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout)
            .unwrap()
            .trim()
            .parse()
            .expect("measure daemon RSS")
    };
    #[cfg(not(target_os = "macos"))]
    let rss_kib: u64 = std::fs::read_to_string(format!("/proc/{}/status", d.pid()))
        .unwrap_or_default()
        .lines()
        .find(|l| l.starts_with("VmHWM"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|n| n.parse().ok())
        .expect("measure peak RSS");
    assert!(
        rss_kib > 0 && rss_kib < 1_500_000,
        "RSS of accordd after hostile YAML: {rss_kib} KiB"
    );
    assert!(d.alive());
    app.call("accord_status", json!({}))
        .await
        .ok("still serves");
    assert_eq!(status(&home), "");
    assert!(commit_count(&home) >= n0);
    fsck(&home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nul_bytes_and_oversize_are_refused_in_skills_and_projects() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let mut app = App::Http(d.api().await);
    let good = "---\nname: sk\ndescription: d\n---\nbody\n";
    let mut accepted: Vec<String> = Vec::new();
    for (what, content) in [
        ("skill with a NUL byte", good.replace("body", "bo\0dy")),
        (
            "skill of 256 KiB + 1",
            format!("{good}{}", "x".repeat(256 * 1024)),
        ),
    ] {
        let r = app
            .call(
                "accord_save_skill",
                json!({"name": "sk", "content": content}),
            )
            .await;
        if !r.is_error {
            accepted.push(what.to_owned());
            app.call("accord_delete_skill", json!({"name": "sk"}))
                .await
                .ok("cleanup");
        }
    }
    for (what, p) in [
        (
            "project with a NUL in repo",
            json!({"name": "pp", "repo": "/x\0y"}),
        ),
        (
            "project with a NUL in notes",
            json!({"name": "pp", "repo": "/x/y", "notes": "a\0b"}),
        ),
        (
            "project with a NUL in name",
            json!({"name": "p\0p", "repo": "/x/y"}),
        ),
    ] {
        let r = app.call("accord_save_project", json!({"project": p})).await;
        if !r.is_error {
            accepted.push(what.to_owned());
            app.call("accord_delete_project", json!({"name": "pp"}))
                .await;
        }
    }
    assert!(
        accepted.is_empty(),
        "accepted and committed, should be refused: {accepted:?}"
    );
    assert_eq!(status(&home), "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_and_non_utf8_input_are_refused_cleanly() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let mut app = App::Http(d.api().await);
    app.call("accord_save_plan", json!({"yaml": tiny_plan("keep", "v1")}))
        .await
        .ok("keep");
    let (h0, n0) = (head(&home), commit_count(&home));
    let victim = home.join("evil.yaml");
    std::fs::write(&victim, "precious").unwrap();
    let ok_unchanged = |what: &str| {
        assert_eq!(head(&home), h0, "{what}: HEAD moved");
        assert_eq!(commit_count(&home), n0, "{what}");
        assert_eq!(status(&home), "", "{what}: dirty");
        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "precious",
            "{what}"
        );
        assert!(!sb.path("evil.yaml").exists(), "{what}");
    };

    // non-UTF8 file given to the CLI
    let bin = sb.path("bin.yaml");
    let mut bytes = tiny_plan("binary", "x").into_bytes();
    bytes.extend_from_slice(&[0xff, 0xfe, 0x80, b'\n']);
    std::fs::write(&bin, &bytes).unwrap();
    for sub in ["save", "validate"] {
        let r = cli(&home, &["plan", sub, bin.to_str().unwrap()]).await;
        assert_ne!(r.code, 0, "plan {sub} accepted non-UTF-8");
        assert!(
            r.stderr.contains("UTF-8") || r.stderr.contains("utf"),
            "{}",
            r.stderr
        );
    }
    let r = cli(&home, &["selector", "save", bin.to_str().unwrap()]).await;
    assert_ne!(r.code, 0);
    ok_unchanged("non-UTF8 save");

    // hostile names on the command line
    let nm = sb.path("n.yaml");
    for name in ["../evil", "/tmp/evil", "a/b", "--x", "A b"] {
        std::fs::write(
            &nm,
            tiny_plan("ok", "n").replace(
                "name: ok",
                &format!("name: {}", serde_json::to_string(name).unwrap()),
            ),
        )
        .unwrap();
        let r = cli(&home, &["plan", "save", nm.to_str().unwrap()]).await;
        assert_ne!(
            r.code, 0,
            "plan save with name {name:?} accepted: {}",
            r.stdout
        );
        ok_unchanged(&format!("save name {name}"));
        for args in [
            vec!["plan", "show", "--", name],
            vec!["plan", "delete", "--", name],
            vec!["plan", "preview", "--", name],
            vec!["project", "set", "--repo", "/tmp", "--", name],
            vec!["project", "delete", "--", name],
        ] {
            let r = cli(&home, &args).await;
            assert_ne!(r.code, 0, "{args:?} accepted: {}", r.stdout);
            ok_unchanged(&format!("{args:?}"));
        }
    }
    // commit / file arguments that look like options or paths
    for c in ["--output=evil.yaml", "-h", "HEAD", "../x", "zz"] {
        // (`-h` alone is clap's help, exit 0: only the `--` forms below apply)
        for args in [
            vec!["plan", "rollback", "--", c],
            vec!["plan", "diff", "--", c],
        ] {
            let r = cli(&home, &args).await;
            assert_ne!(r.code, 0, "{args:?} accepted: {}", r.stdout);
            ok_unchanged(&format!("{args:?}"));
        }
        if c != "-h" {
            // clap itself refuses an unknown --option before the service sees it
            let r = cli(&home, &["plan", "rollback", c]).await;
            assert_ne!(r.code, 0, "plan rollback {c}: {}", r.stdout);
            ok_unchanged(&format!("plan rollback {c}"));
        }
    }
    for f in ["../x", "/etc/passwd", "--output=evil.yaml", ".git/config"] {
        for args in [
            vec!["plan", "history", "--file", f],
            vec!["plan", "rollback", &h0, "--file", f],
            vec!["plan", "diff", &h0, "--file", f],
        ] {
            let r = cli(&home, &args).await;
            assert_ne!(r.code, 0, "{args:?} accepted: {}", r.stdout);
            ok_unchanged(&format!("{args:?}"));
        }
    }
    // CLI with the wrong token
    let r = cli(&home, &["--token", "wrong", "plan", "list"]).await;
    assert_ne!(r.code, 0);
    assert!(
        r.stderr.to_lowercase().contains("token") || r.stderr.contains("unauthorized"),
        "{}",
        r.stderr
    );

    // /ui/api: a body that is not UTF-8 / not JSON / too large / wrong types
    let tok = d.token();
    let addr = d.addr();
    let a = auth(&tok);
    let raw = |body: Vec<u8>| {
        let (addr, a) = (addr.clone(), a.clone());
        async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut s = tokio::net::TcpStream::connect(&addr).await.unwrap();
            let head = format!(
                "PUT /ui/api/plans/keep HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: {a}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            s.write_all(head.as_bytes()).await.unwrap();
            s.write_all(&body).await.unwrap();
            let mut out = Vec::new();
            let _ = tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut out)).await;
            let text = String::from_utf8_lossy(&out).into_owned();
            text.split_whitespace()
                .nth(1)
                .and_then(|c| c.parse::<u16>().ok())
                .unwrap_or(0)
        }
    };
    let mut non_utf8 = br#"{"yaml":""#.to_vec();
    non_utf8.extend_from_slice(&[0xff, 0xfe, 0xc0]);
    non_utf8.extend_from_slice(br#""}"#);
    for (what, body) in [
        ("non-UTF-8 body", non_utf8),
        ("not JSON", b"yaml: here".to_vec()),
        ("empty", Vec::new()),
        ("wrong type", br#"{"yaml": 5}"#.to_vec()),
        (
            "2 MiB body",
            format!("{{\"yaml\":\"{}\"}}", "x".repeat(2 * 1024 * 1024 + 10)).into_bytes(),
        ),
        ("NUL in yaml", br#"{"yaml":"version: 1\u0000"}"#.to_vec()),
    ] {
        let code = raw(body).await;
        assert!(
            matches!(code, 400 | 413 | 415 | 422),
            "{what}: status {code}"
        );
        ok_unchanged(what);
    }
    fsck(&home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn injection_through_ui_api_leaves_the_repository_untouched() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let tok = d.token();
    let mut app = App::Http(d.api().await);
    app.call("accord_save_plan", json!({"yaml": tiny_plan("keep", "v1")}))
        .await
        .ok("keep");
    let (h0, n0) = (head(&home), commit_count(&home));
    let victim = home.join("evil.yaml");
    std::fs::write(&victim, "precious").unwrap();
    let body =
        serde_json::to_string(&json!({"yaml": tiny_plan("keep", "ui"), "message": "m"})).unwrap();
    let skill =
        serde_json::to_string(&json!({"content": "---\nname: x\ndescription: d\n---\nb"})).unwrap();
    let mut paths: Vec<(&str, String, String)> = Vec::new();
    for n in [
        "..%2Fevil",
        "%2e%2e%2fevil",
        "..%2F..%2Fevil",
        "%2Fetc%2Fpasswd",
        "a%2Fb",
        "..",
        "%2e%2e",
        ".",
        "a%5Cb",
        "A",
        "a%20b",
        "a%00b",
        "--option",
        "x.yaml",
        "%2e%2e%2f%2e%2e%2fevil",
        "..;%2fevil",
        "a".repeat(80).as_str(),
    ] {
        paths.push(("PUT", format!("/ui/api/plans/{n}"), body.clone()));
        paths.push(("DELETE", format!("/ui/api/plans/{n}"), String::new()));
        paths.push(("PUT", format!("/ui/api/skills/{n}"), skill.clone()));
        paths.push(("DELETE", format!("/ui/api/skills/{n}"), String::new()));
        paths.push(("DELETE", format!("/ui/api/projects/{n}"), String::new()));
        paths.push((
            "PUT",
            format!("/ui/api/projects/{n}"),
            serde_json::to_string(
                &json!({"project": {"name": n, "repo": "/tmp/x"}, "name": n, "repo": "/tmp/x"}),
            )
            .unwrap(),
        ));
    }
    for c in [
        "--output=evil.yaml",
        "HEAD",
        "main",
        "-h",
        "zz",
        "..%2Fevil",
        "abcd%3Btouch",
        "0000000000000000000000000000000000000000000000000000000000000000000000000",
    ] {
        paths.push(("POST", format!("/ui/api/history/{c}/rollback"), "{}".into()));
        paths.push(("GET", format!("/ui/api/history/{c}/diff"), String::new()));
    }
    for f in [
        "..%2Fevil",
        "%2Fetc%2Fpasswd",
        "--output%3Devil.yaml",
        "plans%2F..%2F..%2Fx",
        ".git%2Fconfig",
    ] {
        paths.push(("GET", format!("/ui/api/history?file={f}"), String::new()));
        paths.push((
            "POST",
            format!("/ui/api/history/{h0}/rollback?file={f}"),
            r#"{"file":"../evil"}"#.into(),
        ));
        paths.push((
            "GET",
            format!("/ui/api/history/{h0}/diff?file={f}"),
            String::new(),
        ));
    }
    for (m, p, b) in &paths {
        let r = ui(&d, m, p, Some(&tok), &[], Some(b)).await;
        assert!(
            matches!(r.status, 400 | 404 | 405 | 422),
            "{m} {p}: status {} {}",
            r.status,
            r.body.chars().take(200).collect::<String>()
        );
        assert_eq!(head(&home), h0, "{m} {p}: HEAD moved");
        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "precious",
            "{m} {p}"
        );
        assert!(!sb.path("evil.yaml").exists(), "{m} {p}");
    }
    // a body whose YAML name disagrees with the URL
    let r = ui(
        &d,
        "PUT",
        "/ui/api/plans/other",
        Some(&tok),
        &[],
        Some(&body),
    )
    .await;
    assert!(matches!(r.status, 400 | 422), "{} {}", r.status, r.body);
    // the project body: name must agree with the URL
    let r = ui(
        &d,
        "PUT",
        "/ui/api/projects/one",
        Some(&tok),
        &[],
        Some(r#"{"project":{"name":"two","repo":"/tmp/x"}}"#),
    )
    .await;
    assert!(matches!(r.status, 400 | 422), "{} {}", r.status, r.body);
    assert_eq!(commit_count(&home), n0, "a refused UI request committed");
    assert_eq!(status(&home), "");
    fsck(&home);
}

// ------------------------------------------------------------------ the repository itself

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_config_repository_is_local_and_private() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let mut app = App::Http(d.api().await);
    // exercise every kind of write so every kind of file exists
    app.call("accord_init_plans", json!({})).await.ok("init");
    app.call("accord_save_plan", json!({"yaml": tiny_plan("mine", "v1")}))
        .await
        .ok("plan");
    app.call(
        "accord_save_selector",
        json!({"yaml": "version: 1\nmode: fixed\ndefault_plan: mine\n"}),
    )
    .await
    .ok("sel");
    app.call(
        "accord_save_project",
        json!({"project": {"name": "site", "repo": sb.repo(), "plan": "mine"}}),
    )
    .await
    .ok("proj");
    app.call(
        "accord_save_skill",
        json!({"name": "sk", "content": "---\nname: sk\ndescription: d\n---\nb"}),
    )
    .await
    .ok("skill");
    let h1 = head(&home);
    app.call("accord_save_plan", json!({"yaml": tiny_plan("mine", "v2")}))
        .await
        .ok("plan2");
    app.call("accord_config_rollback", json!({"commit": h1}))
        .await
        .ok("whole rollback");
    let r = cli(&home, &["plan", "init", "--force"]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);

    // no remote, no push configuration, no credentials, no url anywhere
    assert_eq!(
        cgit(&home, &["remote"]),
        "",
        "the configuration repository has a remote"
    );
    let conf = std::fs::read_to_string(cfg(&home).join(".git/config")).unwrap();
    for bad in [
        "[remote",
        "url",
        "pushurl",
        "[branch",
        "credential",
        "[submodule",
    ] {
        assert!(!conf.contains(bad), ".git/config contains {bad:?}:\n{conf}");
    }
    assert!(cgit(&home, &["for-each-ref", "refs/remotes"]).is_empty());
    assert_eq!(
        cgit(&home, &["branch", "--list"]).lines().count(),
        1,
        "one branch only"
    );

    // modes: the work tree is private; .git is shielded by its 0700 directory
    assert_eq!(mode(&cfg(&home)), 0o700, "config/");
    assert_eq!(mode(&cfg(&home).join(".git")), 0o700, "config/.git");
    let mut stack = vec![cfg(&home)];
    let mut files = 0;
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n == ".git") {
                continue;
            }
            if p.is_dir() {
                assert_eq!(mode(&p), 0o700, "{}", p.display());
                stack.push(p);
            } else {
                files += 1;
                assert_eq!(mode(&p), 0o600, "{}", p.display());
            }
        }
    }
    assert!(files >= 6, "only {files} files checked");
    assert_eq!(common::stray_files(&home), Vec::<String>::new());
    assert_eq!(status(&home), "");
}

#[allow(dead_code)]
fn _unused(_: Value) {}
