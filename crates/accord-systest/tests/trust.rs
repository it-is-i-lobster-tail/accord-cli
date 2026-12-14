//! Local repository grants through the CLI and real daemon.

use std::path::Path;
use std::time::Duration;

use accord_systest::{Api, Daemon, FakeEnv, Sandbox, cli, cli_env, wait_until};
use serde_json::{Value, json};

async fn trust(home: &Path, action: &str, repo: &Path) -> Value {
    let result = cli(home, &["trust", action, repo.to_str().expect("repo path")]).await;
    assert_eq!(result.code, 0, "trust {action}: {}", result.stderr);
    result.json()
}

fn start_args(repo: &Path, request_id: &str) -> Value {
    json!({
        "title": "Repository trust test",
        "description": "Check that starting work requires a local grant",
        "repo_path": repo,
        "request_id": request_id,
        "criteria": [{"text": "a criterion"}],
    })
}

async fn reject_untrusted(api: &Api, args: Value) {
    let error = api.err("accord_start_objective", args).await;
    assert_eq!(error.code, "forbidden", "{error}");
    assert!(error.message.contains("accord trust grant"), "{error}");
}

async fn objective_count(api: &Api) -> usize {
    api.ok("accord_list_objectives", Value::Null).await["objectives"]
        .as_array()
        .expect("objectives")
        .len()
}

// Trace2 includes the original argv (including `-C`) and any worktree the
// command discovered. The daemon also uses Git for its own configuration.
fn target_git_calls(trace: &Path, repo: &Path) -> usize {
    let canonical = repo.canonicalize().expect("canonical repo path");
    let paths = [repo.to_str().unwrap(), canonical.to_str().unwrap()];
    std::fs::read_to_string(trace)
        .expect("daemon Git trace")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("Git trace event"))
        .filter(|event| {
            paths.iter().any(|path| {
                event["worktree"] == *path
                    || event["argv"]
                        .as_array()
                        .is_some_and(|args| args.iter().any(|arg| arg == *path))
            })
        })
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explicit_local_grant_gates_objective_creation_before_git() {
    let sb = Sandbox::new();
    let home = sb.home();
    let repo = sb.repo();
    let trace = sb.path("git-trace.jsonl");
    std::fs::File::create(&trace).expect("create Git trace");
    let daemon = Daemon::start_with_env(
        &home,
        &["--no-scheduler"],
        &[("GIT_TRACE2_EVENT", trace.to_str().unwrap())],
    )
    .await;
    let api = daemon.api().await;

    let args = start_args(&repo, "same-request");
    reject_untrusted(&api, args.clone()).await;
    let error = cli_env(
        &home,
        &[("GIT_TRACE2_EVENT", trace.to_str().unwrap())],
        &[
            "objective",
            "create",
            "--title",
            "Untrusted objective",
            "--description",
            "Check the CLI admission path",
            "--repo",
            repo.to_str().unwrap(),
            "--criterion",
            "a criterion",
        ],
    )
    .await;
    assert_ne!(error.code, 0);
    assert!(error.stderr.contains("accord trust grant"), "{error:?}");
    assert_eq!(trust(&home, "status", &repo).await["trusted"], false);
    assert_eq!(objective_count(&api).await, 0);
    assert_eq!(target_git_calls(&trace, &repo), 0);

    let grant = trust(&home, "grant", &repo).await;
    assert_eq!(grant["trusted"], true);
    assert_eq!(grant["repo_path"], json!(repo.canonicalize().unwrap()));
    assert_eq!(trust(&home, "status", &repo).await["trusted"], true);
    let created = api.ok("accord_start_objective", args.clone()).await;
    let calls = target_git_calls(&trace, &repo);
    assert!(calls > 0, "the trace did not observe the target repository");

    let replayed = api.ok("accord_start_objective", args).await;
    assert!(created["objective_id"].is_string(), "{created}");
    assert_eq!(replayed["objective_id"], created["objective_id"]);
    assert_eq!(replayed["receipt"]["replayed"], true, "{replayed}");
    assert_eq!(objective_count(&api).await, 1);
    assert_eq!(target_git_calls(&trace, &repo), calls);

    assert_eq!(trust(&home, "revoke", &repo).await["trusted"], false);
    assert_eq!(trust(&home, "status", &repo).await["trusted"], false);
    let calls = target_git_calls(&trace, &repo);
    reject_untrusted(&api, start_args(&repo, "after-revoke")).await;
    assert_eq!(objective_count(&api).await, 1);
    assert_eq!(target_git_calls(&trace, &repo), calls);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replacing_git_metadata_blocks_new_and_queued_work_at_the_same_path() {
    let sb = Sandbox::new();
    let home = sb.home();
    let repo = sb.repo();
    let replacement = sb.repo();
    let provider = FakeEnv::install(&sb, &home);
    let trace = sb.path("git-trace.jsonl");
    std::fs::File::create(&trace).expect("create Git trace");
    let mut daemon = Daemon::start_with_env(
        &home,
        &["--no-scheduler"],
        &[("GIT_TRACE2_EVENT", trace.to_str().unwrap())],
    )
    .await;
    let api = daemon.api().await;

    assert_eq!(trust(&home, "grant", &repo).await["trusted"], true);
    let (obj, _) = api
        .start_objective(&repo, "before-replacement", &["a criterion"])
        .await;
    let calls = target_git_calls(&trace, &repo);
    std::fs::rename(repo.join(".git"), sb.path("previous.git")).expect("move original metadata");
    std::fs::rename(replacement.join(".git"), repo.join(".git")).expect("install new metadata");

    assert_eq!(trust(&home, "status", &repo).await["trusted"], false);
    reject_untrusted(&api, start_args(&repo, "replacement")).await;
    assert_eq!(objective_count(&api).await, 1);
    assert_eq!(target_git_calls(&trace, &repo), calls);

    assert!(daemon.term(Duration::from_secs(10)).await.is_some());
    daemon.restart(&[]).await;
    let api = daemon.api().await;
    wait_until(
        Duration::from_secs(10),
        "trust to pause queued work",
        || async {
            api.ok("accord_board", json!({"objective_id": obj})).await["state"] == "paused"
        },
    )
    .await;
    let overview = api.ok("accord_board", json!({"objective_id": obj})).await;
    assert!(
        overview["status_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("accord trust grant")),
        "{overview}"
    );
    assert_eq!(api.activity(&obj).await["attempts"], json!([]));
    assert!(provider.runs().is_empty());
    let resume = json!({"objective_id": obj, "action": "resume"});
    let error = api.err("accord_control", resume.clone()).await;
    assert_eq!(error.code, "forbidden", "{error}");
    assert_eq!(target_git_calls(&trace, &repo), calls);

    assert_eq!(trust(&home, "grant", &repo).await["trusted"], true);
    let error = api.err("accord_control", resume).await;
    assert_eq!(error.code, "forbidden", "{error}");
    assert!(error.message.contains("create a new objective"), "{error}");
    assert!(provider.runs().is_empty());

    let created = api
        .ok("accord_start_objective", start_args(&repo, "replacement"))
        .await;
    assert_ne!(created["objective_id"], obj);
    wait_until(
        Duration::from_secs(10),
        "the explicitly authorized provider run",
        || async { !provider.runs().is_empty() },
    )
    .await;
    assert_eq!(api.activity(&obj).await["attempts"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_started_before_revocation_cannot_submit_work() {
    let sb = Sandbox::new();
    let (daemon, provider) = Daemon::start_with_fake(&sb, &[]).await;
    provider.set_control(&json!({"hang_kinds": ["research"]}));
    let repo = sb.repo();
    assert_eq!(trust(&daemon.home, "grant", &repo).await["trusted"], true);
    let api = daemon.api().await;
    let mut args = start_args(&repo, "active-worker");
    args["plan"] = json!("full");
    let created = api.ok("accord_start_objective", args).await;
    let obj = created["objective_id"].as_str().unwrap();
    wait_until(
        Duration::from_secs(10),
        "active research worker",
        || async { provider.hung_pid("research") > 0 },
    )
    .await;
    let token = provider.token_of("research").expect("active worker token");
    let worker = Api::connect(&daemon.url(), token.trim()).await;
    assert_eq!(
        worker.ok("accord_checkin", Value::Null).await["job"]["kind"],
        "research"
    );

    assert_eq!(trust(&daemon.home, "revoke", &repo).await["trusted"], false);
    let error = worker
        .err(
            "accord_submit_brief",
            json!({"summary": "A result after revocation", "body": "Research notes", "sources": []}),
        )
        .await;
    assert_eq!(error.code, "forbidden", "{error}");
    assert!(error.message.contains("accord trust grant"), "{error}");
    assert!(
        api.snapshot(obj).await["records"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["kind"] != "brief")
    );
    assert!(
        api.activity(obj).await["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|job| job["kind"] != "design")
    );
}
