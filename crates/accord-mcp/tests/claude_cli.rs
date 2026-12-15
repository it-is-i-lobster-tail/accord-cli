//! Handshake check against the real Claude Code CLI, without any model call:
//! `claude mcp add-json` + `claude mcp get` / `claude mcp list` health-check
//! an HTTP server (initialize). Runs only when `claude` is on PATH and
//! ACCORD_TEST_CLAUDE_CLI=1; uses a throwaway HOME / CLAUDE_CONFIG_DIR.

mod common;

use std::{
    process::Command,
    sync::{Arc, Mutex},
};

use accord_mcp::{AuthError, HttpOptions, ServerMeta, ToolBackend, ToolDef, ToolError, serve_http};
use async_trait::async_trait;
use common::{Fake, USER_TOKEN, Who};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct Recording {
    inner: Fake,
    log: Mutex<Vec<String>>,
}

impl Recording {
    fn push(&self, s: String) {
        if let Ok(mut l) = self.log.lock() {
            l.push(s);
        }
    }
}

#[async_trait]
impl ToolBackend for Recording {
    type Identity = Who;
    async fn authenticate(&self, bearer: Option<&str>) -> Result<Who, AuthError> {
        let r = self.inner.authenticate(bearer).await;
        self.push(format!("authenticate ok={}", r.is_ok()));
        r
    }
    fn tools(&self, who: &Who) -> Vec<ToolDef> {
        self.push("tools".into());
        self.inner.tools(who)
    }
    async fn call(&self, who: &Who, tool: &str, args: Value) -> Result<Value, ToolError> {
        self.push(format!("call {tool}"));
        self.inner.call(who, tool, args).await
    }
    fn server_info(&self) -> ServerMeta {
        self.inner.server_info()
    }
}

fn claude(home: &std::path::Path, args: &[&str]) -> (bool, String) {
    let out = Command::new("claude")
        .args(args)
        .env("HOME", home)
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .current_dir(home)
        .output()
        .expect("run claude");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

#[tokio::test]
async fn claude_cli_handshake() {
    if std::env::var("ACCORD_TEST_CLAUDE_CLI").as_deref() != Ok("1") {
        eprintln!("skipped: set ACCORD_TEST_CLAUDE_CLI=1");
        return;
    }
    let backend = Arc::new(Recording {
        inner: Fake::default(),
        log: Mutex::new(Vec::new()),
    });
    let ct = CancellationToken::new();
    let srv = serve_http(backend.clone(), HttpOptions::default(), ct.clone())
        .await
        .unwrap();
    let home = std::env::temp_dir().join(format!("accord-claude-cli-{}", std::process::id()));
    std::fs::create_dir_all(home.join(".claude")).unwrap();

    for (name, token) in [("accord", USER_TOKEN), ("accordbad", "wrong")] {
        let entry = json!({
            "type": "http",
            "url": srv.url,
            "headers": { "Authorization": format!("Bearer {token}") }
        })
        .to_string();
        let home2 = home.clone();
        let (ok, out) = tokio::task::spawn_blocking(move || {
            claude(&home2, &["mcp", "add-json", "-s", "user", name, &entry])
        })
        .await
        .unwrap();
        eprintln!("add-json {name}: ok={ok}\n{out}");
        assert!(ok);
    }
    let mut outputs = Vec::new();
    for args in [
        vec!["mcp", "get", "accord"],
        vec!["mcp", "get", "accordbad"],
        vec!["mcp", "list"],
    ] {
        let home2 = home.clone();
        let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let (ok, out) = tokio::task::spawn_blocking(move || {
            let a: Vec<&str> = a.iter().map(String::as_str).collect();
            claude(&home2, &a)
        })
        .await
        .unwrap();
        eprintln!("claude {}: ok={ok}\n{out}", args.join(" "));
        outputs.push(out);
    }
    assert!(outputs[0].contains("Connected"), "{}", outputs[0]);
    assert!(outputs[1].contains("401"), "{}", outputs[1]);
    eprintln!("backend saw: {:?}", backend.log.lock().unwrap());
    ct.cancel();
    let _ = std::fs::remove_dir_all(&home);
}
