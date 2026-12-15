//! Milestone 3: the whole loop on a small repository.

use accord_core::Persona;
use accord_core::service::Activity;
use serde_json::Value;
use time::OffsetDateTime;

use crate::chk;
use crate::harness::*;
use crate::kv::*;

/// The earliest start of an attempt of a job of `kind`.
pub fn first_start(a: &Activity, kind: &str) -> Option<OffsetDateTime> {
    let kind_of: std::collections::HashMap<&str, &str> = a
        .jobs
        .iter()
        .map(|j| (j.id.as_str(), j.kind.as_str()))
        .collect();
    a.attempts
        .iter()
        .filter(|at| kind_of.get(at.job_id.as_str()) == Some(&kind))
        .map(|at| at.started_at)
        .min()
}

/// The first approval-like record: finds a record by key.
pub fn task_by_key<'a>(
    snap: &'a accord_core::service::Snapshot,
    key: &str,
) -> &'a accord_core::Record {
    records_of(snap, "task")
        .into_iter()
        .find(|t| t.key == key)
        .unwrap_or_else(|| panic!("no task with key {key}"))
}

/// The loop's shape, independence rules, the untouched user checkout, the six
/// board views and the acceptance evidence.
#[test]
fn milestone3_happy_path() {
    let mut sc = kv_scenario();
    sc.scribble = true;
    let mut e = new_env(sc);
    let before = e.repo_state();
    let crits = kv_criteria();
    let obj = e.start_objective("kv toolkit", &crit_args(&crits));

    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();

    let ov = e.overview();
    chk!(
        s,
        ov.s("state") == "completed" && ov.s("readiness") == "ready" && ov.s("phase") == "done",
        "final overview: state={} readiness={} phase={}",
        ov.s("state"),
        ov.s("readiness"),
        ov.s("phase")
    );
    let objs = e.objectives();
    chk!(
        s,
        objs.len() == 1 && objs[0].s("state") == "completed" && objs[0].s("readiness") == "ready",
        "objective list: {objs:?}"
    );

    let act = e.activity();
    let snap = e.snapshot();

    // ---- the loop ran in order
    let order = [
        "research",
        "design",
        "challenge",
        "plan",
        "plan_check",
        "implement",
        "review",
        "integrate",
        "verify",
    ];
    let mut prev: Option<(&str, OffsetDateTime)> = None;
    for k in order {
        let Some(st) = first_start(&act, k) else {
            panic!("no {k} job ran\n{}", e.diagnostics());
        };
        if let Some((pk, ps)) = prev {
            chk!(
                s,
                st >= ps,
                "{k} first started {st}, before {pk} first started {ps}"
            );
        }
        prev = Some((k, st));
    }
    // Causality through the board's own records: integration starts only once
    // every task approval exists; verification only once the candidate exists.
    let integ_start = first_start(&act, "integrate").expect("integrate ran");
    for ar in records_of(&snap, "approval") {
        if ar.data.s("target_kind") == "task" {
            chk!(
                s,
                integ_start >= ar.created_at,
                "integration started {integ_start} before task approval {} ({})",
                ar.id,
                ar.created_at
            );
        }
    }
    let ver_start = first_start(&act, "verify").expect("verify ran");
    for c in records_of(&snap, "candidate") {
        chk!(
            s,
            ver_start >= c.created_at,
            "verification started before candidate {} existed",
            c.id
        );
    }

    // ---- every job has recorded attempts and succeeded
    chk!(
        s,
        act.jobs.len() >= 9,
        "expected at least 9 jobs, got {}",
        act.jobs.len()
    );
    for j in &act.jobs {
        chk!(
            s,
            j.state.as_str() == "succeeded",
            "job {} ({}) is {}",
            j.id,
            j.kind,
            j.state
        );
        let mut ats: Vec<_> = act.attempts.iter().filter(|a| a.job_id == j.id).collect();
        ats.sort_by_key(|a| a.n);
        let Some(last) = ats.last() else {
            s.push(format!(
                "job {} ({}) has no recorded attempts",
                j.id, j.kind
            ));
            continue;
        };
        chk!(
            s,
            j.attempts > 0
                && last.state.as_str() == "succeeded"
                && !last.request_id.is_empty()
                && last.log.as_ref().is_some_and(|l| !l.sha256.is_empty())
                && !last.session_id.is_empty(),
            "job {} last attempt not fully recorded: {last:?}",
            j.id
        );
    }

    // ---- provider independence
    let arch = assignments_of(&act, Persona::Architect);
    let chal = assignments_of(&act, Persona::Challenger);
    assert!(
        arch.len() == 1 && chal.len() == 1,
        "want one architect and one challenger assignment, got {}/{}",
        arch.len(),
        chal.len()
    );
    chk!(
        s,
        arch[0].provider != chal[0].provider,
        "architect and challenger share provider {}",
        arch[0].provider
    );
    for tl in e.trace() {
        if tl.job == "challenge" {
            chk!(
                s,
                tl.provider != arch[0].provider,
                "the challenge job ran on the architect's provider {}",
                tl.provider
            );
        }
        if tl.job == "design" || tl.job == "plan_check" {
            chk!(
                s,
                tl.provider == arch[0].provider,
                "{} ran on {}, architect is {}",
                tl.job,
                tl.provider,
                arch[0].provider
            );
        }
    }
    let tasks = records_of(&snap, "task");
    assert_eq!(tasks.len(), 2, "want 2 tasks\n{}", e.diagnostics());
    let mut impl_prov = std::collections::HashMap::new();
    for tk in &tasks {
        let imp = act
            .assignments
            .iter()
            .find(|a| a.subject_id == tk.id && a.persona == Persona::Implementer);
        let rev = act
            .assignments
            .iter()
            .find(|a| a.subject_id == tk.id && a.persona == Persona::Reviewer);
        let (Some(imp), Some(rev)) = (imp, rev) else {
            panic!("task {} lacks implementer/reviewer assignment", tk.id);
        };
        chk!(
            s,
            imp.provider != rev.provider,
            "task {}: reviewer and implementer both on {}",
            tk.id,
            imp.provider
        );
        impl_prov.insert(tk.key.clone(), imp.provider.clone());
    }
    for tl in e.trace() {
        if tl.job == "review" {
            chk!(
                s,
                impl_prov.get(&tl.task_key) != Some(&tl.provider),
                "review of {} ran on its implementer's provider {}",
                tl.task_key,
                tl.provider
            );
        }
        if tl.job == "implement" {
            chk!(
                s,
                impl_prov.get(&tl.task_key) == Some(&tl.provider),
                "implement of {} ran on {}, assignment says {:?}",
                tl.task_key,
                tl.provider,
                impl_prov.get(&tl.task_key)
            );
        }
    }

    // ---- dependency ordering: t2 started only after t1 was approved, on top of t1's work
    let t1 = task_by_key(&snap, "t1-writer");
    let t2 = task_by_key(&snap, "t2-reader");
    let t1_approved = records_of(&snap, "approval")
        .into_iter()
        .filter(|a| {
            a.data["target"]["id"] == t1.id.as_str()
                && a.data.s("target_kind") == "task"
                && a.data.s("verdict") == "approve"
        })
        .map(|a| a.created_at)
        .next();
    let t1_approved = t1_approved.unwrap_or_else(|| panic!("no approval recorded for {}", t1.id));
    let kinds: std::collections::HashMap<&str, (&str, &str)> = act
        .jobs
        .iter()
        .map(|j| (j.id.as_str(), (j.kind.as_str(), j.subject_id.as_str())))
        .collect();
    let t2_start = act
        .attempts
        .iter()
        .filter(|at| kinds.get(at.job_id.as_str()) == Some(&("implement", t2.id.as_str())))
        .map(|at| at.started_at)
        .min();
    chk!(
        s,
        t2_start.is_some_and(|t| t >= t1_approved),
        "t2 implementation started {t2_start:?} before t1 was approved {t1_approved}"
    );
    for tl in e.trace_for("implement") {
        if tl.task_key == "t2-reader" {
            chk!(
                s,
                contains(&tl.tree, "src/writer.sh"),
                "t2's worktree did not contain its dependency's work: {:?}",
                tl.tree
            );
        }
    }

    // ---- tester ran in a fresh, new session
    let verify = e.trace_for("verify");
    assert_eq!(
        verify.len(),
        1,
        "want exactly one verification\n{}",
        e.diagnostics()
    );
    let seen: std::collections::HashSet<String> = e
        .trace()
        .into_iter()
        .filter(|t| t.job != "verify")
        .map(|t| t.session)
        .collect();
    chk!(
        s,
        !verify[0].resume && !verify[0].session.is_empty() && !seen.contains(&verify[0].session),
        "tester session not fresh: {:?}",
        verify[0]
    );
    chk!(
        s,
        !verify[0].leak,
        "the tester's prompt carried implementer/reviewer material"
    );
    chk!(
        s,
        verify[0].workdir.contains("verify-"),
        "tester did not run in a verification worktree: {}",
        verify[0].workdir
    );
    for tl in e.trace_for("review") {
        chk!(
            s,
            tl.workdir.contains("review-") && !(tl.resume && tl.round == 0),
            "unexpected review trace {tl:?}"
        );
    }
    for tl in e.trace_for("implement") {
        chk!(
            s,
            tl.workdir.contains("task-"),
            "implementer ran outside a task worktree: {}",
            tl.workdir
        );
    }

    // ---- the user's checkout is untouched; the work lives on accord/ branches
    let after = e.repo_state();
    chk!(
        s,
        before == after,
        "user checkout changed:\nbefore {before:?}\nafter  {after:?}"
    );
    chk!(
        s,
        after[1] == "main" && after[2].is_empty(),
        "branch={} status={:?}",
        after[1],
        after[2]
    );
    let branches = e.branches();
    for want in [
        format!("accord/{obj}/{}", t1.id),
        format!("accord/{obj}/{}", t2.id),
        format!("accord/{obj}/integration"),
    ] {
        chk!(
            s,
            contains_line(&branches, &want),
            "branch {want} missing; branches:\n{branches}"
        );
    }
    let cands = records_of(&snap, "candidate");
    assert_eq!(cands.len(), 1, "want one candidate\n{}", e.diagnostics());
    let cand = &cands[0].data;
    chk!(
        s,
        cand.s("branch").starts_with("accord/")
            && cands[0].state == "built"
            && cand.s("build_result") == "pass",
        "candidate: {cand} state={}",
        cands[0].state
    );
    let tip = e.git(&e.repo, &["rev-parse", cand.s("branch")]);
    chk!(
        s,
        tip == cand.s("commit"),
        "candidate branch {} is at {tip}, candidate commit is {}",
        cand.s("branch"),
        cand.s("commit")
    );
    let commit = cand.s("commit").to_owned();
    chk!(
        s,
        !e.in_commit(&commit, "SCRIBBLE.txt"),
        "a reviewer's/tester's scratch file reached the candidate"
    );
    for tk in &tasks {
        let c = tk.data.s("candidate_commit");
        chk!(
            s,
            !c.is_empty() && !e.in_commit(c, "SCRIBBLE.txt"),
            "scratch file reached task {} (commit {c:?})",
            tk.key
        );
    }
    for f in ["src/writer.sh", "src/reader.sh"] {
        chk!(s, e.in_commit(&commit, f), "candidate lacks {f}");
        chk!(s, !e.in_commit("main", f), "{f} leaked onto main");
    }
    chk!(
        s,
        cand.a("tasks").len() == 2,
        "candidate tasks: {:?}",
        cand.a("tasks")
    );

    // ---- the six board views
    let design = e.view("design");
    chk!(
        s,
        !design["brief"].is_null()
            && design.a("sections").len() >= 2
            && design.b("has_approved_current_design")
            && !design.s("approved_baseline_id").is_empty(),
        "design view: {design}"
    );
    let decisions = e.view("decisions");
    let mut personas: std::collections::BTreeMap<String, usize> = Default::default();
    for d in decisions.a("approvals") {
        *personas
            .entry(format!(
                "{}/{}/{}",
                d.s("persona"),
                d.s("target_kind"),
                d.s("verdict")
            ))
            .or_default() += 1;
        chk!(
            s,
            !d.s("rationale").is_empty(),
            "approval {} has no rationale",
            d.s("approval_id")
        );
    }
    for want in [
        "challenger/baseline/approve",
        "architect/plan/approve",
        "reviewer/task/approve",
    ] {
        chk!(
            s,
            personas.get(want).copied().unwrap_or(0) > 0,
            "decisions view lacks {want}: {personas:?}"
        );
    }
    chk!(
        s,
        personas.get("reviewer/task/approve") == Some(&2),
        "want two reviewer approvals, got {personas:?}"
    );
    let wv = e.work();
    chk!(
        s,
        wv["plan"].b("approved")
            && wv.a("tasks").len() == 2
            && !wv.s("current_candidate_id").is_empty()
            && wv.a("candidates").len() == 1,
        "work view: {wv}"
    );
    for tk in wv.a("tasks") {
        chk!(
            s,
            tk.b("approved")
                && tk.s("state") == "approved"
                && !tk["implementer"].is_null()
                && !tk["reviewer"].is_null()
                && tk.a("jobs").len() >= 2,
            "work view task {tk}"
        );
    }
    let fv = e.view("findings");
    chk!(
        s,
        fv.n("blocking_open") == 0 && fv.a("groups").is_empty(),
        "findings view should be empty: {fv}"
    );

    // ---- acceptance: every criterion satisfied with full evidence
    let acc = e.acceptance();
    assert!(
        acc.s("readiness") == "ready"
            && acc.a("gaps").is_empty()
            && acc.a("criteria").len() == 3
            && acc.s("current_candidate_id") == cands[0].id,
        "acceptance view: {acc}"
    );
    let mut log_sha = String::new();
    for c in acc.a("criteria") {
        let ev = &c["evidence"];
        if c.s("status") != "satisfied" || ev.is_null() {
            s.push(format!(
                "criterion {}: status {} evidence {ev}",
                c.s("criterion_id"),
                c.s("status")
            ));
            continue;
        }
        chk!(
            s,
            ev.s("result") == "pass"
                && ev.b("current")
                && ev.s("candidate_id") == cands[0].id
                && ev.s("candidate_commit") == commit
                && !ev.s("environment").is_empty()
                && !ev.s("procedure").is_empty()
                && !ev.a("artifacts").is_empty()
                && ev.n("criterion_rev") == c.n("rev"),
            "criterion {} evidence incomplete: {ev}",
            c.s("criterion_id")
        );
        if let Some(a) = ev.a("artifacts").first() {
            log_sha = a.s("sha256").to_owned();
            let body = e.must_cli(&["artifact", "get", &log_sha]);
            chk!(
                s,
                body.contains("exit status 0"),
                "evidence artifact does not hold the check's output: {body:.200}"
            );
        }
    }
    chk!(s, !log_sha.is_empty(), "no evidence artifact");

    // ---- the worker log is kept per attempt, and holds no token
    let some_log = act
        .attempts
        .iter()
        .find_map(|a| a.log.as_ref().map(|l| l.sha256.clone()))
        .expect("an attempt log");
    let log_out = e.must_cli(&["artifact", "get", &some_log]);
    chk!(
        s,
        log_out.contains("\"session_id\"") && log_out.contains("\"final\""),
        "worker log artifact looks wrong: {log_out:.300}"
    );
    for a in &act.attempts {
        if let Some(l) = &a.log {
            let body = e.must_cli(&["artifact", "get", &l.sha256]);
            for (name, tok) in e.stashed_tokens() {
                chk!(
                    s,
                    !body.contains(&tok),
                    "attempt log {} leaks a token ({name})",
                    a.id
                );
            }
            chk!(
                s,
                !body.to_lowercase().contains("bearer"),
                "attempt log {} mentions a bearer token",
                a.id
            );
        }
    }
    let _: &Value = &Value::Null;
    s.finish(&e);
}
