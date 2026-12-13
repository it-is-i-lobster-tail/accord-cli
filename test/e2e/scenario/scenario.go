// Package scenario defines the script a fake worker follows. The e2e tests
// write it to a JSON file; the fakeworker binary reads it (path in
// ACCORD_FAKE_SCENARIO) and keeps its per-run state in a directory next to
// it. It is shared by the tests and the fake worker so both agree on the
// format.
package scenario

import (
	"encoding/json"
	"os"
	"path/filepath"
)

// EnvVar names the environment variable holding the scenario file path.
const EnvVar = "ACCORD_FAKE_SCENARIO"

// Job kinds as the fake worker names them (same strings as the service).
const (
	Research  = "research"
	Design    = "design"
	Challenge = "challenge"
	Plan      = "plan"
	PlanCheck = "plan_check"
	Implement = "implement"
	Review    = "review"
	Integrate = "integrate"
	Verify    = "verify"
)

type Option struct {
	Key          string `json:"key"`
	Label        string `json:"label"`
	Consequences string `json:"consequences"`
}

// Question is a question the worker asks the user in its output.
type Question struct {
	Title          string   `json:"title"`
	Context        string   `json:"context"`
	Options        []Option `json:"options"`
	Recommendation string   `json:"recommendation"`
	// BlocksTask: when true the question is scoped to the worker's own task
	// (Blocks=[task id]); otherwise it blocks the whole objective unless the
	// executor applies its own default for the persona.
	BlocksTask bool `json:"blocks_task,omitempty"`
}

type Section struct {
	Key   string `json:"key"`
	Title string `json:"title"`
	Body  string `json:"body"`
}

// DesignRound is what the architect proposes in its Nth design call (the last
// entry repeats).
type DesignRound struct {
	Sections  []Section  `json:"sections"`
	Rationale string     `json:"rationale"`
	Questions []Question `json:"questions,omitempty"`
}

type PlanTask struct {
	Key         string `json:"key"`
	Title       string `json:"title"`
	Description string `json:"description"`
	// Criteria are substrings of criterion texts; the worker resolves them to
	// the criterion IDs listed in its prompt.
	Criteria []string `json:"criteria"`
	Deps     []string `json:"deps"`
	Tests    string   `json:"tests"`
}

// ImplRound is what the implementer does on its Nth call for one task (the
// last entry repeats).
type ImplRound struct {
	Files   map[string]string `json:"files,omitempty"`  // path -> full content, written in the worktree
	Delete  []string          `json:"delete,omitempty"` // paths removed
	Summary string            `json:"summary,omitempty"`
	Blocker string            `json:"blocker,omitempty"`
	// MergeIntegration merges the objective's integration branch into the task
	// worktree first (how a corrective task builds on the candidate).
	MergeIntegration bool       `json:"merge_integration,omitempty"`
	NoCommit         bool       `json:"no_commit,omitempty"`
	Questions        []Question `json:"questions,omitempty"`
}

// Check is a shell command the tester runs for every criterion whose text
// contains Match. Exit status 0 is a pass; anything else a fail.
type Check struct {
	Match   string `json:"match"`
	Command string `json:"command"`
}

// Gate makes matching jobs block (before doing anything) until the test
// creates <state>/gates/<Name>.
type Gate struct {
	Job       string `json:"job"`
	KeyPrefix string `json:"key_prefix,omitempty"` // task key prefix, implement/review only
	Skip      int    `json:"skip,omitempty"`       // let the first Skip matching runs through
	Name      string `json:"name"`
}

// Crash makes the first Times matching runs misbehave. Mode "exit" exits 3,
// "garbage" prints text that is not a report.
type Crash struct {
	Job       string `json:"job"`
	KeyPrefix string `json:"key_prefix,omitempty"`
	Times     int    `json:"times"` // 0 = always
	Mode      string `json:"mode"`
}

type Scenario struct {
	// Marker: when non-empty every trace line records whether the job's prompt
	// contained it (used to follow a user's answer into later prompts).
	Marker string `json:"marker,omitempty"`
	// Scribble makes reviewers and testers leave an uncommitted file in their
	// (disposable) checkout, which must never reach any candidate.
	Scribble bool `json:"scribble,omitempty"`

	ResearchSummary string `json:"research_summary,omitempty"`

	Design []DesignRound `json:"design,omitempty"`
	// ChallengerVerdicts: verdict of the Nth challenge call (the last repeats;
	// default approve).
	ChallengerVerdicts []string `json:"challenger_verdicts,omitempty"`

	Plan             []PlanTask `json:"plan"`
	PlanCheckVerdict []string   `json:"plan_check_verdicts,omitempty"`

	// Implement is keyed by task key; a key ending in "*" is a prefix match
	// (used for coordinator-created corrective tasks "fix-...").
	Implement map[string][]ImplRound `json:"implement"`
	// ReviewVerdicts: per task key (or prefix*): verdict of the Nth review of
	// that task. Reviewers also always run `make test` and challenge when it
	// fails, whatever the script says.
	ReviewVerdicts map[string][]string `json:"review_verdicts,omitempty"`

	Checks []Check `json:"checks"`
	// OpenFindings: the tester opens a blocking code finding naming each
	// criterion whose check failed.
	OpenFindings bool `json:"open_findings,omitempty"`

	Gates   []Gate  `json:"gates,omitempty"`
	Crashes []Crash `json:"crashes,omitempty"`
}

// Write stores s as JSON at path (creating its directory).
func (s *Scenario) Write(path string) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	b, err := json.MarshalIndent(s, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile(path, b, 0o644)
}

// Load reads a scenario file.
func Load(path string) (*Scenario, error) {
	b, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	var s Scenario
	if err := json.Unmarshal(b, &s); err != nil {
		return nil, err
	}
	return &s, nil
}

// TraceLine is one line of the fake worker's trace file (JSON lines).
type TraceLine struct {
	N        int      `json:"n"`
	Job      string   `json:"job"`
	Persona  string   `json:"persona"`
	Provider string   `json:"provider"`
	Session  string   `json:"session"`
	Resume   bool     `json:"resume"`
	WorkDir  string   `json:"workdir"`
	TaskID   string   `json:"task_id,omitempty"`
	TaskKey  string   `json:"task_key,omitempty"`
	Round    int      `json:"round"`
	Mode     string   `json:"mode,omitempty"` // crash/garbage/ok
	Tree     []string `json:"tree,omitempty"` // implement: files tracked in the worktree at start
	Verdict  string   `json:"verdict,omitempty"`
	Result   string   `json:"result,omitempty"`
	Marker   bool     `json:"marker,omitempty"`
	Leak     bool     `json:"leak,omitempty"`     // verify: the prompt mentioned tasks or implementer summaries
	Retry    bool     `json:"retry,omitempty"`    // the prompt carried "Previous attempt" feedback
	Feedback bool     `json:"feedback,omitempty"` // implement: the prompt carried review feedback
}

// TraceFile is the trace location for a scenario file path.
func TraceFile(scenarioPath string) string {
	return filepath.Join(filepath.Dir(scenarioPath), "trace.jsonl")
}

// StateDir is where the fake worker keeps counters and gates.
func StateDir(scenarioPath string) string {
	return filepath.Join(filepath.Dir(scenarioPath), "state")
}
