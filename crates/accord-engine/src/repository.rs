//! Repository authorization at objective admission and execution.

use std::path::{Path, PathBuf};

use accord_core::record::{Objective, ObjectiveState};
use accord_core::trust::{self, Authorization};
use accord_core::{Actor, Code, Error, JobState, Result};
use accord_store::{ReadTx, WriteTx};

use crate::events::committed;
use crate::wtx::{COORDINATOR, Wtx};
use crate::{Engine, Inner};

fn pin_key(objective: &str) -> String {
    format!("engine.repository.{objective}")
}

pub(crate) fn matches_pin(tx: &ReadTx<'_>, objective: &str, repository: &str) -> Result<bool> {
    Ok(tx.get_meta(&pin_key(objective))?.as_deref() == Some(repository))
}

pub(crate) fn pin(tx: &mut WriteTx<'_>, objective: &str, auth: &Authorization) -> Result<()> {
    let key = pin_key(objective);
    match tx.get_meta(&key)? {
        Some(id) if id != auth.id => Err(replaced()),
        Some(_) => Ok(()),
        None => Ok(tx.set_meta(&key, &auth.id)?),
    }
}

fn replaced() -> Error {
    Error::forbidden(
        "The repository identity for this objective changed. Restore its original checkout or create a new objective for the trusted replacement.",
    )
}

impl Inner {
    pub(crate) fn repository(&self, tx: &ReadTx<'_>, objective: &str) -> Result<Authorization> {
        let obj = tx.get_record(objective)?.decode::<Objective>()?;
        let auth = trust::authorization(&self.data_dir, Path::new(&obj.repo_path))?;
        if tx
            .get_meta(&pin_key(objective))?
            .is_some_and(|id| id != auth.id)
        {
            return Err(replaced());
        }
        Ok(auth)
    }
}

impl Wtx<'_, '_> {
    pub(crate) fn authorize_repository(&mut self) -> Result<()> {
        let auth = self.eng.repository(self.tx, &self.obj_id)?;
        // A database predating repository trust binds to its first local grant.
        pin(self.tx, &self.obj_id, &auth)
    }

    pub(crate) fn pause_for_repository(&mut self, reason: &str) -> Result<()> {
        let (record, _) = self.objective()?;
        if matches!(
            record.state_as::<Objective>()?,
            ObjectiveState::Active | ObjectiveState::Blocked | ObjectiveState::WaitingInput
        ) {
            self.set_objective(Some(ObjectiveState::Paused), COORDINATOR, |o| {
                reason.clone_into(&mut o.status_reason);
            })?;
        }
        // Managers also use the repository. Leave parked agents waiting on
        // their existing questions and supplies.
        for job in self.tx.list_jobs(&self.obj_id)? {
            if job.state == JobState::Queued {
                self.set_job_state(job, JobState::Cancelled, reason)?;
            }
        }
        Ok(())
    }
}

impl Engine {
    /// Rechecks the local grant and this objective's repository identity.
    pub fn authorized_repository(&self, objective: &str) -> Result<PathBuf> {
        self.query(|tx| Ok(self.inner.repository(tx, objective)?.root))
    }

    /// Checks queued work before issuing a worker token. A revoked target
    /// pauses its objective until the operator restores trust and resumes.
    pub fn admit_repository(&self, objective: &str) -> Result<bool> {
        self.inner.write(|tx| {
            if tx
                .get_meta(&format!("engine.restored.{objective}"))?
                .is_some()
            {
                return Ok((false, None));
            }
            let start = tx.max_seq()?;
            match self.inner.repository(tx, objective) {
                Ok(auth) => {
                    pin(tx, objective, &auth)?;
                    Ok((true, None))
                }
                Err(error) if matches!(error.code, Code::Forbidden | Code::Invalid) => {
                    let mut w = Wtx::new(
                        &self.inner,
                        tx,
                        format!("repository:{objective}:{start}"),
                        Actor::coordinator(),
                    );
                    w.obj_id = objective.to_owned();
                    w.pause_for_repository(&error.message)?;
                    Ok((false, committed(tx, start, objective)?))
                }
                Err(error) => Err(error),
            }
        })
    }
}
