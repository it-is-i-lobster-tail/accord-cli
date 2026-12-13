//! Plan validation.
//!
//! [`PlanSpec::validate_structure`] checks everything that needs nothing
//! but the plan; [`PlanSpec::validate`] adds profile and skill existence
//! through a [`ValidationContext`], so this crate needs neither the
//! configuration nor the file system to validate.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::enums::{Acceptance, PhaseKind};
use crate::error::Problem;
use crate::files;
use crate::spec::{PLAN_VERSION, PhaseSpec, PlanSpec, ProfileChoice, ProfilePick};

/// What validation needs from the outside world.
pub trait ValidationContext {
    /// The provider of profile `name`, or `None` when no such profile
    /// exists.
    fn profile_exists(&self, name: &str) -> Option<String>;
    /// Whether skill `name` exists.
    fn skill_exists(&self, name: &str) -> bool;
}

/// A [`ValidationContext`] from two closures.
pub struct FnContext<P, S> {
    /// Profile lookup: name → provider.
    pub profile: P,
    /// Skill lookup.
    pub skill: S,
}

impl<P, S> ValidationContext for FnContext<P, S>
where
    P: Fn(&str) -> Option<String>,
    S: Fn(&str) -> bool,
{
    fn profile_exists(&self, name: &str) -> Option<String> {
        (self.profile)(name)
    }
    fn skill_exists(&self, name: &str) -> bool {
        (self.skill)(name)
    }
}

/// A [`ValidationContext`] over a service configuration and (optionally) a
/// configuration repository: profiles are `config.profiles`, skills are
/// `<config_dir>/skills/<name>/SKILL.md` files (none without a directory).
pub struct ConfigContext<'a> {
    /// The service configuration.
    pub config: &'a accord_core::Config,
    /// The configuration repository root, `<data>/config`.
    pub config_dir: Option<&'a Path>,
}

impl ValidationContext for ConfigContext<'_> {
    fn profile_exists(&self, name: &str) -> Option<String> {
        self.config.profiles.get(name).map(|p| p.provider.clone())
    }
    fn skill_exists(&self, name: &str) -> bool {
        match self.config_dir {
            Some(dir) => files::skill_path(dir, name).is_ok_and(|p| p.is_file()),
            None => false,
        }
    }
}

impl<T: ValidationContext + ?Sized> ValidationContext for &T {
    fn profile_exists(&self, name: &str) -> Option<String> {
        (**self).profile_exists(name)
    }
    fn skill_exists(&self, name: &str) -> bool {
        (**self).skill_exists(name)
    }
}

impl PlanSpec {
    /// Every problem of the plan, structural and against `ctx` (profiles,
    /// skills), in document order. Empty means valid.
    pub fn validate(&self, ctx: &dyn ValidationContext) -> Vec<Problem> {
        let mut out = self.validate_structure();
        for (name, agent) in &self.agents {
            let base = format!("agents.{name}");
            for (suffix, pick) in agent.profile.picks() {
                let path = format!("{base}.profile{suffix}");
                match pick {
                    ProfilePick::Name(n) => check_profile(ctx, &path, n, &mut out),
                    ProfilePick::OneOf(v) => {
                        for (i, n) in v.iter().enumerate() {
                            check_profile(ctx, &format!("{path}[{i}]"), n, &mut out);
                        }
                    }
                    ProfilePick::Ask => {}
                }
            }
            for (i, s) in agent.skills.iter().enumerate() {
                if files::is_valid_name(s) && !ctx.skill_exists(s) {
                    out.push(Problem::new(
                        format!("{base}.skills[{i}]"),
                        format!("skill {s:?} does not exist"),
                    ));
                }
            }
        }
        out
    }

    /// Every problem that can be found without a context.
    pub fn validate_structure(&self) -> Vec<Problem> {
        let mut out = Vec::new();
        if self.version != PLAN_VERSION {
            out.push(Problem::new(
                "version",
                format!(
                    "unknown version {} (supported: {PLAN_VERSION})",
                    self.version
                ),
            ));
        }
        check_name("name", "plan name", &self.name, &mut out);

        for (name, agent) in &self.agents {
            let base = format!("agents.{name}");
            check_name(&base, "agent name", name, &mut out);
            for (suffix, pick) in agent.profile.picks() {
                check_pick(&format!("{base}.profile{suffix}"), pick, &mut out);
            }
            if let ProfileChoice::Pick(ProfilePick::Name(n)) = &agent.profile
                && n.is_empty()
            {
                out.push(Problem::new(
                    format!("{base}.profile"),
                    "empty profile name",
                ));
            }
            check_tools(&format!("{base}.tools"), &agent.tools, &mut out);
            check_tools(&format!("{base}.tools_deny"), &agent.tools_deny, &mut out);
            let mut seen = BTreeSet::new();
            for (i, s) in agent.skills.iter().enumerate() {
                let path = format!("{base}.skills[{i}]");
                check_name(&path, "skill name", s, &mut out);
                if !seen.insert(s) {
                    out.push(Problem::new(path, format!("skill {s:?} is listed twice")));
                }
            }
        }

        let mut ids: BTreeMap<&str, usize> = BTreeMap::new();
        let mut kinds: BTreeMap<PhaseKind, usize> = BTreeMap::new();
        let mut last: Option<PhaseKind> = None;
        for (i, phase) in self.phases.iter().enumerate() {
            let base = format!("phases[{i}]");
            check_name(&format!("{base}.id"), "phase id", &phase.id, &mut out);
            if let Some(first) = ids.insert(&phase.id, i) {
                out.push(Problem::new(
                    format!("{base}.id"),
                    format!("phase id {:?} repeats phases[{first}]", phase.id),
                ));
            }
            if let Some(first) = kinds.insert(phase.kind, i) {
                out.push(Problem::new(
                    format!("{base}.kind"),
                    format!("phase kind {} repeats phases[{first}]", phase.kind),
                ));
            } else if let Some(prev) = last.filter(|prev| phase.kind < *prev) {
                out.push(Problem::new(
                    format!("{base}.kind"),
                    format!(
                        "phase kind {} comes after {prev}; phases must be in the order {}",
                        phase.kind,
                        PhaseKind::STRS.join(", ")
                    ),
                ));
            }
            last = Some(last.map_or(phase.kind, |l| l.max(phase.kind)));
            self.check_phase(&base, phase, &mut out);
        }
        out.extend(check_composition(
            self.acceptance,
            self.phases
                .iter()
                .enumerate()
                .map(|(i, p)| (format!("phases[{i}]"), p.kind)),
            "phases",
        ));
        out
    }

    fn check_phase(&self, base: &str, phase: &PhaseSpec, out: &mut Vec<Problem>) {
        if !self.agents.contains_key(&phase.agent) {
            out.push(Problem::new(
                format!("{base}.agent"),
                format!("agent {:?} is not defined in agents", phase.agent),
            ));
        }
        check_tools(&format!("{base}.tools"), &phase.tools, out);
        check_tools(&format!("{base}.tools_deny"), &phase.tools_deny, out);
        if let Some(h) = &phase.handoff {
            check_handoff(&format!("{base}.handoff"), h, out);
        }
        if let Some(check) = &phase.check {
            let cbase = format!("{base}.check");
            if !phase.kind.is_checkable() {
                out.push(Problem::new(
                    cbase.clone(),
                    format!("a {} phase has nothing to check", phase.kind),
                ));
            }
            if !self.agents.contains_key(&check.agent) {
                out.push(Problem::new(
                    format!("{cbase}.agent"),
                    format!("agent {:?} is not defined in agents", check.agent),
                ));
            }
            if check.max_rounds == Some(0) {
                out.push(Problem::new(
                    format!("{cbase}.max_rounds"),
                    "round limit must be at least 1",
                ));
            }
            check_tools(&format!("{cbase}.tools"), &check.tools, out);
            check_tools(&format!("{cbase}.tools_deny"), &check.tools_deny, out);
            if let Some(h) = &check.handoff {
                check_handoff(&format!("{cbase}.handoff"), h, out);
            }
        }
        if !phase.kind.has_correction_loop() {
            if phase.max_correction_rounds.is_some() {
                out.push(Problem::new(
                    format!("{base}.max_correction_rounds"),
                    format!(
                        "only a verify phase has correction rounds, not {}",
                        phase.kind
                    ),
                ));
            }
            if phase.on_no_accord.is_some() {
                out.push(Problem::new(
                    format!("{base}.on_no_accord"),
                    format!(
                        "only a verify phase has a phase-level on_no_accord (use check.on_no_accord), not {}",
                        phase.kind
                    ),
                ));
            }
        }
        if phase.max_correction_rounds == Some(0) {
            out.push(Problem::new(
                format!("{base}.max_correction_rounds"),
                "round limit must be at least 1",
            ));
        }
    }
}

/// Checks the set of phase kinds against each other and `acceptance`:
/// there are phases; breakdown/integrate/verify need implement; evidence
/// needs verify. `empty_path` locates the "no phases" problem.
pub(crate) fn check_composition(
    acceptance: Acceptance,
    phases: impl Iterator<Item = (String, PhaseKind)>,
    empty_path: &str,
) -> Vec<Problem> {
    let phases: Vec<_> = phases.collect();
    let mut out = Vec::new();
    if phases.is_empty() {
        out.push(Problem::new(empty_path, "a plan needs at least one phase"));
        return out;
    }
    let has = |k: PhaseKind| phases.iter().any(|(_, pk)| *pk == k);
    if !has(PhaseKind::Implement) {
        for (path, kind) in &phases {
            if kind.requires_implement() {
                out.push(Problem::new(
                    format!("{path}.kind"),
                    format!("a {kind} phase requires an implement phase"),
                ));
            }
        }
    }
    if acceptance == Acceptance::Evidence && !has(PhaseKind::Verify) {
        out.push(Problem::new(
            "acceptance",
            "acceptance: evidence requires a verify phase",
        ));
    }
    out
}

fn check_name(path: &str, what: &str, name: &str, out: &mut Vec<Problem>) {
    if !files::is_valid_name(name) {
        out.push(Problem::new(
            path,
            format!("{what} {name:?} {}", files::NAME_RULE),
        ));
    }
}

fn check_pick(path: &str, pick: &ProfilePick, out: &mut Vec<Problem>) {
    if let ProfilePick::OneOf(v) = pick {
        if v.is_empty() {
            out.push(Problem::new(path, "empty profile list"));
        }
        let mut seen = BTreeSet::new();
        for (i, n) in v.iter().enumerate() {
            if n == crate::spec::PROFILE_ASK {
                out.push(Problem::new(
                    format!("{path}[{i}]"),
                    "\"ask\" cannot be part of a list",
                ));
            } else if !seen.insert(n) {
                out.push(Problem::new(
                    format!("{path}[{i}]"),
                    format!("profile {n:?} is listed twice"),
                ));
            }
        }
    }
}

fn check_profile(ctx: &dyn ValidationContext, path: &str, name: &str, out: &mut Vec<Problem>) {
    if !name.is_empty() && name != crate::spec::PROFILE_ASK && ctx.profile_exists(name).is_none() {
        out.push(Problem::new(
            path,
            format!("profile {name:?} does not exist in config.json"),
        ));
    }
}

fn check_tools(path: &str, tools: &[String], out: &mut Vec<Problem>) {
    for (i, t) in tools.iter().enumerate() {
        if t.trim().is_empty() {
            out.push(Problem::new(format!("{path}[{i}]"), "empty tool name"));
        }
    }
}

fn check_handoff(path: &str, items: &[crate::enums::HandoffItem], out: &mut Vec<Problem>) {
    let mut seen = BTreeSet::new();
    for (i, h) in items.iter().enumerate() {
        if !seen.insert(*h) {
            out.push(Problem::new(
                format!("{path}[{i}]"),
                format!("handoff item {h} is listed twice"),
            ));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Profiles `claude` (provider claude) and `codex` (provider codex);
    /// skill `house-style`.
    pub(crate) fn ctx() -> impl ValidationContext {
        FnContext {
            profile: |n: &str| match n {
                "claude" | "claude-max" => Some("claude".to_owned()),
                "codex" => Some("codex".to_owned()),
                _ => None,
            },
            skill: |s: &str| s == "house-style",
        }
    }

    const BASE: &str = "\
version: 1
name: t
acceptance: evidence
agents:
  a: {profile: claude}
  b: {profile: [codex, claude]}
phases:
  - {id: design, kind: design, agent: a, check: {agent: b, max_rounds: 2}}
  - {id: implement, kind: implement, agent: a}
  - {id: verify, kind: verify, agent: b, max_correction_rounds: 2}
";

    fn problems(yaml: &str) -> Vec<Problem> {
        match PlanSpec::from_yaml(yaml) {
            Ok(p) => p.validate(&ctx()),
            Err(e) => e.problems().to_vec(),
        }
    }

    fn has(ps: &[Problem], path: &str, needle: &str) -> bool {
        ps.iter()
            .any(|p| p.path == path && p.message.contains(needle))
    }

    #[test]
    fn base_is_valid() {
        assert_eq!(problems(BASE), vec![]);
    }

    #[test]
    fn unknown_version() {
        let ps = problems(&BASE.replace("version: 1", "version: 2"));
        assert!(has(&ps, "version", "unknown version 2"), "{ps:?}");
    }

    #[test]
    fn unknown_field_reports_path() {
        let ps = problems(&BASE.replace("max_rounds: 2}", "max_rounds: 2, rounds: 3}"));
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0].path, "phases[0].check.rounds");
        assert_eq!(ps[0].line, Some(8));
        let ps = problems(&format!("{BASE}extra: 1\n"));
        assert_eq!(ps[0].path, "extra");
    }

    #[test]
    fn repeated_ids_and_kinds() {
        let y = BASE.replace(
            "  - {id: verify, kind: verify",
            "  - {id: implement, kind: implement, agent: a}\n  - {id: verify, kind: verify",
        );
        let ps = problems(&y);
        assert!(has(&ps, "phases[2].id", "repeats phases[1]"), "{ps:?}");
        assert!(has(&ps, "phases[2].kind", "repeats phases[1]"), "{ps:?}");
    }

    #[test]
    fn undefined_agents() {
        let ps = problems(
            &BASE
                .replace("agent: a, check", "agent: x, check")
                .replace("{agent: b,", "{agent: y,"),
        );
        assert!(
            has(&ps, "phases[0].agent", "\"x\" is not defined"),
            "{ps:?}"
        );
        assert!(has(&ps, "phases[0].check.agent", "\"y\""), "{ps:?}");
    }

    #[test]
    fn missing_profiles_and_skills() {
        let y = BASE.replace(
            "  b: {profile: [codex, claude]}",
            "  b: {profile: [codex, nope], skills: [house-style, missing, ../x]}\n  c: {profile: {default: claude, large: gone}}",
        );
        let ps = problems(&y);
        assert!(
            has(&ps, "agents.b.profile[1]", "\"nope\" does not exist"),
            "{ps:?}"
        );
        assert!(
            has(&ps, "agents.b.skills[1]", "\"missing\" does not exist"),
            "{ps:?}"
        );
        assert!(has(&ps, "agents.b.skills[2]", "must match"), "{ps:?}");
        assert!(has(&ps, "agents.c.profile.large", "\"gone\""), "{ps:?}");
        assert!(!ps.iter().any(|p| p.path == "agents.b.skills[0]"));
    }

    #[test]
    fn bad_profile_lists() {
        let y = BASE.replace("[codex, claude]", "[codex, codex, ask]");
        let ps = problems(&y);
        assert!(has(&ps, "agents.b.profile[1]", "twice"), "{ps:?}");
        assert!(has(&ps, "agents.b.profile[2]", "\"ask\""), "{ps:?}");
        let ps = problems(&BASE.replace("[codex, claude]", "[]"));
        assert!(has(&ps, "agents.b.profile", "empty profile list"), "{ps:?}");
    }

    #[test]
    fn requires_implement() {
        let y = BASE.replace("  - {id: implement, kind: implement, agent: a}\n", "");
        let ps = problems(&y);
        assert!(
            has(&ps, "phases[1].kind", "requires an implement phase"),
            "{ps:?}"
        );
        let y = "version: 1\nname: t\nacceptance: none\nagents: {a: {profile: claude}}\nphases:\n  - {id: b, kind: breakdown, agent: a}\n  - {id: i, kind: integrate, agent: a}\n";
        let ps = problems(y);
        assert!(
            has(&ps, "phases[0].kind", "breakdown phase requires"),
            "{ps:?}"
        );
        assert!(
            has(&ps, "phases[1].kind", "integrate phase requires"),
            "{ps:?}"
        );
    }

    #[test]
    fn kind_order() {
        let y = BASE.replace(
            "  - {id: design, kind: design, agent: a, check: {agent: b, max_rounds: 2}}\n  - {id: implement, kind: implement, agent: a}\n",
            "  - {id: implement, kind: implement, agent: a}\n  - {id: design, kind: design, agent: a}\n",
        );
        let ps = problems(&y);
        assert!(
            has(&ps, "phases[1].kind", "comes after implement"),
            "{ps:?}"
        );
    }

    #[test]
    fn evidence_needs_verify() {
        let y = BASE.replace(
            "  - {id: verify, kind: verify, agent: b, max_correction_rounds: 2}\n",
            "",
        );
        let ps = problems(&y);
        assert!(has(&ps, "acceptance", "requires a verify phase"), "{ps:?}");
        assert_eq!(
            problems(&y.replace("acceptance: evidence", "acceptance: user")),
            vec![]
        );
    }

    #[test]
    fn round_limits() {
        let ps = problems(
            &BASE
                .replace("max_rounds: 2", "max_rounds: 0")
                .replace("max_correction_rounds: 2", "max_correction_rounds: 0"),
        );
        assert!(
            has(&ps, "phases[0].check.max_rounds", "at least 1"),
            "{ps:?}"
        );
        assert!(
            has(&ps, "phases[2].max_correction_rounds", "at least 1"),
            "{ps:?}"
        );
        // Negative limits are rejected by the decoder, with the path.
        let ps = problems(&BASE.replace("max_rounds: 2", "max_rounds: -1"));
        assert_eq!(ps[0].path, "phases[0].check.max_rounds");
    }

    #[test]
    fn no_phases() {
        let y = "version: 1\nname: t\nacceptance: none\nagents: {a: {profile: claude}}\n";
        assert!(has(&problems(y), "phases", "at least one phase"));
        assert!(has(
            &problems(&format!("{y}phases: []\n")),
            "phases",
            "at least one"
        ));
    }

    #[test]
    fn misplaced_fields() {
        let y = BASE
            .replace(
                "  - {id: implement, kind: implement, agent: a}",
                "  - {id: implement, kind: implement, agent: a, max_correction_rounds: 2, on_no_accord: fail}",
            )
            .replace(
                "agent: b, max_correction_rounds: 2}",
                "agent: b, max_correction_rounds: 2, check: {agent: a}}",
            );
        let ps = problems(&y);
        assert!(
            has(&ps, "phases[1].max_correction_rounds", "only a verify"),
            "{ps:?}"
        );
        assert!(
            has(&ps, "phases[1].on_no_accord", "only a verify"),
            "{ps:?}"
        );
        assert!(has(&ps, "phases[2].check", "nothing to check"), "{ps:?}");
    }

    #[test]
    fn names_handoff_and_tools() {
        let y = BASE.replace("name: t", "name: Bad/Name").replace(
            "{id: implement, kind: implement, agent: a}",
            "{id: Impl, kind: implement, agent: a, handoff: [task, task], tools: [\" \"]}",
        );
        let ps = problems(&y);
        assert!(has(&ps, "name", "must match"), "{ps:?}");
        assert!(has(&ps, "phases[1].id", "must match"), "{ps:?}");
        assert!(has(&ps, "phases[1].handoff[1]", "twice"), "{ps:?}");
        assert!(has(&ps, "phases[1].tools[0]", "empty tool"), "{ps:?}");
    }

    #[test]
    fn reports_every_problem() {
        let y = BASE
            .replace("version: 1", "version: 9")
            .replace("max_rounds: 2", "max_rounds: 0")
            .replace("agent: a}", "agent: zz}");
        assert!(problems(&y).len() >= 3);
    }

    #[test]
    fn config_context() {
        let cfg = accord_core::Config::default();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("skills/house-style")).unwrap();
        std::fs::write(dir.path().join("skills/house-style/SKILL.md"), "x").unwrap();
        let c = ConfigContext {
            config: &cfg,
            config_dir: Some(dir.path()),
        };
        assert_eq!(c.profile_exists("codex").as_deref(), Some("codex"));
        assert_eq!(c.profile_exists("claude-fast"), None);
        assert!(c.skill_exists("house-style"));
        assert!(!c.skill_exists("other"));
        assert!(!c.skill_exists("../skills/house-style"));
    }
}
