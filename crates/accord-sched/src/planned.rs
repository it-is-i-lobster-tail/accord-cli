//! What the objective's resolved plan adds to one job: the agent's name and
//! instructions, its skills (each `SKILL.md`, read at job start), the
//! phase's handoff, provider tools granted and denied, network, and whether
//! the agent may ask the user.

use std::path::Path;

use accord_board::Board;
use accord_core::{Job, JobKind};
use accord_plan::{Handoff, ResolvedKind};

use crate::tools;

/// The plan's contribution to a job's prompt and invocation.
#[derive(Debug, Clone, Default)]
pub(crate) struct PlanExtras {
    /// The plan's agent name (empty: no plan role).
    pub(crate) agent: String,
    /// The agent's instructions, appended to the role's.
    pub(crate) instructions: String,
    /// `(name, SKILL.md content)` per skill.
    pub(crate) skills: Vec<(String, String)>,
    /// What goes into the prompt; `None`: the kind's default.
    pub(crate) handoff: Option<Vec<Handoff>>,
    /// The custom phase the job belongs to (empty: a built-in phase).
    pub(crate) phase_id: String,
    /// The custom kind of that phase.
    pub(crate) kind: Option<ResolvedKind>,
    /// The agent may not ask the user.
    pub(crate) questions_forbidden: bool,
    /// Provider tools added.
    pub(crate) tools: Vec<String>,
    /// Tools removed (including Accord tools the role may not call).
    pub(crate) tools_deny: Vec<String>,
    /// Network access granted by the plan.
    pub(crate) network: bool,
    /// The job's phase in the resolved plan (its declared outputs, inputs
    /// and limits).
    pub(crate) phase: Option<accord_plan::ResolvedPhase>,
    /// The plan allows no interface requests in this phase.
    pub(crate) interface_off: bool,
    /// The phases the agent may consult while it works, with each bound.
    pub(crate) consult_targets: Vec<(String, Option<u32>)>,
    /// A manage job: the manager's abilities.
    pub(crate) manager_can: Vec<String>,
}

/// Whether jobs of `kind` check an author's result.
pub(crate) fn is_checker(kind: JobKind) -> bool {
    accord_engine::plan::is_checker(kind)
}

/// The MCP name of an Accord tool as providers see it.
pub(crate) fn mcp_tool(name: &str) -> String {
    format!("mcp__{}__{name}", tools::SERVER_NAME)
}

/// Computes the plan's contribution for `job`; an error (a missing skill)
/// fails the job.
pub(crate) fn plan_extras(
    engine: &accord_engine::Engine,
    b: &Board,
    job: &Job,
    config_dir: Option<&Path>,
) -> Result<PlanExtras, String> {
    let kind = job.kind;
    let mut out = PlanExtras::default();
    if kind == JobKind::Select {
        out.agent = "selector".into();
        if let Some(sel) = &b.objective_data().selection {
            out.instructions.clone_from(&sel.selector_instructions);
        }
        return Ok(out);
    }
    let Some(plan) = b.plan() else {
        out.network = kind == JobKind::Research;
        return Ok(out);
    };
    if kind == JobKind::Manage {
        let m = &plan.manager;
        out.agent = accord_plan::MANAGER.to_owned();
        if let Some(a) = m.agent.as_ref() {
            apply_agent(&mut out, a, engine, b, config_dir)?;
        }
        out.manager_can = m.can.iter().map(|a| a.name().to_owned()).collect();
        out.questions_forbidden = true;
        out.interface_off = true;
        return Ok(out);
    }
    let phase_id = accord_engine::plan::job_phase_id(job.input.as_ref());
    let Some(agent) = accord_engine::plan::job_agent(plan, kind, phase_id) else {
        return Ok(out);
    };
    let phase = accord_engine::plan::job_phase(plan, kind, phase_id);
    let checker = accord_engine::plan::is_checker(kind);
    if let Some(p) = phase.filter(|p| p.kind.is_custom()) {
        out.phase_id.clone_from(&p.id);
        out.kind.clone_from(&p.custom);
    }
    out.agent.clone_from(&agent.name);
    apply_agent(&mut out, agent, engine, b, config_dir)?;
    if agent.skill_mode != accord_plan::SkillMode::Only
        && let Some(r) = b.skill_request(&job.id)
    {
        for name in &r.data.selected_skills {
            let content = engine
                .skill_at(name, &r.data.skill_commit)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("Missing pinned skill {name}"))?;
            out.skills.push((name.clone(), content));
        }
    }
    out.handoff = phase.and_then(|p| p.role_inputs(checker).map(<[_]>::to_vec));
    out.phase = phase.cloned();
    out.interface_off =
        kind == JobKind::Supply || phase.is_some_and(|p| p.max_interface_requests == 0);
    if out.interface_off {
        out.tools_deny.push(mcp_tool(tools::REQUEST_INTERFACE.name));
    }
    out.questions_forbidden =
        accord_engine::permission::questions_forbidden(Some(plan), kind, phase_id);
    out.consult_targets = accord_engine::permission::consult_targets(Some(plan), kind, phase_id);
    if out.consult_targets.is_empty() {
        out.tools_deny.push(mcp_tool(tools::CONSULT.name));
    }
    if out.questions_forbidden {
        out.tools_deny.push(mcp_tool(tools::ASK_QUESTION.name));
    }
    Ok(out)
}

fn apply_agent(
    out: &mut PlanExtras,
    agent: &accord_plan::ResolvedAgent,
    engine: &accord_engine::Engine,
    b: &Board,
    config_dir: Option<&Path>,
) -> Result<(), String> {
    out.instructions.clone_from(&agent.instructions);
    out.tools.clone_from(&agent.tools);
    out.tools_deny.clone_from(&agent.tools_deny);
    out.network = agent.network;
    for name in &agent.skills {
        if let Some(plan) = &b.objective_data().plan
            && !plan.skill_revision().is_empty()
            && let Some(content) = engine
                .skill_at(name, plan.skill_revision())
                .map_err(|e| e.to_string())?
        {
            out.skills.push((name.clone(), content));
            continue;
        }
        let Some(dir) = config_dir else {
            return Err(format!(
                "skill {name:?} of agent {:?}: there is no configuration directory to read skills from",
                agent.name
            ));
        };
        let path = dir.join("skills").join(name).join("SKILL.md");
        match std::fs::read_to_string(&path) {
            Ok(s) => out.skills.push((name.clone(), s)),
            Err(e) => {
                return Err(format!(
                    "skill {name:?} of agent {:?}: cannot read {}: {e}",
                    agent.name,
                    path.display()
                ));
            }
        }
    }
    Ok(())
}
