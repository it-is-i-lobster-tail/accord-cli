// Package sched is the scheduler and executor: it claims ready jobs, tracks
// attempts and leases, enforces budgets and concurrency, launches provider
// CLIs with scoped context and persona permissions, and turns their output
// into reports. It never decides WHAT work exists — only the coordinator
// creates jobs — and it never writes board records except through Report.
package sched

import (
	"context"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// Runtime is what the scheduler needs from the coordinator (implemented by
// *coord.Coordinator). All database writes flow through it.
type Runtime interface {
	api.Service

	// Exec runs fn inside the coordinator's single write transaction. The
	// scheduler uses it only for execution bookkeeping it owns: claiming a
	// job (job -> running, new attempt, job.started event), renewing and
	// extending leases, and marking attempts uncertain during recovery.
	Exec(ctx context.Context, fn func(tx *store.Tx) error) error

	// Query runs fn inside a read-only transaction.
	Query(ctx context.Context, fn func(tx *store.Tx) error) error

	// Credential issues a fresh bearer token for an assignment (rotating the
	// stored hash) so the executor can report under the assignment's identity.
	Credential(ctx context.Context, assignmentID string) (api.Credential, error)

	// ObjectiveConfig returns the service config with the objective's
	// overrides applied.
	ObjectiveConfig(ctx context.Context, objectiveID string) (model.Config, error)

	// FinishAttempt records the outcome of an attempt and performs failure
	// reconciliation atomically: it closes the attempt, updates assignment
	// usage and session, and moves the job to its next state:
	//   OutcomeSucceeded -> job succeeded (the attempt's report was accepted).
	//   OutcomeRejected  -> the report was refused (conflict/gate/forbidden):
	//                       the coordinator re-queues the job with fresh
	//                       context if it is still needed, else cancels it.
	//   OutcomeRetry     -> transient failure (provider error, timeout,
	//                       unparseable output): re-queue with backoff until
	//                       max attempts, then job failed + user question.
	//   OutcomeAbandoned -> reconciled uncertain attempt with no accepted
	//                       report: re-queue (resuming the same session).
	//   OutcomeFailed    -> permanent failure: job failed + user question.
	// It then runs the workflow advance for the objective.
	FinishAttempt(ctx context.Context, out AttemptOutcome) error
}

type OutcomeKind string

const (
	OutcomeSucceeded OutcomeKind = "succeeded"
	OutcomeRejected  OutcomeKind = "rejected"
	OutcomeRetry     OutcomeKind = "retry"
	OutcomeAbandoned OutcomeKind = "abandoned"
	OutcomeFailed    OutcomeKind = "failed"
)

type AttemptOutcome struct {
	AttemptID string
	Kind      OutcomeKind
	Error     string // human-readable reason (never contains credentials)
	ErrorCode string // api error code for OutcomeRejected
	SessionID string // provider session actually used
	CostUSD   float64
	Log       *model.ArtifactRef // raw worker output
}
