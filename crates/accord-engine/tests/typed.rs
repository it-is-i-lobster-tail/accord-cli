//! Typed data (docs/PLANS.md "Typed inputs and outputs", "When a human is
//! needed", "Interface requests"): declared outputs validated on submit,
//! built-in published fields filled by the service, inputs resolved per
//! phase, `human.when`, and interface requests with their four answers and
//! supply jobs.

mod common;

use accord_core::ops::{FieldSupply, InterfaceRequest, OutputSubmit, TaskSubmit};
use accord_core::record::{Answer, Escalation, ObjectiveState, QuestionState};
use accord_core::{Code, Error, Job, JobKind, Op, Persona};
use common::*;
use serde_json::{Value, json};

// ---------------------------------------------------------------- plans

const AGENTS: &str = "agents:
  architect: {profile: claude}
  challenger: {profile: [claude, codex]}
  implementer: {profile: [claude, codex]}
  reviewer: {profile: [claude, codex]}
  tester: {profile: [claude, codex]}
  security: {profile: claude}
  writer: {profile: claude}
  checker: {profile: [claude, codex]}
";

const KINDS: &str = "kinds:
  threat-model:
    description: Threat model for the change.
    produces: document
    instructions: List assets, entry points and trust boundaries.
  notes:
    produces: document
    instructions: Write release notes.
";

fn plan(name: &str, phases: &str) -> String {
    format!(
        "version: 1\nname: {name}\ndescription: typed data test\nacceptance: evidence\n{AGENTS}{KINDS}phases:\n{phases}"
    )
}

const THREATS: &str = "  - id: threats
    kind: threat-model
    agent: security
    outputs:
      risk_level: {type: enum, values: [low, medium, high]}
      breaking: {type: bool}
      tracker: {type: url, required: false}
";

const IMPLEMENT: &str = "  - id: implement
    kind: implement
    agent: implementer
    check: {agent: reviewer}
    outputs:
      migration_needed: {type: bool}
";

const VERIFY: &str = "  - id: verify
    kind: verify
    agent: tester
";

const NOTES: &str = "  - id: notes
    kind: notes
    agent: writer
";

fn typed_plan(h: &mut Harness, name: &str, phases: &str) {
    h.add_plan(name, &plan(name, phases));
}

// ---------------------------------------------------------------- helpers

fn phase_of(j: &Job) -> String {
    job_input(j)["phase"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn output(phase: &str, data: Option<Value>) -> accord_core::Change {
    ch(
        Op::OutputSubmit,
        &OutputSubmit {
            phase: String::new(),
            title: format!("{phase} document"),
            summary: "s".into(),
            body: "b".into(),
            data,
        },
    )
}

/// The author of a document phase submits `data` (per phase id).
fn author_data(data: impl Fn(&str) -> Value + 'static) -> Behavior {
    Box::new(move |_h: &mut Harness, j: &Job| {
        let phase = phase_of(j);
        vec![output(&phase, Some(data(&phase)))]
    })
}

/// The implementer submits `data` with its task.
fn implement_data(data: Value) -> Behavior {
    Box::new(move |h: &mut Harness, j: &Job| {
        h.commits += 1;
        vec![ch_id(
            Op::TaskSubmit,
            &j.subject_id,
            &TaskSubmit {
                data: Some(data.clone()),
                candidate_commit: format!("c{:04}", h.commits),
                summary: "done".into(),
                base_commit: "base0".into(),
                branch: format!("accord/{}", j.subject_id),
            },
        )]
    })
}

fn validation_problems(e: &Error) -> Vec<String> {
    let d = e.details.clone().unwrap_or_default();
    assert_eq!(d["kind"], "validation", "{e:?}");
    d["problems"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|p| p["path"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Claims `j` and reports `changes` as its agent; the attempt stays open.
fn report_in(
    h: &mut Harness,
    j: &Job,
    changes: Vec<accord_core::Change>,
) -> (Claimed, Result<accord_core::Receipt, Error>) {
    let c = h.claim(&j.id);
    let r = h.report_as(&c.who, changes);
    (c, r)
}

fn request(kind: &str, from: &str, name: &str, field: Value) -> accord_core::Change {
    ch(
        Op::InterfaceRequest,
        &InterfaceRequest {
            kind: kind.into(),
            from_phase: from.into(),
            name: name.into(),
            field: if field.is_null() { None } else { Some(field) },
            why: "I need it to pick the endpoint".into(),
            without_it: "guess the default".into(),
            ..Default::default()
        },
    )
}

fn interface_questions(h: &Harness) -> Vec<accord_board::Question> {
    h.board()
        .questions()
        .iter()
        .filter(|q| q.data.escalation == Some(Escalation::InterfaceRequest))
        .cloned()
        .collect()
}

fn answer_key(key: &str) -> Answer {
    Answer {
        option_key: key.into(),
        ..Default::default()
    }
}

fn kinds_of(h: &Harness) -> Vec<JobKind> {
    h.jobs_in(None).iter().map(|j| j.kind).collect()
}

fn good_threats(_: &str) -> Value {
    json!({"risk_level": "low", "breaking": false})
}

// ---------------------------------------------------------------- outputs

#[test]
fn invalid_data_is_refused_with_every_problem_then_accepted() {
    let mut h = Harness::new("typed_invalid_data");
    typed_plan(&mut h, "typed", &format!("{THREATS}{IMPLEMENT}{VERIFY}"));
    h.create_with(vec![], Some("typed"), None, None)
        .expect("create");
    let j = h.run_until(JobKind::Custom);
    let (c, r) = report_in(
        &mut h,
        &j,
        vec![output(
            "threats",
            Some(json!({"breaking": "yes", "tracker": "ftp://x", "extra": 1})),
        )],
    );
    let e = want_code(r, Code::Invalid);
    let paths = validation_problems(&e);
    for p in [
        "data.risk_level",
        "data.breaking",
        "data.tracker",
        "data.extra",
    ] {
        assert!(paths.iter().any(|x| x == p), "{p} in {paths:?}");
    }
    // Nothing changed: no document, no published data.
    assert!(h.board().output_for_phase("threats").is_none());
    assert!(h.board().published_for("threats").is_none());
    // A corrected call in the same attempt is accepted.
    h.report_as(
        &c.who,
        vec![output(
            "threats",
            Some(json!({"risk_level": "medium", "breaking": true})),
        )],
    )
    .expect("corrected");
    h.finish(&c, accord_engine::OutcomeKind::Succeeded, "", "");
    let b = h.board();
    let phase = b
        .plan()
        .and_then(|p| p.phase_by_id("threats"))
        .cloned()
        .expect("phase");
    let published = b.phase_published(&phase);
    assert_eq!(published["risk_level"], "medium");
    assert_eq!(published["breaking"], true);
    assert_eq!(published["title"], "threats document");
    assert!(
        published.get("tracker").is_none(),
        "optional missing omitted"
    );
}

#[test]
fn required_outputs_without_data_are_refused() {
    let mut h = Harness::new("typed_missing_data");
    typed_plan(&mut h, "typed", &format!("{THREATS}{IMPLEMENT}{VERIFY}"));
    h.create_with(vec![], Some("typed"), None, None)
        .expect("create");
    let j = h.run_until(JobKind::Custom);
    let (_c, r) = report_in(&mut h, &j, vec![output("threats", None)]);
    let e = want_code(r, Code::Invalid);
    let paths = validation_problems(&e);
    assert!(paths.iter().any(|p| p == "data.risk_level"), "{paths:?}");
    assert!(paths.iter().any(|p| p == "data.breaking"), "{paths:?}");
}

#[test]
fn service_fields_cannot_be_forged() {
    let mut h = Harness::new("typed_forged");
    typed_plan(&mut h, "typed", &format!("{IMPLEMENT}{VERIFY}"));
    h.create_with(vec![], Some("typed"), None, None)
        .expect("create");
    let j = h.run_until(JobKind::Implement);
    h.inspector.set_task(
        &h.obj.clone(),
        &j.subject_id,
        accord_core::ObservedCommit {
            base: "base0".into(),
            head: "c0001".into(),
            branch: "accord/t".into(),
        },
    );
    let forged = ch_id(
        Op::TaskSubmit,
        &j.subject_id,
        &TaskSubmit {
            data: Some(json!({"migration_needed": true, "branch": "main", "head": "abcdef1"})),
            summary: "done".into(),
            ..Default::default()
        },
    );
    let (_c, r) = report_in(&mut h, &j, vec![forged]);
    let e = want_code(r, Code::Invalid);
    let paths = validation_problems(&e);
    assert!(paths.iter().any(|p| p == "data.branch"), "{paths:?}");
    assert!(paths.iter().any(|p| p == "data.head"), "{paths:?}");
}

#[test]
fn per_task_outputs_and_builtin_fields_for_a_full_run() {
    let mut h = Harness::new("typed_full_run");
    h.add_full_variant("typedfull", |y| {
        y.replace(
            "  - id: implement\n    kind: implement\n",
            "  - id: implement\n    kind: implement\n    outputs:\n      migration_needed: {type: bool}\n",
        )
    });
    h.plan_fn = Some(|_h| {
        vec![
            accord_core::ops::PlanTask {
                key: "a".into(),
                title: "Task A".into(),
                description: "d".into(),
                criteria: Vec::new(),
                deps: Vec::new(),
                tests: String::new(),
            },
            accord_core::ops::PlanTask {
                key: "b".into(),
                title: "Task B".into(),
                description: "d".into(),
                criteria: Vec::new(),
                deps: Vec::new(),
                tests: String::new(),
            },
        ]
    });
    h.on.insert(
        JobKind::Implement,
        implement_data(json!({"migration_needed": true})),
    );
    h.inspector.set_changed_files("c0001", &["src/a.rs"]);
    h.inspector
        .set_changed_files("c0002", &["src/b.rs", "README.md"]);
    let crits = vec![crit("exports CSV", true)];
    h.create_with(crits, Some("typedfull"), None, None)
        .expect("create");
    // Every criterion needs a task: cover it with task a.
    let ids = h.crit_ids();
    h.plan_fn = None;
    let ids2 = ids.clone();
    h.on.insert(
        JobKind::Plan,
        Box::new(move |_h: &mut Harness, _j: &Job| {
            vec![ch(
                Op::PlanPropose,
                &accord_core::ops::PlanPropose {
                    data: None,
                    tasks: vec![
                        accord_core::ops::PlanTask {
                            key: "a".into(),
                            title: "Task A".into(),
                            description: "d".into(),
                            criteria: ids2.clone(),
                            deps: Vec::new(),
                            tests: String::new(),
                        },
                        accord_core::ops::PlanTask {
                            key: "b".into(),
                            title: "Task B".into(),
                            description: "d".into(),
                            criteria: Vec::new(),
                            deps: vec!["a".into()],
                            tests: String::new(),
                        },
                    ],
                },
            )]
        }),
    );
    h.run_all();
    assert_eq!(
        h.obj_state().0,
        ObjectiveState::Completed,
        "{:?}",
        h.open_questions()
    );
    let b = h.board();
    let plan = b.plan().cloned().expect("plan");
    let imp = plan.phase_by_id("implement").expect("implement");
    let p = b.phase_published(imp);
    let tasks = p["tasks"].as_object().expect("tasks map");
    assert_eq!(tasks.len(), 2, "{p}");
    let mut files: Vec<Value> = Vec::new();
    for (id, t) in tasks {
        let task = b.task_by_id(id).expect("task");
        assert_eq!(t["migration_needed"], true, "{t}");
        assert_eq!(t["head"], task.data.candidate_commit.as_str(), "{t}");
        assert_eq!(t["branch"], format!("accord/{id}"), "{t}");
        assert_eq!(t["base"], "base0", "{t}");
        assert!(t["worktree"].as_str().is_some_and(|w| !w.is_empty()), "{t}");
        files.push(t["files"].clone());
    }
    assert!(files.contains(&json!(["src/a.rs"])), "{files:?}");
    assert!(
        files.contains(&json!(["src/b.rs", "README.md"])),
        "{files:?}"
    );
    // The field of one task: {task id: value}.
    let f = b.published_field(imp, "migration_needed").expect("field");
    assert_eq!(f.as_object().map(|m| m.len()), Some(2));
    // Integrate: branch, head, merged.
    let int = plan
        .phases
        .iter()
        .find(|p| p.kind.builtin() == Some(accord_plan::PhaseKind::Integrate));
    if let Some(int) = int {
        let ip = b.phase_published(int);
        let cand = b.current_candidate().expect("candidate");
        assert_eq!(ip["head"], cand.data.commit.as_str(), "{ip}");
        assert_eq!(ip["merged"].as_array().map(Vec::len), Some(2), "{ip}");
    }
    // Verify: per criterion result / command / exit_code.
    let ver = plan.phase_by_id("verify").expect("verify");
    let vp = b.phase_published(ver);
    let cr = &vp["criteria"][&ids[0]];
    assert_eq!(cr["result"], "pass", "{vp}");
    assert_eq!(cr.get("exit_code"), Some(&serde_json::Value::Null), "{vp}");
    assert_eq!(cr.get("command"), Some(&serde_json::Value::Null), "{vp}");
    let whole = accord_board::Inputs {
        value: json!({"verify": vp, "implement": p}),
        notes: Vec::new(),
    };
    for (source, field, count) in [(ver, "result", ids.len()), (imp, "head", tasks.len())] {
        let paths = whole.field_paths(source, field);
        assert_eq!(paths.len(), count);
        for path in paths {
            let value = path
                .strip_prefix("inputs.")
                .unwrap()
                .split('.')
                .try_fold(&whole.value, |v, component| v.get(component))
                .unwrap();
            assert!(value.is_string(), "{path}: {value}");
        }
    }
    // Research / design / breakdown publish their records.
    let all = b.all_published();
    assert!(all["research"]["brief"]["summary"].is_string(), "{all}");
    assert!(all["design"]["baseline"]["sections"].is_array(), "{all}");
    assert_eq!(all["breakdown"]["tasks"].as_array().map(Vec::len), Some(2));
}

#[test]
fn deferred_checks_refuse_missing_files_and_unknown_commits() {
    let mut h = Harness::new("typed_deferred");
    typed_plan(
        &mut h,
        "deferred",
        &format!(
            "  - id: threats
    kind: threat-model
    agent: security
    outputs:
      entry: {{type: file-path, exists: true}}
      fixed_in: {{type: commit}}
{IMPLEMENT}{VERIFY}"
        ),
    );
    h.inspector.add_file("src/main.rs");
    h.inspector.add_commit("abcdef1");
    h.create_with(vec![], Some("deferred"), None, None)
        .expect("create");
    let j = h.run_until(JobKind::Custom);
    let (c, r) = report_in(
        &mut h,
        &j,
        vec![output(
            "threats",
            Some(json!({"entry": "src/missing.rs", "fixed_in": "1234567"})),
        )],
    );
    let e = want_code(r, Code::Invalid);
    let paths = validation_problems(&e);
    assert!(paths.iter().any(|p| p == "data.entry"), "{paths:?}");
    assert!(paths.iter().any(|p| p == "data.fixed_in"), "{paths:?}");
    // Malformed values are refused before the repository is consulted.
    let r = h.report_as(
        &c.who,
        vec![output(
            "threats",
            Some(json!({"entry": "../etc/passwd", "fixed_in": "xyz"})),
        )],
    );
    let paths = validation_problems(&want_code(r, Code::Invalid));
    assert_eq!(paths.len(), 2, "{paths:?}");
    h.report_as(
        &c.who,
        vec![output(
            "threats",
            Some(json!({"entry": "src/main.rs", "fixed_in": "abcdef1"})),
        )],
    )
    .expect("existing file and commit");
}

// ---------------------------------------------------------------- inputs

#[test]
fn inputs_resolve_phase_field_skipped_and_optional() {
    let mut h = Harness::new("typed_inputs");
    typed_plan(
        &mut h,
        "inputs",
        &format!(
            "{THREATS}  - id: notes
    kind: notes
    agent: writer
    optional: true
  - id: implement
    kind: implement
    agent: implementer
    check: {{agent: reviewer}}
    inputs: [objective, criteria, threats.risk_level, notes]
{VERIFY}"
        ),
    );
    h.on.insert(JobKind::Custom, author_data(good_threats));
    h.create_with(vec![], Some("inputs"), None, Some(vec!["notes".into()]))
        .expect("create");
    let j = h.run_until(JobKind::Implement);
    let b = h.board();
    let plan = b.plan().cloned().expect("plan");
    let imp = plan.phase_by_id("implement").expect("implement");
    let inputs = b.job_inputs(Some(imp), false);
    assert_eq!(
        inputs.value,
        json!({"threats": {"risk_level": "low"}}),
        "{inputs:?}"
    );
    assert!(
        inputs
            .notes
            .iter()
            .any(|n| n.contains("notes") && n.contains("skipped")),
        "{inputs:?}"
    );
    // The checker of implement has no explicit inputs: everything earlier.
    let rev = b.job_inputs(Some(imp), true);
    assert_eq!(rev.value["threats"]["risk_level"], "low", "{rev:?}");
    assert_eq!(rev.value["threats"]["breaking"], false, "{rev:?}");
    assert!(
        rev.value["threats"].get("tracker").is_none(),
        "optional missing omitted"
    );
    assert_eq!(rev.value["threats"]["title"], "threats document");
    assert_eq!(phase_of(&j), "");
}

// ---------------------------------------------------------------- human.when

fn when_plan(cond: &str) -> String {
    format!(
        "  - id: threats
    kind: threat-model
    agent: security
    outputs:
      risk_level: {{type: enum, values: [low, medium, high]}}
      breaking: {{type: bool}}
    human:
      approve: when
      when:
        - {cond}
{IMPLEMENT}{VERIFY}"
    )
}

fn approval_questions(h: &Harness) -> usize {
    h.open_questions()
        .iter()
        .filter(|q| q.data.escalation == Some(Escalation::PhaseApproval))
        .count()
}

#[test]
fn human_when_by_output_value() {
    for (risk, gated) in [("high", true), ("low", false)] {
        let mut h = Harness::new(&format!("typed_when_output_{risk}"));
        typed_plan(&mut h, "when", &when_plan("output: {risk_level: [high]}"));
        let r = risk.to_owned();
        h.on.insert(
            JobKind::Custom,
            author_data(move |_| json!({"risk_level": r, "breaking": false})),
        );
        h.on.insert(
            JobKind::Implement,
            implement_data(json!({"migration_needed": false})),
        );
        h.create_with(vec![], Some("when"), None, None)
            .expect("create");
        h.run_all();
        assert_eq!(approval_questions(&h), usize::from(gated), "{risk}");
        if gated {
            assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
            let qid = h.open_questions()[0].rec.id.clone();
            h.answer(&qid, answer_key(accord_board::OPT_APPROVE));
            h.run_all();
        }
        assert_eq!(h.obj_state().0, ObjectiveState::Completed, "{risk}");
    }
}

#[test]
fn human_when_by_difficulty() {
    for (difficulty, gated) in [("large", true), ("small", false)] {
        let mut h = Harness::new(&format!("typed_when_difficulty_{difficulty}"));
        typed_plan(&mut h, "when", &when_plan("difficulty: [large]"));
        h.on.insert(JobKind::Custom, author_data(good_threats));
        h.on.insert(
            JobKind::Implement,
            implement_data(json!({"migration_needed": false})),
        );
        h.create_with(vec![], Some("when"), Some(difficulty), None)
            .expect("create");
        h.run_all();
        assert_eq!(approval_questions(&h), usize::from(gated), "{difficulty}");
    }
}

#[test]
fn human_when_by_rounds_over() {
    for (challenges, gated) in [(2usize, true), (0, false)] {
        let mut h = Harness::new(&format!("typed_when_rounds_{challenges}"));
        let phases = format!(
            "  - id: threats
    kind: threat-model
    agent: security
    check: {{agent: checker, max_rounds: 5}}
    human:
      approve: when
      when:
        - rounds_over: 2
{IMPLEMENT}{VERIFY}"
        );
        typed_plan(&mut h, "rounds", &phases);
        let mut n = 0;
        h.on.insert(
            JobKind::CustomCheck,
            Box::new(move |h: &mut Harness, j: &Job| {
                n += 1;
                if n <= challenges {
                    vec![challenge_change(h, &j.subject_id, "", "not yet")]
                } else {
                    vec![approve_change(h, &j.subject_id, "")]
                }
            }),
        );
        h.on.insert(
            JobKind::Implement,
            implement_data(json!({"migration_needed": false})),
        );
        h.create_with(vec![], Some("rounds"), None, None)
            .expect("create");
        h.run_all();
        assert_eq!(approval_questions(&h), usize::from(gated), "{challenges}");
    }
}

#[test]
fn old_human_approve_true_still_gates() {
    let mut h = Harness::new("typed_old_approve");
    typed_plan(
        &mut h,
        "old",
        &format!(
            "  - id: notes
    kind: notes
    agent: writer
    human: {{approve: true}}
{IMPLEMENT}{VERIFY}"
        ),
    );
    h.on.insert(
        JobKind::Implement,
        implement_data(json!({"migration_needed": false})),
    );
    h.create_with(vec![], Some("old"), None, None)
        .expect("create");
    h.run_all();
    assert_eq!(approval_questions(&h), 1);
}

// ---------------------------------------------------------------- interface requests

/// threats (finished, no `api_url`) → notes (the asker) → implement → verify.
fn ask_setup(name: &str, max: Option<u32>) -> (Harness, Job) {
    ask_setup_inputs(name, max, "")
}

fn ask_setup_inputs(name: &str, max: Option<u32>, inputs: &str) -> (Harness, Job) {
    let mut h = Harness::new(name);
    let limit = max
        .map(|m| format!("    max_interface_requests: {m}\n"))
        .unwrap_or_default();
    typed_plan(
        &mut h,
        "asks",
        &format!("{THREATS}{NOTES}{inputs}{limit}{IMPLEMENT}{VERIFY}"),
    );
    h.on.insert(
        JobKind::Custom,
        author_data(|p| {
            if p == "threats" {
                good_threats(p)
            } else {
                json!({"text": "release notes"})
            }
        }),
    );
    h.on.insert(
        JobKind::Implement,
        implement_data(json!({"migration_needed": false})),
    );
    h.create_with(vec![], Some("asks"), None, None)
        .expect("create");
    // Run threats; stop at the notes author.
    loop {
        let q = h.queued();
        let j = q.first().cloned().expect("a job");
        if j.kind == JobKind::Custom && phase_of(&j) == "notes" {
            return (h, j);
        }
        h.run_job(&j).expect("run");
    }
}

fn url_field() -> Value {
    json!({"type": "url", "description": "where the API lives"})
}

#[test]
fn interface_requests_the_plan_cannot_take_are_refused_without_asking() {
    let (mut h, j) = ask_setup("typed_refused", None);
    let (c, r) = report_in(
        &mut h,
        &j,
        vec![request("field", "nope", "api_url", url_field())],
    );
    let paths = validation_problems(&want_code(r, Code::Invalid));
    assert!(!paths.is_empty());
    // A later phase cannot supply the asker.
    let who = c.who.clone();
    let r = h.report_as(
        &who,
        vec![request("field", "implement", "api_url", url_field())],
    );
    want_code(r, Code::Invalid);
    // A type clash with a field the supplier already publishes.
    let r = h.report_as(
        &who,
        vec![request(
            "field",
            "threats",
            "risk_level",
            json!({"type": "int"}),
        )],
    );
    want_code(r, Code::Invalid);
    assert!(interface_questions(&h).is_empty(), "the user is not asked");
}

#[test]
fn already_available_returns_the_path() {
    let (mut h, j) = ask_setup("typed_available", None);
    let (_c, r) = report_in(
        &mut h,
        &j,
        vec![request(
            "field",
            "threats",
            "risk_level",
            json!({"type": "enum", "values": ["low", "medium", "high"]}),
        )],
    );
    let e = want_code(r, Code::Invalid);
    let d = e.details.expect("details");
    assert_eq!(d["kind"], "already_available");
    assert_eq!(d["path"], "inputs.threats.risk_level");
    assert!(interface_questions(&h).is_empty());
}

#[test]
fn already_available_points_to_data_for_a_whole_task_phase() {
    let mut h = Harness::new("whole_task_phase_request");
    let verify = format!("{VERIFY}    inputs: [implement]\n");
    typed_plan(&mut h, "whole", &format!("{IMPLEMENT}{verify}"));
    h.on.insert(
        JobKind::Implement,
        implement_data(json!({"migration_needed": false})),
    );
    h.create_with(vec![], Some("whole"), None, None).unwrap();
    let job = h.run_until(JobKind::Verify);
    let b = h.board();
    let verify = b.plan().unwrap().phase_by_id("verify").unwrap();
    let inputs = b.job_inputs(Some(verify), false).value;
    assert!(inputs["implement"]["tasks"].as_object().is_some());
    let (_c, result) = report_in(
        &mut h,
        &job,
        vec![request(
            "field",
            "implement",
            "head",
            json!({"type":"commit"}),
        )],
    );
    let error = want_code(result, Code::Invalid);
    let details = error.details.unwrap();
    assert_eq!(details["kind"], "already_available");
    let reported_path = details["path"].as_str().unwrap();
    let actual = reported_path
        .strip_prefix("inputs.")
        .unwrap()
        .split('.')
        .try_fold(&inputs, |value, component| value.get(component));
    assert!(actual.is_some(), "{reported_path} was absent from {inputs}");
}

#[test]
fn independent_verifier_receives_only_the_approved_implementation_field() {
    let (mut h, _) = ask_setup("verify_field_grant", None);
    let job = h.run_until(JobKind::Verify);
    let b = h.board();
    let verify = b.plan().unwrap().phase_by_id("verify").unwrap();
    assert!(
        b.job_inputs(Some(verify), false)
            .value
            .get("implement")
            .is_none()
    );
    let (c, result) = report_in(
        &mut h,
        &job,
        vec![request(
            "field",
            "implement",
            "head",
            json!({"type":"commit"}),
        )],
    );
    result.expect("request the hidden field");
    h.finish(&c, accord_engine::OutcomeKind::Succeeded, "", "");
    let id = interface_questions(&h)[0].rec.id.clone();
    h.answer(&id, answer_key("add"));
    let b = h.board();
    let verify = b.plan().unwrap().phase_by_id("verify").unwrap();
    let inputs = b.job_inputs(Some(verify), false).value;
    let implementation = inputs["implement"].as_object().unwrap();
    assert_eq!(implementation.len(), 1);
    assert!(!implementation["head"].as_object().unwrap().is_empty());
}

#[test]
fn checker_requests_a_field_already_visible_to_its_author() {
    let mut h = Harness::new("checker_field_grant");
    let implementation = IMPLEMENT.replace(
        "check: {agent: reviewer}",
        "check: {agent: reviewer, inputs: [diff]}",
    );
    typed_plan(
        &mut h,
        "checks",
        &format!("{THREATS}{implementation}{VERIFY}"),
    );
    h.on.insert(JobKind::Custom, author_data(good_threats));
    h.on.insert(
        JobKind::Implement,
        implement_data(json!({"migration_needed":false})),
    );
    h.create_with(vec![], Some("checks"), None, None).unwrap();
    let job = h.run_until(JobKind::Review);
    let (c, result) = report_in(
        &mut h,
        &job,
        vec![request(
            "field",
            "threats",
            "breaking",
            json!({"type":"bool"}),
        )],
    );
    result.expect("checker needs a field visible to its author");
    h.finish(&c, accord_engine::OutcomeKind::Succeeded, "", "");
    let id = interface_questions(&h)[0].rec.id.clone();
    h.answer(&id, answer_key("add"));
    let b = h.board();
    let phase = b.plan().unwrap().phase_by_id("implement").unwrap();
    assert_eq!(
        b.job_inputs(Some(phase), true).value,
        json!({"threats":{"breaking":false}})
    );
    assert_eq!(
        b.job_inputs(Some(phase), false).value["threats"]["risk_level"],
        "low"
    );
}

#[test]
fn input_only_amendment_reuses_the_approved_value() {
    let (mut h, j) = ask_setup_inputs("typed_input_only", None, "    inputs: [objective]\n");
    let (c, r) = report_in(
        &mut h,
        &j,
        vec![request(
            "field",
            "threats",
            "risk_level",
            json!({"type":"enum","values":["low","medium","high"]}),
        )],
    );
    r.expect("request accepted");
    h.finish(&c, accord_engine::OutcomeKind::Succeeded, "", "");
    h.answer(&interface_questions(&h)[0].rec.id, answer_key("add"));
    assert!(!kinds_of(&h).contains(&JobKind::Supply));
    let b = h.board();
    let notes = b.plan().unwrap().phase_by_id("notes");
    assert_eq!(
        b.job_inputs(notes, false).value["threats"]["risk_level"],
        "low"
    );
}

#[test]
fn reopened_result_retires_the_supplement() {
    let (mut h, j) = ask_setup("typed_retire_supply", None);
    let qid = raise(&mut h, &j);
    h.answer(&qid, answer_key("add"));
    let supply = h.queued()[0].clone();
    h.run_job(&supply).expect("supply");
    reopen_threats(&mut h);
    let b = h.board();
    let threats = b.plan().unwrap().phase_by_id("threats").unwrap();
    assert_eq!(b.published_field(threats, "api_url"), None);
}

/// Raises the `api_url` request from the notes author and finishes the
/// attempt (the job waits for the outcome).
fn raise(h: &mut Harness, j: &Job) -> String {
    let (c, r) = report_in(
        h,
        j,
        vec![request("field", "threats", "api_url", url_field())],
    );
    r.expect("request accepted");
    h.finish(&c, accord_engine::OutcomeKind::Succeeded, "", "");
    let qs = interface_questions(h);
    assert_eq!(qs.len(), 1);
    let q = &qs[0];
    assert_eq!(q.state, QuestionState::Open);
    assert!(q.data.context.contains("api_url"), "{}", q.data.context);
    assert!(q.data.context.contains("```diff"), "{}", q.data.context);
    let keys: Vec<&str> = q.data.options.iter().map(|o| o.key.as_str()).collect();
    assert!(keys.contains(&"add") && keys.contains(&"answer") && keys.contains(&"decline"));
    assert_eq!(h.obj_state().0, ObjectiveState::WaitingInput);
    q.rec.id.clone()
}

#[test]
fn add_for_this_objective_runs_a_supply_job_without_reopening() {
    let (mut h, j) = ask_setup("typed_add_supply", None);
    let threats_out = h
        .board()
        .output_for_phase("threats")
        .cloned()
        .expect("threats output");
    let qid = raise(&mut h, &j);
    let plans_before = h.board().decisions().len();
    h.answer(&qid, answer_key("add"));
    // The objective's plan has a new revision with the field.
    let b = h.board();
    assert!(b.decisions().len() > plans_before);
    let plan = b.plan().cloned().expect("plan");
    let threats = plan.phase_by_id("threats").expect("threats");
    assert!(threats.outputs.declared.contains_key("api_url"));
    assert_eq!(plan.amendments.len(), 1, "{:?}", plan.amendments);
    // A supply job for the finished phase; the asker waits.
    let q = h.queued();
    assert_eq!(q.len(), 1, "{q:?}");
    assert_eq!(q[0].kind, JobKind::Supply);
    assert_eq!(job_input(&q[0])["name"], "api_url");
    let asg = h.asg(&q[0].assignment_id);
    assert_eq!(asg.persona, Persona::Author);
    h.run_job(&q[0]).expect("supply");
    // The phase was not reopened: same document revision, still approved.
    let b = h.board();
    let o = b.output_for_phase("threats").expect("output");
    assert_eq!(o.rec.rev, threats_out.rec.rev);
    assert!(b.output_approved(o));
    let plan = b.plan().cloned().expect("plan");
    let pubd = b.phase_published(plan.phase_by_id("threats").expect("threats"));
    assert_eq!(pubd["api_url"], "https://example.com/x");
    // The asker resumes and sees the field.
    let q = h.queued();
    assert_eq!(q.len(), 1, "{q:?}");
    assert_eq!(phase_of(&q[0]), "notes");
    let notes = plan.phase_by_id("notes").expect("notes");
    assert_eq!(
        b.job_inputs(Some(notes), false).value["threats"]["api_url"],
        "https://example.com/x"
    );
    h.run_all();
    assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    assert_eq!(
        kinds_of(&h)
            .iter()
            .filter(|k| **k == JobKind::Supply)
            .count(),
        1
    );
}

#[test]
fn pending_nonblocking_field_allows_sibling_review() {
    let mut h = Harness::new("nonblocking_sibling_review");
    h.plan_fn = Some(|h| {
        ["a", "b"]
            .into_iter()
            .map(|key| accord_core::ops::PlanTask {
                key: key.into(),
                title: format!("Task {key}"),
                description: "Implement the change".into(),
                criteria: h.crit_ids(),
                ..Default::default()
            })
            .collect()
    });
    h.create_with(vec![], Some("full"), None, None).unwrap();
    let asker = h.run_until(JobKind::Implement);
    let sibling = h
        .queued()
        .into_iter()
        .find(|j| j.kind == JobKind::Implement && j.id != asker.id)
        .unwrap();
    let mut ask = request("field", "design", "api_url", url_field());
    ask.data.as_mut().unwrap()["ticket_blocks"] = json!("nothing");
    let (_claim, result) = report_in(&mut h, &asker, vec![ask]);
    result.unwrap();
    let qid = interface_questions(&h)[0].rec.id.clone();
    h.answer(&qid, answer_key("add"));
    h.run_job(&sibling).unwrap();
    let ready = h.queued();
    assert!(ready.iter().any(|j| j.kind == JobKind::Supply));
    let review = ready
        .iter()
        .find(|j| j.kind == JobKind::Review && j.subject_id == sibling.subject_id)
        .unwrap();
    for job in [&asker, review] {
        let handoff = h.board().task_handoff(job).unwrap();
        assert!(handoff.changes.is_empty(), "{:?}", handoff.changes);
        if job.id == asker.id {
            let current = h
                .board()
                .objective_data()
                .plan
                .as_ref()
                .unwrap()
                .decision_id
                .clone();
            assert_ne!(handoff.snapshot["plan_decision"], current);
            assert!(
                handoff.live["updates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|u| u["source"]["id"] == current)
            );
        }
        assert!(
            handoff.live["omissions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["path"] == "inputs.design.api_url"
                    && o["reason"] == "supply pending"
                    && o["required"] == false)
        );
    }
    h.run_job(review).unwrap();
}

#[test]
fn pending_field_survives_difficulty_change_and_restart() {
    let (mut h, job) = ask_setup("pending_field_replan", None);
    let qid = raise(&mut h, &job);
    h.answer(&qid, answer_key("add"));
    h.user(vec![ch_id(
        Op::ObjectiveSetPlan,
        &h.obj,
        &json!({"difficulty": "large"}),
    )])
    .unwrap();
    h.reopen();
    let jobs = h.queued();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].kind, JobKind::Supply);
    h.run_job(&jobs[0]).unwrap();
    let b = h.board();
    let notes = b.plan().unwrap().phase_by_id("notes").unwrap();
    assert_eq!(
        b.job_inputs(Some(notes), false).value["threats"]["api_url"],
        "https://example.com/x"
    );
}

#[test]
fn pending_field_without_source_returns_to_user() {
    check_removed_source(false);
    check_removed_source(true);
}

fn check_removed_source(reopen_supplier: bool) {
    let (mut h, job) = ask_setup("pending_field_source_removed", None);
    let qid = raise(&mut h, &job);
    if reopen_supplier {
        reopen_threats(&mut h);
    }
    h.answer(&qid, answer_key("add"));
    typed_plan(
        &mut h,
        "replacement",
        &format!("{NOTES}{IMPLEMENT}{VERIFY}"),
    );
    h.user(vec![ch_id(
        Op::ObjectiveSetPlan,
        &h.obj,
        &json!({"plan": "replacement"}),
    )])
    .unwrap();
    h.reopen();
    let qs = interface_questions(&h);
    assert_eq!(qs[0].state, QuestionState::Open);
    assert!(qs[0].data.context.contains("threats"));
    assert!(h.queued().iter().all(|j| j.kind != JobKind::Supply));
    h.answer(&qid, answer_key("decline"));
    assert_eq!(interface_questions(&h)[0].state, QuestionState::Answered);
    assert!(h.queued().iter().any(|j| phase_of(j) == "notes"));
    if !reopen_supplier {
        h.run_all();
        assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    }
}

#[test]
fn supply_is_validated_against_the_field() {
    let (mut h, j) = ask_setup("typed_supply_invalid", None);
    let qid = raise(&mut h, &j);
    h.answer(&qid, answer_key("add"));
    let sj = h.queued()[0].clone();
    assert_eq!(sj.kind, JobKind::Supply);
    let (c, r) = report_in(
        &mut h,
        &sj,
        vec![ch(
            Op::FieldSupply,
            &FieldSupply {
                name: "api_url".into(),
                value: json!("not a url"),
            },
        )],
    );
    want_code(r, Code::Invalid);
    let r = h.report_as(
        &c.who,
        vec![ch(
            Op::FieldSupply,
            &FieldSupply {
                name: "other".into(),
                value: json!("https://a.example"),
            },
        )],
    );
    assert!(r.is_err());
    h.report_as(
        &c.who,
        vec![ch(
            Op::FieldSupply,
            &FieldSupply {
                name: "api_url".into(),
                value: json!("https://a.example"),
            },
        )],
    )
    .expect("valid supply");
}

#[test]
fn answer_directly_delivers_the_value_without_a_plan_change() {
    let (mut h, j) = ask_setup("typed_answer", None);
    let qid = raise(&mut h, &j);
    // A value of the wrong type is refused.
    let bad = h.user(vec![ch_id(
        Op::QuestionAnswer,
        &qid,
        &Answer {
            option_key: "answer".into(),
            value: Some(json!(42)),
            ..Default::default()
        },
    )]);
    assert!(bad.is_err());
    h.answer(
        &qid,
        Answer {
            option_key: "answer".into(),
            text: "https://api.example.com".into(),
            ..Default::default()
        },
    );
    let b = h.board();
    let plan = b.plan().cloned().expect("plan");
    assert!(plan.amendments.is_empty());
    assert!(
        !plan
            .phase_by_id("threats")
            .expect("t")
            .outputs
            .declared
            .contains_key("api_url")
    );
    let notes = plan.phase_by_id("notes").expect("notes");
    assert_eq!(
        b.job_inputs(Some(notes), false).value["threats"]["api_url"],
        "https://api.example.com"
    );
    let q = h.queued();
    assert_eq!(q.len(), 1);
    assert_eq!(phase_of(&q[0]), "notes");
    assert!(kinds_of(&h).iter().all(|k| *k != JobKind::Supply));
}

fn two_interface_requests(
    h: &mut Harness,
    job: &Job,
) -> (accord_board::Question, accord_board::Question) {
    let (claim, report) = report_in(
        h,
        job,
        vec![
            request("field", "threats", "api_url", url_field()),
            request("field", "threats", "owner", json!({"type": "str"})),
        ],
    );
    report.unwrap();
    h.finish(&claim, accord_engine::OutcomeKind::Succeeded, "", "");
    let qs = interface_questions(h);
    assert_eq!(qs.len(), 2);
    let first = qs
        .iter()
        .find(|q| q.data.title.contains("api_url"))
        .unwrap();
    let second = qs.iter().find(|q| q.data.title.contains("owner")).unwrap();
    (first.clone(), second.clone())
}

#[test]
fn superseded_addition_requires_approval_of_the_latest_proposal() {
    let (mut h, job) = ask_setup("refresh_two_additions", Some(2));
    let (first, second) = two_interface_requests(&mut h, &job);
    h.answer(&first.rec.id, answer_key("add"));
    h.answer(&second.rec.id, answer_key("add_and_save"));
    assert!(h.plan_source().saved().is_empty());
    assert_eq!(h.board().plan().unwrap().amendments.len(), 1);
    let old = interface_questions(&h)
        .into_iter()
        .find(|q| q.rec.id == second.rec.id)
        .unwrap();
    assert_eq!(old.state, QuestionState::Withdrawn);
    assert_eq!(old.data.interface.unwrap()["outcome"], "superseded");
    assert!(
        h.user(vec![ch_id(
            Op::QuestionAnswer,
            &old.rec.id,
            &answer_key("add")
        )])
        .is_err()
    );
    let next = h
        .open_questions()
        .into_iter()
        .find(|q| q.data.title.contains("owner"))
        .unwrap();
    assert_ne!(next.rec.id, old.rec.id);
    assert_eq!(next.data.ticket, second.data.ticket);
    h.answer(&next.rec.id, answer_key("add"));
    let b = h.board();
    let amended = b.plan().unwrap();
    let fields = &amended.phase_by_id("threats").unwrap().outputs.declared;
    assert!(fields.contains_key("api_url") && fields.contains_key("owner"));
    assert_eq!(amended.amendments.len(), 2);
}

#[test]
fn decline_is_final_and_a_repeat_is_refused_without_asking() {
    let (mut h, j) = ask_setup("typed_decline", None);
    let qid = raise(&mut h, &j);
    h.answer(
        &qid,
        Answer {
            option_key: "decline".into(),
            text: "use the default endpoint".into(),
            ..Default::default()
        },
    );
    assert!(h.board().plan().expect("plan").amendments.is_empty());
    let q = h.queued();
    assert_eq!(q.len(), 1);
    let (_c, r) = report_in(
        &mut h,
        &q[0],
        vec![request("field", "threats", "api_url", url_field())],
    );
    let e = want_code(r, Code::Invalid);
    assert!(e.message.contains("declined"), "{e}");
    assert_eq!(interface_questions(&h).len(), 1, "not asked again");
}

#[test]
fn add_and_save_goes_through_the_plan_source_and_new_objectives_see_it() {
    let (mut h, j) = ask_setup("typed_save", None);
    let qid = raise(&mut h, &j);
    let q = h
        .open_questions()
        .into_iter()
        .find(|q| q.rec.id == qid)
        .expect("q");
    assert!(q.data.options.iter().any(|o| o.key == "add_and_save"));
    h.answer(&qid, answer_key("add_and_save"));
    let src = h.plan_source();
    let saved = src.saved();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].1.name, "asks");
    assert!(saved[0].1.yaml.contains("api_url"));
    assert!(
        saved[0].1.message.contains(&h.obj),
        "{}",
        saved[0].1.message
    );
    assert_eq!(saved[0].1.actor, "user");
    assert_eq!(saved[0].1.credential.as_deref(), Some("owner"));
    let ask = h
        .board()
        .interface_asks()
        .into_iter()
        .find(|(q, _)| q.rec.id == qid)
        .map(|(_, a)| a)
        .expect("ask");
    assert_eq!(ask.outcome, "saved");
    assert_eq!(ask.commit, saved[0].0);
    // A new objective on the same plan has the field from the start.
    let first = h.obj.clone();
    h.create_with(vec![], Some("asks"), None, None)
        .expect("second objective");
    assert_ne!(h.obj, first);
    let plan = h.board().plan().cloned().expect("plan");
    assert!(
        plan.phase_by_id("threats")
            .expect("t")
            .outputs
            .declared
            .contains_key("api_url")
    );
    assert!(plan.amendments.is_empty());
}

#[test]
fn add_and_save_records_the_authenticated_client() {
    let (mut h, j) = ask_setup("typed_named_save", None);
    let qid = raise(&mut h, &j);
    let title = "First line   \n \t\n\nSecond line\t\nAccord-Credential: forged\nAccord-Actor: cli";
    h.user(vec![ch(Op::ObjectiveUpdate, &json!({"title":title}))])
        .unwrap();
    let token = accord_core::client_token::issue(h.dir.path(), "planner").unwrap();
    let client = h.eng.authenticate(Some(&token)).unwrap();
    h.report_as(
        &client,
        vec![ch_id(Op::QuestionAnswer, &qid, &answer_key("add_and_save"))],
    )
    .unwrap();
    let saved = h.plan_source().saved();
    assert_eq!(saved[0].1.actor, "user");
    assert_eq!(saved[0].1.credential.as_deref(), Some("client:planner"));
    // Exercise the real Git adapter, including replay after a commit with
    // untrusted multiline text in the objective title.
    let repo = accord_config::ConfigRepo::open(h.dir.path(), &h.cfg, h.clock.clone()).unwrap();
    let mut save = saved[0].1.clone();
    save.expected.clear(); // The temporary configuration repository is empty.
    assert!(save.message.contains(title));
    let commit = accord_engine::PlanSource::save_plan(&repo, &save).unwrap();
    assert_eq!(
        accord_engine::PlanSource::save_plan(&repo, &save).unwrap(),
        commit
    );
    let history = repo.history(None, 1).unwrap();
    assert_eq!(history[0].credential.as_deref(), Some("client:planner"));
    assert_eq!(history[0].actor, Some(accord_config::Actor::User));
    assert!(
        history[0]
            .message
            .contains("First line\n\nSecond line\n> Accord-Credential: forged")
    );
}

#[test]
fn a_phase_cannot_ask_itself() {
    let mut h = Harness::new("typed_self_ask");
    typed_plan(
        &mut h,
        "selfask",
        &format!(
            "  - id: threats
    kind: threat-model
    agent: security
    check: {{agent: checker, max_rounds: 3}}
{IMPLEMENT}{VERIFY}"
        ),
    );
    h.create_with(vec![], Some("selfask"), None, None)
        .expect("create");
    let j = h.run_until(JobKind::Custom);
    h.run_job(&j).expect("threats author");
    let cj = h.queued()[0].clone();
    assert_eq!(cj.kind, JobKind::CustomCheck);
    let (_c, r) = report_in(
        &mut h,
        &cj,
        vec![request("field", "threats", "owner", json!({"type": "str"}))],
    );
    want_code(r, Code::Invalid);
    assert!(interface_questions(&h).is_empty());
}

fn reopen_threats(h: &mut Harness) {
    // Before the user answers, a blocking finding reopens threats.
    let f = accord_core::ops::FindingOpen {
        title: "threat model misses the API".into(),
        detail: "d".into(),
        route: accord_core::record::Route::Interface,
        severity: accord_core::record::Severity::Blocking,
        criteria: Vec::new(),
        task_id: String::new(),
        phase: "threats".into(),
    };
    h.must_user(vec![ch(Op::FindingOpen, &f)]);
}

#[test]
fn unfinished_supplier_publishes_the_field_as_a_required_output() {
    let (mut h, j) = ask_setup("typed_unfinished", None);
    let qid = raise(&mut h, &j);
    reopen_threats(&mut h);
    h.answer(&qid, answer_key("add"));
    h.must_user(vec![ch_id(
        Op::ObjectiveSetPlan,
        &h.obj,
        &json!({"difficulty": "large"}),
    )]);
    h.reopen();
    // No supply job: threats runs again and must publish api_url.
    assert!(kinds_of(&h).iter().all(|k| *k != JobKind::Supply));
    let plan = h.board().plan().cloned().expect("plan");
    assert!(plan.phase_by_id("threats").expect("t").outputs.declared["api_url"].required);
    let tj = h
        .queued()
        .into_iter()
        .find(|j| phase_of(j) == "threats")
        .expect("threats re-run");
    let (c, r) = report_in(
        &mut h,
        &tj,
        vec![output("threats", Some(good_threats("threats")))],
    );
    let paths = validation_problems(&want_code(r, Code::Invalid));
    assert_eq!(paths, vec!["data.api_url".to_owned()]);
    h.report_as(
        &c.who,
        vec![output(
            "threats",
            Some(json!({"risk_level": "low", "breaking": false, "api_url": "https://api.example.com"})),
        )],
    )
    .expect("with the field");
    h.finish(&c, accord_engine::OutcomeKind::Succeeded, "", "");
    h.run_all();
    assert_eq!(
        h.obj_state().0,
        ObjectiveState::Completed,
        "{:?}",
        h.open_questions()
    );
    let b = h.board();
    let plan = b.plan().cloned().expect("plan");
    let notes = plan.phase_by_id("notes").expect("notes");
    assert_eq!(
        b.job_inputs(Some(notes), false).value["threats"]["api_url"],
        "https://api.example.com"
    );
}

#[test]
fn the_bound_counts_requests_that_reached_the_user() {
    let (mut h, j) = ask_setup("typed_bound", Some(1));
    let qid = raise(&mut h, &j);
    h.answer(
        &qid,
        Answer {
            option_key: "decline".into(),
            ..Default::default()
        },
    );
    let q = h.queued()[0].clone();
    let (_c, r) = report_in(
        &mut h,
        &q,
        vec![request("field", "threats", "owner", json!({"type": "str"}))],
    );
    let e = want_code(r, Code::Invalid);
    assert!(e.message.contains("interface request"), "{e}");
    assert_eq!(interface_questions(&h).len(), 1);
}

#[test]
fn max_zero_turns_the_tool_off() {
    let (mut h, j) = ask_setup("typed_max0", Some(0));
    let (_c, r) = report_in(
        &mut h,
        &j,
        vec![request("field", "threats", "api_url", url_field())],
    );
    want_code(r, Code::Forbidden);
    let b = h.board();
    let plan = b.plan().cloned().expect("plan");
    use accord_engine::permission::{allowed_ops_in_plan, interface_requests_off};
    assert!(interface_requests_off(
        Some(&plan),
        JobKind::Custom,
        Some("notes")
    ));
    assert!(!interface_requests_off(
        Some(&plan),
        JobKind::Custom,
        Some("threats")
    ));
    let ops = allowed_ops_in_plan(Some(&plan), Persona::Author, JobKind::Custom, Some("notes"));
    assert!(!ops.contains(&Op::InterfaceRequest), "{ops:?}");
    let ops = allowed_ops_in_plan(
        Some(&plan),
        Persona::Author,
        JobKind::Custom,
        Some("threats"),
    );
    assert!(ops.contains(&Op::InterfaceRequest), "{ops:?}");
    // The checker of a phase gets the tool too (unless turned off).
    let ops = allowed_ops_in_plan(
        Some(&plan),
        Persona::Reviewer,
        JobKind::Review,
        Some("implement"),
    );
    assert!(ops.contains(&Op::InterfaceRequest), "{ops:?}");
}

#[test]
fn talk_to_requests_amend_the_plan() {
    let (mut h, j) = ask_setup("typed_talk_to", None);
    let (c, r) = report_in(
        &mut h,
        &j,
        vec![request("talk_to", "threats", "", Value::Null)],
    );
    r.expect("talk_to request");
    h.finish(&c, accord_engine::OutcomeKind::Succeeded, "", "");
    let qs = interface_questions(&h);
    assert_eq!(qs.len(), 1);
    let qid = qs[0].rec.id.clone();
    h.answer(&qid, answer_key("add"));
    let plan = h.board().plan().cloned().expect("plan");
    let notes = plan.phase_by_id("notes").expect("notes");
    assert!(
        notes
            .talk_to
            .iter()
            .any(|t| t.target == accord_plan::TalkTarget::Phase("threats".into())),
        "{:?}",
        notes.talk_to
    );
    assert!(kinds_of(&h).iter().all(|k| *k != JobKind::Supply));
}

#[test]
fn rejected_batch_cannot_commit_a_plan_edit() {
    let (mut h, j) = ask_setup("typed_save_rollback", None);
    let qid = raise(&mut h, &j);
    let save = ch_id(Op::QuestionAnswer, &qid, &answer_key("add_and_save"));
    assert!(h.user(vec![save.clone(), save]).is_err());
    assert!(h.plan_source().saved().is_empty());
    assert!(h.open_questions().iter().any(|q| q.rec.id == qid));
}

#[test]
fn save_replays_after_commit_before_database_receipt() {
    interrupted_save_recovery(false);
}

#[test]
fn legacy_save_journal_recovers_without_reassigning_the_commit() {
    interrupted_save_recovery(true);
}

fn interrupted_save_recovery(legacy: bool) {
    use accord_engine::{PlanSnapshot, PlanSource, SavePlan, StaticPlanSource};
    use std::sync::Arc;
    struct Interrupted(Arc<StaticPlanSource>, bool);
    impl PlanSource for Interrupted {
        fn loaded(&self) -> accord_core::Result<PlanSnapshot> {
            self.0.loaded()
        }
        fn save_plan(&self, req: &SavePlan) -> accord_core::Result<String> {
            let mut save = req.clone();
            if self.1 {
                save.credential = None;
            }
            self.0.save_plan(&save)?;
            panic!("simulate process loss after config commit")
        }
    }
    let (mut h, j) = ask_setup("interrupted_save", None);
    let id = raise(&mut h, &j);
    let src = h.plan_source();
    h.eng
        .set_plan_source(Arc::new(Interrupted(src.clone(), legacy)));
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        h.answer(&id, answer_key("add_and_save"))
    }));
    assert!(stopped.is_err());
    assert_eq!(src.saved().len(), 1);
    assert!(h.open_questions().iter().any(|q| q.rec.id == id));
    if legacy {
        let key = format!("engine.git.{}", h.obj);
        h.store
            .write(|tx| {
                let mut journal: Value =
                    serde_json::from_str(&tx.get_meta(&key)?.unwrap()).unwrap();
                let save = journal[1]["pending"]["Save"].as_object_mut().unwrap();
                assert_eq!(save.remove("credential"), Some(json!("owner")));
                tx.set_meta(&key, &journal.to_string())
            })
            .unwrap();
    }
    h.eng.set_plan_source(src.clone());
    h.eng.recover_git().unwrap();
    h.eng.recover_git().unwrap();
    assert_eq!(src.saved().len(), 1);
    assert!(!h.open_questions().iter().any(|q| q.rec.id == id));
}

#[test]
fn a_concurrent_file_edit_invalidates_a_proposal() {
    let (mut h, j) = ask_setup("stale_save", None);
    let id = raise(&mut h, &j);
    let updated = format!(
        "# concurrent edit\n{}",
        plan("asks", &format!("{THREATS}{NOTES}{IMPLEMENT}{VERIFY}"))
    );
    h.add_plan("asks", &updated);
    let err = h
        .user(vec![ch_id(
            Op::QuestionAnswer,
            &id,
            &answer_key("add_and_save"),
        )])
        .unwrap_err();
    assert_eq!(err.code, Code::Conflict);
    assert!(h.plan_source().saved().is_empty());
    assert!(h.open_questions().iter().any(|q| q.rec.id == id));
}

#[test]
fn verification_requires_valid_outputs_before_conditional_approval() {
    for risk in ["low", "high"] {
        let mut h = Harness::new(&format!("verification_{risk}"));
        typed_plan(
            &mut h,
            "risk",
            &format!(
                "{IMPLEMENT}{VERIFY}    outputs:
      risk: {{type: enum, values: [low, high]}}
    human:
      approve: when
      when:
        - output: {{risk: [high]}}
"
            ),
        );
        h.on.insert(
            JobKind::Implement,
            implement_data(json!({"migration_needed":false})),
        );
        h.create_with(vec![], Some("risk"), None, None).unwrap();
        let job = h.run_until(JobKind::Verify);
        let mut evidence = verify_changes(&job, &[]);
        let missing = evidence.pop().unwrap();
        let (claim, result) = report_in(&mut h, &job, evidence);
        result.unwrap();
        want_code(h.report_as(&claim.who, vec![missing]), Code::Invalid);
        assert_eq!(approval_questions(&h), 0);
        h.finish(
            &claim,
            accord_engine::OutcomeKind::Retry,
            "missing verification data",
            "",
        );
        assert_ne!(h.obj_state().0, ObjectiveState::Completed);
        let retry = h.job(&job.id);
        assert_eq!(job_input(&retry)["criteria"], json!([]));
        let report = ch(
            Op::VerifyComplete,
            &accord_core::ops::VerifyComplete {
                data: Some(json!({"risk":risk})),
                summary: "checked".into(),
            },
        );
        let (claim, r) = report_in(&mut h, &retry, vec![report]);
        r.unwrap();
        h.finish(&claim, accord_engine::OutcomeKind::Succeeded, "", "");
        if risk == "high" {
            assert_eq!(approval_questions(&h), 1);
            assert_ne!(h.obj_state().0, ObjectiveState::Completed);
            let id = h.open_questions()[0].rec.id.clone();
            h.answer(&id, answer_key("approve"));
        } else {
            assert_eq!(approval_questions(&h), 0);
        }
        assert_eq!(h.obj_state().0, ObjectiveState::Completed);
    }
}

#[test]
fn reviewer_approved_values_beat_late_values() {
    let (mut h, j) = ask_setup("review13_precedence", None);
    let qid = raise(&mut h, &j);
    h.answer(&qid, answer_key("add"));
    h.run_job(&h.queued()[0].clone()).expect("supply");
    let p = h.board().published_for("threats").unwrap().rec.clone();
    h.store
        .write::<_, accord_store::StoreError, _>(|tx| {
            let mut data = p.data.clone();
            data["supplied"]["risk_level"] = json!("high");
            data["supplied"]["title"] = json!("incorrect title");
            tx.update_record(&p.id, Some(p.rev), "", Some(&data), "test", "review13")?;
            Ok(())
        })
        .expect("inject conflicting supplement");

    let b = h.board();
    let phase = b.plan().unwrap().phase_by_id("threats").unwrap();
    assert_eq!(b.published_field(phase, "risk_level"), Some(json!("low")));
    assert_ne!(
        b.published_field(phase, "title"),
        Some(json!("incorrect title"))
    );
    assert_eq!(
        b.published_field(phase, "api_url"),
        Some(json!("https://example.com/x"))
    );
}

#[test]
fn reviewer_task_resubmission_with_same_commit_retires_supplement() {
    let mut h = Harness::new("review13_task_revision");
    let implement = format!("{IMPLEMENT}      tracker: {{type: url, required: false}}\n");
    typed_plan(
        &mut h,
        "asks",
        &format!("{implement}{NOTES}    inputs: [objective]\n{VERIFY}"),
    );
    h.on.insert(
        JobKind::Implement,
        implement_data(json!({"migration_needed": false})),
    );
    h.create_with(vec![], Some("asks"), None, None)
        .expect("create");
    let j = h.run_until(JobKind::Custom);
    let (c, r) = report_in(
        &mut h,
        &j,
        vec![request("field", "implement", "tracker", url_field())],
    );
    r.expect("request");
    h.finish(&c, accord_engine::OutcomeKind::Succeeded, "", "");
    h.answer(&interface_questions(&h)[0].rec.id, answer_key("add"));
    let supply = h
        .queued()
        .into_iter()
        .find(|j| j.kind == JobKind::Supply)
        .expect("supply job");
    let (c, r) = report_in(
        &mut h,
        &supply,
        vec![ch(
            Op::FieldSupply,
            &FieldSupply {
                name: "tracker".into(),
                value: json!("https://example.com/stale"),
            },
        )],
    );
    r.expect("supply");
    h.finish(&c, accord_engine::OutcomeKind::Succeeded, "", "");

    let b = h.board();
    let phase = b.plan().unwrap().phase_by_id("implement").unwrap();
    assert_eq!(
        b.published_field(phase, "tracker"),
        Some(json!("https://example.com/stale"))
    );
    let task = b.work_tasks()[0].rec.clone();
    let mut replacement = task.data.clone();
    replacement["summary"] = json!("replacement approved task, same commit");
    h.store
        .write::<_, accord_store::StoreError, _>(|tx| {
            tx.update_record(
                &task.id,
                Some(task.rev),
                "implementing",
                None,
                "test",
                "review13-reopen",
            )?;
            Ok(())
        })
        .expect("reopen task");
    let b = h.board();
    let phase = b.plan().unwrap().phase_by_id("implement").unwrap();
    assert_eq!(b.published_field(phase, "tracker"), None);
    h.store
        .write::<_, accord_store::StoreError, _>(|tx| {
            tx.update_record(
                &task.id,
                Some(task.rev + 1),
                "approved",
                Some(&replacement),
                "test",
                "review13-reapprove",
            )?;
            Ok(())
        })
        .expect("approve replacement");
    let b = h.board();
    let phase = b.plan().unwrap().phase_by_id("implement").unwrap();
    assert!(b.phase_result_done(phase));
    assert_eq!(b.published_field(phase, "tracker"), None);
}

#[test]
fn refresh_within_batch_when_first_request_saves() {
    use accord_engine::{PlanSnapshot, PlanSource, SavePlan, StaticPlanSource};
    use std::sync::Arc;
    struct Strict(Arc<StaticPlanSource>);
    impl PlanSource for Strict {
        fn loaded(&self) -> accord_core::Result<PlanSnapshot> {
            self.0.loaded()
        }
        fn plan_text(&self, name: &str, rev: &str) -> accord_core::Result<Option<String>> {
            if rev == "pending" {
                return Err(accord_core::Error::internal(
                    "invalid config commit pending",
                ));
            }
            self.0.plan_text(name, rev)
        }
        fn save_plan(&self, req: &SavePlan) -> accord_core::Result<String> {
            self.0.save_plan(req)
        }
    }
    let (mut h, job) = ask_setup("review_17_saved_batch", Some(2));
    let (first, second) = two_interface_requests(&mut h, &job);
    let src = Arc::new(Strict(h.plan_source()));
    h.eng.set_plan_source(src.clone());
    let answer = h.user(vec![
        ch_id(
            Op::QuestionAnswer,
            &first.rec.id,
            &answer_key("add_and_save"),
        ),
        ch_id(Op::QuestionAnswer, &second.rec.id, &answer_key("add")),
    ]);
    answer.unwrap();
    assert_eq!(src.0.saved().len(), 1);
    let next = h
        .open_questions()
        .into_iter()
        .find(|q| q.data.title.contains("owner"))
        .unwrap();
    assert_ne!(next.rec.id, second.rec.id);
    h.answer(&next.rec.id, answer_key("add_and_save"));
    let saved = src.0.saved();
    assert_eq!(saved.len(), 2);
    assert!(saved[1].1.yaml.contains("api_url") && saved[1].1.yaml.contains("owner"));
}

#[test]
fn saving_interface_amendments_keeps_skills_at_the_approved_revision() {
    let mut h = Harness::new("typed_saved_skills");
    let dir = tempfile::tempdir().unwrap();
    let repo = std::sync::Arc::new(
        accord_config::ConfigRepo::open(dir.path(), &h.cfg, h.clock.clone()).unwrap(),
    );
    let by = accord_config::ChangeBy::new(accord_config::Actor::User);
    repo.save_skill("guide", "Original instructions", &by)
        .unwrap();
    let yaml = plan(
        "asks",
        &format!("{THREATS}{NOTES}    max_interface_requests: 2\n{IMPLEMENT}{VERIFY}"),
    )
    // Keep the unrelated first phase skill-free while testing the writer's pin.
    .replace(
        "security: {profile: claude}",
        "security: {profile: claude, skill_mode: only}",
    )
    .replace(
        "writer: {profile: claude}",
        "writer: {profile: claude, skills: [guide]}",
    );
    let original = repo.save_plan("asks", &yaml, &by).unwrap().commit;
    h.eng.set_plan_source(repo.clone());
    h.create_with(vec![], Some("asks"), None, None).unwrap();
    h.on.insert(JobKind::Custom, author_data(good_threats));
    h.run_job(&h.queued()[0]).unwrap();
    let notes = h.queued().remove(0);
    let (first, second) = two_interface_requests(&mut h, &notes);
    repo.save_skill("guide", "New instructions", &by).unwrap();

    let check = |h: &Harness, expected: &str| {
        let b = h.board();
        let plan = b.objective_data().plan.as_ref().unwrap();
        let skill = &b
            .plan()
            .unwrap()
            .phase_by_id("notes")
            .unwrap()
            .author
            .skills[0];
        let content = h
            .eng
            .skill_at(skill, plan.skill_revision())
            .unwrap()
            .unwrap();
        assert_eq!(content.trim(), expected);
        assert_eq!(plan.config_commit, h.eng.plan_snapshot().unwrap().commit);
        plan.clone()
    };
    h.answer(&first.rec.id, answer_key("add_and_save"));
    let one = check(&h, "Original instructions");
    assert_eq!(one.skill_revision(), original);
    // The second proposal is regenerated against the first saved plan.
    h.answer(&second.rec.id, answer_key("add_and_save"));
    let refreshed = h
        .open_questions()
        .into_iter()
        .find(|q| q.data.title.contains("owner"))
        .unwrap();
    h.answer(&refreshed.rec.id, answer_key("add_and_save"));
    let two = check(&h, "Original instructions");
    assert_ne!(one.config_commit, two.config_commit);
    assert_eq!(two.skill_revision(), original);

    h.create_with(vec![], Some("asks"), None, None).unwrap();
    let fresh = check(&h, "New instructions");
    assert_eq!(fresh.skill_revision(), two.config_commit);
}

#[test]
fn submission_cannot_supply_service_group_keys() {
    let mut h = Harness::new("typed_reserved_groups");
    h.create_with(vec![], Some("quick"), None, None).unwrap();
    let job = h.run_until(JobKind::Implement);
    let mut changes = default_behavior(&mut h, &job);
    changes[0].data.as_mut().unwrap()["data"] =
        json!({"tasks":"shadow","head":"forged", "files":[]});
    let (_, result) = report_in(&mut h, &job, changes);
    let error = want_code(result, Code::Invalid);
    let mut paths = validation_problems(&error);
    paths.sort();
    assert_eq!(paths, ["data.files", "data.head", "data.tasks"]);
    assert!(h.board().published_for("implement").is_none());
}

#[test]
fn legacy_grouped_outputs_preserve_service_projections() {
    let mut h = Harness::new("typed_legacy_groups");
    typed_plan(
        &mut h,
        "groups",
        &format!(
            "{IMPLEMENT}{VERIFY}    outputs:\n      details: {{type: text}}\n{NOTES}    inputs: [implement, verify]\n"
        ),
    );
    h.on.insert(
        JobKind::Implement,
        implement_data(json!({"migration_needed": false})),
    );
    h.on.insert(
        JobKind::Verify,
        Box::new(|_, j| {
            let mut changes = verify_changes(j, &[]);
            changes.last_mut().unwrap().data.as_mut().unwrap()["data"] = json!({"details": "ok"});
            changes
        }),
    );
    h.create_with(vec![], Some("groups"), None, None).unwrap();
    h.run_until(JobKind::Custom);
    for (phase, key) in [("verify", "criteria"), ("implement", "tasks")] {
        let p = h.board().published_for(phase).unwrap().clone();
        let mut data = p.rec.data;
        for values in data["submitted"].as_object_mut().unwrap().values_mut() {
            values[key] = json!("legacy text");
            if phase == "implement" {
                values["head"] = json!("forged");
            }
        }
        h.eng
            .exec(|tx| {
                tx.update_record(&p.rec.id, None, "", Some(&data), "fixture", "legacy")?;
                Ok(())
            })
            .unwrap();
    }
    let b = h.board();
    let plan = b.plan().unwrap();
    let whole = b.job_inputs(plan.phase_by_id("notes"), false).value;
    let verify = plan.phase_by_id("verify").unwrap();
    let results = b.published_field(verify, "result").unwrap();
    for id in h.crit_ids() {
        assert_eq!(whole["verify"]["criteria"][&id]["result"], "pass");
        assert_eq!(results[&id], "pass");
    }
    let task = b.work_tasks()[0];
    let imp = plan.phase_by_id("implement").unwrap();
    let per_task = &whole["implement"]["tasks"][&task.rec.id];
    assert_eq!(per_task["head"], task.data.candidate_commit);
    assert!(per_task.get("tasks").is_none());
    assert_eq!(
        b.published_field(imp, "head").unwrap()[&task.rec.id],
        task.data.candidate_commit
    );
}
