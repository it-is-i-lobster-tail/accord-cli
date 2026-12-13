package sched

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/worktree"
)

// Recover marks every running attempt that is not executing in this process
// as uncertain and reconciles all uncertain attempts. Called once at start
// (Run does it); TickOnce does the same for expired leases.
func (s *Scheduler) Recover(ctx context.Context) error {
	s.tickMu.Lock()
	defer s.tickMu.Unlock()
	return s.recover(ctx, true)
}

// recover marks stale running attempts uncertain, then reconciles every
// uncertain attempt. An attempt is stale when it is not in our in-flight
// set and (startup) or (owned by this instance: its executor ended without
// closing it) or (its lease has expired).
func (s *Scheduler) recover(ctx context.Context, startup bool) error {
	now := s.now()
	err := s.o.Runtime.Exec(ctx, func(tx *store.Tx) error {
		running, err := tx.ListAttemptsByState(model.AttemptRunning)
		if err != nil {
			return err
		}
		for _, a := range running {
			if s.isInflight(a.ID) {
				continue
			}
			var reason string
			switch {
			case startup && a.Owner != s.o.Instance:
				reason = "owner " + a.Owner + " is not running (service restarted)"
			case startup || a.Owner == s.o.Instance:
				reason = "no executor holds this attempt"
			case !a.LeaseExpiresAt.After(now):
				reason = "lease expired at " + a.LeaseExpiresAt.Format("2006-01-02T15:04:05Z07:00")
			default:
				continue
			}
			a.State = model.AttemptUncertain
			if err := tx.UpdateAttempt(a); err != nil {
				return err
			}
			objID := ""
			if j, err := tx.GetJob(a.JobID); err == nil {
				objID = j.ObjectiveID
			}
			payload, _ := json.Marshal(map[string]any{
				"attempt_id": a.ID, "job_id": a.JobID, "owner": a.Owner, "reason": reason,
			})
			if _, err := tx.AppendEvent(model.Event{
				ObjectiveID: objID, Type: model.EvAttemptUncertain, Actor: eventActor,
				RequestID: a.RequestID, Payload: payload,
			}); err != nil {
				return err
			}
			s.log.Warn("attempt uncertain", "attempt", a.ID, "job", a.JobID, "reason", reason)
		}
		return nil
	})
	if err != nil {
		return fmt.Errorf("sched: mark uncertain: %w", err)
	}
	var uncertain []model.Attempt
	if err := s.o.Runtime.Query(ctx, func(tx *store.Tx) error {
		var err error
		uncertain, err = tx.ListAttemptsByState(model.AttemptUncertain)
		return err
	}); err != nil {
		return fmt.Errorf("sched: list uncertain: %w", err)
	}
	var errs []error
	for _, a := range uncertain {
		if err := s.reconcile(ctx, a); err != nil {
			errs = append(errs, fmt.Errorf("reconcile %s: %w", a.ID, err))
		}
	}
	return errors.Join(errs...)
}

// reconcile decides the fate of an uncertain attempt before any retry: a
// stored receipt for its request ID means its report was accepted
// (succeeded); otherwise it is abandoned, with the external effects we can
// observe described. Worktrees and branches are never discarded here.
func (s *Scheduler) reconcile(ctx context.Context, a model.Attempt) error {
	var (
		job   model.Job
		found bool
		task  *model.Task
	)
	if err := s.o.Runtime.Query(ctx, func(tx *store.Tx) error {
		var err error
		if job, err = tx.GetJob(a.JobID); err != nil {
			return err
		}
		if _, _, _, found, err = tx.GetReceipt(a.RequestID); err != nil {
			return err
		}
		if job.Kind == model.JobImplement {
			id := job.SubjectID
			if id == "" {
				if asg, err := tx.GetAssignment(job.AssignmentID); err == nil {
					id = asg.SubjectID
				}
			}
			if rec, err := tx.GetRecord(id); err == nil && rec.Kind == model.KindTask {
				var t model.Task
				if json.Unmarshal(rec.Data, &t) == nil {
					job.SubjectID = rec.ID
					task = &t
				}
			}
		}
		return nil
	}); err != nil {
		return err
	}
	out := AttemptOutcome{AttemptID: a.ID, SessionID: a.SessionID, CostUSD: a.CostUSD, Log: a.Log}
	var decision, evidence string
	if found {
		out.Kind = OutcomeSucceeded
		decision = string(OutcomeSucceeded)
		evidence = "a receipt exists for request " + a.RequestID + ": the attempt's report was accepted"
	} else {
		out.Kind = OutcomeAbandoned
		decision = string(OutcomeAbandoned)
		evidence = "no receipt for request " + a.RequestID + "; " + s.observeEffects(job, task)
		out.Error = "attempt reconciled as abandoned: " + evidence
	}
	if err := s.o.Runtime.Exec(ctx, func(tx *store.Tx) error {
		payload, _ := json.Marshal(map[string]any{
			"attempt_id": a.ID, "job_id": a.JobID, "decision": decision, "evidence": evidence,
		})
		_, err := tx.AppendEvent(model.Event{
			ObjectiveID: job.ObjectiveID, Type: model.EvAttemptReconciled, Actor: eventActor,
			RequestID: a.RequestID, Payload: payload,
		})
		return err
	}); err != nil {
		return err
	}
	s.log.Info("attempt reconciled", "attempt", a.ID, "job", a.JobID, "decision", decision, "evidence", evidence)
	if err := s.o.Runtime.FinishAttempt(ctx, out); err != nil {
		return err
	}
	s.Wake()
	return nil
}

// observeEffects describes what an interrupted attempt left behind. It only
// reads: commits and uncommitted work stay where they are so the retry (which
// resumes the same session in the same worktree) can build on them.
func (s *Scheduler) observeEffects(job model.Job, task *model.Task) string {
	switch job.Kind {
	case model.JobImplement:
		dir := s.taskDir(job.ObjectiveID, job.SubjectID)
		if _, err := os.Stat(dir); err != nil {
			return "task worktree " + dir + " does not exist; no external effects"
		}
		head, err := worktree.HeadOf(dir)
		if err != nil {
			return "task worktree " + dir + " unreadable (" + err.Error() + "); left untouched"
		}
		base := ""
		if task != nil {
			base = task.BaseCommit
		}
		if base == "" {
			base, _ = s.readTaskBase(job.ObjectiveID, job.SubjectID)
		}
		var b strings.Builder
		switch {
		case base == "":
			fmt.Fprintf(&b, "task worktree HEAD is %s (base unknown); commits kept, session will resume", head)
		case head != base:
			fmt.Fprintf(&b, "worktree HEAD moved from %s to %s; commits kept, session will resume", base, head)
		default:
			fmt.Fprintf(&b, "worktree HEAD still at base %s; no commits", base)
		}
		if dirty, err := worktree.IsDirty(dir); err == nil && dirty {
			b.WriteString("; uncommitted changes kept in the worktree")
		}
		return b.String()
	case model.JobIntegrate:
		dir := s.integrationDir(job.ObjectiveID)
		head, err := worktree.HeadOf(dir)
		if err != nil {
			return "no integration worktree state to inspect"
		}
		return "integration worktree at " + head + "; it is rebuilt from the base branch on retry (branch kept until then)"
	case model.JobReview, model.JobVerify:
		return "disposable checkout; any changes in it are discarded on retry"
	default:
		return "read-only workspace; no external effects"
	}
}
