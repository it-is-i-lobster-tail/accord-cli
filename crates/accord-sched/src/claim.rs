//! Claiming ready jobs within the service-wide concurrency limits and each
//! objective's budgets, the lease heartbeat, and executor start-up.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use accord_core::config::Limits;
use accord_core::record::ObjectiveState;
use accord_core::{
    Assignment, Attempt, AttemptState, Config, EventType, Job, JobKind, JobState, Result, ids,
};
use accord_engine::persona;
use accord_store::{StoreError, WriteTx};
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;

use crate::{Inflight, Scheduler, blocking, sched_event};

/// One attempt created by a claim, with everything the executor needs.
/// The token lives only here, in the executor's memory.
pub(crate) struct Claimed {
    pub(crate) job: Job,
    pub(crate) attempt: Attempt,
    pub(crate) asg: Assignment,
    pub(crate) cfg: Config,
    pub(crate) token: String,
}

struct BudgetHit {
    objective_id: String,
    reason: String,
}

/// The worktree a job uses; two jobs with the same key never run
/// concurrently.
pub(crate) fn workspace_key(j: &Job, asg: &Assignment) -> String {
    let subject = if j.subject_id.is_empty() {
        asg.subject_id.as_str()
    } else {
        j.subject_id.as_str()
    };
    match j.kind {
        JobKind::Implement => format!("task:{subject}"),
        JobKind::Review => format!("review:{subject}"),
        JobKind::Integrate => format!("integration:{}", j.objective_id),
        JobKind::Verify => format!("verify:{}", j.subject_id),
        _ => format!("read:{}", j.assignment_id),
    }
}

pub(crate) fn budget_reason(l: &Limits, attempts: i64, cost: f64) -> Option<String> {
    if l.max_objective_attempts > 0 && attempts >= l.max_objective_attempts {
        return Some(format!(
            "attempt budget exhausted: {attempts} of max_objective_attempts {} used",
            l.max_objective_attempts
        ));
    }
    if l.max_objective_cost_usd > 0.0 && cost >= l.max_objective_cost_usd {
        return Some(format!(
            "cost budget exhausted: ${cost:.2} of max_objective_cost_usd ${:.2} spent",
            l.max_objective_cost_usd
        ));
    }
    None
}

/// The claim transaction: selects runnable jobs within limits and budgets
/// and starts their attempts (job → running, attempt, `job.started`,
/// attempt token).
fn claim_tx(
    tx: &mut WriteTx<'_>,
    instance: &str,
    now: OffsetDateTime,
    service: &Limits,
    candidates: &[Job],
    cfgs: &HashMap<String, Config>,
) -> Result<(Vec<Claimed>, Vec<BudgetHit>)> {
    let mut started = Vec::new();
    let mut hits = Vec::new();
    let mut asgs: HashMap<String, Option<Assignment>> = HashMap::new();
    let mut get_asg = |tx: &WriteTx<'_>, id: &str| -> Option<Assignment> {
        asgs.entry(id.to_owned())
            .or_insert_with(|| tx.get_assignment(id).ok())
            .clone()
    };
    // In-flight work: running attempts plus uncertain ones awaiting
    // reconciliation (their worker may still be alive).
    let mut active = tx.list_attempts_by_state(AttemptState::Running)?;
    active.extend(tx.list_attempts_by_state(AttemptState::Uncertain)?);
    let mut global: i64 = 0;
    let mut per_provider: HashMap<String, i64> = HashMap::new();
    let mut active_objectives = HashSet::new();
    let mut busy_jobs: HashSet<String> = HashSet::new();
    let mut busy_ws: HashSet<String> = HashSet::new();
    // One extra manager slot across the service. Additional managers can
    // use ordinary capacity and count against both limits.
    let mut managing = false;
    for a in &active {
        busy_jobs.insert(a.job_id.clone());
        let Ok(j) = tx.get_job(&a.job_id) else {
            global += 1;
            continue;
        };
        active_objectives.insert(j.objective_id.clone());
        let reserved = j.kind == JobKind::Manage && !managing;
        if reserved {
            managing = true;
        } else {
            global += 1;
        }
        let Some(asg) = get_asg(tx, &j.assignment_id) else {
            continue;
        };
        if !reserved {
            *per_provider.entry(asg.provider.clone()).or_default() += 1;
        }
        busy_ws.insert(workspace_key(&j, &asg));
    }
    let mut obj_state: HashMap<String, Option<ObjectiveState>> = HashMap::new();
    let mut usage: HashMap<String, (i64, f64)> = HashMap::new();
    let mut hit_seen: HashSet<String> = HashSet::new();
    for candidate in candidates {
        let mut j = match tx.get_job(&candidate.id) {
            Ok(j) if j.state == JobState::Queued && j.not_before <= now => j,
            Ok(_) | Err(StoreError::NotFound(_)) => continue,
            Err(e) => return Err(e.into()),
        };
        let Some(cfg) = cfgs.get(&j.objective_id) else {
            continue;
        };
        let lim = &cfg.limits;
        let st = *obj_state.entry(j.objective_id.clone()).or_insert_with(|| {
            match tx.get_record(&j.objective_id) {
                Ok(r) => r.state.parse().ok(),
                Err(e) => {
                    tracing::warn!(job = %j.id, objective = %j.objective_id, err = %e, "job objective missing");
                    None
                }
            }
        });
        // The manager also answers about an objective that is blocked or
        // paused.
        let runs = matches!(
            st,
            Some(ObjectiveState::Active | ObjectiveState::WaitingInput)
        ) || (j.kind == JobKind::Manage
            && matches!(
                st,
                Some(ObjectiveState::Blocked | ObjectiveState::Paused | ObjectiveState::Completed)
            ));
        if !runs
            || busy_jobs.contains(&j.id)
            || tx
                .get_meta(&format!("engine.git.{}", j.objective_id))?
                .is_some()
        {
            continue;
        }
        let Some(asg) = get_asg(tx, &j.assignment_id) else {
            tracing::warn!(job = %j.id, assignment = %j.assignment_id, "job assignment missing");
            continue;
        };
        let ws_key = workspace_key(&j, &asg);
        if busy_ws.contains(&ws_key) {
            continue;
        }
        let reserved = j.kind == JobKind::Manage && !managing;
        // Concurrency limits are service-wide: always the service config's,
        // never an objective's (overrides cannot set them).
        if !reserved && service.max_concurrent_jobs > 0 && global >= service.max_concurrent_jobs {
            continue;
        }
        if !reserved
            && service.max_concurrent_provider > 0
            && per_provider.get(&asg.provider).copied().unwrap_or(0)
                >= service.max_concurrent_provider
        {
            continue;
        }
        let u = match usage.get_mut(&j.objective_id) {
            Some(u) => u,
            None => {
                let v = tx.objective_usage(&j.objective_id)?;
                usage.entry(j.objective_id.clone()).or_insert(v)
            }
        };
        if let Some(reason) = budget_reason(lim, u.0, u.1) {
            if !active_objectives.contains(&j.objective_id)
                && hit_seen.insert(j.objective_id.clone())
            {
                hits.push(BudgetHit {
                    objective_id: j.objective_id.clone(),
                    reason,
                });
            }
            continue;
        }
        let mut n = j.attempts;
        for p in tx.list_attempts_by_job(&j.id)? {
            n = n.max(p.n);
        }
        n += 1;
        let id = ids::attempt_id(&j.id, n);
        let session = if asg.session_id.is_empty() {
            ids::new_uuid()
        } else {
            asg.session_id.clone()
        };
        let at = Attempt {
            id: id.clone(),
            job_id: j.id.clone(),
            n,
            state: AttemptState::Running,
            owner: instance.to_owned(),
            session_id: session.clone(),
            request_id: ids::attempt_request_id(&id),
            lease_expires_at: now + lim.lease_duration.to_time(),
            started_at: now,
            ended_at: None,
            error: String::new(),
            cost_usd: 0.0,
            log: None,
            token_hash: String::new(),
        };
        tx.create_attempt(&at)?;
        j.state = JobState::Running;
        j.attempts = n;
        tx.update_job(&j)?;
        let payload = serde_json::json!({
            "job_id": j.id, "kind": j.kind, "attempt_id": id, "n": n, "owner": instance,
            "assignment_id": asg.id, "provider": asg.provider, "session_id": session,
            "model":asg.model, "effort":asg.effort, "workspace":workspace_key(&j,&asg),
            "subject_rev":j.subject_rev, "commit":j.input.as_ref().and_then(|v|v["commit"].as_str()),
        });
        tx.append_event(&sched_event(
            &j.objective_id,
            EventType::JobStarted,
            &at.request_id,
            payload,
        ))?;
        let token = persona::issue_attempt_token(tx, &id)?;
        if reserved {
            managing = true;
        } else {
            global += 1;
            *per_provider.entry(asg.provider.clone()).or_default() += 1;
        }
        busy_jobs.insert(j.id.clone());
        busy_ws.insert(ws_key);
        active_objectives.insert(j.objective_id.clone());
        u.0 += 1;
        started.push(Claimed {
            job: j,
            attempt: at,
            asg,
            cfg: cfg.clone(),
            token,
        });
    }
    Ok((started, hits))
}

impl Scheduler {
    /// Selects and starts runnable jobs within limits and budgets. Called
    /// with the tick lock held.
    pub(crate) async fn claim(&self) -> Result<usize> {
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(0);
        }
        let eng = self.engine.clone();
        let instance = self.instance.clone();
        let now = self.clock.now();
        const PAGE_SIZE: usize = 32;
        let cursors = self.lock().claim_cursors.clone();
        let (started, page) = blocking(move || {
            let service = eng.config().limits;
            let (cands, mode) = eng.query(|tx| {
                let (active, managers) = tx.occupied_slots()?;
                let full = service.max_concurrent_jobs > 0
                    && active - managers.min(1) >= service.max_concurrent_jobs;
                if full && managers > 0 {
                    return Ok((Vec::new(), None));
                }
                let mode = usize::from(full);
                let after = cursors[mode].as_ref();
                let mut jobs = tx.claim_page(now, full, after, PAGE_SIZE)?;
                if jobs.is_empty() && after.is_some() {
                    jobs = tx.claim_page(now, full, None, PAGE_SIZE)?;
                }
                Ok((jobs, Some(mode)))
            })?;
            let page = mode.map(|mode| {
                (
                    mode,
                    cands.last().filter(|_| cands.len() == PAGE_SIZE).map(|j| {
                        (
                            if mode == 1 {
                                j.not_before
                            } else {
                                j.created_at
                            },
                            j.id.clone(),
                        )
                    }),
                )
            });
            if cands.is_empty() {
                return Ok((Vec::new(), page));
            }
            // Resolve configs outside the write transaction.
            let mut cfgs: HashMap<String, Config> = HashMap::new();
            for j in &cands {
                if cfgs.contains_key(&j.objective_id) {
                    continue;
                }
                if !eng.admit_repository(&j.objective_id)? {
                    continue;
                }
                match eng.objective_config(&j.objective_id) {
                    Ok(c) => {
                        cfgs.insert(j.objective_id.clone(), c);
                    }
                    Err(e) => tracing::warn!(objective = %j.objective_id, err = %e,
                        "objective config unavailable; skipping its jobs"),
                }
            }
            eng.exec(|tx| {
                let (started, hits) = claim_tx(tx, &instance, now, &service, &cands, &cfgs)?;
                for hit in hits {
                    eng.budget_exhausted_in(tx, &hit.objective_id, &hit.reason)?;
                }
                Ok((started, page))
            })
        })
        .await?;
        if let Some((mode, cursor)) = page {
            self.lock().claim_cursors[mode] = cursor;
        }
        let n = started.len();
        for c in started {
            self.start(c);
        }
        Ok(n)
    }

    /// Registers `c` as in flight and launches its executor and heartbeat.
    fn start(&self, c: Claimed) {
        let Some(me) = self.me.upgrade() else { return };
        let cancel = CancellationToken::new();
        {
            let mut st = self.lock();
            st.inflight.insert(
                c.attempt.id.clone(),
                Inflight {
                    cancel: cancel.clone(),
                },
            );
            self.publish_running(&st);
        }
        tokio::spawn(async move {
            let _guard = InflightGuard {
                s: me.clone(),
                attempt_id: c.attempt.id.clone(),
            };
            let hb_stop = CancellationToken::new();
            let hb = tokio::spawn(me.clone().heartbeat(
                c.attempt.id.clone(),
                c.cfg.limits.lease_duration.to_time(),
                cancel.clone(),
                hb_stop.clone(),
            ));
            let out = me.execute(&c, &cancel).await;
            hb_stop.cancel();
            let _ = hb.await;
            let (job, kind, attempt) = (&c.job.id, c.job.kind, &c.attempt.id);
            match out {
                Some(out) if !cancel.is_cancelled() => {
                    let eng = me.engine.clone();
                    let o = out.clone();
                    match blocking(move || eng.finish_attempt(o)).await {
                        Ok(()) => tracing::info!(%job, %kind, %attempt, outcome = ?out.kind,
                            error = %out.error, "attempt finished"),
                        Err(e) => tracing::error!(%job, %kind, %attempt, outcome = ?out.kind,
                            err = %e, "finish attempt"),
                    }
                }
                _ => tracing::info!(%job, %kind, %attempt,
                    "attempt left running for recovery (shutdown or lost lease)"),
            }
            me.wake();
        });
    }

    /// Renews the attempt's lease every lease/3 until `stop`. If the lease
    /// is lost the executor is cancelled.
    async fn heartbeat(
        self: Arc<Self>,
        attempt_id: String,
        lease: time::Duration,
        cancel: CancellationToken,
        stop: CancellationToken,
    ) {
        let every = Duration::try_from(lease / 3)
            .unwrap_or(Duration::from_secs(1))
            .max(Duration::from_millis(10));
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(every) => {}
            }
            let eng = self.engine.clone();
            let (id, owner) = (attempt_id.clone(), self.instance.clone());
            let until = self.clock.now() + lease;
            let r = blocking(move || {
                eng.exec(|tx| match tx.renew_lease(&id, &owner, until) {
                    Ok(()) => Ok(true),
                    Err(StoreError::LeaseLost(_) | StoreError::NotFound(_)) => Ok(false),
                    Err(e) => Err(e.into()),
                })
            })
            .await;
            match r {
                Ok(true) => {}
                Ok(false) => {
                    tracing::warn!(attempt = %attempt_id, "lease lost; cancelling executor");
                    cancel.cancel();
                    return;
                }
                Err(e) => tracing::warn!(attempt = %attempt_id, err = %e, "lease renewal failed"),
            }
        }
    }
}

/// Removes an executor from the in-flight set when its task ends (also on
/// panic).
struct InflightGuard {
    s: Arc<Scheduler>,
    attempt_id: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        let mut st = self.s.lock();
        st.inflight.remove(&self.attempt_id);
        self.s.publish_running(&st);
    }
}
