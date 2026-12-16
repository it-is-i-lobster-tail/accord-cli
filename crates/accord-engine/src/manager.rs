//! The objective's manager (docs/PLANS.md, "Manager").
//!
//! The thin default is the service itself: every item for the user lands
//! in the manager's inbox (`accord_questions`) and answers are routed to
//! the waiting tickets with no model run. A model runs only for a
//! [`ManagerRequest`]: the user asks (`manager.ask`), an inbox item arrives
//! that the plan's abilities let the manager act on, a phase finishes
//! (`digest`), or a dispute names the manager (`rule_disputes`). At most
//! one `manage` job runs per objective. Each user ask gets its own reply.
//! Consecutive internal triggers can share a job.
//!
//! Every ability-gated act is checked here against the plan's `can` and
//! recorded as a [`ManagerNote`] naming the ability. The hard limits
//! (never evidence, checker approvals, exceptions, criteria, acceptance,
//! plans, repository writes) are enforced by the permission layer: the
//! manager's attempts are never offered those ops
//! ([`crate::permission::allowed_ops_for`]).

use accord_board::{Board, OPT_ADD, OPT_APPROVE};
use accord_core::ops::{
    ManagerAnswer, ManagerApprove, ManagerAsk, ManagerGuide, ManagerNoteOp, ManagerReply,
};
use accord_core::record::{
    Answer, ConsultationState, Escalation, Finding, FindingState, Kind, ManagerCite, ManagerNote,
    ManagerNoteState, ManagerRequest, ManagerRequestState, QuestionState, Route, Severity,
};
use accord_core::{Error, Job, JobKind, JobState, Result};
use accord_plan::{MANAGER, ResolvedPlan};
use serde_json::json;

use crate::workflow::jobs::Want;
use crate::wtx::{COORDINATOR, Wtx};

/// Request triggers.
const TRIGGER_SKILLS: &str = "skills";
pub(crate) const TRIGGER_ASK: &str = "ask";
pub(crate) const TRIGGER_INBOX: &str = "inbox";
pub(crate) const TRIGGER_PHASE_DONE: &str = "phase_done";
pub(crate) const TRIGGER_DISPUTE: &str = "dispute";

/// Abilities that make an inbox item worth a manager run.
const INBOX_ABILITIES: &[&str] = &[
    "add_context",
    "answer_from_record",
    "approve_interfaces",
    "approve_phases",
];

/// Model runs the manager used in this objective.
fn turns_used(jobs: &[Job]) -> i64 {
    jobs.iter()
        .filter(|j| j.kind == JobKind::Manage)
        .map(|j| j.attempts - j.abandoned)
        .sum()
}

/// Why the manager cannot run a model for this objective, if it cannot.
pub(crate) fn unavailable(b: &Board, jobs: &[Job]) -> Option<String> {
    unavailable_for(b, jobs, false)
}

fn unavailable_for(b: &Board, jobs: &[Job], draining_digests: bool) -> Option<String> {
    let Some(plan) = b.plan() else {
        return Some("the objective has no plan yet, so it has no manager".into());
    };
    let m = &plan.manager;
    if !m.enabled {
        return Some("the plan turns the manager off (manager: {enabled: false})".into());
    }
    if m.agent.is_none() {
        return Some("the plan names no manager agent".into());
    }
    if crate::workflow::sticky(b.objective_state())
        || (!draining_digests
            && b.objective_state() == accord_core::record::ObjectiveState::Completed)
    {
        return Some(format!("the objective is {}", b.objective_state()));
    }
    let used = turns_used(jobs);
    if used >= i64::from(m.max_turns) {
        return Some(format!(
            "the manager used all {} of its model runs for this objective (max_turns)",
            m.max_turns
        ));
    }
    None
}

/// The phase of a `phase_approval` subject (`<phase>:<record>@<rev>`).
fn approval_phase(subject: &str) -> &str {
    subject.split_once(':').map_or("", |(p, _)| p)
}

/// Whether an inbox question is one the manager's abilities let it act on.
fn inbox_relevant(plan: &ResolvedPlan, q: &accord_board::Question) -> bool {
    let m = &plan.manager;
    if q.data.ticket.as_ref().is_some_and(|t| !t.insist.is_empty()) {
        // The agent insisted on the human: only context may be added.
        return m.can("add_context");
    }
    if m.can("add_context") {
        return true;
    }
    match q.data.escalation {
        None => q.data.ticket.is_some() && m.can("answer_from_record"),
        Some(Escalation::PhaseApproval) => m.may_approve_phase(approval_phase(&q.data.subject_id)),
        Some(Escalation::InterfaceRequest) => m.can("approve_interfaces"),
        _ => false,
    }
}

impl Wtx<'_, '_> {
    fn manager_job(&self) -> Result<Job> {
        match &self.agent {
            Some(a) if a.job.kind == JobKind::Manage => Ok(a.job.clone()),
            _ => Err(Error::forbidden("only the objective's manager may do this")),
        }
    }

    fn manager_plan(&self, b: &Board) -> Result<ResolvedPlan> {
        b.plan()
            .cloned()
            .ok_or_else(|| Error::gate("the objective has no plan"))
    }

    fn require_ability(plan: &ResolvedPlan, ability: &str) -> Result<()> {
        if plan.manager.can(ability) {
            Ok(())
        } else {
            Err(Error::forbidden(format!(
                "the plan does not give the manager ability {ability:?}"
            )))
        }
    }

    /// Records what the manager said or did, with the ability it used.
    fn manager_note(&mut self, n: ManagerNote) -> Result<String> {
        let id = self.derived_id(Kind::ManagerNote.id_prefix());
        let actor = self.actor_string();
        self.create(
            &id,
            Kind::ManagerNote,
            "",
            ManagerNoteState::Recorded.as_str(),
            &n,
            &actor,
        )?;
        Ok(id)
    }

    /// `manager.ask` from the user: a request for the manager. When the
    /// manager cannot run it fails at once with the reason (the user tool
    /// then returns the plain board status).
    pub(crate) fn manager_ask(&mut self, p: &ManagerAsk, i: usize) -> Result<()> {
        if p.question.trim().is_empty() {
            return Err(Error::invalid("question must not be empty"));
        }
        let b = self.board()?;
        let jobs = self.tx.list_jobs(&self.obj_id)?;
        let failure = unavailable(&b, &jobs).unwrap_or_default();
        let state = if failure.is_empty() {
            ManagerRequestState::Pending
        } else {
            ManagerRequestState::Failed
        };
        let r = ManagerRequest {
            trigger: TRIGGER_ASK.into(),
            question: p.question.trim().to_owned(),
            failure,
            ..Default::default()
        };
        let id = self.change_id(Kind::ManagerRequest, i, 0);
        let actor = self.actor_string();
        self.create(&id, Kind::ManagerRequest, "", state.as_str(), &r, &actor)?;
        Ok(())
    }

    /// The requests a manage job was created for.
    fn job_requests(j: &Job) -> Vec<String> {
        j.input
            .as_ref()
            .and_then(|v| v.get("requests"))
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Checks that every cited record belongs to this objective.
    fn check_cited(b: &Board, based_on: &[String]) -> Result<()> {
        for id in based_on {
            if id.starts_with("plan") {
                continue;
            }
            if b.record(id).is_none() {
                return Err(Error::invalid(format!(
                    "based_on: {id} is not a record of this objective"
                )));
            }
        }
        Ok(())
    }

    /// `manager.reply`: the terminal op of a manage job; answers the
    /// requests the job was created for.
    pub(crate) fn manager_reply(&mut self, p: &ManagerReply) -> Result<()> {
        let j = self.manager_job()?;
        if p.answer.trim().is_empty() {
            return Err(Error::invalid("answer must not be empty"));
        }
        let b = self.board()?;
        Self::check_cited(&b, &p.based_on)?;
        let actor = self.actor_string();
        let requests = Self::job_requests(&j);
        for rid in &requests {
            let Some(r) = b.manager_request_by_id(rid) else {
                continue;
            };
            if r.state != ManagerRequestState::Pending {
                continue;
            }
            // An older persisted job may contain a user ask alongside other
            // requests. Its single reply cannot be attributed to that ticket.
            if r.data.trigger == TRIGGER_ASK && requests.len() > 1 {
                self.fail_request(&b, rid, "This older manager run handled multiple requests. Please ask again for an individual answer.")?;
                continue;
            }
            if r.data.trigger == TRIGGER_DISPUTE
                && let Some(cid) = r.data.refs.first()
                && b.consultation_by_id(cid)
                    .is_some_and(|c| c.state == ConsultationState::Open)
            {
                return Err(Error::gate(format!(
                    "rule on dispute {cid} with accord_answer_consult (a ruling is required) before you reply"
                )));
            }
            let mut d = r.data.clone();
            if d.trigger == TRIGGER_SKILLS {
                let chosen = parse_selection(&p.answer, &d.skill_choices)?;
                if !chosen.is_empty() {
                    let plan = b
                        .objective_data()
                        .plan
                        .as_ref()
                        .ok_or_else(|| Error::gate("No active plan"))?;
                    if d.refs.get(1) != Some(&plan.decision_id) {
                        self.fail_request(&b, rid, "The plan changed")?;
                        continue;
                    }
                    d.skill_commit = self
                        .eng
                        .plan_source()
                        .pin_selection(&chosen, plan.skill_revision())?;
                    d.selected_skills = chosen;
                }
                d.skill_choices.clear();
            }
            d.answer = p.answer.trim().to_owned();
            d.based_on.clone_from(&p.based_on);
            d.job_id.clone_from(&j.id);
            self.update(rid, ManagerRequestState::Answered.as_str(), &d, &actor)?;
        }
        self.manager_note(ManagerNote {
            kind: "reply".into(),
            text: p.answer.trim().to_owned(),
            based_on: p.based_on.clone(),
            job_id: j.id.clone(),
            ..Default::default()
        })?;
        Ok(())
    }

    /// `manager.answer` (`answer_from_record`): the manager answers an
    /// agent's question itself, citing the records that settle it.
    pub(crate) fn manager_answer(&mut self, p: &ManagerAnswer) -> Result<()> {
        let j = self.manager_job()?;
        let b = self.board()?;
        let plan = self.manager_plan(&b)?;
        Self::require_ability(&plan, "answer_from_record")?;
        let qid = p.ticket.trim();
        let q = b
            .question_by_id(qid)
            .ok_or_else(|| Error::not_found(format!("question {qid:?} not found")))?
            .clone();
        if q.state != QuestionState::Open {
            return Err(Error::gate(format!("question {qid} is {}", q.state)));
        }
        let Some(t) = q.data.ticket.as_ref() else {
            return Err(Error::forbidden(format!(
                "{qid} is not an agent's question; only the user answers it"
            )));
        };
        if q.data.escalation.is_some() {
            return Err(Error::forbidden(format!(
                "{qid} is an escalation; only the user answers it"
            )));
        }
        if !t.insist.is_empty() {
            return Err(Error::forbidden(format!(
                "the agent insisted on the human for {qid}; only the user answers it"
            )));
        }
        if p.answer.trim().is_empty() {
            return Err(Error::invalid("answer must not be empty"));
        }
        if p.based_on.is_empty() {
            return Err(Error::invalid(
                "based_on: cite the decision, user answer, criterion or plan rule that settles the question",
            ));
        }
        for id in &p.based_on {
            Self::check_settling(&b, &plan, id)?;
        }
        let ans = if q.data.options.iter().any(|o| o.key == p.answer.trim()) {
            Answer {
                option_key: p.answer.trim().to_owned(),
                ..Default::default()
            }
        } else {
            Answer {
                text: p.answer.trim().to_owned(),
                ..Default::default()
            }
        };
        let mut d = q.data.clone();
        d.answer = Some(ans);
        d.manager = Some(ManagerCite {
            based_on: p.based_on.clone(),
            ability: "answer_from_record".into(),
            job_id: j.id.clone(),
        });
        let actor = self.actor_string();
        self.update(qid, QuestionState::Answered.as_str(), &d, &actor)?;
        self.manager_note(ManagerNote {
            ability: "answer_from_record".into(),
            kind: "answer".into(),
            target: qid.to_owned(),
            text: p.answer.trim().to_owned(),
            based_on: p.based_on.clone(),
            job_id: j.id.clone(),
            ..Default::default()
        })?;
        self.on_answer(qid, &d)
    }

    /// A record the manager may cite as settling a question: a recorded
    /// decision, a question the user answered, a criterion, or a plan rule
    /// (`plan:<phase id>`).
    fn check_settling(b: &Board, plan: &ResolvedPlan, id: &str) -> Result<()> {
        if let Some(phase) = id.strip_prefix("plan:") {
            if plan.phase_by_id(phase).is_some() {
                return Ok(());
            }
            return Err(Error::invalid(format!(
                "based_on: {id}: the plan has no phase {phase:?}"
            )));
        }
        let ok = b.decision_by_id(id).is_some()
            || b.criterion_by_id(id).is_some()
            || b.question_by_id(id)
                .is_some_and(|q| q.state == QuestionState::Answered && q.data.manager.is_none());
        if ok {
            Ok(())
        } else {
            Err(Error::invalid(format!(
                "based_on: {id} is not a decision, user answer or criterion of this objective (or plan:<phase>)"
            )))
        }
    }

    /// `manager.guide` (`guide`): non-binding guidance to the agents of a
    /// phase or a task; optionally a blocking finding on it.
    pub(crate) fn manager_guide(&mut self, p: &ManagerGuide) -> Result<()> {
        let j = self.manager_job()?;
        let b = self.board()?;
        let plan = self.manager_plan(&b)?;
        Self::require_ability(&plan, "guide")?;
        if p.text.trim().is_empty() {
            return Err(Error::invalid("text must not be empty"));
        }
        let (phase, task) = (p.phase.trim(), p.task.trim());
        let target = match (phase.is_empty(), task.is_empty()) {
            (false, true) => {
                if plan.phase_by_id(phase).is_none() {
                    return Err(Error::invalid(format!("the plan has no phase {phase:?}")));
                }
                phase.to_owned()
            }
            (true, false) => {
                if b.task_by_id(task).is_none() {
                    return Err(Error::invalid(format!("task {task:?} not found")));
                }
                task.to_owned()
            }
            _ => return Err(Error::invalid("name either a phase or a task")),
        };
        self.manager_note(ManagerNote {
            ability: "guide".into(),
            kind: "guidance".into(),
            target: target.clone(),
            text: p.text.trim().to_owned(),
            job_id: j.id.clone(),
            ..Default::default()
        })?;
        if p.finding {
            let actor = self.actor_string();
            let f = Finding {
                title: format!("Manager: {}", first_line(p.text.trim())),
                detail: p.text.trim().to_owned(),
                route: if task.is_empty() {
                    Route::Interface
                } else {
                    Route::Code
                },
                severity: Severity::Blocking,
                task_id: task.to_owned(),
                phase: phase.to_owned(),
                source: actor.clone(),
                criteria: Vec::new(),
                candidate_id: String::new(),
                corrective_task_id: String::new(),
                question_id: String::new(),
                resolution: String::new(),
            };
            let fid = self.derived_id(Kind::Finding.id_prefix());
            self.create(
                &fid,
                Kind::Finding,
                "",
                FindingState::Open.as_str(),
                &f,
                &actor,
            )?;
            self.manager_note(ManagerNote {
                ability: "guide".into(),
                kind: "finding".into(),
                target: fid,
                text: p.text.trim().to_owned(),
                job_id: j.id.clone(),
                ..Default::default()
            })?;
        }
        Ok(())
    }

    /// `manager.note`: context on an inbox item (`add_context`, merging
    /// duplicates and ordering) or a phase digest (`digest`).
    pub(crate) fn manager_note_op(&mut self, p: &ManagerNoteOp) -> Result<()> {
        let j = self.manager_job()?;
        let b = self.board()?;
        let plan = self.manager_plan(&b)?;
        if p.text.trim().is_empty() {
            return Err(Error::invalid("text must not be empty"));
        }
        let target = p.target.trim().to_owned();
        let ability = match p.kind.as_str() {
            "context" => {
                Self::require_ability(&plan, "add_context")?;
                for id in std::iter::once(&target).chain(p.merges.iter()) {
                    if b.question_by_id(id)
                        .is_none_or(|q| q.state != QuestionState::Open)
                    {
                        return Err(Error::invalid(format!(
                            "{id} is not an open item of the inbox"
                        )));
                    }
                }
                if p.merges.contains(&target) {
                    return Err(Error::invalid("an item cannot be merged into itself"));
                }
                if let Some(id) = p
                    .merges
                    .iter()
                    .find(|id| !b.can_merge_questions(&target, id))
                {
                    return Err(Error::invalid(format!(
                        "{id} cannot share an answer with {target}: only equivalent ordinary questions can be merged"
                    )));
                }
                if b.merge_would_cycle(&target, &p.merges) {
                    return Err(Error::invalid("merged questions would form a cycle"));
                }
                "add_context"
            }
            "digest" => {
                Self::require_ability(&plan, "digest")?;
                if plan.phase_by_id(&target).is_none() {
                    return Err(Error::invalid(format!("the plan has no phase {target:?}")));
                }
                "digest"
            }
            other => {
                return Err(Error::invalid(format!(
                    "kind {other:?}: want context or digest"
                )));
            }
        };
        let context_sequence = if p.kind == "context" {
            let last = b
                .manager_notes()
                .iter()
                .filter_map(|n| n.data.context_sequence)
                .max()
                .unwrap_or(0);
            Some(
                last.checked_add(1)
                    .ok_or_else(|| Error::invalid("context sequence exhausted"))?,
            )
        } else {
            None
        };
        self.manager_note(ManagerNote {
            context_sequence,
            ability: ability.into(),
            kind: p.kind.clone(),
            target,
            text: p.text.trim().to_owned(),
            merges: p.merges.clone(),
            order: p.order,
            job_id: j.id.clone(),
            ..Default::default()
        })?;
        Ok(())
    }

    /// `manager.approve`: the approval a phase's `human` rule requires, on
    /// a phase the plan lists in `approve_phases` and for the exact
    /// revision asked about; or an interface request agreed for this
    /// objective only (`approve_interfaces`; saving it to the plan file
    /// and declining stay with the user).
    pub(crate) fn manager_approve(&mut self, p: &ManagerApprove) -> Result<()> {
        let j = self.manager_job()?;
        let b = self.board()?;
        let plan = self.manager_plan(&b)?;
        let qid = p.question.trim();
        let q = b
            .question_by_id(qid)
            .ok_or_else(|| Error::not_found(format!("question {qid:?} not found")))?
            .clone();
        if q.state != QuestionState::Open {
            return Err(Error::gate(format!("question {qid} is {}", q.state)));
        }
        let (ability, key) = match q.data.escalation {
            Some(Escalation::PhaseApproval) => {
                Self::require_ability(&plan, "approve_phases")?;
                let subject = &q.data.subject_id;
                let phase_id = approval_phase(subject);
                if !plan.manager.may_approve_phase(phase_id) {
                    return Err(Error::forbidden(format!(
                        "the plan does not let the manager approve phase {phase_id:?}"
                    )));
                }
                if !b.approval_subject_current(subject) {
                    return Err(Error::gate(format!(
                        "{qid} asks about {subject}, which is no longer the phase's current result"
                    )));
                }
                ("approve_phases", OPT_APPROVE)
            }
            Some(Escalation::InterfaceRequest) => {
                Self::require_ability(&plan, "approve_interfaces")?;
                ("approve_interfaces", OPT_ADD)
            }
            _ => {
                return Err(Error::forbidden(format!(
                    "{qid} is not a phase approval or an interface request the manager may approve"
                )));
            }
        };
        let mut d = q.data.clone();
        d.answer = Some(Answer {
            option_key: key.to_owned(),
            text: p.text.trim().to_owned(),
            ..Default::default()
        });
        d.manager = Some(ManagerCite {
            based_on: Vec::new(),
            ability: ability.into(),
            job_id: j.id.clone(),
        });
        let actor = self.actor_string();
        self.update(qid, QuestionState::Answered.as_str(), &d, &actor)?;
        self.manager_note(ManagerNote {
            ability: ability.into(),
            kind: "approval".into(),
            target: qid.to_owned(),
            text: p.text.trim().to_owned(),
            job_id: j.id.clone(),
            ..Default::default()
        })?;
        self.on_answer(qid, &d)
    }

    // ------------------------------------------------------------ triggers & job

    /// None means proceed. Some(true) created a request and Some(false)
    /// waits for the existing manager job. A failed manager cannot block work.
    pub(crate) fn await_skills(
        &mut self,
        b: &Board,
        wt: &Want,
        jobs: &[Job],
    ) -> Result<Option<bool>> {
        let Some(plan) = b.plan() else {
            return Ok(None);
        };
        let Some(agent) = crate::plan::job_agent(plan, wt.kind, wt.phase.as_deref()) else {
            return Ok(None);
        };
        if agent.skill_mode == accord_plan::SkillMode::Only {
            return Ok(None);
        }
        let Some(active) = &b.objective_data().plan else {
            return Ok(None);
        };
        let id = accord_core::ids::job_id(&wt.key);
        if let Some(r) = b.skill_request(&id) {
            return Ok((r.state == ManagerRequestState::Pending).then_some(false));
        }
        if unavailable(b, jobs).is_some() {
            return Ok(None);
        }
        let mut choices = self.eng.plan_source().skill_choices()?;
        choices.retain(|name| !agent.skills.contains(name));
        if choices.is_empty() {
            return Ok(None);
        }
        let task = b
            .task_by_id(&wt.subject)
            .map(|t| format!("{} — {}", t.data.title, t.data.description))
            .unwrap_or_default();
        let data = json!({"agent":agent.name,"job":wt.kind,"phase":wt.phase,
            "objective":b.objective_data().title,"description":b.objective_data().description,
            "task":task,"instructions":agent.instructions,"required":agent.skills});
        let request = ManagerRequest {
            trigger: TRIGGER_SKILLS.into(),
            refs: vec![id, active.decision_id.clone()],
            question: format!("Select additional skills for {data}"),
            skill_choices: choices,
            ..Default::default()
        };
        let rid = self.derived_id(Kind::ManagerRequest.id_prefix());
        self.create(
            &rid,
            Kind::ManagerRequest,
            "",
            ManagerRequestState::Pending.as_str(),
            &request,
            COORDINATOR,
        )?;
        Ok(Some(true))
    }

    fn new_request(&mut self, trigger: &str, question: String, refs: Vec<String>) -> Result<()> {
        let id = self.derived_id(Kind::ManagerRequest.id_prefix());
        let r = ManagerRequest {
            trigger: trigger.into(),
            question,
            refs,
            ..Default::default()
        };
        self.create(
            &id,
            Kind::ManagerRequest,
            "",
            ManagerRequestState::Pending.as_str(),
            &r,
            COORDINATOR,
        )?;
        Ok(())
    }

    /// Fails a request (and moves a dispute put to the manager on to the
    /// next step of its chain).
    fn fail_request(&mut self, b: &Board, rid: &str, why: &str) -> Result<()> {
        let Some(r) = b.manager_request_by_id(rid) else {
            return Ok(());
        };
        if r.state != ManagerRequestState::Pending {
            return Ok(());
        }
        let mut d = r.data.clone();
        d.failure = why.to_owned();
        self.update(rid, ManagerRequestState::Failed.as_str(), &d, COORDINATOR)?;
        if d.trigger == TRIGGER_DISPUTE
            && let Some(cid) = d.refs.first()
            && let Some(c) = b.consultation_by_id(cid)
            && c.state == ConsultationState::Open
        {
            let mut cd = c.data.clone();
            cd.answer = format!("The manager could not rule: {why}");
            self.update(
                cid,
                ConsultationState::Redirected.as_str(),
                &cd,
                COORDINATOR,
            )?;
        }
        Ok(())
    }

    /// A manage job failed for good: its requests fail (nothing waits on
    /// the manager), and no question is raised.
    pub(crate) fn manager_job_failed(&mut self, j: &Job, why: &str) -> Result<()> {
        let b = self.board()?;
        for rid in Self::job_requests(j) {
            self.fail_request(&b, &rid, &format!("the manager failed: {why}"))?;
        }
        Ok(())
    }

    /// Raises requests for the manager's triggers and keeps at most one
    /// manage job per objective for the pending ones; reports whether
    /// records or jobs changed.
    pub(crate) fn manager_step(&mut self, b: &Board) -> Result<bool> {
        let Some(plan) = b.plan().cloned() else {
            return Ok(false);
        };
        let m = &plan.manager;
        let jobs = self.tx.list_jobs(&self.obj_id)?;
        let mut changed = false;
        if m.enabled && m.agent.is_some() {
            let seen = |b: &Board, trigger: &str, r: &str| {
                b.manager_requests()
                    .iter()
                    .any(|x| x.data.trigger == trigger && x.data.refs.iter().any(|y| y == r))
            };
            if INBOX_ABILITIES.iter().any(|a| m.can(a)) {
                for q in b.questions() {
                    if q.state == QuestionState::Open
                        && inbox_relevant(&plan, q)
                        && !seen(b, TRIGGER_INBOX, &q.rec.id)
                    {
                        self.new_request(
                            TRIGGER_INBOX,
                            q.data.title.clone(),
                            vec![q.rec.id.clone()],
                        )?;
                        changed = true;
                    }
                }
            }
            if m.can("digest") {
                for ph in &plan.phases {
                    if b.phase_done(ph) && !seen(b, TRIGGER_PHASE_DONE, &ph.id) {
                        self.new_request(
                            TRIGGER_PHASE_DONE,
                            format!("Phase {} finished: write its digest.", ph.id),
                            vec![ph.id.clone()],
                        )?;
                        changed = true;
                    }
                }
            }
            for c in b.consultations() {
                if c.state == ConsultationState::Open
                    && c.data.target == MANAGER
                    && !seen(b, TRIGGER_DISPUTE, &c.rec.id)
                {
                    self.new_request(
                        TRIGGER_DISPUTE,
                        c.data.question.clone(),
                        vec![c.rec.id.clone()],
                    )?;
                    changed = true;
                }
            }
        }
        let b = if changed { self.board()? } else { b.clone() };
        let pending: Vec<_> = b
            .manager_requests()
            .iter()
            .filter(|r| r.state == ManagerRequestState::Pending)
            .collect();
        if pending.is_empty() {
            return Ok(changed);
        }
        // A run in progress (it may be the last one max_turns allows:
        // its attempt already counts) answers its own requests; the rest
        // wait for it to end.
        let out_of_turns = turns_used(&jobs) >= i64::from(m.max_turns);
        let mut live = false;
        for j in jobs.iter().filter(|j| j.kind == JobKind::Manage) {
            match j.state {
                JobState::Running | JobState::Waiting => live = true,
                // A retry past max_turns never starts.
                JobState::Queued if out_of_turns => {
                    self.set_job_state(
                        j.clone(),
                        JobState::Cancelled,
                        "the manager is out of turns (max_turns)",
                    )?;
                    changed = true;
                }
                JobState::Queued => live = true,
                _ => {}
            }
        }
        // Completion can race the last phase digest. Finish the active
        // batch, then drain only requested digests within the turn limit.
        if live && !crate::workflow::sticky(b.objective_state()) {
            return Ok(changed);
        }
        let completed = b.objective_state() == accord_core::record::ObjectiveState::Completed;
        if completed {
            for r in &pending {
                if r.data.trigger != TRIGGER_PHASE_DONE {
                    self.fail_request(&b, &r.rec.id, "the objective is completed")?;
                    changed = true;
                }
            }
            if changed {
                return Ok(true);
            }
        }
        let jobs = self.tx.list_jobs(&self.obj_id)?;
        if let Some(why) = unavailable_for(&b, &jobs, completed) {
            for r in &pending {
                self.fail_request(&b, &r.rec.id, &why)?;
            }
            return Ok(true);
        }
        // Board records are ordered by creation time. Consume the leading
        // internal triggers, or the first ask alone; later arrivals stay queued.
        let count = pending
            .iter()
            .position(|r| matches!(r.data.trigger.as_str(), TRIGGER_ASK | TRIGGER_SKILLS))
            .unwrap_or(pending.len())
            .max(1);
        let requests: Vec<&str> = pending[..count].iter().map(|r| r.rec.id.as_str()).collect();
        let key = format!("manage:{}", requests[0]);
        if let Ok(j) = self.tx.get_job_by_dedupe_key(&key) {
            // The job for this batch ended without answering it.
            let why = format!("the manager's run ended ({}) without replying", j.state);
            for rid in Self::job_requests(&j) {
                self.fail_request(&b, &rid, &why)?;
            }
            return Ok(true);
        }
        let round = i64::try_from(jobs.iter().filter(|j| j.kind == JobKind::Manage).count())
            .unwrap_or(i64::MAX);
        let want = Want {
            kind: JobKind::Manage,
            subject: self.obj_id.clone(),
            subject_rev: 0,
            round,
            key: key.clone(),
            asg_subject: self.obj_id.clone(),
            fresh: false,
            input: json!({"requests": requests}),
            phase: None,
        };
        let cfg = self.config()?;
        let asked = self.create_job(&b, want, cfg.limits.max_attempts_per_job)?;
        let created = self.tx.get_job_by_dedupe_key(&key);
        if created.is_err() && !asked {
            for rid in requests {
                self.fail_request(&b, rid, "no profile can run the manager")?;
            }
        }
        Ok(true)
    }
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or_default()
}

fn parse_selection(answer: &str, choices: &[String]) -> Result<Vec<String>> {
    let selected: Vec<String> = serde_json::from_str(answer)
        .map_err(|_| Error::invalid("Reply with a JSON array of skill names or []"))?;
    if selected.len() > 3
        || selected
            .iter()
            .enumerate()
            .any(|(i, name)| !choices.contains(name) || selected[..i].contains(name))
    {
        return Err(Error::invalid(
            "Choose up to three different names from the offered skills",
        ));
    }
    Ok(selected)
}

#[cfg(test)]
mod skill_tests {
    use super::*;
    #[test]
    fn only_offered_names_are_accepted_once() {
        let choices = ["docs".to_string()];
        assert_eq!(parse_selection(r#"["docs"]"#, &choices).unwrap(), choices);
        assert!(parse_selection("[]", &choices).unwrap().is_empty());
        for bad in [r#"["docs","docs"]"#, r#"["other"]"#, r#"["../x"]"#, "docs"] {
            assert!(parse_selection(bad, &choices).is_err());
        }
    }
}
