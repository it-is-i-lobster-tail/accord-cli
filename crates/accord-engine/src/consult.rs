//! Consultations (docs/PLANS.md, "Who a phase may talk to").
//!
//! * `consult.request`: an agent asks the author agent of a phase its plan
//!   lets it consult (`talk_to` with `when: anytime`, per-target `max` per
//!   objective). The request is a [`Consultation`] record with a ticket; a
//!   `consult` job for the target phase's author answers it in that
//!   author's own assignment (its session), read-only. A consulted agent
//!   may consult onward under its own phase's rules; a chain never visits
//!   a phase twice, and past [`MAX_CONSULT_DEPTH`] the question goes to the
//!   user instead (the consultation is `redirected`).
//! * `consult.answer`: the consulted agent (or the manager, for a dispute
//!   put to it) answers. A dispute needs a ruling; the ruling is recorded
//!   as a decision and handed to both sides, who get exactly one more
//!   round. Nothing is approved by an answer or a ruling.
//! * Disputes: when a check runs out of rounds, the phase's effective
//!   `on_no_accord` chain runs ([`Wtx::dispute_step`]).

use accord_board::Board;
use accord_core::ops::{ConsultAnswer, ConsultRequest};
use accord_core::record::{Consultation, Decision};
use accord_core::record::{
    ConsultationState, DecisionState, Dispute, Kind, Question, QuestionState, TaskState, Verdict,
};
use accord_core::{Error, JobKind, Result};
use accord_plan::{ConsultTarget, MANAGER, MAX_CONSULT_DEPTH};

use crate::wtx::{COORDINATOR, Wtx};

/// The disputes of `what`/`subject` that were ruled on (each granted one
/// more round).
pub(crate) fn ruled(b: &Board, what: &str, subject: &str) -> i64 {
    let n = b
        .disputes(what, subject)
        .into_iter()
        .filter(|c| c.state == ConsultationState::Answered)
        .count();
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// The latest challenge of `target_id`, as text.
fn latest_challenge(b: &Board, target_id: &str) -> String {
    b.approvals_for(target_id)
        .into_iter()
        .rfind(|a| a.data.verdict == Verdict::Challenge)
        .map(|a| {
            let mut s = format!("{} ({}): {}", a.rec.id, a.data.persona, a.data.rationale);
            if !a.data.conditions.is_empty() {
                s.push_str(&format!("\nConditions: {}", a.data.conditions.join("; ")));
            }
            s
        })
        .unwrap_or_default()
}

impl Wtx<'_, '_> {
    /// `consult.request` from the reporting agent.
    pub(crate) fn consult_request(&mut self, p: &ConsultRequest, i: usize) -> Result<()> {
        let Some(a) = self.agent.clone() else {
            return Err(Error::forbidden("consult.request is an agent's op"));
        };
        let b = self.board()?;
        let Some(plan) = b.plan() else {
            return Err(Error::gate("the objective has no plan to consult under"));
        };
        let own = self
            .agent_phase(&b)
            .ok_or_else(|| Error::gate("your job belongs to no phase of the plan"))?;
        let target = p.phase.trim().to_owned();
        if target.is_empty() {
            return Err(Error::invalid(
                "phase: name the phase whose author you consult",
            ));
        }
        if p.question.trim().is_empty() {
            return Err(Error::invalid("question must not be empty"));
        }
        let phase_arg = crate::plan::job_phase_id(a.job.input.as_ref());
        let targets = crate::permission::consult_targets(Some(plan), a.job.kind, phase_arg);
        let Some((_, max)) = targets.iter().find(|(t, _)| *t == target) else {
            let allowed: Vec<&str> = targets.iter().map(|(t, _)| t.as_str()).collect();
            return Err(Error::forbidden(format!(
                "phase {} may not consult {target:?} (talk_to with when: anytime allows: {})",
                own.id,
                if allowed.is_empty() {
                    "none".to_owned()
                } else {
                    allowed.join(", ")
                }
            )));
        };
        // The chain so far: a consulted agent asks on behalf of its
        // consultation.
        let (mut chain, parent) = if a.job.kind == JobKind::Consult {
            let cid = consultation_of(&a.job);
            let parent = b
                .consultation_by_id(&cid)
                .ok_or_else(|| Error::gate(format!("consultation {cid:?} not found")))?;
            (parent.data.chain.clone(), cid)
        } else {
            (Vec::new(), String::new())
        };
        if !chain.contains(&own.id) {
            chain.push(own.id.clone());
        }
        if chain.contains(&target) {
            return Err(Error::invalid(format!(
                "phase {target} is already on this consultation's chain ({}); a chain cannot visit a phase twice",
                chain.join(" → ")
            )));
        }
        if let Some(m) = max {
            let used = b.consultations_of(&own.id, &target);
            if used >= usize::try_from(*m).unwrap_or(usize::MAX) {
                return Err(Error::invalid(format!(
                    "phase {} may consult {target} at most {m} time(s) per objective; the limit is reached",
                    own.id
                )));
            }
        }
        let ticket = crate::tickets::ticket(&a.job, p.ticket_blocks, &p.part, "")?;
        let actor = self.actor_string();
        let mut c = Consultation {
            asker: actor.clone(),
            asker_phase: own.id.clone(),
            target: target.clone(),
            question: p.question.trim().to_owned(),
            context: p.context.trim().to_owned(),
            ticket: Some(ticket.clone()),
            chain: chain.clone(),
            parent,
            ..Default::default()
        };
        let id = self.change_id(Kind::Consultation, i, 0);
        let mut state = ConsultationState::Open;
        if chain.len() > MAX_CONSULT_DEPTH {
            // Too deep: the user answers instead.
            let qid = self.change_id(Kind::Question, i, 1);
            let q = Question {
                title: format!("Consultation chain too deep: {}", c.question),
                context: format!(
                    "The agent of phase {} wanted to consult phase {target} along {} (deeper than {MAX_CONSULT_DEPTH}); please answer in its place.{}",
                    own.id,
                    chain.join(" → "),
                    if c.context.is_empty() {
                        String::new()
                    } else {
                        format!("\n\n{}", c.context)
                    }
                ),
                source: actor.clone(),
                ticket: Some(ticket),
                ..Default::default()
            };
            self.create(
                &qid,
                Kind::Question,
                "",
                QuestionState::Open.as_str(),
                &q,
                &actor,
            )?;
            c.redirected_to = qid;
            state = ConsultationState::Redirected;
        }
        self.create(&id, Kind::Consultation, "", state.as_str(), &c, &actor)?;
        Ok(())
    }

    /// `consult.answer` from a consulted agent or the manager.
    pub(crate) fn consult_answer(&mut self, p: &ConsultAnswer) -> Result<()> {
        let Some(a) = self.agent.clone() else {
            return Err(Error::forbidden("consult.answer is an agent's op"));
        };
        let b = self.board()?;
        let cid = if a.job.kind == JobKind::Consult {
            let own = consultation_of(&a.job);
            if !p.consultation.trim().is_empty() && p.consultation.trim() != own {
                return Err(Error::forbidden(format!(
                    "your job answers consultation {own}, not {}",
                    p.consultation.trim()
                )));
            }
            own
        } else {
            p.consultation.trim().to_owned()
        };
        let c = b
            .consultation_by_id(&cid)
            .ok_or_else(|| Error::not_found(format!("consultation {cid:?} not found")))?
            .clone();
        if c.state != ConsultationState::Open {
            return Err(Error::gate(format!(
                "consultation {cid} is {}, not open",
                c.state
            )));
        }
        if a.job.kind == JobKind::Manage && c.data.target != MANAGER {
            return Err(Error::forbidden(format!(
                "consultation {cid} is put to phase {}, not to the manager",
                c.data.target
            )));
        }
        if a.job.kind != JobKind::Manage && a.job.kind != JobKind::Consult {
            return Err(Error::forbidden(
                "only a consult job answers a consultation",
            ));
        }
        if p.answer.trim().is_empty() {
            return Err(Error::invalid("answer must not be empty"));
        }
        let actor = self.actor_string();
        let mut d = c.data.clone();
        d.answer = p.answer.trim().to_owned();
        d.data.clone_from(&p.data);
        d.answered_by.clone_from(&actor);
        if let Some(dp) = &c.data.dispute {
            let Some(r) = p.ruling else {
                return Err(Error::invalid(
                    "a dispute needs a ruling: side_with_author, side_with_checker or guidance",
                ));
            };
            d.ruling = Some(r);
            let dec = Decision {
                subject: "ruling".into(),
                source: actor.clone(),
                rationale: format!(
                    "{r} on the dispute in phase {} ({} on {}): {}",
                    dp.phase, dp.what, dp.subject, d.answer
                ),
                ..Default::default()
            };
            let did = self.derived_id(Kind::Decision.id_prefix());
            self.create(
                &did,
                Kind::Decision,
                "",
                DecisionState::Recorded.as_str(),
                &dec,
                &actor,
            )?;
            d.decision = did;
            // A task escalated by its review cycles returns to work for
            // the one more round the ruling grants.
            if dp.what == accord_core::record::Escalation::ReviewCycles.as_str()
                && let Some(t) = b.task_by_id(&dp.subject)
                && t.state == TaskState::Escalated
            {
                self.set_state(&t.rec.id, TaskState::Implementing.as_str(), COORDINATOR)?;
            }
        } else {
            d.ruling = None;
        }
        self.update(&cid, ConsultationState::Answered.as_str(), &d, &actor)?;
        Ok(())
    }

    /// Opens the dispute consultation of chain step `step` for `what`.
    pub(crate) fn open_dispute(
        &mut self,
        phase: &str,
        what: &str,
        subject: &str,
        step: usize,
        target: &ConsultTarget,
        positions: (String, String),
    ) -> Result<()> {
        let target = match target {
            ConsultTarget::Phase(p) => p.clone(),
            ConsultTarget::Manager => MANAGER.to_owned(),
        };
        let c = Consultation {
            asker: COORDINATOR.to_owned(),
            asker_phase: String::new(),
            target: target.clone(),
            question: format!(
                "The author and the checker of phase {phase} found no accord ({what} ran out). Rule on the dispute: side with the author, side with the checker, or give guidance to both."
            ),
            chain: vec![phase.to_owned()],
            dispute: Some(Dispute {
                phase: phase.to_owned(),
                what: what.to_owned(),
                subject: subject.to_owned(),
                step: i64::try_from(step).unwrap_or(i64::MAX),
                author_position: positions.0,
                checker_position: positions.1,
            }),
            ..Default::default()
        };
        let id = self.derived_id(Kind::Consultation.id_prefix());
        self.create(
            &id,
            Kind::Consultation,
            "",
            ConsultationState::Open.as_str(),
            &c,
            COORDINATOR,
        )?;
        Ok(())
    }
}

/// The consultation a consult job answers.
pub(crate) fn consultation_of(j: &accord_core::Job) -> String {
    j.input
        .as_ref()
        .and_then(|v| v.get("consultation"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned()
}

/// Both positions of a dispute: `(author, checker)`.
pub(crate) fn positions(b: &Board, what: &crate::workflow::steps::NoAccord) -> (String, String) {
    use crate::workflow::steps::NoAccord as N;
    match what {
        N::Design { .. } => match b.latest_baseline() {
            Some(bl) => (
                format!(
                    "Baseline {} (round {}): {}",
                    bl.rec.id, bl.data.round, bl.data.rationale
                ),
                latest_challenge(b, &bl.rec.id),
            ),
            None => (String::new(), String::new()),
        },
        N::Breakdown { .. } => match b.latest_plan() {
            Some(p) => (
                format!(
                    "Plan {} (round {}) with {} task(s)",
                    p.rec.id,
                    p.data.round,
                    p.data.tasks.len()
                ),
                latest_challenge(b, &p.rec.id),
            ),
            None => (String::new(), String::new()),
        },
        N::Review { task_id, .. } => match b.task_by_id(task_id) {
            Some(t) => (
                format!(
                    "Task {} ({}), candidate {}: {}",
                    t.rec.id, t.data.title, t.data.candidate_commit, t.data.summary
                ),
                latest_challenge(b, task_id),
            ),
            None => (String::new(), String::new()),
        },
        N::Output { phase, .. } => match b.output_for_phase(phase) {
            Some(o) => (
                format!(
                    "Document {} (round {}): {} — {}",
                    o.rec.id, o.data.round, o.data.title, o.data.summary
                ),
                latest_challenge(b, &o.rec.id),
            ),
            None => (String::new(), String::new()),
        },
        N::Correction { finding_id, .. } => {
            let Some(f) = b.finding_by_id(finding_id) else {
                return (String::new(), String::new());
            };
            let mut tester = format!("Finding {}: {}\n{}", f.rec.id, f.data.title, f.data.detail);
            for cid in &f.data.criteria {
                for e in b.evidence_for(cid) {
                    if e.data.result == accord_core::record::CheckResult::Fail {
                        tester.push_str(&format!(
                            "\nFailing evidence {} on {cid}: {} — {}",
                            e.rec.id, e.data.procedure, e.data.details
                        ));
                    }
                }
            }
            let implementer = b
                .tasks()
                .iter()
                .filter(|t| {
                    t.rec.id == f.data.corrective_task_id
                        || (!f.data.task_id.is_empty() && t.rec.id == f.data.task_id)
                })
                .map(|t| format!("Task {} ({}): {}", t.rec.id, t.data.title, t.data.summary))
                .collect::<Vec<_>>()
                .join("\n");
            (implementer, tester)
        }
    }
}
