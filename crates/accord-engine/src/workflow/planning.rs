//! Choosing an objective's plan (docs/PLANS.md "Selection"), and
//! re-planning.
//!
//! * At `objective.create` the engine asks [`accord_plan::decide`]: a
//!   resolved plan is stored on the objective at once; otherwise the
//!   objective records a pending [`PlanSelection`] and waits for a `select`
//!   job (the selector agent reports a difficulty with `plan.select`) or
//!   for the user (a `plan_selection` question). No phase job runs before
//!   the plan is resolved.
//! * `objective.set_plan` re-derives the plan from the user's explicit
//!   choice: results of phases still present are kept, jobs of removed
//!   phases are cancelled.
//! * Every selection and override is a decision record with its source and
//!   rationale.

use std::path::Path;

use accord_board::Board;
use accord_core::ops::ObjectiveSetPlan;
use accord_core::record::{
    Decision, DecisionState, Escalation, Kind, ObjectivePlan, PlanSelection, Question,
    QuestionOption, QuestionState, SelectionStage, TaskState,
};
use accord_core::{Assignment, AssignmentState, Error, JobKind, JobState, Persona, Result, ids};
use accord_plan::{
    Difficulty, ExplicitSelection, PlanDecision, ResolvedPlan, SelectionSource, SelectorReport,
    SelectorSpec, UserInput,
};
use serde_json::{Value, json};

use crate::persona::{AsgStatus, Role};
use crate::plan::PlanSnapshot;
use crate::wtx::{COORDINATOR, Wtx, to_value};

/// Option key: accept the proposed plan.
pub const OPT_ACCEPT_PROPOSAL: &str = "accept";
/// Option key prefix: run the named plan.
pub const OPT_PLAN_PREFIX: &str = "plan:";

/// Whether an existing assignment still fits a role (same persona, agent
/// and an allowed profile).
pub(crate) fn assignment_fits(a: &Assignment, role: &Role) -> bool {
    if a.persona != role.per || (!a.agent.is_empty() && a.agent != role.agent) {
        return false;
    }
    match &role.profile {
        accord_plan::ResolvedProfile::Ask => true,
        p => p.candidates().contains(&a.profile),
    }
}

/// Parses a difficulty given by a user or agent.
pub(crate) fn parse_difficulty(s: &str) -> Result<Difficulty> {
    s.trim().parse().map_err(|_| {
        Error::invalid(format!(
            "unknown difficulty {s:?}; want trivial, small, medium or large"
        ))
    })
}

fn source_rationale(plan: &ResolvedPlan) -> String {
    match plan.source {
        SelectionSource::User => "chosen by the user".to_owned(),
        SelectionSource::ProjectDefault => format!(
            "the default plan of project {}",
            plan.project.as_deref().unwrap_or_default()
        ),
        SelectionSource::SelectorAgent => {
            "the selector agent's difficulty, mapped by the rules".to_owned()
        }
        SelectionSource::Rule => "the selector's rule for its default difficulty".to_owned(),
        SelectionSource::Default => "the selector's default plan and difficulty".to_owned(),
    }
}

/// What the selector agent chooses between: per difficulty, the plan the
/// rules give, its description and its optional phases.
fn selector_options(snap: &PlanSnapshot, sel: &SelectorSpec) -> Value {
    let mut out = Vec::new();
    for d in Difficulty::ALL {
        let (plan, skip) = sel.rule_for(*d);
        let spec = snap.library.get(plan);
        let optional: Vec<&str> = spec
            .map(|s| {
                s.phases
                    .iter()
                    .filter(|p| p.optional)
                    .map(|p| p.id.as_str())
                    .collect()
            })
            .unwrap_or_default();
        out.push(json!({
            "difficulty": d.as_str(),
            "plan": plan,
            "description": spec.map(|s| s.description.clone()).unwrap_or_default(),
            "skipped_by_rule": skip,
            "optional_phases": if sel.may_skip_optional { optional } else { Vec::new() },
        }));
    }
    Value::Array(out)
}

impl Wtx<'_, '_> {
    fn plan_snapshot(&self) -> Result<PlanSnapshot> {
        self.eng.plan_source().loaded()
    }

    /// Runs [`accord_plan::decide`] for the objective.
    fn decide(
        &self,
        snap: &PlanSnapshot,
        explicit: &ExplicitSelection,
        report: Option<&SelectorReport>,
    ) -> Result<PlanDecision> {
        let (_, od) = self.objective()?;
        let repo = (!od.repo_path.is_empty()).then(|| Path::new(&od.repo_path));
        Ok(accord_plan::decide(
            &snap.library,
            &snap.selector,
            snap.projects.as_ref(),
            repo,
            explicit,
            report,
        )?)
    }

    /// Chooses the plan of a new objective (inside `objective.create`).
    pub(crate) fn choose_plan(&mut self, explicit: &ExplicitSelection, actor: &str) -> Result<()> {
        let snap = self.plan_snapshot()?;
        let d = self.decide(&snap, explicit, None)?;
        self.on_decision(&snap, d, explicit, None, "", 1, actor)
    }

    /// Acts on a [`PlanDecision`].
    #[allow(clippy::too_many_arguments)]
    fn on_decision(
        &mut self,
        snap: &PlanSnapshot,
        d: PlanDecision,
        explicit: &ExplicitSelection,
        report: Option<&SelectorReport>,
        agent_rationale: &str,
        round: i64,
        actor: &str,
    ) -> Result<()> {
        match d {
            PlanDecision::Resolved { plan } => {
                let mut why = source_rationale(&plan);
                if !agent_rationale.is_empty() {
                    why = format!("{why}: {agent_rationale}");
                }
                self.apply_plan(&plan, &snap.commit, &why, actor)
            }
            PlanDecision::NeedsSelectorJob { selector, project } => {
                let sel = PlanSelection {
                    stage: SelectionStage::SelectorJob,
                    reason: String::new(),
                    explicit: to_value(explicit)?,
                    proposal: None,
                    report: None,
                    rationale: String::new(),
                    project: project.unwrap_or_default(),
                    selector_profile: Some(to_value(&selector.agent.resolved_profile())?),
                    selector_instructions: selector.agent.instructions.clone(),
                    options: Some(selector_options(snap, &selector)),
                    config_commit: snap.commit.clone(),
                    round,
                };
                self.set_objective(None, actor, |o| {
                    o.selection = Some(sel);
                    o.plan = None;
                    o.phase = accord_core::record::Phase::Selecting;
                })
            }
            PlanDecision::NeedsUser {
                reason,
                proposal,
                project,
            } => {
                let sel = PlanSelection {
                    stage: SelectionStage::User,
                    reason: match reason {
                        UserInput::Choose => "choose".to_owned(),
                        UserInput::Confirm => "confirm".to_owned(),
                    },
                    explicit: to_value(explicit)?,
                    proposal: Some(to_value(&proposal)?),
                    report: report.map(to_value).transpose()?,
                    rationale: agent_rationale.to_owned(),
                    project: project.unwrap_or_default(),
                    selector_profile: None,
                    selector_instructions: String::new(),
                    options: None,
                    config_commit: snap.commit.clone(),
                    round,
                };
                self.set_objective(None, actor, |o| {
                    o.selection = Some(sel);
                    o.plan = None;
                    o.phase = accord_core::record::Phase::Selecting;
                })
            }
        }
    }

    /// Stores `plan` on the objective (clearing any pending selection),
    /// records the decision and withdraws open `plan_selection` questions.
    pub(crate) fn apply_plan(
        &mut self,
        plan: &ResolvedPlan,
        commit: &str,
        rationale: &str,
        actor: &str,
    ) -> Result<()> {
        let skills = self.eng.plan_source().pin_skills(plan, commit)?;
        self.apply_plan_pinned(plan, commit, &skills, rationale, actor)
    }

    /// Saving an interface amendment advances the plan-file comparison
    /// point while leaving the previously selected skills unchanged.
    pub(crate) fn apply_plan_pinned(
        &mut self,
        plan: &ResolvedPlan,
        commit: &str,
        skill_commit: &str,
        rationale: &str,
        actor: &str,
    ) -> Result<()> {
        let dec = Decision {
            subject: "plan".into(),
            plan: plan.plan.clone(),
            difficulty: plan.difficulty.as_str().to_owned(),
            source: plan.source.as_str().to_owned(),
            rationale: rationale.to_owned(),
            skipped: plan.skipped.clone(),
            config_commit: commit.to_owned(),
        };
        let id = self.derived_id(Kind::Decision.id_prefix());
        self.create(
            &id,
            Kind::Decision,
            "",
            DecisionState::Recorded.as_str(),
            &dec,
            actor,
        )?;
        let mut plan = plan.clone();
        self.default_manager_profile(&mut plan)?;
        let op = ObjectivePlan {
            resolved: to_value(&plan)?,
            config_commit: commit.to_owned(),
            skill_commit: (skill_commit != commit).then(|| skill_commit.to_owned()),
            decision_id: id,
        };
        self.set_objective(None, actor, |o| {
            o.plan = Some(op);
            o.selection = None;
        })?;
        self.withdraw_questions(Escalation::PlanSelection)?;
        // A select job still queued or running is no longer needed.
        for j in self.tx.list_jobs(&self.obj_id)? {
            if j.kind == JobKind::Select && matches!(j.state, JobState::Queued | JobState::Running)
            {
                self.set_job_state(j, JobState::Cancelled, "the plan is chosen")?;
            }
        }
        Ok(())
    }

    /// The built-in default manager runs on profile `claude`; when
    /// `config.json` has no such profile it runs on the profile of the
    /// plan's first phase author instead, so the manager can always run.
    fn default_manager_profile(&self, plan: &mut ResolvedPlan) -> Result<()> {
        if !plan.manager.default_agent {
            return Ok(());
        }
        let cfg = self.config()?;
        let fallback = plan.phases.first().map(|p| p.author.profile.clone());
        if let Some(a) = plan.manager.agent.as_mut()
            && let accord_plan::ResolvedProfile::Fixed(name) = &a.profile
            && !cfg.profiles.contains_key(name)
            && let Some(f) = fallback
        {
            a.profile = f;
        }
        Ok(())
    }

    /// While the plan is being selected: queue the `select` job or ask the
    /// user.
    pub(crate) fn selection_step(&mut self, b: &Board) -> Result<bool> {
        let Some(sel) = b.objective_data().selection.clone() else {
            return Ok(false);
        };
        match sel.stage {
            SelectionStage::User => self.ask_plan_selection(b, &sel),
            SelectionStage::SelectorJob => self.selector_job(b, &sel),
        }
    }

    fn selector_job(&mut self, b: &Board, sel: &PlanSelection) -> Result<bool> {
        let o = self.obj_id.clone();
        let key = format!("select:{o}:{}", sel.round);
        if let Ok(j) = self.tx.get_job_by_dedupe_key(&key) {
            if j.state == JobState::Cancelled {
                self.requeue_job(j, true)?;
            }
            return Ok(false);
        }
        let Some(role) = self.role_for(b, JobKind::Select, None) else {
            return Ok(false);
        };
        let asg =
            match self.ensure_assignment(b, &role, &o, &crate::persona::Exclusion::default())? {
                AsgStatus::Ready(a) => a,
                AsgStatus::Asked => return Ok(true),
                _ => return Ok(false),
            };
        let cfg = self.config()?;
        let now = self.now();
        let input = json!({
            "round": sel.round,
            "explicit": sel.explicit,
            "project": sel.project,
            "instructions": sel.selector_instructions,
            "options": sel.options.clone().unwrap_or(Value::Array(Vec::new())),
            "answers": b.questions().iter()
                .filter(|q| q.state == QuestionState::Answered && q.data.escalation.is_none())
                .map(|q| json!({"question_id": q.rec.id, "title": q.data.title, "answer": q.data.answer}))
                .collect::<Vec<_>>(),
        });
        let job = accord_core::Job {
            id: ids::job_id(&key),
            objective_id: o.clone(),
            kind: JobKind::Select,
            subject_id: o.clone(),
            subject_rev: b.objective().rev,
            round: sel.round,
            dedupe_key: key.clone(),
            assignment_id: asg.id.clone(),
            state: JobState::Queued,
            attempts: 0,
            attempt_base: 0,
            abandoned: 0,
            max_attempts: cfg.limits.max_attempts_per_job,
            not_before: now,
            input: Some(input),
            error: String::new(),
            created_at: now,
            updated_at: now,
        };
        if self.tx.insert_job(&job)? {
            let p = crate::payload! {
                "job_id": job.id,
                "kind": job.kind,
                "dedupe_key": job.dedupe_key,
                "assignment_id": asg.id,
                "round": job.round,
            };
            let rev = b.objective().rev;
            self.event(
                accord_core::EventType::JobQueued,
                &o,
                rev,
                COORDINATOR,
                Some(p),
            )?;
            self.note_job(&job.id);
        }
        Ok(false)
    }

    fn ask_plan_selection(&mut self, b: &Board, sel: &PlanSelection) -> Result<bool> {
        let snap = self.plan_snapshot()?;
        let proposal: Option<ResolvedPlan> = sel
            .proposal
            .as_ref()
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        let mut options = Vec::new();
        let mut context = String::new();
        if let Some(p) = &proposal {
            options.push(QuestionOption {
                key: OPT_ACCEPT_PROPOSAL.into(),
                label: format!("Run plan {} at difficulty {}", p.plan, p.difficulty),
                consequences: format!(
                    "Phases: {}{}.",
                    p.phases
                        .iter()
                        .map(|ph| ph.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    if p.skipped.is_empty() {
                        String::new()
                    } else {
                        format!(" (skipped: {})", p.skipped.join(", "))
                    }
                ),
            });
            context = format!(
                "The selector proposes plan {} at difficulty {} ({}).",
                p.plan,
                p.difficulty,
                source_rationale(p)
            );
            if !sel.rationale.is_empty() {
                context.push_str(&format!(" Its rationale: {}", sel.rationale));
            }
        }
        for name in snap.library.names() {
            let desc = snap
                .library
                .get(name)
                .map(|s| s.description.clone())
                .unwrap_or_default();
            options.push(QuestionOption {
                key: format!("{OPT_PLAN_PREFIX}{name}"),
                label: format!("Run plan {name}"),
                consequences: desc,
            });
        }
        let title = if sel.reason == "confirm" {
            "Confirm the plan for this objective"
        } else {
            "Choose the plan for this objective"
        };
        context.push_str(
            " Answer with an option; set `difficulty` (trivial, small, medium, large) and `skip_phases` in the answer to change them. No work starts before the plan is chosen.",
        );
        let q = Question {
            title: title.into(),
            context: context.trim().to_owned(),
            recommendation: if proposal.is_some() {
                OPT_ACCEPT_PROPOSAL.into()
            } else {
                String::new()
            },
            options,
            escalation: Some(Escalation::PlanSelection),
            subject_id: format!("{}:{}", self.obj_id, sel.round),
            ..Default::default()
        };
        self.escalate(b, q)
    }

    /// Applies the user's answer to a `plan_selection` question.
    pub(crate) fn on_plan_selection(&mut self, q: &Question, actor: &str) -> Result<()> {
        let Some(a) = &q.answer else {
            return Ok(());
        };
        let (_, od) = self.objective()?;
        let Some(sel) = od.selection.clone() else {
            return Err(Error::gate("the objective's plan is already chosen"));
        };
        let changes = !a.plan.is_empty() || !a.difficulty.is_empty() || a.skip_phases.is_some();
        let plan_opt = a
            .option_key
            .strip_prefix(OPT_PLAN_PREFIX)
            .map(str::to_owned);
        if a.option_key == OPT_ACCEPT_PROPOSAL && !changes {
            let Some(p) = sel
                .proposal
                .as_ref()
                .and_then(|v| serde_json::from_value::<ResolvedPlan>(v.clone()).ok())
            else {
                return Err(Error::invalid("there is no proposal to accept"));
            };
            let mut why = format!("{}, confirmed by the user", source_rationale(&p));
            if !sel.rationale.is_empty() {
                why.push_str(&format!(" (selector: {})", sel.rationale));
            }
            if !a.text.is_empty() {
                why.push_str(&format!(": {}", a.text));
            }
            return self.apply_plan(&p, &sel.config_commit, &why, actor);
        }
        let mut explicit: ExplicitSelection =
            serde_json::from_value(sel.explicit.clone()).unwrap_or_default();
        if !a.plan.is_empty() {
            explicit.plan = Some(a.plan.clone());
        } else if let Some(p) = plan_opt {
            explicit.plan = Some(p);
        }
        if !a.difficulty.is_empty() {
            explicit.difficulty = Some(parse_difficulty(&a.difficulty)?);
        }
        if a.skip_phases.is_some() {
            explicit.skip_phases.clone_from(&a.skip_phases);
        }
        if explicit.is_empty() {
            return Err(Error::invalid(
                "answer with an option (accept or plan:<name>), or give plan, difficulty or skip_phases",
            ));
        }
        let snap = self.plan_snapshot()?;
        let d = self.decide(&snap, &explicit, None)?;
        let PlanDecision::Resolved { plan } = d else {
            return Err(Error::internal("an explicit selection must resolve"));
        };
        let mut why = "chosen by the user".to_owned();
        if !a.text.is_empty() {
            why.push_str(&format!(": {}", a.text));
        }
        self.apply_plan(&plan, &snap.commit, &why, actor)
    }

    /// Applies `plan.select` (the selector agent's report).
    pub(crate) fn plan_select(
        &mut self,
        difficulty: &str,
        rationale: &str,
        skip_phases: &[String],
        actor: &str,
    ) -> Result<()> {
        let (_, od) = self.objective()?;
        let Some(sel) = od.selection.clone() else {
            return Err(Error::gate("the objective's plan is already chosen"));
        };
        if sel.stage != SelectionStage::SelectorJob {
            return Err(Error::gate("the objective is not waiting for the selector"));
        }
        if rationale.trim().is_empty() {
            return Err(Error::invalid("rationale is required"));
        }
        let report = SelectorReport {
            difficulty: parse_difficulty(difficulty)?,
            skip_phases: skip_phases.to_vec(),
        };
        let explicit: ExplicitSelection =
            serde_json::from_value(sel.explicit.clone()).unwrap_or_default();
        let snap = self.plan_snapshot()?;
        let d = self.decide(&snap, &explicit, Some(&report))?;
        let d = match d {
            // The configuration changed under the selection and now needs
            // another selector job: use the report as it stands.
            PlanDecision::NeedsSelectorJob { .. } => {
                return Err(Error::gate(
                    "the selector configuration changed; the selection restarts",
                ));
            }
            d => d,
        };
        self.on_decision(
            &snap,
            d,
            &explicit,
            Some(&report),
            rationale.trim(),
            sel.round,
            actor,
        )
    }

    /// Applies `objective.set_plan`: re-derives the plan from the user's
    /// choice (missing fields keep the current plan's), keeps the results
    /// of phases still present and cancels the jobs of removed phases.
    pub(crate) fn set_plan(&mut self, p: &ObjectiveSetPlan, actor: &str) -> Result<()> {
        let b = self.board()?;
        let current = b.plan().cloned();
        let mut explicit = ExplicitSelection {
            plan: p.plan.clone().filter(|s| !s.trim().is_empty()),
            difficulty: match p.difficulty.as_deref().map(str::trim) {
                Some(d) if !d.is_empty() => Some(parse_difficulty(d)?),
                _ => None,
            },
            skip_phases: p.skip_phases.clone(),
        };
        if explicit.is_empty() {
            return Err(Error::invalid(
                "objective.set_plan needs plan, difficulty or skip_phases",
            ));
        }
        if let Some(cur) = &current {
            let same_plan = explicit.plan.as_ref().is_none_or(|n| *n == cur.plan);
            if explicit.plan.is_none() {
                explicit.plan = Some(cur.plan.clone());
            }
            if explicit.difficulty.is_none() {
                explicit.difficulty = Some(cur.difficulty);
            }
            if explicit.skip_phases.is_none() && same_plan {
                explicit.skip_phases = Some(cur.skipped.clone());
            }
        }
        let snap = self.plan_snapshot()?;
        let PlanDecision::Resolved { mut plan } = self.decide(&snap, &explicit, None)? else {
            return Err(Error::internal("an explicit selection must resolve"));
        };
        self.preserve_pending_fields(&b, &mut plan, actor)?;
        let mut why = match &current {
            Some(c) => format!(
                "re-planned by the user (was {} at {})",
                c.plan, c.difficulty
            ),
            None => "chosen by the user".to_owned(),
        };
        if !p.reason.trim().is_empty() {
            why.push_str(": ");
            why.push_str(p.reason.trim());
        }
        self.apply_plan(&plan, &snap.commit, &why, actor)?;
        self.replan(&plan)
    }

    /// After a re-plan: cancels queued and running jobs whose role the new
    /// plan no longer has (or now runs on another agent), cancels the open
    /// tasks of custom `changes` phases the plan no longer has, and releases
    /// assignments that no longer fit.
    fn replan(&mut self, plan: &ResolvedPlan) -> Result<()> {
        let b = self.board()?;
        let cfg = self.config()?;
        for j in self.tx.list_jobs(&self.obj_id)? {
            if !matches!(j.state, JobState::Queued | JobState::Running) || j.kind == JobKind::Select
            {
                continue;
            }
            let phase = crate::plan::job_phase_id(j.input.as_ref());
            let fits = crate::plan::job_phase(plan, j.kind, phase).is_some_and(|ph| {
                let checker = crate::plan::is_checker(j.kind);
                crate::plan::phase_agent(ph, checker).is_some_and(|agent| {
                    self.tx.get_assignment(&j.assignment_id).is_ok_and(|a| {
                        assignment_fits(
                            &a,
                            &Role {
                                per: j.kind.persona(),
                                agent: agent.name.clone(),
                                profile: agent.profile.clone(),
                                phase: Some((ph.id.clone(), checker)),
                            },
                        ) && (!checker
                            || crate::permission::check_checker_job(&b, &cfg, &j, &a).is_ok())
                    })
                })
            });
            if !fits {
                self.set_job_state(j, JobState::Cancelled, "removed by a re-plan")?;
            }
        }
        for t in b.live_tasks() {
            if !t.data.phase.is_empty()
                && !plan
                    .phase_by_id(&t.data.phase)
                    .is_some_and(accord_plan::ResolvedPhase::is_changes)
                && t.state != TaskState::Approved
            {
                self.set_state(&t.rec.id, TaskState::Cancelled.as_str(), COORDINATOR)?;
            }
        }
        for mut a in self.tx.list_assignments(&self.obj_id)? {
            if a.state != AssignmentState::Active {
                continue;
            }
            if a.persona == Persona::Selector {
                continue;
            }
            let fits = plan.phases.iter().any(|ph| {
                [false, true].iter().any(|&checker| {
                    crate::plan::phase_persona(ph, checker) == Some(a.persona)
                        && crate::plan::phase_agent(ph, checker).is_some_and(|agent| {
                            assignment_fits(
                                &a,
                                &Role {
                                    per: a.persona,
                                    agent: agent.name.clone(),
                                    profile: agent.profile.clone(),
                                    phase: Some((ph.id.clone(), checker)),
                                },
                            )
                        })
                })
            });
            if !fits {
                a.state = AssignmentState::Released;
                self.tx.update_assignment(&a)?;
            }
        }
        Ok(())
    }
}
