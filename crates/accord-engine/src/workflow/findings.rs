//! Automatic findings, routing and resolution (port of `derive.go`).

use accord_board::{Board, CriterionStatus};
use accord_core::record::{
    BaselineState, BriefState, CandidateState, Escalation, Finding, FindingState, Kind, Question,
    QuestionState, Route, Severity, Task, TaskState,
};
use accord_core::{EventType, Result};
use std::collections::HashSet;

use super::{answer_text, bound_options, grants};
use crate::wtx::{COORDINATOR, Wtx};

/// The commit a corrective task builds on: the commit of the candidate the
/// finding was found on, else the newest built / build_failed candidate's,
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
        .find(|c| {
            matches!(c.state, CandidateState::Built | CandidateState::BuildFailed)
                && !c.data.commit.is_empty()
        })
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
        candidate_id,
        source: COORDINATOR.to_owned(),
        corrective_task_id: String::new(),
        question_id: String::new(),
        resolution: String::new(),
    }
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
        let cfg = self.config()?;
        for f in b.findings() {
            if f.state != FindingState::Open || f.data.severity != Severity::Blocking {
                continue;
            }
            if b.exception_covering(&f.rec.id).is_some() || deferred.contains(&f.rec.id) {
                continue;
            }
            let mut d = f.data.clone();
            match d.route {
                Route::Code => {
                    let mut rounds: Vec<&str> = b
                        .findings()
                        .iter()
                        .filter(|g| {
                            g.data.route == Route::Code && !g.data.corrective_task_id.is_empty()
                        })
                        .map(|g| correction_round(&g.data, &g.rec.id))
                        .collect();
                    rounds.sort_unstable();
                    rounds.dedup();
                    let limit = cfg.limits.max_correction_rounds
                        * (1 + grants(b, Escalation::CorrectionRounds, &self.obj_id));
                    let n = i64::try_from(rounds.len()).unwrap_or(i64::MAX);
                    if !rounds.contains(&correction_round(&d, &f.rec.id)) && n >= limit {
                        let q = Question {
                            title: "Correction rounds exhausted".into(),
                            context: format!(
                                "Verification has sent work back for correction {} times; finding {} ({:?}) needs another round.",
                                rounds.len(),
                                f.rec.id,
                                d.title
                            ),
                            options: bound_options("correction rounds", cfg.limits.max_correction_rounds),
                            recommendation: "Look at the failing criteria in the acceptance view; continue if the failures look fixable, or accept an exception.".into(),
                            escalation: Some(Escalation::CorrectionRounds),
                            subject_id: self.obj_id.clone(),
                            ..Default::default()
                        };
                        if self.escalate(b, q)? {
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
                Route::Interface => self.supersede_design(b)?,
                Route::Assumption => {
                    if let Some(br) = b.brief()
                        && br.state == BriefState::Current
                    {
                        self.set_state(&br.rec.id, BriefState::Invalidated.as_str(), COORDINATOR)?;
                    }
                    self.supersede_design(b)?;
                }
                Route::Product => {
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
            let res = match d.route {
                Route::Code => {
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
                Route::Interface | Route::Assumption => {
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
                Route::Product => {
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
