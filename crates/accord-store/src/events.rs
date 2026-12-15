//! Events, receipts and cursors.

use accord_core::Event;
use accord_core::timefmt::GO_ZERO;
use rusqlite::Row;

use crate::{ReadTx, Result, StoreError, WriteTx, col_time, fmt_time, parse_json, to_json};

/// Used by [`ReadTx::events_after`] when `limit` is 0.
pub const DEFAULT_EVENTS_LIMIT: usize = 1000;

/// A stored idempotency receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredReceipt {
    /// The actor that made the report.
    pub actor: String,
    /// sha256 over the canonical report content.
    pub content_hash: String,
    /// The receipt, as JSON.
    pub receipt: String,
}

/// A consumer cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    /// The cursor's objective scope (`""` = all objectives).
    pub objective_id: String,
    /// The last event seq the consumer has seen.
    pub last_seq: i64,
}

fn scan_event(r: &Row<'_>) -> Result<Event> {
    let seq: i64 = r.get(0)?;
    let payload: Option<String> = r.get(7)?;
    Ok(Event {
        objective_id: r.get(1)?,
        event_type: r.get(2)?,
        record_id: r.get(3)?,
        record_rev: r.get(4)?,
        actor: r.get(5)?,
        request_id: r.get(6)?,
        payload: payload
            .map(|p| parse_json(&p, &format!("event {seq} payload")))
            .transpose()?,
        at: col_time(r, 8)?,
        seq,
    })
}

fn valid_json(s: &str) -> bool {
    serde_json::from_str::<serde::de::IgnoredAny>(s).is_ok()
}

impl ReadTx<'_> {
    /// The newest event seq visible in this transaction (0 if none).
    pub fn max_seq(&self) -> Result<i64> {
        Ok(self
            .query_one("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| {
                Ok(r.get(0)?)
            })?
            .unwrap_or(0))
    }

    /// Latest event of a given type for one objective, across all raw pages.
    pub fn latest_event_seq(
        &self,
        objective: &str,
        kind: accord_core::EventType,
    ) -> Result<Option<i64>> {
        self.query_one(
            "SELECT seq FROM events WHERE objective_id = ?1 AND type = ?2 ORDER BY seq DESC LIMIT 1",
            [objective, kind.as_str()],
            |row| Ok(row.get(0)?),
        )
    }

    /// Events with seq > `after`, ascending, for `objective_id` (`""` = all
    /// events), at most `limit` (0 means [`DEFAULT_EVENTS_LIMIT`]). The
    /// boolean reports whether further matching events exist beyond the
    /// returned page.
    pub fn events_after(
        &self,
        objective_id: &str,
        after: i64,
        limit: usize,
    ) -> Result<(Vec<Event>, bool)> {
        let limit = if limit == 0 {
            DEFAULT_EVENTS_LIMIT
        } else {
            limit
        };
        let fetch = i64::try_from(limit).unwrap_or(i64::MAX - 1) + 1;
        const COLS: &str =
            "seq, objective_id, type, record_id, record_rev, actor, request_id, payload, at";
        let mut out = if objective_id.is_empty() {
            self.query_all(
                &format!("SELECT {COLS} FROM events WHERE seq > ?1 ORDER BY seq LIMIT ?2"),
                (after, fetch),
                scan_event,
            )?
        } else {
            self.query_all(
                &format!(
                    "SELECT {COLS} FROM events WHERE seq > ?1 AND objective_id = ?2 ORDER BY seq LIMIT ?3"
                ),
                (after, objective_id, fetch),
                scan_event,
            )?
        };
        let more = out.len() > limit;
        out.truncate(limit);
        Ok((out, more))
    }

    /// The receipt for `request_id`, or `None`.
    pub fn get_receipt(&self, request_id: &str) -> Result<Option<StoredReceipt>> {
        self.query_one(
            "SELECT actor, content_hash, receipt FROM receipts WHERE request_id = ?1",
            [request_id],
            |r| {
                Ok(StoredReceipt {
                    actor: r.get(0)?,
                    content_hash: r.get(1)?,
                    receipt: r.get(2)?,
                })
            },
        )
    }

    /// `consumer`'s cursor, or `None`.
    pub fn get_cursor(&self, consumer: &str) -> Result<Option<Cursor>> {
        self.query_one(
            "SELECT objective_id, last_seq FROM cursors WHERE consumer = ?1",
            [consumer],
            |r| {
                Ok(Cursor {
                    objective_id: r.get(0)?,
                    last_seq: r.get(1)?,
                })
            },
        )
    }
}

impl WriteTx<'_> {
    /// Appends `e` to the event log and returns its seq (`e.seq` is
    /// ignored). An `at` of [`GO_ZERO`] is set to the store clock.
    /// `event_type` and `actor` are required.
    pub fn append_event(&mut self, e: &Event) -> Result<i64> {
        if e.event_type.is_empty() || e.actor.is_empty() {
            return Err(StoreError::Invalid(
                "append_event: type and actor are required".into(),
            ));
        }
        let at = if e.at == GO_ZERO { self.now() } else { e.at };
        let payload = e.payload.as_ref().map(to_json).transpose()?;
        self.exec(
            "INSERT INTO events(objective_id, type, record_id, record_rev, actor, request_id, payload, at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            rusqlite::params![
                e.objective_id,
                e.event_type,
                e.record_id,
                e.record_rev,
                e.actor,
                e.request_id,
                payload,
                fmt_time(at)
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Stores the receipt for `request_id`. Returns [`StoreError::Exists`]
    /// if one is already stored (receipts are written once).
    pub fn put_receipt(
        &mut self,
        request_id: &str,
        actor: &str,
        content_hash: &str,
        receipt_json: &str,
    ) -> Result<()> {
        if request_id.is_empty() {
            return Err(StoreError::Invalid("put_receipt: empty request_id".into()));
        }
        if !valid_json(receipt_json) {
            return Err(StoreError::Invalid(
                "put_receipt: receipt is not valid JSON".into(),
            ));
        }
        let n = self.exec(
            "INSERT OR IGNORE INTO receipts(request_id, actor, content_hash, receipt, created_at)
             VALUES(?1,?2,?3,?4,?5)",
            [
                request_id,
                actor,
                content_hash,
                receipt_json,
                &fmt_time(self.now()),
            ],
        )?;
        if n == 0 {
            return Err(StoreError::Exists(format!("receipt {request_id}")));
        }
        Ok(())
    }

    /// Sets `consumer`'s cursor to `max(last, min(seq, max_seq))` and
    /// returns the resulting position. A missing cursor is created with
    /// scope `objective_id` (`""` = all objectives) and last = 0 before
    /// advancing, so `advance_cursor(c, obj, 0)` just ensures the cursor
    /// exists. If the cursor exists with a different scope it returns
    /// [`StoreError::CursorScope`] and changes nothing. Never moves a cursor
    /// backwards.
    pub fn advance_cursor(&mut self, consumer: &str, objective_id: &str, seq: i64) -> Result<i64> {
        if consumer.is_empty() {
            return Err(StoreError::Invalid("advance_cursor: empty consumer".into()));
        }
        let cur = self.get_cursor(consumer)?;
        if let Some(c) = &cur
            && c.objective_id != objective_id
        {
            return Err(StoreError::CursorScope(format!(
                "consumer {consumer} has scope {:?}, not {objective_id:?}",
                c.objective_id
            )));
        }
        let last = cur.as_ref().map_or(0, |c| c.last_seq);
        let newest = self.max_seq()?;
        let next = seq.min(newest).max(last).max(0);
        let now = fmt_time(self.now());
        match cur {
            None => {
                self.exec(
                    "INSERT INTO cursors(consumer, objective_id, last_seq, updated_at) VALUES(?1,?2,?3,?4)",
                    rusqlite::params![consumer, objective_id, next, now],
                )?;
            }
            Some(_) if next != last => {
                self.exec(
                    "UPDATE cursors SET last_seq = ?1, updated_at = ?2 WHERE consumer = ?3",
                    rusqlite::params![next, now, consumer],
                )?;
            }
            Some(_) => {}
        }
        Ok(next)
    }
}
