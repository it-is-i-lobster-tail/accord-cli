//! Accord's durable state: a
//! SQLite database (records, revisions, events, receipts, cursors,
//! assignments, jobs, attempts, artifact index), a content-addressed
//! artifact directory, and backups.
//!
//! # Concurrency model
//!
//! One dedicated writer connection behind a mutex; every write runs in a
//! `BEGIN IMMEDIATE` transaction through [`Store::write`], so writes are
//! serialized. Reads run through [`Store::read`] on a small pool of
//! `query_only` connections; each read is a single SQLite read transaction
//! whose WAL snapshot is pinned when it begins, so it sees one consistent
//! state of the database however long it runs.
//!
//! The read/write split is a compile-time distinction: a read callback gets
//! a [`ReadTx`] (queries only); a write callback gets a [`WriteTx`], which
//! derefs to [`ReadTx`] and adds the mutations. (The Go store's runtime
//! `ErrReadOnly` therefore does not exist; the read connections are also
//! `query_only` as a backstop.)
//!
//! The API is synchronous; async callers use `spawn_blocking`.
//!
//! Do not call [`Store::write`] from inside another `write` (or `read`)
//! callback on the same thread: the writer connection is held by the outer
//! call and the inner call would block forever. Nesting more than
//! [`READ_POOL_SIZE`] reads on one thread blocks the same way.
//!
//! # Time
//!
//! Every stored timestamp comes from the store's [`Clock`] and is written
//! with [`accord_core::timefmt::format_fixed`] (fixed-width nanoseconds, so
//! timestamps compare correctly as strings). Where the Go store treats a
//! zero `time.Time` as "unset" (an assignment's `created_at`, an attempt's
//! `started_at`, an event's `at`, a job's `not_before`), the Rust store uses
//! [`accord_core::timefmt::GO_ZERO`].

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod artifact;
mod backup;
mod error;
mod events;
mod exec;
mod records;

#[cfg(test)]
mod tests;

use std::fmt;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use accord_core::Clock;
use accord_core::timefmt::{GO_ZERO, format_fixed, parse_rfc3339};
use rusqlite::{Connection, Params, Row};
use time::OffsetDateTime;

pub use artifact::ArtifactStore;
pub use backup::{BackupInfo, backup_dir_name, prune_backups, prune_backups_preserving};
pub use error::{Result, StoreError};
pub use events::{Cursor, DEFAULT_EVENTS_LIMIT, StoredReceipt};

/// The version of the embedded schema, recorded in `meta["schema_version"]`.
pub const SCHEMA_VERSION: i64 = 1;

/// The database file name inside a data dir.
pub const DB_FILE: &str = "accord.sqlite3";

/// The artifact directory name inside a data dir.
pub const ARTIFACTS_DIR: &str = "artifacts";

/// The number of read connections.
pub const READ_POOL_SIZE: usize = 4;

const SCHEMA_SQL: &str = include_str!("schema.sql");

/// SQLite busy timeout for every connection.
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// An open Accord data directory. Cheap to clone (an `Arc` inside); `Send`
/// and `Sync`.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

struct Inner {
    dir: PathBuf,
    path: PathBuf,
    artifacts: ArtifactStore,
    clock: Arc<dyn Clock>,
    writer: Mutex<Connection>,
    readers: Pool,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Best-effort checkpoint so the main file is self-contained.
        let w = self
            .writer
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        let _ = checkpoint(w);
    }
}

fn checkpoint(conn: &Connection) -> rusqlite::Result<()> {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("dir", &self.inner.dir)
            .finish_non_exhaustive()
    }
}

/// A fixed set of read connections.
struct Pool {
    conns: Mutex<Vec<Connection>>,
    available: Condvar,
}

impl Pool {
    fn lock(&self) -> MutexGuard<'_, Vec<Connection>> {
        self.conns.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self) -> PooledConn<'_> {
        let mut conns = self.lock();
        loop {
            if let Some(conn) = conns.pop() {
                return PooledConn {
                    pool: self,
                    conn: Some(conn),
                };
            }
            conns = self
                .available
                .wait(conns)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

struct PooledConn<'a> {
    pool: &'a Pool,
    conn: Option<Connection>,
}

impl Drop for PooledConn<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.conn.take() {
            self.pool.lock().push(c);
            self.pool.available.notify_one();
        }
    }
}

/// Rolls back the connection's open transaction when dropped, unless
/// disarmed (also on unwind, so a panicking callback leaves nothing behind).
struct TxGuard<'a> {
    conn: &'a Connection,
    armed: bool,
}

impl Drop for TxGuard<'_> {
    fn drop(&mut self) {
        if self.armed && !self.conn.is_autocommit() {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

fn configure(conn: &Connection, query_only: bool) -> Result<()> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "foreign_keys", true)?;
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StoreError::Corrupt(format!(
            "could not enable WAL journal mode (got {mode:?})"
        )));
    }
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    if query_only {
        conn.pragma_update(None, "query_only", true)?;
    }
    Ok(())
}

#[cfg(feature = "test-query-count")]
thread_local! {
    static READER_STATEMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Number of SQLite statements executed on reader connections on this test thread.
#[cfg(feature = "test-query-count")]
pub fn reader_statement_count() -> usize {
    READER_STATEMENTS.get()
}

pub(crate) fn open_conn(path: &Path, query_only: bool) -> Result<Connection> {
    let conn = Connection::open(path)?;
    #[cfg(feature = "test-query-count")]
    let conn = {
        let mut conn = conn;
        if query_only {
            conn.trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
                Some(|_: rusqlite::trace::TraceEvent<'_>| {
                    READER_STATEMENTS.set(READER_STATEMENTS.get() + 1);
                }),
            )?;
        }
        conn
    };
    configure(&conn, query_only)?;
    Ok(conn)
}

pub(crate) fn create_dir_private(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

/// Creates `path` if missing and makes it mode 0600 on Unix (an existing
/// file is tightened too). SQLite gives the `-wal` / `-shm` files it
/// creates the database file's mode, so creating the database this way
/// keeps all three private whatever the umask.
pub(crate) fn private_file(path: &Path) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let f = o.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    drop(f);
    Ok(())
}

/// Tightens the database file and any existing `-wal` / `-shm` files to
/// 0600 (files from older builds may be 0644).
fn private_db_files(path: &Path) -> std::io::Result<()> {
    private_file(path)?;
    for suffix in ["-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        let p = PathBuf::from(p);
        if p.exists() {
            private_file(&p)?;
        }
    }
    Ok(())
}

impl Store {
    /// Check an existing database before creating or changing home files.
    /// Migrations repeat this check inside the writer transaction.
    pub fn check_compatibility(dir: &Path) -> Result<()> {
        let path = dir.join(DB_FILE);
        if path
            .try_exists()
            .map_err(|e| StoreError::io("check database", e))?
        {
            let db =
                Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            db.busy_timeout(BUSY_TIMEOUT)?;
            checked_version(&db)?;
        }
        Ok(())
    }

    /// Opens (creating if needed) the data directory `dir`: the database
    /// `<dir>/accord.sqlite3` (WAL, foreign keys on, busy timeout,
    /// synchronous NORMAL) with the embedded schema applied, and
    /// `<dir>/artifacts/`. The database and its `-wal` / `-shm` files are
    /// mode 0600 on Unix. `clock` stamps every stored timestamp.
    pub fn open(dir: impl AsRef<Path>, clock: Arc<dyn Clock>) -> Result<Store> {
        let dir = dir.as_ref();
        Self::check_compatibility(dir)?;
        create_dir_private(dir).map_err(|e| StoreError::io("create dir", e))?;
        let abs = std::path::absolute(dir).map_err(|e| StoreError::io("resolve dir", e))?;
        let path = abs.join(DB_FILE);
        let artifacts = ArtifactStore::new(abs.join(ARTIFACTS_DIR))?;
        private_db_files(&path).map_err(|e| StoreError::io("create database file", e))?;
        let writer = open_conn(&path, false)?;
        migrate(&writer)?;
        private_db_files(&path).map_err(|e| StoreError::io("database file mode", e))?;
        let mut readers = Vec::with_capacity(READ_POOL_SIZE);
        for _ in 0..READ_POOL_SIZE {
            readers.push(open_conn(&path, true)?);
        }
        Ok(Store {
            inner: Arc::new(Inner {
                dir: abs,
                path,
                artifacts,
                clock,
                writer: Mutex::new(writer),
                readers: Pool {
                    conns: Mutex::new(readers),
                    available: Condvar::new(),
                },
            }),
        })
    }

    /// Checkpoints the WAL into the main database file and closes this
    /// handle. Connections close once the last clone is dropped.
    pub fn close(self) -> Result<()> {
        {
            let w = self.writer();
            checkpoint(&w)?;
        }
        drop(self);
        Ok(())
    }

    /// The (absolute) data directory.
    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    /// The absolute path of the SQLite file.
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// The content-addressed artifact store at `<dir>/artifacts`.
    pub fn artifacts(&self) -> &ArtifactStore {
        &self.inner.artifacts
    }

    /// The store's clock.
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.inner.clock
    }

    /// The clock's current time.
    pub fn now(&self) -> OffsetDateTime {
        self.inner.clock.now()
    }

    fn writer(&self) -> MutexGuard<'_, Connection> {
        self.inner
            .writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` in a `BEGIN IMMEDIATE` transaction on the writer connection.
    /// Commits if `f` returns `Ok` and rolls back if it returns `Err` or
    /// panics (the panic propagates after the rollback). Writes are
    /// serialized.
    pub fn write<T, E, F>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce(&mut WriteTx<'_>) -> Result<T, E>,
        E: From<StoreError>,
    {
        let conn = self.writer();
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| E::from(StoreError::from(e)))?;
        let mut guard = TxGuard {
            conn: &conn,
            armed: true,
        };
        let mut tx = WriteTx {
            tx: ReadTx {
                conn: &conn,
                inner: &self.inner,
            },
        };
        let v = f(&mut tx)?;
        guard.armed = false;
        if let Err(e) = conn.execute_batch("COMMIT") {
            if !conn.is_autocommit() {
                let _ = conn.execute_batch("ROLLBACK");
            }
            return Err(E::from(StoreError::from(e)));
        }
        Ok(v)
    }

    /// Runs `f` in a read transaction that sees one consistent snapshot of
    /// the database for its whole duration, unaffected by concurrent
    /// writers.
    pub fn read<T, E, F>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce(&ReadTx<'_>) -> Result<T, E>,
        E: From<StoreError>,
    {
        let pooled = self.inner.readers.get();
        let Some(conn) = pooled.conn.as_ref() else {
            return Err(E::from(StoreError::Corrupt(
                "read pool returned no connection".into(),
            )));
        };
        conn.execute_batch("BEGIN")
            .map_err(|e| E::from(StoreError::from(e)))?;
        let _guard = TxGuard { conn, armed: true };
        // Pin the snapshot now (a deferred transaction starts it at the
        // first read).
        conn.query_row("SELECT COUNT(*) FROM meta", [], |_| Ok(()))
            .map_err(|e| E::from(StoreError::from(e)))?;
        let tx = ReadTx {
            conn,
            inner: &self.inner,
        };
        f(&tx)
    }
}

fn checked_version(conn: &Connection) -> Result<Option<String>> {
    let has_meta: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')",
        [],
        |r| r.get(0),
    )?;
    let v: Option<String> = if !has_meta {
        None
    } else {
        let mut stmt = conn.prepare("SELECT value FROM meta WHERE key = 'schema_version'")?;
        let mut rows = stmt.query([])?;
        match rows.next()? {
            Some(r) => Some(r.get(0)?),
            None => None,
        }
    };
    if let Some(v) = &v {
        let n: i64 = v
            .parse()
            .map_err(|_| StoreError::Corrupt(format!("bad schema_version {v:?}")))?;
        if n > SCHEMA_VERSION {
            return Err(StoreError::Corrupt(format!(
                "database schema version {n} is newer than supported {SCHEMA_VERSION}"
            )));
        }
    }
    Ok(v)
}

fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let mut guard = TxGuard { conn, armed: true };
    let v = checked_version(conn)?;
    conn.execute_batch(SCHEMA_SQL)?;
    // Columns new in the Rust port, for databases created by the Go build.
    for (table, column, decl) in [
        ("jobs", "attempt_base", "INTEGER NOT NULL DEFAULT 0"),
        ("jobs", "abandoned", "INTEGER NOT NULL DEFAULT 0"),
        ("attempts", "token_hash", "TEXT NOT NULL DEFAULT ''"),
        ("assignments", "agent", "TEXT NOT NULL DEFAULT ''"),
    ] {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
            (table, column),
            |r| r.get(0),
        )?;
        if n == 0 {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))?;
        }
    }
    conn.execute_batch("CREATE INDEX IF NOT EXISTS attempts_token_hash ON attempts(token_hash);")?;
    // `assignments.token_hash` (Go schema) is unused: bearer tokens are
    // attempt-scoped. Dropped so inserts that omit it work on old databases.
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('assignments') WHERE name = 'token_hash'",
        [],
        |r| r.get(0),
    )?;
    if n > 0 {
        conn.execute_batch("ALTER TABLE assignments DROP COLUMN token_hash")?;
    }
    if v.as_deref() != Some(&SCHEMA_VERSION.to_string()) {
        conn.execute(
            "INSERT INTO meta(key, value) VALUES('schema_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [SCHEMA_VERSION.to_string()],
        )?;
    }
    guard.armed = false;
    conn.execute_batch("COMMIT")?;
    Ok(())
}

/// A read transaction (from [`Store::read`], or the read half of a
/// [`WriteTx`]). It must not outlive the callback, and is not `Sync`.
pub struct ReadTx<'a> {
    conn: &'a Connection,
    inner: &'a Inner,
}

/// A write transaction from [`Store::write`]: every [`ReadTx`] query (via
/// `Deref`) plus the mutations.
pub struct WriteTx<'a> {
    tx: ReadTx<'a>,
}

impl<'a> Deref for WriteTx<'a> {
    type Target = ReadTx<'a>;
    fn deref(&self) -> &ReadTx<'a> {
        &self.tx
    }
}

impl ReadTx<'_> {
    /// The store clock's current time.
    pub fn now(&self) -> OffsetDateTime {
        self.inner.clock.now()
    }

    /// The store's artifact store.
    pub fn artifacts(&self) -> &ArtifactStore {
        &self.inner.artifacts
    }

    /// `meta[key]`, or `None`.
    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        self.query_one("SELECT value FROM meta WHERE key = ?1", [key], |r| {
            Ok(r.get(0)?)
        })
    }

    pub(crate) fn exec<P: Params>(&self, sql: &str, params: P) -> Result<usize> {
        Ok(self.conn.prepare_cached(sql)?.execute(params)?)
    }

    pub(crate) fn query_one<T, P: Params>(
        &self,
        sql: &str,
        params: P,
        f: impl FnOnce(&Row<'_>) -> Result<T>,
    ) -> Result<Option<T>> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params)?;
        match rows.next()? {
            Some(r) => Ok(Some(f(r)?)),
            None => Ok(None),
        }
    }

    pub(crate) fn query_all<T, P: Params>(
        &self,
        sql: &str,
        params: P,
        mut f: impl FnMut(&Row<'_>) -> Result<T>,
    ) -> Result<Vec<T>> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params)?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            out.push(f(r)?);
        }
        Ok(out)
    }
}

impl WriteTx<'_> {
    /// Clear one metadata key atomically with its consuming transaction.
    pub fn remove_meta(&mut self, key: &str) -> Result<()> {
        self.exec("DELETE FROM meta WHERE key=?1", [key])?;
        Ok(())
    }

    /// Sets `meta[key] = value`.
    pub fn set_meta(&mut self, key: &str, value: &str) -> Result<()> {
        self.exec(
            "INSERT INTO meta(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }
}

// ---------------------------------------------------------------- time

/// Formats a stored timestamp (fixed-width nanoseconds, UTC).
pub(crate) fn fmt_time(t: OffsetDateTime) -> String {
    format_fixed(t)
}

/// Formats an optional timestamp; `None` (and Go's zero time) is `""`.
pub(crate) fn fmt_time_opt(t: Option<OffsetDateTime>) -> String {
    match t {
        Some(t) if t != GO_ZERO => format_fixed(t),
        _ => String::new(),
    }
}

/// Parses a stored timestamp; `""` is Go's zero time.
pub(crate) fn parse_time(s: &str) -> Result<OffsetDateTime> {
    if s.is_empty() {
        return Ok(GO_ZERO);
    }
    parse_rfc3339(s).map_err(|_| StoreError::Corrupt(format!("bad timestamp {s:?}")))
}

/// Parses an optional stored timestamp; `""` and Go's zero time are `None`.
pub(crate) fn parse_time_opt(s: &str) -> Result<Option<OffsetDateTime>> {
    let t = parse_time(s)?;
    Ok((t != GO_ZERO).then_some(t))
}

/// Reads column `idx` as a stored timestamp.
pub(crate) fn col_time(r: &Row<'_>, idx: usize) -> Result<OffsetDateTime> {
    let s: String = r.get(idx)?;
    parse_time(&s)
}

/// Parses a stored enum column.
pub(crate) fn col_enum<T>(r: &Row<'_>, idx: usize) -> Result<T>
where
    T: std::str::FromStr<Err = accord_core::ParseEnumError>,
{
    let s: String = r.get(idx)?;
    s.parse()
        .map_err(|e: accord_core::ParseEnumError| StoreError::Corrupt(e.to_string()))
}

/// Parses a stored JSON column.
pub(crate) fn parse_json(s: &str, what: &str) -> Result<serde_json::Value> {
    serde_json::from_str(s).map_err(|e| StoreError::Corrupt(format!("{what}: bad JSON: {e}")))
}

/// Serialises a JSON value for storage.
pub(crate) fn to_json<T: serde::Serialize + ?Sized>(v: &T) -> Result<String> {
    serde_json::to_string(v).map_err(|e| StoreError::Invalid(format!("encode JSON: {e}")))
}
