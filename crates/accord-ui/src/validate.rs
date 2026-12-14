//! A small stand-in validator for [`MemoryBackend`](crate::MemoryBackend):
//! YAML → JSON plus the rules of docs/PLANS.md that matter for editing.
//! The real backend uses Accord's own plan validation instead.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::types::{
    Corrections, Difficulty, HumanRule, NoAccord, NoAccordStep, PhaseOutputs, Problem,
    ResolvedAgent, ResolvedCheck, ResolvedManager, ResolvedPhase, ResolvedPlan, TalkTo, Validation,
};

/// Phase kinds in their required order.
pub const KINDS: [&str; 6] = [
    "research",
    "design",
    "breakdown",
    "implement",
    "integrate",
    "verify",
];

/// Valid `handoff` items.
pub const HANDOFF: [&str; 11] = [
    "objective",
    "criteria",
    "brief",
    "design",
    "decisions",
    "work_plan",
    "task",
    "diff",
    "findings",
    "evidence",
    "answers",
];

/// What a custom kind can produce.
pub const PRODUCES: [&str; 2] = ["document", "changes"];

/// The manager's abilities (besides `{approve_phases: [ids]}`).
pub const ABILITIES: [&str; 6] = [
    "add_context",
    "answer_from_record",
    "digest",
    "guide",
    "rule_disputes",
    "approve_interfaces",
];

/// Requests beyond the manager's hard limits, with what they would do.
const HARD_LIMITS: [(&str, &str); 11] = [
    ("override_checks", "override a failing check"),
    ("accept_exceptions", "accept an exception"),
    ("change_criteria", "add, change or remove a criterion"),
    ("accept_objective", "accept the objective"),
    ("change_plan", "change or save a plan"),
    ("save_plan", "change or save a plan"),
    ("replan", "re-plan"),
    ("record_evidence", "record evidence"),
    ("approve", "stand in for the checker a plan names"),
    ("check", "stand in for the checker a plan names"),
    ("write", "write to a repository"),
];

/// What validation needs to know about the rest of the configuration.
#[derive(Debug, Default, Clone)]
pub struct Context {
    pub profiles: BTreeSet<String>,
    pub skills: BTreeSet<String>,
    /// Valid plans: name → phase ids.
    pub plans: BTreeMap<String, Vec<String>>,
}

/// Parse YAML into JSON; a syntax error becomes one positioned problem.
pub fn parse(yaml: &str) -> Result<Value, Problem> {
    match serde_saphyr::from_str::<Value>(yaml) {
        Ok(Value::Null) => Err(Problem::new("", "the document is empty")),
        Ok(v) => Ok(v),
        Err(e) => {
            let loc = e.location();
            let mut message = e.without_snippet().to_string();
            if let Some(i) = message.rfind(" at line ") {
                message.truncate(i);
            }
            Err(Problem {
                path: String::new(),
                message,
                line: loc.and_then(|l| u32::try_from(l.line()).ok()),
                column: loc.and_then(|l| u32::try_from(l.column()).ok()),
            })
        }
    }
}

fn run(yaml: &str, check: impl FnOnce(&mut Checker, &Value)) -> Validation {
    match parse(yaml) {
        Err(p) => Validation {
            parsed: None,
            problems: vec![p],
            agent_order: None,
        },
        Ok(v) => {
            let mut c = Checker::default();
            check(&mut c, &v);
            let problems = c
                .problems
                .into_iter()
                .map(|mut p| {
                    if p.line.is_none()
                        && let Some((line, col)) = locate(yaml, &p.path)
                    {
                        p.line = Some(line);
                        p.column = Some(col);
                    }
                    p
                })
                .collect();
            Validation {
                parsed: Some(v),
                problems,
                agent_order: None,
            }
        }
    }
}

/// The keys of a plan's `agents` mapping in document order (`None` when
/// the YAML does not parse or `agents` is not a mapping). JSON objects in
/// this crate sort their keys, so this is how the YAML order is kept.
pub fn agent_order(yaml: &str) -> Option<Vec<String>> {
    use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};

    struct Keys(Vec<String>);
    impl<'de> serde::Deserialize<'de> for Keys {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = Keys;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a mapping")
                }
                fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Keys, A::Error> {
                    let mut out = Vec::new();
                    while let Some(k) = m.next_key::<String>()? {
                        m.next_value::<IgnoredAny>()?;
                        out.push(k);
                    }
                    Ok(Keys(out))
                }
            }
            d.deserialize_map(V)
        }
    }

    #[derive(serde::Deserialize)]
    struct Top {
        #[serde(default)]
        agents: Option<Keys>,
    }
    serde_saphyr::from_str::<Top>(yaml)
        .ok()?
        .agents
        .map(|k| k.0)
}

/// Validate a plan.
pub fn validate_plan(yaml: &str, ctx: &Context) -> Validation {
    let mut v = run(yaml, |c, v| c.plan(v, ctx));
    if v.parsed.is_some() {
        v.agent_order = agent_order(yaml);
    }
    v
}

/// Validate `selector.yaml`.
pub fn validate_selector(yaml: &str, ctx: &Context) -> Validation {
    run(yaml, |c, v| c.selector(v, ctx, "", true))
}

/// Validate `projects.yaml`.
pub fn validate_projects(yaml: &str, ctx: &Context) -> Validation {
    run(yaml, |c, v| c.projects(v, ctx))
}

#[derive(Default)]
struct Checker {
    problems: Vec<Problem>,
}

fn join(base: &str, key: &str) -> String {
    if base.is_empty() {
        key.to_owned()
    } else {
        format!("{base}.{key}")
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "a mapping",
    }
}

impl Checker {
    fn err(&mut self, path: impl Into<String>, msg: impl Into<String>) {
        self.problems.push(Problem::new(path, msg));
    }

    fn map<'a>(&mut self, v: &'a Value, path: &str) -> Option<&'a Map<String, Value>> {
        match v {
            Value::Object(m) => Some(m),
            other => {
                self.err(
                    path,
                    format!("expected a mapping, found {}", type_name(other)),
                );
                None
            }
        }
    }

    fn known(&mut self, m: &Map<String, Value>, path: &str, keys: &[&str]) {
        for k in m.keys() {
            if !keys.contains(&k.as_str()) {
                self.err(join(path, k), format!("unknown field `{k}`"));
            }
        }
    }

    fn string<'a>(&mut self, m: &'a Map<String, Value>, path: &str, key: &str) -> Option<&'a str> {
        match m.get(key) {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s),
            Some(other) => {
                self.err(
                    join(path, key),
                    format!("expected a string, found {}", type_name(other)),
                );
                None
            }
        }
    }

    fn required_string<'a>(
        &mut self,
        m: &'a Map<String, Value>,
        path: &str,
        key: &str,
    ) -> Option<&'a str> {
        let s = self.string(m, path, key);
        if s.is_none() && !m.contains_key(key) {
            self.err(join(path, key), format!("`{key}` is required"));
        }
        s.filter(|s| {
            if s.trim().is_empty() {
                self.err(join(path, key), format!("`{key}` must not be empty"));
                false
            } else {
                true
            }
        })
    }

    fn boolean(&mut self, m: &Map<String, Value>, path: &str, key: &str) -> Option<bool> {
        match m.get(key) {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(other) => {
                self.err(
                    join(path, key),
                    format!("expected true or false, found {}", type_name(other)),
                );
                None
            }
        }
    }

    fn enumeration<'a>(
        &mut self,
        m: &'a Map<String, Value>,
        path: &str,
        key: &str,
        allowed: &[&str],
    ) -> Option<&'a str> {
        let s = self.string(m, path, key)?;
        if allowed.contains(&s) {
            Some(s)
        } else {
            self.err(
                join(path, key),
                format!("`{s}` is not one of {}", allowed.join(", ")),
            );
            None
        }
    }

    fn rounds(&mut self, m: &Map<String, Value>, path: &str, key: &str) -> Option<u64> {
        match m.get(key) {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) => match n.as_u64() {
                Some(r) if r >= 1 => Some(r),
                _ => {
                    self.err(join(path, key), "must be a whole number of at least 1");
                    None
                }
            },
            Some(other) => {
                self.err(
                    join(path, key),
                    format!("expected a number, found {}", type_name(other)),
                );
                None
            }
        }
    }

    fn strings(&mut self, m: &Map<String, Value>, path: &str, key: &str) -> Vec<String> {
        let p = join(path, key);
        match m.get(key) {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => {
                let mut out = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    match item {
                        Value::String(s) if !s.trim().is_empty() => out.push(s.clone()),
                        Value::String(_) => self.err(format!("{p}[{i}]"), "must not be empty"),
                        other => self.err(
                            format!("{p}[{i}]"),
                            format!("expected a string, found {}", type_name(other)),
                        ),
                    }
                }
                out
            }
            Some(other) => {
                self.err(p, format!("expected a list, found {}", type_name(other)));
                Vec::new()
            }
        }
    }

    fn version(&mut self, m: &Map<String, Value>) {
        match m.get("version") {
            None => self.err("version", "`version` is required (use 1)"),
            Some(Value::Number(n)) if n.as_u64() == Some(1) => {}
            Some(other) => self.err("version", format!("unknown version {other}; use 1")),
        }
    }

    fn skills(&mut self, m: &Map<String, Value>, path: &str, ctx: &Context) {
        let skills = self.strings(m, path, "skills");
        for (i, s) in skills.iter().enumerate() {
            if !ctx.skills.contains(s) {
                self.err(
                    format!("{}[{i}]", join(path, "skills")),
                    format!("skill `{s}` does not exist under skills/"),
                );
            }
        }
    }

    fn profile_name(&mut self, path: String, name: &str, ctx: &Context, allow_ask: bool) {
        if allow_ask && name == "ask" {
            return;
        }
        if !ctx.profiles.contains(name) {
            self.err(path, format!("profile `{name}` does not exist"));
        }
    }

    fn profile(&mut self, v: &Value, path: &str, ctx: &Context) {
        match v {
            Value::String(s) => self.profile_name(path.to_owned(), s, ctx, true),
            Value::Array(items) => {
                if items.is_empty() {
                    self.err(path, "a profile list must not be empty");
                }
                for (i, item) in items.iter().enumerate() {
                    match item {
                        Value::String(s) => {
                            self.profile_name(format!("{path}[{i}]"), s, ctx, false)
                        }
                        other => self.err(
                            format!("{path}[{i}]"),
                            format!("expected a profile name, found {}", type_name(other)),
                        ),
                    }
                }
            }
            Value::Object(m) => {
                if !m.contains_key("default") {
                    self.err(path, "a profile map needs a `default` entry");
                }
                for (k, item) in m {
                    let p = join(path, k);
                    if k != "default" && Difficulty::parse(k).is_none() {
                        self.err(
                            p.clone(),
                            format!("`{k}` is not default, trivial, small, medium or large"),
                        );
                    }
                    match item {
                        Value::String(s) => self.profile_name(p, s, ctx, true),
                        other => self.err(
                            p,
                            format!("expected a profile name, found {}", type_name(other)),
                        ),
                    }
                }
            }
            other => self.err(
                path,
                format!(
                    "expected a profile name, list or map by difficulty, found {}",
                    type_name(other)
                ),
            ),
        }
    }

    fn plan(&mut self, v: &Value, ctx: &Context) {
        let Some(m) = self.map(v, "") else { return };
        self.known(
            m,
            "",
            &[
                "version",
                "name",
                "description",
                "use_when",
                "acceptance",
                "defaults",
                "kinds",
                "agents",
                "phases",
                "manager",
            ],
        );
        self.version(m);
        if let Some(name) = self.required_string(m, "", "name")
            && !crate::server::valid_name(name)
        {
            self.err("name", "use lowercase letters, digits, '-' and '_'");
        }
        self.string(m, "", "description");
        self.string(m, "", "use_when");
        let acceptance = self
            .enumeration(m, "", "acceptance", &["evidence", "user", "none"])
            .unwrap_or("evidence");
        if let Some(d) = m.get("defaults")
            && let Some(d) = self.map(d, "defaults")
        {
            self.known(
                d,
                "defaults",
                &[
                    "questions",
                    "on_attempts_exhausted",
                    "max_interface_requests",
                ],
            );
            self.count(d, "defaults", "max_interface_requests");
            self.enumeration(d, "defaults", "questions", &["allowed", "forbidden"]);
            self.enumeration(
                d,
                "defaults",
                "on_attempts_exhausted",
                &["ask_human", "fail"],
            );
        }
        // Custom kinds: name → what it produces (`document` or `changes`).
        let mut custom: BTreeMap<String, &str> = BTreeMap::new();
        if let Some(k) = m.get("kinds")
            && let Some(k) = self.map(k, "kinds")
        {
            for (name, kind) in k {
                let p = join("kinds", name);
                if !crate::server::valid_name(name) {
                    self.err(p.clone(), "use lowercase letters, digits, '-' and '_'");
                }
                if KINDS.contains(&name.as_str()) {
                    self.err(
                        p.clone(),
                        format!("`{name}` is a built-in kind; choose another name"),
                    );
                }
                let Some(km) = self.map(kind, &p) else {
                    continue;
                };
                self.known(
                    km,
                    &p,
                    &[
                        "description",
                        "produces",
                        "instructions",
                        "check_instructions",
                        "network",
                    ],
                );
                self.string(km, &p, "description");
                let produces = if km.contains_key("produces") {
                    self.enumeration(km, &p, "produces", &PRODUCES)
                } else {
                    self.err(
                        join(&p, "produces"),
                        "`produces` is required (document or changes)",
                    );
                    None
                };
                match self.string(km, &p, "instructions") {
                    Some(s) if !s.trim().is_empty() => {}
                    _ if km
                        .get("instructions")
                        .is_some_and(|v| !v.is_string() && !v.is_null()) => {}
                    _ => self.err(
                        join(&p, "instructions"),
                        "a custom kind needs instructions: what its author must do",
                    ),
                }
                self.string(km, &p, "check_instructions");
                self.boolean(km, &p, "network");
                custom.insert(name.clone(), produces.unwrap_or("document"));
            }
        }
        let mut agents = BTreeSet::new();
        if let Some(a) = m.get("agents")
            && let Some(a) = self.map(a, "agents")
        {
            for (name, agent) in a {
                agents.insert(name.clone());
                let p = join("agents", name);
                let Some(am) = self.map(agent, &p) else {
                    continue;
                };
                self.known(
                    am,
                    &p,
                    &[
                        "description",
                        "instructions",
                        "profile",
                        "tools",
                        "tools_deny",
                        "skills",
                        "network",
                    ],
                );
                self.string(am, &p, "description");
                self.string(am, &p, "instructions");
                match am.get("profile") {
                    Some(pv) => self.profile(pv, &join(&p, "profile"), ctx),
                    None => self.err(join(&p, "profile"), "`profile` is required"),
                }
                self.strings(am, &p, "tools");
                self.strings(am, &p, "tools_deny");
                self.skills(am, &p, ctx);
                self.boolean(am, &p, "network");
            }
        }
        let phases = match m.get("phases") {
            Some(Value::Array(p)) => p.as_slice(),
            Some(other) => {
                self.err(
                    "phases",
                    format!("expected a list, found {}", type_name(other)),
                );
                return;
            }
            None => &[],
        };
        if phases.is_empty() {
            self.err("phases", "a plan needs at least one phase");
            return;
        }
        let mut ids = BTreeSet::new();
        let mut kinds: Vec<(usize, &str)> = Vec::new();
        // Earlier phases: id → the names of the fields it publishes.
        let mut earlier: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let manager = m.get("manager").and_then(Value::as_object);
        let manager_rules = manager.is_some_and(|mg| {
            mg.get("enabled").and_then(Value::as_bool) != Some(false)
                && mg
                    .get("can")
                    .and_then(Value::as_array)
                    .is_some_and(|c| c.iter().any(|a| a.as_str() == Some("rule_disputes")))
        });
        let mut later_ids = BTreeSet::new();
        for phase in phases {
            if let Some(id) = phase.get("id").and_then(Value::as_str) {
                later_ids.insert(id.to_owned());
            }
        }
        let mut changes = false;
        for (i, phase) in phases.iter().enumerate() {
            let p = format!("phases[{i}]");
            let Some(pm) = self.map(phase, &p) else {
                continue;
            };
            self.known(
                pm,
                &p,
                &[
                    "id",
                    "kind",
                    "agent",
                    "optional",
                    "handoff",
                    "inputs",
                    "outputs",
                    "check",
                    "human",
                    "talk_to",
                    "questions",
                    "on_attempts_exhausted",
                    "tools",
                    "tools_deny",
                    "skills",
                    "max_correction_rounds",
                    "on_no_accord",
                    "max_interface_requests",
                ],
            );
            if let Some(id) = self.required_string(pm, &p, "id") {
                if !ids.insert(id.to_owned()) {
                    self.err(join(&p, "id"), format!("phase id `{id}` is used twice"));
                } else if id == "manager" {
                    self.err(
                        join(&p, "id"),
                        "`manager` is reserved (it names the manager in {consult: manager})",
                    );
                }
            }
            match self.string(pm, &p, "kind") {
                None if !pm.contains_key("kind") => {
                    self.err(join(&p, "kind"), "`kind` is required");
                }
                None => {}
                Some(kind) if custom.contains_key(kind) => {
                    let produces = custom.get(kind).copied().unwrap_or("document");
                    if produces == "changes" {
                        changes = true;
                        if let Some((_, after)) = kinds
                            .iter()
                            .find(|(_, k)| matches!(*k, "integrate" | "verify"))
                        {
                            self.err(
                                join(&p, "kind"),
                                format!(
                                    "kind `{kind}` produces changes, so its phase must come before {after}"
                                ),
                            );
                        }
                    }
                }
                Some(kind) if !KINDS.contains(&kind) => self.err(
                    join(&p, "kind"),
                    format!(
                        "unknown kind `{kind}`; use one of {} or a kind defined under kinds",
                        KINDS.join(", ")
                    ),
                ),
                Some(kind) => {
                    if kinds.iter().any(|(_, k)| *k == kind) {
                        self.err(join(&p, "kind"), format!("kind `{kind}` appears twice"));
                    } else {
                        kinds.push((i, kind));
                    }
                }
            }
            if let Some(agent) = self.required_string(pm, &p, "agent")
                && !agents.contains(agent)
            {
                self.err(
                    join(&p, "agent"),
                    format!("agent `{agent}` is not defined under agents"),
                );
            }
            self.boolean(pm, &p, "optional");
            let own_id = pm.get("id").and_then(Value::as_str).unwrap_or_default();
            let kind_name = pm.get("kind").and_then(Value::as_str).unwrap_or_default();
            let produces = custom.get(kind_name).copied();
            self.inputs(pm, &p, &earlier, &later_ids);
            let declared = self.outputs(pm, &p, kind_name, produces);
            self.talk_to(pm, &p, own_id, &earlier, &later_ids);
            self.enumeration(pm, &p, "questions", &["allowed", "forbidden"]);
            self.enumeration(pm, &p, "on_attempts_exhausted", &["ask_human", "fail"]);
            self.count(pm, &p, "max_interface_requests");
            self.strings(pm, &p, "tools");
            self.strings(pm, &p, "tools_deny");
            self.skills(pm, &p, ctx);
            if let Some(cv) = pm.get("check") {
                let cp = join(&p, "check");
                if let Some(cm) = self.map(cv, &cp) {
                    self.known(
                        cm,
                        &cp,
                        &[
                            "agent",
                            "independent_provider",
                            "max_rounds",
                            "on_no_accord",
                            "tools",
                            "tools_deny",
                            "handoff",
                            "inputs",
                        ],
                    );
                    if let Some(agent) = self.required_string(cm, &cp, "agent")
                        && !agents.contains(agent)
                    {
                        self.err(
                            join(&cp, "agent"),
                            format!("agent `{agent}` is not defined under agents"),
                        );
                    }
                    self.boolean(cm, &cp, "independent_provider");
                    self.rounds(cm, &cp, "max_rounds");
                    self.chain(cm, &cp, own_id, &earlier, &later_ids, manager_rules);
                    self.strings(cm, &cp, "tools");
                    self.strings(cm, &cp, "tools_deny");
                    self.inputs(cm, &cp, &earlier, &later_ids);
                }
            }
            let loops = pm.contains_key("check")
                || kind_name == "verify"
                || pm.contains_key("max_correction_rounds");
            if let Some(hv) = pm.get("human") {
                self.human(hv, &join(&p, "human"), &declared, loops);
            }
            self.rounds(pm, &p, "max_correction_rounds");
            if pm.contains_key("on_no_accord") {
                self.chain(pm, &p, own_id, &earlier, &later_ids, manager_rules);
            }
            if !own_id.is_empty() {
                let (_, builtin) = crate::fields::builtin_fields(kind_name, produces);
                let mut published: BTreeSet<String> = builtin.keys().cloned().collect();
                published.extend(declared.keys().cloned());
                earlier.insert(own_id.to_owned(), published);
            }
        }
        let rank = |k: &str| KINDS.iter().position(|x| *x == k).unwrap_or(0);
        for w in kinds.windows(2) {
            if rank(w[1].1) < rank(w[0].1) {
                self.err(
                    format!("phases[{}].kind", w[1].0),
                    format!(
                        "`{}` must come before `{}` (order: {})",
                        w[1].1,
                        w[0].1,
                        KINDS.join(", ")
                    ),
                );
            }
        }
        let has = |k: &str| kinds.iter().any(|(_, x)| *x == k);
        if !has("implement") {
            for (i, k) in &kinds {
                if *k == "breakdown" {
                    self.err(
                        format!("phases[{i}].kind"),
                        format!("`{k}` needs an `implement` phase"),
                    );
                } else if matches!(*k, "integrate" | "verify") && !changes {
                    self.err(
                        format!("phases[{i}].kind"),
                        format!(
                            "`{k}` needs an `implement` phase (or a custom kind that produces changes)"
                        ),
                    );
                }
            }
        }
        if acceptance == "evidence" && !has("verify") {
            self.err(
                "acceptance",
                "`acceptance: evidence` needs a `verify` phase",
            );
        }
        if let Some(mv) = m.get("manager") {
            self.manager(mv, &agents, &ids);
        }
    }

    /// A whole number of at least 0.
    fn count(&mut self, m: &Map<String, Value>, path: &str, key: &str) -> Option<u64> {
        match m.get(key) {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) if n.as_u64().is_some() => n.as_u64(),
            Some(_) => {
                self.err(join(path, key), "must be a whole number of at least 0");
                None
            }
        }
    }

    /// `inputs` (or its older name `handoff`; not both): built-in items,
    /// earlier phase ids and `<earlier phase id>.<field it publishes>`.
    fn inputs(
        &mut self,
        m: &Map<String, Value>,
        path: &str,
        earlier: &BTreeMap<String, BTreeSet<String>>,
        later: &BTreeSet<String>,
    ) {
        if m.contains_key("inputs") && m.contains_key("handoff") {
            self.err(
                join(path, "inputs"),
                "give `inputs` or its older name `handoff`, not both",
            );
        }
        for key in ["inputs", "handoff"] {
            let items = self.strings(m, path, key);
            for (j, h) in items.iter().enumerate() {
                if HANDOFF.contains(&h.as_str()) {
                    continue;
                }
                let (phase, field) = match h.split_once('.') {
                    Some((p, f)) => (p, Some(f)),
                    None => (h.as_str(), None),
                };
                let msg = match (earlier.get(phase), field) {
                    (Some(_), None) => continue,
                    (Some(fields), Some(f)) if fields.contains(f) => continue,
                    (Some(_), Some(f)) => {
                        format!("phase `{phase}` does not publish a field `{f}`")
                    }
                    (None, _) if later.contains(phase) => {
                        format!("phase `{phase}` comes later; only earlier phases can be inputs")
                    }
                    (None, _) => format!("unknown input `{h}`"),
                };
                self.err(format!("{path}.{key}[{j}]"), msg);
            }
        }
    }

    /// `outputs`: field name → declaration. Returns the declarations
    /// (name → type) for `human.when`.
    fn outputs(
        &mut self,
        m: &Map<String, Value>,
        path: &str,
        kind: &str,
        produces: Option<&str>,
    ) -> BTreeMap<String, Value> {
        let mut out = BTreeMap::new();
        let Some(ov) = m.get("outputs") else {
            return out;
        };
        if ov.is_null() {
            return out;
        }
        let op = join(path, "outputs");
        let Some(om) = self.map(ov, &op) else {
            return out;
        };
        let (_, builtin) = crate::fields::builtin_fields(kind, produces);
        for (name, decl) in om {
            let fp = join(&op, name);
            if !crate::server::valid_name(name) {
                self.err(fp.clone(), "use lowercase letters, digits, '-' and '_'");
            }
            if builtin.contains_key(name) {
                self.err(
                    fp.clone(),
                    format!("`{name}` is a built-in field of this kind; choose another name"),
                );
            }
            let mut probs = Vec::new();
            crate::fields::check(decl, &fp, &mut probs);
            for (pp, msg) in probs {
                self.err(pp, msg);
            }
            out.insert(name.clone(), decl.clone());
        }
        out
    }

    /// `talk_to`: earlier phases (not itself) or the user, each at most
    /// once.
    fn talk_to(
        &mut self,
        m: &Map<String, Value>,
        path: &str,
        own: &str,
        earlier: &BTreeMap<String, BTreeSet<String>>,
        later: &BTreeSet<String>,
    ) {
        let list = match m.get("talk_to") {
            None | Some(Value::Null) => return,
            Some(Value::Array(l)) => l,
            Some(other) => {
                self.err(
                    join(path, "talk_to"),
                    format!("expected a list, found {}", type_name(other)),
                );
                return;
            }
        };
        let mut seen = BTreeSet::new();
        for (i, e) in list.iter().enumerate() {
            let ep = format!("{path}.talk_to[{i}]");
            let Some(em) = self.map(e, &ep) else { continue };
            self.known(em, &ep, &["phase", "human", "when", "max"]);
            let phase = self.string(em, &ep, "phase");
            let human = self.boolean(em, &ep, "human").unwrap_or(false);
            self.enumeration(em, &ep, "when", &["anytime", "no_accord"]);
            if em.contains_key("max") {
                self.rounds(em, &ep, "max");
            }
            let target = match (phase, human) {
                (Some(_), true) | (None, false) => {
                    self.err(
                        ep.clone(),
                        "an entry names one target: `phase: <id>` or `human: true`",
                    );
                    continue;
                }
                (None, true) => {
                    if m.get("questions").and_then(Value::as_str) == Some("forbidden") {
                        self.err(
                            join(&ep, "human"),
                            "a `human` entry contradicts this phase's `questions: forbidden`",
                        );
                    }
                    "the user".to_owned()
                }
                (Some(p), false) => {
                    if p == own {
                        self.err(join(&ep, "phase"), "a phase cannot talk to itself");
                    } else if !earlier.contains_key(p) {
                        self.err(
                            join(&ep, "phase"),
                            if later.contains(p) {
                                format!(
                                    "phase `{p}` comes later; only earlier phases can be consulted"
                                )
                            } else {
                                format!("unknown phase `{p}`")
                            },
                        );
                    }
                    p.to_owned()
                }
            };
            if !seen.insert(target.clone()) {
                self.err(ep, format!("{target} is listed twice"));
            }
        }
    }

    /// `on_no_accord`: one step or an ordered list of `{consult: <earlier
    /// phase>|manager}`, `ask_human`, `accept`, `fail`.
    fn chain(
        &mut self,
        m: &Map<String, Value>,
        path: &str,
        own: &str,
        earlier: &BTreeMap<String, BTreeSet<String>>,
        later: &BTreeSet<String>,
        manager_rules: bool,
    ) {
        let cp = join(path, "on_no_accord");
        let steps: Vec<(String, &Value)> = match m.get("on_no_accord") {
            None | Some(Value::Null) => return,
            Some(Value::Array(l)) => l
                .iter()
                .enumerate()
                .map(|(i, v)| (format!("{cp}[{i}]"), v))
                .collect(),
            Some(v) => vec![(cp.clone(), v)],
        };
        let mut terminal_seen = false;
        let mut consulted = BTreeSet::new();
        for (sp, v) in steps {
            if terminal_seen {
                self.err(sp.clone(), "nothing may follow ask_human, accept or fail");
            }
            match v {
                Value::String(s) if matches!(s.as_str(), "ask_human" | "accept" | "fail") => {
                    terminal_seen = true;
                }
                Value::Object(o) if o.len() == 1 && o.contains_key("consult") => {
                    let Some(t) = o.get("consult").and_then(Value::as_str) else {
                        self.err(join(&sp, "consult"), "expected a phase id or manager");
                        continue;
                    };
                    let tp = join(&sp, "consult");
                    if !consulted.insert(t.to_owned()) {
                        self.err(tp.clone(), format!("`{t}` is consulted twice in one chain"));
                    }
                    if t == "manager" {
                        if !manager_rules {
                            self.err(
                                tp,
                                "{consult: manager} needs an enabled manager with rule_disputes",
                            );
                        }
                    } else if t == own {
                        self.err(tp, "a phase cannot consult itself");
                    } else if !earlier.contains_key(t) {
                        self.err(
                            tp,
                            if later.contains(t) {
                                format!("phase `{t}` comes later; only earlier phases can be consulted")
                            } else {
                                format!("unknown phase `{t}`")
                            },
                        );
                    }
                }
                other => self.err(
                    sp,
                    format!(
                        "expected ask_human, accept, fail or {{consult: <phase id>|manager}}, found {}",
                        match other {
                            Value::String(s) => format!("`{s}`"),
                            o => type_name(o).to_owned(),
                        }
                    ),
                ),
            }
        }
    }

    /// `human: {approve: never|always|when (or a boolean), when: [...]}`.
    fn human(&mut self, v: &Value, path: &str, declared: &BTreeMap<String, Value>, loops: bool) {
        let Some(hm) = self.map(v, path) else { return };
        self.known(hm, path, &["approve", "when"]);
        let approve = match hm.get("approve") {
            None | Some(Value::Null) => "never",
            Some(Value::Bool(true)) => "always",
            Some(Value::Bool(false)) => "never",
            Some(Value::String(s)) if matches!(s.as_str(), "never" | "always" | "when") => s,
            Some(_) => {
                self.err(
                    join(path, "approve"),
                    "expected never, always, when (or true / false)",
                );
                return;
            }
        };
        let wp = join(path, "when");
        let conds = match hm.get("when") {
            None | Some(Value::Null) => &[][..],
            Some(Value::Array(l)) => l.as_slice(),
            Some(other) => {
                self.err(wp, format!("expected a list, found {}", type_name(other)));
                return;
            }
        };
        if approve == "when" && conds.is_empty() {
            self.err(wp.clone(), "`approve: when` needs at least one condition");
        }
        if approve != "when" && !conds.is_empty() {
            self.err(wp.clone(), "conditions apply only with `approve: when`");
        }
        for (i, c) in conds.iter().enumerate() {
            let p = format!("{wp}[{i}]");
            let Some(cm) = self.map(c, &p) else { continue };
            if cm.len() != 1 {
                self.err(
                    p.clone(),
                    "a condition has exactly one of difficulty, output, rounds_over, consulted",
                );
                continue;
            }
            let Some((k, val)) = cm.iter().next() else {
                continue;
            };
            let kp = join(&p, k);
            match k.as_str() {
                "difficulty" => match val.as_array() {
                    Some(l) if !l.is_empty() => {
                        for (j, d) in l.iter().enumerate() {
                            if d.as_str().and_then(Difficulty::parse).is_none() {
                                self.err(
                                    format!("{kp}[{j}]"),
                                    "use trivial, small, medium or large",
                                );
                            }
                        }
                    }
                    _ => self.err(kp, "expected a list of difficulties"),
                },
                "output" => {
                    let Some(om) = val.as_object().filter(|o| !o.is_empty()) else {
                        self.err(kp, "expected {field: value} of this phase's outputs");
                        continue;
                    };
                    for (field, want) in om {
                        let fp = join(&kp, field);
                        let Some(decl) = declared.get(field) else {
                            self.err(fp, format!("this phase declares no output `{field}`"));
                            continue;
                        };
                        let ty = crate::fields::type_of(decl).unwrap_or_default();
                        if !crate::fields::is_scalar(ty) {
                            self.err(fp, format!("a condition cannot test a {ty} field"));
                            continue;
                        }
                        let values: Vec<&Value> = match want {
                            Value::Array(l) => l.iter().collect(),
                            v => vec![v],
                        };
                        for v in values {
                            let ok = match ty {
                                "bool" => v.is_boolean(),
                                "int" => v.as_i64().is_some() || v.as_u64().is_some(),
                                "float" => v.is_number(),
                                "enum" => decl
                                    .get("values")
                                    .and_then(Value::as_array)
                                    .is_some_and(|vals| vals.contains(v)),
                                _ => v.is_string(),
                            };
                            if !ok {
                                self.err(
                                    fp.clone(),
                                    format!("{v} is not a value of the {ty} field `{field}`"),
                                );
                            }
                        }
                    }
                }
                "rounds_over" => {
                    if val.as_u64().is_none() {
                        self.err(kp, "must be a whole number of at least 0");
                    } else if !loops {
                        self.err(kp, "rounds_over needs a check or a correction loop");
                    }
                }
                "consulted" => {
                    if val != &Value::Bool(true) {
                        self.err(kp, "consulted only takes true");
                    }
                }
                other => self.err(
                    kp,
                    format!(
                        "unknown condition `{other}`; use difficulty, output, rounds_over or consulted"
                    ),
                ),
            }
        }
    }

    /// The `manager:` block.
    fn manager(&mut self, v: &Value, agents: &BTreeSet<String>, phases: &BTreeSet<String>) {
        let Some(mm) = self.map(v, "manager") else {
            return;
        };
        self.known(mm, "manager", &["enabled", "agent", "can", "max_turns"]);
        if self.boolean(mm, "manager", "enabled") == Some(false) {
            for k in ["agent", "can", "max_turns"] {
                if mm.contains_key(k) {
                    self.err(
                        join("manager", k),
                        "a disabled manager takes no other settings",
                    );
                }
            }
            return;
        }
        if let Some(a) = self.string(mm, "manager", "agent")
            && !agents.contains(a)
        {
            self.err(
                "manager.agent",
                format!("agent `{a}` is not defined under agents"),
            );
        }
        self.rounds(mm, "manager", "max_turns");
        let list = match mm.get("can") {
            None | Some(Value::Null) => return,
            Some(Value::Array(l)) => l,
            Some(other) => {
                self.err(
                    "manager.can",
                    format!("expected a list, found {}", type_name(other)),
                );
                return;
            }
        };
        let mut seen = BTreeSet::new();
        for (i, a) in list.iter().enumerate() {
            let ap = format!("manager.can[{i}]");
            let name = match a {
                Value::String(s) if ABILITIES.contains(&s.as_str()) => s.clone(),
                Value::String(s) if s == "approve_phases" => {
                    self.err(
                        ap,
                        "approve_phases needs the phases: {approve_phases: [ids]}",
                    );
                    continue;
                }
                Value::String(s) => {
                    let msg = match HARD_LIMITS.iter().find(|(n, _)| n == s) {
                        Some((_, what)) => format!(
                            "manager ability `{s}` is refused: the manager can never {what}, whatever the plan says (hard limit)"
                        ),
                        None => format!(
                            "unknown manager ability `{s}`; use one of {}, or {{approve_phases: [ids]}}",
                            ABILITIES.join(", ")
                        ),
                    };
                    self.err(ap, msg);
                    continue;
                }
                Value::Object(o) if o.len() == 1 && o.contains_key("approve_phases") => {
                    let ids = self.strings(o, &ap, "approve_phases");
                    if ids.is_empty() {
                        self.err(join(&ap, "approve_phases"), "name at least one phase");
                    }
                    for (j, id) in ids.iter().enumerate() {
                        if !phases.contains(id) {
                            self.err(
                                format!("{ap}.approve_phases[{j}]"),
                                format!("the plan has no phase `{id}`"),
                            );
                        }
                    }
                    "approve_phases".to_owned()
                }
                _ => {
                    self.err(ap, "expected an ability name or {approve_phases: [ids]}");
                    continue;
                }
            };
            if !seen.insert(name.clone()) {
                self.err(
                    format!("manager.can[{i}]"),
                    format!("`{name}` is listed twice"),
                );
            }
        }
    }

    fn rules(&mut self, v: &Value, path: &str, ctx: &Context) {
        let Some(m) = self.map(v, path) else { return };
        for (k, rule) in m {
            let p = join(path, k);
            if Difficulty::parse(k).is_none() {
                self.err(
                    p.clone(),
                    format!("`{k}` is not trivial, small, medium or large"),
                );
            }
            let Some(rm) = self.map(rule, &p) else {
                continue;
            };
            self.known(rm, &p, &["plan", "skip"]);
            let plan = self.required_string(rm, &p, "plan");
            let skips = self.strings(rm, &p, "skip");
            if let Some(plan) = plan {
                match ctx.plans.get(plan) {
                    None => self.err(
                        join(&p, "plan"),
                        format!("plan `{plan}` does not exist or is invalid"),
                    ),
                    Some(ids) => {
                        for (i, s) in skips.iter().enumerate() {
                            if !ids.contains(s) {
                                self.err(
                                    format!("{p}.skip[{i}]"),
                                    format!("plan `{plan}` has no phase `{s}`"),
                                );
                            }
                        }
                        if !skips.is_empty() && skips.len() >= ids.len() {
                            self.err(
                                join(&p, "skip"),
                                "skipping every phase leaves no plan to run",
                            );
                        }
                    }
                }
            }
        }
    }

    fn selector(&mut self, v: &Value, ctx: &Context, path: &str, top: bool) {
        let Some(m) = self.map(v, path) else { return };
        let mut keys = vec![
            "mode",
            "default_plan",
            "default_difficulty",
            "agent",
            "confirm",
            "agent_levels",
            "may_skip_optional",
            "rules",
        ];
        if top {
            keys.push("version");
            self.version(m);
        }
        self.known(m, path, &keys);
        self.enumeration(m, path, "mode", &["agent", "fixed", "ask"]);
        if let Some(plan) = self.string(m, path, "default_plan")
            && !ctx.plans.contains_key(plan)
        {
            self.err(
                join(path, "default_plan"),
                format!("plan `{plan}` does not exist or is invalid"),
            );
        }
        self.enumeration(
            m,
            path,
            "default_difficulty",
            &["trivial", "small", "medium", "large"],
        );
        if let Some(av) = m.get("agent") {
            let ap = join(path, "agent");
            if let Some(am) = self.map(av, &ap) {
                self.known(am, &ap, &["profile", "instructions"]);
                if let Some(p) = self.string(am, &ap, "profile") {
                    self.profile_name(join(&ap, "profile"), p, ctx, false);
                }
                self.string(am, &ap, "instructions");
            }
        }
        self.enumeration(m, path, "confirm", &["never", "always", "large"]);
        self.boolean(m, path, "agent_levels");
        self.boolean(m, path, "may_skip_optional");
        if let Some(r) = m.get("rules") {
            self.rules(r, &join(path, "rules"), ctx);
        }
    }

    fn projects(&mut self, v: &Value, ctx: &Context) {
        let Some(m) = self.map(v, "") else { return };
        self.known(m, "", &["version", "projects"]);
        self.version(m);
        let list = match m.get("projects") {
            None | Some(Value::Null) => return,
            Some(Value::Array(l)) => l,
            Some(other) => {
                self.err(
                    "projects",
                    format!("expected a list, found {}", type_name(other)),
                );
                return;
            }
        };
        let mut names = BTreeSet::new();
        for (i, item) in list.iter().enumerate() {
            let p = format!("projects[{i}]");
            let Some(pm) = self.map(item, &p) else {
                continue;
            };
            self.known(
                pm,
                &p,
                &[
                    "name",
                    "repo",
                    "plan",
                    "difficulty",
                    "skip_phases",
                    "selector",
                    "notes",
                ],
            );
            if let Some(n) = self.required_string(pm, &p, "name")
                && !names.insert(n.to_owned())
            {
                self.err(join(&p, "name"), format!("project `{n}` is listed twice"));
            }
            self.required_string(pm, &p, "repo");
            let plan = self.string(pm, &p, "plan");
            if let Some(plan) = plan
                && !ctx.plans.contains_key(plan)
            {
                self.err(
                    join(&p, "plan"),
                    format!("plan `{plan}` does not exist or is invalid"),
                );
            }
            self.enumeration(
                pm,
                &p,
                "difficulty",
                &["trivial", "small", "medium", "large"],
            );
            let skips = self.strings(pm, &p, "skip_phases");
            if let Some(ids) = plan.and_then(|pl| ctx.plans.get(pl)) {
                for (j, s) in skips.iter().enumerate() {
                    if !ids.contains(s) {
                        self.err(
                            format!("{p}.skip_phases[{j}]"),
                            format!("the project's plan has no phase `{s}`"),
                        );
                    }
                }
            }
            if let Some(sv) = pm.get("selector") {
                self.selector(sv, ctx, &join(&p, "selector"), false);
            }
            self.string(pm, &p, "notes");
        }
    }
}

// ------------------------------------------------------------- resolution

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_agent(
    plan: &Value,
    name: &str,
    d: Difficulty,
    extra_tools: &[String],
    extra_skills: &[String],
) -> ResolvedAgent {
    let agent = plan.get("agents").and_then(|a| a.get(name));
    let (selection, profiles) = match agent.and_then(|a| a.get("profile")) {
        Some(Value::String(s)) if s == "ask" => ("ask", Vec::new()),
        Some(Value::String(s)) => ("fixed", vec![s.clone()]),
        Some(Value::Array(_)) => ("pick", str_list(agent.and_then(|a| a.get("profile")))),
        Some(Value::Object(m)) => {
            match m
                .get(d.as_str())
                .or_else(|| m.get("default"))
                .and_then(Value::as_str)
            {
                Some("ask") => ("ask", Vec::new()),
                Some(s) => ("fixed", vec![s.to_owned()]),
                None => ("ask", Vec::new()),
            }
        }
        _ => ("ask", Vec::new()),
    };
    let mut tools = str_list(agent.and_then(|a| a.get("tools")));
    tools.extend(extra_tools.iter().cloned());
    let mut skills = str_list(agent.and_then(|a| a.get("skills")));
    skills.extend(extra_skills.iter().cloned());
    ResolvedAgent {
        name: name.to_owned(),
        selection: selection.into(),
        profiles,
        tools,
        skills,
    }
}

fn steps_of(v: Option<&Value>) -> Vec<NoAccordStep> {
    let one = |v: &Value| match v {
        Value::String(s) => Some(NoAccordStep::terminal(s)),
        Value::Object(o) => o
            .get("consult")
            .and_then(Value::as_str)
            .map(NoAccordStep::consult),
        _ => None,
    };
    match v {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(l)) => l.iter().filter_map(one).collect(),
        Some(v) => one(v).into_iter().collect(),
    }
}

/// The chain an objective runs: consult steps naming absent phases (or a
/// manager that cannot rule) passed over, cut after the first terminal
/// step, ending in `ask_human` when no terminal step is left.
fn effective(written: &[NoAccordStep], present: &dyn Fn(&str) -> bool, manager: bool) -> NoAccord {
    let mut steps = Vec::new();
    let mut passed_over = Vec::new();
    for s in written {
        match s.target.as_deref() {
            Some("manager") if !manager => passed_over.push(s.clone()),
            Some(t) if t != "manager" && !present(t) => passed_over.push(s.clone()),
            _ => steps.push(s.clone()),
        }
    }
    if let Some(i) = steps.iter().position(|s| s.target.is_none()) {
        steps.truncate(i + 1);
    } else {
        steps.push(NoAccordStep::terminal("ask_human"));
    }
    NoAccord { steps, passed_over }
}

fn label(steps: &[NoAccordStep]) -> String {
    steps
        .iter()
        .map(NoAccordStep::label)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Resolve a (valid) plan at one difficulty. `agent_levels: false` would
/// use each map's `default`; the preview always follows difficulty.
pub fn resolve(plan: &Value, d: Difficulty, skips: &[String]) -> ResolvedPlan {
    let all_phases = plan
        .get("phases")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let present: BTreeSet<String> = all_phases
        .iter()
        .filter_map(|p| p.get("id").and_then(Value::as_str))
        .filter(|id| !skips.iter().any(|s| s == id))
        .map(str::to_owned)
        .collect();
    let mgr = plan.get("manager");
    let enabled = mgr.and_then(|m| m.get("enabled")).and_then(Value::as_bool) != Some(false);
    let can: Vec<Value> = if enabled {
        mgr.and_then(|m| m.get("can"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let rules = can.iter().any(|a| a.as_str() == Some("rule_disputes"));
    let approves: BTreeSet<String> = can
        .iter()
        .filter_map(|a| a.get("approve_phases"))
        .flat_map(|ids| str_list(Some(ids)))
        .collect();
    let default_questions = plan
        .get("defaults")
        .and_then(|x| x.get("questions"))
        .and_then(Value::as_str)
        .unwrap_or("allowed");
    let default_requests = plan
        .get("defaults")
        .and_then(|x| x.get("max_interface_requests"))
        .and_then(Value::as_u64);
    let mut phases = Vec::new();
    let mut skipped = Vec::new();
    for phase in all_phases {
        let id = phase
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if skips.contains(&id) {
            skipped.push(id);
            continue;
        }
        let kind = phase
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let agent_name = phase
            .get("agent")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let agent = resolve_agent(
            plan,
            agent_name,
            d,
            &str_list(phase.get("tools")),
            &str_list(phase.get("skills")),
        );
        let is_present = |p: &str| p != id && present.contains(p);
        let check = phase.get("check").map(|c| {
            let no_accord = effective(&steps_of(c.get("on_no_accord")), &is_present, rules);
            ResolvedCheck {
                agent: resolve_agent(
                    plan,
                    c.get("agent").and_then(Value::as_str).unwrap_or_default(),
                    d,
                    &str_list(c.get("tools")),
                    &[],
                ),
                independent_provider: c
                    .get("independent_provider")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                max_rounds: c
                    .get("max_rounds")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(3),
                on_no_accord: label(&no_accord.steps),
                no_accord,
            }
        });
        let inputs = phase
            .get("inputs")
            .or_else(|| phase.get("handoff"))
            .map(|h| {
                let mut out: Vec<String> = Vec::new();
                for item in str_list(Some(h)) {
                    let owner = item.split('.').next().unwrap_or_default().to_owned();
                    let named_phase = all_phases
                        .iter()
                        .any(|p| p.get("id").and_then(Value::as_str) == Some(owner.as_str()));
                    if named_phase && !HANDOFF.contains(&item.as_str()) && !present.contains(&owner)
                    {
                        continue;
                    }
                    if item.contains('.') && out.contains(&owner) {
                        continue;
                    }
                    if !out.contains(&item) {
                        out.push(item);
                    }
                }
                out
            });
        let handoff = match &inputs {
            Some(h) => h.clone(),
            None => vec!["(default for the kind)".to_owned()],
        };
        let produces = plan
            .get("kinds")
            .and_then(|k| k.get(&kind))
            .and_then(|k| k.get("produces"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let (builtin_scope, builtin) = crate::fields::builtin_fields(&kind, produces.as_deref());
        let declared = phase
            .get("outputs")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let scope = if kind == "implement" || produces.as_deref() == Some("changes") {
            "task"
        } else {
            "phase"
        };
        let talk_to: Vec<TalkTo> = phase
            .get("talk_to")
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .filter_map(|e| {
                        let p = e.get("phase").and_then(Value::as_str).map(str::to_owned);
                        if p.as_deref().is_some_and(|p| !present.contains(p)) {
                            return None;
                        }
                        Some(TalkTo {
                            human: p.is_none(),
                            phase: p,
                            when: e
                                .get("when")
                                .and_then(Value::as_str)
                                .unwrap_or("anytime")
                                .to_owned(),
                            max: e
                                .get("max")
                                .and_then(Value::as_u64)
                                .and_then(|n| u32::try_from(n).ok()),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let questions = match talk_to.iter().find(|t| t.human) {
            Some(t) if t.when == "anytime" => "allowed",
            Some(_) => "forbidden",
            None => phase
                .get("questions")
                .and_then(Value::as_str)
                .unwrap_or(default_questions),
        }
        .to_owned();
        let human = phase.get("human");
        let approve = match human.and_then(|h| h.get("approve")) {
            Some(Value::Bool(true)) => "always",
            Some(Value::String(s)) if s == "always" || s == "when" => s.as_str(),
            _ => "never",
        }
        .to_owned();
        let corrections = (kind == "verify").then(|| Corrections {
            max_rounds: phase
                .get("max_correction_rounds")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(3),
            no_accord: effective(&steps_of(phase.get("on_no_accord")), &is_present, rules),
        });
        phases.push(ResolvedPhase {
            human_approve: approve == "always",
            human: HumanRule {
                when: human
                    .and_then(|h| h.get("when"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                manager_approves: approve != "never" && approves.contains(&id),
                approve,
            },
            id,
            produces,
            kind,
            agent,
            check,
            handoff,
            inputs,
            outputs: PhaseOutputs {
                scope: scope.to_owned(),
                declared,
                builtin_scope,
                builtin,
            },
            talk_to,
            questions,
            corrections,
            max_interface_requests: phase
                .get("max_interface_requests")
                .and_then(Value::as_u64)
                .or(default_requests)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(3),
        });
    }
    let manager = if enabled {
        let named = mgr.and_then(|m| m.get("agent")).and_then(Value::as_str);
        ResolvedManager {
            enabled: true,
            agent: Some(match named {
                Some(a) => resolve_agent(plan, a, d, &[], &[]),
                None => ResolvedAgent {
                    name: "manager".to_owned(),
                    selection: "fixed".to_owned(),
                    profiles: vec!["claude".to_owned()],
                    tools: Vec::new(),
                    skills: Vec::new(),
                },
            }),
            default_agent: named.is_none(),
            can,
            max_turns: mgr
                .and_then(|m| m.get("max_turns"))
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(200),
        }
    } else {
        ResolvedManager {
            enabled: false,
            agent: None,
            default_agent: false,
            can: Vec::new(),
            max_turns: 0,
        }
    };
    ResolvedPlan {
        difficulty: d,
        acceptance: plan
            .get("acceptance")
            .and_then(Value::as_str)
            .unwrap_or("evidence")
            .to_owned(),
        phases,
        skipped,
        manager,
    }
}

// ---------------------------------------------------------------- locator

enum Seg {
    Key(String),
    Index(usize),
}

fn segments(path: &str) -> Vec<Seg> {
    let mut out = Vec::new();
    for part in path.split('.').filter(|p| !p.is_empty()) {
        let mut rest = part;
        if let Some(i) = rest.find('[') {
            if i > 0 {
                out.push(Seg::Key(rest[..i].to_owned()));
            }
            rest = &rest[i..];
            while let Some(stripped) = rest.strip_prefix('[') {
                let Some(end) = stripped.find(']') else { break };
                if let Ok(n) = stripped[..end].parse() {
                    out.push(Seg::Index(n));
                }
                rest = &stripped[end + 1..];
            }
        } else {
            out.push(Seg::Key(rest.to_owned()));
        }
    }
    out
}

/// A line split into leading `- ` markers and content.
struct Line<'a> {
    dash_cols: Vec<usize>,
    col: usize,
    text: &'a str,
}

fn split_line(raw: &str) -> Option<Line<'_>> {
    let mut col = raw.len() - raw.trim_start_matches(' ').len();
    let mut rest = &raw[col..];
    let mut dash_cols = Vec::new();
    while rest == "-" || rest.starts_with("- ") {
        dash_cols.push(col);
        let after = rest[1..].trim_start_matches(' ');
        col += rest.len() - after.len();
        rest = after;
    }
    if (rest.is_empty() && dash_cols.is_empty()) || rest.starts_with('#') {
        return None;
    }
    Some(Line {
        dash_cols,
        col,
        text: rest,
    })
}

fn first_col(l: &Line<'_>) -> usize {
    l.dash_cols.first().copied().unwrap_or(l.col)
}

fn key_of(text: &str) -> Option<&str> {
    let (k, _) = text.split_once(':')?;
    Some(k.trim().trim_matches('"').trim_matches('\''))
}

/// Best-effort 1-based (line, column) of a problem path in block-style YAML;
/// falls back to the nearest ancestor that can be found.
pub fn locate(yaml: &str, path: &str) -> Option<(u32, u32)> {
    let lines: Vec<Option<Line<'_>>> = yaml.lines().map(split_line).collect();
    let segs = segments(path);
    if segs.is_empty() {
        return None;
    }
    let (mut lo, mut hi) = (0usize, lines.len());
    let mut found: Option<(usize, usize)> = None;
    // Column of content that belongs to the current node; children are
    // the lines in lo..hi at the smallest column greater than this.
    let mut owner_col: Option<usize> = None;
    let end_of = |from: usize, col: usize| -> usize {
        (from + 1..lines.len())
            .find(|&j| lines[j].as_ref().is_some_and(|l| first_col(l) <= col))
            .unwrap_or(lines.len())
    };
    for seg in segs {
        match seg {
            Seg::Key(key) => {
                // Candidate entries: a line whose content (after dashes) is at
                // the child column of this range.
                let child_col = (lo..hi)
                    .filter_map(|j| lines[j].as_ref())
                    .filter(|l| owner_col.is_none_or(|c| l.col > c || !l.dash_cols.is_empty()))
                    .map(|l| l.col)
                    .min();
                let Some(child_col) = child_col else { break };
                let hit = (lo..hi).find(|&j| {
                    lines[j]
                        .as_ref()
                        .is_some_and(|l| l.col == child_col && key_of(l.text) == Some(&key))
                });
                let Some(j) = hit else { break };
                found = Some((j, child_col));
                lo = j + 1;
                hi = end_of(j, child_col).min(hi.max(lo));
                owner_col = Some(child_col);
            }
            Seg::Index(n) => {
                let dash_col = (lo..hi)
                    .filter_map(|j| lines[j].as_ref())
                    .filter_map(|l| l.dash_cols.first().copied())
                    .min();
                let Some(dash_col) = dash_col else { break };
                let items: Vec<usize> = (lo..hi)
                    .filter(|&j| {
                        lines[j]
                            .as_ref()
                            .is_some_and(|l| l.dash_cols.first() == Some(&dash_col))
                    })
                    .collect();
                let Some(&j) = items.get(n) else { break };
                found = Some((j, dash_col));
                hi = end_of(j, dash_col).min(hi);
                lo = j;
                owner_col = Some(dash_col);
            }
        }
    }
    found
        .and_then(|(line, col)| Some((u32::try_from(line + 1).ok()?, u32::try_from(col + 1).ok()?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = "version: 1\nname: x\nagents:\n  a:\n    profile: p\nphases:\n  - id: one\n    kind: implement\n    agent: a\n  - id: two\n    kind: verify\n    agent: a\n    check:\n      agent: a\n      max_rounds: 0\n";

    #[test]
    fn locates_paths() {
        assert_eq!(locate(PLAN, "name"), Some((2, 1)));
        assert_eq!(locate(PLAN, "agents.a.profile"), Some((5, 5)));
        assert_eq!(locate(PLAN, "phases[0]"), Some((7, 3)));
        assert_eq!(locate(PLAN, "phases[0].id"), Some((7, 5)));
        assert_eq!(locate(PLAN, "phases[1].kind"), Some((11, 5)));
        assert_eq!(locate(PLAN, "phases[1].check.max_rounds"), Some((15, 7)));
        assert_eq!(locate(PLAN, "phases[1].nope"), Some((10, 3)));
    }

    fn ctx() -> Context {
        Context {
            profiles: ["p".to_owned()].into(),
            ..Context::default()
        }
    }

    #[test]
    fn plan_rules() {
        let v = validate_plan(PLAN, &ctx());
        let paths: Vec<_> = v.problems.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(paths, ["phases[1].check.max_rounds"]);
        assert_eq!(v.problems[0].line, Some(15));
        let bad = PLAN.replace("kind: implement", "kind: research");
        let v = validate_plan(&bad, &ctx());
        assert!(
            v.problems
                .iter()
                .any(|p| p.message.contains("needs an `implement`"))
        );
    }

    #[test]
    fn agent_order_follows_the_yaml() {
        let y = "version: 1\nagents:\n  zed: {profile: p}\n  alpha:\n    profile: p\n  mid: {}\nphases: []\n";
        assert_eq!(
            agent_order(y),
            Some(vec!["zed".to_owned(), "alpha".to_owned(), "mid".to_owned()])
        );
        assert_eq!(agent_order("version: 1\n"), None);
        assert_eq!(agent_order("a: [1,\n"), None);
    }

    #[test]
    fn syntax_error_has_position() {
        let v = validate_plan("a: [1,\n", &ctx());
        assert!(v.parsed.is_none());
        assert!(v.problems[0].line.is_some());
    }

    const KINDS_PLAN: &str = "version: 1\nname: x\nacceptance: user\nkinds:\n  threats:\n    produces: document\n    instructions: list threats\n  docs:\n    produces: changes\n    instructions: write docs\nagents:\n  a:\n    profile: p\nphases:\n  - id: t\n    kind: threats\n    agent: a\n  - id: implement\n    kind: implement\n    agent: a\n    handoff: [task, t]\n  - id: d\n    kind: docs\n    agent: a\n  - id: verify\n    kind: verify\n    agent: a\n";

    fn paths(yaml: &str) -> Vec<String> {
        validate_plan(yaml, &ctx())
            .problems
            .into_iter()
            .map(|p| p.path)
            .collect()
    }

    #[test]
    fn custom_kinds() {
        assert!(paths(KINDS_PLAN).is_empty(), "{:?}", paths(KINDS_PLAN));
        // Undefined kind; built-in name; missing produces and instructions.
        // (Any earlier phase may be an input, whatever its kind.)
        let p = paths(&KINDS_PLAN.replace("kind: threats", "kind: threat"));
        assert_eq!(p, ["phases[0].kind"]);
        let p = paths(
            &KINDS_PLAN
                .replace("  docs:\n", "  verify:\n")
                .replace("kind: docs", "kind: verify"),
        );
        assert!(p.contains(&"kinds.verify".to_owned()), "{p:?}");
        let p = paths(&KINDS_PLAN.replace("    instructions: write docs\n", ""));
        assert_eq!(p, ["kinds.docs.instructions"]);
        let p = paths(&KINDS_PLAN.replace("    produces: changes\n", ""));
        assert_eq!(p, ["kinds.docs.produces"]);
        // A commit must come before verify.
        let late = KINDS_PLAN.replace(
            "  - id: d\n    kind: docs\n    agent: a\n  - id: verify\n    kind: verify\n    agent: a\n",
            "  - id: verify\n    kind: verify\n    agent: a\n  - id: d\n    kind: docs\n    agent: a\n",
        );
        assert_eq!(paths(&late), ["phases[3].kind"]);
        // Handoff: earlier documents only.
        let p = paths(&KINDS_PLAN.replace("handoff: [task, t]", "handoff: [task, d]"));
        assert_eq!(p, ["phases[1].handoff[1]"]);
        let v = validate_plan(
            &KINDS_PLAN.replace("handoff: [task, t]", "handoff: [task, d]"),
            &ctx(),
        );
        assert!(
            v.problems[0].message.contains("comes later"),
            "{:?}",
            v.problems
        );
        // A changes kind alone builds what verify checks.
        let alone = KINDS_PLAN.replace(
            "  - id: implement\n    kind: implement\n    agent: a\n    handoff: [task, t]\n",
            "",
        );
        assert!(paths(&alone).is_empty(), "{:?}", paths(&alone));
        // Custom kinds may repeat; the preview says what each produces.
        let plan = parse(KINDS_PLAN).unwrap();
        let r = resolve(&plan, Difficulty::Medium, &[]);
        let produces: Vec<_> = r.phases.iter().map(|p| p.produces.as_deref()).collect();
        assert_eq!(produces, [Some("document"), None, Some("changes"), None]);
    }

    const FLOW: &str = "version: 1\nname: x\nacceptance: user\nagents:\n  a:\n    profile: p\n  b:\n    profile: p\nphases:\n  - id: design\n    kind: design\n    agent: a\n    outputs:\n      risk: {type: enum, values: [low, high]}\n      breaking: {type: bool}\n  - id: implement\n    kind: implement\n    agent: b\n    inputs: [objective, design.risk, design.baseline]\n    talk_to:\n      - {phase: design, when: anytime, max: 3}\n      - {human: true, when: no_accord}\n    check:\n      agent: a\n      on_no_accord: [{consult: design}, {consult: manager}, ask_human]\n    human:\n      approve: when\n      when:\n        - difficulty: [large]\n        - output: {migration: true}\n        - rounds_over: 2\n        - consulted: true\n    outputs:\n      migration: {type: bool}\n    max_interface_requests: 0\nmanager:\n  can: [digest, rule_disputes, {approve_phases: [implement]}]\n  max_turns: 50\n";

    #[test]
    fn typed_data_talk_human_manager() {
        assert!(paths(FLOW).is_empty(), "{:?}", paths(FLOW));
        // A field a phase does not publish; a later phase; both spellings.
        assert_eq!(
            paths(&FLOW.replace("design.risk,", "design.nope,")),
            ["phases[1].inputs[1]"]
        );
        assert_eq!(
            paths(&FLOW.replace(
                "    inputs: [objective, design.risk, design.baseline]\n",
                "    inputs: [objective]\n    handoff: [objective]\n"
            )),
            ["phases[1].inputs"]
        );
        // Declarations.
        assert_eq!(
            paths(&FLOW.replace("{type: enum, values: [low, high]}", "{type: enum}")),
            ["phases[0].outputs.risk.values"]
        );
        assert_eq!(
            paths(&FLOW.replace("breaking: {type: bool}", "baseline: {type: bool}")),
            ["phases[0].outputs.baseline"]
        );
        // talk_to: itself, twice.
        assert_eq!(
            paths(&FLOW.replace(
                "{phase: design, when: anytime, max: 3}",
                "{phase: implement}"
            )),
            ["phases[1].talk_to[0].phase"]
        );
        // Chains: nothing after a terminal step; consult manager needs
        // rule_disputes.
        assert_eq!(
            paths(&FLOW.replace("{consult: manager}, ask_human]", "ask_human, fail]")),
            ["phases[1].check.on_no_accord[2]"]
        );
        assert_eq!(
            paths(&FLOW.replace("[digest, rule_disputes,", "[digest,")),
            ["phases[1].check.on_no_accord[1].consult"]
        );
        // human.when: undeclared output, wrong value type, conditions
        // without `when`.
        assert_eq!(
            paths(&FLOW.replace("output: {migration: true}", "output: {risk: high}")),
            ["phases[1].human.when[1].output.risk"]
        );
        assert_eq!(
            paths(&FLOW.replace("output: {migration: true}", "output: {migration: maybe}")),
            ["phases[1].human.when[1].output.migration"]
        );
        assert_eq!(
            paths(&FLOW.replace("approve: when", "approve: always")),
            ["phases[1].human.when"]
        );
        // Manager: hard limits, unknown phase, disabled with settings.
        assert_eq!(
            paths(&FLOW.replace("[digest,", "[record_evidence,")),
            ["manager.can[0]"]
        );
        assert_eq!(
            paths(&FLOW.replace("approve_phases: [implement]", "approve_phases: [ship]")),
            ["manager.can[2].approve_phases[0]"]
        );
        assert_eq!(
            paths(&FLOW.replace("manager:\n", "manager:\n  enabled: false\n")),
            [
                "phases[1].check.on_no_accord[1].consult",
                "manager.can",
                "manager.max_turns"
            ]
        );
        // The preview: effective chain after a skip, inputs normalised.
        let plan = parse(FLOW).unwrap();
        let r = resolve(&plan, Difficulty::Large, &["design".to_owned()]);
        let imp = &r.phases[0];
        let check = imp.check.as_ref().unwrap();
        assert_eq!(check.on_no_accord, "consult manager, ask_human");
        assert_eq!(check.no_accord.passed_over[0].label(), "consult design");
        assert_eq!(imp.inputs.as_deref(), Some(&["objective".to_owned()][..]));
        assert_eq!(imp.talk_to.len(), 1);
        assert_eq!(imp.questions, "forbidden");
        assert_eq!(imp.human.approve, "when");
        assert!(imp.human.manager_approves);
        assert_eq!(imp.max_interface_requests, 0);
        assert_eq!(imp.outputs.scope, "task");
        assert!(imp.outputs.builtin.contains_key("head"));
        assert!(r.manager.enabled && r.manager.default_agent);
        assert_eq!(r.manager.max_turns, 50);
    }
}
