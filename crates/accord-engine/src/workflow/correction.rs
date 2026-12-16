//! Scope a correction exception when the question is raised, never by
//! enumerating the outstanding work when the user finally replies.

use accord_board::{Board, CriterionStatus};
use accord_core::record::{
    CandidateState, CorrectionScope, Exception, ExceptionState, FindingState, Question, Ref, Route,
};
use accord_core::{Kind, Result};

use super::steps::OPT_ACCEPT_LATEST;
use crate::wtx::Wtx;

fn candidate(b: &Board) -> Option<Ref> {
    b.candidates()
        .iter()
        .rev()
        .find(|c| c.state != CandidateState::Superseded)
        .map(|c| c.rec.to_ref())
}

pub(super) fn describe_exception(b: &Board, q: &mut Question, finding_id: &str) {
    // The initiating finding comes directly from route_findings.
    let finding = b
        .finding_by_id(finding_id)
        .expect("open correction finding");
    let criteria: Vec<_> = b
        .acceptance()
        .into_iter()
        .filter(|c| {
            c.required
                && !c.excepted
                && c.status == CriterionStatus::Failed
                && finding.data.criteria.contains(&c.criterion_id)
        })
        .map(|c| Ref::new(c.criterion_id, c.rev))
        .collect();
    let mut findings = vec![finding.rec.to_ref()];
    // A persistent failure leaves a routed blocker per previous candidate.
    // Include only completed correction attempts for these same failures.
    for prior in b.blocking_findings() {
        if prior.state == FindingState::Routed
            && prior.data.route == Route::Code
            && !prior.data.criteria.is_empty()
            && prior
                .data
                .criteria
                .iter()
                .all(|id| criteria.iter().any(|c| &c.id == id))
            && b.exception_covering(&prior.rec.id).is_none()
            && b.task_by_id(&prior.data.corrective_task_id)
                .is_some_and(|t| b.task_approved(t))
        {
            findings.push(prior.rec.to_ref());
        }
    }
    let scope = CorrectionScope {
        candidate: candidate(b),
        criteria,
        findings,
    };
    let label = |r: &Ref| format!("{}@{}", r.id, r.rev);
    let list = |refs: &[Ref]| {
        if refs.is_empty() {
            "none".to_owned()
        } else {
            refs.iter().map(label).collect::<Vec<_>>().join(", ")
        }
    };
    let description = format!(
        "Accept an exception for candidate {}, covering only criteria {} and findings {}.",
        scope
            .candidate
            .as_ref()
            .map_or_else(|| "none".to_owned(), label),
        list(&scope.criteria),
        list(&scope.findings)
    );
    q.context.push_str(&format!("\n\n{description}"));
    if let Some(option) = q.options.iter_mut().find(|o| o.key == OPT_ACCEPT_LATEST) {
        option.label = "Accept this exception".into();
        option.consequences = description;
    }
    q.correction = Some(scope);
}

pub(super) fn current(b: &Board, q: &Question) -> bool {
    q.correction.as_ref().is_some_and(|scope| {
        scope.candidate == candidate(b)
            && !scope.findings.is_empty()
            && scope
                .criteria
                .iter()
                .chain(&scope.findings)
                .all(|r| b.record(&r.id).is_some_and(|record| record.rev == r.rev))
    })
}

impl Wtx<'_, '_> {
    pub(super) fn accept_correction(
        &mut self,
        b: &Board,
        scope: &CorrectionScope,
        note: &str,
    ) -> Result<()> {
        let uncovered = |refs: &[Ref]| {
            refs.iter()
                .filter(|r| b.exception_covering(&r.id).is_none())
                .map(|r| r.id.clone())
                .collect::<Vec<_>>()
        };
        let ex = Exception {
            criteria: uncovered(&scope.criteria),
            findings: uncovered(&scope.findings),
            rationale: format!("accepted by the user after the correction rounds ran out{note}"),
        };
        if !ex.criteria.is_empty() || !ex.findings.is_empty() {
            let id = self.derived_id(Kind::Exception.id_prefix());
            self.create(
                &id,
                Kind::Exception,
                "",
                ExceptionState::Accepted.as_str(),
                &ex,
                "user",
            )?;
        }
        Ok(())
    }
}
