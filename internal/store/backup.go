package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"sort"
	"time"
)

// BackupDirName returns a sortable directory name for a backup taken at t,
// e.g. "20261213T101500.000Z". PruneBackups relies on names sorting in time
// order.
func BackupDirName(t time.Time) string {
	return t.UTC().Format("20060102T150405.000Z")
}

// Backup writes a consistent copy of the data dir into destDir, which must
// not exist or be empty: <destDir>/accord.sqlite3 (via VACUUM INTO, a
// transactionally consistent snapshot) and <destDir>/artifacts/ (every blob
// present after the snapshot was taken, so every artifact the snapshot
// references is included, since blobs are written before the transaction
// that references them commits). store.Open(destDir) opens the backup.
// Returns the database file size and the number of artifacts copied.
func (db *DB) Backup(ctx context.Context, destDir string) (dbBytes int64, artifacts int, err error) {
	if err := os.MkdirAll(destDir, 0o700); err != nil {
		return 0, 0, fmt.Errorf("store: backup: %w", err)
	}
	ents, err := os.ReadDir(destDir)
	if err != nil {
		return 0, 0, fmt.Errorf("store: backup: %w", err)
	}
	if len(ents) > 0 {
		return 0, 0, fmt.Errorf("store: backup: destination %s is not empty", destDir)
	}
	dest, err := filepath.Abs(filepath.Join(destDir, DBFile))
	if err != nil {
		return 0, 0, err
	}
	// A dedicated, non-query-only connection: VACUUM INTO cannot run inside
	// a transaction and writes a new file.
	conn, err := sql.Open("sqlite", dsn(db.path, false))
	if err != nil {
		return 0, 0, fmt.Errorf("store: backup: %w", err)
	}
	defer conn.Close()
	if _, err := conn.ExecContext(ctx, `VACUUM INTO ?`, dest); err != nil {
		return 0, 0, fmt.Errorf("store: backup: vacuum into: %w", err)
	}
	if f, err := os.Open(dest); err == nil {
		_ = f.Sync()
		f.Close()
	}
	info, err := os.Stat(dest)
	if err != nil {
		return 0, 0, fmt.Errorf("store: backup: %w", err)
	}
	dstArts := filepath.Join(destDir, ArtifactsDir)
	if err := os.MkdirAll(dstArts, 0o700); err != nil {
		return info.Size(), 0, fmt.Errorf("store: backup: %w", err)
	}
	err = db.Artifacts.walk(func(sha, path string, _ fs.FileInfo) error {
		if err := ctx.Err(); err != nil {
			return err
		}
		d := filepath.Join(dstArts, sha[:2])
		if err := os.MkdirAll(d, 0o700); err != nil {
			return err
		}
		if err := copyFile(path, filepath.Join(d, sha)); err != nil {
			if errors.Is(err, fs.ErrNotExist) { // pruned concurrently
				return nil
			}
			return err
		}
		artifacts++
		return nil
	})
	if err != nil {
		return info.Size(), artifacts, fmt.Errorf("store: backup: artifacts: %w", err)
	}
	return info.Size(), artifacts, nil
}

func copyFile(src, dst string) error {
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer in.Close()
	out, err := os.OpenFile(dst, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, 0o600)
	if err != nil {
		return err
	}
	if _, err := io.Copy(out, in); err != nil {
		out.Close()
		return err
	}
	if err := out.Sync(); err != nil {
		out.Close()
		return err
	}
	return out.Close()
}

// PruneBackups keeps the keep newest backups in parent (subdirectories that
// contain an accord.sqlite3, ordered by name; see BackupDirName) and removes
// the rest. Other entries are left alone. Returns the removed paths.
func PruneBackups(parent string, keep int) ([]string, error) {
	if keep < 0 {
		keep = 0
	}
	ents, err := os.ReadDir(parent)
	if errors.Is(err, fs.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	var names []string
	for _, e := range ents {
		if !e.IsDir() {
			continue
		}
		if _, err := os.Stat(filepath.Join(parent, e.Name(), DBFile)); err == nil {
			names = append(names, e.Name())
		}
	}
	sort.Strings(names)
	if len(names) <= keep {
		return nil, nil
	}
	var removed []string
	for _, n := range names[:len(names)-keep] {
		p := filepath.Join(parent, n)
		if err := os.RemoveAll(p); err != nil {
			return removed, err
		}
		removed = append(removed, p)
	}
	return removed, nil
}
