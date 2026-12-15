//! JSON schemas shipped with the plan engine.

use serde_json::Value;

/// Plan YAML.
pub fn plan() -> Value {
    serde_json::from_str(accord_plan::PLAN_SCHEMA).expect("embedded plan schema")
}

/// Selector YAML.
pub fn selector() -> Value {
    serde_json::from_str(accord_plan::SELECTOR_SCHEMA).expect("embedded selector schema")
}

/// Projects YAML.
pub fn projects() -> Value {
    serde_json::from_str(accord_plan::PROJECTS_SCHEMA).expect("embedded projects schema")
}
