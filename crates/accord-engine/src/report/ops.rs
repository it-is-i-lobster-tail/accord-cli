//! Op appliers: decode, validate (see
//! [`crate::validation`]) and write each change.

use accord_core::ops::{
    ApprovalSubmit, BaselinePropose, CandidateRecord, EvidenceRecord, FindingOpen, JobRetry,
    ObjectiveCreate, ObjectiveSetPlan, ObjectiveUpdate, OutputSubmit, PlanPropose, PlanSelect,
    QuestionAsk, Reason, SectionPut, SectionRemove, TaskSubmit, VerifyComplete,
};
use accord_core::record::{
    Answer, Approval, ApprovalState, BaselineState, Brief, BriefState, Criterion, CriterionState,
    Escalation, EvidenceState, Exception, ExceptionState, FindingState, Kind, Objective,
    ObjectiveState, OutputState, Phase, PlanState, QuestionState, Readiness, Section, SectionState,
    TaskState, Verdict,
};
use accord_core::{Change, Code, Error, ObservedCommit, Op, Record, Result};

use crate::validation::{self, ApprovalEffect, Caller, PlanEntry};
use crate::workflow::grants;
use crate::wtx::{COORDINATOR, Wtx};

fn require_no_id(ch: &Change) -> Result<()> {
    if ch.id.is_empty() {
        Ok(())
    } else {
        Err(Error::invalid(format!(
            "{} creates a record; id must be empty",
            ch.op
        )))
    }
}

/// An inspector observation; a missing worktree (`not_found`) falls back to
/// the worker's payload.
fn observed(r: Result<ObservedCommit>) -> Result<Option<ObservedCommit>> {
    match r {
        Ok(o) => Ok(Some(o)),
        Err(e) if e.code == Code::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl Wtx<'_, '_> {
    /// The record a change names, checking kind and objective.
    fn target(&self, ch: &Change, kind: Kind) -> Result<Record> {
        if ch.id.is_empty() {
            return Err(Error::invalid(format!("{} requires an id", ch.op)));
        }
        let r = self.tx.get_record(&ch.id)?;
        if r.objective_id != self.obj_id {
            return Err(Error::forbidden(format!(
                "record {} belongs to another objective",
                ch.id
            )));
        }
        if r.kind != kind {
            return Err(Error::invalid(format!(
                "record {} is a {}, not a {kind}",
                ch.id, r.kind
            )));
        }
        Ok(r)
    }

    fn objective_target(&self, ch: &Change) -> Result<()> {
        if !ch.id.is_empty() && ch.id != self.obj_id {
            return Err(Error::invalid(format!(
                "{} targets the report's objective; id must be empty or {}",
                ch.op, self.obj_id
            )));
        }
        Ok(())
    }
}

/// Applies change `i`.
pub(crate) fn apply(w: &mut Wtx<'_, '_>, i: usize, ch: &Change) -> Result<()> {
    let actor = w.actor_string();
    let asg = w.assignment().cloned();
    let verifies = w.verify_subject();
    let caller = Caller {
        persona: w.actor.persona,
        assignment: asg.as_ref(),
        verifies: verifies.as_deref(),
    };
    if matches!(ch.op, Op::EvidenceRecord | Op::VerifyComplete)
        && let Some(a) = &w.agent
    {
        let b = w.board()?;
        let key = b
            .candidate_by_id(&a.job.subject_id)
            .and_then(|c| b.verification_key(c));
        if key.is_none()
            || key.as_deref()
                != a.job
                    .input
                    .as_ref()
                    .and_then(|v| v["verification_key"].as_str())
        {
            return Err(Error::gate(
                "stale verification inputs: request a fresh verification",
            ));
        }
    }
    match ch.op {
        Op::ObjectiveCreate => {
            if w.obj_id.is_empty() {
                objective_create(w, i, ch, &actor)
            } else {
                Err(Error::invalid(
                    "objective.create must be the only change in its report",
                ))
            }
        }
        Op::ObjectiveUpdate => {
            w.objective_target(ch)?;
            let p: ObjectiveUpdate = ch.decode()?;
            validation::objective_update(&w.eng.cfg, &p)?;
            w.set_objective(None, &actor, |o| {
                if let Some(t) = &p.title {
                    t.trim().clone_into(&mut o.title);
                }
                if let Some(d) = &p.description {
                    d.clone_into(&mut o.description);
                }
                if p.overrides.is_some() {
                    o.overrides.clone_from(&p.overrides);
                }
            })
        }
        Op::ObjectivePause => {
            w.objective_target(ch)?;
            let p: Reason = ch.decode()?;
            let (r, _) = w.objective()?;
            validation::pause(r.state_as::<Objective>()?)?;
            let reason = if p.reason.is_empty() {
                accord_board::PAUSED_BY_USER.to_owned()
            } else {
                p.reason
            };
            w.set_objective(Some(ObjectiveState::Paused), &actor, |o| {
                o.status_reason = reason;
            })
        }
        Op::ObjectiveResume => {
            w.objective_target(ch)?;
            let _: Reason = ch.decode()?;
            let (r, _) = w.objective()?;
            validation::resume(r.state_as::<Objective>()?)?;
            w.authorize_repository()?;
            w.resume_restored_assignments()?;
            w.set_objective(Some(ObjectiveState::Active), &actor, |o| {
                o.status_reason.clear();
            })
        }
        Op::ObjectiveCancel => {
            w.objective_target(ch)?;
            let p: Reason = ch.decode()?;
            let reason = if p.reason.is_empty() {
                "cancelled by user".to_owned()
            } else {
                p.reason
            };
            w.cancel_objective(&reason, &actor)
        }
        Op::CriterionAdd => {
            require_no_id(ch)?;
            let cr: Criterion = ch.decode()?;
            validation::criterion(&cr)?;
            let id = w.change_id(Kind::Criterion, i, 0);
            w.create(
                &id,
                Kind::Criterion,
                "",
                CriterionState::Active.as_str(),
                &cr,
                &actor,
            )?;
            Ok(())
        }
        Op::CriterionUpdate => {
            let r = w.target(ch, Kind::Criterion)?;
            if r.state != CriterionState::Active.as_str() {
                return Err(Error::gate(format!("criterion {} is {}", r.id, r.state)));
            }
            let cr: Criterion = ch.decode()?;
            validation::criterion(&cr)?;
            w.update(&r.id, "", &cr, &actor)?;
            Ok(())
        }
        Op::CriterionRemove => {
            let r = w.target(ch, Kind::Criterion)?;
            let _: Reason = ch.decode()?;
            if r.state != CriterionState::Active.as_str() {
                return Err(Error::gate(format!(
                    "criterion {} is already {}",
                    r.id, r.state
                )));
            }
            w.set_state(&r.id, CriterionState::Removed.as_str(), &actor)?;
            Ok(())
        }
        Op::BriefPut => {
            require_no_id(ch)?;
            let mut br: Brief = ch.decode()?;
            validation::brief(&br)?;
            let b = w.board()?;
            let phase = w.agent_phase(&b);
            let data = match &phase {
                Some(p) => w.check_outputs(p, br.data.as_ref())?,
                None => None,
            };
            br.data = None;
            let id = if let Ok(ex) = w.tx.get_record_by_key(&w.obj_id, Kind::Brief, "brief") {
                w.update(&ex.id, BriefState::Current.as_str(), &br, &actor)?;
                ex.id
            } else {
                let id = w.change_id(Kind::Brief, i, 0);
                w.create(
                    &id,
                    Kind::Brief,
                    "brief",
                    BriefState::Current.as_str(),
                    &br,
                    &actor,
                )?;
                id
            };
            if let Some(p) = &phase {
                w.store_submitted(&p.id, &id, data)?;
            }
            Ok(())
        }
        Op::SectionPut => {
            require_no_id(ch)?;
            let p: SectionPut = ch.decode()?;
            let b = w.board()?;
            validation::section_put(&b, &p)?;
            let data = Section {
                title: p.title.clone(),
                body: p.body.clone(),
            };
            if let Some(s) = b.section_by_key(&p.key) {
                if s.state == SectionState::Current && s.data == data {
                    return Ok(()); // unchanged: no new revision, approvals stay current
                }
                w.update(&s.rec.id, SectionState::Current.as_str(), &data, &actor)?;
            } else {
                let id = w.change_id(Kind::Section, i, 0);
                w.create(
                    &id,
                    Kind::Section,
                    &p.key,
                    SectionState::Current.as_str(),
                    &data,
                    &actor,
                )?;
            }
            Ok(())
        }
        Op::SectionRemove => {
            require_no_id(ch)?;
            let p: SectionRemove = ch.decode()?;
            let b = w.board()?;
            let id = validation::section_remove(&b, &p.key)?;
            w.set_state(&id, SectionState::Removed.as_str(), &actor)?;
            Ok(())
        }
        Op::BaselinePropose => {
            require_no_id(ch)?;
            let p: BaselinePropose = ch.decode()?;
            let b = w.board()?;
            let bl = validation::baseline_propose(&b, &p)?;
            let phase = w.agent_phase(&b);
            let data = match &phase {
                Some(ph) => w.check_outputs(ph, p.data.as_ref())?,
                None => None,
            };
            let id = w.change_id(Kind::Baseline, i, 0);
            let rec = w.create(
                &id,
                Kind::Baseline,
                "",
                BaselineState::Proposed.as_str(),
                &bl,
                &actor,
            )?;
            if let Some(ph) = &phase {
                w.store_submitted(&ph.id, &rec.id, data)?;
            }
            let appr = Approval {
                target: rec.to_ref(),
                target_kind: Kind::Baseline,
                candidate_commit: String::new(),
                verdict: Verdict::Approve,
                rationale: p.rationale,
                conditions: Vec::new(),
                persona: w.actor.persona,
                provider: asg.as_ref().map(|a| a.provider.clone()).unwrap_or_default(),
                assignment_id: asg.as_ref().map(|a| a.id.clone()).unwrap_or_default(),
            };
            let aid = w.change_id(Kind::Approval, i, 1);
            w.create(
                &aid,
                Kind::Approval,
                "",
                ApprovalState::Recorded.as_str(),
                &appr,
                &actor,
            )?;
            Ok(())
        }
        Op::PlanPropose => {
            require_no_id(ch)?;
            let p: PlanPropose = ch.decode()?;
            let b = w.board()?;
            let d = validation::plan_propose(&b, &p)?;
            let phase = w.agent_phase(&b);
            let data = match &phase {
                Some(ph) => w.check_outputs(ph, p.data.as_ref())?,
                None => None,
            };
            let mut id_by_key = std::collections::HashMap::new();
            let mut refs = Vec::with_capacity(d.entries.len());
            for (pk, e) in &d.entries {
                match e {
                    PlanEntry::Keep(r) => {
                        id_by_key.insert(pk.clone(), r.id.clone());
                        refs.push(r.clone());
                    }
                    PlanEntry::New {
                        key,
                        content,
                        index,
                        ..
                    } => {
                        let mut t = (**content).clone();
                        t.deps = t
                            .deps
                            .iter()
                            .map(|dk| id_by_key.get(dk).cloned().unwrap_or_default())
                            .collect();
                        let id = w.change_id(Kind::Task, i, index + 1);
                        let rec = w.create(
                            &id,
                            Kind::Task,
                            key,
                            TaskState::Planned.as_str(),
                            &t,
                            &actor,
                        )?;
                        id_by_key.insert(pk.clone(), rec.id.clone());
                        refs.push(rec.to_ref());
                    }
                }
            }
            // Cancel only the earlier planning tasks that were not carried over.
            for id in &d.cancel {
                w.set_state(id, TaskState::Cancelled.as_str(), COORDINATOR)?;
            }
            let plan = validation::plan_record(&d, refs);
            let id = w.change_id(Kind::Plan, i, 0);
            w.create(
                &id,
                Kind::Plan,
                "",
                PlanState::Proposed.as_str(),
                &plan,
                &actor,
            )?;
            if let Some(ph) = &phase {
                w.store_submitted(&ph.id, &id, data)?;
            }
            Ok(())
        }
        Op::ApprovalSubmit => {
            require_no_id(ch)?;
            let p: ApprovalSubmit = ch.decode()?;
            if p.target.id.is_empty() {
                return Err(Error::invalid("approval target id is required"));
            }
            let tr = w.tx.get_record(&p.target.id)?;
            if tr.objective_id != w.obj_id {
                return Err(Error::forbidden(format!(
                    "record {} belongs to another objective",
                    tr.id
                )));
            }
            let b = w.board()?;
            let cfg = w.config()?;
            let g = grants(&b, Escalation::ReviewCycles, &tr.id);
            let (appr, effect) =
                validation::approval_submit(&b, &cfg, caller, p, &w.opened_blocking.clone(), g)?;
            if let Some(a) = &w.agent {
                let j = &a.job;
                if j.subject_id != appr.target.id
                    || j.subject_rev != appr.target.rev
                    || (j.kind == accord_core::JobKind::Review
                        && j.input.as_ref().and_then(|v| v["commit"].as_str())
                            != Some(&appr.candidate_commit))
                {
                    return Err(Error::gate(
                        "stale verdict: the assigned revision or commit changed",
                    ));
                }
                if j.kind == accord_core::JobKind::Review {
                    let handoff = b.task_handoff(j).ok_or_else(|| {
                        Error::gate("stale verdict: the assigned task or phase is unavailable")
                    })?;
                    if !handoff.changes.is_empty() {
                        return Err(Error::gate(format!(
                            "stale verdict: review inputs changed ({})",
                            handoff.changes.join(", ")
                        )));
                    }
                }
            }
            let id = w.change_id(Kind::Approval, i, 0);
            w.create(
                &id,
                Kind::Approval,
                "",
                ApprovalState::Recorded.as_str(),
                &appr,
                &actor,
            )?;
            match effect {
                ApprovalEffect::Baseline(id, st) => {
                    w.set_state(&id, st.as_str(), &actor)?;
                }
                ApprovalEffect::PlanApproved(id, tasks) => {
                    w.set_state(&id, PlanState::Approved.as_str(), &actor)?;
                    for t in tasks {
                        w.set_state(&t, TaskState::Pending.as_str(), &actor)?;
                    }
                }
                ApprovalEffect::PlanChallenged(id) => {
                    w.set_state(&id, PlanState::Challenged.as_str(), &actor)?;
                }
                ApprovalEffect::TaskApproved(id) => {
                    w.set_state(&id, TaskState::Approved.as_str(), &actor)?;
                }
                ApprovalEffect::TaskChallenged(id, st, d) => {
                    w.update(&id, st.as_str(), &*d, &actor)?;
                }
                ApprovalEffect::OutputApproved(id, round) => {
                    if let Some(o) = b.output_by_id(&id) {
                        let mut d = o.data.clone();
                        d.accepted_round = round;
                        w.update(&id, OutputState::Approved.as_str(), &d, &actor)?;
                    }
                }
                ApprovalEffect::OutputChallenged(id) => {
                    w.set_state(&id, OutputState::Challenged.as_str(), &actor)?;
                }
                ApprovalEffect::None => {}
            }
            Ok(())
        }
        Op::OutputSubmit => {
            require_no_id(ch)?;
            let p: OutputSubmit = ch.decode()?;
            let b = w.board()?;
            let Some(job) = w.agent.as_ref().map(|a| a.job.clone()) else {
                return Err(Error::forbidden(
                    "output.submit is the custom phase author's terminal op",
                ));
            };
            let phase_id = crate::plan::job_phase_id(job.input.as_ref()).unwrap_or_default();
            let Some(phase) = b
                .plan()
                .and_then(|pl| crate::plan::job_phase(pl, job.kind, Some(phase_id)))
                .cloned()
            else {
                return Err(Error::gate(format!(
                    "the objective's plan no longer has phase {phase_id:?}"
                )));
            };
            let mut p = p;
            p.data = w.check_outputs(&phase, p.data.as_ref())?;
            let (out, existing) = validation::output_submit(&b, &phase, &p)?;
            match existing {
                Some(r) => {
                    w.update(&r.id, OutputState::Proposed.as_str(), &out, &actor)?;
                }
                None => {
                    let id = w.change_id(Kind::Output, i, 0);
                    w.create(
                        &id,
                        Kind::Output,
                        &phase.id,
                        OutputState::Proposed.as_str(),
                        &out,
                        &actor,
                    )?;
                }
            }
            Ok(())
        }
        Op::TaskSubmit | Op::TaskBlock => {
            let r = w.target(ch, Kind::Task)?;
            crate::permission::check_implementer(asg.as_ref(), &r.id)?;
            let b = w.board()?;
            let Some(t) = b.task_by_id(&r.id) else {
                return Err(Error::not_found(format!("task {} not found", r.id)));
            };
            if ch.op == Op::TaskBlock {
                let p: Reason = ch.decode()?;
                let d = validation::task_block(t, &p.reason)?;
                w.update(&r.id, TaskState::Blocked.as_str(), &d, &actor)?;
                return Ok(());
            }
            let p: TaskSubmit = ch.decode()?;
            let phase = b.task_phase(t).cloned();
            let data = match &phase {
                Some(ph) => w.check_outputs(ph, p.data.as_ref())?,
                _ => p.data.clone(),
            };
            let obs = match w.eng.inspector() {
                Some(_) => observed(w.git.observe(&w.obj_id, Some((&r.id, r.rev)))?)?,
                None => None,
            };
            let d = validation::task_submit(t, &p, obs.as_ref())?;
            // Built-in `files`: what the candidate changes from its base.
            let files = match (w.eng.inspector(), d.base_commit.is_empty()) {
                (Some(_), false) => {
                    let repository = w.eng.repository(w.rtx(), &w.obj_id)?;
                    crate::repository::pin(w.tx, &w.obj_id, &repository)?;
                    w.git
                        .changed_files(repository, &r, &d.base_commit, &d.candidate_commit)?
                }
                _ => None,
            };
            w.update(&r.id, TaskState::InReview.as_str(), &d, &actor)?;
            if let Some(ph) = &phase {
                let tid = r.id.clone();
                w.store_published(&ph.id, |pb| {
                    match data {
                        Some(v) => {
                            pb.submitted.insert(tid.clone(), v);
                        }
                        None => {
                            pb.submitted.remove(&tid);
                        }
                    }
                    // Always replace the previous snapshot, including when
                    // inspection is unavailable for this submission.
                    pb.service.insert(
                        tid,
                        serde_json::json!({
                            "base": d.base_commit,
                            "head": d.candidate_commit,
                            "files": files,
                        }),
                    );
                })?;
            }
            Ok(())
        }
        Op::CandidateRecord => {
            require_no_id(ch)?;
            let p: CandidateRecord = ch.decode()?;
            validation::require_build_command(&p)?;
            if let Some(log) = &p.build_log {
                crate::reads::require_artifact(
                    w.tx,
                    asg.as_ref().map(|a| a.objective_id.as_str()),
                    &log.sha256,
                )?;
            }
            let b = w.board()?;
            if let Some(a) = &w.agent {
                let pinned = a.job.input.as_ref().and_then(|v| v.get("tasks"));
                if pinned != Some(&serde_json::json!(p.tasks)) {
                    return Err(Error::gate("approved tasks changed during integration"));
                }
            }
            let obs = match w.eng.inspector() {
                Some(_) => observed(w.git.observe(&w.obj_id, None)?)?,
                None => None,
            };
            let (_, od) = w.objective()?;
            let env = accord_core::config::verification_env_name(od.overrides.as_ref()).to_owned();
            let d = validation::candidate_record(&b, &p, obs.as_ref(), &env)?;
            let phase = w.agent_phase(&b);
            let data = match &phase {
                Some(ph) => w.check_outputs(ph, p.data.as_ref())?,
                None => None,
            };
            for id in &d.supersede {
                w.set_state(
                    id,
                    accord_core::record::CandidateState::Superseded.as_str(),
                    &actor,
                )?;
            }
            let id = w.change_id(Kind::Candidate, i, 0);
            w.create(
                &id,
                Kind::Candidate,
                "",
                d.state.as_str(),
                &d.candidate,
                &actor,
            )?;
            if let Some(ph) = &phase {
                w.store_submitted(&ph.id, &id, data)?;
            }
            Ok(())
        }
        Op::EvidenceRecord => {
            require_no_id(ch)?;
            let p: EvidenceRecord = ch.decode()?;
            for item in &p.artifacts {
                crate::reads::require_artifact(
                    w.tx,
                    asg.as_ref().map(|a| a.objective_id.as_str()),
                    &item.sha256,
                )?;
            }
            let b = w.board()?;
            let ev = validation::evidence_record(&b, caller, &p)?;
            let id = w.change_id(Kind::Evidence, i, 0);
            w.create(
                &id,
                Kind::Evidence,
                "",
                EvidenceState::Recorded.as_str(),
                &ev,
                &actor,
            )?;
            Ok(())
        }
        Op::FindingOpen => {
            require_no_id(ch)?;
            let p: FindingOpen = ch.decode()?;
            let b = w.board()?;
            let f = validation::finding_open(&b, caller, &p, &actor)?;
            let id = w.change_id(Kind::Finding, i, 0);
            w.create(
                &id,
                Kind::Finding,
                "",
                FindingState::Open.as_str(),
                &f,
                &actor,
            )?;
            Ok(())
        }
        Op::FindingResolve | Op::FindingDismiss => {
            let state = if ch.op == Op::FindingResolve {
                FindingState::Resolved
            } else {
                FindingState::Dismissed
            };
            let r = w.target(ch, Kind::Finding)?;
            let p: Reason = ch.decode()?;
            let b = w.board()?;
            let Some(f) = b.finding_by_id(&r.id) else {
                return Err(Error::not_found(format!("finding {} not found", r.id)));
            };
            validation::finding_close(f)?;
            let mut d = f.data.clone();
            d.resolution = if p.reason.is_empty() {
                format!("{state} by user")
            } else {
                p.reason
            };
            w.update(&r.id, state.as_str(), &d, &actor)?;
            w.retire_finding_work(&d.corrective_task_id, &d.question_id)
        }
        Op::QuestionAsk => {
            require_no_id(ch)?;
            let p: QuestionAsk = ch.decode()?;
            let b = w.board()?;
            if let Some(a) = &w.agent
                && crate::permission::questions_forbidden(
                    b.plan(),
                    a.job.kind,
                    crate::plan::job_phase_id(a.job.input.as_ref()),
                )
            {
                return Err(Error::forbidden(
                    "the plan forbids questions in this phase; decide yourself and state your assumptions",
                ));
            }
            let mut q = validation::question_ask(&b, &p, &actor)?;
            if let Some(a) = &w.agent {
                q.ticket = Some(crate::tickets::ticket(
                    &a.job,
                    p.ticket_blocks,
                    &p.part,
                    &p.insist,
                )?);
                if !p.insist.trim().is_empty() {
                    validation::insist_on(&b, p.insist.trim(), &a.job.id)?;
                }
            } else if p.ticket_blocks.is_some() || !p.part.is_empty() || !p.insist.is_empty() {
                return Err(Error::invalid(
                    "ticket_blocks, part and insist are for agents' questions",
                ));
            }
            let id = w.change_id(Kind::Question, i, 0);
            w.create(
                &id,
                Kind::Question,
                "",
                QuestionState::Open.as_str(),
                &q,
                &actor,
            )?;
            Ok(())
        }
        Op::QuestionAnswer => {
            let r = w.target(ch, Kind::Question)?;
            let mut ans: Answer = ch.decode()?;
            let b = w.board()?;
            let Some(q) = b.question_by_id(&r.id) else {
                return Err(Error::not_found(format!("question {} not found", r.id)));
            };
            // Guidance text alone rejects a result the user was asked to
            // approve or accept.
            if ans.option_key.is_empty()
                && !ans.text.trim().is_empty()
                && matches!(
                    q.data.escalation,
                    Some(Escalation::PhaseApproval | Escalation::Acceptance)
                )
            {
                accord_board::OPT_REJECT.clone_into(&mut ans.option_key);
            }
            // The user may override what the manager answered or approved
            // on their behalf.
            let overriding =
                q.state == QuestionState::Answered && q.data.manager.is_some() && w.agent.is_none();
            let mut qv = q.clone();
            if overriding {
                qv.state = QuestionState::Open;
            }
            validation::question_answer(&qv, &ans)?;
            // Only ordinary duplicates returned by the board share the answer.
            let merged: Vec<accord_board::Question> = b
                .merged_open(&r.id)
                .into_iter()
                .filter(|m| validation::question_answer(m, &ans).is_ok())
                .cloned()
                .collect();
            let mut d = q.data.clone();
            d.answer = Some(ans.clone());
            if overriding {
                d.overridden_manager = d.manager.take();
            }
            w.update(&r.id, QuestionState::Answered.as_str(), &d, &actor)?;
            w.on_answer(&r.id, &d)?;
            for m in merged {
                let mut md = m.data.clone();
                md.answer = Some(ans.clone());
                w.update(&m.rec.id, QuestionState::Answered.as_str(), &md, &actor)?;
                w.on_answer(&m.rec.id, &md)?;
            }
            Ok(())
        }
        Op::ExceptionAccept => {
            require_no_id(ch)?;
            let ex: Exception = ch.decode()?;
            let b = w.board()?;
            validation::exception_accept(&b, &ex)?;
            let id = w.change_id(Kind::Exception, i, 0);
            w.create(
                &id,
                Kind::Exception,
                "",
                ExceptionState::Accepted.as_str(),
                &ex,
                &actor,
            )?;
            // Accepted findings need no corrective work.
            for fid in &ex.findings {
                if let Some(f) = b.finding_by_id(fid)
                    && f.state == FindingState::Routed
                    && !f.data.corrective_task_id.is_empty()
                {
                    w.retire_finding_work(&f.data.corrective_task_id, "")?;
                }
            }
            Ok(())
        }
        Op::ExceptionRevoke => {
            let r = w.target(ch, Kind::Exception)?;
            let _: Reason = ch.decode()?;
            if r.state != ExceptionState::Accepted.as_str() {
                return Err(Error::gate(format!("exception {} is {}", r.id, r.state)));
            }
            w.set_state(&r.id, ExceptionState::Revoked.as_str(), &actor)?;
            let ex = r.decode::<Exception>()?;
            let b = w.board()?;
            // A routed finding whose corrective task was retired goes back
            // to open so that it is routed again.
            for fid in &ex.findings {
                let Some(f) = b.finding_by_id(fid) else {
                    continue;
                };
                if f.state != FindingState::Routed || f.data.corrective_task_id.is_empty() {
                    continue;
                }
                if b.exception_covering(fid).is_some() {
                    continue;
                }
                if b.task_by_id(&f.data.corrective_task_id)
                    .is_some_and(|t| t.state == TaskState::Cancelled)
                {
                    let mut d = f.data.clone();
                    d.corrective_task_id.clear();
                    w.update(&f.rec.id, FindingState::Open.as_str(), &d, COORDINATOR)?;
                }
            }
            Ok(())
        }
        Op::JobRetry => {
            let p: JobRetry = ch.decode()?;
            let id = if p.job_id.is_empty() {
                ch.id.clone()
            } else {
                p.job_id
            };
            if id.is_empty() {
                return Err(Error::invalid("job_id is required"));
            }
            let j = w.tx.get_job(&id)?;
            validation::job_retry(&j, &w.obj_id)?;
            let jid = j.id.clone();
            w.requeue_job(j, true)?;
            w.clear_job_escalations(&jid, "retried via job.retry")?;
            let (r, _) = w.objective()?;
            if r.state == ObjectiveState::Failed.as_str() {
                w.set_objective(Some(ObjectiveState::Active), &actor, |o| {
                    o.status_reason.clear();
                })?;
            }
            Ok(())
        }
        Op::VerifyComplete => {
            // Checked once every change of the report is applied; the
            // declared outputs are checked and stored for the candidate.
            let p: VerifyComplete = ch.decode()?;
            let b = w.board()?;
            if let (Some(ph), Some(cand)) = (w.agent_phase(&b), w.verify_subject()) {
                let data = w.check_outputs(&ph, p.data.as_ref())?;
                w.store_submitted(&ph.id, &cand, data)?;
            }
            Ok(())
        }
        Op::PlanSelect => {
            w.objective_target(ch)?;
            let p: PlanSelect = ch.decode()?;
            w.plan_select(&p.difficulty, &p.rationale, &p.skip_phases, &actor)
        }
        Op::InterfaceRequest => {
            require_no_id(ch)?;
            let p: accord_core::ops::InterfaceRequest = ch.decode()?;
            w.interface_request(&p)
        }
        Op::FieldSupply => {
            require_no_id(ch)?;
            let p: accord_core::ops::FieldSupply = ch.decode()?;
            w.field_supply(&p)
        }
        Op::JobPark => {
            require_no_id(ch)?;
            let p: accord_core::ops::JobPark = ch.decode()?;
            w.job_park(&p)
        }
        Op::ConsultRequest => {
            require_no_id(ch)?;
            let p: accord_core::ops::ConsultRequest = ch.decode()?;
            w.consult_request(&p, i)
        }
        Op::ConsultAnswer => {
            require_no_id(ch)?;
            let p: accord_core::ops::ConsultAnswer = ch.decode()?;
            w.consult_answer(&p)
        }
        Op::ManagerAsk => {
            require_no_id(ch)?;
            let p: accord_core::ops::ManagerAsk = ch.decode()?;
            w.manager_ask(&p, i)
        }
        Op::ManagerReply => {
            require_no_id(ch)?;
            let p: accord_core::ops::ManagerReply = ch.decode()?;
            w.manager_reply(&p)
        }
        Op::ManagerAnswer => {
            require_no_id(ch)?;
            let p: accord_core::ops::ManagerAnswer = ch.decode()?;
            w.manager_answer(&p)
        }
        Op::ManagerGuide => {
            require_no_id(ch)?;
            let p: accord_core::ops::ManagerGuide = ch.decode()?;
            w.manager_guide(&p)
        }
        Op::ManagerNote => {
            require_no_id(ch)?;
            let p: accord_core::ops::ManagerNoteOp = ch.decode()?;
            w.manager_note_op(&p)
        }
        Op::ManagerApprove => {
            require_no_id(ch)?;
            let p: accord_core::ops::ManagerApprove = ch.decode()?;
            w.manager_approve(&p)
        }
        Op::ObjectiveSetPlan => {
            w.objective_target(ch)?;
            let p: ObjectiveSetPlan = ch.decode()?;
            let (r, _) = w.objective()?;
            match r.state_as::<Objective>()? {
                s @ (ObjectiveState::Completed | ObjectiveState::Cancelled) => Err(Error::gate(
                    format!("objective is {s}; its plan can no longer change"),
                )),
                _ => w.set_plan(&p, &actor),
            }
        }
    }
}

fn objective_create(w: &mut Wtx<'_, '_>, i: usize, ch: &Change, actor: &str) -> Result<()> {
    require_no_id(ch)?;
    let p: ObjectiveCreate = ch.decode()?;
    validation::objective_create(&w.eng.cfg, &p)?;
    let home = &w.eng.data_dir;
    let auth = accord_core::trust::authorization(home, std::path::Path::new(&p.repo_path))?;
    let path = auth
        .root
        .to_str()
        .ok_or_else(|| Error::invalid("repository path is not UTF-8"))?;
    let (top, branch) = validation::repo_info(path, &p.base_branch)?;
    let resolved = accord_core::trust::authorization(home, std::path::Path::new(&top))?;
    if resolved.root != auth.root || resolved.id != auth.id {
        return Err(Error::forbidden(
            "repository identity changed while resolving its Git root",
        ));
    }
    let id = w.change_id(Kind::Objective, i, 0);
    crate::repository::pin(w.tx, &id, &auth)?;
    w.obj_id.clone_from(&id);
    let od = Objective {
        title: p.title.trim().to_owned(),
        description: p.description.clone(),
        repo_path: top,
        base_branch: branch,
        phase: Phase::Research,
        phase_id: String::new(),
        status_reason: String::new(),
        readiness: Readiness::NotReady,
        overrides: p.overrides.clone(),
        plan: None,
        selection: None,
    };
    w.create(
        &id,
        Kind::Objective,
        "",
        ObjectiveState::Active.as_str(),
        &od,
        actor,
    )?;
    for (k, cr) in p.criteria.iter().enumerate() {
        let cid = w.change_id(Kind::Criterion, i, k + 1);
        w.create(
            &cid,
            Kind::Criterion,
            "",
            CriterionState::Active.as_str(),
            cr,
            actor,
        )?;
    }
    let explicit = accord_plan::ExplicitSelection {
        plan: p.plan.clone().filter(|s| !s.trim().is_empty()),
        difficulty: match p.difficulty.as_deref().map(str::trim) {
            Some(d) if !d.is_empty() => Some(crate::workflow::planning::parse_difficulty(d)?),
            _ => None,
        },
        skip_phases: p.skip_phases.clone(),
    };
    w.choose_plan(&explicit, actor)
}
