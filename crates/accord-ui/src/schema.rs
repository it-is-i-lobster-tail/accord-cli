//! JSON Schemas of the plan, selector and projects files (docs/PLANS.md),
//! served by [`MemoryBackend`](crate::MemoryBackend).

use serde_json::{Value, json};

fn str_list() -> Value {
    json!({ "type": "array", "items": { "type": "string", "minLength": 1 } })
}

fn difficulty() -> Value {
    json!({ "enum": ["trivial", "small", "medium", "large"] })
}

/// One step or an ordered list of steps.
fn on_no_accord() -> Value {
    let step = json!({
        "oneOf": [
            { "enum": ["ask_human", "fail", "accept"] },
            {
                "type": "object",
                "required": ["consult"],
                "additionalProperties": false,
                "properties": { "consult": { "type": "string", "description": "An earlier phase id, or `manager` (needs rule_disputes)." } }
            }
        ]
    });
    json!({ "oneOf": [step.clone(), { "type": "array", "minItems": 1, "items": step }] })
}

/// A field declaration (nesting is checked by the server).
fn field() -> Value {
    json!({
        "type": "object",
        "required": ["type"],
        "additionalProperties": false,
        "properties": {
            "type": { "enum": crate::fields::FIELD_TYPES },
            "required": { "type": "boolean" },
            "description": { "type": "string" },
            "values": str_list(),
            "min": { "type": "number" },
            "max": { "type": "number" },
            "max_len": { "type": "integer", "minimum": 1 },
            "pattern": { "type": "string", "maxLength": 512 },
            "exists": { "type": "boolean" },
            "of": { "description": "A type name or a field declaration." },
            "min_items": { "type": "integer", "minimum": 0 },
            "max_items": { "type": "integer", "minimum": 0 },
            "fields": { "type": "object" }
        }
    })
}

fn talk_to() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "phase": { "type": "string", "description": "An earlier phase." },
                "human": { "const": true },
                "when": { "enum": ["anytime", "no_accord"] },
                "max": { "type": "integer", "minimum": 1 }
            }
        }
    })
}

fn human() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "approve": { "oneOf": [{ "type": "boolean" }, { "enum": ["never", "always", "when"] }] },
            "when": {
                "type": "array",
                "items": {
                    "type": "object",
                    "minProperties": 1,
                    "maxProperties": 1,
                    "additionalProperties": false,
                    "properties": {
                        "difficulty": { "type": "array", "items": difficulty() },
                        "output": { "type": "object", "description": "Declared scalar outputs of this phase -> a value or a list of values." },
                        "rounds_over": { "type": "integer", "minimum": 0 },
                        "consulted": { "const": true }
                    }
                }
            }
        }
    })
}

fn manager() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "enabled": { "type": "boolean" },
            "agent": { "type": "string" },
            "can": {
                "type": "array",
                "items": {
                    "oneOf": [
                        { "enum": crate::validate::ABILITIES },
                        {
                            "type": "object",
                            "required": ["approve_phases"],
                            "additionalProperties": false,
                            "properties": { "approve_phases": str_list() }
                        }
                    ]
                }
            },
            "max_turns": { "type": "integer", "minimum": 1 }
        }
    })
}

fn builtin_kinds() -> Value {
    json!(crate::validate::KINDS)
}

/// Built-in items, earlier phase ids or `<phase id>.<field>`.
fn handoff() -> Value {
    json!({
        "type": "array",
        "items": {
            "anyOf": [
                { "enum": crate::validate::HANDOFF },
                { "type": "string", "pattern": "^[a-z0-9][a-z0-9_-]{0,63}(\\.[a-z0-9][a-z0-9_-]{0,63})?$" }
            ]
        }
    })
}

/// One entry of `phases`.
fn phase() -> Value {
    json!({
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
            "inputs": handoff(),
            "outputs": { "type": "object", "additionalProperties": field() },
            "talk_to": talk_to(),
            "questions": { "enum": ["allowed", "forbidden"] },
            "on_attempts_exhausted": { "enum": ["ask_human", "fail"] },
            "max_interface_requests": { "type": "integer", "minimum": 0 },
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
                    "handoff": handoff(),
                    "inputs": handoff()
                }
            },
            "human": human(),
            "tools": str_list(),
            "tools_deny": str_list(),
            "skills": str_list(),
            "max_correction_rounds": { "type": "integer", "minimum": 1 },
            "on_no_accord": on_no_accord()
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
                    "on_attempts_exhausted": { "enum": ["ask_human", "fail"] },
                    "max_interface_requests": { "type": "integer", "minimum": 0 }
                }
            },
            "manager": manager(),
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
                "items": phase()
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
