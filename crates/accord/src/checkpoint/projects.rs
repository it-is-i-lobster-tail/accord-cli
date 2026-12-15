//! Project paths are prerequisites. Only Accord task and integration
//! checkouts, identified by database records and registered by Git, travel.
use super::*;
use accord_core::{
    Kind, Record,
    record::{Candidate, Task},
};
use accord_worktree::{
    Repo,
    active::{self, Spec},
};
use files::git;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Project {
    id: String,
    pub(super) repo: PathBuf,
    branch: String,
    base: String,
    work: Vec<Checkout>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkout {
    name: String,
    spec: Spec,
    task_base: Option<String>,
}

fn component(value: &str) -> Result<&str> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("bad checkout identifier".into());
    }
    Ok(value)
}

fn key(id: &str) -> String {
    format!("engine.repository.{id}")
}

pub(super) fn capture(
    store: &Store,
    record: &Record,
    root: &Path,
    include: &mut BTreeSet<PathBuf>,
) -> Result<Project> {
    let objective = record.decode::<Objective>()?;
    let id = component(&record.id)?;
    let home = store.dir();
    let auth = trust::authorization(home, Path::new(&objective.repo_path))?;
    let pin = store.read(|tx| tx.get_meta(&key(id)))?;
    if pin.as_deref() != Some(auth.id.as_str()) {
        return Err(format!("no current repository identity for {id}").into());
    }
    let repo = Repo::open(&auth.root)?;
    if repo.path() != auth.root {
        return Err("unexpected project checkout".into());
    }
    let base = repo.head(&objective.base_branch)?;
    let work = home.join("worktrees").join(id);
    trust::check_worktree_location(home, &work)?;
    let records = store.read(|tx| tx.list_records(id, &[Kind::Task, Kind::Candidate]))?;
    let mut owned = BTreeSet::new();
    let mut tasks = BTreeMap::new();
    let mut expected = BTreeSet::new();
    for row in records {
        if row.kind == Kind::Task {
            let task = row.decode::<Task>()?;
            let name = format!("task-{}", component(&row.id)?);
            if !task.branch.is_empty()
                || !task.worktree.is_empty()
                || !task.candidate_commit.is_empty()
            {
                expected.insert(name.clone());
            }
            if !task.candidate_commit.is_empty() {
                owned.insert(task.candidate_commit);
            }
            tasks.insert(name, row.id);
        } else {
            let candidate = row.decode::<Candidate>()?;
            if !candidate.commit.is_empty() {
                expected.insert("integration".to_owned());
                owned.insert(candidate.commit);
            }
        }
    }
    // A parked implementer may have made edits before its first submission.
    // The project still has its branch even if the entire managed directory
    // disappeared. Check that evidence independently of the directory walk.
    let prefix = format!("refs/heads/accord/{id}/");
    for name in git(
        repo.path(),
        &["for-each-ref", "--format=%(refname)", &prefix],
    )?
    .lines()
    {
        let label = component(name.strip_prefix(&prefix).ok_or("unexpected branch")?)?;
        expected.insert(if label == "integration" {
            label.to_owned()
        } else {
            format!("task-{label}")
        });
    }
    for job in store.read(|tx| tx.list_jobs(id))? {
        if job.state == JobState::Waiting && job.kind == accord_core::JobKind::Implement {
            expected.insert(format!("task-{}", component(&job.subject_id)?));
        }
    }
    for name in expected {
        if !work.join(&name).is_dir() {
            return Err(format!("missing managed checkout {name} for {id}").into());
        }
    }
    let mut project = Project {
        id: id.to_owned(),
        repo: auth.root,
        branch: objective.base_branch,
        base,
        work: Vec::new(),
    };
    if !work.try_exists()? {
        return Ok(project);
    }
    let out = root.join("work").join(id);
    fs::create_dir_all(&out)?;
    let mut entries = fs::read_dir(&work)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "non-UTF8 worktree")?;
        if let Some(label) = name
            .strip_suffix(".origin")
            .or_else(|| name.strip_suffix(".base.json"))
        {
            if !work.join(component(label)?).is_dir() {
                return Err(format!("missing managed checkout {label} for {id}").into());
            }
            continue;
        }
        if name != "integration" && !name.starts_with("task-") {
            continue;
        }
        let task = tasks.get(&name);
        if name != "integration" && task.is_none() {
            return Err(format!("unowned task {name}").into());
        }
        let path = trust::require_worktree(home, &project.repo, &path)?;
        let origin = String::from_utf8(
            files::small(&path.with_extension("origin"), 128).map_err(|_| {
                format!("{name} has no recorded external base. Keep the original worktree intact.")
            })?,
        )?;
        let tip = accord_worktree::head_of(&path)?;
        let branch = format!("accord/{id}/{}", task.map_or("integration", String::as_str));
        let task_base = if task.is_some() {
            let data: Value =
                serde_json::from_slice(&files::small(&path.with_extension("base.json"), 1024)?)?;
            Some(data["base"].as_str().ok_or("missing task base")?.to_owned())
        } else {
            None
        };
        let mut dependencies = Vec::new();
        for oid in &owned {
            if oid != &tip && oid != &origin && accord_worktree::is_ancestor(&path, oid, &tip)? {
                dependencies.push(oid.clone());
            }
        }
        let merge_file = PathBuf::from(git(
            &path,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "MERGE_HEAD",
            ],
        )?);
        let mut merge_tips = Vec::new();
        if merge_file.try_exists()? {
            for oid in String::from_utf8(files::small(&merge_file, 4096)?)?.lines() {
                if !owned.contains(oid) {
                    return Err("merge includes an unknown commit".into());
                }
                merge_tips.push(oid.to_owned());
            }
        }
        let mut untracked = Vec::new();
        include.retain(|p| match p.strip_prefix(&path) {
            Ok(rel) => {
                untracked.push(rel.to_owned());
                false
            }
            Err(_) => true,
        });
        let spec = Spec {
            branch,
            tip,
            bases: vec![origin],
            dependencies,
            merge_tips,
            untracked,
        };
        active::capture(home, &project.repo, &path, &spec, &out.join(&name))?;
        project.work.push(Checkout {
            name,
            spec,
            task_base,
        });
    }
    Ok(project)
}

pub(super) fn replacements(
    home: &Path,
    projects: &[Project],
    args: &[String],
) -> Result<BTreeMap<PathBuf, trust::Authorization>> {
    let mut map = BTreeMap::new();
    for pair in args {
        let (old, new) = pair.split_once('=').ok_or("expected --project OLD=NEW")?;
        let original = Path::new(old)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(old));
        if !projects.iter().any(|p| p.repo == original) {
            return Err(format!("unknown original project {old}").into());
        }
        let auth = trust::authorization(home, Path::new(new))?;
        if projects.iter().any(|p| p.repo == auth.root) {
            return Err("use a separate project checkout for recovery".into());
        }
        if map.insert(original, auth).is_some() {
            return Err("duplicate project mapping".into());
        }
    }
    for p in projects {
        component(&p.id)?;
        let auth = map
            .get(&p.repo)
            .ok_or_else(|| format!("supply --project {}=NEW for {}", p.repo.display(), p.id))?;
        let repo = Repo::open(&auth.root)?;
        if repo.path() != auth.root || repo.head(&p.branch)? != p.base {
            return Err(format!("{} needs the recorded base {}", p.id, p.base).into());
        }
        for w in &p.work {
            component(&w.name)?;
            let label = w.name.strip_prefix("task-").unwrap_or(&w.name);
            if w.spec.branch != format!("accord/{}/{label}", p.id) || w.spec.bases.is_empty() {
                return Err("invalid managed branch".into());
            }
            if repo.branch_exists(&w.spec.branch)? {
                return Err(format!("destination branch {} already exists", w.spec.branch).into());
            }
            for oid in &w.spec.bases {
                if !accord_worktree::commit_exists(repo.path(), oid)? {
                    return Err(format!("missing prerequisite commit {oid}").into());
                }
            }
        }
    }
    Ok(map)
}

pub(super) fn restore(
    store: &Store,
    dir: &Path,
    p: &Project,
    auth: &trust::Authorization,
) -> Result<()> {
    if &trust::authorization(store.dir(), &auth.root)? != auth {
        return Err("project identity changed during restore".into());
    }
    let dest = store.dir().join("worktrees").join(&p.id);
    trust::check_worktree_location(store.dir(), &dest)?;
    if !p.work.is_empty() {
        fs::create_dir_all(&dest)?;
    }
    for w in &p.work {
        let path = dest.join(&w.name);
        let src = dir.join("work").join(&p.id).join(&w.name);
        active::restore(store.dir(), &auth.root, &path, &w.spec, &src)?;
        if w.name == "integration" {
            config::write_file_atomic(&path.with_extension("restored"), w.spec.tip.as_bytes())?;
        }
        config::write_file_atomic(&path.with_extension("origin"), w.spec.bases[0].as_bytes())?;
        if let Some(base) = &w.task_base {
            config::write_file_atomic(
                &path.with_extension("base.json"),
                &serde_json::to_vec(&json!({"base":base}))?,
            )?;
        }
    }
    store.write(|tx| -> Result<()> {
        let mut obj = tx.get_record(&p.id)?;
        if obj.kind != Kind::Objective || obj.data["repo_path"] != json!(p.repo) {
            return Err("objective differs from its checkpoint".into());
        }
        obj.data["repo_path"] = json!(auth.root);
        obj.data["status_reason"] =
            json!("Restored checkpoint. Inspect settings and task edits before resuming.");
        tx.set_meta(&key(&p.id), &auth.id)?;
        // A normal paused objective can still run its manager. A recovered
        // objective must remain entirely idle until the owner resumes it.
        tx.set_meta(&format!("engine.restored.{}", p.id), "paused")?;
        tx.update_record(
            &p.id,
            Some(obj.rev),
            ObjectiveState::Paused.as_str(),
            Some(&obj.data),
            "user",
            &format!("restore:{}", accord_core::ids::new_uuid()),
        )?;
        for mut assignment in tx.list_assignments(&p.id)? {
            assignment.session_id.clear();
            tx.update_assignment(&assignment)?;
        }
        for mut job in tx.list_jobs(&p.id)? {
            if job.state == JobState::Queued {
                job.state = JobState::Cancelled;
                job.error = "paused for checkpoint restore".into();
                tx.update_job(&job)?;
            }
        }
        Ok(())
    })
}
