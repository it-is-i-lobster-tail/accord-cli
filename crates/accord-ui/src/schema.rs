//! JSON Schemas of the plan, selector and projects files (docs/PLANS.md),
//! served by [`MemoryBackend`](crate::MemoryBackend).

use serde_json::{Value, json};

fn str_list() -> Value {
    json!({ "type": "array", "items": { "type": "string", "minLength": 1 } })
}

fn difficulty() -> Value {
    json!({ "enum": ["trivial", "small", "medium", "large"] })
}

fn on_no_accord() -> Value {
    json!({ "enum": ["ask_human", "fail", "accept"] })
}

fn builtin_kinds() -> Value {
    json!(crate::validate::KINDS)
}

/// Built-in handoff items, or the id of an earlier phase of a custom
/// `document` kind.
fn handoff() -> Value {
    json!({
        "type": "array",
        "items": {
            "anyOf": [
                { "enum": crate::validate::HANDOFF },
                { "type": "string", "pattern": "^[a-z0-9][a-z0-9_-]{0,63}$" }
            ]
        }
    })
}

/// The plan file.
pub fn plan() -> Value {
    let profile = json!({
        "description": "A profile name, a list (deterministic pick), \"ask\", or a map by difficulty with `default` as fallback.",
        "oneOf": [
            { "type": "string" },
            { "type": "array", "items": { "type": "string" }, "minItems": 1 },
            {
                "type": "object",
                "required": ["default"],
                "additionalProperties": false,
                "properties": {
                    "default": { "type": "string" },
                    "trivial": { "type": "string" },
                    "small": { "type": "string" },
                    "medium": { "type": "string" },
                    "large": { "type": "string" }
                }
            }
        ]
    });
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Accord plan",
        "type": "object",
        "required": ["version", "name", "phases"],
        "additionalProperties": false,
        "properties": {
            "version": { "const": 1 },
            "name": { "type": "string", "pattern": "^[a-z0-9][a-z0-9_-]{0,63}$" },
            "description": { "type": "string" },
            "use_when": { "type": "string", "description": "Shown to apps and the selector." },
            "acceptance": { "enum": ["evidence", "user", "none"] },
            "defaults": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "questions": { "enum": ["allowed", "forbidden"] },
                    "on_attempts_exhausted": { "enum": ["ask_human", "fail"] }
                }
            },
            "kinds": {
                "type": "object",
                "description": "Custom phase kinds: name -> definition. Phases use them like built-in kinds.",
                "propertyNames": { "pattern": "^[a-z0-9][a-z0-9_-]{0,63}$", "not": { "enum": builtin_kinds() } },
                "additionalProperties": {
                    "type": "object",
                    "required": ["produces", "instructions"],
                    "additionalProperties": false,
                    "properties": {
                        "description": { "type": "string" },
                        "produces": { "enum": ["document", "changes"] },
                        "instructions": { "type": "string", "minLength": 1 },
                        "check_instructions": { "type": "string" },
                        "network": { "type": "boolean" }
                    }
                }
            },
            "agents": {
                "type": "object",
                "additionalProperties": {
                    "type": "object",
                    "required": ["profile"],
                    "additionalProperties": false,
                    "properties": {
                        "description": { "type": "string" },
                        "instructions": { "type": "string" },
                        "profile": profile,
                        "tools": str_list(),
                        "tools_deny": str_list(),
                        "skills": str_list(),
                        "network": { "type": "boolean" }
                    }
                }
            },
            "phases": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "required": ["id", "kind", "agent"],
                    "additionalProperties": false,
                    "properties": {
                        "id": { "type": "string" },
                        "kind": {
                            "description": "A built-in kind or a kind defined under `kinds`.",
                            "anyOf": [
                                { "enum": builtin_kinds() },
                                { "type": "string", "pattern": "^[a-z0-9][a-z0-9_-]{0,63}$" }
                            ]
                        },
                        "agent": { "type": "string" },
                        "optional": { "type": "boolean" },
                        "handoff": handoff(),
                        "check": {
                            "type": "object",
                            "required": ["agent"],
                            "additionalProperties": false,
                            "properties": {
                                "agent": { "type": "string" },
                                "independent_provider": { "type": "boolean" },
                                "max_rounds": { "type": "integer", "minimum": 1 },
                                "on_no_accord": on_no_accord(),
                                "tools": str_list(),
                                "tools_deny": str_list(),
                                "handoff": handoff()
                            }
                        },
                        "human": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": { "approve": { "type": "boolean" } }
                        },
                        "tools": str_list(),
                        "tools_deny": str_list(),
                        "skills": str_list(),
                        "max_correction_rounds": { "type": "integer", "minimum": 1 },
                        "on_no_accord": on_no_accord()
                    }
                }
            }
        }
    })
}

fn selector_properties() -> Value {
    json!({
        "mode": { "enum": ["agent", "fixed", "ask"] },
        "default_plan": { "type": "string" },
        "default_difficulty": difficulty(),
        "agent": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "profile": { "type": "string" },
                "instructions": { "type": "string" }
            }
        },
        "confirm": { "enum": ["never", "always", "large"] },
        "agent_levels": { "type": "boolean" },
        "may_skip_optional": { "type": "boolean" },
        "rules": {
            "type": "object",
            "propertyNames": difficulty(),
            "additionalProperties": {
                "type": "object",
                "required": ["plan"],
                "additionalProperties": false,
                "properties": { "plan": { "type": "string" }, "skip": str_list() }
            }
        }
    })
}

/// `selector.yaml`.
pub fn selector() -> Value {
    let mut props = selector_properties();
    props["version"] = json!({ "const": 1 });
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Accord selector",
        "type": "object",
        "required": ["version"],
        "additionalProperties": false,
        "properties": props
    })
}

/// `projects.yaml`.
pub fn projects() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Accord projects",
        "type": "object",
        "required": ["version"],
        "additionalProperties": false,
        "properties": {
            "version": { "const": 1 },
            "projects": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["name", "repo"],
                    "additionalProperties": false,
                    "properties": {
                        "name": { "type": "string" },
                        "repo": { "type": "string" },
                        "plan": { "type": "string" },
                        "difficulty": difficulty(),
                        "skip_phases": str_list(),
                        "selector": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": selector_properties()
                        },
                        "notes": { "type": "string" }
                    }
                }
            }
        }
    })
}
