//! The snapshot, the typed record wrappers, `Board::load` and the plain
//! accessors.

use std::cmp::Ordering;
use std::collections::HashMap;

use accord_core::config::{Limits, ProviderKind};
use accord_core::record::{
    self as model, ApprovalState, BaselineState, BriefState, CandidateState, ConsultationState,
    CriterionState, DecisionState, EvidenceState, ExceptionState, FindingState, Kind,
    ManagerNoteState, ManagerRequestState, ObjectiveState, OutputState, PlanState, PublishedState,
    QuestionState, RecordData, SectionState, TaskState,
};
use accord_core::{Assignment, Attempt, Error, Job, Record, Result};
use accord_plan::ResolvedPlan;
use serde::Serialize;

/// The snapshot a [`Board`] is computed from.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    /// The objective record.
    pub objective: Record,
    /// All records of the objective (any kind), at their current revisions.
    /// The objective record may also be listed here.
    pub records: Vec<Record>,
    /// The objective's assignments.
    pub assignments: Vec<Assignment>,
    /// The objective's jobs.
    pub jobs: Vec<Job>,
    /// The objective's attempts (optional: may be empty).
    pub attempts: Vec<Attempt>,
    /// The event seq the snapshot corresponds to.
    pub cursor: i64,
    /// Configuration of the objective's selected verification environment.
    pub verification_env: accord_core::config::VerificationEnv,
    /// Resolved limits (for showing rounds x/y).
    pub limits: Limits,
    /// The objective's resolved plan; `None` while the plan is being
    /// selected.
    pub plan: Option<ResolvedPlan>,
}

macro_rules! wrappers {
    ($( $(#[$m:meta])* $name:ident($data:ty, $state:ty); )+) => {
        $(
            $(#[$m])*
            ///
            /// Serialises as `{"record": …, "data": …}` like the Go wrapper.
            #[derive(Debug, Clone, PartialEq, Serialize)]
            pub struct $name {
                /// The current record.
                #[serde(rename = "record")]
                pub rec: Record,
                /// Its decoded data.
                pub data: $data,
                /// Its parsed state (the same value as `rec.state`).
                #[serde(skip)]
                pub state: $state,
            }
        )+
    };
}

wrappers! {
    /// A criterion record.
    Criterion(model::Criterion, CriterionState);
    /// A research brief record.
    Brief(model::Brief, BriefState);
    /// A design section record.
    Section(model::Section, SectionState);
    /// A design baseline record.
    Baseline(model::Baseline, BaselineState);
    /// A task plan record.
    Plan(model::Plan, PlanState);
    /// An approval record.
    Approval(model::Approval, ApprovalState);
    /// A task record.
    Task(model::Task, TaskState);
    /// A finding record.
    Finding(model::Finding, FindingState);
    /// An evidence record.
    Evidence(model::Evidence, EvidenceState);
    /// A question record.
    Question(model::Question, QuestionState);
    /// A candidate record.
    Candidate(model::Candidate, CandidateState);
    /// An exception record.
    Exception(model::Exception, ExceptionState);
    /// A plan selection or override.
    Decision(model::Decision, DecisionState);
    /// The document of a custom `document` phase.
    Output(model::Output, OutputState);
    /// What one phase published beyond its result records.
    Published(model::Published, PublishedState);
    /// A consultation (or a dispute ruling).
    Consultation(model::Consultation, ConsultationState);
    /// Something the manager is asked to act on.
    ManagerRequest(model::ManagerRequest, ManagerRequestState);
    /// Something the manager said or did.
    ManagerNote(model::ManagerNote, ManagerNoteState);
}

/// The decoded, indexed snapshot of one objective. Construct it with
/// [`Board::load`]; it is read-only afterwards.
#[derive(Debug, Clone)]
pub struct Board {
    pub(crate) objective: Record,
    pub(crate) obj: model::Objective,
    pub(crate) obj_state: ObjectiveState,

    pub(crate) criteria: Vec<Criterion>,
    pub(crate) briefs: Vec<Brief>,
    pub(crate) sections: Vec<Section>,
    pub(crate) baselines: Vec<Baseline>,
    pub(crate) plans: Vec<Plan>,
    pub(crate) approvals: Vec<Approval>,
    pub(crate) tasks: Vec<Task>,
    pub(crate) findings: Vec<Finding>,
    pub(crate) evidence: Vec<Evidence>,
    pub(crate) questions: Vec<Question>,
    pub(crate) candidates: Vec<Candidate>,
    pub(crate) exceptions: Vec<Exception>,
    pub(crate) decisions: Vec<Decision>,
    pub(crate) outputs: Vec<Output>,
    pub(crate) published: Vec<Published>,
    pub(crate) consultations: Vec<Consultation>,
    pub(crate) manager_requests: Vec<ManagerRequest>,
    pub(crate) manager_notes: Vec<ManagerNote>,

    /// Record ID → (kind, index within that kind's list). Excludes the
    /// objective.
    pub(crate) index: HashMap<String, (Kind, usize)>,

    pub(crate) assignments: Vec<Assignment>,
    pub(crate) assignment_idx: HashMap<String, usize>,
    assignment_families: HashMap<String, ProviderKind>,
    pub(crate) jobs: Vec<Job>,
    pub(crate) attempts: Vec<Attempt>,
    /// Job ID → indexes into `attempts`, ordered by attempt number.
    pub(crate) attempts_by: HashMap<String, Vec<usize>>,
    pub(crate) cursor: i64,
    pub(crate) verification_env_key: String,
    pub(crate) limits: Limits,
    pub(crate) plan: Option<ResolvedPlan>,
}

fn load_error(message: String) -> Error {
    Error::internal(format!("board: {message}"))
}

/// Decodes a record's data and parses its state.
fn decode<T: RecordData>(r: &Record) -> Result<(T, T::State)> {
    if r.data.is_null() {
        return Err(load_error(format!(
            "record {} ({}): empty data",
            r.id, r.kind
        )));
    }
    let data = T::deserialize(&r.data)
        .map_err(|e| load_error(format!("record {} ({}): malformed data: {e}", r.id, r.kind)))?;
    let state = r
        .state
        .parse()
        .map_err(|e| load_error(format!("record {} ({}): {e}", r.id, r.kind)))?;
    Ok((data, state))
}

/// Orders records by (created_at, id).
pub(crate) fn record_order(a: &Record, b: &Record) -> Ordering {
    a.created_at
        .cmp(&b.created_at)
        .then_with(|| a.id.cmp(&b.id))
}

/// Go's `less`: whether `a` sorts before `b` by (created_at, id).
pub(crate) fn less(a: &Record, b: &Record) -> bool {
    record_order(a, b) == Ordering::Less
}

macro_rules! push {
    ($list:expr, $wrapper:ident, $r:expr) => {{
        let r = $r;
        let (data, state) = decode(&r)?;
        $list.push($wrapper {
            rec: r,
            data,
            state,
        });
        $list.len() - 1
    }};
}

impl Board {
    /// Fingerprint of the selected environment name and configuration.
    pub fn verification_env_key(&self) -> &str {
        &self.verification_env_key
    }

    /// Validates and decodes the snapshot.
    ///
    /// Fails (with an `internal` error) if the objective record is missing or
    /// not an objective, or if any record belongs to another objective, has
    /// an empty or duplicate ID, is a second objective record, has data that
    /// is `null` or does not decode into its kind's payload type, or has a
    /// state that is not valid for its kind.
    pub fn load(s: State) -> Result<Board> {
        let State {
            objective: o,
            records,
            assignments,
            jobs,
            attempts,
            cursor,
            verification_env,
            limits,
            plan,
        } = s;
        if o.id.is_empty() || o.kind != Kind::Objective {
            return Err(load_error(format!(
                "objective record missing or of kind {:?}",
                o.kind.as_str()
            )));
        }
        let (obj, obj_state) = decode::<model::Objective>(&o)?;
        let environment = accord_core::config::verification_env_name(obj.overrides.as_ref());
        let verification_env_key = accord_core::ids::sha256_hex(
            serde_json::to_vec(&(environment, verification_env))
                .map_err(|e| load_error(e.to_string()))?,
        );
        let mut b = Board {
            verification_env_key,
            objective: o,
            obj,
            obj_state,
            criteria: Vec::new(),
            briefs: Vec::new(),
            sections: Vec::new(),
            baselines: Vec::new(),
            plans: Vec::new(),
            approvals: Vec::new(),
            tasks: Vec::new(),
            findings: Vec::new(),
            evidence: Vec::new(),
            questions: Vec::new(),
            candidates: Vec::new(),
            exceptions: Vec::new(),
            decisions: Vec::new(),
            outputs: Vec::new(),
            published: Vec::new(),
            consultations: Vec::new(),
            manager_requests: Vec::new(),
            manager_notes: Vec::new(),
            index: HashMap::new(),
            assignments: Vec::new(),
            assignment_idx: HashMap::new(),
            assignment_families: HashMap::new(),
            jobs,
            attempts,
            attempts_by: HashMap::new(),
            cursor,
            limits,
            plan,
        };
        let oid = b.objective.id.clone();
        let mut recs = Vec::with_capacity(records.len());
        let mut seen: HashMap<String, ()> = HashMap::with_capacity(records.len());
        for r in records {
            if r.id == oid && r.kind == Kind::Objective {
                continue; // tolerate the objective record also being listed
            }
            if r.id.is_empty() {
                return Err(load_error(format!(
                    "record of kind {:?} with empty ID",
                    r.kind.as_str()
                )));
            }
            if r.objective_id != oid {
                return Err(load_error(format!(
                    "record {} belongs to objective {:?}, not {:?}",
                    r.id, r.objective_id, oid
                )));
            }
            if r.id == oid || seen.insert(r.id.clone(), ()).is_some() {
                return Err(load_error(format!("duplicate record ID {}", r.id)));
            }
            recs.push(r);
        }
        recs.sort_by(record_order); // stable

        for r in recs {
            let id = r.id.clone();
            let kind = r.kind;
            let i = match kind {
                Kind::Criterion => push!(b.criteria, Criterion, r),
                Kind::Brief => push!(b.briefs, Brief, r),
                Kind::Section => push!(b.sections, Section, r),
                Kind::Baseline => push!(b.baselines, Baseline, r),
                Kind::Plan => push!(b.plans, Plan, r),
                Kind::Approval => push!(b.approvals, Approval, r),
                Kind::Task => push!(b.tasks, Task, r),
                Kind::Finding => push!(b.findings, Finding, r),
                Kind::Evidence => push!(b.evidence, Evidence, r),
                Kind::Question => push!(b.questions, Question, r),
                Kind::Candidate => {
                    let mut r = r;
                    r.normalize_legacy_candidate();
                    push!(b.candidates, Candidate, r)
                }
                Kind::Exception => push!(b.exceptions, Exception, r),
                Kind::Decision => push!(b.decisions, Decision, r),
                Kind::Output => push!(b.outputs, Output, r),
                Kind::Published => push!(b.published, Published, r),
                Kind::Consultation => push!(b.consultations, Consultation, r),
                Kind::ManagerRequest => push!(b.manager_requests, ManagerRequest, r),
                Kind::ManagerNote => push!(b.manager_notes, ManagerNote, r),
                Kind::Objective => {
                    return Err(load_error(format!(
                        "record {id} has unknown kind {:?}",
                        kind.as_str()
                    )));
                }
            };
            b.index.insert(id, (kind, i));
        }

        for (i, a) in assignments.iter().enumerate() {
            b.assignment_idx.insert(a.id.clone(), i); // last one wins, like Go
        }
        b.assignments = assignments;
        for (i, at) in b.attempts.iter().enumerate() {
            b.attempts_by.entry(at.job_id.clone()).or_default().push(i);
        }
        let attempts = &b.attempts;
        for list in b.attempts_by.values_mut() {
            list.sort_by_key(|&i| attempts[i].n); // stable
        }
        Ok(b)
    }

    // ------------------------------------------------------------ accessors

    /// Per-job skill selection for this plan decision, including retries.
    pub fn skill_request(&self, job_id: &str) -> Option<&ManagerRequest> {
        let decision = &self.objective_data().plan.as_ref()?.decision_id;
        self.manager_requests().iter().find(|r| {
            r.data.trigger == "skills"
                && r.data.refs.first().is_some_and(|id| id == job_id)
                && r.data.refs.get(1) == Some(decision)
        })
    }

    /// The objective record.
    pub fn objective(&self) -> &Record {
        &self.objective
    }
    /// The objective's decoded data.
    pub fn objective_data(&self) -> &model::Objective {
        &self.obj
    }
    /// The objective's parsed state.
    pub fn objective_state(&self) -> ObjectiveState {
        self.obj_state
    }
    /// The event seq the snapshot corresponds to.
    pub fn cursor(&self) -> i64 {
        self.cursor
    }
    /// The resolved limits.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }
    /// Attach historically verified provider families when loading from storage.
    pub fn with_assignment_families(mut self, families: HashMap<String, ProviderKind>) -> Self {
        self.assignment_families = families;
        self
    }

    /// The adapter recorded for this assignment, if its provenance is available.
    pub fn assignment_family(&self, id: &str) -> Option<ProviderKind> {
        self.assignment_families.get(id).copied()
    }

    /// All assignments, as given.
    pub fn assignments(&self) -> &[Assignment] {
        &self.assignments
    }
    /// All jobs, as given.
    pub fn jobs(&self) -> &[Job] {
        &self.jobs
    }
    /// All attempts, as given.
    pub fn attempts(&self) -> &[Attempt] {
        &self.attempts
    }
    /// The attempts of a job, ordered by attempt number.
    pub fn attempts_for(&self, job_id: &str) -> Vec<&Attempt> {
        self.attempts_by
            .get(job_id)
            .map(|l| l.iter().map(|&i| &self.attempts[i]).collect())
            .unwrap_or_default()
    }
    /// Looks up an assignment by ID.
    pub fn assignment(&self, id: &str) -> Option<&Assignment> {
        self.assignment_idx.get(id).map(|&i| &self.assignments[i])
    }

    /// The kind of any record of the snapshot (including the objective).
    pub fn kind_of(&self, id: &str) -> Option<Kind> {
        if id == self.objective.id {
            return Some(Kind::Objective);
        }
        self.index.get(id).map(|&(k, _)| k)
    }

    /// Any record of the snapshot (including the objective) by ID.
    pub fn record(&self, id: &str) -> Option<&Record> {
        if id == self.objective.id {
            return Some(&self.objective);
        }
        let &(kind, i) = self.index.get(id)?;
        Some(match kind {
            Kind::Objective => return None,
            Kind::Criterion => &self.criteria[i].rec,
            Kind::Brief => &self.briefs[i].rec,
            Kind::Section => &self.sections[i].rec,
            Kind::Baseline => &self.baselines[i].rec,
            Kind::Plan => &self.plans[i].rec,
            Kind::Approval => &self.approvals[i].rec,
            Kind::Task => &self.tasks[i].rec,
            Kind::Finding => &self.findings[i].rec,
            Kind::Evidence => &self.evidence[i].rec,
            Kind::Question => &self.questions[i].rec,
            Kind::Candidate => &self.candidates[i].rec,
            Kind::Exception => &self.exceptions[i].rec,
            Kind::Decision => &self.decisions[i].rec,
            Kind::Output => &self.outputs[i].rec,
            Kind::Published => &self.published[i].rec,
            Kind::Consultation => &self.consultations[i].rec,
            Kind::ManagerRequest => &self.manager_requests[i].rec,
            Kind::ManagerNote => &self.manager_notes[i].rec,
        })
    }
}

macro_rules! lists {
    ($( $list:ident, $by_id:ident, $w:ident, $kind:ident; )+) => {
        impl Board {
            $(
                #[doc = concat!("Every `", stringify!($kind), "` record, ordered by (created_at, id).")]
                pub fn $list(&self) -> &[$w] {
                    &self.$list
                }
                #[doc = concat!("Looks up a `", stringify!($kind), "` record by ID (`None` for other kinds).")]
                pub fn $by_id(&self, id: &str) -> Option<&$w> {
                    match self.index.get(id) {
                        Some(&(Kind::$kind, i)) => self.$list.get(i),
                        _ => None,
                    }
                }
            )+
        }
    };
}

lists! {
    criteria, criterion_by_id, Criterion, Criterion;
    briefs, brief_by_id, Brief, Brief;
    sections, section_by_id, Section, Section;
    baselines, baseline_by_id, Baseline, Baseline;
    plans, plan_by_id, Plan, Plan;
    approvals, approval_by_id, Approval, Approval;
    tasks, task_by_id, Task, Task;
    findings, finding_by_id, Finding, Finding;
    evidence, evidence_by_id, Evidence, Evidence;
    questions, question_by_id, Question, Question;
    candidates, candidate_by_id, Candidate, Candidate;
    exceptions, exception_by_id, Exception, Exception;
    decisions, decision_by_id, Decision, Decision;
    outputs, output_by_id, Output, Output;
    published, published_by_id, Published, Published;
    consultations, consultation_by_id, Consultation, Consultation;
    manager_requests, manager_request_by_id, ManagerRequest, ManagerRequest;
    manager_notes, manager_note_by_id, ManagerNote, ManagerNote;
}

/// The element with the highest round; ties go to the newest record.
fn newest_by<W>(list: &[W], round: impl Fn(&W) -> i64, rec: impl Fn(&W) -> &Record) -> Option<&W> {
    let mut best: Option<&W> = None;
    for w in list {
        best = match best {
            Some(b) if round(w) < round(b) || (round(w) == round(b) && less(rec(w), rec(b))) => {
                Some(b)
            }
            _ => Some(w),
        };
    }
    best
}

/// Sorts by round descending, then newest record first (stable).
pub(crate) fn by_round_desc<W>(
    list: &[W],
    round: impl Fn(&W) -> i64,
    rec: impl Fn(&W) -> &Record,
) -> Vec<&W> {
    let mut out: Vec<&W> = list.iter().collect();
    out.sort_by(|a, b| {
        round(b)
            .cmp(&round(a))
            .then_with(|| record_order(rec(b), rec(a)))
    });
    out
}

impl Board {
    /// Criteria in state `active` (removed ones are ignored everywhere in
    /// acceptance and readiness).
    pub fn active_criteria(&self) -> Vec<&Criterion> {
        self.criteria
            .iter()
            .filter(|c| c.state == CriterionState::Active)
            .collect()
    }

    /// Sections not in state `removed`.
    pub fn current_sections(&self) -> Vec<&Section> {
        self.sections
            .iter()
            .filter(|s| s.state != SectionState::Removed)
            .collect()
    }

    /// The section with the given natural key.
    pub fn section_by_key(&self, key: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.rec.key == key)
    }

    /// The newest brief record (any state).
    pub fn brief(&self) -> Option<&Brief> {
        self.briefs.last()
    }

    /// Whether the newest brief is in state `current` (an assumption-routed
    /// finding may invalidate it).
    pub fn has_current_brief(&self) -> bool {
        self.brief().is_some_and(|b| b.state == BriefState::Current)
    }

    /// The baseline with the highest round (ties: newest).
    pub fn latest_baseline(&self) -> Option<&Baseline> {
        newest_by(&self.baselines, |x| x.data.round, |x| &x.rec)
    }

    /// The plan with the highest round (ties: newest).
    pub fn latest_plan(&self) -> Option<&Plan> {
        newest_by(&self.plans, |x| x.data.round, |x| &x.rec)
    }

    /// Every approval (any verdict or state) whose target is `target_id`.
    pub fn approvals_for(&self, target_id: &str) -> Vec<&Approval> {
        self.approvals
            .iter()
            .filter(|a| a.data.target.id == target_id)
            .collect()
    }

    /// All evidence (current or stale) for a criterion.
    pub fn evidence_for(&self, criterion_id: &str) -> Vec<&Evidence> {
        self.evidence
            .iter()
            .filter(|e| e.data.criterion.id == criterion_id)
            .collect()
    }

    /// The non-cancelled tasks that serve a criterion.
    pub fn linked_tasks(&self, criterion_id: &str) -> Vec<&Task> {
        self.tasks
            .iter()
            .filter(|t| {
                t.state != TaskState::Cancelled && t.data.criteria.iter().any(|c| c == criterion_id)
            })
            .collect()
    }

    /// All non-cancelled tasks (work-plan, corrective and custom-phase
    /// tasks).
    pub fn live_tasks(&self) -> Vec<&Task> {
        self.tasks
            .iter()
            .filter(|t| t.state != TaskState::Cancelled)
            .collect()
    }

    /// The live tasks of the implement phase: every live task that does not
    /// belong to a custom `changes` phase.
    pub fn work_tasks(&self) -> Vec<&Task> {
        self.tasks
            .iter()
            .filter(|t| t.state != TaskState::Cancelled && t.data.phase.is_empty())
            .collect()
    }

    /// The live tasks of the custom `changes` phase `phase_id`.
    pub fn phase_tasks(&self, phase_id: &str) -> Vec<&Task> {
        self.tasks
            .iter()
            .filter(|t| t.state != TaskState::Cancelled && t.data.phase == phase_id)
            .collect()
    }

    /// The output record of the custom `document` phase `phase_id`.
    pub fn output_for_phase(&self, phase_id: &str) -> Option<&Output> {
        self.outputs.iter().find(|o| o.rec.key == phase_id)
    }

    /// Exceptions in state `accepted`.
    pub fn accepted_exceptions(&self) -> Vec<&Exception> {
        self.exceptions
            .iter()
            .filter(|e| e.state == ExceptionState::Accepted)
            .collect()
    }

    /// The newest accepted exception naming the given criterion or finding.
    pub fn exception_covering(&self, id: &str) -> Option<&Exception> {
        self.exceptions.iter().rev().find(|e| {
            e.state == ExceptionState::Accepted
                && (e.data.criteria.iter().any(|c| c == id)
                    || e.data.findings.iter().any(|f| f == id))
        })
    }
}
