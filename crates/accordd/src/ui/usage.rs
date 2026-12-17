//! Read-only activity for the authenticated UI. Never return worker sessions,
//! credentials, raw logs or launch configuration.
use accord_core::{Kind, timefmt::format_rfc3339};
use accord_store::{ReadTx, Result, StoreError};
use serde_json::{Value, json};

pub(super) fn read(tx: &ReadTx<'_>, objective: Option<&str>, after: i64) -> Result<Value> {
    let Some(id) = objective else {
        let mut rows = tx.list_objectives()?;
        rows.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
        return Ok(Value::Array(
            rows.into_iter()
                .map(|r| {
                    json!({
                        "id": r.id, "title": r.data["title"], "state": r.state,
                        "phase": r.data["phase"], "phase_id": r.data["phase_id"], "plan": r.data["plan"]["resolved"]["plan"],
                        "updated": format_rfc3339(r.updated_at),
                    })
                })
                .collect(),
        ));
    };
    if id.is_empty() || tx.get_record(id)?.kind != Kind::Objective {
        return Err(StoreError::NotFound("objective".into()));
    }
    let (events, more) = tx.events_after(id, after, 100)?;
    let mut rows = Vec::with_capacity(events.len());
    for mut event in events {
        // Scheduler events also carry private session and lease metadata.
        if let Some(Value::Object(payload)) = &mut event.payload {
            payload.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "kind"
                        | "key"
                        | "state"
                        | "job_id"
                        | "assignment_id"
                        | "subject_id"
                        | "subject_rev"
                        | "round"
                        | "agent"
                        | "model"
                        | "provider"
                        | "persona"
                        | "attempt_id"
                        | "n"
                        | "note"
                        | "reason"
                        | "why"
                        | "commit"
                        | "changes"
                        | "records"
                        | "jobs"
                        | "from"
                        | "to"
                        | "phase"
                        | "verdict"
                        | "target"
                )
            });
        }
        let mut row =
            serde_json::to_value(&event).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        if matches!(
            event.event_type.as_str(),
            "record.created" | "record.updated"
        ) {
            let mut data = tx.get_revision(&event.record_id, event.record_rev)?.data;
            if event.record_id == id {
                // Do not include environment overrides or resolved launch settings.
                let phases = data["plan"]["resolved"]["phases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| json!({"id":p["id"],"kind":p["kind"]}))
                    .collect::<Vec<_>>();
                data = json!({"phases":phases, "title":data["title"],"description":data["description"],
                    "phase":data["phase"],"phase_id":data["phase_id"],"status_reason":data["status_reason"],
                    "readiness":data["readiness"],"plan":data["plan"]["resolved"]["plan"],
                    "decision_id":data["plan"]["decision_id"]});
            }
            row["data"] = data;
        }
        rows.push(row);
    }
    let mut page = json!({"more":more});
    page["events"] = Value::Array(rows);
    if after == 0 {
        let (attempts, cost) = tx.objective_usage(id)?;
        page["attempts"] = json!(attempts);
        page["cost"] = json!(cost);
        page["agents"] = Value::Array(tx.list_assignments(id)?.into_iter().map(|a| json!({
            "id":a.id,"agent":a.agent,"persona":a.persona,"model":a.model,"provider":a.provider,
            "attempts":a.attempts,"cost":a.cost_usd
        })).collect());
        page["jobs"] = Value::Array(
            tx.list_jobs(id)?
                .into_iter()
                .map(|j| {
                    json!({
                        "id":j.id,"assignment_id":j.assignment_id,"kind":j.kind,"subject_id":j.subject_id,
                        "requests":j.input.as_ref().and_then(|input|input.get("requests")).and_then(Value::as_array)
                            .map(|ids|ids.iter().filter_map(Value::as_str).collect::<Vec<_>>()),
                        "phase":accord_engine::plan::job_phase_id(j.input.as_ref()),
                        "phase_kind":accord_engine::plan::job_role(j.kind).map(|(kind,_)|kind),
                        "handoff":j.input.as_ref().and_then(|input| input.get("task_handoff"))
                    })
                })
                .collect(),
        );
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use accord_core::{Record, SystemClock, timefmt::GO_ZERO};
    use std::sync::Arc;

    #[test]
    fn history_is_scoped_paginated_and_preserves_original_exchanges() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let store = accord_store::Store::open(dir.path(), Arc::new(SystemClock))?;
        store.write(|tx| -> Result<()> {
            for id in ["first", "second"] {
                tx.create_record(
                    Record {
                        id: id.into(),
                        objective_id: id.into(),
                        kind: Kind::Objective,
                        key: String::new(),
                        rev: 0,
                        state: "active".into(),
                        data: json!({"title":id, "overrides":{"secret":"hidden"}}),
                        created_at: GO_ZERO,
                        updated_at: GO_ZERO,
                        updated_by: String::new(),
                    },
                    "user",
                    "create",
                )?;
            }
            tx.create_record(
                Record {
                    id: "ask".into(),
                    objective_id: "first".into(),
                    kind: Kind::Consultation,
                    key: String::new(),
                    rev: 0,
                    state: "open".into(),
                    data: json!({"question":"Which format?"}),
                    created_at: GO_ZERO,
                    updated_at: GO_ZERO,
                    updated_by: String::new(),
                },
                "author",
                "ask",
            )?;
            tx.update_record(
                "ask",
                Some(1),
                "answered",
                Some(&json!({"question":"Which format?", "answer":"CSV"})),
                "reviewer",
                "reply",
            )?;
            for _ in 0..98 {
                tx.append_event(&accord_core::Event {
                    seq: 0,
                    objective_id: "first".into(),
                    event_type: "job.started".into(),
                    record_id: String::new(),
                    record_rev: 0,
                    actor: "scheduler".into(),
                    request_id: String::new(),
                    payload: Some(json!({"session_id":"hidden","job_id":"job"})),
                    at: GO_ZERO,
                })?;
            }
            Ok(())
        })?;
        store.read(|tx| -> Result<()> {
            let index = read(tx, None, 0)?;
            assert_eq!(index.as_array().unwrap().len(), 2);
            let page = read(tx, Some("first"), 0)?;
            assert!(!page.to_string().contains("hidden"));
            assert!(!page.to_string().contains("second"));
            assert_eq!(page["events"][1]["data"]["question"], "Which format?");
            assert!(page["events"][1]["data"].get("answer").is_none());
            assert_eq!(page["events"][2]["data"]["answer"], "CSV");
            assert_eq!(page["more"], true);
            let next = read(
                tx,
                Some("first"),
                page["events"][99]["seq"].as_i64().unwrap(),
            )?;
            assert_eq!(next["events"].as_array().unwrap().len(), 1);
            assert_eq!(next["more"], false);
            assert!(read(tx, Some("ask"), 0).is_err());
            Ok(())
        })
    }
}
