package sched

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"sync"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/provider"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// eventActor is the actor recorded on the execution events the scheduler
// appends (job.started, attempt.uncertain, attempt.reconciled,
// service.resumed): the scheduler is part of the service.
const eventActor = string(model.PersonaCoordinator)

// Defaults used when the resolved config leaves a limit at zero.
const (
	defaultTick          = 2 * time.Second
	defaultLeaseDuration = 2 * time.Minute
	defaultJobTimeout    = 45 * time.Minute
	minSleepGap          = 30 * time.Second
)

// BudgetReporter is the optional Runtime extension the scheduler uses when an
// objective has exhausted its attempt or cost budget. Only the coordinator
// may change objective state, so the scheduler never claims the objective's
// jobs and asks the coordinator to fail the objective with reason. Proposed
// for addition to Runtime; until then it is detected by type assertion.
type BudgetReporter interface {
	BudgetExhausted(ctx context.Context, objectiveID, reason string) error
}

// Options configures a Scheduler.
type Options struct {
	Runtime Runtime
	// Providers builds a provider by name (default provider.New); tests
	// inject fakes.
	Providers func(name string, cfg model.ProviderConfig) (provider.Provider, error)
	// DataDir: worktrees under <DataDir>/worktrees/<objective>/..., worker
	// logs under <DataDir>/logs/.
	DataDir string
	// Instance identifies this service start; it owns the leases it takes.
	Instance string
	Tick     time.Duration // default 2s
	Now      func() time.Time
	Logger   *slog.Logger
}

// Scheduler claims jobs, runs one executor goroutine per claimed attempt,
// keeps leases alive, enforces budgets and concurrency, and reconciles
// attempts left behind by crashes.
type Scheduler struct {
	o   Options
	log *slog.Logger

	tickMu   sync.Mutex // serializes TickOnce / Recover
	lastTick time.Time  // wall clock of the previous tick (guarded by tickMu)

	mu          sync.Mutex
	inflight    map[string]*inflight // attempt ID -> running executor
	budgetNoted map[string]bool      // objectives already reported as exhausted
	wg          sync.WaitGroup
	wake        chan struct{}
}

type inflight struct {
	jobID  string
	cancel context.CancelCauseFunc
}

// claimed is one attempt created by a claim, with everything the executor
// needs to start.
type claimed struct {
	job     model.Job
	attempt model.Attempt
	asg     model.Assignment
	cfg     model.Config
}

// New returns a Scheduler with defaults applied.
func New(o Options) *Scheduler {
	if o.Providers == nil {
		o.Providers = provider.New
	}
	if o.Tick <= 0 {
		o.Tick = defaultTick
	}
	if o.Now == nil {
		o.Now = time.Now
	}
	if o.Logger == nil {
		o.Logger = slog.Default()
	}
	if o.Instance == "" {
		o.Instance = "inst_" + newSessionID()
	}
	return &Scheduler{
		o:           o,
		log:         o.Logger.With("component", "sched", "instance", o.Instance),
		inflight:    map[string]*inflight{},
		budgetNoted: map[string]bool{},
		wake:        make(chan struct{}, 1),
	}
}

// now returns the wall-clock time without a monotonic reading, so that gaps
// measured across a system sleep are real elapsed time (the monotonic clock
// may stop while the machine sleeps).
func (s *Scheduler) now() time.Time { return s.o.Now().Round(0) }

// Run recovers once, then ticks until ctx is done. On shutdown it waits for
// running executors to stop: they see ctx cancelled, leave their attempts
// running, and the next start reconciles them.
func (s *Scheduler) Run(ctx context.Context) error {
	if err := s.Recover(ctx); err != nil {
		if ctx.Err() != nil {
			s.Wait()
			return nil
		}
		s.log.Error("recovery failed", "err", err)
	}
	t := time.NewTicker(s.o.Tick)
	defer t.Stop()
	for {
		if _, err := s.TickOnce(ctx); err != nil && ctx.Err() == nil {
			s.log.Error("tick failed", "err", err)
		}
		select {
		case <-ctx.Done():
			s.Wait()
			return nil
		case <-t.C:
		case <-s.wake:
		}
	}
}

// Wake asks Run to tick now (e.g. after an accepted report queued jobs).
func (s *Scheduler) Wake() {
	select {
	case s.wake <- struct{}{}:
	default:
	}
}

// Wait blocks until all in-flight executors have finished.
func (s *Scheduler) Wait() { s.wg.Wait() }

// Running returns the number of in-flight executors.
func (s *Scheduler) Running() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return len(s.inflight)
}

func (s *Scheduler) isInflight(attemptID string) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	_, ok := s.inflight[attemptID]
	return ok
}

// sleepThreshold is the tick gap that counts as a system sleep.
func (s *Scheduler) sleepThreshold() time.Duration {
	if g := 2 * s.o.Tick; g > minSleepGap {
		return g
	}
	return minSleepGap
}

// TickOnce runs one scheduler tick: sleep detection, recovery of expired
// attempts, then claiming. It returns how many attempts it started.
func (s *Scheduler) TickOnce(ctx context.Context) (int, error) {
	s.tickMu.Lock()
	defer s.tickMu.Unlock()
	now := s.now()
	var errs []error
	if !s.lastTick.IsZero() {
		if gap := now.Sub(s.lastTick); gap > s.sleepThreshold() {
			errs = append(errs, s.resumed(ctx, gap))
		}
	}
	s.lastTick = now
	errs = append(errs, s.recover(ctx, false))
	n, err := s.claim(ctx)
	errs = append(errs, err)
	return n, errors.Join(errs...)
}

// resumed extends our live leases by the observed gap instead of letting
// them expire, and records a service.resumed event.
func (s *Scheduler) resumed(ctx context.Context, gap time.Duration) error {
	var n int
	err := s.o.Runtime.Exec(ctx, func(tx *store.Tx) error {
		var err error
		if n, err = tx.ExtendLeases(s.o.Instance, gap); err != nil {
			return err
		}
		payload, _ := json.Marshal(map[string]any{
			"gap": gap.String(), "gap_seconds": gap.Seconds(), "instance": s.o.Instance, "leases_extended": n,
		})
		_, err = tx.AppendEvent(model.Event{Type: model.EvServiceResumed, Actor: eventActor, Payload: payload})
		return err
	})
	if err == nil {
		s.log.Info("resumed after sleep", "gap", gap, "leases_extended", n)
	}
	return err
}

// resolvedLimits fills zero limits with defaults that matter to scheduling.
func resolvedLimits(cfg model.Config) model.Limits {
	l := cfg.Limits
	if l.LeaseDuration <= 0 {
		l.LeaseDuration = model.Duration(defaultLeaseDuration)
	}
	if l.JobTimeout <= 0 {
		l.JobTimeout = model.Duration(defaultJobTimeout)
	}
	return l
}

// workspaceKey identifies the worktree a job uses; two jobs with the same
// key never run concurrently.
func workspaceKey(j model.Job, asg model.Assignment) string {
	subject := j.SubjectID
	switch j.Kind {
	case model.JobImplement:
		if subject == "" {
			subject = asg.SubjectID
		}
		return "task:" + subject
	case model.JobReview:
		if subject == "" {
			subject = asg.SubjectID
		}
		return "review:" + subject
	case model.JobIntegrate:
		return "integration:" + j.ObjectiveID
	case model.JobVerify:
		return "verify:" + subject
	default:
		return "read:" + j.AssignmentID
	}
}

// claimableObjectiveStates are the objective states whose queued jobs may
// run. The coordinator stops creating new jobs while waiting for input, but
// jobs already queued may finish.
var claimableObjectiveStates = map[string]bool{model.ObjActive: true, model.ObjWaitingInput: true}

type budgetHit struct{ objectiveID, reason string }

// claim selects and starts runnable jobs within limits and budgets.
func (s *Scheduler) claim(ctx context.Context) (int, error) {
	now := s.now()
	var cands []model.Job
	if err := s.o.Runtime.Query(ctx, func(tx *store.Tx) error {
		var err error
		cands, err = tx.ClaimableJobs(now, 0)
		return err
	}); err != nil {
		return 0, fmt.Errorf("sched: list claimable jobs: %w", err)
	}
	if len(cands) == 0 {
		return 0, nil
	}
	// Resolve configs outside the write transaction (the coordinator may
	// open its own transaction to compute them).
	cfgs := map[string]model.Config{}
	for _, j := range cands {
		if _, ok := cfgs[j.ObjectiveID]; ok {
			continue
		}
		cfg, err := s.o.Runtime.ObjectiveConfig(ctx, j.ObjectiveID)
		if err != nil {
			s.log.Warn("objective config unavailable; skipping its jobs", "objective", j.ObjectiveID, "err", err)
			continue
		}
		cfgs[j.ObjectiveID] = cfg
	}

	var started []claimed
	var hits []budgetHit
	err := s.o.Runtime.Exec(ctx, func(tx *store.Tx) error {
		started, hits = nil, nil
		jobs, err := tx.ClaimableJobs(now, 0)
		if err != nil {
			return err
		}
		asgCache := map[string]model.Assignment{}
		getAsg := func(id string) (model.Assignment, error) {
			if a, ok := asgCache[id]; ok {
				return a, nil
			}
			a, err := tx.GetAssignment(id)
			if err == nil {
				asgCache[id] = a
			}
			return a, err
		}
		// In-flight work: running attempts plus uncertain ones awaiting
		// reconciliation (their worker may still be alive).
		var active []model.Attempt
		for _, st := range []string{model.AttemptRunning, model.AttemptUncertain} {
			as, err := tx.ListAttemptsByState(st)
			if err != nil {
				return err
			}
			active = append(active, as...)
		}
		global := 0
		perProvider := map[string]int{}
		busyJobs := map[string]bool{}
		busyWS := map[string]bool{}
		for _, a := range active {
			global++
			busyJobs[a.JobID] = true
			j, err := tx.GetJob(a.JobID)
			if err != nil {
				continue
			}
			asg, err := getAsg(j.AssignmentID)
			if err != nil {
				continue
			}
			perProvider[asg.Provider]++
			busyWS[workspaceKey(j, asg)] = true
		}
		objState := map[string]string{}
		type usage struct {
			attempts int
			cost     float64
		}
		usages := map[string]*usage{}
		hitSeen := map[string]bool{}
		for _, j := range jobs {
			cfg, ok := cfgs[j.ObjectiveID]
			if !ok {
				continue
			}
			lim := resolvedLimits(cfg)
			st, ok := objState[j.ObjectiveID]
			if !ok {
				rec, err := tx.GetRecord(j.ObjectiveID)
				if err != nil {
					s.log.Warn("job objective missing", "job", j.ID, "objective", j.ObjectiveID, "err", err)
				}
				st = rec.State
				objState[j.ObjectiveID] = st
			}
			if !claimableObjectiveStates[st] || busyJobs[j.ID] {
				continue
			}
			asg, err := getAsg(j.AssignmentID)
			if err != nil {
				s.log.Warn("job assignment missing", "job", j.ID, "assignment", j.AssignmentID, "err", err)
				continue
			}
			wsKey := workspaceKey(j, asg)
			if busyWS[wsKey] {
				continue
			}
			if lim.MaxConcurrentJobs > 0 && global >= lim.MaxConcurrentJobs {
				continue
			}
			if lim.MaxConcurrentProvider > 0 && perProvider[asg.Provider] >= lim.MaxConcurrentProvider {
				continue
			}
			u := usages[j.ObjectiveID]
			if u == nil {
				n, c, err := tx.ObjectiveUsage(j.ObjectiveID)
				if err != nil {
					return err
				}
				u = &usage{n, c}
				usages[j.ObjectiveID] = u
			}
			if reason := budgetReason(lim, u.attempts, u.cost); reason != "" {
				if !hitSeen[j.ObjectiveID] {
					hitSeen[j.ObjectiveID] = true
					hits = append(hits, budgetHit{j.ObjectiveID, reason})
				}
				continue
			}
			prior, err := tx.ListAttemptsByJob(j.ID)
			if err != nil {
				return err
			}
			n := j.Attempts
			for _, p := range prior {
				n = max(n, p.N)
			}
			n++
			id := attemptID(j.ID, n)
			session := asg.SessionID
			if session == "" {
				session = newSessionID()
			}
			a := model.Attempt{
				ID: id, JobID: j.ID, N: n, State: model.AttemptRunning, Owner: s.o.Instance,
				SessionID: session, RequestID: requestIDFor(id),
				LeaseExpiresAt: now.Add(time.Duration(lim.LeaseDuration)), StartedAt: now,
			}
			if err := tx.CreateAttempt(a); err != nil {
				return err
			}
			j.State = model.JobRunning
			j.Attempts = n
			if err := tx.UpdateJob(j); err != nil {
				return err
			}
			payload, _ := json.Marshal(map[string]any{
				"job_id": j.ID, "kind": j.Kind, "attempt_id": id, "n": n, "owner": s.o.Instance,
				"assignment_id": asg.ID, "provider": asg.Provider, "session_id": session,
			})
			if _, err := tx.AppendEvent(model.Event{
				ObjectiveID: j.ObjectiveID, Type: model.EvJobStarted, Actor: eventActor,
				RequestID: a.RequestID, Payload: payload,
			}); err != nil {
				return err
			}
			global++
			perProvider[asg.Provider]++
			busyJobs[j.ID] = true
			busyWS[wsKey] = true
			u.attempts++
			started = append(started, claimed{job: j, attempt: a, asg: asg, cfg: cfg})
		}
		return nil
	})
	if err != nil {
		return 0, fmt.Errorf("sched: claim: %w", err)
	}
	s.reportBudgets(ctx, hits, started)
	for _, c := range started {
		s.start(ctx, c)
	}
	return len(started), nil
}

func budgetReason(l model.Limits, attempts int, cost float64) string {
	if l.MaxObjectiveAttempts > 0 && attempts >= l.MaxObjectiveAttempts {
		return fmt.Sprintf("attempt budget exhausted: %d of max_objective_attempts %d used", attempts, l.MaxObjectiveAttempts)
	}
	if l.MaxObjectiveCostUSD > 0 && cost >= l.MaxObjectiveCostUSD {
		return fmt.Sprintf("cost budget exhausted: $%.2f of max_objective_cost_usd $%.2f spent", cost, l.MaxObjectiveCostUSD)
	}
	return ""
}

// reportBudgets tells the coordinator (once per objective) that a budget is
// exhausted. Objectives that could claim again are forgotten, so a later
// exhaustion under raised limits is reported again.
func (s *Scheduler) reportBudgets(ctx context.Context, hits []budgetHit, started []claimed) {
	s.mu.Lock()
	for _, c := range started {
		delete(s.budgetNoted, c.job.ObjectiveID)
	}
	var todo []budgetHit
	for _, h := range hits {
		if !s.budgetNoted[h.objectiveID] {
			s.budgetNoted[h.objectiveID] = true
			todo = append(todo, h)
		}
	}
	s.mu.Unlock()
	for _, h := range todo {
		br, ok := s.o.Runtime.(BudgetReporter)
		if !ok {
			s.log.Warn("objective budget exhausted; runtime cannot fail the objective", "objective", h.objectiveID, "reason", h.reason)
			continue
		}
		if err := br.BudgetExhausted(ctx, h.objectiveID, h.reason); err != nil {
			s.log.Error("report exhausted budget", "objective", h.objectiveID, "err", err)
			s.mu.Lock()
			delete(s.budgetNoted, h.objectiveID) // try again next tick
			s.mu.Unlock()
		}
	}
}

// errLeaseLost is the cancellation cause when the heartbeat loses the lease.
var errLeaseLost = errors.New("sched: lease lost")

// start registers c as in flight and launches its executor.
func (s *Scheduler) start(ctx context.Context, c claimed) {
	ectx, cancel := context.WithCancelCause(ctx)
	s.mu.Lock()
	s.inflight[c.attempt.ID] = &inflight{jobID: c.job.ID, cancel: cancel}
	s.mu.Unlock()
	s.wg.Add(1)
	go func() {
		defer s.wg.Done()
		defer func() {
			s.mu.Lock()
			delete(s.inflight, c.attempt.ID)
			s.mu.Unlock()
		}()
		defer cancel(nil)
		hbDone := make(chan struct{})
		var hbWG sync.WaitGroup
		hbWG.Add(1)
		go func() {
			defer hbWG.Done()
			s.heartbeat(ectx, cancel, c, hbDone)
		}()
		out := s.execute(ectx, c)
		close(hbDone)
		hbWG.Wait()
		log := s.log.With("job", c.job.ID, "kind", c.job.Kind, "attempt", c.attempt.ID)
		if out == nil || ectx.Err() != nil {
			// Shutdown or lost lease: leave the attempt to recovery.
			log.Info("attempt left running for recovery", "cause", context.Cause(ectx))
			return
		}
		if err := s.o.Runtime.FinishAttempt(ectx, *out); err != nil {
			log.Error("finish attempt", "outcome", out.Kind, "err", err)
		} else {
			log.Info("attempt finished", "outcome", out.Kind, "error", out.Error)
		}
		s.Wake()
	}()
}

// heartbeat renews the attempt's lease every LeaseDuration/3 until done. If
// the lease is lost the executor's context is cancelled.
func (s *Scheduler) heartbeat(ctx context.Context, cancel context.CancelCauseFunc, c claimed, done <-chan struct{}) {
	lease := time.Duration(resolvedLimits(c.cfg).LeaseDuration)
	every := lease / 3
	if every <= 0 {
		every = time.Second
	}
	t := time.NewTicker(every)
	defer t.Stop()
	for {
		select {
		case <-done:
			return
		case <-ctx.Done():
			return
		case <-t.C:
		}
		err := s.o.Runtime.Exec(ctx, func(tx *store.Tx) error {
			return tx.RenewLease(c.attempt.ID, s.o.Instance, s.now().Add(lease))
		})
		switch {
		case err == nil:
		case errors.Is(err, store.ErrLeaseLost), errors.Is(err, store.ErrNotFound):
			s.log.Warn("lease lost; cancelling executor", "attempt", c.attempt.ID, "err", err)
			cancel(errLeaseLost)
			return
		case ctx.Err() != nil:
			return
		default:
			s.log.Warn("lease renewal failed", "attempt", c.attempt.ID, "err", err)
		}
	}
}
