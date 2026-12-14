//! The permission matrix equals Go's `api.Permitted` (plus `verify.complete`)
//! and every job kind's terminal ops are permitted to its persona.

use accord_core::exec::{JobKind, Persona};
use accord_core::ops::{Op, is_permitted, permitted, terminal_ops};

#[test]
fn matrix_equals_go_table() {
    use Persona::*;
    let agents = [
        Researcher,
        Architect,
        Challenger,
        Planner,
        Implementer,
        Reviewer,
        Integrator,
        Tester,
        Author,
        Checker,
    ];
    let mut all = vec![User];
    all.extend(agents);
    let mut consulted = agents.to_vec();
    consulted.push(Manager);
    // Copied from internal/api/api.go `Permitted`, in Go's order.
    let go: Vec<(&str, Vec<Persona>)> = vec![
        ("objective.create", vec![User]),
        ("objective.update", vec![User]),
        ("objective.pause", vec![User]),
        ("objective.resume", vec![User]),
        ("objective.cancel", vec![User]),
        ("criterion.add", vec![User]),
        ("criterion.update", vec![User]),
        ("criterion.remove", vec![User]),
        ("brief.put", vec![Researcher]),
        ("section.put", vec![Architect]),
        ("section.remove", vec![Architect]),
        ("baseline.propose", vec![Architect]),
        ("plan.propose", vec![Planner]),
        (
            "approval.submit",
            vec![Challenger, Architect, Reviewer, Checker, User],
        ),
        ("task.submit", vec![Implementer]),
        ("task.block", vec![Implementer]),
        ("candidate.record", vec![Integrator]),
        ("evidence.record", vec![Tester]),
        ("finding.open", all.clone()),
        ("finding.resolve", vec![User]),
        ("finding.dismiss", vec![User]),
        ("question.ask", agents.to_vec()),
        ("question.answer", vec![User]),
        ("exception.accept", vec![User]),
        ("exception.revoke", vec![User]),
        ("job.retry", vec![User]),
        // New in the Rust port.
        ("verify.complete", vec![Tester]),
        // Plans (docs/PLANS.md).
        ("plan.select", vec![Selector]),
        ("objective.set_plan", vec![User]),
        // Custom phase kinds (docs/PLANS.md).
        ("output.submit", vec![Author]),
        // Typed data and interface requests (docs/PLANS.md).
        ("interface.request", agents.to_vec()),
        ("field.supply", agents.to_vec()),
        // Communication (docs/PLANS.md "Who a phase may talk to", "Manager").
        ("job.park", agents.to_vec()),
        ("consult.request", agents.to_vec()),
        ("consult.answer", consulted.clone()),
        ("manager.ask", vec![User]),
        ("manager.reply", vec![Manager]),
        ("manager.answer", vec![Manager]),
        ("manager.guide", vec![Manager]),
        ("manager.note", vec![Manager]),
        ("manager.approve", vec![Manager]),
    ];
    assert_eq!(go.len(), Op::ALL.len());
    for (name, want) in go {
        let op: Op = name.parse().unwrap();
        assert_eq!(permitted(op), want.as_slice(), "{name}");
        for p in Persona::ALL {
            assert_eq!(
                is_permitted(op, *p),
                *p == Coordinator || want.contains(p),
                "{name} / {p}"
            );
        }
    }
}

#[test]
fn agents_never_touch_user_only_ops() {
    for op in [
        Op::CriterionAdd,
        Op::CriterionUpdate,
        Op::CriterionRemove,
        Op::FindingDismiss,
        Op::ExceptionAccept,
        Op::QuestionAnswer,
    ] {
        assert!(permitted(op).iter().all(|p| !p.is_agent()), "{op}");
    }
}

#[test]
fn terminal_ops_per_job_kind() {
    let want: [(JobKind, &[Op]); 9] = [
        (JobKind::Research, &[Op::BriefPut]),
        (JobKind::Design, &[Op::BaselinePropose]),
        (JobKind::Challenge, &[Op::ApprovalSubmit]),
        (JobKind::Plan, &[Op::PlanPropose]),
        (JobKind::PlanCheck, &[Op::ApprovalSubmit]),
        (JobKind::Implement, &[Op::TaskSubmit, Op::TaskBlock]),
        (JobKind::Review, &[Op::ApprovalSubmit]),
        (JobKind::Integrate, &[Op::CandidateRecord]),
        (JobKind::Verify, &[Op::VerifyComplete]),
    ];
    for (kind, ops) in want {
        assert_eq!(terminal_ops(kind), ops, "{kind}");
        assert_eq!(kind.terminal_ops(), ops);
        for op in ops {
            assert!(is_permitted(*op, kind.persona()), "{kind}: {op}");
        }
    }
}
