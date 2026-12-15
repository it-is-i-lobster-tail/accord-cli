//! Recovery of attempts left behind by crashes and lost leases:
//! running attempts nobody executes become `uncertain`; each uncertain
//! attempt is reconciled before any retry — its terminal report accepted ⇒
//! succeeded, otherwise abandoned (observed worktree effects noted, nothing
//! discarded, the same session resumed on retry).

use accord_core::record::Task;
use accord_core::{Attempt, AttemptState, EventType, JobKind, Result};
use accord_engine::{AttemptOutcome, OutcomeKind};

use crate::workspace::observe_effects;
use crate::{Scheduler, blocking, sched_event};

impl Scheduler {
    /// Marks stale running attempts uncertain, then reconciles every
    /// uncertain attempt. An attempt is stale when it is not in flight here
    /// and (at startup) or (owned by this instance: its executor ended
    /// without closing it) or (its lease has expired). Called with the tick
    /// lock held.
    pub(crate) async fn recover_locked(&self, startup: bool) -> Result<()> {
        let inflight = self.inflight_ids();
        let eng = self.engine.clone();
        let instance = self.instance.clone();
        let now = self.clock.now();
        blocking(move || {
            eng.exec(|tx| {
                for mut a in tx.list_attempts_by_state(AttemptState::Running)? {
                    if inflight.contains(&a.id) {
                        continue;
                    }
                    let reason = if startup && a.owner != instance {
                        format!("owner {} is not running (service restarted)", a.owner)
                    } else if startup || a.owner == instance {
                        "no executor holds this attempt".to_owned()
                    } else if a.lease_expires_at <= now {
                        format!(
                            "lease expired at {}",
                            accord_core::timefmt::format_rfc3339(a.lease_expires_at)
                        )
                    } else {
                        continue;
                    };
                    a.state = AttemptState::Uncertain;
                    tx.update_attempt(&a)?;
                    let obj = tx
                        .get_job(&a.job_id)
                        .map(|j| j.objective_id)
                        .unwrap_or_default();
                    let payload = serde_json::json!({
                        "attempt_id": a.id, "job_id": a.job_id, "owner": a.owner, "reason": reason,
                    });
                    tx.append_event(&sched_event(
                        &obj,
                        EventType::AttemptUncertain,
                        &a.request_id,
                        payload,
                    ))?;
                    tracing::warn!(attempt = %a.id, job = %a.job_id, %reason, "attempt uncertain");
                }
                Ok(())
            })
        })
        .await?;
        let eng = self.engine.clone();
        let uncertain = blocking(move || {
            eng.query(|tx| Ok(tx.list_attempts_by_state(AttemptState::Uncertain)?))
        })
        .await?;
        let mut first_err = None;
        for a in uncertain {
            if let Err(e) = self.reconcile(a.clone()).await {
                tracing::error!(attempt = %a.id, err = %e, "reconcile");
                first_err.get_or_insert(e);
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Decides the fate of an uncertain attempt before any retry.
    async fn reconcile(&self, a: Attempt) -> Result<()> {
        let eng = self.engine.clone();
        let layout = self.layout.clone();
        let owner = layout.logs_dir().join(format!("{}.pgid", a.id));
        // Uncertain attempts occupy the same workspace slot as a live
        // claim. Never reuse it while a process from the old daemon lives.
        let hold = owner.with_extension("interrupted");
        let ownership = accord_provider::worker_ownership(&owner);
        if ownership != accord_provider::WorkerOwnership::Absent {
            if !hold.exists() {
                std::fs::write(&hold, b"worker survived daemon restart").map_err(|e| {
                    accord_core::Error::internal(format!("mark interrupted worker: {e}"))
                })?;
            }
            if ownership == accord_provider::WorkerOwnership::Unknown {
                let reason = format!(
                    "Cannot verify worker ownership at {}. Workspace held. See Work limits and recovery in docs/OPERATIONS.md.",
                    owner.display()
                );
                if a.error != reason {
                    tracing::warn!(attempt = %a.id, %reason);
                    blocking(move || {
                        eng.exec(|tx| {
                            let mut current = tx.get_attempt(&a.id)?;
                            if current.state == AttemptState::Uncertain {
                                current.error = reason;
                                tx.update_attempt(&current)?;
                            }
                            Ok(())
                        })
                    })
                    .await?;
                }
            }
            return Ok(());
        }
        let survived = hold.exists();
        let _ = std::fs::remove_file(owner);
        let decision = blocking(move || {
            let (job, task) = eng.query(|tx| {
                let job = tx.get_job(&a.job_id)?;
                let mut task = None;
                if job.kind == JobKind::Implement {
                    let mut id = job.subject_id.clone();
                    if id.is_empty()
                        && let Ok(asg) = tx.get_assignment(&job.assignment_id)
                    {
                        id = asg.subject_id;
                    }
                    if let Ok(r) = tx.get_record(&id)
                        && let Ok(t) = r.decode::<Task>()
                    {
                        task = Some((r.id, t.base_commit));
                    }
                }
                Ok((job, task))
            })?;
            let terminal = eng.attempt_terminal(&a.id)?;
            let mut out = AttemptOutcome::new(&a.id, OutcomeKind::Succeeded);
            out.session_id.clone_from(&a.session_id);
            out.log.clone_from(&a.log);
            let evidence = match &terminal {
                Some(req) => format!("the attempt's terminal report {req} was accepted"),
                None if survived && job.kind == JobKind::Implement => {
                    out.kind = OutcomeKind::Failed;
                    out.error="The previous worker survived a restart. Inspect the task checkout before authorizing a retry.".to_owned();
                    out.error.clone()
                }
                None => {
                    out.kind = OutcomeKind::Abandoned;
                    let effects = match eng.authorized_repository(&job.objective_id) {
                        Ok(repo) => observe_effects(
                            &layout,
                            &repo,
                            job.kind,
                            &job.objective_id,
                            task.as_ref().map(|(id, b)| (id.as_str(), b.as_str())),
                        ),
                        Err(e) => {
                            out.kind = OutcomeKind::Failed;
                            e.message
                        }
                    };
                    let ev = format!("no terminal report was accepted; {effects}");
                    out.error = format!("attempt reconciled as abandoned: {ev}");
                    ev
                }
            };
            let decision = if out.kind == OutcomeKind::Failed {
                "failed"
            } else if terminal.is_some() {
                "succeeded"
            } else {
                "abandoned"
            };
            eng.exec(|tx| {
                let payload = serde_json::json!({
                    "attempt_id": a.id, "job_id": a.job_id, "decision": decision, "evidence": evidence,
                });
                tx.append_event(&sched_event(
                    &job.objective_id,
                    EventType::AttemptReconciled,
                    &a.request_id,
                    payload,
                ))?;
                Ok(())
            })?;
            tracing::info!(attempt = %a.id, job = %a.job_id, %decision, %evidence, "attempt reconciled");
            eng.finish_attempt(out)?;
            Ok(())
        });
        decision.await?;
        let _ = std::fs::remove_file(hold);
        self.wake();
        Ok(())
    }
}
