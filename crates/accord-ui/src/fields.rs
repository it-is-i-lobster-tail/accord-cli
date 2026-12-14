//! Typed phase data for the stand-in validator (docs/PLANS.md, "Data passed
//! between phases"): the field types, the fields each kind publishes itself
//! and a structural check of field declarations. Values are validated by
//! the real backend (accord-plan), never here.

use serde_json::{Map, Value, json};

/// The field types, in the order the editor offers them.
pub const FIELD_TYPES: [&str; 15] = [
    "str",
    "text",
    "bool",
    "int",
    "float",
    "enum",
    "url",
    "file-path",
    "repo-name",
    "branch-name",
    "worktree-name",
    "commit",
    "pr",
    "list",
    "object",
];

/// Types a `human.when` output condition can test.
pub fn is_scalar(ty: &str) -> bool {
    !matches!(ty, "text" | "pr" | "list" | "object")
}

/// The deepest nesting of `list` / `object` declarations.
pub const MAX_DEPTH: usize = 8;

const KEYS: [&str; 13] = [
    "type",
    "required",
    "description",
    "values",
    "min",
    "max",
    "max_len",
    "pattern",
    "exists",
    "of",
    "min_items",
    "max_items",
    "fields",
];

fn f(ty: &str, description: &str) -> Value {
    if description.is_empty() {
        json!({ "type": ty })
    } else {
        json!({ "type": ty, "description": description })
    }
}

fn code_outputs() -> Value {
    json!({
        "scope": "task",
        "fields": {
            "branch": f("branch-name", "The task branch."),
            "worktree": f("worktree-name", "The task worktree."),
            "base": f("commit", "The commit the task started from."),
            "head": f("commit", "The task's approved commit."),
            "files": { "type": "list", "of": "file-path", "description": "Files the commit changes." }
        }
    })
}

/// What each kind publishes itself, in the shape of
/// [`Schemas::builtin_outputs`](crate::Schemas::builtin_outputs).
pub fn builtin_outputs() -> Value {
    json!({
        "kinds": {
            "research": { "scope": "phase", "fields": {
                "brief": { "type": "object", "fields": { "summary": {"type": "text"}, "body": {"type": "text"} },
                           "description": "The accepted research brief." }
            }},
            "design": { "scope": "phase", "fields": {
                "baseline": { "type": "object", "fields": { "round": {"type": "int"}, "sections": {"type": "list", "of": "str"} },
                              "description": "The approved design baseline: its round and pinned sections." }
            }},
            "breakdown": { "scope": "phase", "fields": {
                "tasks": { "type": "list", "of": { "type": "object", "fields": {
                    "id": {"type": "str"}, "title": {"type": "str"},
                    "criteria": {"type": "list", "of": "str"}, "deps": {"type": "list", "of": "str"} } },
                    "description": "The task records of the approved work plan." }
            }},
            "implement": code_outputs(),
            "integrate": { "scope": "phase", "fields": {
                "branch": f("branch-name", "The integration branch."),
                "head": f("commit", "The integration candidate."),
                "merged": { "type": "list", "of": "commit", "description": "Task commits merged." }
            }},
            "verify": { "scope": "criterion", "fields": {
                "result": { "type": "enum", "values": ["pass", "fail"] },
                "command": f("str", "The command that produced the evidence."),
                "exit_code": { "type": "int" }
            }}
        },
        "produces": {
            "document": { "scope": "phase", "fields": {
                "title": {"type": "str"}, "summary": {"type": "text"}, "body": {"type": "text"}
            }},
            "changes": code_outputs()
        }
    })
}

/// The built-in fields of a phase: of its built-in `kind`, else of what its
/// custom kind `produces`.
pub fn builtin_fields(kind: &str, produces: Option<&str>) -> (String, Map<String, Value>) {
    let all = builtin_outputs();
    let entry = match produces {
        Some(p) => all.get("produces").and_then(|m| m.get(p)),
        None => all.get("kinds").and_then(|m| m.get(kind)),
    };
    let scope = entry
        .and_then(|e| e.get("scope"))
        .and_then(Value::as_str)
        .unwrap_or("phase")
        .to_owned();
    let fields = entry
        .and_then(|e| e.get("fields"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    (scope, fields)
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
    check_at(v, path, 1, false, out);
}

fn at(path: &str, key: &str) -> String {
    format!("{path}.{key}")
}

fn check_at(v: &Value, path: &str, depth: usize, item: bool, out: &mut Vec<(String, String)>) {
    if depth > MAX_DEPTH {
        out.push((
            path.to_owned(),
            format!("fields nest deeper than {MAX_DEPTH} levels"),
        ));
        return;
    }
    let m = match v {
        Value::String(s) if item => {
            if !FIELD_TYPES.contains(&s.as_str()) {
                out.push((path.to_owned(), unknown_type(s)));
            } else if matches!(s.as_str(), "enum" | "list" | "object") {
                out.push((
                    path.to_owned(),
                    format!("a bare `{s}` needs its settings; write a declaration"),
                ));
            }
            return;
        }
        Value::Object(m) => m,
        _ => {
            out.push((
                path.to_owned(),
                "expected a field declaration such as {type: str}".to_owned(),
            ));
            return;
        }
    };
    for k in m.keys() {
        if !KEYS.contains(&k.as_str()) {
            out.push((at(path, k), format!("unknown field `{k}`")));
        }
    }
    let Some(ty) = m.get("type") else {
        out.push((at(path, "type"), "`type` is required".to_owned()));
        return;
    };
    let Some(ty) = ty.as_str().filter(|t| FIELD_TYPES.contains(t)) else {
        out.push((at(path, "type"), unknown_type(&ty.to_string())));
        return;
    };
    let misplaced = |key: &str, applies: &str, out: &mut Vec<(String, String)>| {
        out.push((
            at(path, key),
            format!("{key} applies only to {applies}, not to {ty}"),
        ));
    };
    if let Some(r) = m.get("required") {
        if !r.is_boolean() {
            out.push((at(path, "required"), "expected true or false".to_owned()));
        } else if item && r == &Value::Bool(false) {
            out.push((
                at(path, "required"),
                "list items cannot be optional".to_owned(),
            ));
        }
    }
    if let Some(d) = m.get("description")
        && !d.is_string()
    {
        out.push((at(path, "description"), "expected a string".to_owned()));
    }
    match (m.get("values"), ty) {
        (Some(Value::Array(vals)), "enum") => {
            if vals.is_empty() {
                out.push((
                    at(path, "values"),
                    "an enum needs at least one value".to_owned(),
                ));
            }
            let mut seen = std::collections::BTreeSet::new();
            for (i, val) in vals.iter().enumerate() {
                let p = format!("{}[{i}]", at(path, "values"));
                match val.as_str() {
                    Some(s) if !s.trim().is_empty() && !s.contains('\n') => {
                        if !seen.insert(s) {
                            out.push((p, format!("value {s:?} is listed twice")));
                        }
                    }
                    _ => out.push((p, "an enum value must be one non-empty line".to_owned())),
                }
            }
        }
        (Some(_), "enum") => out.push((at(path, "values"), "expected a list".to_owned())),
        (None, "enum") => out.push((at(path, "values"), "an enum needs values".to_owned())),
        (Some(_), _) => misplaced("values", "enum", out),
        (None, _) => {}
    }
    let numeric = matches!(ty, "int" | "float");
    for key in ["min", "max"] {
        match m.get(key) {
            None => {}
            Some(_) if !numeric => misplaced(key, "int and float", out),
            Some(Value::Number(n)) => {
                if ty == "int" && !(n.is_i64() || n.is_u64()) {
                    out.push((at(path, key), format!("{key} of an int must be an integer")));
                }
            }
            Some(_) => out.push((at(path, key), "expected a number".to_owned())),
        }
    }
    if numeric
        && let (Some(a), Some(b)) = (
            m.get("min").and_then(Value::as_f64),
            m.get("max").and_then(Value::as_f64),
        )
        && a > b
    {
        out.push((at(path, "min"), "min is greater than max".to_owned()));
    }
    match m.get("max_len") {
        None => {}
        Some(_) if !matches!(ty, "str" | "text") => misplaced("max_len", "str and text", out),
        Some(v) if v.as_u64().is_some_and(|n| n >= 1) => {}
        Some(_) => out.push((
            at(path, "max_len"),
            "max_len must be a whole number of at least 1".to_owned(),
        )),
    }
    match m.get("pattern") {
        None => {}
        Some(_) if ty != "str" => misplaced("pattern", "str", out),
        Some(Value::String(p)) if p.len() > 512 => {
            out.push((
                at(path, "pattern"),
                "a pattern is at most 512 bytes".to_owned(),
            ));
        }
        Some(Value::String(_)) => {}
        Some(_) => out.push((at(path, "pattern"), "expected a string".to_owned())),
    }
    match m.get("exists") {
        None => {}
        Some(_) if ty != "file-path" => misplaced("exists", "file-path", out),
        Some(Value::Bool(_)) => {}
        Some(_) => out.push((at(path, "exists"), "expected true or false".to_owned())),
    }
    match (m.get("of"), ty) {
        (Some(of), "list") => check_at(of, &at(path, "of"), depth + 1, true, out),
        (None, "list") => out.push((at(path, "of"), "a list needs an item type (of)".to_owned())),
        (Some(_), _) => misplaced("of", "list", out),
        (None, _) => {}
    }
    for key in ["min_items", "max_items"] {
        match m.get(key) {
            None => {}
            Some(_) if ty != "list" => misplaced(key, "list", out),
            Some(v) if v.as_u64().is_some() => {}
            Some(_) => out.push((at(path, key), "expected a whole number".to_owned())),
        }
    }
    if let (Some(a), Some(b)) = (
        m.get("min_items").and_then(Value::as_u64),
        m.get("max_items").and_then(Value::as_u64),
    ) && a > b
    {
        out.push((
            at(path, "min_items"),
            "min_items is greater than max_items".to_owned(),
        ));
    }
    match (m.get("fields"), ty) {
        (Some(Value::Object(fields)), "object") => {
            if fields.is_empty() {
                out.push((
                    at(path, "fields"),
                    "an object needs at least one field".to_owned(),
                ));
            }
            for (name, fv) in fields {
                let p = at(&at(path, "fields"), name);
                if !crate::server::valid_name(name) {
                    out.push((
                        p.clone(),
                        "use lowercase letters, digits, '-' and '_'".to_owned(),
                    ));
                }
                check_at(fv, &p, depth + 1, false, out);
            }
        }
        (Some(_), "object") => out.push((at(path, "fields"), "expected a mapping".to_owned())),
        (None, "object") => out.push((at(path, "fields"), "an object needs fields".to_owned())),
        (Some(_), _) => misplaced("fields", "object", out),
        (None, _) => {}
    }
}

fn unknown_type(t: &str) -> String {
    format!(
        "unknown field type {t}; use one of {}",
        FIELD_TYPES.join(", ")
    )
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
