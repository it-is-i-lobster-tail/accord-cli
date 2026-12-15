//! Interface requests as the board stores them: what an agent asked for,
//! the amendment the service proposed, and how it ended. Stored on the
//! `interface_request` question (`Question::interface`).

use accord_plan::{InterfaceChange, InterfaceRequest};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Answer option: amend this objective's plan.
pub const OPT_ADD: &str = "add";
/// Answer option: amend this objective's plan and save the change to the
/// plan file.
pub const OPT_ADD_AND_SAVE: &str = "add_and_save";
/// Answer option: the user supplies the value once (answer text, or a typed
/// `value`); no plan change.
pub const OPT_ANSWER: &str = "answer";
/// Answer option: refuse (optional text is handed to the agent).
pub const OPT_DECLINE: &str = "decline";

/// The amended plan file offered for saving.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PlanFileChange {
    /// The plan name (`plans/<name>.yaml`).
    pub name: String,
    /// The amended YAML.
    pub yaml: String,
    /// Whether saving rewrites the file and loses its comments.
    #[serde(default)]
    pub comments_lost: bool,
}

/// One interface request (the `interface` of an `interface_request`
/// question).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InterfaceAsk {
    /// Versions reviewed in this proposal. Legacy proposals require a fresh decision.
    #[serde(default)]
    pub base_decision: String,
    /// SHA-256 of the reviewed plan file.
    #[serde(default)]
    pub base_yaml_hash: String,
    /// The asking phase.
    pub asker_phase: String,
    /// The asking job.
    #[serde(default)]
    pub asker_job: String,
    /// The asking assignment.
    #[serde(default)]
    pub asker_assignment: String,
    /// The request, as validated.
    pub request: InterfaceRequest,
    /// Why the agent needs it.
    #[serde(default)]
    pub why: String,
    /// What the agent would do without it.
    #[serde(default)]
    pub without_it: String,
    /// The concrete changes the amendment makes.
    #[serde(default)]
    pub changes: Vec<InterfaceChange>,
    /// The amended resolved plan (stored as the objective's plan on *add*).
    #[serde(default)]
    pub resolved: Value,
    /// The change as a YAML diff of the plan.
    #[serde(default)]
    pub diff: String,
    /// The amended plan file, when it can be saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PlanFileChange>,
    /// Why saving is not offered (empty when it is).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file_note: String,
    /// Whether the supplying phase had finished when the request was made
    /// (a `supply` job publishes the field on *add*).
    #[serde(default)]
    pub supplier_finished: bool,
    /// How it ended: empty while open, else `added`, `saved`, `answered`
    /// or `declined`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub outcome: String,
    /// The configuration commit *add and save* produced.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub commit: String,
    /// Whether the supply job published the field.
    #[serde(default)]
    pub supplied: bool,
}

impl InterfaceAsk {
    /// Whether a worker receives this request's outcome.
    pub fn for_role(&self, phase: &str, checker: bool) -> bool {
        self.asker_phase == phase && self.request.field_checker().is_none_or(|c| c == checker)
    }

    /// `(supplying phase, field name)` of a field request.
    pub fn field_target(&self) -> Option<(&str, &str)> {
        match &self.request {
            InterfaceRequest::Field {
                from_phase, name, ..
            } => Some((from_phase.as_str(), name.as_str())),
            InterfaceRequest::TalkTo { .. } => None,
        }
    }

    /// The identity of a request for "repeating a declined request": kind,
    /// supplier / target, asker and name.
    pub fn signature(&self) -> String {
        match &self.request {
            InterfaceRequest::Field {
                from_phase,
                to_phase,
                checker,
                name,
                ..
            } => format!(
                "field:{from_phase}:{to_phase}:{name}{}",
                if *checker { ":checker" } else { "" }
            ),
            InterfaceRequest::TalkTo {
                from_phase, target, ..
            } => format!(
                "talk_to:{from_phase}:{}",
                serde_json::to_string(target).unwrap_or_default()
            ),
        }
    }

    /// Whether a supply job is still owed: a field added for a supplier
    /// that had finished, not yet supplied.
    pub fn supply_pending(&self) -> bool {
        self.field_target().is_some()
            && self.supplier_finished
            && matches!(self.outcome.as_str(), "added" | "saved")
            && !self.supplied
    }
}
