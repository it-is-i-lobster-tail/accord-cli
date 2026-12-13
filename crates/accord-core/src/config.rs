//! Service configuration: the [`Config`] types and defaults, per-objective
//! [`ConfigOverrides`], loading/parsing/saving/validating/resolving
//! `config.json`, and data-directory layout.
//!
//! There is no Unix socket any more. A running service publishes its MCP
//! endpoint in [`endpoint_file`] and the user's bearer token lives in
//! [`user_token_file`].

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::duration::Duration;
use crate::error::{Error, Result};
use crate::exec::{AGENT_PERSONAS, Persona};
use crate::json::{decode_strict, is_false, is_zero_f64, null_default};

string_enum! {
    /// How a model profile is chosen for a persona.
    pub enum Selection("selection") {
        /// Always `profiles[0]`.
        Fixed = "fixed",
        /// Ask the user (question with escalation `manual_model`).
        Manual = "manual",
        /// Uniform over `profiles`.
        Random = "random",
        /// Weighted over `profiles`.
        Weighted = "weighted",
    }
}

string_enum! {
    /// Which adapter launches a provider.
    pub enum ProviderKind("provider kind") {
        /// Claude Code (`claude -p`).
        Claude = "claude",
        /// Codex (`codex exec`).
        Codex = "codex",
        /// A script worker (tests).
        Script = "script",
    }
}

/// Provider + model + settings, independent of persona.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModelProfile {
    /// Key into [`Config::providers`].
    #[serde(default)]
    pub provider: String,
    /// Model name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Effort setting.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effort: String,
    /// Extra CLI args.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub args: Vec<String>,
}

/// A profile choice with a weight.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WeightedProfile {
    /// Key into [`Config::profiles`].
    #[serde(default)]
    pub profile: String,
    /// Weight for `weighted` selection; 0 (absent) means 1.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub weight: f64,
}

impl WeightedProfile {
    /// A profile with the default weight.
    pub fn new(profile: impl Into<String>) -> Self {
        WeightedProfile {
            profile: profile.into(),
            weight: 0.0,
        }
    }

    /// The weight used for selection: `weight`, or 1 when not positive.
    pub fn effective_weight(&self) -> f64 {
        if self.weight <= 0.0 { 1.0 } else { self.weight }
    }
}

/// How a persona's model profile is chosen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoleConfig {
    /// Selection rule.
    pub selection: Selection,
    /// Candidate profiles (at least one).
    #[serde(default, deserialize_with = "null_default")]
    pub profiles: Vec<WeightedProfile>,
}

impl RoleConfig {
    /// `fixed` selection of one profile.
    pub fn fixed(profile: impl Into<String>) -> Self {
        RoleConfig {
            selection: Selection::Fixed,
            profiles: vec![WeightedProfile::new(profile)],
        }
    }
}

/// How to launch a provider CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Adapter.
    pub kind: ProviderKind,
    /// Executable; default per kind.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub binary: String,
    /// Extra args.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub args: Vec<String>,
    /// Extra environment.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "null_default"
    )]
    pub env: BTreeMap<String, String>,
}

/// Budgets and timeouts. In [`ConfigOverrides`] a zero field means
/// "inherit"; `Limits::default()` is all zeros for that reason (the service
/// defaults are [`Config::default`]`.limits`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    /// Design rounds before escalation.
    pub max_design_rounds: i64,
    /// Plan rounds before escalation.
    pub max_plan_rounds: i64,
    /// Review cycles per task before escalation.
    pub max_review_cycles: i64,
    /// verify → correct → verify loops.
    pub max_correction_rounds: i64,
    /// Attempts per job (since the last user retry).
    pub max_attempts_per_job: i64,
    /// Concurrent jobs, service-wide (service config only; not overridable
    /// per objective).
    pub max_concurrent_jobs: i64,
    /// Concurrent jobs per provider, service-wide (service config only; not
    /// overridable per objective).
    #[serde(rename = "max_concurrent_per_provider")]
    pub max_concurrent_provider: i64,
    /// Total attempts per objective.
    pub max_objective_attempts: i64,
    /// Cost bound per objective; 0 = unlimited.
    pub max_objective_cost_usd: f64,
    /// Per-attempt timeout.
    pub job_timeout: Duration,
    /// Attempt lease.
    pub lease_duration: Duration,
    /// New in the Rust port: first retry delay; doubles per failed attempt.
    pub retry_backoff_base: Duration,
    /// New in the Rust port: retry delay cap.
    pub retry_backoff_max: Duration,
}

impl Limits {
    /// The retry delay before attempt `failed + 1`, after `failed` (≥ 1)
    /// failed attempts: `retry_backoff_base * 2^(failed-1)`, capped at
    /// `retry_backoff_max`.
    pub fn retry_backoff(&self, failed: u32) -> Duration {
        let base = self.retry_backoff_base.as_nanos().max(0);
        let max = self.retry_backoff_max.as_nanos().max(0);
        let shift = failed.saturating_sub(1).min(62);
        let d = base.saturating_mul(1i64 << shift);
        Duration::from_nanos(d.min(max))
    }
}

/// Artifact and backup retention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Retention {
    /// 0 = keep forever; referenced artifacts are never pruned.
    pub artifact_days: i64,
    /// Backups kept.
    pub keep_backups: i64,
}

/// A named environment the integrator/tester runs in.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VerificationEnv {
    /// Description.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Shell commands run before verification.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub setup: Vec<String>,
    /// Extra environment.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "null_default"
    )]
    pub env: BTreeMap<String, String>,
}

/// The service configuration (`config.json` in the data directory).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    /// Providers by name.
    #[serde(default, deserialize_with = "null_default")]
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Model profiles by name.
    #[serde(default, deserialize_with = "null_default")]
    pub profiles: BTreeMap<String, ModelProfile>,
    /// Role configuration per persona.
    #[serde(default, deserialize_with = "null_default")]
    pub roles: BTreeMap<Persona, RoleConfig>,
    /// Limits.
    #[serde(default)]
    pub limits: Limits,
    /// Retention.
    #[serde(default)]
    pub retention: Retention,
    /// Verification environments; `"default"` is used unless an objective
    /// overrides it.
    #[serde(default, deserialize_with = "null_default")]
    pub verification_envs: BTreeMap<String, VerificationEnv>,
    /// Permits challenger/reviewer on the same provider as
    /// architect/implementer. Off by default; when off and no second provider
    /// exists the objective becomes blocked (`no_independent_provider`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_same_provider: bool,
}

/// Per-objective overrides; absent/zero fields inherit.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ConfigOverrides {
    /// Replaces the whole role config per persona.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "null_default"
    )]
    pub roles: BTreeMap<Persona, RoleConfig>,
    /// Non-zero fields override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Limits>,
    /// Verification environment name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verification_env: String,
}

/// The name of the verification environment used when none is chosen.
pub const DEFAULT_VERIFICATION_ENV: &str = "default";

impl Default for Config {
    /// The documented defaults (Go `model.DefaultConfig`): architect stable
    /// per objective, implementer chosen randomly between Claude and Codex
    /// once per task, the other provider reviews.
    fn default() -> Self {
        let both = vec![
            WeightedProfile::new("claude"),
            WeightedProfile::new("codex"),
        ];
        let random = RoleConfig {
            selection: Selection::Random,
            profiles: both,
        };
        let provider = |kind, binary: &str| ProviderConfig {
            kind,
            binary: binary.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        };
        let profile = |p: &str| ModelProfile {
            provider: p.into(),
            ..Default::default()
        };
        Config {
            providers: BTreeMap::from([
                ("claude".into(), provider(ProviderKind::Claude, "claude")),
                ("codex".into(), provider(ProviderKind::Codex, "codex")),
            ]),
            profiles: BTreeMap::from([
                ("claude".into(), profile("claude")),
                ("codex".into(), profile("codex")),
            ]),
            roles: BTreeMap::from([
                (Persona::Researcher, RoleConfig::fixed("claude")),
                (Persona::Architect, RoleConfig::fixed("claude")),
                // Constrained to a provider different from the architect's.
                (Persona::Challenger, random.clone()),
                (Persona::Planner, RoleConfig::fixed("claude")),
                (Persona::Implementer, random.clone()),
                // Constrained to a provider different from the implementer's.
                (Persona::Reviewer, random.clone()),
                (Persona::Integrator, RoleConfig::fixed("claude")),
                (Persona::Tester, random),
            ]),
            limits: Limits {
                max_design_rounds: 4,
                max_plan_rounds: 3,
                max_review_cycles: 4,
                max_correction_rounds: 3,
                max_attempts_per_job: 3,
                max_concurrent_jobs: 3,
                max_concurrent_provider: 2,
                max_objective_attempts: 120,
                max_objective_cost_usd: 0.0,
                job_timeout: Duration::from_mins(45),
                lease_duration: Duration::from_mins(2),
                retry_backoff_base: Duration::from_secs(15),
                retry_backoff_max: Duration::from_mins(5),
            },
            retention: Retention {
                artifact_days: 0,
                keep_backups: 7,
            },
            verification_envs: BTreeMap::from([(
                DEFAULT_VERIFICATION_ENV.into(),
                VerificationEnv {
                    description: "local Mac, repository defaults".into(),
                    ..Default::default()
                },
            )]),
            allow_same_provider: false,
        }
    }
}

// ------------------------------------------------------------------ data dir

/// Environment variable overriding the data directory.
pub const ENV_HOME: &str = "ACCORD_HOME";
/// Config file name in the data directory.
pub const CONFIG_FILE: &str = "config.json";
/// Endpoint file name in the data directory.
pub const ENDPOINT_FILE: &str = "endpoint.json";
/// User token file name in the data directory.
pub const USER_TOKEN_FILE: &str = "user.token";
/// Lock file name in the data directory.
pub const LOCK_FILE: &str = "accord.lock";
/// Database file name in the data directory.
pub const DB_FILE: &str = "accord.sqlite3";

/// The data directory: `$ACCORD_HOME` if set; on macOS
/// `~/Library/Application Support/Accord`; otherwise
/// `$XDG_DATA_HOME/accord` or `~/.local/share/accord`.
pub fn data_dir() -> PathBuf {
    data_dir_with(
        |k| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned()),
        cfg!(target_os = "macos"),
    )
}

/// [`data_dir`] with an explicit environment lookup and platform, for tests.
pub fn data_dir_with(env: impl Fn(&str) -> Option<String>, macos: bool) -> PathBuf {
    let get = |k: &str| env(k).filter(|v| !v.is_empty());
    if let Some(h) = get(ENV_HOME) {
        return PathBuf::from(h);
    }
    let home = get("HOME")
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .unwrap_or_default();
    if macos {
        return home
            .join("Library")
            .join("Application Support")
            .join("Accord");
    }
    if let Some(x) = get("XDG_DATA_HOME") {
        return PathBuf::from(x).join("accord");
    }
    home.join(".local").join("share").join("accord")
}

/// `<data>/config.json`.
pub fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CONFIG_FILE)
}

/// `<data>/endpoint.json`: written by the running service, holding
/// [`Endpoint`].
pub fn endpoint_file(data_dir: &Path) -> PathBuf {
    data_dir.join(ENDPOINT_FILE)
}

/// `<data>/user.token`: the user's bearer token, mode 0600.
pub fn user_token_file(data_dir: &Path) -> PathBuf {
    data_dir.join(USER_TOKEN_FILE)
}

/// `<data>/accord.lock`.
pub fn lock_file(data_dir: &Path) -> PathBuf {
    data_dir.join(LOCK_FILE)
}

/// `<data>/accord.sqlite3`.
pub fn db_file(data_dir: &Path) -> PathBuf {
    data_dir.join(DB_FILE)
}

/// Where a running service listens (contents of [`endpoint_file`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    /// The MCP Streamable HTTP URL, e.g. `http://127.0.0.1:43117/mcp`.
    pub url: String,
    /// The service's process ID.
    pub pid: u32,
    /// A random secret of this service start (empty from older builds).
    /// Clients prove the service at `url` is this one before sending a
    /// token: the service answers a nonce with [`instance_proof`], so a
    /// stale URL now served by another process is detected.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instance_key: String,
}

/// The service's answer to `nonce` for `instance_key`:
/// `sha256("accord-instance-proof\n<key>\n<nonce>")` in hex. Proves
/// knowledge of the key without revealing it.
pub fn instance_proof(instance_key: &str, nonce: &str) -> String {
    crate::ids::token_hash(&format!("accord-instance-proof\n{instance_key}\n{nonce}"))
}

/// Writes `ep` to [`endpoint_file`] atomically (mode 0600), creating the
/// data directory (0700) if needed.
pub fn write_endpoint(data_dir: &Path, ep: &Endpoint) -> Result<()> {
    let mut b = serde_json::to_vec(ep).map_err(|e| Error::internal(format!("endpoint: {e}")))?;
    b.push(b'\n');
    ensure_dir(data_dir)?;
    write_file_atomic(&endpoint_file(data_dir), &b)
}

/// Reads [`endpoint_file`]. [`crate::Code::NotFound`] if the service has not
/// written one.
pub fn read_endpoint(data_dir: &Path) -> Result<Endpoint> {
    let p = endpoint_file(data_dir);
    let b = read_optional(&p)?.ok_or_else(|| {
        Error::not_found(format!(
            "{} does not exist (is accordd running?)",
            p.display()
        ))
    })?;
    serde_json::from_slice(&b).map_err(|e| Error::invalid(format!("{}: {e}", p.display())))
}

/// Removes [`endpoint_file`] if present.
pub fn remove_endpoint(data_dir: &Path) -> Result<()> {
    match std::fs::remove_file(endpoint_file(data_dir)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err("endpoint", e)),
    }
}

/// Reads the user token from [`user_token_file`] (whitespace trimmed).
/// [`crate::Code::NotFound`] if absent or empty.
pub fn read_user_token(data_dir: &Path) -> Result<String> {
    let p = user_token_file(data_dir);
    let tok = read_optional(&p)?
        .map(|b| String::from_utf8_lossy(&b).trim().to_owned())
        .unwrap_or_default();
    if tok.is_empty() {
        return Err(Error::not_found(format!("{} does not exist", p.display())));
    }
    Ok(tok)
}

/// Returns the user token, creating [`user_token_file`] (0600, with a fresh
/// [`crate::ids::new_token`]) if it does not exist.
pub fn ensure_user_token(data_dir: &Path) -> Result<String> {
    match read_user_token(data_dir) {
        Ok(t) => Ok(t),
        Err(e) if e.code == crate::Code::NotFound => {
            let tok = crate::ids::new_token();
            ensure_dir(data_dir)?;
            write_file_atomic(&user_token_file(data_dir), format!("{tok}\n").as_bytes())?;
            Ok(tok)
        }
        Err(e) => Err(e),
    }
}

fn io_err(what: &str, e: std::io::Error) -> Error {
    Error::internal(format!("{what}: {e}"))
}

fn read_optional(p: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(&p.display().to_string(), e)),
    }
}

/// Creates `dir` (and parents), mode 0700 on Unix.
fn ensure_dir(dir: &Path) -> Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
        .map_err(|e| io_err(&dir.display().to_string(), e))
}

/// Writes `b` to `path` atomically: a 0600 temporary file in the same
/// directory, synced, then renamed over `path`.
pub fn write_file_atomic(path: &Path, b: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ctx = |e: std::io::Error| io_err(&path.display().to_string(), e);
    // tempfile creates the file with mode 0600 on Unix.
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{name}.tmp"))
        .tempfile_in(dir)
        .map_err(ctx)?;
    tmp.write_all(b).map_err(ctx)?;
    tmp.as_file().sync_all().map_err(ctx)?;
    tmp.persist(path).map_err(|e| ctx(e.error))?;
    Ok(())
}

// ------------------------------------------------------------------ load / parse / save

/// Reads `<data>/config.json` merged over [`Config::default`]. A missing file
/// yields the defaults. See [`parse`] for the merge rules. Does not validate;
/// call [`Config::validate`].
pub fn load(data_dir: &Path) -> Result<Config> {
    match read_optional(&config_path(data_dir)) {
        Ok(Some(b)) => parse(&b),
        Ok(None) => Ok(Config::default()),
        Err(e) => Err(Error::internal(format!("config: {}", e.message))),
    }
}

/// Decodes config JSON merged over [`Config::default`] (Go `config.Parse`).
///
/// * Empty input yields the defaults.
/// * Unknown fields are rejected, at any depth.
/// * Map entries (`providers`, `profiles`, `roles`, `verification_envs`)
///   replace the default entry with the same key; other default entries
///   stay. (A config file therefore cannot delete a default entry.)
/// * Struct fields (`limits`, `retention`) override individually.
/// * `null` leaves a field unchanged, except that a `null` map clears it.
/// * Trailing data after the JSON object is an error.
///
/// Errors are [`crate::Code::Invalid`], `config: invalid config.json: …`.
pub fn parse(b: &[u8]) -> Result<Config> {
    let fail = |m: String| Error::invalid(format!("config: invalid config.json: {m}"));
    let Some(input) = crate::json::parse_value(b).map_err(|e| fail(e.message))? else {
        return Ok(Config::default());
    };
    let input = match input {
        Value::Null => return Ok(Config::default()),
        Value::Object(m) => m,
        other => {
            return Err(fail(format!(
                "expected a JSON object, got {}",
                json_kind(&other)
            )));
        }
    };
    let Value::Object(mut base) = serde_json::to_value(Config::default())
        .map_err(|e| Error::internal(format!("config: {e}")))?
    else {
        return Err(Error::internal("config: defaults are not an object"));
    };
    for (k, v) in input {
        match k.as_str() {
            "providers" | "profiles" | "roles" | "verification_envs" => match v {
                Value::Null => {
                    base.insert(k, Value::Object(Map::new()));
                }
                Value::Object(entries) => {
                    let slot = base.entry(k).or_insert_with(|| Value::Object(Map::new()));
                    if let Value::Object(m) = slot {
                        for (ek, ev) in entries {
                            // Go decodes each entry into a fresh zero value.
                            let ev = if ev.is_null() {
                                Value::Object(Map::new())
                            } else {
                                ev
                            };
                            m.insert(ek, ev);
                        }
                    }
                }
                other => {
                    base.insert(k, other);
                }
            },
            "limits" | "retention" => match v {
                Value::Null => {}
                Value::Object(fields) => {
                    let slot = base.entry(k).or_insert_with(|| Value::Object(Map::new()));
                    if let Value::Object(m) = slot {
                        for (fk, fv) in fields {
                            if !fv.is_null() {
                                m.insert(fk, fv);
                            } else if !m.contains_key(&fk) {
                                // Unknown even when null: keep it so the
                                // strict decode reports it.
                                m.insert(fk, Value::Object(Map::new()));
                            }
                        }
                    }
                }
                other => {
                    base.insert(k, other);
                }
            },
            "allow_same_provider" => {
                if !v.is_null() {
                    base.insert(k, v);
                }
            }
            // Unknown: keep it (even when null) so the strict decode reports it.
            _ => {
                let v = if v.is_null() {
                    Value::Object(Map::new())
                } else {
                    v
                };
                base.insert(k, v);
            }
        }
    }
    decode_strict(Value::Object(base)).map_err(|e| fail(e.message))
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// Writes `cfg` to `<data>/config.json` atomically (mode 0600), indented
/// with two spaces, creating the data directory if needed.
pub fn save(data_dir: &Path, cfg: &Config) -> Result<()> {
    let mut b =
        serde_json::to_vec_pretty(cfg).map_err(|e| Error::internal(format!("config: {e}")))?;
    b.push(b'\n');
    ensure_dir(data_dir)?;
    write_file_atomic(&config_path(data_dir), &b)
}

// ------------------------------------------------------------------ validate / resolve

fn validate_role(cfg: &Config, per: Persona, rc: &RoleConfig, errs: &mut Vec<String>) {
    let mut add = |m: String| errs.push(format!("role {:?}: {m}", per.as_str()));
    if !per.is_agent() {
        let want: Vec<&str> = AGENT_PERSONAS.iter().map(|p| p.as_str()).collect();
        add(format!(
            "unknown persona (want one of [{}])",
            want.join(" ")
        ));
    }
    if rc.profiles.is_empty() {
        add("at least one profile is required".into());
    }
    for wp in &rc.profiles {
        if !cfg.profiles.contains_key(&wp.profile) {
            add(format!("profile {:?} does not exist", wp.profile));
        }
        if wp.weight < 0.0 {
            add(format!("profile {:?}: weight must be >= 0", wp.profile));
        }
    }
}

/// Checks limits; with `partial`, zero fields are allowed (per-objective
/// overrides, where zero means inherit).
fn validate_limits(prefix: &str, l: &Limits, partial: bool, errs: &mut Vec<String>) {
    let mut pos = |name: &str, v: i64| {
        if v < 0 || (!partial && v == 0) {
            errs.push(format!("{prefix}.{name} must be > 0"));
        }
    };
    pos("max_design_rounds", l.max_design_rounds);
    pos("max_plan_rounds", l.max_plan_rounds);
    pos("max_review_cycles", l.max_review_cycles);
    pos("max_correction_rounds", l.max_correction_rounds);
    pos("max_attempts_per_job", l.max_attempts_per_job);
    pos("max_concurrent_jobs", l.max_concurrent_jobs);
    pos("max_concurrent_per_provider", l.max_concurrent_provider);
    pos("max_objective_attempts", l.max_objective_attempts);
    pos("job_timeout", l.job_timeout.as_nanos());
    pos("lease_duration", l.lease_duration.as_nanos());
    pos("retry_backoff_base", l.retry_backoff_base.as_nanos());
    pos("retry_backoff_max", l.retry_backoff_max.as_nanos());
    if l.max_objective_cost_usd < 0.0 {
        errs.push(format!(
            "{prefix}.max_objective_cost_usd must be >= 0 (0 = unlimited)"
        ));
    }
}

impl Config {
    /// Checks internal consistency (Go `config.Validate`) and returns every
    /// problem joined in one [`crate::Code::Invalid`] error
    /// (`config: a; b; c`).
    ///
    /// Provider kinds and role selections are enums, so invalid values are
    /// already rejected by [`parse`].
    pub fn validate(&self) -> Result<()> {
        let mut errs = Vec::new();
        if self.providers.is_empty() {
            errs.push("no providers configured".to_owned());
        }
        for (name, p) in &self.profiles {
            if p.provider.is_empty() {
                errs.push(format!("profile {name:?}: provider is required"));
            } else if !self.providers.contains_key(&p.provider) {
                errs.push(format!(
                    "profile {name:?}: provider {:?} does not exist",
                    p.provider
                ));
            }
        }
        for per in AGENT_PERSONAS {
            if !self.roles.contains_key(&per) {
                errs.push(format!("role {:?}: not configured", per.as_str()));
            }
        }
        // Go reports roles sorted by name.
        let mut roles: Vec<_> = self.roles.iter().collect();
        roles.sort_by_key(|(p, _)| p.as_str());
        for (per, rc) in roles {
            validate_role(self, *per, rc, &mut errs);
        }
        validate_limits("limits", &self.limits, false, &mut errs);
        if self.retention.artifact_days < 0 {
            errs.push("retention.artifact_days must be >= 0".into());
        }
        if self.retention.keep_backups < 0 {
            errs.push("retention.keep_backups must be >= 0".into());
        }
        if !self
            .verification_envs
            .contains_key(DEFAULT_VERIFICATION_ENV)
        {
            errs.push(r#"verification_envs: a "default" environment is required"#.into());
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(Error::invalid(format!("config: {}", errs.join("; "))))
        }
    }

    /// Checks per-objective overrides against this config (Go
    /// `config.ValidateOverrides`); problems are sorted and joined
    /// (`config overrides: a; b`).
    pub fn validate_overrides(&self, ov: Option<&ConfigOverrides>) -> Result<()> {
        let Some(ov) = ov else { return Ok(()) };
        let mut errs = Vec::new();
        for (per, rc) in &ov.roles {
            validate_role(self, *per, rc, &mut errs);
        }
        if let Some(l) = &ov.limits {
            validate_limits("overrides.limits", l, true, &mut errs);
            for (name, v) in [
                ("max_concurrent_jobs", l.max_concurrent_jobs),
                ("max_concurrent_per_provider", l.max_concurrent_provider),
            ] {
                if v != 0 {
                    errs.push(format!(
                        "overrides.limits.{name} is a service-wide limit; set it in config.json, not per objective"
                    ));
                }
            }
        }
        if !ov.verification_env.is_empty()
            && !self.verification_envs.contains_key(&ov.verification_env)
        {
            errs.push(format!(
                "verification_env {:?} does not exist",
                ov.verification_env
            ));
        }
        if errs.is_empty() {
            Ok(())
        } else {
            errs.sort();
            Err(Error::invalid(format!(
                "config overrides: {}",
                errs.join("; ")
            )))
        }
    }

    /// Merges per-objective overrides over this config (Go
    /// `config.Resolve`): role overrides replace the whole role config per
    /// persona; non-zero limit fields override, except the service-wide
    /// concurrency limits, which are always the service's. `self` is not modified. (The
    /// verification environment is a selection, not part of `Config`; see
    /// [`verification_env_name`].)
    #[must_use]
    pub fn resolve(&self, ov: Option<&ConfigOverrides>) -> Config {
        let mut out = self.clone();
        let Some(ov) = ov else { return out };
        for (per, rc) in &ov.roles {
            out.roles.insert(*per, rc.clone());
        }
        if let Some(l) = &ov.limits {
            let o = &mut out.limits;
            let set = |dst: &mut i64, v: i64| {
                if v != 0 {
                    *dst = v;
                }
            };
            let set_d = |dst: &mut Duration, v: Duration| {
                if !v.is_zero() {
                    *dst = v;
                }
            };
            set(&mut o.max_design_rounds, l.max_design_rounds);
            set(&mut o.max_plan_rounds, l.max_plan_rounds);
            set(&mut o.max_review_cycles, l.max_review_cycles);
            set(&mut o.max_correction_rounds, l.max_correction_rounds);
            set(&mut o.max_attempts_per_job, l.max_attempts_per_job);
            // `max_concurrent_jobs` / `max_concurrent_per_provider` are
            // service-wide: overrides cannot set them (rejected by
            // `validate_overrides`, ignored here).
            set(&mut o.max_objective_attempts, l.max_objective_attempts);
            if l.max_objective_cost_usd != 0.0 {
                o.max_objective_cost_usd = l.max_objective_cost_usd;
            }
            set_d(&mut o.job_timeout, l.job_timeout);
            set_d(&mut o.lease_duration, l.lease_duration);
            set_d(&mut o.retry_backoff_base, l.retry_backoff_base);
            set_d(&mut o.retry_backoff_max, l.retry_backoff_max);
        }
        out
    }
}

/// The verification environment an objective uses: the override if set,
/// else `"default"`.
pub fn verification_env_name(ov: Option<&ConfigOverrides>) -> &str {
    match ov {
        Some(ov) if !ov.verification_env.is_empty() => &ov.verification_env,
        _ => DEFAULT_VERIFICATION_ENV,
    }
}
