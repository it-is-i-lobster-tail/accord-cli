//! A signed nanosecond duration that (de)serialises as a Go duration string
//! (`"45m0s"`, `"1h30m0s"`, `"1.5s"`, `"500ms"`), compatible with Go's
//! `time.ParseDuration` and `time.Duration.String`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

const NANOSECOND: u64 = 1;
const MICROSECOND: u64 = 1_000 * NANOSECOND;
const MILLISECOND: u64 = 1_000 * MICROSECOND;
const SECOND: u64 = 1_000 * MILLISECOND;
const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;

/// A Go `time.Duration`: signed nanoseconds.
///
/// Negative values exist (Go allows them, and configuration validation
/// reports them); use [`Duration::to_std`] to get a `std::time::Duration`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Duration(i64);

/// A string that `Duration::from_str` could not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ParseDurationError(String);

impl Duration {
    /// Zero.
    pub const ZERO: Duration = Duration(0);

    /// From nanoseconds.
    pub const fn from_nanos(n: i64) -> Self {
        Duration(n)
    }
    /// From milliseconds (saturating).
    pub const fn from_millis(ms: i64) -> Self {
        Duration(ms.saturating_mul(MILLISECOND as i64))
    }
    /// From seconds (saturating).
    pub const fn from_secs(s: i64) -> Self {
        Duration(s.saturating_mul(SECOND as i64))
    }
    /// From minutes (saturating).
    pub const fn from_mins(m: i64) -> Self {
        Duration(m.saturating_mul(MINUTE as i64))
    }
    /// From hours (saturating).
    pub const fn from_hours(h: i64) -> Self {
        Duration(h.saturating_mul(HOUR as i64))
    }
    /// Nanoseconds.
    pub const fn as_nanos(self) -> i64 {
        self.0
    }
    /// Whether the duration is zero.
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }
    /// Whether the duration is negative.
    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }
    /// As a `std::time::Duration`; negative durations become zero.
    pub const fn to_std(self) -> std::time::Duration {
        if self.0 <= 0 {
            std::time::Duration::ZERO
        } else {
            std::time::Duration::from_nanos(self.0 as u64)
        }
    }
    /// As a `time::Duration`.
    pub const fn to_time(self) -> time::Duration {
        time::Duration::nanoseconds(self.0)
    }
}

impl From<std::time::Duration> for Duration {
    /// Saturates at `i64::MAX` nanoseconds (~292 years).
    fn from(d: std::time::Duration) -> Self {
        Duration(i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
    }
}

impl From<Duration> for std::time::Duration {
    fn from(d: Duration) -> Self {
        d.to_std()
    }
}

/// `v` as an integer part of `v / 10^prec` plus a fraction string such as
/// `".125"` (trailing zeros and an all-zero fraction omitted), like Go's
/// `fmtFrac`.
fn split_frac(v: u64, prec: u32) -> (u64, String) {
    let p = 10u64.pow(prec);
    let (int, frac) = (v / p, v % p);
    if frac == 0 {
        return (int, String::new());
    }
    let digits = format!("{frac:0width$}", width = prec as usize);
    (int, format!(".{}", digits.trim_end_matches('0')))
}

impl fmt::Display for Duration {
    /// Formats exactly like Go's `time.Duration.String`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let neg = self.0 < 0;
        let u = self.0.unsigned_abs();
        let sign = if neg { "-" } else { "" };
        if u == 0 {
            return f.write_str("0s");
        }
        if u < SECOND {
            let (prec, unit) = if u < MICROSECOND {
                (0, "ns")
            } else if u < MILLISECOND {
                (3, "µs")
            } else {
                (6, "ms")
            };
            let (int, frac) = split_frac(u, prec);
            return write!(f, "{sign}{int}{frac}{unit}");
        }
        let (secs, frac) = split_frac(u, 9);
        let mins = secs / 60;
        let s = secs % 60;
        if mins == 0 {
            return write!(f, "{sign}{s}{frac}s");
        }
        let hours = mins / 60;
        let m = mins % 60;
        if hours == 0 {
            write!(f, "{sign}{m}m{s}{frac}s")
        } else {
            write!(f, "{sign}{hours}h{m}m{s}{frac}s")
        }
    }
}

const LIMIT: u64 = 1 << 63;

/// Consumes leading decimal digits (Go `leadingInt`).
fn leading_int(s: &[u8]) -> Option<(u64, &[u8])> {
    let mut x: u64 = 0;
    let mut i = 0;
    while i < s.len() && s[i].is_ascii_digit() {
        if x > LIMIT / 10 {
            return None;
        }
        x = x * 10 + u64::from(s[i] - b'0');
        if x > LIMIT {
            return None;
        }
        i += 1;
    }
    Some((x, &s[i..]))
}

/// Consumes leading fraction digits (Go `leadingFraction`): the value, its
/// scale (10^digits used) and the rest.
fn leading_fraction(s: &[u8]) -> (u64, f64, &[u8]) {
    let mut x: u64 = 0;
    let mut scale = 1.0f64;
    let mut overflow = false;
    let mut i = 0;
    while i < s.len() && s[i].is_ascii_digit() {
        if !overflow {
            if x > (LIMIT - 1) / 10 {
                overflow = true;
            } else {
                let y = x * 10 + u64::from(s[i] - b'0');
                if y > LIMIT {
                    overflow = true;
                } else {
                    x = y;
                    scale *= 10.0;
                }
            }
        }
        i += 1;
    }
    (x, scale, &s[i..])
}

fn unit_nanos(u: &[u8]) -> Option<u64> {
    Some(match u {
        b"ns" => NANOSECOND,
        b"us" => MICROSECOND,
        b"\xc2\xb5s" => MICROSECOND, // "µs", U+00B5 micro sign
        b"\xce\xbcs" => MICROSECOND, // "μs", U+03BC Greek mu
        b"ms" => MILLISECOND,
        b"s" => SECOND,
        b"m" => MINUTE,
        b"h" => HOUR,
        _ => return None,
    })
}

impl FromStr for Duration {
    type Err = ParseDurationError;

    /// Parses like Go's `time.ParseDuration`: an optional sign and a sequence
    /// of decimal numbers with optional fraction and a unit suffix (`ns`,
    /// `us`/`µs`, `ms`, `s`, `m`, `h`), e.g. `"300ms"`, `"-1.5h"`, `"2h45m"`.
    fn from_str(orig: &str) -> Result<Self, Self::Err> {
        let invalid = || ParseDurationError(format!("time: invalid duration {orig:?}"));
        let mut s = orig.as_bytes();
        let mut neg = false;
        if let Some(&c) = s.first()
            && (c == b'-' || c == b'+')
        {
            neg = c == b'-';
            s = &s[1..];
        }
        if s == b"0" {
            return Ok(Duration::ZERO);
        }
        if s.is_empty() {
            return Err(invalid());
        }
        let mut d: u64 = 0;
        while !s.is_empty() {
            if !(s[0] == b'.' || s[0].is_ascii_digit()) {
                return Err(invalid());
            }
            let before = s.len();
            let (mut v, rest) = leading_int(s).ok_or_else(invalid)?;
            s = rest;
            let pre = before != s.len();
            let mut post = false;
            let (mut f, mut scale) = (0u64, 1.0f64);
            if s.first() == Some(&b'.') {
                s = &s[1..];
                let before = s.len();
                let (ff, sc, rest) = leading_fraction(s);
                (f, scale, s) = (ff, sc, rest);
                post = before != s.len();
            }
            if !pre && !post {
                return Err(invalid());
            }
            let i = s
                .iter()
                .position(|&c| c == b'.' || c.is_ascii_digit())
                .unwrap_or(s.len());
            if i == 0 {
                return Err(ParseDurationError(format!(
                    "time: missing unit in duration {orig:?}"
                )));
            }
            let (u, rest) = s.split_at(i);
            s = rest;
            let unit = unit_nanos(u).ok_or_else(|| {
                ParseDurationError(format!(
                    "time: unknown unit {:?} in duration {orig:?}",
                    String::from_utf8_lossy(u)
                ))
            })?;
            if v > LIMIT / unit {
                return Err(invalid());
            }
            v *= unit;
            if f > 0 {
                // Matches Go: float64 arithmetic, truncated.
                v += (f as f64 * (unit as f64 / scale)) as u64;
                if v > LIMIT {
                    return Err(invalid());
                }
            }
            d = d.checked_add(v).ok_or_else(invalid)?;
            if d > LIMIT {
                return Err(invalid());
            }
        }
        if neg {
            // d <= 2^63, so -d fits in i64.
            return Ok(Duration((d as i128).wrapping_neg() as i64));
        }
        if d > LIMIT - 1 {
            return Err(invalid());
        }
        Ok(Duration(d as i64))
    }
}

impl Serialize for Duration {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Duration {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_matches_go() {
        let cases: &[(i64, &str)] = &[
            (0, "0s"),
            (1, "1ns"),
            (1_100, "1.1µs"),
            (2_200_000, "2.2ms"),
            (3_300_000_000, "3.3s"),
            (4 * MINUTE as i64 + 5_000_000_000, "4m5s"),
            (4 * MINUTE as i64 + 5_001_000_000, "4m5.001s"),
            (
                5 * HOUR as i64 + 6 * MINUTE as i64 + 7_001_000_000,
                "5h6m7.001s",
            ),
            (8 * MINUTE as i64 + 1, "8m0.000000001s"),
            (45 * MINUTE as i64, "45m0s"),
            (2 * MINUTE as i64, "2m0s"),
            (90 * MINUTE as i64, "1h30m0s"),
            (15 * SECOND as i64, "15s"),
            (i64::MAX, "2562047h47m16.854775807s"),
            (i64::MIN, "-2562047h47m16.854775808s"),
            (-1_500_000_000, "-1.5s"),
        ];
        for &(n, want) in cases {
            assert_eq!(Duration(n).to_string(), want, "{n}");
        }
    }

    #[test]
    fn parse_matches_go() {
        let ok: &[(&str, i64)] = &[
            ("0", 0),
            ("5s", 5 * SECOND as i64),
            ("30s", 30 * SECOND as i64),
            ("1478s", 1478 * SECOND as i64),
            ("-5s", -5 * SECOND as i64),
            ("+5s", 5 * SECOND as i64),
            ("-0", 0),
            ("+0", 0),
            ("5.0s", 5 * SECOND as i64),
            ("5.6s", 5 * SECOND as i64 + 600 * MILLISECOND as i64),
            ("5.s", 5 * SECOND as i64),
            (".5s", 500 * MILLISECOND as i64),
            ("1.0s", SECOND as i64),
            ("1.00s", SECOND as i64),
            ("1.004s", SECOND as i64 + 4 * MILLISECOND as i64),
            ("1.0040s", SECOND as i64 + 4 * MILLISECOND as i64),
            ("100.00100s", 100 * SECOND as i64 + MILLISECOND as i64),
            ("10ns", 10),
            ("11us", 11 * MICROSECOND as i64),
            ("12µs", 12 * MICROSECOND as i64),
            ("12μs", 12 * MICROSECOND as i64),
            ("13ms", 13 * MILLISECOND as i64),
            ("14s", 14 * SECOND as i64),
            ("15m", 15 * MINUTE as i64),
            ("16h", 16 * HOUR as i64),
            ("3h30m", 3 * HOUR as i64 + 30 * MINUTE as i64),
            ("1h30m", 90 * MINUTE as i64),
            (
                "10.5s4m",
                4 * MINUTE as i64 + 10 * SECOND as i64 + 500 * MILLISECOND as i64,
            ),
            (
                "-2m3.4s",
                -(2 * MINUTE as i64 + 3 * SECOND as i64 + 400 * MILLISECOND as i64),
            ),
            (
                "1h2m3s4ms5us6ns",
                HOUR as i64
                    + 2 * MINUTE as i64
                    + 3 * SECOND as i64
                    + 4 * MILLISECOND as i64
                    + 5 * MICROSECOND as i64
                    + 6,
            ),
            (
                "39h9m14.425s",
                39 * HOUR as i64
                    + 9 * MINUTE as i64
                    + 14 * SECOND as i64
                    + 425 * MILLISECOND as i64,
            ),
            ("52763797000ns", 52_763_797_000),
            ("0.3333333333333333333h", 20 * MINUTE as i64),
            ("9007199254740993ns", (1 << 53) + 1),
            ("9223372036854775807ns", i64::MAX),
            ("9223372036854775.807us", i64::MAX),
            ("9223372036s854ms775us807ns", i64::MAX),
            ("-9223372036854775808ns", i64::MIN),
            ("-9223372036854775.808us", i64::MIN),
            ("0.100000000000000000000h", 6 * MINUTE as i64),
            (
                "0.830103483285477580700h",
                49 * MINUTE as i64 + 48 * SECOND as i64 + 372_539_827,
            ),
        ];
        for &(s, want) in ok {
            assert_eq!(s.parse::<Duration>(), Ok(Duration(want)), "{s}");
        }
        for bad in [
            "",
            "3",
            "-",
            "s",
            ".",
            "-.",
            ".s",
            "+.s",
            "1d",
            "\u{85}\u{85}",
            "\u{ffd}",
            "9223372036854775808ns",
            "9223372036854775.808us",
            "9223372036854ms775us808ns",
            "-9223372036854775809ns",
        ] {
            assert!(bad.parse::<Duration>().is_err(), "{bad:?} parsed");
        }
        assert_eq!(
            "1d".parse::<Duration>().unwrap_err().to_string(),
            r#"time: unknown unit "d" in duration "1d""#
        );
        assert_eq!(
            "3".parse::<Duration>().unwrap_err().to_string(),
            r#"time: missing unit in duration "3""#
        );
    }

    #[test]
    fn round_trip_and_serde() {
        for n in [
            0,
            1,
            999,
            1_000_000,
            15 * SECOND as i64,
            5 * MINUTE as i64,
            i64::MAX,
            -7,
        ] {
            let d = Duration(n);
            assert_eq!(d.to_string().parse::<Duration>(), Ok(d));
        }
        assert_eq!(
            serde_json::to_string(&Duration::from_mins(30)).unwrap(),
            r#""30m0s""#
        );
        let d: Duration = serde_json::from_str(r#""1h30m""#).unwrap();
        assert_eq!(d, Duration::from_mins(90));
        assert!(serde_json::from_str::<Duration>("30").is_err());
        assert_eq!(Duration::from_secs(-1).to_std(), std::time::Duration::ZERO);
        assert_eq!(
            Duration::from(std::time::Duration::from_millis(1500)),
            Duration::from_millis(1500)
        );
    }
}
