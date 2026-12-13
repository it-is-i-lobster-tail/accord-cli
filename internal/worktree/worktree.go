// Package worktree isolates Accord's work from the user's checkout using git
// worktrees: one branch + worktree per task (`accord/<objectiveID>/<taskID>`),
// detached checkouts for review and verification, and an integration
// worktree.
//
// Everything shells out to `git`, non-interactively (GIT_TERMINAL_PROMPT=0,
// no editor, no pager, hooks disabled). The user's main checkout is never
// modified: Repo methods only add worktree metadata and branches; all
// content-changing commands run with -C <worktree dir>. Nothing ever pushes.
package worktree

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

// gitTimeout bounds a single git invocation.
var gitTimeout = 10 * time.Minute

// ErrNotRepo is returned by Open for a path that is not inside a git work tree.
var ErrNotRepo = errors.New("worktree: not a git repository")

// GitError is a failed git invocation.
type GitError struct {
	Args   []string
	Code   int
	Stderr string
}

func (e *GitError) Error() string {
	return fmt.Sprintf("git %s: exit %d: %s", strings.Join(e.Args, " "), e.Code, strings.TrimSpace(e.Stderr))
}

// ConflictError is returned by Merge when merging Commit conflicted; the
// merge has been aborted and the worktree is back at its pre-merge HEAD.
type ConflictError struct {
	Commit string
	Files  []string
}

func (e *ConflictError) Error() string {
	return fmt.Sprintf("worktree: merge conflict merging %s in %s", e.Commit, strings.Join(e.Files, ", "))
}

// Repo is the user's repository (its top-level working directory).
type Repo struct{ Path string }

// per-repository lock: concurrent `git worktree add/remove` on one repo can
// collide on .git locks.
var (
	locksMu sync.Mutex
	locks   = map[string]*sync.Mutex{}
)

func (r *Repo) lock() func() {
	locksMu.Lock()
	m, ok := locks[r.Path]
	if !ok {
		m = &sync.Mutex{}
		locks[r.Path] = m
	}
	locksMu.Unlock()
	m.Lock()
	return m.Unlock
}

func gitEnv() []string {
	env := os.Environ()
	return append(env,
		"GIT_TERMINAL_PROMPT=0",
		"GIT_EDITOR=true",
		"GIT_SEQUENCE_EDITOR=true",
		"GIT_MERGE_AUTOEDIT=no",
		"GIT_PAGER=cat",
		"GIT_ASKPASS=",
		"SSH_ASKPASS=",
		"LC_ALL=C",
	)
}

// baseArgs disable hooks, signing and other surprises for every invocation.
var baseArgs = []string{
	"-c", "core.hooksPath=/dev/null",
	"-c", "commit.gpgSign=false",
	"-c", "tag.gpgSign=false",
	"-c", "core.pager=cat",
	"-c", "advice.detachedHead=false",
	"-c", "core.fsmonitor=false",
}

// git runs `git -C dir args...` and returns trimmed stdout.
func git(dir string, args ...string) (string, error) {
	out, err := gitRaw(dir, args...)
	return strings.TrimSpace(out), err
}

func gitRaw(dir string, args ...string) (string, error) {
	ctx, cancel := context.WithTimeout(context.Background(), gitTimeout)
	defer cancel()
	full := append(append([]string{"-C", dir}, baseArgs...), args...)
	cmd := exec.CommandContext(ctx, "git", full...)
	cmd.Env = gitEnv()
	cmd.Stdin = nil
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	err := cmd.Run()
	if err != nil {
		code := -1
		var ee *exec.ExitError
		if errors.As(err, &ee) {
			code = ee.ExitCode()
		} else if !errors.Is(err, context.DeadlineExceeded) {
			return "", fmt.Errorf("git %s: %w", strings.Join(args, " "), err)
		}
		return stdout.String(), &GitError{Args: args, Code: code, Stderr: stderr.String()}
	}
	return stdout.String(), nil
}

func exitCode(err error) int {
	var ge *GitError
	if errors.As(err, &ge) {
		return ge.Code
	}
	return -1
}

// checkRef rejects revision arguments git could take as options.
func checkRef(kind, v string) error {
	if v == "" {
		return fmt.Errorf("worktree: empty %s", kind)
	}
	if strings.HasPrefix(v, "-") || strings.ContainsAny(v, " \t\n\x00") {
		return fmt.Errorf("worktree: invalid %s %q", kind, v)
	}
	return nil
}

func checkBranch(branch string) error {
	if err := checkRef("branch", branch); err != nil {
		return err
	}
	if _, err := git(".", "check-ref-format", "--branch", branch); err != nil {
		return fmt.Errorf("worktree: invalid branch name %q", branch)
	}
	return nil
}

// canonical returns an absolute, symlink-resolved path (resolving the
// longest existing prefix), so it compares equal to `git worktree list`.
func canonical(p string) (string, error) {
	abs, err := filepath.Abs(p)
	if err != nil {
		return "", err
	}
	var rest []string
	cur := abs
	for {
		if r, err := filepath.EvalSymlinks(cur); err == nil {
			return filepath.Join(append([]string{r}, rest...)...), nil
		}
		parent := filepath.Dir(cur)
		if parent == cur {
			return abs, nil
		}
		rest = append([]string{filepath.Base(cur)}, rest...)
		cur = parent
	}
}

// Open verifies path is inside a git work tree and returns the repository
// rooted at its top level.
func Open(path string) (*Repo, error) {
	st, err := os.Stat(path)
	if err != nil {
		return nil, fmt.Errorf("%w: %s: %v", ErrNotRepo, path, err)
	}
	if !st.IsDir() {
		return nil, fmt.Errorf("%w: %s is not a directory", ErrNotRepo, path)
	}
	top, err := git(path, "rev-parse", "--show-toplevel")
	if err != nil || top == "" {
		return nil, fmt.Errorf("%w: %s", ErrNotRepo, path)
	}
	top, err = canonical(top)
	if err != nil {
		return nil, err
	}
	return &Repo{Path: top}, nil
}

// CurrentBranch returns the short name of the branch checked out in the
// repository's main checkout, or "" if HEAD is detached.
func (r *Repo) CurrentBranch() (string, error) {
	out, err := git(r.Path, "symbolic-ref", "--short", "-q", "HEAD")
	if err != nil {
		if exitCode(err) == 1 {
			return "", nil // detached
		}
		return "", err
	}
	return out, nil
}

// Head resolves ref to a full commit hash.
func (r *Repo) Head(ref string) (string, error) {
	return resolveCommit(r.Path, ref)
}

func resolveCommit(dir, ref string) (string, error) {
	if err := checkRef("ref", ref); err != nil {
		return "", err
	}
	return git(dir, "rev-parse", "--verify", "--quiet", "--end-of-options", ref+"^{commit}")
}

type wtInfo struct {
	path     string
	head     string
	branch   string // refs/heads/... or ""
	detached bool
	prunable bool
}

func (r *Repo) worktrees() ([]wtInfo, error) {
	out, err := gitRaw(r.Path, "worktree", "list", "--porcelain")
	if err != nil {
		return nil, err
	}
	var list []wtInfo
	var cur *wtInfo
	for _, line := range strings.Split(out, "\n") {
		key, val, _ := strings.Cut(line, " ")
		switch key {
		case "worktree":
			list = append(list, wtInfo{path: val})
			cur = &list[len(list)-1]
		case "HEAD":
			if cur != nil {
				cur.head = val
			}
		case "branch":
			if cur != nil {
				cur.branch = val
			}
		case "detached":
			if cur != nil {
				cur.detached = true
			}
		case "prunable":
			if cur != nil {
				cur.prunable = true
			}
		}
	}
	return list, nil
}

// findWorktree returns the registered worktree at dir (canonical), if any.
func (r *Repo) findWorktree(dir string) (*wtInfo, error) {
	list, err := r.worktrees()
	if err != nil {
		return nil, err
	}
	for i := range list {
		p, err := canonical(list[i].path)
		if err != nil {
			continue
		}
		if p == dir {
			return &list[i], nil
		}
	}
	return nil, nil
}

// prepareDir canonicalizes dir, refuses the main checkout, prunes stale
// registrations, and returns the registered worktree at dir if it is live.
func (r *Repo) prepareDir(dir string) (string, *wtInfo, error) {
	if dir == "" {
		return "", nil, errors.New("worktree: empty dir")
	}
	cdir, err := canonical(dir)
	if err != nil {
		return "", nil, err
	}
	if cdir == r.Path {
		return "", nil, errors.New("worktree: refusing to use the main checkout as a worktree")
	}
	wt, err := r.findWorktree(cdir)
	if err != nil {
		return "", nil, err
	}
	if wt != nil {
		if _, statErr := os.Stat(filepath.Join(cdir, ".git")); statErr != nil || wt.prunable {
			// Registered but its directory is gone: forget it.
			if _, err := git(r.Path, "worktree", "prune"); err != nil {
				return "", nil, err
			}
			wt = nil
		}
	}
	if wt == nil {
		if err := ensureAbsentOrEmpty(cdir); err != nil {
			return "", nil, err
		}
		if err := os.MkdirAll(filepath.Dir(cdir), 0o755); err != nil {
			return "", nil, err
		}
	}
	return cdir, wt, nil
}

func ensureAbsentOrEmpty(dir string) error {
	entries, err := os.ReadDir(dir)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if len(entries) > 0 {
		return fmt.Errorf("worktree: %s exists, is not empty and is not a worktree of this repository", dir)
	}
	return nil
}

func (r *Repo) branchExists(branch string) (bool, error) {
	_, err := git(r.Path, "show-ref", "--verify", "--quiet", "refs/heads/"+branch)
	if err == nil {
		return true, nil
	}
	if exitCode(err) == 1 {
		return false, nil
	}
	return false, err
}

// EnsureTask creates (or reuses, idempotently) branch at baseCommit and a
// worktree at dir with that branch checked out. If the worktree already
// exists it is left as-is (recovery keeps commits and uncommitted work); if
// the branch exists but has no worktree, the existing branch is checked out
// unchanged.
func (r *Repo) EnsureTask(dir, branch, baseCommit string) error {
	if err := checkBranch(branch); err != nil {
		return err
	}
	unlock := r.lock()
	defer unlock()
	cdir, wt, err := r.prepareDir(dir)
	if err != nil {
		return err
	}
	if wt != nil {
		if wt.branch != "refs/heads/"+branch {
			return fmt.Errorf("worktree: %s has %q checked out, want branch %s", cdir, wt.branch, branch)
		}
		return nil
	}
	exists, err := r.branchExists(branch)
	if err != nil {
		return err
	}
	if exists {
		_, err = git(r.Path, "worktree", "add", cdir, branch)
		return err
	}
	base, err := resolveCommit(r.Path, baseCommit)
	if err != nil {
		return fmt.Errorf("worktree: base commit %q: %w", baseCommit, err)
	}
	_, err = git(r.Path, "worktree", "add", "-b", branch, cdir, base)
	return err
}

// EnsureDetached creates a detached worktree at dir checked out at commit
// (for review / verification). If one exists at dir at the same commit it is
// left as-is; at a different commit (or on a branch) it is recreated.
func (r *Repo) EnsureDetached(dir, commit string) error {
	unlock := r.lock()
	defer unlock()
	full, err := resolveCommit(r.Path, commit)
	if err != nil {
		return fmt.Errorf("worktree: commit %q: %w", commit, err)
	}
	cdir, wt, err := r.prepareDir(dir)
	if err != nil {
		return err
	}
	if wt != nil {
		if wt.detached && wt.head == full {
			return nil
		}
		if _, err := git(r.Path, "worktree", "remove", "--force", "--force", cdir); err != nil {
			return err
		}
	}
	_, err = git(r.Path, "worktree", "add", "--detach", cdir, full)
	return err
}

// EnsureIntegration creates or resets branch to baseCommit with a worktree
// at dir. An existing integration worktree is hard-reset and cleaned
// (including any in-progress merge and ignored files).
func (r *Repo) EnsureIntegration(dir, branch, baseCommit string) error {
	if err := checkBranch(branch); err != nil {
		return err
	}
	unlock := r.lock()
	defer unlock()
	base, err := resolveCommit(r.Path, baseCommit)
	if err != nil {
		return fmt.Errorf("worktree: base commit %q: %w", baseCommit, err)
	}
	cdir, wt, err := r.prepareDir(dir)
	if err != nil {
		return err
	}
	if wt == nil {
		_, err = git(r.Path, "worktree", "add", "-B", branch, cdir, base)
		return err
	}
	if _, err := git(cdir, "reset", "--hard", "--quiet"); err != nil {
		return err
	}
	if _, err := git(cdir, "checkout", "--force", "--quiet", "-B", branch, base); err != nil {
		return err
	}
	_, err = git(cdir, "clean", "-ffdx", "--quiet")
	return err
}

// Remove removes the worktree at dir (discarding its uncommitted changes;
// its branch is kept). Removing a worktree that does not exist is a no-op.
func (r *Repo) Remove(dir string) error {
	unlock := r.lock()
	defer unlock()
	cdir, err := canonical(dir)
	if err != nil {
		return err
	}
	if cdir == r.Path {
		return errors.New("worktree: refusing to remove the main checkout")
	}
	wt, err := r.findWorktree(cdir)
	if err != nil {
		return err
	}
	if wt == nil {
		if _, err := os.Stat(cdir); err == nil {
			if err := ensureAbsentOrEmpty(cdir); err != nil {
				return err
			}
			return os.Remove(cdir)
		}
		return nil
	}
	if _, err := os.Stat(cdir); err != nil {
		_, err = git(r.Path, "worktree", "prune")
		return err
	}
	_, err = git(r.Path, "worktree", "remove", "--force", "--force", cdir)
	return err
}

// HeadOf returns the full commit hash checked out in dir.
func HeadOf(dir string) (string, error) {
	return git(dir, "rev-parse", "--verify", "HEAD")
}

// IsDirty reports whether dir has staged, unstaged or untracked changes
// (ignored files do not count).
func IsDirty(dir string) (bool, error) {
	out, err := git(dir, "status", "--porcelain", "--untracked-files=all", "--ignore-submodules=none")
	if err != nil {
		return false, err
	}
	return out != "", nil
}

func identity(name, email string) []string {
	if name == "" {
		name = "Accord"
	}
	if email == "" {
		email = "accord@localhost"
	}
	return []string{"-c", "user.name=" + name, "-c", "user.email=" + email}
}

// CommitAll stages everything in dir and commits it with the given identity
// (as author and committer) if the tree is dirty. It returns HEAD and
// whether a commit was made.
func CommitAll(dir, message, authorName, authorEmail string) (string, bool, error) {
	dirty, err := IsDirty(dir)
	if err != nil {
		return "", false, err
	}
	if !dirty {
		head, err := HeadOf(dir)
		return head, false, err
	}
	if _, err := git(dir, "add", "--all"); err != nil {
		return "", false, err
	}
	if strings.TrimSpace(message) == "" {
		message = "accord: commit worktree changes"
	}
	args := append(identity(authorName, authorEmail), "commit", "--quiet", "--no-verify", "--allow-empty-message", "-m", message)
	if _, err := git(dir, args...); err != nil {
		return "", false, err
	}
	head, err := HeadOf(dir)
	return head, err == nil, err
}

// Merge merges commits into the worktree at dir in order (--no-ff,
// non-interactive). On a conflict it aborts that merge (earlier merges in
// the list stay committed) and returns *ConflictError.
func Merge(dir string, commits []string, authorName, authorEmail string) error {
	for _, c := range commits {
		full, err := resolveCommit(dir, c)
		if err != nil {
			return fmt.Errorf("worktree: merge commit %q: %w", c, err)
		}
		msg := "accord: merge " + c
		args := append(identity(authorName, authorEmail),
			"merge", "--no-ff", "--no-edit", "--no-verify", "--quiet", "-m", msg, full)
		if _, err := git(dir, args...); err != nil {
			files, _ := git(dir, "diff", "--name-only", "--diff-filter=U")
			// Abort fails harmlessly when no merge is in progress (e.g. the
			// merge refused to start because of local changes).
			_, _ = git(dir, "merge", "--abort")
			if files != "" {
				return &ConflictError{Commit: c, Files: strings.Split(files, "\n")}
			}
			return err
		}
	}
	return nil
}

// IsAncestor reports whether ancestor is an ancestor of (or equal to)
// descendant.
func IsAncestor(repoDir, ancestor, descendant string) (bool, error) {
	if err := checkRef("ref", ancestor); err != nil {
		return false, err
	}
	if err := checkRef("ref", descendant); err != nil {
		return false, err
	}
	_, err := git(repoDir, "merge-base", "--is-ancestor", ancestor, descendant)
	switch {
	case err == nil:
		return true, nil
	case exitCode(err) == 1:
		return false, nil
	default:
		return false, err
	}
}

// DiffStat returns `git diff --stat base head`.
func DiffStat(repoDir, base, head string) (string, error) {
	if err := checkRef("ref", base); err != nil {
		return "", err
	}
	if err := checkRef("ref", head); err != nil {
		return "", err
	}
	return git(repoDir, "diff", "--stat", "--no-color", base, head, "--")
}
