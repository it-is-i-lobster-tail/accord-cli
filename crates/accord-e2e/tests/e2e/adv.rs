//! Helpers of the adversarial contract tests (data flow, interface
//! requests, consultation chains, tickets, the manager): plan snippets,
//! scripted probes and readers of what the fake workers recorded.

use accord_e2e::scenario::{RawCall, RawOutcome, TraceLine};
use serde_json::{Value, json};

use crate::harness::*;

/// The `agents` of the plans of these tests: every agent is on the default
/// profiles (`claude`, `codex`), so a list means a deterministic pick.
pub const AGENTS: &str = r#"
agents:
  architect: {description: Owns the design., profile: claude}
  challenger: {description: Challenges the design., profile: [claude, codex]}
  researcher: {description: Researches., profile: claude}
  security: {description: Writes the threat model., profile: codex}
  writer: {description: Writes the notes., profile: claude}
  checker: {description: Checks documents., profile: [claude, codex]}
  planner: {description: Breaks the design down., profile: claude}
  implementer: {description: Implements tasks., profile: [claude, codex]}
  reviewer: {description: Reviews tasks., profile: [claude, codex]}
  integrator: {description: Builds the candidate., profile: claude}
  tester: {description: Tests the candidate., profile: [claude, codex]}
  manager: {description: Manages., profile: claude}
"#;

/// A raw call probing the contract just before the terminal call of the
/// `phase` job `job`.
pub fn probe(name: &str, job: &str, phase: &str, tool: &str, args: Value) -> RawCall {
    RawCall {
        name: name.into(),
        job: job.into(),
        phase: phase.into(),
        run: 0,
        tool: tool.into(),
        args,
    }
}

/// Arguments of `accord_submit_output` carrying `data`.
pub fn doc(data: Value) -> Value {
    json!({"title": "probe", "summary": "probe", "body": "probe body", "data": data})
}

/// The outcome named `name` of a trace line.
pub fn raw<'a>(t: &'a TraceLine, name: &str) -> Option<&'a RawOutcome> {
    t.raw.iter().find(|r| r.name == name)
}

/// The JSON object a prompt carries under "## Inputs" (`{"inputs": ...}`).
pub fn prompt_inputs(prompt: &str) -> Value {
    let Some(i) = prompt.find("## Inputs") else {
        return Value::Null;
    };
    let rest = &prompt[i..];
    let Some(a) = rest.find("```json\n") else {
        return Value::Null;
    };
    let body = &rest[a + 8..];
    let Some(b) = body.find("\n```") else {
        return Value::Null;
    };
    serde_json::from_str::<Value>(&body[..b])
        .map(|v| v["inputs"].clone())
        .unwrap_or(Value::Null)
}

/// The check-in `inputs` a trace recorded.
pub fn trace_inputs(t: &TraceLine) -> Value {
    serde_json::from_str(&t.inputs).unwrap_or(Value::Null)
}

/// Completed runs of a custom job of phase `phase` (document authors).
pub fn custom_runs(e: &Env, phase: &str) -> Vec<TraceLine> {
    e.trace_for("custom")
        .into_iter()
        .filter(|t| t.result.contains(&format!("phase={phase};")))
        .collect()
}

/// What phase `phase` published (the overview's `published`).
pub fn published(e: &Env, phase: &str) -> Value {
    let ov = e.overview();
    ov["published"][phase].clone()
}
