//! Test harness: a real store + engine + git repository, the scheduler, and
//! fake providers whose workers play their persona by calling the engine
//! directly as the attempt identity (equivalent to calling the MCP tools).

#![allow(dead_code)]

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use accord_board::Board;
use accord_core::config::{ConfigOverrides, ProviderConfig, ProviderKind};
use accord_core::ops::{
    ApprovalSubmit, BaselinePropose, CandidateRecord, EvidenceRecord, ObjectiveCreate, PlanPropose,
    PlanTask, SectionPut, TaskSubmit, VerifyComplete,
};
use accord_core::record::{
    Brief, CheckLevel, CheckResult, Criterion, ObjectiveState, Source, TaskCommit, Verdict,
};
use accord_core::{
    Attempt, AttemptState, Change, Clock, Config, Duration as CoreDuration, Error, Event, Identity,
    Job, JobKind, JobState, Op, Receipt, ReportRequest, TestClock, ids,
};
use accord_engine::{Engine, EngineOptions, persona};
use accord_provider::{CancellationToken, Invocation, Provider, ProviderError, RunResult};
use accord_sched::{Scheduler, SchedulerOptions};
use accord_store::Store;
use serde::Serialize;
use serde_json::Value;
use tempfile::TempDir;
use time::OffsetDateTime;

pub const USER_TOKEN: &str = "user-token-for-sched-tests";
pub const MCP_URL: &str = "http://127.0.0.1:7777/mcp";
pub const INSTANCE: &str = "inst_test";

// ---------------------------------------------------------------- clock

/// Strictly increasing (1ms per reading) so ordering by created_at is
/// deterministic; `advance` jumps forward.
pub struct TickClock {
    inner: TestClock,
}

impl TickClock {
    pub fn new() -> Self {
        TickClock {
            inner: TestClock::new(time::macros::datetime!(2026-03-01 09:00:00 UTC)),
        }
    }
    pub fn advance(&self, d: Duration) {
        self.inner.advance(CoreDuration::from(d));
    }
}

impl Clock for TickClock {
    fn now(&self) -> OffsetDateTime {
        self.inner.advance(CoreDuration::from_millis(1))
    }
}

// ---------------------------------------------------------------- fake provider

pub type BoxFut = Pin<Box<dyn Future<Output = Result<RunResult, ProviderError>> + Send>>;
/// A worker behaviour.
pub type Behavior = Arc<dyn Fn(Ctx) -> BoxFut + Send + Sync>;
/// Computes the plan the default planner proposes.
pub type PlanFn = Arc<dyn Fn(&Board) -> Vec<PlanTask> + Send + Sync>;

/// Knobs of the default workers.
#[derive(Default)]
pub struct Hooks {
    pub plan: Mutex<Option<PlanFn>>,
    /// Review rationale (default "looks right").
    pub review_rationale: Mutex<Option<String>>,
}

/// What a worker run receives.
#[derive(Clone)]
pub struct Ctx {
    pub inv: Invocation,
    pub cancel: CancellationToken,
    pub eng: Engine,
    pub hooks: Arc<Hooks>,
    pub kind: Option<JobKind>,
    pub job: Option<Job>,
}

impl Ctx {
    /// The worker's identity (fails once the attempt ended).
    pub fn who(&self) -> Result<Identity, Error> {
        self.eng.authenticate(Some(&self.inv.mcp.bearer_token))
    }

    /// Plays the default behaviour of the job's persona (on the blocking
    /// pool).
    pub async fn play(&self) -> Result<Receipt, Error> {
        let c = self.clone();
        tokio::task::spawn_blocking(move || play(&c.eng, &c.inv, &c.hooks))
            .await
            .expect("join")
    }

    /// Reports `changes` as the attempt.
    pub async fn report(&self, changes: Vec<Change>) -> Result<Receipt, Error> {
        let c = self.clone();
        tokio::task::spawn_blocking(move || {
            let who = c.who()?;
            report(&c.eng, &who, changes)
        })
        .await
        .expect("join")
    }

    /// A successful result.
    pub fn ok(&self) -> RunResult {
        RunResult {
            session_id: self.inv.session_id.clone(),
            final_message: "done".into(),
            cost_usd: 0.01,
            exit_code: 0,
            ..RunResult::default()
        }
    }
}

/// One recorded invocation.
#[derive(Clone)]
pub struct Call {
    pub inv: Invocation,
    pub kind: Option<JobKind>,
    pub job: Option<Job>,
}

pub struct FakeProvider {
    pub name: String,
    eng: Engine,
    hooks: Arc<Hooks>,
    calls: Mutex<Vec<Call>>,
    behavior: Mutex<Option<Behavior>>,
}

impl FakeProvider {
    pub fn set(&self, b: Behavior) {
        *self.behavior.lock().unwrap() = Some(b);
    }
    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl Provider for FakeProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn run(
        &self,
        inv: Invocation,
        cancel: CancellationToken,
    ) -> Result<RunResult, ProviderError> {
        let job = self
            .eng
            .authenticate(Some(&inv.mcp.bearer_token))
            .ok()
            .and_then(|who| who.job_id().map(str::to_owned))
            .and_then(|id| self.eng.query(|tx| Ok(tx.get_job(&id)?)).ok());
        let kind = job.as_ref().map(|j| j.kind);
        self.calls.lock().unwrap().push(Call {
            inv: inv.clone(),
            kind,
            job: job.clone(),
        });
        if !inv.log_path.as_os_str().is_empty() {
            if let Some(d) = inv.log_path.parent() {
                std::fs::create_dir_all(d).unwrap();
            }
            use std::io::Write;
            let mut log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&inv.log_path)
                .unwrap();
            writeln!(log, "fake worker log for {}", self.name).unwrap();
        }
        let ctx = Ctx {
            inv,
            cancel,
            eng: self.eng.clone(),
            hooks: self.hooks.clone(),
            kind,
            job,
        };
        let b = self.behavior.lock().unwrap().clone();
        match b {
            Some(b) => b(ctx).await,
            None => {
                ctx.play()
                    .await
                    .map_err(|e| ProviderError::Config(format!("default worker: {e:?}")))?;
                Ok(ctx.ok())
            }
        }
    }
}

/// A behaviour from an async closure.
pub fn behave<F, Fut>(f: F) -> Behavior
where
    F: Fn(Ctx) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<RunResult, ProviderError>> + Send + 'static,
{
    Arc::new(move |c| Box::pin(f(c)))
}

/// Blocks a run until opened (or cancelled), then plays the default.
#[derive(Clone)]
pub struct Gate {
    open: tokio::sync::watch::Sender<bool>,
    started: Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<()>>>,
    started_tx: tokio::sync::mpsc::UnboundedSender<()>,
}

impl Gate {
    pub fn new() -> Gate {
        let (open, _) = tokio::sync::watch::channel(false);
        let (started_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Gate {
            open,
            started: Arc::new(tokio::sync::Mutex::new(rx)),
            started_tx,
        }
    }
    pub fn open(&self) {
        self.open.send_replace(true);
    }
    pub async fn started(&self) {
        tokio::time::timeout(Duration::from_secs(10), self.started.lock().await.recv())
            .await
            .expect("worker did not start");
    }
    pub fn behavior(&self) -> Behavior {
        let g = self.clone();
        behave(move |c: Ctx| {
            let g = g.clone();
            async move {
                let _ = g.started_tx.send(());
                let mut rx = g.open.subscribe();
                tokio::select! {
                    _ = rx.wait_for(|v| *v) => {}
                    () = c.cancel.cancelled() => {
                        return Err(ProviderError::Cancelled { partial: None });
                    }
                }
                c.play()
                    .await
                    .map_err(|e| ProviderError::Config(format!("{e:?}")))?;
                Ok(c.ok())
            }
        })
    }
}

// ---------------------------------------------------------------- default workers

pub fn val<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).expect("encode")
}

pub fn ch<T: Serialize>(op: Op, v: &T) -> Change {
    Change {
        op,
        id: String::new(),
        expected_rev: None,
        data: Some(val(v)),
    }
}

pub fn ch_id<T: Serialize>(op: Op, id: &str, v: &T) -> Change {
    Change {
        id: id.to_owned(),
        ..ch(op, v)
    }
}

/// Reports `changes` as `who` (request ID derived by the service).
pub fn report(eng: &Engine, who: &Identity, changes: Vec<Change>) -> Result<Receipt, Error> {
    let obj = who.objective_id().unwrap_or_default().to_owned();
    eng.report(
        who,
        ReportRequest {
            objective_id: obj,
            changes,
            ..Default::default()
        },
    )
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.email=w@example.invalid",
            "-c",
            "user.name=worker",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} in {}: {out:?}",
        dir.display()
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Writes a file for the task and commits it (like a real implementer).
pub fn implement_in(dir: &Path, task_id: &str, commit: bool) {
    std::fs::write(
        dir.join(format!("{task_id}.txt")),
        format!("work of {task_id}\n"),
    )
    .unwrap();
    if commit {
        git(dir, &["add", "-A"]);
        git(
            dir,
            &["commit", "-q", "-m", &format!("implement {task_id}")],
        );
    }
}

pub fn default_plan(b: &Board) -> Vec<PlanTask> {
    vec![PlanTask {
        key: "greet".into(),
        title: "Implement greeting".into(),
        description: "write it".into(),
        criteria: b
            .active_criteria()
            .iter()
            .map(|c| c.rec.id.clone())
            .collect(),
        deps: Vec::new(),
        tests: "cargo test".into(),
    }]
}

/// The default changes of the job's persona.
pub fn default_changes(
    b: &Board,
    job: &Job,
    work_dir: &Path,
    hooks: &Hooks,
) -> Result<Vec<Change>, Error> {
    let approve = |id: &str, commit: &str, why: &str| {
        let r = b.record(id).expect("subject record").to_ref();
        ch(
            Op::ApprovalSubmit,
            &ApprovalSubmit {
                target: r,
                candidate_commit: commit.into(),
                verdict: Verdict::Approve,
                rationale: why.into(),
                conditions: Vec::new(),
            },
        )
    };
    Ok(match job.kind {
        JobKind::Research => vec![ch(
            Op::BriefPut,
            &Brief {
                data: None,
                summary: "greeting is expected".into(),
                body: "body".into(),
                sources: vec![Source {
                    title: "issue".into(),
                    ..Default::default()
                }],
            },
        )],
        JobKind::Design => vec![
            ch(
                Op::SectionPut,
                &SectionPut {
                    key: "overview".into(),
                    title: "Overview".into(),
                    body: format!("design round {}", job.round),
                },
            ),
            ch(
                Op::BaselinePropose,
                &BaselinePropose {
                    data: None,
                    rationale: "rationale".into(),
                },
            ),
        ],
        JobKind::Challenge | JobKind::PlanCheck => vec![approve(&job.subject_id, "", "fine")],
        JobKind::Plan => {
            let f = hooks.plan.lock().unwrap().clone();
            let tasks = match f {
                Some(f) => f(b),
                None => default_plan(b),
            };
            vec![ch(Op::PlanPropose, &PlanPropose { tasks, data: None })]
        }
        JobKind::Implement => {
            implement_in(work_dir, &job.subject_id, true);
            vec![ch_id(
                Op::TaskSubmit,
                &job.subject_id,
                &TaskSubmit {
                    data: None,
                    candidate_commit: "0000000000000000000000000000000000000bad".into(),
                    summary: "IMPL-SUMMARY".into(),
                    base_commit: String::new(),
                    branch: String::new(),
                },
            )]
        }
        JobKind::Review => {
            let t = b.task_by_id(&job.subject_id).expect("task");
            let why = hooks
                .review_rationale
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| "looks right".into());
            vec![approve(&job.subject_id, &t.data.candidate_commit, &why)]
        }
        JobKind::Integrate => {
            let tasks: Vec<TaskCommit> =
                serde_json::from_value(job.input.clone().unwrap_or_default()["tasks"].clone())
                    .unwrap_or_default();
            vec![ch(
                Op::CandidateRecord,
                &CandidateRecord {
                    data: None,
                    commit: "0000000000000000000000000000000000000bad".into(),
                    branch: String::new(),
                    tasks,
                    build_command: "make".into(),
                    environment: String::new(),
                    build_result: CheckResult::Pass,
                    build_log: None,
                    notes: "INTEGRATOR-NOTES-XYZ".into(),
                },
            )]
        }
        JobKind::Verify => verify_changes(job, &[]),
        JobKind::Custom => {
            let phase = job
                .input
                .as_ref()
                .and_then(|v| v["phase"].as_str())
                .unwrap_or_default()
                .to_owned();
            vec![ch(
                Op::OutputSubmit,
                &accord_core::ops::OutputSubmit {
                    phase: String::new(),
                    title: format!("DOC-TITLE-{phase}"),
                    summary: format!("DOC-SUMMARY-{phase}"),
                    body: format!("DOC-BODY-{phase}"),
                    data: Some(serde_json::json!({"marker": format!("DOC-DATA-{phase}")})),
                },
            )]
        }
        JobKind::CustomCheck => vec![approve(&job.subject_id, "", "document is fine")],
        JobKind::Consult => {
            let cid = job
                .input
                .as_ref()
                .and_then(|v| v["consultation"].as_str())
                .unwrap_or_default()
                .to_owned();
            let dispute = b
                .consultation_by_id(&cid)
                .is_some_and(|c| c.data.dispute.is_some());
            vec![ch(
                Op::ConsultAnswer,
                &accord_core::ops::ConsultAnswer {
                    answer: format!("CONSULT-ANSWER-{cid}"),
                    ruling: dispute.then_some(accord_core::record::Ruling::Guidance),
                    data: None,
                    consultation: String::new(),
                },
            )]
        }
        JobKind::Manage => vec![ch(
            Op::ManagerReply,
            &accord_core::ops::ManagerReply {
                answer: "MANAGER-REPLY".into(),
                based_on: Vec::new(),
            },
        )],
        JobKind::Supply => {
            let input = job.input.clone().unwrap_or_default();
            vec![ch(
                Op::FieldSupply,
                &accord_core::ops::FieldSupply {
                    name: input["name"].as_str().unwrap_or_default().to_owned(),
                    value: serde_json::json!("SUPPLIED-VALUE"),
                },
            )]
        }
        JobKind::Select => vec![ch(
            Op::PlanSelect,
            &accord_core::ops::PlanSelect {
                difficulty: "medium".into(),
                rationale: "fake selector".into(),
                skip_phases: Vec::new(),
            },
        )],
    })
}

/// Evidence for every criterion in the verify job's input (`fail` names
/// the failing ones), then `verify.complete`.
pub fn verify_changes(job: &Job, fail: &[String]) -> Vec<Change> {
    let crits: Vec<String> =
        serde_json::from_value(job.input.clone().unwrap_or_default()["criteria"].clone())
            .unwrap_or_default();
    let mut out: Vec<Change> = crits
        .iter()
        .map(|c| {
            let res = if fail.contains(c) {
                CheckResult::Fail
            } else {
                CheckResult::Pass
            };
            ch(
                Op::EvidenceRecord,
                &EvidenceRecord {
                    criterion_id: c.clone(),
                    criterion_rev: 0,
                    candidate_id: String::new(),
                    environment: String::new(),
                    procedure: "run it".into(),
                    command: None,
                    exit_code: None,
                    result: res,
                    details: format!("details {res}"),
                    artifacts: Vec::new(),
                },
            )
        })
        .collect();
    out.push(ch(
        Op::VerifyComplete,
        &VerifyComplete {
            data: None,
            summary: "checked".into(),
        },
    ));
    out
}

/// The default worker: authenticates with the attempt token and reports
/// its persona's result.
pub fn play(eng: &Engine, inv: &Invocation, hooks: &Hooks) -> Result<Receipt, Error> {
    let who = eng.authenticate(Some(&inv.mcp.bearer_token))?;
    let job_id = who.job_id().unwrap_or_default().to_owned();
    let job = eng.query(|tx| Ok(tx.get_job(&job_id)?))?;
    let b = eng.board(&job.objective_id)?;
    let changes = default_changes(&b, &job, &inv.work_dir, hooks)?;
    report(eng, &who, changes)
}

// ---------------------------------------------------------------- fixture

pub fn test_config() -> Config {
    let mut cfg = Config::default();
    for (name, p) in cfg.providers.iter_mut() {
        *p = ProviderConfig {
            kind: ProviderKind::Script,
            binary: format!("/nonexistent/{name}"),
            args: Vec::new(),
            env: Default::default(),
        };
    }
    let l = &mut cfg.limits;
    l.max_concurrent_jobs = 10;
    l.max_concurrent_provider = 10;
    l.max_attempts_per_job = 3;
    l.job_timeout = CoreDuration::from_secs(60);
    l.lease_duration = CoreDuration::from_mins(2);
    l.retry_backoff_base = CoreDuration::from_millis(1);
    l.retry_backoff_max = CoreDuration::from_millis(2);
    cfg
}

/// A scheduler on `eng` with the fake providers, registered as the
/// engine's inspector.
pub fn make_scheduler(
    eng: &Engine,
    data_dir: &Path,
    clock: &Arc<TickClock>,
    provs: &HashMap<String, Arc<FakeProvider>>,
    instance: &str,
) -> Arc<Scheduler> {
    let provs = provs.clone();
    let s = Scheduler::new(SchedulerOptions {
        engine: eng.clone(),
        data_dir: data_dir.to_path_buf(),
        instance: instance.into(),
        tick: Duration::from_millis(50),
        clock: clock.clone(),
        mcp_url: MCP_URL.into(),
        providers: Some(Arc::new(move |name: &str, _cfg: &ProviderConfig| {
            provs
                .get(name)
                .cloned()
                .map(|p| p as Arc<dyn Provider>)
                .ok_or_else(|| ProviderError::Config(format!("no fake provider {name}")))
        })),
    });
    eng.set_inspector(Some(s.inspector()));
    s
}

pub struct Fx {
    pub dir: TempDir,
    _repo_dir: TempDir,
    pub repo: PathBuf,
    pub base: String,
    pub cfg: Config,
    pub clock: Arc<TickClock>,
    pub store: Store,
    pub eng: Engine,
    pub sched: Arc<Scheduler>,
    pub hooks: Arc<Hooks>,
    pub provs: HashMap<String, Arc<FakeProvider>>,
    pub plans: std::sync::Mutex<Option<Arc<accord_engine::StaticPlanSource>>>,
}

impl Fx {
    pub fn new() -> Fx {
        Fx::with_config(test_config())
    }

    pub fn with_config(cfg: Config) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = tempfile::tempdir().unwrap();
        let repo = repo_dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        accord_core::trust::grant(dir.path(), &repo).expect("trust fixture repository");
        let clock = Arc::new(TickClock::new());
        let clk: Arc<dyn Clock> = clock.clone();
        let store = Store::open(dir.path(), clk).unwrap();
        Self::on_store(cfg, dir, repo_dir, repo, base, clock, store)
    }

    /// Start fresh workers on the same store after changing the fixture configuration.
    pub fn reopen(self) -> Fx {
        let next = Self::on_store(
            self.cfg,
            self.dir,
            self._repo_dir,
            self.repo,
            self.base,
            self.clock,
            self.store,
        );
        if let Some(source) = self.plans.into_inner().unwrap() {
            next.eng.set_plan_source(source.clone());
            *next.plans.lock().unwrap() = Some(source);
        }
        next
    }

    fn on_store(
        cfg: Config,
        dir: TempDir,
        repo_dir: TempDir,
        repo: PathBuf,
        base: String,
        clock: Arc<TickClock>,
        store: Store,
    ) -> Fx {
        let eng = Engine::new(EngineOptions {
            store: store.clone(),
            config: cfg.clone(),
            version: "test".into(),
            instance: INSTANCE.into(),
            clock: clock.clone(),
            user_token: USER_TOKEN.into(),
            inspector: None,
            data_dir: dir.path().to_path_buf(),
        })
        .unwrap();
        let hooks = Arc::new(Hooks::default());
        let mut provs = HashMap::new();
        for name in cfg.providers.keys() {
            provs.insert(
                name.clone(),
                Arc::new(FakeProvider {
                    name: name.clone(),
                    eng: eng.clone(),
                    hooks: hooks.clone(),
                    calls: Mutex::new(Vec::new()),
                    behavior: Mutex::new(None),
                }),
            );
        }
        let sched = make_scheduler(&eng, dir.path(), &clock, &provs, INSTANCE);
        Fx {
            dir,
            _repo_dir: repo_dir,
            repo,
            base,
            cfg,
            clock,
            store,
            eng,
            sched,
            hooks,
            provs,
            plans: std::sync::Mutex::new(None),
        }
    }

    /// A scheduler on this fixture's engine (registered as its inspector).
    pub fn new_scheduler(&self, instance: &str) -> Arc<Scheduler> {
        make_scheduler(
            &self.eng,
            self.dir.path(),
            &self.clock,
            &self.provs,
            instance,
        )
    }

    pub fn prov(&self, name: &str) -> &Arc<FakeProvider> {
        &self.provs[name]
    }

    /// Every behaviour of every provider set to `b`.
    pub fn set_all(&self, b: Behavior) {
        for p in self.provs.values() {
            p.set(b.clone());
        }
    }

    pub fn all_calls(&self) -> Vec<Call> {
        let mut v: Vec<Call> = self.provs.values().flat_map(|p| p.calls()).collect();
        v.sort_by_key(|c| c.job.as_ref().map(|j| j.created_at));
        v
    }

    pub fn calls_of(&self, kind: JobKind) -> Vec<Call> {
        self.provs
            .values()
            .flat_map(|p| p.calls())
            .filter(|c| c.kind == Some(kind))
            .collect()
    }

    /// Creates an objective (two required criteria).
    pub fn create(&self, overrides: Option<ConfigOverrides>) -> String {
        self.create_with(overrides, None)
    }

    /// Adds a user plan to the engine's plan source (validated against the
    /// fixture config); `edit` turns the built-in `full` YAML into it.
    pub fn add_plan(&self, name: &str, edit: impl Fn(&str) -> String) {
        let src = self.plan_source();
        let yaml = edit(accord_plan::builtin::FULL).replace("name: full", &format!("name: {name}"));
        let cfg = self.cfg.clone();
        src.update(|snap| {
            let ctx = accord_plan::ConfigContext {
                config: &cfg,
                config_dir: None,
            };
            let entry = accord_plan::PlanEntry::from_yaml(
                name,
                accord_plan::PlanOrigin::User {
                    path: format!("{name}.yaml").into(),
                    overrides_builtin: false,
                },
                yaml.clone(),
                &ctx,
            );
            assert!(entry.is_valid(), "plan {name}: {:?}", entry.problems);
            snap.library.insert(entry);
        });
    }

    /// The fixture's static plan source (installed on first use).
    pub fn plan_source(&self) -> Arc<accord_engine::StaticPlanSource> {
        let mut g = self.plans.lock().unwrap();
        if let Some(p) = g.as_ref() {
            return p.clone();
        }
        let p = Arc::new(accord_engine::StaticPlanSource::builtin(&self.cfg));
        self.eng.set_plan_source(p.clone());
        *g = Some(p.clone());
        p
    }

    /// Creates an objective that runs `plan` (two required criteria).
    pub fn create_plan(&self, plan: &str) -> String {
        self.create_with(None, Some(plan))
    }

    fn create_with(&self, overrides: Option<ConfigOverrides>, plan: Option<&str>) -> String {
        let p = ObjectiveCreate {
            title: "Add greeting".into(),
            description: "Make the tool greet.".into(),
            repo_path: self.repo.display().to_string(),
            base_branch: "main".into(),
            criteria: vec![
                Criterion {
                    text: "prints hello".into(),
                    required: true,
                    check: CheckLevel::System,
                },
                Criterion {
                    text: "has tests".into(),
                    required: true,
                    check: CheckLevel::Unit,
                },
            ],
            overrides,
            plan: plan.map(str::to_owned),
            ..Default::default()
        };
        let r = self
            .eng
            .report(
                &Identity::User,
                ReportRequest {
                    request_id: ids::new_request_id(),
                    changes: vec![ch(Op::ObjectiveCreate, &p)],
                    ..Default::default()
                },
            )
            .expect("objective.create");
        r.objective_id
    }

    pub fn board(&self, obj: &str) -> Board {
        self.eng.board(obj).expect("board")
    }

    pub fn obj_state(&self, obj: &str) -> ObjectiveState {
        self.board(obj).objective_state()
    }

    pub fn jobs(&self, obj: &str) -> Vec<Job> {
        self.eng.query(|tx| Ok(tx.list_jobs(obj)?)).unwrap()
    }

    pub fn job(&self, id: &str) -> Job {
        self.eng.query(|tx| Ok(tx.get_job(id)?)).unwrap()
    }

    pub fn jobs_of(&self, obj: &str, kind: JobKind) -> Vec<Job> {
        self.jobs(obj)
            .into_iter()
            .filter(|j| j.kind == kind)
            .collect()
    }

    pub fn attempts(&self, job: &str) -> Vec<Attempt> {
        self.eng
            .query(|tx| Ok(tx.list_attempts_by_job(job)?))
            .unwrap()
    }

    pub fn running_attempts(&self) -> Vec<Attempt> {
        self.eng
            .query(|tx| Ok(tx.list_attempts_by_state(AttemptState::Running)?))
            .unwrap()
    }

    pub fn events(&self, typ: &str) -> Vec<Event> {
        self.eng
            .query(|tx| Ok(tx.events_after("", 0, 100_000)?.0))
            .unwrap()
            .into_iter()
            .filter(|e| e.event_type == typ)
            .collect()
    }

    /// One tick, then waits for the executors it started.
    pub async fn tick(&self) -> usize {
        let n = self.sched.tick_once().await.expect("tick");
        self.sched.wait_idle().await;
        n
    }

    /// Ticks (waiting for executors each time) until `cond` holds.
    pub async fn step_until(&self, what: &str, cond: impl Fn(&Fx) -> bool) {
        for _ in 0..400 {
            if cond(self) {
                return;
            }
            self.tick().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("step_until {what}: condition never held");
    }

    /// Starts the scheduler loop.
    pub fn start(&self) -> (CancellationToken, tokio::task::JoinHandle<()>) {
        let t = CancellationToken::new();
        let s = self.sched.clone();
        let t2 = t.clone();
        let h = tokio::spawn(async move { s.run(t2).await });
        (t, h)
    }

    /// Polls `cond` until it holds or `secs` elapse.
    pub async fn wait_for(&self, what: &str, secs: u64, cond: impl Fn(&Fx) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
        while tokio::time::Instant::now() < deadline {
            if cond(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let jobs: Vec<String> = self
            .eng
            .query(|tx| Ok(tx.list_jobs_by_state(JobState::Queued)?))
            .unwrap()
            .iter()
            .map(|j| format!("{} {} {}", j.kind, j.state, j.error))
            .collect();
        panic!("timed out waiting for {what}; queued jobs: {jobs:?}");
    }

    /// Sets an objective's state white-box.
    pub fn set_record_state(&self, id: &str, state: &str) {
        self.eng
            .exec(|tx| {
                tx.update_record(id, None, state, None, "user", &ids::new_request_id())?;
                Ok(())
            })
            .unwrap();
    }

    /// Mimics a claim by another (dead) instance: job running, attempt
    /// running owned by `owner`, token issued. Returns the attempt and the
    /// token.
    pub fn crashed_claim(&self, job_id: &str, owner: &str, session: &str) -> (Attempt, String) {
        self.eng
            .exec(|tx| {
                let mut j = tx.get_job(job_id)?;
                let n = j.attempts + 1;
                let now = tx.now();
                let id = ids::attempt_id(&j.id, n);
                let at = Attempt {
                    id: id.clone(),
                    job_id: j.id.clone(),
                    n,
                    state: AttemptState::Running,
                    owner: owner.into(),
                    session_id: session.into(),
                    request_id: ids::attempt_request_id(&id),
                    lease_expires_at: now + time::Duration::hours(1),
                    started_at: now,
                    ended_at: None,
                    error: String::new(),
                    cost_usd: 0.0,
                    log: None,
                    token_hash: String::new(),
                };
                tx.create_attempt(&at)?;
                j.state = JobState::Running;
                j.attempts = n;
                tx.update_job(&j)?;
                let token = persona::issue_attempt_token(tx, &id)?;
                Ok((tx.get_attempt(&id)?, token))
            })
            .unwrap()
    }
}
