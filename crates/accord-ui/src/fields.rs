//! The plan engine's field declarations in the editor's JSON format.

use accord_plan::{BuiltinOutputs, FieldSpec, FieldType, PhaseKind, Produces};
use serde_json::{Map, Value, json};

/// The field types, in the order the editor offers them.
pub const FIELD_TYPES: &[&str] = FieldType::STRS;
pub use accord_plan::fields::MAX_FIELD_DEPTH as MAX_DEPTH;

/// Types a `human.when` output condition can test.
pub fn is_scalar(ty: &str) -> bool {
    ty.parse::<FieldType>().is_ok_and(FieldType::is_scalar)
}

fn builtin_json(b: BuiltinOutputs) -> Value {
    json!({ "scope": b.scope, "fields": b.fields })
}

/// The built-in output declarations of all phase kinds.
pub fn builtin_outputs() -> Value {
    let kinds: Map<_, _> = PhaseKind::ALL
        .iter()
        .map(|k| {
            (
                k.to_string(),
                builtin_json(accord_plan::builtin_outputs(*k)),
            )
        })
        .collect();
    let produces: Map<_, _> = Produces::ALL
        .iter()
        .map(|p| {
            (
                p.to_string(),
                builtin_json(accord_plan::custom_builtin_outputs(*p)),
            )
        })
        .collect();
    json!({ "kinds": kinds, "produces": produces })
}

/// The output scope and built-in fields of a single kind.
pub fn builtin_fields(kind: &str, produces: Option<&str>) -> (String, Map<String, Value>) {
    let builtin = match produces {
        Some(p) => p.parse().ok().map(accord_plan::custom_builtin_outputs),
        None => kind.parse().ok().map(accord_plan::builtin_outputs),
    }
    .unwrap_or_default();
    (
        builtin.scope.to_string(),
        builtin
            .fields
            .into_iter()
            .map(|(k, field)| (k, json!(field)))
            .collect(),
    )
}

/// The type of a declaration: `{type: x}` or, inside `of`, a bare name.
pub fn type_of(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s),
        Value::Object(m) => m.get("type").and_then(Value::as_str),
        _ => None,
    }
}

/// Problems of one field declaration at `path` (structure only):
/// `(path, message)`.
pub fn check(v: &Value, path: &str, out: &mut Vec<(String, String)>) {
    out.extend(
        FieldSpec::check_declaration(v, path)
            .into_iter()
            .map(|p| (p.path, p.message)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problems(v: Value) -> Vec<String> {
        let mut out = Vec::new();
        check(&v, "f", &mut out);
        out.into_iter().map(|(p, _)| p).collect()
    }

    #[test]
    fn declarations() {
        assert!(problems(json!({"type": "enum", "values": ["a", "b"]})).is_empty());
        assert!(problems(json!({"type": "list", "of": "file-path", "max_items": 3})).is_empty());
        assert!(
            problems(json!({"type": "object", "fields": {"a": {"type": "int", "min": 0}}}))
                .is_empty()
        );
        assert_eq!(problems(json!({"type": "enum"})), ["f.values"]);
        assert_eq!(problems(json!({"type": "str", "min": 1})), ["f.min"]);
        assert_eq!(problems(json!({"type": "list"})), ["f.of"]);
        assert_eq!(problems(json!({"type": "list", "of": "nope"})), ["f.of"]);
        assert_eq!(
            problems(json!({"type": "int", "min": 3, "max": 1})),
            ["f.min"]
        );
        assert_eq!(problems(json!({"type": "money"})), ["f.type"]);
        let (scope, fields) = builtin_fields("implement", None);
        assert_eq!(scope, "task");
        assert!(fields.contains_key("files"));
        let (scope, fields) = builtin_fields("x", Some("document"));
        assert_eq!(scope, "phase");
        assert!(fields.contains_key("body"));
    }
}
