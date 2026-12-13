//! The web editor (`/ui`, docs/PLANS.md "Web editor"): an
//! [`accord_ui::ConfigBackend`] over the configuration repository, mounted
//! on the daemon's loopback server with the user token and the MCP
//! endpoint's Host/Origin allowances.
//!
//! Every repository call runs on the blocking pool. Changes are recorded
//! with actor `web_editor`. `parsed` values are the YAML parsed as is (the
//! same shape as the file), and plans carry `agent_order`, the order of
//! `agents` in the YAML.

use std::sync::{Arc, Mutex, PoisonError};

use accord_config::{Actor, ChangeBy, ConfigRepo, SyncReport};
use accord_core::{Code, Config, Error};
use accord_plan::{PhaseKind, ProjectSpec, ResolvedProfile};
use accord_ui::{
    BackendError, BackendResult, ChangeNote, Commit, CommitDiff, ConfigBackend, ConfigStatus,
    Difficulty, Document, FileProblems, OutsideEdit, PhaseSummary, PlanSource, PlanSummary,
    Preview, PreviewRequest, Problem, ProfileInfo, ResolvedAgent, ResolvedCheck, ResolvedPhase,
    ResolvedPlan, Saved, Schemas, Skill, SkillSummary, UiAuth, Validation,
};
use async_trait::async_trait;
use serde_json::Value;

/// How many commits the History page lists.
const HISTORY_LIMIT: usize = 500;
/// How many recent outside edits the status keeps.
const RECENT_OUTSIDE_EDITS: usize = 5;

/// The web editor's router for `repo`, authenticated with `user_token`
/// (constant-time comparison) and accepting the extra Host and Origin
/// values the MCP endpoint accepts.
pub fn router(
    repo: ConfigRepo,
    config: &Config,
    user_token: String,
    allowed_hosts: &[String],
    allowed_origins: &[String],
    start_sync: Option<SyncReport>,
) -> axum::Router {
    let backend = Arc::new(RepoBackend::new(repo, config, start_sync));
    let mut auth = UiAuth::single_token(user_token, "user");
    for h in allowed_hosts {
        auth = auth.allow_host(h.clone());
    }
    for o in allowed_origins {
        auth = auth.allow_origin(o.clone());
    }
    accord_ui::router(backend, auth)
}

/// [`ConfigBackend`] over a [`ConfigRepo`].
pub struct RepoBackend {
    repo: ConfigRepo,
    /// Service round limits, shown where a check has no `max_rounds`.
    limits: (u32, u32, u32),
    recent: Arc<Mutex<Vec<OutsideEdit>>>,
}

impl std::fmt::Debug for RepoBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepoBackend")
            .field("root", &self.repo.root())
            .finish_non_exhaustive()
    }
}

fn limit(v: i64) -> u32 {
    u32::try_from(v).unwrap_or(0)
}

fn problem(p: &accord_plan::Problem, yaml: Option<&str>) -> Problem {
    let mut out = Problem::new(p.path.clone(), p.message.clone());
    out.line = p.line.and_then(|l| u32::try_from(l).ok());
    out.column = p.column.and_then(|c| u32::try_from(c).ok());
    if out.line.is_none()
        && !p.path.is_empty()
        && let Some((l, c)) = yaml.and_then(|y| accord_ui::validate::locate(y, &p.path))
    {
        out.line = Some(l);
        out.column = Some(c);
    }
    out
}

fn problems(ps: &[accord_plan::Problem], yaml: Option<&str>) -> Vec<Problem> {
    ps.iter().map(|p| problem(p, yaml)).collect()
}

fn file_problems(fps: &[accord_config::FileProblems]) -> Vec<FileProblems> {
    fps.iter()
        .map(|f| FileProblems {
            file: f.file.clone(),
            problems: problems(&f.problems, None),
        })
        .collect()
}

fn outside(r: &SyncReport) -> OutsideEdit {
    OutsideEdit {
        commit: r.commit.clone(),
        files: r.files.clone(),
        problems: file_problems(&r.problems),
    }
}

/// The YAML as JSON, in the file's own shape (`None` when it does not
/// parse).
fn parsed(yaml: &str) -> Option<Value> {
    accord_ui::validate::parse(yaml).ok()
}

/// Maps a repository error to the editor's error, locating the problems of
/// `yaml`.
fn backend_err(e: Error, yaml: Option<&str>) -> BackendError {
    let details = e.details.clone().unwrap_or(Value::Null);
    match e.code {
        Code::NotFound => BackendError::NotFound(e.message),
        Code::Invalid => {
            if let Some(ps) = details.get("problems").and_then(Value::as_array)
                && !ps.is_empty()
            {
                let ps: Vec<accord_plan::Problem> = ps
                    .iter()
                    .filter_map(|p| serde_json::from_value(p.clone()).ok())
                    .collect();
                BackendError::Invalid {
                    message: e.message,
                    problems: problems(&ps, yaml),
                }
            } else if details.get("referrers").is_some() || e.message.contains("built in") {
                BackendError::Conflict(e.message)
            } else {
                BackendError::BadRequest(e.message)
            }
        }
        Code::Conflict => BackendError::Conflict(e.message),
        _ => BackendError::Internal(e.message),
    }
}

fn by(note: &ChangeNote) -> ChangeBy {
    let by = ChangeBy::new(Actor::WebEditor);
    match note
        .message
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        Some(m) => by.with_message(m),
        None => by,
    }
}

fn saved(c: &accord_config::Committed) -> Saved {
    Saved {
        commit: c.commit.clone(),
    }
}

fn difficulty(d: accord_plan::Difficulty) -> Difficulty {
    match d {
        accord_plan::Difficulty::Trivial => Difficulty::Trivial,
        accord_plan::Difficulty::Small => Difficulty::Small,
        accord_plan::Difficulty::Medium => Difficulty::Medium,
        accord_plan::Difficulty::Large => Difficulty::Large,
    }
}

fn agent(a: &accord_plan::ResolvedAgent) -> ResolvedAgent {
    let (selection, profiles) = match &a.profile {
        ResolvedProfile::Fixed(p) => ("fixed", vec![p.clone()]),
        ResolvedProfile::OneOf(v) => ("pick", v.clone()),
        ResolvedProfile::Ask => ("ask", Vec::new()),
    };
    ResolvedAgent {
        name: a.name.clone(),
        selection: selection.into(),
        profiles,
        tools: a.tools.clone(),
        skills: a.skills.clone(),
    }
}

impl RepoBackend {
    /// A backend over `repo`; `start_sync` is what the start-up sync
    /// committed, reported by [`ConfigBackend::status`].
    pub fn new(repo: ConfigRepo, config: &Config, start_sync: Option<SyncReport>) -> Self {
        let l = &config.limits;
        RepoBackend {
            repo,
            limits: (
                limit(l.max_design_rounds),
                limit(l.max_plan_rounds),
                limit(l.max_review_cycles),
            ),
            recent: Arc::new(Mutex::new(start_sync.iter().map(outside).collect())),
        }
    }

    /// Runs `f` on the blocking pool after committing (and remembering)
    /// any outside edits.
    async fn run<T: Send + 'static>(
        &self,
        yaml: Option<String>,
        f: impl FnOnce(&ConfigRepo) -> accord_core::Result<T> + Send + 'static,
    ) -> BackendResult<T> {
        let repo = self.repo.clone();
        let recent = self.recent.clone();
        tokio::task::spawn_blocking(move || {
            match repo.sync() {
                Ok(Some(r)) => {
                    crate::config_repo::log_sync(Some(&r));
                    let mut v = recent.lock().unwrap_or_else(PoisonError::into_inner);
                    v.push(outside(&r));
                    let excess = v.len().saturating_sub(RECENT_OUTSIDE_EDITS);
                    v.drain(..excess);
                }
                Ok(None) => {}
                Err(e) => return Err(backend_err(e, None)),
            }
            f(&repo).map_err(|e| backend_err(e, yaml.as_deref()))
        })
        .await
        .map_err(|e| BackendError::Internal(format!("configuration task failed: {e}")))?
    }

    /// The check's round limit: the plan's, else the configured limit of
    /// the phase's kind (custom documents count like design rounds, custom
    /// changes like review cycles).
    fn max_rounds(&self, phase: &accord_plan::ResolvedPhase, given: Option<u32>) -> u32 {
        given.unwrap_or(match phase.kind.builtin() {
            Some(PhaseKind::Design) => self.limits.0,
            Some(PhaseKind::Breakdown) => self.limits.1,
            None if phase.is_document() => self.limits.0,
            _ => self.limits.2,
        })
    }

    fn resolved(&self, r: &accord_plan::ResolvedPlan) -> ResolvedPlan {
        ResolvedPlan {
            difficulty: difficulty(r.difficulty),
            acceptance: r.acceptance.to_string(),
            skipped: r.skipped.clone(),
            phases: r
                .phases
                .iter()
                .map(|p| ResolvedPhase {
                    id: p.id.clone(),
                    kind: p.kind.to_string(),
                    produces: p.custom.as_ref().map(|k| k.produces.to_string()),
                    agent: agent(&p.author),
                    check: p.check.as_ref().map(|c| ResolvedCheck {
                        agent: agent(&c.agent),
                        independent_provider: c.independent_provider,
                        max_rounds: self.max_rounds(p, c.max_rounds),
                        on_no_accord: c.on_no_accord.to_string(),
                    }),
                    human_approve: p.human_approve,
                    handoff: p
                        .handoff
                        .iter()
                        .flatten()
                        .map(ToString::to_string)
                        .collect(),
                })
                .collect(),
        }
    }

    fn preview_of(
        &self,
        plan: String,
        entries: &[accord_plan::PreviewEntry],
        only: Option<Difficulty>,
    ) -> Preview {
        let mut probs: Vec<Problem> = Vec::new();
        let mut resolved = Vec::new();
        for e in entries {
            if only.is_some_and(|d| d != difficulty(e.difficulty)) {
                continue;
            }
            for p in problems(&e.problems, None) {
                if !probs.contains(&p) {
                    probs.push(p);
                }
            }
            if let Some(r) = &e.resolved {
                resolved.push(self.resolved(r));
            }
        }
        Preview {
            plan,
            resolved,
            problems: probs,
        }
    }

    fn document(d: &accord_config::Document) -> Document {
        Document {
            parsed: parsed(&d.yaml),
            problems: problems(&d.problems, Some(&d.yaml)),
            yaml: d.yaml.clone(),
            exists: d.exists,
            agent_order: None,
        }
    }

    fn validation(v: &accord_config::Validation, yaml: &str, plan: bool) -> Validation {
        let parsed = parsed(yaml);
        Validation {
            agent_order: if plan && parsed.is_some() {
                accord_ui::validate::agent_order(yaml)
            } else {
                None
            },
            parsed,
            problems: problems(&v.problems, Some(yaml)),
        }
    }
}

#[async_trait]
impl ConfigBackend for RepoBackend {
    async fn list_plans(&self) -> BackendResult<Vec<PlanSummary>> {
        let plans = self.run(None, |r| r.list_plans()).await?;
        Ok(plans
            .iter()
            .map(|p| PlanSummary {
                name: p.name.clone(),
                description: p.description.clone(),
                use_when: p.use_when.clone().unwrap_or_default(),
                phases: p
                    .phases
                    .iter()
                    .map(|ph| PhaseSummary {
                        id: ph.id.clone(),
                        kind: ph.kind.to_string(),
                        optional: ph.optional,
                    })
                    .collect(),
                source: match p.source {
                    accord_config::PlanSource::Builtin => PlanSource::Builtin,
                    accord_config::PlanSource::User => PlanSource::User,
                    accord_config::PlanSource::Override => PlanSource::Override,
                },
                valid: p.valid,
                problems: problems(&p.problems, None),
            })
            .collect())
    }

    async fn get_plan(&self, name: &str) -> BackendResult<Document> {
        let n = name.to_owned();
        let d = self.run(None, move |r| r.get_plan(&n)).await?;
        let yaml = d.yaml;
        Ok(Document {
            parsed: parsed(&yaml),
            problems: problems(&d.summary.problems, Some(&yaml)),
            agent_order: accord_ui::validate::agent_order(&yaml),
            exists: true,
            yaml,
        })
    }

    async fn validate_plan(&self, yaml: &str) -> BackendResult<Validation> {
        let y = yaml.to_owned();
        let v = self
            .run(Some(y.clone()), move |r| r.validate_plan(&y, None))
            .await?;
        Ok(Self::validation(&v, yaml, true))
    }

    async fn preview_plan(&self, req: PreviewRequest) -> BackendResult<Preview> {
        let skips = req.skips.clone();
        match (req.yaml, req.name) {
            (Some(yaml), _) => {
                let y = yaml.clone();
                let pv = self
                    .run(Some(yaml.clone()), move |r| {
                        r.preview_yaml(&y, (!skips.is_empty()).then_some(skips.as_slice()))
                    })
                    .await?;
                let plan = parsed(&yaml)
                    .and_then(|v| v.get("name").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_default();
                if !pv.problems.is_empty() {
                    return Ok(Preview {
                        plan,
                        resolved: Vec::new(),
                        problems: problems(&pv.problems, Some(&yaml)),
                    });
                }
                Ok(self.preview_of(plan, &pv.entries, req.difficulty))
            }
            (None, Some(name)) => {
                let n = name.clone();
                let entries = self
                    .run(None, move |r| {
                        r.preview(
                            Some(&n),
                            (!skips.is_empty()).then_some(skips.as_slice()),
                            None,
                        )
                    })
                    .await?;
                Ok(self.preview_of(name, &entries, req.difficulty))
            }
            (None, None) => Err(BackendError::BadRequest("give yaml or name".into())),
        }
    }

    async fn save_plan(&self, name: &str, yaml: &str, note: ChangeNote) -> BackendResult<Saved> {
        let (n, y, b) = (name.to_owned(), yaml.to_owned(), by(&note));
        let c = self
            .run(Some(yaml.to_owned()), move |r| r.save_plan(&n, &y, &b))
            .await?;
        Ok(saved(&c))
    }

    async fn delete_plan(&self, name: &str, note: ChangeNote) -> BackendResult<Saved> {
        let (n, b) = (name.to_owned(), by(&note));
        let c = self.run(None, move |r| r.delete_plan(&n, &b)).await?;
        Ok(saved(&c))
    }

    async fn get_selector(&self) -> BackendResult<Document> {
        let d = self.run(None, |r| r.get_selector()).await?;
        Ok(Self::document(&d))
    }

    async fn validate_selector(&self, yaml: &str) -> BackendResult<Validation> {
        let y = yaml.to_owned();
        let v = self
            .run(Some(y.clone()), move |r| r.validate_selector(&y))
            .await?;
        Ok(Self::validation(&v, yaml, false))
    }

    async fn save_selector(&self, yaml: &str, note: ChangeNote) -> BackendResult<Saved> {
        let (y, b) = (yaml.to_owned(), by(&note));
        let c = self
            .run(Some(yaml.to_owned()), move |r| r.save_selector(&y, &b))
            .await?;
        Ok(saved(&c))
    }

    async fn get_projects(&self) -> BackendResult<Document> {
        let d = self.run(None, |r| r.get_projects()).await?;
        Ok(Self::document(&d))
    }

    async fn validate_projects(&self, yaml: &str) -> BackendResult<Validation> {
        let y = yaml.to_owned();
        let v = self
            .run(Some(y.clone()), move |r| r.validate_projects(&y))
            .await?;
        Ok(Self::validation(&v, yaml, false))
    }

    async fn save_projects(&self, yaml: &str, note: ChangeNote) -> BackendResult<Saved> {
        let (y, b) = (yaml.to_owned(), by(&note));
        let c = self
            .run(Some(yaml.to_owned()), move |r| r.save_projects(&y, &b))
            .await?;
        Ok(saved(&c))
    }

    async fn save_project(
        &self,
        name: &str,
        project: Value,
        note: ChangeNote,
    ) -> BackendResult<Saved> {
        let spec: ProjectSpec = serde_json::from_value(project)
            .map_err(|e| BackendError::BadRequest(format!("project: {e}")))?;
        if spec.name != name {
            return Err(BackendError::BadRequest(format!(
                "the project's name {:?} must equal {name:?}; rename it in projects.yaml",
                spec.name
            )));
        }
        let b = by(&note);
        let c = self.run(None, move |r| r.save_project(&spec, &b)).await?;
        Ok(saved(&c))
    }

    async fn delete_project(&self, name: &str, note: ChangeNote) -> BackendResult<Saved> {
        let (n, b) = (name.to_owned(), by(&note));
        let c = self.run(None, move |r| r.delete_project(&n, &b)).await?;
        Ok(saved(&c))
    }

    async fn list_skills(&self) -> BackendResult<Vec<SkillSummary>> {
        let skills = self
            .run(None, |r| {
                let list = r.list_skills()?;
                let mut out = Vec::new();
                for s in list {
                    let doc = r.get_skill(&s.name)?;
                    out.push((s, doc.content));
                }
                Ok(out)
            })
            .await?;
        Ok(skills
            .into_iter()
            .map(|(s, text)| SkillSummary {
                title: s.description.clone().unwrap_or_else(|| {
                    text.lines()
                        .map(|l| l.trim().trim_start_matches('#').trim())
                        .find(|l| !l.is_empty() && *l != "---")
                        .unwrap_or_default()
                        .to_owned()
                }),
                bytes: text.len() as u64,
                used_by: s.referenced_by,
                name: s.name,
            })
            .collect())
    }

    async fn get_skill(&self, name: &str) -> BackendResult<Skill> {
        let n = name.to_owned();
        let s = self.run(None, move |r| r.get_skill(&n)).await?;
        Ok(Skill {
            name: s.summary.name,
            markdown: s.content,
        })
    }

    async fn save_skill(
        &self,
        name: &str,
        markdown: &str,
        note: ChangeNote,
    ) -> BackendResult<Saved> {
        let (n, m, b) = (name.to_owned(), markdown.to_owned(), by(&note));
        let c = self.run(None, move |r| r.save_skill(&n, &m, &b)).await?;
        Ok(saved(&c))
    }

    async fn delete_skill(&self, name: &str, note: ChangeNote) -> BackendResult<Saved> {
        let (n, b) = (name.to_owned(), by(&note));
        let c = self.run(None, move |r| r.delete_skill(&n, &b)).await?;
        Ok(saved(&c))
    }

    async fn list_profiles(&self) -> BackendResult<Vec<ProfileInfo>> {
        Ok(self
            .repo
            .list_profiles()
            .into_iter()
            .map(|p| ProfileInfo {
                name: p.name,
                provider: p.provider,
                model: p.model,
                effort: Some(p.effort).filter(|e| !e.is_empty()),
            })
            .collect())
    }

    async fn schema(&self) -> BackendResult<Schemas> {
        let s = ConfigRepo::schemas();
        let json = |t: &str| {
            serde_json::from_str::<Value>(t)
                .map_err(|e| BackendError::Internal(format!("schema: {e}")))
        };
        Ok(Schemas {
            plan: json(s.plan)?,
            selector: json(s.selector)?,
            projects: json(s.projects)?,
            guide: ConfigRepo::guide(),
        })
    }

    async fn history(&self, file: Option<&str>) -> BackendResult<Vec<Commit>> {
        let f = file.map(str::to_owned);
        let commits = self
            .run(None, move |r| r.history(f.as_deref(), HISTORY_LIMIT))
            .await?;
        Ok(commits
            .into_iter()
            .map(|c| Commit {
                time: c
                    .time
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap_or_default(),
                author: match c.actor {
                    Some(a) => a.label().to_owned(),
                    None if c.outside_edit => "outside Accord".to_owned(),
                    None => "accord".to_owned(),
                },
                message: c.message,
                files: c.files,
                id: c.id,
            })
            .collect())
    }

    async fn diff(&self, commit: &str, file: Option<&str>) -> BackendResult<CommitDiff> {
        let (c, f) = (commit.to_owned(), file.map(str::to_owned));
        let diff = self.run(None, move |r| r.diff(&c, f.as_deref())).await?;
        Ok(CommitDiff {
            commit: commit.to_owned(),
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
        let (c, f, b) = (commit.to_owned(), file.map(str::to_owned), by(&note));
        let out = self
            .run(None, move |r| r.rollback(&c, f.as_deref(), &b))
            .await?;
        Ok(saved(&out))
    }

    async fn status(&self) -> BackendResult<ConfigStatus> {
        let loaded = self.run(None, |r| r.loaded()).await?;
        let outside_edits = self
            .recent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Ok(ConfigStatus {
            problems: file_problems(&loaded.problems),
            outside_edits,
        })
    }
}
