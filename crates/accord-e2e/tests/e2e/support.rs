//! Shared helpers of the plan, selector and project tests: writing the
//! configuration repository through the real surface (the `accord plan`,
//! `accord selector` and `accord project` commands and the MCP tools), starting
//! objectives with plan options, and reading back what ran.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use accord_core::config::ModelProfile;
use accord_e2e::scenario::{Gate, Scenario, TraceLine};
use serde_json::{Value, json};

use crate::harness::*;
use crate::kv::*;

static SEQ: AtomicU64 = AtomicU64::new(0);

/// A scenario for plans with and without a breakdown phase: the named tasks
/// of `kv_scenario` keep their entries, the service's single task (`work`)
/// implements the whole toolkit and corrective tasks (`fix-...`, which start
/// from the integrated candidate and so must change something) add a note.
pub fn plan_scenario() -> Scenario {
    let mut sc = kv_scenario();
    sc.implement.insert(
        "work".into(),
        vec![round(
            &[
                ("src/writer.sh", WRITER_SH),
                ("tests/test_writer.sh", WRITER_TEST),
                ("src/reader.sh", READER_EQ),
                ("tests/test_reader.sh", READER_EQ_TEST),
            ],
            "Added the writer and the reader",
        )],
    );
    sc.implement.insert(
        "fix-*".into(),
        vec![round(
            &[("src/NOTES.txt", "handled\n")],
            "Handled the user's remark",
        )],
    );
    sc
}

pub fn gate(job: &str, name: &str) -> Gate {
    Gate {
        job: job.into(),
        key_prefix: String::new(),
        skip: 0,
        name: name.into(),
    }
}

/// Adds profiles on top of the default `claude` and `codex` ones: every
/// `(name, provider, model, effort)` becomes an entry of `config.json`.
pub fn with_profiles(
    profiles: &'static [(&'static str, &'static str, &'static str, &'static str)],
) -> impl FnOnce(&mut accord_core::config::Config) {
    move |cfg| {
        for (name, provider, model, effort) in profiles {
            cfg.profiles.insert(
                (*name).into(),
                ModelProfile {
                    provider: (*provider).into(),
                    model: (*model).into(),
                    effort: (*effort).into(),
                    ..ModelProfile::default()
                },
            );
        }
    }
}

/// The overview's phase ids of the resolved plan.
pub fn phase_ids(ov: &Value) -> Vec<String> {
    ov["plan"]["phases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

impl Env {
    /// `<data>/config`, the configuration repository.
    pub fn config_dir(&self) -> std::path::PathBuf {
        self.home.join("config")
    }

    fn scratch(&self, stem: &str, text: &str) -> String {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = self.root.join("yaml");
        must(std::fs::create_dir_all(&dir), "mkdir yaml");
        let p = dir.join(format!("{n}-{stem}"));
        must(std::fs::write(&p, text), "write yaml");
        p.display().to_string()
    }

    // -------------------------------------------------------------- configuration

    /// `accord plan save` (must succeed); returns the commit it made.
    pub fn plan_save(&self, name: &str, yaml: &str) -> Value {
        let f = self.scratch(&format!("{name}.yaml"), yaml);
        self.json(&["plan", "save", &f, "-m", &format!("e2e: save {name}")])
    }

    /// `accord plan save` without insisting on success.
    pub fn plan_save_raw(&self, name: &str, yaml: &str) -> Cli {
        let f = self.scratch(&format!("{name}.yaml"), yaml);
        self.cli(&["plan", "save", &f])
    }

    pub fn selector_save(&self, yaml: &str) -> Value {
        let f = self.scratch("selector.yaml", yaml);
        self.json(&["selector", "save", &f, "-m", "e2e: selector"])
    }

    /// `accord project set`: `plan` and a selector override (YAML) are
    /// optional.
    pub fn project_set(
        &self,
        name: &str,
        repo: &Path,
        plan: Option<&str>,
        selector_yaml: Option<&str>,
    ) -> Value {
        let repo = repo.display().to_string();
        let mut args = vec!["project", "set", name, "--repo", &repo];
        if let Some(p) = plan {
            args.extend(["--plan", p]);
        }
        let f = selector_yaml.map(|y| self.scratch(&format!("{name}-selector.yaml"), y));
        if let Some(f) = &f {
            args.extend(["--selector", f]);
        }
        self.json(&args)
    }

    /// A user-identity MCP call (what an app does): the CLI has no verb for
    /// some tools (saving a skill, answering with a plan and difficulty).
    pub fn user_call(&self, tool: &str, args: Value) -> Result<Value, (String, String)> {
        let tok = must(
            std::fs::read_to_string(self.home.join("user.token")),
            "read user.token",
        );
        mcp_call(&self.url(), Some(tok.trim()), tool, args)
    }

    pub fn skill_save(&self, name: &str, content: &str) {
        must(
            self.user_call(
                "accord_save_skill",
                json!({"name": name, "content": content, "via": "app"}),
            )
            .map_err(|(c, m)| format!("{c}: {m}")),
            "accord_save_skill",
        );
    }

    /// The plans as `accord plan list` prints them.
    pub fn plan_list(&self) -> Vec<Value> {
        self.json(&["plan", "list"])
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// Replaces a file of the configuration repository behind Accord's back
    /// (a hand edit).
    pub fn hand_edit(&self, rel: &str, text: &str) {
        let p = self.config_dir().join(rel);
        if let Some(d) = p.parent() {
            must(std::fs::create_dir_all(d), "mkdir config dir");
        }
        must(std::fs::write(p, text), "hand edit");
    }

    // -------------------------------------------------------------- objectives

    /// `accord objective start` with the kv criteria and plan options; the
    /// repo is the env's unless `repo` is given.
    pub fn start_raw(
        &self,
        title: &str,
        plan: Option<&str>,
        difficulty: Option<&str>,
        skip: &[&str],
    ) -> Cli {
        self.start_raw_in(&self.repo, title, plan, difficulty, skip)
    }

    /// [`Env::start_raw`] on another repository.
    pub fn start_raw_in(
        &self,
        repo: &Path,
        title: &str,
        plan: Option<&str>,
        difficulty: Option<&str>,
        skip: &[&str],
    ) -> Cli {
        let repo = repo.display().to_string();
        let crits = kv_criteria();
        let mut args = vec![
            "objective",
            "start",
            "--title",
            title,
            "--description",
            "Build a tiny key=value toolkit in shell.",
            "--repo",
            &repo,
        ];
        for c in &crits {
            args.extend(["--criterion", c]);
        }
        if let Some(p) = plan {
            args.extend(["--plan", p]);
        }
        if let Some(d) = difficulty {
            args.extend(["--difficulty", d]);
        }
        for s in skip {
            args.extend(["--skip", s]);
        }
        self.cli(&args)
    }

    /// Starts an objective (must succeed) and makes it the env's.
    pub fn start_plan(
        &mut self,
        title: &str,
        plan: Option<&str>,
        difficulty: Option<&str>,
        skip: &[&str],
    ) -> String {
        let repo = self.repo.clone();
        self.start_plan_in(&repo, title, plan, difficulty, skip)
    }

    /// [`Env::start_plan`] on another repository.
    pub fn start_plan_in(
        &mut self,
        repo: &Path,
        title: &str,
        plan: Option<&str>,
        difficulty: Option<&str>,
        skip: &[&str],
    ) -> String {
        let r = self.start_raw_in(repo, title, plan, difficulty, skip);
        assert!(
            r.ok,
            "objective start failed\nstdout: {}\nstderr: {}\n{}",
            r.out,
            r.err,
            self.diagnostics()
        );
        let v: Value = must(serde_json::from_str(&r.out), "start output");
        let id = v.s("objective_id").to_owned();
        assert!(id.starts_with("obj_"), "no objective_id in {v}");
        self.obj = id.clone();
        id
    }

    // -------------------------------------------------------------- reading back

    /// Job kinds in the order their first attempt started.
    pub fn kind_order(&self) -> Vec<String> {
        let act = self.activity();
        let kind_of: BTreeMap<&str, &str> = act
            .jobs
            .iter()
            .map(|j| (j.id.as_str(), j.kind.as_str()))
            .collect();
        let mut ats: Vec<_> = act.attempts.iter().collect();
        ats.sort_by_key(|a| (a.started_at, a.n));
        let mut out: Vec<String> = Vec::new();
        for a in ats {
            let k = kind_of.get(a.job_id.as_str()).copied().unwrap_or("?");
            if !out.iter().any(|x| x == k) {
                out.push(k.to_owned());
            }
        }
        out
    }

    /// How many jobs of each kind exist (cancelled ones included).
    pub fn job_counts(&self) -> BTreeMap<String, usize> {
        let mut m = BTreeMap::new();
        for j in self.activity().jobs {
            *m.entry(j.kind.as_str().to_owned()).or_default() += 1;
        }
        m
    }

    /// The agent and profile of the (latest) assignment of `persona`.
    pub fn assignment_of(&self, persona: &str) -> Option<(String, String, String)> {
        self.activity()
            .assignments
            .into_iter()
            .filter(|a| a.persona.as_str() == persona)
            .max_by_key(|a| a.created_at)
            .map(|a| (a.agent, a.profile, a.provider))
    }

    pub fn decisions(&self) -> Vec<Value> {
        self.overview().a("plan_decisions").clone()
    }

    /// Trace lines of completed runs of `job`, oldest first.
    pub fn runs(&self, job: &str) -> Vec<TraceLine> {
        self.trace_for(job)
    }

    /// Waits for an open question of `escalation`.
    pub fn wait_escalation(&self, escalation: &str) -> Value {
        self.wait_question(LONG_WAIT, |q| q.s("escalation") == escalation)
    }

    /// Waits for the objective to wait for the user (no pending jobs) and
    /// the trace to catch up.
    pub fn wait_waiting(&self) {
        self.wait_state("waiting_input", Duration::from_secs(60));
    }

    /// The keys of a question's options.
    pub fn option_keys(q: &Value) -> Vec<String> {
        q.a("options")
            .iter()
            .map(|o| o.s("key").to_owned())
            .collect()
    }

    /// The set of providers of the trace lines of `job` that ran.
    pub fn providers_of(&self, job: &str) -> Vec<String> {
        self.runs(job).into_iter().map(|t| t.provider).collect()
    }
}
