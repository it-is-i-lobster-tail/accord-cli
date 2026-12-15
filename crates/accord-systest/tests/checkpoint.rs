//! Offline checkpoints through the installed CLI and a fresh daemon.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use accord_systest::{Daemon, FakeEnv, Sandbox, cli, git, http, wait_until};
use serde_json::{Value, json};

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).expect("checkpoint directory") {
        let entry = entry.expect("checkpoint entry");
        let kind = entry.file_type().expect("entry type");
        if kind.is_dir() {
            found.extend(files(&entry.path()));
        } else if kind.is_file() {
            found.push(entry.path());
        }
    }
    found
}

fn checkpoint_database(entries: &[PathBuf]) -> &Path {
    entries
        .iter()
        .find(|path| {
            let mut header = [0u8; 16];
            std::fs::File::open(path)
                .and_then(|mut f| f.read_exact(&mut header))
                .is_ok()
                && &header == b"SQLite format 3\0"
        })
        .expect("checkpoint SQLite database")
}

async fn grant(home: &Path, repo: &Path) {
    let r = cli(home, &["trust", "grant", repo.to_str().unwrap()]).await;
    assert_eq!(r.code, 0, "grant: {}", r.stderr);
    assert_eq!(r.json()["trusted"], true);
}

fn independent_checkout(sb: &Sandbox, original: &Path, name: &str) -> PathBuf {
    let target = sb.path(name);
    git(
        original.parent().unwrap(),
        &[
            "clone",
            "--quiet",
            "--no-local",
            original.to_str().unwrap(),
            target.to_str().unwrap(),
        ],
    );
    target.canonicalize().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checkpoint_round_trip_maps_the_repo_replays_the_receipt_and_rejects_corruption() {
    let sb = Sandbox::new();
    let source_home = sb.home();
    let source_worker = FakeEnv::install(&sb, &source_home);
    let cfg_path = source_home.join("config.json");
    let mut cfg: Value = serde_json::from_slice(&std::fs::read(&cfg_path).unwrap()).unwrap();
    cfg["providers"]["claude"]["args"] = json!(["test-provider-argument"]);
    cfg["providers"]["claude"]["env"]["CHECKPOINT_TEST"] = json!("test-provider-environment");
    cfg["profiles"]["claude"] = json!({"provider": "claude", "args": ["test-profile-argument"]});
    cfg["verification_envs"]["default"] = json!({
        "setup": ["test-local-setup-command"],
        "env": {"CHECKPOINT_TEST": "test-verification-environment"}
    });
    std::fs::write(&cfg_path, serde_json::to_vec(&cfg).unwrap()).unwrap();
    let mut source = Daemon::start(&source_home, &["--no-scheduler"]).await;
    let original = sb.repo().canonicalize().unwrap();
    let mapped = independent_checkout(&sb, &original, "fresh checkout");
    grant(&source.home, &original).await;
    let original_token = source.token();
    std::fs::write(
        source.home.join("local-secrets.txt"),
        "outside the checkpoint",
    )
    .unwrap();
    std::fs::write(
        original.join("outside-checkpoint.txt"),
        "private checkout contents",
    )
    .unwrap();

    let args = json!({
        "title": "Replay from a verified checkpoint",
        "description": "Save one request with no worker running",
        "repo_path": original,
        "criteria": [{"text": "one criterion"}],
        "request_id": "checkpoint-request",
        "plan": "quick",
    });
    let api = source.api().await;
    let created = api.ok("accord_start_objective", args.clone()).await;
    let objective = created["objective_id"].as_str().unwrap();
    let artifact = api
        .ok(
            "accord_put_artifact",
            json!({"name": "note.txt", "content": "Keep this note."}),
        )
        .await;
    let evidence = json!({"sha256": artifact["sha256"], "raw": true});
    let original_artifact = api.ok("accord_evidence", evidence.clone()).await;
    assert!(source_worker.runs().is_empty());

    let archive = sb.path("verified checkpoint");
    let archive_path = archive.to_str().unwrap();
    let create = ["checkpoint", "create", archive_path];
    let live = cli(&source.home, &create).await;
    assert_ne!(live.code, 0, "a running daemon was checkpointed: {live:?}");
    assert!(!archive.exists());
    assert!(source.term(Duration::from_secs(10)).await.is_some());
    let cold = cli(&source.home, &create).await;
    assert_eq!(cold.code, 0, "checkpoint create: {}", cold.stderr);
    let inspect = ["checkpoint", "inspect", archive_path];
    let inspected = cli(&sb.home(), &inspect).await;
    assert_eq!(
        inspected.code, 0,
        "checkpoint inspect: {}",
        inspected.stderr
    );
    let entries = files(&archive);
    let portable = std::fs::read_to_string(archive.join("config.json")).unwrap();
    for private_setting in [
        "test-provider-argument",
        "test-provider-environment",
        "test-profile-argument",
        "test-local-setup-command",
        "test-verification-environment",
        "ACCORD_FAKE_CONTROL",
    ] {
        assert!(
            !portable.contains(private_setting),
            "checkpoint exported {private_setting}"
        );
    }
    for forbidden in [
        "user.token",
        "endpoint.json",
        "trust",
        "local-secrets.txt",
        "outside-checkpoint.txt",
    ] {
        assert!(
            entries.iter().all(|entry| entry
                .strip_prefix(&archive)
                .unwrap()
                .components()
                .all(|c| c.as_os_str() != forbidden)),
            "private file exported: {forbidden}"
        );
    }

    let restored_home = sb.home();
    grant(&restored_home, &mapped).await;
    let project = format!("{}={}", original.display(), mapped.display());
    let restore = ["checkpoint", "restore", archive_path, "--project", &project];

    // Simulate a published directory that lost its completion seal.
    let seal = archive.join(".checkpoint-complete");
    let saved_seal = sb.path("completion seal");
    std::fs::rename(&seal, &saved_seal).expect("remove completion seal");
    let incomplete = cli(&sb.home(), &inspect).await;
    assert_ne!(incomplete.code, 0, "an unfinished archive passed inspect");
    let incomplete = cli(&restored_home, &restore).await;
    assert_ne!(incomplete.code, 0, "an unfinished archive was restored");
    assert!(!restored_home.join("accord.sqlite3").exists());
    assert!(!restored_home.join("config").exists());
    std::fs::rename(&saved_seal, &seal).expect("restore completion seal");

    let r = cli(&restored_home, &restore).await;
    assert_eq!(r.code, 0, "checkpoint restore: {}", r.stderr);
    let old_trust = cli(
        &restored_home,
        &["trust", "status", original.to_str().unwrap()],
    )
    .await;
    assert_eq!(old_trust.code, 0, "{}", old_trust.stderr);
    assert_eq!(old_trust.json()["trusted"], false);
    assert!(!restored_home.join("local-secrets.txt").exists());
    assert!(!mapped.join("outside-checkpoint.txt").exists());
    assert_eq!(
        std::fs::read_to_string(original.join("outside-checkpoint.txt")).unwrap(),
        "private checkout contents"
    );

    let mut restored = Daemon::start(&restored_home, &["--no-scheduler"]).await;
    assert!(
        restored.token() != original_token,
        "restore reused the original token"
    );
    let denied = http::rpc(
        &restored.addr(),
        Some(&original_token),
        "tools/list",
        json!({}),
        &[],
    )
    .await;
    assert_eq!(denied.status, 401);
    let api = restored.api().await;
    let replay = api.ok("accord_start_objective", args).await;
    assert_eq!(replay["objective_id"], objective);
    assert_eq!(replay["receipt"]["replayed"], true, "{replay}");
    let list = api.ok("accord_list_objectives", Value::Null).await;
    assert_eq!(list["objectives"].as_array().unwrap().len(), 1);
    assert_eq!(
        api.record(objective, false).await["record"]["data"]["repo_path"],
        json!(mapped)
    );
    assert_eq!(api.activity(objective).await["attempts"], json!([]));
    assert_eq!(
        api.ok("accord_evidence", evidence).await["content_base64"],
        original_artifact["content_base64"]
    );
    assert!(restored.term(Duration::from_secs(10)).await.is_some());

    // Appending bytes does not destroy the SQLite header. Restore must still
    // detect the modified checkpoint before publishing any destination state.
    std::fs::OpenOptions::new()
        .append(true)
        .open(checkpoint_database(&entries))
        .and_then(|mut f| f.write_all(b"extra bytes after the recorded database"))
        .expect("alter stored database");
    let bad_home = sb.home();
    grant(&bad_home, &mapped).await;
    let check = cli(&sb.home(), &inspect).await;
    assert_ne!(
        check.code, 0,
        "corrupt checkpoint passed inspect: {check:?}"
    );
    let rejected = cli(&bad_home, &restore).await;
    assert_ne!(
        rejected.code, 0,
        "corrupt checkpoint was restored: {rejected:?}"
    );
    for name in ["accord.sqlite3", "user.token", "config", "worktrees"] {
        assert!(
            !bad_home.join(name).exists(),
            "corrupt restore published {name}"
        );
    }
    assert!(source_worker.runs().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checkpoint_restores_a_parked_tasks_commits_index_and_approved_untracked_file() {
    let sb = Sandbox::new();
    let (mut source, worker) = Daemon::start_with_fake(&sb, &[]).await;
    worker.set_control(&json!({"dump_token": true, "questions": {"implement": [{
        "title": "Which variant should the task use?",
        "context": "The work remains in the task checkout.",
        "recommendation": "Use the default",
        "blocks": "result"
    }]}}));
    let original = sb.repo().canonicalize().unwrap();
    let mapped = independent_checkout(&sb, &original, "fresh task checkout");
    grant(&source.home, &original).await;
    let api = source.api().await;
    let started = api
        .ok(
            "accord_start_objective",
            json!({
                "title": "Checkpoint an unfinished task",
                "description": "Preserve the checked-out work while it awaits an answer",
                "repo_path": original,
                "plan": "quick",
                "request_id": "checkpoint-parked",
                "criteria": [{"text": "implement the variant"}],
            }),
        )
        .await;
    let objective = started["objective_id"].as_str().unwrap();
    wait_until(
        Duration::from_secs(20),
        "implementer parked with no active attempt",
        || async {
            let activity = api.activity(objective).await;
            activity["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|job| job["kind"] == "implement" && job["state"] == "waiting")
                && activity["attempts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|attempt| attempt["state"] != "running" && attempt["state"] != "uncertain")
        },
    )
    .await;
    let runs = worker.runs_of("implement");
    assert_eq!(runs.len(), 1);
    let original_token = source.token();
    let original_worker_token = worker
        .token_of("implement")
        .expect("pre-restore worker token");
    let parked_job = runs[0]["job"].as_str().unwrap();
    let task = PathBuf::from(runs[0]["work_dir"].as_str().unwrap())
        .canonicalize()
        .unwrap();
    assert!(source.term(Duration::from_secs(10)).await.is_some());

    std::fs::write(
        task.join("committed work.txt"),
        "only on the Accord task branch\n",
    )
    .unwrap();
    git(&task, &["add", "--all"]);
    git(&task, &["commit", "--quiet", "-m", "local task work"]);
    let tip = git(&task, &["rev-parse", "HEAD"]);
    std::fs::write(task.join("README.md"), "staged text\n").unwrap();
    git(&task, &["add", "--", "README.md"]);
    std::fs::write(task.join("README.md"), "working text\n").unwrap();
    let binary = [0, 0x80, 0xff, b'\n'];
    let included = task.join("task data.bin");
    std::fs::write(&included, binary).unwrap();

    let archive = sb.path("parked task checkpoint");
    let archive_path = archive.to_str().unwrap();
    let rejected = cli(&source.home, &["checkpoint", "create", archive_path]).await;
    assert_ne!(rejected.code, 0, "captured unapproved untracked data");
    assert!(rejected.stderr.contains("task data.bin"), "{rejected:?}");
    let made = cli(
        &source.home,
        &[
            "checkpoint",
            "create",
            archive_path,
            "--include",
            included.to_str().unwrap(),
        ],
    )
    .await;
    assert_eq!(made.code, 0, "checkpoint create: {}", made.stderr);
    assert_eq!(git(&task, &["rev-parse", "HEAD"]), tip);
    assert_eq!(git(&task, &["show", ":README.md"]), "staged text");
    assert_eq!(
        std::fs::read_to_string(task.join("README.md")).unwrap(),
        "working text\n"
    );

    let home = sb.home();
    grant(&home, &mapped).await;
    let project = format!("{}={}", original.display(), mapped.display());
    let restored = cli(
        &home,
        &["checkpoint", "restore", archive_path, "--project", &project],
    )
    .await;
    assert_eq!(restored.code, 0, "checkpoint restore: {}", restored.stderr);
    let checkout = home
        .join("worktrees")
        .join(objective)
        .join(task.file_name().unwrap());
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), tip);
    assert_eq!(git(&checkout, &["show", ":README.md"]), "staged text");
    assert_eq!(
        std::fs::read_to_string(checkout.join("README.md")).unwrap(),
        "working text\n"
    );
    assert_eq!(
        std::fs::read(checkout.join("task data.bin")).unwrap(),
        binary
    );
    assert!(checkout.join("committed work.txt").exists());
    assert_eq!(git(&mapped, &["status", "--porcelain"]), "");

    // Access is local to the new home, and provider credentials are configured
    // again before the owner explicitly lets the restored objective run.
    let resumed_worker = FakeEnv::install(&sb, &home);
    resumed_worker.set_control(&json!({"dump_token": true}));
    let daemon = Daemon::start(&home, &[]).await;
    assert!(
        daemon.token() != original_token,
        "restore reused the original user token"
    );
    assert_eq!(
        http::rpc(
            &daemon.addr(),
            Some(original_token.trim()),
            "tools/list",
            json!({}),
            &[]
        )
        .await
        .status,
        401
    );
    assert_eq!(
        http::rpc(
            &daemon.addr(),
            Some(original_worker_token.trim()),
            "tools/list",
            json!({}),
            &[]
        )
        .await
        .status,
        401
    );
    let api = daemon.api().await;
    let overview = api
        .ok("accord_board", json!({"objective_id": objective}))
        .await;
    assert_eq!(overview["state"], "paused", "{overview}");
    assert_eq!(worker.runs_of("implement").len(), 1);
    assert!(resumed_worker.runs().is_empty());
    let ticket = overview["open_questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["title"] == "Which variant should the task use?")
        .expect("the original implementer question");
    let resume =
        json!({"objective_id": objective, "action": "resume", "request_id": "resume-recovered"});
    let answer = json!({"question_id": ticket["id"], "text": "Use the default", "request_id": "answer-recovered"});
    for (tool, args) in [
        ("accord_control", resume),
        ("accord_answer_question", answer),
    ] {
        api.ok(tool, args.clone()).await;
        let replayed = api.ok(tool, args).await;
        assert_eq!(replayed["receipt"]["replayed"], true, "{replayed}");
    }

    wait_until(
        Duration::from_secs(20),
        "the recovered task to reach acceptance",
        || async {
            let activity = api.activity(objective).await;
            assert!(
                !activity["jobs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|job| job["state"] == "failed"),
                "{activity}"
            );
            api.ok("accord_board", json!({"objective_id": objective}))
                .await["phase"]
                == "acceptance"
        },
    )
    .await;
    let overview = api
        .ok("accord_board", json!({"objective_id": objective}))
        .await;
    let acceptance = overview["open_questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["escalation"] == "acceptance")
        .expect("user acceptance question");
    api.ok("accord_answer_question", json!({"question_id": acceptance["id"], "option_key": "accept", "request_id": "accept-recovered"})).await;
    api.wait_completed(objective, Duration::from_secs(10)).await;

    let resumed = resumed_worker.runs_of("implement");
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0]["job"], parked_job);
    assert_ne!(resumed[0]["session"], runs[0]["session"]);
    assert_eq!(
        PathBuf::from(resumed[0]["work_dir"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        checkout.canonicalize().unwrap()
    );
    assert!(resumed_worker.token_of("implement").unwrap() != original_worker_token);
    assert_eq!(worker.runs_of("implement").len(), 1);
    let activity = api.activity(objective).await;
    let jobs = activity["jobs"].as_array().unwrap();
    assert_eq!(
        jobs.iter().filter(|job| job["kind"] == "implement").count(),
        1
    );
    assert_eq!(
        jobs.iter().find(|job| job["id"] == parked_job).unwrap()["state"],
        "succeeded"
    );
    assert_eq!(
        activity["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|attempt| attempt["job_id"] == parked_job)
            .count(),
        2
    );
    git(&checkout, &["merge-base", "--is-ancestor", &tip, "HEAD"]);
    assert_eq!(
        std::fs::read(checkout.join("task data.bin")).unwrap(),
        binary
    );
    assert_eq!(git(&mapped, &["status", "--porcelain"]), "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checkpoint_requires_resolution_of_an_interrupted_attempt() {
    let sb = Sandbox::new();
    let (mut source, worker) = Daemon::start_with_fake(&sb, &[]).await;
    worker.set_control(&json!({"hang_kinds": ["implement"]}));
    let repo = sb.repo().canonicalize().unwrap();
    grant(&source.home, &repo).await;
    let api = source.api().await;
    let started = api
        .ok(
            "accord_start_objective",
            json!({
                "title": "Checkpoint with interrupted work",
                "description": "The attempt must first be reconciled",
                "repo_path": repo,
                "plan": "quick",
                "criteria": [{"text": "one criterion"}],
            }),
        )
        .await;
    let objective = started["objective_id"].as_str().unwrap();
    wait_until(Duration::from_secs(15), "worker in flight", || async {
        worker.hung_pid("implement") > 0
    })
    .await;
    assert!(api.running_attempt(objective, "implement").await.is_some());
    assert!(source.term(Duration::from_secs(20)).await.is_some());

    let archive = sb.path("interrupted checkpoint");
    let result = cli(
        &source.home,
        &["checkpoint", "create", archive.to_str().unwrap()],
    )
    .await;
    assert_ne!(result.code, 0, "an unresolved attempt was captured");
    assert!(
        result
            .stderr
            .contains("resolve running or uncertain attempts"),
        "{result:?}"
    );
    assert!(!archive.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checkpoint_preserves_dirty_integration_and_rejects_a_missing_owned_worktree() {
    let sb = Sandbox::new();
    let (mut source, worker) = Daemon::start_with_fake(&sb, &[]).await;
    worker.set_control(&json!({"questions": {"verify": [{
        "title": "Which verification environment should I use?",
        "context": "Keep the integration checkout while the result is pending.",
        "recommendation": "Use the default",
        "blocks": "result"
    }]}}));
    let original = sb.repo().canonicalize().unwrap();
    let mapped = independent_checkout(&sb, &original, "fresh integration checkout");
    grant(&source.home, &original).await;
    let api = source.api().await;
    let started = api
        .ok(
            "accord_start_objective",
            json!({
                "title": "Checkpoint an unfinished integration",
                "description": "Preserve the candidate's integration checkout",
                "repo_path": original,
                "plan": "full",
                "criteria": [{"text": "one criterion"}],
            }),
        )
        .await;
    let objective = started["objective_id"].as_str().unwrap();
    wait_until(
        Duration::from_secs(30),
        "verifier parked on integrated code",
        || async {
            let activity = api.activity(objective).await;
            activity["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|job| job["kind"] == "verify" && job["state"] == "waiting")
                && activity["attempts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|attempt| attempt["state"] != "running" && attempt["state"] != "uncertain")
        },
    )
    .await;
    let task_runs = worker.runs_of("implement");
    assert_eq!(task_runs.len(), 1);
    let task = PathBuf::from(task_runs[0]["work_dir"].as_str().unwrap());
    let integration = source
        .home
        .join("worktrees")
        .join(objective)
        .join("integration");
    let branch = git(&integration, &["branch", "--show-current"]);
    let tip = git(&integration, &["rev-parse", "HEAD"]);
    assert!(source.term(Duration::from_secs(10)).await.is_some());

    for (kind, checkout) in [("task", &task), ("integration", &integration)] {
        let moved = sb.path(&format!("missing {kind} checkout"));
        let dest = sb.path(&format!("checkpoint without {kind}"));
        std::fs::rename(checkout, &moved).expect("temporarily remove the owned checkout");
        let result = cli(
            &source.home,
            &["checkpoint", "create", dest.to_str().unwrap()],
        )
        .await;
        std::fs::rename(&moved, checkout).expect("put original checkout back");
        assert_ne!(
            result.code, 0,
            "checkpoint silently omitted the missing {kind} worktree: {result:?}"
        );
        assert!(!dest.exists());
    }

    std::fs::write(integration.join("README.md"), "integration stage\n").unwrap();
    git(&integration, &["add", "--", "README.md"]);
    std::fs::write(integration.join("README.md"), "integration draft\n").unwrap();
    let binary = [0xff, 0, 0x80, 5];
    let included = integration
        .canonicalize()
        .unwrap()
        .join("integration data.bin");
    std::fs::write(&included, binary).unwrap();
    let archive = sb.path("dirty integration checkpoint");
    let archive_path = archive.to_str().unwrap();
    let result = cli(
        &source.home,
        &[
            "checkpoint",
            "create",
            archive_path,
            "--include",
            included.to_str().unwrap(),
        ],
    )
    .await;
    assert_eq!(result.code, 0, "checkpoint create: {}", result.stderr);

    let conflict = independent_checkout(&sb, &original, "checkout with a conflicting branch");
    let conflicting_tip = git(&conflict, &["rev-parse", "HEAD"]);
    git(&conflict, &["branch", &branch, &conflicting_tip]);
    let conflict_home = sb.home();
    grant(&conflict_home, &conflict).await;
    let mapping = format!("{}={}", original.display(), conflict.display());
    let result = cli(
        &conflict_home,
        &["checkpoint", "restore", archive_path, "--project", &mapping],
    )
    .await;
    assert_ne!(
        result.code, 0,
        "restore accepted an existing conflicting branch"
    );
    assert_eq!(git(&conflict, &["rev-parse", &branch]), conflicting_tip);
    assert!(!conflict_home.join("accord.sqlite3").exists());
    assert!(!conflict_home.join("config").exists());

    let home = sb.home();
    grant(&home, &mapped).await;
    let mapping = format!("{}={}", original.display(), mapped.display());
    let result = cli(
        &home,
        &["checkpoint", "restore", archive_path, "--project", &mapping],
    )
    .await;
    assert_eq!(result.code, 0, "checkpoint restore: {}", result.stderr);
    let checkout = home.join("worktrees").join(objective).join("integration");
    assert_eq!(git(&checkout, &["branch", "--show-current"]), branch);
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), tip);
    assert_eq!(
        std::fs::read_to_string(checkout.with_extension("restored")).unwrap(),
        tip
    );
    assert_eq!(git(&checkout, &["show", ":README.md"]), "integration stage");
    assert_eq!(
        std::fs::read_to_string(checkout.join("README.md")).unwrap(),
        "integration draft\n"
    );
    assert_eq!(
        std::fs::read(checkout.join("integration data.bin")).unwrap(),
        binary
    );
    assert_eq!(git(&mapped, &["status", "--porcelain"]), "");
    assert_eq!(git(&integration, &["rev-parse", "HEAD"]), tip);
    assert_eq!(std::fs::read(included).unwrap(), binary);
}
