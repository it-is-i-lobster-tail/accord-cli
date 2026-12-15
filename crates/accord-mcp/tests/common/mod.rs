#![allow(dead_code)]

use std::{sync::Arc, time::Duration};

use accord_mcp::{
    AuthError, BoundServer, HttpOptions, ServerMeta, ToolBackend, ToolDef, ToolError, serve_http,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

pub const USER_TOKEN: &str = "tok-user";
pub const REVIEWER_TOKEN: &str = "tok-reviewer";

#[derive(Clone, Debug, PartialEq)]
pub enum Who {
    User,
    Reviewer,
}

impl Who {
    pub fn name(&self) -> &'static str {
        match self {
            Who::User => "user",
            Who::Reviewer => "reviewer",
        }
    }
}

#[derive(Default)]
pub struct Fake {
    pub slow_started: tokio::sync::Notify,
    pub completed: std::sync::Mutex<Vec<String>>,
}

fn obj() -> Value {
    json!({"type": "object", "properties": {}})
}

#[async_trait]
impl ToolBackend for Fake {
    type Identity = Who;

    async fn authenticate(&self, bearer: Option<&str>) -> Result<Who, AuthError> {
        match bearer {
            None => Err(AuthError::missing()),
            Some(USER_TOKEN) => Ok(Who::User),
            Some(REVIEWER_TOKEN) => Ok(Who::Reviewer),
            Some(_) => Err(AuthError::invalid()),
        }
    }

    fn tools(&self, who: &Who) -> Vec<ToolDef> {
        let whoami = ToolDef::new("whoami", "Return the caller identity.", obj())
            .with_title("Who am I")
            .read_only();
        match who {
            Who::User => vec![
                ToolDef::new(
                    "echo",
                    "Echo the arguments.",
                    json!({"type":"object","properties":{"x":{"type":"integer"}},"required":["x"]}),
                )
                .read_only(),
                ToolDef::new("fail", "Always fails.", obj()).destructive(),
                ToolDef::new("scalar", "Returns a bare number.", obj()).idempotent(),
                ToolDef::new("slow", "Sleeps then returns.", obj()),
                whoami,
            ],
            Who::Reviewer => vec![whoami, ToolDef::new("review_only", "Reviewer tool.", obj())],
        }
    }

    async fn call(&self, who: &Who, tool: &str, args: Value) -> Result<Value, ToolError> {
        match tool {
            "echo" => Ok(json!({ "echo": args })),
            "fail" => {
                Err(ToolError::new("conflict", "record changed").with_details(json!({"rev": 3})))
            }
            "scalar" => Ok(json!(42)),
            "slow" => {
                self.slow_started.notify_one();
                tokio::time::sleep(Duration::from_millis(400)).await;
                if let Ok(mut c) = self.completed.lock() {
                    c.push("slow".into());
                }
                Ok(json!({"done": true}))
            }
            "whoami" => {
                let delay = args.get("delay_ms").and_then(Value::as_u64).unwrap_or(0);
                tokio::time::sleep(Duration::from_millis(delay)).await;
                Ok(json!({ "who": who.name() }))
            }
            "review_only" => Ok(json!({"ok": true})),
            other => Err(ToolError::new("not_found", format!("no tool {other}"))),
        }
    }

    fn server_info(&self) -> ServerMeta {
        ServerMeta {
            name: "accord".into(),
            version: "0.0.0-test".into(),
            title: Some("Accord".into()),
            instructions: Some("Test instructions.".into()),
        }
    }
}

pub async fn start() -> (Arc<Fake>, BoundServer, CancellationToken) {
    start_with(HttpOptions::default()).await
}

pub async fn start_with(opts: HttpOptions) -> (Arc<Fake>, BoundServer, CancellationToken) {
    let fake = Arc::new(Fake::default());
    let ct = CancellationToken::new();
    let bound = serve_http(fake.clone(), opts, ct.clone())
        .await
        .expect("serve_http");
    (fake, bound, ct)
}

pub fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("reqwest client")
}

pub const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"raw","version":"1"}}}"#;

/// POST a JSON-RPC body; returns (status, body).
pub async fn post(
    url: &str,
    body: &str,
    token: Option<&str>,
    extra: &[(&str, &str)],
) -> (u16, String) {
    let mut req = http()
        .post(url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .body(body.to_owned());
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    for (k, v) in extra {
        req = req.header(*k, *v);
    }
    let resp = req.send().await.expect("send");
    let status = resp.status().as_u16();
    (status, resp.text().await.expect("body"))
}
