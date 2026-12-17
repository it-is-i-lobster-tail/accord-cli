//! HTTP API of the web editor over MemoryBackend.

use std::sync::Arc;

use accord_ui::{MemoryBackend, UiAuth, router};
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "s3cret-token";
const HOST: &str = "127.0.0.1:7310";

fn app() -> Router {
    router(
        Arc::new(MemoryBackend::demo()),
        UiAuth::single_token(TOKEN, "tester"),
    )
}

struct Resp {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }
}

async fn send(app: &Router, req: Request<Body>) -> Resp {
    let resp = app.clone().oneshot(req).await.expect("infallible");
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes()
        .to_vec();
    Resp {
        status,
        headers,
        body,
    }
}

fn req(method: Method, uri: &str, body: Option<Value>) -> axum::http::request::Builder {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, HOST);
    if body.is_some() {
        b.header(header::CONTENT_TYPE, "application/json")
    } else {
        b
    }
}

async fn call(app: &Router, method: Method, uri: &str, body: Option<Value>) -> Resp {
    let r = req(method, uri, body.clone())
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .expect("request");
    send(app, r).await
}

#[tokio::test]
async fn usage_is_private_and_scoped() {
    let app = app();
    for path in ["/ui/api/usage", "/ui/api/usage?objective=sample"] {
        let request = req(Method::GET, path, None)
            .body(Body::empty())
            .expect("request");
        assert_eq!(send(&app, request).await.status, StatusCode::UNAUTHORIZED);
    }
    let index = call(&app, Method::GET, "/ui/api/usage", None).await;
    assert_eq!(index.json(), json!([]));
    for path in [
        "/ui/api/usage?objective=",
        "/ui/api/usage?objective=sample&after=-1",
    ] {
        assert_eq!(
            call(&app, Method::GET, path, None).await.status,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        call(&app, Method::GET, "/ui/api/usage?objective=missing", None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn api_requires_bearer_token() {
    let app = app();
    let r = send(
        &app,
        req(Method::GET, "/ui/api/plans", None)
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.header("www-authenticate").starts_with("Bearer"));
    assert_eq!(r.json()["code"], "unauthorized");

    let r = send(
        &app,
        req(Method::GET, "/ui/api/plans", None)
            .header(header::AUTHORIZATION, "Bearer wrong")
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    let r = send(
        &app,
        req(Method::GET, "/ui/api/plans", None)
            .header(header::AUTHORIZATION, format!("Basic {TOKEN}"))
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    let r = call(&app, Method::GET, "/ui/api/session", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["principal"], "tester");
}

#[tokio::test]
async fn custom_verifier_names_the_commit_author() {
    let app = router(
        Arc::new(MemoryBackend::demo()),
        UiAuth::new(|t| (t == "alice-token").then(|| "alice".to_owned())),
    );
    let r = send(
        &app,
        req(Method::PUT, "/ui/api/skills/notes", Some(json!({})))
            .header(header::AUTHORIZATION, "Bearer alice-token")
            .body(Body::from(json!({"markdown": "# Notes\n"}).to_string()))
            .expect("req"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(
        &app,
        req(Method::GET, "/ui/api/history", None)
            .header(header::AUTHORIZATION, "Bearer alice-token")
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(r.json()[0]["author"], "alice (web editor)");
    assert_eq!(r.json()[0]["message"], "Add skill notes");
}

#[tokio::test]
async fn origin_and_host_checks() {
    let app = app();
    let body = json!({"markdown": "# x\n"});
    let mk = |origin: Option<&str>, host: &str| {
        let mut b = Request::builder()
            .method(Method::PUT)
            .uri("/ui/api/skills/x")
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(body.to_string())).expect("req")
    };
    // Cross-origin: refused even with a valid token.
    let r = send(&app, mk(Some("http://evil.example"), HOST)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Same port on another loopback name is still another origin.
    let r = send(&app, mk(Some("http://localhost:7310"), HOST)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(&app, mk(Some("null"), HOST)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Same origin and no origin (CLI clients) are fine.
    let r = send(&app, mk(Some("http://127.0.0.1:7310"), HOST)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(&app, mk(None, HOST)).await;
    assert_eq!(r.status, StatusCode::OK);
    // DNS rebinding: a non-loopback Host is refused, static files included.
    let r = send(&app, mk(None, "evil.example:7310")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(
        &app,
        Request::builder()
            .uri("/ui/")
            .header(header::HOST, "evil.example")
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Cross-site fetch metadata on a write.
    let mut r = mk(None, HOST);
    r.headers_mut()
        .insert("sec-fetch-site", "cross-site".parse().expect("hv"));
    assert_eq!(send(&app, r).await.status, StatusCode::FORBIDDEN);
    // An allowed tunnel host and origin.
    let app2 = router(
        Arc::new(MemoryBackend::demo()),
        UiAuth::single_token(TOKEN, "t")
            .allow_host("accord.example.ts.net")
            .allow_origin("https://accord.example.ts.net"),
    );
    let r = send(
        &app2,
        mk(
            Some("https://accord.example.ts.net"),
            "accord.example.ts.net",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn security_headers() {
    let app = app();
    let r = call(&app, Method::GET, "/ui/api/plans", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("cache-control"), "no-store");
    assert_eq!(r.header("x-content-type-options"), "nosniff");
    assert_eq!(r.header("referrer-policy"), "no-referrer");
    let csp = r.header("content-security-policy");
    assert!(csp.contains("default-src 'none'"), "{csp}");
    assert!(csp.contains("script-src 'self'"), "{csp}");
    assert!(!csp.contains("unsafe-inline"), "{csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");

    // Also on errors and static files.
    let r = send(
        &app,
        req(Method::GET, "/ui/api/plans", None)
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(r.header("cache-control"), "no-store");
    assert!(r.header("content-security-policy").contains("default-src"));
    let r = send(
        &app,
        req(Method::GET, "/ui/", None)
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(r.header("x-content-type-options"), "nosniff");
    assert!(
        r.header("content-security-policy")
            .contains("script-src 'self'")
    );
    assert_eq!(r.header("x-frame-options"), "DENY");
}

#[tokio::test]
async fn static_files_are_public_and_self_contained() {
    let app = app();
    let r = send(
        &app,
        req(Method::GET, "/ui", None)
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert!(r.status.is_redirection());
    assert_eq!(r.header("location"), "/ui/");

    let r = send(
        &app,
        req(Method::GET, "/ui/", None)
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("content-type").starts_with("text/html"));
    let html = r.text();
    assert!(html.contains("assets/app.js"));
    assert!(!html.contains("<script>"), "no inline script");
    assert!(!html.contains(" style="), "no inline style");

    for (name, _, mime) in accord_ui::assets::FILES {
        let r = send(
            &app,
            req(Method::GET, &format!("/ui/assets/{name}"), None)
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{name}");
        assert_eq!(r.header("content-type"), *mime, "{name}");
        let text = r.text();
        // Offline: no external hosts referenced anywhere.
        for bad in [
            "http://",
            "https://",
            "//cdn",
            "@import",
            "innerHTML",
            "eval(",
        ] {
            let ok = if bad.starts_with("http") {
                // Only the SVG namespace URI is allowed.
                text.match_indices(bad)
                    .all(|(i, _)| text[i..].starts_with("http://www.w3.org/2000/svg"))
            } else {
                !text.contains(bad)
            };
            assert!(ok, "{name} contains {bad}");
        }
    }
    let r = send(
        &app,
        req(Method::GET, "/ui/assets/nope.js", None)
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = send(
        &app,
        req(Method::GET, "/ui/assets/../Cargo.toml", None)
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_ne!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn plans_list_get_validate_preview() {
    let app = app();
    let r = call(&app, Method::GET, "/ui/api/plans", None).await;
    let list = r.json();
    let names: Vec<&str> = list
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(names, ["docs", "full", "planning", "quick", "standard"]);
    let quick = &list[3];
    assert_eq!(quick["source"], "override");
    assert_eq!(quick["valid"], true);
    assert_eq!(list[1]["source"], "builtin");
    assert_eq!(list[0]["source"], "user");
    assert_eq!(list[1]["phases"][0]["id"], "research");
    assert_eq!(list[1]["phases"][0]["optional"], true);

    let r = call(&app, Method::GET, "/ui/api/plans/full", None).await;
    let doc = r.json();
    assert!(doc["yaml"].as_str().expect("yaml").contains("name: full"));
    assert_eq!(doc["parsed"]["name"], "full");
    assert_eq!(doc["problems"], json!([]));

    let r = call(&app, Method::GET, "/ui/api/plans/nope", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = call(&app, Method::GET, "/ui/api/plans/Bad%20Name", None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let bad = "version: 1\nname: x\nacceptance: evidence\nagents:\n  a:\n    profile: claude-high\nphases:\n  - id: v\n    kind: verify\n    agent: b\n";
    let r = call(
        &app,
        Method::POST,
        "/ui/api/plans/validate",
        Some(json!({"yaml": bad})),
    )
    .await;
    let v = r.json();
    assert_eq!(v["parsed"]["name"], "x");
    let paths: Vec<&str> = v["problems"]
        .as_array()
        .expect("problems")
        .iter()
        .filter_map(|p| p["path"].as_str())
        .collect();
    assert!(paths.contains(&"phases[0].agent"), "{paths:?}");
    assert!(paths.contains(&"phases[0].kind"), "{paths:?}");
    let agent_problem = v["problems"]
        .as_array()
        .expect("problems")
        .iter()
        .find(|p| p["path"] == "phases[0].agent")
        .expect("agent problem");
    assert_eq!(agent_problem["line"], 10);

    let r = call(
        &app,
        Method::POST,
        "/ui/api/plans/validate",
        Some(json!({"yaml": "a: [1,\n"})),
    )
    .await;
    let v = r.json();
    assert_eq!(v["parsed"], Value::Null);
    assert!(v["problems"][0]["line"].is_number());

    let r = call(
        &app,
        Method::POST,
        "/ui/api/plans/preview",
        Some(json!({"name": "full", "skips": ["research"]})),
    )
    .await;
    let pv = r.json();
    assert_eq!(pv["resolved"].as_array().map(Vec::len), Some(4));
    let large = &pv["resolved"][3];
    assert_eq!(large["difficulty"], "large");
    assert_eq!(large["skipped"], json!(["research"]));
    assert_eq!(large["phases"][0]["id"], "design");
    assert_eq!(
        large["phases"][0]["agent"]["profiles"],
        json!(["claude-max"])
    );
    assert_eq!(
        pv["resolved"][0]["phases"][0]["agent"]["profiles"],
        json!(["claude-high"])
    );
    assert_eq!(large["phases"][0]["check"]["agent"]["selection"], "pick");

    let r = call(
        &app,
        Method::POST,
        "/ui/api/plans/preview",
        Some(json!({"name": "full", "yaml": "x"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn evidence_plan_preview_refuses_to_skip_verification() {
    let app = app();
    let r = call(
        &app,
        Method::POST,
        "/ui/api/plans/preview",
        Some(json!({"name": "standard", "difficulty": "medium", "skips": ["verify"]})),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let preview = r.json();
    assert_eq!(preview["resolved"], json!([]), "{preview}");
    let problem = &preview["problems"][0];
    assert_eq!(problem["path"], "skip_phases");
    assert!(
        problem["message"]
            .as_str()
            .is_some_and(|message| message.contains("acceptance: evidence requires a verify phase")),
        "{preview}"
    );
}

#[tokio::test]
async fn save_refuses_invalid_and_commits_valid() {
    let app = app();
    let before = call(&app, Method::GET, "/ui/api/history", None)
        .await
        .json();
    let invalid = "version: 1\nname: mine\nacceptance: user\nphases: []\n";
    let r = call(
        &app,
        Method::PUT,
        "/ui/api/plans/mine",
        Some(json!({"yaml": invalid, "message": "try"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json()["code"], "invalid");
    assert_eq!(r.json()["problems"][0]["path"], "phases");
    let after = call(&app, Method::GET, "/ui/api/history", None)
        .await
        .json();
    assert_eq!(before, after, "nothing committed");

    // Name must equal the file name.
    let yaml = "version: 1\nname: other\nacceptance: user\nagents:\n  a:\n    profile: claude-fast\nphases:\n  - id: i\n    kind: implement\n    agent: a\n";
    let r = call(
        &app,
        Method::PUT,
        "/ui/api/plans/mine",
        Some(json!({"yaml": yaml})),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json()["problems"][0]["path"], "name");

    let yaml = yaml.replace("name: other", "name: mine");
    let r = call(
        &app,
        Method::PUT,
        "/ui/api/plans/mine",
        Some(json!({"yaml": yaml, "message": "My plan"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let commit = r.json()["commit"].as_str().expect("commit").to_owned();
    assert_eq!(commit.len(), 40);
    let h = call(
        &app,
        Method::GET,
        "/ui/api/history?file=plans/mine.yaml",
        None,
    )
    .await
    .json();
    assert_eq!(h[0]["id"], commit.as_str());
    assert_eq!(h[0]["message"], "My plan");
    assert_eq!(h[0]["author"], "tester (web editor)");
    assert_eq!(h[0]["files"], json!(["plans/mine.yaml"]));

    let d = call(
        &app,
        Method::GET,
        &format!("/ui/api/history/{commit}/diff"),
        None,
    )
    .await
    .json();
    let diff = d["diff"].as_str().expect("diff");
    assert!(diff.contains("+++ b/plans/mine.yaml"), "{diff}");
    assert!(diff.contains("+name: mine"), "{diff}");

    // Delete: built-in refused, user plan committed.
    let r = call(&app, Method::DELETE, "/ui/api/plans/full", None).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = call(&app, Method::DELETE, "/ui/api/plans/mine", None).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = call(&app, Method::GET, "/ui/api/plans/mine", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Deleting the quick override brings the built-in back.
    let r = call(&app, Method::DELETE, "/ui/api/plans/quick", None).await;
    assert_eq!(r.status, StatusCode::OK);
    let list = call(&app, Method::GET, "/ui/api/plans", None).await.json();
    let quick = list
        .as_array()
        .expect("list")
        .iter()
        .find(|p| p["name"] == "quick")
        .expect("quick");
    assert_eq!(quick["source"], "builtin");
}

#[tokio::test]
async fn selector_projects_skills_profiles_schema() {
    let app = app();
    let s = call(&app, Method::GET, "/ui/api/selector", None)
        .await
        .json();
    assert_eq!(s["exists"], true);
    assert_eq!(s["parsed"]["mode"], "agent");
    let bad = "version: 1\nrules:\n  medium: {plan: full, skip: [nope]}\n";
    let r = call(
        &app,
        Method::PUT,
        "/ui/api/selector",
        Some(json!({"yaml": bad})),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json()["problems"][0]["path"], "rules.medium.skip[0]");
    let r = call(
        &app,
        Method::PUT,
        "/ui/api/selector",
        Some(json!({"yaml": "version: 1\nmode: fixed\ndefault_plan: standard\n"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);

    let p = call(&app, Method::GET, "/ui/api/projects", None)
        .await
        .json();
    assert_eq!(p["parsed"]["projects"][0]["name"], "accord");
    let r = call(
        &app,
        Method::POST,
        "/ui/api/projects/validate",
        Some(json!({"yaml": "version: 1\nprojects:\n  - name: a\n    repo: relative/path\n    plan: nope\n"})),
    )
    .await;
    let paths: Vec<String> = r.json()["problems"]
        .as_array()
        .expect("problems")
        .iter()
        .filter_map(|p| p["path"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(paths, ["projects[0].repo", "projects[0].plan"]);

    let skills = call(&app, Method::GET, "/ui/api/skills", None).await.json();
    assert_eq!(skills[0]["name"], "house-style");
    assert_eq!(skills[0]["used_by"], json!(["docs", "quick"]));
    let r = call(&app, Method::DELETE, "/ui/api/skills/house-style", None).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "used skills are kept");
    let r = call(&app, Method::GET, "/ui/api/skills/rust-testing", None).await;
    assert!(
        r.json()["markdown"]
            .as_str()
            .expect("md")
            .starts_with("# Rust testing")
    );
    let r = call(&app, Method::DELETE, "/ui/api/skills/rust-testing", None).await;
    assert_eq!(r.status, StatusCode::OK);

    let profiles = call(&app, Method::GET, "/ui/api/profiles", None)
        .await
        .json();
    assert!(
        profiles
            .as_array()
            .expect("profiles")
            .iter()
            .any(|p| p["name"] == "claude-high" && p["provider"] == "anthropic")
    );
    let schema = call(&app, Method::GET, "/ui/api/schema", None).await.json();
    for (name, source) in [
        ("plan", accord_plan::PLAN_SCHEMA),
        ("selector", accord_plan::SELECTOR_SCHEMA),
        ("projects", accord_plan::PROJECTS_SCHEMA),
    ] {
        assert_eq!(schema[name], serde_json::from_str::<Value>(source).unwrap());
    }
    assert!(schema["guide"].as_str().expect("guide").contains("plan"));
}

#[tokio::test]
async fn projects_validation_rejects_duplicate_normalized_repositories() {
    let app = app();
    let yaml = "version: 1\nprojects:\n  - name: first\n    repo: /src/example/\n  - name: second\n    repo: /src/other/../example\n";
    let r = call(
        &app,
        Method::POST,
        "/ui/api/projects/validate",
        Some(json!({"yaml": yaml})),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let v = r.json();
    assert_eq!(v["parsed"]["projects"][1]["repo"], "/src/other/../example");
    let problem = &v["problems"][0];
    assert_eq!(problem["path"], "projects[1].repo");
    assert_eq!(problem["line"], 6);
    assert!(
        problem["message"]
            .as_str()
            .is_some_and(|message| message.contains("repeats projects[0]")),
        "{v}"
    );
    let r = call(
        &app,
        Method::PUT,
        "/ui/api/projects",
        Some(json!({"yaml": yaml})),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(&r.json()["problems"][0], problem);
}

#[tokio::test]
async fn rollback_restores_and_records_a_commit() {
    let app = app();
    let history = call(
        &app,
        Method::GET,
        "/ui/api/history?file=selector.yaml",
        None,
    )
    .await
    .json();
    let first = history
        .as_array()
        .expect("history")
        .last()
        .expect("first selector commit")["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let all_before = call(&app, Method::GET, "/ui/api/history", None)
        .await
        .json();

    let r = call(
        &app,
        Method::POST,
        &format!("/ui/api/history/{first}/rollback"),
        Some(json!({"file": "selector.yaml"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let new_commit = r.json()["commit"].as_str().expect("commit").to_owned();
    let s = call(&app, Method::GET, "/ui/api/selector", None)
        .await
        .json();
    assert_eq!(s["parsed"]["mode"], "fixed");
    let all_after = call(&app, Method::GET, "/ui/api/history", None)
        .await
        .json();
    assert_eq!(
        all_after.as_array().map(Vec::len),
        all_before.as_array().map(|a| a.len() + 1),
        "one new commit, nothing rewritten"
    );
    assert_eq!(all_after[0]["id"], new_commit.as_str());
    assert_eq!(all_after[0]["files"], json!(["selector.yaml"]));
    assert!(
        all_after[0]["message"]
            .as_str()
            .expect("msg")
            .starts_with("Roll back selector.yaml")
    );
    // Other files untouched: projects.yaml still exists.
    assert_eq!(
        call(&app, Method::GET, "/ui/api/projects", None)
            .await
            .json()["exists"],
        true
    );

    // Rolling back again to the same state has nothing to do.
    let r = call(
        &app,
        Method::POST,
        &format!("/ui/api/history/{first}/rollback"),
        Some(json!({"file": "selector.yaml"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::CONFLICT);

    // Whole repository to the first commit: later files disappear.
    let r = call(
        &app,
        Method::POST,
        &format!("/ui/api/history/{first}/rollback"),
        Some(json!({})),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        call(&app, Method::GET, "/ui/api/projects", None)
            .await
            .json()["exists"],
        false
    );
    assert_eq!(
        call(&app, Method::GET, "/ui/api/plans/docs", None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    let r = call(
        &app,
        Method::POST,
        "/ui/api/history/zzzz/rollback",
        Some(json!({})),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = call(
        &app,
        Method::POST,
        "/ui/api/history/abcdef12/rollback",
        Some(json!({})),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = call(
        &app,
        Method::POST,
        &format!("/ui/api/history/{first}/rollback"),
        Some(json!({"file": "../etc/passwd"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn unknown_api_routes_are_json_404_behind_auth() {
    let app = app();
    let r = send(
        &app,
        req(Method::GET, "/ui/api/nope", None)
            .body(Body::empty())
            .expect("req"),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = call(&app, Method::GET, "/ui/api/nope", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json()["code"], "not_found");
}

#[tokio::test]
async fn per_project_save_delete_status_and_agent_order() {
    let app = app();
    // Update one project; the others are kept.
    let r = call(
        &app,
        Method::PUT,
        "/ui/api/projects/website",
        Some(json!({
            "project": {"name": "website", "repo": "/Users/me/src/website", "plan": "quick"},
            "message": "faster"
        })),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let p = call(&app, Method::GET, "/ui/api/projects", None)
        .await
        .json();
    let list = p["parsed"]["projects"]
        .as_array()
        .expect("projects")
        .clone();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["name"], "accord");
    assert_eq!(list[1]["plan"], "quick");

    // Add, refuse an invalid one (located problem), refuse a name mismatch.
    let r = call(
        &app,
        Method::PUT,
        "/ui/api/projects/cli",
        Some(json!({"project": {"name": "cli", "repo": "/src/cli"}})),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = call(
        &app,
        Method::PUT,
        "/ui/api/projects/cli",
        Some(json!({"project": {"name": "cli", "repo": "/src/cli", "plan": "nope"}})),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json()["problems"][0]["path"], "projects[2].plan");
    let r = call(
        &app,
        Method::PUT,
        "/ui/api/projects/cli",
        Some(json!({"project": {"name": "other", "repo": "/src/cli"}})),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let r = call(&app, Method::DELETE, "/ui/api/projects/cli", None).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = call(&app, Method::DELETE, "/ui/api/projects/cli", None).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Status: the memory backend reports no problems or outside edits.
    let s = call(&app, Method::GET, "/ui/api/status", None).await;
    assert_eq!(s.status, StatusCode::OK);
    assert!(s.json()["problems"].is_array(), "{}", s.text());
    assert!(s.json()["outside_edits"].is_array(), "{}", s.text());

    // Agent order: the server reports the YAML's order, not sorted.
    let yaml = "version: 1\nname: zz\ndescription: d\nuse_when: u\nacceptance: user\nagents:\n  zed:\n    profile: claude\n  alpha:\n    profile: claude\nphases:\n  - id: write\n    kind: implement\n    agent: zed\n";
    let v = call(
        &app,
        Method::POST,
        "/ui/api/plans/validate",
        Some(json!({"yaml": yaml})),
    )
    .await
    .json();
    assert_eq!(v["agent_order"], json!(["zed", "alpha"]), "{v}");
}

#[tokio::test]
async fn typed_data_in_preview_and_schema() {
    let app = app();
    // The demo plans validate against the demo profiles and skills.
    let r = call(&app, Method::GET, "/ui/api/plans", None).await;
    for p in r.json().as_array().expect("array") {
        assert_eq!(p["valid"], true, "{p}");
    }

    let r = call(&app, Method::GET, "/ui/api/schema", None).await;
    let schema = r.json();
    let builtin = &schema["builtin_outputs"];
    assert_eq!(builtin["kinds"]["implement"]["scope"], "task");
    assert_eq!(
        builtin["kinds"]["implement"]["fields"]["head"]["type"],
        "commit"
    );
    assert_eq!(
        builtin["produces"]["document"]["fields"]["title"]["type"],
        "str"
    );

    let r = call(
        &app,
        Method::POST,
        "/ui/api/plans/preview",
        Some(json!({"name": "docs"})),
    )
    .await;
    let pv = r.json();
    assert_eq!(pv["problems"], json!([]), "{pv}");
    let medium = &pv["resolved"][2];
    let write = &medium["phases"][0];
    let notes = &medium["phases"][1];
    assert_eq!(write["id"], "write");
    assert_eq!(write["outputs"]["scope"], "task");
    assert_eq!(write["outputs"]["declared"]["audience"]["type"], "enum");
    assert_eq!(write["outputs"]["builtin"]["head"]["type"], "commit");
    assert_eq!(write["human"]["approve"], "when");
    assert_eq!(
        notes["inputs"],
        json!(["objective", "write.audience", "write.pages"])
    );
    assert_eq!(notes["talk_to"][0]["phase"], "write");
    assert_eq!(notes["talk_to"][0]["max"], 2);
    let steps: Vec<String> = notes["check"]["no_accord"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .map(|s| {
            format!(
                "{}{}",
                s["step"].as_str().unwrap_or(""),
                s["target"]
                    .as_str()
                    .map(|t| format!(" {t}"))
                    .unwrap_or_default()
            )
        })
        .collect();
    assert_eq!(steps, ["consult write", "consult manager", "ask_human"]);
    // approve_phases names notes, but notes needs no approval: nothing to give.
    assert_eq!(notes["human"]["approve"], "never");
    assert_eq!(notes["human"]["manager_approves"], false);
    assert_eq!(medium["manager"]["enabled"], true);
    assert_eq!(medium["manager"]["max_turns"], 120);
    assert_eq!(medium["manager"]["default_agent"], true);

    // The editor's new modules are served.
    for f in ["fields.js", "comms.js", "manager.js", "flow.js"] {
        let r = call(&app, Method::GET, &format!("/ui/assets/{f}"), None).await;
        assert_eq!(r.status, StatusCode::OK, "{f}");
        assert!(r.header("content-type").starts_with("text/javascript"));
    }
}

#[tokio::test]
async fn tools_require_auth_and_only_expose_known_executable_flags() {
    let app = app();
    let probe = req(Method::POST, "/ui/api/tools/status", None)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, probe).await.status, StatusCode::UNAUTHORIZED);
    let uri = "/ui/api/tools";
    let anon = req(Method::GET, uri, None).body(Body::empty()).unwrap();
    assert_eq!(send(&app, anon).await.status, StatusCode::UNAUTHORIZED);
    let reply = call(&app, Method::GET, uri, None).await;
    assert_eq!(reply.status, StatusCode::OK);
    let flags = reply.json();
    assert_eq!(flags.as_object().unwrap().len(), 3);
    for name in ["claude", "codex", "hermes"] {
        assert!(flags[name].is_boolean());
    }
}
