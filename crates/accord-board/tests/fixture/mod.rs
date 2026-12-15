//! A tiny DSL for building objective snapshots.
//! Records get rev 1 on creation and +1 per change; created_at advances one
//! second per record so ordering is deterministic.

#![allow(dead_code)]

use std::collections::BTreeMap;

use accord_board::{Board, CriterionAcceptance, CriterionStatus, Gap, GapKind, State};
use accord_core::record::{
    self as model, ApprovalState, BaselineState, BriefState, CandidateState, CheckLevel,
    CheckResult, CriterionState, EvidenceState, ExceptionState, Kind, ObjectiveState, Phase,
    PlanState, QuestionOption, QuestionState, Readiness, RecordData, Ref, Route, SectionState,
    Severity, TaskCommit, TaskState, Verdict,
};
use accord_core::timefmt::GO_ZERO;
use accord_core::{
    Assignment, AssignmentState, Attempt, AttemptState, Config, Job, JobKind, JobState, Persona,
    Record,
};
use serde::Serialize;
use time::OffsetDateTime;
use time::macros::datetime;

pub const OBJ_ID: &str = "obj_1";

pub struct Fx {
    pub obj: Record,
    pub recs: BTreeMap<String, Record>,
    pub clock: OffsetDateTime,
    pub asg: Vec<Assignment>,
    pub jobs: Vec<Job>,
    pub attempts: Vec<Attempt>,
}

fn to_value(v: impl Serialize) -> serde_json::Value {
    serde_json::to_value(v).expect("encode fixture data")
}

impl Fx {
    pub fn new() -> Fx {
        let clock = datetime!(2026-01-01 00:00:00 UTC);
        let obj = Record {
            id: OBJ_ID.into(),
            kind: Kind::Objective,
            objective_id: OBJ_ID.into(),
            key: String::new(),
            rev: 1,
            state: ObjectiveState::Active.to_string(),
            data: to_value(model::Objective {
                title: "Add export".into(),
                description: String::new(),
                repo_path: String::new(),
                base_branch: String::new(),
                phase: Phase::Research,
                phase_id: String::new(),
                status_reason: String::new(),
                readiness: Readiness::NotReady,
                overrides: None,
                plan: None,
                selection: None,
            }),
            created_at: clock,
            updated_at: clock,
            updated_by: "user".into(),
        };
        Fx {
            obj,
            recs: BTreeMap::new(),
            clock,
            asg: Vec::new(),
            jobs: Vec::new(),
            attempts: Vec::new(),
        }
    }

    pub fn tick(&mut self) -> OffsetDateTime {
        self.clock += time::Duration::seconds(1);
        self.clock
    }

    pub fn put(
        &mut self,
        kind: Kind,
        id: &str,
        key: &str,
        state: impl AsRef<str>,
        data: impl Serialize,
    ) {
        assert!(!self.recs.contains_key(id), "fixture: duplicate {id}");
        let now = self.tick();
        self.recs.insert(
            id.into(),
            Record {
                id: id.into(),
                kind,
                objective_id: OBJ_ID.into(),
                key: key.into(),
                rev: 1,
                state: state.as_ref().into(),
                data: to_value(data),
                created_at: now,
                updated_at: now,
                updated_by: "test".into(),
            },
        );
    }

    pub fn rec(&mut self, id: &str) -> &mut Record {
        self.recs
            .get_mut(id)
            .unwrap_or_else(|| panic!("fixture: no record {id}"))
    }

    pub fn rev(&self, id: &str) -> i64 {
        self.recs
            .get(id)
            .unwrap_or_else(|| panic!("fixture: no record {id}"))
            .rev
    }

    pub fn data<T: RecordData>(&self, id: &str) -> T {
        self.recs[id].decode().expect("decode fixture record")
    }

    /// A state-only transition (rev++).
    pub fn set_state(&mut self, id: &str, state: impl AsRef<str>) {
        let now = self.tick();
        let r = self.rec(id);
        r.state = state.as_ref().into();
        r.rev += 1;
        r.updated_at = now;
    }

    /// Decodes a record's data, applies `f`, re-encodes it (rev++), keeping
    /// the state.
    pub fn mutate<T: RecordData>(&mut self, id: &str, f: impl FnOnce(&mut T)) {
        self.mutate_inner(id, None, f);
    }

    /// Like [`Fx::mutate`], also moving the record to `state`.
    pub fn mutate_to<T: RecordData>(
        &mut self,
        id: &str,
        state: impl AsRef<str>,
        f: impl FnOnce(&mut T),
    ) {
        self.mutate_inner(id, Some(state.as_ref().to_owned()), f);
    }

    fn mutate_inner<T: RecordData>(
        &mut self,
        id: &str,
        state: Option<String>,
        f: impl FnOnce(&mut T),
    ) {
        let mut d: T = self.data(id);
        f(&mut d);
        let now = self.tick();
        let r = self.rec(id);
        r.data = to_value(&d);
        if let Some(s) = state {
            r.state = s;
        }
        r.rev += 1;
        r.updated_at = now;
    }

    pub fn state(&self) -> State {
        let mut records: Vec<Record> = self.recs.values().cloned().collect();
        records.sort_by(|a, b| b.id.cmp(&a.id)); // deliberately unsorted by time
        State {
            objective: self.obj.clone(),
            records,
            assignments: self.asg.clone(),
            jobs: self.jobs.clone(),
            attempts: self.attempts.clone(),
            cursor: 42,
            verification_env: Default::default(),
            limits: Config::default().limits,
            plan: Some(accord_board::builtin_default_plan().unwrap_or_else(|e| panic!("{e}"))),
        }
    }

    pub fn board(&self) -> Board {
        Board::load(self.state()).unwrap_or_else(|e| panic!("load: {e}"))
    }

    pub fn complete_verification(&mut self) {
        let board = self.board();
        let key = board
            .verification_key(board.current_candidate().unwrap())
            .unwrap();
        let mut data = model::Published {
            phase: "verify".into(),
            ..Default::default()
        };
        data.service.insert(
            "cand_1".into(),
            serde_json::json!({"inputs":key,"request":"final"}),
        );
        self.put(
            Kind::Published,
            "published_verify",
            "verify",
            model::PublishedState::Current,
            data,
        );
    }

    // ---- domain helpers

    pub fn brief(&mut self) {
        self.put(
            Kind::Brief,
            "brief_1",
            "brief",
            BriefState::Current,
            model::Brief {
                data: None,
                summary: "CSV export is expected".into(),
                body: "long body".into(),
                sources: vec![model::Source {
                    title: "issue 12".into(),
                    url: "https://example.invalid/12".into(),
                    note: String::new(),
                }],
            },
        );
    }

    pub fn section(&mut self, key: &str) -> String {
        let id = format!("sec_{key}");
        self.put(
            Kind::Section,
            &id,
            key,
            SectionState::Current,
            model::Section {
                title: format!("Section {key}"),
                body: format!("Body of {key}"),
            },
        );
        id
    }

    pub fn crit(&mut self, id: &str, required: bool) {
        self.put(
            Kind::Criterion,
            id,
            "",
            CriterionState::Active,
            model::Criterion {
                text: format!("criterion {id}"),
                required,
                check: CheckLevel::System,
            },
        );
    }

    pub fn approve(
        &mut self,
        id: &str,
        kind: Kind,
        target: &str,
        persona: Persona,
        verdict: Verdict,
        commit: &str,
    ) {
        let rev = self.rev(target);
        self.put(
            Kind::Approval,
            id,
            "",
            ApprovalState::Recorded,
            model::Approval {
                target: Ref::new(target, rev),
                target_kind: kind,
                candidate_commit: commit.into(),
                verdict,
                rationale: format!("{persona} says {verdict}"),
                conditions: Vec::new(),
                persona,
                provider: provider_of(persona).into(),
                assignment_id: String::new(),
            },
        );
    }

    /// Pins every current section and active criterion and records the
    /// architect's approval.
    pub fn propose_baseline(&mut self, id: &str, round: i64) {
        let mut secs = Vec::new();
        let mut crits = Vec::new();
        for r in self.recs.values() {
            // BTreeMap: sorted by ID, like the Go fixture
            if r.kind == Kind::Section && r.state == SectionState::Current.as_str() {
                secs.push(Ref::new(&r.id, r.rev));
            } else if r.kind == Kind::Criterion && r.state == CriterionState::Active.as_str() {
                crits.push(Ref::new(&r.id, r.rev));
            }
        }
        self.put(
            Kind::Baseline,
            id,
            "",
            BaselineState::Proposed,
            model::Baseline {
                round,
                sections: secs,
                criteria: crits,
                brief: Some(Ref::new("brief_1", 1)),
                rationale: "round rationale".into(),
            },
        );
        self.approve(
            &format!("appr_arch_{id}"),
            Kind::Baseline,
            id,
            Persona::Architect,
            Verdict::Approve,
            "",
        );
    }

    pub fn approve_baseline(&mut self, id: &str) {
        self.approve(
            &format!("appr_chal_{id}"),
            Kind::Baseline,
            id,
            Persona::Challenger,
            Verdict::Approve,
            "",
        );
        self.set_state(id, BaselineState::Approved);
    }

    pub fn task(&mut self, id: &str, deps: &[&str], crits: &[&str]) {
        self.put(
            Kind::Task,
            id,
            id,
            TaskState::Planned,
            model::Task {
                title: format!("Title {id}"),
                description: "desc".into(),
                criteria: crits.iter().map(|s| s.to_string()).collect(),
                deps: deps.iter().map(|s| s.to_string()).collect(),
                tests: "go test".into(),
                ..Default::default()
            },
        );
    }

    pub fn plan(&mut self, id: &str, round: i64, baseline: &str, tasks: &[&str]) {
        let refs = tasks.iter().map(|t| Ref::new(*t, self.rev(t))).collect();
        let baseline = Ref::new(baseline, self.rev(baseline));
        self.put(
            Kind::Plan,
            id,
            "",
            PlanState::Proposed,
            model::Plan {
                round,
                baseline,
                tasks: refs,
            },
        );
    }

    pub fn approve_plan(&mut self, id: &str, tasks: &[&str]) {
        self.approve(
            &format!("appr_arch_{id}"),
            Kind::Plan,
            id,
            Persona::Architect,
            Verdict::Approve,
            "",
        );
        self.set_state(id, PlanState::Approved);
        for t in tasks {
            self.set_state(t, TaskState::Pending);
        }
    }

    /// Moves a task to in_review with `commit`.
    pub fn submit(&mut self, task: &str, commit: &str) {
        self.set_state(task, TaskState::Implementing);
        let branch = format!("accord/{task}");
        self.mutate_to::<model::Task>(task, TaskState::InReview, |t| {
            t.candidate_commit = commit.into();
            t.branch = branch;
        });
    }

    /// Approves the task's current commit and flips it to approved.
    pub fn review(&mut self, task: &str, appr_id: &str) {
        let d: model::Task = self.data(task);
        self.approve(
            appr_id,
            Kind::Task,
            task,
            Persona::Reviewer,
            Verdict::Approve,
            &d.candidate_commit,
        );
        self.set_state(task, TaskState::Approved);
    }

    pub fn candidate(&mut self, id: &str, commit: &str, tasks: &[&str]) {
        let tcs = tasks
            .iter()
            .map(|t| TaskCommit {
                task_id: t.to_string(),
                rev: self.rev(t),
                commit: self.data::<model::Task>(t).candidate_commit,
            })
            .collect();
        self.put(
            Kind::Candidate,
            id,
            "",
            CandidateState::Built,
            model::Candidate {
                commit: commit.into(),
                branch: "accord/integration".into(),
                tasks: tcs,
                build_command: "make".into(),
                environment: "default".into(),
                build_result: CheckResult::Pass.into(),
                build_log: None,
                notes: String::new(),
            },
        );
    }

    pub fn evidence(&mut self, id: &str, crit: &str, cand: &str, result: CheckResult) {
        let c: model::Candidate = self.data(cand);
        let criterion = Ref::new(crit, self.rev(crit));
        self.put(
            Kind::Evidence,
            id,
            "",
            EvidenceState::Recorded,
            model::Evidence {
                criterion,
                candidate_id: cand.into(),
                candidate_commit: c.commit,
                environment: "default".into(),
                environment_key: self.board().verification_env_key().into(),
                procedure: "run the export".into(),
                command: None,
                exit_code: None,
                result,
                details: format!("details of {id}"),
                artifacts: Vec::new(),
            },
        );
    }

    pub fn question(&mut self, id: &str, blocks: &[&str]) {
        let opt = |k: &str, l: &str, c: &str| QuestionOption {
            key: k.into(),
            label: l.into(),
            consequences: c.into(),
        };
        self.put(
            Kind::Question,
            id,
            "",
            QuestionState::Open,
            model::Question {
                title: format!("Question {id}"),
                context: "ctx".into(),
                options: vec![
                    opt("a", "Option A", "does A"),
                    opt("b", "Option B", "does B"),
                ],
                recommendation: "a".into(),
                blocks: blocks.iter().map(|s| s.to_string()).collect(),
                source: "implementer:asg_1".into(),
                ..Default::default()
            },
        );
    }

    pub fn finding(
        &mut self,
        id: &str,
        severity: Severity,
        state: impl AsRef<str>,
        crits: &[&str],
    ) {
        self.put(
            Kind::Finding,
            id,
            "",
            state,
            model::Finding {
                title: format!("Finding {id}"),
                detail: "detail".into(),
                route: Route::Code,
                severity,
                criteria: crits.iter().map(|s| s.to_string()).collect(),
                task_id: String::new(),
                phase: String::new(),
                candidate_id: String::new(),
                source: "tester:asg_t".into(),
                corrective_task_id: String::new(),
                question_id: String::new(),
                resolution: String::new(),
            },
        );
    }

    pub fn exception(&mut self, id: &str, crits: &[&str], finds: &[&str]) {
        self.put(
            Kind::Exception,
            id,
            "",
            ExceptionState::Accepted,
            model::Exception {
                criteria: crits.iter().map(|s| s.to_string()).collect(),
                findings: finds.iter().map(|s| s.to_string()).collect(),
                rationale: "acceptable for v1".into(),
            },
        );
    }
}

pub fn provider_of(p: Persona) -> &'static str {
    match p {
        Persona::Challenger | Persona::Reviewer => "codex",
        Persona::User => "",
        _ => "claude",
    }
}

#[allow(clippy::too_many_arguments)]
pub fn assignment(
    id: &str,
    persona: Persona,
    subject: &str,
    provider: &str,
    model_name: &str,
    attempts: i64,
    cost: f64,
) -> Assignment {
    Assignment {
        id: id.into(),
        objective_id: OBJ_ID.into(),
        persona,
        subject_id: subject.into(),
        agent: String::new(),
        profile: provider.into(),
        provider: provider.into(),
        model: model_name.into(),
        effort: String::new(),
        session_id: String::new(),
        state: AssignmentState::Active,
        attempts,
        cost_usd: cost,
        created_at: datetime!(2026-01-01 00:00:00 UTC),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn job(
    id: &str,
    kind: JobKind,
    subject: &str,
    subject_rev: i64,
    assignment_id: &str,
    state: JobState,
    attempts: i64,
    max_attempts: i64,
) -> Job {
    Job {
        id: id.into(),
        objective_id: OBJ_ID.into(),
        kind,
        subject_id: subject.into(),
        subject_rev,
        round: 0,
        dedupe_key: id.into(),
        assignment_id: assignment_id.into(),
        state,
        attempts,
        attempt_base: 0,
        abandoned: 0,
        max_attempts,
        not_before: GO_ZERO,
        input: None,
        error: String::new(),
        created_at: datetime!(2026-01-01 00:00:00 UTC),
        updated_at: datetime!(2026-01-01 00:00:00 UTC),
    }
}

/// A fully ready objective:
///
/// * criteria: crit_a (required), crit_b (required), crit_opt (optional)
/// * tasks: task_1 -> crit_a, crit_opt ; task_2 (deps task_1) -> crit_b
/// * cand_1 built at commit "c-int-1"; passing evidence for crit_a and crit_b.
pub fn ready() -> Fx {
    let mut f = Fx::new();
    f.crit("crit_a", true);
    f.crit("crit_b", true);
    f.crit("crit_opt", false);
    f.brief();
    f.section("api");
    f.section("storage");
    f.propose_baseline("base_1", 1);
    f.approve_baseline("base_1");
    f.task("task_1", &[], &["crit_a", "crit_opt"]);
    f.task("task_2", &["task_1"], &["crit_b"]);
    f.plan("plan_1", 1, "base_1", &["task_1", "task_2"]);
    f.approve_plan("plan_1", &["task_1", "task_2"]);
    f.submit("task_1", "c1");
    f.review("task_1", "appr_rev_1");
    f.submit("task_2", "c2");
    f.review("task_2", "appr_rev_2");
    f.candidate("cand_1", "c-int-1", &["task_1", "task_2"]);
    f.evidence("evid_a1", "crit_a", "cand_1", CheckResult::Pass);
    f.evidence("evid_b1", "crit_b", "cand_1", CheckResult::Pass);
    f.complete_verification();
    f.asg = vec![
        assignment(
            "asg_impl_1",
            Persona::Implementer,
            "task_1",
            "claude",
            "opus",
            2,
            1.5,
        ),
        assignment(
            "asg_rev_1",
            Persona::Reviewer,
            "task_1",
            "codex",
            "gpt",
            1,
            0.5,
        ),
    ];
    f.jobs = vec![
        job(
            "job_1",
            JobKind::Implement,
            "task_1",
            3,
            "asg_impl_1",
            JobState::Succeeded,
            1,
            3,
        ),
        job(
            "job_2",
            JobKind::Verify,
            "cand_1",
            0,
            "asg_t",
            JobState::Running,
            1,
            3,
        ),
    ];
    f.attempts = vec![Attempt {
        id: "att_1".into(),
        job_id: "job_1".into(),
        n: 1,
        state: AttemptState::Succeeded,
        owner: "svc".into(),
        session_id: String::new(),
        request_id: "r1".into(),
        lease_expires_at: GO_ZERO,
        started_at: GO_ZERO,
        ended_at: None,
        error: String::new(),
        cost_usd: 1.0,
        log: None,
        token_hash: String::new(),
    }];
    f
}

pub fn status_of(b: &Board, crit: &str) -> CriterionAcceptance {
    b.criterion_acceptance(crit)
        .unwrap_or_else(|| panic!("criterion {crit} not active"))
}

#[track_caller]
pub fn want_status(b: &Board, crit: &str, want: CriterionStatus) -> CriterionAcceptance {
    let cs = status_of(b, crit);
    assert_eq!(
        cs.status, want,
        "{crit}: status {} ({}), want {want}",
        cs.status, cs.reason
    );
    assert!(!cs.reason.is_empty(), "{crit}: empty reason");
    cs
}

pub fn gap_kinds(gaps: &[Gap]) -> BTreeMap<GapKind, usize> {
    let mut m = BTreeMap::new();
    for g in gaps {
        *m.entry(g.kind).or_default() += 1;
    }
    m
}

pub fn count(m: &BTreeMap<GapKind, usize>, k: GapKind) -> usize {
    m.get(&k).copied().unwrap_or(0)
}
