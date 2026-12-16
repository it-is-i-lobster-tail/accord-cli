//! Assignments, jobs, attempts and the artifact index.

use accord_core::record::ArtifactRef;
use accord_core::timefmt::GO_ZERO;
use accord_core::{Assignment, AssignmentState, Attempt, AttemptState, Job, JobState, Persona};
use rusqlite::Row;
use time::OffsetDateTime;

use crate::artifact::valid_sha;
use crate::{
    ReadTx, Result, StoreError, WriteTx, col_enum, col_time, fmt_time, fmt_time_opt, parse_json,
    parse_time_opt, to_json,
};

// ---------------------------------------------------------------- assignments

const ASSIGNMENT_COLS: &str = "id, objective_id, persona, subject_id, profile, provider, model, effort, session_id, state, attempts, cost_usd, created_at, agent";

fn scan_assignment(r: &Row<'_>) -> Result<Assignment> {
    Ok(Assignment {
        id: r.get(0)?,
        objective_id: r.get(1)?,
        persona: col_enum(r, 2)?,
        subject_id: r.get(3)?,
        profile: r.get(4)?,
        provider: r.get(5)?,
        model: r.get(6)?,
        effort: r.get(7)?,
        session_id: r.get(8)?,
        state: col_enum(r, 9)?,
        attempts: r.get(10)?,
        cost_usd: r.get(11)?,
        created_at: col_time(r, 12)?,
        agent: r.get(13)?,
    })
}

// ---------------------------------------------------------------- jobs

const JOB_COLS: &str = "id, objective_id, kind, subject_id, subject_rev, round, dedupe_key, assignment_id, state, attempts, attempt_base, max_attempts, not_before, input, error, created_at, updated_at, abandoned";

pub(super) fn claim_page_sql(managers_only: bool) -> String {
    let (index, kind, order) = if managers_only {
        ("jobs_manager_due", "AND kind='manage'", "not_before")
    } else {
        ("jobs_queue_order", "", "created_at")
    };
    format!(
        "SELECT {JOB_COLS} FROM jobs INDEXED BY {index} WHERE state='queued'
             AND not_before <= ?1 {kind} AND ({order},id) > (?2,?3)
             ORDER BY {order},id LIMIT ?4"
    )
}

fn scan_job(r: &Row<'_>) -> Result<Job> {
    let id: String = r.get(0)?;
    let input: Option<String> = r.get(13)?;
    Ok(Job {
        objective_id: r.get(1)?,
        kind: col_enum(r, 2)?,
        subject_id: r.get(3)?,
        subject_rev: r.get(4)?,
        round: r.get(5)?,
        dedupe_key: r.get(6)?,
        assignment_id: r.get(7)?,
        state: col_enum(r, 8)?,
        attempts: r.get(9)?,
        attempt_base: r.get(10)?,
        max_attempts: r.get(11)?,
        not_before: col_time(r, 12)?,
        input: input
            .map(|s| parse_json(&s, &format!("job {id} input")))
            .transpose()?,
        error: r.get(14)?,
        created_at: col_time(r, 15)?,
        updated_at: col_time(r, 16)?,
        abandoned: r.get(17)?,
        id,
    })
}

// ---------------------------------------------------------------- attempts

const ATTEMPT_COLS: &str = "id, job_id, n, state, owner, session_id, request_id, lease_expires_at, started_at, ended_at, error, cost_usd, log, token_hash";

fn scan_attempt(r: &Row<'_>) -> Result<Attempt> {
    let id: String = r.get(0)?;
    let ended: String = r.get(9)?;
    let log: Option<String> = r.get(12)?;
    let log = match log.as_deref() {
        None | Some("") => None,
        Some(s) => Some(
            serde_json::from_str::<ArtifactRef>(s)
                .map_err(|e| StoreError::Corrupt(format!("attempt {id} log: {e}")))?,
        ),
    };
    Ok(Attempt {
        job_id: r.get(1)?,
        n: r.get(2)?,
        state: col_enum(r, 3)?,
        owner: r.get(4)?,
        session_id: r.get(5)?,
        request_id: r.get(6)?,
        lease_expires_at: col_time(r, 7)?,
        started_at: col_time(r, 8)?,
        ended_at: parse_time_opt(&ended)?,
        error: r.get(10)?,
        cost_usd: r.get(11)?,
        log,
        token_hash: r.get(13)?,
        id,
    })
}

fn log_json(log: Option<&ArtifactRef>) -> Result<Option<String>> {
    log.map(to_json).transpose()
}

impl ReadTx<'_> {
    /// Assignment `id`, or [`StoreError::NotFound`].
    pub fn get_assignment(&self, id: &str) -> Result<Assignment> {
        self.query_one(
            &format!("SELECT {ASSIGNMENT_COLS} FROM assignments WHERE id = ?1"),
            [id],
            scan_assignment,
        )?
        .ok_or_else(|| StoreError::NotFound(format!("assignment {id}")))
    }

    /// The assignments of `objective_id` (`""` = all), ordered by
    /// (created_at, id).
    pub fn list_assignments(&self, objective_id: &str) -> Result<Vec<Assignment>> {
        if objective_id.is_empty() {
            return self.query_all(
                &format!("SELECT {ASSIGNMENT_COLS} FROM assignments ORDER BY created_at, id"),
                [],
                scan_assignment,
            );
        }
        self.query_all(
            &format!(
                "SELECT {ASSIGNMENT_COLS} FROM assignments WHERE objective_id = ?1 ORDER BY created_at, id"
            ),
            [objective_id],
            scan_assignment,
        )
    }

    /// Fetch per-assignment metadata for an objective in one indexed query.
    pub fn assignment_meta(
        &self,
        objective_id: &str,
        prefix: &str,
    ) -> Result<std::collections::HashMap<String, String>> {
        let rows = self.query_all(
            "SELECT a.id, m.value FROM assignments a JOIN meta m ON m.key = ?2 || a.id
             WHERE a.objective_id = ?1",
            [objective_id, prefix],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(rows.into_iter().collect())
    }

    /// The newest *active* assignment for (`objective_id`, `persona`,
    /// `subject_id`), or [`StoreError::NotFound`]. Use
    /// [`ReadTx::list_assignments`] to see released ones.
    pub fn find_assignment(
        &self,
        objective_id: &str,
        persona: Persona,
        subject_id: &str,
    ) -> Result<Assignment> {
        self.query_one(
            &format!(
                "SELECT {ASSIGNMENT_COLS} FROM assignments
                 WHERE objective_id = ?1 AND persona = ?2 AND subject_id = ?3 AND state = ?4
                 ORDER BY created_at DESC, id DESC LIMIT 1"
            ),
            [
                objective_id,
                persona.as_str(),
                subject_id,
                AssignmentState::Active.as_str(),
            ],
            scan_assignment,
        )?
        .ok_or_else(|| {
            StoreError::NotFound(format!("assignment {objective_id}/{persona}/{subject_id}"))
        })
    }

    /// Job `id`, or [`StoreError::NotFound`].
    pub fn get_job(&self, id: &str) -> Result<Job> {
        self.query_one(
            &format!("SELECT {JOB_COLS} FROM jobs WHERE id = ?1"),
            [id],
            scan_job,
        )?
        .ok_or_else(|| StoreError::NotFound(format!("job {id}")))
    }

    /// The job with dedupe key `key`, or [`StoreError::NotFound`].
    pub fn get_job_by_dedupe_key(&self, key: &str) -> Result<Job> {
        self.query_one(
            &format!("SELECT {JOB_COLS} FROM jobs WHERE dedupe_key = ?1"),
            [key],
            scan_job,
        )?
        .ok_or_else(|| StoreError::NotFound(format!("job dedupe key {key}")))
    }

    /// The jobs of `objective_id` (`""` = all), ordered by (created_at, id).
    pub fn list_jobs(&self, objective_id: &str) -> Result<Vec<Job>> {
        if objective_id.is_empty() {
            return self.query_all(
                &format!("SELECT {JOB_COLS} FROM jobs ORDER BY created_at, id"),
                [],
                scan_job,
            );
        }
        self.query_all(
            &format!("SELECT {JOB_COLS} FROM jobs WHERE objective_id = ?1 ORDER BY created_at, id"),
            [objective_id],
            scan_job,
        )
    }

    /// Jobs identified as the askers of questions that will be displayed.
    pub fn inbox_jobs(&self, objective_id: &str, include_closed: bool) -> Result<Vec<Job>> {
        let filter = if include_closed {
            ""
        } else {
            "AND state = 'open'"
        };
        self.query_all(
            &format!(
                "SELECT {JOB_COLS} FROM jobs WHERE objective_id = ?1 AND id IN
                (SELECT json_extract(data, '$.ticket.job_id') FROM records
                 WHERE objective_id = ?1 AND kind = 'question' {filter})
                 ORDER BY created_at, id"
            ),
            [objective_id],
            scan_job,
        )
    }

    /// All jobs in `state`, ordered by (created_at, id).
    pub fn list_jobs_by_state(&self, state: JobState) -> Result<Vec<Job>> {
        self.query_all(
            &format!("SELECT {JOB_COLS} FROM jobs WHERE state = ?1 ORDER BY created_at, id"),
            [state.as_str()],
            scan_job,
        )
    }

    /// Up to `limit` (0 = no limit) queued jobs whose `not_before <= now`,
    /// oldest (created_at, id) first. It does not check objective state,
    /// concurrency or budgets; the scheduler does.
    pub fn claimable_jobs(&self, now: OffsetDateTime, limit: usize) -> Result<Vec<Job>> {
        let limit = if limit == 0 {
            -1
        } else {
            i64::try_from(limit).unwrap_or(i64::MAX)
        };
        self.query_all(
            &format!(
                "SELECT {JOB_COLS} FROM jobs WHERE state = ?1 AND not_before <= ?2
                 ORDER BY created_at, id LIMIT ?3"
            ),
            rusqlite::params![JobState::Queued.as_str(), fmt_time(now), limit],
            scan_job,
        )
    }

    /// Active attempts and the subset using manager capacity. Uncertain
    /// attempts keep their slots until recovery reconciles them.
    pub fn occupied_slots(&self) -> Result<(i64, i64)> {
        Ok(self
            .query_one(
                "SELECT count(*), count(CASE WHEN j.kind='manage' THEN 1 END)
             FROM attempts a LEFT JOIN jobs j ON j.id=a.job_id
             WHERE a.state IN ('running','uncertain')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .unwrap_or_default())
    }

    /// One keyset page. A saturated scheduler can inspect only managers.
    pub fn claim_page(
        &self,
        now: OffsetDateTime,
        managers_only: bool,
        after: Option<&(OffsetDateTime, String)>,
        limit: usize,
    ) -> Result<Vec<Job>> {
        // Real timestamps sort after the empty lower bound on the first page.
        let (timestamp, id) = after
            .map(|(t, id)| (fmt_time(*t), id.as_str()))
            .unwrap_or_default();
        self.query_all(
            &claim_page_sql(managers_only),
            rusqlite::params![
                fmt_time(now),
                timestamp,
                id,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            scan_job,
        )
    }

    /// The number of jobs in `state` (`None` = all jobs).
    pub fn count_jobs(&self, state: Option<JobState>) -> Result<i64> {
        let n = match state {
            None => self.query_one("SELECT COUNT(*) FROM jobs", [], |r| Ok(r.get(0)?))?,
            Some(s) => self.query_one(
                "SELECT COUNT(*) FROM jobs WHERE state = ?1",
                [s.as_str()],
                |r| Ok(r.get(0)?),
            )?,
        };
        Ok(n.unwrap_or(0))
    }

    /// Attempt `id`, or [`StoreError::NotFound`].
    pub fn get_attempt(&self, id: &str) -> Result<Attempt> {
        self.query_one(
            &format!("SELECT {ATTEMPT_COLS} FROM attempts WHERE id = ?1"),
            [id],
            scan_attempt,
        )?
        .ok_or_else(|| StoreError::NotFound(format!("attempt {id}")))
    }

    /// The attempt whose `request_id` is `request_id`, or
    /// [`StoreError::NotFound`].
    pub fn get_attempt_by_request_id(&self, request_id: &str) -> Result<Attempt> {
        self.query_one(
            &format!("SELECT {ATTEMPT_COLS} FROM attempts WHERE request_id = ?1"),
            [request_id],
            scan_attempt,
        )?
        .ok_or_else(|| StoreError::NotFound(format!("attempt with request {request_id}")))
    }

    /// The attempt whose bearer-token hash is `hash` (indexed), or `None`.
    /// An empty hash matches nothing. Callers check that the attempt is
    /// still running.
    pub fn attempt_by_token_hash(&self, hash: &str) -> Result<Option<Attempt>> {
        if hash.is_empty() {
            return Ok(None);
        }
        self.query_one(
            &format!(
                "SELECT {ATTEMPT_COLS} FROM attempts WHERE token_hash = ?1 ORDER BY started_at DESC, id DESC LIMIT 1"
            ),
            [hash],
            scan_attempt,
        )
    }

    /// The attempts of `job_id` ordered by `n`.
    pub fn list_attempts_by_job(&self, job_id: &str) -> Result<Vec<Attempt>> {
        self.query_all(
            &format!("SELECT {ATTEMPT_COLS} FROM attempts WHERE job_id = ?1 ORDER BY n"),
            [job_id],
            scan_attempt,
        )
    }

    /// Preserve list_jobs ordering, then attempt number within each job.
    pub fn list_objective_attempts(&self, objective_id: &str) -> Result<Vec<Attempt>> {
        self.query_all(
            &format!(
                "SELECT {ATTEMPT_COLS} FROM attempts JOIN
                (SELECT id AS job, created_at FROM jobs WHERE objective_id = ?1)
                ON job_id = job ORDER BY created_at, job, n"
            ),
            [objective_id],
            scan_attempt,
        )
    }

    /// All attempts in `state` ordered by (started_at, id).
    pub fn list_attempts_by_state(&self, state: AttemptState) -> Result<Vec<Attempt>> {
        self.query_all(
            &format!(
                "SELECT {ATTEMPT_COLS} FROM attempts WHERE state = ?1 ORDER BY started_at, id"
            ),
            [state.as_str()],
            scan_attempt,
        )
    }

    /// The total number of attempts and their summed cost over all jobs of
    /// `objective_id` (for budget enforcement).
    pub fn objective_usage(&self, objective_id: &str) -> Result<(i64, f64)> {
        Ok(self
            .query_one(
                "SELECT COUNT(CASE WHEN a.state != 'parked' THEN 1 END), COALESCE(SUM(a.cost_usd), 0) FROM attempts a
                 JOIN jobs j ON j.id = a.job_id WHERE j.objective_id = ?1",
                [objective_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .unwrap_or((0, 0.0)))
    }

    /// The indexed ref for `sha`, or [`StoreError::NotFound`].
    pub fn get_artifact_meta(&self, sha: &str) -> Result<ArtifactRef> {
        self.query_one(
            "SELECT sha256, name, media_type, size FROM artifacts WHERE sha256 = ?1",
            [sha],
            |r| {
                Ok(ArtifactRef {
                    sha256: r.get(0)?,
                    name: r.get(1)?,
                    media_type: r.get(2)?,
                    size: r.get(3)?,
                })
            },
        )?
        .ok_or_else(|| StoreError::NotFound(format!("artifact {sha}")))
    }
}

fn not_found_unless_one(n: usize, what: &str, id: &str) -> Result<()> {
    if n == 0 {
        return Err(StoreError::NotFound(format!("{what} {id}")));
    }
    Ok(())
}

impl WriteTx<'_> {
    /// Inserts `a`. A `created_at` of
    /// [`GO_ZERO`] is set to the store clock. Returns
    /// [`StoreError::Exists`] if the ID exists.
    pub fn create_assignment(&mut self, a: &Assignment) -> Result<()> {
        if a.id.is_empty() || a.objective_id.is_empty() {
            return Err(StoreError::Invalid(
                "create_assignment: id, objective_id, persona and state are required".into(),
            ));
        }
        let created = if a.created_at == GO_ZERO {
            self.now()
        } else {
            a.created_at
        };
        let n = self.exec(
            &format!(
                "INSERT OR IGNORE INTO assignments({ASSIGNMENT_COLS}) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)"
            ),
            rusqlite::params![
                a.id,
                a.objective_id,
                a.persona.as_str(),
                a.subject_id,
                a.profile,
                a.provider,
                a.model,
                a.effort,
                a.session_id,
                a.state.as_str(),
                a.attempts,
                a.cost_usd,
                fmt_time(created),
                a.agent
            ],
        )?;
        if n == 0 {
            return Err(StoreError::Exists(format!("assignment {}", a.id)));
        }
        Ok(())
    }

    /// Writes the mutable fields of `a` (`session_id`, `state`, `attempts`,
    /// `cost_usd`), selected by `a.id`. Other fields are ignored. Returns
    /// [`StoreError::NotFound`] if the ID does not exist.
    pub fn update_assignment(&mut self, a: &Assignment) -> Result<()> {
        let n = self.exec(
            "UPDATE assignments SET session_id = ?1, state = ?2, attempts = ?3, cost_usd = ?4 WHERE id = ?5",
            rusqlite::params![a.session_id, a.state.as_str(), a.attempts, a.cost_usd, a.id],
        )?;
        not_found_unless_one(n, "assignment", &a.id)
    }

    /// Inserts `job` unless a job with the same `dedupe_key` (or ID) already
    /// exists (`INSERT OR IGNORE`); returns whether it was inserted.
    /// `created_at` and `updated_at` are set to the store clock; a
    /// `not_before` of [`GO_ZERO`] means "immediately". The referenced
    /// assignment must exist (foreign key).
    pub fn insert_job(&mut self, job: &Job) -> Result<bool> {
        if job.id.is_empty()
            || job.objective_id.is_empty()
            || job.dedupe_key.is_empty()
            || job.assignment_id.is_empty()
        {
            return Err(StoreError::Invalid(
                "insert_job: id, objective_id, kind, dedupe_key, assignment_id and state are required"
                    .into(),
            ));
        }
        let input = job.input.as_ref().map(to_json).transpose()?;
        let now = fmt_time(self.now());
        let n = self.exec(
            &format!(
                "INSERT OR IGNORE INTO jobs({JOB_COLS}) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)"
            ),
            rusqlite::params![
                job.id,
                job.objective_id,
                job.kind.as_str(),
                job.subject_id,
                job.subject_rev,
                job.round,
                job.dedupe_key,
                job.assignment_id,
                job.state.as_str(),
                job.attempts,
                job.attempt_base,
                job.max_attempts,
                fmt_time(job.not_before),
                input,
                job.error,
                now,
                now,
                job.abandoned
            ],
        )?;
        Ok(n == 1)
    }

    /// Reassign an unclaimed job during reconciliation. Check the previous
    /// assignment and claim state in the same write as the new assignment.
    pub fn reassign_job(&mut self, job: &Job, assignment_id: &str) -> Result<()> {
        let n = self.exec(
            "UPDATE jobs SET assignment_id = ?1, updated_at = ?2
             WHERE id = ?3 AND assignment_id = ?4 AND state IN ('queued', 'cancelled')
             AND NOT EXISTS (SELECT 1 FROM attempts WHERE job_id = ?3 AND state IN ('running', 'uncertain'))",
            rusqlite::params![
                assignment_id,
                fmt_time(self.now()),
                job.id,
                job.assignment_id
            ],
        )?;
        if n == 0 {
            return Err(StoreError::Invalid(format!(
                "job {} is no longer available for reassignment",
                job.id
            )));
        }
        Ok(())
    }

    /// Writes the mutable fields of `j` (`state`, `attempts`,
    /// `attempt_base`, `abandoned`, `error`, `not_before`, `input`), selected
    /// by `j.id`,
    /// and sets `updated_at` to the store clock. Other fields are ignored.
    /// Returns [`StoreError::NotFound`] if the ID does not exist.
    pub fn update_job(&mut self, j: &Job) -> Result<()> {
        let input = j.input.as_ref().map(to_json).transpose()?;
        let n = self.exec(
            "UPDATE jobs SET state = ?1, attempts = ?2, attempt_base = ?3, error = ?4, not_before = ?5,
             input = ?6, updated_at = ?7, abandoned = ?8 WHERE id = ?9",
            rusqlite::params![
                j.state.as_str(),
                j.attempts,
                j.attempt_base,
                j.error,
                fmt_time(j.not_before),
                input,
                fmt_time(self.now()),
                j.abandoned,
                j.id
            ],
        )?;
        not_found_unless_one(n, "job", &j.id)
    }

    /// Inserts `a` (including `token_hash`). A `started_at` of [`GO_ZERO`]
    /// is set to the store clock. The job must exist; (`job_id`, `n`) and
    /// `request_id` must be unique (else [`StoreError::Exists`]).
    pub fn create_attempt(&mut self, a: &Attempt) -> Result<()> {
        if a.id.is_empty() || a.job_id.is_empty() || a.request_id.is_empty() {
            return Err(StoreError::Invalid(
                "create_attempt: id, job_id, state and request_id are required".into(),
            ));
        }
        let started = if a.started_at == GO_ZERO {
            self.now()
        } else {
            a.started_at
        };
        let log = log_json(a.log.as_ref())?;
        let n = self.exec(
            &format!(
                "INSERT OR IGNORE INTO attempts({ATTEMPT_COLS}) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)"
            ),
            rusqlite::params![
                a.id,
                a.job_id,
                a.n,
                a.state.as_str(),
                a.owner,
                a.session_id,
                a.request_id,
                fmt_time(a.lease_expires_at),
                fmt_time(started),
                fmt_time_opt(a.ended_at),
                a.error,
                a.cost_usd,
                log,
                a.token_hash
            ],
        )?;
        if n == 0 {
            return Err(StoreError::Exists(format!(
                "attempt {} (job {} n {}, request {})",
                a.id, a.job_id, a.n, a.request_id
            )));
        }
        Ok(())
    }

    /// Writes the mutable fields of `a` (`state`, `owner`, `session_id`,
    /// `lease_expires_at`, `ended_at`, `error`, `cost_usd`, `log`,
    /// `token_hash`), selected by `a.id`. Other fields are ignored. Returns
    /// [`StoreError::NotFound`] if the ID does not exist.
    pub fn update_attempt(&mut self, a: &Attempt) -> Result<()> {
        let log = log_json(a.log.as_ref())?;
        let n = self.exec(
            "UPDATE attempts SET state = ?1, owner = ?2, session_id = ?3, lease_expires_at = ?4,
             ended_at = ?5, error = ?6, cost_usd = ?7, log = ?8, token_hash = ?9 WHERE id = ?10",
            rusqlite::params![
                a.state.as_str(),
                a.owner,
                a.session_id,
                fmt_time(a.lease_expires_at),
                fmt_time_opt(a.ended_at),
                a.error,
                a.cost_usd,
                log,
                a.token_hash,
                a.id
            ],
        )?;
        not_found_unless_one(n, "attempt", &a.id)
    }

    /// Sets the lease of a running attempt owned by `owner` to `until`.
    /// Returns [`StoreError::NotFound`] if the attempt does not exist and
    /// [`StoreError::LeaseLost`] if it is not running or is owned by someone
    /// else.
    pub fn renew_lease(
        &mut self,
        attempt_id: &str,
        owner: &str,
        until: OffsetDateTime,
    ) -> Result<()> {
        let n = self.exec(
            "UPDATE attempts SET lease_expires_at = ?1 WHERE id = ?2 AND owner = ?3 AND state = ?4",
            [
                fmt_time(until).as_str(),
                attempt_id,
                owner,
                AttemptState::Running.as_str(),
            ],
        )?;
        if n == 1 {
            return Ok(());
        }
        self.get_attempt(attempt_id)?;
        Err(StoreError::LeaseLost(attempt_id.to_owned()))
    }

    /// Adds `d` to the lease of every running attempt owned by `owner` (`""`
    /// = any owner) and returns how many were extended. Used after a
    /// detected sleep gap.
    pub fn extend_leases(&mut self, owner: &str, d: time::Duration) -> Result<usize> {
        let running = self.list_attempts_by_state(AttemptState::Running)?;
        let mut n = 0;
        for a in running {
            if !owner.is_empty() && a.owner != owner {
                continue;
            }
            self.exec(
                "UPDATE attempts SET lease_expires_at = ?1 WHERE id = ?2",
                [fmt_time(a.lease_expires_at + d).as_str(), a.id.as_str()],
            )?;
            n += 1;
        }
        Ok(n)
    }

    /// Records `r` in the artifact index (no-op if the sha is already
    /// indexed).
    pub fn put_artifact_meta(&mut self, r: &ArtifactRef) -> Result<()> {
        if !valid_sha(&r.sha256) {
            return Err(StoreError::Invalid(format!(
                "put_artifact_meta: invalid sha256 {:?}",
                r.sha256
            )));
        }
        self.exec(
            "INSERT OR IGNORE INTO artifacts(sha256, name, media_type, size, created_at) VALUES(?1,?2,?3,?4,?5)",
            rusqlite::params![r.sha256, r.name, r.media_type, r.size, fmt_time(self.now())],
        )?;
        Ok(())
    }

    /// Removes `sha` from the artifact index (no error if absent). Used by
    /// pruning.
    pub fn delete_artifact_meta(&mut self, sha: &str) -> Result<()> {
        self.exec("DELETE FROM artifacts WHERE sha256 = ?1", [sha])?;
        Ok(())
    }
}
