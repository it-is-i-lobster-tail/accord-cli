package store

import (
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// ---------------------------------------------------------------- assignments

const assignmentCols = `id, objective_id, persona, subject_id, profile, provider, model, effort, session_id, token_hash, state, attempts, cost_usd, created_at`

func scanAssignment(s scanner) (model.Assignment, error) {
	var (
		a                model.Assignment
		persona, created string
	)
	if err := s.Scan(&a.ID, &a.ObjectiveID, &persona, &a.SubjectID, &a.Profile, &a.Provider, &a.Model, &a.Effort,
		&a.SessionID, &a.TokenHash, &a.State, &a.Attempts, &a.CostUSD, &created); err != nil {
		return a, err
	}
	a.Persona = model.Persona(persona)
	var err error
	a.CreatedAt, err = parseTime(created)
	return a, err
}

// CreateAssignment inserts a (including TokenHash). A zero CreatedAt is set
// to the DB clock. Returns ErrExists if the ID exists.
func (t *Tx) CreateAssignment(a model.Assignment) error {
	if err := t.writable(); err != nil {
		return err
	}
	if a.ID == "" || a.ObjectiveID == "" || a.Persona == "" || a.State == "" {
		return fmt.Errorf("store: CreateAssignment: id, objective_id, persona and state are required")
	}
	if a.CreatedAt.IsZero() {
		a.CreatedAt = t.Now()
	}
	res, err := t.exec(`INSERT OR IGNORE INTO assignments(`+assignmentCols+`) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)`,
		a.ID, a.ObjectiveID, string(a.Persona), a.SubjectID, a.Profile, a.Provider, a.Model, a.Effort,
		a.SessionID, a.TokenHash, a.State, a.Attempts, a.CostUSD, fmtTime(a.CreatedAt))
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return fmt.Errorf("%w: assignment %s", ErrExists, a.ID)
	}
	return nil
}

// GetAssignment returns assignment id, or ErrNotFound.
func (t *Tx) GetAssignment(id string) (model.Assignment, error) {
	a, err := scanAssignment(t.queryRow(`SELECT `+assignmentCols+` FROM assignments WHERE id = ?`, id))
	if errors.Is(err, sql.ErrNoRows) {
		return a, fmt.Errorf("%w: assignment %s", ErrNotFound, id)
	}
	return a, err
}

// ListAssignments returns the assignments of objectiveID ("" = all),
// ordered by (created_at, id).
func (t *Tx) ListAssignments(objectiveID string) ([]model.Assignment, error) {
	q := `SELECT ` + assignmentCols + ` FROM assignments`
	var args []any
	if objectiveID != "" {
		q += ` WHERE objective_id = ?`
		args = append(args, objectiveID)
	}
	rows, err := t.query(q+` ORDER BY created_at, id`, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []model.Assignment{}
	for rows.Next() {
		a, err := scanAssignment(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, a)
	}
	return out, rows.Err()
}

// FindAssignment returns the newest *active* assignment for (objectiveID,
// persona, subjectID), or ErrNotFound. Use ListAssignments to see released
// ones.
func (t *Tx) FindAssignment(objectiveID string, persona model.Persona, subjectID string) (model.Assignment, error) {
	a, err := scanAssignment(t.queryRow(`SELECT `+assignmentCols+` FROM assignments
		WHERE objective_id = ? AND persona = ? AND subject_id = ? AND state = ?
		ORDER BY created_at DESC, id DESC LIMIT 1`, objectiveID, string(persona), subjectID, model.AssignmentActive))
	if errors.Is(err, sql.ErrNoRows) {
		return a, fmt.Errorf("%w: assignment %s/%s/%s", ErrNotFound, objectiveID, persona, subjectID)
	}
	return a, err
}

// UpdateAssignment writes the mutable fields of a (SessionID, State,
// Attempts, CostUSD), selected by a.ID. Other fields are ignored. Returns
// ErrNotFound if the ID does not exist.
func (t *Tx) UpdateAssignment(a model.Assignment) error {
	if err := t.writable(); err != nil {
		return err
	}
	res, err := t.exec(`UPDATE assignments SET session_id = ?, state = ?, attempts = ?, cost_usd = ? WHERE id = ?`,
		a.SessionID, a.State, a.Attempts, a.CostUSD, a.ID)
	return affected(res, err, "assignment", a.ID)
}

func affected(res sql.Result, err error, what, id string) error {
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return fmt.Errorf("%w: %s %s", ErrNotFound, what, id)
	}
	return nil
}

// ---------------------------------------------------------------- jobs

const jobCols = `id, objective_id, kind, subject_id, subject_rev, round, dedupe_key, assignment_id, state, attempts, max_attempts, not_before, input, error, created_at, updated_at`

func scanJob(s scanner) (model.Job, error) {
	var (
		j                          model.Job
		kind, nb, created, updated string
		input                      sql.NullString
	)
	if err := s.Scan(&j.ID, &j.ObjectiveID, &kind, &j.SubjectID, &j.SubjectRev, &j.Round, &j.DedupeKey, &j.AssignmentID,
		&j.State, &j.Attempts, &j.MaxAttempts, &nb, &input, &j.Error, &created, &updated); err != nil {
		return j, err
	}
	j.Kind = model.JobKind(kind)
	j.Input = rawJSON(input)
	var err error
	if j.NotBefore, err = parseTime(nb); err != nil {
		return j, err
	}
	if j.CreatedAt, err = parseTime(created); err != nil {
		return j, err
	}
	j.UpdatedAt, err = parseTime(updated)
	return j, err
}

// InsertJob inserts job unless a job with the same DedupeKey (or ID)
// already exists (INSERT OR IGNORE); inserted reports which. CreatedAt and
// UpdatedAt are set to the DB clock; a zero NotBefore means "immediately".
// The referenced assignment must exist (foreign key).
func (t *Tx) InsertJob(job model.Job) (inserted bool, err error) {
	if err := t.writable(); err != nil {
		return false, err
	}
	if job.ID == "" || job.ObjectiveID == "" || job.Kind == "" || job.DedupeKey == "" || job.AssignmentID == "" || job.State == "" {
		return false, fmt.Errorf("store: InsertJob: id, objective_id, kind, dedupe_key, assignment_id and state are required")
	}
	if len(job.Input) > 0 && !json.Valid(job.Input) {
		return false, fmt.Errorf("store: InsertJob: input is not valid JSON")
	}
	now := fmtTime(t.Now())
	res, err := t.exec(`INSERT OR IGNORE INTO jobs(`+jobCols+`) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`,
		job.ID, job.ObjectiveID, string(job.Kind), job.SubjectID, job.SubjectRev, job.Round, job.DedupeKey, job.AssignmentID,
		job.State, job.Attempts, job.MaxAttempts, fmtTime(job.NotBefore), nullJSON(job.Input), job.Error, now, now)
	if err != nil {
		return false, err
	}
	n, _ := res.RowsAffected()
	return n == 1, nil
}

// GetJob returns job id, or ErrNotFound.
func (t *Tx) GetJob(id string) (model.Job, error) {
	j, err := scanJob(t.queryRow(`SELECT `+jobCols+` FROM jobs WHERE id = ?`, id))
	if errors.Is(err, sql.ErrNoRows) {
		return j, fmt.Errorf("%w: job %s", ErrNotFound, id)
	}
	return j, err
}

// GetJobByDedupeKey returns the job with dedupe key key, or ErrNotFound.
func (t *Tx) GetJobByDedupeKey(key string) (model.Job, error) {
	j, err := scanJob(t.queryRow(`SELECT `+jobCols+` FROM jobs WHERE dedupe_key = ?`, key))
	if errors.Is(err, sql.ErrNoRows) {
		return j, fmt.Errorf("%w: job dedupe key %s", ErrNotFound, key)
	}
	return j, err
}

func (t *Tx) listJobs(q string, args ...any) ([]model.Job, error) {
	rows, err := t.query(q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []model.Job{}
	for rows.Next() {
		j, err := scanJob(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, j)
	}
	return out, rows.Err()
}

// ListJobs returns the jobs of objectiveID ("" = all), ordered by
// (created_at, id).
func (t *Tx) ListJobs(objectiveID string) ([]model.Job, error) {
	if objectiveID == "" {
		return t.listJobs(`SELECT ` + jobCols + ` FROM jobs ORDER BY created_at, id`)
	}
	return t.listJobs(`SELECT `+jobCols+` FROM jobs WHERE objective_id = ? ORDER BY created_at, id`, objectiveID)
}

// ListJobsByState returns all jobs in state, ordered by (created_at, id).
func (t *Tx) ListJobsByState(state string) ([]model.Job, error) {
	return t.listJobs(`SELECT `+jobCols+` FROM jobs WHERE state = ? ORDER BY created_at, id`, state)
}

// ClaimableJobs returns up to limit (<= 0 = no limit) queued jobs whose
// NotBefore <= now, oldest (created_at, id) first. It does not check
// objective state, concurrency or budgets; the scheduler does.
func (t *Tx) ClaimableJobs(now time.Time, limit int) ([]model.Job, error) {
	if limit <= 0 {
		limit = -1
	}
	return t.listJobs(`SELECT `+jobCols+` FROM jobs WHERE state = ? AND not_before <= ? ORDER BY created_at, id LIMIT ?`,
		model.JobQueued, fmtTime(now), limit)
}

// CountJobs returns the number of jobs in state ("" = all jobs).
func (t *Tx) CountJobs(state string) (int, error) {
	var n int
	var err error
	if state == "" {
		err = t.queryRow(`SELECT COUNT(*) FROM jobs`).Scan(&n)
	} else {
		err = t.queryRow(`SELECT COUNT(*) FROM jobs WHERE state = ?`, state).Scan(&n)
	}
	return n, err
}

// UpdateJob writes the mutable fields of j (State, Attempts, Error,
// NotBefore), selected by j.ID, and sets UpdatedAt to the DB clock. Other
// fields are ignored. Returns ErrNotFound if the ID does not exist.
func (t *Tx) UpdateJob(j model.Job) error {
	if err := t.writable(); err != nil {
		return err
	}
	res, err := t.exec(`UPDATE jobs SET state = ?, attempts = ?, error = ?, not_before = ?, updated_at = ? WHERE id = ?`,
		j.State, j.Attempts, j.Error, fmtTime(j.NotBefore), fmtTime(t.Now()), j.ID)
	return affected(res, err, "job", j.ID)
}

// ---------------------------------------------------------------- attempts

const attemptCols = `id, job_id, n, state, owner, session_id, request_id, lease_expires_at, started_at, ended_at, error, cost_usd, log`

func scanAttempt(s scanner) (model.Attempt, error) {
	var (
		a                   model.Attempt
		lease, start, ended string
		log                 sql.NullString
	)
	if err := s.Scan(&a.ID, &a.JobID, &a.N, &a.State, &a.Owner, &a.SessionID, &a.RequestID, &lease, &start, &ended,
		&a.Error, &a.CostUSD, &log); err != nil {
		return a, err
	}
	var err error
	if a.LeaseExpiresAt, err = parseTime(lease); err != nil {
		return a, err
	}
	if a.StartedAt, err = parseTime(start); err != nil {
		return a, err
	}
	if a.EndedAt, err = parseTime(ended); err != nil {
		return a, err
	}
	if log.Valid && log.String != "" {
		var ref model.ArtifactRef
		if err := json.Unmarshal([]byte(log.String), &ref); err != nil {
			return a, fmt.Errorf("store: attempt %s log: %w", a.ID, err)
		}
		a.Log = &ref
	}
	return a, nil
}

func logJSON(ref *model.ArtifactRef) (sql.NullString, error) {
	if ref == nil {
		return sql.NullString{}, nil
	}
	b, err := json.Marshal(ref)
	if err != nil {
		return sql.NullString{}, err
	}
	return sql.NullString{String: string(b), Valid: true}, nil
}

// CreateAttempt inserts a. A zero StartedAt is set to the DB clock. The job
// must exist; (JobID, N) and RequestID must be unique (else ErrExists).
func (t *Tx) CreateAttempt(a model.Attempt) error {
	if err := t.writable(); err != nil {
		return err
	}
	if a.ID == "" || a.JobID == "" || a.State == "" || a.RequestID == "" {
		return fmt.Errorf("store: CreateAttempt: id, job_id, state and request_id are required")
	}
	if a.StartedAt.IsZero() {
		a.StartedAt = t.Now()
	}
	log, err := logJSON(a.Log)
	if err != nil {
		return err
	}
	res, err := t.exec(`INSERT OR IGNORE INTO attempts(`+attemptCols+`) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)`,
		a.ID, a.JobID, a.N, a.State, a.Owner, a.SessionID, a.RequestID, fmtTime(a.LeaseExpiresAt), fmtTime(a.StartedAt),
		fmtTimeOpt(a.EndedAt), a.Error, a.CostUSD, log)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return fmt.Errorf("%w: attempt %s (job %s n %d, request %s)", ErrExists, a.ID, a.JobID, a.N, a.RequestID)
	}
	return nil
}

// GetAttempt returns attempt id, or ErrNotFound.
func (t *Tx) GetAttempt(id string) (model.Attempt, error) {
	a, err := scanAttempt(t.queryRow(`SELECT `+attemptCols+` FROM attempts WHERE id = ?`, id))
	if errors.Is(err, sql.ErrNoRows) {
		return a, fmt.Errorf("%w: attempt %s", ErrNotFound, id)
	}
	return a, err
}

// GetAttemptByRequestID returns the attempt whose RequestID is requestID,
// or ErrNotFound.
func (t *Tx) GetAttemptByRequestID(requestID string) (model.Attempt, error) {
	a, err := scanAttempt(t.queryRow(`SELECT `+attemptCols+` FROM attempts WHERE request_id = ?`, requestID))
	if errors.Is(err, sql.ErrNoRows) {
		return a, fmt.Errorf("%w: attempt with request %s", ErrNotFound, requestID)
	}
	return a, err
}

func (t *Tx) listAttempts(q string, args ...any) ([]model.Attempt, error) {
	rows, err := t.query(q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []model.Attempt{}
	for rows.Next() {
		a, err := scanAttempt(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, a)
	}
	return out, rows.Err()
}

// ListAttemptsByJob returns the attempts of jobID ordered by N.
func (t *Tx) ListAttemptsByJob(jobID string) ([]model.Attempt, error) {
	return t.listAttempts(`SELECT `+attemptCols+` FROM attempts WHERE job_id = ? ORDER BY n`, jobID)
}

// ListAttemptsByState returns all attempts in state ordered by (started_at, id).
func (t *Tx) ListAttemptsByState(state string) ([]model.Attempt, error) {
	return t.listAttempts(`SELECT `+attemptCols+` FROM attempts WHERE state = ? ORDER BY started_at, id`, state)
}

// UpdateAttempt writes the mutable fields of a (State, Owner, SessionID,
// LeaseExpiresAt, EndedAt, Error, CostUSD, Log), selected by a.ID. Other
// fields are ignored. Returns ErrNotFound if the ID does not exist.
func (t *Tx) UpdateAttempt(a model.Attempt) error {
	if err := t.writable(); err != nil {
		return err
	}
	log, err := logJSON(a.Log)
	if err != nil {
		return err
	}
	res, err := t.exec(`UPDATE attempts SET state = ?, owner = ?, session_id = ?, lease_expires_at = ?, ended_at = ?,
		error = ?, cost_usd = ?, log = ? WHERE id = ?`,
		a.State, a.Owner, a.SessionID, fmtTime(a.LeaseExpiresAt), fmtTimeOpt(a.EndedAt), a.Error, a.CostUSD, log, a.ID)
	return affected(res, err, "attempt", a.ID)
}

// RenewLease sets the lease of a running attempt owned by owner to until.
// Returns ErrNotFound if the attempt does not exist and ErrLeaseLost if it
// is not running or owned by someone else.
func (t *Tx) RenewLease(attemptID, owner string, until time.Time) error {
	if err := t.writable(); err != nil {
		return err
	}
	res, err := t.exec(`UPDATE attempts SET lease_expires_at = ? WHERE id = ? AND owner = ? AND state = ?`,
		fmtTime(until), attemptID, owner, model.AttemptRunning)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 1 {
		return nil
	}
	if _, err := t.GetAttempt(attemptID); err != nil {
		return err
	}
	return fmt.Errorf("%w: attempt %s", ErrLeaseLost, attemptID)
}

// ExtendLeases adds d to the lease of every running attempt owned by owner
// ("" = any owner) and returns how many were extended. Used after a detected
// sleep gap.
func (t *Tx) ExtendLeases(owner string, d time.Duration) (int, error) {
	if err := t.writable(); err != nil {
		return 0, err
	}
	running, err := t.ListAttemptsByState(model.AttemptRunning)
	if err != nil {
		return 0, err
	}
	n := 0
	for _, a := range running {
		if owner != "" && a.Owner != owner {
			continue
		}
		if _, err := t.exec(`UPDATE attempts SET lease_expires_at = ? WHERE id = ?`, fmtTime(a.LeaseExpiresAt.Add(d)), a.ID); err != nil {
			return n, err
		}
		n++
	}
	return n, nil
}

// ObjectiveUsage returns the total number of attempts and their summed
// cost over all jobs of objectiveID (for budget enforcement).
func (t *Tx) ObjectiveUsage(objectiveID string) (attempts int, costUSD float64, err error) {
	err = t.queryRow(`SELECT COUNT(a.id), COALESCE(SUM(a.cost_usd), 0) FROM attempts a JOIN jobs j ON j.id = a.job_id
		WHERE j.objective_id = ?`, objectiveID).Scan(&attempts, &costUSD)
	return attempts, costUSD, err
}

// ---------------------------------------------------------------- artifact index

// PutArtifactMeta records ref in the artifact index (no-op if the sha is
// already indexed).
func (t *Tx) PutArtifactMeta(ref model.ArtifactRef) error {
	if err := t.writable(); err != nil {
		return err
	}
	if !validSHA(ref.SHA256) {
		return fmt.Errorf("store: PutArtifactMeta: invalid sha256 %q", ref.SHA256)
	}
	_, err := t.exec(`INSERT OR IGNORE INTO artifacts(sha256, name, media_type, size, created_at) VALUES(?,?,?,?,?)`,
		ref.SHA256, ref.Name, ref.MediaType, ref.Size, fmtTime(t.Now()))
	return err
}

// GetArtifactMeta returns the indexed ref for sha, or ErrNotFound.
func (t *Tx) GetArtifactMeta(sha string) (model.ArtifactRef, error) {
	var ref model.ArtifactRef
	err := t.queryRow(`SELECT sha256, name, media_type, size FROM artifacts WHERE sha256 = ?`, sha).
		Scan(&ref.SHA256, &ref.Name, &ref.MediaType, &ref.Size)
	if errors.Is(err, sql.ErrNoRows) {
		return ref, fmt.Errorf("%w: artifact %s", ErrNotFound, sha)
	}
	return ref, err
}

// DeleteArtifactMeta removes sha from the artifact index (no error if
// absent). Used by pruning.
func (t *Tx) DeleteArtifactMeta(sha string) error {
	if err := t.writable(); err != nil {
		return err
	}
	_, err := t.exec(`DELETE FROM artifacts WHERE sha256 = ?`, sha)
	return err
}
