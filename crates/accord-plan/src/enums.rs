//! Closed string sets used by plan, selector and project files.
//!
//! Every enum here serialises as its lowercase wire string and implements
//! `Display`, `FromStr` (with [`ParseEnumError`]) and `ALL` / `STRS` /
//! `as_str`, like the enums in `accord-core`.

use accord_core::ParseEnumError;

/// Declares a string-valued enum with `as_str`, `ALL`, `STRS`, `Display`,
/// `FromStr`, `AsRef<str>` and string (de)serialisation. Variant order is
/// the declaration order, which is also the `Ord` order.
macro_rules! plan_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident ($what:literal) {
            $( $(#[$vmeta:meta])* $variant:ident = $s:literal ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        $vis enum $name {
            $( $(#[$vmeta])* $variant ),+
        }

        impl $name {
            /// Every variant, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            /// Every wire string, in declaration order.
            pub const STRS: &'static [&'static str] = &[$($s),+];

            /// The wire string.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $s),+
                }
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl ::std::convert::AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl ::std::str::FromStr for $name {
            type Err = ParseEnumError;
            fn from_str(s: &str) -> ::std::result::Result<Self, Self::Err> {
                match s {
                    $($s => Ok($name::$variant),)+
                    _ => Err(ParseEnumError {
                        what: $what,
                        value: s.to_owned(),
                        expected: Self::STRS,
                    }),
                }
            }
        }

        impl ::serde::Serialize for $name {
            fn serialize<S: ::serde::Serializer>(&self, s: S) -> ::std::result::Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(d: D) -> ::std::result::Result<Self, D::Error> {
                let s = <::std::borrow::Cow<'de, str> as ::serde::Deserialize>::deserialize(d)?;
                s.parse().map_err(<D::Error as ::serde::de::Error>::custom)
            }
        }
    };
}

plan_enum! {
    /// How hard an objective is. Fixed and ordered:
    /// `trivial < small < medium < large`.
    pub enum Difficulty("difficulty") {
        /// A one-line or mechanical change.
        Trivial = "trivial",
        /// A small, well-understood change.
        Small = "small",
        /// The usual objective.
        Medium = "medium",
        /// Wide blast radius or high uncertainty.
        Large = "large",
    }
}

impl Default for Difficulty {
    /// [`Difficulty::Medium`].
    fn default() -> Self {
        Difficulty::Medium
    }
}

plan_enum! {
    /// What a phase produces. Phases of a plan appear in this order, each
    /// kind at most once.
    ///
    /// The set is closed for now (whether plans may define their own kinds
    /// is undecided); code should use the predicates below and the `Ord`
    /// order rather than matching on variants.
    pub enum PhaseKind("phase kind") {
        /// Produces the research brief.
        Research = "research",
        /// Produces design sections and a baseline.
        Design = "design",
        /// Produces the work plan and its tasks.
        Breakdown = "breakdown",
        /// Produces a commit per task.
        Implement = "implement",
        /// Produces the integration candidate.
        Integrate = "integrate",
        /// Produces evidence per criterion.
        Verify = "verify",
    }
}

impl PhaseKind {
    /// Whether a phase of this kind may have a `check` (its result is
    /// something a checker gives a verdict on): design, breakdown,
    /// implement.
    pub fn is_checkable(self) -> bool {
        matches!(
            self,
            PhaseKind::Design | PhaseKind::Breakdown | PhaseKind::Implement
        )
    }

    /// Whether a phase of this kind is only valid when an `implement` phase
    /// is present: breakdown, integrate, verify.
    pub fn requires_implement(self) -> bool {
        matches!(
            self,
            PhaseKind::Breakdown | PhaseKind::Integrate | PhaseKind::Verify
        )
    }

    /// Whether phases of this kind run a correction loop
    /// (`max_correction_rounds`, phase-level `on_no_accord`): verify.
    pub fn has_correction_loop(self) -> bool {
        matches!(self, PhaseKind::Verify)
    }
}

plan_enum! {
    /// How an objective completes.
    pub enum Acceptance("acceptance") {
        /// Every required criterion has passing current evidence (needs a
        /// `verify` phase).
        Evidence = "evidence",
        /// All phases are done and the user accepts the result.
        User = "user",
        /// All phases are done.
        None = "none",
    }
}

plan_enum! {
    /// Whether agents of a phase may ask the user questions.
    pub enum Questions("questions") {
        /// Agents may ask.
        Allowed = "allowed",
        /// Agents may not ask.
        Forbidden = "forbidden",
    }
}

impl Default for Questions {
    /// [`Questions::Allowed`].
    fn default() -> Self {
        Questions::Allowed
    }
}

plan_enum! {
    /// What happens when a job's attempts run out.
    pub enum OnAttemptsExhausted("on_attempts_exhausted") {
        /// Ask the user.
        AskHuman = "ask_human",
        /// Fail the objective.
        Fail = "fail",
    }
}

impl Default for OnAttemptsExhausted {
    /// [`OnAttemptsExhausted::AskHuman`].
    fn default() -> Self {
        OnAttemptsExhausted::AskHuman
    }
}

plan_enum! {
    /// What happens when a check's (or verify's correction) rounds run out
    /// without agreement.
    pub enum OnNoAccord("on_no_accord") {
        /// Ask the user: accept, allow more rounds, stop, or guidance.
        AskHuman = "ask_human",
        /// Fail the objective.
        Fail = "fail",
        /// Accept the author's latest result; open objections become
        /// non-blocking findings.
        Accept = "accept",
    }
}

impl Default for OnNoAccord {
    /// [`OnNoAccord::AskHuman`].
    fn default() -> Self {
        OnNoAccord::AskHuman
    }
}

plan_enum! {
    /// An item placed in an agent's prompt.
    pub enum HandoffItem("handoff item") {
        /// The objective.
        Objective = "objective",
        /// Its acceptance criteria.
        Criteria = "criteria",
        /// The research brief.
        Brief = "brief",
        /// The design.
        Design = "design",
        /// Recorded decisions.
        Decisions = "decisions",
        /// The work plan.
        WorkPlan = "work_plan",
        /// The current task.
        Task = "task",
        /// The diff under review.
        Diff = "diff",
        /// Findings.
        Findings = "findings",
        /// Verification evidence.
        Evidence = "evidence",
        /// The user's answers.
        Answers = "answers",
    }
}

plan_enum! {
    /// How the selector chooses a plan.
    pub enum SelectorMode("selector mode") {
        /// A `select` job: the selector agent reports a difficulty.
        Agent = "agent",
        /// No selector job: `default_plan` at `default_difficulty`.
        Fixed = "fixed",
        /// The user is asked for plan and difficulty.
        Ask = "ask",
    }
}

impl Default for SelectorMode {
    /// [`SelectorMode::Fixed`].
    fn default() -> Self {
        SelectorMode::Fixed
    }
}

plan_enum! {
    /// When the user confirms the selector's choice.
    pub enum Confirm("confirm") {
        /// Never.
        Never = "never",
        /// Always.
        Always = "always",
        /// When the difficulty is `large`.
        Large = "large",
    }
}

impl Default for Confirm {
    /// [`Confirm::Never`].
    fn default() -> Self {
        Confirm::Never
    }
}

impl Confirm {
    /// Whether a selection at `difficulty` must be confirmed by the user.
    pub fn applies(self, difficulty: Difficulty) -> bool {
        match self {
            Confirm::Never => false,
            Confirm::Always => true,
            Confirm::Large => difficulty == Difficulty::Large,
        }
    }
}

plan_enum! {
    /// Who chose a resolved plan (recorded with the selection decision).
    pub enum SelectionSource("selection source") {
        /// Given when the objective was started or re-planned.
        User = "user",
        /// The project's entry in `projects.yaml`.
        ProjectDefault = "project_default",
        /// The selector agent's difficulty, mapped by the rules.
        SelectorAgent = "selector_agent",
        /// The selector's rule for its default difficulty.
        Rule = "rule",
        /// The selector's defaults without a rule (or the built-in default).
        Default = "default",
    }
}

impl Default for SelectionSource {
    /// [`SelectionSource::Default`].
    fn default() -> Self {
        SelectionSource::Default
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn difficulty_is_ordered_and_parses() {
        assert!(Difficulty::Trivial < Difficulty::Small);
        assert!(Difficulty::Small < Difficulty::Medium);
        assert!(Difficulty::Medium < Difficulty::Large);
        assert_eq!("large".parse::<Difficulty>(), Ok(Difficulty::Large));
        let e = "huge".parse::<Difficulty>().unwrap_err();
        assert!(e.to_string().contains("trivial, small, medium, large"));
    }

    #[test]
    fn kind_order_and_predicates() {
        let mut sorted = PhaseKind::ALL.to_vec();
        sorted.sort();
        assert_eq!(sorted, PhaseKind::ALL);
        assert!(PhaseKind::Implement.is_checkable());
        assert!(!PhaseKind::Verify.is_checkable());
        assert!(PhaseKind::Verify.requires_implement());
        assert!(!PhaseKind::Design.requires_implement());
        assert!(PhaseKind::Verify.has_correction_loop());
    }

    #[test]
    fn serde_uses_wire_strings() {
        assert_eq!(
            serde_json::to_string(&HandoffItem::WorkPlan).unwrap(),
            "\"work_plan\""
        );
        let s: SelectionSource = serde_json::from_str("\"project_default\"").unwrap();
        assert_eq!(s, SelectionSource::ProjectDefault);
        assert!(Confirm::Large.applies(Difficulty::Large));
        assert!(!Confirm::Large.applies(Difficulty::Medium));
    }
}
