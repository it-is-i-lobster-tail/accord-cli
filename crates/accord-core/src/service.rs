//! Service read and administration request/response types. Reports are in [`crate::ops`].

use serde::{Deserialize, Serialize};

use crate::exec::{Assignment, Attempt, Event, Job};
use crate::json::{is_false, is_zero_i64, null_default};
use crate::record::{Kind, Record, Revision};

/// Leave room for base64 and the JSON envelope in a 4 MiB MCP request.
/// The scheduler stores its own capped logs locally, outside this protocol.
pub const MAX_UPLOAD_BYTES: usize = 2 << 20;

/// `snapshot`: a consistent view of an objective's records with the event
/// cursor that matches it. Reading never schedules work or moves a cursor.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SnapshotRequest {
    /// The objective.
    #[serde(default)]
    pub objective_id: String,
    /// Kinds to include; empty = all.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub kinds: Vec<Kind>,
}

/// `snapshot` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// The objective.
    pub objective_id: String,
    /// Newest event seq visible in this snapshot.
    pub cursor: i64,
    /// Records.
    #[serde(default, deserialize_with = "null_default")]
    pub records: Vec<Record>,
    /// Assignments.
    #[serde(default, deserialize_with = "null_default")]
    pub assignments: Vec<Assignment>,
    /// Jobs.
    #[serde(default, deserialize_with = "null_default")]
    pub jobs: Vec<Job>,
}

/// `events`: ordered events after the consumer's cursor (or `after`), in a
/// bounded page. Does not advance the cursor.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EventsRequest {
    /// Cursor name; for agents it must equal their assignment ID.
    #[serde(default)]
    pub consumer: String,
    /// Scope; fixed when the cursor is first created.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub objective_id: String,
    /// Explicit position (read-only peek); default: the cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<i64>,
    /// Return only current important signals, with identifiers and no free text.
    #[serde(default, skip_serializing_if = "is_false")]
    pub important_only: bool,
    /// Raw page size: default 100, max 500.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub limit: i64,
}

impl EventsRequest {
    /// Default page size.
    pub const DEFAULT_LIMIT: i64 = 100;
    /// Maximum page size.
    pub const MAX_LIMIT: i64 = 500;

    /// The effective page size: `limit` clamped to `1..=MAX_LIMIT`, with 0
    /// or negative meaning the default.
    pub fn effective_limit(&self) -> i64 {
        if self.limit <= 0 {
            Self::DEFAULT_LIMIT
        } else {
            self.limit.min(Self::MAX_LIMIT)
        }
    }
}

/// `events` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventsPage {
    /// The events, ascending.
    #[serde(default, deserialize_with = "null_default")]
    pub events: Vec<Event>,
    /// The consumer's acknowledged position (unchanged by this call).
    pub cursor: i64,
    /// Seq of the last raw event examined, even if the filtered page is empty.
    pub next_seq: i64,
    /// Whether more events follow.
    #[serde(default)]
    pub more: bool,
}

/// `ack`: advances a consumer's cursor after processing. A cursor never
/// moves backwards and never past the newest event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AckRequest {
    /// Cursor name.
    #[serde(default)]
    pub consumer: String,
    /// Scope (on first use).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub objective_id: String,
    /// The processed seq.
    #[serde(default)]
    pub seq: i64,
}

/// `ack` response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AckResponse {
    /// The cursor after the ack.
    pub cursor: i64,
}

string_enum! {
    /// The six board views.
    pub enum ViewName("view") {
        /// Phase, state, readiness, counts.
        Overview = "overview",
        /// Brief, sections, baseline.
        Design = "design",
        /// Approvals and dissent.
        Decisions = "decisions",
        /// Plan, tasks, jobs.
        Work = "work",
        /// Findings.
        Findings = "findings",
        /// Criteria, evidence, readiness.
        Acceptance = "acceptance",
    }
}

/// `view`: renders a board view as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewRequest {
    /// The objective.
    pub objective_id: String,
    /// The view.
    pub view: ViewName,
}

/// `get_record`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GetRecordRequest {
    /// Record ID.
    pub id: String,
    /// Include revisions.
    #[serde(default, skip_serializing_if = "is_false")]
    pub history: bool,
}

/// `get_record` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordWithHistory {
    /// The current record.
    pub record: Record,
    /// Its revisions, when requested.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub revisions: Vec<Revision>,
}

/// `activity` request.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ActivityRequest {
    /// The objective.
    pub objective_id: String,
}

/// `activity`: jobs, attempts and assignments of an objective.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Activity {
    /// Assignments.
    #[serde(default, deserialize_with = "null_default")]
    pub assignments: Vec<Assignment>,
    /// Jobs.
    #[serde(default, deserialize_with = "null_default")]
    pub jobs: Vec<Job>,
    /// Attempts.
    #[serde(default, deserialize_with = "null_default")]
    pub attempts: Vec<Attempt>,
}

/// `put_artifact`: stores bytes content-addressed. The response is a
/// [`crate::record::ArtifactRef`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PutArtifactRequest {
    /// File name.
    #[serde(default)]
    pub name: String,
    /// MIME type.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub media_type: String,
    /// The bytes; standard base64 in JSON, like Go's `[]byte`.
    #[serde(default, with = "base64")]
    pub content: Vec<u8>,
}

/// `get_artifact` request.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GetArtifactRequest {
    /// Lowercase hex sha256.
    pub sha256: String,
}

/// `get_artifact` response.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ArtifactContent {
    /// Lowercase hex sha256.
    pub sha256: String,
    /// The bytes; standard base64 in JSON.
    #[serde(default, with = "base64")]
    pub content: Vec<u8>,
}

/// `status`: service health, version, instance and scheduler state.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Status {
    /// Build version.
    pub version: String,
    /// Service instance ID.
    pub instance: String,
    /// Data directory.
    pub data_dir: String,
    /// RFC 3339 start time.
    pub started_at: String,
    /// Whether the scheduler runs.
    pub scheduler_on: bool,
    /// Running jobs.
    pub running_jobs: i64,
    /// Queued jobs.
    pub queued_jobs: i64,
    /// Open questions.
    pub open_questions: i64,
    /// Newest event seq.
    pub last_event_seq: i64,
}

/// `backup` request.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BackupRequest {
    /// Destination directory; empty = `<data>/backups/<timestamp>`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dest_dir: String,
}

/// `backup`: a consistent DB snapshot + artifacts in one directory.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BackupResult {
    /// The directory written.
    pub dir: String,
    /// Database size.
    pub db_bytes: i64,
    /// Artifacts copied.
    pub artifacts: i64,
}

/// Standard (padded) base64, the encoding Go uses for `[]byte` in JSON.
pub mod base64 {
    use serde::{Deserialize, Deserializer, Serializer};

    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    /// Encodes `b`.
    pub fn encode(b: &[u8]) -> String {
        let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
        for chunk in b.chunks(3) {
            let n = match chunk.len() {
                3 => u32::from(chunk[0]) << 16 | u32::from(chunk[1]) << 8 | u32::from(chunk[2]),
                2 => u32::from(chunk[0]) << 16 | u32::from(chunk[1]) << 8,
                _ => u32::from(chunk[0]) << 16,
            };
            let idx = |shift: u32| char::from(ALPHABET[((n >> shift) & 63) as usize]);
            out.push(idx(18));
            out.push(idx(12));
            out.push(if chunk.len() > 1 { idx(6) } else { '=' });
            out.push(if chunk.len() > 2 { idx(0) } else { '=' });
        }
        out
    }

    /// Decodes padded standard base64 (Go's `StdEncoding`; `\r` and `\n`
    /// are ignored, as Go does).
    pub fn decode(s: &str) -> Result<Vec<u8>, String> {
        let clean: Vec<u8> = s.bytes().filter(|&c| c != b'\r' && c != b'\n').collect();
        if !clean.len().is_multiple_of(4) {
            return Err("illegal base64 data: length is not a multiple of 4".into());
        }
        let val = |c: u8| -> Option<u32> {
            Some(match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            } as u32)
        };
        let mut out = Vec::with_capacity(clean.len() / 4 * 3);
        let nchunks = clean.len() / 4;
        for (i, q) in clean.chunks(4).enumerate() {
            let pad = q.iter().rev().take_while(|&&c| c == b'=').count();
            if pad > 2 || (pad > 0 && i + 1 != nchunks) {
                return Err("illegal base64 data: bad padding".into());
            }
            let mut n = 0u32;
            for (j, &c) in q.iter().enumerate() {
                let v = if j >= 4 - pad {
                    0
                } else {
                    val(c).ok_or_else(|| format!("illegal base64 data at byte {}", i * 4 + j))?
                };
                n = n << 6 | v;
            }
            let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
            out.extend_from_slice(&bytes[..3 - pad]);
        }
        Ok(out)
    }

    /// serde serialiser.
    pub fn serialize<S: Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&encode(b))
    }

    /// serde deserialiser; `null` is empty.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = Option::<std::borrow::Cow<'de, str>>::deserialize(d)?;
        match s {
            None => Ok(Vec::new()),
            Some(s) => decode(&s).map_err(serde::de::Error::custom),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn round_trip() {
            for (raw, enc) in [
                (&b""[..], ""),
                (b"f", "Zg=="),
                (b"fo", "Zm8="),
                (b"foo", "Zm9v"),
                (b"foob", "Zm9vYg=="),
                (b"hello\n", "aGVsbG8K"),
                (&[0xff, 0xfe, 0x00], "//4A"),
            ] {
                assert_eq!(encode(raw), enc);
                assert_eq!(decode(enc).unwrap(), raw);
            }
            assert!(decode("Zg=").is_err());
            assert!(decode("Zg==Zg==").is_err());
            assert!(decode("Z!==").is_err());
        }
    }
}
