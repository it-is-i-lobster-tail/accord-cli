//! Records and revisions.

use accord_core::{EventType, Kind, Record, Revision};
use rusqlite::Row;
use serde_json::Value;

use crate::{
    ReadTx, Result, StoreError, WriteTx, col_enum, col_time, fmt_time, parse_json, to_json,
};

const RECORD_COLS: &str =
    "id, kind, objective_id, key, rev, state, data, created_at, updated_at, updated_by";

// Keep the literal predicate aligned with the partial index in schema.sql.
pub(crate) const COUNT_OPEN_QUESTIONS: &str =
    "SELECT COUNT(*) FROM records WHERE kind = 'question' AND state = 'open'";

fn scan_record(r: &Row<'_>) -> Result<Record> {
    let id: String = r.get(0)?;
    let key: Option<String> = r.get(3)?;
    let data: String = r.get(6)?;
    let mut record = Record {
        kind: col_enum(r, 1)?,
        objective_id: r.get(2)?,
        key: key.unwrap_or_default(),
        rev: r.get(4)?,
        state: r.get(5)?,
        data: parse_json(&data, &format!("record {id} data"))?,
        created_at: col_time(r, 7)?,
        updated_at: col_time(r, 8)?,
        updated_by: r.get(9)?,
        id,
    };
    record.normalize_legacy_candidate();
    Ok(record)
}

/// Empty (`null`) data is stored as `{}`.
fn norm_data(data: &Value) -> Value {
    if data.is_null() {
        Value::Object(Default::default())
    } else {
        data.clone()
    }
}

const SELECT_REVISIONS: &str = "SELECT v.record_id, v.rev, v.state, v.data, v.actor, v.request_id,
    v.event_seq, v.created_at, r.kind FROM revisions v JOIN records r ON v.record_id = r.id";

fn scan_revision(r: &Row<'_>) -> Result<Revision> {
    let record_id: String = r.get(0)?;
    let rev: i64 = r.get(1)?;
    let data: String = r.get(3)?;
    let mut revision = Revision {
        state: r.get(2)?,
        data: parse_json(&data, &format!("revision {record_id}@{rev} data"))?,
        actor: r.get(4)?,
        request_id: r.get(5)?,
        event_seq: r.get(6)?,
        created_at: col_time(r, 7)?,
        record_id,
        rev,
    };
    if col_enum::<Kind>(r, 8)? == Kind::Candidate {
        accord_core::record::Candidate::normalize_legacy_build(
            &mut revision.state,
            &mut revision.data,
        );
    }
    Ok(revision)
}

impl ReadTx<'_> {
    /// The service-wide count of open question records, including merged children.
    pub fn count_open_questions(&self) -> Result<i64> {
        Ok(self
            .conn
            .prepare_cached(COUNT_OPEN_QUESTIONS)?
            .query_row([], |row| row.get(0))?)
    }

    /// The current record `id`, or [`StoreError::NotFound`].
    pub fn get_record(&self, id: &str) -> Result<Record> {
        self.query_one(
            &format!("SELECT {RECORD_COLS} FROM records WHERE id = ?1"),
            [id],
            scan_record,
        )?
        .ok_or_else(|| StoreError::NotFound(format!("record {id}")))
    }

    /// The record with natural key (`objective_id`, `kind`, `key`), or
    /// [`StoreError::NotFound`].
    pub fn get_record_by_key(&self, objective_id: &str, kind: Kind, key: &str) -> Result<Record> {
        self.query_one(
            &format!(
                "SELECT {RECORD_COLS} FROM records WHERE objective_id = ?1 AND kind = ?2 AND key = ?3"
            ),
            [objective_id, kind.as_str(), key],
            scan_record,
        )?
        .ok_or_else(|| StoreError::NotFound(format!("record key {objective_id}/{kind}/{key}")))
    }

    /// The current records of `objective_id` (`""` = all objectives),
    /// restricted to `kinds` unless empty, ordered by (created_at, id).
    pub fn list_records(&self, objective_id: &str, kinds: &[Kind]) -> Result<Vec<Record>> {
        let mut wh: Vec<String> = Vec::new();
        let mut args: Vec<&str> = Vec::new();
        if !objective_id.is_empty() {
            args.push(objective_id);
            wh.push(format!("objective_id = ?{}", args.len()));
        }
        if !kinds.is_empty() {
            let mut ph = Vec::with_capacity(kinds.len());
            for k in kinds {
                args.push(k.as_str());
                ph.push(format!("?{}", args.len()));
            }
            wh.push(format!("kind IN ({})", ph.join(",")));
        }
        let mut q = format!("SELECT {RECORD_COLS} FROM records");
        if !wh.is_empty() {
            q.push_str(" WHERE ");
            q.push_str(&wh.join(" AND "));
        }
        q.push_str(" ORDER BY created_at, id");
        self.query_all(&q, rusqlite::params_from_iter(args), scan_record)
    }

    /// Only the questions and manager context needed to replay inbox groups.
    pub fn inbox_records(&self, objective_id: &str, include_closed: bool) -> Result<Vec<Record>> {
        let filter = if include_closed {
            ""
        } else {
            "AND state = 'open'"
        };
        let mut records = self.query_all(
            &format!(
                "SELECT {RECORD_COLS} FROM records
                WHERE objective_id = ?1 AND kind = 'question' {filter}"
            ),
            [objective_id],
            scan_record,
        )?;
        if records.is_empty() {
            return Ok(records);
        }
        // A now-closed parent may have taken a duplicate from another parent.
        // Keep those relationships when replaying context notes in Board::inbox.
        let history = if include_closed {
            String::new()
        } else {
            format!("UNION ALL SELECT {RECORD_COLS} FROM records WHERE objective_id = ?1 AND kind = 'question'
             AND state != 'open' AND id IN (
                 SELECT json_extract(data, '$.target') FROM context_notes
                 UNION SELECT item.value FROM context_notes c, json_each(c.data, '$.merges') item)")
        };
        records.extend(self.query_all(
            &format!(
                "WITH context_notes AS (SELECT {RECORD_COLS} FROM records WHERE objective_id = ?1
                AND kind = 'manager_note' AND json_extract(data, '$.kind') = 'context')
                SELECT {RECORD_COLS} FROM context_notes {history}"
            ),
            [objective_id],
            scan_record,
        )?);
        Ok(records)
    }

    /// All objective records ordered by (created_at, id).
    pub fn list_objectives(&self) -> Result<Vec<Record>> {
        self.query_all(
            &format!("SELECT {RECORD_COLS} FROM records WHERE kind = ?1 ORDER BY created_at, id"),
            [Kind::Objective.as_str()],
            scan_record,
        )
    }

    /// Objectives with a durable pin for this checkout.
    pub fn repository_objectives(&self, repository: &str) -> Result<Vec<Record>> {
        self.query_all(
            &format!(
                "SELECT {RECORD_COLS} FROM records WHERE kind = 'objective'
                     AND EXISTS(SELECT 1 FROM meta WHERE key = 'engine.repository.' || records.id
                                AND value = ?1) ORDER BY created_at, id"
            ),
            [repository],
            scan_record,
        )
    }

    /// Every revision of `record_id` in rev order (empty if the record does
    /// not exist).
    pub fn revisions(&self, record_id: &str) -> Result<Vec<Revision>> {
        self.query_all(
            &format!("{SELECT_REVISIONS} WHERE v.record_id = ?1 ORDER BY v.rev"),
            [record_id],
            scan_revision,
        )
    }

    /// Revision `rev` of record `id`, or [`StoreError::NotFound`].
    pub fn get_revision(&self, id: &str, rev: i64) -> Result<Revision> {
        self.query_one(
            &format!("{SELECT_REVISIONS} WHERE v.record_id = ?1 AND v.rev = ?2"),
            (id, rev),
            scan_revision,
        )?
        .ok_or_else(|| StoreError::NotFound(format!("revision {id}@{rev}")))
    }
}

impl WriteTx<'_> {
    /// Inserts `rec` at rev 1 together with its revision row and a
    /// `record.created` event, atomically (within this transaction).
    /// Required: `id`, `objective_id` (an objective record's is its own ID)
    /// and `state`. `null` data is stored as `{}`. `rev`, `created_at`,
    /// `updated_at` and `updated_by` are set by the store (`updated_by =
    /// actor`). Returns the stored record and the event seq.
    ///
    /// Returns [`StoreError::Exists`] if the ID, or a non-empty (objective,
    /// kind, key), exists.
    pub fn create_record(
        &mut self,
        rec: Record,
        actor: &str,
        request_id: &str,
    ) -> Result<(Record, i64)> {
        if rec.id.is_empty() || rec.objective_id.is_empty() || rec.state.is_empty() {
            return Err(StoreError::Invalid(
                "create_record: id, kind, objective_id and state are required".into(),
            ));
        }
        let mut rec = rec;
        rec.data = norm_data(&rec.data);
        let data = to_json(&rec.data)?;
        let n: i64 = self
            .query_one(
                "SELECT COUNT(*) FROM records WHERE id = ?1",
                [&rec.id],
                |r| Ok(r.get(0)?),
            )?
            .unwrap_or(0);
        if n > 0 {
            return Err(StoreError::Exists(format!("record {}", rec.id)));
        }
        if !rec.key.is_empty() {
            let n: i64 = self
                .query_one(
                    "SELECT COUNT(*) FROM records WHERE objective_id = ?1 AND kind = ?2 AND key = ?3",
                    [rec.objective_id.as_str(), rec.kind.as_str(), rec.key.as_str()],
                    |r| Ok(r.get(0)?),
                )?
                .unwrap_or(0);
            if n > 0 {
                return Err(StoreError::Exists(format!(
                    "record key {}/{}/{}",
                    rec.objective_id, rec.kind, rec.key
                )));
            }
        }
        let now = self.now();
        rec.rev = 1;
        rec.created_at = now;
        rec.updated_at = now;
        rec.updated_by = actor.to_owned();
        let ts = fmt_time(now);
        let key = (!rec.key.is_empty()).then_some(rec.key.as_str());
        self.exec(
            &format!("INSERT INTO records({RECORD_COLS}) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)"),
            rusqlite::params![
                rec.id,
                rec.kind.as_str(),
                rec.objective_id,
                key,
                1i64,
                rec.state,
                data,
                ts,
                ts,
                actor
            ],
        )?;
        let seq = self.write_revision(&rec, &data, EventType::RecordCreated, actor, request_id)?;
        Ok((rec, seq))
    }

    fn write_revision(
        &mut self,
        rec: &Record,
        data: &str,
        ev: EventType,
        actor: &str,
        request_id: &str,
    ) -> Result<i64> {
        let payload = serde_json::json!({"kind": rec.kind, "state": rec.state, "key": rec.key});
        let seq = self.append_event(&accord_core::Event {
            seq: 0,
            objective_id: rec.objective_id.clone(),
            event_type: ev.as_str().to_owned(),
            record_id: rec.id.clone(),
            record_rev: rec.rev,
            actor: actor.to_owned(),
            request_id: request_id.to_owned(),
            payload: Some(payload),
            at: rec.updated_at,
        })?;
        self.exec(
            "INSERT INTO revisions(record_id, rev, state, data, actor, request_id, event_seq, created_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            rusqlite::params![
                rec.id,
                rec.rev,
                rec.state,
                data,
                actor,
                request_id,
                seq,
                fmt_time(rec.updated_at)
            ],
        )?;
        Ok(seq)
    }

    /// Writes rev+1 of record `id` with `state` and `data`, plus a revision
    /// row and a `record.updated` event. An empty `state` keeps the current
    /// state; `None` (or `null`) data keeps the current data. If
    /// `expected_rev` is `Some` and differs from the current rev it returns
    /// [`StoreError::RevConflict`] and changes nothing; `None` skips the
    /// check. Returns [`StoreError::NotFound`] if `id` does not exist.
    /// Returns the new record and the event seq.
    pub fn update_record(
        &mut self,
        id: &str,
        expected_rev: Option<i64>,
        state: &str,
        data: Option<&Value>,
        actor: &str,
        request_id: &str,
    ) -> Result<(Record, i64)> {
        let mut cur = self.get_record(id)?;
        if let Some(exp) = expected_rev
            && exp != cur.rev
        {
            return Err(StoreError::RevConflict {
                id: id.to_owned(),
                expected: exp,
                actual: cur.rev,
            });
        }
        if !state.is_empty() {
            state.clone_into(&mut cur.state);
        }
        if let Some(d) = data
            && !d.is_null()
        {
            cur.data = d.clone();
        }
        let data = to_json(&cur.data)?;
        let now = self.now();
        cur.rev += 1;
        cur.updated_at = now;
        actor.clone_into(&mut cur.updated_by);
        let n = self.exec(
            "UPDATE records SET rev = ?1, state = ?2, data = ?3, updated_at = ?4, updated_by = ?5
             WHERE id = ?6 AND rev = ?7",
            rusqlite::params![
                cur.rev,
                cur.state,
                data,
                fmt_time(now),
                actor,
                id,
                cur.rev - 1
            ],
        )?;
        if n != 1 {
            return Err(StoreError::RevConflict {
                id: id.to_owned(),
                expected: cur.rev - 1,
                actual: -1,
            });
        }
        let seq = self.write_revision(&cur, &data, EventType::RecordUpdated, actor, request_id)?;
        Ok((cur, seq))
    }
}
