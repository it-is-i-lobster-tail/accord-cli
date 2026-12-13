package api

import "github.com/it-is-i-lobster-tail/accord-cli/internal/model"

// WorkerOutput is the single structured result every worker CLI run must end
// with (a JSON object as the final message). The executor validates it for
// the job's persona and translates it into one Report under the assignment's
// identity, using the attempt's pre-allocated request ID. Fields irrelevant
// to a persona must be empty; the coordinator's permission matrix is the
// backstop. Worker output is task material, not authority: it can only
// request the changes its persona is permitted to make.
type WorkerOutput struct {
	Summary string `json:"summary"`

	// researcher
	Brief *model.Brief `json:"brief,omitempty"`

	// architect (design job): full set of sections to create/update, sections
	// to remove, and the rationale for the proposed baseline.
	Sections       []SectionPut `json:"sections,omitempty"`
	RemoveSections []string     `json:"remove_sections,omitempty"`
	Rationale      string       `json:"rationale,omitempty"`

	// challenger (on baseline), architect (plan_check, on plan), reviewer (on task)
	Verdict    string   `json:"verdict,omitempty"` // approve | challenge
	Conditions []string `json:"conditions,omitempty"`

	// planner
	Tasks []PlanTask `json:"tasks,omitempty"`

	// implementer: the commit comes from the task worktree HEAD, not from the
	// worker's claim. Blocker non-empty => task.block instead of task.submit.
	Blocker string `json:"blocker,omitempty"`

	// integrator: commit comes from the integration worktree HEAD.
	BuildCommand string `json:"build_command,omitempty"`
	BuildResult  string `json:"build_result,omitempty"` // pass | fail
	Environment  string `json:"environment,omitempty"`

	// tester
	Evidence []EvidenceRecord `json:"evidence,omitempty"`

	// any persona
	Findings  []FindingOpen `json:"findings,omitempty"`
	Questions []QuestionAsk `json:"questions,omitempty"`
}
