//! Typed data: declared outputs submitted with a terminal report (validated
//! against the objective's plan, then stored in the phase's published
//! record), interface requests (`interface.request`, the
//! `interface_request` question and its four answers) and `supply` jobs
//! (`field.supply`).
//!
//! * A terminal report's `data` is checked with
//!   [`accord_plan::validate_outputs`] against the phase's declared outputs
//!   (unknown fields, missing required fields and type errors, every one
//!   with its path); a name the service fills itself is refused; then the
//!   [`DeferredCheck`]s run through the [`accord_core::WorkspaceInspector`]
//!   (a file in the attempt's workspace, a commit in the repository). Any
//!   problem refuses the whole report with `invalid` whose details are
//!   `{"kind": "validation", "problems": [{path, message}]}`.
//! * A phase of a custom `document` kind without declared outputs keeps
//!   taking free-form `data` (stored with the document, as before).
//! * The service fills built-in fields itself (see
//!   `accord_board::Board::phase_published`); what it must remember is
//!   stored in the published record's `service` map (implement: `files`).

use accord_board::{
    Board, InterfaceAsk, OPT_ADD, OPT_ADD_AND_SAVE, OPT_ANSWER, OPT_DECLINE, PlanFileChange,
};
use accord_core::ops::{FieldSupply, InterfaceRequest as RequestOp};
use accord_core::record::{
    Escalation, Kind, Published, PublishedState, Question, QuestionOption, QuestionState,
};
use accord_core::{Error, EventType, JobKind, Result, WorkspaceInspector, WorkspaceRef};
use accord_plan::{
    AmendOutcome, DeferredCheck, FieldSpec, FieldType, InterfaceRequest, Problem, ResolvedPhase,
    ResolvedPlan, SelectionSource, TalkTarget, TalkWhen, deferred_checks, deferred_output_checks,
    propose_interface, validate_outputs, validate_value,
};
use serde_json::{Value, json};

use crate::wtx::{COORDINATOR, Wtx, to_value};

/// `details.kind` of a refusal listing problems with paths.
pub const VALIDATION: &str = "validation";
/// `details.kind` of the refusal that answers an interface request whose
/// data is already available (`details.path` names it).
pub const ALREADY_AVAILABLE: &str = "already_available";

/// Outcome strings of an interface request.
pub(crate) const OUT_ADDED: &str = "added";
pub(crate) const OUT_SAVED: &str = "saved";
pub(crate) const OUT_ANSWERED: &str = "answered";
pub(crate) const OUT_DECLINED: &str = "declined";
const OUT_SUPERSEDED: &str = "superseded";

/// An `invalid` error listing `problems` (`details.kind = "validation"`).
pub fn validation_error(message: &str, problems: &[Problem]) -> Error {
    let lines: Vec<String> = problems
        .iter()
        .map(|p| {
            if p.path.is_empty() {
                p.message.clone()
            } else {
                format!("{}: {}", p.path, p.message)
            }
        })
        .collect();
    Error::invalid(format!("{message}: {}", lines.join("; "))).with_details(json!({
        "kind": VALIDATION,
        "problems": problems,
    }))
}

fn field_path(prefix: &str, p: &Problem) -> Problem {
    p.clone().prefixed(prefix)
}

/// The field type of a request as a short label, for questions.
fn describe(req: &InterfaceRequest) -> String {
    match req {
        InterfaceRequest::Field {
            from_phase,
            name,
            field,
            ..
        } => format!(
            "field {name} ({}) from phase {from_phase}",
            field.type_label()
        ),
        InterfaceRequest::TalkTo { target, when, .. } => match target {
            TalkTarget::Human => format!("leave to ask the user ({when})"),
            TalkTarget::Phase(p) => format!("leave to consult phase {p} ({when})"),
        },
    }
}

/// Called outside the writer. Preserve the declaration order and field
/// paths when mapping a single batch of commit results back to the report.
pub(crate) fn inspect_checks(
    inspector: &dyn WorkspaceInspector,
    at: &WorkspaceRef,
    checks: &[DeferredCheck],
) -> Result<Vec<Problem>> {
    let commits: Vec<_> = checks
        .iter()
        .filter_map(|check| match check {
            DeferredCheck::CommitExists { commit, .. } => Some(commit.clone()),
            _ => None,
        })
        .collect();
    let mut found = if commits.is_empty() {
        Vec::new()
    } else {
        inspector.commits_exist(&at.repo_path, &commits)?
    }
    .into_iter();
    if found.len() != commits.len() {
        return Err(Error::internal("incomplete batch of commit results"));
    }
    let mut problems = Vec::new();
    for check in checks {
        match check {
            DeferredCheck::FileExists { path, file } => {
                if inspector.file_exists(at, file)? == Some(false) {
                    problems.push(Problem::new(
                        path,
                        format!("file {file:?} does not exist in your workspace"),
                    ));
                }
            }
            DeferredCheck::CommitExists { path, commit } => {
                if found.next() == Some(Some(false)) {
                    problems.push(Problem::new(
                        path,
                        format!("commit {commit} does not exist in the repository"),
                    ));
                }
            }
        }
    }
    Ok(problems)
}

impl Wtx<'_, '_> {
    /// The phase of the reporting agent's job.
    pub(crate) fn agent_phase(&self, b: &Board) -> Option<ResolvedPhase> {
        let a = self.agent.as_ref()?;
        let plan = b.plan()?;
        let phase = crate::plan::job_phase_id(a.job.input.as_ref());
        crate::plan::job_phase(plan, a.job.kind, phase).cloned()
    }

    /// Where the reporting attempt works.
    fn workspace_ref(&self) -> Result<Option<WorkspaceRef>> {
        let Some(a) = &self.agent else {
            return Ok(None);
        };
        let (_, od) = self.objective()?;
        Ok(Some(WorkspaceRef {
            objective_id: self.obj_id.clone(),
            repo_path: od.repo_path,
            kind: a.job.kind,
            subject_id: a.job.subject_id.clone(),
            assignment_id: a.assignment.id.clone(),
        }))
    }

    /// Runs the repository checks `checks` (skipped when no inspector is
    /// configured or it cannot tell).
    pub(crate) fn run_deferred(&self, what: &str, checks: Vec<DeferredCheck>) -> Result<()> {
        if checks.is_empty() || self.eng.inspector().is_none() {
            return Ok(());
        }
        let Some(at) = self.workspace_ref()? else {
            return Ok(());
        };
        let repository = self.eng.repository(self.rtx(), &self.obj_id)?;
        let subject_rev = match self.tx.get_record(&at.subject_id) {
            Ok(r) => Some(r.rev),
            // Some jobs are scoped to a phase, not a record.
            Err(accord_store::StoreError::NotFound(_)) => None,
            Err(e) => return Err(e.into()),
        };
        let problems = self
            .git
            .check_references(repository, at, subject_rev, checks)?;
        if problems.is_empty() {
            Ok(())
        } else {
            Err(validation_error(what, &problems))
        }
    }

    /// Validates the declared outputs a terminal submission of `phase`
    /// carries; returns what to store (`None`: nothing submitted). Reports
    /// by the user or the coordinator only check the reserved grouping key.
    pub(crate) fn check_outputs(
        &self,
        phase: &ResolvedPhase,
        data: Option<&Value>,
    ) -> Result<Option<Value>> {
        let data = data.filter(|v| !v.is_null());
        let builtin = phase.builtin_outputs();
        let mut problems = Vec::new();
        if let Some(key) = builtin.scope.group_key()
            && (phase.outputs.declared.contains_key(key)
                || data.is_some_and(|v| v.get(key).is_some()))
            && let Some(message) = builtin.scope.group_conflict(key)
        {
            problems.push(Problem::new(format!("data.{key}"), message));
        }
        if self.agent.is_none() {
            if !problems.is_empty() {
                return Err(validation_error(
                    &format!("phase {} has a reserved output", phase.id),
                    &problems,
                ));
            }
            return Ok(data.cloned());
        }
        if let Some(v) = data
            && !v.is_object()
        {
            return Err(validation_error(
                "data is invalid",
                &[Problem::new("data", "must be a JSON object")],
            ));
        }
        let declared = &phase.outputs.declared;
        if let Some(Value::Object(m)) = data {
            for k in m.keys() {
                if builtin.fields.contains_key(k) {
                    problems.push(Problem::new(
                        format!("data.{k}"),
                        "is filled in by the service; do not submit it",
                    ));
                }
            }
        }
        if declared.is_empty() && phase.is_document() {
            // Free-form document fields must still respect the built-in names.
            return if problems.is_empty() {
                Ok(data.cloned())
            } else {
                Err(validation_error("data is invalid", &problems))
            };
        }
        let v = data.cloned().unwrap_or(Value::Null);
        for p in validate_outputs(declared, &v) {
            let p = field_path("data", &p);
            if !problems.iter().any(|q: &Problem| q.path == p.path) {
                problems.push(p);
            }
        }
        if !problems.is_empty() {
            return Err(validation_error(
                &format!(
                    "the data of phase {} does not match its declared outputs",
                    phase.id
                ),
                &problems,
            ));
        }
        let checks = deferred_output_checks(declared, &v)
            .into_iter()
            .map(|c| match c {
                DeferredCheck::FileExists { path, file } => DeferredCheck::FileExists {
                    path: format!("data.{path}"),
                    file,
                },
                DeferredCheck::CommitExists { path, commit } => DeferredCheck::CommitExists {
                    path: format!("data.{path}"),
                    commit,
                },
            })
            .collect();
        self.run_deferred(
            &format!(
                "the data of phase {} refers to what does not exist",
                phase.id
            ),
            checks,
        )?;
        Ok(data.cloned())
    }

    /// Changes phase `phase_id`'s published record (created on first use);
    /// writes only when something changed.
    pub(crate) fn store_published(
        &mut self,
        phase_id: &str,
        f: impl FnOnce(&mut Published),
    ) -> Result<()> {
        match self
            .tx
            .get_record_by_key(&self.obj_id, Kind::Published, phase_id)
        {
            Ok(r) => {
                let mut d = r.decode::<Published>()?;
                let old = d.clone();
                f(&mut d);
                if d != old {
                    self.update(&r.id, "", &d, COORDINATOR)?;
                }
                Ok(())
            }
            Err(accord_store::StoreError::NotFound(_)) => {
                let empty = Published {
                    phase: phase_id.to_owned(),
                    ..Published::default()
                };
                let mut d = empty.clone();
                f(&mut d);
                if d != empty {
                    let id = self.derived_id(Kind::Published.id_prefix());
                    self.create(
                        &id,
                        Kind::Published,
                        phase_id,
                        PublishedState::Current.as_str(),
                        &d,
                        COORDINATOR,
                    )?;
                }
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Stores the declared outputs a submission of `phase` for `subject`
    /// (result record or task) carried (`None` clears an earlier one).
    pub(crate) fn store_submitted(
        &mut self,
        phase: &str,
        subject: &str,
        data: Option<Value>,
    ) -> Result<()> {
        self.store_published(phase, |p| match data {
            Some(v) => {
                p.submitted.insert(subject.to_owned(), v);
            }
            None => {
                p.submitted.remove(subject);
            }
        })
    }

    // ------------------------------------------------------------ interface requests

    /// `interface.request`: validates the request against the objective's
    /// plan, refuses what cannot be made valid, answers "already available"
    /// (an `invalid` refusal with `details.kind = "already_available"` and
    /// the data path), else raises an `interface_request` question with the
    /// YAML diff.
    pub(crate) fn interface_request(&mut self, p: &RequestOp) -> Result<()> {
        let Some(a) = self.agent.clone() else {
            return Err(Error::forbidden("interface requests come from agents"));
        };
        let b = self.board()?;
        let plan = b
            .plan()
            .cloned()
            .ok_or_else(|| Error::gate("the objective's plan is still being chosen"))?;
        let phase = self
            .agent_phase(&b)
            .ok_or_else(|| Error::gate("your job does not belong to a phase of the plan"))?;
        if phase.max_interface_requests == 0 {
            return Err(Error::forbidden(format!(
                "the plan turns interface requests off for phase {}",
                phase.id
            )));
        }
        if crate::validation::blank(&p.why) {
            return Err(validation_error(
                "the interface request is incomplete",
                &[Problem::new("why", "say why you need it")],
            ));
        }
        let req = build_request(p, &phase.id, crate::plan::is_checker(a.job.kind))?;
        let ticket = crate::tickets::ticket(&a.job, p.ticket_blocks, &p.part, "")?;
        let probe = InterfaceAsk {
            base_decision: String::new(),
            base_yaml_hash: String::new(),
            asker_phase: phase.id.clone(),
            asker_job: a.job.id.clone(),
            asker_assignment: a.assignment.id.clone(),
            request: req.clone(),
            why: p.why.trim().to_owned(),
            without_it: p.without_it.trim().to_owned(),
            changes: Vec::new(),
            resolved: Value::Null,
            diff: String::new(),
            file: None,
            file_note: String::new(),
            supplier_finished: false,
            source_revision: Vec::new(),
            outcome: String::new(),
            commit: String::new(),
            supplied: false,
        };
        let sig = probe.signature();
        let asks = b.interface_asks();
        if let Some((q, _)) = asks
            .iter()
            .find(|(_, x)| x.signature() == sig && x.outcome == OUT_DECLINED)
        {
            return Err(validation_error(
                "the interface request is refused",
                &[Problem::new(
                    "",
                    format!(
                        "the user declined this request already (question {}); do not repeat it — work with what you have",
                        q.rec.id
                    ),
                )],
            ));
        }
        if let Some((q, _)) = asks
            .iter()
            .find(|(q, x)| x.signature() == sig && q.state == QuestionState::Open)
        {
            return Err(Error::gate(format!(
                "this request is already waiting for the user (question {}); finish your run with your terminal tool, your job runs again with the outcome",
                q.rec.id
            )));
        }
        let used = asks
            .iter()
            .filter(|(_, x)| x.asker_phase == phase.id && x.outcome != OUT_SUPERSEDED)
            .count();
        let bound = usize::try_from(phase.max_interface_requests).unwrap_or(usize::MAX);
        if used >= bound {
            return Err(validation_error(
                "the interface request is refused",
                &[Problem::new(
                    "",
                    format!(
                        "phase {} has used its {bound} interface request(s) for this objective",
                        phase.id
                    ),
                )],
            ));
        }
        let ask = self.prepare_interface(&b, &plan, probe)?;
        let agent = if a.assignment.agent.is_empty() {
            a.assignment.persona.as_str().to_owned()
        } else {
            a.assignment.agent.clone()
        };
        let mut q = Self::interface_question(&phase.id, &agent, &ask)?;
        q.blocks = match a.job.kind {
            _ if ticket.blocks == accord_core::record::TicketBlocks::Nothing => Vec::new(),
            JobKind::Implement | JobKind::Review => vec![a.job.subject_id.clone()],
            _ => Vec::new(),
        };
        q.source = self.actor_string();
        q.subject_id = format!("{}:{}", phase.id, used + 1);
        q.ticket = Some(ticket);
        self.create_interface_question(q)
    }

    fn prepare_interface(
        &self,
        b: &Board,
        plan: &ResolvedPlan,
        mut ask: InterfaceAsk,
    ) -> Result<InterfaceAsk> {
        // The plan file: as recorded when the objective chose its plan, and
        // now (what saving would change).
        let (_, od) = self.objective()?;
        let recorded_commit = od
            .plan
            .as_ref()
            .map(|x| x.config_commit.clone())
            .unwrap_or_default();
        let src = self.eng.plan_source();
        let current = self.git.plan_text(src.as_ref(), &plan.plan, "")?;
        let recorded = if recorded_commit.is_empty() {
            current.clone()
        } else {
            self.git
                .plan_text(src.as_ref(), &plan.plan, &recorded_commit)?
        };
        let amendment = propose_interface(plan, current.as_deref(), &ask.request)
            .map_err(|probs| validation_error("the interface request cannot be made", &probs))?;
        if amendment.outcome == AmendOutcome::AlreadyAvailable {
            let (availability, message, paths) = match &ask.request {
                InterfaceRequest::Field {
                    from_phase,
                    name,
                    checker,
                    ..
                } => {
                    let inputs = b.job_inputs(plan.phase_by_id(&ask.asker_phase), *checker);
                    let paths = plan
                        .phase_by_id(from_phase)
                        .map(|source| inputs.field_paths(source, name))
                        .unwrap_or_default();
                    if paths.is_empty() {
                        (
                            "not_published",
                            format!(
                                "The plan grants {from_phase}.{name}, but the source has published no value. Continue without it if optional or check accord_checkin again after the source updates."
                            ),
                            paths,
                        )
                    } else {
                        (
                            "published",
                            format!("Read {} in accord_checkin.", paths.join(", ")),
                            paths,
                        )
                    }
                }
                InterfaceRequest::TalkTo { target, when, .. } => (
                    "consultation",
                    if *when == TalkWhen::NoAccord {
                        format!(
                            "The plan grants consultation with {target} when a review stalls. The coordinator initiates it."
                        )
                    } else {
                        match target {
                            TalkTarget::Phase(id) => format!(
                                "Call accord_consult with phase set to {id} and your question."
                            ),
                            TalkTarget::Human => {
                                "Call accord_ask_question to request a user decision.".into()
                            }
                        }
                    },
                    vec!["talk_to".to_owned()],
                ),
            };
            return Err(
                Error::invalid(format!("already available: {message}")).with_details(json!({
                    "kind": ALREADY_AVAILABLE, "availability": availability,
                    "path": paths.first(), "paths": paths, "next": message
                })),
            );
        }
        ask.file = None;
        ask.file_note.clear();
        ask.base_decision = od
            .plan
            .as_ref()
            .map(|p| p.decision_id.clone())
            .unwrap_or_default();
        ask.base_yaml_hash = current
            .as_deref()
            .map(accord_core::ids::sha256_hex)
            .unwrap_or_default();
        ask.changes.clone_from(&amendment.changes);
        let mut amended = amendment.resolved.clone();
        amended.source = SelectionSource::User;
        ask.resolved = to_value(&amended)?;
        ask.diff.clone_from(&amendment.diff);
        let changed_file = current != recorded;
        match (&amendment.file, amendment.file_problems.is_empty()) {
            (Some(f), true) => {
                ask.file = Some(PlanFileChange {
                    name: plan.plan.clone(),
                    yaml: f.yaml.clone(),
                    comments_lost: f.comments_lost,
                });
                if !f.diff.is_empty() {
                    ask.diff.clone_from(&f.diff);
                }
            }
            (_, false) => {
                let msgs: Vec<String> = amendment
                    .file_problems
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                ask.file_note = format!(
                    "the plan file {}no longer takes this change ({}); it can only be added for this objective",
                    if changed_file {
                        "changed since this objective started and "
                    } else {
                        ""
                    },
                    msgs.join("; ")
                );
            }
            (None, true) => {
                ask.file_note = format!(
                    "plan {} has no file to save the change to; it can only be added for this objective",
                    plan.plan
                );
            }
        }
        if let InterfaceRequest::Field {
            from_phase, name, ..
        } = &ask.request
        {
            ask.supplier_finished = amended
                .phase_by_id(from_phase)
                .is_some_and(|s| b.can_supply(s, name));
        }
        Ok(ask)
    }

    fn interface_question(phase: &str, agent: &str, ask: &InterfaceAsk) -> Result<Question> {
        let what = describe(&ask.request);
        let mut context = format!(
            "The {agent} of phase {} asks for a {what}.\n\nWhy: {}\n",
            phase, ask.why
        );
        if !ask.without_it.is_empty() {
            context.push_str(&format!("Without it: {}\n", ask.without_it));
        }
        if ask.supplier_finished {
            context.push_str(
                "The supplying phase has finished: if you add the field, its agent publishes just this field in a short supply job; the phase is not redone and its approvals stand.\n",
            );
        }
        context.push_str(&format!(
            "\nThe change to the plan:\n```diff\n{}\n```\n",
            ask.diff
        ));
        let mut options = vec![QuestionOption {
            key: OPT_ADD.into(),
            label: "Add for this objective".into(),
            consequences: "This objective's plan is amended; the plan file is untouched.".into(),
        }];
        match &ask.file {
            Some(f) => options.push(QuestionOption {
                key: OPT_ADD_AND_SAVE.into(),
                label: "Add and save to the plan".into(),
                consequences: if f.comments_lost {
                    format!(
                        "As above, and plan {} is changed and committed in the configuration repository so later objectives have it too. The file is rewritten from the amended plan: its comments are lost.",
                        f.name
                    )
                } else {
                    format!(
                        "As above, and plan {} is changed in place (comments and layout kept) and committed in the configuration repository so later objectives have it too.",
                        f.name
                    )
                },
            }),
            None => context.push_str(&format!("\nSaving to the plan is not offered: {}.\n", ask.file_note)),
        }
        options.push(QuestionOption {
            key: OPT_ANSWER.into(),
            label: "Answer directly".into(),
            consequences: match &ask.request {
                InterfaceRequest::Field { field, .. } => format!(
                    "You give the value once (answer text, or a typed value of type {}); the plan does not change.",
                    field.type_label()
                ),
                InterfaceRequest::TalkTo { .. } => {
                    "Your answer text is handed to the agent; the plan does not change.".into()
                }
            },
        });
        options.push(QuestionOption {
            key: OPT_DECLINE.into(),
            label: "Decline".into(),
            consequences: "The agent continues without it (your optional text is handed to it); repeating this request is refused.".into(),
        });
        Ok(Question {
            title: format!("The {agent} asks for a {what}"),
            context,
            options,
            recommendation: OPT_ADD.into(),
            escalation: Some(Escalation::InterfaceRequest),
            interface: Some(to_value(ask)?),
            ..Default::default()
        })
    }

    fn create_interface_question(&mut self, q: Question) -> Result<()> {
        let id = self.derived_id(Kind::Question.id_prefix());
        let actor = self.actor_string();
        let r = self.create(
            &id,
            Kind::Question,
            "",
            QuestionState::Open.as_str(),
            &q,
            &actor,
        )?;
        let p = crate::payload! {"escalation": q.escalation, "subject_id": q.subject_id};
        self.event(EventType::Escalated, &r.id, r.rev, COORDINATOR, Some(p))
    }

    /// Applies the user's answer to an `interface_request` question (the
    /// answer is already stored on `q`).
    pub(crate) fn on_interface_answer(&mut self, qid: &str, q: &Question) -> Result<()> {
        let Some(v) = &q.interface else {
            return Err(Error::internal(format!(
                "interface_request question {qid} has no request"
            )));
        };
        let mut ask: InterfaceAsk = serde_json::from_value(v.clone())
            .map_err(|e| Error::internal(format!("interface request {qid}: {e}")))?;
        let Some(mut ans) = q.answer.clone() else {
            return Ok(());
        };
        let actor = self.actor_string();
        match ans.option_key.as_str() {
            k @ (OPT_ADD | OPT_ADD_AND_SAVE) => {
                // Whether the supplier still has to run is decided now: a
                // phase reopened since the request publishes the field as
                // part of its result instead of in a supply job.
                let mut plan: ResolvedPlan = serde_json::from_value(ask.resolved.clone())
                    .map_err(|e| Error::internal(format!("interface request {qid}: {e}")))?;
                if let Some((from, name)) = ask.field_target() {
                    let b = self.board()?;
                    let phase = plan.phase_by_id(from).filter(|s| b.can_supply(s, name));
                    ask.source_revision = phase.map(|s| b.supply_revision(s)).unwrap_or_default();
                    ask.supplier_finished = !ask.source_revision.is_empty();
                }
                plan.source = SelectionSource::User;
                let (_, od) = self.objective()?;
                if ask.base_decision.is_empty()
                    || !od
                        .plan
                        .as_ref()
                        .is_some_and(|p| p.decision_id == ask.base_decision)
                {
                    let board = self.board()?;
                    let current = board
                        .plan()
                        .ok_or_else(|| Error::gate("the objective has no current plan"))?;
                    let refreshed = self.prepare_interface(&board, current, ask.clone())?;
                    let assignment = if ask.asker_assignment.is_empty() {
                        None
                    } else {
                        Some(self.tx.get_assignment(&ask.asker_assignment)?)
                    };
                    let agent = match &assignment {
                        Some(a) if a.agent.is_empty() => a.persona.as_str(),
                        Some(a) => &a.agent,
                        None => "agent",
                    };
                    let mut next = Self::interface_question(&ask.asker_phase, agent, &refreshed)?;
                    next.context.insert_str(0, "The objective plan changed. Review this updated proposal before approving it.\n\n");
                    next.blocks.clone_from(&q.blocks);
                    next.subject_id.clone_from(&q.subject_id);
                    next.source.clone_from(&q.source);
                    next.ticket.clone_from(&q.ticket);
                    ask.outcome = OUT_SUPERSEDED.into();
                    let mut old = q.clone();
                    old.answer = None;
                    old.interface = Some(to_value(&ask)?);
                    self.update(qid, QuestionState::Withdrawn.as_str(), &old, &actor)?;
                    return self.create_interface_question(next);
                }
                let mut commit = od
                    .plan
                    .as_ref()
                    .map(|x| x.config_commit.clone())
                    .unwrap_or_default();
                if k == OPT_ADD_AND_SAVE {
                    let Some(f) = ask.file.clone() else {
                        return Err(Error::invalid(format!(
                            "saving to the plan is not offered for this request: {}",
                            ask.file_note
                        )));
                    };
                    let agent = self
                        .tx
                        .get_assignment(&ask.asker_assignment)
                        .map(|a| {
                            if a.agent.is_empty() {
                                a.persona.as_str().to_owned()
                            } else {
                                a.agent
                            }
                        })
                        .unwrap_or_else(|_| "agent".into());
                    let req = crate::plan::SavePlan {
                        expected: ask.base_yaml_hash.clone(),
                        name: f.name.clone(),
                        yaml: f.yaml.clone(),
                        actor: "user".into(),
                        credential: self.actor.credential(),
                        message: format!(
                            "Interface request {qid} of objective {} ({}), requested by the {agent} of phase {}: {}",
                            self.obj_id,
                            od.title,
                            ask.asker_phase,
                            describe(&ask.request)
                        ),
                    };
                    commit = self.git.save(req)?;
                    ask.commit.clone_from(&commit);
                    ask.outcome = OUT_SAVED.into();
                } else {
                    ask.outcome = OUT_ADDED.into();
                }
                let rationale = format!(
                    "plan amended on interface request {qid} ({}), agreed by the user{}",
                    describe(&ask.request),
                    if ask.commit.is_empty() {
                        String::new()
                    } else {
                        format!("; saved to plan {} at commit {}", plan.plan, ask.commit)
                    }
                );
                let skills = od.plan.as_ref().map_or("", |p| p.skill_revision());
                self.apply_plan_pinned(&plan, &commit, skills, &rationale, &actor)?;
            }
            OPT_ANSWER => {
                if let InterfaceRequest::Field { name, field, .. } = &ask.request {
                    let value = direct_value(field, &ans)?;
                    let problems = validate_value(field, &value, name);
                    if !problems.is_empty() {
                        return Err(validation_error(
                            &format!("the value does not fit field {name}"),
                            &problems,
                        ));
                    }
                    ans.value = Some(value);
                } else if crate::validation::blank(&ans.text) {
                    return Err(Error::invalid("answer the request with text"));
                }
                ask.outcome = OUT_ANSWERED.into();
            }
            OPT_DECLINE => ask.outcome = OUT_DECLINED.into(),
            other => {
                return Err(Error::invalid(format!(
                    "option {other:?} does not answer an interface request"
                )));
            }
        }
        let mut d = q.clone();
        d.answer = Some(ans);
        d.interface = Some(to_value(&ask)?);
        self.update(qid, QuestionState::Answered.as_str(), &d, &actor)?;
        // The asker runs again with the outcome (after the supply job when
        // one is owed; see `supply_pending_for`).
        self.revisit_asker(&d)
    }

    /// Carry outstanding field obligations into a freshly resolved plan.
    /// A request that no longer fits returns to the user for resolution.
    pub(crate) fn preserve_pending_fields(
        &mut self,
        board: &Board,
        plan: &mut ResolvedPlan,
        actor: &str,
    ) -> Result<()> {
        for (q, mut ask) in board.interface_asks() {
            if q.state != QuestionState::Answered || !field_still_needed(board, &ask) {
                continue;
            }
            match propose_interface(plan, None, &ask.request) {
                Ok(amendment) => *plan = amendment.resolved,
                Err(problems) => {
                    let mut question = q.data.clone();
                    let reasons: Vec<_> = problems.iter().map(|p| p.message.as_str()).collect();
                    question.context = format!(
                        "The new plan cannot fulfill {}: {}. {}",
                        describe(&ask.request),
                        reasons.join("; "),
                        ask.why
                    );
                    question
                        .options
                        .retain(|o| matches!(o.key.as_str(), OPT_ANSWER | OPT_DECLINE));
                    question.recommendation = OPT_ANSWER.into();
                    question.answer = None;
                    ask.outcome.clear();
                    ask.base_decision.clear();
                    question.interface = Some(to_value(&ask)?);
                    self.update(&q.rec.id, QuestionState::Open.as_str(), &question, actor)?;
                }
            }
        }
        Ok(())
    }

    /// `field.supply`: the value of the one field the `supply` job was
    /// created for, validated against the field's declaration; it is added
    /// to the phase's published data without reopening the phase.
    pub(crate) fn field_supply(&mut self, p: &FieldSupply) -> Result<()> {
        let Some(a) = self.agent.clone() else {
            return Err(Error::forbidden(
                "field.supply is the supply job's terminal op",
            ));
        };
        if a.job.kind != JobKind::Supply {
            return Err(Error::forbidden(
                "field.supply is the supply job's terminal op",
            ));
        }
        let input = a.job.input.clone().unwrap_or(Value::Null);
        let phase_id = crate::plan::job_phase_id(Some(&input))
            .unwrap_or_default()
            .to_owned();
        let name = input["name"].as_str().unwrap_or_default().to_owned();
        let qid = input["question"].as_str().unwrap_or_default().to_owned();
        if p.name.trim() != name {
            return Err(validation_error(
                "field.supply is invalid",
                &[Problem::new(
                    "name",
                    format!("this job supplies field {name:?}"),
                )],
            ));
        }
        let b = self.board()?;
        let Some(phase) = b.plan().and_then(|pl| pl.phase_by_id(&phase_id)).cloned() else {
            return Err(Error::gate(format!(
                "the objective's plan no longer has phase {phase_id:?}"
            )));
        };
        let Some((spec, _)) = phase.published_field(&name) else {
            return Err(Error::gate(format!(
                "phase {phase_id} no longer declares field {name:?}"
            )));
        };
        let revision = b.supply_revision(&phase);
        let owed = b.interface_asks().into_iter().any(|(q, ask)| {
            q.rec.id == qid
                && ask.field_target() == Some((phase_id.as_str(), name.as_str()))
                && ask.supply_pending(&b)
        });
        if !owed || input["source_revision"] != json!(revision) {
            return Err(Error::gate(
                "the accepted result no longer needs this field",
            ));
        }
        let problems = validate_value(&spec, &p.value, &name);
        if !problems.is_empty() {
            return Err(validation_error(
                &format!("the value does not fit field {name}"),
                &problems,
            ));
        }
        self.run_deferred(
            &format!("field {name} refers to what does not exist"),
            deferred_checks(&spec, &p.value, &name),
        )?;
        let value = p.value.clone();
        self.store_published(&phase_id, |d| {
            if d.supplied_revision != revision {
                d.supplied.clear();
                d.supplied_revision = revision;
            }
            d.supplied.insert(name.clone(), value);
        })?;
        // Mark the request supplied: the asker's job runs again.
        if let Some(q) = b.question_by_id(&qid) {
            let mut d = q.data.clone();
            if let Some(v) = &d.interface {
                let mut ask: InterfaceAsk = serde_json::from_value(v.clone())
                    .map_err(|e| Error::internal(format!("interface request {qid}: {e}")))?;
                ask.supplied = true;
                d.interface = Some(to_value(&ask)?);
                self.update(&qid, "", &d, COORDINATOR)?;
            }
        }
        Ok(())
    }
}

/// The value of an "answer directly": the typed `value`, else the text —
/// as a string for textual types, parsed as JSON otherwise.
fn direct_value(field: &FieldSpec, ans: &accord_core::record::Answer) -> Result<Value> {
    if let Some(v) = &ans.value {
        return Ok(v.clone());
    }
    let t = ans.text.trim();
    let textual = matches!(
        field.ty,
        FieldType::Str
            | FieldType::Text
            | FieldType::Enum
            | FieldType::Url
            | FieldType::FilePath
            | FieldType::RepoName
            | FieldType::BranchName
            | FieldType::WorktreeName
            | FieldType::Commit
    );
    if textual {
        return Ok(Value::String(t.to_owned()));
    }
    serde_json::from_str(t).map_err(|e| {
        validation_error(
            "the answer is not a value",
            &[Problem::new(
                "value",
                format!("give a {} value as JSON ({e})", field.type_label()),
            )],
        )
    })
}

/// The plan-library request for an `interface.request` payload.
fn build_request(p: &RequestOp, asker: &str, checker: bool) -> Result<InterfaceRequest> {
    match p.kind.trim() {
        "field" => {
            let Some(f) = &p.field else {
                return Err(validation_error(
                    "the interface request is incomplete",
                    &[Problem::new(
                        "field",
                        "a field request needs the field's declaration ({type, ...})",
                    )],
                ));
            };
            let field: FieldSpec = serde_json::from_value(f.clone()).map_err(|e| {
                validation_error(
                    "the interface request is invalid",
                    &[Problem::new("field", e.to_string())],
                )
            })?;
            Ok(InterfaceRequest::Field {
                from_phase: p.from_phase.trim().to_owned(),
                to_phase: asker.to_owned(),
                checker,
                name: p.name.trim().to_owned(),
                field,
            })
        }
        "talk_to" => {
            // `target` names whom to consult; `from_phase` is accepted
            // for it too (the phase the asker wants to hear from).
            let named = if p.target.trim().is_empty() {
                p.from_phase.trim()
            } else {
                p.target.trim()
            };
            let target = match named {
                "human" | "user" => TalkTarget::Human,
                "" => {
                    return Err(validation_error(
                        "the interface request is incomplete",
                        &[Problem::new("target", "name a phase id or human")],
                    ));
                }
                t => TalkTarget::Phase(t.to_owned()),
            };
            let when = if p.when.trim().is_empty() {
                TalkWhen::Anytime
            } else {
                serde_json::from_value(json!(p.when.trim())).map_err(|_| {
                    validation_error(
                        "the interface request is invalid",
                        &[Problem::new("when", "anytime or no_accord")],
                    )
                })?
            };
            let max = if p.max > 0 {
                Some(u32::try_from(p.max).unwrap_or(u32::MAX))
            } else {
                None
            };
            Ok(InterfaceRequest::TalkTo {
                from_phase: asker.to_owned(),
                target,
                when,
                max,
            })
        }
        other => Err(validation_error(
            "the interface request is invalid",
            &[Problem::new(
                "kind",
                format!("{other:?} is not a request kind (field or talk_to)"),
            )],
        )),
    }
}

/// Whether this job is waiting for a result-blocking field to be supplied.
pub(crate) fn supply_pending_for(b: &Board, job_id: &str) -> bool {
    b.interface_asks().iter().any(|(q, ask)| {
        let blocks_job = match &q.data.ticket {
            Some(ticket) => {
                ticket.job_id == job_id
                    && ticket.blocks == accord_core::record::TicketBlocks::Result
            }
            None => ask.asker_job == job_id,
        };
        blocks_job && ask.supply_pending(b)
    })
}

/// Keep the agreed interface while its consumer still needs to run, including
/// fields that a reopened supplier publishes through its normal result.
fn field_still_needed(b: &Board, ask: &InterfaceAsk) -> bool {
    ask.supply_pending(b)
        || (ask.field_target().is_some()
            && matches!(ask.outcome.as_str(), OUT_ADDED | OUT_SAVED)
            && b.plan()
                .and_then(|p| p.phase_by_id(&ask.asker_phase))
                .is_some_and(|phase| !b.phase_result_done(phase)))
}

/// Accepted field requests still needed by the board.
pub(crate) fn pending_fields(b: &Board) -> Vec<(String, InterfaceAsk)> {
    b.interface_asks()
        .into_iter()
        .filter(|(q, a)| q.state == QuestionState::Answered && field_still_needed(b, a))
        .map(|(q, a)| (q.rec.id.clone(), a))
        .collect()
}
