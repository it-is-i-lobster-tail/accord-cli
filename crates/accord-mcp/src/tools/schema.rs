//! Small JSON Schema builders for tool arguments, and a validator for the
//! subset they use (object/array/string/integer/number/boolean, `required`,
//! `enum`, `minimum`, `minItems`, closed objects).
//!
//! Every argument object is closed (`additionalProperties: false`) so a
//! model that invents an argument (say, a `commit` for `accord_submit_task`)
//! is told so instead of having it silently ignored.

use serde_json::{Map, Value, json};

/// An object schema with `props` (name → schema) and `required` names.
pub(crate) fn object(props: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let mut p = Map::new();
    for (k, v) in props {
        p.insert(k.to_owned(), v);
    }
    let mut s = json!({"type": "object", "properties": p, "additionalProperties": false});
    if !required.is_empty() {
        s["required"] = json!(required);
    }
    s
}

/// A string.
pub(crate) fn string(desc: &str) -> Value {
    json!({"type": "string", "description": desc})
}

/// A string from a closed set.
pub(crate) fn enumeration(desc: &str, values: &[&str]) -> Value {
    json!({"type": "string", "description": desc, "enum": values})
}

/// An integer `>= min`.
pub(crate) fn integer(desc: &str, min: i64) -> Value {
    json!({"type": "integer", "description": desc, "minimum": min})
}

/// An integer in `min..=max`.
pub(crate) fn integer_range(desc: &str, min: i64, max: i64) -> Value {
    json!({"type": "integer", "description": desc, "minimum": min, "maximum": max})
}

/// A boolean.
pub(crate) fn boolean(desc: &str) -> Value {
    json!({"type": "boolean", "description": desc})
}

/// An array of `items`.
pub(crate) fn array(desc: &str, items: Value) -> Value {
    json!({"type": "array", "description": desc, "items": items})
}

/// An array of at least `min` `items`.
pub(crate) fn array_min(desc: &str, items: Value, min: usize) -> Value {
    json!({"type": "array", "description": desc, "items": items, "minItems": min})
}

/// An array of strings.
pub(crate) fn strings(desc: &str) -> Value {
    array(desc, json!({"type": "string"}))
}

/// Validates `v` against `schema`. The error names the offending argument
/// path (`sections[1].key`) and says what is expected.
pub(crate) fn validate(schema: &Value, v: &Value) -> Result<(), String> {
    check(schema, v, "")
}

fn at(path: &str) -> String {
    if path.is_empty() {
        "arguments".to_owned()
    } else {
        format!("argument {path}")
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "an integer",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn check(schema: &Value, v: &Value, path: &str) -> Result<(), String> {
    let ty = schema.get("type").and_then(Value::as_str).unwrap_or("");
    match ty {
        "object" => {
            let Some(obj) = v.as_object() else {
                return Err(format!(
                    "{} must be an object, got {}",
                    at(path),
                    type_name(v)
                ));
            };
            let props = schema.get("properties").and_then(Value::as_object);
            if let Some(props) = props {
                let closed = schema
                    .get("additionalProperties")
                    .and_then(Value::as_bool)
                    .is_some_and(|b| !b);
                if closed {
                    let mut unknown: Vec<&str> = obj
                        .keys()
                        .filter(|k| !props.contains_key(k.as_str()))
                        .map(String::as_str)
                        .collect();
                    if !unknown.is_empty() {
                        unknown.sort_unstable();
                        let mut allowed: Vec<&str> = props.keys().map(String::as_str).collect();
                        allowed.sort_unstable();
                        let allowed = if allowed.is_empty() {
                            "none".to_owned()
                        } else {
                            allowed.join(", ")
                        };
                        return Err(format!(
                            "unknown argument(s) {} (allowed: {allowed})",
                            unknown
                                .iter()
                                .map(|k| join(path, k))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                }
            }
            if let Some(req) = schema.get("required").and_then(Value::as_array) {
                let missing: Vec<String> = req
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|k| match obj.get(*k) {
                        None | Some(Value::Null) => true,
                        Some(Value::String(s)) => s.trim().is_empty(),
                        Some(_) => false,
                    })
                    .map(|k| join(path, k))
                    .collect();
                if !missing.is_empty() {
                    return Err(format!(
                        "missing required argument(s): {}",
                        missing.join(", ")
                    ));
                }
            }
            if let Some(props) = props {
                for (k, sub) in props {
                    match obj.get(k) {
                        None | Some(Value::Null) => {}
                        Some(x) => check(sub, x, &join(path, k))?,
                    }
                }
            }
            Ok(())
        }
        "array" => {
            let Some(items) = v.as_array() else {
                return Err(format!(
                    "{} must be an array, got {}",
                    at(path),
                    type_name(v)
                ));
            };
            if let Some(min) = schema.get("minItems").and_then(Value::as_u64)
                && (items.len() as u64) < min
            {
                return Err(format!("{} needs at least {min} item(s)", at(path)));
            }
            if let Some(sub) = schema.get("items") {
                for (i, x) in items.iter().enumerate() {
                    check(sub, x, &format!("{path}[{i}]"))?;
                }
            }
            Ok(())
        }
        "string" => {
            let Some(s) = v.as_str() else {
                return Err(format!(
                    "{} must be a string, got {}",
                    at(path),
                    type_name(v)
                ));
            };
            if let Some(vals) = schema.get("enum").and_then(Value::as_array)
                && !vals.iter().any(|x| x.as_str() == Some(s))
            {
                let want: Vec<&str> = vals.iter().filter_map(Value::as_str).collect();
                return Err(format!(
                    "{} must be one of {} (got {s:?})",
                    at(path),
                    want.join(", ")
                ));
            }
            Ok(())
        }
        "integer" => {
            let Some(n) = v.as_i64().or_else(|| {
                // 3.0 is accepted as 3.
                v.as_f64()
                    .filter(|f| f.fract() == 0.0 && f.abs() < 9.0e15)
                    .map(|f| f as i64)
            }) else {
                return Err(format!(
                    "{} must be an integer, got {}",
                    at(path),
                    type_name(v)
                ));
            };
            if let Some(min) = schema.get("minimum").and_then(Value::as_i64)
                && n < min
            {
                return Err(format!("{} must be at least {min} (got {n})", at(path)));
            }
            if let Some(max) = schema.get("maximum").and_then(Value::as_i64)
                && n > max
            {
                return Err(format!("{} must be at most {max} (got {n})", at(path)));
            }
            Ok(())
        }
        "number" => {
            if v.is_number() {
                Ok(())
            } else {
                Err(format!(
                    "{} must be a number, got {}",
                    at(path),
                    type_name(v)
                ))
            }
        }
        "boolean" => {
            if v.is_boolean() {
                Ok(())
            } else {
                Err(format!(
                    "{} must be true or false, got {}",
                    at(path),
                    type_name(v)
                ))
            }
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates() {
        let s = object(
            vec![
                ("a", string("x")),
                ("n", integer("n", 1)),
                ("e", enumeration("e", &["x", "y"])),
                ("l", array("l", object(vec![("k", string("k"))], &["k"]))),
            ],
            &["a"],
        );
        assert!(validate(&s, &json!({"a": "v"})).is_ok());
        assert!(validate(&s, &json!({"a": "v", "n": 2.0})).is_ok());
        let e = validate(&s, &json!({})).unwrap_err();
        assert!(e.contains("missing required argument(s): a"), "{e}");
        let e = validate(&s, &json!({"a": " "})).unwrap_err();
        assert!(e.contains("missing"), "{e}");
        let e = validate(&s, &json!({"a": "v", "zz": 1})).unwrap_err();
        assert!(e.contains("unknown argument(s) zz"), "{e}");
        let e = validate(&s, &json!({"a": "v", "n": 0})).unwrap_err();
        assert!(e.contains("at least 1"), "{e}");
        let e = validate(&s, &json!({"a": "v", "e": "z"})).unwrap_err();
        assert!(e.contains("one of x, y"), "{e}");
        let e = validate(&s, &json!({"a": "v", "l": [{"k": "1"}, {}]})).unwrap_err();
        assert!(e.contains("l[1].k"), "{e}");
        let e = validate(&s, &json!({"a": 3})).unwrap_err();
        assert!(e.contains("argument a must be a string"), "{e}");
    }
}
