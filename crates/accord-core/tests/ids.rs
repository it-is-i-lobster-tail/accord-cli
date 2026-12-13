//! Deterministic IDs. Expected values were computed independently with
//! `printf '%s' <input> | sha256sum | cut -c1-16`.

use accord_core::ids::*;
use accord_core::{Kind, Persona};

#[test]
fn hash16_and_sha256() {
    assert_eq!(hash16("hello"), "2cf24dba5fb0a30e");
    assert_eq!(
        sha256_hex("hello"),
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
}

#[test]
fn deterministic_ids_match_go_inputs() {
    // "req_1/0/0"
    assert_eq!(
        change_id(Kind::Objective, "req_1", 0, 0),
        "obj_4087983b49fd0f40"
    );
    // "req_1/0/2": the 2nd criterion of an objective.create
    assert_eq!(
        change_id(Kind::Criterion, "req_1", 0, 2),
        "crit_7a50ae1da7f1b880"
    );
    // "req_1/3/0"
    assert_eq!(
        change_id(Kind::Question, "req_1", 3, 0),
        "q_5f7510cffeb71c71"
    );
    // "req_1/derive/1"
    assert_eq!(derived_id("task", "req_1", 1), "task_cdc595ad43dde3c4");
    // "obj_x/implementer/task_y/0"
    assert_eq!(
        assignment_id("obj_x", Persona::Implementer, "task_y", 0),
        "asg_b48446448e9500a6"
    );
    // "job/review:task_x:abc"
    assert_eq!(job_id("review:task_x:abc"), "job_428a38dcffafe610");
    // "job_abc/1"
    assert_eq!(attempt_id("job_abc", 1), "att_878082ed4d95113d");
    assert_eq!(
        attempt_request_id("att_878082ed4d95113d"),
        "att:att_878082ed4d95113d"
    );
}

#[test]
fn random_ids_and_tokens() {
    let t = new_token();
    assert_eq!(t.len(), 64);
    assert!(
        t.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    assert_ne!(t, new_token());
    let h = token_hash(&t);
    assert_eq!(h, sha256_hex(&t));
    assert!(token_matches(&t, &h));
    assert!(!token_matches("other", &h));
    assert!(!token_matches(&t, ""));

    let r = new_request_id();
    assert!(r.starts_with("req_") && r.len() == 4 + 24, "{r}");

    let u = new_uuid();
    let parts: Vec<&str> = u.split('-').collect();
    assert_eq!(
        parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
        [8, 4, 4, 4, 12]
    );
    assert!(parts[2].starts_with('4'), "version 4: {u}");
    assert!(
        matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'),
        "variant: {u}"
    );
    assert!(new_instance_id().starts_with("inst_"));
}
