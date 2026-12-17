//! The web editor (`/ui`, docs/PLANS.md "Web editor"): an
//! [`accord_ui::ConfigBackend`] over the configuration repository, mounted
//! on the daemon's loopback server with the user token and the MCP
//! endpoint's Host/Origin allowances.
//!
//! Every repository call runs on the blocking pool. Changes are recorded
//! with actor `web_editor`. `parsed` values are the YAML parsed as is (the
//! same shape as the file), and plans carry `agent_order`, the order of
//! `agents` in the YAML.

mod usage;

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime},
};

use accord_config::{Actor, ChangeBy, ConfigRepo, SyncReport};
use accord_core::{Code, Config, Error, ids};
use accord_plan::ProjectSpec;
use accord_ui::{
    BackendError, BackendResult, ChangeNote, Commit, CommitDiff, ConfigBackend, ConfigStatus,
    Document, FileProblems, OutsideEdit, PhaseSummary, PlanSource, PlanSummary, Preview,
    PreviewLimits, PreviewRequest, ProfileInfo, Saved, Schemas, Skill, SkillSummary, UiAuth,
    Validation,
    validate::{problems, validation},
};
use async_trait::async_trait;
use serde_json::Value;

/// How many commits the History page lists.
const HISTORY_LIMIT: usize = 500;
/// How many recent outside edits the status keeps.
const RECENT_OUTSIDE_EDITS: usize = 5;
const SESSION_LIFETIME: Duration = Duration::from_secs(3600);
const MAX_SESSIONS: usize = 64;

#[derive(Clone, Copy)]
struct SessionTime {
    wall: SystemTime,
    monotonic: Instant,
}

impl SessionTime {
    fn now() -> Self {
        Self {
            wall: SystemTime::now(),
            monotonic: Instant::now(),
        }
    }

    fn valid_at(self, now: Self) -> bool {
        // Wall time includes sleep. The monotonic limit still applies if the
        // clock is set back, and a date before issuance invalidates the token.
        now.monotonic.duration_since(self.monotonic) < SESSION_LIFETIME
            && now
                .wall
                .duration_since(self.wall)
                .is_ok_and(|age| age < SESSION_LIFETIME)
    }
}

/// Owned by one running UI router. Only digests and issue times live
/// here. The MCP service has its own verifier.
#[derive(Default)]
struct EditorSessions {
    active: VecDeque<(String, SessionTime)>,
}

impl EditorSessions {
    fn issue(&mut self, now: SessionTime) -> String {
        self.active.retain(|(_, issued)| issued.valid_at(now));
        if self.active.len() >= MAX_SESSIONS {
            self.active.pop_front();
        }
        let token = format!("ui_{}", ids::new_token());
        self.active.push_back((ids::token_hash(&token), now));
        token
    }

    fn accepts(&mut self, token: &str, now: SessionTime) -> bool {
        if token.len() != 67 || !token.starts_with("ui_") {
            return false;
        }
        self.active.retain(|(_, issued)| issued.valid_at(now));
        self.active
            .iter()
            .any(|(digest, _)| ids::token_matches(token, digest))
    }
}

/// The web editor's router for `backend`, authenticated with `user_token`
/// (constant-time comparison) and accepting the extra Host and Origin
/// values the MCP endpoint accepts.
pub fn router(
    backend: RepoBackend,
    user_token: String,
    allowed_hosts: &[String],
    allowed_origins: &[String],
    ports: std::sync::Weak<dyn accord_ui::EditorPort>,
) -> axum::Router {
    let backend = Arc::new(backend);
    let owner_hash = ids::token_hash(&user_token);
    let sessions = Arc::new(Mutex::new(EditorSessions::default()));
    let mut auth = UiAuth::new({
        let owner_hash = owner_hash.clone();
        let sessions = Arc::clone(&sessions);
        move |token| {
            (ids::token_matches(token, &owner_hash)
                || sessions
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .accepts(token, SessionTime::now()))
            .then(|| "user".to_owned())
        }
    })
    .with_ports(ports)
    .with_session_issuer(move |token| {
        ids::token_matches(token, &owner_hash).then(|| {
            let fresh = sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .issue(SessionTime::now());
            (fresh, SESSION_LIFETIME.as_secs())
        })
    });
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
    store: accord_store::Store,
    repo: ConfigRepo,
    /// Service round limits, shown where a check has no `max_rounds`:
    /// design, plan, review cycles, corrections.
    limits: PreviewLimits,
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
    let mut by = ChangeBy::new(Actor::WebEditor);
    by.credential = Some("owner".into());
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

impl RepoBackend {
    /// A backend over `repo`; `start_sync` is what the start-up sync
    /// committed, reported by [`ConfigBackend::status`].
    pub fn new(
        repo: ConfigRepo,
        config: &Config,
        start_sync: Option<SyncReport>,
        store: accord_store::Store,
    ) -> Self {
        let l = &config.limits;
        RepoBackend {
            store,
            repo,
            limits: PreviewLimits {
                design: limit(l.max_design_rounds),
                breakdown: limit(l.max_plan_rounds),
                review: limit(l.max_review_cycles),
                correction: limit(l.max_correction_rounds),
            },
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

    fn document(d: &accord_config::Document) -> Document {
        Document {
            project_revisions: Default::default(),
            parsed: parsed(&d.yaml),
            problems: problems(&d.problems, Some(&d.yaml)),
            yaml: d.yaml.clone(),
            exists: d.exists,
            agent_order: None,
        }
    }
}

#[async_trait]
impl ConfigBackend for RepoBackend {
    async fn usage(&self, objective: Option<String>, after: i64) -> BackendResult<Value> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            store.read(|tx| usage::read(tx, objective.as_deref(), after))
        })
        .await
        .map_err(|e| BackendError::Internal(e.to_string()))?
        .map_err(|e| match e {
            accord_store::StoreError::NotFound(_) => {
                BackendError::NotFound("Objective not found".into())
            }
            _ => BackendError::Internal("Could not read activity".into()),
        })
    }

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
            project_revisions: Default::default(),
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
        Ok(validation(yaml, &v.problems, true))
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
                Ok(self.limits.preview(plan, &pv.entries, req.difficulty))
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
                Ok(self.limits.preview(name, &entries, req.difficulty))
            }
            (None, None) => Err(BackendError::BadRequest("give yaml or name".into())),
        }
    }

    async fn save_plan(&self, name: &str, yaml: &str, note: ChangeNote) -> BackendResult<Saved> {
        let (n, y, b) = (name.to_owned(), yaml.to_owned(), by(&note));
        let c = self
            .run(Some(yaml.to_owned()), move |r| {
                r.save_plan_checked(&n, &y, &b, note.expected_sha256.as_deref())
            })
            .await?;
        Ok(saved(&c))
    }

    async fn delete_plan(&self, name: &str, note: ChangeNote) -> BackendResult<Saved> {
        let (n, b) = (name.to_owned(), by(&note));
        let c = self
            .run(None, move |r| {
                r.delete_plan_checked(&n, &b, note.expected_sha256.as_deref())
            })
            .await?;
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
        Ok(validation(yaml, &v.problems, false))
    }

    async fn save_selector(&self, yaml: &str, note: ChangeNote) -> BackendResult<Saved> {
        let (y, b) = (yaml.to_owned(), by(&note));
        let c = self
            .run(Some(yaml.to_owned()), move |r| {
                r.save_selector_checked(&y, &b, note.expected_sha256.as_deref())
            })
            .await?;
        Ok(saved(&c))
    }

    async fn get_projects(&self) -> BackendResult<Document> {
        let d = self.run(None, |r| r.get_projects()).await?;
        let mut document = Self::document(&d);
        if let Ok(spec) = accord_plan::ProjectsSpec::from_yaml(&d.yaml) {
            document.project_revisions = spec
                .projects
                .into_iter()
                .map(|p| (p.name.clone(), p.revision()))
                .collect();
        }
        Ok(document)
    }

    async fn validate_projects(&self, yaml: &str) -> BackendResult<Validation> {
        let y = yaml.to_owned();
        let v = self
            .run(Some(y.clone()), move |r| r.validate_projects(&y))
            .await?;
        Ok(validation(yaml, &v.problems, false))
    }

    async fn save_projects(&self, yaml: &str, note: ChangeNote) -> BackendResult<Saved> {
        let (y, b) = (yaml.to_owned(), by(&note));
        let c = self
            .run(Some(yaml.to_owned()), move |r| {
                r.save_projects_checked(&y, &b, note.expected_sha256.as_deref())
            })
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
        let c = self
            .run(None, move |r| {
                r.save_project_checked(&spec, &b, note.expected_sha256.as_deref())
            })
            .await?;
        Ok(saved(&c))
    }

    async fn delete_project(&self, name: &str, note: ChangeNote) -> BackendResult<Saved> {
        let (n, b) = (name.to_owned(), by(&note));
        let c = self
            .run(None, move |r| {
                r.delete_project_checked(&n, &b, note.expected_sha256.as_deref())
            })
            .await?;
        Ok(saved(&c))
    }

    async fn list_skills(&self) -> BackendResult<Vec<SkillSummary>> {
        let (skills, installed) = self
            .run(None, |r| {
                let list = r.list_skills()?;
                let mut out = Vec::new();
                for s in list {
                    let doc = r.get_skill(&s.name)?;
                    out.push((s, doc.content));
                }
                Ok((out, r.installed_skills()?))
            })
            .await?;
        Ok(skills
            .into_iter()
            .map(|(s, text)| SkillSummary {
                source: None,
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
            .chain(installed.into_iter().map(|s| SkillSummary {
                source: Some(s.source.to_owned()),
                title: format!("Managed by {}", s.source),
                bytes: s.bytes,
                name: s.name,
                used_by: s.used_by,
            }))
            .collect())
    }

    async fn get_skill(&self, name: &str) -> BackendResult<Skill> {
        let n = name.to_owned();
        self.run(None, move |r| {
            let markdown = match r.installed_skill(&n)? {
                Some(text) => text,
                None => r.get_skill(&n)?.content,
            };
            Ok(Skill { name: n, markdown })
        })
        .await
    }

    async fn save_skill(
        &self,
        name: &str,
        markdown: &str,
        note: ChangeNote,
    ) -> BackendResult<Saved> {
        let (n, m, b) = (name.to_owned(), markdown.to_owned(), by(&note));
        let c = self
            .run(None, move |r| {
                r.save_skill_checked(&n, &m, &b, note.expected_sha256.as_deref())
            })
            .await?;
        Ok(saved(&c))
    }

    async fn delete_skill(&self, name: &str, note: ChangeNote) -> BackendResult<Saved> {
        let (n, b) = (name.to_owned(), by(&note));
        let c = self
            .run(None, move |r| {
                r.delete_skill_checked(&n, &b, note.expected_sha256.as_deref())
            })
            .await?;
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
            builtin_outputs: accord_ui::fields::builtin_outputs(),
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
                    Some(a) => match c.credential {
                        Some(credential) => format!("{credential} ({})", a.label()),
                        None => a.label().to_owned(),
                    },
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

#[cfg(test)]
mod session_tests {
    use super::*;

    #[test]
    fn expires_at_one_hour_on_either_clock_and_refuses_clock_rollback() {
        let issued = SessionTime::now();
        for expired in [
            SessionTime {
                wall: issued.wall + SESSION_LIFETIME,
                ..issued
            },
            SessionTime {
                monotonic: issued.monotonic + SESSION_LIFETIME,
                ..issued
            },
            SessionTime {
                wall: issued.wall - Duration::from_secs(1),
                ..issued
            },
        ] {
            let mut sessions = EditorSessions::default();
            let token = sessions.issue(issued);
            let almost = SESSION_LIFETIME - Duration::from_secs(1);
            assert!(sessions.accepts(
                &token,
                SessionTime {
                    wall: issued.wall + almost,
                    monotonic: issued.monotonic + almost
                }
            ));
            assert!(!sessions.accepts(&token, expired));
            assert!(!sessions.accepts(&token, issued));
        }
    }

    #[test]
    fn evicts_oldest_session_and_cannot_reuse_token_on_another_router() {
        let now = SessionTime::now();
        let mut sessions = EditorSessions::default();
        let first = sessions.issue(now);
        let second = sessions.issue(now);
        for _ in 2..MAX_SESSIONS {
            sessions.issue(now);
        }
        assert!(sessions.accepts(&first, now));
        let newest = sessions.issue(now);
        assert_eq!(sessions.active.len(), MAX_SESSIONS);
        assert!(!sessions.accepts(&first, now));
        assert!(sessions.accepts(&second, now));
        assert!(sessions.accepts(&newest, now));
        assert!(!EditorSessions::default().accepts(&newest, now));
    }
}
