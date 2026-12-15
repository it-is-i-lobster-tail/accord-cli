//! Shared test harness: a temp
//! data dir and git repo, a ticking test clock, the engine, and a scripted
//! worker per job kind that plays the personas through the public API.
//!
//! Workers get their identity the way the scheduler gives it: the claim
//! (in `Engine::exec`) marks the job running, creates the attempt and issues
//! its token via `persona::issue_attempt_token`; the worker authenticates
//! with that token and the harness finishes the attempt with
//! `finish_attempt`.

#![allow(dead_code)]

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use accord_board::{Board, OverviewView};
use accord_core::ops::{
    ApprovalSubmit, BaselinePropose, CandidateRecord, EvidenceRecord, PlanPropose, PlanTask,
    SectionPut, TaskSubmit, VerifyComplete,
};
use accord_core::record::{
    Answer, Brief, CheckLevel, CheckResult, Criterion, Ref, Source, Task, TaskCommit, Verdict,
};
use accord_core::service::{ActivityRequest, GetRecordRequest};
use accord_core::{
    AssignmentState, Attempt, AttemptState, Change, Clock, Code, Config, Duration, Error,
    FixedInspector, Identity, Job, JobKind, JobState, ObservedCommit, Op, Persona, Receipt, Record,
    ReportRequest, TestClock, ids,
};
use accord_engine::{AttemptOutcome, Engine, EngineOptions, OutcomeKind, persona};
use accord_store::Store;
use serde::Serialize;
use serde_json::Value;
use tempfile::TempDir;
use time::OffsetDateTime;

pub const USER_TOKEN: &str = "user-token-for-tests";
pub const FAKE_OBJECTIVE: &str = "harness-fake-objective";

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
        self.inner.advance(d);
    }
}

impl Clock for TickClock {
    fn now(&self) -> OffsetDateTime {
        self.inner.advance(Duration::from_millis(1))
    }
}

// ---------------------------------------------------------------- config

/// Two providers so provider independence is exercised.
pub fn test_config() -> Config {
    let mut cfg = Config::default();
    cfg.limits.max_design_rounds = 2;
    cfg.limits.max_plan_rounds = 2;
    cfg.limits.max_review_cycles = 2;
    cfg.limits.max_correction_rounds = 2;
    cfg.limits.max_attempts_per_job = 3;
    cfg
}

/// Only claude.
pub fn single_provider_config() -> Config {
    let mut cfg = test_config();
    cfg.providers.remove("codex");
    // The built-in plans name the profile "codex"; it now runs on the
    // only provider (as every role did when roles named claude).
    if let Some(p) = cfg.profiles.get("claude").cloned() {
        cfg.profiles.insert("codex".into(), p);
    }
    cfg
}

// ---------------------------------------------------------------- changes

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

pub fn ch_nil(op: Op) -> Change {
    Change {
        op,
        id: String::new(),
        expected_rev: None,
        data: None,
    }
}

pub fn ch_id<T: Serialize>(op: Op, id: &str, v: &T) -> Change {
    Change {
        id: id.to_owned(),
        ..ch(op, v)
    }
}

pub fn ch_id_nil(op: Op, id: &str) -> Change {
    Change {
        id: id.to_owned(),
        ..ch_nil(op)
    }
}

pub fn want_code<T: std::fmt::Debug>(r: Result<T, Error>, code: Code) -> Error {
    match r {
        Err(e) if e.code == code => e,
        other => panic!("want error code {code}, got {other:?}"),
    }
}

pub fn default_criteria() -> Vec<Criterion> {
    vec![
        Criterion {
            text: "CSV export works end to end".into(),
            required: true,
            check: CheckLevel::System,
        },
        Criterion {
            text: "Export has unit tests".into(),
            required: true,
            check: CheckLevel::Unit,
        },
    ]
}

pub fn crit(text: &str, required: bool) -> Criterion {
    Criterion {
        text: text.into(),
        required,
        check: CheckLevel::System,
    }
}

pub fn job_input(j: &Job) -> Value {
    j.input.clone().unwrap_or(Value::Null)
}

// ---------------------------------------------------------------- harness

/// A worker script: the changes a persona reports for a job.
pub type Behavior = Box<dyn FnMut(&mut Harness, &Job) -> Vec<Change>>;

/// A claimed attempt with its token and identity.
#[derive(Debug, Clone)]
pub struct Claimed {
    pub attempt: Attempt,
    pub token: String,
    pub who: Identity,
}

pub struct Harness {
    pub name: String,
    pub dir: TempDir,
    _repo_dir: TempDir,
    pub repo: String,
    pub cfg: Config,
    pub clock: Arc<TickClock>,
    pub store: Store,
    pub eng: Engine,
    pub inspector: Arc<FixedInspector>,
    /// Mirror worker payload commits into the inspector before reporting.
    pub mirror_inspector: bool,
    pub obj: String,
    pub n: u64,
    pub on: HashMap<JobKind, Behavior>,
    pub commits: u32,
    pub commit_ch: u32,
    pub plan_fn: Option<fn(&Harness) -> Vec<PlanTask>>,
    pub ran: Vec<JobKind>,
    /// The plan source installed by [`Harness::plan_source`].
    pub plans: Option<Arc<accord_engine::StaticPlanSource>>,
}

pub fn git_repo() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    let run = |args: &[&str], cwd: &Path| {
        let out = Command::new("git")
            .args(["-c", "user.email=t@example.invalid", "-c", "user.name=t"])
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    run(
        &["init", "-q", "-b", "main", repo.to_str().expect("utf8")],
        dir.path(),
    );
    run(&["commit", "-q", "--allow-empty", "-m", "init"], &repo);
    dir
}

impl Harness {
    pub fn new(name: &str) -> Harness {
        Harness::with_config(name, test_config())
    }

    pub fn with_config(name: &str, cfg: Config) -> Harness {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo_dir = git_repo();
        let repo = repo_dir.path().join("repo").display().to_string();
        accord_core::trust::grant(dir.path(), std::path::Path::new(&repo))
            .expect("trust fixture repository");
        let clock = Arc::new(TickClock::new());
        let inspector = Arc::new(FixedInspector::new());
        let (store, eng) = open(dir.path(), &cfg, &clock, &inspector);
        Harness {
            name: name.into(),
            dir,
            _repo_dir: repo_dir,
            repo,
            cfg,
            clock,
            store,
            eng,
            inspector,
            mirror_inspector: true,
            obj: String::new(),
            n: 0,
            on: HashMap::new(),
            commits: 0,
            commit_ch: 0,
            plan_fn: None,
            ran: Vec::new(),
            plans: None,
        }
    }

    /// The harness's static plan source (installed on first use, kept
    /// across [`Harness::reopen`]).
    pub fn plan_source(&mut self) -> Arc<accord_engine::StaticPlanSource> {
        if let Some(p) = &self.plans {
            return p.clone();
        }
        let p = Arc::new(accord_engine::StaticPlanSource::builtin(&self.cfg));
        self.eng.set_plan_source(p.clone());
        self.plans = Some(p.clone());
        p
    }

    /// Adds (or replaces) a user plan from YAML, which must be valid
    /// against the harness config.
    pub fn add_plan(&mut self, name: &str, yaml: &str) {
        let cfg = self.cfg.clone();
        let src = self.plan_source();
        src.update(|snap| {
            let ctx = accord_plan::ConfigContext {
                config: &cfg,
                config_dir: None,
            };
            let entry = accord_plan::PlanEntry::from_yaml(
                name,
                accord_plan::PlanOrigin::User {
                    path: format!("{name}.yaml").into(),
                    overrides_builtin: accord_plan::builtin::builtin_yaml(name).is_some(),
                },
                yaml.to_owned(),
                &ctx,
            );
            assert!(entry.is_valid(), "plan {name}: {:?}", entry.problems);
            snap.library.insert(entry);
        });
    }

    /// Adds a user plan made from the built-in `full` YAML by `edit` (its
    /// name is set to `name`).
    pub fn add_full_variant(&mut self, name: &str, edit: impl Fn(&str) -> String) {
        let yaml =
            edit(accord_plan::builtin::FULL).replacen("name: full", &format!("name: {name}"), 1);
        self.add_plan(name, &yaml);
    }

    /// Replaces the selector (and keeps the library).
    pub fn set_selector_yaml(&mut self, yaml: &str) {
        let sel = accord_plan::SelectorSpec::from_yaml(yaml).expect("selector yaml");
        let src = self.plan_source();
        src.update(|snap| snap.selector = sel);
    }

    /// Creates the objective with an explicit plan selection.
    pub fn create_with(
        &mut self,
        crits: Vec<Criterion>,
        plan: Option<&str>,
        difficulty: Option<&str>,
        skip: Option<Vec<String>>,
    ) -> Result<String, Error> {
        let crits = if crits.is_empty() {
            default_criteria()
        } else {
            crits
        };
        let p = accord_core::ops::ObjectiveCreate {
            title: "Add CSV export".into(),
            description: "d".into(),
            repo_path: self.repo.clone(),
            base_branch: String::new(),
            criteria: crits,
            overrides: None,
            plan: plan.map(str::to_owned),
            difficulty: difficulty.map(str::to_owned),
            skip_phases: skip,
        };
        let req = ReportRequest {
            request_id: self.req_id(),
            changes: vec![ch(Op::ObjectiveCreate, &p)],
            ..Default::default()
        };
        let r = self.eng.report(&Identity::User, req)?;
        self.obj = r.objective_id;
        Ok(self.obj.clone())
    }

    /// Drops the engine and store and opens new ones on the same data dir.
    pub fn reopen(&mut self) {
        let (store, eng) = open(self.dir.path(), &self.cfg, &self.clock, &self.inspector);
        self.eng = eng;
        self.store = store;
        if let Some(p) = &self.plans {
            self.eng.set_plan_source(p.clone());
        }
    }

    pub fn now(&self) -> OffsetDateTime {
        self.clock.now()
    }

    pub fn req_id(&mut self) -> String {
        self.n += 1;
        format!("req-{}-{}", self.name, self.n)
    }

    pub fn report_as(&mut self, who: &Identity, changes: Vec<Change>) -> Result<Receipt, Error> {
        let req = ReportRequest {
            request_id: self.req_id(),
            objective_id: self.obj.clone(),
            changes,
            ..Default::default()
        };
        self.eng.report(who, req)
    }

    pub fn user(&mut self, changes: Vec<Change>) -> Result<Receipt, Error> {
        self.report_as(&Identity::User, changes)
    }

    pub fn must_user(&mut self, changes: Vec<Change>) -> Receipt {
        self.user(changes).expect("user report")
    }

    /// Creates the objective (default criteria if `crits` is empty).
    pub fn create(&mut self, crits: Vec<Criterion>) -> String {
        let crits = if crits.is_empty() {
            default_criteria()
        } else {
            crits
        };
        let p = accord_core::ops::ObjectiveCreate {
            title: "Add CSV export".into(),
            description: "d".into(),
            repo_path: self.repo.clone(),
            base_branch: String::new(),
            criteria: crits,
            overrides: None,
            ..Default::default()
        };
        let req = ReportRequest {
            request_id: self.req_id(),
            changes: vec![ch(Op::ObjectiveCreate, &p)],
            ..Default::default()
        };
        let r = self
            .eng
            .report(&Identity::User, req)
            .expect("objective.create");
        self.obj = r.objective_id;
        self.obj.clone()
    }

    pub fn board(&self) -> Board {
        self.eng.board(&self.obj).expect("board")
    }

    pub fn overview(&self) -> OverviewView {
        self.board().overview()
    }

    pub fn acceptance(&self) -> accord_board::AcceptanceView {
        self.board().acceptance_view()
    }

    pub fn obj_state(
        &self,
    ) -> (
        accord_core::record::ObjectiveState,
        accord_core::record::Objective,
    ) {
        let b = self.board();
        (b.objective_state(), b.objective_data().clone())
    }

    pub fn activity(&self) -> accord_core::service::Activity {
        let _ = ActivityRequest::default();
        self.eng
            .activity(&Identity::User, &self.obj)
            .expect("activity")
    }

    pub fn jobs_in(&self, state: Option<JobState>) -> Vec<Job> {
        self.activity()
            .jobs
            .into_iter()
            .filter(|j| state.is_none_or(|s| j.state == s))
            .collect()
    }

    pub fn queued(&self) -> Vec<Job> {
        self.jobs_in(Some(JobState::Queued))
    }

    pub fn queued_kinds(&self) -> Vec<String> {
        let mut out: Vec<String> = self.queued().iter().map(|j| j.kind.to_string()).collect();
        out.sort();
        out
    }

    pub fn job(&self, id: &str) -> Job {
        self.activity()
            .jobs
            .into_iter()
            .find(|j| j.id == id)
            .unwrap_or_else(|| panic!("no job {id}"))
    }

    pub fn asg(&self, id: &str) -> accord_core::Assignment {
        self.activity()
            .assignments
            .into_iter()
            .find(|a| a.id == id)
            .unwrap_or_else(|| panic!("no assignment {id}"))
    }

    pub fn find_asg(&self, per: Persona, subject: &str) -> Option<accord_core::Assignment> {
        self.activity().assignments.into_iter().find(|a| {
            a.persona == per && a.subject_id == subject && a.state == AssignmentState::Active
        })
    }

    pub fn rec(&self, id: &str) -> Record {
        self.eng
            .get_record(
                &Identity::User,
                GetRecordRequest {
                    id: id.into(),
                    history: false,
                },
            )
            .expect("get_record")
            .record
    }

    pub fn target_ref(&self, id: &str) -> Ref {
        self.rec(id).to_ref()
    }

    pub fn task_data(&self, id: &str) -> Task {
        self.rec(id).decode::<Task>().expect("task")
    }

    pub fn crit_ids(&self) -> Vec<String> {
        self.board()
            .active_criteria()
            .iter()
            .map(|c| c.rec.id.clone())
            .collect()
    }

    pub fn open_questions(&self) -> Vec<accord_board::Question> {
        self.board().open_questions().into_iter().cloned().collect()
    }

    pub fn answer(&mut self, qid: &str, a: Answer) {
        self.must_user(vec![ch_id(Op::QuestionAnswer, qid, &a)]);
    }

    pub fn max_seq(&self) -> i64 {
        self.eng.query(|tx| Ok(tx.max_seq()?)).expect("max_seq")
    }

    pub fn job_count(&self) -> usize {
        self.eng
            .query(|tx| Ok(tx.list_jobs(&self.obj)?.len()))
            .expect("jobs")
    }

    // ------------------------------------------------------------ workers

    /// Mimics the scheduler's claim: attempt N = max(job.attempts, prior N)+1,
    /// job running, attempt token issued.
    pub fn claim(&self, job_id: &str) -> Claimed {
        let (attempt, token) = self
            .eng
            .exec(|tx| {
                let mut j = tx.get_job(job_id)?;
                if j.state != JobState::Queued {
                    return Err(Error::conflict(format!("job {} is {}", j.id, j.state)));
                }
                let mut n = j.attempts;
                for p in tx.list_attempts_by_job(&j.id)? {
                    n = n.max(p.n);
                }
                n += 1;
                let now = tx.now();
                let id = ids::attempt_id(&j.id, n);
                let at = Attempt {
                    id: id.clone(),
                    job_id: j.id.clone(),
                    n,
                    state: AttemptState::Running,
                    owner: "inst-1".into(),
                    session_id: String::new(),
                    request_id: ids::attempt_request_id(&id),
                    lease_expires_at: now + time::Duration::minutes(1),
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
                let at = tx.get_attempt(&id)?;
                Ok((at, token))
            })
            .expect("claim");
        let who = self.eng.authenticate(Some(&token)).expect("authenticate");
        Claimed {
            attempt,
            token,
            who,
        }
    }

    pub fn finish(&self, c: &Claimed, kind: OutcomeKind, msg: &str, code: &str) {
        self.finish_attempt(&c.attempt, kind, msg, code);
    }

    pub fn finish_attempt(&self, at: &Attempt, kind: OutcomeKind, msg: &str, code: &str) {
        let out = AttemptOutcome {
            error: msg.into(),
            error_code: code.into(),
            session_id: format!("sess-{}", at.job_id),
            cost_usd: 0.01,
            ..AttemptOutcome::new(&at.id, kind)
        };
        self.eng.finish_attempt(out).expect("finish_attempt");
    }

    fn behave(&mut self, j: &Job) -> Vec<Change> {
        if let Some(mut b) = self.on.remove(&j.kind) {
            let out = b(self, j);
            self.on.insert(j.kind, b);
            out
        } else {
            default_behavior(self, j)
        }
    }

    /// Copies the commits a worker claims into the inspector, so observed
    /// and claimed agree (tests of disagreement turn this off).
    fn mirror(&self, changes: &[Change]) {
        if !self.mirror_inspector {
            return;
        }
        for c in changes {
            match c.op {
                Op::TaskSubmit => {
                    if let Ok(p) = c.decode::<TaskSubmit>() {
                        self.inspector.set_task(
                            &self.obj,
                            &c.id,
                            ObservedCommit {
                                base: p.base_commit,
                                head: p.candidate_commit,
                                branch: p.branch,
                            },
                        );
                    }
                }
                Op::CandidateRecord => {
                    if let Ok(p) = c.decode::<CandidateRecord>() {
                        self.inspector.set_integration(
                            &self.obj,
                            ObservedCommit {
                                base: String::new(),
                                head: p.commit,
                                branch: p.branch,
                            },
                        );
                    }
                }
                _ => {}
            }
        }
    }

    /// Plays the job's persona: claim, report, finish.
    pub fn run_job(&mut self, j: &Job) -> Result<Receipt, Error> {
        let c = self.claim(&j.id);
        let changes = self.behave(j);
        self.mirror(&changes);
        let req = ReportRequest {
            request_id: c.attempt.request_id.clone(),
            objective_id: self.obj.clone(),
            changes,
            note: format!("worker {}", j.kind),
            ..Default::default()
        };
        let res = self.eng.report(&c.who, req.clone());
        self.ran.push(j.kind);
        // A result refused while a request that blocks it is open: like a
        // real worker, report the rest and end the run (it parks).
        if let Err(e) = &res
            && e.code == Code::Gate
            && e.details.as_ref().and_then(|d| d.get("park")) == Some(&serde_json::json!(true))
        {
            let terminal = accord_core::ops::terminal_ops(j.kind);
            let rest: Vec<Change> = req
                .changes
                .iter()
                .filter(|c| !terminal.contains(&c.op))
                .cloned()
                .collect();
            let first = if rest.is_empty() {
                None
            } else {
                Some(self.eng.report(
                    &c.who,
                    ReportRequest {
                        request_id: format!("{}-rest", req.request_id),
                        changes: rest,
                        ..req.clone()
                    },
                ))
            };
            self.finish(&c, OutcomeKind::Retry, "no result", "");
            return match first {
                Some(r) => r,
                None => res,
            };
        }
        match &res {
            Err(e) => self.finish(&c, OutcomeKind::Rejected, &e.message, e.code.as_str()),
            Ok(_) => self.finish(&c, OutcomeKind::Succeeded, "", ""),
        }
        res
    }

    /// Runs the oldest queued job; `None` if none.
    pub fn step(&mut self) -> Option<(Job, Result<Receipt, Error>)> {
        let j = self.queued().into_iter().next()?;
        let r = self.run_job(&j);
        Some((j, r))
    }

    /// Runs queued jobs until none remain; panics on a rejected report.
    pub fn run_all(&mut self) {
        for _ in 0..200 {
            let Some((j, r)) = self.step() else { return };
            if let Err(e) = r {
                panic!("job {} ({}) rejected: {e:?}", j.id, j.kind);
            }
        }
        panic!("run_all: too many jobs");
    }

    /// Runs queued jobs until one of kind `k` is queued (not run).
    pub fn run_until(&mut self, k: JobKind) -> Job {
        for _ in 0..200 {
            let q = self.queued();
            assert!(
                !q.is_empty(),
                "run_until {k}: no queued jobs (ran {:?})",
                self.ran
            );
            if let Some(j) = q.iter().find(|j| j.kind == k) {
                return j.clone();
            }
            if let Err(e) = self.run_job(&q[0]) {
                panic!("job {} rejected: {e:?}", q[0].kind);
            }
        }
        panic!("run_until: too many jobs");
    }

    pub fn default_plan(&self) -> Vec<PlanTask> {
        if let Some(f) = self.plan_fn {
            return f(self);
        }
        vec![PlanTask {
            key: "export".into(),
            title: "Implement export".into(),
            description: "write it".into(),
            criteria: self.crit_ids(),
            deps: Vec::new(),
            tests: "go test".into(),
        }]
    }

    // ------------------------------------------------------------ extra identities

    /// Creates (white-box) an extra active assignment for `per` plus a
    /// running attempt for it, and returns the attempt's identity. The
    /// attempt's job lives outside the objective so the board never sees
    /// it.
    pub fn agent(&mut self, per: Persona, subject: &str, provider: &str) -> Identity {
        self.n += 1;
        let id = format!("asg_test_{per}_{provider}_{}", self.n);
        let a = accord_core::Assignment {
            id: id.clone(),
            objective_id: self.obj.clone(),
            persona: per,
            subject_id: subject.into(),
            agent: String::new(),
            profile: provider.into(),
            provider: provider.into(),
            model: String::new(),
            effort: String::new(),
            session_id: String::new(),
            state: AssignmentState::Active,
            attempts: 0,
            cost_usd: 0.0,
            created_at: accord_core::timefmt::GO_ZERO,
        };
        self.eng
            .exec(|tx| Ok(tx.create_assignment(&a)?))
            .expect("create assignment");
        self.agent_on(&id, default_kind(per))
    }

    /// A running attempt (of a job of `kind` outside the objective) on an
    /// existing assignment; returns its identity.
    pub fn agent_on(&mut self, assignment_id: &str, kind: JobKind) -> Identity {
        self.n += 1;
        let n = self.n;
        let token = self
            .eng
            .exec(|tx| {
                let now = tx.now();
                let key = format!("fake:{}:{n}", self.name);
                // A verify attempt binds to its job's subject (the candidate).
                let subject = match kind {
                    JobKind::Verify => tx.get_assignment(assignment_id)?.subject_id,
                    _ => format!("fake-subject-{n}"),
                };
                let job = Job {
                    id: ids::job_id(&key),
                    objective_id: FAKE_OBJECTIVE.into(),
                    kind,
                    subject_id: subject,
                    subject_rev: 0,
                    round: 0,
                    dedupe_key: key,
                    assignment_id: assignment_id.into(),
                    state: JobState::Running,
                    attempts: 1,
                    attempt_base: 0,
                    abandoned: 0,
                    max_attempts: 3,
                    not_before: now,
                    input: None,
                    error: String::new(),
                    created_at: now,
                    updated_at: now,
                };
                tx.insert_job(&job)?;
                let aid = ids::attempt_id(&job.id, 1);
                tx.create_attempt(&Attempt {
                    id: aid.clone(),
                    job_id: job.id.clone(),
                    n: 1,
                    state: AttemptState::Running,
                    owner: "inst-1".into(),
                    session_id: String::new(),
                    request_id: ids::attempt_request_id(&aid),
                    lease_expires_at: now + time::Duration::minutes(1),
                    started_at: now,
                    ended_at: None,
                    error: String::new(),
                    cost_usd: 0.0,
                    log: None,
                    token_hash: String::new(),
                })?;
                persona::issue_attempt_token(tx, &aid)
            })
            .expect("fake attempt");
        self.eng.authenticate(Some(&token)).expect("authenticate")
    }
}

fn open(
    dir: &Path,
    cfg: &Config,
    clock: &Arc<TickClock>,
    inspector: &Arc<FixedInspector>,
) -> (Store, Engine) {
    let clk: Arc<dyn Clock> = clock.clone();
    let store = Store::open(dir, clk.clone()).expect("open store");
    let eng = Engine::new(EngineOptions {
        store: store.clone(),
        config: cfg.clone(),
        version: "test".into(),
        instance: "inst-1".into(),
        clock: clk,
        user_token: USER_TOKEN.into(),
        inspector: Some(inspector.clone()),
        data_dir: dir.to_path_buf(),
    })
    .expect("engine");
    (store, eng)
}

/// The job kind a white-box agent of `per` attempts by default.
pub fn default_kind(per: Persona) -> JobKind {
    match per {
        Persona::Researcher => JobKind::Research,
        Persona::Architect => JobKind::Design,
        Persona::Challenger => JobKind::Challenge,
        Persona::Planner => JobKind::Plan,
        Persona::Implementer => JobKind::Implement,
        Persona::Reviewer => JobKind::Review,
        Persona::Integrator => JobKind::Integrate,
        Persona::Author => JobKind::Custom,
        Persona::Checker => JobKind::CustomCheck,
        _ => JobKind::Verify,
    }
}

// ---------------------------------------------------------------- default behaviours

pub fn approve_change(h: &Harness, id: &str, commit: &str) -> Change {
    ch(
        Op::ApprovalSubmit,
        &ApprovalSubmit {
            target: h.target_ref(id),
            candidate_commit: commit.into(),
            verdict: Verdict::Approve,
            rationale: "looks right".into(),
            conditions: Vec::new(),
        },
    )
}

pub fn challenge_change(h: &Harness, id: &str, commit: &str, why: &str) -> Change {
    ch(
        Op::ApprovalSubmit,
        &ApprovalSubmit {
            target: h.target_ref(id),
            candidate_commit: commit.into(),
            verdict: Verdict::Challenge,
            rationale: why.into(),
            conditions: vec!["fix it".into()],
        },
    )
}

pub fn default_behavior(h: &mut Harness, j: &Job) -> Vec<Change> {
    match j.kind {
        JobKind::Select => vec![ch(
            Op::PlanSelect,
            &accord_core::ops::PlanSelect {
                difficulty: "medium".into(),
                rationale: "fake selector".into(),
                skip_phases: Vec::new(),
            },
        )],
        JobKind::Research => vec![ch(
            Op::BriefPut,
            &Brief {
                data: None,
                summary: "CSV is expected".into(),
                body: "body".into(),
                sources: vec![Source {
                    title: "issue".into(),
                    ..Default::default()
                }],
            },
        )],
        JobKind::Design => {
            let round = job_input(j)["round"].as_i64().unwrap_or(0);
            vec![
                ch(
                    Op::SectionPut,
                    &SectionPut {
                        key: "overview".into(),
                        title: "Overview".into(),
                        body: format!("design round {round}"),
                    },
                ),
                ch(
                    Op::BaselinePropose,
                    &BaselinePropose {
                        data: None,
                        rationale: format!("round {round} rationale"),
                    },
                ),
            ]
        }
        JobKind::Challenge | JobKind::PlanCheck => vec![approve_change(h, &j.subject_id, "")],
        JobKind::Plan => vec![ch(
            Op::PlanPropose,
            &PlanPropose {
                data: None,
                tasks: h.default_plan(),
            },
        )],
        JobKind::Implement => {
            h.commits += 1;
            vec![ch_id(
                Op::TaskSubmit,
                &j.subject_id,
                &TaskSubmit {
                    data: None,
                    candidate_commit: format!("c{:04}", h.commits),
                    summary: "done".into(),
                    base_commit: "base0".into(),
                    branch: format!("accord/{}", j.subject_id),
                },
            )]
        }
        JobKind::Review => {
            let commit = h.task_data(&j.subject_id).candidate_commit;
            vec![approve_change(h, &j.subject_id, &commit)]
        }
        JobKind::Integrate => {
            let tasks: Vec<TaskCommit> =
                serde_json::from_value(job_input(j)["tasks"].clone()).unwrap_or_default();
            h.commit_ch += 1;
            vec![ch(
                Op::CandidateRecord,
                &CandidateRecord {
                    data: None,
                    commit: format!("int{:03}", h.commit_ch),
                    branch: "accord/int".into(),
                    tasks,
                    build_command: "make".into(),
                    environment: "default".into(),
                    build_result: CheckResult::Pass,
                    build_log: None,
                    notes: String::new(),
                },
            )]
        }
        JobKind::Verify => verify_changes(j, &[]),
        JobKind::Custom => {
            let input = job_input(j);
            let phase = input["phase"].as_str().unwrap_or_default().to_owned();
            let round = input["round"].as_i64().unwrap_or(0);
            vec![ch(
                Op::OutputSubmit,
                &accord_core::ops::OutputSubmit {
                    phase: String::new(),
                    title: format!("{phase} document"),
                    summary: format!("{phase} round {round}"),
                    body: format!("The {phase} document, round {round}."),
                    data: Some(serde_json::json!({"phase": phase, "round": round})),
                },
            )]
        }
        JobKind::CustomCheck => vec![approve_change(h, &j.subject_id, "")],
        JobKind::Consult => {
            let input = job_input(j);
            let cid = input["consultation"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let dispute = h
                .board()
                .consultation_by_id(&cid)
                .is_some_and(|c| c.data.dispute.is_some());
            vec![ch(
                Op::ConsultAnswer,
                &accord_core::ops::ConsultAnswer {
                    answer: format!("fake answer to {cid}"),
                    ruling: dispute.then_some(accord_core::record::Ruling::Guidance),
                    data: None,
                    consultation: String::new(),
                },
            )]
        }
        JobKind::Manage => vec![ch(
            Op::ManagerReply,
            &accord_core::ops::ManagerReply {
                answer: "fake manager reply".into(),
                based_on: Vec::new(),
            },
        )],
        JobKind::Supply => {
            let input = job_input(j);
            vec![ch(
                Op::FieldSupply,
                &accord_core::ops::FieldSupply {
                    name: input["name"].as_str().unwrap_or_default().to_owned(),
                    value: sample_value(&input["field"]),
                },
            )]
        }
    }
}

/// A value of the declared field type (what a fake supplier answers).
pub fn sample_value(field: &serde_json::Value) -> serde_json::Value {
    use serde_json::json;
    match field["type"].as_str().unwrap_or("str") {
        "bool" => json!(true),
        "int" => json!(field["min"].as_i64().unwrap_or(1)),
        "float" => json!(1.5),
        "enum" => field["values"][0].clone(),
        "url" => json!("https://example.com/x"),
        "file-path" => json!("README.md"),
        "repo-name" => json!("acme/app"),
        "branch-name" => json!("accord/supplied"),
        "worktree-name" => json!("supplied"),
        "commit" => json!("abcdef1"),
        "list" => json!([sample_value(&field["of"])]),
        "object" => {
            let mut m = serde_json::Map::new();
            if let Some(f) = field["fields"].as_object() {
                for (k, v) in f {
                    m.insert(k.clone(), sample_value(v));
                }
            }
            serde_json::Value::Object(m)
        }
        _ => json!("supplied value"),
    }
}

/// Evidence for every criterion in the verify job's input (`fail` names the
/// failing ones), then `verify.complete`.
pub fn verify_changes(j: &Job, fail: &[String]) -> Vec<Change> {
    let crits: Vec<String> =
        serde_json::from_value(job_input(j)["criteria"].clone()).unwrap_or_default();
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
                    environment: "default".into(),
                    procedure: "run the export".into(),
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

pub fn count_kind(kinds: &[JobKind], k: JobKind) -> usize {
    kinds.iter().filter(|x| **x == k).count()
}
