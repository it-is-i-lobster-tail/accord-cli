//! [`MemoryBackend`]: an in-memory configuration repository with history,
//! for tests and the `accord-ui-dev` binary.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Mutex, MutexGuard},
};

use accord_plan::{PlanEntry, PlanOrigin, SelectorSpec};
use async_trait::async_trait;
use serde_json::Value;
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    PreviewLimits,
    backend::{BackendError, BackendResult, ConfigBackend},
    diff, schema,
    server::valid_name,
    types::{
        ChangeNote, Commit, CommitDiff, Document, PhaseSummary, PlanSource, PlanSummary, Preview,
        PreviewRequest, Problem, ProfileInfo, Saved, Schemas, Skill, SkillSummary, Validation,
    },
    validate::{self, Context},
};

const SELECTOR: &str = "selector.yaml";
const PROJECTS: &str = "projects.yaml";

const SELECTOR_TEMPLATE: &str =
    "version: 1\nmode: fixed\ndefault_plan: full\ndefault_difficulty: medium\n";
const PROJECTS_TEMPLATE: &str = "version: 1\nprojects: []\n";

fn plan_path(name: &str) -> String {
    format!("plans/{name}.yaml")
}

fn skill_path(name: &str) -> String {
    format!("skills/{name}/SKILL.md")
}

type Tree = BTreeMap<String, String>;

/// (hours after the first commit, author, message, files written)
type DemoStep = (
    i64,
    &'static str,
    &'static str,
    Vec<(&'static str, &'static str)>,
);

#[derive(Debug, Clone)]
struct CommitRec {
    id: String,
    time: OffsetDateTime,
    author: String,
    message: String,
    files: Vec<String>,
    /// The whole repository after this commit.
    tree: Tree,
}

#[derive(Debug, Default)]
struct Repo {
    tree: Tree,
    /// Oldest first.
    commits: Vec<CommitRec>,
}

impl Repo {
    fn head(&self) -> Option<&CommitRec> {
        self.commits.last()
    }

    /// Record `tree` as a new commit. Returns the head unchanged when
    /// nothing differs.
    fn commit(&mut self, tree: Tree, author: &str, message: &str, time: OffsetDateTime) -> String {
        let parent = self.head().map(|c| c.tree.clone()).unwrap_or_default();
        let files: Vec<String> = parent
            .keys()
            .chain(tree.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|k| parent.get(*k) != tree.get(*k))
            .cloned()
            .collect();
        if files.is_empty()
            && let Some(h) = self.head()
        {
            return h.id.clone();
        }
        let mut h = Sha256::new();
        h.update(self.head().map(|c| c.id.as_str()).unwrap_or_default());
        h.update(author);
        h.update(message);
        h.update(time.unix_timestamp_nanos().to_le_bytes());
        for (k, v) in &tree {
            h.update(k);
            h.update([0]);
            h.update(v);
            h.update([0]);
        }
        let id = hex::encode(&h.finalize()[..20]);
        self.tree = tree.clone();
        self.commits.push(CommitRec {
            id: id.clone(),
            time,
            author: author.to_owned(),
            message: message.to_owned(),
            files,
            tree,
        });
        id
    }

    fn find(&self, id: &str) -> BackendResult<usize> {
        let hits: Vec<usize> = self
            .commits
            .iter()
            .enumerate()
            .filter(|(_, c)| c.id.starts_with(id))
            .map(|(i, _)| i)
            .collect();
        match hits.as_slice() {
            [i] => Ok(*i),
            [] => Err(BackendError::NotFound(format!("no commit {id}"))),
            _ => Err(BackendError::BadRequest(format!(
                "commit id {id} is ambiguous"
            ))),
        }
    }
}

/// An in-memory configuration repository: built-in plans, user files, a
/// commit history (with fake earlier commits when seeded) and a profile list.
/// Documents use the same plan validator and resolver as the daemon.
#[derive(Debug)]
pub struct MemoryBackend {
    builtins: BTreeMap<String, String>,
    profiles: Vec<ProfileInfo>,
    guide: String,
    repo: Mutex<Repo>,
}

fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

fn author_of(note: &ChangeNote) -> String {
    format!("{} ({})", note.author, note.via)
}

fn subject(note: &ChangeNote, default: String) -> String {
    note.message.clone().unwrap_or(default)
}

impl MemoryBackend {
    /// An empty repository with the given built-in plans (name → YAML) and
    /// profiles.
    pub fn new(builtins: BTreeMap<String, String>, profiles: Vec<ProfileInfo>) -> Self {
        Self {
            builtins,
            profiles,
            guide: include_str!("demo/guide.md").to_owned(),
            repo: Mutex::new(Repo::default()),
        }
    }

    /// Built-in plans `full`, `standard`, `quick` and `planning` as shipped with this
    /// crate's demo data.
    pub fn demo_builtins() -> BTreeMap<String, String> {
        [
            ("full", include_str!("demo/full.yaml")),
            ("standard", include_str!("demo/standard.yaml")),
            ("quick", include_str!("demo/quick.yaml")),
            ("planning", accord_plan::builtin::PLANNING),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
    }

    /// Demo profiles.
    pub fn demo_profiles() -> Vec<ProfileInfo> {
        let p = |name: &str, provider: &str, model: &str, effort: &str| ProfileInfo {
            name: name.into(),
            provider: provider.into(),
            model: model.into(),
            effort: Some(effort.into()),
        };
        vec![
            p("claude", "anthropic", "claude-sonnet-4-5", "high"),
            p("claude-fast", "anthropic", "claude-haiku-4-5", "low"),
            p("claude-high", "anthropic", "claude-sonnet-4-5", "high"),
            p("claude-max", "anthropic", "claude-opus-4-5", "max"),
            p("codex", "openai", "gpt-5-codex", "high"),
            p("codex-fast", "openai", "gpt-5-codex", "low"),
            p("codex-high", "openai", "gpt-5-codex", "high"),
        ]
    }

    /// A repository with demo built-ins, demo profiles and a fake history:
    /// initial commit, a user plan, a hand edit, an override, projects.
    pub fn demo() -> Self {
        Self::demo_with(Self::demo_builtins(), Self::demo_profiles())
    }

    /// Like [`demo`](Self::demo) with other built-ins and profiles.
    pub fn demo_with(builtins: BTreeMap<String, String>, profiles: Vec<ProfileInfo>) -> Self {
        let b = Self::new(builtins, profiles);
        let t0 = now() - Duration::days(9);
        let steps: [DemoStep; 6] = [
            (
                0,
                "accord",
                "Initialize configuration repository",
                vec![
                    (SELECTOR, include_str!("demo/selector-v1.yaml")),
                    (
                        "skills/house-style/SKILL.md",
                        include_str!("demo/house-style.md"),
                    ),
                ],
            ),
            (
                26,
                "me (web editor)",
                "Add a docs plan",
                vec![("plans/docs.yaml", include_str!("demo/docs.yaml"))],
            ),
            (
                74,
                "accord",
                "Edited outside Accord",
                vec![(SELECTOR, include_str!("demo/selector.yaml"))],
            ),
            (
                120,
                "me (claude app)",
                "Add rust-testing skill",
                vec![(
                    "skills/rust-testing/SKILL.md",
                    include_str!("demo/rust-testing.md"),
                )],
            ),
            (
                170,
                "me (web editor)",
                "Quick plan: add a cross-provider look",
                vec![("plans/quick.yaml", include_str!("demo/quick-override.yaml"))],
            ),
            (
                205,
                "me (cli)",
                "Project defaults for accord and website",
                vec![(PROJECTS, include_str!("demo/projects.yaml"))],
            ),
        ];
        if let Ok(mut repo) = b.repo.lock() {
            for (hours, author, message, files) in steps {
                let mut tree = repo.tree.clone();
                for (path, content) in files {
                    tree.insert(path.to_owned(), content.to_owned());
                }
                repo.commit(tree, author, message, t0 + Duration::hours(hours));
            }
        }
        b
    }

    fn lock(&self) -> BackendResult<MutexGuard<'_, Repo>> {
        self.repo
            .lock()
            .map_err(|_| BackendError::Internal("repository lock poisoned".into()))
    }

    /// Plan YAML by name from a tree: user file, else built-in.
    fn plan_yaml<'a>(&'a self, tree: &'a Tree, name: &str) -> Option<&'a str> {
        tree.get(&plan_path(name))
            .or_else(|| self.builtins.get(name))
            .map(String::as_str)
    }

    fn skill_summaries(&self, tree: &Tree) -> Vec<SkillSummary> {
        let ctx = self.base_context(tree);
        let mut users: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for name in self.plan_names(tree) {
            let Some(parsed) = self
                .plan_yaml(tree, &name)
                .and_then(|y| validate::parse(y).ok())
            else {
                continue;
            };
            let mut lists: Vec<&Value> = Vec::new();
            if let Some(agents) = parsed.get("agents").and_then(Value::as_object) {
                lists.extend(agents.values().filter_map(|a| a.get("skills")));
            }
            if let Some(phases) = parsed.get("phases").and_then(Value::as_array) {
                lists.extend(phases.iter().filter_map(|p| p.get("skills")));
            }
            for l in lists {
                for s in l.as_array().into_iter().flatten().filter_map(Value::as_str) {
                    users.entry(s.to_owned()).or_default().insert(name.clone());
                }
            }
        }
        ctx.skills
            .iter()
            .map(|name| {
                let md = tree.get(&skill_path(name)).cloned().unwrap_or_default();
                let title = md
                    .lines()
                    .map(|l| l.trim().trim_start_matches('#').trim())
                    .find(|l| !l.is_empty())
                    .unwrap_or_default()
                    .to_owned();
                SkillSummary {
                    source: None,
                    name: name.clone(),
                    title,
                    bytes: md.len() as u64,
                    used_by: users
                        .get(name)
                        .map(|s| s.iter().cloned().collect())
                        .unwrap_or_default(),
                }
            })
            .collect()
    }

    fn plan_names(&self, tree: &Tree) -> BTreeSet<String> {
        let mut names: BTreeSet<String> = self.builtins.keys().cloned().collect();
        for k in tree.keys() {
            if let Some(n) = k
                .strip_prefix("plans/")
                .and_then(|r| r.strip_suffix(".yaml"))
            {
                names.insert(n.to_owned());
            }
        }
        names
    }

    fn base_context(&self, tree: &Tree) -> Context {
        Context {
            profiles: self
                .profiles
                .iter()
                .map(|p| (p.name.clone(), p.provider.clone()))
                .collect(),
            skills: tree
                .keys()
                .filter_map(|k| {
                    k.strip_prefix("skills/")
                        .and_then(|r| r.strip_suffix("/SKILL.md"))
                        .map(str::to_owned)
                })
                .collect(),
            ..Context::default()
        }
    }

    /// Rebuild the library from the current tree, including invalid user overrides.
    fn full_context(&self, tree: &Tree) -> Context {
        let mut ctx = self.base_context(tree);
        for name in self.plan_names(tree) {
            let path = plan_path(&name);
            let (yaml, origin) = if let Some(yaml) = tree.get(&path) {
                (
                    yaml,
                    PlanOrigin::User {
                        path: path.into(),
                        overrides_builtin: self.builtins.contains_key(&name),
                    },
                )
            } else {
                (&self.builtins[&name], PlanOrigin::Builtin)
            };
            ctx.plans
                .insert(PlanEntry::from_yaml(&name, origin, yaml.clone(), &ctx));
        }
        ctx.selector = tree
            .get(SELECTOR)
            .and_then(|text| SelectorSpec::from_yaml(text).ok())
            .unwrap_or_default();
        ctx
    }

    fn validate_plan_named(&self, tree: &Tree, yaml: &str, file_name: Option<&str>) -> Validation {
        validate::validate_plan_named(yaml, &self.base_context(tree), file_name)
    }

    fn check_revision(note: &ChangeNote, revision: Option<String>) -> BackendResult<()> {
        if note
            .expected_sha256
            .as_deref()
            .is_some_and(|expected| expected != revision.as_deref().unwrap_or(""))
        {
            return Err(BackendError::Conflict(
                "Configuration changed. Reload and review the latest version.".into(),
            ));
        }
        Ok(())
    }

    fn write(
        repo: &mut Repo,
        note: &ChangeNote,
        default_subject: String,
        edit: impl FnOnce(&mut Tree),
    ) -> BackendResult<Saved> {
        let mut tree = repo.tree.clone();
        edit(&mut tree);
        let id = repo.commit(
            tree,
            &author_of(note),
            &subject(note, default_subject),
            now(),
        );
        Ok(Saved { commit: id })
    }

    /// `projects.yaml` (or the empty template) parsed; refused when it does
    /// not parse.
    fn projects_value(&self, tree: &Tree) -> BackendResult<Value> {
        let yaml = tree.get(PROJECTS).map_or(PROJECTS_TEMPLATE, String::as_str);
        let mut v = validate::parse(yaml).map_err(|p| Self::invalid("projects.yaml", vec![p]))?;
        let Some(obj) = v.as_object_mut() else {
            return Err(Self::invalid(
                "projects.yaml",
                vec![Problem::new("", "the document must be a mapping")],
            ));
        };
        if !obj.get("projects").is_some_and(Value::is_array) {
            obj.insert("projects".into(), Value::Array(Vec::new()));
        }
        Ok(v)
    }

    fn invalid(what: &str, problems: Vec<Problem>) -> BackendError {
        BackendError::Invalid {
            message: format!("{what} is invalid and was not saved"),
            problems,
        }
    }

    fn doc(&self, tree: &Tree, path: &str, template: &str, selector: bool) -> Document {
        let ctx = self.full_context(tree);
        let (yaml, exists) = match tree.get(path) {
            Some(y) => (y.clone(), true),
            None => (template.to_owned(), false),
        };
        let v = if selector {
            validate::validate_selector(&yaml, &ctx)
        } else {
            validate::validate_projects(&yaml, &ctx)
        };
        Document {
            project_revisions: Default::default(),
            yaml,
            parsed: v.parsed,
            problems: v.problems,
            exists,
            agent_order: None,
        }
    }
}

fn phase_summaries(parsed: Option<&Value>) -> Vec<PhaseSummary> {
    parsed
        .and_then(|p| p.get("phases"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|ph| PhaseSummary {
                    id: ph
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    kind: ph
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    optional: ph.get("optional").and_then(Value::as_bool).unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn str_field(v: Option<&Value>, key: &str) -> String {
    v.and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn check_name(name: &str) -> BackendResult<()> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(BackendError::BadRequest(format!("invalid name {name:?}")))
    }
}

#[async_trait]
impl ConfigBackend for MemoryBackend {
    async fn list_plans(&self) -> BackendResult<Vec<PlanSummary>> {
        let tree = self.lock()?.tree.clone();
        let mut out = Vec::new();
        for name in self.plan_names(&tree) {
            let user = tree.contains_key(&plan_path(&name));
            let source = match (user, self.builtins.contains_key(&name)) {
                (true, true) => PlanSource::Override,
                (true, false) => PlanSource::User,
                _ => PlanSource::Builtin,
            };
            let Some(yaml) = self.plan_yaml(&tree, &name) else {
                continue;
            };
            let v = self.validate_plan_named(&tree, yaml, Some(&name));
            out.push(PlanSummary {
                description: str_field(v.parsed.as_ref(), "description"),
                use_when: str_field(v.parsed.as_ref(), "use_when"),
                phases: phase_summaries(v.parsed.as_ref()),
                valid: v.is_valid(),
                problems: v.problems,
                source,
                name,
            });
        }
        Ok(out)
    }

    async fn get_plan(&self, name: &str) -> BackendResult<Document> {
        check_name(name)?;
        let tree = self.lock()?.tree.clone();
        let yaml = self
            .plan_yaml(&tree, name)
            .ok_or_else(|| BackendError::NotFound(format!("no plan named {name}")))?
            .to_owned();
        let v = self.validate_plan_named(&tree, &yaml, Some(name));
        Ok(Document {
            project_revisions: Default::default(),
            yaml,
            parsed: v.parsed,
            problems: v.problems,
            exists: true,
            agent_order: v.agent_order,
        })
    }

    async fn validate_plan(&self, yaml: &str) -> BackendResult<Validation> {
        let tree = self.lock()?.tree.clone();
        Ok(self.validate_plan_named(&tree, yaml, None))
    }

    async fn preview_plan(&self, req: PreviewRequest) -> BackendResult<Preview> {
        let tree = self.lock()?.tree.clone();
        let mut ctx = self.full_context(&tree);
        let name = if let Some(yaml) = req.yaml {
            let v = accord_plan::validate_plan_yaml(&yaml, None, &ctx);
            let Some(spec) = v.value.filter(|_| v.problems.is_empty()) else {
                return Ok(Preview {
                    plan: str_field(validate::parse(&yaml).ok().as_ref(), "name"),
                    resolved: Vec::new(),
                    problems: validate::problems(&v.problems, Some(&yaml)),
                });
            };
            let name = spec.name.clone();
            ctx.plans.insert(PlanEntry {
                name: name.clone(),
                origin: PlanOrigin::User {
                    path: plan_path(&name).into(),
                    overrides_builtin: self.builtins.contains_key(&name),
                },
                yaml,
                spec: Some(spec),
                problems: Vec::new(),
            });
            name
        } else {
            req.name
                .ok_or_else(|| BackendError::BadRequest("give yaml or name".into()))?
        };
        let skips = (!req.skips.is_empty()).then_some(req.skips.as_slice());
        let entries =
            accord_plan::preview(&ctx.plans, &ctx.selector, &name, skips).map_err(|e| match e {
                accord_plan::PlanError::UnknownPlan { .. } => BackendError::NotFound(e.to_string()),
                accord_plan::PlanError::Invalid { problems, origin } => {
                    Self::invalid(&origin, validate::problems(&problems, None))
                }
                _ => BackendError::Internal(e.to_string()),
            })?;
        Ok(PreviewLimits {
            design: 3,
            breakdown: 3,
            review: 3,
            correction: 3,
        }
        .preview(name, &entries, req.difficulty))
    }

    async fn save_plan(&self, name: &str, yaml: &str, note: ChangeNote) -> BackendResult<Saved> {
        check_name(name)?;
        let tree = self.lock()?.tree.clone();
        let v = self.validate_plan_named(&tree, yaml, Some(name));
        if !v.is_valid() {
            return Err(Self::invalid(&format!("plan {name}"), v.problems));
        }
        let path = plan_path(name);
        let verb = if self.plan_yaml(&tree, name).is_some() {
            "Update"
        } else {
            "Add"
        };
        let mut repo = self.lock()?;
        if let Some(hash) = &note.expected_sha256 {
            let actual = self
                .plan_yaml(&repo.tree, name)
                .map(|v| hex::encode(Sha256::digest(v)))
                .unwrap_or_default();
            if *hash != actual {
                return Err(BackendError::Conflict(format!(
                    "plan {name} changed or already exists; reload and review the latest version"
                )));
            }
        }
        let mut tree = repo.tree.clone();
        tree.insert(path, yaml.to_owned());
        let commit = repo.commit(
            tree,
            &author_of(&note),
            &subject(&note, format!("{verb} plan {name}")),
            now(),
        );
        Ok(Saved { commit })
    }

    async fn delete_plan(&self, name: &str, note: ChangeNote) -> BackendResult<Saved> {
        check_name(name)?;
        let path = plan_path(name);
        let mut repo = self.lock()?;
        let tree = &repo.tree;
        Self::check_revision(&note, tree.get(&path).map(accord_core::ids::sha256_hex))?;
        if !tree.contains_key(&path) {
            return Err(if self.builtins.contains_key(name) {
                BackendError::Conflict(format!(
                    "{name} is a built-in plan; only user plans and overrides can be deleted"
                ))
            } else {
                BackendError::NotFound(format!("no plan named {name}"))
            });
        }
        let what = if self.builtins.contains_key(name) {
            format!("Remove override of built-in plan {name}")
        } else {
            format!("Delete plan {name}")
        };
        Self::write(&mut repo, &note, what, |t| {
            t.remove(&path);
        })
    }

    async fn get_selector(&self) -> BackendResult<Document> {
        let tree = self.lock()?.tree.clone();
        Ok(self.doc(&tree, SELECTOR, SELECTOR_TEMPLATE, true))
    }

    async fn validate_selector(&self, yaml: &str) -> BackendResult<Validation> {
        let tree = self.lock()?.tree.clone();
        Ok(validate::validate_selector(yaml, &self.full_context(&tree)))
    }

    async fn save_selector(&self, yaml: &str, note: ChangeNote) -> BackendResult<Saved> {
        let mut repo = self.lock()?;
        let tree = &repo.tree;
        Self::check_revision(&note, tree.get(SELECTOR).map(accord_core::ids::sha256_hex))?;
        let v = validate::validate_selector(yaml, &self.full_context(tree));
        if !v.is_valid() {
            return Err(Self::invalid("selector.yaml", v.problems));
        }
        Self::write(&mut repo, &note, "Update selector".into(), |t| {
            t.insert(SELECTOR.into(), yaml.to_owned());
        })
    }

    async fn get_projects(&self) -> BackendResult<Document> {
        let tree = self.lock()?.tree.clone();
        let mut doc = self.doc(&tree, PROJECTS, PROJECTS_TEMPLATE, false);
        if let Some(list) = doc.parsed.as_ref().and_then(|v| v["projects"].as_array()) {
            for entry in list {
                if let Some(name) = entry["name"].as_str() {
                    doc.project_revisions.insert(
                        name.to_owned(),
                        accord_core::ids::sha256_hex(entry.to_string()),
                    );
                }
            }
        }
        Ok(doc)
    }

    async fn validate_projects(&self, yaml: &str) -> BackendResult<Validation> {
        let tree = self.lock()?.tree.clone();
        Ok(validate::validate_projects(yaml, &self.full_context(&tree)))
    }

    async fn save_projects(&self, yaml: &str, note: ChangeNote) -> BackendResult<Saved> {
        let mut repo = self.lock()?;
        let tree = &repo.tree;
        Self::check_revision(&note, tree.get(PROJECTS).map(accord_core::ids::sha256_hex))?;
        let v = validate::validate_projects(yaml, &self.full_context(tree));
        if !v.is_valid() {
            return Err(Self::invalid("projects.yaml", v.problems));
        }
        Self::write(&mut repo, &note, "Update project defaults".into(), |t| {
            t.insert(PROJECTS.into(), yaml.to_owned());
        })
    }

    async fn save_project(
        &self,
        name: &str,
        project: Value,
        note: ChangeNote,
    ) -> BackendResult<Saved> {
        check_name(name)?;
        if project.get("name").and_then(Value::as_str) != Some(name) {
            return Err(BackendError::BadRequest(format!(
                "the project's name must be {name:?}"
            )));
        }
        let mut repo = self.lock()?;
        let tree = &repo.tree;
        let mut doc = self.projects_value(tree)?;
        let list = doc
            .get_mut("projects")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| BackendError::Internal("projects is not a list".into()))?;
        let revision = list
            .iter()
            .find(|p| p["name"].as_str() == Some(name))
            .map(|p| accord_core::ids::sha256_hex(p.to_string()));
        Self::check_revision(&note, revision)?;
        let verb = match list
            .iter_mut()
            .find(|p| p.get("name").and_then(Value::as_str) == Some(name))
        {
            Some(slot) => {
                *slot = project;
                "Update"
            }
            None => {
                list.push(project);
                "Add"
            }
        };
        let yaml = serde_saphyr::to_string(&doc)
            .map_err(|e| BackendError::Internal(format!("cannot write projects.yaml: {e}")))?;
        let v = validate::validate_projects(&yaml, &self.full_context(tree));
        if !v.is_valid() {
            return Err(Self::invalid("projects.yaml", v.problems));
        }
        Self::write(&mut repo, &note, format!("{verb} project {name}"), |t| {
            t.insert(PROJECTS.into(), yaml);
        })
    }

    async fn delete_project(&self, name: &str, note: ChangeNote) -> BackendResult<Saved> {
        check_name(name)?;
        let mut repo = self.lock()?;
        let tree = &repo.tree;
        let mut doc = self.projects_value(tree)?;
        let list = doc
            .get_mut("projects")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| BackendError::Internal("projects is not a list".into()))?;
        let revision = list
            .iter()
            .find(|p| p["name"].as_str() == Some(name))
            .map(|p| accord_core::ids::sha256_hex(p.to_string()));
        Self::check_revision(&note, revision)?;
        let n = list.len();
        list.retain(|p| p.get("name").and_then(Value::as_str) != Some(name));
        if list.len() == n {
            return Err(BackendError::NotFound(format!("no project named {name}")));
        }
        let yaml = serde_saphyr::to_string(&doc)
            .map_err(|e| BackendError::Internal(format!("cannot write projects.yaml: {e}")))?;
        Self::write(&mut repo, &note, format!("Delete project {name}"), |t| {
            t.insert(PROJECTS.into(), yaml);
        })
    }

    async fn list_skills(&self) -> BackendResult<Vec<SkillSummary>> {
        let tree = self.lock()?.tree.clone();
        Ok(self.skill_summaries(&tree))
    }

    async fn get_skill(&self, name: &str) -> BackendResult<Skill> {
        check_name(name)?;
        let tree = self.lock()?.tree.clone();
        tree.get(&skill_path(name))
            .map(|md| Skill {
                name: name.to_owned(),
                markdown: md.clone(),
            })
            .ok_or_else(|| BackendError::NotFound(format!("no skill named {name}")))
    }

    async fn save_skill(
        &self,
        name: &str,
        markdown: &str,
        note: ChangeNote,
    ) -> BackendResult<Saved> {
        check_name(name)?;
        if markdown.trim().is_empty() {
            return Err(Self::invalid(
                &format!("skill {name}"),
                vec![Problem::new("markdown", "SKILL.md must not be empty")],
            ));
        }
        let path = skill_path(name);
        let mut repo = self.lock()?;
        let tree = &repo.tree;
        Self::check_revision(&note, tree.get(&path).map(accord_core::ids::sha256_hex))?;
        let verb = if tree.contains_key(&path) {
            "Update"
        } else {
            "Add"
        };
        Self::write(&mut repo, &note, format!("{verb} skill {name}"), |t| {
            t.insert(path, markdown.to_owned());
        })
    }

    async fn delete_skill(&self, name: &str, note: ChangeNote) -> BackendResult<Saved> {
        check_name(name)?;
        let path = skill_path(name);
        let mut repo = self.lock()?;
        let tree = &repo.tree;
        Self::check_revision(&note, tree.get(&path).map(accord_core::ids::sha256_hex))?;
        if !tree.contains_key(&path) {
            return Err(BackendError::NotFound(format!("no skill named {name}")));
        }
        let used: Vec<String> = self
            .skill_summaries(tree)
            .into_iter()
            .find(|s| s.name == name)
            .map(|s| s.used_by)
            .unwrap_or_default();
        if !used.is_empty() {
            return Err(BackendError::Conflict(format!(
                "skill {name} is used by {}; remove it from those plans first",
                used.join(", ")
            )));
        }
        Self::write(&mut repo, &note, format!("Delete skill {name}"), |t| {
            t.remove(&path);
        })
    }

    async fn list_profiles(&self) -> BackendResult<Vec<ProfileInfo>> {
        Ok(self.profiles.clone())
    }

    async fn schema(&self) -> BackendResult<Schemas> {
        Ok(Schemas {
            plan: schema::plan(),
            selector: schema::selector(),
            projects: schema::projects(),
            guide: self.guide.clone(),
            builtin_outputs: crate::fields::builtin_outputs(),
        })
    }

    async fn history(&self, file: Option<&str>) -> BackendResult<Vec<Commit>> {
        let repo = self.lock()?;
        Ok(repo
            .commits
            .iter()
            .rev()
            .filter(|c| file.is_none_or(|f| c.files.iter().any(|x| x == f)))
            .map(|c| Commit {
                id: c.id.clone(),
                time: c.time.format(&Rfc3339).unwrap_or_default(),
                author: c.author.clone(),
                message: c.message.clone(),
                files: c.files.clone(),
            })
            .collect())
    }

    async fn diff(&self, commit: &str, file: Option<&str>) -> BackendResult<CommitDiff> {
        let repo = self.lock()?;
        let i = repo.find(commit)?;
        let c = &repo.commits[i];
        let empty = Tree::new();
        let parent = if i == 0 {
            &empty
        } else {
            &repo.commits[i - 1].tree
        };
        let files: Vec<&String> = c
            .files
            .iter()
            .filter(|f| file.is_none_or(|x| x == f.as_str()))
            .collect();
        if let Some(f) = file
            && files.is_empty()
        {
            return Err(BackendError::NotFound(format!(
                "commit {} does not change {f}",
                &c.id[..7.min(c.id.len())]
            )));
        }
        let diff = files
            .into_iter()
            .map(|f| {
                diff::unified(
                    f,
                    parent.get(f).map(String::as_str),
                    c.tree.get(f).map(String::as_str),
                    3,
                )
            })
            .collect();
        Ok(CommitDiff {
            commit: c.id.clone(),
            file: file.map(str::to_owned),
            diff,
        })
    }

    async fn rollback(
        &self,
        commit: &str,
        file: Option<&str>,
        note: ChangeNote,
    ) -> BackendResult<Saved> {
        let mut repo = self.lock()?;
        let i = repo.find(commit)?;
        let target = repo.commits[i].tree.clone();
        let short = repo.commits[i].id[..7.min(repo.commits[i].id.len())].to_owned();
        let mut tree = repo.tree.clone();
        let what = match file {
            Some(f) => {
                if !target.contains_key(f) && !tree.contains_key(f) {
                    return Err(BackendError::NotFound(format!(
                        "{f} exists neither now nor at {short}"
                    )));
                }
                match target.get(f) {
                    Some(c) => tree.insert(f.to_owned(), c.clone()),
                    None => tree.remove(f),
                };
                f.to_owned()
            }
            None => {
                tree = target;
                "the repository".to_owned()
            }
        };
        if tree == repo.tree {
            return Err(BackendError::Conflict(format!(
                "{what} is already as it was at {short}; nothing to roll back"
            )));
        }
        let id = repo.commit(
            tree,
            &author_of(&note),
            &subject(&note, format!("Roll back {what} to {short}")),
            now(),
        );
        Ok(Saved { commit: id })
    }
}
