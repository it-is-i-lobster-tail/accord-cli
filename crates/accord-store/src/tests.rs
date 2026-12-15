//! Store tests: records, events, execution rows, artifacts, backups,
//! migrations and file modes.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::thread;

use accord_core::record::ArtifactRef;
use accord_core::timefmt::GO_ZERO;
use accord_core::{
    Assignment, AssignmentState, Attempt, AttemptState, Clock, Code, Event, EventType, Job,
    JobKind, JobState, Kind, Persona, Record, TestClock,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::macros::datetime;
use time::{Duration, OffsetDateTime};

use super::*;

fn open_with(clock: Arc<dyn Clock>) -> (Store, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), clock).unwrap();
    (s, dir)
}

fn open_test() -> (Store, TempDir) {
    open_with(Arc::new(accord_core::SystemClock))
}

#[test]
fn open_question_count_uses_a_covering_partial_index_after_upgrade() {
    let (s, dir) = open_test();
    // Model an older database with a large closed history, then reopen it.
    w(&s, |tx| {
        tx.exec("DROP INDEX records_open_questions", [])?;
        tx.exec("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x < 20000)
            INSERT INTO records(id, kind, objective_id, rev, state, data, created_at, updated_at, updated_by)
            SELECT 'q_' || x, 'question', 'obj', 1, 'answered', '{}', '', '', 'test' FROM n", [])?;
        for (id, kind) in [
            ("parent", Kind::Question),
            ("child", Kind::Question),
            ("finding", Kind::Finding),
        ] {
            tx.create_record(rec(id, kind, "obj", "", "open", json!({})), "test", "seed")?;
        }
        Ok(())
    });
    s.close().unwrap();
    let reopened = Store::open(dir.path(), Arc::new(accord_core::SystemClock)).unwrap();
    r(&reopened, |tx| {
        let plan = tx.query_all(
            &format!("EXPLAIN QUERY PLAN {}", records::COUNT_OPEN_QUESTIONS),
            [],
            |row| Ok(row.get::<_, String>(3)?),
        )?;
        assert!(
            plan.iter()
                .any(|step| step.contains("COVERING INDEX records_open_questions")),
            "{plan:?}"
        );
        assert_eq!(tx.count_open_questions()?, 2);
        Ok(())
    });
}

fn w<T>(s: &Store, f: impl FnOnce(&mut WriteTx<'_>) -> Result<T>) -> T {
    s.write(f).unwrap()
}

fn r<T>(s: &Store, f: impl FnOnce(&ReadTx<'_>) -> Result<T>) -> T {
    s.read(f).unwrap()
}

fn obj_rec(id: &str) -> Record {
    Record {
        id: id.into(),
        kind: Kind::Objective,
        objective_id: id.into(),
        key: String::new(),
        rev: 0,
        state: "active".into(),
        data: json!({"title": "t"}),
        created_at: GO_ZERO,
        updated_at: GO_ZERO,
        updated_by: String::new(),
    }
}

fn rec(id: &str, kind: Kind, obj: &str, key: &str, state: &str, data: Value) -> Record {
    Record {
        id: id.into(),
        kind,
        objective_id: obj.into(),
        key: key.into(),
        state: state.into(),
        data,
        ..obj_rec(id)
    }
}

fn ev(event_type: &str, actor: &str, obj: &str, payload: Option<Value>) -> Event {
    Event {
        seq: 0,
        objective_id: obj.into(),
        event_type: event_type.into(),
        record_id: String::new(),
        record_rev: 0,
        actor: actor.into(),
        request_id: String::new(),
        payload,
        at: GO_ZERO,
    }
}

fn assignment(id: &str) -> Assignment {
    Assignment {
        id: id.into(),
        objective_id: "obj_1".into(),
        persona: Persona::Implementer,
        subject_id: "task_1".into(),
        agent: String::new(),
        profile: "p".into(),
        provider: "claude".into(),
        model: String::new(),
        effort: String::new(),
        session_id: String::new(),
        state: AssignmentState::Active,
        attempts: 0,
        cost_usd: 0.0,
        created_at: GO_ZERO,
    }
}

fn seed_exec(s: &Store) {
    w(s, |tx| tx.create_assignment(&assignment("asg_1")));
}

fn job(id: &str, key: &str, not_before: OffsetDateTime) -> Job {
    Job {
        id: id.into(),
        objective_id: "obj_1".into(),
        kind: JobKind::Implement,
        subject_id: "task_1".into(),
        subject_rev: 0,
        round: 0,
        dedupe_key: key.into(),
        assignment_id: "asg_1".into(),
        state: JobState::Queued,
        attempts: 0,
        attempt_base: 0,
        abandoned: 0,
        max_attempts: 3,
        not_before,
        input: Some(json!({"a": 1})),
        error: String::new(),
        created_at: GO_ZERO,
        updated_at: GO_ZERO,
    }
}

fn attempt(id: &str, job_id: &str, n: i64, request_id: &str) -> Attempt {
    Attempt {
        id: id.into(),
        job_id: job_id.into(),
        n,
        state: AttemptState::Running,
        owner: "inst1".into(),
        session_id: String::new(),
        request_id: request_id.into(),
        lease_expires_at: GO_ZERO,
        started_at: GO_ZERO,
        ended_at: None,
        error: String::new(),
        cost_usd: 0.0,
        log: None,
        token_hash: String::new(),
    }
}

/// A clock that advances 1ms on every reading.
struct TickClock {
    base: OffsetDateTime,
    tick: AtomicI64,
}

impl Clock for TickClock {
    fn now(&self) -> OffsetDateTime {
        self.base + Duration::milliseconds(self.tick.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

#[test]
fn store_is_send_sync_clone() {
    fn check<T: Send + Sync + Clone>() {}
    check::<Store>();
}

#[test]
fn open_schema_version_and_pragmas() {
    let (s, _d) = open_test();
    r(&s, |tx| {
        assert_eq!(tx.get_meta("schema_version")?.as_deref(), Some("1"));
        let mode: String = tx
            .query_one("PRAGMA journal_mode", [], |r| Ok(r.get(0)?))?
            .unwrap();
        assert_eq!(mode, "wal");
        let fk: i64 = tx
            .query_one("PRAGMA foreign_keys", [], |r| Ok(r.get(0)?))?
            .unwrap();
        assert_eq!(fk, 1);
        let qo: i64 = tx
            .query_one("PRAGMA query_only", [], |r| Ok(r.get(0)?))?
            .unwrap();
        assert_eq!(qo, 1);
        // The Rust port's columns and index.
        for (table, col) in [
            ("jobs", "attempt_base"),
            ("jobs", "abandoned"),
            ("attempts", "token_hash"),
        ] {
            let n: i64 = tx
                .query_one(
                    "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
                    [table, col],
                    |r| Ok(r.get(0)?),
                )?
                .unwrap();
            assert_eq!(n, 1, "{table}.{col}");
        }
        let n: i64 = tx
            .query_one(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'attempts_token_hash'",
                [],
                |r| Ok(r.get(0)?),
            )?
            .unwrap();
        assert_eq!(n, 1);
        // STRICT tables.
        let strict: i64 = tx
            .query_one(
                "SELECT COUNT(*) FROM pragma_table_list WHERE schema = 'main' AND strict = 1
                 AND name IN ('meta','records','revisions','events','receipts','cursors',
                              'assignments','jobs','attempts','artifacts')",
                [],
                |r| Ok(r.get(0)?),
            )?
            .unwrap();
        assert_eq!(strict, 10);
        Ok(())
    });
    assert!(s.dir().join(ARTIFACTS_DIR).is_dir());
    assert_eq!(s.path(), s.dir().join(DB_FILE));
}

#[test]
fn create_update_conflict() {
    let fixed = datetime!(2026-01-02 03:04:05.000000600 UTC);
    let (s, _d) = open_with(Arc::new(TestClock::new(fixed)));

    let (seq1, seq2) = w(&s, |tx| {
        let (r1, seq1) = tx.create_record(obj_rec("obj_1"), "user", "req1")?;
        assert_eq!(r1.rev, 1);
        assert_eq!(r1.created_at, fixed);
        assert_eq!(r1.updated_by, "user");
        let (r2, seq2) = tx.update_record(
            "obj_1",
            Some(1),
            "paused",
            Some(&json!({"title": "u"})),
            "user",
            "req2",
        )?;
        assert_eq!(r2.rev, 2);
        assert_eq!(r2.state, "paused");
        assert_eq!(r2.data, json!({"title": "u"}));
        Ok((seq1, seq2))
    });
    assert_eq!(seq2, seq1 + 1);

    struct Case {
        name: &'static str,
        expected: Option<i64>,
        want_err: bool,
        want_rev: i64,
    }
    let cases = [
        Case {
            name: "stale rev",
            expected: Some(1),
            want_err: true,
            want_rev: 0,
        },
        Case {
            name: "future rev",
            expected: Some(5),
            want_err: true,
            want_rev: 0,
        },
        Case {
            name: "matching rev",
            expected: Some(2),
            want_err: false,
            want_rev: 3,
        },
        Case {
            name: "no check",
            expected: None,
            want_err: false,
            want_rev: 4,
        },
    ];
    for c in cases {
        let res = s.write(|tx| {
            let (r, _) = tx.update_record(
                "obj_1",
                c.expected,
                "",
                None,
                "user",
                &format!("r-{}", c.name),
            )?;
            assert_eq!(r.rev, c.want_rev, "{}", c.name);
            assert_eq!(r.state, "paused", "{}: empty state keeps current", c.name);
            assert_eq!(
                r.data,
                json!({"title": "u"}),
                "{}: no data keeps current",
                c.name
            );
            Ok::<_, StoreError>(())
        });
        if c.want_err {
            match res {
                Err(StoreError::RevConflict {
                    id,
                    expected,
                    actual,
                }) => {
                    assert_eq!(id, "obj_1");
                    assert_eq!(Some(expected), c.expected);
                    assert_eq!(actual, 2);
                }
                other => panic!("{}: want RevConflict, got {other:?}", c.name),
            }
        } else {
            res.unwrap();
        }
    }

    r(&s, |tx| {
        let revs = tx.revisions("obj_1")?;
        assert_eq!(revs.len(), 4);
        for (i, rv) in revs.iter().enumerate() {
            assert_eq!(rv.rev, i as i64 + 1);
            assert_ne!(rv.event_seq, 0);
        }
        assert_eq!(revs[0].state, "active");
        assert_eq!(revs[0].data, json!({"title": "t"}));
        assert_eq!(revs[0].request_id, "req1");
        let r2 = tx.get_revision("obj_1", 2)?;
        assert_eq!(r2.state, "paused");
        assert_eq!(r2.event_seq, seq2);
        assert!(matches!(
            tx.get_revision("obj_1", 9),
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            tx.get_record("nope"),
            Err(StoreError::NotFound(_))
        ));
        let (evs, more) = tx.events_after("obj_1", 0, 0)?;
        assert!(!more);
        assert_eq!(evs.len(), 4);
        assert_eq!(evs[0].event_type, EventType::RecordCreated.as_str());
        assert_eq!(evs[1].event_type, EventType::RecordUpdated.as_str());
        assert_eq!(evs[1].record_rev, 2);
        assert_eq!(evs[0].request_id, "req1");
        assert_eq!(
            evs[0].payload,
            Some(json!({"kind": "objective", "state": "active", "key": ""}))
        );
        assert_eq!(evs[0].at, fixed);
        Ok(())
    });
    w(&s, |tx| {
        assert!(matches!(
            tx.update_record("nope", None, "x", None, "user", "r"),
            Err(StoreError::NotFound(_))
        ));
        Ok(())
    });
}

#[test]
fn rev_conflict_maps_to_core_conflict() {
    let e: accord_core::Error = StoreError::RevConflict {
        id: "task_1".into(),
        expected: 1,
        actual: 3,
    }
    .into();
    assert_eq!(e.code, Code::Conflict);
    let d = e.conflict_details();
    assert_eq!(d["task_1"].expected, 1);
    assert_eq!(d["task_1"].actual, 3);
    let e: accord_core::Error = StoreError::NotFound("record x".into()).into();
    assert_eq!(e.code, Code::NotFound);
    let e: accord_core::Error = StoreError::Exists("record x".into()).into();
    assert_eq!(e.code, Code::Conflict);
    let e: accord_core::Error = StoreError::CursorScope("c".into()).into();
    assert_eq!(e.code, Code::Invalid);
    let e: accord_core::Error = StoreError::LeaseLost("a".into()).into();
    assert_eq!(e.code, Code::Internal);
}

#[test]
fn key_uniqueness_and_lists() {
    let clock = TickClock {
        base: datetime!(2026-01-01 00:00:00 UTC),
        tick: AtomicI64::new(0),
    };
    let (s, _d) = open_with(Arc::new(clock));
    w(&s, |tx| {
        for id in ["obj_b", "obj_a"] {
            tx.create_record(obj_rec(id), "user", &format!("r{id}"))?;
        }
        let sec = rec(
            "sec_1",
            Kind::Section,
            "obj_a",
            "api",
            "active",
            Value::Null,
        );
        tx.create_record(sec.clone(), "architect:a1", "r1")?;
        let mut dup = sec.clone();
        dup.id = "sec_2".into();
        assert!(matches!(
            tx.create_record(dup.clone(), "architect:a1", "r1"),
            Err(StoreError::Exists(_))
        ));
        assert!(matches!(
            tx.create_record(sec, "architect:a1", "r1"),
            Err(StoreError::Exists(_))
        ));
        let mut other = dup;
        other.objective_id = "obj_b".into(); // same key, other objective: fine
        tx.create_record(other, "architect:a1", "r1")?;
        let crit = rec(
            "crit_1",
            Kind::Criterion,
            "obj_a",
            "",
            "active",
            Value::Null,
        );
        tx.create_record(crit, "user", "r2")?;
        Ok(())
    });
    r(&s, |tx| {
        let rc = tx.get_record_by_key("obj_a", Kind::Section, "api")?;
        assert_eq!(rc.id, "sec_1");
        assert_eq!(rc.data, json!({}));
        assert_eq!(rc.key, "api");
        assert!(matches!(
            tx.get_record_by_key("obj_a", Kind::Section, "zz"),
            Err(StoreError::NotFound(_))
        ));
        let objs = tx.list_objectives()?;
        let ids: Vec<_> = objs.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["obj_b", "obj_a"]);
        let all = tx.list_records("obj_a", &[])?;
        let ids: Vec<_> = all.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["obj_a", "sec_1", "crit_1"]);
        assert_eq!(all[2].key, "");
        let some = tx.list_records("obj_a", &[Kind::Criterion, Kind::Objective])?;
        assert_eq!(some.len(), 2);
        assert_eq!(tx.list_records("", &[])?.len(), 5);
        assert_eq!(tx.list_records("", &[Kind::Section])?.len(), 2);
        Ok(())
    });
}

#[test]
fn rollback_leaves_nothing() {
    #[derive(Debug)]
    enum TestErr {
        Boom,
        Store(#[allow(dead_code)] StoreError),
    }
    impl From<StoreError> for TestErr {
        fn from(e: StoreError) -> Self {
            TestErr::Store(e)
        }
    }
    let (s, _d) = open_test();
    let res: std::result::Result<(), TestErr> = s.write(|tx| {
        tx.create_record(obj_rec("obj_1"), "user", "r")?;
        tx.append_event(&ev("x", "user", "", None))?;
        tx.put_receipt("r", "user", "h", "{}")?;
        tx.advance_cursor("c", "", 2)?;
        Err(TestErr::Boom)
    });
    assert!(matches!(res, Err(TestErr::Boom)));

    let s2 = s.clone();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = s2.write(|tx| {
            tx.create_record(obj_rec("obj_2"), "user", "r2")?;
            if tx.max_seq()? > 0 {
                panic!("kaboom");
            }
            Ok::<_, StoreError>(())
        });
    }));
    assert!(panicked.is_err(), "expected panic");

    r(&s, |tx| {
        assert!(tx.list_records("", &[])?.is_empty());
        assert_eq!(tx.max_seq()?, 0);
        assert!(tx.revisions("obj_1")?.is_empty());
        assert!(tx.get_receipt("r")?.is_none());
        assert!(tx.get_cursor("c")?.is_none());
        Ok(())
    });
    // The store is still usable after the panic.
    w(&s, |tx| tx.create_record(obj_rec("obj_3"), "user", "r3"));
    r(&s, |tx| {
        assert_eq!(tx.list_records("", &[])?.len(), 1);
        Ok(())
    });
}

#[test]
fn read_tx_rejects_raw_writes() {
    // Mutations are not callable on a ReadTx at all (compile-time); the
    // connection-level backstop is query_only.
    let (s, _d) = open_test();
    r(&s, |tx| {
        assert!(
            tx.exec("INSERT INTO meta(key, value) VALUES('x','y')", [])
                .is_err(),
            "raw insert succeeded on read connection"
        );
        Ok(())
    });
    r(&s, |tx| {
        assert!(tx.get_meta("x")?.is_none());
        Ok(())
    });
}

#[test]
fn immutability_triggers() {
    let (s, _d) = open_test();
    w(&s, |tx| tx.create_record(obj_rec("obj_1"), "user", "r"));
    for q in [
        "UPDATE revisions SET state = 'x'",
        "DELETE FROM revisions",
        "UPDATE events SET type = 'x'",
        "DELETE FROM events",
    ] {
        let err = s
            .write(|tx| tx.exec(q, []))
            .expect_err("trigger did not abort");
        let msg = err.to_string();
        assert!(
            msg.contains("immutable") || msg.contains("append-only"),
            "{q}: {msg}"
        );
    }
    r(&s, |tx| {
        assert_eq!(tx.revisions("obj_1")?.len(), 1);
        assert_eq!(tx.max_seq()?, 1);
        Ok(())
    });
}

#[test]
fn read_snapshot_consistency() {
    let (s, _d) = open_test();
    let writer = {
        let s = s.clone();
        thread::spawn(move || {
            for i in 0..400 {
                s.write(|tx| {
                    tx.create_record(obj_rec(&format!("obj_{i:06}")), "user", &format!("r{i}"))
                })
                .unwrap();
            }
        })
    };
    for _ in 0..200 {
        r(&s, |tx| {
            let recs = tx.list_objectives()?;
            thread::sleep(std::time::Duration::from_micros(50)); // let the writer commit in between
            let seq = tx.max_seq()?;
            // Each create writes exactly one event.
            assert_eq!(
                recs.len() as i64,
                seq,
                "inconsistent snapshot: {} records, max seq {seq}",
                recs.len()
            );
            Ok(())
        });
    }
    writer.join().unwrap();
}

#[test]
fn cursors() {
    let (s, _d) = open_test();
    w(&s, |tx| {
        for _ in 0..5 {
            tx.append_event(&ev("x", "user", "obj_1", None))?;
        }
        Ok(())
    });
    enum Want {
        Pos(i64),
        Scope,
    }
    let steps = [
        ("a", "obj_1", 2, Want::Pos(2)),
        ("a", "obj_1", 1, Want::Pos(2)),  // monotonic
        ("a", "obj_1", 99, Want::Pos(5)), // clamped to max seq
        ("a", "obj_1", 3, Want::Pos(5)),  // still monotonic
        ("a", "", 5, Want::Scope),
        ("a", "obj_2", 5, Want::Scope),
        ("b", "", 0, Want::Pos(0)), // independent, created at 0
        ("b", "", -3, Want::Pos(0)),
        ("b", "", 4, Want::Pos(4)),
    ];
    for (i, (consumer, scope, seq, want)) in steps.into_iter().enumerate() {
        let got = s.write(|tx| tx.advance_cursor(consumer, scope, seq));
        match want {
            Want::Scope => assert!(
                matches!(got, Err(StoreError::CursorScope(_))),
                "step {i}: {got:?}"
            ),
            Want::Pos(p) => assert_eq!(got.unwrap(), p, "step {i}"),
        }
    }
    r(&s, |tx| {
        let a = tx.get_cursor("a")?.unwrap();
        assert_eq!(
            a,
            Cursor {
                objective_id: "obj_1".into(),
                last_seq: 5
            }
        );
        assert_eq!(tx.get_cursor("b")?.unwrap().last_seq, 4);
        assert!(tx.get_cursor("zz")?.is_none());
        Ok(())
    });
    assert!(matches!(
        s.write(|tx| tx.advance_cursor("", "", 1)),
        Err(StoreError::Invalid(_))
    ));
}

#[test]
fn events_paging_and_scope() {
    let (s, _d) = open_test();
    w(&s, |tx| {
        for i in 0..10 {
            let obj = if i % 2 == 1 { "obj_2" } else { "obj_1" };
            tx.append_event(&ev("x", "user", obj, Some(json!({"i": 1}))))?;
        }
        // Type and actor are required. (Invalid payload JSON cannot be
        // expressed: payloads are serde_json::Value.)
        assert!(matches!(
            tx.append_event(&ev("", "user", "", None)),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            tx.append_event(&ev("x", "", "", None)),
            Err(StoreError::Invalid(_))
        ));
        Ok(())
    });
    r(&s, |tx| {
        let (evs, more) = tx.events_after("obj_1", 0, 3)?;
        assert!(more);
        assert_eq!(evs.len(), 3);
        assert_eq!(evs[0].seq, 1);
        assert_eq!(evs[2].seq, 5);
        assert_eq!(evs[0].payload, Some(json!({"i": 1})));
        let (evs, more) = tx.events_after("obj_1", 5, 3)?;
        assert!(!more);
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].seq, 7);
        let (evs, more) = tx.events_after("", 8, 0)?;
        assert!(!more);
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].objective_id, "obj_1");
        assert_eq!(evs[1].objective_id, "obj_2");
        Ok(())
    });
}

#[test]
fn event_payload_none_round_trips() {
    let t = datetime!(2026-03-04 05:06:07.89 UTC);
    let (s, _d) = open_test();
    w(&s, |tx| {
        let mut e = ev("x", "user", "", None);
        e.at = t;
        tx.append_event(&e)
    });
    r(&s, |tx| {
        let (evs, _) = tx.events_after("", 0, 0)?;
        assert_eq!(evs[0].payload, None);
        assert_eq!(evs[0].at, t);
        Ok(())
    });
}

#[test]
fn receipts() {
    let (s, _d) = open_test();
    w(&s, |tx| {
        tx.put_receipt("req1", "user", "hash1", r#"{"request_id":"req1"}"#)?;
        assert!(matches!(
            tx.put_receipt("req1", "user", "hash2", "{}"),
            Err(StoreError::Exists(_))
        ));
        assert!(matches!(
            tx.put_receipt("req2", "user", "hash2", "{bad"),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            tx.put_receipt("", "user", "hash2", "{}"),
            Err(StoreError::Invalid(_))
        ));
        Ok(())
    });
    r(&s, |tx| {
        let rc = tx.get_receipt("req1")?.unwrap();
        assert_eq!(rc.actor, "user");
        assert_eq!(rc.content_hash, "hash1");
        assert_eq!(rc.receipt, r#"{"request_id":"req1"}"#);
        assert!(tx.get_receipt("nope")?.is_none());
        Ok(())
    });
}

#[test]
fn assignments() {
    let (s, _d) = open_test();
    seed_exec(&s);
    w(&s, |tx| {
        let mut dup = assignment("asg_1");
        dup.objective_id = "o".into();
        assert!(matches!(
            tx.create_assignment(&dup),
            Err(StoreError::Exists(_))
        ));
        let mut a = tx.find_assignment("obj_1", Persona::Implementer, "task_1")?;
        assert_eq!(a.id, "asg_1");
        a.session_id = "sess".into();
        a.attempts = 2;
        a.cost_usd = 1.5;
        a.state = AssignmentState::Released;
        tx.update_assignment(&a)?;
        assert!(matches!(
            tx.find_assignment("obj_1", Persona::Implementer, "task_1"),
            Err(StoreError::NotFound(_))
        ));
        let g = tx.get_assignment("asg_1")?;
        assert_eq!(g.session_id, "sess");
        assert_eq!(g.attempts, 2);
        assert_eq!(g.cost_usd, 1.5);
        assert_eq!(tx.list_assignments("obj_1")?.len(), 1);
        assert_eq!(tx.list_assignments("")?.len(), 1);
        assert!(tx.list_assignments("obj_9")?.is_empty());
        assert!(matches!(
            tx.update_assignment(&assignment("zz")),
            Err(StoreError::NotFound(_))
        ));
        Ok(())
    });
}

#[test]
fn reassign_only_before_claim() {
    let (s, _d) = open_test();
    seed_exec(&s);
    w(&s, |tx| {
        let mut replacement = assignment("asg_2");
        replacement.subject_id = "another task".into();
        tx.create_assignment(&replacement)?;
        let queued = job("job_1", "k", GO_ZERO);
        tx.insert_job(&queued)?;
        tx.reassign_job(&queued, "asg_2")?;
        assert!(tx.reassign_job(&queued, "asg_1").is_err());
        let reordered = tx.get_job("job_1")?;
        assert_eq!(reordered.assignment_id, "asg_2");
        let mut running = reordered.clone();
        running.state = JobState::Running;
        tx.update_job(&running)?;
        assert!(tx.reassign_job(&reordered, "asg_1").is_err());
        assert_eq!(tx.get_job("job_1")?.assignment_id, "asg_2");
        Ok(())
    });
}

#[test]
fn manager_page_seeks_past_delayed_jobs() {
    let now = datetime!(2026-06-01 12:00:00 UTC);
    let (s, _d) = open_with(Arc::new(TestClock::new(now)));
    seed_exec(&s);
    w(&s, |tx| {
        for i in 0..1000 {
            let id = format!("delayed-{i}");
            let mut manager = job(&id, &id, now + Duration::hours(1));
            manager.kind = JobKind::Manage;
            tx.insert_job(&manager)?;
        }
        for id in ["ready-a", "ready-b"] {
            let mut manager = job(id, id, now);
            manager.kind = JobKind::Manage;
            tx.insert_job(&manager)?;
        }
        Ok(())
    });
    r(&s, |tx| {
        let mut after = None;
        for expected in [Some("ready-a"), Some("ready-b"), None] {
            let page = tx.claim_page(now, true, after.as_ref(), 1)?;
            let stmt = tx.conn.prepare_cached(&crate::exec::claim_page_sql(true))?;
            let steps = stmt.reset_status(rusqlite::StatementStatus::VmStep);
            assert!(
                steps > 0 && steps < 200,
                "manager page took {steps} VM steps"
            );
            assert_eq!(page.first().map(|j| j.id.as_str()), expected);
            after = page.first().map(|j| (j.not_before, j.id.clone()));
        }
        Ok(())
    });
}

#[test]
fn jobs_and_attempts() {
    let now = datetime!(2026-06-01 12:00:00 UTC);
    let (s, _d) = open_with(Arc::new(TestClock::new(now)));
    seed_exec(&s);
    w(&s, |tx| {
        assert!(tx.insert_job(&job("job_1", "implement:task_1:0", GO_ZERO))?);
        assert!(
            !tx.insert_job(&job("job_1b", "implement:task_1:0", GO_ZERO))?,
            "dedupe"
        );
        // Sub-second not_before must compare correctly against now.
        assert!(tx.insert_job(&job("job_2", "k2", now + Duration::milliseconds(500)))?);
        assert!(tx.insert_job(&job("job_3", "k3", now - Duration::hours(1)))?);
        let mut bad = job("job_4", "k4", GO_ZERO);
        bad.assignment_id = "missing".into();
        assert!(tx.insert_job(&bad).is_err(), "foreign key not enforced");
        Ok(())
    });
    r(&s, |tx| {
        let c = tx.claimable_jobs(now, 10)?;
        let ids: Vec<_> = c.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(ids, ["job_1", "job_3"]);
        assert_eq!(tx.claimable_jobs(now + Duration::seconds(1), 0)?.len(), 3);
        assert_eq!(tx.claimable_jobs(now + Duration::seconds(1), 1)?.len(), 1);
        assert_eq!(tx.count_jobs(Some(JobState::Queued))?, 3);
        assert_eq!(tx.count_jobs(None)?, 3);
        assert_eq!(tx.count_jobs(Some(JobState::Running))?, 0);
        let j = tx.get_job_by_dedupe_key("implement:task_1:0")?;
        assert_eq!(j.id, "job_1");
        assert_eq!(j.input, Some(json!({"a": 1})));
        assert_eq!(j.created_at, now);
        assert_eq!(j.not_before, GO_ZERO);
        assert!(matches!(
            tx.get_job_by_dedupe_key("zz"),
            Err(StoreError::NotFound(_))
        ));
        Ok(())
    });

    let log = ArtifactRef {
        sha256: "ab".repeat(32),
        name: "log".into(),
        media_type: String::new(),
        size: 3,
    };
    w(&s, |tx| {
        let mut j = tx.get_job("job_1")?;
        j.state = JobState::Running;
        j.attempts = 1;
        j.error = "e".into();
        tx.update_job(&j)?;
        let mut a = attempt("att_1", "job_1", 1, "areq1");
        a.lease_expires_at = now + Duration::minutes(1);
        tx.create_attempt(&a)?;
        let mut a2 = a.clone();
        a2.id = "att_x".into();
        assert!(matches!(tx.create_attempt(&a2), Err(StoreError::Exists(_))));
        tx.renew_lease("att_1", "inst1", now + Duration::minutes(2))?;
        assert!(matches!(
            tx.renew_lease("att_1", "other", now + Duration::minutes(3)),
            Err(StoreError::LeaseLost(_))
        ));
        assert!(matches!(
            tx.renew_lease("att_zz", "inst1", now),
            Err(StoreError::NotFound(_))
        ));
        assert_eq!(tx.extend_leases("inst1", Duration::minutes(1))?, 1);
        assert_eq!(tx.extend_leases("nobody", Duration::minutes(1))?, 0);
        let mut got = tx.get_attempt("att_1")?;
        assert_eq!(got.lease_expires_at, now + Duration::minutes(3));
        assert_eq!(got.ended_at, None);
        assert_eq!(got.log, None);
        assert_eq!(got.started_at, now);
        got.state = AttemptState::Succeeded;
        got.ended_at = Some(now);
        got.cost_usd = 0.25;
        got.log = Some(log.clone());
        got.session_id = "s1".into();
        tx.update_attempt(&got)?;
        assert!(matches!(
            tx.renew_lease("att_1", "inst1", now),
            Err(StoreError::LeaseLost(_))
        ));
        let mut b = attempt("att_2", "job_3", 1, "areq2");
        b.cost_usd = 0.5;
        tx.create_attempt(&b)?;
        assert!(matches!(
            tx.update_attempt(&attempt("att_zz", "job_1", 9, "q")),
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            tx.update_job(&job("job_zz", "zz", GO_ZERO)),
            Err(StoreError::NotFound(_))
        ));
        Ok(())
    });
    r(&s, |tx| {
        let a = tx.get_attempt_by_request_id("areq1")?;
        assert_eq!(a.state, AttemptState::Succeeded);
        assert_eq!(a.log.as_ref(), Some(&log));
        assert_eq!(a.ended_at, Some(now));
        assert_eq!(a.session_id, "s1");
        assert!(matches!(
            tx.get_attempt_by_request_id("zz"),
            Err(StoreError::NotFound(_))
        ));
        let l = tx.list_attempts_by_job("job_1")?;
        let run = tx.list_attempts_by_state(AttemptState::Running)?;
        assert_eq!(l.len(), 1);
        assert_eq!(run.len(), 1);
        assert_eq!(run[0].id, "att_2");
        assert_eq!(tx.objective_usage("obj_1")?, (2, 0.75));
        assert_eq!(tx.objective_usage("obj_9")?, (0, 0.0));
        let j = tx.get_job("job_1")?;
        assert_eq!(j.state, JobState::Running);
        assert_eq!(j.attempts, 1);
        assert_eq!(j.error, "e");
        assert_eq!(tx.list_jobs_by_state(JobState::Running)?.len(), 1);
        assert_eq!(tx.list_jobs("obj_1")?.len(), 3);
        assert_eq!(tx.list_jobs("")?.len(), 3);
        Ok(())
    });
}

#[test]
fn update_job_writes_input_and_attempt_base() {
    let clock = Arc::new(TestClock::new(datetime!(2026-06-01 12:00:00 UTC)));
    let (s, _d) = open_with(clock.clone());
    seed_exec(&s);
    w(&s, |tx| tx.insert_job(&job("job_1", "k", GO_ZERO)));
    let later = clock.advance(accord_core::Duration::from_secs(60));
    w(&s, |tx| {
        let mut j = tx.get_job("job_1")?;
        j.attempts = 3;
        j.attempt_base = 3;
        j.input = Some(json!({"feedback": "retry"}));
        j.not_before = later + Duration::seconds(5);
        // Ignored fields.
        j.max_attempts = 99;
        j.dedupe_key = "other".into();
        tx.update_job(&j)
    });
    r(&s, |tx| {
        let j = tx.get_job("job_1")?;
        assert_eq!(j.attempts, 3);
        assert_eq!(j.attempt_base, 3);
        assert_eq!(j.attempts_used(), 0);
        assert_eq!(j.input, Some(json!({"feedback": "retry"})));
        assert_eq!(j.not_before, later + Duration::seconds(5));
        assert_eq!(j.updated_at, later);
        assert_eq!(j.max_attempts, 3);
        assert_eq!(j.dedupe_key, "k");
        Ok(())
    });
    w(&s, |tx| {
        let mut j = tx.get_job("job_1")?;
        j.input = None;
        tx.update_job(&j)
    });
    r(&s, |tx| {
        assert_eq!(tx.get_job("job_1")?.input, None);
        Ok(())
    });
    // attempt_base is written on insert too.
    w(&s, |tx| {
        let mut j = job("job_2", "k2", GO_ZERO);
        j.attempt_base = 2;
        tx.insert_job(&j)
    });
    r(&s, |tx| {
        assert_eq!(tx.get_job("job_2")?.attempt_base, 2);
        Ok(())
    });
}

#[test]
fn attempt_token_hash() {
    let (s, _d) = open_test();
    seed_exec(&s);
    let hash = accord_core::ids::token_hash("secret-token");
    w(&s, |tx| {
        tx.insert_job(&job("job_1", "k", GO_ZERO))?;
        let mut a = attempt("att_1", "job_1", 1, "q1");
        a.token_hash = hash.clone();
        tx.create_attempt(&a)?;
        // Another attempt without a token: never matched by "".
        tx.create_attempt(&attempt("att_2", "job_1", 2, "q2"))
    });
    r(&s, |tx| {
        let a = tx.attempt_by_token_hash(&hash)?.unwrap();
        assert_eq!(a.id, "att_1");
        assert_eq!(a.token_hash, hash);
        assert!(tx.attempt_by_token_hash("")?.is_none());
        assert!(
            tx.attempt_by_token_hash(&accord_core::ids::token_hash("other"))?
                .is_none()
        );
        assert_eq!(tx.get_attempt("att_2")?.token_hash, "");
        // The lookup uses the index.
        let plan: Vec<String> = tx.query_all(
            "EXPLAIN QUERY PLAN SELECT id FROM attempts WHERE token_hash = ?1",
            [&hash],
            |r| Ok(r.get::<_, String>(3)?),
        )?;
        assert!(
            plan.iter().any(|p| p.contains("attempts_token_hash")),
            "{plan:?}"
        );
        Ok(())
    });
    // update_attempt can clear the token.
    w(&s, |tx| {
        let mut a = tx.get_attempt("att_1")?;
        a.state = AttemptState::Succeeded;
        a.token_hash = String::new();
        tx.update_attempt(&a)
    });
    r(&s, |tx| {
        assert!(tx.attempt_by_token_hash(&hash)?.is_none());
        Ok(())
    });
}

#[test]
fn opens_go_created_database() {
    // A database with the Go schema (no attempt_base / abandoned /
    // attempts.token_hash columns; an unused assignments.token_hash) gains
    // the new columns and loses the unused one on open, keeping its rows.
    let dir = tempfile::tempdir().unwrap();
    {
        let assignment_cols = "  session_id   TEXT NOT NULL DEFAULT '',\n  state ";
        assert!(SCHEMA_SQL.contains(assignment_cols));
        let go_schema = SCHEMA_SQL
            .replace("  attempt_base  INTEGER NOT NULL DEFAULT 0,\n", "")
            .replace(
                "  abandoned     INTEGER NOT NULL DEFAULT 0,  -- abandoned attempts since the last user retry\n",
                "",
            )
            .replace(
                assignment_cols,
                "  session_id   TEXT NOT NULL DEFAULT '',\n  token_hash   TEXT NOT NULL,\n  state ",
            )
            .replace(
                "  token_hash       TEXT NOT NULL DEFAULT '',  -- sha256 hex of the attempt's bearer token\n",
                "",
            );
        assert!(!go_schema.contains("attempt_base  INTEGER"));
        assert!(!go_schema.contains("abandoned     INTEGER"));
        assert!(!go_schema.contains("token_hash       TEXT"));
        let conn = rusqlite::Connection::open(dir.path().join(DB_FILE)).unwrap();
        conn.execute_batch(&go_schema).unwrap();
        conn.execute_batch(
            "INSERT INTO meta VALUES('schema_version','1');
             INSERT INTO assignments(id, objective_id, persona, subject_id, profile, provider, token_hash, state, created_at)
               VALUES('asg_1','obj_1','implementer','task_1','p','claude','th','active','2026-01-01T00:00:00.000000000Z');
             INSERT INTO jobs(id, objective_id, kind, subject_id, dedupe_key, assignment_id, state, max_attempts, not_before, created_at, updated_at)
               VALUES('job_1','obj_1','implement','task_1','k','asg_1','queued',3,'0001-01-01T00:00:00.000000000Z','2026-01-01T00:00:00.000000000Z','2026-01-01T00:00:00.000000000Z');
             INSERT INTO attempts(id, job_id, n, state, owner, request_id, lease_expires_at, started_at)
               VALUES('att_1','job_1',1,'running','i','q','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
        )
        .unwrap();
    }
    let s = Store::open(dir.path(), Arc::new(accord_core::SystemClock)).unwrap();
    r(&s, |tx| {
        let j = tx.get_job("job_1")?;
        assert_eq!(j.attempt_base, 0);
        assert_eq!(j.not_before, GO_ZERO);
        assert_eq!(j.input, None);
        assert_eq!(j.abandoned, 0);
        let a = tx.get_attempt("att_1")?;
        assert_eq!(a.token_hash, "");
        assert_eq!(a.ended_at, None);
        assert_eq!(tx.get_assignment("asg_1")?.provider, "claude");
        let n: i64 = tx
            .query_one(
                "SELECT COUNT(*) FROM pragma_table_info('assignments') WHERE name = 'token_hash'",
                [],
                |r| Ok(r.get(0)?),
            )?
            .unwrap();
        assert_eq!(n, 0, "assignments.token_hash dropped");
        Ok(())
    });
    // Inserting an assignment (which no longer names token_hash) works.
    w(&s, |tx| tx.create_assignment(&assignment("asg_2")));
}

#[test]
fn refuses_newer_schema() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = Store::open(dir.path(), Arc::new(accord_core::SystemClock)).unwrap();
        w(&s, |tx| tx.set_meta("schema_version", "2"));
        s.close().unwrap();
    }
    let path = dir.path().join(DB_FILE);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("DROP INDEX attempts_token_hash").unwrap();
    drop(db);
    let err = Store::open(dir.path(), Arc::new(accord_core::SystemClock)).unwrap_err();
    assert!(matches!(err, StoreError::Corrupt(_)), "{err}");
    let db = rusqlite::Connection::open(&path).unwrap();
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='attempts_token_hash'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0, "newer schema must not be patched on open");
}

#[test]
fn backup_excludes_unindexed_blobs_and_local_credentials() {
    let (store, home) = open_test();
    let indexed = store.put_artifact("note", "text/plain", b"owned").unwrap();
    let orphan = store
        .artifacts()
        .put("partial", "text/plain", b"unindexed")
        .unwrap();
    std::fs::write(home.path().join("user.token"), "private").unwrap();
    std::fs::create_dir(home.path().join("trust")).unwrap();
    let dest = home.path().join("snapshot");
    let info = store.backup(&dest).unwrap();
    assert_eq!(info.artifacts, 1);
    for (blob, expected) in [(&indexed, true), (&orphan, false)] {
        let path = dest
            .join(ARTIFACTS_DIR)
            .join(&blob.sha256[..2])
            .join(&blob.sha256);
        assert_eq!(path.is_file(), expected);
    }
    assert!(!dest.join("user.token").exists());
    assert!(!dest.join("trust").exists());
}

#[cfg(unix)]
#[test]
fn backup_refuses_indirect_artifact_files() {
    let (store, home) = open_test();
    let indexed = store.put_artifact("note", "text/plain", b"owned").unwrap();
    let blob = store.artifacts().path(&indexed.sha256).unwrap();
    let outside = home.path().join("unmanaged");
    std::fs::rename(&blob, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &blob).unwrap();
    assert!(store.artifacts().get(&indexed.sha256).is_err());
    assert!(store.put_artifact("note", "text/plain", b"owned").is_err());
    let dest = home.path().join("snapshot");
    assert!(store.backup(&dest).is_err());
    assert!(!dest.exists());
    assert_eq!(std::fs::read(outside).unwrap(), b"owned");
}

#[test]
fn a_missing_or_corrupt_blob_cannot_publish_a_backup() {
    let (store, d) = open_test();
    let r = store
        .put_artifact("example", "text/plain", b"good")
        .unwrap();
    let blob = d
        .path()
        .join(ARTIFACTS_DIR)
        .join(&r.sha256[..2])
        .join(&r.sha256);
    let dest = d.path().join("backup");
    std::fs::write(&blob, b"oops").unwrap();
    assert!(store.artifacts().get(&r.sha256).is_err());
    assert!(store.backup(&dest).is_err());
    assert!(!dest.exists());
    store
        .put_artifact("example", "text/plain", b"good")
        .unwrap();
    assert_eq!(store.artifacts().get(&r.sha256).unwrap(), b"good");
    std::fs::remove_file(blob).unwrap();
    assert!(store.backup(&dest).is_err());
    assert!(!dest.exists());
}

#[test]
fn artifacts() {
    let (s, d) = open_test();
    let rf = s.put_artifact("out.txt", "text/plain", b"hello").unwrap();
    assert_eq!(
        rf.sha256,
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
    assert_eq!(rf.size, 5);
    let rf2 = s.artifacts().put("again", "", b"hello").unwrap();
    assert_eq!(rf2.sha256, rf.sha256);
    assert_eq!(s.artifacts().get(&rf.sha256).unwrap(), b"hello");
    let mut buf = String::new();
    std::io::Read::read_to_string(&mut s.artifacts().open(&rf.sha256).unwrap(), &mut buf).unwrap();
    assert_eq!(buf, "hello");
    assert_eq!(
        s.artifacts().path(&rf.sha256).unwrap(),
        s.dir().join("artifacts").join("2c").join(&rf.sha256)
    );
    assert!(matches!(
        s.artifacts().get(&"0".repeat(64)),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        s.artifacts().open(&"0".repeat(64)),
        Err(StoreError::NotFound(_))
    ));
    assert!(
        s.artifacts().get("../../etc/passwd").is_err(),
        "path traversal accepted"
    );
    assert!(s.artifacts().path("../../etc/passwd").is_none());
    assert!(s.artifacts().path(&"A".repeat(64)).is_none());
    assert!(!s.artifacts().has("../x"));
    r(&s, |tx| {
        let m = tx.get_artifact_meta(&rf.sha256)?;
        assert_eq!(m.name, "out.txt");
        assert_eq!(m.media_type, "text/plain");
        assert_eq!(m.size, 5);
        Ok(())
    });
    assert!(matches!(
        s.write(|tx| tx.put_artifact_meta(&ArtifactRef {
            sha256: "nope".into(),
            ..rf.clone()
        })),
        Err(StoreError::Invalid(_))
    ));

    let src_dir = tempfile::tempdir().unwrap();
    let src = src_dir.path().join("big.log");
    let big = "log line\n".repeat(10000);
    std::fs::write(&src, &big).unwrap();
    let fref = s.artifacts().put_file(&src, "", "text/plain").unwrap();
    assert_eq!(fref.size, big.len() as i64);
    assert_eq!(fref.name, "big.log");
    assert_eq!(fref.sha256, accord_core::ids::sha256_hex(&big));
    assert_eq!(s.artifacts().get(&fref.sha256).unwrap(), big.as_bytes());
    // Re-putting the same file leaves no temp file behind.
    s.artifacts().put_file(&src, "x", "").unwrap();
    let tmps = std::fs::read_dir(d.path().join(ARTIFACTS_DIR))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".tmp-")
        })
        .count();
    assert_eq!(tmps, 0);
    let orphan = s.artifacts().put("orphan", "", b"orphan").unwrap();
    let in_rec = s.artifacts().put("rec", "", b"in record").unwrap();

    // Reference in_rec from a record, fref from an attempt log.
    seed_exec(&s);
    w(&s, |tx| {
        let data = json!({"artifacts": [in_rec]});
        tx.create_record(
            rec("evid_1", Kind::Evidence, "obj_1", "", "recorded", data),
            "tester:x",
            "r",
        )?;
        let mut j = job("job_1", "k", GO_ZERO);
        j.kind = JobKind::Verify;
        j.max_attempts = 1;
        j.input = None;
        tx.insert_job(&j)?;
        let mut a = attempt("att_1", "job_1", 1, "q");
        a.log = Some(fref.clone());
        tx.create_attempt(&a)
    });
    // Nothing is old enough yet.
    let now = OffsetDateTime::now_utc();
    assert_eq!(s.prune_artifacts(now - Duration::hours(1)).unwrap(), 0);
    let n = s.prune_artifacts(now + Duration::hours(1)).unwrap();
    // rf ("hello") and orphan are unreferenced.
    assert_eq!(n, 2);
    assert!(!s.artifacts().has(&orphan.sha256));
    assert!(!s.artifacts().has(&rf.sha256));
    assert!(
        s.artifacts().has(&in_rec.sha256) && s.artifacts().has(&fref.sha256),
        "referenced artifact pruned"
    );
    r(&s, |tx| {
        assert!(
            matches!(
                tx.get_artifact_meta(&rf.sha256),
                Err(StoreError::NotFound(_))
            ),
            "index not pruned"
        );
        let refs = tx.referenced_artifacts()?;
        assert!(refs.contains(&in_rec.sha256) && refs.contains(&fref.sha256));
        Ok(())
    });
}

#[test]
fn prune_removes_stale_temp_files() {
    let (s, d) = open_test();
    let tmp = d.path().join(ARTIFACTS_DIR).join(".tmp-stale");
    std::fs::write(&tmp, b"x").unwrap();
    s.artifacts()
        .prune(OffsetDateTime::now_utc() - Duration::hours(1), |_| false)
        .unwrap();
    assert!(tmp.exists(), "young temp file removed");
    s.artifacts()
        .prune(OffsetDateTime::now_utc() + Duration::hours(1), |_| false)
        .unwrap();
    assert!(!tmp.exists(), "stale temp file kept");
}

fn populate(s: &Store) -> ArtifactRef {
    let rf = s
        .put_artifact("a.txt", "text/plain", b"artifact body")
        .unwrap();
    seed_exec(s);
    w(s, |tx| {
        let data = json!({"log": rf});
        tx.create_record(
            rec("obj_1", Kind::Objective, "obj_1", "", "active", data),
            "user",
            "r1",
        )?;
        tx.update_record("obj_1", Some(1), "paused", None, "user", "r2")?;
        tx.put_receipt("r2", "user", "h", r#"{"ok":true}"#)?;
        tx.advance_cursor("asg_1", "obj_1", 99)?;
        let mut j = job("job_1", "k", GO_ZERO);
        j.max_attempts = 2;
        tx.insert_job(&j)?;
        Ok(())
    });
    rf
}

fn verify_populated(s: &Store, rf: &ArtifactRef) {
    r(s, |tx| {
        let rc = tx.get_record("obj_1")?;
        assert_eq!(rc.rev, 2);
        assert_eq!(rc.state, "paused");
        assert_eq!(tx.revisions("obj_1")?.len(), 2);
        assert_eq!(tx.max_seq()?, 2);
        assert!(tx.get_receipt("r2")?.is_some());
        assert_eq!(tx.get_cursor("asg_1")?.unwrap().last_seq, 2);
        assert_eq!(tx.get_job("job_1")?.max_attempts, 2);
        assert_eq!(tx.get_assignment("asg_1")?.session_id, "");
        tx.get_artifact_meta(&rf.sha256)?;
        Ok(())
    });
    assert_eq!(s.artifacts().get(&rf.sha256).unwrap(), b"artifact body");
}

#[test]
fn reopen_retains_everything() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), Arc::new(accord_core::SystemClock)).unwrap();
    let rf = populate(&s);
    s.close().unwrap();
    let s2 = Store::open(dir.path(), Arc::new(accord_core::SystemClock)).unwrap();
    verify_populated(&s2, &rf);
    // Seq continues after restart.
    let seq = w(&s2, |tx| {
        tx.append_event(&ev(
            EventType::ServiceStarted.as_str(),
            "coordinator",
            "",
            None,
        ))
    });
    assert_eq!(seq, 3);
}

#[test]
fn backup_restorable() {
    let (s, _d) = open_test();
    let rf = populate(&s);
    let parent = tempfile::tempdir().unwrap();
    let dest = parent
        .path()
        .join(backup_dir_name(OffsetDateTime::now_utc()));
    let info = s.backup_managed(&dest).unwrap();
    assert!(info.db_bytes > 0);
    assert_eq!(info.artifacts, 1);
    assert!(
        s.backup(&dest).is_err(),
        "backup into non-empty dir succeeded"
    );
    // Writes after the backup don't show up in it.
    w(&s, |tx| {
        tx.update_record("obj_1", Some(2), "active", None, "user", "r3")
    });
    let b = Store::open(&dest, Arc::new(accord_core::SystemClock)).unwrap();
    verify_populated(&b, &rf);
    drop(b);

    let interrupted = parent.path().join("99991231T000000.000Z");
    std::fs::create_dir(&interrupted).unwrap();
    std::fs::write(interrupted.join(DB_FILE), b"incomplete").unwrap();
    // prune_backups keeps the newest N.
    for name in ["20260101T000000.000Z", "20260102T000000.000Z"] {
        s.backup_managed(parent.path().join(name)).unwrap();
    }
    std::fs::create_dir(parent.path().join("not-a-backup")).unwrap();
    let removed = prune_backups(parent.path(), 1).unwrap();
    assert_eq!(removed.len(), 2, "{removed:?}");
    assert!(dest.exists(), "newest backup removed");
    assert!(interrupted.exists());
    assert!(
        parent.path().join("not-a-backup").exists(),
        "non-backup removed"
    );
    assert!(prune_backups(parent.path(), 1).unwrap().is_empty());
    assert!(
        prune_backups(parent.path().join("missing"), 0)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn backup_dir_names_sort() {
    assert_eq!(
        backup_dir_name(datetime!(2026-12-13 10:15:00.123456 UTC)),
        "20261213T101500.123Z"
    );
    assert_eq!(
        backup_dir_name(datetime!(2026-12-13 12:15:00 +02:00)),
        "20261213T101500.000Z"
    );
    assert!(
        backup_dir_name(datetime!(2026-01-01 00:00:00.5 UTC))
            > backup_dir_name(datetime!(2026-01-01 00:00:00.25 UTC))
    );
}

#[test]
fn concurrent_writers_and_readers() {
    let (s, _d) = open_test();
    const WORKERS: usize = 8;
    const PER: usize = 25;
    let mut handles = Vec::new();
    for wk in 0..WORKERS {
        let sw = s.clone();
        handles.push(thread::spawn(move || {
            for i in 0..PER {
                sw.write(|tx| {
                    let id = format!("obj_{wk}_{i}");
                    tx.create_record(obj_rec(&id), "user", &id)?;
                    tx.advance_cursor(&format!("c{wk}"), "", 1 << 40)
                })
                .unwrap();
            }
        }));
        let sr = s.clone();
        handles.push(thread::spawn(move || {
            for _ in 0..PER {
                sr.read(|tx| tx.events_after("", 0, 50)).unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    r(&s, |tx| {
        assert_eq!(tx.max_seq()?, (WORKERS * PER) as i64);
        Ok(())
    });
}

#[test]
fn time_format_sortable() {
    let a = fmt_time(datetime!(2026-01-01 00:00:00 UTC));
    let b = fmt_time(datetime!(2026-01-01 00:00:00.000000500 UTC));
    assert!(a < b, "{a} !< {b}");
    let p = parse_time(&b).unwrap();
    assert_eq!(p.nanosecond(), 500);
    assert_eq!(parse_time("").unwrap(), GO_ZERO);
    assert_eq!(parse_time_opt("").unwrap(), None);
    assert_eq!(fmt_time_opt(None), "");
    assert_eq!(fmt_time_opt(Some(GO_ZERO)), "");
    assert_eq!(fmt_time(GO_ZERO), "0001-01-01T00:00:00.000000000Z");
    assert_eq!(parse_time(&fmt_time(GO_ZERO)).unwrap(), GO_ZERO);
}

#[cfg(unix)]
fn mode(p: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()))
        .permissions()
        .mode()
        & 0o777
}

#[cfg(unix)]
#[test]
fn database_backup_and_artifact_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(DB_FILE);
    // A database left 0644 by an older build is tightened on open.
    std::fs::write(&db, b"").unwrap();
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
    let s = Store::open(dir.path(), Arc::new(accord_core::SystemClock)).unwrap();
    let rf = s
        .put_artifact("a.txt", "text/plain", b"private body")
        .unwrap();
    w(&s, |tx| {
        tx.create_record(obj_rec("obj_1"), "user", "r1").map(|_| ())
    });
    for suffix in ["", "-wal", "-shm"] {
        let p = dir.path().join(format!("{DB_FILE}{suffix}"));
        assert_eq!(mode(&p), 0o600, "{}", p.display());
    }
    assert_eq!(mode(&s.artifacts().path(&rf.sha256).unwrap()), 0o600);
    let dest = dir.path().join("backups").join("b1");
    s.backup(&dest).unwrap();
    assert_eq!(mode(&dest.join(DB_FILE)), 0o600, "backup database");
    let copied = dest
        .join(ARTIFACTS_DIR)
        .join(&rf.sha256[..2])
        .join(&rf.sha256);
    assert_eq!(mode(&copied), 0o600, "backup artifact");
    // The backup opens.
    drop(s);
    let b = Store::open(&dest, Arc::new(accord_core::SystemClock)).unwrap();
    r(&b, |tx| {
        tx.get_record("obj_1")?;
        Ok(())
    });
}
