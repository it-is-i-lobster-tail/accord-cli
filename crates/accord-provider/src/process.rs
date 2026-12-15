//! Shared process handling for every adapter.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{self, Read, Seek, Write};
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
    /// Retain stdout for adapters that parse the buffered response.
    /// This is independent of the log and streaming callback.
    pub capture_stdout: bool,
    pub capture_stderr: bool,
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
            capture_stdout: true,
            capture_stderr: true,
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

fn open_log(path: &Path, secrets: &[Vec<u8>]) -> Result<LogFile, ProviderError> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(ProviderError::io("log dir"))?;
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(ProviderError::io("open log"))?;
    // An existing file keeps its mode on open: tighten it.
    f.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(ProviderError::io("chmod log"))?;
    LogFile::resume(f, secrets).map_err(ProviderError::io("resume log"))
}

/// Recovery observation of the recorded process group.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerOwnership {
    Absent,
    Live,
    Unknown,
}

/// Probe the group without sending a signal to a possibly recycled PID.
pub fn worker_ownership(path: &Path) -> WorkerOwnership {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => (),
        Ok(_) => return WorkerOwnership::Unknown,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return WorkerOwnership::Absent,
        Err(_) => return WorkerOwnership::Unknown,
    }
    let Ok(marker) = std::fs::read_to_string(path) else {
        return WorkerOwnership::Unknown;
    };
    let Some(pid) = marker.trim().parse::<i32>().ok().filter(|id| *id > 1) else {
        return WorkerOwnership::Unknown;
    };
    match killpg(Pid::from_raw(pid), None) {
        Ok(_) => WorkerOwnership::Live,
        Err(nix::errno::Errno::ESRCH) => WorkerOwnership::Absent,
        Err(_) => WorkerOwnership::Unknown,
    }
}

/// Treat unknown ownership conservatively.
pub fn worker_group_present(path: &Path) -> bool {
    worker_ownership(path) != WorkerOwnership::Absent
}

fn publish_owner(path: &Path, id: Pid) -> io::Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    writeln!(staged, "{id}")?;
    staged.as_file().sync_all()?;
    staged.persist(path)?;
    File::open(dir)?.sync_all()
}

const WORKER_GATE: &str = r#"read -r ready && exec "$@""#;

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
        spec.capture_stdout = false;
        spec.capture_stderr = false;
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
    let secrets: Vec<Vec<u8>> = spec
        .secrets
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| s.as_bytes().to_vec())
        .collect();
    let log = match spec.log_path.as_os_str().is_empty() {
        true => None,
        false => Some(Arc::new(Mutex::new(open_log(&spec.log_path, &secrets)?))),
    };

    // Keep the child behind a one-byte handshake until its process group
    // has been recorded. If the daemon dies before release, read sees EOF.
    let owner = spec.owner.clone().or_else(|| {
        (!spec.log_path.as_os_str().is_empty()).then(|| spec.log_path.with_extension("pgid"))
    });
    let mut cmd = if owner.is_some() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", WORKER_GATE, "accord-worker"]).arg(&bin);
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
        publish_owner(path, id).map_err(ProviderError::io("publish worker owner"))?;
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
        head: spec
            .capture_stdout
            .then(|| BoundedBuffer::new(MAX_STDOUT_CAPTURE)),
        tail: None,
        lines: spec
            .on_line
            .take()
            .map(|f| LineWriter::new(f, MAX_LINE_LEN)),
    }));
    let err_sink = Arc::new(Mutex::new(Sink {
        log: RedactingWriter::new(log, secrets),
        head: None,
        tail: spec
            .capture_stderr
            .then(|| TailBuffer::new(MAX_STDERR_TAIL)),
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

/// Maximum serialized size, including the omission notice.
pub const MAX_LOG_BYTES: usize = 8 << 20;

#[derive(Default)]
struct LogWindow {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: u64,
}

impl LogWindow {
    fn push(&mut self, bytes: &[u8]) {
        let half = MAX_LOG_BYTES / 2;
        let n = bytes.len().min(half - self.head.len());
        self.head.extend_from_slice(&bytes[..n]);
        let rest = &bytes[n..];
        let excess = (self.tail.len() + rest.len()).saturating_sub(half);
        self.tail.drain(..excess.min(self.tail.len()));
        self.tail.extend(&rest[rest.len().saturating_sub(half)..]);
        self.total = self.total.saturating_add(bytes.len() as u64);
    }

    fn render(&mut self) -> Vec<u8> {
        let mut head = self.head.as_slice();
        let mut tail: &[u8] = self.tail.make_contiguous();
        if self.total <= MAX_LOG_BYTES as u64 {
            return [head, tail].concat();
        }
        // Leave room for the count and trim partial UTF-8 characters on both sides.
        {
            let mut cut = head.len() - 64;
            while cut > 0 && head[cut] & 0xc0 == 0x80 && head.len() - 64 - cut < 3 {
                cut -= 1;
            }
            head = &head[..cut];
        }
        while tail.first().is_some_and(|b| b & 0xc0 == 0x80) {
            tail = &tail[1..];
        }
        let omitted = self.total - (head.len() + tail.len()) as u64;
        let notice = format!("\n\n[... {omitted} bytes omitted by Accord ...]\n\n");
        [head, notice.as_bytes(), tail].concat()
    }
}

struct LogFile {
    file: File,
    window: LogWindow,
    joined: Filter,
}

impl LogFile {
    fn resume(mut file: File, secrets: &[Vec<u8>]) -> io::Result<Self> {
        let (window, joined) = read_window(&mut file, secrets, false)?;
        let mut log = Self {
            file,
            window,
            joined,
        };
        log.flush_snapshot()?;
        Ok(log)
    }

    fn flush_snapshot(&mut self) -> io::Result<()> {
        self.file.rewind()?;
        let bytes = self.window.render();
        self.file.write_all(&bytes)?;
        self.file.set_len(bytes.len() as u64)
    }

    fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        // Also scrub the serialized stream: a token may span a retry or two pipes.
        self.joined.feed(bytes, false, |part| {
            let live = part
                .len()
                .min((MAX_LOG_BYTES as u64).saturating_sub(self.window.total) as usize);
            self.window.push(part);
            let _ = self.file.write_all(&part[..live]);
        });
    }
}

impl Drop for LogFile {
    fn drop(&mut self) {
        self.joined.feed(&[], true, |part| self.window.push(part));
        let _ = self.flush_snapshot();
    }
}

fn read_window(
    reader: &mut File,
    secrets: &[Vec<u8>],
    normalize_utf8: bool,
) -> io::Result<(LogWindow, Filter)> {
    let mut window = LogWindow::default();
    let mut filter = Filter::new(secrets.to_vec());
    let mut buf = [0; 65536];
    let mut carry = 0;
    loop {
        let n = reader.read(&mut buf[carry..])?;
        let chunk = &buf[..carry + n];
        if normalize_utf8 {
            // A scalar can start in the last three bytes and finish in the next read.
            let split = if n == 0 {
                chunk.len()
            } else {
                (chunk.len().saturating_sub(3)..chunk.len())
                    .find(|&i| {
                        chunk[i] >= 0xc2
                            && std::str::from_utf8(&chunk[i..])
                                .is_err_and(|e| e.valid_up_to() == 0 && e.error_len().is_none())
                    })
                    .unwrap_or(chunk.len())
            };
            filter.feed(
                String::from_utf8_lossy(&chunk[..split]).as_bytes(),
                false,
                |part| window.push(part),
            );
            carry = chunk.len() - split;
            buf.copy_within(split..split + carry, 0);
        } else {
            filter.feed(chunk, false, |part| window.push(part));
        }
        if n == 0 {
            return Ok((window, filter));
        }
    }
}

/// Scrub even logs supplied by third-party providers, replacing the local file atomically.
pub fn archive_worker_log(path: &Path, token: &str) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let (mut window, mut filter) = read_window(&mut file, &[token.as_bytes().to_vec()], true)?;
    filter.feed(&[], true, |part| window.push(part));
    let bytes = window.render();
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    temp.write_all(&bytes)?;
    temp.persist(path)?;
    Ok(bytes)
}

struct Filter {
    secrets: Vec<Vec<u8>>,
    pending: Vec<u8>,
    keep: usize,
}
impl Filter {
    fn new(mut secrets: Vec<Vec<u8>>) -> Self {
        secrets.retain(|s| !s.is_empty());
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        let keep = secrets.first().map_or(0, |s| s.len() - 1);
        Self {
            secrets,
            pending: Vec::new(),
            keep,
        }
    }

    fn feed(&mut self, bytes: &[u8], end: bool, mut emit: impl FnMut(&[u8])) {
        if self.secrets.is_empty() {
            emit(bytes);
            return;
        }
        self.pending.extend_from_slice(bytes);
        let limit = self
            .pending
            .len()
            .saturating_sub(if end { 0 } else { self.keep });
        let mut pos = 0;
        let mut plain = 0;
        while pos < limit {
            if let Some(s) = self
                .secrets
                .iter()
                .find(|s| self.pending[pos..].starts_with(s))
            {
                emit(&self.pending[plain..pos]);
                emit(b"[REDACTED]");
                pos += s.len();
                plain = pos;
            } else {
                pos += 1;
            }
        }
        emit(&self.pending[plain..pos]);
        self.pending.drain(..pos);
    }
}

struct RedactingWriter {
    log: Option<Arc<Mutex<LogFile>>>,
    filter: Filter,
}

impl RedactingWriter {
    fn new(log: Option<Arc<Mutex<LogFile>>>, secrets: Vec<Vec<u8>>) -> Self {
        Self {
            log,
            filter: Filter::new(secrets),
        }
    }
    fn feed(&mut self, bytes: &[u8], end: bool) {
        if let Some(log) = &self.log {
            let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
            self.filter.feed(bytes, end, |part| log.push(part));
        }
    }
    fn write(&mut self, bytes: &[u8]) {
        self.feed(bytes, false);
    }
    fn finish(&mut self) {
        self.feed(&[], true);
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

    #[test]
    fn dangling_worker_marker_keeps_workspace_held() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("attempt.pgid");
        std::os::unix::fs::symlink("missing", &marker).unwrap();
        assert_eq!(worker_ownership(&marker), WorkerOwnership::Unknown);
    }

    #[test]
    fn interrupted_worker_gate_never_runs_payload() {
        use std::os::unix::process::CommandExt;
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("attempt.pgid");
        let payload = tmp.path().join("payload");
        for published in [false, true] {
            let mut child = std::process::Command::new("/bin/sh")
                .args(["-c", WORKER_GATE, "accord-worker", "/usr/bin/touch"])
                .arg(&payload)
                .stdin(Stdio::piped())
                .process_group(0)
                .spawn()
                .unwrap();
            if published {
                // An open reader of the previous marker must retain its complete contents.
                std::fs::write(&marker, b"previous").unwrap();
                let mut previous = File::open(&marker).unwrap();
                publish_owner(&marker, Pid::from_raw(child.id() as i32)).unwrap();
                let mut old = String::new();
                previous.read_to_string(&mut old).unwrap();
                assert_eq!(old, "previous");
                assert_eq!(worker_ownership(&marker), WorkerOwnership::Live);
            } else {
                assert_eq!(worker_ownership(&marker), WorkerOwnership::Absent);
            }
            // Daemon death closes the release pipe.
            drop(child.stdin.take());
            assert!(!child.wait().unwrap().success());
            assert!(!payload.exists());
            assert_eq!(worker_ownership(&marker), WorkerOwnership::Absent);
        }
    }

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
    fn archive_normalizes_invalid_bytes_before_capping() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let mut input = vec![0xff; MAX_LOG_BYTES / 2];
        input[..65535].fill(b'a');
        input[65535..65539].copy_from_slice("🌊".as_bytes());
        std::fs::write(&path, input).unwrap();
        let bytes = archive_worker_log(&path, "").unwrap();
        assert!(bytes.len() <= MAX_LOG_BYTES);
        assert!(std::str::from_utf8(&bytes).unwrap().contains("🌊�"));
    }

    #[test]
    fn resume_treats_omission_text_as_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let mut bytes = vec![b'a'; MAX_LOG_BYTES / 2 - 64];
        bytes.extend_from_slice(b"\n\n[... 987654321 bytes omitted by Accord ...]\n\n");
        bytes.extend_from_slice(&[b'x'; 100]);
        std::fs::write(&path, &bytes).unwrap();
        drop(open_log(&path, &[]).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn retry_redacts_token_across_invocations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        std::fs::write(&path, b"begin SECR").unwrap();
        let mut log = open_log(&path, &[b"SECRET".to_vec()]).unwrap();
        log.push(b"ET end");
        drop(log);
        assert_eq!(std::fs::read(path).unwrap(), b"begin [REDACTED] end");
    }

    #[test]
    fn concurrent_logs_survive_interruption_and_resume() {
        std::thread::scope(|scope| {
            for suffix in ["one", "two"] {
                scope.spawn(move || {
                    let dir = tempfile::tempdir().unwrap();
                    let path = dir.path().join("log");
                    let chunk = "🌊".repeat(16384);
                    let mut log = open_log(&path, &[]).unwrap();
                    log.push(b"x");
                    for _ in 0..132 {
                        log.push(chunk.as_bytes());
                    }
                    drop(log);
                    let prior = std::fs::read_to_string(&path).unwrap();
                    assert!(prior.len() <= MAX_LOG_BYTES);
                    let mut log = open_log(&path, &[]).unwrap();
                    log.push(suffix.as_bytes());
                    drop(log);
                    let archived = archive_worker_log(&path, "secret").unwrap();
                    assert_eq!(archived, std::fs::read(path).unwrap());
                    let text = std::str::from_utf8(&archived).unwrap();
                    let (head, rest) = text.split_once("\n\n[... ").unwrap();
                    let (count, tail) = rest
                        .split_once(" bytes omitted by Accord ...]\n\n")
                        .unwrap();
                    assert_eq!(
                        count.parse::<usize>().unwrap() + head.len() + tail.len(),
                        1 + 132 * chunk.len() + suffix.len()
                    );
                    assert!(text.ends_with(suffix) && text.len() <= MAX_LOG_BYTES);
                });
            }
        });
    }

    #[test]
    fn redacting_writer_catches_split_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let f = Arc::new(Mutex::new(open_log(&path, &[]).unwrap()));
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
