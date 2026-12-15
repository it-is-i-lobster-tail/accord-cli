//! Permissions per persona, job kind and identity.

mod common;

use accord_core::exec::AGENT_PERSONAS;
use accord_core::ops::{ApprovalSubmit, SectionPut, TaskSubmit, is_permitted};
use accord_core::record::{Brief, CheckLevel, Criterion, Ref, TaskState, Verdict};
use accord_core::service::{GetRecordRequest, SnapshotRequest, ViewName, ViewRequest};
use accord_core::{
    AssignmentState, Code, Identity, JobKind, JobState, Op, Persona, ReportRequest, ids,
};
use common::*;
use serde_json::json;

fn rep(h: &mut Harness, who: &Identity, obj: &str, changes: Vec<accord_core::Change>) -> Code {
    let req = ReportRequest {
        request_id: h.req_id(),
        objective_id: obj.into(),
        changes,
        ..Default::default()
    };
    match h.eng.report(who, req) {
        Ok(_) => panic!("report accepted"),
        Err(e) => e.code,
    }
}

#[test]
fn permission_matrix() {
    let mut h = Harness::new("permission_matrix");
    h.create(vec![]);
    let mut creds = vec![(Persona::User, Identity::User)];
    for p in AGENT_PERSONAS {
        let obj = h.obj.clone();
        creds.push((p, h.agent(p, &obj, "claude")));
    }
    let seq = h.max_seq();
    let mut n = 0;
    for &op in Op::ALL {
        for (per, who) in &creds {
            if is_permitted(op, *per) {
                continue;
            }
            let obj = if op == Op::ObjectiveCreate && *per == Persona::User {
                String::new()
            } else {
                h.obj.clone()
            };
            let crit = h.crit_ids()[0].clone();
            let req = ReportRequest {
                request_id: h.req_id(),
                objective_id: obj,
                changes: vec![ch_id(op, &crit, &json!({}))],
                ..Default::default()
            };
            match h.eng.report(who, req) {
                Err(e) if e.code == Code::Forbidden => {}
                other => panic!("{op} by {per}: want forbidden, got {other:?}"),
            }
            n += 1;
        }
    }
    assert!(n >= 50, "only {n} forbidden combinations exercised");
    assert_eq!(h.max_seq(), seq, "forbidden reports wrote events");
}

#[test]
fn authentication() {
    let mut h = Harness::new("authentication");
    h.create(vec![]);
    let j = h.queued()[0].clone();
    let good = h.claim(&j.id);
    let brief = || {
        vec![ch(
            Op::BriefPut,
            &Brief {
                data: None,
                summary: "s".into(),
                ..Default::default()
            },
        )]
    };
    for bad in [Some("wrong"), Some(""), Some("   "), None] {
        want_code(h.eng.authenticate(bad), Code::Unauthorized);
    }
    // A forged identity (not resolvable to a running attempt) is refused.
    let forged = Identity::Attempt {
        assignment_id: j.assignment_id.clone(),
        persona: Persona::Researcher,
        objective_id: h.obj.clone(),
        job_id: j.id.clone(),
        attempt_id: "att_nope".into(),
    };
    let obj = h.obj.clone();
    assert_eq!(rep(&mut h, &forged, &obj, brief()), Code::Unauthorized);
    want_code(
        h.eng.snapshot(
            &forged,
            SnapshotRequest {
                objective_id: obj.clone(),
                kinds: vec![],
            },
        ),
        Code::Unauthorized,
    );
    // Backups are user-only.
    want_code(h.eng.backup(&good.who, ""), Code::Forbidden);
    // Released assignments can no longer act.
    let aid = j.assignment_id.clone();
    h.eng
        .exec(|tx| {
            let mut a = tx.get_assignment(&aid)?;
            a.state = AssignmentState::Released;
            Ok(tx.update_assignment(&a)?)
        })
        .expect("release");
    assert_eq!(rep(&mut h, &good.who, &obj, brief()), Code::Unauthorized);
    want_code(h.eng.authenticate(Some(&good.token)), Code::Unauthorized);
}

#[test]
fn agent_on_another_objective() {
    let mut h = Harness::new("agent_on_another_objective");
    let obj1 = h.create(vec![]);
    let j = h.queued()[0].clone();
    let who = h.claim(&j.id).who;
    let obj2 = h.create(vec![]);
    let brief = vec![ch(
        Op::BriefPut,
        &Brief {
            data: None,
            summary: "s".into(),
            ..Default::default()
        },
    )];
    assert_eq!(rep(&mut h, &who, &obj2, brief), Code::Forbidden);
    want_code(
        h.eng.snapshot(
            &who,
            SnapshotRequest {
                objective_id: obj2.clone(),
                kinds: vec![],
            },
        ),
        Code::Forbidden,
    );
    want_code(
        h.eng.view(
            &who,
            ViewRequest {
                objective_id: obj2.clone(),
                view: ViewName::Overview,
            },
        ),
        Code::Forbidden,
    );
    want_code(
        h.eng.get_record(
            &who,
            GetRecordRequest {
                id: obj2.clone(),
                history: false,
            },
        ),
        Code::Forbidden,
    );
    want_code(h.eng.activity(&who, &obj2), Code::Forbidden);
    let objs = h.eng.list_objectives(&who).expect("list");
    assert_eq!(objs.len(), 1);
    assert_eq!(objs[0].id, obj1);
    assert_eq!(
        h.eng.list_objectives(&Identity::User).expect("list").len(),
        2
    );
    h.obj = obj1;
    let r = h.user(vec![ch_id_nil(
        Op::CriterionRemove,
        &format!("crit_{}", ids::hash16("x")),
    )]);
    want_code(r, Code::NotFound);
}

#[test]
fn finer_approval_rules() {
    let mut h = Harness::new("finer_approval_rules");
    h.create(vec![]);
    let ch1 = h.run_until(JobKind::Challenge);
    let base = ch1.subject_id.clone();
    let design = h
        .jobs_in(Some(JobState::Succeeded))
        .into_iter()
        .find(|j| j.kind == JobKind::Design)
        .expect("design job");
    let arch = h.asg(&design.assignment_id);
    let obj = h.obj.clone();
    // A challenger on the architect's provider is refused.
    let same = h.agent(Persona::Challenger, &obj, &arch.provider);
    let c = vec![approve_change(&h, &base, "")];
    assert_eq!(rep(&mut h, &same, &obj, c), Code::Forbidden);
    // The architect cannot approve the baseline through approval.submit
    // (its design attempt may not even submit approvals).
    let arch_who = h.agent_on(&arch.id, JobKind::Design);
    let c = vec![approve_change(&h, &base, "")];
    assert_eq!(rep(&mut h, &arch_who, &obj, c), Code::Forbidden);
    // ...nor through a plan-check attempt (wrong subject persona rule).
    let arch_pc = h.agent_on(&arch.id, JobKind::PlanCheck);
    let c = vec![approve_change(&h, &base, "")];
    assert_eq!(rep(&mut h, &arch_pc, &obj, c), Code::Forbidden);
    // A stale target rev is a conflict.
    let stale = ch(
        Op::ApprovalSubmit,
        &ApprovalSubmit {
            target: Ref {
                id: base.clone(),
                rev: 99,
            },
            candidate_commit: String::new(),
            verdict: Verdict::Approve,
            rationale: String::new(),
            conditions: vec![],
        },
    );
    let ch1_who = h.agent_on(&ch1.assignment_id, JobKind::Challenge);
    assert_eq!(rep(&mut h, &ch1_who, &obj, vec![stale]), Code::Conflict);
    // Architects may not edit sections after the design is approved.
    let rv = h.run_until(JobKind::Review);
    let arch_who = h.agent_on(&arch.id, JobKind::Design);
    let c = vec![ch(
        Op::SectionPut,
        &SectionPut {
            key: "x".into(),
            title: "x".into(),
            body: "x".into(),
        },
    )];
    assert_eq!(rep(&mut h, &arch_who, &obj, c), Code::Gate);
    let task = rv.subject_id.clone();
    let commit = h.task_data(&task).candidate_commit;
    // A reviewer assignment for a different subject is not this task's reviewer.
    let other = h.agent(Persona::Reviewer, "task_other", "codex");
    let c = vec![approve_change(&h, &task, &commit)];
    assert_eq!(rep(&mut h, &other, &obj, c), Code::Forbidden);
    // The real reviewer naming an older commit is refused.
    let rv_who = h.agent_on(&rv.assignment_id, JobKind::Review);
    let c = vec![approve_change(&h, &task, "c0000")];
    assert_eq!(rep(&mut h, &rv_who, &obj, c), Code::Gate);
    // Reviewer is on the other provider than the implementer.
    let imp = h
        .find_asg(Persona::Implementer, &task)
        .expect("implementer");
    assert_ne!(h.asg(&rv.assignment_id).provider, imp.provider);
    // Another task's implementer cannot submit this task.
    let other_impl = h.agent(Persona::Implementer, "task_other", "claude");
    let c = vec![ch_id(
        Op::TaskSubmit,
        &task,
        &TaskSubmit {
            candidate_commit: "zzz".into(),
            ..Default::default()
        },
    )];
    assert_eq!(rep(&mut h, &other_impl, &obj, c), Code::Forbidden);
    // Agents can never touch criteria.
    let crit = h.crit_ids()[0].clone();
    for c in [
        ch_id_nil(Op::CriterionRemove, &crit),
        ch_id(
            Op::CriterionUpdate,
            &crit,
            &Criterion {
                text: "weaker".into(),
                required: true,
                check: CheckLevel::Manual,
            },
        ),
        ch(
            Op::CriterionAdd,
            &Criterion {
                text: "new".into(),
                required: false,
                check: CheckLevel::default(),
            },
        ),
    ] {
        assert_eq!(rep(&mut h, &rv_who, &obj, vec![c]), Code::Forbidden);
    }
    let c0 = h.board().active_criteria()[0].clone();
    assert_eq!(c0.data.check, CheckLevel::System);
    assert_eq!(c0.rec.rev, 1);
    // The user may approve anything.
    let c = approve_change(&h, &task, &commit);
    h.must_user(vec![c]);
    assert_eq!(h.rec(&task).state, TaskState::Approved.as_str());
}
