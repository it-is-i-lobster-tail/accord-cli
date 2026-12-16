//! Workspace preparation per job kind, the
//! service's [`WorkspaceInspector`] over the task and integration
//! worktrees, and what recovery observes in an interrupted attempt's
//! workspace.
//!
//! Layout under the data directory:
//! `worktrees/<objective>/task-<task>` (+ `task-<task>.base.json`),
//! `integration`, `review-<task>`, `verify-<candidate>`, `read-<assignment>`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use std::sync::{Mutex, PoisonError};

use accord_core::record::{Objective, TaskCommit, TaskState};
use accord_core::{
    Error, IntegrationOutcome, IntegrationRequest, JobKind, ObservedCommit, Persona, Result,
    WorkspaceInspector, WorkspaceRef,
};
use accord_provider::Access;
use accord_worktree as wt;

use crate::context::{JobContext, topo_tasks};

/// Committer e-mail of everything the service commits.
pub const AUTHOR_EMAIL: &str = "accord@localhost";
/// Author of commits the inspector makes in a task worktree.
pub const IMPLEMENTER_AUTHOR: &str = "Accord implementer";
/// Author of commits the inspector makes in the integration worktree.
pub const INTEGRATOR_AUTHOR: &str = "Accord integrator";

/// Paths of the worktrees under the data directory.
#[derive(Debug, Clone)]
pub(crate) struct Layout {
    pub(crate) data_dir: PathBuf,
}

impl Layout {
    // A task's Git base may later become an internal dependency merge.
    // Keep its original project prerequisite separate for offline recovery.
    fn record_origin(&self, dir: &Path, external: &str) -> Result<()> {
        let marker = dir.with_extension("origin");
        accord_core::storage::check(&marker)?;
        accord_core::config::write_file_atomic(&marker, external.as_bytes())
    }

    fn open_repository(&self, repo: &Path) -> Result<wt::Repo> {
        let auth = accord_core::trust::authorization(&self.data_dir, repo)?;
        let git = wt::Repo::open(&auth.root).map_err(wt_err("open repository"))?;
        if git.path() != auth.root
            || accord_core::trust::authorization(&self.data_dir, git.path())? != auth
        {
            return Err(Error::forbidden(
                "repository identity changed while resolving its Git root",
            ));
        }
        Ok(git)
    }

    /// Confirm the destination is managed. Existing linked checkouts must
    /// still belong to the repository before Git can reuse or remove them.
    fn prepare_checkout(&self, repo: &Path, dir: &Path) -> Result<()> {
        accord_core::trust::check_worktree_location(&self.data_dir, dir)?;
        if dir.exists() {
            let empty = std::fs::read_dir(dir)
                .map_err(|e| Error::invalid(format!("{}: {e}", dir.display())))?
                .next()
                .is_none();
            if !empty {
                accord_core::trust::require_worktree(&self.data_dir, repo, dir)?;
            }
        }
        Ok(())
    }

    pub(crate) fn require_checkout(&self, repo: &Path, dir: &Path) -> Result<()> {
        accord_core::trust::require_worktree(&self.data_dir, repo, dir).map(|_| ())
    }

    pub(crate) fn obj_dir(&self, obj: &str) -> PathBuf {
        self.data_dir.join("worktrees").join(obj)
    }
    pub(crate) fn task_dir(&self, obj: &str, task: &str) -> PathBuf {
        self.obj_dir(obj).join(format!("task-{task}"))
    }
    pub(crate) fn task_base_file(&self, obj: &str, task: &str) -> PathBuf {
        self.obj_dir(obj).join(format!("task-{task}.base.json"))
    }
    pub(crate) fn integration_dir(&self, obj: &str) -> PathBuf {
        self.obj_dir(obj).join("integration")
    }
    pub(crate) fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// The base commit recorded when the task worktree was first prepared
    /// (`""` if none).
    pub(crate) fn read_task_base(&self, obj: &str, task: &str) -> Result<String> {
        let p = self.task_base_file(obj, task);
        let b = match std::fs::read(&p) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
            Err(e) => return Err(Error::internal(format!("read {}: {e}", p.display()))),
        };
        let v: serde_json::Value = serde_json::from_slice(&b)
            .map_err(|e| Error::internal(format!("parse {}: {e}", p.display())))?;
        Ok(v["base"].as_str().unwrap_or_default().to_owned())
    }

    pub(crate) fn write_task_base(&self, obj: &str, task: &str, base: &str) -> Result<()> {
        let p = self.task_base_file(obj, task);
        let b = serde_json::to_vec(&serde_json::json!({ "base": base }))
            .map_err(|e| Error::internal(format!("encode task base: {e}")))?;
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| Error::internal(format!("create {}: {e}", dir.display())))?;
        }
        accord_core::config::write_file_atomic(&p, &b)
    }
}

pub(crate) fn task_branch(obj: &str, task: &str) -> String {
    format!("accord/{obj}/{task}")
}

pub(crate) fn integration_branch(obj: &str) -> String {
    format!("accord/{obj}/integration")
}

fn author_name(p: Persona, provider: &str) -> String {
    format!("Accord {p} ({provider})")
}

fn wt_err(context: &str) -> impl FnOnce(wt::Error) -> Error + '_ {
    move |e| Error::internal(format!("{context}: {e}"))
}

// ---------------------------------------------------------------- shell policy

const SHELL_BUILD_TEST: &[&str] = &[
    "go build",
    "go test",
    "go vet",
    "go run",
    "gofmt",
    "make",
    "npm test",
    "npm run",
    "npm ci",
    "npx",
    "yarn",
    "pnpm",
    "cargo build",
    "cargo test",
    "cargo run",
    "cargo check",
    "pytest",
    "python -m pytest",
    "python3 -m pytest",
    "swift build",
    "swift test",
    "xcodebuild",
    "./gradlew",
    "gradle",
    "mvn",
    "bundle exec",
    "rake",
];
const SHELL_GIT_READ: &[&str] = &["git status", "git diff", "git log", "git show"];
const SHELL_GIT_COMMIT: &[&str] = &["git add", "git commit"];

/// The allowed shell prefixes for a persona (empty for read-only personas:
/// adapters allow read-only inspection commands).
pub(crate) fn shell_policy(p: Persona) -> Vec<String> {
    let lists: &[&[&str]] = match p {
        Persona::Implementer => &[SHELL_BUILD_TEST, SHELL_GIT_READ, SHELL_GIT_COMMIT],
        Persona::Integrator => &[
            SHELL_BUILD_TEST,
            SHELL_GIT_READ,
            SHELL_GIT_COMMIT,
            &["git merge"],
        ],
        Persona::Reviewer | Persona::Tester => &[SHELL_BUILD_TEST, SHELL_GIT_READ],
        _ => &[],
    };
    lists
        .iter()
        .flat_map(|l| l.iter().map(|s| (*s).to_owned()))
        .collect()
}

// ---------------------------------------------------------------- workspace

/// The prepared working directory of one attempt.
#[derive(Debug, Clone, Default)]
pub(crate) struct Workspace {
    pub(crate) dir: PathBuf,
    pub(crate) access: Access,
    pub(crate) allow_shell: Vec<String>,
    pub(crate) env: BTreeMap<String, String>,

    pub(crate) branch: String,
    /// implement/review: the task's base commit; integrate: the base head.
    pub(crate) base: String,
    /// review/verify/read-only: the commit checked out.
    pub(crate) commit: String,

    /// integrate: approved task commits in dependency order.
    pub(crate) approved: Vec<TaskCommit>,
    /// integrate: commits merged by the executor.
    pub(crate) merged: Vec<String>,
    /// integrate: merge conflicts left to the integrator.
    pub(crate) conflicts: Vec<String>,

    pub(crate) env_name: String,
    pub(crate) env_desc: String,
    /// review: `git diff --stat base..candidate`.
    pub(crate) diff_stat: String,
    /// Setup runs asynchronously under the job deadline.
    pub(crate) setup: Vec<String>,

    /// Disposable checkout (review): removed after the run.
    pub(crate) remove_after: bool,
}

/// The verification environment of an objective.
pub(crate) fn verification_env(
    od: &Objective,
    cfg: &accord_core::Config,
) -> (String, accord_core::config::VerificationEnv) {
    let name = accord_core::config::verification_env_name(od.overrides.as_ref()).to_owned();
    let env = cfg
        .verification_envs
        .get(&name)
        .cloned()
        .unwrap_or_default();
    (name, env)
}

/// What the executor tells the inspector about an integration it prepared:
/// the commits the integration HEAD must contain.
#[derive(Debug, Clone, Default)]
pub(crate) struct IntegrationPlan {
    pub(crate) base: String,
    pub(crate) commits: Vec<TaskCommit>,
}

/// Builds the attempt's workspace according to its job kind. Every step is
/// safe to repeat (recovery may run it again over a half-prepared
/// workspace). An `Err` is retryable.
pub(crate) fn prepare(
    layout: &Layout,
    insp: &InspectorState,
    jc: &JobContext<'_>,
) -> std::result::Result<Workspace, String> {
    let od = jc.obj();
    let repo = layout
        .open_repository(Path::new(&od.repo_path))
        .map_err(|e| e.message)?;
    let root = repo.path();
    let base_branch = if od.base_branch.is_empty() {
        repo.current_branch()
            .ok()
            .flatten()
            .unwrap_or_else(|| "HEAD".to_owned())
    } else {
        od.base_branch.clone()
    };
    let base_head = repo
        .head(&base_branch)
        .map_err(|e| format!("resolve base branch {base_branch:?}: {e}"))?;
    let obj = jc.job.objective_id.as_str();
    let (env_name, env) = verification_env(od, &jc.cfg);
    let mut ws = Workspace {
        allow_shell: shell_policy(jc.persona),
        env_name,
        env_desc: env.description.clone(),
        ..Workspace::default()
    };

    match jc.job.kind {
        JobKind::Implement => {
            let t = jc.task.as_ref().ok_or("implement job without a task")?;
            let tid = t.rec.id.as_str();
            ws.dir = layout.task_dir(obj, tid);
            layout
                .prepare_checkout(root, &ws.dir)
                .map_err(|e| e.message)?;
            ws.branch = task_branch(obj, tid);
            ws.access = Access::WorkspaceWrite;
            // Task.base_commit is set by the coordinator for a task that must
            // start from a specific commit (a corrective task starts from the
            // failing candidate) and by task.submit afterwards; otherwise the
            // base recorded at first preparation is used.
            let mut base = t.data.base_commit.clone();
            if base.is_empty() {
                base = layout
                    .read_task_base(obj, tid)
                    .map_err(|e| format!("read task base: {}", e.message))?;
            }
            if base.is_empty() {
                // First run: start from the base branch and build on the
                // approved commits of the dependencies.
                repo.ensure_task(&ws.dir, &ws.branch, &base_head)
                    .map_err(|e| format!("task worktree: {e}"))?;
                if wt::head_of(&ws.dir).map_err(|e| e.to_string())? == base_head {
                    layout
                        .record_origin(&ws.dir, &base_head)
                        .map_err(|e| e.message)?;
                }
                let deps = dep_commits(jc, t)?;
                if !deps.is_empty() {
                    wt::merge(
                        &ws.dir,
                        &deps,
                        &author_name(jc.persona, &jc.asg.provider),
                        AUTHOR_EMAIL,
                    )
                    .map_err(|e| format!("merge dependency commits into task worktree: {e}"))?;
                }
                base = wt::head_of(&ws.dir).map_err(|e| e.to_string())?;
            } else {
                // Corrective tasks can begin directly at an integration
                // candidate. Keep the external prerequisite, not that
                // unpushed candidate, as the recovery boundary.
                let new_task = !repo.branch_exists(&ws.branch).map_err(|e| e.to_string())?;
                repo.ensure_task(&ws.dir, &ws.branch, &base)
                    .map_err(|e| format!("task worktree: {e}"))?;
                if new_task
                    && wt::is_ancestor(&ws.dir, &base_head, &base).map_err(|e| e.to_string())?
                {
                    layout
                        .record_origin(&ws.dir, &base_head)
                        .map_err(|e| e.message)?;
                }
                // The base file is a requirement, never proof of a successful merge.
                if let Some(files) = wt::prepare_resolution(
                    &ws.dir,
                    &base,
                    &author_name(jc.persona, &jc.asg.provider),
                    AUTHOR_EMAIL,
                )
                .map_err(|e| format!("prepare requested task base: {e}"))?
                {
                    ws.conflicts.push(format!("A merge of {base} is in progress. Resolve remaining conflicts ({}) preserving both sides, git add resolved files and finish with git commit. Do not abort the merge.",files.join(", ")));
                }
            }
            layout
                .write_task_base(obj, tid, &base)
                .map_err(|e| format!("record required task base: {}", e.message))?;
            ws.base = base;
        }
        JobKind::Review => {
            let t = jc.task.as_ref().ok_or("review job without a task")?;
            let tid = t.rec.id.as_str();
            ws.dir = layout.obj_dir(obj).join(format!("review-{tid}"));
            layout
                .prepare_checkout(root, &ws.dir)
                .map_err(|e| e.message)?;
            ws.commit.clone_from(&t.data.candidate_commit);
            ws.access = Access::WorkspaceWrite; // disposable: reviewers build and test
            ws.remove_after = true;
            repo.remove(&ws.dir)
                .map_err(|e| format!("reset review checkout: {e}"))?;
            repo.ensure_detached(&ws.dir, &ws.commit)
                .map_err(|e| format!("review checkout: {e}"))?;
            ws.base.clone_from(&t.data.base_commit);
            if ws.base.is_empty() {
                ws.base = layout.read_task_base(obj, tid).unwrap_or_default();
            }
            if ws.base.is_empty() {
                ws.base.clone_from(&base_head);
            }
            ws.diff_stat = match wt::diff_stat(repo.path(), &ws.base, &ws.commit) {
                Ok(s) => s,
                Err(e) => format!("(diff stat unavailable: {e})"),
            };
        }
        JobKind::Integrate => {
            ws.dir = layout.integration_dir(obj);
            layout
                .prepare_checkout(root, &ws.dir)
                .map_err(|e| e.message)?;
            ws.branch = integration_branch(obj);
            ws.access = Access::WorkspaceWrite;
            ws.base.clone_from(&base_head);
            repo.ensure_integration(&ws.dir, &ws.branch, &base_head)
                .map_err(|e| format!("integration worktree: {e}"))?;
            layout
                .record_origin(&ws.dir, &base_head)
                .map_err(|e| e.message)?;
            ws.approved = approved_task_commits(jc)?;
            let author = author_name(Persona::Integrator, &jc.asg.provider);
            for tc in &ws.approved {
                match wt::merge(
                    &ws.dir,
                    std::slice::from_ref(&tc.commit),
                    &author,
                    AUTHOR_EMAIL,
                ) {
                    Ok(()) => ws.merged.push(tc.commit.clone()),
                    Err(wt::Error::Conflict { files, .. }) => ws.conflicts.push(format!(
                        "task {} commit {} conflicts in: {}",
                        tc.task_id,
                        tc.commit,
                        files.join(", ")
                    )),
                    Err(e) => {
                        return Err(format!(
                            "merge task {} commit {}: {e}",
                            tc.task_id, tc.commit
                        ));
                    }
                }
            }
            insp.set_integration(
                obj,
                IntegrationPlan {
                    base: base_head.clone(),
                    commits: ws.approved.clone(),
                },
            );
        }
        JobKind::Verify => {
            let c = jc
                .candidate
                .as_ref()
                .ok_or("verify job without a candidate")?;
            ws.remove_after = true;
            ws.dir = layout.obj_dir(obj).join(format!("verify-{}", c.rec.id));
            layout
                .prepare_checkout(root, &ws.dir)
                .map_err(|e| e.message)?;
            ws.commit.clone_from(&c.data.commit);
            ws.access = Access::WorkspaceWrite;
            repo.remove(&ws.dir)
                .map_err(|e| format!("reset verify worktree: {e}"))?;
            repo.ensure_detached(&ws.dir, &c.data.commit)
                .map_err(|e| format!("verify worktree: {e}"))?;
            ws.env.clone_from(&env.env);
            ws.setup = env.setup;
        }
        JobKind::Research
        | JobKind::Design
        | JobKind::Challenge
        | JobKind::Plan
        | JobKind::PlanCheck
        | JobKind::Select
        | JobKind::Custom
        | JobKind::CustomCheck
        | JobKind::Supply
        | JobKind::Consult
        | JobKind::Manage => {
            ws.remove_after = true;
            ws.dir = layout.obj_dir(obj).join(format!("read-{}", jc.asg.id));
            layout
                .prepare_checkout(root, &ws.dir)
                .map_err(|e| e.message)?;
            ws.commit.clone_from(&base_head);
            ws.access = Access::ReadOnly;
            repo.ensure_detached(&ws.dir, &base_head)
                .map_err(|e| format!("read-only checkout: {e}"))?;
        }
    }
    layout
        .require_checkout(root, &ws.dir)
        .map_err(|e| e.message)?;
    Ok(ws)
}

/// Discards a disposable checkout.
pub(crate) fn cleanup(
    engine: &accord_engine::Engine,
    layout: &Layout,
    objective: &str,
    ws: &Workspace,
) {
    if !ws.remove_after {
        return;
    }
    let repo_path = match engine.authorized_repository(objective) {
        Ok(repo) => repo,
        Err(e) => {
            tracing::warn!(dir = %ws.dir.display(), error = %e, "leaving disposable checkout in place");
            return;
        }
    };
    if let Err(e) = layout.require_checkout(&repo_path, &ws.dir) {
        tracing::warn!(dir = %ws.dir.display(), error = %e, "leaving disposable checkout in place");
        return;
    }
    if let Ok(repo) = layout.open_repository(&repo_path)
        && let Err(e) = repo.remove(&ws.dir)
    {
        tracing::warn!(dir = %ws.dir.display(), err = %e, "remove disposable checkout");
    }
}

/// The approved commits of `t`'s dependencies, in dependency order.
fn dep_commits(
    jc: &JobContext<'_>,
    t: &accord_board::Task,
) -> std::result::Result<Vec<String>, String> {
    if t.data.deps.is_empty() {
        return Ok(Vec::new());
    }
    let deps: Vec<accord_board::Task> = jc
        .board
        .tasks()
        .iter()
        .filter(|r| t.data.deps.contains(&r.rec.id))
        .cloned()
        .collect();
    let ordered = topo_tasks(&deps).map_err(|e| e.message)?;
    let mut out = Vec::with_capacity(ordered.len());
    for d in ordered {
        if d.state != TaskState::Approved || d.data.candidate_commit.is_empty() {
            return Err(format!(
                "dependency task {} is {} without an approved commit",
                d.rec.id, d.state
            ));
        }
        out.push(d.data.candidate_commit.clone());
    }
    Ok(out)
}

/// The approved task commits to integrate, in dependency order.
fn approved_task_commits(jc: &JobContext<'_>) -> std::result::Result<Vec<TaskCommit>, String> {
    let tasks: Vec<accord_board::Task> = jc
        .board
        .tasks()
        .iter()
        .filter(|t| t.state == TaskState::Approved)
        .cloned()
        .collect();
    let ordered = topo_tasks(&tasks).map_err(|e| e.message)?;
    let mut out = Vec::with_capacity(ordered.len());
    for t in ordered {
        if t.data.candidate_commit.is_empty() {
            return Err(format!(
                "approved task {} has no candidate commit",
                t.rec.id
            ));
        }
        out.push(TaskCommit {
            task_id: t.rec.id.clone(),
            rev: t.rec.rev,
            commit: t.data.candidate_commit.clone(),
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------- recovery

/// Describes what an interrupted attempt left behind. It only reads:
/// commits and uncommitted work stay so the retry (which resumes the same
/// session in the same worktree) can build on them.
pub(crate) fn observe_effects(
    layout: &Layout,
    repo: &Path,
    kind: JobKind,
    obj: &str,
    task: Option<(&str, &str)>,
) -> String {
    match kind {
        JobKind::Implement => {
            let Some((tid, task_base)) = task else {
                return "task unknown; no worktree inspected".into();
            };
            let dir = layout.task_dir(obj, tid);
            if !dir.exists() {
                return format!(
                    "task worktree {} does not exist; no external effects",
                    dir.display()
                );
            }
            if let Err(e) = layout.require_checkout(repo, &dir) {
                return e.message;
            }
            let head = match wt::head_of(&dir) {
                Ok(h) => h,
                Err(e) => {
                    return format!(
                        "task worktree {} unreadable ({e}); left untouched",
                        dir.display()
                    );
                }
            };
            let mut base = task_base.to_owned();
            if base.is_empty() {
                base = layout.read_task_base(obj, tid).unwrap_or_default();
            }
            let mut s = if base.is_empty() {
                format!(
                    "task worktree HEAD is {head} (base unknown); commits kept, session will resume"
                )
            } else if head != base {
                format!(
                    "worktree HEAD moved from {base} to {head}; commits kept, session will resume"
                )
            } else {
                format!("worktree HEAD still at base {base}; no commits")
            };
            if wt::is_dirty(&dir).unwrap_or(false) {
                s.push_str("; uncommitted changes kept in the worktree");
            }
            s
        }
        JobKind::Integrate => {
            let dir = layout.integration_dir(obj);
            if let Err(e) = layout.require_checkout(repo, &dir) {
                return e.message;
            }
            match wt::head_of(&dir) {
                Ok(head) => format!(
                    "integration worktree at {head}; it is rebuilt from the base branch on retry (branch kept until then)"
                ),
                Err(_) => "no integration worktree state to inspect".into(),
            }
        }
        JobKind::Review | JobKind::Verify => {
            "disposable checkout; any changes in it are discarded on retry".into()
        }
        _ => "read-only workspace; no external effects".into(),
    }
}

// ---------------------------------------------------------------- inspector

/// State shared by the scheduler and its [`WorkspaceInspector`].
#[derive(Debug)]
pub(crate) struct InspectorState {
    pub(crate) layout: Layout,
    integrations: Mutex<HashMap<String, IntegrationPlan>>,
}

impl InspectorState {
    pub(crate) fn new(layout: Layout) -> Self {
        InspectorState {
            layout,
            integrations: Mutex::new(HashMap::new()),
        }
    }

    fn set_integration(&self, obj: &str, plan: IntegrationPlan) {
        self.integrations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(obj.to_owned(), plan);
    }

    fn integration(&self, obj: &str) -> Option<IntegrationPlan> {
        self.integrations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(obj)
            .cloned()
    }
}

/// The scheduler's [`WorkspaceInspector`]: commits whatever is uncommitted
/// in the worktree and reads HEAD. Synchronous, quick (a few `git` calls),
/// never touches the engine or store, idempotent.
pub(crate) struct Inspector(pub(crate) std::sync::Arc<InspectorState>);

impl WorkspaceInspector for Inspector {
    fn observe_task(
        &self,
        repo: &Path,
        objective_id: &str,
        task_id: &str,
    ) -> Result<ObservedCommit> {
        let l = &self.0.layout;
        let dir = l.task_dir(objective_id, task_id);
        if !dir.is_dir() {
            return Err(Error::not_found(format!("no worktree for task {task_id}")));
        }
        l.require_checkout(repo, &dir)?;
        let base = l.read_task_base(objective_id, task_id)?;
        if base.is_empty() {
            return Err(Error::conflict("missing required task base"));
        }
        let (head, _) = wt::commit_all(
            &dir,
            &format!("accord: uncommitted work of task {task_id}"),
            IMPLEMENTER_AUTHOR,
            AUTHOR_EMAIL,
        )
        .map_err(wt_err("commit task worktree"))?;
        if !wt::is_ancestor(&dir, &base, &head).map_err(wt_err("check task ancestry"))? {
            return Err(Error::conflict(
                "task HEAD does not include the required base",
            ));
        }
        Ok(ObservedCommit {
            base,
            head,
            branch: task_branch(objective_id, task_id),
        })
    }

    fn integrate(&self, req: &IntegrationRequest) -> Result<IntegrationOutcome> {
        let repo = self.0.layout.open_repository(Path::new(&req.repo_path))?;
        let root = repo.path();
        let base_branch = if req.base_branch.is_empty() {
            repo.current_branch()
                .ok()
                .flatten()
                .unwrap_or_else(|| "HEAD".to_owned())
        } else {
            req.base_branch.clone()
        };
        let base_head = repo
            .head(&base_branch)
            .map_err(wt_err("resolve base branch"))?;
        let obj = req.objective_id.as_str();
        let dir = self.0.layout.integration_dir(obj);
        self.0.layout.prepare_checkout(root, &dir)?;
        let branch = integration_branch(obj);
        repo.ensure_integration(&dir, &branch, &base_head)
            .map_err(wt_err("integration worktree"))?;
        self.0.layout.record_origin(&dir, &base_head)?;
        self.0.layout.require_checkout(root, &dir)?;
        for (task_id, commit) in &req.tasks {
            match wt::merge(
                &dir,
                std::slice::from_ref(commit),
                INTEGRATOR_AUTHOR,
                AUTHOR_EMAIL,
            ) {
                Ok(()) => {}
                Err(wt::Error::Conflict { files, .. }) => {
                    let head = wt::head_of(&dir).map_err(wt_err("read integration HEAD"))?;
                    return Ok(IntegrationOutcome::Conflict {
                        task_id: task_id.clone(),
                        commit: head,
                        branch,
                        detail: format!("Conflicting files: {}", files.join(", ")),
                    });
                }
                Err(e) => {
                    return Err(Error::internal(format!(
                        "merge task {task_id} commit {commit}: {e}"
                    )));
                }
            }
        }
        let head = wt::head_of(&dir).map_err(wt_err("read integration HEAD"))?;
        Ok(IntegrationOutcome::Merged {
            commit: head,
            branch,
        })
    }

    fn file_exists(&self, ws: &WorkspaceRef, file: &str) -> Result<Option<bool>> {
        let l = &self.0.layout;
        let dir = match ws.kind {
            JobKind::Implement => l.task_dir(&ws.objective_id, &ws.subject_id),
            JobKind::Integrate => l.integration_dir(&ws.objective_id),
            JobKind::Verify => l
                .obj_dir(&ws.objective_id)
                .join(format!("verify-{}", ws.subject_id)),
            JobKind::Review => l
                .obj_dir(&ws.objective_id)
                .join(format!("review-{}", ws.subject_id)),
            _ => {
                let read = l
                    .obj_dir(&ws.objective_id)
                    .join(format!("read-{}", ws.assignment_id));
                if read.is_dir() {
                    read
                } else {
                    PathBuf::from(&ws.repo_path)
                }
            }
        };
        if !dir.is_dir() {
            if ws.kind == JobKind::Verify {
                return Err(Error::gate("verification checkout unavailable"));
            }
            return Ok(None);
        }
        let repo = Path::new(&ws.repo_path);
        if dir == repo {
            accord_core::trust::require(&l.data_dir, repo)?;
        } else {
            l.require_checkout(repo, &dir)?;
        }
        let rel = Path::new(file);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Ok(Some(false));
        }
        Ok(Some(dir.join(rel).exists()))
    }

    fn commit_exists(&self, repo_path: &str, commit: &str) -> Result<Option<bool>> {
        let root = accord_core::trust::require(&self.0.layout.data_dir, Path::new(repo_path))?;
        wt::commit_exists(root, commit)
            .map(Some)
            .map_err(wt_err("look up commit"))
    }

    fn commits_exist(&self, repo_path: &str, commits: &[String]) -> Result<Vec<Option<bool>>> {
        let root = accord_core::trust::require(&self.0.layout.data_dir, Path::new(repo_path))?;
        wt::commits_exist(root, commits)
            .map(|found| found.into_iter().map(Some).collect())
            .map_err(wt_err("look up commits"))
    }

    fn changed_files(
        &self,
        repo_path: &str,
        base: &str,
        head: &str,
    ) -> Result<Option<Vec<String>>> {
        if base.is_empty() || head.is_empty() {
            return Ok(None);
        }
        let root = accord_core::trust::require(&self.0.layout.data_dir, Path::new(repo_path))?;
        match wt::changed_files(root, base, head) {
            Ok(f) => Ok(Some(f)),
            Err(_) => Ok(None),
        }
    }

    fn observe_integration(&self, repo: &Path, objective_id: &str) -> Result<ObservedCommit> {
        let dir = self.0.layout.integration_dir(objective_id);
        if !dir.is_dir() {
            return Err(Error::not_found(format!(
                "no integration worktree for objective {objective_id}"
            )));
        }
        self.0.layout.require_checkout(repo, &dir)?;
        let (head, _) = wt::commit_all(
            &dir,
            "accord: uncommitted integration work",
            INTEGRATOR_AUTHOR,
            AUTHOR_EMAIL,
        )
        .map_err(wt_err("commit integration worktree"))?;
        let plan = self.0.integration(objective_id).unwrap_or_default();
        let mut missing = Vec::new();
        for tc in &plan.commits {
            if !wt::is_ancestor(&dir, &tc.commit, &head).map_err(wt_err("check task commit"))? {
                missing.push(format!("{}@{}", tc.task_id, tc.commit));
            }
        }
        if !missing.is_empty() {
            return Err(Error::gate(format!(
                "integration HEAD {head} does not contain approved task commits: {}; merge them (git merge <commit>) and commit",
                missing.join(", ")
            )));
        }
        Ok(ObservedCommit {
            base: plan.base,
            head,
            branch: integration_branch(objective_id),
        })
    }
}
