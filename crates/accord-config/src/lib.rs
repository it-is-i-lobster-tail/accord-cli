//! Accord's configuration repository: `<data>/config/`, a local Git
//! repository holding plans, the selector, projects and skills
//! (docs/PLANS.md, "Files" and "History and rollback").
//!
//! [`ConfigRepo`] is the single implementation behind the MCP authoring
//! tools, the CLI and the web editor. Every operation:
//!
//! 1. takes the repository's lock (a process-wide mutex per repository plus
//!    an advisory file lock in `.git/`, so the CLI and the service also
//!    serialise);
//! 2. [syncs](ConfigRepo::sync): commits hand edits as "Edited outside
//!    Accord: …", valid or not, so history has no holes;
//! 3. for writes: validates the change against an in-memory copy of the
//!    configuration (the target must be valid and no other file that was
//!    valid may become invalid), writes atomically (temporary file +
//!    rename, mode 0600, directories 0700) and records exactly one commit
//!    naming what changed and the [`Actor`].
//!
//! History is never rewritten; a [rollback](ConfigRepo::rollback) is a new
//! commit. No remote is ever added and nothing is pushed.
//!
//! Git is run as a subprocess with a scrubbed environment (the caller's
//! `GIT_DIR`, `GIT_WORK_TREE`, global and system configuration, hooks,
//! templates and signing do not apply), non-interactively, each call bounded
//! by [`GIT_TIMEOUT`].
//!
//! # Async callers
//!
//! The API is synchronous and blocking (it runs git and takes a lock).
//! [`ConfigRepo`] is cheap to clone and `Send + Sync`: async code should
//! call it inside `tokio::task::spawn_blocking`.
//!
//! # Errors
//!
//! Everything returns [`accord_core::Error`]: `invalid` for refused
//! content (details `{"problems": [...]}`, each problem carrying the file in
//! its message when it is not the target), refused deletes (details
//! `{"referrers": [...]}`) and hostile arguments; `not_found` for unknown
//! plans, skills, projects, commits and files; `internal` for I/O and git
//! failures.

#![deny(unsafe_code)]
#![warn(missing_docs)]

mod fsutil;
mod git;
mod history;
mod installed;
mod layout;
mod ops;
mod reads;
mod state;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, RwLock};

use accord_core::{Clock, Error, Result};
use accord_plan::{PlanLibrary, ProjectsSpec, SelectorSpec};
use serde::{Deserialize, Serialize};

pub use git::GIT_TIMEOUT;
pub use history::CommitInfo;
pub use installed::InstalledSkill;
pub use layout::ConfigFile;
pub use ops::{InitEntry, InitOutcome};
pub use reads::{
    Document, PhaseSummary, PlanDocument, PlanSource, PlanSummary, PreviewText, ProfileInfo,
    Schemas, SkillDocument, SkillSummary, Validation,
};
pub use state::FileProblems;

use git::Git;
use state::State;

/// The largest accepted `SKILL.md`, in bytes.
pub const MAX_SKILL_BYTES: usize = 256 * 1024;
/// The largest accepted plan, selector or projects file, in bytes.
pub const MAX_YAML_BYTES: usize = 1024 * 1024;
/// The most commits [`ConfigRepo::history`] returns.
pub const MAX_HISTORY: usize = 10_000;
/// The longest free-text message kept in a commit, in characters.
pub const MAX_MESSAGE_CHARS: usize = 2_000;

pub(crate) const GITIGNORE: &str = ".gitignore";
const GITIGNORE_TEXT: &str = "# Accord's temporary files (written, then renamed).\n.*.accord-tmp\n";
const CREDENTIAL_TRAILER: &str = "Accord-Credential";
const ACTOR_TRAILER: &str = "Accord-Actor";
const LOCK_FILE: &str = "accord.lock";

/// Who made a change through Accord.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    /// The user, through an app's tools (user identity).
    User,
    /// An app acting on its own (e.g. a Claude or ChatGPT project).
    App,
    /// The web editor served by `accordd`.
    WebEditor,
    /// The `accord` command line.
    Cli,
}

impl Actor {
    /// The wire / trailer form: `user`, `app`, `web_editor`, `cli`.
    pub fn as_str(self) -> &'static str {
        match self {
            Actor::User => "user",
            Actor::App => "app",
            Actor::WebEditor => "web_editor",
            Actor::Cli => "cli",
        }
    }

    /// The form used in commit subjects: `user`, `app`, `web editor`, `CLI`.
    pub fn label(self) -> &'static str {
        match self {
            Actor::User => "user",
            Actor::App => "app",
            Actor::WebEditor => "web editor",
            Actor::Cli => "CLI",
        }
    }

    /// Parses [`Actor::as_str`].
    pub fn parse(s: &str) -> Option<Actor> {
        [Actor::User, Actor::App, Actor::WebEditor, Actor::Cli]
            .into_iter()
            .find(|a| a.as_str() == s)
    }
}

/// Who changes the configuration and, optionally, why (free text placed in
/// the commit body; control characters are removed and it is cut at
/// [`MAX_MESSAGE_CHARS`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeBy {
    /// Who.
    pub actor: Actor,
    /// Authenticated credential (owner or client:<name>) for MCP writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// Why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ChangeBy {
    /// A change by `actor` without a message.
    pub fn new(actor: Actor) -> ChangeBy {
        ChangeBy {
            actor,
            credential: None,
            message: None,
        }
    }

    /// The free text as it appears in the commit body.
    pub fn sanitized_message(&self) -> Option<String> {
        self.message
            .as_deref()
            .map(sanitize_message)
            .filter(|text| !text.is_empty())
    }

    /// Adds a message.
    #[must_use]
    pub fn with_message(mut self, message: impl Into<String>) -> ChangeBy {
        self.message = Some(message.into());
        self
    }
}

impl From<Actor> for ChangeBy {
    fn from(actor: Actor) -> Self {
        ChangeBy::new(actor)
    }
}

/// Hand edits committed by [`ConfigRepo::sync`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SyncReport {
    /// The commit recording them.
    pub commit: String,
    /// Its abbreviated id.
    pub short_id: String,
    /// The files added, changed or removed (repository-relative).
    pub files: Vec<String>,
    /// Problems of those files and of the files depending on them.
    pub problems: Vec<FileProblems>,
}

/// The outcome of a write.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Committed {
    /// HEAD after the operation (the new commit, or the unchanged HEAD).
    pub commit: String,
    /// Its abbreviated id.
    pub short_id: String,
    /// `false` when the content was already as requested: no commit.
    pub changed: bool,
    /// The commit subject (also when nothing changed).
    pub subject: String,
    /// The files the commit touched.
    pub files: Vec<String>,
    /// Problems left after the operation (rollback and init only; saves
    /// refuse invalid content instead).
    pub problems: Vec<FileProblems>,
    /// Hand edits committed before the operation, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outside_edits: Option<SyncReport>,
}

/// The configuration as of one commit, for the engine: what an objective is
/// planned from.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// The HEAD commit id the snapshot was read at.
    pub commit: String,
    /// Built-in and user plans (invalid ones listed, not selectable).
    pub library: PlanLibrary,
    /// `selector.yaml`, or the default when it is absent or does not parse
    /// (then reported in `problems`).
    pub selector: SelectorSpec,
    /// `projects.yaml`, or no projects when it is absent or does not parse
    /// (then reported in `problems`).
    pub projects: ProjectsSpec,
    /// Every file with problems.
    pub problems: Vec<FileProblems>,
}

/// Per-repository locks, so concurrent operations in one process
/// serialise.
static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct Inner {
    roots: Vec<(&'static str, PathBuf)>,
    root: PathBuf,
    config: RwLock<accord_core::Config>,
    clock: Arc<dyn Clock>,
    lock: Arc<Mutex<()>>,
}

/// The configuration repository `<data>/config`. Cheap to clone.
#[derive(Clone)]
pub struct ConfigRepo {
    git: Git,
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ConfigRepo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigRepo")
            .field("root", &self.inner.root)
            .finish_non_exhaustive()
    }
}

/// Held while an operation runs: the process mutex and the file lock.
pub(crate) struct Guard<'a> {
    _mutex: MutexGuard<'a, ()>,
    _file: fs::File,
}

/// Prepare changes using an isolated index. Take Git's real index lock only
/// to validate the original index and publish the prepared commit.
struct IndexTransaction {
    repo: ConfigRepo,
    original: Option<Vec<u8>>,
    dir: tempfile::TempDir,
}

fn index_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(fsutil::io_error(path, &e)),
    }
}

impl IndexTransaction {
    fn begin(repo: &ConfigRepo) -> Result<Self> {
        let git = repo.root().join(".git");
        let lock = git.join("index.lock");
        if lock.try_exists().map_err(|e| fsutil::io_error(&lock, &e))? {
            return Err(Error::conflict(format!(
                "configuration repository: {} exists",
                lock.display()
            )));
        }
        let dir = tempfile::tempdir_in(&git).map_err(|e| fsutil::io_error(&git, &e))?;
        let index = dir.path().join("index");
        let original = index_bytes(&git.join("index"))?;
        if let Some(bytes) = &original {
            fs::write(&index, bytes).map_err(|e| fsutil::io_error(&index, &e))?;
        }
        let mut repo = repo.clone();
        repo.git.index = Some(index);
        Ok(Self {
            repo,
            original,
            dir,
        })
    }

    fn commit(&self, message: &str) -> Result<String> {
        self.publish(|| self.repo.git_commit(message))
    }

    fn publish<T>(&self, finish: impl FnOnce() -> Result<T>) -> Result<T> {
        let git = self.repo.root().join(".git");
        let index = git.join("index");
        let lock = git.join("index.lock");
        // No random suffix: create_new reserves Git's actual lock name.
        let mut held = tempfile::Builder::new()
            .prefix("index.lock")
            .rand_bytes(0)
            .tempfile_in(&git)
            .map_err(|e| fsutil::io_error(&lock, &e))?;
        if index_bytes(&index)? != self.original {
            return Err(Error::conflict(
                "configuration repository index changed during write",
            ));
        }
        let source = self.dir.path().join("index");
        let mut prepared = fs::File::open(&source).map_err(|e| fsutil::io_error(&source, &e))?;
        std::io::copy(&mut prepared, held.as_file_mut())
            .map_err(|e| fsutil::io_error(&lock, &e))?;
        let result = finish()?;
        held.persist(&index)
            .map_err(|e| fsutil::io_error(&index, &e.error))?;
        Ok(result)
    }
}

impl ConfigRepo {
    /// Opens `<data_dir>/config`, creating it (mode 0700) and initialising
    /// the Git repository on first use: local identity
    /// `Accord <accord@localhost>` in the repository's own config, no
    /// templates, a `.gitignore` for temporary files and an initial commit
    /// (which also records any files already there). Idempotent. Hand edits
    /// are committed by the first operation, not here.
    ///
    /// `config` supplies the profiles plans are validated against (see
    /// [`ConfigRepo::set_config`]); `clock` stamps commits.
    pub fn open(
        data_dir: &Path,
        config: &accord_core::Config,
        clock: Arc<dyn Clock>,
    ) -> Result<ConfigRepo> {
        let dir = accord_plan::files::config_dir(data_dir);
        fsutil::create_private_dir(&dir).map_err(|e| fsutil::io_error(&dir, &e))?;
        fsutil::make_private(&dir, true).map_err(|e| fsutil::io_error(&dir, &e))?;
        let root = fs::canonicalize(&dir).map_err(|e| fsutil::io_error(&dir, &e))?;
        let lock = {
            let mut map = LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
            map.entry(root.clone()).or_default().clone()
        };
        let repo = ConfigRepo {
            git: Git::new(root.clone()),
            inner: Arc::new(Inner {
                roots: installed::roots(data_dir),
                root,
                config: RwLock::new(config.clone()),
                clock,
                lock,
            }),
        };
        {
            let git_dir = repo.root().join(".git");
            fsutil::create_private_dir(&git_dir).map_err(|e| fsutil::io_error(&git_dir, &e))?;
            let _guard = repo.guard()?;
            repo.initialise()?;
        }
        Ok(repo)
    }

    /// The repository directory (canonical).
    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    /// Replaces the service configuration used for profile validation
    /// (after `config.json` was reloaded).
    pub fn set_config(&self, config: &accord_core::Config) {
        let mut c = self
            .inner
            .config
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        *c = config.clone();
    }

    pub(crate) fn config(&self) -> accord_core::Config {
        self.inner
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn git(&self) -> &Git {
        &self.git
    }

    fn initialise(&self) -> Result<()> {
        let root = &self.inner.root;
        let git_dir = root.join(".git");
        if !git_dir
            .join("HEAD")
            .try_exists()
            .map_err(|e| fsutil::io_error(&git_dir, &e))?
        {
            self.git().init()?;
        }
        fsutil::make_private(&git_dir, true).map_err(|e| fsutil::io_error(&git_dir, &e))?;
        if self.head_opt()?.is_some() {
            return Ok(());
        }
        for (k, v) in [
            ("user.name", git::IDENTITY_NAME),
            ("user.email", git::IDENTITY_EMAIL),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
        ] {
            self.git().run(&["config", "--local", k, v])?;
        }
        let gi = root.join(GITIGNORE);
        if !gi.exists() {
            fsutil::write_atomic(&gi, GITIGNORE_TEXT.as_bytes())
                .map_err(|e| fsutil::io_error(&gi, &e))?;
        }
        fsutil::privatise_tree(root).map_err(|e| fsutil::io_error(root, &e))?;
        let tx = IndexTransaction::begin(self)?;
        tx.repo.git().run(&["add", "-A"])?;
        let msg = format!("Initialise the configuration repository\n\n{ACTOR_TRAILER}: accord\n");
        tx.commit(&msg)?;
        Ok(())
    }

    /// Takes the repository lock.
    pub(crate) fn guard(&self) -> Result<Guard<'_>> {
        let m = self
            .inner
            .lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let path = self.inner.root.join(".git").join(LOCK_FILE);
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| fsutil::io_error(&path, &e))?;
        file.lock().map_err(|e| fsutil::io_error(&path, &e))?;
        Ok(Guard {
            _mutex: m,
            _file: file,
        })
    }

    /// The HEAD commit id, `None` before the first commit.
    pub(crate) fn head_opt(&self) -> Result<Option<String>> {
        match self
            .git()
            .run(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        {
            Ok(h) if !h.trim().is_empty() => Ok(Some(h.trim().to_owned())),
            Ok(_) => Ok(None),
            Err(e) if e.code == 1 || e.code == 128 => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The HEAD commit id.
    pub fn head(&self) -> Result<String> {
        let _g = self.guard()?;
        self.head_locked()
    }

    pub(crate) fn head_locked(&self) -> Result<String> {
        self.head_opt()?
            .ok_or_else(|| Error::internal("configuration repository has no commit"))
    }

    pub(crate) fn short(&self, id: &str) -> Result<String> {
        Ok(self
            .git()
            .run(&["rev-parse", "--short", id])?
            .trim()
            .to_owned())
    }

    /// Runs `git commit` with the message, dated by the clock.
    pub(crate) fn git_commit(&self, message: &str) -> Result<String> {
        let now = self.inner.clock.now();
        let date = format!("@{} +0000", now.unix_timestamp());
        let env = [
            ("GIT_AUTHOR_DATE", date.clone()),
            ("GIT_COMMITTER_DATE", date),
        ];
        self.git().run_env(
            &[
                "commit",
                "-q",
                "--no-verify",
                "--allow-empty-message",
                "--cleanup=whitespace",
                "-m",
                message,
            ],
            &env,
        )?;
        self.head_locked()
    }

    /// Stages everything (or just `paths`).
    pub(crate) fn stage(&self, paths: Option<&[String]>) -> Result<()> {
        let mut add: Vec<&str> = vec!["add", "-A", "--"];
        if let Some(p) = paths {
            add.extend(p.iter().map(String::as_str));
        }
        self.git().run(&add)?;
        Ok(())
    }

    fn staged_files(&self, paths: Option<&[String]>) -> Result<Vec<String>> {
        let mut diff = vec![
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "-z",
            "--",
        ];
        if let Some(p) = paths {
            diff.extend(p.iter().map(String::as_str));
        }
        let out = self.git().run(&diff)?;
        Ok(out
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// Commits hand edits (anything in the work tree that differs from
    /// HEAD) as "Edited outside Accord: <files>", valid or not, and reports
    /// the problems of what was committed. `None` when the tree was clean.
    /// Every other operation does this first.
    pub fn sync(&self) -> Result<Option<SyncReport>> {
        let _g = self.guard()?;
        self.sync_locked()
    }

    pub(crate) fn sync_locked(&self) -> Result<Option<SyncReport>> {
        let tx = IndexTransaction::begin(self)?;
        tx.repo.stage(None)?;
        let files = tx.repo.staged_files(None)?;
        if files.is_empty() {
            // Even with a clean work tree, add can unstage outside index edits.
            if index_bytes(&tx.dir.path().join("index"))? != tx.original {
                tx.publish(|| Ok(()))?;
            }
            return Ok(None);
        }
        fsutil::privatise_tree(&self.inner.root)
            .map_err(|e| fsutil::io_error(&self.inner.root, &e))?;
        let shown: Vec<&str> = files.iter().take(10).map(String::as_str).collect();
        let mut subject = format!("Edited outside Accord: {}", shown.join(", "));
        if files.len() > shown.len() {
            subject.push_str(&format!(" and {} more", files.len() - shown.len()));
        }
        let commit = tx.commit(&format!("{subject}\n\n{ACTOR_TRAILER}: outside\n"))?;
        let state = self.read_state()?;
        let problems = state.evaluate(&self.config()).affected(&files, &state);
        if !problems.is_empty() {
            tracing::warn!(
                commit = %commit,
                files = ?problems.iter().map(|p| p.file.as_str()).collect::<Vec<_>>(),
                "configuration edited outside Accord is invalid"
            );
        }
        Ok(Some(SyncReport {
            short_id: self.short(&commit)?,
            commit,
            files,
            problems,
        }))
    }

    pub(crate) fn read_state(&self) -> Result<State> {
        let mut state =
            State::read(&self.inner.root).map_err(|e| fsutil::io_error(&self.inner.root, &e))?;
        state.roots.clone_from(&self.inner.roots);
        Ok(state)
    }

    /// The configuration as of now (after [`ConfigRepo::sync`]) and the
    /// HEAD commit it was read at, for planning an objective.
    pub fn loaded(&self) -> Result<Loaded> {
        let _g = self.guard()?;
        self.sync_locked()?;
        let state = self.read_state()?;
        let ev = state.evaluate(&self.config());
        Ok(Loaded {
            commit: self.head_locked()?,
            problems: ev.all_problems(),
            library: ev.library,
            selector: ev.selector,
            projects: ev.projects,
        })
    }
}

/// Builds a commit message: `<subject> (by <actor>)`, the free text, and the
/// actor trailer.
pub(crate) fn commit_message(subject: &str, by: &ChangeBy) -> (String, String) {
    let subject = format!("{subject} (by {})", by.actor.label());
    let mut msg = subject.clone();
    if let Some(text) = by.sanitized_message() {
        msg.push_str("\n\n");
        msg.push_str(&text);
    }
    msg.push_str(&format!("\n\n{ACTOR_TRAILER}: {}\n", by.actor.as_str()));
    if let Some(credential) = &by.credential {
        msg.push_str(&format!("{CREDENTIAL_TRAILER}: {credential}\n"));
    }
    (subject, msg)
}

fn sanitize_message(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .take(MAX_MESSAGE_CHARS)
        .collect();
    // Keep the actor trailer ours: a line that looks like it is neutralised.
    let mut lines: Vec<_> = cleaned
        .lines()
        .map(|line| line.trim_end_matches([' ', '\t']))
        .map(|l| {
            if [ACTOR_TRAILER, CREDENTIAL_TRAILER].iter().any(|key| {
                l.trim_start()
                    .to_ascii_lowercase()
                    .starts_with(&key.to_ascii_lowercase())
            }) {
                format!("> {l}")
            } else {
                l.to_owned()
            }
        })
        .collect();
    // Match git commit --cleanup=whitespace so recovery compares the stored body.
    lines.dedup_by(|a, b| a.is_empty() && b.is_empty());
    lines.join("\n").trim().to_owned()
}

pub(crate) fn invalid_with_problems(
    what: impl Into<String>,
    problems: Vec<accord_plan::Problem>,
) -> Error {
    accord_plan::PlanError::invalid(what, problems).into()
}
