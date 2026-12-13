// Package store is Accord's durable state: a SQLite database (records,
// revisions, events, receipts, cursors, assignments, jobs, attempts, artifact
// index), a content-addressed artifact directory, and backups.
//
// Concurrency model: one dedicated writer connection; every write runs in a
// BEGIN IMMEDIATE transaction through (*DB).Write, so writes are serialized.
// Reads run through (*DB).Read on a small pool of query-only connections; each
// Read is a single SQLite read transaction, i.e. a consistent WAL snapshot.
//
// Do not call Write from inside another Write (or Read) callback on the same
// goroutine: the writer connection is held by the outer call and the inner
// call would block forever.
package store

import (
	"context"
	"database/sql"
	_ "embed"
	"errors"
	"fmt"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"time"

	_ "modernc.org/sqlite" // driver "sqlite"
)

//go:embed schema.sql
var schemaSQL string

// SchemaVersion is the version of the embedded schema, recorded in
// meta["schema_version"].
const SchemaVersion = 1

// File and directory names inside a data dir.
const (
	DBFile       = "accord.sqlite3"
	ArtifactsDir = "artifacts"
)

// readPoolSize is the number of concurrent read connections.
const readPoolSize = 4

var (
	// ErrNotFound is returned when a requested row does not exist.
	ErrNotFound = errors.New("store: not found")
	// ErrExists is returned when creating a row whose ID (or record natural
	// key) already exists.
	ErrExists = errors.New("store: already exists")
	// ErrReadOnly is returned by mutating Tx methods called in a Read tx.
	ErrReadOnly = errors.New("store: write in read-only transaction")
	// ErrCursorScope is returned by AdvanceCursor when an existing cursor has
	// a different objective scope than requested.
	ErrCursorScope = errors.New("store: cursor objective scope mismatch")
	// ErrLeaseLost is returned by RenewLease when the attempt is not running
	// or is owned by someone else.
	ErrLeaseLost = errors.New("store: lease lost")
)

// RevConflict is returned by UpdateRecord when expectedRev does not match
// the record's current rev.
type RevConflict struct {
	ID       string
	Expected int
	Actual   int
}

func (e *RevConflict) Error() string {
	return fmt.Sprintf("store: record %s: expected rev %d, current rev %d", e.ID, e.Expected, e.Actual)
}

// DB is an open Accord data directory.
type DB struct {
	// Dir is the data directory.
	Dir string
	// Artifacts is the content-addressed artifact store at Dir/artifacts.
	Artifacts *ArtifactStore
	// Now is the clock used for all stored timestamps. Defaults to
	// time.Now; tests may replace it before use. Values are stored in UTC.
	Now func() time.Time

	writer *sql.DB
	reader *sql.DB
	path   string
}

func dsn(path string, queryOnly bool) string {
	q := url.Values{}
	q.Add("_pragma", "busy_timeout(10000)")
	q.Add("_pragma", "foreign_keys(1)")
	q.Add("_pragma", "journal_mode(WAL)")
	q.Add("_pragma", "synchronous(NORMAL)")
	q.Set("_txlock", "immediate")
	if queryOnly {
		q.Set("_query_only", "1")
	}
	return "file:" + (&url.URL{Path: path}).EscapedPath() + "?" + q.Encode()
}

// Open opens (creating if needed) the data directory dir: the database
// <dir>/accord.sqlite3 (WAL, foreign keys on, busy timeout, synchronous
// NORMAL) with the embedded schema applied, and <dir>/artifacts/.
func Open(dir string) (*DB, error) {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, fmt.Errorf("store: create dir: %w", err)
	}
	abs, err := filepath.Abs(dir)
	if err != nil {
		return nil, err
	}
	arts, err := NewArtifactStore(filepath.Join(abs, ArtifactsDir))
	if err != nil {
		return nil, err
	}
	path := filepath.Join(abs, DBFile)
	w, err := sql.Open("sqlite", dsn(path, false))
	if err != nil {
		return nil, fmt.Errorf("store: open: %w", err)
	}
	w.SetMaxOpenConns(1)
	w.SetMaxIdleConns(1)
	w.SetConnMaxLifetime(0)
	w.SetConnMaxIdleTime(0)
	db := &DB{Dir: abs, Artifacts: arts, Now: time.Now, writer: w, path: path}
	if err := db.migrate(); err != nil {
		w.Close()
		return nil, err
	}
	r, err := sql.Open("sqlite", dsn(path, true))
	if err != nil {
		w.Close()
		return nil, fmt.Errorf("store: open reader: %w", err)
	}
	r.SetMaxOpenConns(readPoolSize)
	r.SetMaxIdleConns(readPoolSize)
	db.reader = r
	return db, nil
}

func (db *DB) migrate() error {
	ctx := context.Background()
	if _, err := db.writer.ExecContext(ctx, schemaSQL); err != nil {
		return fmt.Errorf("store: apply schema: %w", err)
	}
	return db.Write(ctx, func(tx *Tx) error {
		v, ok, err := tx.GetMeta("schema_version")
		if err != nil {
			return err
		}
		if ok {
			n, err := strconv.Atoi(v)
			if err != nil {
				return fmt.Errorf("store: bad schema_version %q", v)
			}
			if n > SchemaVersion {
				return fmt.Errorf("store: database schema version %d is newer than supported %d", n, SchemaVersion)
			}
			if n == SchemaVersion {
				return nil
			}
		}
		return tx.SetMeta("schema_version", strconv.Itoa(SchemaVersion))
	})
}

// Close closes the database connections.
func (db *DB) Close() error {
	var errs []error
	if db.reader != nil {
		errs = append(errs, db.reader.Close())
	}
	if db.writer != nil {
		// Best-effort checkpoint so the main file is self-contained.
		_, _ = db.writer.Exec("PRAGMA wal_checkpoint(TRUNCATE)")
		errs = append(errs, db.writer.Close())
	}
	return errors.Join(errs...)
}

// Path returns the absolute path of the SQLite file.
func (db *DB) Path() string { return db.path }

func (db *DB) now() time.Time {
	if db.Now == nil {
		return time.Now().UTC()
	}
	return db.Now().UTC()
}

// Write runs fn in a BEGIN IMMEDIATE transaction on the writer connection.
// It commits if fn returns nil and rolls back if fn returns an error or
// panics (the panic is re-raised after rollback). Writes are serialized.
func (db *DB) Write(ctx context.Context, fn func(tx *Tx) error) (err error) {
	sqlTx, err := db.writer.BeginTx(ctx, nil)
	if err != nil {
		return fmt.Errorf("store: begin write: %w", err)
	}
	return run(ctx, db, sqlTx, false, fn)
}

// Read runs fn in a read-only transaction that sees one consistent snapshot
// of the database for its whole duration, unaffected by concurrent writers.
// Mutating Tx methods return ErrReadOnly.
func (db *DB) Read(ctx context.Context, fn func(tx *Tx) error) error {
	sqlTx, err := db.reader.BeginTx(ctx, &sql.TxOptions{ReadOnly: true})
	if err != nil {
		return fmt.Errorf("store: begin read: %w", err)
	}
	// Pin the snapshot now (a deferred transaction starts it at first read).
	var one int
	if err := sqlTx.QueryRowContext(ctx, "SELECT 1 FROM meta LIMIT 1").Scan(&one); err != nil && !errors.Is(err, sql.ErrNoRows) {
		_ = sqlTx.Rollback()
		return fmt.Errorf("store: begin read: %w", err)
	}
	return run(ctx, db, sqlTx, true, fn)
}

func run(ctx context.Context, db *DB, sqlTx *sql.Tx, ro bool, fn func(tx *Tx) error) (err error) {
	tx := &Tx{db: db, tx: sqlTx, ctx: ctx, ro: ro}
	done := false
	defer func() {
		if !done {
			_ = sqlTx.Rollback()
		}
	}()
	if err := fn(tx); err != nil {
		done = true
		_ = sqlTx.Rollback()
		return err
	}
	done = true
	if ro {
		return sqlTx.Rollback()
	}
	if err := sqlTx.Commit(); err != nil {
		return fmt.Errorf("store: commit: %w", err)
	}
	return nil
}

// Tx is a transaction obtained from (*DB).Write or (*DB).Read. It must not be
// used after the callback returns. A Tx is not safe for concurrent use.
type Tx struct {
	db  *DB
	tx  *sql.Tx
	ctx context.Context
	ro  bool
}

// ReadOnly reports whether this is a Read transaction.
func (t *Tx) ReadOnly() bool { return t.ro }

// Now returns the DB clock's current time in UTC.
func (t *Tx) Now() time.Time { return t.db.now() }

// Artifacts returns the DB's artifact store.
func (t *Tx) Artifacts() *ArtifactStore { return t.db.Artifacts }

func (t *Tx) writable() error {
	if t.ro {
		return ErrReadOnly
	}
	return nil
}

func (t *Tx) exec(q string, args ...any) (sql.Result, error) {
	return t.tx.ExecContext(t.ctx, q, args...)
}

func (t *Tx) query(q string, args ...any) (*sql.Rows, error) {
	return t.tx.QueryContext(t.ctx, q, args...)
}

func (t *Tx) queryRow(q string, args ...any) *sql.Row {
	return t.tx.QueryRowContext(t.ctx, q, args...)
}

// GetMeta returns meta[key].
func (t *Tx) GetMeta(key string) (value string, found bool, err error) {
	err = t.queryRow(`SELECT value FROM meta WHERE key = ?`, key).Scan(&value)
	if errors.Is(err, sql.ErrNoRows) {
		return "", false, nil
	}
	if err != nil {
		return "", false, err
	}
	return value, true, nil
}

// SetMeta sets meta[key] = value.
func (t *Tx) SetMeta(key, value string) error {
	if err := t.writable(); err != nil {
		return err
	}
	_, err := t.exec(`INSERT INTO meta(key, value) VALUES(?, ?)
		ON CONFLICT(key) DO UPDATE SET value = excluded.value`, key, value)
	return err
}

// ---------------------------------------------------------------- time

// timeLayout is RFC3339 with fixed-width nanoseconds, so that stored
// timestamps compare correctly as strings (RFC3339Nano trims zeros).
const timeLayout = "2006-01-02T15:04:05.000000000Z07:00"

func fmtTime(t time.Time) string { return t.UTC().Format(timeLayout) }

// fmtTimeOpt stores the zero time as "".
func fmtTimeOpt(t time.Time) string {
	if t.IsZero() {
		return ""
	}
	return fmtTime(t)
}

func parseTime(s string) (time.Time, error) {
	if s == "" {
		return time.Time{}, nil
	}
	t, err := time.Parse(time.RFC3339Nano, s)
	if err != nil {
		return time.Time{}, fmt.Errorf("store: bad timestamp %q: %w", s, err)
	}
	return t.UTC(), nil
}

func nullStr(s string) sql.NullString { return sql.NullString{String: s, Valid: s != ""} }

func nullJSON(b []byte) sql.NullString {
	if len(b) == 0 {
		return sql.NullString{}
	}
	return sql.NullString{String: string(b), Valid: true}
}

func rawJSON(ns sql.NullString) []byte {
	if !ns.Valid {
		return nil
	}
	return []byte(ns.String)
}
