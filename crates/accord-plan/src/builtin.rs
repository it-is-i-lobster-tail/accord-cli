//! Built-in plans and example files, embedded from `plans/`.

/// `plans/full.yaml`: research, checked design, checked breakdown,
/// cross-provider reviewed implementation, integration, system testing.
pub const FULL: &str = include_str!("../plans/full.yaml");
/// `plans/standard.yaml`: checked design, reviewed implementation, testing.
pub const STANDARD: &str = include_str!("../plans/standard.yaml");
/// `plans/quick.yaml`: one implementation accepted by the user.
pub const QUICK: &str = include_str!("../plans/quick.yaml");

/// A reviewed work plan for the user, with no implementation.
pub const PLANNING: &str = include_str!("../plans/planning.yaml");

/// The built-in plans as `(name, yaml)`.
pub const BUILTIN_PLANS: &[(&str, &str)] = &[
    ("full", FULL),
    ("standard", STANDARD),
    ("quick", QUICK),
    ("planning", PLANNING),
];

/// The commented example `selector.yaml` written by `accord plan init`.
/// Its mode is `fixed` and its rule for the default difficulty runs `full`
/// unchanged, so writing it does not change behaviour.
pub const SELECTOR_EXAMPLE: &str = include_str!("../plans/selector.yaml");

/// A commented example `projects.yaml` (not written by `accord plan init`).
pub const PROJECTS_EXAMPLE: &str = include_str!("../plans/projects.yaml");

/// The YAML of built-in plan `name`.
pub fn builtin_yaml(name: &str) -> Option<&'static str> {
    BUILTIN_PLANS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, y)| *y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enums::{Acceptance, PhaseKind};
    use crate::spec::{PlanSpec, ProfileChoice, ProfilePick};
    use crate::validate::tests::ctx;

    fn parse(name: &str) -> PlanSpec {
        let spec = PlanSpec::from_yaml(builtin_yaml(name).unwrap()).unwrap();
        assert_eq!(spec.name, name);
        assert_eq!(spec.validate(&ctx()), vec![], "{name}");
        assert!(spec.use_when.is_some());
        spec
    }

    fn kinds(spec: &PlanSpec) -> Vec<PhaseKind> {
        spec.phases
            .iter()
            .filter_map(|p| p.kind.builtin())
            .collect()
    }

    #[test]
    fn full_reproduces_the_default_pipeline() {
        let s = parse("full");
        assert_eq!(kinds(&s), PhaseKind::ALL);
        assert_eq!(s.acceptance, Acceptance::Evidence);
        let fixed = ProfileChoice::Pick(ProfilePick::Name("claude".into()));
        let both = ProfileChoice::Pick(ProfilePick::OneOf(vec!["claude".into(), "codex".into()]));
        for a in ["researcher", "architect", "planner", "integrator"] {
            assert_eq!(s.agents[a].profile, fixed, "{a}");
        }
        for a in ["challenger", "implementer", "reviewer", "tester"] {
            assert_eq!(s.agents[a].profile, both, "{a}");
        }
        let check = |id: &str| s.phase_by_id(id).unwrap().check.clone().unwrap();
        assert_eq!(check("design").agent, "challenger");
        assert!(check("design").independent_provider);
        assert_eq!(check("design").max_rounds, None);
        assert_eq!(check("breakdown").agent, "architect");
        assert!(!check("breakdown").independent_provider);
        assert_eq!(check("breakdown").max_rounds, None);
        assert_eq!(check("implement").agent, "reviewer");
        assert!(check("implement").independent_provider);
        assert_eq!(check("implement").max_rounds, None);
        // `full` leaves its limits to config.json (whose defaults are
        // below), so per-objective limit overrides keep working.
        assert_eq!(s.phase_by_id("verify").unwrap().max_correction_rounds, None);
        assert!(s.phase_by_id("research").unwrap().optional);
        // The limits `full` runs with by default: accord-core's defaults.
        let l = accord_core::Config::default().limits;
        assert_eq!(
            (
                l.max_design_rounds,
                l.max_plan_rounds,
                l.max_review_cycles,
                l.max_correction_rounds
            ),
            (4, 3, 4, 3)
        );
    }

    #[test]
    fn standard_and_quick() {
        let s = parse("standard");
        assert_eq!(
            kinds(&s),
            [PhaseKind::Design, PhaseKind::Implement, PhaseKind::Verify]
        );
        assert!(s.phases[0].check.as_ref().unwrap().independent_provider);
        assert!(s.phases[1].check.as_ref().unwrap().independent_provider);
        assert_eq!(s.acceptance, Acceptance::Evidence);
        let q = parse("quick");
        assert_eq!(kinds(&q), [PhaseKind::Implement]);
        assert!(q.phases[0].check.is_none());
        assert_eq!(q.acceptance, Acceptance::User);
    }

    #[test]
    fn builtin_profiles_exist_in_the_default_config() {
        let cfg = accord_core::Config::default();
        let c = crate::ConfigContext {
            config: &cfg,
            config_dir: None,
        };
        for (name, yaml) in BUILTIN_PLANS {
            let s = PlanSpec::from_yaml(yaml).unwrap();
            assert_eq!(s.validate(&c), vec![], "{name}");
        }
        let lib = crate::PlanLibrary::builtin(&c);
        let sel = crate::SelectorSpec::from_yaml(SELECTOR_EXAMPLE).unwrap();
        assert_eq!(sel.validate(&lib, &c), vec![]);
        let pr = crate::ProjectsSpec::from_yaml(PROJECTS_EXAMPLE).unwrap();
        assert_eq!(pr.validate(&lib, &sel, &c), vec![]);
    }
}
