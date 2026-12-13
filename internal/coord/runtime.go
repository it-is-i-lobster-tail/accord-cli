package coord

import (
	"context"
	"fmt"
	"strconv"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/sched"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// BudgetReporter (sched.BudgetReporter) is implemented by *Coordinator.
var _ interface {
	BudgetExhausted(ctx context.Context, objectiveID, reason string) error
} = (*Coordinator)(nil)

// Retry backoff for OutcomeRetry: 15s·2^(n-1), capped at 5m.
const (
	backoffBase = 15 * time.Second
	backoffMax  = 5 * time.Minute
)

func backoff(n int) time.Duration {
	d := backoffBase
	for i := 1; i < n && d < backoffMax; i++ {
		d *= 2
	}
	return min(d, backoffMax)
}

// Exec runs fn in the coordinator's single write transaction, then calls
// OnCommit("") after a successful commit.
func (c *Coordinator) Exec(ctx context.Context, fn func(tx *store.Tx) error) error {
	if err := c.db.Write(ctx, fn); err != nil {
		return err
	}
	c.committed("")
	return nil
}

// Query runs fn in a read-only transaction.
func (c *Coordinator) Query(ctx context.Context, fn func(tx *store.Tx) error) error {
	return c.db.Read(ctx, fn)
}

// ObjectiveConfig returns the service config with the objective's overrides.
func (c *Coordinator) ObjectiveConfig(ctx context.Context, objectiveID string) (model.Config, error) {
	var cfg model.Config
	err := c.db.Read(ctx, func(tx *store.Tx) error {
		r, err := tx.GetRecord(objectiveID)
		if err != nil {
			return err
		}
		od, err := decodeRec[model.Objective](r)
		if err != nil {
			return err
		}
		cfg = resolveConfig(c.cfg, od.Overrides)
		return nil
	})
	return cfg, mapErr(err)
}

// FinishAttempt records an attempt's outcome and reconciles the job, all in
// one transaction, then runs derivation and advance (see sched.Runtime).
// It is idempotent: an attempt that is no longer running/uncertain is left alone.
func (c *Coordinator) FinishAttempt(ctx context.Context, out sched.AttemptOutcome) error {
	var obj string
	err := c.db.Write(ctx, func(tx *store.Tx) error {
		obj = ""
		at, err := tx.GetAttempt(out.AttemptID)
		if err != nil {
			return err
		}
		if at.State != model.AttemptRunning && at.State != model.AttemptUncertain {
			return nil
		}
		j, err := tx.GetJob(at.JobID)
		if err != nil {
			return err
		}
		obj = j.ObjectiveID
		w := c.newW(tx, "finish:"+at.ID)
		w.actor, w.objID = model.Actor{Persona: model.PersonaCoordinator}, obj
		now := c.now()

		switch out.Kind {
		case sched.OutcomeSucceeded:
			at.State = model.AttemptSucceeded
		case sched.OutcomeAbandoned:
			at.State = model.AttemptAbandoned
		case sched.OutcomeRejected, sched.OutcomeRetry, sched.OutcomeFailed:
			at.State = model.AttemptFailed
		default:
			return api.Errorf(api.CodeInvalid, "unknown outcome kind %q", out.Kind)
		}
		at.EndedAt, at.Error = now, out.Error
		at.CostUSD += out.CostUSD
		if out.SessionID != "" {
			at.SessionID = out.SessionID
		}
		if out.Log != nil {
			at.Log = out.Log
		}
		if err := tx.UpdateAttempt(at); err != nil {
			return err
		}
		if a, err := tx.GetAssignment(j.AssignmentID); err == nil {
			a.Attempts++
			a.CostUSD += out.CostUSD
			if out.SessionID != "" {
				a.SessionID = out.SessionID
			}
			if err := tx.UpdateAssignment(a); err != nil {
				return err
			}
		}

		if j.State == model.JobRunning {
			objRec, err := tx.GetRecord(obj)
			if err != nil {
				return err
			}
			dead := objRec.State == model.ObjCancelled || objRec.State == model.ObjFailed
			used, err := attemptsUsed(tx, j)
			if err != nil {
				return err
			}
			j.Error = out.Error
			requeue := func(notBefore time.Time, why string) error {
				if dead {
					return w.setJobState(j, model.JobCancelled, "objective is "+objRec.State)
				}
				j.State, j.NotBefore = model.JobQueued, notBefore
				if err := tx.UpdateJob(j); err != nil {
					return err
				}
				w.noteJob(j.ID)
				return w.jobEvent(j, model.EvJobQueued, why)
			}
			fail := func(why string) error {
				if err := w.setJobState(j, model.JobFailed, out.Error); err != nil {
					return err
				}
				if dead {
					return nil
				}
				b, err := w.board()
				if err != nil {
					return err
				}
				_, err = w.escalate(b, model.Question{
					Title:   fmt.Sprintf("Job %s (%s) failed", j.ID, j.Kind),
					Context: fmt.Sprintf("%s after %d attempt(s): %s", why, used, out.Error),
					Options: retryOptions(), Recommendation: "Check the attempt log in the work view; retry if the cause was transient.",
					Escalation: escJobFailed, SubjectID: j.ID,
				})
				return err
			}
			switch out.Kind {
			case sched.OutcomeSucceeded:
				err = w.setJobState(j, model.JobSucceeded, "")
			case sched.OutcomeAbandoned:
				err = requeue(now, "attempt abandoned; resuming")
			case sched.OutcomeRetry:
				if used >= j.MaxAttempts {
					err = fail("attempts exhausted")
				} else {
					err = requeue(now.Add(backoff(used)), "retry after transient failure")
				}
			case sched.OutcomeRejected:
				// Re-queue with fresh context; the advance below cancels it
				// if the board no longer wants this job.
				if used >= j.MaxAttempts {
					err = fail("reports rejected repeatedly (" + out.ErrorCode + ")")
				} else {
					err = requeue(now, "report rejected ("+out.ErrorCode+"); re-queued with fresh context")
				}
			case sched.OutcomeFailed:
				err = fail("permanent failure")
			}
			if err != nil {
				return err
			}
		}
		return w.settle()
	})
	if err != nil {
		return mapErr(err)
	}
	c.committed(obj)
	return nil
}

// BudgetExhausted fails an objective whose attempt or cost budget is spent:
// state failed with reason, queued jobs cancelled. Idempotent; a cancelled,
// failed or completed objective is left alone.
func (c *Coordinator) BudgetExhausted(ctx context.Context, objectiveID, reason string) error {
	err := c.db.Write(ctx, func(tx *store.Tx) error {
		r, err := tx.GetRecord(objectiveID)
		if err != nil {
			return err
		}
		switch r.State {
		case model.ObjCancelled, model.ObjFailed, model.ObjCompleted:
			return nil
		}
		seq, err := tx.MaxSeq()
		if err != nil {
			return err
		}
		w := c.newW(tx, "budget:"+objectiveID+":"+strconv.FormatInt(seq, 10))
		w.actor, w.objID = model.Actor{Persona: model.PersonaCoordinator}, objectiveID
		if reason == "" {
			reason = "budget exhausted"
		}
		if err := w.setObjective(model.ObjFailed, coordinatorActor, func(o *model.Objective) { o.StatusReason = reason }); err != nil {
			return err
		}
		return w.cancelQueuedJobs("objective failed: " + reason)
	})
	if err != nil {
		return mapErr(err)
	}
	c.committed(objectiveID)
	return nil
}
