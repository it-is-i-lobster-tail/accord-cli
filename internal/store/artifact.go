package store

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"regexp"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// ArtifactStore is a content-addressed file store: each blob lives at
// <Dir>/<sha[0:2]>/<sha256>. Writes are atomic (temp file + fsync + rename)
// and idempotent. Safe for concurrent use.
type ArtifactStore struct {
	Dir string
}

// NewArtifactStore creates dir if needed and returns a store rooted there.
func NewArtifactStore(dir string) (*ArtifactStore, error) {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, fmt.Errorf("store: create artifacts dir: %w", err)
	}
	return &ArtifactStore{Dir: dir}, nil
}

var shaRe = regexp.MustCompile(`^[0-9a-f]{64}$`)

func validSHA(s string) bool { return shaRe.MatchString(s) }

// Path returns the file path for sha (it may not exist). It returns "" for
// a string that is not a lowercase hex sha256.
func (s *ArtifactStore) Path(sha string) string {
	if !validSHA(sha) {
		return ""
	}
	return filepath.Join(s.Dir, sha[:2], sha)
}

// Put stores content and returns its ref. Storing identical content again
// is a no-op apart from refreshing the file's mtime (so a re-put blob is
// not pruned as old). The ref's Name/MediaType are the caller's; the file
// is named only by its hash.
func (s *ArtifactStore) Put(name, mediaType string, content []byte) (model.ArtifactRef, error) {
	sum := sha256.Sum256(content)
	sha := hex.EncodeToString(sum[:])
	ref := model.ArtifactRef{SHA256: sha, Name: name, MediaType: mediaType, Size: int64(len(content))}
	if s.touch(sha) {
		return ref, nil
	}
	tmp, err := s.tempFile()
	if err != nil {
		return ref, err
	}
	if _, err := tmp.Write(content); err != nil {
		tmp.Close()
		os.Remove(tmp.Name())
		return ref, fmt.Errorf("store: write artifact: %w", err)
	}
	return ref, s.commit(tmp, sha)
}

// PutFile streams the file at path into the store (for large logs) and
// returns its ref. name defaults to the file's base name.
func (s *ArtifactStore) PutFile(path, name, mediaType string) (model.ArtifactRef, error) {
	if name == "" {
		name = filepath.Base(path)
	}
	f, err := os.Open(path)
	if err != nil {
		return model.ArtifactRef{}, fmt.Errorf("store: open %s: %w", path, err)
	}
	defer f.Close()
	tmp, err := s.tempFile()
	if err != nil {
		return model.ArtifactRef{}, err
	}
	h := sha256.New()
	n, err := io.Copy(io.MultiWriter(tmp, h), f)
	if err != nil {
		tmp.Close()
		os.Remove(tmp.Name())
		return model.ArtifactRef{}, fmt.Errorf("store: copy artifact: %w", err)
	}
	sha := hex.EncodeToString(h.Sum(nil))
	ref := model.ArtifactRef{SHA256: sha, Name: name, MediaType: mediaType, Size: n}
	if s.touch(sha) {
		tmp.Close()
		os.Remove(tmp.Name())
		return ref, nil
	}
	return ref, s.commit(tmp, sha)
}

func (s *ArtifactStore) tempFile() (*os.File, error) {
	f, err := os.CreateTemp(s.Dir, ".tmp-*")
	if err != nil {
		return nil, fmt.Errorf("store: create temp artifact: %w", err)
	}
	return f, nil
}

// touch refreshes the mtime of an existing blob; reports whether it exists.
func (s *ArtifactStore) touch(sha string) bool {
	p := s.Path(sha)
	if _, err := os.Stat(p); err != nil {
		return false
	}
	now := time.Now()
	_ = os.Chtimes(p, now, now)
	return true
}

func (s *ArtifactStore) commit(tmp *os.File, sha string) error {
	name := tmp.Name()
	if err := tmp.Sync(); err != nil {
		tmp.Close()
		os.Remove(name)
		return fmt.Errorf("store: fsync artifact: %w", err)
	}
	if err := tmp.Close(); err != nil {
		os.Remove(name)
		return fmt.Errorf("store: close artifact: %w", err)
	}
	dir := filepath.Join(s.Dir, sha[:2])
	if err := os.MkdirAll(dir, 0o700); err != nil {
		os.Remove(name)
		return fmt.Errorf("store: create artifact dir: %w", err)
	}
	if err := os.Chmod(name, 0o600); err != nil {
		os.Remove(name)
		return err
	}
	if err := os.Rename(name, filepath.Join(dir, sha)); err != nil {
		os.Remove(name)
		return fmt.Errorf("store: rename artifact: %w", err)
	}
	syncDir(dir)
	return nil
}

func syncDir(dir string) {
	if d, err := os.Open(dir); err == nil {
		_ = d.Sync()
		d.Close()
	}
}

// Get returns the bytes of sha, or an error wrapping ErrNotFound.
func (s *ArtifactStore) Get(sha string) ([]byte, error) {
	p := s.Path(sha)
	if p == "" {
		return nil, fmt.Errorf("store: invalid artifact sha256 %q", sha)
	}
	b, err := os.ReadFile(p)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, fmt.Errorf("%w: artifact %s", ErrNotFound, sha)
	}
	return b, err
}

// Open opens the blob sha for streaming reads (ErrNotFound if missing).
func (s *ArtifactStore) Open(sha string) (*os.File, error) {
	p := s.Path(sha)
	if p == "" {
		return nil, fmt.Errorf("store: invalid artifact sha256 %q", sha)
	}
	f, err := os.Open(p)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, fmt.Errorf("%w: artifact %s", ErrNotFound, sha)
	}
	return f, err
}

// Has reports whether blob sha exists.
func (s *ArtifactStore) Has(sha string) bool {
	p := s.Path(sha)
	if p == "" {
		return false
	}
	_, err := os.Stat(p)
	return err == nil
}

// walk calls fn for every blob in the store.
func (s *ArtifactStore) walk(fn func(sha, path string, info fs.FileInfo) error) error {
	shards, err := os.ReadDir(s.Dir)
	if err != nil {
		return err
	}
	for _, sh := range shards {
		if !sh.IsDir() || len(sh.Name()) != 2 {
			continue
		}
		dir := filepath.Join(s.Dir, sh.Name())
		ents, err := os.ReadDir(dir)
		if err != nil {
			return err
		}
		for _, e := range ents {
			if e.IsDir() || !validSHA(e.Name()) || e.Name()[:2] != sh.Name() {
				continue
			}
			info, err := e.Info()
			if err != nil {
				if errors.Is(err, fs.ErrNotExist) {
					continue
				}
				return err
			}
			if err := fn(e.Name(), filepath.Join(dir, e.Name()), info); err != nil {
				return err
			}
		}
	}
	return nil
}

// Prune deletes blobs whose mtime is before olderThan and for which
// referenced(sha) is false, plus stale temp files older than olderThan. It
// returns the deleted shas. referenced must be non-nil.
func (s *ArtifactStore) Prune(olderThan time.Time, referenced func(sha string) bool) ([]string, error) {
	var removed []string
	err := s.walk(func(sha, path string, info fs.FileInfo) error {
		if !info.ModTime().Before(olderThan) || referenced(sha) {
			return nil
		}
		if err := os.Remove(path); err != nil && !errors.Is(err, fs.ErrNotExist) {
			return err
		}
		removed = append(removed, sha)
		return nil
	})
	if err != nil {
		return removed, err
	}
	if tmps, err := filepath.Glob(filepath.Join(s.Dir, ".tmp-*")); err == nil {
		for _, p := range tmps {
			if info, err := os.Stat(p); err == nil && info.ModTime().Before(olderThan) {
				_ = os.Remove(p)
			}
		}
	}
	return removed, nil
}

var shaScanRe = regexp.MustCompile(`[0-9a-f]{64}`)

// ReferencedArtifacts returns the set of sha256 strings that appear
// anywhere in current records' data, revision data, or attempts' logs. It
// errs on the side of retention: any 64-hex token counts as a reference.
func (t *Tx) ReferencedArtifacts() (map[string]bool, error) {
	refs := map[string]bool{}
	for _, q := range []string{
		`SELECT data FROM records`,
		`SELECT data FROM revisions`,
		`SELECT log FROM attempts WHERE log IS NOT NULL`,
	} {
		rows, err := t.query(q)
		if err != nil {
			return nil, err
		}
		for rows.Next() {
			var s string
			if err := rows.Scan(&s); err != nil {
				rows.Close()
				return nil, err
			}
			for _, m := range shaScanRe.FindAllString(s, -1) {
				refs[m] = true
			}
		}
		err = rows.Err()
		rows.Close()
		if err != nil {
			return nil, err
		}
	}
	return refs, nil
}

// PutArtifact stores content in the artifact store and indexes it, in its
// own write transaction. Coordinator code already inside a Write should
// call db.Artifacts.Put followed by tx.PutArtifactMeta instead.
func (db *DB) PutArtifact(ctx context.Context, name, mediaType string, content []byte) (model.ArtifactRef, error) {
	ref, err := db.Artifacts.Put(name, mediaType, content)
	if err != nil {
		return ref, err
	}
	return ref, db.Write(ctx, func(tx *Tx) error { return tx.PutArtifactMeta(ref) })
}

// PruneArtifacts deletes artifacts older than olderThan (by file mtime)
// that are not referenced by any record, revision or attempt log (see
// ReferencedArtifacts), and removes them from the index. Returns the
// number of blobs deleted. olderThan should leave a generous margin so
// blobs written for an in-flight transaction are never considered.
func (db *DB) PruneArtifacts(ctx context.Context, olderThan time.Time) (int, error) {
	var refs map[string]bool
	if err := db.Read(ctx, func(tx *Tx) (err error) {
		refs, err = tx.ReferencedArtifacts()
		return err
	}); err != nil {
		return 0, err
	}
	removed, err := db.Artifacts.Prune(olderThan, func(sha string) bool { return refs[sha] })
	if len(removed) > 0 {
		if werr := db.Write(ctx, func(tx *Tx) error {
			for _, sha := range removed {
				if err := tx.DeleteArtifactMeta(sha); err != nil {
					return err
				}
			}
			return nil
		}); werr != nil && err == nil {
			err = werr
		}
	}
	return len(removed), err
}
