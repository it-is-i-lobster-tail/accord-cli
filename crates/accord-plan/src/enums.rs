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
    /// These are the built-in kinds. A plan may define more under `kinds`
    /// (see [`PhaseKindRef`] and [`crate::KindSpec`]); code should use the
    /// predicates below and the `Ord` order rather than matching on
    /// variants.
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
    /// What the author of a custom phase kind produces.
    pub enum Produces("produces") {
        /// One document (title, summary, body), submitted with
        /// `accord_submit_output`, worked out in a read-only checkout.
        Document = "document",
        /// A commit in a writable task worktree, merged into the
        /// integration candidate with the task commits.
        Changes = "changes",
    }
}

/// The kind of a phase as written in a plan: one of the six built-in
/// kinds or the name of a kind the plan defines under `kinds`. On the wire
/// it is the kind's name, so files written before custom kinds stay valid.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PhaseKindRef {
    /// A built-in kind.
    Builtin(PhaseKind),
    /// A kind defined in the plan's `kinds`.
    Custom(String),
}

impl PhaseKindRef {
    /// The built-in kind, if this is one.
    pub fn builtin(&self) -> Option<PhaseKind> {
        match self {
            PhaseKindRef::Builtin(k) => Some(*k),
            PhaseKindRef::Custom(_) => None,
        }
    }

    /// The custom kind's name, if this is one.
    pub fn custom(&self) -> Option<&str> {
        match self {
            PhaseKindRef::Builtin(_) => None,
            PhaseKindRef::Custom(n) => Some(n),
        }
    }

    /// Whether this is a custom kind.
    pub fn is_custom(&self) -> bool {
        matches!(self, PhaseKindRef::Custom(_))
    }

    /// The kind's name.
    pub fn as_str(&self) -> &str {
        match self {
            PhaseKindRef::Builtin(k) => k.as_str(),
            PhaseKindRef::Custom(n) => n,
        }
    }

    /// Whether a phase of this kind may have a `check`: the checkable
    /// built-in kinds and every custom kind.
    pub fn is_checkable(&self) -> bool {
        self.builtin().is_none_or(PhaseKind::is_checkable)
    }

    /// Whether this is the built-in verify kind (correction loop).
    pub fn has_correction_loop(&self) -> bool {
        self.builtin().is_some_and(PhaseKind::has_correction_loop)
    }
}

impl From<PhaseKind> for PhaseKindRef {
    fn from(k: PhaseKind) -> Self {
        PhaseKindRef::Builtin(k)
    }
}

impl From<&str> for PhaseKindRef {
    fn from(s: &str) -> Self {
        s.parse::<PhaseKind>().map_or_else(
            |_| PhaseKindRef::Custom(s.to_owned()),
            PhaseKindRef::Builtin,
        )
    }
}

impl PartialEq<PhaseKind> for PhaseKindRef {
    fn eq(&self, other: &PhaseKind) -> bool {
        self.builtin() == Some(*other)
    }
}

impl ::std::fmt::Display for PhaseKindRef {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl ::serde::Serialize for PhaseKindRef {
    fn serialize<S: ::serde::Serializer>(&self, s: S) -> ::std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> ::serde::Deserialize<'de> for PhaseKindRef {
    fn deserialize<D: ::serde::Deserializer<'de>>(d: D) -> ::std::result::Result<Self, D::Error> {
        let s = <::std::borrow::Cow<'de, str> as ::serde::Deserialize>::deserialize(d)?;
        Ok(PhaseKindRef::from(s.as_ref()))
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

/// An entry of an `inputs` (or `handoff`) list: a built-in item, the id of
/// an earlier phase (everything it published), or `<phase id>.<field>`
/// (one published field). On the wire it is the item's name, the phase id
/// or `phase.field`; built-in item names win over phase ids.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Handoff {
    /// Preserve the receiving role's default inputs alongside explicit grants.
    Defaults,
    /// A built-in item.
    Item(HandoffItem),
    /// Everything the phase with this id published.
    Phase(String),
    /// One field a phase published: `(phase id, field name)`.
    Field(String, String),
}

/// What a phase receives: an entry of `inputs` (the same type as the
/// `handoff` entries it replaces).
pub type InputRef = Handoff;

impl Handoff {
    /// The wire string.
    pub fn as_str(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Handoff::Defaults => "$defaults".into(),
            Handoff::Item(i) => i.as_str().into(),
            Handoff::Phase(p) => p.as_str().into(),
            Handoff::Field(p, f) => format!("{p}.{f}").into(),
        }
    }

    /// The built-in item, if this is one.
    pub fn item(&self) -> Option<HandoffItem> {
        match self {
            Handoff::Item(i) => Some(*i),
            _ => None,
        }
    }

    /// The phase id, if this names a whole phase.
    pub fn phase(&self) -> Option<&str> {
        match self {
            Handoff::Phase(p) => Some(p),
            _ => None,
        }
    }

    /// `(phase id, field)`, if this names one field.
    pub fn field(&self) -> Option<(&str, &str)> {
        match self {
            Handoff::Field(p, f) => Some((p, f)),
            _ => None,
        }
    }

    /// The phase this entry draws on (whole phase or one of its fields).
    pub fn source_phase(&self) -> Option<&str> {
        match self {
            Handoff::Defaults | Handoff::Item(_) => None,
            Handoff::Phase(p) | Handoff::Field(p, _) => Some(p),
        }
    }
}

impl From<HandoffItem> for Handoff {
    fn from(i: HandoffItem) -> Self {
        Handoff::Item(i)
    }
}

impl From<&str> for Handoff {
    fn from(s: &str) -> Self {
        if s == "$defaults" {
            return Handoff::Defaults;
        }
        if let Some((p, f)) = s.split_once('.') {
            return Handoff::Field(p.to_owned(), f.to_owned());
        }
        s.parse::<HandoffItem>()
            .map_or_else(|_| Handoff::Phase(s.to_owned()), Handoff::Item)
    }
}

impl PartialEq<HandoffItem> for Handoff {
    fn eq(&self, other: &HandoffItem) -> bool {
        self.item() == Some(*other)
    }
}

impl ::std::fmt::Display for Handoff {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        f.write_str(&self.as_str())
    }
}

impl ::serde::Serialize for Handoff {
    fn serialize<S: ::serde::Serializer>(&self, s: S) -> ::std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.as_str())
    }
}

impl<'de> ::serde::Deserialize<'de> for Handoff {
    fn deserialize<D: ::serde::Deserializer<'de>>(d: D) -> ::std::result::Result<Self, D::Error> {
        let s = <::std::borrow::Cow<'de, str> as ::serde::Deserialize>::deserialize(d)?;
        Ok(Handoff::from(s.as_ref()))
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
    fn kind_refs_and_handoff_round_trip() {
        let k: PhaseKindRef = serde_json::from_str("\"design\"").unwrap();
        assert_eq!(k, PhaseKind::Design);
        let c: PhaseKindRef = serde_json::from_str("\"threat-model\"").unwrap();
        assert_eq!(c.custom(), Some("threat-model"));
        assert!(c.is_checkable() && !c.has_correction_loop());
        assert_eq!(serde_json::to_string(&c).unwrap(), "\"threat-model\"");
        let h: Handoff = serde_json::from_str("\"brief\"").unwrap();
        assert_eq!(h, HandoffItem::Brief);
        let h: Handoff = serde_json::from_str("\"threats\"").unwrap();
        assert_eq!(h.phase(), Some("threats"));
        let h: Handoff = serde_json::from_str("\"threats.risk_level\"").unwrap();
        assert_eq!(h.field(), Some(("threats", "risk_level")));
        assert_eq!(h.source_phase(), Some("threats"));
        assert_eq!(serde_json::to_string(&h).unwrap(), "\"threats.risk_level\"");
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
