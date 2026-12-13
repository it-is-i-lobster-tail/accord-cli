//! What the objective's resolved plan adds to one job: the agent's name and
//! instructions, its skills (each `SKILL.md`, read at job start), the
//! phase's handoff, provider tools granted and denied, network, and whether
//! the agent may ask the user.

use std::path::Path;

use accord_board::Board;
use accord_core::JobKind;
use accord_plan::{HandoffItem, Questions};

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
    pub(crate) handoff: Option<Vec<HandoffItem>>,
    /// The agent may not ask the user.
    pub(crate) questions_forbidden: bool,
    /// Provider tools added.
    pub(crate) tools: Vec<String>,
    /// Tools removed (including Accord tools the role may not call).
    pub(crate) tools_deny: Vec<String>,
    /// Network access granted by the plan.
    pub(crate) network: bool,
}

/// The MCP name of an Accord tool as providers see it.
pub(crate) fn mcp_tool(name: &str) -> String {
    format!("mcp__{}__{name}", tools::SERVER_NAME)
}

/// Computes the plan's contribution for a job of `kind`; an error (a
/// missing skill) fails the job.
pub(crate) fn plan_extras(
    b: &Board,
    kind: JobKind,
    config_dir: Option<&Path>,
) -> Result<PlanExtras, String> {
    let mut out = PlanExtras::default();
    if kind == JobKind::Select {
        out.agent = "selector".into();
        if let Some(sel) = &b.objective_data().selection {
            out.instructions.clone_from(&sel.selector_instructions);
        }
        return Ok(out);
    }
    let Some(plan) = b.plan() else {
        return Ok(out);
    };
    let Some(agent) = accord_engine::plan::job_agent(plan, kind) else {
        return Ok(out);
    };
    let phase = accord_engine::plan::job_phase(plan, kind);
    let checker = accord_engine::plan::job_role(kind).is_some_and(|(_, c)| c);
    out.agent.clone_from(&agent.name);
    out.instructions.clone_from(&agent.instructions);
    out.tools.clone_from(&agent.tools);
    out.tools_deny.clone_from(&agent.tools_deny);
    out.network = agent.network;
    out.handoff = phase.and_then(|p| {
        if checker {
            p.check.as_ref().and_then(|c| c.handoff.clone())
        } else {
            p.handoff.clone()
        }
    });
    out.questions_forbidden = phase.is_some_and(|p| p.questions == Questions::Forbidden);
    if out.questions_forbidden {
        out.tools_deny.push(mcp_tool(tools::ASK_QUESTION.name));
    }
    for name in &agent.skills {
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
    Ok(out)
}
