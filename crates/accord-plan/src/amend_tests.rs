use super::*;
use crate::fields::FieldType;
use crate::validate::tests::ctx;
use crate::{PlanEntry, PlanLibrary, PlanOrigin, Selection, SelectionSource, SelectorSpec};

const PLAN: &str = "\
# A plan with comments that must survive.
version: 1
name: amend
acceptance: evidence
agents:
  a: {profile: claude}   # the only author
  b: {profile: codex}
phases:
  - id: research
    kind: research
    agent: a
    optional: true
  - id: design
    kind: design
    agent: a
    outputs:
      risk: {type: enum, values: [low, high]}   # set by the architect
    check: {agent: b}
  - id: implement
    kind: implement
    agent: a
    inputs: [objective, criteria, design.risk]   # explicit
    check: {agent: b}
  - id: verify   # runs last
    kind: verify
    agent: b
";

fn resolved(yaml: &str, skips: &[&str]) -> ResolvedPlan {
    let mut lib = PlanLibrary::builtin(&ctx());
    let name = PlanSpec::from_yaml(yaml).unwrap().name;
    let e = PlanEntry::from_yaml(&name, PlanOrigin::Builtin, yaml.to_owned(), &ctx());
    assert!(e.is_valid(), "{:?}", e.problems);
    lib.insert(e);
    crate::resolve(
        &lib,
        &SelectorSpec::default(),
        &Selection {
            plan: Some(name),
            skip_phases: Some(skips.iter().map(|s| (*s).to_owned()).collect()),
            source: SelectionSource::User,
            ..Selection::default()
        },
    )
    .unwrap()
}

fn field_req(from: &str, to: &str, name: &str, field: FieldSpec) -> InterfaceRequest {
    InterfaceRequest::Field {
        from_phase: from.into(),
        to_phase: to.into(),
        checker: false,
        name: name.into(),
        field,
    }
}

fn talk_req(from: &str, target: TalkTarget, when: TalkWhen) -> InterfaceRequest {
    InterfaceRequest::TalkTo {
        from_phase: from.into(),
        target,
        when,
        max: Some(2),
    }
}

fn refused(r: Result<Amendment, Vec<Problem>>, needle: &str) {
    match r {
        Ok(a) => panic!("want refusal {needle:?}, got {:?}", a.changes),
        Err(ps) => assert!(
            ps.iter().any(|p| p.message.contains(needle)),
            "want {needle:?}: {ps:?}"
        ),
    }
}

#[test]
fn field_request_amends_objective_and_file() {
    let r = resolved(PLAN, &[]);
    let req = field_req(
        "design",
        "implement",
        "entry_points",
        FieldSpec {
            max_items: Some(50),
            ..FieldSpec::list(FieldSpec::new(FieldType::FilePath))
        },
    );
    let a = propose_interface(&r, Some(PLAN), &req).unwrap();
    assert_eq!(a.outcome, AmendOutcome::Added);
    assert_eq!(a.changes.len(), 2, "{:?}", a.changes);
    // This objective.
    let d = a.resolved.phase_by_id("design").unwrap();
    assert!(d.outputs.declared.contains_key("entry_points"));
    let i = a.resolved.phase_by_id("implement").unwrap();
    assert_eq!(
        i.handoff.as_ref().unwrap().last().unwrap().to_string(),
        "design.entry_points"
    );
    assert_eq!(a.resolved.amendments, a.changes);
    assert_eq!(a.resolved.hash, r.hash);
    // The file: targeted edits, comments kept.
    let f = a.file.as_ref().unwrap();
    assert!(!f.comments_lost);
    assert!(f.yaml.contains("# A plan with comments that must survive."));
    assert!(f.yaml.contains("# set by the architect"));
    assert!(f.yaml.contains("   # explicit"));
    assert!(f.yaml.contains("# runs last"));
    assert!(f.yaml.contains(
        "      risk: {type: enum, values: [low, high]}   # set by the architect\n      entry_points: {type: list, max_items: 50, of: file-path}\n"
    ), "{}", f.yaml);
    assert!(
        f.yaml.contains(
            "    inputs: [objective, criteria, design.risk, design.entry_points]   # explicit\n"
        ),
        "{}",
        f.yaml
    );
    assert_eq!(PlanSpec::from_yaml(&f.yaml).unwrap(), f.spec);
    assert_eq!(f.spec.validate(&ctx()), vec![]);
    // The diff the user sees.
    assert!(a.file_problems.is_empty());
    assert_eq!(a.diff, f.diff);
    assert!(
        a.diff
            .starts_with("--- a/plans/amend.yaml\n+++ b/plans/amend.yaml\n@@ "),
        "{}",
        a.diff
    );
    assert!(
        a.diff
            .contains("\n+      entry_points: {type: list, max_items: 50, of: file-path}\n"),
        "{}",
        a.diff
    );
    assert!(
        a.diff
            .contains("\n-    inputs: [objective, criteria, design.risk]   # explicit\n"),
        "{}",
        a.diff
    );
    assert_eq!(
        a.diff
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
            .count(),
        2
    );

    // Idempotent: asking again against the amended plan and file.
    let again = propose_interface(&a.resolved, Some(&f.yaml), &req).unwrap();
    assert_eq!(again.outcome, AmendOutcome::AlreadyAvailable);
    assert!(again.changes.is_empty());
    assert_eq!(again.resolved, a.resolved);
    assert_eq!(again.file.as_ref().unwrap().yaml, f.yaml);
    assert_eq!(again.diff, "");
}

#[test]
fn default_inputs_need_only_the_output() {
    let r = resolved(PLAN, &[]);
    let req = field_req(
        "design",
        "verify",
        "breaking",
        FieldSpec::new(FieldType::Bool),
    );
    let a = propose_interface(&r, Some(PLAN), &req).unwrap();
    assert_eq!(
        a.changes,
        vec![InterfaceChange::Output {
            phase: "design".into(),
            name: "breaking".into(),
            field: FieldSpec::new(FieldType::Bool)
        }]
    );
    assert!(a.resolved.phase_by_id("verify").unwrap().handoff.is_none());
}

#[test]
fn existing_fields_are_already_available_or_just_inputs() {
    let r = resolved(PLAN, &[]);
    // Same name and type, constraints aside: available.
    let a = propose_interface(
        &r,
        Some(PLAN),
        &field_req(
            "design",
            "implement",
            "risk",
            FieldSpec::enumeration(&["high", "low"]),
        ),
    )
    .unwrap();
    assert_eq!(a.outcome, AmendOutcome::AlreadyAvailable);
    assert_eq!(a.diff, "");
    // A built-in field of the supplier only needs an input entry.
    let a = propose_interface(
        &r,
        Some(PLAN),
        &field_req(
            "design",
            "implement",
            "baseline",
            crate::builtin_outputs(crate::PhaseKind::Design).fields["baseline"].clone(),
        ),
    )
    .unwrap();
    assert_eq!(
        a.changes,
        vec![InterfaceChange::Input {
            phase: "implement".into(),
            checker: false,
            input: Handoff::Field("design".into(), "baseline".into())
        }]
    );
    // The independent verifier needs an explicit implementation grant.
    let a = propose_interface(
        &r,
        Some(PLAN),
        &field_req(
            "implement",
            "verify",
            "head",
            FieldSpec::new(FieldType::Commit),
        ),
    )
    .unwrap();
    assert_eq!(a.outcome, AmendOutcome::Added);
    let saved = resolved(&a.file.unwrap().yaml, &[]);
    for plan in [&saved, &a.resolved] {
        let inputs = plan
            .phase_by_id("verify")
            .unwrap()
            .typed_inputs(plan, false);
        assert!(inputs.contains(&Handoff::from("implement.head")));
        assert!(!inputs.contains(&Handoff::from("implement")));
        assert!(inputs.contains(&Handoff::Phase("design".into())));
    }
}

#[test]
fn checker_grant_preserves_the_authors_inputs() {
    let yaml = PLAN.replace(
        "check: {agent: b}",
        "check: {agent: b, inputs: [objective]}",
    );
    let plan = resolved(&yaml, &[]);
    let req = InterfaceRequest::Field {
        checker: true,
        from_phase: "design".into(),
        to_phase: "implement".into(),
        name: "risk".into(),
        field: FieldSpec::enumeration(&["high", "low"]),
    };
    let amended = propose_interface(&plan, Some(&yaml), &req).unwrap();
    assert_eq!(amended.outcome, AmendOutcome::Added);
    let saved = resolved(&amended.file.unwrap().yaml, &[]);
    for p in [&saved, &amended.resolved] {
        let phase = p.phase_by_id("implement").unwrap();
        assert_eq!(
            phase.role_inputs(false),
            plan.phase_by_id("implement").unwrap().role_inputs(false)
        );
        assert_eq!(phase.typed_inputs(p, true), [Handoff::from("design.risk")]);
        assert_eq!(
            propose_interface(p, None, &req).unwrap().outcome,
            AmendOutcome::AlreadyAvailable
        );
    }
}

#[test]
fn refusals() {
    let r = resolved(PLAN, &["research"]);
    let b = || FieldSpec::new(FieldType::Bool);
    refused(
        propose_interface(&r, None, &field_req("ghost", "implement", "x", b())),
        "unknown supplying phase \"ghost\"",
    );
    refused(
        propose_interface(&r, None, &field_req("design", "ghost", "x", b())),
        "unknown asking phase",
    );
    refused(
        propose_interface(&r, None, &field_req("research", "implement", "x", b())),
        "skipped for this objective",
    );
    refused(
        propose_interface(&r, None, &field_req("verify", "implement", "x", b())),
        "a later phase cannot supply an earlier one",
    );
    refused(
        propose_interface(&r, None, &field_req("design", "design", "x", b())),
        "cannot supply itself",
    );
    refused(
        propose_interface(&r, None, &field_req("design", "implement", "Bad Name", b())),
        "must match",
    );
    refused(
        propose_interface(&r, None, &field_req("design", "implement", "risk", b())),
        "already publishes \"risk\" as enum(low, high), not bool",
    );
    refused(
        propose_interface(&r, None, &field_req("design", "implement", "baseline", b())),
        "already publishes \"baseline\"",
    );
    refused(
        propose_interface(
            &r,
            None,
            &field_req("design", "implement", "x", FieldSpec::new(FieldType::List)),
        ),
        "needs an item type",
    );
    refused(
        propose_interface(
            &r,
            None,
            &talk_req(
                "implement",
                TalkTarget::Phase("implement".into()),
                TalkWhen::Anytime,
            ),
        ),
        "cannot consult itself",
    );
    refused(
        propose_interface(
            &r,
            None,
            &talk_req(
                "implement",
                TalkTarget::Phase("verify".into()),
                TalkWhen::Anytime,
            ),
        ),
        "only earlier phases",
    );
    refused(
        propose_interface(
            &r,
            None,
            &talk_req(
                "implement",
                TalkTarget::Phase("ghost".into()),
                TalkWhen::Anytime,
            ),
        ),
        "unknown consulted phase",
    );
    refused(
        propose_interface(
            &r,
            None,
            &InterfaceRequest::TalkTo {
                from_phase: "implement".into(),
                target: TalkTarget::Phase("design".into()),
                when: TalkWhen::Anytime,
                max: Some(0),
            },
        ),
        "at least 1",
    );
    // Requests turned off for the asker.
    let off = PLAN.replace(
        "    inputs: [objective, criteria, design.risk]   # explicit\n",
        "    inputs: [objective]\n    max_interface_requests: 0\n",
    );
    let r = resolved(&off, &[]);
    refused(
        propose_interface(&r, None, &field_req("design", "implement", "x", b())),
        "turned off",
    );
}

#[test]
fn talk_to_requests() {
    let r = resolved(PLAN, &[]);
    let req = talk_req(
        "implement",
        TalkTarget::Phase("design".into()),
        TalkWhen::Anytime,
    );
    let a = propose_interface(&r, Some(PLAN), &req).unwrap();
    assert_eq!(a.outcome, AmendOutcome::Added);
    let i = a.resolved.phase_by_id("implement").unwrap();
    assert_eq!(i.talk_to_phase("design").unwrap().max, Some(2));
    let f = a.file.as_ref().unwrap();
    assert!(!f.comments_lost);
    assert!(f.yaml.contains("    check: {agent: b}\n    talk_to:\n      - {phase: design, when: anytime, max: 2}\n  - id: verify"), "{}", f.yaml);
    // Again: available. A no_accord request is covered by anytime.
    let again = propose_interface(&a.resolved, Some(&f.yaml), &req).unwrap();
    assert_eq!(again.outcome, AmendOutcome::AlreadyAvailable);
    let narrower = talk_req(
        "implement",
        TalkTarget::Phase("design".into()),
        TalkWhen::NoAccord,
    );
    assert_eq!(
        propose_interface(&a.resolved, None, &narrower)
            .unwrap()
            .outcome,
        AmendOutcome::AlreadyAvailable
    );
    // Asking for anytime when only no_accord is allowed is refused.
    let a2 = propose_interface(&r, None, &narrower).unwrap();
    refused(
        propose_interface(&a2.resolved, None, &req),
        "already may consult phase design with when: no_accord",
    );
    // The user is reachable through `questions: allowed` already.
    let human = talk_req("implement", TalkTarget::Human, TalkWhen::Anytime);
    assert_eq!(
        propose_interface(&r, Some(PLAN), &human).unwrap().outcome,
        AmendOutcome::AlreadyAvailable
    );
    // ... but not when questions are forbidden.
    let quiet = PLAN.replace(
        "acceptance: evidence\n",
        "acceptance: evidence\ndefaults: {questions: forbidden}\n",
    );
    let r = resolved(&quiet, &[]);
    let a = propose_interface(&r, Some(&quiet), &human).unwrap();
    assert_eq!(a.outcome, AmendOutcome::Added);
    let i = a.resolved.phase_by_id("implement").unwrap();
    assert_eq!(i.questions, crate::Questions::Allowed);
    assert!(
        a.file
            .unwrap()
            .yaml
            .contains("- {human: true, when: anytime, max: 2}")
    );
}

#[test]
fn unknown_layout_falls_back_to_reserialisation() {
    let flow = PLAN.replace(
        "  - id: implement\n    kind: implement\n    agent: a\n    inputs: [objective, criteria, design.risk]   # explicit\n    check: {agent: b}\n",
        "  - {id: implement, kind: implement, agent: a, inputs: [objective], check: {agent: b}}\n",
    );
    let r = resolved(&flow, &[]);
    let req = field_req(
        "design",
        "implement",
        "breaking",
        FieldSpec::new(FieldType::Bool),
    );
    let a = propose_interface(&r, Some(&flow), &req).unwrap();
    let f = a.file.unwrap();
    assert!(f.comments_lost);
    assert!(!f.yaml.contains("# A plan with comments"));
    let spec = PlanSpec::from_yaml(&f.yaml).unwrap();
    assert_eq!(spec, f.spec);
    assert!(
        spec.phase_by_id("design")
            .unwrap()
            .outputs
            .contains_key("breaking")
    );
    assert_eq!(
        spec.phase_by_id("implement")
            .unwrap()
            .inputs
            .as_ref()
            .unwrap()
            .last()
            .unwrap()
            .to_string(),
        "design.breaking"
    );
    assert!(!f.diff.is_empty());
}

#[test]
fn flow_items_and_handoff_lists_are_edited_in_place() {
    let y = PLAN.replace(
        "  - id: implement\n    kind: implement\n    agent: a\n    inputs: [objective, criteria, design.risk]   # explicit\n    check: {agent: b}\n",
        "  - id: implement\n    kind: implement\n    agent: a\n    handoff:\n      - objective\n    check: {agent: b}\n",
    )
    .replace("  - id: verify   # runs last\n    kind: verify\n    agent: b\n", "  - {id: verify, kind: verify, agent: b}   # flow\n");
    let r = resolved(&y, &[]);
    let a = propose_interface(
        &r,
        Some(&y),
        &field_req(
            "design",
            "implement",
            "breaking",
            FieldSpec::new(FieldType::Bool),
        ),
    )
    .unwrap();
    let f = a.file.unwrap();
    assert!(!f.comments_lost);
    assert!(
        f.yaml
            .contains("    handoff:\n      - objective\n      - design.breaking\n"),
        "{}",
        f.yaml
    );
    let a = propose_interface(
        &r,
        Some(&y),
        &talk_req(
            "verify",
            TalkTarget::Phase("design".into()),
            TalkWhen::NoAccord,
        ),
    )
    .unwrap();
    let f = a.file.unwrap();
    assert!(!f.comments_lost);
    assert!(f.yaml.contains("  - {id: verify, kind: verify, agent: b, talk_to: [{phase: design, when: no_accord, max: 2}]}   # flow\n"), "{}", f.yaml);
}

#[test]
fn without_a_file_the_diff_shows_the_change() {
    let r = resolved(PLAN, &[]);
    let a = propose_interface(
        &r,
        None,
        &field_req(
            "design",
            "implement",
            "breaking",
            FieldSpec::new(FieldType::Bool),
        ),
    )
    .unwrap();
    assert!(a.file.is_none() && a.file_problems.is_empty());
    assert_eq!(
        a.diff,
        "--- plan amend (this objective)\n+++ plan amend (amended)\n@@ phase design @@\n   - id: design\n+    outputs.breaking: {type: bool}\n@@ phase implement @@\n   - id: implement\n+    inputs: + design.breaking\n"
    );
}

#[test]
fn a_changed_file_is_reported_not_written() {
    let r = resolved(PLAN, &[]);
    let other = PLAN
        .replace("id: design", "id: architecture")
        .replace("design.risk", "architecture.risk");
    let a = propose_interface(
        &r,
        Some(&other),
        &field_req(
            "design",
            "implement",
            "breaking",
            FieldSpec::new(FieldType::Bool),
        ),
    )
    .unwrap();
    assert!(a.file.is_none());
    assert!(
        a.file_problems[0]
            .message
            .contains("has no phase \"design\""),
        "{:?}",
        a.file_problems
    );
    assert!(a.diff.contains("outputs.breaking"));
    // Still valid for this objective.
    assert_eq!(a.outcome, AmendOutcome::Added);
    // A file in which the amended plan does not validate: questions:
    // forbidden on the phase itself contradicts a human entry.
    let quiet = PLAN.replace(
        "    inputs: [objective, criteria, design.risk]   # explicit\n",
        "    inputs: [objective, criteria, design.risk]\n    questions: forbidden\n",
    );
    let r = resolved(&quiet, &[]);
    let a = propose_interface(
        &r,
        Some(&quiet),
        &talk_req("implement", TalkTarget::Human, TalkWhen::Anytime),
    )
    .unwrap();
    assert!(a.file.is_none());
    assert!(
        a.file_problems[0].message.contains("contradicts"),
        "{:?}",
        a.file_problems
    );
}

#[test]
fn requests_and_changes_serialise() {
    let req = field_req("design", "implement", "x", FieldSpec::new(FieldType::Bool));
    let j = serde_json::to_value(&req).unwrap();
    assert_eq!(j["kind"], "field");
    assert_eq!(j["field"]["type"], "bool");
    assert_eq!(serde_json::from_value::<InterfaceRequest>(j).unwrap(), req);
    let t: InterfaceRequest =
        serde_json::from_str(r#"{"kind":"talk_to","from_phase":"implement","target":"human"}"#)
            .unwrap();
    assert_eq!(
        t,
        InterfaceRequest::TalkTo {
            from_phase: "implement".into(),
            target: TalkTarget::Human,
            when: TalkWhen::Anytime,
            max: None
        }
    );
    let c = InterfaceChange::Input {
        phase: "p".into(),
        checker: false,
        input: Handoff::Field("a".into(), "b".into()),
    };
    assert_eq!(
        serde_json::to_value(&c).unwrap(),
        serde_json::json!({"change": "input", "phase": "p", "input": "a.b"})
    );
}

#[test]
fn grouped_outputs_cannot_be_declared_or_added_by_amendment() {
    let yaml = PLAN.replace(
        "phases:\n",
        "kinds:\n  document: {produces: document, instructions: Summarize results.}\nphases:\n",
    ) + "  - {id: report, kind: document, agent: a}\n";
    let r = resolved(&yaml, &[]);
    for (phase, name) in [("implement", "tasks"), ("verify", "criteria")] {
        let invalid = yaml.replace(
            &format!("    kind: {phase}\n"),
            &format!("    kind: {phase}\n    outputs:\n      {name}: {{type: text}}\n"),
        );
        let entry = PlanEntry::from_yaml("amend", PlanOrigin::Builtin, invalid, &ctx());
        assert!(
            entry
                .problems
                .iter()
                .any(|p| p.path.ends_with(&format!("outputs.{name}"))
                    && p.message.contains("Rename"))
        );
        let req = field_req(phase, "report", name, FieldSpec::new(FieldType::Text));
        refused(
            propose_interface(&r, None, &req),
            &format!("{name:?} is reserved"),
        );
    }
}
