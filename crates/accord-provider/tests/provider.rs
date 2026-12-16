//! Adapter tests against a fake CLI (a shell script) that records argv,
//! stdin, env, cwd and the MCP config it was given, then prints canned
//! output. No real model calls.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use accord_provider::{
    Access, CancellationToken, Invocation, McpEndpoint, Provider, ProviderError, ProviderSpec,
    new_provider,
};
use tempfile::TempDir;

const TOKEN: &str = "tok-ATTEMPT-0123456789abcdef";

const FAKE: &str = r#"#!/bin/sh
rec="$ACCORD_FAKE_RECORD"
mkdir -p "$rec"
: > "$rec/args"
for a in "$@"; do printf '%s\0' "$a" >> "$rec/args"; done
cat > "$rec/stdin"
env -0 > "$rec/env"
pwd -P > "$rec/dir"
prev=""
lastmsg=""
for a in "$@"; do
  if [ "$prev" = "--append-system-prompt-file" ]; then
    cp "$a" "$rec/system.txt"
    (stat -c %a "$a" 2>/dev/null || stat -f %Lp "$a") > "$rec/system.mode"
  fi
  if [ "$prev" = "--mcp-config" ]; then
    cp "$a" "$rec/mcp.json"
    printf '%s' "$a" > "$rec/mcp.path"
    (stat -c %a "$a" 2>/dev/null || stat -f %Lp "$a") > "$rec/mcp.mode"
    (stat -c %a "$(dirname "$a")" 2>/dev/null || stat -f %Lp "$(dirname "$a")") > "$rec/mcp.dirmode"
    if [ -n "$ACCORD_FAKE_LEAK" ]; then cat "$a"; echo; cat "$a" >&2; fi
  fi
  if [ "$prev" = "-o" ]; then lastmsg="$a"; fi
  prev="$a"
done
if [ -n "$ACCORD_FAKE_LEAK" ]; then echo "token=$ACCORD_MCP_TOKEN"; echo "token=$ACCORD_MCP_TOKEN" >&2; fi
if [ -n "$ACCORD_FAKE_LASTMSG" ] && [ -n "$lastmsg" ]; then printf '%s' "$ACCORD_FAKE_LASTMSG" > "$lastmsg"; fi
if [ -n "$ACCORD_FAKE_STDERR" ]; then printf '%s\n' "$ACCORD_FAKE_STDERR" >&2; fi
if [ -n "$ACCORD_FAKE_OUT" ]; then cat "$ACCORD_FAKE_OUT"; fi
exit "${ACCORD_FAKE_EXIT:-0}"
"#;

struct Fake {
    dir: TempDir,
    record: PathBuf,
}

struct Record {
    args: Vec<String>,
    stdin: String,
    env: BTreeMap<String, String>,
    dir: PathBuf,
    rec: PathBuf,
}

impl Record {
    fn env(&self, k: &str) -> Option<&str> {
        self.env.get(k).map(String::as_str)
    }
    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.rec.join(name)).unwrap_or_default()
    }
    fn flag_values(&self, flag: &str) -> Vec<String> {
        let Some(i) = self.args.iter().position(|a| a == flag) else {
            return vec![];
        };
        self.args[i + 1..]
            .iter()
            .take_while(|a| !a.starts_with("--"))
            .cloned()
            .collect()
    }
    fn flag_value(&self, flag: &str) -> String {
        self.flag_values(flag)
            .into_iter()
            .next()
            .unwrap_or_default()
    }
    fn after(&self, flag: &str) -> String {
        let i = self
            .args
            .iter()
            .position(|a| a == flag)
            .unwrap_or_else(|| panic!("no {flag} in {:?}", self.args));
        self.args[i + 1].clone()
    }
    fn has(&self, a: &str) -> bool {
        self.args.iter().any(|x| x == a)
    }
    fn pos(&self, a: &str) -> Option<usize> {
        self.args.iter().position(|x| x == a)
    }
}

impl Fake {
    fn new() -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("fake-cli");
        std::fs::write(&bin, FAKE).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let record = dir.path().join("record");
        Fake { dir, record }
    }

    /// A provider of `kind` running the fake, printing `out`, exiting `code`.
    fn provider(
        &self,
        kind: &str,
        out: &str,
        code: i32,
        extra: &[(&str, &str)],
    ) -> Arc<dyn Provider> {
        let out_file = self.dir.path().join("out");
        std::fs::write(&out_file, out).unwrap();
        let mut env = BTreeMap::from([
            (
                "ACCORD_FAKE_RECORD".to_string(),
                self.record.display().to_string(),
            ),
            (
                "ACCORD_FAKE_OUT".to_string(),
                out_file.display().to_string(),
            ),
            ("ACCORD_FAKE_EXIT".to_string(), code.to_string()),
        ]);
        for (k, v) in extra {
            env.insert(k.to_string(), v.to_string());
        }
        new_provider(
            &format!("p-{kind}"),
            &ProviderSpec {
                kind: kind.into(),
                binary: self.dir.path().join("fake-cli").display().to_string(),
                args: vec![],
                env,
            },
        )
        .unwrap()
    }

    fn get(&self) -> Record {
        let args = std::fs::read(self.record.join("args")).expect("fake did not record");
        let args = args
            .split_inclusive(|&b| b == 0)
            .map(|arg| arg.strip_suffix(&[0]).unwrap())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        let env = std::fs::read(self.record.join("env")).unwrap();
        let env = env
            .split(|&b| b == 0)
            .filter_map(|kv| {
                let kv = String::from_utf8_lossy(kv).into_owned();
                let (k, v) = kv.split_once('=')?;
                Some((k.to_string(), v.to_string()))
            })
            .collect();
        Record {
            args,
            stdin: std::fs::read_to_string(self.record.join("stdin")).unwrap(),
            env,
            dir: PathBuf::from(
                std::fs::read_to_string(self.record.join("dir"))
                    .unwrap()
                    .trim(),
            ),
            rec: self.record.clone(),
        }
    }
}

fn mcp() -> McpEndpoint {
    McpEndpoint {
        name: "accord".into(),
        url: "http://127.0.0.1:45678/mcp".into(),
        bearer_token: TOKEN.into(),
    }
}

fn inv(work: &Path) -> Invocation {
    Invocation {
        work_dir: work.to_path_buf(),
        prompt: "x".into(),
        mcp: mcp(),
        ..Invocation::default()
    }
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap()
}

fn assert_no_token(r: &Record) {
    for a in &r.args {
        assert!(!a.contains(TOKEN), "token in argv: {a:?}");
    }
    assert!(!r.stdin.contains(TOKEN), "token on stdin");
}

const CLAUDE_OK: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"done.","session_id":"sess-from-cli","total_cost_usd":0.25,"usage":{"input_tokens":10,"cache_creation_input_tokens":5,"cache_read_input_tokens":100,"output_tokens":7}}"#;

#[tokio::test]
async fn claude_new_session_read_only() {
    let f = Fake::new();
    let p = f.provider("claude", CLAUDE_OK, 0, &[("ACCORD_FAKE_LEAK", "1")]);
    let work = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let log_path = logs.path().join("logs").join("run.log");
    let res = p
        .run(
            Invocation {
                session_id: Some("11111111-2222-3333-4444-555555555555".into()),
                prompt: "do the thing".into(),
                system_prompt: "You are the architect.".into(),
                model: Some("opus".into()),
                effort: Some("high".into()),
                access: Access::ReadOnly,
                tools: vec!["WebFetch".into(), "WebSearch".into()],
                deny_shell: vec!["rm -rf".into()],
                env: BTreeMap::from([("EXTRA".into(), "1".into())]),
                log_path: log_path.clone(),
                ..inv(work.path())
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let r = f.get();
    assert_eq!(r.args[0], "-p");
    assert_eq!(r.flag_value("--output-format"), "json");
    assert_eq!(
        r.flag_value("--session-id"),
        "11111111-2222-3333-4444-555555555555"
    );
    assert!(!r.has("--resume"));
    assert_eq!(r.flag_value("--model"), "opus");
    assert_eq!(r.flag_value("--effort"), "high");
    assert_eq!(r.flag_value("--permission-mode"), "dontAsk");
    assert_eq!(r.flag_value("--permission-prompts"), "none");
    assert!(!r.has("--json-schema"));
    let sp = r.file("system.txt");
    assert!(
        sp.contains("You are the architect.") && sp.contains("git push"),
        "{sp}"
    );

    // MCP: one private config file, only Accord's server.
    assert_eq!(r.after("--setting-sources"), "");
    assert_eq!(r.after("--settings"), r#"{"disableAllHooks":true}"#);
    assert!(r.has("--strict-mcp-config"));
    assert_eq!(r.flag_values("--mcp-config").len(), 1);
    let cfg: serde_json::Value = serde_json::from_str(&r.file("mcp.json")).unwrap();
    assert_eq!(
        cfg,
        serde_json::json!({"mcpServers": {"accord": {
            "type": "http",
            "url": "http://127.0.0.1:45678/mcp",
            "headers": {"Authorization": format!("Bearer {TOKEN}")},
        }}})
    );
    assert_eq!(r.file("mcp.mode").trim(), "600");
    assert_eq!(r.file("mcp.dirmode").trim(), "700");
    assert!(
        !Path::new(&r.file("mcp.path")).exists(),
        "mcp config not deleted"
    );
    assert_no_token(&r);
    assert_eq!(r.env("ACCORD_MCP_TOKEN"), None);

    let allowed = r.flag_values("--allowedTools");
    let denied = r.flag_values("--disallowedTools");
    for want in [
        "Read",
        "Grep",
        "Glob",
        "mcp__accord__*",
        "Bash(git status:*)",
        "Bash(ls:*)",
    ] {
        assert!(
            allowed.iter().any(|a| a == want),
            "allowed missing {want}: {allowed:?}"
        );
    }
    for bad in ["Edit", "Write", "WebFetch", "WebSearch"] {
        assert!(!allowed.iter().any(|a| a == bad), "read-only allowed {bad}");
    }
    for want in [
        "Edit",
        "Write",
        "WebFetch",
        "WebSearch",
        "Bash(git push:*)",
        "Bash(rm -rf:*)",
        "Bash(npm publish:*)",
    ] {
        assert!(
            denied.iter().any(|a| a == want),
            "denied missing {want}: {denied:?}"
        );
    }
    assert_eq!(r.stdin, "do the thing");
    assert!(!r.has("do the thing"), "prompt must go on stdin only");
    assert_eq!(r.dir, canon(work.path()));
    assert_eq!(r.env("EXTRA"), Some("1"));
    assert_eq!(r.env("ENABLE_TOOL_SEARCH"), Some("false"));

    assert_eq!(res.session_id.as_deref(), Some("sess-from-cli"));
    assert_eq!(res.cost_usd, 0.25);
    assert_eq!((res.input_tokens, res.output_tokens), (115, 7));
    assert_eq!(res.final_message, "done.");
    assert_eq!(res.exit_code, 0);

    let log = std::fs::read_to_string(&log_path).unwrap();
    assert!(log.contains("sess-from-cli"), "log not teed: {log}");
    assert!(log.contains("[REDACTED]"), "leak not captured: {log}");
    assert!(!log.contains(TOKEN), "token in log: {log}");
    let mode = std::fs::metadata(&log_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[tokio::test]
async fn claude_large_skill_is_private_on_launch_and_resume() {
    let skill = format!("private-skill-{}", "s".repeat(256 * 1024 - 20));
    for (resume, code) in [(false, 0), (true, 1)] {
        let f = Fake::new();
        let p = f.provider("claude", CLAUDE_OK, code, &[]);
        let work = tempfile::tempdir().unwrap();
        let log = work.path().join("run.log");
        let outcome = p
            .run(
                Invocation {
                    session_id: Some("session".into()),
                    resume,
                    system_prompt: skill.clone(),
                    log_path: log.clone(),
                    ..inv(work.path())
                },
                CancellationToken::new(),
            )
            .await;
        assert_eq!(outcome.is_ok(), code == 0);
        let r = f.get();
        assert_eq!(r.has("--resume"), resume);
        assert_eq!(r.after("--system-prompt-snapshot"), "off");
        assert!(!r.has("--append-system-prompt"));
        assert!(r.file("system.txt").starts_with(&skill));
        assert_eq!(r.file("system.mode").trim(), "600");
        let path = r.after("--append-system-prompt-file");
        assert_eq!(
            Path::new(&path).parent(),
            Path::new(&r.after("--mcp-config")).parent()
        );
        assert!(!Path::new(&path).exists());
        assert!(
            !r.args
                .iter()
                .chain(r.env.values())
                .any(|s| s.contains("private-skill-"))
        );
        assert!(
            !std::fs::read_to_string(log)
                .unwrap()
                .contains("private-skill-")
        );
        assert!(!format!("{outcome:?}").contains("private-skill-"));
    }
}

#[tokio::test]
async fn claude_resume_workspace_write() {
    let f = Fake::new();
    let out = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"abc","total_cost_usd":0.1,"usage":{}}"#;
    let p = f.provider("claude", out, 0, &[]);
    let work = tempfile::tempdir().unwrap();
    let res = p
        .run(
            Invocation {
                session_id: Some("abc".into()),
                resume: true,
                access: Access::WorkspaceWrite,
                allow_shell: vec!["cargo test".into(), "git commit".into()],
                allow_network: true,
                extra_args: vec!["--verbose".into()],
                ..inv(work.path())
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let r = f.get();
    assert_eq!(r.after("--setting-sources"), "");
    assert_eq!(r.after("--settings"), r#"{"disableAllHooks":true}"#);
    assert!(r.has("--strict-mcp-config"));
    assert_eq!(r.flag_value("--resume"), "abc");
    assert!(!r.has("--session-id"));
    let allowed = r.flag_values("--allowedTools");
    let denied = r.flag_values("--disallowedTools");
    for want in [
        "Edit",
        "Write",
        "Bash(cargo test:*)",
        "Bash(git commit:*)",
        "WebFetch",
        "mcp__accord__*",
    ] {
        assert!(allowed.iter().any(|a| a == want), "allowed missing {want}");
    }
    assert!(
        !denied.iter().any(|a| a == "Edit" || a == "WebFetch"),
        "{denied:?}"
    );
    assert!(denied.iter().any(|a| a == "Bash(git push:*)"));
    assert_eq!(r.args.last().map(String::as_str), Some("--verbose"));
    assert_eq!(res.session_id.as_deref(), Some("abc"));
    assert_no_token(&r);
}

#[tokio::test]
async fn claude_errors() {
    let work = tempfile::tempdir().unwrap();

    // is_error with a non-zero exit: Exit with the subtype, partial cost/session.
    let f = Fake::new();
    let out = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"result":"","session_id":"s3","total_cost_usd":0.5,"usage":{},"errors":["too many turns"]}"#;
    let err = f
        .provider("claude", out, 1, &[])
        .run(inv(work.path()), CancellationToken::new())
        .await
        .unwrap_err();
    match &err {
        ProviderError::Exit {
            code: 1, message, ..
        } => {
            assert!(
                message.contains("error_max_turns") && message.contains("too many turns"),
                "{message}"
            )
        }
        e => panic!("{e:?}"),
    }
    let part = err.partial().unwrap();
    assert_eq!(
        (part.cost_usd, part.session_id.as_deref()),
        (0.5, Some("s3"))
    );

    // is_error with exit 0 is still an error (code 0, the CLI's text).
    let f = Fake::new();
    let out = r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error: 401","session_id":"s4","usage":{}}"#;
    match f
        .provider("claude", out, 0, &[])
        .run(inv(work.path()), CancellationToken::new())
        .await
    {
        Err(ProviderError::Exit {
            code: 0, message, ..
        }) => assert_eq!(message, "API Error: 401"),
        r => panic!("{r:?}"),
    }

    // Stray lines around a stream-json transcript: last result object wins.
    let f = Fake::new();
    let out = "warming up\n{\"type\":\"system\"}\n{\"type\":\"result\",\"is_error\":false,\"result\":\"r\",\"session_id\":\"s5\",\"usage\":{}}\n";
    let res = f
        .provider("claude", out, 0, &[])
        .run(inv(work.path()), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(res.session_id.as_deref(), Some("s5"));

    // Garbage with exit 0: not an error (reports decide), session kept.
    let f = Fake::new();
    let res = f
        .provider("claude", "not json at all\n", 0, &[])
        .run(
            Invocation {
                session_id: Some("given".into()),
                ..inv(work.path())
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        (res.session_id.as_deref(), res.final_message.as_str()),
        (Some("given"), "")
    );

    // Crash: stderr tail in the error, token redacted from it.
    let f = Fake::new();
    let stderr = format!("boom: something broke {TOKEN}");
    match f
        .provider("claude", "", 3, &[("ACCORD_FAKE_STDERR", &stderr)])
        .run(inv(work.path()), CancellationToken::new())
        .await
    {
        Err(e @ ProviderError::Exit { code: 3, .. }) => {
            let ProviderError::Exit { stderr_tail, .. } = &e else {
                unreachable!()
            };
            assert!(
                stderr_tail.contains("boom") && !stderr_tail.contains(TOKEN),
                "{stderr_tail}"
            );
            assert!(e.partial().is_some());
        }
        r => panic!("{r:?}"),
    }

    // Invalid MCP endpoint is refused before launching.
    let f = Fake::new();
    let bad = Invocation {
        mcp: McpEndpoint {
            name: "a b".into(),
            ..mcp()
        },
        ..inv(work.path())
    };
    assert!(matches!(
        f.provider("claude", "", 0, &[])
            .run(bad, CancellationToken::new())
            .await,
        Err(ProviderError::Config(_))
    ));
}

#[tokio::test]
async fn env_is_scrubbed() {
    let f = Fake::new();
    let p = f.provider("claude", CLAUDE_OK, 0, &[]);
    let work = tempfile::tempdir().unwrap();
    p.run(inv(work.path()), CancellationToken::new())
        .await
        .unwrap();
    let r = f.get();
    assert!(r.env("PATH").is_some());
    // Variables of the test process outside the allow-list must not leak.
    for k in [
        "CARGO_MANIFEST_DIR",
        "CARGO_TARGET_DIR",
        "RUST_TEST_THREADS",
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
    ] {
        if std::env::var_os(k).is_some() || k.starts_with("CLAUDE") {
            assert_eq!(r.env(k), None, "{k} leaked");
        }
    }
    for k in r.env.keys() {
        assert!(
            k.starts_with("ACCORD_FAKE_")
                || k.starts_with("ANTHROPIC_")
                || k.starts_with("CLAUDE_")
                || k.starts_with("OPENAI_")
                || k.starts_with("CODEX_")
                || k.starts_with("LC_")
                || [
                    "PATH",
                    "HOME",
                    "USER",
                    "LOGNAME",
                    "LANG",
                    "TMPDIR",
                    "TERM",
                    "SHELL",
                    "TZ",
                    "XDG_CONFIG_HOME",
                    "XDG_DATA_HOME",
                    "XDG_CACHE_HOME",
                    "XDG_STATE_HOME",
                    "HTTPS_PROXY",
                    "HTTP_PROXY",
                    "NO_PROXY",
                    "https_proxy",
                    "http_proxy",
                    "no_proxy",
                    "SSL_CERT_FILE",
                    "SSL_CERT_DIR",
                    "NODE_EXTRA_CA_CERTS",
                    "ENABLE_TOOL_SEARCH",
                    "PWD",
                    "SHLVL",
                    "_",
                    "OLDPWD",
                ]
                .contains(&k.as_str()),
            "unexpected env var {k}"
        );
    }
}

const CODEX_OK: &str = r#"{"type":"thread.started","thread_id":"thread-123"}
{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"reasoning","text":"thinking"}}
{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"from stream"}}
{"type":"turn.completed","usage":{"input_tokens":1000,"cached_input_tokens":800,"output_tokens":50}}
"#;

fn assert_codex_isolation(args: &[String]) {
    for flag in ["--ignore-user-config", "--ignore-rules"] {
        assert!(args.iter().any(|arg| arg == flag));
    }
    for feature in ["apps", "plugins", "hooks", "skill_mcp_dependency_install"] {
        assert!(args.windows(2).any(|pair| pair == ["--disable", feature]));
    }
}

#[tokio::test]
async fn codex_new_and_resume() {
    let f = Fake::new();
    let p = f.provider(
        "codex",
        CODEX_OK,
        0,
        &[
            ("ACCORD_FAKE_LASTMSG", "Last message."),
            ("ACCORD_FAKE_LEAK", "1"),
        ],
    );
    let work = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let log_path = logs.path().join("codex.log");
    let res = p
        .run(
            Invocation {
                session_id: Some("ignored-for-new".into()),
                prompt: "implement it".into(),
                system_prompt: "You are the implementer.".into(),
                model: Some("gpt-5".into()),
                effort: Some("high".into()),
                access: Access::WorkspaceWrite,
                allow_shell: vec!["cargo test".into()],
                log_path: log_path.clone(),
                ..inv(work.path())
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let r = f.get();
    assert_codex_isolation(&r.args);
    assert_eq!(r.args[0], "exec");
    assert_eq!(r.args.last().map(String::as_str), Some("-"));
    assert!(!r.has("resume") && !r.has("ignored-for-new"));
    assert_eq!(r.after("-s"), "workspace-write");
    assert_eq!(r.after("-C"), work.path().display().to_string());
    assert_eq!(r.after("-m"), "gpt-5");
    for want in [
        "--json",
        "--skip-git-repo-check",
        "-o",
        r#"model_reasoning_effort="high""#,
        r#"approval_policy="never""#,
        r#"sandbox_mode="workspace-write""#,
        "sandbox_workspace_write.network_access=false",
        r#"web_search="disabled""#,
        r#"mcp_servers.accord.url="http://127.0.0.1:45678/mcp""#,
        r#"mcp_servers.accord.bearer_token_env_var="ACCORD_MCP_TOKEN""#,
        r#"mcp_servers.accord.default_tools_approval_mode="approve""#,
    ] {
        assert!(r.has(want), "missing {want} in {:?}", r.args);
    }
    assert!(!r.has("--output-schema") && !r.has(r#"web_search="live""#));
    assert!(
        r.stdin.starts_with("You are the implementer."),
        "{}",
        r.stdin
    );
    assert!(
        r.stdin.ends_with("implement it")
            && r.stdin.contains("cargo test")
            && r.stdin.contains("git push")
    );
    assert_eq!(r.env("ACCORD_MCP_TOKEN"), Some(TOKEN));
    assert_no_token(&r);
    assert_eq!(res.session_id.as_deref(), Some("thread-123"));
    assert_eq!(
        (res.input_tokens, res.output_tokens, res.cost_usd),
        (1000, 50, 0.0)
    );
    assert_eq!(res.final_message, "Last message.");
    let log = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        log.contains("thread-123") && log.contains("token=[REDACTED]"),
        "{log}"
    );
    assert!(!log.contains(TOKEN));

    // Resume, read-only, network; no -o file content: stream message used.
    let f = Fake::new();
    let p = f.provider("codex", CODEX_OK, 0, &[]);
    let res = p
        .run(
            Invocation {
                session_id: Some("thread-123".into()),
                resume: true,
                prompt: "fix".into(),
                access: Access::ReadOnly,
                allow_network: true,
                ..inv(work.path())
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let r = f.get();
    let ri = r.pos("resume").expect("resume");
    assert_codex_isolation(&r.args[..ri]);
    assert_eq!(r.args[ri + 1], "thread-123");
    assert!(r.pos("-s").unwrap() < ri && r.after("-s") == "read-only");
    assert!(r.pos("--json").unwrap() > ri && r.pos("-o").unwrap() > ri);
    assert!(
        r.pos(r#"mcp_servers.accord.url="http://127.0.0.1:45678/mcp""#)
            .unwrap()
            < ri
    );
    assert!(r.has(r#"web_search="live""#) && r.has(r#"sandbox_mode="read-only""#));
    assert!(
        !r.args
            .iter()
            .any(|a| a.starts_with("sandbox_workspace_write"))
    );
    assert_eq!(res.session_id.as_deref(), Some("thread-123"));
    assert_eq!(res.final_message, "from stream");
}

#[tokio::test]
async fn incompatible_isolation_flags_explain_which_cli_to_update() {
    let work = tempfile::tempdir().unwrap();
    for (kind, option, cli) in [
        ("codex", "--ignore-user-config", "Codex CLI"),
        ("claude", "--setting-sources", "Claude Code"),
    ] {
        let f = Fake::new();
        let error = format!("unknown option {option}");
        let err = f
            .provider(kind, "", 2, &[("ACCORD_FAKE_STDERR", &error)])
            .run(inv(work.path()), CancellationToken::new())
            .await
            .unwrap_err();
        assert!(err.to_string().contains(&format!("Update {cli}")));
        assert!(f.get().has(option));
    }
}

#[tokio::test]
async fn codex_failure() {
    let f = Fake::new();
    let out = "{\"type\":\"thread.started\",\"thread_id\":\"thread-9\"}\n{\"type\":\"turn.failed\",\"error\":{\"message\":\"rate limited\"}}\n";
    let work = tempfile::tempdir().unwrap();
    let err = f
        .provider("codex", out, 1, &[])
        .run(inv(work.path()), CancellationToken::new())
        .await
        .unwrap_err();
    match &err {
        ProviderError::Exit {
            code: 1, message, ..
        } => assert_eq!(message, "rate limited"),
        e => panic!("{e:?}"),
    }
    assert_eq!(
        err.partial().unwrap().session_id.as_deref(),
        Some("thread-9")
    );

    // turn.failed with exit 0 is still a failure.
    let f = Fake::new();
    assert!(matches!(
        f.provider("codex", out, 0, &[])
            .run(inv(work.path()), CancellationToken::new())
            .await,
        Err(ProviderError::Exit { code: 0, .. })
    ));
}

#[tokio::test]
async fn script_envelope_and_plain() {
    let f = Fake::new();
    let envelope =
        r#"{"session_id":"script-sess","final":"result text","cost_usd":1.5,"input_tokens":3}"#;
    let p = f.provider("script", envelope, 0, &[]);
    let work = tempfile::tempdir().unwrap();
    let base = Invocation {
        session_id: Some("given".into()),
        prompt: "hello".into(),
        access: Access::WorkspaceWrite,
        env: BTreeMap::from([("SECRET_ENV".into(), "secret-value".into())]),
        timeout: Duration::from_secs(60),
        ..inv(work.path())
    };
    let res = p.run(base.clone(), CancellationToken::new()).await.unwrap();
    let r = f.get();
    assert_eq!(r.env("ACCORD_PROVIDER"), Some("p-script"));
    assert_eq!(r.env("ACCORD_MCP_URL"), Some("http://127.0.0.1:45678/mcp"));
    assert_eq!(r.env("ACCORD_MCP_TOKEN"), Some(TOKEN));
    assert_eq!(r.env("SECRET_ENV"), Some("secret-value"));
    let got: serde_json::Value = serde_json::from_str(&r.stdin).unwrap();
    assert_eq!(got["prompt"], "hello");
    assert_eq!(got["session_id"], "given");
    assert_eq!(got["access"], "workspace_write");
    assert_eq!(got["work_dir"], work.path().display().to_string());
    assert_eq!(
        got["mcp"],
        serde_json::json!({"name": "accord", "url": "http://127.0.0.1:45678/mcp"})
    );
    assert_eq!(got["timeout_ms"], 60000);
    assert!(!r.stdin.contains("secret-value"), "env leaked into stdin");
    assert_no_token(&r);
    assert_eq!(r.dir, canon(work.path()));
    assert_eq!(res.session_id.as_deref(), Some("script-sess"));
    assert_eq!(
        (res.cost_usd, res.input_tokens, res.final_message.as_str()),
        (1.5, 3, "result text")
    );

    // Plain text: all of stdout is the final message; session from the invocation.
    let f = Fake::new();
    let res = f
        .provider(
            "script",
            "plain text final\n{\"summary\":\"plain\"}\n",
            0,
            &[],
        )
        .run(base.clone(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(res.session_id.as_deref(), Some("given"));
    assert_eq!(
        res.final_message,
        "plain text final\n{\"summary\":\"plain\"}"
    );

    // A JSON object without "final" is plain text.
    let f = Fake::new();
    let res = f
        .provider("script", r#"{"x":1}"#, 0, &[])
        .run(base.clone(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(res.final_message, r#"{"x":1}"#);

    // Leaked token is redacted from the final message.
    let f = Fake::new();
    let res = f
        .provider("script", "", 0, &[("ACCORD_FAKE_LEAK", "1")])
        .run(base.clone(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(res.final_message, "token=[REDACTED]");

    let f = Fake::new();
    match f
        .provider("script", "", 3, &[])
        .run(base, CancellationToken::new())
        .await
    {
        Err(ProviderError::Exit { code: 3, .. }) => {}
        r => panic!("{r:?}"),
    }
}

#[tokio::test]
async fn script_empty_output_is_ok() {
    let p = new_provider(
        "s",
        &ProviderSpec {
            kind: "script".into(),
            binary: "/bin/sh".into(),
            args: vec!["-c".into(), "true".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let work = tempfile::tempdir().unwrap();
    let res = p
        .run(inv(work.path()), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((res.final_message.as_str(), res.exit_code), ("", 0));
}

fn alive(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

/// Backgrounds a grandchild that ignores SIGTERM, records its pid, and
/// sleeps (also ignoring SIGTERM): the whole group must still die.
fn sleeper(pid_file: &Path) -> Arc<dyn Provider> {
    let script = format!(
        "trap '' TERM; sleep 300 & echo $! > '{}'; sleep 300",
        pid_file.display()
    );
    new_provider(
        "s",
        &ProviderSpec {
            kind: "script".into(),
            binary: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            ..Default::default()
        },
    )
    .unwrap()
}

async fn wait_pid(pid_file: &Path) -> i32 {
    for _ in 0..500 {
        if let Ok(s) = std::fs::read_to_string(pid_file)
            && let Ok(pid) = s.trim().parse()
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no pid");
}

async fn check_dead(pid: i32) {
    for _ in 0..100 {
        if !alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("grandchild {pid} still alive");
}

#[tokio::test]
async fn timeout_kills_process_group() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("pid");
    let p = sleeper(&pid_file);
    let start = Instant::now();
    let err = p
        .run(
            Invocation {
                timeout: Duration::from_millis(500),
                ..inv(tmp.path())
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::Timeout { .. }), "{err:?}");
    assert!(err.partial().is_some());
    let took = start.elapsed();
    assert!(
        took >= Duration::from_millis(500) && took < Duration::from_secs(15),
        "took {took:?}"
    );
    check_dead(wait_pid(&pid_file).await).await;
}

#[tokio::test]
async fn cancel_kills_process_group() {
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("pid");
    let p = sleeper(&pid_file);
    let cancel = CancellationToken::new();
    let work = tmp.path().to_path_buf();
    let c2 = cancel.clone();
    let task = tokio::spawn(async move { p.run(inv(&work), c2).await });
    let pid = wait_pid(&pid_file).await;
    assert!(alive(pid));
    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(20), task)
        .await
        .expect("Run did not return after cancel")
        .unwrap();
    assert!(
        matches!(res, Err(ProviderError::Cancelled { partial: Some(_) })),
        "{res:?}"
    );
    check_dead(pid).await;

    // Already cancelled: nothing is started.
    let cancel = CancellationToken::new();
    cancel.cancel();
    let p = sleeper(&tmp.path().join("pid2"));
    assert!(matches!(
        p.run(inv(tmp.path()), cancel).await,
        Err(ProviderError::Cancelled { partial: None })
    ));
    assert!(!tmp.path().join("pid2").exists());
}

#[tokio::test]
async fn binary_missing() {
    let work = tempfile::tempdir().unwrap();
    for kind in ["claude", "codex", "script"] {
        for bin in ["accord-no-such-binary-xyz", "/nonexistent/claude"] {
            let p = new_provider(
                "c",
                &ProviderSpec {
                    kind: kind.into(),
                    binary: bin.into(),
                    ..Default::default()
                },
            )
            .unwrap();
            let err = p
                .run(inv(work.path()), CancellationToken::new())
                .await
                .unwrap_err();
            assert!(
                matches!(err, ProviderError::BinaryMissing { .. }),
                "{kind} {bin}: {err:?}"
            );
            assert!(err.partial().is_none());
        }
    }
}

#[tokio::test]
async fn large_output_is_bounded_and_logged() {
    // 3 MiB of stdout with a token at a chunk-straddling position: capture
    // works, log is complete and redacted.
    let tmp = tempfile::tempdir().unwrap();
    let log_path = tmp.path().join("big.log");
    let script = format!(
        "head -c 3145000 /dev/zero | tr '\\0' 'a'; printf '%s' '{TOKEN}'; head -c 100000 /dev/zero | tr '\\0' 'b'"
    );
    let p = new_provider(
        "s",
        &ProviderSpec {
            kind: "script".into(),
            binary: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            ..Default::default()
        },
    )
    .unwrap();
    let res = p
        .run(
            Invocation {
                log_path: log_path.clone(),
                ..inv(tmp.path())
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        res.final_message.len(),
        3145000 + "[REDACTED]".len() + 100000
    );
    let log = std::fs::read(&log_path).unwrap();
    assert_eq!(log.len(), 3145000 + "[REDACTED]".len() + 100000);
    assert!(!String::from_utf8_lossy(&log).contains(TOKEN));
}
