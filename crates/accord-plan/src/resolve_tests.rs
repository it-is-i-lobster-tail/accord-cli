use std::path::Path;

use super::*;
use crate::builtin;
use crate::validate::tests::ctx;
use crate::{PlanEntry, PlanOrigin, SelectorOverride};

fn lib() -> PlanLibrary {
    PlanLibrary::builtin(&ctx())
}

fn with_plan(yaml: &str) -> PlanLibrary {
    let mut l = lib();
    let name = PlanSpec::from_yaml(yaml).unwrap().name;
    let e = PlanEntry::from_yaml(&name, PlanOrigin::Builtin, yaml.to_owned(), &ctx());
    assert!(e.is_valid(), "{:?}", e.problems);
    l.insert(e);
    l
}

fn sel(plan: &str, difficulty: Option<Difficulty>, skips: Option<&[&str]>) -> Selection {
    Selection {
        plan: Some(plan.to_owned()),
        difficulty,
        skip_phases: skips.map(|s| s.iter().map(|x| (*x).to_owned()).collect()),
        agent_skips: Vec::new(),
        source: SelectionSource::User,
    }
}

fn example_selector() -> SelectorSpec {
    SelectorSpec::from_yaml(
        "version: 1\nmode: agent\nrules:\n  trivial: {plan: quick}\n  small: {plan: standard}\n  medium: {plan: full, skip: [research]}\n  large: {plan: full}\n",
    )
    .unwrap()
}

const LEVELS: &str = "\
version: 1
name: levels
acceptance: none
agents:
  a:
    profile: {default: claude, large: claude-max, trivial: [codex, claude], small: [codex]}
    tools: [A, B]
    tools_deny: [X]
    skills: [house-style]
    network: true
  b: {profile: ask, instructions: be strict}
phases:
  - id: impl
    kind: implement
    agent: a
    tools: [B, C]
    tools_deny: [Y]
    handoff: [task, diff]
    human: {approve: true}
    questions: forbidden
    check: {agent: b, max_rounds: 2, on_no_accord: accept, tools: [R]}
";

#[test]
fn full_resolves_like_today() {
    let r = resolve(&lib(), &SelectorSpec::default(), &Selection::default()).unwrap();
    assert_eq!(r.plan, "full");
    assert_eq!(r.difficulty, Difficulty::Medium);
    assert_eq!(r.source, SelectionSource::Default);
    assert_eq!(r.kinds(), PhaseKind::ALL);
    assert!(r.skipped.is_empty());
    let design = r.phase(PhaseKind::Design).unwrap();
    assert_eq!(
        design.author.profile,
        ResolvedProfile::Fixed("claude".into())
    );
    let c = design.check.as_ref().unwrap();
    assert_eq!(
        c.agent.profile,
        ResolvedProfile::OneOf(vec!["claude".into(), "codex".into()])
    );
    assert!(c.independent_provider);
    assert_eq!(c.max_rounds, None);
    assert_eq!(c.on_no_accord, OnNoAccord::AskHuman);
    let verify = r.phase(PhaseKind::Verify).unwrap();
    assert_eq!(verify.max_correction_rounds, None);
    assert_eq!(verify.on_no_accord, Some(OnNoAccord::AskHuman));
    assert_eq!(r.phase(PhaseKind::Implement).unwrap().on_no_accord, None);
    assert_eq!(verify.questions, Questions::Allowed);
    assert_eq!(verify.on_attempts_exhausted, OnAttemptsExhausted::AskHuman);
    assert_eq!(r.acceptance, Acceptance::Evidence);
    assert_eq!(r.hash, lib().get("full").unwrap().content_hash());
}

#[test]
fn profiles_follow_difficulty() {
    let l = with_plan(LEVELS);
    let s = SelectorSpec::default();
    let author = |d| {
        resolve(&l, &s, &sel("levels", Some(d), None))
            .unwrap()
            .phases[0]
            .author
            .profile
            .clone()
    };
    assert_eq!(
        author(Difficulty::Trivial),
        ResolvedProfile::OneOf(vec!["codex".into(), "claude".into()])
    );
    // A one-element list is fixed.
    assert_eq!(
        author(Difficulty::Small),
        ResolvedProfile::Fixed("codex".into())
    );
    assert_eq!(
        author(Difficulty::Medium),
        ResolvedProfile::Fixed("claude".into())
    );
    assert_eq!(
        author(Difficulty::Large),
        ResolvedProfile::Fixed("claude-max".into())
    );

    let flat = SelectorSpec {
        agent_levels: false,
        ..SelectorSpec::default()
    };
    for d in Difficulty::ALL {
        let r = resolve(&l, &flat, &sel("levels", Some(*d), None)).unwrap();
        assert_eq!(
            r.phases[0].author.profile,
            ResolvedProfile::Fixed("claude".into()),
            "{d}"
        );
        assert_eq!(r.difficulty, *d);
    }
}

#[test]
fn agents_tools_and_phase_settings() {
    let r = resolve(
        &with_plan(LEVELS),
        &SelectorSpec::default(),
        &sel("levels", None, None),
    )
    .unwrap();
    let p = &r.phases[0];
    assert_eq!(p.author.tools, ["A", "B", "C"]);
    assert_eq!(p.author.tools_deny, ["X", "Y"]);
    assert_eq!(p.author.skills, ["house-style"]);
    assert!(p.author.network);
    assert_eq!(
        p.handoff,
        Some(vec![
            crate::HandoffItem::Task.into(),
            crate::HandoffItem::Diff.into()
        ])
    );
    assert!(p.human_approve);
    assert_eq!(p.questions, Questions::Forbidden);
    let c = p.check.as_ref().unwrap();
    assert_eq!(c.agent.profile, ResolvedProfile::Ask);
    assert_eq!(c.agent.instructions, "be strict");
    assert_eq!(c.agent.tools, ["R"]);
    assert_eq!(c.on_no_accord, OnNoAccord::Accept);
    assert!(!c.independent_provider);
    assert_eq!(p.max_correction_rounds, None);
}

#[test]
fn selector_rules_choose_plan_and_skips() {
    let s = example_selector();
    let r = resolve(&lib(), &s, &s.apply(Some(Difficulty::Trivial), &[])).unwrap();
    assert_eq!(
        (r.plan.as_str(), r.source),
        ("quick", SelectionSource::SelectorAgent)
    );
    assert_eq!(r.acceptance, Acceptance::User);
    let r = resolve(&lib(), &s, &s.apply(Some(Difficulty::Small), &[])).unwrap();
    assert_eq!(r.plan, "standard");
    let r = resolve(&lib(), &s, &s.apply(Some(Difficulty::Medium), &[])).unwrap();
    assert_eq!(r.plan, "full");
    assert_eq!(r.skipped, ["research"]);
    assert!(!r.has(PhaseKind::Research));
    let r = resolve(&lib(), &s, &s.apply(Some(Difficulty::Large), &[])).unwrap();
    assert!(r.has(PhaseKind::Research));

    // Only a difficulty given: plan and skips from the rule.
    let only_d = Selection {
        difficulty: Some(Difficulty::Medium),
        source: SelectionSource::User,
        ..Selection::default()
    };
    let r = resolve(&lib(), &s, &only_d).unwrap();
    assert_eq!((r.plan.as_str(), r.skipped.len()), ("full", 1));
    // The plan given explicitly equals the rule's plan: rule skips apply...
    let r = resolve(&lib(), &s, &sel("full", Some(Difficulty::Medium), None)).unwrap();
    assert_eq!(r.skipped, ["research"]);
    // ...unless the skips are given, even empty.
    let r = resolve(
        &lib(),
        &s,
        &sel("full", Some(Difficulty::Medium), Some(&[])),
    )
    .unwrap();
    assert!(r.skipped.is_empty());
    // Another plan than the rule's: no rule skips.
    let r = resolve(&lib(), &s, &sel("standard", Some(Difficulty::Medium), None)).unwrap();
    assert!(r.skipped.is_empty());
}

#[test]
fn agent_skips() {
    let s = example_selector();
    let ok = resolve(
        &lib(),
        &s,
        &s.apply(Some(Difficulty::Large), &["research".to_owned()]),
    )
    .unwrap();
    assert_eq!(ok.skipped, ["research"]);

    let e = resolve(
        &lib(),
        &s,
        &s.apply(Some(Difficulty::Large), &["design".to_owned()]),
    )
    .unwrap_err();
    assert_eq!(e.problems()[0].path, "agent_skips[0]");
    assert!(e.problems()[0].message.contains("not optional"));

    let e = resolve(
        &lib(),
        &s,
        &s.apply(Some(Difficulty::Large), &["nope".to_owned()]),
    )
    .unwrap_err();
    assert!(e.problems()[0].message.contains("no phase"), "{e}");

    let strict = SelectorSpec {
        may_skip_optional: false,
        ..s.clone()
    };
    let e = resolve(
        &lib(),
        &strict,
        &strict.apply(Some(Difficulty::Large), &["research".to_owned()]),
    )
    .unwrap_err();
    assert_eq!(e.problems()[0].path, "agent_skips");
}

#[test]
fn illegal_skips() {
    let s = SelectorSpec::default();
    let e = resolve(&lib(), &s, &sel("full", None, Some(&["implement"]))).unwrap_err();
    let ps = e.problems();
    assert!(ps.iter().all(|p| p.path == "skip_phases"), "{ps:?}");
    assert!(
        ps.iter()
            .any(|p| p.message.contains("verify phase requires")),
        "{ps:?}"
    );
    let e = resolve(&lib(), &s, &sel("standard", None, Some(&["verify"]))).unwrap_err();
    assert!(e.problems()[0].message.contains("evidence requires"), "{e}");
    let e = resolve(&lib(), &s, &sel("quick", None, Some(&["implement"]))).unwrap_err();
    assert!(
        e.problems()[0].message.contains("at least one phase"),
        "{e}"
    );
    let e = resolve(&lib(), &s, &sel("quick", None, Some(&["design"]))).unwrap_err();
    assert_eq!(e.problems()[0].path, "skip_phases[0]");
    // Users and rules may skip non-optional phases when the rest is valid.
    let r = resolve(
        &lib(),
        &s,
        &sel("full", None, Some(&["integrate", "breakdown"])),
    )
    .unwrap();
    assert_eq!(r.skipped, ["breakdown", "integrate"]);
    assert_eq!(
        r.kinds(),
        [
            PhaseKind::Research,
            PhaseKind::Design,
            PhaseKind::Implement,
            PhaseKind::Verify
        ]
    );
    let e = resolve(&lib(), &s, &sel("nope", None, None)).unwrap_err();
    assert!(matches!(e, PlanError::UnknownPlan { .. }));
}

#[test]
fn queries() {
    let s = SelectorSpec::default();
    let r = resolve(
        &lib(),
        &s,
        &sel("full", None, Some(&["research", "integrate"])),
    )
    .unwrap();
    assert_eq!(r.first_phase().unwrap().kind, PhaseKind::Design);
    assert!(!r.has(PhaseKind::Integrate));
    assert_eq!(
        r.next_present_at_or_after(PhaseKind::Integrate)
            .unwrap()
            .kind,
        PhaseKind::Verify
    );
    assert_eq!(
        r.next_present_at_or_after(PhaseKind::Design).unwrap().kind,
        PhaseKind::Design
    );
    assert_eq!(
        r.next_present_at_or_after(PhaseKind::Research)
            .unwrap()
            .kind,
        PhaseKind::Design
    );
    assert_eq!(
        r.phase_after(PhaseKind::Implement).unwrap().kind,
        PhaseKind::Verify
    );
    assert_eq!(
        r.phase_after(PhaseKind::Research).unwrap().kind,
        PhaseKind::Design
    );
    assert!(r.phase_after(PhaseKind::Verify).is_none());
    assert_eq!(
        r.phase_by_id("implement").unwrap().kind,
        PhaseKind::Implement
    );
    let q = resolve(&lib(), &s, &sel("quick", None, None)).unwrap();
    assert!(q.next_present_at_or_after(PhaseKind::Integrate).is_none());
    assert_eq!(
        q.next_present_at_or_after(PhaseKind::Design).unwrap().kind,
        PhaseKind::Implement
    );
}

#[test]
fn hash_is_stable_and_canonical() {
    let full = builtin::FULL;
    let a = PlanSpec::from_yaml(full).unwrap();
    let b = PlanSpec::from_yaml(full).unwrap();
    assert_eq!(a.content_hash(), b.content_hash());
    assert_eq!(a.content_hash().len(), 64);
    // Comments, key order and explicit defaults do not change the hash.
    let reordered = full
        .replace("# Built-in plan", "# Another comment\n# Built-in plan")
        .replace(
            "  researcher:\n    description: Writes the research brief.\n    profile: claude\n",
            "",
        )
        .replace(
            "  tester:\n",
            "  researcher:\n    profile: claude\n    description: Writes the research brief.\n    network: false\n  tester:\n",
        );
    let c = PlanSpec::from_yaml(&reordered).unwrap();
    assert_eq!(a, c);
    assert_eq!(a.content_hash(), c.content_hash());
    // A real change does.
    let d = PlanSpec::from_yaml(&full.replace("on_no_accord: ask_human", "on_no_accord: fail"))
        .unwrap();
    assert_ne!(a.content_hash(), d.content_hash());
    // Every built-in hashes differently.
    let hashes: std::collections::BTreeSet<_> = builtin::BUILTIN_PLANS
        .iter()
        .map(|(_, y)| PlanSpec::from_yaml(y).unwrap().content_hash())
        .collect();
    assert_eq!(hashes.len(), 3);
}

#[test]
fn resolved_plan_round_trips_through_json() {
    for (name, _) in builtin::BUILTIN_PLANS {
        let r = resolve(&lib(), &SelectorSpec::default(), &sel(name, None, None)).unwrap();
        let json = serde_json::to_string(&r).unwrap();
        let back: ResolvedPlan = serde_json::from_str(&json).unwrap();
        assert_eq!(r, back, "{name}");
    }
    let mut r = resolve(
        &with_plan(LEVELS),
        &SelectorSpec::default(),
        &sel("levels", Some(Difficulty::Trivial), None),
    )
    .unwrap();
    r.project = Some("p".into());
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v["phases"][0]["author"]["profile"]["one_of"][0], "codex");
    assert_eq!(v["phases"][0]["check"]["agent"]["profile"], "ask");
    assert_eq!(v["source"], "user");
    let back: ResolvedPlan = serde_json::from_value(v).unwrap();
    assert_eq!(r, back);
    let fixed = serde_json::to_value(ResolvedProfile::Fixed("claude".into())).unwrap();
    assert_eq!(fixed, serde_json::json!({"fixed": "claude"}));
}

fn projects() -> ProjectsSpec {
    ProjectsSpec::from_yaml(
        "version: 1
projects:
  - {name: pinned, repo: /src/pinned, plan: standard}
  - name: agentic
    repo: /src/agentic
    selector:
      mode: agent
      confirm: large
      rules: {large: {plan: standard}}
  - {name: asking, repo: /src/asking, selector: {mode: ask}}
  - {name: confirming, repo: /src/confirming, selector: {confirm: always}}
",
    )
    .unwrap()
}

fn resolved(d: PlanDecision) -> ResolvedPlan {
    match d {
        PlanDecision::Resolved { plan } => plan,
        other => panic!("not resolved: {other:?}"),
    }
}

#[test]
fn decide_precedence() {
    let l = lib();
    let base = example_selector(); // mode agent
    let ps = projects();
    let none = ExplicitSelection::default();

    // 4. Built-in default: no selector.yaml, no project.
    let r = resolved(decide(&l, &SelectorSpec::default(), None, None, &none, None).unwrap());
    assert_eq!(
        (r.plan.as_str(), r.difficulty),
        ("full", Difficulty::Medium)
    );
    assert_eq!(r.source, SelectionSource::Default);

    // 3. selector.yaml in agent mode: a selector job, then the rules.
    let d = decide(
        &l,
        &base,
        Some(&ps),
        Some(Path::new("/src/other")),
        &none,
        None,
    )
    .unwrap();
    assert!(matches!(
        d,
        PlanDecision::NeedsSelectorJob { project: None, .. }
    ));
    let report = SelectorReport {
        difficulty: Difficulty::Trivial,
        skip_phases: vec![],
    };
    let r = resolved(
        decide(
            &l,
            &base,
            Some(&ps),
            Some(Path::new("/src/other")),
            &none,
            Some(&report),
        )
        .unwrap(),
    );
    assert_eq!(
        (r.plan.as_str(), r.source),
        ("quick", SelectionSource::SelectorAgent)
    );

    // 2. The project's plan wins over the selector.
    let r = resolved(
        decide(
            &l,
            &base,
            Some(&ps),
            Some(Path::new("/src/pinned/")),
            &none,
            None,
        )
        .unwrap(),
    );
    assert_eq!(r.plan, "standard");
    assert_eq!(r.source, SelectionSource::ProjectDefault);
    assert_eq!(r.project.as_deref(), Some("pinned"));

    // 1. Explicit wins over everything; missing fields from project/rules.
    let explicit = ExplicitSelection {
        plan: Some("quick".into()),
        ..Default::default()
    };
    let r = resolved(
        decide(
            &l,
            &base,
            Some(&ps),
            Some(Path::new("/src/pinned")),
            &explicit,
            None,
        )
        .unwrap(),
    );
    assert_eq!(
        (r.plan.as_str(), r.source),
        ("quick", SelectionSource::User)
    );
    let only_d = ExplicitSelection {
        difficulty: Some(Difficulty::Large),
        ..Default::default()
    };
    let r = resolved(
        decide(
            &l,
            &base,
            Some(&ps),
            Some(Path::new("/src/pinned")),
            &only_d,
            None,
        )
        .unwrap(),
    );
    assert_eq!(
        (r.plan.as_str(), r.difficulty),
        ("standard", Difficulty::Large)
    );
    let r = resolved(decide(&l, &base, None, None, &only_d, None).unwrap());
    assert_eq!(r.plan, "full");
    assert!(r.has(PhaseKind::Research));
}

#[test]
fn decide_with_project_selector_and_user_input() {
    let l = lib();
    let base = SelectorSpec::default(); // fixed
    let ps = projects();
    let none = ExplicitSelection::default();

    // Project switches to agent mode with its own rule for large + confirm.
    let d = decide(
        &l,
        &base,
        Some(&ps),
        Some(Path::new("/src/agentic")),
        &none,
        None,
    )
    .unwrap();
    let PlanDecision::NeedsSelectorJob { selector, project } = d else {
        panic!("want selector job")
    };
    assert_eq!(project.as_deref(), Some("agentic"));
    assert_eq!(selector.mode, SelectorMode::Agent);
    let large = SelectorReport {
        difficulty: Difficulty::Large,
        skip_phases: vec![],
    };
    let d = decide(
        &l,
        &base,
        Some(&ps),
        Some(Path::new("/src/agentic")),
        &none,
        Some(&large),
    )
    .unwrap();
    let PlanDecision::NeedsUser {
        reason, proposal, ..
    } = d
    else {
        panic!("want confirmation")
    };
    assert_eq!(reason, UserInput::Confirm);
    assert_eq!(proposal.plan, "standard");
    let small = SelectorReport {
        difficulty: Difficulty::Small,
        skip_phases: vec![],
    };
    let r = resolved(
        decide(
            &l,
            &base,
            Some(&ps),
            Some(Path::new("/src/agentic")),
            &none,
            Some(&small),
        )
        .unwrap(),
    );
    assert_eq!(r.plan, "full");

    let d = decide(
        &l,
        &base,
        Some(&ps),
        Some(Path::new("/src/asking")),
        &none,
        None,
    )
    .unwrap();
    let PlanDecision::NeedsUser {
        reason, proposal, ..
    } = d
    else {
        panic!("want ask")
    };
    assert_eq!(reason, UserInput::Choose);
    assert_eq!(proposal.plan, "full");

    let d = decide(
        &l,
        &base,
        Some(&ps),
        Some(Path::new("/src/confirming")),
        &none,
        None,
    )
    .unwrap();
    assert!(matches!(
        d,
        PlanDecision::NeedsUser {
            reason: UserInput::Confirm,
            ..
        }
    ));
    // An explicit answer is never re-confirmed.
    let answer = ExplicitSelection {
        plan: Some("full".into()),
        difficulty: Some(Difficulty::Medium),
        skip_phases: Some(vec![]),
    };
    let r = resolved(
        decide(
            &l,
            &base,
            Some(&ps),
            Some(Path::new("/src/confirming")),
            &answer,
            None,
        )
        .unwrap(),
    );
    assert_eq!(r.project.as_deref(), Some("confirming"));
    let json = serde_json::to_value(PlanDecision::Resolved { plan: r }).unwrap();
    assert_eq!(json["outcome"], "resolved");
}

#[test]
fn project_rules_merge_per_difficulty() {
    let base = example_selector();
    let ov = SelectorOverride {
        rules: std::collections::BTreeMap::from([(
            Difficulty::Trivial,
            crate::SelectorRule {
                plan: Some("standard".into()),
                skip: vec![],
            },
        )]),
        ..Default::default()
    };
    let m = base.merged(&ov);
    assert_eq!(m.rule_for(Difficulty::Trivial).0, "standard");
    assert_eq!(
        m.rule_for(Difficulty::Medium),
        ("full", &["research".to_owned()][..])
    );
}

#[test]
fn preview_every_difficulty() {
    let l = with_plan(LEVELS);
    let p = preview(&l, &SelectorSpec::default(), "levels", None).unwrap();
    assert_eq!(p.len(), 4);
    assert_eq!(p[3].difficulty, Difficulty::Large);
    assert_eq!(
        p[3].resolved.as_ref().unwrap().phases[0].author.profile,
        ResolvedProfile::Fixed("claude-max".into())
    );
    let skips = ["implement".to_owned()];
    let p = preview(&lib(), &SelectorSpec::default(), "full", Some(&skips)).unwrap();
    assert!(
        p.iter()
            .all(|e| e.resolved.is_none() && !e.problems.is_empty())
    );
    // Rule skips show up at their difficulty.
    let p = preview(&lib(), &example_selector(), "full", None).unwrap();
    assert_eq!(p[2].resolved.as_ref().unwrap().skipped, ["research"]);
    assert!(p[3].resolved.as_ref().unwrap().skipped.is_empty());
    assert!(preview(&lib(), &SelectorSpec::default(), "nope", None).is_err());
}

const CUSTOM_PLAN: &str = "\
version: 1
name: custom
acceptance: user
kinds:
  threat-model:
    description: Threats.
    produces: document
    instructions: List threats.
    check_instructions: Reject gaps.
    network: true
  docs: {produces: changes, instructions: Update docs.}
agents:
  a: {profile: claude}
  b: {profile: codex}
phases:
  - {id: design, kind: design, agent: a}
  - {id: threats, kind: threat-model, agent: a, optional: true, check: {agent: b}}
  - {id: implement, kind: implement, agent: a}
  - {id: docs, kind: docs, agent: b}
";

#[test]
fn custom_phases_carry_their_kind() {
    let l = with_plan(CUSTOM_PLAN);
    let r = resolve(&l, &SelectorSpec::default(), &sel("custom", None, None)).unwrap();
    assert_eq!(r.kinds(), vec![PhaseKind::Design, PhaseKind::Implement]);
    let t = r.phase_by_id("threats").unwrap();
    assert_eq!(t.kind, PhaseKindRef::Custom("threat-model".into()));
    let k = t.custom.as_ref().unwrap();
    assert_eq!(k.produces, Produces::Document);
    assert_eq!(k.check_instructions, "Reject gaps.");
    assert!(t.is_document() && !t.produces_code());
    // Kind-level network reaches the phase's agents.
    assert!(t.author.network && t.check.as_ref().unwrap().agent.network);
    assert!(r.phase_by_id("docs").unwrap().is_changes());
    assert!(r.produces_code());
    assert_eq!(r.last_code_phase().unwrap().id, "docs");
    assert_eq!(r.index_of("implement"), Some(2));
    assert_eq!(r.phases_before("implement").len(), 2);
    assert_eq!(r.phase_after_id("threats").unwrap().id, "implement");
    assert!(r.phase_after_id("docs").is_none());
    assert_eq!(r.custom_phases().count(), 2);
    // Routing by built-in kind skips custom phases.
    assert_eq!(
        r.next_present_at_or_after(PhaseKind::Breakdown).unwrap().id,
        "implement"
    );
    // The stored form round-trips.
    let back: ResolvedPlan = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
    assert_eq!(back, r);
}

#[test]
fn skipping_custom_phases() {
    let l = with_plan(CUSTOM_PLAN);
    let r = resolve(
        &l,
        &SelectorSpec::default(),
        &sel("custom", None, Some(&["threats"])),
    )
    .unwrap();
    assert!(r.phase_by_id("threats").is_none());
    assert_eq!(r.skipped, vec!["threats".to_owned()]);
    // Skipping the only code phase under integrate/verify is illegal.
    let y = "version: 1\nname: solo\nacceptance: none\nkinds:\n  docs: {produces: changes, instructions: x}\nagents: {a: {profile: claude}}\nphases:\n  - {id: docs, kind: docs, agent: a, optional: true}\n  - {id: verify, kind: verify, agent: a}\n";
    let l = with_plan(y);
    let e = resolve(
        &l,
        &SelectorSpec::default(),
        &sel("solo", None, Some(&["docs"])),
    )
    .unwrap_err();
    assert!(
        e.to_string().contains("skipping leaves an invalid plan"),
        "{e}"
    );
}
