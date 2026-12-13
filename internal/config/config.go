// Package config resolves Accord's data directory and socket location and
// loads, validates, saves and merges the service configuration
// (config.json in the data directory).
package config

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

const (
	// EnvHome overrides the data directory.
	EnvHome = "ACCORD_HOME"
	// EnvSocket overrides the socket path for clients.
	EnvSocket = "ACCORD_SOCKET"

	ConfigFile     = "config.json"
	SocketFile     = "accord.sock"
	SocketPathFile = "socket.path" // written when the socket lives outside the data dir
)

// maxSocketPath is the usable length of sockaddr_un.sun_path: 104 bytes on
// darwin/BSD and 108 on Linux, including the terminating NUL.
func maxSocketPath() int {
	if runtime.GOOS == "linux" {
		return 107
	}
	return 103
}

// DataDir returns the data directory: $ACCORD_HOME if set; on darwin
// ~/Library/Application Support/Accord; otherwise $XDG_DATA_HOME/accord or
// ~/.local/share/accord.
func DataDir() string {
	if h := os.Getenv(EnvHome); h != "" {
		return h
	}
	home, _ := os.UserHomeDir()
	if runtime.GOOS == "darwin" {
		return filepath.Join(home, "Library", "Application Support", "Accord")
	}
	if x := os.Getenv("XDG_DATA_HOME"); x != "" {
		return filepath.Join(x, "accord")
	}
	return filepath.Join(home, ".local", "share", "accord")
}

// SocketPath returns where the service socket for dataDir lives:
// <dataDir>/accord.sock when that fits in a sockaddr_un, otherwise a short
// deterministic path under os.TempDir() (or /tmp) derived from a hash of
// the absolute data dir and the user ID. The fallback lives in its own
// directory (accord-<uid>-<hash>/accord.sock) so the server can make it 0700.
// The server should call WriteSocketPathFile so clients find a fallback path
// even if their TMPDIR differs.
func SocketPath(dataDir string) string {
	abs, err := filepath.Abs(dataDir)
	if err != nil {
		abs = dataDir
	}
	p := filepath.Join(abs, SocketFile)
	if len(p) <= maxSocketPath() {
		return p
	}
	sum := sha256.Sum256([]byte(abs))
	name := fmt.Sprintf("accord-%d-%s", os.Getuid(), hex.EncodeToString(sum[:])[:16])
	for _, base := range []string{os.TempDir(), "/tmp"} {
		fp := filepath.Join(base, name, SocketFile)
		if len(fp) <= maxSocketPath() {
			return fp
		}
	}
	return filepath.Join("/tmp", name, SocketFile)
}

// WriteSocketPathFile records socketPath in <dataDir>/socket.path when it is
// not the default in-data-dir location, and removes a stale file otherwise.
func WriteSocketPathFile(dataDir, socketPath string) error {
	f := filepath.Join(dataDir, SocketPathFile)
	abs, _ := filepath.Abs(dataDir)
	if socketPath == filepath.Join(abs, SocketFile) || socketPath == filepath.Join(dataDir, SocketFile) {
		if err := os.Remove(f); err != nil && !errors.Is(err, os.ErrNotExist) {
			return err
		}
		return nil
	}
	if err := os.MkdirAll(dataDir, 0o700); err != nil {
		return err
	}
	return writeFileAtomic(f, []byte(socketPath+"\n"), 0o600)
}

// ClientSocketPath is the socket a client should dial: $ACCORD_SOCKET, else
// the path recorded in <dataDir>/socket.path, else SocketPath(dataDir).
func ClientSocketPath(dataDir string) string {
	if s := os.Getenv(EnvSocket); s != "" {
		return s
	}
	if b, err := os.ReadFile(filepath.Join(dataDir, SocketPathFile)); err == nil {
		if s := strings.TrimSpace(string(b)); s != "" {
			return s
		}
	}
	return SocketPath(dataDir)
}

// Path returns the config file path for dataDir.
func Path(dataDir string) string { return filepath.Join(dataDir, ConfigFile) }

// Load reads <dataDir>/config.json merged over model.DefaultConfig(). A
// missing file yields the defaults. Unknown fields are rejected. Map entries
// (providers, profiles, roles, verification_envs) given in the file replace
// the default entry with the same key; struct fields (limits, retention)
// override individually. Load does not validate; call Validate.
func Load(dataDir string) (model.Config, error) {
	cfg := model.DefaultConfig()
	b, err := os.ReadFile(Path(dataDir))
	if errors.Is(err, os.ErrNotExist) {
		return cfg, nil
	}
	if err != nil {
		return cfg, fmt.Errorf("config: %w", err)
	}
	return Parse(b)
}

// Parse decodes config JSON merged over the defaults (see Load).
func Parse(b []byte) (model.Config, error) {
	cfg := model.DefaultConfig()
	if len(bytes.TrimSpace(b)) == 0 {
		return cfg, nil
	}
	dec := json.NewDecoder(bytes.NewReader(b))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&cfg); err != nil {
		return model.DefaultConfig(), fmt.Errorf("config: invalid config.json: %w", err)
	}
	if _, err := dec.Token(); err != io.EOF {
		return model.DefaultConfig(), errors.New("config: invalid config.json: trailing data after the JSON object")
	}
	return cfg, nil
}

// Save writes cfg to <dataDir>/config.json atomically (mode 0600).
func Save(dataDir string, cfg model.Config) error {
	if err := os.MkdirAll(dataDir, 0o700); err != nil {
		return err
	}
	b, err := json.MarshalIndent(cfg, "", "  ")
	if err != nil {
		return err
	}
	return writeFileAtomic(Path(dataDir), append(b, '\n'), 0o600)
}

func writeFileAtomic(path string, b []byte, mode os.FileMode) error {
	tmp, err := os.CreateTemp(filepath.Dir(path), "."+filepath.Base(path)+".tmp*")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	if _, err := tmp.Write(b); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Chmod(mode); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Sync(); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	return os.Rename(tmp.Name(), path)
}

var validKinds = map[string]bool{"claude": true, "codex": true, "script": true}

var validSelections = map[string]bool{
	model.SelectFixed: true, model.SelectManual: true, model.SelectRandom: true, model.SelectWeighted: true,
}

// Validate checks cfg for internal consistency and returns all problems
// joined in one error.
func Validate(cfg model.Config) error {
	var errs []string
	add := func(f string, a ...any) { errs = append(errs, fmt.Sprintf(f, a...)) }

	if len(cfg.Providers) == 0 {
		add("no providers configured")
	}
	for _, name := range sortedKeys(cfg.Providers) {
		p := cfg.Providers[name]
		if !validKinds[p.Kind] {
			add("provider %q: kind %q must be one of claude, codex, script", name, p.Kind)
		}
	}
	for _, name := range sortedKeys(cfg.Profiles) {
		p := cfg.Profiles[name]
		if p.Provider == "" {
			add("profile %q: provider is required", name)
		} else if _, ok := cfg.Providers[p.Provider]; !ok {
			add("profile %q: provider %q does not exist", name, p.Provider)
		}
	}
	for _, per := range model.AgentPersonas {
		if _, ok := cfg.Roles[per]; !ok {
			add("role %q: not configured", per)
		}
	}
	known := map[model.Persona]bool{}
	for _, p := range model.AgentPersonas {
		known[p] = true
	}
	roles := make([]string, 0, len(cfg.Roles))
	for p := range cfg.Roles {
		roles = append(roles, string(p))
	}
	sort.Strings(roles)
	for _, rs := range roles {
		per := model.Persona(rs)
		errs = append(errs, validateRole(cfg, per, cfg.Roles[per], known)...)
	}
	errs = append(errs, validateLimits("limits", cfg.Limits, false)...)
	if cfg.Retention.ArtifactDays < 0 {
		add("retention.artifact_days must be >= 0")
	}
	if cfg.Retention.KeepBackups < 0 {
		add("retention.keep_backups must be >= 0")
	}
	if _, ok := cfg.VerificationEnvs["default"]; !ok {
		add(`verification_envs: a "default" environment is required`)
	}
	if len(errs) > 0 {
		return errors.New("config: " + strings.Join(errs, "; "))
	}
	return nil
}

func validateRole(cfg model.Config, per model.Persona, rc model.RoleConfig, known map[model.Persona]bool) []string {
	var errs []string
	add := func(f string, a ...any) { errs = append(errs, fmt.Sprintf("role %q: ", per)+fmt.Sprintf(f, a...)) }
	if !known[per] {
		add("unknown persona (want one of %v)", model.AgentPersonas)
	}
	if !validSelections[rc.Selection] {
		add("selection %q must be one of fixed, manual, random, weighted", rc.Selection)
	}
	if len(rc.Profiles) == 0 {
		add("at least one profile is required")
	}
	for _, wp := range rc.Profiles {
		if _, ok := cfg.Profiles[wp.Profile]; !ok {
			add("profile %q does not exist", wp.Profile)
		}
		if wp.Weight < 0 {
			add("profile %q: weight must be >= 0", wp.Profile)
		}
	}
	return errs
}

// validateLimits checks limits; with partial=true zero fields are allowed
// (per-objective overrides, where zero means inherit).
func validateLimits(prefix string, l model.Limits, partial bool) []string {
	var errs []string
	pos := func(name string, v int64) {
		if v < 0 || (!partial && v == 0) {
			errs = append(errs, fmt.Sprintf("%s.%s must be > 0", prefix, name))
		}
	}
	pos("max_design_rounds", int64(l.MaxDesignRounds))
	pos("max_plan_rounds", int64(l.MaxPlanRounds))
	pos("max_review_cycles", int64(l.MaxReviewCycles))
	pos("max_correction_rounds", int64(l.MaxCorrectionRounds))
	pos("max_attempts_per_job", int64(l.MaxAttemptsPerJob))
	pos("max_concurrent_jobs", int64(l.MaxConcurrentJobs))
	pos("max_concurrent_per_provider", int64(l.MaxConcurrentProvider))
	pos("max_objective_attempts", int64(l.MaxObjectiveAttempts))
	pos("job_timeout", int64(l.JobTimeout))
	pos("lease_duration", int64(l.LeaseDuration))
	if l.MaxObjectiveCostUSD < 0 {
		errs = append(errs, prefix+".max_objective_cost_usd must be >= 0 (0 = unlimited)")
	}
	return errs
}

// ValidateOverrides checks per-objective overrides against cfg.
func ValidateOverrides(cfg model.Config, ov *model.ConfigOverrides) error {
	if ov == nil {
		return nil
	}
	known := map[model.Persona]bool{}
	for _, p := range model.AgentPersonas {
		known[p] = true
	}
	var errs []string
	for per, rc := range ov.Roles {
		errs = append(errs, validateRole(cfg, per, rc, known)...)
	}
	if ov.Limits != nil {
		errs = append(errs, validateLimits("overrides.limits", *ov.Limits, true)...)
	}
	if ov.VerificationEnv != "" {
		if _, ok := cfg.VerificationEnvs[ov.VerificationEnv]; !ok {
			errs = append(errs, fmt.Sprintf("verification_env %q does not exist", ov.VerificationEnv))
		}
	}
	if len(errs) > 0 {
		sort.Strings(errs)
		return errors.New("config overrides: " + strings.Join(errs, "; "))
	}
	return nil
}

// Resolve merges per-objective overrides over cfg. Role overrides replace the
// whole RoleConfig per persona; non-zero limit fields override. cfg is not
// modified. (VerificationEnv is a selection, not part of Config; callers read
// it from the overrides directly, defaulting to "default".)
func Resolve(cfg model.Config, ov *model.ConfigOverrides) model.Config {
	out := cfg
	out.Providers = cloneMap(cfg.Providers)
	out.Profiles = cloneMap(cfg.Profiles)
	out.Roles = cloneMap(cfg.Roles)
	out.VerificationEnvs = cloneMap(cfg.VerificationEnvs)
	if ov == nil {
		return out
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

// VerificationEnvName returns the verification environment an objective
// uses: the override if set, else "default".
func VerificationEnvName(ov *model.ConfigOverrides) string {
	if ov != nil && ov.VerificationEnv != "" {
		return ov.VerificationEnv
	}
	return "default"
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

func sortedKeys[V any](m map[string]V) []string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return keys
}
