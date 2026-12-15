//! JSON helpers that reproduce Go `encoding/json` semantics where serde's
//! defaults differ.
//!
//! * [`decode_strict`] — Go's `Decoder.DisallowUnknownFields`, plus Go's rule
//!   that `null` leaves a field at its zero value. Used for change payloads
//!   and `config.json`.
//! * [`null_default`] — a `deserialize_with` helper that reads `null` (Go's
//!   encoding of a nil slice or map) as the empty value.
//! * `is_*` — `skip_serializing_if` predicates for Go's `omitempty`.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::error::{Error, Result};

/// Deserialises `null` (or an absent field, with `#[serde(default)]`) as
/// `T::default()`. Go writes nil slices and maps as `null`.
pub fn null_default<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// Removes every object member whose value is `null`, recursively.
///
/// Go decodes `null` into a non-pointer field as a no-op (the field keeps its
/// zero value) and into a pointer, slice or map as nil. With every optional
/// field marked `#[serde(default)]`, dropping the member has the same effect.
pub fn strip_nulls(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.retain(|_, v| !v.is_null());
            m.values_mut().for_each(strip_nulls);
        }
        Value::Array(a) => a.iter_mut().for_each(strip_nulls),
        _ => {}
    }
}

/// Decodes `v` like Go's strict payload decoder: `null` members are treated
/// as absent and any member the target type does not know is an error
/// naming its path (`unknown field "limits.foo"`).
///
/// The error is [`Error::invalid`] with the bare decode message; callers add
/// context.
pub fn decode_strict<T: DeserializeOwned>(mut v: Value) -> Result<T> {
    strip_nulls(&mut v);
    let mut unknown = Vec::new();
    let out: std::result::Result<T, _> =
        serde_ignored::deserialize(&v, |path| unknown.push(path.to_string()));
    let out = out.map_err(|e| Error::invalid(e.to_string()))?;
    if let Some(first) = unknown.first() {
        return Err(Error::invalid(format!("unknown field {first:?}")));
    }
    Ok(out)
}

/// Parses `bytes` as one JSON value (trailing data is an error) and decodes
/// it with [`decode_strict`]. Empty input decodes as `{}`.
pub fn decode_strict_slice<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let v = parse_value(bytes)?;
    decode_strict(v.unwrap_or_else(|| Value::Object(Default::default())))
}

/// Parses one JSON value; `None` for empty or all-whitespace input.
pub fn parse_value(bytes: &[u8]) -> Result<Option<Value>> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice(bytes)
        .map(Some)
        .map_err(|e| Error::invalid(e.to_string()))
}

/// `omitempty` for `bool`.
pub fn is_false(b: &bool) -> bool {
    !*b
}

/// `omitempty` for integers.
pub fn is_zero_i64(n: &i64) -> bool {
    *n == 0
}

/// `omitempty` for `f64`.
pub fn is_zero_f64(n: &f64) -> bool {
    *n == 0.0
}

/// `omitempty` for `json.RawMessage`: absent or `null`.
pub fn is_null_or_none(v: &Option<Value>) -> bool {
    matches!(v, None | Some(Value::Null))
}
