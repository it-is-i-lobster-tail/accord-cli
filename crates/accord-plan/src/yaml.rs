//! YAML decoding with field paths and source locations.
//!
//! Uses `serde-saphyr` (pure Rust, panic-free parser with locations) driven
//! through `serde_path_to_error`, so a decode error carries both the path of
//! the offending field and the line/column of the offending node. Duplicate
//! mapping keys are rejected; every spec type denies unknown fields; only
//! YAML 1.2 spellings are booleans.

use std::cell::RefCell;

use serde::de::DeserializeOwned;

use crate::error::Problem;

/// Decodes one YAML document into `T`, or returns the first problem.
///
/// An empty document is reported as a problem at the root.
pub(crate) fn decode<T: DeserializeOwned>(text: &str) -> Result<T, Problem> {
    let path = RefCell::new(String::new());
    let mut options = serde_saphyr::Options::default();
    options.with_snippet = false;
    // YAML 1.2 booleans only: `yes`, `no`, `on`, `off`, `y`, `n` are strings,
    // as in JSON-Schema-based editors.
    options.strict_booleans = true;
    let out = serde_saphyr::with_deserializer_from_str_with_options(text, options, |de| {
        serde_path_to_error::deserialize::<_, T>(de).map_err(|e| {
            *path.borrow_mut() = e.path().to_string();
            e.into_inner()
        })
    });
    out.map_err(|e| {
        let loc = e.location().map(|l| (l.line(), l.column()));
        let mut message = e.without_snippet().to_string();
        if let Some((line, column)) = loc {
            let suffix = format!(" at line {line}, column {column}");
            if let Some(stripped) = message.strip_suffix(&suffix) {
                message = stripped.to_owned();
            }
            let prefix = format!("error: line {line} column {column}: ");
            if let Some(stripped) = message.strip_prefix(&prefix) {
                message = stripped.to_owned();
            }
        }
        let path = path.into_inner();
        let path = match path.as_str() {
            "." | "?" => String::new(),
            _ => path,
        };
        Problem {
            path,
            message,
            line: loc.map(|l| l.0 as usize),
            column: loc.map(|l| l.1 as usize),
        }
    })
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Outer {
        x: u32,
        #[serde(default)]
        items: Vec<Inner>,
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Inner {
        y: String,
    }

    #[test]
    fn unknown_field_has_path_and_location() {
        let p = decode::<Outer>("x: 1\nitems:\n  - y: a\n  - y: b\n    z: 3\n").unwrap_err();
        assert_eq!(p.path, "items[1].z");
        assert_eq!((p.line, p.column), (Some(5), Some(5)));
        assert!(p.message.contains("unknown field `z`"), "{}", p.message);
        assert!(!p.message.contains("at line"), "{}", p.message);
    }

    #[test]
    fn type_errors_duplicates_and_empty() {
        let p = decode::<Outer>("x: -1\n").unwrap_err();
        assert_eq!(p.path, "x");
        assert_eq!(p.line, Some(1));
        let p = decode::<Outer>("x: 1\nx: 2\n").unwrap_err();
        assert!(p.message.contains("duplicate"), "{}", p.message);
        assert_eq!(p.path, "");
        let p = decode::<Outer>("").unwrap_err();
        assert_eq!(p.path, "");
        let p = decode::<Outer>("x: [\n").unwrap_err();
        assert!(p.line.is_some());
        let v = decode::<serde_json::Value>("a: n\nb: yes\nc: true\n").unwrap();
        assert_eq!(v, serde_json::json!({"a": "n", "b": "yes", "c": true}));
    }
}
