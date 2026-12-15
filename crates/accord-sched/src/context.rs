//! What an executor knows about its job: the board
//! it was computed from, the resolved subject records, the previous
//! attempt's feedback and the prepared workspace. Prompt building is a pure
//! function of it.

use std::collections::{HashMap, HashSet};

use accord_board::{Baseline, Board, Candidate, Output, Plan, Task};
use accord_core::record::{
    BaselineState, Objective, OutputState, PlanState, RecordData, TaskState,
};
use accord_core::{Assignment, Attempt, Config, Error, Job, JobKind, Persona, Record, Ref, Result};

use crate::workspace::Workspace;

/// Looks up a historical revision of a record (pinned refs).
pub(crate) type Lookup<'a> = &'a dyn Fn(&str, i64) -> Option<accord_core::Revision>;

/// Everything an executor knows about its job.
pub(crate) struct JobContext<'a> {
    pub(crate) job: Job,
    pub(crate) asg: Assignment,
    pub(crate) cfg: Config,
    pub(crate) persona: Persona,
    pub(crate) board: Board,
    /// implement, review.
    pub(crate) task: Option<Task>,
    /// One resolution of the job's captured references and live guidance.
    pub(crate) task_handoff: Option<accord_board::TaskHandoff>,
    /// challenge: the baseline judged; others: the current approved baseline.
    pub(crate) baseline: Option<Baseline>,
    /// plan_check.
    pub(crate) plan: Option<Plan>,
    /// verify.
    pub(crate) candidate: Option<Candidate>,
    /// custom_check: the document judged; custom: the phase's previous
    /// document, if any.
    pub(crate) output: Option<Output>,
    /// How the previous attempt of this job ended.
    pub(crate) feedback: String,
    pub(crate) lookup: Lookup<'a>,
    pub(crate) ws: Workspace,
    /// What the objective's plan adds (agent, instructions, skills,
    /// handoff, tools).
    pub(crate) extras: crate::planned::PlanExtras,
}

impl JobContext<'_> {
    pub(crate) fn obj(&self) -> &Objective {
        self.board.objective_data()
    }

    pub(crate) fn obj_rec(&self) -> &Record {
        self.board.objective()
    }

    /// The exact revision `r` pins: the current record when it is current,
    /// otherwise the historical revision (best effort: the current one).
    pub(crate) fn resolve(&self, r: &Ref) -> Option<Record> {
        let cur = self.board.record(&r.id).cloned();
        if let Some(c) = &cur
            && c.rev == r.rev
        {
            return cur;
        }
        if let Some(rev) = (self.lookup)(&r.id, r.rev) {
            let mut out = cur.clone().unwrap_or_else(|| Record {
                id: r.id.clone(),
                kind: accord_core::Kind::of_id(&r.id).unwrap_or(accord_core::Kind::Section),
                objective_id: self.board.objective().id.clone(),
                key: String::new(),
                rev: 0,
                state: String::new(),
                data: serde_json::Value::Null,
                created_at: accord_core::timefmt::GO_ZERO,
                updated_at: accord_core::timefmt::GO_ZERO,
                updated_by: String::new(),
            });
            out.rev = rev.rev;
            out.state = rev.state;
            out.data = rev.data;
            return Some(out);
        }
        cur
    }

    /// The pinned section revisions of a baseline.
    pub(crate) fn baseline_sections(
        &self,
        b: &Baseline,
    ) -> Vec<(Record, accord_core::record::Section)> {
        decoded(b.data.sections.iter().filter_map(|r| self.resolve(r)))
    }

    /// The pinned criterion revisions of a baseline (active criteria if none).
    pub(crate) fn baseline_criteria(
        &self,
        b: Option<&Baseline>,
    ) -> Vec<(Record, accord_core::record::Criterion)> {
        match b {
            None => self.active_criteria(),
            Some(b) => decoded(b.data.criteria.iter().filter_map(|r| self.resolve(r))),
        }
    }

    pub(crate) fn active_criteria(&self) -> Vec<(Record, accord_core::record::Criterion)> {
        self.board
            .active_criteria()
            .into_iter()
            .map(|c| (c.rec.clone(), c.data.clone()))
            .collect()
    }

    pub(crate) fn active_criterion_ids(&self) -> Vec<String> {
        self.board
            .active_criteria()
            .iter()
            .map(|c| c.rec.id.clone())
            .collect()
    }
}

fn decoded<T: RecordData>(recs: impl Iterator<Item = Record>) -> Vec<(Record, T)> {
    recs.filter_map(|r| r.decode::<T>().ok().map(|d| (r, d)))
        .collect()
}

/// The subject records of a job, checked to be actionable.
pub(crate) struct Subjects {
    pub(crate) task: Option<Task>,
    pub(crate) baseline: Option<Baseline>,
    pub(crate) plan: Option<Plan>,
    pub(crate) candidate: Option<Candidate>,
    pub(crate) output: Option<Output>,
}

/// Finds the records the job acts on and checks they are still actionable.
/// An error means the job no longer matches the board (a `gate` rejection).
pub(crate) fn resolve_subjects(b: &Board, job: &Job, asg: &Assignment) -> Result<Subjects> {
    let mut s = Subjects {
        task: None,
        baseline: b.approved_baseline().cloned(),
        plan: None,
        candidate: None,
        output: None,
    };
    let ids = [job.subject_id.as_str(), asg.subject_id.as_str()];
    let missing = |kind: &str| {
        Error::gate(format!(
            "no {kind} subject (job subject {:?})",
            job.subject_id
        ))
    };
    match job.kind {
        JobKind::Challenge => {
            let fb = newest(
                b.baselines(),
                |x| x.state == BaselineState::Proposed,
                |x| x.data.round,
                |x| &x.rec,
            );
            let bl = ids
                .iter()
                .find_map(|id| b.baseline_by_id(id))
                .or(fb)
                .ok_or_else(|| missing("baseline"))?;
            if bl.state != BaselineState::Proposed {
                return Err(Error::gate(format!(
                    "baseline {} is {}, not proposed",
                    bl.rec.id, bl.state
                )));
            }
            s.baseline = Some(bl.clone());
        }
        JobKind::Plan => {
            if s.baseline.is_none() && b.binds_baseline() {
                return Err(Error::gate("no approved baseline to plan from"));
            }
        }
        JobKind::PlanCheck => {
            let fb = newest(
                b.plans(),
                |x| x.state == PlanState::Proposed,
                |x| x.data.round,
                |x| &x.rec,
            );
            let p = ids
                .iter()
                .find_map(|id| b.plan_by_id(id))
                .or(fb)
                .ok_or_else(|| missing("plan"))?;
            if p.state != PlanState::Proposed {
                return Err(Error::gate(format!(
                    "plan {} is {}, not proposed",
                    p.rec.id, p.state
                )));
            }
            if let Some(bl) = b.baseline_by_id(&p.data.baseline.id) {
                s.baseline = Some(bl.clone());
            }
            s.plan = Some(p.clone());
        }
        JobKind::Implement => {
            let t = ids
                .iter()
                .find_map(|id| b.task_by_id(id))
                .ok_or_else(|| missing("task"))?;
            if t.state != TaskState::Implementing {
                return Err(Error::gate(format!(
                    "task {} is {}, not implementing",
                    t.rec.id, t.state
                )));
            }
            s.task = Some(t.clone());
        }
        JobKind::Review => {
            let t = ids
                .iter()
                .find_map(|id| b.task_by_id(id))
                .ok_or_else(|| missing("task"))?;
            if t.state != TaskState::InReview
                || t.data.candidate_commit.is_empty()
                || t.rec.rev != job.subject_rev
            {
                return Err(Error::gate(format!(
                    "task {} is {} without a candidate in review",
                    t.rec.id, t.state
                )));
            }
            s.task = Some(t.clone());
        }
        JobKind::Verify => {
            let fb = b
                .candidates()
                .iter()
                .rev()
                .find(|c| b.candidate_integrated(c));
            let c = ids
                .iter()
                .find_map(|id| b.candidate_by_id(id))
                .or(fb)
                .ok_or_else(|| missing("candidate"))?;
            if !b.candidate_integrated(c) {
                return Err(Error::gate(format!(
                    "candidate {} cannot be verified in state {}",
                    c.rec.id, c.state
                )));
            }
            s.candidate = Some(c.clone());
        }
        JobKind::Select => {
            let waiting = b.objective_data().selection.as_ref().is_some_and(|s| {
                s.stage == accord_core::record::SelectionStage::SelectorJob && s.round == job.round
            });
            if !waiting {
                return Err(Error::gate(
                    "the objective is no longer waiting for the selector",
                ));
            }
        }
        JobKind::Custom => {
            let phase = accord_engine::plan::job_phase_id(job.input.as_ref())
                .ok_or_else(|| missing("phase"))?;
            if let Some(o) = b.output_for_phase(phase) {
                if matches!(o.state, OutputState::Proposed | OutputState::Approved) {
                    return Err(Error::gate(format!(
                        "phase {phase}'s document {} is {}",
                        o.rec.id, o.state
                    )));
                }
                s.output = Some(o.clone());
            }
        }
        JobKind::CustomCheck => {
            let o = ids
                .iter()
                .find_map(|id| b.output_by_id(id))
                .ok_or_else(|| missing("output"))?;
            if o.state != OutputState::Proposed {
                return Err(Error::gate(format!(
                    "output {} is {}, not proposed",
                    o.rec.id, o.state
                )));
            }
            s.output = Some(o.clone());
        }
        JobKind::Supply => {
            let qid = job
                .input
                .as_ref()
                .and_then(|v| v.get("question"))
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let owed = b
                .interface_asks()
                .iter()
                .any(|(q, a)| q.rec.id == qid && a.supply_pending(b));
            if !owed {
                return Err(Error::gate(format!(
                    "interface request {qid:?} no longer waits for this field"
                )));
            }
        }
        JobKind::Consult => {
            let cid = job
                .input
                .as_ref()
                .and_then(|v| v.get("consultation"))
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let open = b
                .consultation_by_id(cid)
                .is_some_and(|c| c.state == accord_core::record::ConsultationState::Open);
            if !open {
                return Err(Error::gate(format!(
                    "consultation {cid:?} no longer waits for an answer"
                )));
            }
        }
        JobKind::Research | JobKind::Design | JobKind::Integrate | JobKind::Manage => {}
    }
    Ok(s)
}

/// The element with the highest round among those matching `keep`; ties go
/// to the newest record.
fn newest<W>(
    list: &[W],
    keep: impl Fn(&W) -> bool,
    round: impl Fn(&W) -> i64,
    rec: impl Fn(&W) -> &Record,
) -> Option<&W> {
    let mut best: Option<&W> = None;
    for w in list.iter().filter(|w| keep(w)) {
        best = match best {
            Some(b)
                if round(w) < round(b)
                    || (round(w) == round(b)
                        && (rec(w).created_at, &rec(w).id) < (rec(b).created_at, &rec(b).id)) =>
            {
                Some(b)
            }
            _ => Some(w),
        };
    }
    best
}

/// Orders tasks by dependencies (deps first), ties broken by input order.
/// Dependencies outside `tasks` are ignored.
pub(crate) fn topo_tasks(tasks: &[Task]) -> Result<Vec<Task>> {
    let pos: HashMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.rec.id.as_str(), i))
        .collect();
    let mut done: HashSet<usize> = HashSet::new();
    let mut visiting: HashSet<usize> = HashSet::new();
    let mut out = Vec::with_capacity(tasks.len());
    fn visit(
        i: usize,
        tasks: &[Task],
        pos: &HashMap<&str, usize>,
        done: &mut HashSet<usize>,
        visiting: &mut HashSet<usize>,
        out: &mut Vec<Task>,
    ) -> Result<()> {
        if done.contains(&i) {
            return Ok(());
        }
        if !visiting.insert(i) {
            return Err(Error::invalid(format!(
                "dependency cycle at task {}",
                tasks[i].rec.id
            )));
        }
        let mut deps: Vec<usize> = tasks[i]
            .data
            .deps
            .iter()
            .filter_map(|d| pos.get(d.as_str()).copied())
            .collect();
        deps.sort_unstable();
        for j in deps {
            visit(j, tasks, pos, done, visiting, out)?;
        }
        visiting.remove(&i);
        done.insert(i);
        out.push(tasks[i].clone());
        Ok(())
    }
    for i in 0..tasks.len() {
        visit(i, tasks, &pos, &mut done, &mut visiting, &mut out)?;
    }
    Ok(out)
}

/// Prefix of the error recorded when a worker exits without its terminal
/// report; the next attempt's prompt explains it.
pub(crate) const NO_RESULT_PREFIX: &str = "worker exited without submitting a result via ";

/// Prefix of the error recorded when a worker times out.
pub(crate) const TIMEOUT_PREFIX: &str = "worker timed out";

/// Describes how the previous attempt of this job ended, so the worker can
/// correct itself.
pub(crate) fn prior_feedback(b: &Board, job: &Job, attempt: &Attempt) -> String {
    let last = b
        .attempts_for(&job.id)
        .into_iter()
        .filter(|a| a.id != attempt.id && a.n < attempt.n)
        .max_by_key(|a| a.n);
    let mut msg = last.map(|a| a.error.clone()).unwrap_or_default();
    if msg.is_empty() {
        msg.clone_from(&job.error);
    }
    if msg.is_empty() {
        return String::new();
    }
    let terminal = crate::tools::terminal_names(job.kind);
    if msg.starts_with(accord_engine::tickets::PARKED_PREFIX) {
        // The prompt shows the answers and what the run had done.
        return String::new();
    }
    if msg.starts_with(NO_RESULT_PREFIX) {
        return format!(
            "Your previous run of this job did not submit a result: it ended without calling {terminal}, \
             so nothing it did counted ({msg}). This time, finish by calling {terminal} before you stop; \
             a summary in chat is not a result."
        );
    }
    if msg.starts_with(TIMEOUT_PREFIX) {
        return format!(
            "Your previous run of this job timed out before submitting a result ({msg}). Work in smaller \
             steps and call {terminal} as soon as your result is ready."
        );
    }
    format!("The previous attempt of this job ended with: {msg}")
}
