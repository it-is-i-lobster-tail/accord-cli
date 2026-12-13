package model

import "time"

// Selection is how a model profile is chosen for a persona.
const (
	SelectFixed    = "fixed"    // always Profiles[0]
	SelectManual   = "manual"   // ask the user (question with escalation "manual_model")
	SelectRandom   = "random"   // uniform over Profiles
	SelectWeighted = "weighted" // weighted over Profiles
)

// ModelProfile is provider + model + settings, independent of persona.
type ModelProfile struct {
	Provider string   `json:"provider"` // key into Config.Providers
	Model    string   `json:"model,omitempty"`
	Effort   string   `json:"effort,omitempty"`
	Args     []string `json:"args,omitempty"` // extra CLI args
}

type WeightedProfile struct {
	Profile string  `json:"profile"`
	Weight  float64 `json:"weight,omitempty"` // default 1
}

type RoleConfig struct {
	Selection string            `json:"selection"`
	Profiles  []WeightedProfile `json:"profiles"`
}

// ProviderConfig describes how to launch a provider CLI.
type ProviderConfig struct {
	Kind   string            `json:"kind"` // "claude" | "codex" | "script"
	Binary string            `json:"binary,omitempty"`
	Args   []string          `json:"args,omitempty"`
	Env    map[string]string `json:"env,omitempty"`
}

type Limits struct {
	MaxDesignRounds       int      `json:"max_design_rounds"`
	MaxPlanRounds         int      `json:"max_plan_rounds"`
	MaxReviewCycles       int      `json:"max_review_cycles"`
	MaxCorrectionRounds   int      `json:"max_correction_rounds"` // verify -> correct -> verify loops
	MaxAttemptsPerJob     int      `json:"max_attempts_per_job"`
	MaxConcurrentJobs     int      `json:"max_concurrent_jobs"`
	MaxConcurrentProvider int      `json:"max_concurrent_per_provider"`
	MaxObjectiveAttempts  int      `json:"max_objective_attempts"`  // total effort bound
	MaxObjectiveCostUSD   float64  `json:"max_objective_cost_usd"` // 0 = unlimited
	JobTimeout            Duration `json:"job_timeout"`
	LeaseDuration         Duration `json:"lease_duration"`
}

type Retention struct {
	ArtifactDays int `json:"artifact_days"` // 0 = keep forever; referenced artifacts are never pruned
	KeepBackups  int `json:"keep_backups"`
}

// VerificationEnv is a named environment the integrator/tester runs in.
type VerificationEnv struct {
	Description string            `json:"description,omitempty"`
	Setup       []string          `json:"setup,omitempty"` // shell commands run before verification
	Env         map[string]string `json:"env,omitempty"`
}

// Config is the service configuration (config.json in the data directory).
type Config struct {
	Providers map[string]ProviderConfig `json:"providers"`
	Profiles  map[string]ModelProfile   `json:"profiles"`
	Roles     map[Persona]RoleConfig    `json:"roles"`
	Limits    Limits                    `json:"limits"`
	Retention Retention                 `json:"retention"`
	// VerificationEnvs: "default" is used unless an objective overrides it.
	VerificationEnvs map[string]VerificationEnv `json:"verification_envs"`
	// AllowSameProvider permits challenger/reviewer on the same provider as
	// architect/implementer. Off by default; when off and no second provider
	// exists the objective becomes blocked ("no_independent_provider").
	AllowSameProvider bool `json:"allow_same_provider,omitempty"`
}

// ConfigOverrides are per-objective overrides; nil/zero fields inherit.
type ConfigOverrides struct {
	Roles           map[Persona]RoleConfig `json:"roles,omitempty"`
	Limits          *Limits                `json:"limits,omitempty"`
	VerificationEnv string                 `json:"verification_env,omitempty"`
}

// Duration marshals as a Go duration string ("30m").
type Duration time.Duration

func (d Duration) MarshalText() ([]byte, error) { return []byte(time.Duration(d).String()), nil }
func (d *Duration) UnmarshalText(b []byte) error {
	v, err := time.ParseDuration(string(b))
	if err != nil {
		return err
	}
	*d = Duration(v)
	return nil
}

// DefaultConfig returns the documented defaults: architect stable per
// objective, implementer chosen randomly between Claude and Codex once per
// task, the other provider reviews.
func DefaultConfig() Config {
	both := []WeightedProfile{{Profile: "claude"}, {Profile: "codex"}}
	fixed := func(p string) RoleConfig {
		return RoleConfig{Selection: SelectFixed, Profiles: []WeightedProfile{{Profile: p}}}
	}
	random := RoleConfig{Selection: SelectRandom, Profiles: both}
	return Config{
		Providers: map[string]ProviderConfig{
			"claude": {Kind: "claude", Binary: "claude"},
			"codex":  {Kind: "codex", Binary: "codex"},
		},
		Profiles: map[string]ModelProfile{
			"claude": {Provider: "claude"},
			"codex":  {Provider: "codex"},
		},
		Roles: map[Persona]RoleConfig{
			PersonaResearcher:  fixed("claude"),
			PersonaArchitect:   fixed("claude"),
			PersonaChallenger:  random, // constrained to a provider different from the architect's
			PersonaPlanner:     fixed("claude"),
			PersonaImplementer: random,
			PersonaReviewer:    random, // constrained to a provider different from the implementer's
			PersonaIntegrator:  fixed("claude"),
			PersonaTester:      random,
		},
		Limits: Limits{
			MaxDesignRounds: 4, MaxPlanRounds: 3, MaxReviewCycles: 4, MaxCorrectionRounds: 3,
			MaxAttemptsPerJob: 3, MaxConcurrentJobs: 3, MaxConcurrentProvider: 2,
			MaxObjectiveAttempts: 120, MaxObjectiveCostUSD: 0,
			JobTimeout: Duration(45 * time.Minute), LeaseDuration: Duration(2 * time.Minute),
		},
		Retention:        Retention{ArtifactDays: 0, KeepBackups: 7},
		VerificationEnvs: map[string]VerificationEnv{"default": {Description: "local Mac, repository defaults"}},
	}
}
