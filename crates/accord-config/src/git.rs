//! The `git` command line, run with a scrubbed environment against one
//! repository.
//!
//! Every invocation:
//!
//! * starts from an empty environment (only `PATH` is kept), so `GIT_DIR`,
//!   `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_CONFIG_*` … of the caller
//!   cannot redirect it, and sets `GIT_DIR`/`GIT_WORK_TREE` to the
//!   configuration repository explicitly;
//! * ignores the system and global configuration (`GIT_CONFIG_NOSYSTEM`,
//!   `GIT_CONFIG_GLOBAL=/dev/null`, `HOME` pointing at the repository), so
//!   the user's hooks, templates, signing and aliases do not apply;
//! * passes `-c commit.gpgsign=false -c core.hooksPath=/dev/null` and a few
//!   other overrides (as in `accord-worktree`);
//! * is non-interactive (no prompt, editor or pager) and bounded by
//!   [`GIT_TIMEOUT`].

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Bounds a single git invocation.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(60);

/// The identity of every commit Accord makes (also passed with `-c`).
pub const IDENTITY_NAME: &str = "Accord";
/// The e-mail of every commit Accord makes (also passed with `-c`).
pub const IDENTITY_EMAIL: &str = "accord@localhost";

const BASE_ARGS: &[&str] = &[
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "commit.gpgsign=false",
    "-c",
    "tag.gpgsign=false",
    "-c",
    "core.pager=cat",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.quotePath=false",
    "-c",
    "core.autocrlf=false",
    "-c",
    "diff.external=",
    "-c",
    "color.ui=false",
    "-c",
    "user.name=Accord",
    "-c",
    "user.email=accord@localhost",
    "-c",
    "init.defaultBranch=main",
];

/// A failed git invocation.
#[derive(Debug)]
pub struct GitError {
    pub args: Vec<String>,
    /// Exit code; -1 when killed on timeout or not started.
    pub code: i32,
    pub stderr: String,
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "git {}: exit {}: {}",
            self.args.join(" "),
            self.code,
            self.stderr.trim()
        )
    }
}

impl From<GitError> for accord_core::Error {
    fn from(e: GitError) -> Self {
        accord_core::Error::internal(format!("configuration repository: {e}"))
    }
}

/// A git runner bound to one work tree.
#[derive(Debug, Clone)]
pub struct Git {
    work_tree: PathBuf,
    pub(crate) index: Option<PathBuf>,
}

/// Extra environment of one invocation (commit dates).
pub type Env<'a> = &'a [(&'a str, String)];

impl Git {
    pub fn new(work_tree: PathBuf) -> Git {
        Git {
            work_tree,
            index: None,
        }
    }

    fn command(&self, bind_repo: bool, env: Env<'_>) -> Command {
        let mut cmd = Command::new("git");
        cmd.env_clear();
        if let Some(path) = std::env::var_os("PATH") {
            cmd.env("PATH", path);
        }
        cmd.envs([
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_EDITOR", "true"),
            ("GIT_PAGER", "cat"),
            ("GIT_ASKPASS", ""),
            ("SSH_ASKPASS", ""),
            ("GIT_OPTIONAL_LOCKS", "0"),
            ("LC_ALL", "C"),
            ("TZ", "UTC"),
        ]);
        cmd.env("HOME", &self.work_tree);
        if bind_repo {
            cmd.env("GIT_DIR", self.work_tree.join(".git"));
            cmd.env("GIT_WORK_TREE", &self.work_tree);
        }
        if let Some(index) = &self.index {
            cmd.env("GIT_INDEX_FILE", index);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.current_dir(&self.work_tree)
            .args(BASE_ARGS)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Runs git against the repository; returns raw stdout.
    pub fn run<S: AsRef<str>>(&self, args: &[S]) -> Result<String, GitError> {
        self.run_env(args, &[])
    }

    /// [`Git::run`] with extra environment variables.
    pub fn run_env<S: AsRef<str>>(&self, args: &[S], env: Env<'_>) -> Result<String, GitError> {
        self.run_bytes_env(args, env)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    /// Runs git against the repository; returns stdout unchanged.
    pub fn run_bytes<S: AsRef<str>>(&self, args: &[S]) -> Result<Vec<u8>, GitError> {
        self.run_bytes_env(args, &[])
    }

    fn run_bytes_env<S: AsRef<str>>(&self, args: &[S], env: Env<'_>) -> Result<Vec<u8>, GitError> {
        let args: Vec<String> = args.iter().map(|a| a.as_ref().to_owned()).collect();
        let cmd = self.command(true, env);
        execute(cmd, args)
    }

    /// Runs `git init` in the work tree (no `GIT_DIR`, no templates).
    pub fn init(&self) -> Result<String, GitError> {
        let args: Vec<String> = ["init", "-q", "--template=", "-b", "main", "."]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let cmd = self.command(false, &[]);
        execute(cmd, args).map(|b| String::from_utf8_lossy(&b).into_owned())
    }
}

fn execute(mut cmd: Command, args: Vec<String>) -> Result<Vec<u8>, GitError> {
    cmd.args(&args);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Err(GitError {
                args,
                code: -1,
                stderr: format!("cannot run git: {e}"),
            });
        }
    };
    let out_reader = child.stdout.take().map(spawn_reader);
    let err_reader = child.stderr.take().map(spawn_reader);
    let deadline = Instant::now() + GIT_TIMEOUT;
    let mut pause = Duration::from_millis(1);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("timed out after {GIT_TIMEOUT:?}"));
            }
            Ok(None) => {
                thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("wait failed: {e}"));
            }
        }
    };
    let stdout = out_reader.map(join_reader).unwrap_or_default();
    let stderr =
        String::from_utf8_lossy(&err_reader.map(join_reader).unwrap_or_default()).into_owned();
    match status {
        Ok(st) if st.success() => Ok(stdout),
        Ok(st) => Err(GitError {
            args,
            code: st.code().unwrap_or(-1),
            stderr,
        }),
        Err(why) => Err(GitError {
            args,
            code: -1,
            stderr: format!("{why}\n{stderr}"),
        }),
    }
}

fn spawn_reader<R: Read + Send + 'static>(mut r: R) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = r.read_to_end(&mut buf);
        buf
    })
}

fn join_reader(h: thread::JoinHandle<Vec<u8>>) -> Vec<u8> {
    h.join().unwrap_or_default()
}
