//! Isolates Accord's work from the user's checkout using git worktrees: one
//! branch + worktree per task (`accord/<objectiveID>/<taskID>`), detached
//! checkouts for review and verification, and an integration worktree.
//!
//! Everything shells out to `git`, non-interactively (`GIT_TERMINAL_PROMPT=0`,
//! no editor, no pager, hooks disabled, no signing). The user's main checkout
//! is never modified: [`Repo`] methods only add worktree metadata and
//! branches; all content-changing commands run with `-C <worktree dir>`.
//! Nothing ever pushes.
//!
//! The API is synchronous; async callers should use `spawn_blocking`.

pub mod active;

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// Bounds a single git invocation.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Errors returned by this crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The path is not inside a git work tree.
    #[error("worktree: not a git repository: {0}")]
    NotRepo(String),
    /// A git invocation failed (`code` is -1 when it was killed on timeout).
    #[error("git {}: exit {code}: {}", args.join(" "), stderr.trim())]
    Git {
        args: Vec<String>,
        code: i32,
        stderr: String,
    },
    /// [`merge`] conflicted on `commit`; the merge was aborted and the
    /// worktree is back at its pre-merge HEAD.
    #[error("worktree: merge conflict merging {commit} in {}", files.join(", "))]
    Conflict { commit: String, files: Vec<String> },
    /// A revision does not name a commit.
    #[error("worktree: {what} {rev:?} is not a known commit")]
    UnknownCommit { what: &'static str, rev: String },
    /// An argument was rejected (option-like ref, bad branch name, main
    /// checkout as a target, foreign non-empty directory, ...).
    #[error("worktree: {0}")]
    Invalid(String),
    /// A filesystem or process-spawn error.
    #[error("worktree: {context}: {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

fn io_err(context: impl Into<String>) -> impl FnOnce(io::Error) -> Error {
    let context = context.into();
    move |source| Error::Io { context, source }
}

/// Environment overrides for every git invocation.
const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_EDITOR", "true"),
    ("GIT_SEQUENCE_EDITOR", "true"),
    ("GIT_MERGE_AUTOEDIT", "no"),
    ("GIT_PAGER", "cat"),
    ("GIT_ASKPASS", ""),
    ("SSH_ASKPASS", ""),
    ("LC_ALL", "C"),
];

/// Disables hooks, signing and other surprises for every invocation.
const BASE_ARGS: &[&str] = &[
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "commit.gpgSign=false",
    "-c",
    "tag.gpgSign=false",
    "-c",
    "core.pager=cat",
    "-c",
    "advice.detachedHead=false",
    "-c",
    "core.fsmonitor=false",
];

/// Runs `git -C dir <BASE_ARGS> args...` and returns trimmed stdout.
fn git<S: AsRef<str>>(dir: &Path, args: &[S]) -> Result<String> {
    Ok(git_raw(dir, args)?.trim().to_string())
}

fn git_raw<S: AsRef<str>>(dir: &Path, args: &[S]) -> Result<String> {
    git_with_input(dir, args, None)
}

fn git_with_input<S: AsRef<str>>(dir: &Path, args: &[S], input: Option<&[u8]>) -> Result<String> {
    Ok(String::from_utf8_lossy(&git_bytes(dir, args, input)?).into_owned())
}

fn git_bytes<S: AsRef<str>>(dir: &Path, args: &[S], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let args: Vec<String> = args.iter().map(|a| a.as_ref().to_string()).collect();
    let mut cmd = Command::new("git");
    for k in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
    ] {
        cmd.env_remove(k);
    }
    cmd.arg("-C")
        .arg(dir)
        .args(BASE_ARGS)
        .args(&args)
        .envs(GIT_ENV.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    git_output(cmd, args, input)
}

fn git_output(mut cmd: Command, args: Vec<String>, input: Option<&[u8]>) -> Result<Vec<u8>> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = cmd
        .stdin(stdin)
        .spawn()
        .map_err(io_err(format!("git {}", args.join(" "))))?;
    thread::scope(|scope| {
        let writer = child
            .stdin
            .take()
            .zip(input)
            .map(|(mut pipe, data)| scope.spawn(move || pipe.write_all(data)));
        let out_reader = child.stdout.take().map(spawn_reader);
        let err_reader = child.stderr.take().map(spawn_reader);

        let deadline = Instant::now() + GIT_TIMEOUT;
        let mut pause = Duration::from_millis(1);
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                Ok(None) => {
                    thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_millis(50));
                }
                Err(e) => {
                    let _ = child.kill();
                    return Err(io_err(format!("git {}: wait", args.join(" ")))(e));
                }
            }
        };
        // Backup commands redirect stdout to a file. A piped stream that
        // failed to read must still propagate the error to its caller.
        let stdout = out_reader.map(join_reader).transpose()?.unwrap_or_default();
        let stderr = err_reader.map(join_reader).transpose()?.unwrap_or_default();
        let stderr = String::from_utf8_lossy(&stderr).into_owned();
        if let Some(w) = writer {
            let result = w
                .join()
                .map_err(|_| Error::Invalid("git stdin writer panicked".into()))?;
            if status.is_some_and(|st| st.success()) {
                result.map_err(io_err("git stdin"))?;
            }
        }
        match status {
            Some(st) if st.success() => Ok(stdout),
            Some(st) => Err(Error::Git {
                args,
                code: st.code().unwrap_or(-1),
                stderr,
            }),
            None => Err(Error::Git {
                args,
                code: -1,
                stderr: format!("timed out after {GIT_TIMEOUT:?}\n{stderr}"),
            }),
        }
    })
}

fn spawn_reader<R: Read + Send + 'static>(mut r: R) -> thread::JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        r.read_to_end(&mut buf)?;
        Ok(buf)
    })
}

fn join_reader(h: thread::JoinHandle<io::Result<Vec<u8>>>) -> Result<Vec<u8>> {
    h.join()
        .map_err(|_| Error::Invalid("Git output reader panicked".into()))?
        .map_err(io_err("read Git output"))
}

fn exit_code(e: &Error) -> Option<i32> {
    match e {
        Error::Git { code, .. } => Some(*code),
        _ => None,
    }
}

/// Rejects revision arguments git could take as options.
fn check_ref(kind: &str, v: &str) -> Result<()> {
    if v.is_empty() {
        return Err(Error::Invalid(format!("empty {kind}")));
    }
    if v.starts_with('-') || v.contains([' ', '\t', '\n', '\0']) {
        return Err(Error::Invalid(format!("invalid {kind} {v:?}")));
    }
    Ok(())
}

fn check_branch(branch: &str) -> Result<()> {
    check_ref("branch", branch)?;
    git(Path::new("."), &["check-ref-format", "--branch", branch])
        .map_err(|_| Error::Invalid(format!("invalid branch name {branch:?}")))?;
    Ok(())
}

/// Lexically cleans an absolute path (drops `.`, resolves `..`).
fn clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Returns an absolute, symlink-resolved path (resolving the longest
/// existing prefix), so it compares equal to `git worktree list` output.
fn canonical(p: &Path) -> Result<PathBuf> {
    let abs = clean(&std::path::absolute(p).map_err(io_err(format!("absolute {}", p.display())))?);
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = abs.clone();
    loop {
        if let Ok(r) = std::fs::canonicalize(&cur) {
            let mut out = r;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Ok(out);
        }
        let Some(name) = cur.file_name().map(|n| n.to_os_string()) else {
            return Ok(abs);
        };
        rest.push(name);
        if !cur.pop() {
            return Ok(abs);
        }
    }
}

/// Per-repository locks: concurrent `git worktree add/remove` on one repo
/// can collide on `.git` locks.
static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct RepoLock {
    m: Arc<Mutex<()>>,
}

impl RepoLock {
    fn guard(&self) -> MutexGuard<'_, ()> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[derive(Debug, Default, Clone)]
struct WtInfo {
    path: String,
    head: String,
    branch: String, // refs/heads/... or ""
    detached: bool,
    prunable: bool,
    locked: bool,
}

/// The user's repository (its top-level working directory, canonical).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    path: PathBuf,
}

impl Repo {
    /// Verifies `path` is inside a git work tree and returns the repository
    /// rooted at its top level.
    pub fn open(path: impl AsRef<Path>) -> Result<Repo> {
        let path = path.as_ref();
        let md = std::fs::metadata(path)
            .map_err(|e| Error::NotRepo(format!("{}: {e}", path.display())))?;
        if !md.is_dir() {
            return Err(Error::NotRepo(format!(
                "{} is not a directory",
                path.display()
            )));
        }
        let top = match git(path, &["rev-parse", "--show-toplevel"]) {
            Ok(t) if !t.is_empty() => t,
            _ => return Err(Error::NotRepo(path.display().to_string())),
        };
        Ok(Repo {
            path: canonical(Path::new(&top))?,
        })
    }

    /// The canonical top-level directory of the main checkout.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> RepoLock {
        let mut map = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        let m = map.entry(self.path.clone()).or_default().clone();
        RepoLock { m }
    }

    /// The short name of the branch checked out in the main checkout, or
    /// `None` if HEAD is detached.
    pub fn current_branch(&self) -> Result<Option<String>> {
        match git(&self.path, &["symbolic-ref", "--short", "-q", "HEAD"]) {
            Ok(b) => Ok(Some(b)),
            Err(e) if exit_code(&e) == Some(1) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Resolves `rev` to a full commit hash.
    pub fn head(&self, rev: &str) -> Result<String> {
        resolve_commit(&self.path, "ref", rev)
    }

    fn worktrees(&self) -> Result<Vec<WtInfo>> {
        let out = git_raw(&self.path, &["worktree", "list", "--porcelain", "-z"])?;
        let mut list: Vec<WtInfo> = Vec::new();
        for line in out.split('\0') {
            let (key, val) = line.split_once(' ').unwrap_or((line, ""));
            if key == "worktree" {
                list.push(WtInfo {
                    path: val.to_string(),
                    ..WtInfo::default()
                });
                continue;
            }
            let Some(cur) = list.last_mut() else { continue };
            match key {
                "HEAD" => cur.head = val.to_string(),
                "branch" => cur.branch = val.to_string(),
                "detached" => cur.detached = true,
                "prunable" => cur.prunable = true,
                "locked" => cur.locked = true,
                _ => {}
            }
        }
        Ok(list)
    }

    /// Only forget a missing checkout when Git identifies this exact
    /// registration as stale. Other worktrees may be temporarily offline.
    fn live_worktree(&self, dir: &Path, branch: Option<&str>) -> Result<Option<WtInfo>> {
        let mut matches = self
            .worktrees()?
            .into_iter()
            .filter(|w| Path::new(&w.path) == dir);
        let Some(w) = matches.next() else {
            return Ok(None);
        };
        let repair = |reason: &str| {
            Error::Invalid(format!(
                "check or repair worktree {}: {reason}",
                dir.display()
            ))
        };
        if matches.next().is_some() {
            return Err(repair("multiple registrations at the same path"));
        }
        if w.locked {
            return Err(repair("registration is locked"));
        }
        let expected = match branch {
            Some(name) => w.branch.strip_prefix("refs/heads/") == Some(name),
            None => w.detached || w.branch.starts_with("refs/heads/accord/"),
        };
        if !expected {
            return Err(repair(&format!("unexpected branch {:?}", w.branch)));
        }
        match dir.symlink_metadata() {
            Ok(_) => {
                if w.prunable {
                    return Err(repair("stale registration at an occupied path"));
                }
                accord_core::trust::check_worktree_registration(&self.path, dir)
                    .map_err(|e| repair(&e.to_string()))?;
                Ok(Some(w))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !w.prunable {
                    return Err(repair("cannot confirm stale registration"));
                }
                git(&self.path, &["worktree", "remove", "--", path_str(dir)?])
                    .map_err(|e| repair(&e.to_string()))?;
                Ok(None)
            }
            Err(e) => Err(io_err(format!("inspect {}", dir.display()))(e)),
        }
    }

    fn checkout_path(&self, dir: &Path) -> Result<PathBuf> {
        if dir.as_os_str().is_empty() || dir.is_symlink() {
            return Err(Error::Invalid(format!(
                "invalid worktree path: {}",
                dir.display()
            )));
        }
        let cdir = canonical(dir)?;
        if cdir == self.path {
            return Err(Error::Invalid(
                "refusing to use the main checkout as a worktree".into(),
            ));
        }
        Ok(cdir)
    }

    fn prepare_dir(&self, dir: &Path, branch: Option<&str>) -> Result<(PathBuf, Option<WtInfo>)> {
        let cdir = self.checkout_path(dir)?;
        let wt = self.live_worktree(&cdir, branch)?;
        if wt.is_none() {
            ensure_absent_or_empty(&cdir)?;
            if let Some(parent) = cdir.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(io_err(format!("create {}", parent.display())))?;
            }
        }
        Ok((cdir, wt))
    }

    /// Check a local branch without resolving tags or remote tracking refs.
    pub fn branch_exists(&self, branch: &str) -> Result<bool> {
        check_branch(branch)?;
        let r = format!("refs/heads/{branch}");
        match git(&self.path, &["show-ref", "--verify", "--quiet", &r]) {
            Ok(_) => Ok(true),
            Err(e) if exit_code(&e) == Some(1) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Creates (or reuses, idempotently) `branch` at `base_commit` and a
    /// worktree at `dir` with that branch checked out. An existing worktree
    /// is left as-is (recovery keeps commits and uncommitted work); if the
    /// branch exists but has no worktree, the existing branch is checked out
    /// unchanged.
    pub fn ensure_task(
        &self,
        dir: impl AsRef<Path>,
        branch: &str,
        base_commit: &str,
    ) -> Result<()> {
        check_branch(branch)?;
        let lock = self.lock();
        let _g = lock.guard();
        let (cdir, wt) = self.prepare_dir(dir.as_ref(), Some(branch))?;
        let cdir_s = path_str(&cdir)?;
        if wt.is_some() {
            return Ok(());
        }
        if self.branch_exists(branch)? {
            git(&self.path, &["worktree", "add", cdir_s, branch])?;
            return Ok(());
        }
        let base = resolve_commit(&self.path, "base commit", base_commit)?;
        git(
            &self.path,
            &["worktree", "add", "-b", branch, cdir_s, &base],
        )?;
        Ok(())
    }

    /// Creates a detached worktree at `dir` checked out at `commit` (for
    /// review / verification). One already at the same commit is left
    /// as-is. At a different commit or on an Accord branch it is recreated.
    pub fn ensure_detached(&self, dir: impl AsRef<Path>, commit: &str) -> Result<()> {
        let lock = self.lock();
        let _g = lock.guard();
        let full = resolve_commit(&self.path, "commit", commit)?;
        let (cdir, wt) = self.prepare_dir(dir.as_ref(), None)?;
        let cdir_s = path_str(&cdir)?;
        if let Some(w) = wt {
            if w.detached && w.head == full {
                return Ok(());
            }
            git(&self.path, &["worktree", "remove", "--force", "--", cdir_s])?;
        }
        git(&self.path, &["worktree", "add", "--detach", cdir_s, &full])?;
        Ok(())
    }

    /// Creates or resets `branch` to `base_commit` with a worktree at `dir`.
    /// An existing integration worktree is hard-reset and cleaned (including
    /// any in-progress merge and ignored files).
    pub fn ensure_integration(
        &self,
        dir: impl AsRef<Path>,
        branch: &str,
        base_commit: &str,
    ) -> Result<()> {
        check_branch(branch)?;
        let lock = self.lock();
        let _g = lock.guard();
        let base = resolve_commit(&self.path, "base commit", base_commit)?;
        let (cdir, wt) = self.prepare_dir(dir.as_ref(), Some(branch))?;
        // Rebuilding an integration normally discards its working files.
        // Protect the first rebuild after offline recovery and retain the
        // reconciled commit even if the integration branch is then reset.
        let marker = cdir.with_extension("restored");
        if marker
            .try_exists()
            .map_err(io_err("check recovery marker"))?
        {
            if wt.is_none() || is_dirty(&cdir)? || merge_pending(&cdir)? {
                return Err(Error::Invalid(format!(
                    "reconcile recovered changes and finish any pending merge in {} before rebuilding integration",
                    cdir.display()
                )));
            }
            let tip = head_of(&cdir)?;
            git(
                &cdir,
                &["update-ref", &format!("refs/accord/recovered/{tip}"), &tip],
            )?;
            std::fs::remove_file(marker).map_err(io_err("clear recovery marker"))?;
        }
        if wt.is_none() {
            git(
                &self.path,
                &["worktree", "add", "-B", branch, path_str(&cdir)?, &base],
            )?;
            return Ok(());
        }
        git(&cdir, &["reset", "--hard", "--quiet"])?;
        git(
            &cdir,
            &["checkout", "--force", "--quiet", "-B", branch, &base],
        )?;
        git(&cdir, &["clean", "-ffdx", "--quiet"])?;
        Ok(())
    }

    /// Removes a detached or Accord-branch worktree at `dir`, discarding
    /// its uncommitted changes and keeping its branch. An absent checkout
    /// with no registration is a no-op.
    pub fn remove(&self, dir: impl AsRef<Path>) -> Result<()> {
        let lock = self.lock();
        let _g = lock.guard();
        let cdir = self.checkout_path(dir.as_ref())?;
        if self.live_worktree(&cdir, None)?.is_none() {
            return ensure_absent_or_empty(&cdir);
        }
        git(
            &self.path,
            &["worktree", "remove", "--force", "--", path_str(&cdir)?],
        )?;
        Ok(())
    }
}

fn path_str(p: &Path) -> Result<&str> {
    p.to_str()
        .ok_or_else(|| Error::Invalid(format!("path is not valid UTF-8: {}", p.display())))
}

fn ensure_absent_or_empty(dir: &Path) -> Result<()> {
    match std::fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(format!("read {}", dir.display()))(e)),
        Ok(mut entries) => {
            if entries.next().is_some() {
                Err(Error::Invalid(format!(
                    "{} exists, is not empty and is not a worktree of this repository",
                    dir.display()
                )))
            } else {
                Ok(())
            }
        }
    }
}

fn resolve_commit(dir: &Path, what: &'static str, rev: &str) -> Result<String> {
    check_ref(what, rev)?;
    let spec = format!("{rev}^{{commit}}");
    match git(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ],
    ) {
        Ok(h) if !h.is_empty() => Ok(h),
        Ok(_) => Err(Error::UnknownCommit {
            what,
            rev: rev.to_string(),
        }),
        Err(e) if exit_code(&e) == Some(1) => Err(Error::UnknownCommit {
            what,
            rev: rev.to_string(),
        }),
        Err(e) => Err(e),
    }
}

/// The full commit hash checked out in `dir`.
pub fn head_of(dir: impl AsRef<Path>) -> Result<String> {
    git(dir.as_ref(), &["rev-parse", "--verify", "HEAD"])
}

fn merge_pending(dir: &Path) -> Result<bool> {
    match git(dir, &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"]) {
        Ok(_) => Ok(true),
        Err(e) if exit_code(&e) == Some(1) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Whether `dir` has staged, unstaged or untracked changes (ignored files
/// do not count).
pub fn is_dirty(dir: impl AsRef<Path>) -> Result<bool> {
    let out = git(
        dir.as_ref(),
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )?;
    Ok(!out.is_empty())
}

fn identity(name: &str, email: &str) -> Vec<String> {
    let name = if name.is_empty() { "Accord" } else { name };
    let email = if email.is_empty() {
        "accord@localhost"
    } else {
        email
    };
    vec![
        "-c".into(),
        format!("user.name={name}"),
        "-c".into(),
        format!("user.email={email}"),
    ]
}

/// Stages everything in `dir` and commits it with the given identity (as
/// author and committer) if the tree is dirty. Returns HEAD and whether a
/// commit was made.
pub fn commit_all(
    dir: impl AsRef<Path>,
    message: &str,
    author_name: &str,
    author_email: &str,
) -> Result<(String, bool)> {
    let dir = dir.as_ref();
    let unresolved = git(dir, &["diff", "--name-only", "--diff-filter=U"])?;
    if !unresolved.is_empty() {
        return Err(Error::Invalid(format!(
            "unresolved merge conflicts: {unresolved}"
        )));
    }
    if !is_dirty(dir)? && !merge_pending(dir)? {
        return Ok((head_of(dir)?, false));
    }
    git(dir, &["add", "--all"])?;
    let message = if message.trim().is_empty() {
        "accord: commit worktree changes"
    } else {
        message
    };
    let mut args = identity(author_name, author_email);
    args.extend(
        [
            "commit",
            "--quiet",
            "--no-verify",
            "--allow-empty-message",
            "-m",
            message,
        ]
        .map(String::from),
    );
    git(dir, &args)?;
    Ok((head_of(dir)?, true))
}

/// Merges `commits` into the worktree at `dir` in order (`--no-ff`,
/// non-interactive). On a conflict it aborts that merge (earlier merges in
/// the list stay committed) and returns [`Error::Conflict`].
pub fn merge<S: AsRef<str>>(
    dir: impl AsRef<Path>,
    commits: &[S],
    author_name: &str,
    author_email: &str,
) -> Result<()> {
    merge_inner(dir.as_ref(), commits, author_name, author_email, true)
}

/// Start or resume a coordinator-directed merge in the implementer's checkout.
/// Unlike integration, this must preserve the index, including partial resolutions.
pub fn prepare_resolution(
    dir: &Path,
    base: &str,
    name: &str,
    email: &str,
) -> Result<Option<Vec<String>>> {
    let full = resolve_commit(dir, "requested base", base)?;
    match git(dir, &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"]) {
        Ok(pending) if pending == full => {
            return Ok(Some(
                git(dir, &["diff", "--name-only", "--diff-filter=U"])?
                    .lines()
                    .map(String::from)
                    .collect(),
            ));
        }
        Ok(_) => return Err(Error::Invalid("a different merge is still pending".into())),
        Err(e) if exit_code(&e) == Some(1) => (),
        Err(e) => return Err(e),
    }
    if is_ancestor(dir, &full, &head_of(dir)?)? {
        return Ok(None);
    }
    match merge_inner(dir, &[full], name, email, false) {
        Ok(()) => Ok(None),
        Err(Error::Conflict { files, .. }) => Ok(Some(files)),
        Err(e) => Err(e),
    }
}

fn merge_inner<S: AsRef<str>>(
    dir: &Path,
    commits: &[S],
    author_name: &str,
    author_email: &str,
    abort: bool,
) -> Result<()> {
    for c in commits {
        let c = c.as_ref();
        let full = resolve_commit(dir, "merge commit", c)?;
        let mut args = identity(author_name, author_email);
        args.extend(
            [
                "merge",
                "--no-ff",
                "--no-edit",
                "--no-verify",
                "--quiet",
                "-m",
                &format!("accord: merge {c}"),
                &full,
            ]
            .map(String::from),
        );
        if let Err(err) = git(dir, &args) {
            let files = git(dir, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default();
            // Abort fails harmlessly when no merge is in progress (e.g. the
            // merge refused to start because of local changes).
            if abort {
                let _ = git(dir, &["merge", "--abort"]);
            }
            if !files.is_empty() {
                return Err(Error::Conflict {
                    commit: c.to_string(),
                    files: files.lines().map(String::from).collect(),
                });
            }
            return Err(err);
        }
    }
    Ok(())
}

/// Whether `ancestor` is an ancestor of (or equal to) `descendant`.
pub fn is_ancestor(repo_dir: impl AsRef<Path>, ancestor: &str, descendant: &str) -> Result<bool> {
    check_ref("ref", ancestor)?;
    check_ref("ref", descendant)?;
    match git(
        repo_dir.as_ref(),
        &["merge-base", "--is-ancestor", ancestor, descendant],
    ) {
        Ok(_) => Ok(true),
        Err(e) if exit_code(&e) == Some(1) => Ok(false),
        Err(e) => Err(e),
    }
}

/// `git diff --stat base head`.
pub fn diff_stat(repo_dir: impl AsRef<Path>, base: &str, head: &str) -> Result<String> {
    check_ref("ref", base)?;
    check_ref("ref", head)?;
    git(
        repo_dir.as_ref(),
        &["diff", "--stat", "--no-color", base, head, "--"],
    )
}

/// Resolve a batch of commit references in one Git process. Each result
/// corresponds to one input, including duplicates and missing objects.
pub fn commits_exist(repo_dir: impl AsRef<Path>, commits: &[String]) -> Result<Vec<bool>> {
    if commits.is_empty() {
        return Ok(Vec::new());
    }
    let mut input = String::new();
    for commit in commits {
        check_ref("commit", commit)?;
        input.push_str(commit);
        input.push_str("^{commit}\n");
    }
    let out = git_with_input(
        repo_dir.as_ref(),
        &["cat-file", "--batch-check=%(objecttype)"],
        Some(input.as_bytes()),
    )?;
    let found: Vec<_> = out.lines().map(|line| line == "commit").collect();
    if found.len() != commits.len() {
        return Err(Error::Invalid("incomplete Git commit lookup".into()));
    }
    Ok(found)
}

/// Whether `commit` names a commit of the repository at `repo_dir`. An
/// argument that is not a valid revision is simply absent.
pub fn commit_exists(repo_dir: impl AsRef<Path>, commit: &str) -> Result<bool> {
    if check_ref("ref", commit).is_err() {
        return Ok(false);
    }
    let spec = format!("{commit}^{{commit}}");
    match git(repo_dir.as_ref(), &["cat-file", "-e", spec.as_str()]) {
        Ok(_) => Ok(true),
        Err(e) if exit_code(&e).is_some() => Ok(false),
        Err(e) => Err(e),
    }
}

/// Paths changed between `base` and `head`. If a name is not UTF-8 the list
/// cannot be represented faithfully in JSON and is unavailable.
pub fn changed_files(repo_dir: impl AsRef<Path>, base: &str, head: &str) -> Result<Vec<String>> {
    check_ref("ref", base)?;
    check_ref("ref", head)?;
    let out = git_bytes(
        repo_dir.as_ref(),
        &["diff", "--name-only", "-z", "--no-color", base, head, "--"],
        None,
    )?;
    changed_paths(&out)
}

fn changed_paths(out: &[u8]) -> Result<Vec<String>> {
    if !out.is_empty() && !out.ends_with(&[0]) {
        return Err(Error::Invalid("incomplete Git path list".into()));
    }
    let paths = std::str::from_utf8(out)
        .map_err(|_| Error::Invalid("a changed path is not valid UTF-8".into()))?;
    Ok(paths.split_terminator('\0').map(str::to_owned).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_paths_reject_unrepresentable_names() {
        assert!(changed_paths(b"valid\0invalid\xff\0").is_err());
        assert!(changed_paths(b"valid\0truncated").is_err());
    }

    #[test]
    fn unreadable_git_output_is_not_an_empty_diff() {
        struct Unreadable;
        impl Read for Unreadable {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("broken pipe"))
            }
        }
        assert!(matches!(
            join_reader(spawn_reader(Unreadable)),
            Err(Error::Io { .. })
        ));
    }

    #[test]
    fn clean_and_canonical() {
        assert_eq!(clean(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
        let td = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(td.path()).unwrap();
        let link = real.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(
            canonical(&link.join("missing dir").join("x")).unwrap(),
            real.join("missing dir").join("x")
        );
        assert_eq!(canonical(&link.join(".")).unwrap(), real);
    }

    #[test]
    fn check_ref_rejects_options() {
        assert!(check_ref("ref", "").is_err());
        assert!(check_ref("ref", "--help").is_err());
        assert!(check_ref("ref", "a b").is_err());
        assert!(check_ref("ref", "main").is_ok());
    }
}
