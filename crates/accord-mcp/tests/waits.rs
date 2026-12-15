//! Long polls share a small pool, re-read durable state and stop on disconnect.
mod common;
mod engine_env;

use std::{sync::Arc, time::Duration};

use accord_core::{Identity, JobKind, SystemClock, client_token};
use accord_mcp::{ToolBackend, codes};
use accord_store::{Store, StoreError};
use engine_env::{Env, USER_TOKEN};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

const ASK: &str = "accord_ask_manager";
const EVENTS: &str = "accord_events";
const SHORT: Duration = Duration::from_secs(2);

async fn pending(env: &Env, obj: &str) -> Value {
    env.backend
        .call(
            &Identity::User,
            ASK,
            json!({"objective_id":obj, "question":"How far?", "wait_seconds":0}),
        )
        .await
        .unwrap()["ticket"]
        .clone()
}

fn events(env: &Env, obj: &str, seconds: i64) -> Value {
    let after = env.eng.query(|tx| Ok(tx.max_seq()?)).unwrap();
    json!({"consumer":"wait", "objective_id":obj, "after":after, "wait_seconds":seconds})
}

#[test]
fn multiple_waits_leave_one_blocking_thread_available_for_reads_and_replies() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let result = runtime.block_on(async {
        let env = Env::new().await;
        let user = env.user().await;
        let obj = env.start(&user).await;
        let ticket = pending(&env, &obj).await;
        let manager = env
            .queued(&obj)
            .into_iter()
            .find(|j| j.kind == JobKind::Manage)
            .unwrap();
        let worker = env.client(&env.claim(&manager.id).token).await;
        let mut waits = vec![];
        for _ in 0..3 {
            for (name, args) in [
                (ASK, json!({"ticket":ticket,"wait_seconds":15})),
                (EVENTS, events(&env, &obj, 15)),
            ] {
                let backend = env.backend.clone();
                waits.push(tokio::spawn(async move {
                    let page = backend.call(&Identity::User, name, args).await.unwrap();
                    if name == ASK {
                        assert_eq!(page["answer"], "Started");
                    } else {
                        assert!(!page["events"].as_array().unwrap().is_empty());
                    }
                }));
            }
        }
        sleep(Duration::from_millis(75)).await;
        timeout(SHORT, async {
            Env::call(&user, "accord_status", json!({})).await;
            assert!(waits.iter().all(|wait| !wait.is_finished()));
            Env::call(
                &worker,
                "accord_manager_reply",
                json!({"answer":"Started","based_on":[obj]}),
            )
            .await;
            for wait in waits {
                wait.await.unwrap();
            }
        })
        .await
    });
    // A regression must report the timeout even if a blocking thread is stuck.
    runtime.shutdown_timeout(Duration::from_millis(100));
    result.expect("idle waits exhausted the blocking pool");
}

#[test]
fn queue_time_counts_toward_both_wait_deadlines() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let result = runtime.block_on(async {
        let env = Env::new().await;
        let obj = env.start(&env.user().await).await;
        let ticket = pending(&env, &obj).await;
        let (release, gate) = std::sync::mpsc::channel();
        // Occupy the pool past each one-second deadline. A queued read
        // should return its result without starting another one-second wait.
        let busy = tokio::task::spawn_blocking(move || gate.recv_timeout(SHORT).unwrap());
        timeout(Duration::from_millis(1800), async {
            let (manager, stream, ()) = tokio::join!(
                env.backend.call(
                    &Identity::User,
                    ASK,
                    json!({"ticket":ticket, "wait_seconds":1})
                ),
                env.backend
                    .call(&Identity::User, EVENTS, events(&env, &obj, 1)),
                async {
                    sleep(Duration::from_millis(1100)).await;
                    release.send(()).unwrap();
                    busy.await.unwrap();
                },
            );
            assert_eq!(manager.unwrap()["status"], "pending");
            assert_eq!(stream.unwrap()["events"], json!([]));
        })
        .await
    });
    runtime.shutdown_timeout(Duration::from_millis(100));
    result.expect("the poll deadline omitted time in the queue");
}

#[tokio::test]
async fn idle_waits_recheck_state_and_permissions_on_timeout_without_notices() {
    let env = Env::new().await;
    let obj = env.start(&env.user().await).await;
    let ticket = pending(&env, &obj).await;
    let ask = json!({"ticket":ticket, "wait_seconds":1});
    let page = events(&env, &obj, 1);
    let token = client_token::issue(env.dir.path(), "client").unwrap();
    let client = env.eng.authenticate(Some(&token)).unwrap();
    let store = Store::open(env.dir.path(), Arc::new(SystemClock)).unwrap();
    let manager = async {
        let start = tokio::time::Instant::now();
        let result = env.backend.call(&Identity::User, ASK, ask.clone()).await;
        assert!(
            start.elapsed() >= Duration::from_millis(900),
            "idle ticket was polled"
        );
        result
    };
    let missed_notice = async {
        sleep(Duration::from_millis(100)).await;
        client_token::revoke(env.dir.path(), "client").unwrap();
        // Write directly, bypassing the engine's broadcast.
        store
            .write::<_, StoreError, _>(|tx| {
                let id = ticket.as_str().unwrap();
                let mut data = tx.get_record(id)?.data;
                data["answer"] = json!("Missed notice");
                tx.update_record(id, None, "answered", Some(&data), "test", "answer")?;
                Ok(())
            })
            .unwrap();
    };
    let (manager, stream, revoked_manager, revoked_stream, ()) = timeout(SHORT, async {
        tokio::join!(
            manager,
            env.backend.call(&Identity::User, EVENTS, page.clone()),
            env.backend.call(&client, ASK, ask.clone()),
            env.backend.call(&client, EVENTS, page),
            missed_notice,
        )
    })
    .await
    .unwrap();
    assert_eq!(manager.unwrap()["answer"], "Missed notice");
    assert!(!stream.unwrap()["events"].as_array().unwrap().is_empty());
    assert_eq!(revoked_manager.unwrap_err().code, codes::UNAUTHORIZED);
    assert_eq!(revoked_stream.unwrap_err().code, codes::UNAUTHORIZED);
}

#[tokio::test]
async fn disconnect_stops_waits_without_repeating_the_manager_question() {
    let env = Env::new().await;
    let obj = env.start(&env.user().await).await;
    let mut created = env.eng.subscribe();
    for name in [ASK, EVENTS] {
        let args = if name == ASK {
            json!({"question":"How far?", "objective_id":obj, "wait_seconds":30, "request_id":"ask-once"})
        } else {
            events(&env, &obj, 30)
        };
        let url = env.url.clone();
        let body = json!({"jsonrpc":"2.0", "id":11, "method":"tools/call",
            "params":{"name":name,"arguments":args}})
        .to_string();
        let baseline = Arc::strong_count(&env.backend);
        let request =
            tokio::spawn(async move { common::post(&url, &body, Some(USER_TOKEN), &[]).await });
        if name == ASK {
            timeout(SHORT, created.recv()).await.unwrap().unwrap();
        }
        sleep(Duration::from_millis(75)).await;
        assert!(!request.is_finished());
        assert!(Arc::strong_count(&env.backend) > baseline);
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        timeout(SHORT, async {
            while Arc::strong_count(&env.backend) > baseline {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the backend task survived disconnect");
    }
    assert_eq!(env.eng.board(&obj).unwrap().manager_requests().len(), 1);
}

#[tokio::test]
async fn cancelling_a_submitted_manager_write_keeps_its_receipt() {
    let env = Env::new().await;
    let obj = env.start(&env.user().await).await;
    let engine = env.eng.clone();
    let (entered, locked) = tokio::sync::oneshot::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let writer = tokio::task::spawn_blocking(move || {
        engine
            .exec(|_| {
                entered.send(()).unwrap();
                gate.recv_timeout(SHORT).unwrap();
                Ok(())
            })
            .unwrap();
    });
    locked.await.unwrap();
    let mut args = json!({"objective_id":obj, "question":"How far?", "request_id":"ask-once", "wait_seconds":15});
    let mut submitted = env.backend.call(&Identity::User, ASK, args.clone());
    let mut created = env.eng.subscribe();
    assert!(
        timeout(Duration::from_millis(50), &mut submitted)
            .await
            .is_err()
    );
    drop(submitted);
    release.send(()).unwrap();
    writer.await.unwrap();
    timeout(SHORT, created.recv()).await.unwrap().unwrap();
    args["wait_seconds"] = json!(0);
    let retry = env.backend.call(&Identity::User, ASK, args).await.unwrap();
    let board = env.eng.board(&obj).unwrap();
    assert_eq!(board.manager_requests().len(), 1);
    assert_eq!(retry["ticket"], board.manager_requests()[0].rec.id);
    assert_eq!(retry["request_id"], "ask-once");
}
