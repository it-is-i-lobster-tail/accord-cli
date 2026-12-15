//! Shared process handling for every adapter.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::ProviderError;

/// Bytes of stdout kept in memory.
pub(crate) const MAX_STDOUT_CAPTURE: usize = 64 << 20;
/// Bytes of stderr tail kept in memory.
pub(crate) const MAX_STDERR_TAIL: usize = 64 << 10;
/// Bytes of stderr tail put in [`ProviderError::Exit`].
pub(crate) const EXIT_ERR_STDERR: usize = 8 << 10;
/// Longest stdout line handed to a line callback.
pub(crate) const MAX_LINE_LEN: usize = 16 << 20;
/// Time a process group gets between SIGTERM and SIGKILL, and how long we
/// wait for stray holders of the output pipes after the leader exited.
pub(crate) const KILL_GRACE: Duration = Duration::from_secs(5);

/// Variables copied from the service's environment.
const PASS_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "TMPDIR",
    "TERM",
    "SHELL",
    "TZ",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    // Reaching the model APIs from behind a proxy / custom CA.
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
];

// Preserve ordinary login/session lookup for the selected adapter. Other
// configuration, including custom auth for third-party model endpoints,
// belongs in the operator's explicit provider environment.
const CODEX_ENV: &[&str] = &[
    "CODEX_HOME",
    "CODEX_API_KEY",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_ORGANIZATION",
    "OPENAI_PROJECT",
];
const CLAUDE_ENV: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
];

/// The scrubbed environment: allowlisted `base` variables, then `layers`
/// (later wins). Values are never logged.
pub(crate) fn build_env<I>(
    kind: &str,
    base: I,
    layers: &[&BTreeMap<String, String>],
) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let adapter = match kind {
        "codex" => CODEX_ENV,
        "claude" => CLAUDE_ENV,
        _ => &[],
    };
    let mut m: BTreeMap<_, _> = base
        .into_iter()
        .filter(|(key, _)| {
            key.starts_with("LC_")
                || PASS_ENV.contains(&key.as_str())
                || adapter.contains(&key.as_str())
        })
        .collect();
    for l in layers {
        for (k, v) in l.iter() {
            m.insert(k.clone(), v.clone());
        }
    }
    // Model traffic can use a configured proxy. The worker's MCP client
    // must reach the local daemon directly, including after session resume.
    if [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "http_proxy",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|k| m.contains_key(*k))
    {
        let mut bypass = Vec::new();
        for entry in ["NO_PROXY", "no_proxy"]
            .iter()
            .filter_map(|k| m.get(*k))
            .flat_map(|v| v.split(','))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .chain(["127.0.0.1", "localhost", "::1"])
        {
            if !bypass.contains(&entry) {
                bypass.push(entry);
            }
        }
        let bypass = bypass.join(",");
        m.insert("NO_PROXY".to_owned(), bypass.clone());
        m.insert("no_proxy".to_owned(), bypass);
    }
    m
}

/// The service's own environment (non-UTF-8 entries skipped).
pub(crate) fn service_env() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
}

pub(crate) type LineFn = Box<dyn FnMut(&[u8]) + Send>;

pub(crate) struct ProcSpec {
    pub binary: String,
    pub args: Vec<String>,
    pub dir: PathBuf,
    pub env: BTreeMap<String, String>,
    pub stdin: Vec<u8>,
    pub owner: Option<PathBuf>,
    pub discard_output: bool,
    /// Empty: no log.
    pub log_path: PathBuf,
    /// Zero: none.
    pub timeout: Duration,
    /// Redacted from the log file (and by adapters from returned text).
    pub secrets: Vec<String>,
    /// Receives each stdout line (without the newline) as it arrives; lines
    /// longer than [`MAX_LINE_LEN`] are dropped.
    pub on_line: Option<LineFn>,
    pub kill_grace: Duration,
}

impl ProcSpec {
    pub fn new(binary: &str, args: Vec<String>, dir: &Path, env: BTreeMap<String, String>) -> Self {
        ProcSpec {
            binary: binary.to_string(),
            args,
            dir: dir.to_path_buf(),
            env,
            stdin: Vec::new(),
            owner: None,
            discard_output: false,
            log_path: PathBuf::new(),
            timeout: Duration::ZERO,
            secrets: Vec::new(),
            on_line: None,
            kill_grace: KILL_GRACE,
        }
    }
}

/// How the process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcEnd {
    Exited,
    TimedOut,
    Cancelled,
}

#[derive(Debug, Default)]
pub(crate) struct ProcResult {
    /// First [`MAX_STDOUT_CAPTURE`] bytes.
    pub stdout: Vec<u8>,
    /// stdout exceeded the capture bound.
    pub truncated: bool,
    /// Tail.
    pub stderr: String,
    pub exit_code: i32,
    pub duration: Duration,
}

impl ProcResult {
    pub fn stderr_tail(&self) -> String {
        let s = self.stderr.as_str();
        let mut start = s.len().saturating_sub(EXIT_ERR_STDERR);
        while !s.is_char_boundary(start) {
            start += 1;
        }
        s[start..].trim().to_string()
    }
}

/// Resolves the binary like `exec.LookPath`, searching the child's PATH.
fn resolve_binary(bin: &str, env: &BTreeMap<String, String>) -> Result<PathBuf, ProviderError> {
    let missing = |reason: String| ProviderError::BinaryMissing {
        binary: bin.to_string(),
        reason,
    };
    let executable = |p: &Path| {
        std::fs::metadata(p)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if bin.is_empty() {
        return Err(missing("empty binary".into()));
    }
    if bin.contains('/') {
        let p = PathBuf::from(bin);
        return if executable(&p) {
            Ok(p)
        } else {
            Err(missing("no such executable file".into()))
        };
    }
    let path = env.get("PATH").map(String::as_str).unwrap_or("");
    for dir in path.split(':').filter(|d| !d.is_empty()) {
        let p = Path::new(dir).join(bin);
        if executable(&p) {
            return Ok(p);
        }
    }
    Err(missing("executable file not found in PATH".into()))
}

fn open_log(path: &Path) -> Result<File, ProviderError> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(ProviderError::io("log dir"))?;
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .map_err(ProviderError::io("open log"))?;
    // An existing file keeps its mode on open: tighten it.
    f.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(ProviderError::io("chmod log"))?;
    Ok(f)
}

/// What a worker owner file (`logs/<attempt>.pgid`) says about the process
/// group it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerGroup {
    /// There is no owner file, the worker behind it was never released, or
    /// the group it names is gone.
    Absent,
    /// The group exists and its leader is the very process this service
    /// started: same process ID, same start. It may be signalled.
    Verified,
    /// A group with that ID may exist, but nothing proves it is the worker's
    /// (a file from an older version, an unreadable file, a leader that
    /// exited before its children). It must never be signalled.
    Unverified,
}

/// Records `pgid` and the identity of its leader in the owner file `path`.
///
/// The file is replaced atomically, so a reader sees the previous content or
/// the complete new record, never an empty or partial one. Without an
/// identity (no `/proc`, no `ps`) only the group ID is written, which later
/// reads as [`WorkerGroup::Unverified`].
pub fn record_worker_group(path: &Path, pgid: u32) -> std::io::Result<()> {
    let record = match i32::try_from(pgid).ok().and_then(leader_identity) {
        Some(identity) => format!("{pgid} {identity}\n"),
        None => format!("{pgid}\n"),
    };
    let tmp = path.with_extension("pgid.tmp");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(record.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Inspects the owner file at `path`. Unknown ownership is treated
/// conservatively: only [`WorkerGroup::Absent`] frees the worker's slot.
pub fn worker_group(path: &Path) -> WorkerGroup {
    inspect_worker_group(path).0
}

/// Signals the group named by `path` (SIGTERM, or SIGKILL with `force`) if,
/// and only if, it is [`WorkerGroup::Verified`] right now. Returns what was
/// observed. A process ID cannot be reused while its process group still has
/// members, so a verified leader means the group is the worker's own.
pub fn stop_worker_group(path: &Path, force: bool) -> WorkerGroup {
    let (group, pgid) = inspect_worker_group(path);
    if let (WorkerGroup::Verified, Some(pg)) = (group, pgid) {
        let signal = if force {
            Signal::SIGKILL
        } else {
            Signal::SIGTERM
        };
        let _ = killpg(pg, signal);
    }
    group
}

fn inspect_worker_group(path: &Path) -> (WorkerGroup, Option<Pid>) {
    let content = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (WorkerGroup::Absent, None),
        Err(_) => return (WorkerGroup::Unverified, None),
    };
    let content = content.trim();
    if content.is_empty() {
        // Written before records were atomic: the service stopped between
        // creating the file and filling it. The child is only released
        // after the record is durable, so it never ran the worker.
        return (WorkerGroup::Absent, None);
    }
    let (id, recorded) = match content.split_once(char::is_whitespace) {
        Some((id, rest)) => (id, rest.trim()),
        None => (content, ""),
    };
    let Some(pid) = id.parse::<i32>().ok().filter(|pid| *pid > 1) else {
        return (WorkerGroup::Unverified, None);
    };
    let pg = Pid::from_raw(pid);
    if matches!(killpg(pg, None), Err(nix::errno::Errno::ESRCH)) {
        return (WorkerGroup::Absent, None);
    }
    if recorded.is_empty() {
        return (WorkerGroup::Unverified, None);
    }
    match identity_like(pid, recorded) {
        Some(current) if current == recorded => (WorkerGroup::Verified, Some(pg)),
        // Another process now has the leader's ID. That ID could not have
        // been handed out again while the worker's group had members, so
        // the group that answers today is somebody else's.
        Some(_) => (WorkerGroup::Absent, None),
        None => (WorkerGroup::Unverified, None),
    }
}

/// The identity of the process `pid` as a group leader, or `None` when it is
/// not running, does not lead its own group, or cannot be inspected.
fn leader_identity(pid: i32) -> Option<String> {
    proc_identity(pid).or_else(|| ps_identity(pid))
}

/// [`leader_identity`] by the method that produced `recorded`, so a record
/// is only ever compared with an identity taken the same way.
fn identity_like(pid: i32, recorded: &str) -> Option<String> {
    if recorded.starts_with(PROC_IDENTITY) {
        proc_identity(pid)
    } else if recorded.starts_with(PS_IDENTITY) {
        ps_identity(pid)
    } else {
        None
    }
}

const PROC_IDENTITY: &str = "proc:";
const PS_IDENTITY: &str = "ps:";

/// Linux: the boot ID and the leader's start time in clock ticks since
/// boot. Neither changes while the process lives, and `exec` keeps both.
fn proc_identity(pid: i32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `pid (comm) state ppid pgrp ... starttime ...`; the command name may
    // itself contain spaces and parentheses, so split after the last `)`.
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_ascii_whitespace().collect();
    let pgrp: i32 = fields.get(2)?.parse().ok()?;
    let start: u64 = fields.get(19)?.parse().ok()?;
    if pgrp != pid {
        return None;
    }
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let boot = boot.trim();
    (!boot.is_empty()).then(|| format!("{PROC_IDENTITY}{boot}:{start}"))
}

/// Elsewhere (macOS): the leader's start time as `ps` prints it, in a fixed
/// locale and time zone so the text does not depend on who asks.
fn ps_identity(pid: i32) -> Option<String> {
    let out = std::process::Command::new("/bin/ps")
        // One `-o` per column: a header text after `=` runs to the end of
        // its argument.
        .args(["-o", "pgid=", "-o", "lstart=", "-p", &pid.to_string()])
        .env_clear()
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let mut words = text.split_ascii_whitespace();
    let pgrp: i32 = words.next()?.parse().ok()?;
    let started: Vec<&str> = words.collect();
    if pgrp != pid || started.is_empty() {
        return None;
    }
    Some(format!("{PS_IDENTITY}{}", started.join(" ")))
}

/// Setup uses the worker deadline and process group handling. No command
/// text or output is relayed to a model or retained in the attempt log.
pub async fn run_setup(
    dir: &Path,
    owner: &Path,
    commands: &[String],
    env: &BTreeMap<String, String>,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let start = Instant::now();
    for (index, line) in commands.iter().enumerate() {
        let mut clean: BTreeMap<_, _> = service_env()
            .filter(|(k, _)| matches!(k.as_str(), "PATH" | "HOME" | "TMPDIR" | "LANG" | "USER"))
            .collect();
        clean.extend(env.clone());
        let mut spec = ProcSpec::new("/bin/sh", vec!["-c".into(), line.clone()], dir, clean);
        spec.owner = Some(owner.to_owned());
        spec.discard_output = true;
        spec.timeout = timeout.saturating_sub(start.elapsed());
        if spec.timeout.is_zero() {
            return Err("setup timed out".into());
        }
        let (out, end) = run_process(spec, cancel)
            .await
            .map_err(|_| format!("setup step {} failed to run", index + 1))?;
        if end != ProcEnd::Exited || out.exit_code != 0 {
            return Err(format!(
                "setup step {} failed ({end:?}, exit {})",
                index + 1,
                out.exit_code
            ));
        }
    }
    Ok(())
}

/// Kills the whole process group if the run future is dropped early.
struct GroupGuard(Option<Pid>);

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(pg) = self.0 {
            let _ = killpg(pg, Signal::SIGKILL);
        }
    }
}

/// Runs `spec` in its own process group. A non-zero exit is NOT an error
/// here (`exit_code` carries it); errors are only for runs that could not be
/// started (binary missing, log/IO) or a cancellation before start.
pub(crate) async fn run_process(
    mut spec: ProcSpec,
    cancel: &CancellationToken,
) -> Result<(ProcResult, ProcEnd), ProviderError> {
    if cancel.is_cancelled() {
        return Err(ProviderError::Cancelled { partial: None });
    }
    let bin = resolve_binary(&spec.binary, &spec.env)?;
    let log = match spec.log_path.as_os_str().is_empty() {
        true => None,
        false => Some(Arc::new(Mutex::new(open_log(&spec.log_path)?))),
    };
    let secrets: Vec<Vec<u8>> = spec
        .secrets
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| s.as_bytes().to_vec())
        .collect();

    // Keep the child behind a one-byte handshake until its process group
    // has been recorded. If the daemon dies before release, read sees EOF.
    let owner = spec.owner.clone().or_else(|| {
        (!spec.log_path.as_os_str().is_empty()).then(|| spec.log_path.with_extension("pgid"))
    });
    let mut cmd = if owner.is_some() {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", r#"read -r ready && exec "$@""#, "accord-worker"])
            .arg(&bin);
        command
    } else {
        Command::new(&bin)
    };
    cmd.args(&spec.args)
        .current_dir(&spec.dir)
        .env_clear()
        .envs(&spec.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);

    let start = Instant::now();
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
            ProviderError::BinaryMissing {
                binary: bin.display().to_string(),
                reason: e.to_string(),
            }
        }
        _ => ProviderError::Io {
            context: format!("start {}", bin.display()),
            source: e,
        },
    })?;
    let pgid = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .map(Pid::from_raw);
    let _guard = GroupGuard(pgid);

    if let Some(path) = owner.as_ref() {
        let id =
            pgid.ok_or_else(|| ProviderError::Config("missing worker process group".into()))?;
        let id = u32::try_from(id.as_raw())
            .map_err(|_| ProviderError::Config("missing worker process group".into()))?;
        record_worker_group(path, id).map_err(ProviderError::io("persist worker owner"))?;
        child
            .stdin
            .as_mut()
            .expect("piped stdin")
            .write_all(b"1\n")
            .await
            .map_err(ProviderError::io("start worker"))?;
    }
    let stdin_task = child.stdin.take().map(|mut w| {
        let data = std::mem::take(&mut spec.stdin);
        tokio::spawn(async move {
            // The child may exit without reading stdin (EPIPE): harmless.
            let _ = w.write_all(&data).await;
            let _ = w.shutdown().await;
        })
    });
    let out_sink = Arc::new(Mutex::new(Sink {
        log: RedactingWriter::new(log.clone(), secrets.clone()),
        head: (!spec.discard_output).then(|| BoundedBuffer::new(MAX_STDOUT_CAPTURE)),
        tail: None,
        lines: spec
            .on_line
            .take()
            .map(|f| LineWriter::new(f, MAX_LINE_LEN)),
    }));
    let err_sink = Arc::new(Mutex::new(Sink {
        log: RedactingWriter::new(log, secrets),
        head: None,
        tail: (!spec.discard_output).then(|| TailBuffer::new(MAX_STDERR_TAIL)),
        lines: None,
    }));
    let out_task = child
        .stdout
        .take()
        .map(|r| tokio::spawn(pump(r, out_sink.clone())));
    let err_task = child
        .stderr
        .take()
        .map(|r| tokio::spawn(pump(r, err_sink.clone())));

    enum Ev {
        Exit(std::io::Result<ExitStatus>),
        Cancel,
        Timeout,
    }
    let timeout = spec.timeout;
    let deadline = async move {
        if timeout.is_zero() {
            std::future::pending::<()>().await
        } else {
            tokio::time::sleep(timeout).await
        }
    };
    let ev = tokio::select! {
        biased;
        st = child.wait() => Ev::Exit(st),
        _ = cancel.cancelled() => Ev::Cancel,
        _ = deadline => Ev::Timeout,
    };
    let (status, end) = match ev {
        Ev::Exit(st) => (st, ProcEnd::Exited),
        Ev::Cancel => (
            terminate(&mut child, pgid, spec.kill_grace).await,
            ProcEnd::Cancelled,
        ),
        Ev::Timeout => (
            terminate(&mut child, pgid, spec.kill_grace).await,
            ProcEnd::TimedOut,
        ),
    };
    // Kill anything left in the group (backgrounded children of the worker).
    if let Some(pg) = pgid {
        let _ = killpg(pg, Signal::SIGKILL);
    }
    // Wait (bounded) for the output pipes to drain; a process that escaped
    // the group could hold them open forever.
    for task in [out_task, err_task].into_iter().flatten() {
        let abort = task.abort_handle();
        if tokio::time::timeout(spec.kill_grace, task).await.is_err() {
            abort.abort();
        }
    }
    if let Some(t) = stdin_task {
        t.abort();
    }
    let status = status.map_err(ProviderError::io("wait"))?;
    if let Some(path) = owner {
        let _ = std::fs::remove_file(path);
    }

    let mut res = ProcResult {
        exit_code: status.code().unwrap_or(-1),
        duration: start.elapsed(),
        ..ProcResult::default()
    };
    {
        let mut s = out_sink.lock().unwrap_or_else(|e| e.into_inner());
        s.finish();
        if let Some(h) = s.head.take() {
            res.truncated = h.truncated;
            res.stdout = h.buf;
        }
    }
    {
        let mut s = err_sink.lock().unwrap_or_else(|e| e.into_inner());
        s.finish();
        if let Some(t) = s.tail.take() {
            res.stderr = String::from_utf8_lossy(&t.buf).into_owned();
        }
    }
    Ok((res, end))
}

/// SIGTERM to the group, then SIGKILL after `grace`; waits for the leader.
async fn terminate(
    child: &mut tokio::process::Child,
    pgid: Option<Pid>,
    grace: Duration,
) -> std::io::Result<ExitStatus> {
    if let Some(pg) = pgid {
        let _ = killpg(pg, Signal::SIGTERM);
    }
    match tokio::time::timeout(grace, child.wait()).await {
        Ok(st) => st,
        Err(_) => {
            if let Some(pg) = pgid {
                let _ = killpg(pg, Signal::SIGKILL);
            }
            let _ = child.start_kill();
            child.wait().await
        }
    }
}

struct Sink {
    log: RedactingWriter,
    head: Option<BoundedBuffer>,
    tail: Option<TailBuffer>,
    lines: Option<LineWriter>,
}

impl Sink {
    fn write(&mut self, p: &[u8]) {
        self.log.write(p);
        if let Some(h) = &mut self.head {
            h.write(p);
        }
        if let Some(t) = &mut self.tail {
            t.write(p);
        }
        if let Some(l) = &mut self.lines {
            l.write(p);
        }
    }

    fn finish(&mut self) {
        self.log.finish();
        if let Some(l) = &mut self.lines {
            l.flush();
        }
    }
}

async fn pump<R: AsyncRead + Unpin>(mut r: R, sink: Arc<Mutex<Sink>>) {
    let mut buf = vec![0u8; 64 << 10];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => sink
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .write(&buf[..n]),
        }
    }
}

/// Replaces every occurrence of `needle` in `hay` with `repl`.
fn replace_bytes(hay: &[u8], needle: &[u8], repl: &[u8]) -> Vec<u8> {
    if needle.is_empty() || hay.len() < needle.len() {
        return hay.to_vec();
    }
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if hay[i..].starts_with(needle) {
            out.extend_from_slice(repl);
            i += needle.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

/// Writes a stream to the (shared) log file with secrets redacted, holding
/// back just enough bytes that a secret split across reads is still caught.
struct RedactingWriter {
    log: Option<Arc<Mutex<File>>>,
    secrets: Vec<Vec<u8>>,
    keep: usize,
    pending: Vec<u8>,
}

impl RedactingWriter {
    fn new(log: Option<Arc<Mutex<File>>>, secrets: Vec<Vec<u8>>) -> Self {
        let keep = secrets
            .iter()
            .map(|s| s.len().saturating_sub(1))
            .max()
            .unwrap_or(0);
        RedactingWriter {
            log,
            secrets,
            keep,
            pending: Vec::new(),
        }
    }

    fn redact_pending(&mut self) {
        for s in &self.secrets {
            self.pending = replace_bytes(&self.pending, s, b"[REDACTED]");
        }
    }

    fn emit(&mut self, upto: usize) {
        if upto == 0 {
            return;
        }
        let rest = self.pending.split_off(upto);
        if let Some(f) = &self.log {
            // Log write failures must not kill the run.
            let _ = f
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .write_all(&self.pending);
        }
        self.pending = rest;
    }

    fn write(&mut self, p: &[u8]) {
        if self.log.is_none() {
            return;
        }
        self.pending.extend_from_slice(p);
        self.redact_pending();
        let upto = self.pending.len().saturating_sub(self.keep);
        self.emit(upto);
    }

    fn finish(&mut self) {
        self.redact_pending();
        let n = self.pending.len();
        self.emit(n);
    }
}

/// Keeps the first `max` bytes.
pub(crate) struct BoundedBuffer {
    pub buf: Vec<u8>,
    max: usize,
    pub truncated: bool,
}

impl BoundedBuffer {
    pub fn new(max: usize) -> Self {
        BoundedBuffer {
            buf: Vec::new(),
            max,
            truncated: false,
        }
    }

    pub fn write(&mut self, p: &[u8]) {
        let room = self.max.saturating_sub(self.buf.len());
        if room < p.len() {
            self.truncated = true;
            self.buf.extend_from_slice(&p[..room]);
        } else {
            self.buf.extend_from_slice(p);
        }
    }
}

/// Keeps the last `max` bytes.
pub(crate) struct TailBuffer {
    pub buf: Vec<u8>,
    max: usize,
}

impl TailBuffer {
    pub fn new(max: usize) -> Self {
        TailBuffer {
            buf: Vec::new(),
            max,
        }
    }

    pub fn write(&mut self, p: &[u8]) {
        if p.len() >= self.max {
            self.buf.clear();
            self.buf.extend_from_slice(&p[p.len() - self.max..]);
            return;
        }
        self.buf.extend_from_slice(p);
        let over = self.buf.len().saturating_sub(self.max);
        if over > 0 {
            self.buf.drain(..over);
        }
    }
}

/// Splits a stream into lines; overlong lines are dropped.
pub(crate) struct LineWriter {
    f: LineFn,
    max: usize,
    partial: Vec<u8>,
    skipping: bool,
}

impl LineWriter {
    pub fn new(f: LineFn, max: usize) -> Self {
        LineWriter {
            f,
            max,
            partial: Vec::new(),
            skipping: false,
        }
    }

    pub fn write(&mut self, mut p: &[u8]) {
        while !p.is_empty() {
            let Some(i) = p.iter().position(|&b| b == b'\n') else {
                if !self.skipping {
                    self.partial.extend_from_slice(p);
                    if self.partial.len() > self.max {
                        self.partial.clear();
                        self.skipping = true;
                    }
                }
                break;
            };
            if !self.skipping {
                self.partial.extend_from_slice(&p[..i]);
                if self.partial.len() <= self.max {
                    let line = self.partial.strip_suffix(b"\r").unwrap_or(&self.partial);
                    (self.f)(line);
                }
            }
            self.partial.clear();
            self.skipping = false;
            p = &p[i + 1..];
        }
    }

    /// Delivers a final unterminated line.
    pub fn flush(&mut self) {
        if !self.skipping && !self.partial.is_empty() {
            (self.f)(&self.partial);
        }
        self.partial.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn setup_is_bounded_and_reports_no_commands_or_output() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("owner");
        for cancel_early in [false, true] {
            let cancel = CancellationToken::new();
            let signal = cancel.clone();
            let trigger = tokio::spawn(async move {
                if cancel_early {
                    tokio::time::sleep(Duration::from_millis(70)).await;
                    signal.cancel();
                }
            });
            let deadline = Duration::from_millis(if cancel_early { 5_000 } else { 130 });
            let message = run_setup(
                tmp.path(),
                &marker,
                &["echo private-data >&2; sleep 20".to_owned()],
                &BTreeMap::new(),
                deadline,
                &cancel,
            )
            .await
            .unwrap_err();
            trigger.await.unwrap();
            assert!(!message.contains("private-data"));
            assert!(
                message.contains(if cancel_early {
                    "Cancelled"
                } else {
                    "TimedOut"
                }),
                "{message}"
            );
            assert!(!marker.exists());
        }
    }

    fn sleeper() -> std::process::Child {
        use std::os::unix::process::CommandExt;
        std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap()
    }

    #[test]
    fn owner_record_verifies_only_the_process_it_was_written_for() {
        use std::os::unix::process::ExitStatusExt;
        let tmp = tempfile::tempdir().unwrap();
        let owner = tmp.path().join("attempt.pgid");
        assert_eq!(worker_group(&owner), WorkerGroup::Absent);

        let mut child = sleeper();
        let id = child.id();
        record_worker_group(&owner, id).unwrap();
        assert!(!owner.with_extension("pgid.tmp").exists());
        let record = std::fs::read_to_string(&owner).unwrap();
        let identity = record
            .trim()
            .strip_prefix(&format!("{id} "))
            .expect("the record names the group and its leader's identity")
            .to_owned();
        assert_eq!(worker_group(&owner), WorkerGroup::Verified);

        // A record without an identity (older versions) holds the slot but
        // is never signalled.
        std::fs::write(&owner, id.to_string()).unwrap();
        assert_eq!(stop_worker_group(&owner, true), WorkerGroup::Unverified);
        // The same process ID with another start is a recycled ID: the
        // worker is gone and the process that has its ID now is left alone.
        let recycled = match identity.rsplit_once(':') {
            Some((head, _)) if identity.starts_with(PROC_IDENTITY) => format!("{head}:1"),
            _ => format!("{PS_IDENTITY}Thu Jan 1 00:00:00 1970"),
        };
        std::fs::write(&owner, format!("{id} {recycled}\n")).unwrap();
        assert_eq!(stop_worker_group(&owner, true), WorkerGroup::Absent);
        // An identity of an unknown kind, an unparseable record and a
        // reserved ID prove nothing either way.
        for unknown in [
            format!("{id} other:1"),
            "garbage".to_owned(),
            "1".to_owned(),
        ] {
            std::fs::write(&owner, unknown).unwrap();
            assert_eq!(stop_worker_group(&owner, true), WorkerGroup::Unverified);
        }
        // An empty record is from a start that never released its child.
        std::fs::write(&owner, "").unwrap();
        assert_eq!(stop_worker_group(&owner, true), WorkerGroup::Absent);
        assert!(child.try_wait().unwrap().is_none(), "nothing was signalled");

        // Both ways of taking an identity agree with themselves.
        if let Some(ps) = ps_identity(i32::try_from(id).unwrap()) {
            std::fs::write(&owner, format!("{id} {ps}\n")).unwrap();
            assert_eq!(worker_group(&owner), WorkerGroup::Verified);
            std::fs::write(
                &owner,
                format!("{id} {PS_IDENTITY}Thu Jan 1 00:00:00 1970\n"),
            )
            .unwrap();
            assert_eq!(worker_group(&owner), WorkerGroup::Absent);
        }

        // Only the verified record lets the group be stopped.
        record_worker_group(&owner, id).unwrap();
        assert_eq!(stop_worker_group(&owner, false), WorkerGroup::Verified);
        let status = child.wait().unwrap();
        assert_eq!(status.signal(), Some(Signal::SIGTERM as i32));
        assert_eq!(worker_group(&owner), WorkerGroup::Absent);
    }

    #[tokio::test]
    async fn released_child_is_recorded_with_a_verifiable_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let owner = tmp.path().join("attempt.pgid");
        let cancel = CancellationToken::new();
        let run = {
            let (dir, owner, cancel) = (tmp.path().to_owned(), owner.clone(), cancel.clone());
            tokio::spawn(async move {
                run_setup(
                    &dir,
                    &owner,
                    &["sleep 20".to_owned()],
                    &BTreeMap::new(),
                    Duration::from_secs(20),
                    &cancel,
                )
                .await
            })
        };
        let seen = tokio::time::timeout(Duration::from_secs(5), async {
            while worker_group(&owner) != WorkerGroup::Verified {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        cancel.cancel();
        assert!(run.await.unwrap().is_err());
        assert!(seen.is_ok(), "the running child was never verified");
        assert_eq!(worker_group(&owner), WorkerGroup::Absent);
    }

    #[test]
    fn buffers() {
        let mut b = BoundedBuffer::new(5);
        b.write(b"abc");
        b.write(b"defg");
        assert_eq!(b.buf, b"abcde");
        assert!(b.truncated);

        let mut t = TailBuffer::new(4);
        t.write(b"abc");
        t.write(b"def");
        assert_eq!(t.buf, b"cdef");
        t.write(b"0123456789");
        assert_eq!(t.buf, b"6789");

        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let l2 = lines.clone();
        let mut lw = LineWriter::new(
            Box::new(move |b| {
                l2.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(b).into_owned())
            }),
            8,
        );
        lw.write(b"ab\ncd");
        lw.write(b"e\r\nthis-line-is-too-long");
        lw.write(b"-still\nok\nlast");
        lw.flush();
        assert_eq!(lines.lock().unwrap().join("|"), "ab|cde|ok|last");
    }

    #[test]
    fn build_env_scrubs() {
        let base = [
            "PATH=/bin",
            "SECRET=x",
            "CLAUDE_CODE_ENTRYPOINT=cli",
            "CLAUDECODE=1",
            "CLAUDE_CONFIG_DIR=/c",
            "LC_ALL=C",
            "CODEX_HOME=/h",
            "CODEX_REMOTE_ENDPOINT=unused",
            "CLAUDE_CODE_PLUGIN_SEED_DIR=unused",
            "ANTHROPIC_API_KEY=k",
            "OPENAI_API_KEY=o",
            "HTTPS_PROXY=http://p",
            "NO_PROXY=local.lan, localhost",
            "no_proxy=local.lan,other.lan",
            "NODE_EXTRA_CA_CERTS=/ca",
            "ACCORD_MCP_TOKEN=leak",
        ]
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap();
            (k.to_string(), v.to_string())
        });
        let l1 = BTreeMap::from([("A".to_string(), "1".to_string())]);
        let l2 = BTreeMap::from([
            ("A".to_string(), "2".to_string()),
            ("PATH".to_string(), "/usr/bin".to_string()),
        ]);
        for (kind, allowed) in [
            ("codex", &["CODEX_HOME", "OPENAI_API_KEY"][..]),
            ("claude", &["CLAUDE_CONFIG_DIR", "ANTHROPIC_API_KEY"][..]),
            ("script", &[][..]),
        ] {
            let env = build_env(kind, base.clone(), &[&l1, &l2]);
            assert_eq!(env["A"], "2");
            assert_eq!(env["PATH"], "/usr/bin");
            assert_eq!(env["LC_ALL"], "C");
            assert_eq!(env["HTTPS_PROXY"], "http://p");
            assert_eq!(env["NODE_EXTRA_CA_CERTS"], "/ca");
            assert_eq!(
                env["NO_PROXY"],
                "local.lan,localhost,other.lan,127.0.0.1,::1"
            );
            assert_eq!(env["NO_PROXY"], env["no_proxy"]);
            assert_eq!(env.len(), 7 + allowed.len());
            for key in allowed {
                assert!(env.contains_key(*key));
            }
        }
    }

    #[test]
    fn redacting_writer_catches_split_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let f = Arc::new(Mutex::new(File::create(&path).unwrap()));
        let mut w = RedactingWriter::new(Some(f), vec![b"SECRET-TOKEN".to_vec(), b"xy".to_vec()]);
        for chunk in [
            &b"aa SEC"[..],
            b"RET-",
            b"TOKEN bb S",
            b"ECRET-TOKE",
            b"N",
            b" x",
            b"y end SECRET-TO",
        ] {
            w.write(chunk);
        }
        w.finish();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "aa [REDACTED] bb [REDACTED] [REDACTED] end SECRET-TO"
        );
    }

    #[test]
    fn replace_bytes_works() {
        assert_eq!(replace_bytes(b"aXbXX", b"X", b"__"), b"a__b____");
        assert_eq!(replace_bytes(b"ab", b"abc", b"_"), b"ab");
    }

    #[test]
    fn resolve_binary_lookup() {
        let env = BTreeMap::from([("PATH".to_string(), "/nonexistent:/bin:/usr/bin".to_string())]);
        assert!(resolve_binary("sh", &env).is_ok());
        assert!(matches!(
            resolve_binary("accord-no-such-binary-xyz", &env),
            Err(ProviderError::BinaryMissing { .. })
        ));
        assert!(matches!(
            resolve_binary("/nonexistent/claude", &env),
            Err(ProviderError::BinaryMissing { .. })
        ));
    }
}
