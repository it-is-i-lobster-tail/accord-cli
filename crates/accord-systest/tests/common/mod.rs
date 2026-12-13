//! Shared helpers of the configuration-surface system tests: one tool-call
//! facade over both app transports, and access to the configuration
//! repository with plain `git` (the oracle).
#![allow(dead_code)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use accord_systest::{Api, StdioMcp, git};
use serde_json::{Value, json};

/// The outcome of a tool call: the JSON body, and whether it was an error
/// (then the body is `{code, message, details?}`).
#[derive(Debug, Clone)]
pub struct Out {
    pub is_error: bool,
    pub body: Value,
}

impl Out {
    /// The success body; panics with the error otherwise.
    pub fn ok(&self, what: &str) -> &Value {
        assert!(!self.is_error, "{what} failed: {}", self.body);
        &self.body
    }

    /// The error code; panics on success.
    pub fn code(&self, what: &str) -> String {
        assert!(
            self.is_error,
            "{what} unexpectedly succeeded: {}",
            self.body
        );
        self.body["code"].as_str().unwrap_or_default().to_owned()
    }

    /// `details.problems` of an error, as a list.
    pub fn problems(&self) -> Vec<Value> {
        self.body["details"]["problems"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
}

/// An app: the same calls over the stdio bridge or over HTTP with the bearer.
#[allow(clippy::large_enum_variant)]
pub enum App {
    Stdio(StdioMcp),
    Http(Api),
}

impl App {
    pub fn name(&self) -> &'static str {
        match self {
            App::Stdio(_) => "stdio",
            App::Http(_) => "http",
        }
    }

    pub async fn call(&mut self, tool: &str, args: Value) -> Out {
        match self {
            App::Stdio(s) => {
                let r = s.tool(tool, args).await;
                let body = serde_json::from_str(&r.text).unwrap_or(Value::String(r.text));
                Out {
                    is_error: r.is_error,
                    body,
                }
            }
            App::Http(a) => match a.call(tool, args).await {
                Ok(v) => Out {
                    is_error: false,
                    body: v,
                },
                Err(e) => Out {
                    is_error: true,
                    body: json!({"code": e.code, "message": e.message, "details": e.details}),
                },
            },
        }
    }

    /// `tools/list`, whole definitions.
    pub async fn tools(&mut self) -> Vec<Value> {
        match self {
            App::Stdio(s) => s
                .request("tools/list", json!({}))
                .await
                .expect("tools/list")["tools"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            App::Http(a) => {
                a.0.list_rmcp_tools()
                    .await
                    .expect("tools/list")
                    .into_iter()
                    .map(|t| serde_json::to_value(t).expect("tool json"))
                    .collect()
            }
        }
    }

    /// Names of `prompts/list`.
    pub async fn prompt_names(&mut self) -> Vec<String> {
        match self {
            App::Stdio(s) => s
                .request("prompts/list", json!({}))
                .await
                .expect("prompts/list")["prompts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p["name"].as_str().map(str::to_owned))
                .collect(),
            App::Http(a) => {
                a.0.list_prompts()
                    .await
                    .expect("prompts/list")
                    .into_iter()
                    .map(|p| p.name)
                    .collect()
            }
        }
    }

    /// The text of a prompt.
    pub async fn prompt(&mut self, name: &str, args: Value) -> String {
        match self {
            App::Stdio(s) => {
                let r = s
                    .request("prompts/get", json!({"name": name, "arguments": args}))
                    .await
                    .expect("prompts/get");
                r["messages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| m["content"]["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n")
            }
            App::Http(a) => a.0.get_prompt(name, args).await.expect("prompts/get"),
        }
    }
}

// ------------------------------------------------------------------ repository

/// `<home>/config`.
pub fn cfg(home: &Path) -> PathBuf {
    home.join("config")
}

/// Runs git in the configuration repository and returns trimmed stdout.
pub fn cgit(home: &Path, args: &[&str]) -> String {
    git(&cfg(home), args)
}

pub fn head(home: &Path) -> String {
    cgit(home, &["rev-parse", "HEAD"])
}

pub fn commit_count(home: &Path) -> usize {
    cgit(home, &["rev-list", "--count", "HEAD"])
        .parse()
        .expect("count")
}

/// `git status --porcelain` (empty when the work tree is clean).
pub fn status(home: &Path) -> String {
    cgit(home, &["status", "--porcelain", "--untracked-files=all"])
}

/// Every commit id reachable from any ref, oldest first.
pub fn all_commits(home: &Path) -> Vec<String> {
    cgit(home, &["rev-list", "--reverse", "--all"])
        .lines()
        .map(str::to_owned)
        .collect()
}

pub fn fsck(home: &Path) {
    let out = std::process::Command::new("git")
        .args(["fsck", "--strict", "--no-dangling"])
        .current_dir(cfg(home))
        .envs(accord_systest::git_env())
        .output()
        .expect("git fsck");
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "git fsck: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

pub fn mode(p: &Path) -> u32 {
    std::fs::metadata(p)
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()))
        .permissions()
        .mode()
        & 0o777
}

/// Files that must not exist after any operation: git lock files and the
/// atomic-write temporaries.
pub fn stray_files(home: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![cfg(home)];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            let n = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                // objects and refs hold no temporaries worth listing except
                // tmp_obj_*; walk everything.
                stack.push(p);
            } else if n.ends_with(".lock") && n != "accord.lock"
                || n.ends_with(".accord-tmp")
                || n.starts_with("tmp_obj_")
                || n.starts_with("tmp_pack_")
            {
                out.push(p.display().to_string());
            }
        }
    }
    out
}

// ------------------------------------------------------------------ plan text

/// A valid plan: design and implement checked by a reviewer on another
/// provider, a tester, profile by difficulty.
pub fn docs_plan(name: &str) -> String {
    format!(
        "version: 1
name: {name}
description: Documentation changes, reviewed by a second provider.
use_when: Edits to docs, READMEs and comments that do not change behaviour.
acceptance: evidence
agents:
  writer:
    description: Writes the change.
    instructions: |
      Keep every edit minimal and keep the existing tone.
    profile:
      default: claude
      large: codex
  reviewer:
    profile: [codex, claude]
  tester:
    profile: claude
phases:
  - id: design
    kind: design
    agent: writer
    check:
      agent: reviewer
      independent_provider: true
      max_rounds: 2
      on_no_accord: ask_human
  - id: implement
    kind: implement
    agent: writer
    check:
      agent: reviewer
      independent_provider: true
      max_rounds: 3
      on_no_accord: fail
  - id: verify
    kind: verify
    agent: tester
    max_correction_rounds: 2
"
    )
}

/// A one-phase plan that is valid, distinguishable by `tag`.
pub fn tiny_plan(name: &str, tag: &str) -> String {
    format!(
        "version: 1
name: {name}
description: Tiny plan {tag}.
use_when: Tests only ({tag}).
acceptance: user
agents:
  dev:
    profile: claude
phases:
  - id: implement
    kind: implement
    agent: dev
"
    )
}
