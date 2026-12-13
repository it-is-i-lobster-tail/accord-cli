//! A small stand-in validator for [`MemoryBackend`](crate::MemoryBackend):
//! YAML → JSON plus the rules of docs/PLANS.md that matter for editing.
//! The real backend uses Accord's own plan validation instead.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::types::{
    Difficulty, Problem, ResolvedAgent, ResolvedCheck, ResolvedPhase, ResolvedPlan, Validation,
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
            self.known(d, "defaults", &["questions", "on_attempts_exhausted"]);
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
        // Earlier phases: id → what a custom phase produces ("" for built-ins).
        let mut earlier: BTreeMap<String, &str> = BTreeMap::new();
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
                    "check",
                    "human",
                    "tools",
                    "tools_deny",
                    "skills",
                    "max_correction_rounds",
                    "on_no_accord",
                ],
            );
            if let Some(id) = self.required_string(pm, &p, "id")
                && !ids.insert(id.to_owned())
            {
                self.err(join(&p, "id"), format!("phase id `{id}` is used twice"));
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
            self.handoff(pm, &p, &earlier, &later_ids);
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
                    self.enumeration(cm, &cp, "on_no_accord", &["ask_human", "fail", "accept"]);
                    self.strings(cm, &cp, "tools");
                    self.strings(cm, &cp, "tools_deny");
                    self.handoff(cm, &cp, &earlier, &later_ids);
                }
            }
            if let Some(hv) = pm.get("human") {
                let hp = join(&p, "human");
                if let Some(hm) = self.map(hv, &hp) {
                    self.known(hm, &hp, &["approve"]);
                    self.boolean(hm, &hp, "approve");
                }
            }
            self.rounds(pm, &p, "max_correction_rounds");
            self.enumeration(pm, &p, "on_no_accord", &["ask_human", "fail", "accept"]);
            if let Some(id) = pm.get("id").and_then(Value::as_str) {
                let produces = pm
                    .get("kind")
                    .and_then(Value::as_str)
                    .and_then(|k| custom.get(k).copied())
                    .unwrap_or("");
                earlier.insert(id.to_owned(), produces);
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
    }

    /// `handoff` items: built-in items or earlier phases of a custom
    /// `document` kind (`earlier`: id → what it produces, "" for built-ins).
    fn handoff(
        &mut self,
        m: &Map<String, Value>,
        path: &str,
        earlier: &BTreeMap<String, &str>,
        later: &BTreeSet<String>,
    ) {
        let items = self.strings(m, path, "handoff");
        for (j, h) in items.iter().enumerate() {
            if HANDOFF.contains(&h.as_str()) {
                continue;
            }
            let msg = match earlier.get(h) {
                Some(&"document") => continue,
                Some(_) => format!("phase `{h}` does not produce a document"),
                None if later.contains(h) => {
                    format!("phase `{h}` comes later; only earlier phases can be handed off")
                }
                None => format!("unknown handoff item `{h}`"),
            };
            self.err(format!("{path}.handoff[{j}]"), msg);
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

/// Resolve a (valid) plan at one difficulty. `agent_levels: false` would
/// use each map's `default`; the preview always follows difficulty.
pub fn resolve(plan: &Value, d: Difficulty, skips: &[String]) -> ResolvedPlan {
    let mut phases = Vec::new();
    let mut skipped = Vec::new();
    for phase in plan
        .get("phases")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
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
        let check = phase.get("check").map(|c| ResolvedCheck {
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
            on_no_accord: c
                .get("on_no_accord")
                .and_then(Value::as_str)
                .unwrap_or("ask_human")
                .to_owned(),
        });
        let handoff = match phase.get("handoff") {
            Some(h) => str_list(Some(h)),
            None => vec!["(default for the kind)".to_owned()],
        };
        let produces = plan
            .get("kinds")
            .and_then(|k| k.get(&kind))
            .and_then(|k| k.get("produces"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        phases.push(ResolvedPhase {
            id,
            produces,
            kind,
            agent,
            check,
            human_approve: phase
                .get("human")
                .and_then(|h| h.get("approve"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            handoff,
        });
    }
    ResolvedPlan {
        difficulty: d,
        acceptance: plan
            .get("acceptance")
            .and_then(Value::as_str)
            .unwrap_or("evidence")
            .to_owned(),
        phases,
        skipped,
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
        // (The handoff then names a phase that produces no document.)
        let p = paths(&KINDS_PLAN.replace("kind: threats", "kind: threat"));
        assert_eq!(p, ["phases[0].kind", "phases[1].handoff[1]"]);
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
}
