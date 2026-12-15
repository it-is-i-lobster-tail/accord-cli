//! Read-only service calls, plus artifact upload, backup and artifact
//! retention. Each read runs in one read
//! transaction, re-validates the caller's identity inside it, and never
//! schedules work. Uploads also index the blob and its objective.

use std::path::PathBuf;

use accord_core::record::ArtifactRef;
use accord_core::service::{
    Activity, BackupResult, GetRecordRequest, PutArtifactRequest, RecordWithHistory, Snapshot,
    SnapshotRequest, Status, ViewRequest,
};
use accord_core::{Error, Identity, JobState, Record, Result};
use serde_json::Value;

use crate::events::require_objective;
use crate::permission::{own_objective, resolve};
use crate::wtx::load_board;
use crate::{Inner, validation};

pub(crate) fn snapshot(inner: &Inner, who: &Identity, req: SnapshotRequest) -> Result<Snapshot> {
    crate::permission::check_current(inner, who)?;
    inner.store.read(|tx| {
        let agent = resolve(tx, who, &inner.instance)?;
        crate::permission::viewer_objective(tx, who, &req.objective_id)?;
        own_objective(agent.as_ref(), &req.objective_id)?;
        require_objective(tx, &req.objective_id)?;
        Ok(Snapshot {
            objective_id: req.objective_id.clone(),
            records: tx.list_records(&req.objective_id, &req.kinds)?,
            assignments: tx.list_assignments(&req.objective_id)?,
            jobs: tx.list_jobs(&req.objective_id)?,
            cursor: tx.max_seq()?,
        })
    })
}

pub(crate) fn view(inner: &Inner, who: &Identity, req: ViewRequest) -> Result<Value> {
    crate::permission::check_current(inner, who)?;
    inner.store.read(|tx| {
        let agent = resolve(tx, who, &inner.instance)?;
        crate::permission::viewer_objective(tx, who, &req.objective_id)?;
        own_objective(agent.as_ref(), &req.objective_id)?;
        require_objective(tx, &req.objective_id)?;
        let b = load_board(tx, inner, &req.objective_id, true)?;
        b.view(req.view).to_value()
    })
}

pub(crate) fn list_objectives(inner: &Inner, who: &Identity) -> Result<Vec<Record>> {
    crate::permission::check_current(inner, who)?;
    inner.store.read(|tx| {
        let agent = resolve(tx, who, &inner.instance)?;
        if let Some(repo) = who.viewer().and_then(|v| v.repository()) {
            return Ok(tx.repository_objectives(repo)?);
        }
        Ok(tx
            .list_objectives()?
            .into_iter()
            .filter(|r| {
                agent
                    .as_ref()
                    .is_none_or(|a| a.assignment.objective_id == r.id)
            })
            .collect())
    })
}

pub(crate) fn get_record(
    inner: &Inner,
    who: &Identity,
    req: GetRecordRequest,
) -> Result<RecordWithHistory> {
    crate::permission::check_current(inner, who)?;
    inner.store.read(|tx| {
        let agent = resolve(tx, who, &inner.instance)?;
        let record = tx.get_record(&req.id)?;
        crate::permission::viewer_objective(tx, who, &record.objective_id)?;
        own_objective(agent.as_ref(), &record.objective_id)?;
        let revisions = if req.history {
            tx.revisions(&record.id)?
        } else {
            Vec::new()
        };
        Ok(RecordWithHistory { record, revisions })
    })
}

pub(crate) fn inbox_board(
    inner: &Inner,
    who: &Identity,
    objective_id: &str,
    include_closed: bool,
) -> Result<Option<accord_board::Board>> {
    crate::permission::check_current(inner, who)?;
    inner.store.read(|tx| {
        let agent = resolve(tx, who, &inner.instance)?;
        crate::permission::viewer_objective(tx, who, objective_id)?;
        own_objective(agent.as_ref(), objective_id)?;
        let objective = require_objective(tx, objective_id)?;
        let records = tx.inbox_records(objective_id, include_closed)?;
        if records.is_empty() {
            return Ok(None);
        }
        let plan = crate::plan::objective_plan(&objective.decode()?, &inner.legacy_plan)?;
        accord_board::Board::load(accord_board::State {
            objective,
            records,
            jobs: tx.inbox_jobs(objective_id, include_closed)?,
            assignments: Vec::new(),
            attempts: Vec::new(),
            cursor: tx.max_seq()?,
            verification_env: Default::default(),
            limits: Default::default(),
            plan,
        })
        .map(Some)
    })
}

pub(crate) fn activity(inner: &Inner, who: &Identity, objective_id: &str) -> Result<Activity> {
    crate::permission::check_current(inner, who)?;
    inner.store.read(|tx| {
        let agent = resolve(tx, who, &inner.instance)?;
        crate::permission::viewer_objective(tx, who, objective_id)?;
        own_objective(agent.as_ref(), objective_id)?;
        require_objective(tx, objective_id)?;
        Ok(Activity {
            assignments: tx.list_assignments(objective_id)?,
            jobs: tx.list_jobs(objective_id)?,
            attempts: tx.list_objective_attempts(objective_id)?,
        })
    })
}

pub(crate) fn put_artifact(
    inner: &Inner,
    who: &Identity,
    req: PutArtifactRequest,
) -> Result<ArtifactRef> {
    crate::permission::check_write(who)?;
    inner
        .store
        .read(|tx| resolve(tx, who, &inner.instance).map(|_| ()))?;
    if validation::blank(&req.name) {
        return Err(Error::invalid("artifact name is required"));
    }
    let artifact = inner
        .store
        .artifacts()
        .put(&req.name, &req.media_type, &req.content)?;
    inner.store.write(|tx| -> Result<()> {
        resolve(tx, who, &inner.instance)?;
        tx.put_artifact_meta(&artifact)?;
        if let Some(obj) = who.objective_id() {
            let key = upload_key(obj, &artifact.sha256);
            let mut local = artifact.clone();
            if let Some(prior) = tx.get_meta(&key)?.and_then(|s| upload_ref(&s)) {
                local.retain_common_metadata(&prior);
            }
            let encoded = serde_json::to_string(&local)
                .map_err(|e| Error::internal(format!("encode artifact upload: {e}")))?;
            tx.set_meta(&key, &encoded)?;
        }
        Ok(())
    })?;
    Ok(artifact)
}

fn upload_key(objective: &str, sha: &str) -> String {
    format!("engine.upload.{objective}.{sha}")
}

// Legacy uploads stored just "1". They still authorize the bytes, but
// provide no evidence for displaying the first uploader's filename.
fn upload_ref(value: &str) -> Option<ArtifactRef> {
    serde_json::from_str(value).ok()
}

/// Workers must have uploaded the bytes within the objective or be using
/// evidence already entrusted to that objective. Enforce this before a
/// reference enters permanent history as well as before sending the data.
pub(crate) fn require_artifact(
    tx: &accord_store::ReadTx<'_>,
    objective: Option<&str>,
    sha: &str,
) -> Result<()> {
    if let Some(obj) = objective
        && tx.get_meta(&upload_key(obj, sha))?.is_none()
        && !tx.artifact_in_objective(obj, sha)?
    {
        return Err(Error::not_found(
            "artifact is not available to this objective",
        ));
    }
    tx.get_artifact_meta(sha)?;
    Ok(())
}

pub(crate) fn get_artifact(
    inner: &Inner,
    who: &Identity,
    sha256: &str,
) -> Result<(Vec<u8>, ArtifactRef)> {
    crate::permission::check_current(inner, who)?;
    let mut meta = inner.store.read(|tx| -> Result<ArtifactRef> {
        resolve(tx, who, &inner.instance)?;
        if let Some(repo) = who.viewer().and_then(|v| v.repository()) {
            return tx
                .repository_artifact(repo, sha256)?
                .ok_or_else(|| Error::not_found("artifact unavailable"));
        }
        if let Some(obj) = who.objective_id() {
            let upload = tx.get_meta(&upload_key(obj, sha256))?;
            let reference = tx.objective_artifact(obj, sha256)?;
            if reference.is_none() && upload.is_none() {
                return Err(Error::not_found(
                    "artifact is not available to this objective",
                ));
            }
            tx.get_artifact_meta(sha256)?; // Require an indexed blob, never its global labels.
            return Ok(match (reference, upload.as_deref().and_then(upload_ref)) {
                (Some(mut meta), Some(upload)) => {
                    meta.retain_common_metadata(&upload);
                    meta
                }
                (reference, upload) => reference.or(upload).unwrap_or_default(),
            });
        }
        Ok(tx.get_artifact_meta(sha256)?)
    })?;
    let bytes = inner.store.artifacts().get(sha256)?;
    meta.sha256 = sha256.to_owned();
    meta.size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
    Ok((bytes, meta))
}

pub(crate) fn status(inner: &Inner, who: &Identity) -> Result<Status> {
    crate::permission::check_current(inner, who)?;
    if who.viewer().is_some_and(|v| v.repository().is_some()) {
        return Err(Error::forbidden("service status outside client grant"));
    }
    let info = inner
        .sched_info
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let started = inner
        .started
        .replace_nanosecond(0)
        .unwrap_or(inner.started)
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|e| Error::internal(format!("format time: {e}")))?;
    let mut st = Status {
        version: inner.version.clone(),
        instance: inner.instance.clone(),
        data_dir: inner.data_dir.display().to_string(),
        started_at: started,
        ..Default::default()
    };
    if let Some(f) = &info {
        (st.scheduler_on, st.running_jobs) = f();
    }
    inner.store.read(|tx| -> Result<()> {
        resolve(tx, who, &inner.instance)?;
        st.queued_jobs = tx.count_jobs(Some(JobState::Queued))?;
        if info.is_none() {
            st.running_jobs = tx.count_jobs(Some(JobState::Running))?;
        }
        st.open_questions = tx.count_open_questions()?;
        st.last_event_seq = tx.max_seq()?;
        Ok(())
    })?;
    Ok(st)
}

pub(crate) fn backup(inner: &Inner, who: &Identity, dest_dir: &str) -> Result<BackupResult> {
    if !who.is_user() {
        return Err(Error::forbidden("backups are user only"));
    }
    let _guard = inner
        .backup_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let parent = inner.data_dir.join("backups");
    let dest: PathBuf = if dest_dir.is_empty() {
        parent.join(accord_store::backup_dir_name(inner.clock.now()))
    } else {
        PathBuf::from(dest_dir)
    };
    let abs = std::path::absolute(&dest).map_err(|e| Error::invalid(e.to_string()))?;
    accord_core::storage::check(&abs)?;
    let info = if dest_dir.is_empty() {
        inner.store.backup_managed(&abs)
    } else {
        inner.store.backup(&abs)
    }
    .map_err(|e| Error::internal(e.to_string()))?;
    let keep = usize::try_from(inner.cfg.retention.keep_backups).unwrap_or(0);
    if keep > 0
        && dest_dir.is_empty()
        && let Err(e) = accord_store::prune_backups_preserving(&parent, keep, abs.file_name())
    {
        tracing::warn!(error = %e, "engine: prune backups");
    }
    Ok(BackupResult {
        dir: abs.display().to_string(),
        db_bytes: i64::try_from(info.db_bytes).unwrap_or(i64::MAX),
        artifacts: i64::try_from(info.artifacts).unwrap_or(i64::MAX),
    })
}

pub(crate) fn prune_artifacts(inner: &Inner) -> Result<usize> {
    let days = inner.cfg.retention.artifact_days;
    if days <= 0 {
        return Ok(0);
    }
    let cutoff = inner.clock.now() - time::Duration::days(days);
    let n = inner
        .store
        .prune_artifacts(cutoff)
        .map_err(|e| Error::internal(format!("prune artifacts: {e}")))?;
    if n > 0 {
        tracing::info!(
            deleted = n,
            artifact_days = days,
            "pruned unreferenced artifacts"
        );
    }
    Ok(n)
}
