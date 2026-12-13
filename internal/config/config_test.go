package config

import (
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

func TestDataDir(t *testing.T) {
	t.Setenv(EnvHome, "/x/y")
	if got := DataDir(); got != "/x/y" {
		t.Fatalf("got %q", got)
	}
	t.Setenv(EnvHome, "")
	if runtime.GOOS != "darwin" {
		t.Setenv("XDG_DATA_HOME", "/xdg")
		if got := DataDir(); got != "/xdg/accord" {
			t.Fatalf("got %q", got)
		}
		t.Setenv("XDG_DATA_HOME", "")
		t.Setenv("HOME", "/home/u")
		if got := DataDir(); got != "/home/u/.local/share/accord" {
			t.Fatalf("got %q", got)
		}
	}
}

func TestSocketPathShortAndLong(t *testing.T) {
	short := t.TempDir()
	if got := SocketPath(short); got != filepath.Join(short, SocketFile) {
		t.Fatalf("short: got %q", got)
	}
	long := filepath.Join(short, strings.Repeat("d", 120))
	got := SocketPath(long)
	if len(got) > maxSocketPath() || strings.HasPrefix(got, long) {
		t.Fatalf("long: got %q (%d)", got, len(got))
	}
	if got != SocketPath(long) {
		t.Fatal("not deterministic")
	}
	if err := WriteSocketPathFile(long, got); err != nil {
		t.Fatal(err)
	}
	t.Setenv(EnvSocket, "")
	if c := ClientSocketPath(long); c != got {
		t.Fatalf("client path %q want %q", c, got)
	}
	// Default location removes the file.
	if err := WriteSocketPathFile(long, filepath.Join(long, SocketFile)); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(long, SocketPathFile)); !os.IsNotExist(err) {
		t.Fatal("socket.path not removed")
	}
	t.Setenv(EnvSocket, "/s.sock")
	if c := ClientSocketPath(long); c != "/s.sock" {
		t.Fatal(c)
	}
}

func TestLoadMissingIsDefault(t *testing.T) {
	cfg, err := Load(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	if err := Validate(cfg); err != nil {
		t.Fatalf("defaults invalid: %v", err)
	}
	if cfg.Limits.MaxDesignRounds != 4 {
		t.Fatal("not defaults")
	}
}

func TestLoadMergeAndUnknown(t *testing.T) {
	dir := t.TempDir()
	js := `{"limits":{"max_review_cycles":9,"job_timeout":"10m"},
	 "profiles":{"opus":{"provider":"claude","model":"opus"}},
	 "roles":{"architect":{"selection":"fixed","profiles":[{"profile":"opus"}]}}}`
	os.WriteFile(Path(dir), []byte(js), 0o600)
	cfg, err := Load(dir)
	if err != nil {
		t.Fatal(err)
	}
	if cfg.Limits.MaxReviewCycles != 9 || cfg.Limits.MaxDesignRounds != 4 || time.Duration(cfg.Limits.JobTimeout) != 10*time.Minute {
		t.Fatalf("limits merge: %+v", cfg.Limits)
	}
	if _, ok := cfg.Profiles["claude"]; !ok {
		t.Fatal("default profile lost")
	}
	if cfg.Roles[model.PersonaArchitect].Profiles[0].Profile != "opus" {
		t.Fatal("role not replaced")
	}
	if err := Validate(cfg); err != nil {
		t.Fatal(err)
	}

	os.WriteFile(Path(dir), []byte(`{"limitz":{}}`), 0o600)
	if _, err := Load(dir); err == nil || !strings.Contains(err.Error(), "limitz") {
		t.Fatalf("unknown field: %v", err)
	}
}

func TestSaveRoundTrip(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "new")
	cfg := model.DefaultConfig()
	cfg.Limits.MaxPlanRounds = 7
	if err := Save(dir, cfg); err != nil {
		t.Fatal(err)
	}
	st, _ := os.Stat(Path(dir))
	if st.Mode().Perm() != 0o600 {
		t.Fatalf("mode %v", st.Mode())
	}
	got, err := Load(dir)
	if err != nil || got.Limits.MaxPlanRounds != 7 {
		t.Fatal(err, got.Limits)
	}
}

func TestValidate(t *testing.T) {
	cfg := model.DefaultConfig()
	cfg.Profiles["bad"] = model.ModelProfile{Provider: "nope"}
	cfg.Roles[model.PersonaTester] = model.RoleConfig{Selection: "sometimes", Profiles: []model.WeightedProfile{{Profile: "ghost", Weight: -1}}}
	cfg.Limits.MaxConcurrentJobs = 0
	cfg.Limits.MaxObjectiveCostUSD = -1
	err := Validate(cfg)
	if err == nil {
		t.Fatal("want error")
	}
	for _, want := range []string{`provider "nope"`, `selection "sometimes"`, `profile "ghost" does not exist`, "weight", "max_concurrent_jobs", "max_objective_cost_usd"} {
		if !strings.Contains(err.Error(), want) {
			t.Errorf("missing %q in %v", want, err)
		}
	}
}

func TestResolve(t *testing.T) {
	cfg := model.DefaultConfig()
	ov := &model.ConfigOverrides{
		Roles:  map[model.Persona]model.RoleConfig{model.PersonaImplementer: {Selection: model.SelectFixed, Profiles: []model.WeightedProfile{{Profile: "codex"}}}},
		Limits: &model.Limits{MaxReviewCycles: 1, JobTimeout: model.Duration(time.Minute)},
	}
	got := Resolve(cfg, ov)
	if got.Roles[model.PersonaImplementer].Selection != model.SelectFixed || got.Limits.MaxReviewCycles != 1 ||
		got.Limits.MaxDesignRounds != 4 || time.Duration(got.Limits.JobTimeout) != time.Minute {
		t.Fatalf("%+v", got.Limits)
	}
	if cfg.Roles[model.PersonaImplementer].Selection != model.SelectRandom || cfg.Limits.MaxReviewCycles != 4 {
		t.Fatal("input mutated")
	}
	if Resolve(cfg, nil).Limits != cfg.Limits {
		t.Fatal("nil overrides")
	}
	if err := ValidateOverrides(cfg, ov); err != nil {
		t.Fatal(err)
	}
	if VerificationEnvName(nil) != "default" {
		t.Fatal()
	}
}
