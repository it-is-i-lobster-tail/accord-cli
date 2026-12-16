//! Typed data passed between phases (docs/PLANS.md, "Data passed between
//! phases"): field declarations ([`FieldSpec`]), the pure value validator
//! ([`validate_value`], [`validate_outputs`]), the checks that need the
//! repository and are left to the engine ([`DeferredCheck`]), and the
//! fields every built-in kind publishes itself ([`builtin_outputs`]).
//!
//! Nothing here touches the file system or the network.

use std::collections::BTreeMap;
use std::fmt;

use accord_core::ParseEnumError;
use accord_core::json::is_false;
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Number, Value};

use crate::enums::{PhaseKind, Produces};
use crate::error::{Problem, join_path};
use crate::files;

/// The deepest nesting of `list` / `object` declarations (and therefore of
/// validated values) a field may have.
pub const MAX_FIELD_DEPTH: usize = 8;
/// The longest accepted `pattern`, in bytes.
pub const MAX_PATTERN_LEN: usize = 512;
/// The compiled-size limit of a `pattern` (bytes of the regex program), so
/// a hostile pattern cannot exhaust memory. Matching is linear in the input
/// (the `regex` crate has no backtracking).
pub const PATTERN_SIZE_LIMIT: usize = 1 << 18;
/// The longest accepted `file-path`, in bytes.
pub const MAX_FILE_PATH_LEN: usize = 4096;
/// The longest accepted `branch-name`, in bytes.
pub const MAX_BRANCH_LEN: usize = 255;
/// The longest accepted `url`, in bytes.
pub const MAX_URL_LEN: usize = 8192;

plan_enum! {
    /// The type of a declared field.
    pub enum FieldType("field type") {
        /// JSON boolean.
        Bool = "bool",
        /// JSON integer (`min`, `max`).
        Int = "int",
        /// JSON number (`min`, `max`).
        Float = "float",
        /// One line of text (`max_len`, `pattern`).
        Str = "str",
        /// Markdown (`max_len`).
        Text = "text",
        /// One of `values`.
        Enum = "enum",
        /// An absolute `http`/`https` URL without credentials.
        Url = "url",
        /// A relative path inside the repository (`exists`).
        FilePath = "file-path",
        /// `owner/name`.
        RepoName = "repo-name",
        /// A Git branch name (`git check-ref-format --branch`).
        BranchName = "branch-name",
        /// An Accord worktree name (the name rule).
        WorktreeName = "worktree-name",
        /// A commit id: 7 to 64 hex digits.
        Commit = "commit",
        /// A pull request `{repo, number, url, title?, state?, head?, base?}`.
        Pr = "pr",
        /// An array `of` one type (`min_items`, `max_items`).
        List = "list",
        /// An object with `fields`.
        Object = "object",
    }
}

impl FieldType {
    /// Whether values of this type are single JSON scalars that can be
    /// compared for equality (what `human.when` output conditions test).
    pub fn is_scalar(self) -> bool {
        !matches!(
            self,
            FieldType::Text | FieldType::Pr | FieldType::List | FieldType::Object
        )
    }
}

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

/// One declared field: its type, whether it is required, and the
/// constraints that apply to the type (docs/PLANS.md, the types table).
///
/// A constraint that does not apply to the type is a validation problem
/// ([`FieldSpec::check`]), not a parse error, so the editor can point at it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldSpec {
    /// The type.
    #[serde(rename = "type")]
    pub ty: FieldType,
    /// Whether the field must be present (default `true`).
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub required: bool,
    /// What the field means (shown to agents).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `enum`: the allowed values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<String>>,
    /// `int`, `float`: the smallest allowed value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<Number>,
    /// `int`, `float`: the largest allowed value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<Number>,
    /// `str`, `text`: the longest allowed value, in characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_len: Option<u32>,
    /// `str`: a regular expression the whole value must match (implicitly
    /// anchored at both ends; `regex` crate syntax, size-limited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// `file-path`: the path must also exist in the worktree (checked by
    /// the engine, see [`DeferredCheck`]).
    #[serde(default, skip_serializing_if = "is_false")]
    pub exists: bool,
    /// `list`: the item type — a type name (`of: file-path`) or a full
    /// declaration (`of: {type: enum, values: [a, b]}`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_item",
        serialize_with = "ser_item"
    )]
    pub of: Option<Box<FieldSpec>>,
    /// `list`: the fewest items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_items: Option<u32>,
    /// `list`: the most items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_items: Option<u32>,
    /// `object`: its fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, FieldSpec>>,
}

impl FieldSpec {
    /// A required field of type `ty` without constraints.
    pub fn new(ty: FieldType) -> FieldSpec {
        FieldSpec {
            ty,
            required: true,
            description: None,
            values: None,
            min: None,
            max: None,
            max_len: None,
            pattern: None,
            exists: false,
            of: None,
            min_items: None,
            max_items: None,
            fields: None,
        }
    }

    /// The same field, not required.
    #[must_use]
    pub fn optional(mut self) -> FieldSpec {
        self.required = false;
        self
    }

    /// The same field with a description.
    #[must_use]
    pub fn describe(mut self, text: &str) -> FieldSpec {
        self.description = Some(text.to_owned());
        self
    }

    /// A required `enum` of `values`.
    pub fn enumeration(values: &[&str]) -> FieldSpec {
        FieldSpec {
            values: Some(values.iter().map(|v| (*v).to_owned()).collect()),
            ..FieldSpec::new(FieldType::Enum)
        }
    }

    /// A required `list` of `item`.
    pub fn list(item: FieldSpec) -> FieldSpec {
        FieldSpec {
            of: Some(Box::new(item)),
            ..FieldSpec::new(FieldType::List)
        }
    }

    /// A required `object` with `fields`.
    pub fn object(fields: BTreeMap<String, FieldSpec>) -> FieldSpec {
        FieldSpec {
            fields: Some(fields),
            ..FieldSpec::new(FieldType::Object)
        }
    }

    /// Whether `self` and `other` describe the same type: same `type`,
    /// enum values, list item type and object fields (recursively).
    /// Descriptions, `required` and the other constraints are ignored.
    pub fn same_type(&self, other: &FieldSpec) -> bool {
        if self.ty != other.ty {
            return false;
        }
        match self.ty {
            FieldType::Enum => {
                let mut a = self.values.clone().unwrap_or_default();
                let mut b = other.values.clone().unwrap_or_default();
                a.sort();
                b.sort();
                a == b
            }
            FieldType::List => match (&self.of, &other.of) {
                (Some(a), Some(b)) => a.same_type(b),
                (None, None) => true,
                _ => false,
            },
            FieldType::Object => {
                let empty = BTreeMap::new();
                let a = self.fields.as_ref().unwrap_or(&empty);
                let b = other.fields.as_ref().unwrap_or(&empty);
                a.len() == b.len()
                    && a.iter()
                        .zip(b)
                        .all(|((ka, va), (kb, vb))| ka == kb && va.same_type(vb))
            }
            _ => true,
        }
    }

    /// Whether this is a bare type with every other key at its default
    /// (serialised as just the type name inside `of`).
    fn is_bare(&self) -> bool {
        *self == FieldSpec::new(self.ty)
    }

    /// A short rendering of the type for messages: `enum(low, high)`,
    /// `list of file-path`.
    pub fn type_label(&self) -> String {
        match self.ty {
            FieldType::Enum => format!(
                "enum({})",
                self.values.as_deref().unwrap_or_default().join(", ")
            ),
            FieldType::List => match &self.of {
                Some(of) => format!("list of {}", of.type_label()),
                None => "list".to_owned(),
            },
            t => t.as_str().to_owned(),
        }
    }

    /// Decode and check an editor's JSON field declaration, keeping nested diagnostic paths.
    pub fn check_declaration(value: &Value, path: &str) -> Vec<Problem> {
        match serde_path_to_error::deserialize::<_, FieldSpec>(value) {
            Ok(spec) => spec.check(path),
            Err(err) => {
                let at = err.path().to_string();
                let at = if at == "." {
                    path.to_owned()
                } else {
                    join_path(path, &at)
                };
                vec![Problem::new(at, err.inner().to_string())]
            }
        }
    }

    /// Every problem of the declaration itself, at `path`: constraints that
    /// do not apply to the type, missing `values` / `of` / `fields`, empty
    /// or repeated enum values, `min > max`, a `pattern` that does not
    /// compile within [`PATTERN_SIZE_LIMIT`], invalid object field names and
    /// nesting deeper than [`MAX_FIELD_DEPTH`].
    pub fn check(&self, path: &str) -> Vec<Problem> {
        let mut out = Vec::new();
        self.check_at(path, 1, &mut out);
        out
    }

    fn check_at(&self, path: &str, depth: usize, out: &mut Vec<Problem>) {
        let at = |k: &str| join_path(path, k);
        let ty = self.ty;
        if depth > MAX_FIELD_DEPTH {
            out.push(Problem::new(
                path,
                format!("fields nest deeper than {MAX_FIELD_DEPTH} levels"),
            ));
            return;
        }
        let misplaced = |key: &str, applies: &str, out: &mut Vec<Problem>| {
            out.push(Problem::new(
                at(key),
                format!("{key} applies only to {applies}, not to {ty}"),
            ));
        };
        // enum values
        match (&self.values, ty) {
            (Some(values), FieldType::Enum) => {
                if values.is_empty() {
                    out.push(Problem::new(
                        at("values"),
                        "an enum needs at least one value",
                    ));
                }
                let mut seen = std::collections::BTreeSet::new();
                for (i, v) in values.iter().enumerate() {
                    let p = format!("{}[{i}]", at("values"));
                    if v.trim().is_empty() || v.contains(['\n', '\r']) {
                        out.push(Problem::new(p, "an enum value must be one non-empty line"));
                    } else if !seen.insert(v) {
                        out.push(Problem::new(p, format!("value {v:?} is listed twice")));
                    }
                }
            }
            (None, FieldType::Enum) => {
                out.push(Problem::new(at("values"), "an enum needs values"));
            }
            (Some(_), _) => misplaced("values", "enum", out),
            (None, _) => {}
        }
        // min / max
        let numeric = matches!(ty, FieldType::Int | FieldType::Float);
        for (key, n) in [("min", &self.min), ("max", &self.max)] {
            let Some(n) = n else { continue };
            if !numeric {
                misplaced(key, "int and float", out);
            } else if ty == FieldType::Int && !(n.is_i64() || n.is_u64()) {
                out.push(Problem::new(
                    at(key),
                    format!("{key} of an int must be an integer"),
                ));
            }
        }
        if numeric
            && let (Some(a), Some(b)) = (
                self.min.as_ref().and_then(Number::as_f64),
                self.max.as_ref().and_then(Number::as_f64),
            )
            && a > b
        {
            out.push(Problem::new(at("min"), "min is greater than max"));
        }
        // max_len
        if let Some(n) = self.max_len {
            if !matches!(ty, FieldType::Str | FieldType::Text) {
                misplaced("max_len", "str and text", out);
            } else if n == 0 {
                out.push(Problem::new(at("max_len"), "max_len must be at least 1"));
            }
        }
        // pattern
        if let Some(p) = &self.pattern {
            if ty != FieldType::Str {
                misplaced("pattern", "str", out);
            } else if let Err(e) = compile_pattern(p) {
                out.push(Problem::new(at("pattern"), e));
            }
        }
        // exists
        if self.exists && ty != FieldType::FilePath {
            misplaced("exists", "file-path", out);
        }
        // list
        match (&self.of, ty) {
            (Some(item), FieldType::List) => {
                if !item.required {
                    out.push(Problem::new(
                        at("of.required"),
                        "list items cannot be optional",
                    ));
                }
                item.check_at(&at("of"), depth + 1, out);
            }
            (None, FieldType::List) => {
                out.push(Problem::new(at("of"), "a list needs an item type (of)"));
            }
            (Some(_), _) => misplaced("of", "list", out),
            (None, _) => {}
        }
        for (key, n) in [("min_items", self.min_items), ("max_items", self.max_items)] {
            if n.is_some() && ty != FieldType::List {
                misplaced(key, "list", out);
            }
        }
        if let (Some(a), Some(b)) = (self.min_items, self.max_items)
            && a > b
        {
            out.push(Problem::new(
                at("min_items"),
                "min_items is greater than max_items",
            ));
        }
        // object
        match (&self.fields, ty) {
            (Some(fields), FieldType::Object) => {
                if fields.is_empty() {
                    out.push(Problem::new(
                        at("fields"),
                        "an object needs at least one field",
                    ));
                }
                for (name, f) in fields {
                    let p = join_path(&at("fields"), name);
                    if !files::is_valid_name(name) {
                        out.push(Problem::new(
                            p.clone(),
                            format!("field name {name:?} {}", files::NAME_RULE),
                        ));
                    }
                    f.check_at(&p, depth + 1, out);
                }
            }
            (None, FieldType::Object) => {
                out.push(Problem::new(at("fields"), "an object needs fields"));
            }
            (Some(_), _) => misplaced("fields", "object", out),
            (None, _) => {}
        }
    }
}

fn de_item<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Box<FieldSpec>>, D::Error> {
    struct ItemVisitor;
    impl<'de> Visitor<'de> for ItemVisitor {
        type Value = Option<Box<FieldSpec>>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a field type name or a field declaration")
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            let ty: FieldType = v.parse().map_err(E::custom)?;
            Ok(Some(Box::new(FieldSpec::new(ty))))
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            FieldSpec::deserialize(de::value::MapAccessDeserializer::new(map))
                .map(|f| Some(Box::new(f)))
        }
    }
    d.deserialize_any(ItemVisitor)
}

fn ser_item<S: Serializer>(item: &Option<Box<FieldSpec>>, s: S) -> Result<S::Ok, S::Error> {
    match item {
        Some(f) if f.is_bare() => s.serialize_str(f.ty.as_str()),
        Some(f) => f.serialize(s),
        None => s.serialize_none(),
    }
}

/// Compiles a `pattern` the way values are matched: anchored at both
/// ends, with [`PATTERN_SIZE_LIMIT`], refusing patterns longer than
/// [`MAX_PATTERN_LEN`].
pub fn compile_pattern(pattern: &str) -> Result<regex::Regex, String> {
    if pattern.len() > MAX_PATTERN_LEN {
        return Err(format!("pattern is longer than {MAX_PATTERN_LEN} bytes"));
    }
    regex::RegexBuilder::new(&format!("^(?:{pattern})$"))
        .size_limit(PATTERN_SIZE_LIMIT)
        .dfa_size_limit(PATTERN_SIZE_LIMIT)
        .nest_limit(64)
        .build()
        .map_err(|e| match e {
            regex::Error::CompiledTooBig(_) => "pattern is too large once compiled".to_owned(),
            other => format!("pattern does not compile: {other}"),
        })
}

// ------------------------------------------------------------------ values

/// Every problem of `value` against `spec`, located under `path` (the
/// field's own path; `required` is not checked here — absence is the
/// containing object's concern). Syntactic checks only: whether a
/// `file-path` exists or a commit is in the repository is left to
/// [`deferred_checks`].
pub fn validate_value(spec: &FieldSpec, value: &Value, path: &str) -> Vec<Problem> {
    let mut out = Vec::new();
    value_at(spec, value, path, 1, &mut out);
    out
}

/// Every problem of a submitted `outputs` object against the declared
/// fields `schema`: the value must be an object (`null` counts as `{}`),
/// unknown fields are rejected, required fields must be present and not
/// `null`, and every present field is checked with [`validate_value`].
/// Paths are the field names (`risk_level`, `entry_points[3]`).
pub fn validate_outputs(schema: &BTreeMap<String, FieldSpec>, value: &Value) -> Vec<Problem> {
    let mut out = Vec::new();
    object_at(schema, value, "", 1, &mut out);
    out
}

fn type_error(path: &str, want: &str, got: &Value) -> Problem {
    let got = match got {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    };
    Problem::new(path, format!("expected {want}, got {got}"))
}

fn object_at(
    fields: &BTreeMap<String, FieldSpec>,
    value: &Value,
    path: &str,
    depth: usize,
    out: &mut Vec<Problem>,
) {
    let empty = serde_json::Map::new();
    let map = match value {
        Value::Object(m) => m,
        Value::Null if path.is_empty() => &empty,
        other => {
            out.push(type_error(path, "an object", other));
            return;
        }
    };
    for key in map.keys() {
        if !fields.contains_key(key) {
            let known: Vec<&str> = fields.keys().map(String::as_str).collect();
            out.push(Problem::new(
                join_path(path, key),
                format!(
                    "unknown field {key:?} (declared: {})",
                    if known.is_empty() {
                        "none".to_owned()
                    } else {
                        known.join(", ")
                    }
                ),
            ));
        }
    }
    for (name, spec) in fields {
        let p = join_path(path, name);
        match map.get(name) {
            None | Some(Value::Null) => {
                if spec.required {
                    out.push(Problem::new(
                        p,
                        format!("required field {name:?} ({}) is missing", spec.type_label()),
                    ));
                }
            }
            Some(v) => value_at(spec, v, &p, depth, out),
        }
    }
}

fn int_value(n: &Number) -> bool {
    n.is_i64()
        || n.is_u64()
        || n.as_f64()
            .is_some_and(|f| f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_992.0)
}

fn value_at(spec: &FieldSpec, value: &Value, path: &str, depth: usize, out: &mut Vec<Problem>) {
    if depth > MAX_FIELD_DEPTH {
        out.push(Problem::new(
            path,
            format!("value nests deeper than {MAX_FIELD_DEPTH} levels"),
        ));
        return;
    }
    let string = |out: &mut Vec<Problem>| -> Option<String> {
        match value {
            Value::String(s) => Some(s.clone()),
            other => {
                out.push(type_error(path, "a string", other));
                None
            }
        }
    };
    let syntax = |out: &mut Vec<Problem>, check: fn(&str) -> Result<(), String>| {
        if let Some(s) = string(out)
            && let Err(e) = check(&s)
        {
            out.push(Problem::new(path, e));
        }
    };
    match spec.ty {
        FieldType::Bool => {
            if !value.is_boolean() {
                out.push(type_error(path, "a boolean", value));
            }
        }
        FieldType::Int | FieldType::Float => {
            let Value::Number(n) = value else {
                out.push(type_error(path, "a number", value));
                return;
            };
            if spec.ty == FieldType::Int && !int_value(n) {
                out.push(Problem::new(path, format!("expected an integer, got {n}")));
                return;
            }
            let x = n.as_f64().unwrap_or(f64::NAN);
            if let Some(min) = spec.min.as_ref().and_then(Number::as_f64)
                && x < min
            {
                out.push(Problem::new(
                    path,
                    format!("{n} is below the minimum {min}"),
                ));
            }
            if let Some(max) = spec.max.as_ref().and_then(Number::as_f64)
                && x > max
            {
                out.push(Problem::new(
                    path,
                    format!("{n} is above the maximum {max}"),
                ));
            }
        }
        FieldType::Str | FieldType::Text => {
            let Some(s) = string(out) else { return };
            if spec.ty == FieldType::Str && s.contains(['\n', '\r']) {
                out.push(Problem::new(
                    path,
                    "a str must be one line (use text for more)",
                ));
            }
            if let Some(max) = spec.max_len
                && s.chars().count() > max as usize
            {
                out.push(Problem::new(path, format!("longer than {max} characters")));
            }
            if let Some(p) = &spec.pattern {
                match compile_pattern(p) {
                    Ok(re) if re.is_match(&s) => {}
                    Ok(_) => out.push(Problem::new(
                        path,
                        format!("does not match the pattern {p:?}"),
                    )),
                    Err(e) => out.push(Problem::new(path, e)),
                }
            }
        }
        FieldType::Enum => {
            let Some(s) = string(out) else { return };
            let values = spec.values.as_deref().unwrap_or_default();
            if !values.contains(&s) {
                out.push(Problem::new(
                    path,
                    format!("{s:?} is not one of: {}", values.join(", ")),
                ));
            }
        }
        FieldType::Url => syntax(out, check_url),
        FieldType::FilePath => syntax(out, check_file_path),
        FieldType::RepoName => syntax(out, check_repo_name),
        FieldType::BranchName => syntax(out, check_branch_name),
        FieldType::WorktreeName => syntax(out, check_worktree_name),
        FieldType::Commit => syntax(out, check_commit),
        FieldType::Pr => object_at(&pr_fields(), value, path, depth + 1, out),
        FieldType::List => {
            let Value::Array(items) = value else {
                out.push(type_error(path, "an array", value));
                return;
            };
            if let Some(min) = spec.min_items
                && items.len() < min as usize
            {
                out.push(Problem::new(
                    path,
                    format!("needs at least {min} items, has {}", items.len()),
                ));
            }
            if let Some(max) = spec.max_items
                && items.len() > max as usize
            {
                out.push(Problem::new(
                    path,
                    format!("allows at most {max} items, has {}", items.len()),
                ));
            }
            if let Some(item) = &spec.of {
                for (i, v) in items.iter().enumerate() {
                    value_at(item, v, &format!("{path}[{i}]"), depth + 1, out);
                }
            }
        }
        FieldType::Object => {
            let empty = BTreeMap::new();
            object_at(
                spec.fields.as_ref().unwrap_or(&empty),
                value,
                path,
                depth + 1,
                out,
            );
        }
    }
}

/// The fields of a `pr` value.
pub fn pr_fields() -> BTreeMap<String, FieldSpec> {
    BTreeMap::from([
        ("repo".to_owned(), FieldSpec::new(FieldType::RepoName)),
        (
            "number".to_owned(),
            FieldSpec {
                min: Some(Number::from(1)),
                ..FieldSpec::new(FieldType::Int)
            },
        ),
        ("url".to_owned(), FieldSpec::new(FieldType::Url)),
        (
            "title".to_owned(),
            FieldSpec::new(FieldType::Str).optional(),
        ),
        (
            "state".to_owned(),
            FieldSpec::enumeration(&["open", "closed", "merged"]).optional(),
        ),
        (
            "head".to_owned(),
            FieldSpec::new(FieldType::BranchName).optional(),
        ),
        (
            "base".to_owned(),
            FieldSpec::new(FieldType::BranchName).optional(),
        ),
    ])
}

/// `url`: parses as an absolute URL with scheme `http` or `https` and a
/// host, and carries no user name or password.
pub fn check_url(s: &str) -> Result<(), String> {
    if s.len() > MAX_URL_LEN {
        return Err(format!("URL is longer than {MAX_URL_LEN} bytes"));
    }
    let u = url::Url::parse(s).map_err(|e| format!("not an absolute URL: {e}"))?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err(format!(
            "URL scheme must be http or https, not {:?}",
            u.scheme()
        ));
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Err("URL has no host".to_owned());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("URL must not carry credentials".to_owned());
    }
    Ok(())
}

/// `file-path`: non-empty, relative (no leading `/` or `\`, no drive
/// letter), no `..` component, no NUL, at most [`MAX_FILE_PATH_LEN`] bytes.
pub fn check_file_path(s: &str) -> Result<(), String> {
    if s.is_empty() {
        return Err("empty path".to_owned());
    }
    if s.len() > MAX_FILE_PATH_LEN {
        return Err(format!("path is longer than {MAX_FILE_PATH_LEN} bytes"));
    }
    if s.contains('\0') {
        return Err("path contains NUL".to_owned());
    }
    let b = s.as_bytes();
    if b[0] == b'/' || b[0] == b'\\' || (b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic())
    {
        return Err("path must be relative to the repository".to_owned());
    }
    if s.split(['/', '\\']).any(|c| c == "..") {
        return Err("path must not contain `..`".to_owned());
    }
    Ok(())
}

/// `repo-name`: `owner/name` — owner `[A-Za-z0-9-]` (not starting with
/// `-`, at most 39), name `[A-Za-z0-9._-]` (not `.` or `..`, at most 100).
pub fn check_repo_name(s: &str) -> Result<(), String> {
    let bad = || {
        Err(format!(
            "{s:?} is not a repository name of the form owner/name"
        ))
    };
    let Some((owner, name)) = s.split_once('/') else {
        return bad();
    };
    let owner_ok = !owner.is_empty()
        && owner.len() <= 39
        && !owner.starts_with('-')
        && owner
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-');
    let name_ok = !name.is_empty()
        && name.len() <= 100
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'));
    if owner_ok && name_ok { Ok(()) } else { bad() }
}

/// `branch-name`: the rules of `git check-ref-format --branch`: no
/// component starting with `.` or ending in `.lock`; no `..`, `@{`, `//`;
/// no control characters, space, `~ ^ : ? * [ \`; not starting or ending
/// with `/`, not ending with `.`; not `@`, not `HEAD`, not starting with
/// `-`; at most [`MAX_BRANCH_LEN`] bytes.
pub fn check_branch_name(s: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("{s:?} is not a valid branch name: {why}"));
    if s.is_empty() {
        return bad("empty");
    }
    if s.len() > MAX_BRANCH_LEN {
        return bad("too long");
    }
    if s == "@" || s == "HEAD" {
        return bad("reserved name");
    }
    if s.starts_with('-') {
        return bad("starts with -");
    }
    if s.starts_with('/') || s.ends_with('/') || s.contains("//") {
        return bad("empty path component");
    }
    if s.ends_with('.') {
        return bad("ends with .");
    }
    if s.contains("..") {
        return bad("contains ..");
    }
    if s.contains("@{") {
        return bad("contains @{");
    }
    if let Some(c) = s.chars().find(|c| {
        c.is_ascii_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    }) {
        return bad(&format!("contains {c:?}"));
    }
    for comp in s.split('/') {
        if comp.starts_with('.') {
            return bad("a component starts with .");
        }
        if comp.ends_with(".lock") {
            return bad("a component ends with .lock");
        }
    }
    Ok(())
}

/// `worktree-name`: the name rule ([`files::NAME_RULE`]).
pub fn check_worktree_name(s: &str) -> Result<(), String> {
    if files::is_valid_name(s) {
        Ok(())
    } else {
        Err(format!("worktree name {s:?} {}", files::NAME_RULE))
    }
}

/// `commit`: 7 to 64 hexadecimal digits.
pub fn check_commit(s: &str) -> Result<(), String> {
    if (7..=64).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(format!("{s:?} is not a commit id (7 to 64 hex digits)"))
    }
}

// ------------------------------------------------------------ deferred

/// A check of a submitted value that needs the repository, left to the
/// engine. Produced by [`deferred_checks`] / [`deferred_output_checks`] for
/// values that already passed [`validate_value`] / [`validate_outputs`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "check")]
pub enum DeferredCheck {
    /// A `file-path` declared with `exists: true` must exist in the
    /// worktree the result was produced in.
    FileExists {
        /// Path of the value (`entry_points[2]`).
        path: String,
        /// The repository-relative file path.
        file: String,
    },
    /// A `commit` must exist in the repository.
    CommitExists {
        /// Path of the value.
        path: String,
        /// The commit id.
        commit: String,
    },
}

/// The repository checks `value` (valid against `spec`) still needs.
pub fn deferred_checks(spec: &FieldSpec, value: &Value, path: &str) -> Vec<DeferredCheck> {
    let mut out = Vec::new();
    deferred_at(spec, value, path, 1, &mut out);
    out
}

/// The repository checks a submitted `outputs` object (valid against
/// `schema`) still needs.
pub fn deferred_output_checks(
    schema: &BTreeMap<String, FieldSpec>,
    value: &Value,
) -> Vec<DeferredCheck> {
    let mut out = Vec::new();
    deferred_object(schema, value, "", 1, &mut out);
    out
}

fn deferred_object(
    fields: &BTreeMap<String, FieldSpec>,
    value: &Value,
    path: &str,
    depth: usize,
    out: &mut Vec<DeferredCheck>,
) {
    let Value::Object(map) = value else { return };
    for (name, spec) in fields {
        if let Some(v) = map.get(name) {
            deferred_at(spec, v, &join_path(path, name), depth, out);
        }
    }
}

fn deferred_at(
    spec: &FieldSpec,
    value: &Value,
    path: &str,
    depth: usize,
    out: &mut Vec<DeferredCheck>,
) {
    if depth > MAX_FIELD_DEPTH {
        return;
    }
    match (spec.ty, value) {
        (FieldType::FilePath, Value::String(s)) if spec.exists => {
            out.push(DeferredCheck::FileExists {
                path: path.to_owned(),
                file: s.clone(),
            })
        }
        (FieldType::Commit, Value::String(s)) => out.push(DeferredCheck::CommitExists {
            path: path.to_owned(),
            commit: s.clone(),
        }),
        (FieldType::List, Value::Array(items)) => {
            if let Some(item) = &spec.of {
                for (i, v) in items.iter().enumerate() {
                    deferred_at(item, v, &format!("{path}[{i}]"), depth + 1, out);
                }
            }
        }
        (FieldType::Object, _) => {
            if let Some(f) = &spec.fields {
                deferred_object(f, value, path, depth + 1, out);
            }
        }
        _ => {}
    }
}

// ------------------------------------------------------------ built-ins

plan_enum! {
    /// What one set of published values belongs to.
    pub enum OutputScope("output scope") {
        /// One set per phase.
        Phase = "phase",
        /// One set per task (implement and custom `changes` kinds).
        Task = "task",
        /// One set per acceptance criterion (verify).
        Criterion = "criterion",
    }
}

impl Default for OutputScope {
    /// [`OutputScope::Phase`].
    fn default() -> Self {
        OutputScope::Phase
    }
}

impl OutputScope {
    /// Per-task container in published data.
    pub const TASKS_KEY: &str = "tasks";
    /// Per-criterion container in published data.
    pub const CRITERIA_KEY: &str = "criteria";

    /// The service-owned grouping key, if this scope has one.
    pub const fn group_key(self) -> Option<&'static str> {
        match self {
            Self::Task => Some(Self::TASKS_KEY),
            Self::Criterion => Some(Self::CRITERIA_KEY),
            Self::Phase => None,
        }
    }

    /// Migration advice for a declared field that would hide grouped values.
    pub fn group_conflict(self, name: &str) -> Option<String> {
        (self.group_key() == Some(name)).then(|| format!(
            "{name:?} is reserved for grouped service outputs. Rename this field and update its input references."
        ))
    }
}

/// The fields a kind publishes itself: filled in by the service, never by
/// agents (they cannot be forged), and not redefinable by `outputs`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BuiltinOutputs {
    /// What one set of values belongs to.
    #[serde(default)]
    pub scope: OutputScope,
    /// The fields.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, FieldSpec>,
}

fn fields_of(list: Vec<(&str, FieldSpec)>) -> BTreeMap<String, FieldSpec> {
    list.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

fn code_outputs() -> BuiltinOutputs {
    BuiltinOutputs {
        scope: OutputScope::Task,
        fields: fields_of(vec![
            (
                "branch",
                FieldSpec::new(FieldType::BranchName).describe("The task branch."),
            ),
            (
                "worktree",
                FieldSpec::new(FieldType::WorktreeName).describe("The task worktree."),
            ),
            (
                "base",
                FieldSpec::new(FieldType::Commit).describe("The commit the task started from."),
            ),
            (
                "head",
                FieldSpec::new(FieldType::Commit).describe("The task's approved commit."),
            ),
            (
                "files",
                FieldSpec::list(FieldSpec::new(FieldType::FilePath))
                    .optional()
                    .describe("Files changed from base to head. Empty for no changes, null if unavailable."),
            ),
        ]),
    }
}

/// The fields built-in `kind` publishes (docs/PLANS.md, "Built-in
/// fields"):
///
/// | kind | scope | fields |
/// |---|---|---|
/// | research | phase | `brief` {summary, body} |
/// | design | phase | `baseline` {round, sections} |
/// | breakdown | phase | `tasks` list of {id, title, criteria, deps} |
/// | implement | task | `branch`, `worktree`, `base`, `head`, `files` |
/// | integrate | phase | `branch`, `head`, `merged` (list of commit) |
/// | verify | criterion | `result` (pass/fail), `command`, `exit_code` |
pub fn builtin_outputs(kind: PhaseKind) -> BuiltinOutputs {
    let text = || FieldSpec::new(FieldType::Text);
    let s = || FieldSpec::new(FieldType::Str);
    match kind {
        PhaseKind::Research => BuiltinOutputs {
            scope: OutputScope::Phase,
            fields: fields_of(vec![(
                "brief",
                FieldSpec::object(fields_of(vec![("summary", text()), ("body", text())]))
                    .describe("The accepted research brief."),
            )]),
        },
        PhaseKind::Design => BuiltinOutputs {
            scope: OutputScope::Phase,
            fields: fields_of(vec![(
                "baseline",
                FieldSpec::object(fields_of(vec![
                    ("round", FieldSpec::new(FieldType::Int)),
                    ("sections", FieldSpec::list(s())),
                ]))
                .describe("The approved design baseline: its round and pinned sections."),
            )]),
        },
        PhaseKind::Breakdown => BuiltinOutputs {
            scope: OutputScope::Phase,
            fields: fields_of(vec![(
                "tasks",
                FieldSpec::list(FieldSpec::object(fields_of(vec![
                    ("id", s()),
                    ("title", s()),
                    ("criteria", FieldSpec::list(s())),
                    ("deps", FieldSpec::list(s())),
                ])))
                .describe("The task records of the approved work plan."),
            )]),
        },
        PhaseKind::Implement => code_outputs(),
        PhaseKind::Integrate => BuiltinOutputs {
            scope: OutputScope::Phase,
            fields: fields_of(vec![
                (
                    "branch",
                    FieldSpec::new(FieldType::BranchName).describe("The integration branch."),
                ),
                (
                    "head",
                    FieldSpec::new(FieldType::Commit).describe("The integration candidate."),
                ),
                (
                    "merged",
                    FieldSpec::list(FieldSpec::new(FieldType::Commit))
                        .describe("Task commits merged."),
                ),
            ]),
        },
        PhaseKind::Verify => BuiltinOutputs {
            scope: OutputScope::Criterion,
            fields: fields_of(vec![
                ("result", FieldSpec::enumeration(&["pass", "fail"])),
                (
                    "command",
                    s().optional()
                        .describe("Observed command, or null when unknown."),
                ),
                (
                    "exit_code",
                    FieldSpec::new(FieldType::Int)
                        .optional()
                        .describe("Observed exit code, or null when unknown."),
                ),
            ]),
        },
    }
}

/// The fields a phase of a custom kind publishes itself: a `document`
/// kind its document's `title`, `summary` and `body` (declared `outputs`
/// are the document's typed `data`); a `changes` kind the same per-task
/// fields as implement.
pub fn custom_builtin_outputs(produces: Produces) -> BuiltinOutputs {
    match produces {
        Produces::Document => BuiltinOutputs {
            scope: OutputScope::Phase,
            fields: fields_of(vec![
                ("title", FieldSpec::new(FieldType::Str)),
                ("summary", FieldSpec::new(FieldType::Text)),
                ("body", FieldSpec::new(FieldType::Text)),
            ]),
        },
        Produces::Changes => code_outputs(),
    }
}

/// What one set of a phase's *declared* outputs belongs to: one per author
/// submission — per task for implement and custom `changes` kinds, per
/// phase otherwise.
pub fn declared_scope(kind: Option<PhaseKind>, produces: Option<Produces>) -> OutputScope {
    if kind == Some(PhaseKind::Implement) || produces == Some(Produces::Changes) {
        OutputScope::Task
    } else {
        OutputScope::Phase
    }
}

#[cfg(test)]
#[path = "fields_tests.rs"]
mod tests;
