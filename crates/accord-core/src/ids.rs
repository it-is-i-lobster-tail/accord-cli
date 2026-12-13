//! Deterministic and random identifiers.
//!
//! Deterministic IDs are `<prefix>_<first 16 hex of sha256(input)>`, with
//! the inputs the Go coordinator and scheduler hash, byte for byte, so that
//! replaying a report or a claim recomputes the same IDs.

use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::exec::Persona;
use crate::record::Kind;

/// Lowercase hex sha256 of `b`.
pub fn sha256_hex(b: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(b.as_ref()))
}

/// The first 16 hex characters of sha256(`s`) (Go `hash16`).
pub fn hash16(s: impl AsRef<[u8]>) -> String {
    let mut h = sha256_hex(s);
    h.truncate(16);
    h
}

/// The ID of the `sub_index`-th record created by change `change_index`
/// (0-based) of report `request_id`:
/// `<kind prefix>_hash16("<request_id>/<change_index>/<sub_index>")`.
///
/// `objective.create` uses sub 0 for the objective and `k + 1` for its k-th
/// criterion; every other creation uses sub 0.
pub fn change_id(kind: Kind, request_id: &str, change_index: usize, sub_index: usize) -> String {
    format!(
        "{}_{}",
        kind.id_prefix(),
        hash16(format!("{request_id}/{change_index}/{sub_index}"))
    )
}

/// The ID of the `n`-th (1-based, per transaction) coordinator-authored
/// object of report `request_id`: `<prefix>_hash16("<request_id>/derive/<n>")`.
pub fn derived_id(prefix: &str, request_id: &str, n: u64) -> String {
    format!("{prefix}_{}", hash16(format!("{request_id}/derive/{n}")))
}

/// The ID of the `n`-th (0-based) assignment of `persona` to `subject_id`
/// in `objective_id`: `asg_hash16("<objective>/<persona>/<subject>/<n>")`.
pub fn assignment_id(objective_id: &str, persona: Persona, subject_id: &str, n: u64) -> String {
    format!(
        "asg_{}",
        hash16(format!("{objective_id}/{persona}/{subject_id}/{n}"))
    )
}

/// The ID of the job with `dedupe_key`: `job_hash16("job/<dedupe_key>")`.
pub fn job_id(dedupe_key: &str) -> String {
    format!("job_{}", hash16(format!("job/{dedupe_key}")))
}

/// The ID of attempt `n` (1-based) of `job_id`: `att_hash16("<job>/<n>")`.
/// Deterministic, so a replayed claim computes the same ID.
pub fn attempt_id(job_id: &str, n: i64) -> String {
    format!("att_{}", hash16(format!("{job_id}/{n}")))
}

/// An attempt's own request ID, `att:<attempt_id>`: stored on the attempt
/// row (`attempts.request_id`, unique) and used as the request ID of the
/// scheduler's execution events for it (`job.started`, `attempt.uncertain`,
/// `attempt.reconciled`). Worker reports do not use it: theirs are derived
/// from the attempt and the report's content (`att:<attempt_id>:<hash16>`).
pub fn attempt_request_id(attempt_id: &str) -> String {
    format!("att:{attempt_id}")
}

/// `n` random bytes as lowercase hex (from the thread-local CSPRNG).
pub fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    rand::rng().fill_bytes(&mut b);
    hex::encode(b)
}

/// A fresh bearer token: 32 random bytes, 64 hex characters.
pub fn new_token() -> String {
    random_hex(32)
}

/// The stored form of a bearer token: lowercase hex sha256.
pub fn token_hash(token: &str) -> String {
    sha256_hex(token)
}

/// Compares a presented token with a stored hash in constant time.
pub fn token_matches(token: &str, stored_hash: &str) -> bool {
    let a = token_hash(token);
    let (a, b) = (a.as_bytes(), stored_hash.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A fresh random request ID: `req_` + 24 hex.
pub fn new_request_id() -> String {
    format!("req_{}", random_hex(12))
}

/// A random RFC 4122 version 4 UUID (session and instance IDs).
pub fn new_uuid() -> String {
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// A fresh service instance ID: `inst_<uuid>`.
pub fn new_instance_id() -> String {
    format!("inst_{}", new_uuid())
}
