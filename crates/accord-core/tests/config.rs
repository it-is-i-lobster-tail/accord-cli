//! Configuration: defaults, loading, merging, validation, overrides and
//! data-directory files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use accord_core::config::*;
use accord_core::{Code, Duration, Persona};
use serde_json::json;

fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |k| {
        vars.iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| (*v).to_owned())
    }
}

#[test]
fn data_dir_resolution() {
    assert_eq!(
        data_dir_with(env(&[("ACCORD_HOME", "/x/y"), ("HOME", "/home/u")]), false),
        PathBuf::from("/x/y")
    );
    assert_eq!(
        data_dir_with(env(&[("ACCORD_HOME", "/x/y")]), true),
        PathBuf::from("/x/y")
    );
    assert_eq!(
        data_dir_with(
            env(&[
                ("ACCORD_HOME", ""),
                ("XDG_DATA_HOME", "/xdg"),
                ("HOME", "/home/u")
            ]),
            false
        ),
        PathBuf::from("/xdg/accord")
    );
    assert_eq!(
        data_dir_with(env(&[("XDG_DATA_HOME", ""), ("HOME", "/home/u")]), false),
        PathBuf::from("/home/u/.local/share/accord")
    );
    assert_eq!(
        data_dir_with(
            env(&[("XDG_DATA_HOME", "/xdg"), ("HOME", "/Users/u")]),
            true
        ),
        PathBuf::from("/Users/u/Library/Application Support/Accord")
    );
    let d = Path::new("/d");
    assert_eq!(config_path(d), PathBuf::from("/d/config.json"));
    assert_eq!(endpoint_file(d), PathBuf::from("/d/endpoint.json"));
    assert_eq!(user_token_file(d), PathBuf::from("/d/user.token"));
    assert_eq!(lock_file(d), PathBuf::from("/d/accord.lock"));
    assert_eq!(db_file(d), PathBuf::from("/d/accord.sqlite3"));
}

#[test]
fn defaults_equal_go_default_config() {
    let want = json!({
        "providers": {
            "claude": {"kind": "claude", "binary": "claude"},
            "codex": {"kind": "codex", "binary": "codex"}
        },
        "profiles": {"claude": {"provider": "claude"}, "codex": {"provider": "codex"}},
        "roles": {
            "researcher": {"selection": "fixed", "profiles": [{"profile": "claude"}]},
            "architect": {"selection": "fixed", "profiles": [{"profile": "claude"}]},
            "challenger": {"selection": "random", "profiles": [{"profile": "claude"}, {"profile": "codex"}]},
            "planner": {"selection": "fixed", "profiles": [{"profile": "claude"}]},
            "implementer": {"selection": "random", "profiles": [{"profile": "claude"}, {"profile": "codex"}]},
            "reviewer": {"selection": "random", "profiles": [{"profile": "claude"}, {"profile": "codex"}]},
            "integrator": {"selection": "fixed", "profiles": [{"profile": "claude"}]},
            "tester": {"selection": "random", "profiles": [{"profile": "claude"}, {"profile": "codex"}]}
        },
        "limits": {
            "max_design_rounds": 4, "max_plan_rounds": 3, "max_review_cycles": 4,
            "max_correction_rounds": 3, "max_attempts_per_job": 3, "max_concurrent_jobs": 3,
            "max_concurrent_per_provider": 2, "max_objective_attempts": 120,
            "max_objective_cost_usd": 0.0, "job_timeout": "45m0s", "lease_duration": "2m0s",
            "retry_backoff_base": "15s", "retry_backoff_max": "5m0s"
        },
        "retention": {"artifact_days": 0, "keep_backups": 7},
        "verification_envs": {"default": {"description": "local Mac, repository defaults"}}
    });
    let cfg = Config::default();
    assert_eq!(serde_json::to_value(&cfg).unwrap(), want);
    cfg.validate().unwrap();
}

#[test]
fn load_missing_is_default() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = load(dir.path()).unwrap();
    cfg.validate().unwrap();
    assert_eq!(cfg, Config::default());
    assert_eq!(cfg.limits.max_design_rounds, 4);
    assert_eq!(parse(b"  \n").unwrap(), Config::default());
    assert_eq!(parse(b"null").unwrap(), Config::default());
}

#[test]
fn load_merge_and_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let js = r#"{"limits":{"max_review_cycles":9,"job_timeout":"10m"},
     "profiles":{"opus":{"provider":"claude","model":"opus"}},
     "roles":{"architect":{"selection":"fixed","profiles":[{"profile":"opus"}]}}}"#;
    std::fs::write(config_path(dir.path()), js).unwrap();
    let cfg = load(dir.path()).unwrap();
    assert_eq!(cfg.limits.max_review_cycles, 9);
    assert_eq!(cfg.limits.max_design_rounds, 4);
    assert_eq!(cfg.limits.job_timeout, Duration::from_mins(10));
    assert_eq!(cfg.limits.retry_backoff_base, Duration::from_secs(15));
    assert!(cfg.profiles.contains_key("claude"), "default profile lost");
    assert_eq!(cfg.profiles["opus"].model, "opus");
    assert_eq!(cfg.roles[&Persona::Architect].profiles[0].profile, "opus");
    assert_eq!(
        cfg.roles[&Persona::Implementer].selection,
        Selection::Random
    );
    cfg.validate().unwrap();

    std::fs::write(config_path(dir.path()), r#"{"limitz":{}}"#).unwrap();
    let e = load(dir.path()).unwrap_err();
    assert_eq!(e.code, Code::Invalid);
    assert!(e.message.contains("limitz"), "{e}");
    assert!(
        e.message.starts_with("config: invalid config.json: "),
        "{e}"
    );
}

#[test]
fn merge_rules() {
    // A map entry replaces the default entry wholesale (Go decodes into a
    // fresh zero value): binary is gone.
    let cfg = parse(br#"{"providers":{"claude":{"kind":"claude","args":["--x"]}}}"#).unwrap();
    assert_eq!(cfg.providers["claude"].binary, "");
    assert_eq!(cfg.providers["claude"].args, ["--x"]);
    assert_eq!(cfg.providers["codex"].binary, "codex");
    // Struct fields override individually; null is a no-op.
    let cfg = parse(
        br#"{"retention":{"keep_backups":2,"artifact_days":null},"allow_same_provider":true}"#,
    )
    .unwrap();
    assert_eq!(cfg.retention.keep_backups, 2);
    assert_eq!(cfg.retention.artifact_days, 0);
    assert!(cfg.allow_same_provider);
    let cfg = parse(br#"{"limits":null}"#).unwrap();
    assert_eq!(cfg.limits, Config::default().limits);
    // A null map clears it.
    let cfg = parse(br#"{"verification_envs":null}"#).unwrap();
    assert!(cfg.verification_envs.is_empty());
    assert!(
        cfg.validate()
            .unwrap_err()
            .message
            .contains(r#"a "default" environment is required"#)
    );

    for (bad, want) in [
        (
            &br#"{"limits":{"max_review_cycles":1,"bogus":2}}"#[..],
            r#"unknown field "limits.bogus""#,
        ),
        (br#"{"limits":{"bogus":null}}"#, "bogus"),
        (br#"{"wat":null}"#, "wat"),
        (
            br#"{"providers":{"x":{"kind":"claude","flavour":"y"}}}"#,
            "flavour",
        ),
        (
            br#"{"providers":{"x":{"kind":"gemini"}}}"#,
            r#"unknown provider kind "gemini""#,
        ),
        (
            br#"{"roles":{"tester":{"selection":"sometimes","profiles":[]}}}"#,
            r#"unknown selection "sometimes""#,
        ),
        (
            br#"{"roles":{"wizard":{"selection":"fixed","profiles":[]}}}"#,
            r#"unknown persona "wizard""#,
        ),
        (
            br#"{"limits":{"job_timeout":"10 minutes"}}"#,
            "unknown unit",
        ),
        (br#"{"limits":{"job_timeout":"x"}}"#, "invalid duration"),
        (br#"{} {}"#, "trailing"),
        (br#"[]"#, "expected a JSON object"),
    ] {
        let e = parse(bad).unwrap_err();
        assert_eq!(e.code, Code::Invalid);
        assert!(
            e.message.contains(want),
            "{}: {e}",
            String::from_utf8_lossy(bad)
        );
    }
}

#[test]
fn save_round_trip() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("new");
    let mut cfg = Config::default();
    cfg.limits.max_plan_rounds = 7;
    save(&dir, &cfg).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(config_path(&dir))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let text = std::fs::read_to_string(config_path(&dir)).unwrap();
    assert!(
        text.starts_with("{\n  \"providers\""),
        "two-space indent: {text}"
    );
    assert!(text.ends_with("}\n"));
    let got = load(&dir).unwrap();
    assert_eq!(got.limits.max_plan_rounds, 7);
    assert_eq!(got, cfg);
}

#[test]
fn validate() {
    let mut cfg = Config::default();
    cfg.profiles.insert(
        "bad".into(),
        ModelProfile {
            provider: "nope".into(),
            ..Default::default()
        },
    );
    cfg.profiles.insert("empty".into(), ModelProfile::default());
    cfg.roles.insert(
        Persona::Tester,
        RoleConfig {
            selection: Selection::Weighted,
            profiles: vec![WeightedProfile {
                profile: "ghost".into(),
                weight: -1.0,
            }],
        },
    );
    cfg.roles.insert(Persona::User, RoleConfig::fixed("claude"));
    cfg.roles.remove(&Persona::Planner);
    cfg.limits.max_concurrent_jobs = 0;
    cfg.limits.max_objective_cost_usd = -1.0;
    cfg.limits.retry_backoff_base = Duration::ZERO;
    cfg.retention.keep_backups = -1;
    let e = cfg.validate().unwrap_err();
    assert_eq!(e.code, Code::Invalid);
    for want in [
        r#"profile "bad": provider "nope" does not exist"#,
        r#"profile "empty": provider is required"#,
        r#"role "planner": not configured"#,
        r#"role "tester": profile "ghost" does not exist"#,
        r#"role "tester": profile "ghost": weight must be >= 0"#,
        r#"role "user": unknown persona"#,
        "limits.max_concurrent_jobs must be > 0",
        "limits.max_objective_cost_usd must be >= 0",
        "limits.retry_backoff_base must be > 0",
        "retention.keep_backups must be >= 0",
    ] {
        assert!(e.message.contains(want), "missing {want:?} in {e}");
    }
    assert!(e.message.starts_with("config: "));

    let mut none = Config::default();
    none.providers.clear();
    assert!(
        none.validate()
            .unwrap_err()
            .message
            .contains("no providers configured")
    );
    let mut empty_role = Config::default();
    empty_role.roles.insert(
        Persona::Reviewer,
        RoleConfig {
            selection: Selection::Random,
            profiles: vec![],
        },
    );
    assert!(
        empty_role
            .validate()
            .unwrap_err()
            .message
            .contains(r#"role "reviewer": at least one profile is required"#)
    );
    let mut neg = Config::default();
    neg.limits.lease_duration = Duration::from_secs(-1);
    assert!(
        neg.validate()
            .unwrap_err()
            .message
            .contains("limits.lease_duration must be > 0")
    );
}

#[test]
fn resolve() {
    let cfg = Config::default();
    let ov = ConfigOverrides {
        roles: BTreeMap::from([(Persona::Implementer, RoleConfig::fixed("codex"))]),
        limits: Some(Limits {
            max_review_cycles: 1,
            job_timeout: Duration::from_mins(1),
            retry_backoff_base: Duration::from_millis(10),
            ..Default::default()
        }),
        verification_env: String::new(),
    };
    let got = cfg.resolve(Some(&ov));
    assert_eq!(got.roles[&Persona::Implementer].selection, Selection::Fixed);
    assert_eq!(got.limits.max_review_cycles, 1);
    assert_eq!(got.limits.max_design_rounds, 4);
    assert_eq!(got.limits.job_timeout, Duration::from_mins(1));
    assert_eq!(got.limits.retry_backoff_base, Duration::from_millis(10));
    assert_eq!(got.limits.retry_backoff_max, Duration::from_mins(5));
    assert_eq!(
        cfg.roles[&Persona::Implementer].selection,
        Selection::Random,
        "input mutated"
    );
    assert_eq!(cfg.limits.max_review_cycles, 4, "input mutated");
    assert_eq!(cfg.resolve(None), cfg);
    cfg.validate_overrides(Some(&ov)).unwrap();
    cfg.validate_overrides(None).unwrap();
    assert_eq!(verification_env_name(None), "default");
    assert_eq!(verification_env_name(Some(&ov)), "default");
    let ci = ConfigOverrides {
        verification_env: "ci".into(),
        ..Default::default()
    };
    assert_eq!(verification_env_name(Some(&ci)), "ci");
}

#[test]
fn validate_overrides() {
    let cfg = Config::default();
    let ov = ConfigOverrides {
        roles: BTreeMap::from([(Persona::Reviewer, RoleConfig::fixed("ghost"))]),
        limits: Some(Limits {
            max_plan_rounds: -1,
            ..Default::default()
        }),
        verification_env: "ci".into(),
    };
    let e = cfg.validate_overrides(Some(&ov)).unwrap_err();
    assert_eq!(
        e.message,
        r#"config overrides: overrides.limits.max_plan_rounds must be > 0; role "reviewer": profile "ghost" does not exist; verification_env "ci" does not exist"#
    );
}

#[test]
fn overrides_cannot_set_service_wide_concurrency_limits() {
    let cfg = Config::default();
    let ov = ConfigOverrides {
        limits: Some(Limits {
            max_concurrent_jobs: 10,
            max_concurrent_provider: 5,
            max_attempts_per_job: 7,
            ..Default::default()
        }),
        ..Default::default()
    };
    let e = cfg.validate_overrides(Some(&ov)).unwrap_err();
    assert_eq!(e.code, Code::Invalid);
    assert_eq!(
        e.message,
        "config overrides: overrides.limits.max_concurrent_jobs is a service-wide limit; set it in config.json, not per objective; overrides.limits.max_concurrent_per_provider is a service-wide limit; set it in config.json, not per objective"
    );
    // Resolving ignores them (a stored override cannot raise them).
    let got = cfg.resolve(Some(&ov));
    assert_eq!(got.limits.max_concurrent_jobs, 3);
    assert_eq!(got.limits.max_concurrent_provider, 2);
    assert_eq!(got.limits.max_attempts_per_job, 7);
}

#[test]
fn retry_backoff() {
    let l = Config::default().limits;
    assert_eq!(l.retry_backoff(1), Duration::from_secs(15));
    assert_eq!(l.retry_backoff(2), Duration::from_secs(30));
    assert_eq!(l.retry_backoff(3), Duration::from_secs(60));
    assert_eq!(l.retry_backoff(6), Duration::from_mins(5));
    assert_eq!(l.retry_backoff(100), Duration::from_mins(5));
}

#[test]
fn endpoint_and_user_token_files() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("data");
    assert_eq!(read_endpoint(&dir).unwrap_err().code, Code::NotFound);
    let ep = Endpoint {
        url: "http://127.0.0.1:4000/mcp".into(),
        pid: 42,
        instance_key: "k".into(),
    };
    write_endpoint(&dir, &ep).unwrap();
    assert_eq!(read_endpoint(&dir).unwrap(), ep);
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(endpoint_file(&dir)).unwrap()).unwrap();
    assert_eq!(
        raw,
        json!({"url": "http://127.0.0.1:4000/mcp", "pid": 42, "instance_key": "k"})
    );
    // An endpoint file from an older build has no instance key.
    std::fs::write(
        endpoint_file(&dir),
        br#"{"url": "http://127.0.0.1:4000/mcp", "pid": 42}"#,
    )
    .unwrap();
    assert_eq!(read_endpoint(&dir).unwrap().instance_key, "");
    // The proof depends on key and nonce and does not contain the key.
    let p = instance_proof("k", "n1");
    assert_eq!(p.len(), 64);
    assert_ne!(p, instance_proof("k", "n2"));
    assert_ne!(p, instance_proof("k2", "n1"));
    remove_endpoint(&dir).unwrap();
    remove_endpoint(&dir).unwrap();
    assert_eq!(read_endpoint(&dir).unwrap_err().code, Code::NotFound);

    assert_eq!(read_user_token(&dir).unwrap_err().code, Code::NotFound);
    let t = ensure_user_token(&dir).unwrap();
    assert_eq!(t.len(), 64);
    assert_eq!(ensure_user_token(&dir).unwrap(), t);
    assert_eq!(read_user_token(&dir).unwrap(), t);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(user_token_file(&dir))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
