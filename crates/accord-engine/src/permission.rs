//! The permission manager: who the caller is and what it may do.
//!
//! * [`authenticate`] turns a bearer token into an [`Identity`]: the user
//!   token, a current owner-issued MCP client credential, or an attempt token, which is valid
//!   only while its attempt is `running`, its job `running` and its
//!   assignment `active`. Anything else is `unauthorized`.
//! * [`allowed_ops_for`] is the op set the MCP layer filters tools by: for
//!   the user every op the matrix grants the user; for a worker attempt
//!   exactly its job kind's terminal ops plus `finding.open` and
//!   `question.ask` (plus `evidence.record` for verify) — never more.
//! * [`check_op`] applies the persona matrix ([`accord_core::ops::permitted`])
//!   and the job-kind restriction to every change of a report. The design
//!   job's `section.put` / `section.remove` are companions of its terminal
//!   `baseline.propose` (a design is written as sections, then proposed) and
//!   are accepted from design attempts although they are not separate tools.
//! * The finer rules of the Go coordinator — own objective only, a task's
//!   implementer / reviewer assignment, challenger ≠ architect provider,
//!   reviewer ≠ implementer provider, the architect for plans, the tester for
//!   its candidate, the user may approve anything — are [`check_approval`],
//!   [`check_implementer`] and [`check_tester`], called by validation where
//!   the target is known.
//! * Read scope: agents read only their own objective ([`own_objective`]);
//!   their event consumer is their assignment ID ([`event_scope`]).

use accord_board::Board;
use accord_core::config::Config;
use accord_core::exec::AssignmentState;
use accord_core::ops::{is_permitted, terminal_ops};
use accord_core::record::Kind;
use accord_core::{
    Assignment, AttemptState, Error, Identity, JobKind, JobState, Op, Persona, Result, ids,
};
use accord_store::ReadTx;

use crate::Inner;
use crate::wtx::AgentCtx;

/// Resolves a bearer token (`None` = no `Authorization` header).
pub(crate) fn authenticate(inner: &Inner, bearer: Option<&str>) -> Result<Identity> {
    let token = bearer.map(str::trim).unwrap_or_default();
    if token.is_empty() {
        return Err(Error::unauthorized("missing bearer token"));
    }
    if !inner.user_token.is_empty()
        && (ids::token_matches(token, &ids::token_hash(&inner.user_token))
            || accord_core::client_token::accepts(&inner.data_dir, token))
    {
        return Ok(Identity::User);
    }
    let hash = ids::token_hash(token);
    inner.store.read(|tx| {
        let Some(at) = tx.attempt_by_token_hash(&hash)? else {
            return Err(Error::unauthorized("invalid or expired bearer token"));
        };
        if !ids::token_matches(token, &at.token_hash) {
            return Err(Error::unauthorized("invalid or expired bearer token"));
        }
        let ctx = validate_attempt(tx, &at.id)?;
        Ok(identity_of(&ctx))
    })
}

fn identity_of(ctx: &AgentCtx) -> Identity {
    Identity::Attempt {
        assignment_id: ctx.assignment.id.clone(),
        persona: ctx.assignment.persona,
        objective_id: ctx.assignment.objective_id.clone(),
        job_id: ctx.job.id.clone(),
        attempt_id: ctx.attempt.id.clone(),
    }
}

/// Loads an attempt and checks it may act: attempt running, job running,
/// assignment active.
fn validate_attempt(tx: &ReadTx<'_>, attempt_id: &str) -> Result<AgentCtx> {
    let gone = || Error::unauthorized("invalid or expired bearer token");
    let attempt = tx.get_attempt(attempt_id).map_err(|_| gone())?;
    if attempt.state != AttemptState::Running || attempt.token_hash.is_empty() {
        return Err(Error::unauthorized(format!(
            "attempt {} is {}",
            attempt.id, attempt.state
        )));
    }
    let job = tx.get_job(&attempt.job_id).map_err(|_| gone())?;
    if job.state != JobState::Running {
        return Err(Error::unauthorized(format!(
            "job {} is {}",
            job.id, job.state
        )));
    }
    let assignment = tx.get_assignment(&job.assignment_id).map_err(|_| gone())?;
    if assignment.state != AssignmentState::Active {
        return Err(Error::unauthorized(format!(
            "assignment {} is {}",
            assignment.id, assignment.state
        )));
    }
    Ok(AgentCtx {
        assignment,
        attempt,
        job,
    })
}

/// Re-validates an identity inside a transaction (the attempt may have ended
/// since it authenticated). `None` for the user.
pub(crate) fn resolve(tx: &ReadTx<'_>, who: &Identity) -> Result<Option<AgentCtx>> {
    match who {
        Identity::User => Ok(None),
        Identity::Attempt {
            assignment_id,
            objective_id,
            job_id,
            attempt_id,
            ..
        } => {
            let ctx = validate_attempt(tx, attempt_id)?;
            if &ctx.assignment.id != assignment_id
                || &ctx.assignment.objective_id != objective_id
                || &ctx.job.id != job_id
            {
                return Err(Error::unauthorized("identity does not match its attempt"));
            }
            Ok(Some(ctx))
        }
    }
}

/// The ops a caller may submit (and so the tools it sees). `kind` is the
/// job kind of an attempt identity; it is ignored for the user.
pub fn allowed_ops_for(persona: Persona, kind: Option<JobKind>) -> Vec<Op> {
    match persona {
        Persona::Coordinator => Op::ALL.to_vec(),
        Persona::User => Op::ALL
            .iter()
            .copied()
            .filter(|op| is_permitted(*op, Persona::User))
            .collect(),
        _ => {
            // A supply or consult job runs on the phase author's
            // assignment, whatever its persona.
            let Some(kind) = kind.filter(|k| {
                k.persona() == persona || matches!(k, JobKind::Supply | JobKind::Consult)
            }) else {
                return Vec::new();
            };
            let mut out = terminal_ops(kind).to_vec();
            match kind {
                // The selector only judges the difficulty; a supply job
                // only publishes its field.
                JobKind::Select | JobKind::Supply => return out,
                // The manager's own terminal reply plus the ability-gated
                // ops (narrowed by the plan in `allowed_ops_in_plan`). It
                // never gets findings, evidence, approvals as a checker,
                // criteria, exceptions, plan ops or repository writes.
                JobKind::Manage => {
                    out.extend(MANAGER_ABILITY_OPS.iter().map(|(op, _)| *op));
                    return out;
                }
                // A consulted agent answers; it may ask onward under its
                // own phase's rules and park like anyone else.
                JobKind::Consult => {
                    out.extend([Op::QuestionAsk, Op::ConsultRequest, Op::JobPark]);
                    return out;
                }
                _ => {}
            }
            if kind == JobKind::Verify {
                out.push(Op::EvidenceRecord);
            }
            out.push(Op::FindingOpen);
            out.push(Op::QuestionAsk);
            out.push(Op::InterfaceRequest);
            out.push(Op::ConsultRequest);
            out.push(Op::JobPark);
            out
        }
    }
}

pub use accord_core::worker_tools::MANAGER_ABILITY_OPS;

/// Whether the plan's manager has an ability that grants `op`.
pub fn manager_may(plan: Option<&accord_plan::ResolvedPlan>, op: Op) -> bool {
    let Some(m) = plan.map(|p| &p.manager) else {
        return false;
    };
    if op == Op::ManagerReply {
        return m.enabled;
    }
    MANAGER_ABILITY_OPS
        .iter()
        .find(|(o, _)| *o == op)
        .is_some_and(|(_, abilities)| abilities.iter().any(|a| m.can(a)))
}

/// [`allowed_ops_for`] narrowed by the objective's plan: a phase with
/// `questions: forbidden` takes `question.ask` away from its agents, one
/// with `max_interface_requests: 0` takes `interface.request`.
pub fn allowed_ops_in_plan(
    plan: Option<&accord_plan::ResolvedPlan>,
    persona: Persona,
    kind: JobKind,
    phase: Option<&str>,
) -> Vec<Op> {
    let mut out = allowed_ops_for(persona, Some(kind));
    if kind == JobKind::Manage {
        out.retain(|op| manager_may(plan, *op));
        return out;
    }
    if consult_targets(plan, kind, phase).is_empty() {
        out.retain(|op| *op != Op::ConsultRequest);
    }
    if questions_forbidden(plan, kind, phase) {
        out.retain(|op| *op != Op::QuestionAsk);
    }
    if interface_requests_off(plan, kind, phase) {
        out.retain(|op| *op != Op::InterfaceRequest);
    }
    out
}

/// Whether the plan turns interface requests off for agents of `kind`'s
/// phase (`max_interface_requests: 0`).
pub fn interface_requests_off(
    plan: Option<&accord_plan::ResolvedPlan>,
    kind: JobKind,
    phase: Option<&str>,
) -> bool {
    plan.and_then(|p| crate::plan::job_phase(p, kind, phase))
        .is_some_and(|ph| ph.max_interface_requests == 0)
}

/// Whether the plan forbids questions to agents of `kind`'s phase (`phase`:
/// the custom phase a job's input names, see [`crate::plan::job_phase`]).
///
/// A phase whose agents may reach the user only as an escalation step
/// (`talk_to: [{human: true, when: no_accord}]`) forbids them too.
pub fn questions_forbidden(
    plan: Option<&accord_plan::ResolvedPlan>,
    kind: JobKind,
    phase: Option<&str>,
) -> bool {
    plan.and_then(|p| crate::plan::job_phase(p, kind, phase))
        .is_some_and(|ph| {
            ph.human_access()
                .is_none_or(|h| h.when != accord_plan::TalkWhen::Anytime)
        })
}

/// The phases agents of `kind`'s phase may consult while they work
/// (`talk_to` targets with `when: anytime` that are present in the
/// objective's plan), with each target's bound.
pub fn consult_targets(
    plan: Option<&accord_plan::ResolvedPlan>,
    kind: JobKind,
    phase: Option<&str>,
) -> Vec<(String, Option<u32>)> {
    let Some(plan) = plan else {
        return Vec::new();
    };
    if matches!(kind, JobKind::Select | JobKind::Supply | JobKind::Manage) {
        return Vec::new();
    }
    let Some(ph) = crate::plan::job_phase(plan, kind, phase) else {
        return Vec::new();
    };
    ph.consult_targets()
        .filter_map(|t| match &t.target {
            accord_plan::TalkTarget::Phase(p) if p != &ph.id && plan.phase_by_id(p).is_some() => {
                Some((p.clone(), t.max))
            }
            _ => None,
        })
        .collect()
}

/// Ops an attempt of `kind` may submit as part of a report although they are
/// not tools of their own (see the module docs).
fn companion_ops(kind: JobKind) -> &'static [Op] {
    match kind {
        JobKind::Design => &[Op::SectionPut, Op::SectionRemove],
        _ => &[],
    }
}

/// The persona matrix plus, for attempts, the job-kind restriction.
pub(crate) fn check_op(persona: Persona, kind: Option<JobKind>, op: Op) -> Result<()> {
    if !is_permitted(op, persona) {
        return Err(Error::forbidden(format!(
            "persona {persona} may not perform {op}"
        )));
    }
    if let Some(kind) = kind
        && persona.is_agent()
        && !allowed_ops_for(persona, Some(kind)).contains(&op)
        && !companion_ops(kind).contains(&op)
    {
        return Err(Error::forbidden(format!(
            "a {kind} attempt may not perform {op}"
        )));
    }
    Ok(())
}

/// Agents may only touch their own objective.
pub(crate) fn own_objective(agent: Option<&AgentCtx>, objective_id: &str) -> Result<()> {
    match agent {
        Some(a) if a.assignment.objective_id != objective_id => {
            Err(Error::forbidden("an agent may only read its own objective"))
        }
        _ => Ok(()),
    }
}

/// Resolves the consumer and objective scope of an events read or ack: an
/// agent's consumer is its assignment ID and its scope its objective.
pub(crate) fn event_scope(
    agent: Option<&AgentCtx>,
    consumer: &str,
    objective_id: &str,
) -> Result<(String, String)> {
    if let Some(a) = agent {
        if !consumer.is_empty() && consumer != a.assignment.id {
            return Err(Error::forbidden(
                "an agent may only use the consumer named by its assignment ID",
            ));
        }
        if !objective_id.is_empty() && objective_id != a.assignment.objective_id {
            return Err(Error::forbidden("an agent may only read its own objective"));
        }
        return Ok((a.assignment.id.clone(), a.assignment.objective_id.clone()));
    }
    if consumer.is_empty() {
        return Err(Error::invalid("consumer is required"));
    }
    Ok((consumer.to_owned(), objective_id.to_owned()))
}

/// The newest active assignment of (`persona`, `subject`) on the board.
pub(crate) fn active_assignment<'b>(
    b: &'b Board,
    persona: Persona,
    subject: &str,
) -> Option<&'b Assignment> {
    b.assignments()
        .iter()
        .filter(|a| {
            a.persona == persona && a.subject_id == subject && a.state == AssignmentState::Active
        })
        .max_by(|x, y| {
            x.created_at
                .cmp(&y.created_at)
                .then_with(|| x.id.cmp(&y.id))
        })
}

/// Who judges what (`approval.submit`), by target kind:
///
/// * baseline — the challenger (on a provider other than the architect's
///   when the design check requires an independent provider, unless
///   `allow_same_provider`) or the user;
/// * plan — the architect or the user;
/// * task — the task's own reviewer assignment (on a provider other than the
///   implementer's when the implement check requires one) or the user;
/// * output — its custom phase's checker assignment (on a provider other
///   than the author's when the phase's check requires one) or the user;
/// * candidate — the user only.
pub(crate) fn check_approval(
    b: &Board,
    cfg: &Config,
    persona: Persona,
    asg: Option<&Assignment>,
    target_kind: Kind,
    target_id: &str,
) -> Result<()> {
    let separate = |author: &str, id: &str, checker: &Assignment| {
        crate::persona::historically_independent(b, author, id, checker)
    };
    let independent_in = |p: Option<&accord_plan::ResolvedPhase>| {
        !cfg.allow_same_provider
            && p.and_then(|p| p.check.as_ref())
                .is_none_or(|c| c.independent_provider)
    };
    let independent = |k: accord_plan::PhaseKind| independent_in(b.plan_phase(k));
    match target_kind {
        Kind::Baseline => {
            if persona != Persona::Challenger && persona != Persona::User {
                return Err(Error::forbidden(
                    "baseline verdicts are the challenger's (or yours)",
                ));
            }
            if persona == Persona::Challenger
                && independent(accord_plan::PhaseKind::Design)
                && let Some(asg) = asg
            {
                for a in b.approvals_for(target_id) {
                    if a.data.persona == Persona::Architect
                        && !a.data.provider.is_empty()
                        && !separate(&a.data.provider, &a.data.assignment_id, asg)
                    {
                        return Err(Error::forbidden(format!(
                            "the challenger must use a different provider than the architect ({})",
                            a.data.provider
                        )));
                    }
                }
            }
        }
        Kind::Plan => {
            if persona != Persona::Architect && persona != Persona::User {
                return Err(Error::forbidden(
                    "plan verdicts are the architect's (or yours)",
                ));
            }
            if persona == Persona::Architect
                && independent(accord_plan::PhaseKind::Breakdown)
                && let (Some(asg), Some(planner)) = (
                    asg,
                    active_assignment(b, Persona::Planner, &b.objective().id),
                )
                && !separate(&planner.provider, &planner.id, asg)
            {
                return Err(Error::forbidden(format!(
                    "the plan checker must use a different provider than the planner ({})",
                    planner.provider
                )));
            }
        }
        Kind::Task => {
            if persona == Persona::Reviewer {
                if asg.is_none_or(|a| a.subject_id != target_id) {
                    return Err(Error::forbidden(format!(
                        "only task {target_id}'s reviewer may judge it"
                    )));
                }
                let phase = b.task_by_id(target_id).and_then(|t| b.task_phase(t));
                if independent_in(phase)
                    && let (Some(asg), Some(imp)) =
                        (asg, active_assignment(b, Persona::Implementer, target_id))
                    && !separate(&imp.provider, &imp.id, asg)
                {
                    return Err(Error::forbidden(format!(
                        "the reviewer must use a different provider than the implementer ({})",
                        imp.provider
                    )));
                }
            } else if persona != Persona::User {
                return Err(Error::forbidden(
                    "task verdicts are the task reviewer's (or yours)",
                ));
            }
        }
        Kind::Output => {
            let Some(o) = b.output_by_id(target_id) else {
                return Err(Error::not_found(format!("output {target_id} not found")));
            };
            let phase = b.plan().and_then(|p| p.phase_by_id(&o.data.phase));
            if persona == Persona::Checker {
                let subject = output_subject(&b.objective().id, &o.data.phase);
                if asg.is_none_or(|a| a.subject_id != subject) {
                    return Err(Error::forbidden(format!(
                        "only phase {}'s checker may judge output {target_id}",
                        o.data.phase
                    )));
                }
                if independent_in(phase)
                    && let (Some(asg), Some(author)) =
                        (asg, active_assignment(b, Persona::Author, &subject))
                    && !separate(&author.provider, &author.id, asg)
                {
                    return Err(Error::forbidden(format!(
                        "the checker must use a different provider than the author ({})",
                        author.provider
                    )));
                }
            } else if persona != Persona::User {
                return Err(Error::forbidden(
                    "verdicts on a phase's document are its checker's (or yours)",
                ));
            }
        }
        Kind::Candidate => {
            if persona != Persona::User {
                return Err(Error::forbidden("candidate verdicts are yours"));
            }
        }
        other => {
            return Err(Error::invalid(format!(
                "records of kind {other} cannot be approved"
            )));
        }
    }
    Ok(())
}

/// Revalidate a checker queued under an earlier plan or service configuration
/// before launching it. Approval submission checks the same policy again.
pub fn check_checker_job(
    b: &Board,
    cfg: &Config,
    job: &accord_core::Job,
    asg: &Assignment,
) -> Result<()> {
    if crate::plan::is_checker(job.kind) {
        let target = b
            .record(&job.subject_id)
            .ok_or_else(|| Error::gate("checker job has no current target"))?;
        check_approval(b, cfg, asg.persona, Some(asg), target.kind, &target.id)?;
    }
    Ok(())
}

/// The assignment subject of a custom `document` phase's author and
/// checker: `<objective>:<phase id>`.
pub fn output_subject(objective_id: &str, phase_id: &str) -> String {
    format!("{objective_id}:{phase_id}")
}

/// Only a task's implementer assignment may submit or block it.
pub(crate) fn check_implementer(asg: Option<&Assignment>, task_id: &str) -> Result<()> {
    match asg {
        Some(a) if a.subject_id != task_id => Err(Error::forbidden(format!(
            "only task {task_id}'s implementer may act on it"
        ))),
        _ => Ok(()),
    }
}

/// A tester assignment is bound to one candidate.
pub(crate) fn check_tester(asg: Option<&Assignment>, candidate_id: &str) -> Result<()> {
    match asg {
        Some(a) if a.subject_id != candidate_id => Err(Error::forbidden(format!(
            "this tester assignment is for candidate {}, not {candidate_id}",
            a.subject_id
        ))),
        _ => Ok(()),
    }
}
