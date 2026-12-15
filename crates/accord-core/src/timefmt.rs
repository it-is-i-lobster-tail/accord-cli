//! Timestamp formatting compatible with Go's `time.Time` JSON encoding.
//!
//! Go marshals `time.Time` as RFC 3339 with nanoseconds, trailing zeros
//! trimmed (`time.RFC3339Nano`), and a `Z` suffix for UTC. Accord always
//! writes UTC. Any RFC 3339 offset is accepted when reading.
//!
//! Use the modules with `#[serde(with = "...")]`:
//!
//! ```
//! # use serde::{Serialize, Deserialize};
//! # use time::OffsetDateTime;
//! #[derive(Serialize, Deserialize)]
//! struct Row {
//!     #[serde(with = "accord_core::timefmt::rfc3339")]
//!     at: OffsetDateTime,
//!     #[serde(default, skip_serializing_if = "Option::is_none", with = "accord_core::timefmt::option")]
//!     ended_at: Option<OffsetDateTime>,
//! }
//! ```

use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

use crate::error::{Error, Result};

/// Go's zero `time.Time`, `0001-01-01T00:00:00Z`.
pub const GO_ZERO: OffsetDateTime = time::macros::datetime!(0001-01-01 00:00:00 UTC);

/// Formats `t` in UTC as RFC 3339 with trimmed nanoseconds, exactly like Go's
/// `t.UTC().Format(time.RFC3339Nano)` (e.g. `2026-01-02T03:04:05.5Z`).
pub fn format_rfc3339(t: OffsetDateTime) -> String {
    let u = t.to_offset(UtcOffset::UTC);
    // Years 0..=9999 always format; outside that range fall back to Debug
    // rather than fail (Go itself refuses to marshal such times).
    u.format(&Rfc3339).unwrap_or_else(|_| format!("{u:?}"))
}

/// Formats `t` in UTC with fixed-width nanoseconds
/// (`2006-01-02T15:04:05.000000000Z`), so that stored timestamps compare
/// correctly as strings. This is the Go store's `timeLayout`.
pub fn format_fixed(t: OffsetDateTime) -> String {
    let u = t.to_offset(UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}Z",
        u.year(),
        u8::from(u.month()),
        u.day(),
        u.hour(),
        u.minute(),
        u.second(),
        u.nanosecond()
    )
}

/// Parses an RFC 3339 timestamp (any offset, any number of fraction digits).
pub fn parse_rfc3339(s: &str) -> Result<OffsetDateTime> {
    OffsetDateTime::parse(s, &Rfc3339)
        .map_err(|e| Error::invalid(format!("invalid RFC 3339 timestamp {s:?}: {e}")))
}

/// `#[serde(with)]` module for `OffsetDateTime` fields.
pub mod rfc3339 {
    use serde::{Deserialize, Deserializer, Serializer};
    use time::OffsetDateTime;

    /// Serialises as [`super::format_rfc3339`].
    pub fn serialize<S: Serializer>(t: &OffsetDateTime, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::format_rfc3339(*t))
    }

    /// Deserialises any RFC 3339 timestamp.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<OffsetDateTime, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        super::parse_rfc3339(&s).map_err(|e| serde::de::Error::custom(e.message))
    }
}

/// `#[serde(with)]` module for `Option<OffsetDateTime>` fields that Go tags
/// `omitzero`: `None` corresponds to Go's zero time. Reading `null` or
/// `0001-01-01T00:00:00Z` yields `None`. Pair it with
/// `skip_serializing_if = "Option::is_none"` and `default`.
pub mod option {
    use serde::{Deserialize, Deserializer, Serializer};
    use time::OffsetDateTime;

    /// Serialises `Some(t)` as [`super::format_rfc3339`] and `None` as `null`.
    pub fn serialize<S: Serializer>(t: &Option<OffsetDateTime>, s: S) -> Result<S::Ok, S::Error> {
        match t {
            Some(t) => s.serialize_str(&super::format_rfc3339(*t)),
            None => s.serialize_none(),
        }
    }

    /// Deserialises an optional RFC 3339 timestamp; Go's zero time is `None`.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<OffsetDateTime>, D::Error> {
        let s = <Option<std::borrow::Cow<'de, str>>>::deserialize(d)?;
        match s {
            None => Ok(None),
            Some(s) if s.is_empty() => Ok(None),
            Some(s) => {
                let t =
                    super::parse_rfc3339(&s).map_err(|e| serde::de::Error::custom(e.message))?;
                Ok((t != super::GO_ZERO).then_some(t))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn formats_like_go() {
        let t = datetime!(2026-01-02 03:04:05.123456789 UTC);
        assert_eq!(format_rfc3339(t), "2026-01-02T03:04:05.123456789Z");
        assert_eq!(format_fixed(t), "2026-01-02T03:04:05.123456789Z");
        let t = datetime!(2026-01-02 03:04:05.5 UTC);
        assert_eq!(format_rfc3339(t), "2026-01-02T03:04:05.5Z");
        assert_eq!(format_fixed(t), "2026-01-02T03:04:05.500000000Z");
        let t = datetime!(2026-01-02 03:04:05 UTC);
        assert_eq!(format_rfc3339(t), "2026-01-02T03:04:05Z");
        let t = datetime!(2026-01-02 05:04:05.25 +02:00);
        assert_eq!(format_rfc3339(t), "2026-01-02T03:04:05.25Z");
        assert_eq!(format_rfc3339(GO_ZERO), "0001-01-01T00:00:00Z");
    }

    #[test]
    fn parses_go_output() {
        let t = parse_rfc3339("2026-01-02T03:04:05.123456789Z").unwrap();
        assert_eq!(t, datetime!(2026-01-02 03:04:05.123456789 UTC));
        let t = parse_rfc3339("2026-01-02T05:04:05+02:00").unwrap();
        assert_eq!(t, datetime!(2026-01-02 03:04:05 UTC));
        assert!(parse_rfc3339("yesterday").is_err());
    }
}
