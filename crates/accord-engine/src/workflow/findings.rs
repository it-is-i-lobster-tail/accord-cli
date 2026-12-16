//! Automatic findings, routing and resolution.

use accord_board::{Board, CriterionStatus};
use accord_core::record::{
    BaselineState, BriefState, CandidateState, Escalation, Finding, FindingState, Kind,
    OutputState, Question, QuestionState, Route, Severity, Task, TaskState,
};
use accord_core::{EventType, Result};
use std::collections::HashSet;

use accord_plan::PhaseKind;

use super::steps::{MERGE_CONFLICT, NoAccord, Step};
use super::{answer_text, grants};
use crate::wtx::{COORDINATOR, Wtx};

/// The phase kind a finding of `route` affects (`None`: the user decides).
fn affected(route: Route) -> Option<PhaseKind> {
    match route {
        Route::Code => Some(PhaseKind::Implement),
        Route::Interface => Some(PhaseKind::Design),
        Route::Assumption => Some(PhaseKind::Research),
        Route::Product => None,
    }
}

/// Where a blocking finding goes: the earliest phase present at or after
/// the one it affects (`None`: to the user).
pub(crate) fn route_target(b: &Board, route: Route) -> Option<PhaseKind> {
    let kind = affected(route)?;
    let plan = b.plan()?;
    let found = plan
        .next_present_at_or_after(kind)
        .and_then(|p| p.kind.builtin())
        .filter(|k| *k <= PhaseKind::Implement);
    // Without an implement phase, code goes to the last custom phase that
    // produces changes (its corrective tasks run in that phase).
    if found.is_none() && kind == PhaseKind::Implement && plan.produces_code() {
        return Some(PhaseKind::Implement);
    }
    found
}

/// The custom `changes` phase corrective code tasks belong to: none when
/// the plan has an implement phase, else its last `changes` phase.
fn code_phase(b: &Board) -> String {
    let Some(plan) = b.plan() else {
        return String::new();
    };
    if plan.has(PhaseKind::Implement) {
        return String::new();
    }
    plan.last_code_phase()
        .filter(|p| p.is_changes())
        .map(|p| p.id.clone())
        .unwrap_or_default()
}

/// The custom phase of the objective's plan a finding is about, if any.
fn custom_target<'b>(b: &'b Board, f: &Finding) -> Option<&'b accord_plan::ResolvedPhase> {
    if f.phase.is_empty() {
        return None;
    }
    b.plan()?
        .phase_by_id(&f.phase)
        .filter(|p| p.kind.is_custom())
}

/// The commit a corrective task builds on: the commit of the candidate the
/// finding was found on, else the newest non-superseded candidate's,
/// else `""` (the executor then starts from the base branch head).
pub(crate) fn correction_base(b: &Board, candidate_id: &str) -> String {
    if let Some(c) = b.candidate_by_id(candidate_id)
        && !c.data.commit.is_empty()
    {
        return c.data.commit.clone();
    }
    b.candidates()
        .iter()
        .rev()
        .find(|c| c.state != CandidateState::Superseded && !c.data.commit.is_empty())
        .map(|c| c.data.commit.clone())
        .unwrap_or_default()
}

fn correction_round<'f>(f: &'f Finding, id: &'f str) -> &'f str {
    if f.candidate_id.is_empty() {
        id
    } else {
        &f.candidate_id
    }
}

fn coordinator_finding(
    title: String,
    detail: String,
    criteria: Vec<String>,
    candidate_id: String,
) -> Finding {
    Finding {
        title,
        detail,
        route: Route::Code,
        severity: Severity::Blocking,
        criteria,
        task_id: String::new(),
        phase: String::new(),
        candidate_id,
        source: COORDINATOR.to_owned(),
        corrective_task_id: String::new(),
        question_id: String::new(),
        resolution: String::new(),
    }
}

/// How a routed finding about custom phase `phase` is resolved, once it
/// is: the phase's document approved after the finding, or its corrective
/// task approved.
fn custom_resolution(
    b: &Board,
    f: &accord_board::Finding,
    phase: &accord_plan::ResolvedPhase,
) -> Option<String> {
    if phase.is_document() {
        let o = b.output_for_phase(&phase.id)?;
        if !b.output_approved(o) || o.rec.updated_at <= f.rec.updated_at {
            return None;
        }
        return Some(format!(
            "The document of phase {} ({}, round {}) was approved after this finding",
            phase.id, o.rec.id, o.data.round
        ));
    }
    let t = b.task_by_id(&f.data.corrective_task_id)?;
    if !b.task_approved(t) {
        return None;
    }
    Some(format!(
        "Corrective task {} of phase {} was approved",
        t.rec.id, phase.id
    ))
}

impl Wtx<'_, '_> {
    fn new_finding(&mut self, f: &Finding) -> Result<()> {
        let id = self.derived_id(Kind::Finding.id_prefix());
        self.create(
            &id,
            Kind::Finding,
            "",
            FindingState::Open.as_str(),
            f,
            COORDINATOR,
        )?;
        Ok(())
    }

    /// A build_failed candidate, or a failed required criterion with no
    /// blocking finding about it on that candidate, gets a coordinator
    /// blocking code finding so a failing check always routes.
    ///
    /// Failing evidence that is still `deferred` (its attempt has not
    /// delivered its terminal report) derives nothing yet; once it is
    /// processed, a blocking finding on the same candidate naming the
    /// criterion — whoever opened it, e.g. the tester itself — makes the
    /// coordinator's finding unnecessary (one failure, one finding).
    pub(crate) fn auto_findings(&mut self, b: &Board, deferred: &HashSet<String>) -> Result<bool> {
        if let Some(c) = b.candidates().last()
            && c.state == CandidateState::BuildFailed
            && !b.findings().iter().any(|f| f.data.candidate_id == c.rec.id)
        {
            let f = coordinator_finding(
                format!("Build failed for candidate {}", c.rec.id),
                format!(
                    "Integrated commit {} failed to build (command {:?}). {}",
                    c.data.commit, c.data.build_command, c.data.notes
                ),
                Vec::new(),
                c.rec.id.clone(),
            );
            self.new_finding(&f)?;
            return Ok(true);
        }
        let Some(cc) = b.current_candidate() else {
            return Ok(false);
        };
        for cs in b.acceptance() {
            if !cs.required || cs.status != CriterionStatus::Failed || cs.excepted {
                continue;
            }
            if cs
                .evidence_id
                .as_ref()
                .is_some_and(|id| deferred.contains(id))
            {
                continue;
            }
            let found = b.findings().iter().any(|f| {
                f.data.candidate_id == cc.rec.id
                    && f.data.severity == Severity::Blocking
                    && f.data.criteria.contains(&cs.criterion_id)
            });
            if found {
                continue;
            }
            let mut detail = cs.reason.clone();
            if let Some(e) = cs
                .evidence_id
                .as_deref()
                .and_then(|id| b.evidence_by_id(id))
                && !e.data.details.is_empty()
            {
                detail.push(' ');
                detail.push_str(&e.data.details);
            }
            let f = coordinator_finding(
                format!(
                    "Required criterion {} fails on candidate {}",
                    cs.criterion_id, cc.rec.id
                ),
                detail,
                vec![cs.criterion_id.clone()],
                cc.rec.id.clone(),
            );
            self.new_finding(&f)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Routes one open blocking finding not covered by an exception and not
    /// `deferred` (opened by an attempt that has not delivered its terminal
    /// report). Non-blocking findings stay open for the user.
    pub(crate) fn route_findings(&mut self, b: &Board, deferred: &HashSet<String>) -> Result<bool> {
        // Another finding may start work on this candidate while the user
        // reviews an exception. Leave the initiating finding up to them.
        let awaiting_decision: HashSet<_> = b
            .open_questions()
            .into_iter()
            .filter_map(|q| q.data.correction.as_ref()?.findings.first())
            .map(|r| r.id.as_str())
            .collect();
        for f in b.findings() {
            if f.state != FindingState::Open || f.data.severity != Severity::Blocking {
                continue;
            }
            if b.exception_covering(&f.rec.id).is_some() || deferred.contains(&f.rec.id) {
                continue;
            }
            if awaiting_decision.contains(f.rec.id.as_str()) {
                continue;
            }
            let mut d = f.data.clone();
            if let Some(phase) = custom_target(b, &d).cloned() {
                self.route_to_custom(b, f, &phase, &mut d)?;
                self.update(&f.rec.id, FindingState::Routed.as_str(), &d, COORDINATOR)?;
                return Ok(true);
            }
            let target = route_target(b, d.route);
            match target {
                Some(PhaseKind::Implement) => {
                    let mut rounds: Vec<&str> = b
                        .findings()
                        .iter()
                        .filter(|g| {
                            g.data.route == Route::Code
                                && !g.data.corrective_task_id.is_empty()
                                && !g.data.title.starts_with(MERGE_CONFLICT)
                        })
                        .map(|g| correction_round(&g.data, &g.rec.id))
                        .collect();
                    rounds.sort_unstable();
                    rounds.dedup();
                    let per = b.correction_limit();
                    let limit = per * (1 + grants(b, Escalation::CorrectionRounds, &self.obj_id))
                        + crate::consult::ruled(
                            b,
                            Escalation::CorrectionRounds.as_str(),
                            &self.obj_id,
                        );
                    let n = i64::try_from(rounds.len()).unwrap_or(i64::MAX);
                    if !rounds.contains(&correction_round(&d, &f.rec.id)) && n >= limit {
                        let phase = b
                            .plan_phase(PhaseKind::Verify)
                            .or_else(|| b.plan_phase(PhaseKind::Implement))
                            .or_else(|| b.plan().and_then(|p| p.last_code_phase()))
                            .cloned();
                        let Some(phase) = phase else {
                            continue;
                        };
                        let what = NoAccord::Correction {
                            finding_id: f.rec.id.clone(),
                            rounds: rounds.len(),
                            limit: per,
                        };
                        if self.no_accord(b, &phase, what)? == Step::Changed {
                            return Ok(true);
                        }
                        continue;
                    }
                    let mut crits = d.criteria.clone();
                    if crits.is_empty()
                        && !d.task_id.is_empty()
                        && let Some(t) = b.task_by_id(&d.task_id)
                    {
                        crits.extend(t.data.criteria.iter().cloned());
                    }
                    let desc = if d.candidate_id.is_empty() {
                        d.detail.clone()
                    } else {
                        format!(
                            "{}\n\n(Found on candidate {}; build on top of it.)",
                            d.detail, d.candidate_id
                        )
                    };
                    // The corrective worktree starts from the failing
                    // candidate's commit (which already integrates every
                    // other task).
                    let task = Task {
                        title: format!("Fix: {}", d.title),
                        description: desc,
                        criteria: crits,
                        deps: Vec::new(),
                        tests: "Add or fix a test that reproduces the finding, then make it pass."
                            .into(),
                        corrects_finding: f.rec.id.clone(),
                        base_commit: correction_base(b, &d.candidate_id),
                        phase: code_phase(b),
                        ..Default::default()
                    };
                    let mut key = format!("fix-{}", f.rec.id);
                    let mut n = 2;
                    while self
                        .tx
                        .get_record_by_key(&self.obj_id, Kind::Task, &key)
                        .is_ok()
                    {
                        key = format!("fix-{}-{n}", f.rec.id);
                        n += 1;
                    }
                    let id = self.derived_id(Kind::Task.id_prefix());
                    let tr = self.create(
                        &id,
                        Kind::Task,
                        &key,
                        TaskState::Pending.as_str(),
                        &task,
                        COORDINATOR,
                    )?;
                    d.corrective_task_id = tr.id;
                }
                Some(PhaseKind::Design) => self.supersede_design(b)?,
                Some(PhaseKind::Breakdown) => {
                    for p in b.plans() {
                        if p.state != accord_core::record::PlanState::Superseded {
                            self.set_state(
                                &p.rec.id,
                                accord_core::record::PlanState::Superseded.as_str(),
                                COORDINATOR,
                            )?;
                        }
                    }
                }
                Some(PhaseKind::Research) => {
                    if let Some(br) = b.brief()
                        && br.state == BriefState::Current
                    {
                        self.set_state(&br.rec.id, BriefState::Invalidated.as_str(), COORDINATOR)?;
                    }
                    if b.has_phase(PhaseKind::Design) {
                        self.supersede_design(b)?;
                    }
                }
                _ => {
                    let q = Question {
                        title: format!("Product decision needed: {}", d.title),
                        context: format!(
                            "{} (finding {}, raised by {})",
                            d.detail, f.rec.id, d.source
                        ),
                        recommendation: "Answer in text; your answer is kept on the record and passed to the agents.".into(),
                        escalation: Some(Escalation::ProductFinding),
                        subject_id: f.rec.id.clone(),
                        source: COORDINATOR.into(),
                        ..Default::default()
                    };
                    let id = self.derived_id(Kind::Question.id_prefix());
                    let qr = self.create(
                        &id,
                        Kind::Question,
                        "",
                        QuestionState::Open.as_str(),
                        &q,
                        COORDINATOR,
                    )?;
                    let p = crate::payload! {
                        "escalation": Escalation::ProductFinding,
                        "subject_id": f.rec.id,
                    };
                    self.event(EventType::Escalated, &qr.id, qr.rev, COORDINATOR, Some(p))?;
                    d.question_id = qr.id;
                }
            }
            self.update(&f.rec.id, FindingState::Routed.as_str(), &d, COORDINATOR)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Routes a blocking finding about custom phase `phase`: its document
    /// goes back to the author (a new revision follows), or a corrective
    /// task of the `changes` phase is opened, built on the phase's latest
    /// commit.
    fn route_to_custom(
        &mut self,
        b: &Board,
        f: &accord_board::Finding,
        phase: &accord_plan::ResolvedPhase,
        d: &mut Finding,
    ) -> Result<()> {
        if phase.is_document() {
            if let Some(o) = b.output_for_phase(&phase.id)
                && o.state != OutputState::Reopened
            {
                self.set_state(&o.rec.id, OutputState::Reopened.as_str(), COORDINATOR)?;
            }
            return Ok(());
        }
        let base = b
            .phase_tasks(&phase.id)
            .iter()
            .rev()
            .find(|t| !t.data.candidate_commit.is_empty())
            .map(|t| t.data.candidate_commit.clone())
            .unwrap_or_else(|| correction_base(b, &d.candidate_id));
        let task = Task {
            title: format!("Fix: {}", d.title),
            description: d.detail.clone(),
            criteria: d.criteria.clone(),
            tests: String::new(),
            corrects_finding: f.rec.id.clone(),
            base_commit: base,
            phase: phase.id.clone(),
            ..Default::default()
        };
        let mut key = format!("fix-{}", f.rec.id);
        let mut n = 2;
        while self
            .tx
            .get_record_by_key(&self.obj_id, Kind::Task, &key)
            .is_ok()
        {
            key = format!("fix-{}-{n}", f.rec.id);
            n += 1;
        }
        let id = self.derived_id(Kind::Task.id_prefix());
        let tr = self.create(
            &id,
            Kind::Task,
            &key,
            TaskState::Pending.as_str(),
            &task,
            COORDINATOR,
        )?;
        d.corrective_task_id = tr.id;
        Ok(())
    }

    /// Supersedes every baseline that is not already superseded (the
    /// design is reopened).
    pub(crate) fn supersede_design(&mut self, b: &Board) -> Result<()> {
        for bl in b.baselines() {
            if bl.state != BaselineState::Superseded {
                self.set_state(&bl.rec.id, BaselineState::Superseded.as_str(), COORDINATOR)?;
            }
        }
        Ok(())
    }

    /// Resolves routed findings whose corrective work is done (judged on
    /// evidence that is not `deferred`).
    pub(crate) fn resolve_findings(
        &mut self,
        b: &Board,
        deferred: &HashSet<String>,
    ) -> Result<bool> {
        for f in b.findings() {
            if f.state != FindingState::Routed {
                continue;
            }
            let mut d = f.data.clone();
            if let Some(phase) = custom_target(b, &d) {
                let Some(res) = custom_resolution(b, f, phase) else {
                    continue;
                };
                d.resolution = res;
                self.update(&f.rec.id, FindingState::Resolved.as_str(), &d, COORDINATOR)?;
                return Ok(true);
            }
            let target = if d.route == Route::Code && !d.corrective_task_id.is_empty() {
                Some(PhaseKind::Implement)
            } else if !d.question_id.is_empty() {
                None
            } else {
                route_target(b, d.route)
            };
            let res = match target {
                Some(PhaseKind::Implement) => {
                    let Some(ct) = b.task_by_id(&d.corrective_task_id) else {
                        continue;
                    };
                    if !b.task_approved(ct) {
                        continue;
                    }
                    let Some(cc) = b.current_candidate() else {
                        continue;
                    };
                    if cc.rec.id == d.candidate_id
                        || !cc.data.tasks.iter().any(|tc| tc.task_id == ct.rec.id)
                    {
                        continue;
                    }
                    let pass = d.criteria.iter().all(|cid| {
                        b.criterion_acceptance(cid).is_none_or(|cs| {
                            cs.status == CriterionStatus::Satisfied
                                && !cs
                                    .evidence_id
                                    .as_ref()
                                    .is_some_and(|id| deferred.contains(id))
                        })
                    });
                    if !pass {
                        continue;
                    }
                    let mut res = format!(
                        "Corrective task {} approved; candidate {} includes it",
                        ct.rec.id, cc.rec.id
                    );
                    if !d.criteria.is_empty() {
                        res.push_str(" and passes ");
                        res.push_str(&d.criteria.join(", "));
                    }
                    res
                }
                Some(PhaseKind::Design) => {
                    let Some(ab) = b.approved_baseline() else {
                        continue;
                    };
                    if ab.rec.created_at <= f.rec.created_at {
                        continue;
                    }
                    format!(
                        "Design baseline {} (round {}) was approved after this finding",
                        ab.rec.id, ab.data.round
                    )
                }
                Some(PhaseKind::Breakdown) => {
                    let Some(ap) = b.approved_plan() else {
                        continue;
                    };
                    if ap.rec.created_at <= f.rec.created_at {
                        continue;
                    }
                    format!(
                        "Work plan {} (round {}) was approved after this finding",
                        ap.rec.id, ap.data.round
                    )
                }
                Some(PhaseKind::Research) => {
                    let Some(br) = b.brief() else {
                        continue;
                    };
                    if br.state != BriefState::Current || br.rec.updated_at <= f.rec.updated_at {
                        continue;
                    }
                    format!(
                        "The brief was renewed after this finding (rev {})",
                        br.rec.rev
                    )
                }
                Some(_) => continue,
                None => {
                    let Some(q) = b.question_by_id(&d.question_id) else {
                        continue;
                    };
                    if q.state != QuestionState::Answered {
                        continue;
                    }
                    format!("answered by user ({}): {}", q.rec.id, answer_text(&q.data))
                }
            };
            d.resolution = res;
            self.update(&f.rec.id, FindingState::Resolved.as_str(), &d, COORDINATOR)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// A closed finding's corrective task that is not yet approved becomes
    /// moot and is cancelled; an open product question is withdrawn.
    pub(crate) fn retire_finding_work(
        &mut self,
        corrective_task_id: &str,
        question_id: &str,
    ) -> Result<()> {
        if !corrective_task_id.is_empty()
            && let Ok(t) = self.tx.get_record(corrective_task_id)
            && t.state != TaskState::Approved.as_str()
            && t.state != TaskState::Cancelled.as_str()
        {
            self.set_state(&t.id, TaskState::Cancelled.as_str(), COORDINATOR)?;
        }
        if !question_id.is_empty()
            && let Ok(q) = self.tx.get_record(question_id)
            && q.state == QuestionState::Open.as_str()
        {
            self.set_state(&q.id, QuestionState::Withdrawn.as_str(), COORDINATOR)?;
        }
        Ok(())
    }
}
