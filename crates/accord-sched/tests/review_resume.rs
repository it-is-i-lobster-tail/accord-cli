#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use accord_core::{AttemptState, Identity, JobKind};
use accord_provider::{ProviderSpec, new_provider};
use common::*;

async fn run_case(resume_output: &str, fresh_expected: bool) {
    let fx = Fx::new();
    let binary = fx.dir.path().join("review-claude");
    std::fs::write(
        &binary,
        format!(
            r#"#!/bin/sh
for arg in "$@"; do
    if [ "$arg" = "--resume" ]; then
        {resume_output}
        exit 1
    fi
done
echo fresh-invocation
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let provider = new_provider(
        "review-claude",
        &ProviderSpec {
            kind: "claude".into(),
            binary: binary.display().to_string(),
            args: Vec::new(),
            env: std::collections::BTreeMap::new(),
        },
    )
    .unwrap();
    let n = Arc::new(AtomicUsize::new(0));
    fx.set_all(behave(move |ctx| {
        let n = n.clone();
        let provider = provider.clone();
        async move {
            if n.fetch_add(1, Ordering::Relaxed) == 0 {
                return Ok(ctx.ok());
            }
            let result = provider.run(ctx.inv.clone(), ctx.cancel.clone()).await;
            if result.is_ok() {
                ctx.play().await.unwrap();
            }
            result
        }
    }));
    let obj = fx.create(None);
    let job = fx
        .jobs_of(&obj, JobKind::Research)
        .into_iter()
        .next()
        .unwrap();
    fx.tick().await;
    fx.step_until("second attempt", |fx| fx.attempts(&job.id).len() == 2)
        .await;
    let attempts = fx.attempts(&job.id);
    let attempt = &attempts[1];
    let log = fx
        .eng
        .get_artifact(&Identity::User, &attempt.log.as_ref().unwrap().sha256)
        .unwrap();
    let log = String::from_utf8(log).unwrap();
    assert!(log.contains("resume-invocation"), "{log}");
    assert_eq!(log.contains("fresh-invocation"), fresh_expected, "{log}");
    assert_eq!(
        fx.calls_of(JobKind::Research).len(),
        if fresh_expected { 3 } else { 2 }
    );
    assert_eq!(attempt.state == AttemptState::Succeeded, fresh_expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn recognized_stderr_failure_retains_both_real_provider_logs() {
    run_case(
        "echo 'resume-invocation' >&2; echo 'No conversation found with session ID' >&2",
        true,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ordinary_failure_does_not_fall_back() {
    run_case("echo 'resume-invocation: network unavailable' >&2", false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn structured_claude_session_error_falls_back() {
    run_case(r#"echo resume-invocation >&2
echo '{"type":"result","subtype":"error_during_execution","is_error":true,"result":"No conversation found with session ID"}'"#, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ordinary_worker_error_with_session_phrase_does_not_fall_back() {
    run_case(
        "echo 'resume-invocation: MCP tool Playwright failed: no such session' >&2",
        false,
    )
    .await;
}
