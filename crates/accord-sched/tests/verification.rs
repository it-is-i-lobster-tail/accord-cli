//! Exercise the same setup change through the tester's real launch prompt.

mod common;

use accord_core::{
    Identity, JobKind, JobState, Kind, Op, ReportRequest, ids, record::ObjectiveState,
};
use common::*;
use serde_json::json;

#[tokio::test(flavor = "multi_thread")]
async fn tester_prompt_and_checkin_agree_after_setup_change_and_partial_retry() {
    let mut fx = Fx::new();
    fx.add_plan("withchecks", |yaml| {
        yaml.replace(
            "    kind: verify\n",
            "    kind: verify\n    questions: forbidden\n    handoff: [objective, criteria, evidence]\n",
        )
    });
    let obj = fx.create_plan("withchecks");
    fx.step_until("first verify", |fx| {
        !fx.jobs_of(&obj, JobKind::Verify).is_empty()
    })
    .await;
    let first = fx.jobs_of(&obj, JobKind::Verify).remove(0);
    let (_, token) = fx.crashed_claim(&first.id, INSTANCE, "");
    let who = fx.eng.authenticate(Some(&token)).unwrap();
    let mut old = verify_changes(&first, &[]);
    old.pop();
    for evidence in &mut old {
        evidence.data.as_mut().unwrap()["procedure"] = json!("retired procedure");
    }
    report(&fx.eng, &who, old).unwrap();

    fx.cfg
        .verification_envs
        .get_mut("default")
        .unwrap()
        .setup
        .push("true".into());
    let fx = fx.reopen();
    fx.eng
        .report(
            &Identity::User,
            ReportRequest {
                objective_id: obj.clone(),
                request_id: ids::new_request_id(),
                changes: vec![ch(
                    Op::ObjectiveUpdate,
                    &json!({"title":"Verify with updated setup"}),
                )],
                ..Default::default()
            },
        )
        .unwrap();
    let fresh = fx
        .jobs_of(&obj, JobKind::Verify)
        .into_iter()
        .find(|j| j.state == JobState::Queued)
        .unwrap();
    assert_ne!(first.id, fresh.id);
    let ids = &first.input.as_ref().unwrap()["criteria"];
    let checkin = |ctx: &Ctx| {
        ctx.eng
            .worker_checkin(&ctx.who().unwrap(), |_| &[Kind::Evidence])
            .unwrap()
    };
    fx.set_all(behave(move |ctx| async move {
        let live = checkin(&ctx);
        let todo = &live.job.input.as_ref().unwrap()["criteria"];
        assert_eq!(live.records.len() + todo.as_array().unwrap().len(), 2);
        assert_eq!(
            todo,
            &ctx.job.as_ref().unwrap().input.as_ref().unwrap()["criteria"]
        );
        if live.records.is_empty() {
            let first = verify_changes(&live.job, &[]).remove(0);
            ctx.report(vec![first]).await.unwrap();
            // End without verify.complete, forcing the scheduler to retry.
        } else {
            ctx.play().await.unwrap();
        }
        Ok(ctx.ok())
    }));
    fx.step_until("verification complete", |fx| {
        fx.obj_state(&obj) == ObjectiveState::Completed
    })
    .await;
    let calls = fx.calls_of(JobKind::Verify);
    assert_eq!(calls.len(), 2);
    let fresh_prompt = &calls[0].inv.prompt;
    assert!(fresh_prompt.contains(&accord_core::worker_tools::verification_guidance(false)));
    assert!(!fresh_prompt.contains("accord_ask_question"));
    assert!(!fresh_prompt.contains("Already verified"));
    assert!(!fresh_prompt.contains("Verification evidence on candidate"));
    assert!(fresh_prompt.contains("prints hello") && fresh_prompt.contains("has tests"));
    assert_eq!(
        &calls[0].job.as_ref().unwrap().input.as_ref().unwrap()["criteria"],
        ids
    );
    let retry = &calls[1].inv.prompt;
    assert!(retry.contains("Already verified"));
    assert!(retry.contains("Verification evidence on candidate"));
    assert!(retry.contains("run it") && !retry.contains("retired procedure"));
    assert!(retry.contains("has tests") && !retry.contains("prints hello"));
    assert_eq!(
        calls[1].job.as_ref().unwrap().input.as_ref().unwrap()["criteria"],
        json!([ids[1]])
    );
}
