package worktree

import (
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
)

func run(t *testing.T, dir string, args ...string) string {
	t.Helper()
	cmd := exec.Command("git", append([]string{"-C", dir, "-c", "user.name=T", "-c", "user.email=t@x"}, args...)...)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("git %v: %v\n%s", args, err, out)
	}
	return strings.TrimSpace(string(out))
}

func write(t *testing.T, path, content string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
}

func read(t *testing.T, path string) string {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return string(b)
}

// newRepo creates a repo (in a path with spaces) with one commit on main.
func newRepo(t *testing.T) (*Repo, string, string) {
	t.Helper()
	t.Setenv("HOME", t.TempDir())
	t.Setenv("GIT_CONFIG_NOSYSTEM", "1")
	base := filepath.Join(t.TempDir(), "my projects")
	main := filepath.Join(base, "main repo")
	if err := os.MkdirAll(main, 0o755); err != nil {
		t.Fatal(err)
	}
	run(t, main, "init", "-q", "-b", "main")
	write(t, filepath.Join(main, "a.txt"), "line1\nline2\nline3\n")
	write(t, filepath.Join(main, ".gitignore"), "build/\n")
	run(t, main, "add", "-A")
	run(t, main, "commit", "-q", "-m", "init")
	r, err := Open(filepath.Join(main, "."))
	if err != nil {
		t.Fatal(err)
	}
	return r, run(t, main, "rev-parse", "HEAD"), filepath.Join(base, "worktrees dir")
}

// mainState captures everything that must not change in the user's checkout.
func mainState(t *testing.T, r *Repo) string {
	return run(t, r.Path, "rev-parse", "HEAD") + "|" + run(t, r.Path, "symbolic-ref", "HEAD") + "|" +
		run(t, r.Path, "status", "--porcelain", "--untracked-files=all")
}

func TestOpen(t *testing.T) {
	r, _, _ := newRepo(t)
	sub := filepath.Join(r.Path, "sub dir")
	os.MkdirAll(sub, 0o755)
	r2, err := Open(sub)
	if err != nil || r2.Path != r.Path {
		t.Fatalf("Open(sub) = %v, %v", r2, err)
	}
	if _, err := Open(t.TempDir()); !errors.Is(err, ErrNotRepo) {
		t.Fatalf("want ErrNotRepo, got %v", err)
	}
	if _, err := Open(filepath.Join(t.TempDir(), "missing")); !errors.Is(err, ErrNotRepo) {
		t.Fatalf("want ErrNotRepo, got %v", err)
	}
	b, err := r.CurrentBranch()
	if err != nil || b != "main" {
		t.Fatalf("branch %q %v", b, err)
	}
	h, err := r.Head("main")
	if err != nil || len(h) != 40 {
		t.Fatalf("head %q %v", h, err)
	}
	if _, err := r.Head("no-such-ref"); err == nil {
		t.Fatal("want error")
	}
	if _, err := r.Head("--help"); err == nil {
		t.Fatal("want error for option-like ref")
	}
}

func TestTaskIsolationAndIdempotence(t *testing.T) {
	r, base, wts := newRepo(t)
	before := mainState(t, r)
	d1, d2 := filepath.Join(wts, "task one"), filepath.Join(wts, "task two")
	b1, b2 := "accord/obj_1/task_1", "accord/obj_1/task_2"
	if err := r.EnsureTask(d1, b1, base); err != nil {
		t.Fatal(err)
	}
	if err := r.EnsureTask(d2, b2, base); err != nil {
		t.Fatal(err)
	}
	write(t, filepath.Join(d1, "one.txt"), "1")
	write(t, filepath.Join(d2, "two.txt"), "2")
	c1, committed, err := CommitAll(d1, "task 1 work", "Implementer", "impl@accord")
	if err != nil || !committed {
		t.Fatalf("commit: %v %v", committed, err)
	}
	if _, err := os.Stat(filepath.Join(d2, "one.txt")); err == nil {
		t.Fatal("task 2 sees task 1's file")
	}
	if _, err := os.Stat(filepath.Join(r.Path, "one.txt")); err == nil {
		t.Fatal("main checkout sees task file")
	}
	if got := mainState(t, r); got != before {
		t.Fatalf("main checkout changed: %q -> %q", before, got)
	}
	if author := run(t, d1, "log", "-1", "--format=%an <%ae>|%cn"); author != "Implementer <impl@accord>|Implementer" {
		t.Fatalf("author %q", author)
	}
	if h, _ := HeadOf(d1); h != c1 {
		t.Fatalf("HeadOf %q want %q", h, c1)
	}

	// Idempotent: existing worktree left as-is (uncommitted + committed work kept).
	write(t, filepath.Join(d1, "wip.txt"), "wip")
	if err := r.EnsureTask(d1, b1, base); err != nil {
		t.Fatal(err)
	}
	if h, _ := HeadOf(d1); h != c1 {
		t.Fatal("EnsureTask moved HEAD")
	}
	if read(t, filepath.Join(d1, "wip.txt")) != "wip" {
		t.Fatal("wip lost")
	}
	// Wrong branch for an existing worktree is an error.
	if err := r.EnsureTask(d1, b2, base); err == nil {
		t.Fatal("want error for branch mismatch")
	}

	// Worktree removed but branch kept: recreated on the existing branch.
	if err := r.Remove(d1); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(d1); err == nil {
		t.Fatal("dir still exists")
	}
	if err := r.Remove(d1); err != nil {
		t.Fatalf("second Remove: %v", err)
	}
	if err := r.EnsureTask(d1, b1, base); err != nil {
		t.Fatal(err)
	}
	if h, _ := HeadOf(d1); h != c1 {
		t.Fatal("recreated worktree lost commits")
	}

	// Directory deleted behind git's back: pruned and recreated.
	os.RemoveAll(d2)
	if err := r.EnsureTask(d2, b2, base); err != nil {
		t.Fatal(err)
	}
	if h, _ := HeadOf(d2); h != base {
		t.Fatalf("head %s", h)
	}

	// A non-empty foreign directory is refused.
	foreign := filepath.Join(wts, "foreign")
	write(t, filepath.Join(foreign, "x"), "x")
	if err := r.EnsureTask(foreign, "accord/obj_1/task_3", base); err == nil {
		t.Fatal("want error for non-empty foreign dir")
	}
	// The main checkout itself is refused.
	if err := r.EnsureDetached(r.Path, base); err == nil {
		t.Fatal("want error for main checkout")
	}
	if err := r.Remove(r.Path); err == nil {
		t.Fatal("want error removing main checkout")
	}
	if got := mainState(t, r); got != before {
		t.Fatalf("main checkout changed: %q -> %q", before, got)
	}
	if b, _ := r.CurrentBranch(); b != "main" {
		t.Fatal("main branch changed")
	}
}

func TestCommitAllClean(t *testing.T) {
	r, base, wts := newRepo(t)
	d := filepath.Join(wts, "t")
	if err := r.EnsureTask(d, "accord/o/t", base); err != nil {
		t.Fatal(err)
	}
	h, committed, err := CommitAll(d, "nothing", "A", "a@x")
	if err != nil || committed || h != base {
		t.Fatalf("%s %v %v", h, committed, err)
	}
	// Ignored files don't make it dirty and aren't committed.
	write(t, filepath.Join(d, "build", "out.bin"), "x")
	if dirty, _ := IsDirty(d); dirty {
		t.Fatal("ignored file counted as dirty")
	}
	write(t, filepath.Join(d, "a.txt"), "changed\n")
	os.Remove(filepath.Join(d, ".gitignore"))
	write(t, filepath.Join(d, ".gitignore"), "build/\n")
	if dirty, _ := IsDirty(d); !dirty {
		t.Fatal("want dirty")
	}
	h, committed, err = CommitAll(d, "change", "A", "a@x")
	if err != nil || !committed || h == base {
		t.Fatalf("%s %v %v", h, committed, err)
	}
	if dirty, _ := IsDirty(d); dirty {
		t.Fatal("still dirty after commit")
	}
	if files := run(t, d, "show", "--name-only", "--format=", "HEAD"); files != "a.txt" {
		t.Fatalf("committed files %q", files)
	}
	ok, err := IsAncestor(r.Path, base, h)
	if err != nil || !ok {
		t.Fatalf("IsAncestor %v %v", ok, err)
	}
	ok, err = IsAncestor(r.Path, h, base)
	if err != nil || ok {
		t.Fatalf("IsAncestor reverse %v %v", ok, err)
	}
	stat, err := DiffStat(r.Path, base, h)
	if err != nil || !strings.Contains(stat, "a.txt") || !strings.Contains(stat, "1 file changed") {
		t.Fatalf("diffstat %q %v", stat, err)
	}
}

func TestDetached(t *testing.T) {
	r, base, wts := newRepo(t)
	td := filepath.Join(wts, "task")
	if err := r.EnsureTask(td, "accord/o/t", base); err != nil {
		t.Fatal(err)
	}
	write(t, filepath.Join(td, "new.txt"), "n")
	c, _, err := CommitAll(td, "x", "A", "a@x")
	if err != nil {
		t.Fatal(err)
	}
	rd := filepath.Join(wts, "review dir")
	if err := r.EnsureDetached(rd, c[:12]); err != nil {
		t.Fatal(err)
	}
	if h, _ := HeadOf(rd); h != c {
		t.Fatalf("head %s want %s", h, c)
	}
	if b := run(t, rd, "rev-parse", "--abbrev-ref", "HEAD"); b != "HEAD" {
		t.Fatalf("not detached: %s", b)
	}
	// Same commit: left as-is.
	write(t, filepath.Join(rd, "scratch"), "s")
	if err := r.EnsureDetached(rd, c); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(rd, "scratch")); err != nil {
		t.Fatal("same-commit detached worktree was recreated")
	}
	// Different commit: recreated cleanly.
	if err := r.EnsureDetached(rd, base); err != nil {
		t.Fatal(err)
	}
	if h, _ := HeadOf(rd); h != base {
		t.Fatalf("head %s want %s", h, base)
	}
	if _, err := os.Stat(filepath.Join(rd, "scratch")); err == nil {
		t.Fatal("old content survived recreate")
	}
	if _, err := os.Stat(filepath.Join(rd, "new.txt")); err == nil {
		t.Fatal("wrong checkout")
	}
	if err := r.EnsureDetached(filepath.Join(wts, "bad"), "deadbeef"); err == nil {
		t.Fatal("want error for unknown commit")
	}
}

func makeTask(t *testing.T, r *Repo, base, dir, branch, file, content string) string {
	t.Helper()
	if err := r.EnsureTask(dir, branch, base); err != nil {
		t.Fatal(err)
	}
	write(t, filepath.Join(dir, file), content)
	c, _, err := CommitAll(dir, "work on "+file, "Impl", "impl@x")
	if err != nil {
		t.Fatal(err)
	}
	return c
}

func TestIntegrationMerge(t *testing.T) {
	r, base, wts := newRepo(t)
	before := mainState(t, r)
	c1 := makeTask(t, r, base, filepath.Join(wts, "t1"), "accord/o/t1", "one.txt", "1")
	c2 := makeTask(t, r, base, filepath.Join(wts, "t2"), "accord/o/t2", "two.txt", "2")
	id := filepath.Join(wts, "integration dir")
	if err := r.EnsureIntegration(id, "accord/o/integration", base); err != nil {
		t.Fatal(err)
	}
	if err := Merge(id, []string{c1, c2}, "Integrator", "int@x"); err != nil {
		t.Fatal(err)
	}
	head, _ := HeadOf(id)
	for _, c := range []string{c1, c2} {
		if ok, _ := IsAncestor(r.Path, c, head); !ok {
			t.Fatalf("%s not merged", c)
		}
	}
	if parents := strings.Fields(run(t, id, "log", "-1", "--format=%P")); len(parents) != 2 {
		t.Fatalf("not a merge commit (no-ff): %v", parents)
	}
	if a := run(t, id, "log", "-1", "--format=%an"); a != "Integrator" {
		t.Fatalf("merge author %q", a)
	}
	if dirty, _ := IsDirty(id); dirty {
		t.Fatal("dirty after merge")
	}

	// Re-ensure resets the branch to base and cleans the tree (even ignored files).
	write(t, filepath.Join(id, "junk.txt"), "j")
	write(t, filepath.Join(id, "build", "x"), "x")
	if err := r.EnsureIntegration(id, "accord/o/integration", base); err != nil {
		t.Fatal(err)
	}
	if h, _ := HeadOf(id); h != base {
		t.Fatalf("integration not reset: %s", h)
	}
	if b, _ := r.Head("accord/o/integration"); b != base {
		t.Fatalf("branch not reset: %s", b)
	}
	for _, f := range []string{"junk.txt", "build", "one.txt"} {
		if _, err := os.Stat(filepath.Join(id, f)); err == nil {
			t.Fatalf("%s survived reset", f)
		}
	}
	if got := mainState(t, r); got != before {
		t.Fatalf("main checkout changed")
	}
}

func TestMergeConflict(t *testing.T) {
	r, base, wts := newRepo(t)
	c1 := makeTask(t, r, base, filepath.Join(wts, "t1"), "accord/o/t1", "a.txt", "task one\n")
	c2 := makeTask(t, r, base, filepath.Join(wts, "t2"), "accord/o/t2", "a.txt", "task two\n")
	c3 := makeTask(t, r, base, filepath.Join(wts, "t3"), "accord/o/t3", "three.txt", "3")
	id := filepath.Join(wts, "int")
	if err := r.EnsureIntegration(id, "accord/o/int", base); err != nil {
		t.Fatal(err)
	}
	err := Merge(id, []string{c1, c2, c3}, "I", "i@x")
	var ce *ConflictError
	if !errors.As(err, &ce) {
		t.Fatalf("want ConflictError, got %v", err)
	}
	if ce.Commit != c2 || !slices.Equal(ce.Files, []string{"a.txt"}) {
		t.Fatalf("conflict %+v", ce)
	}
	// Aborted: clean tree at the first merge, no MERGE_HEAD.
	if dirty, _ := IsDirty(id); dirty {
		t.Fatal("dirty after aborted merge")
	}
	head, _ := HeadOf(id)
	if ok, _ := IsAncestor(r.Path, c1, head); !ok {
		t.Fatal("first merge lost")
	}
	if ok, _ := IsAncestor(r.Path, c2, head); ok {
		t.Fatal("conflicting commit merged")
	}
	if _, err := git(id, "rev-parse", "--verify", "MERGE_HEAD"); err == nil {
		t.Fatal("merge still in progress")
	}
	if read(t, filepath.Join(id, "a.txt")) != "task one\n" {
		t.Fatal("content wrong")
	}
	if err := Merge(id, []string{"--bogus"}, "I", "i@x"); err == nil {
		t.Fatal("want error for option-like commit")
	}
}

func TestInvalidBranch(t *testing.T) {
	r, base, wts := newRepo(t)
	for _, b := range []string{"", "-x", "bad..name", "has space"} {
		if err := r.EnsureTask(filepath.Join(wts, "x"), b, base); err == nil {
			t.Errorf("branch %q accepted", b)
		}
	}
}

func TestConcurrentEnsure(t *testing.T) {
	r, base, wts := newRepo(t)
	var wg sync.WaitGroup
	errs := make(chan error, 8)
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			n := string(rune('a' + i))
			errs <- r.EnsureTask(filepath.Join(wts, n), "accord/o/"+n, base)
		}(i)
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		if err != nil {
			t.Fatal(err)
		}
	}
}
