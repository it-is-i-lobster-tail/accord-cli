//! `accord-ui-dev`: serves the web editor over an in-memory demo repository.
//!
//! ```text
//! accord-ui-dev [--port N] [--token T]
//! ```
//!
//! Prints the sign-in URL (`http://127.0.0.1:N/ui/#token=T`). Built-in plans
//! are read from `crates/accord-plan/plans/*.yaml` when that directory has
//! them, otherwise this crate's demo plans are used.

use std::{collections::BTreeMap, net::SocketAddr, path::PathBuf, process::ExitCode, sync::Arc};

use accord_ui::{MemoryBackend, ProfileInfo, UiAuth, router, validate};
use rand::RngCore;
use serde_json::Value;

struct Args {
    port: u16,
    token: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        port: 7310,
        token: std::env::var("ACCORD_UI_TOKEN").ok(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--port" => {
                let v = it.next().ok_or("--port needs a value")?;
                args.port = v.parse().map_err(|_| format!("bad port {v:?}"))?;
            }
            "--token" => args.token = Some(it.next().ok_or("--token needs a value")?),
            "-h" | "--help" => {
                return Err("usage: accord-ui-dev [--port N] [--token T]".into());
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(args)
}

/// Built-in plans from accord-plan's directory, if it has all four.
fn builtins_from_accord_plan() -> Option<BTreeMap<String, String>> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../accord-plan/plans");
    let mut out = BTreeMap::new();
    for name in ["full", "standard", "quick", "planning"] {
        let yaml = std::fs::read_to_string(dir.join(format!("{name}.yaml"))).ok()?;
        out.insert(name.to_owned(), yaml);
    }
    Some(out)
}

/// Profile names referenced by `plans` that are not in `profiles`.
fn add_missing_profiles(plans: &BTreeMap<String, String>, profiles: &mut Vec<ProfileInfo>) {
    let mut names = Vec::new();
    for yaml in plans.values() {
        let Ok(v) = validate::parse(yaml) else {
            continue;
        };
        for agent in v
            .get("agents")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|m| m.values())
        {
            match agent.get("profile") {
                Some(Value::String(s)) => names.push(s.clone()),
                Some(Value::Array(a)) => {
                    names.extend(a.iter().filter_map(Value::as_str).map(str::to_owned));
                }
                Some(Value::Object(m)) => {
                    names.extend(m.values().filter_map(Value::as_str).map(str::to_owned));
                }
                _ => {}
            }
        }
    }
    for n in names {
        if n != "ask" && !profiles.iter().any(|p| p.name == n) {
            let provider = if n.starts_with("codex") || n.starts_with("gpt") {
                "openai"
            } else {
                "anthropic"
            };
            profiles.push(ProfileInfo {
                name: n.clone(),
                provider: provider.into(),
                model: n,
                effort: None,
            });
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let token = args.token.unwrap_or_else(|| {
        let mut bytes = [0u8; 24];
        rand::rng().fill_bytes(&mut bytes);
        hex::encode(bytes)
    });
    let mut profiles = MemoryBackend::demo_profiles();
    let builtins = match builtins_from_accord_plan() {
        Some(b) => {
            eprintln!("built-in plans: crates/accord-plan/plans");
            add_missing_profiles(&b, &mut profiles);
            b
        }
        None => {
            eprintln!("built-in plans: accord-ui demo data");
            MemoryBackend::demo_builtins()
        }
    };
    let backend = Arc::new(MemoryBackend::demo_with(builtins, profiles));
    let app = router(backend, UiAuth::single_token(token.clone(), "me"));
    let addr = SocketAddr::from(([127, 0, 0, 1], args.port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("bind {addr}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let local = listener.local_addr().unwrap_or(addr);
    println!("http://{local}/ui/#token={token}");
    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("server: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
