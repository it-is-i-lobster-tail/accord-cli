//! The check-in protocol: reports, replays, revisions and receipts.

mod common;

use std::collections::HashMap;

use accord_core::record::{CheckLevel, Criterion, Kind, ObjectiveState, Phase};
use accord_core::service::{
    AckRequest, EventsRequest, GetRecordRequest, SnapshotRequest, ViewName, ViewRequest,
};
use accord_core::{Change, Code, EventType, Identity, JobKind, JobState, Op, ReportRequest, ids};
use common::*;
use serde_json::json;

fn snapshot(h: &Harness, kinds: Vec<Kind>) -> accord_core::service::Snapshot {
    h.eng
        .snapshot(
            &Identity::User,
            SnapshotRequest {
                objective_id: h.obj.clone(),
                kinds,
            },
        )
        .expect("snapshot")
}

fn events(h: &Harness, req: EventsRequest) -> accord_core::service::EventsPage {
    h.eng.events(&Identity::User, req).expect("events")
}

fn ereq(consumer: &str, obj: &str) -> EventsRequest {
    EventsRequest {
        consumer: consumer.into(),
        objective_id: obj.into(),
        ..Default::default()
    }
}

fn ack(h: &Harness, consumer: &str, seq: i64) -> i64 {
    h.eng
        .ack(
            &Identity::User,
            AckRequest {
                consumer: consumer.into(),
                objective_id: h.obj.clone(),
                seq,
            },
        )
        .expect("ack")
        .cursor
}

fn crit_text(text: &str) -> Criterion {
    Criterion {
        text: text.into(),
        required: false,
        check: CheckLevel::default(),
    }
}

#[test]
fn snapshot_consistent_with_cursor() {
    let mut h = Harness::new("snapshot_consistent_with_cursor");
    h.create(vec![]);
    let s = snapshot(&h, vec![]);
    assert_eq!(s.cursor, h.max_seq());
    let evs = events(
        &h,
        EventsRequest {
            limit: 500,
            ..ereq("app", &h.obj)
        },
    );
    let mut seen: HashMap<String, i64> = HashMap::new();
    for e in &evs.events {
        let is_rec = matches!(
            e.kind(),
            Some(EventType::RecordCreated | EventType::RecordUpdated)
        );
        if !e.record_id.is_empty() && is_rec && e.record_rev > *seen.get(&e.record_id).unwrap_or(&0)
        {
            seen.insert(e.record_id.clone(), e.record_rev);
        }
        assert!(
            e.seq <= s.cursor,
            "event {} beyond cursor {}",
            e.seq,
            s.cursor
        );
    }
    for r in &s.records {
        assert_eq!(
            seen.get(&r.id).copied().unwrap_or(0),
            r.rev,
            "record {}",
            r.id
        );
    }
    assert_eq!(s.jobs.len(), 1);
    assert_eq!(s.assignments.len(), 1);
    let s2 = snapshot(&h, vec![Kind::Criterion]);
    assert_eq!(s2.records.len(), 2);
}

#[test]
fn cursors_independent_monotonic_clamped() {
    let mut h = Harness::new("cursors_independent_monotonic_clamped");
    h.create(vec![]);
    let newest = h.max_seq();
    assert_eq!(ack(&h, "a", 3), 3);
    assert_eq!(ack(&h, "b", 1), 1);
    assert_eq!(ack(&h, "a", 2), 3, "cursor moved back");
    assert_eq!(ack(&h, "a", newest + 1000), newest, "not clamped");
    let pa = events(&h, ereq("a", &h.obj));
    let pb = events(&h, ereq("b", &h.obj));
    assert!(pa.events.is_empty());
    assert_eq!(pa.cursor, newest);
    assert_eq!(pb.cursor, 1);
    assert!(!pb.events.is_empty() && pb.events[0].seq > 1);
    // Scope is fixed at creation.
    want_code(h.eng.events(&Identity::User, ereq("a", "")), Code::Invalid);
    // Ack via report is monotonic too and reported on the receipt.
    let r = h
        .eng
        .report(
            &Identity::User,
            ReportRequest {
                request_id: "ack-1".into(),
                objective_id: h.obj.clone(),
                consumer: "b".into(),
                last_processed_seq: 2,
                changes: vec![ch(Op::CriterionAdd, &crit_text("x"))],
                ..Default::default()
            },
        )
        .expect("report ack");
    assert_eq!(r.cursor, 2);
    // Agent cursor: only its own consumer.
    let j = h.queued()[0].clone();
    let c = h.claim(&j.id);
    want_code(h.eng.events(&c.who, ereq("a", "")), Code::Forbidden);
    let ap = h
        .eng
        .events(&c.who, ereq(&j.assignment_id, ""))
        .expect("agent events");
    assert!(!ap.events.is_empty());
    for e in &ap.events {
        assert_eq!(e.objective_id, h.obj, "agent saw foreign event");
    }
}

#[test]
fn events_paging_and_service_events() {
    let mut h = Harness::new("events_paging_and_service_events");
    h.create(vec![]);
    h.run_until(JobKind::Plan);
    let all = events(
        &h,
        EventsRequest {
            limit: 1000,
            ..ereq("all", "")
        },
    );
    assert!(all.events.len() as i64 <= EventsRequest::MAX_LIMIT);
    assert!(
        all.events
            .iter()
            .any(|e| e.objective_id.is_empty() && e.kind() == Some(EventType::ServiceStarted)),
        "unscoped consumer did not see service.started"
    );
    let scoped = events(
        &h,
        EventsRequest {
            limit: 1000,
            ..ereq("scoped", &h.obj)
        },
    );
    assert!(scoped.events.iter().all(|e| !e.objective_id.is_empty()));
    let mut seqs = vec![];
    let mut after = 0;
    loop {
        let p = events(
            &h,
            EventsRequest {
                after: Some(after),
                limit: 7,
                ..ereq("pager", &h.obj)
            },
        );
        assert!(p.events.len() <= 7);
        seqs.extend(p.events.iter().map(|e| e.seq));
        after = p.next_seq;
        if !p.more {
            break;
        }
    }
    let want: Vec<i64> = scoped.events.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, want);
    let def = events(&h, ereq("d", &h.obj));
    if scoped.events.len() as i64 > EventsRequest::DEFAULT_LIMIT {
        assert_eq!(def.events.len() as i64, EventsRequest::DEFAULT_LIMIT);
    }
}

#[test]
fn duplicate_request_replays() {
    let mut h = Harness::new("duplicate_request_replays");
    h.create(vec![]);
    let req = ReportRequest {
        request_id: "dup-1".into(),
        objective_id: h.obj.clone(),
        changes: vec![ch(
            Op::CriterionAdd,
            &json!({"text": "Works offline", "required": false}),
        )],
        ..Default::default()
    };
    let r1 = h.eng.report(&Identity::User, req.clone()).expect("r1");
    let (seq, jobs) = (h.max_seq(), h.job_count());
    let nrec = h.board().criteria().len();
    let r2 = h
        .eng
        .report(
            &Identity::User,
            ReportRequest {
                consumer: "app".into(),
                last_processed_seq: 2,
                ..req.clone()
            },
        )
        .expect("r2");
    assert!(r2.replayed);
    assert_eq!(
        (r2.first_seq, r2.last_seq, &r2.records),
        (r1.first_seq, r1.last_seq, &r1.records)
    );
    assert_eq!(r2.cursor, 2);
    assert_eq!(h.max_seq(), seq, "replay wrote");
    assert_eq!(h.job_count(), jobs);
    assert_eq!(h.board().criteria().len(), nrec);
    want_code(
        h.eng.report(
            &Identity::User,
            ReportRequest {
                note: "changed".into(),
                ..req.clone()
            },
        ),
        Code::RequestIdReuse,
    );
    // Map key order in payloads does not matter (canonical hash).
    let data: serde_json::Value =
        serde_json::from_str(r#"{"required":false, "text":"Works offline"}"#).expect("json");
    let r4 = h
        .eng
        .report(
            &Identity::User,
            ReportRequest {
                changes: vec![Change {
                    op: Op::CriterionAdd,
                    id: String::new(),
                    expected_rev: None,
                    data: Some(data),
                }],
                ..req
            },
        )
        .expect("canonical replay");
    assert!(r4.replayed);
}

#[test]
fn conflicting_edits() {
    let mut h = Harness::new("conflicting_edits");
    h.create(vec![]);
    let crit = h.crit_ids()[0].clone();
    let rev = h.rec(&crit).rev;
    let mk = |h: &Harness, id: &str, text: &str, rev: i64| ReportRequest {
        request_id: id.into(),
        objective_id: h.obj.clone(),
        expected: [(crit.clone(), rev)].into_iter().collect(),
        changes: vec![ch_id(
            Op::CriterionUpdate,
            &crit,
            &Criterion {
                text: text.into(),
                required: true,
                check: CheckLevel::default(),
            },
        )],
        ..Default::default()
    };
    h.eng
        .report(&Identity::User, mk(&h, "edit-a", "A", rev))
        .expect("edit a");
    let seq = h.max_seq();
    let e = want_code(
        h.eng.report(&Identity::User, mk(&h, "edit-b", "B", rev)),
        Code::Conflict,
    );
    let det = e.details.expect("details");
    assert_eq!(det[&crit]["expected"], json!(rev), "details {det}");
    assert_eq!(det[&crit]["actual"], json!(rev + 1), "details {det}");
    assert_eq!(h.max_seq(), seq, "conflict wrote events");
    // Per-change expected rev conflicts too.
    want_code(
        h.eng.report(
            &Identity::User,
            ReportRequest {
                request_id: "edit-c".into(),
                objective_id: h.obj.clone(),
                changes: vec![Change {
                    expected_rev: Some(rev),
                    ..ch_id(Op::CriterionUpdate, &crit, &crit_text("C"))
                }],
                ..Default::default()
            },
        ),
        Code::Conflict,
    );
    let rev = h.rec(&crit).rev;
    h.eng
        .report(&Identity::User, mk(&h, "edit-b2", "B", rev))
        .expect("edit b2");
    let c: Criterion = h.rec(&crit).decode().expect("criterion");
    assert_eq!(c.text, "B");
}

#[test]
fn atomic_rollback() {
    let mut h = Harness::new("atomic_rollback");
    h.create(vec![]);
    let (seq, jobs) = (h.max_seq(), h.job_count());
    let before = snapshot(&h, vec![]);
    want_code(
        h.eng.report(
            &Identity::User,
            ReportRequest {
                request_id: "atomic-1".into(),
                objective_id: h.obj.clone(),
                consumer: "app".into(),
                last_processed_seq: 2,
                changes: vec![
                    ch(Op::CriterionAdd, &crit_text("one")),
                    ch(Op::CriterionAdd, &crit_text("two")),
                    ch(
                        Op::CriterionAdd,
                        &json!({"text": "three", "check": "bogus"}),
                    ),
                ],
                ..Default::default()
            },
        ),
        Code::Invalid,
    );
    let after = snapshot(&h, vec![]);
    assert_eq!(h.max_seq(), seq);
    assert_eq!(h.job_count(), jobs);
    assert_eq!(after.records.len(), before.records.len());
    h.eng
        .query(|tx| {
            assert!(tx.get_receipt("atomic-1")?.is_none(), "receipt stored");
            assert!(tx.get_cursor("app")?.is_none(), "cursor ack applied");
            Ok(())
        })
        .expect("read");
    h.eng
        .report(
            &Identity::User,
            ReportRequest {
                request_id: "atomic-1".into(),
                objective_id: h.obj.clone(),
                changes: vec![ch(Op::CriterionAdd, &crit_text("one"))],
                ..Default::default()
            },
        )
        .expect("request id reusable");
}

#[test]
fn reads_never_schedule() {
    let mut h = Harness::new("reads_never_schedule");
    h.create(vec![]);
    h.run_until(JobKind::Plan);
    let qid = h.queued()[0].id.clone();
    h.eng
        .exec(|tx| {
            let mut j = tx.get_job(&qid)?;
            j.state = JobState::Cancelled;
            Ok(tx.update_job(&j)?)
        })
        .expect("cancel");
    let (seq, jobs) = (h.max_seq(), h.job_count());
    let u = Identity::User;
    for _ in 0..5 {
        let _ = h.eng.snapshot(
            &u,
            SnapshotRequest {
                objective_id: h.obj.clone(),
                kinds: vec![],
            },
        );
        let _ = h.eng.events(&u, ereq("r", &h.obj));
        for v in [
            ViewName::Overview,
            ViewName::Design,
            ViewName::Decisions,
            ViewName::Work,
            ViewName::Findings,
            ViewName::Acceptance,
        ] {
            h.eng
                .view(
                    &u,
                    ViewRequest {
                        objective_id: h.obj.clone(),
                        view: v,
                    },
                )
                .expect("view");
        }
        let _ = h.eng.list_objectives(&u);
        let _ = h.eng.get_record(
            &u,
            GetRecordRequest {
                id: h.obj.clone(),
                history: true,
            },
        );
        let _ = h.eng.activity(&u, &h.obj);
        let _ = h.eng.status(&u);
        let _ = h.eng.get_artifact(&u, "00");
        let _ = h.eng.objective_config(&h.obj);
        let _ = h.eng.ack(
            &u,
            AckRequest {
                consumer: "r".into(),
                objective_id: h.obj.clone(),
                seq: 1,
            },
        );
        let _ = h.eng.attempt_terminal("nope");
    }
    assert_eq!(h.max_seq(), seq, "reads wrote events");
    assert_eq!(h.job_count(), jobs);
    assert!(h.queued().is_empty());
}

#[test]
fn restart_keeps_state() {
    let mut h = Harness::new("restart_keeps_state");
    h.create(vec![]);
    h.run_until(JobKind::Challenge);
    let req = ReportRequest {
        request_id: "restart-1".into(),
        objective_id: h.obj.clone(),
        consumer: "app".into(),
        last_processed_seq: 5,
        changes: vec![ch(Op::CriterionAdd, &crit_text("persist"))],
        ..Default::default()
    };
    let r1 = h.eng.report(&Identity::User, req.clone()).expect("r1");
    let snap1 = snapshot(&h, vec![]);
    let q1 = h.queued();
    h.reopen();
    let snap2 = snapshot(&h, vec![]);
    assert_eq!(snap1.records, snap2.records);
    assert_eq!(snap1.jobs, snap2.jobs);
    assert_eq!(snap2.cursor, snap1.cursor + 1, "+ service.started");
    assert_eq!(events(&h, ereq("app", "")).cursor, 5);
    let r2 = h.eng.report(&Identity::User, req).expect("replay");
    assert!(r2.replayed);
    assert_eq!(r2.last_seq, r1.last_seq);
    assert_eq!(h.queued(), q1);
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
}

#[test]
fn objective_create_validation() {
    let mut h = Harness::new("objective_create_validation");
    let crit = vec![Criterion {
        text: "x".into(),
        required: true,
        check: CheckLevel::default(),
    }];
    let not_repo = tempfile::tempdir().expect("tmp");
    let mk = |h: &mut Harness, v: serde_json::Value| {
        let r = ReportRequest {
            request_id: h.req_id(),
            changes: vec![ch(Op::ObjectiveCreate, &v)],
            ..Default::default()
        };
        h.eng.report(&Identity::User, r)
    };
    let repo = h.repo.clone();
    want_code(
        mk(
            &mut h,
            json!({"title": "t", "repo_path": not_repo.path(), "criteria": crit}),
        ),
        Code::Invalid,
    );
    want_code(
        mk(&mut h, json!({"title": "t", "repo_path": repo})),
        Code::Invalid,
    );
    want_code(
        mk(
            &mut h,
            json!({"title": "t", "repo_path": repo, "criteria": crit, "base_branch": "nope"}),
        ),
        Code::Invalid,
    );
    want_code(
        mk(
            &mut h,
            json!({"title": "t", "repo_path": repo, "criteria": [{"text": "x", "check": "vibes"}]}),
        ),
        Code::Invalid,
    );
    let r = h
        .eng
        .report(
            &Identity::User,
            ReportRequest {
                request_id: "create-ok".into(),
                changes: vec![ch(
                    Op::ObjectiveCreate,
                    &json!({"title": "t", "repo_path": repo, "criteria": crit}),
                )],
                ..Default::default()
            },
        )
        .expect("create");
    assert_eq!(
        r.objective_id,
        format!("obj_{}", ids::hash16("create-ok/0/0"))
    );
    h.obj = r.objective_id;
    let (_, od) = h.obj_state();
    assert_eq!(od.base_branch, "main");
    assert_eq!(od.phase, Phase::Research);
    assert_eq!(
        h.board().active_criteria()[0].data.check,
        CheckLevel::System
    );
}

#[test]
fn concurrent_reports() {
    let mut h = Harness::new("concurrent_reports");
    h.create(vec![]);
    let handles: Vec<_> = (0..20)
        .map(|i| {
            let eng = h.eng.clone();
            let obj = h.obj.clone();
            std::thread::spawn(move || {
                let r = eng.report(
                    &Identity::User,
                    ReportRequest {
                        request_id: format!("conc-{i}"),
                        objective_id: obj.clone(),
                        changes: vec![ch(Op::CriterionAdd, &crit_text(&format!("c{i}")))],
                        ..Default::default()
                    },
                );
                let _ = eng.view(
                    &Identity::User,
                    ViewRequest {
                        objective_id: obj,
                        view: ViewName::Overview,
                    },
                );
                r
            })
        })
        .collect();
    for t in handles {
        t.join().expect("join").expect("report");
    }
    assert_eq!(h.board().active_criteria().len(), 22);
    assert_eq!(h.queued().len(), 1, "dedupe failed");
}
