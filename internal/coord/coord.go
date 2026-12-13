// Package coord is Accord's coordinator: it implements api.Service (the
// check-in protocol, permissions, phase gates, role assignment, the workflow
// `advance` and finding routing) and sched.Runtime (the scheduler's single
// write path). See docs/ARCHITECTURE.md for the binding behaviour.
//
// Every mutation runs inside exactly one store.DB.Write transaction: the
// accepted changes, derived state, coordinator-authored records,
// assignments, jobs, events, the receipt and the cursor ack commit together
// or not at all. Reads use store.DB.Read and never advance or schedule.
// The coordinator starts no goroutines of its own.
package coord

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"sync"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/sched"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// Compile-time assertions.
var (
	_ api.Service   = (*Coordinator)(nil)
	_ sched.Runtime = (*Coordinator)(nil)
)

// coordinatorActor is the actor string of records, events and changes the
// service authors itself.
const coordinatorActor = string(model.PersonaCoordinator)

// tokenSecretKey is the meta key of the secret used to derive assignment
// bearer tokens (see auth.go).
const tokenSecretKey = "coord.token_secret"

// Options configures a Coordinator.
type Options struct {
	DB       *store.DB
	Config   model.Config // resolved service configuration
	Version  string
	Instance string
	// Now is the clock (default DB.Now, else time.Now).
	Now func() time.Time
	// OnCommit is called after every committed write, outside the
	// transaction (the daemon uses it to wake the scheduler). It receives
	// the objective the write concerned ("" when unknown). May be nil.
	OnCommit func(objectiveID string)
	Logger   *slog.Logger
}

// Coordinator implements api.Service and sched.Runtime.
type Coordinator struct {
	db       *store.DB
	cfg      model.Config
	version  string
	instance string
	now      func() time.Time
	onCommit func(string)
	log      *slog.Logger
	started  time.Time
	secret   []byte

	mu        sync.Mutex
	schedInfo func() (on bool, running int)
}

// New constructs a Coordinator and appends a service.started event.
func New(o Options) (*Coordinator, error) {
	if o.DB == nil {
		return nil, errors.New("coord: Options.DB is required")
	}
	c := &Coordinator{
		db: o.DB, cfg: withDefaults(o.Config), version: o.Version, instance: o.Instance,
		now: o.Now, onCommit: o.OnCommit, log: o.Logger,
	}
	if c.now == nil {
		c.now = func() time.Time {
			if o.DB.Now != nil {
				return o.DB.Now().UTC()
			}
			return time.Now().UTC()
		}
	}
	if c.log == nil {
		c.log = slog.New(slog.DiscardHandler)
	}
	c.started = c.now()
	err := c.db.Write(context.Background(), func(tx *store.Tx) error {
		v, ok, err := tx.GetMeta(tokenSecretKey)
		if err != nil {
			return err
		}
		if ok {
			if c.secret, err = hex.DecodeString(v); err != nil || len(c.secret) < 16 {
				return fmt.Errorf("coord: corrupt %s", tokenSecretKey)
			}
		} else {
			c.secret = make([]byte, 32)
			if _, err := rand.Read(c.secret); err != nil {
				return err
			}
			if err := tx.SetMeta(tokenSecretKey, hex.EncodeToString(c.secret)); err != nil {
				return err
			}
		}
		payload, _ := json.Marshal(map[string]string{"version": c.version, "instance": c.instance})
		_, err = tx.AppendEvent(model.Event{Type: model.EvServiceStarted, Actor: coordinatorActor, Payload: payload})
		return err
	})
	if err != nil {
		return nil, err
	}
	return c, nil
}

// SetSchedulerInfo installs a callback Status uses to report scheduler state.
func (c *Coordinator) SetSchedulerInfo(f func() (on bool, running int)) {
	c.mu.Lock()
	c.schedInfo = f
	c.mu.Unlock()
}

func (c *Coordinator) committed(objectiveID string) {
	if c.onCommit != nil {
		c.onCommit(objectiveID)
	}
}

// ---------------------------------------------------------------- config

// withDefaults fills zero limits from model.DefaultConfig so a partially
// specified config never yields zero bounds (which would escalate at once).
func withDefaults(cfg model.Config) model.Config {
	d := model.DefaultConfig().Limits
	l := &cfg.Limits
	setI := func(dst *int, v int) {
		if *dst <= 0 {
			*dst = v
		}
	}
	setI(&l.MaxDesignRounds, d.MaxDesignRounds)
	setI(&l.MaxPlanRounds, d.MaxPlanRounds)
	setI(&l.MaxReviewCycles, d.MaxReviewCycles)
	setI(&l.MaxCorrectionRounds, d.MaxCorrectionRounds)
	setI(&l.MaxAttemptsPerJob, d.MaxAttemptsPerJob)
	setI(&l.MaxConcurrentJobs, d.MaxConcurrentJobs)
	setI(&l.MaxConcurrentProvider, d.MaxConcurrentProvider)
	setI(&l.MaxObjectiveAttempts, d.MaxObjectiveAttempts)
	if l.JobTimeout <= 0 {
		l.JobTimeout = d.JobTimeout
	}
	if l.LeaseDuration <= 0 {
		l.LeaseDuration = d.LeaseDuration
	}
	return cfg
}

func cloneMap[K comparable, V any](m map[K]V) map[K]V {
	if m == nil {
		return nil
	}
	out := make(map[K]V, len(m))
	for k, v := range m {
		out[k] = v
	}
	return out
}

// resolveConfig merges per-objective overrides over cfg: role overrides
// replace the whole RoleConfig per persona; non-zero limit fields override.
// (Same rule as internal/config.Resolve, kept local to avoid the import.)
func resolveConfig(cfg model.Config, ov *model.ConfigOverrides) model.Config {
	out := cfg
	out.Providers = cloneMap(cfg.Providers)
	out.Profiles = cloneMap(cfg.Profiles)
	out.Roles = cloneMap(cfg.Roles)
	out.VerificationEnvs = cloneMap(cfg.VerificationEnvs)
	if ov == nil {
		return out
	}
	if out.Roles == nil && len(ov.Roles) > 0 {
		out.Roles = map[model.Persona]model.RoleConfig{}
	}
	for per, rc := range ov.Roles {
		rc.Profiles = append([]model.WeightedProfile(nil), rc.Profiles...)
		out.Roles[per] = rc
	}
	if l := ov.Limits; l != nil {
		setI := func(dst *int, v int) {
			if v != 0 {
				*dst = v
			}
		}
		setI(&out.Limits.MaxDesignRounds, l.MaxDesignRounds)
		setI(&out.Limits.MaxPlanRounds, l.MaxPlanRounds)
		setI(&out.Limits.MaxReviewCycles, l.MaxReviewCycles)
		setI(&out.Limits.MaxCorrectionRounds, l.MaxCorrectionRounds)
		setI(&out.Limits.MaxAttemptsPerJob, l.MaxAttemptsPerJob)
		setI(&out.Limits.MaxConcurrentJobs, l.MaxConcurrentJobs)
		setI(&out.Limits.MaxConcurrentProvider, l.MaxConcurrentProvider)
		setI(&out.Limits.MaxObjectiveAttempts, l.MaxObjectiveAttempts)
		if l.MaxObjectiveCostUSD != 0 {
			out.Limits.MaxObjectiveCostUSD = l.MaxObjectiveCostUSD
		}
		if l.JobTimeout != 0 {
			out.Limits.JobTimeout = l.JobTimeout
		}
		if l.LeaseDuration != 0 {
			out.Limits.LeaseDuration = l.LeaseDuration
		}
	}
	return out
}

// verificationEnvName is the objective's verification environment name.
func verificationEnvName(ov *model.ConfigOverrides) string {
	if ov != nil && ov.VerificationEnv != "" {
		return ov.VerificationEnv
	}
	return "default"
}

// validateOverrides checks per-objective overrides against the service config.
func (c *Coordinator) validateOverrides(ov *model.ConfigOverrides) error {
	if ov == nil {
		return nil
	}
	known := map[model.Persona]bool{}
	for _, p := range model.AgentPersonas {
		known[p] = true
	}
	for per, rc := range ov.Roles {
		if !known[per] {
			return api.Errorf(api.CodeInvalid, "overrides.roles: unknown persona %q", per)
		}
		switch rc.Selection {
		case model.SelectFixed, model.SelectManual, model.SelectRandom, model.SelectWeighted:
		default:
			return api.Errorf(api.CodeInvalid, "overrides.roles.%s: unknown selection %q", per, rc.Selection)
		}
		if len(rc.Profiles) == 0 {
			return api.Errorf(api.CodeInvalid, "overrides.roles.%s: at least one profile is required", per)
		}
		for _, wp := range rc.Profiles {
			if _, ok := c.cfg.Profiles[wp.Profile]; !ok {
				return api.Errorf(api.CodeInvalid, "overrides.roles.%s: unknown profile %q", per, wp.Profile)
			}
			if wp.Weight < 0 {
				return api.Errorf(api.CodeInvalid, "overrides.roles.%s: negative weight", per)
			}
		}
	}
	if l := ov.Limits; l != nil {
		for name, v := range map[string]int{
			"max_design_rounds": l.MaxDesignRounds, "max_plan_rounds": l.MaxPlanRounds,
			"max_review_cycles": l.MaxReviewCycles, "max_correction_rounds": l.MaxCorrectionRounds,
			"max_attempts_per_job": l.MaxAttemptsPerJob, "max_concurrent_jobs": l.MaxConcurrentJobs,
			"max_concurrent_per_provider": l.MaxConcurrentProvider, "max_objective_attempts": l.MaxObjectiveAttempts,
		} {
			if v < 0 {
				return api.Errorf(api.CodeInvalid, "overrides.limits.%s must be >= 0", name)
			}
		}
		if l.MaxObjectiveCostUSD < 0 || l.JobTimeout < 0 || l.LeaseDuration < 0 {
			return api.Errorf(api.CodeInvalid, "overrides.limits: negative value")
		}
	}
	if ov.VerificationEnv != "" {
		if _, ok := c.cfg.VerificationEnvs[ov.VerificationEnv]; !ok {
			return api.Errorf(api.CodeInvalid, "overrides.verification_env %q does not exist", ov.VerificationEnv)
		}
	}
	return nil
}

// ---------------------------------------------------------------- helpers

// hash16 returns the first 16 hex characters of sha256(s).
func hash16(s string) string {
	sum := sha256.Sum256([]byte(s))
	return hex.EncodeToString(sum[:])[:16]
}

func sha256Hex(b []byte) string {
	sum := sha256.Sum256(b)
	return hex.EncodeToString(sum[:])
}

func mustJSON(v any) json.RawMessage {
	b, err := json.Marshal(v)
	if err != nil {
		panic(fmt.Sprintf("coord: marshal %T: %v", v, err))
	}
	return b
}

// mapErr converts store errors into api errors. *api.Error passes through.
func mapErr(err error) error {
	if err == nil {
		return nil
	}
	var ae *api.Error
	if errors.As(err, &ae) {
		return ae
	}
	var rc *store.RevConflict
	if errors.As(err, &rc) {
		return conflictErr(map[string][2]int{rc.ID: {rc.Expected, rc.Actual}})
	}
	switch {
	case errors.Is(err, store.ErrNotFound):
		return api.Errorf(api.CodeNotFound, "%v", err)
	case errors.Is(err, store.ErrExists):
		return api.Errorf(api.CodeConflict, "%v", err)
	case errors.Is(err, store.ErrCursorScope):
		return api.Errorf(api.CodeInvalid, "%v", err)
	case errors.Is(err, context.Canceled), errors.Is(err, context.DeadlineExceeded):
		return api.Errorf(api.CodeInternal, "%v", err)
	}
	return api.Errorf(api.CodeInternal, "%v", err)
}

// conflictErr builds a CodeConflict error with details
// {id: {"expected": n, "actual": m}}.
func conflictErr(m map[string][2]int) *api.Error {
	det := map[string]map[string]int{}
	for id, v := range m {
		det[id] = map[string]int{"expected": v[0], "actual": v[1]}
	}
	e := api.Errorf(api.CodeConflict, "stale expected revision(s); re-read and resubmit with a new request ID")
	e.Details = mustJSON(det)
	return e
}

func contains(list []string, s string) bool {
	for _, x := range list {
		if x == s {
			return true
		}
	}
	return false
}
