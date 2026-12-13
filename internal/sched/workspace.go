package sched

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/provider"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/worktree"
)

// workspace is the prepared working directory of one attempt and what the
// prompt and the report need to know about it.
type workspace struct {
	dir          string
	access       provider.Access
	allowNetwork bool
	allowShell   []string
	env          map[string]string

	branch string
	base   string // implement/review: the task's base commit
	commit string // review/verify: the commit checked out
	head   string // implement/integrate: HEAD after the run (the candidate)

	// integrate
	approved  []model.TaskCommit // approved task commits in dependency order
	merged    []string           // commits merged by the executor
	conflicts []string           // human-readable merge conflicts left to the integrator

	envName  string
	envDesc  string
	diffStat string // review: base..candidate
	setupLog string // verify: output of the environment setup commands

	removeAfter bool // disposable checkout (review)
}

// Shell policy building blocks (command prefixes).
var (
	shellBuildTest = []string{
		"go build", "go test", "go vet", "go run", "gofmt", "make", "npm test", "npm run", "npm ci", "npx",
		"yarn", "pnpm", "cargo build", "cargo test", "cargo run", "cargo check", "pytest", "python -m pytest",
		"python3 -m pytest", "swift build", "swift test", "xcodebuild", "./gradlew", "gradle", "mvn",
		"bundle exec", "rake",
	}
	shellGitRead   = []string{"git status", "git diff", "git log", "git show"}
	shellGitCommit = []string{"git add", "git commit"}
)

func concat(lists ...[]string) []string {
	var out []string
	for _, l := range lists {
		out = append(out, l...)
	}
	return out
}

// shellPolicy returns the allowed shell prefixes for a persona (nil for
// read-only personas: adapters allow read-only inspection commands).
func shellPolicy(p model.Persona) []string {
	switch p {
	case model.PersonaImplementer:
		return concat(shellBuildTest, shellGitRead, shellGitCommit)
	case model.PersonaIntegrator:
		return concat(shellBuildTest, shellGitRead, shellGitCommit, []string{"git merge"})
	case model.PersonaReviewer, model.PersonaTester:
		return concat(shellBuildTest, shellGitRead)
	}
	return nil
}

func (s *Scheduler) objDir(obj string) string {
	return filepath.Join(s.o.DataDir, "worktrees", obj)
}
func (s *Scheduler) taskDir(obj, task string) string {
	return filepath.Join(s.objDir(obj), "task-"+task)
}
func (s *Scheduler) integrationDir(obj string) string {
	return filepath.Join(s.objDir(obj), "integration")
}
func (s *Scheduler) taskBaseFile(obj, task string) string {
	return filepath.Join(s.objDir(obj), "task-"+task+".base.json")
}

// readTaskBase returns the base commit recorded when the task worktree was
// first prepared from the base branch ("" if none). Until the first
// task.submit stores it on the task, the executor keeps it next to the
// worktree.
func (s *Scheduler) readTaskBase(obj, task string) (string, error) {
	b, err := os.ReadFile(s.taskBaseFile(obj, task))
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return "", nil
		}
		return "", err
	}
	var v struct {
		Base string `json:"base"`
	}
	if err := json.Unmarshal(b, &v); err != nil {
		return "", err
	}
	return v.Base, nil
}

func (s *Scheduler) writeTaskBase(obj, task, base string) error {
	p := s.taskBaseFile(obj, task)
	if err := os.MkdirAll(filepath.Dir(p), 0o700); err != nil {
		return err
	}
	b, _ := json.Marshal(map[string]string{"base": base})
	tmp := p + ".tmp"
	if err := os.WriteFile(tmp, b, 0o600); err != nil {
		return err
	}
	return os.Rename(tmp, p)
}

func authorName(p model.Persona, providerName string) string {
	return fmt.Sprintf("Accord %s (%s)", p, providerName)
}

const authorEmail = "accord@localhost"

// verificationEnv resolves the objective's verification environment.
func verificationEnv(jc *jobContext) (string, model.VerificationEnv) {
	name := "default"
	if jc.obj.Overrides != nil && jc.obj.Overrides.VerificationEnv != "" {
		name = jc.obj.Overrides.VerificationEnv
	}
	return name, jc.cfg.VerificationEnvs[name]
}

// prepare builds the attempt's workspace according to its job kind. Every
// step is safe to repeat (recovery may run it again over a half-prepared
// workspace).
func (s *Scheduler) prepare(ctx context.Context, jc *jobContext) (*workspace, error) {
	repo, err := worktree.Open(jc.obj.RepoPath)
	if err != nil {
		return nil, fmt.Errorf("open repository %q: %w", jc.obj.RepoPath, err)
	}
	baseBranch := jc.obj.BaseBranch
	if baseBranch == "" {
		if baseBranch, err = repo.CurrentBranch(); err != nil || baseBranch == "" {
			baseBranch = "HEAD"
		}
	}
	baseHead, err := repo.Head(baseBranch)
	if err != nil {
		return nil, fmt.Errorf("resolve base branch %q: %w", baseBranch, err)
	}
	objID := jc.job.ObjectiveID
	ws := &workspace{allowShell: shellPolicy(jc.persona)}
	ws.envName, _ = verificationEnv(jc)
	_, env := verificationEnv(jc)
	ws.envDesc = env.Description

	switch jc.job.Kind {
	case model.JobImplement:
		task := decode[model.Task](*jc.task)
		ws.dir = s.taskDir(objID, jc.task.ID)
		ws.branch = "accord/" + objID + "/" + jc.task.ID
		ws.access = provider.AccessWorkspaceWrite
		// Task.BaseCommit is set by the coordinator when it creates a task that
		// must start from a specific commit (a corrective task starts from the
		// failing candidate), and by task.submit afterwards. When set, the task
		// branch is created at it on first preparation (an existing branch or
		// worktree is reused unchanged).
		base := task.BaseCommit
		if base == "" {
			if base, err = s.readTaskBase(objID, jc.task.ID); err != nil {
				return nil, fmt.Errorf("read task base: %w", err)
			}
		}
		if base != "" {
			if err := repo.EnsureTask(ws.dir, ws.branch, base); err != nil {
				return nil, fmt.Errorf("task worktree: %w", err)
			}
		} else {
			// First run: start from the base branch and build on the
			// approved commits of the dependencies.
			if err := repo.EnsureTask(ws.dir, ws.branch, baseHead); err != nil {
				return nil, fmt.Errorf("task worktree: %w", err)
			}
			deps, err := depCommits(jc, task)
			if err != nil {
				return nil, err
			}
			if len(deps) > 0 {
				if err := worktree.Merge(ws.dir, deps, authorName(jc.persona, jc.asg.Provider), authorEmail); err != nil {
					return nil, fmt.Errorf("merge dependency commits into task worktree: %w", err)
				}
			}
			if base, err = worktree.HeadOf(ws.dir); err != nil {
				return nil, err
			}
			if err := s.writeTaskBase(objID, jc.task.ID, base); err != nil {
				return nil, fmt.Errorf("record task base: %w", err)
			}
		}
		ws.base = base

	case model.JobReview:
		task := decode[model.Task](*jc.task)
		ws.dir = filepath.Join(s.objDir(objID), "review-"+jc.task.ID)
		ws.commit = task.CandidateCommit
		ws.access = provider.AccessWorkspaceWrite // disposable: reviewers build and test
		ws.removeAfter = true
		if err := repo.Remove(ws.dir); err != nil {
			return nil, fmt.Errorf("reset review checkout: %w", err)
		}
		if err := repo.EnsureDetached(ws.dir, ws.commit); err != nil {
			return nil, fmt.Errorf("review checkout: %w", err)
		}
		ws.base = task.BaseCommit
		if ws.base == "" {
			ws.base, _ = s.readTaskBase(objID, jc.task.ID)
		}
		if ws.base == "" {
			ws.base = baseHead
		}
		if ds, err := worktree.DiffStat(repo.Path, ws.base, ws.commit); err == nil {
			ws.diffStat = ds
		} else {
			ws.diffStat = "(diff stat unavailable: " + err.Error() + ")"
		}

	case model.JobIntegrate:
		ws.dir = s.integrationDir(objID)
		ws.branch = "accord/" + objID + "/integration"
		ws.access = provider.AccessWorkspaceWrite
		ws.base = baseHead
		if err := repo.EnsureIntegration(ws.dir, ws.branch, baseHead); err != nil {
			return nil, fmt.Errorf("integration worktree: %w", err)
		}
		approved, err := approvedTaskCommits(jc)
		if err != nil {
			return nil, err
		}
		ws.approved = approved
		author := authorName(model.PersonaIntegrator, jc.asg.Provider)
		for _, tc := range approved {
			err := worktree.Merge(ws.dir, []string{tc.Commit}, author, authorEmail)
			var ce *worktree.ConflictError
			switch {
			case err == nil:
				ws.merged = append(ws.merged, tc.Commit)
			case errors.As(err, &ce):
				ws.conflicts = append(ws.conflicts, fmt.Sprintf("task %s commit %s conflicts in: %s",
					tc.TaskID, tc.Commit, strings.Join(ce.Files, ", ")))
			default:
				return nil, fmt.Errorf("merge task %s commit %s: %w", tc.TaskID, tc.Commit, err)
			}
		}

	case model.JobVerify:
		cand := decode[model.Candidate](*jc.candidate)
		ws.dir = filepath.Join(s.objDir(objID), "verify-"+jc.candidate.ID)
		ws.commit = cand.Commit
		ws.access = provider.AccessWorkspaceWrite
		if err := repo.Remove(ws.dir); err != nil {
			return nil, fmt.Errorf("reset verify worktree: %w", err)
		}
		if err := repo.EnsureDetached(ws.dir, cand.Commit); err != nil {
			return nil, fmt.Errorf("verify worktree: %w", err)
		}
		ws.env = env.Env
		var log bytes.Buffer
		for _, cmdline := range env.Setup {
			out, err := runSetup(ctx, ws.dir, cmdline, env.Env)
			fmt.Fprintf(&log, "$ %s\n%s\n", cmdline, out)
			if err != nil {
				return nil, fmt.Errorf("verification environment %q setup command %q failed: %v\n%s",
					ws.envName, cmdline, err, tail(out, 4000))
			}
		}
		ws.setupLog = log.String()

	default: // research, design, challenge, plan, plan_check: read-only checkout
		ws.dir = filepath.Join(s.objDir(objID), "read-"+jc.asg.ID)
		ws.commit = baseHead
		ws.access = provider.AccessReadOnly
		ws.allowNetwork = jc.persona == model.PersonaResearcher
		if err := repo.EnsureDetached(ws.dir, baseHead); err != nil {
			return nil, fmt.Errorf("read-only checkout: %w", err)
		}
	}
	return ws, nil
}

// afterRun finalizes the workspace once the worker has exited.
func (s *Scheduler) afterRun(jc *jobContext) error {
	ws := jc.ws
	switch jc.job.Kind {
	case model.JobImplement:
		task := decode[model.Task](*jc.task)
		head, _, err := worktree.CommitAll(ws.dir, "accord: "+task.Title, authorName(jc.persona, jc.asg.Provider), authorEmail)
		if err != nil {
			return fmt.Errorf("commit task worktree: %w", err)
		}
		ws.head = head
	case model.JobIntegrate:
		head, _, err := worktree.CommitAll(ws.dir, "accord: integration", authorName(jc.persona, jc.asg.Provider), authorEmail)
		if err != nil {
			return fmt.Errorf("commit integration worktree: %w", err)
		}
		ws.head = head
		var missing []string
		for _, tc := range ws.approved {
			ok, err := worktree.IsAncestor(ws.dir, tc.Commit, head)
			if err != nil {
				return fmt.Errorf("check task %s commit: %w", tc.TaskID, err)
			}
			if !ok {
				missing = append(missing, tc.TaskID+"@"+tc.Commit)
			}
		}
		if len(missing) > 0 {
			return fmt.Errorf("integration HEAD %s does not contain approved task commits: %s", head, strings.Join(missing, ", "))
		}
	}
	return nil
}

// cleanup discards disposable checkouts.
func (s *Scheduler) cleanup(jc *jobContext) {
	if jc.ws == nil || !jc.ws.removeAfter {
		return
	}
	if repo, err := worktree.Open(jc.obj.RepoPath); err == nil {
		if err := repo.Remove(jc.ws.dir); err != nil {
			s.log.Warn("remove disposable checkout", "dir", jc.ws.dir, "err", err)
		}
	}
}

// depCommits returns the approved commits of task's dependencies in
// dependency order.
func depCommits(jc *jobContext, task model.Task) ([]string, error) {
	if len(task.Deps) == 0 {
		return nil, nil
	}
	want := map[string]bool{}
	for _, d := range task.Deps {
		want[d] = true
	}
	var deps []model.Record
	for _, r := range jc.ix.kind(model.KindTask) {
		if want[r.ID] {
			deps = append(deps, r)
		}
	}
	ordered, err := topoTasks(deps)
	if err != nil {
		return nil, err
	}
	var out []string
	for _, r := range ordered {
		t := decode[model.Task](r)
		if r.State != model.TaskApproved || t.CandidateCommit == "" {
			return nil, fmt.Errorf("dependency task %s is %s without an approved commit", r.ID, r.State)
		}
		out = append(out, t.CandidateCommit)
	}
	return out, nil
}

// approvedTaskCommits lists the approved task commits to integrate, in
// dependency order.
func approvedTaskCommits(jc *jobContext) ([]model.TaskCommit, error) {
	var tasks []model.Record
	for _, r := range jc.ix.kind(model.KindTask) {
		if r.State == model.TaskApproved {
			tasks = append(tasks, r)
		}
	}
	ordered, err := topoTasks(tasks)
	if err != nil {
		return nil, err
	}
	out := []model.TaskCommit{}
	for _, r := range ordered {
		t := decode[model.Task](r)
		if t.CandidateCommit == "" {
			return nil, fmt.Errorf("approved task %s has no candidate commit", r.ID)
		}
		out = append(out, model.TaskCommit{TaskID: r.ID, Rev: r.Rev, Commit: t.CandidateCommit})
	}
	return out, nil
}

// runSetup runs one verification setup command with sh -c in dir.
func runSetup(ctx context.Context, dir, cmdline string, env map[string]string) (string, error) {
	cmd := exec.CommandContext(ctx, "sh", "-c", cmdline)
	cmd.Dir = dir
	cmd.Env = os.Environ()
	for k, v := range env {
		cmd.Env = append(cmd.Env, k+"="+v)
	}
	out, err := cmd.CombinedOutput()
	return string(out), err
}

func tail(s string, n int) string {
	if len(s) <= n {
		return s
	}
	return "…" + s[len(s)-n:]
}
