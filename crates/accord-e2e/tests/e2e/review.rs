//! The independent review loop.

use crate::chk;
use crate::harness::*;
use crate::kv::*;

/// The reviewer challenges the first candidate, the implementer fixes it in the
/// same assignment and (resumed) session, the same reviewer approves the new
/// commit.
#[test]
fn independent_review_loop() {
    let mut sc = kv_scenario();
    sc.review_verdicts.insert(
        "t1-writer".into(),
        vec!["challenge".into(), "approve".into()],
    );
    sc.implement
        .get_mut("t1-writer")
        .expect("t1")
        .push(impl_fix());
    let mut e = new_env(sc);
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();

    let act = e.activity();
    let snap = e.snapshot();
    let t1 = records_of(&snap, "task")
        .into_iter()
        .find(|t| t.key == "t1-writer")
        .expect("t1");
    chk!(
        s,
        t1.data.n("review_cycles") == 1 && t1.state == "approved",
        "t1: state={} review_cycles={}",
        t1.state,
        t1.data.n("review_cycles")
    );

    // Persisted roles: exactly one implementer and one reviewer assignment for the task.
    let impls: Vec<_> = act
        .assignments
        .iter()
        .filter(|a| a.subject_id == t1.id && a.persona.as_str() == "implementer")
        .collect();
    let revs: Vec<_> = act
        .assignments
        .iter()
        .filter(|a| a.subject_id == t1.id && a.persona.as_str() == "reviewer")
        .collect();
    assert!(
        impls.len() == 1 && revs.len() == 1,
        "want one implementer and one reviewer assignment for the task, got {}/{}",
        impls.len(),
        revs.len()
    );
    chk!(
        s,
        impls[0].provider != revs[0].provider,
        "implementer and reviewer share provider {}",
        impls[0].provider
    );
    // Every job of the task used those same assignments, in every cycle.
    let (mut n_impl, mut n_rev) = (0, 0);
    for j in act.jobs.iter().filter(|j| j.subject_id == t1.id) {
        let want = if j.kind.as_str() == "review" {
            &revs[0].id
        } else {
            &impls[0].id
        };
        chk!(
            s,
            &j.assignment_id == want,
            "job {} ({} round {}) used assignment {}, want {want}",
            j.id,
            j.kind,
            j.round,
            j.assignment_id
        );
        match j.kind.as_str() {
            "implement" => n_impl += 1,
            "review" => n_rev += 1,
            _ => {}
        }
    }
    chk!(
        s,
        n_impl == 2 && n_rev == 2,
        "t1 jobs: {n_impl} implement + {n_rev} review (want 2 + 2)"
    );

    // The fixing implementer resumed the very same session with the feedback in its prompt.
    let impl_runs: Vec<_> = e
        .trace_for("implement")
        .into_iter()
        .filter(|t| t.task_key == "t1-writer")
        .collect();
    assert_eq!(impl_runs.len(), 2, "t1 implement runs");
    let (first, second) = (&impl_runs[0], &impl_runs[1]);
    chk!(
        s,
        !first.resume
            && second.resume
            && first.session == second.session
            && !first.session.is_empty(),
        "implementer sessions: first={first:?} second={second:?}"
    );
    chk!(
        s,
        !first.feedback && second.feedback,
        "only the second run should see review feedback: {} {}",
        first.feedback,
        second.feedback
    );
    chk!(
        s,
        first.workdir == second.workdir,
        "fix happened in a different worktree: {} vs {}",
        first.workdir,
        second.workdir
    );
    // The reviewer judged two distinct commits, with the persisted assignment.
    let mut verdicts = Vec::new();
    for tl in e
        .trace_for("review")
        .into_iter()
        .filter(|t| t.task_key == "t1-writer")
    {
        verdicts.push(tl.verdict.clone());
        chk!(
            s,
            tl.provider == revs[0].provider,
            "review ran on {}, assignment says {}",
            tl.provider,
            revs[0].provider
        );
    }
    chk!(
        s,
        verdicts.join(",") == "challenge,approve",
        "review verdicts: {verdicts:?}"
    );

    // Approvals are bound to exact commits: challenge on commit 1, approve on commit 2.
    let (mut ch_commit, mut ap_commit) = (String::new(), String::new());
    for ar in records_of(&snap, "approval") {
        if ar.data["target"].s("id") != t1.id {
            continue;
        }
        chk!(
            s,
            ar.data.s("assignment_id") == revs[0].id,
            "approval {} by assignment {}, want {}",
            ar.id,
            ar.data.s("assignment_id"),
            revs[0].id
        );
        if ar.data.s("verdict") == "challenge" {
            ch_commit = ar.data.s("candidate_commit").to_owned();
        } else {
            ap_commit = ar.data.s("candidate_commit").to_owned();
        }
    }
    chk!(
        s,
        !ch_commit.is_empty()
            && !ap_commit.is_empty()
            && ch_commit != ap_commit
            && ap_commit == t1.data.s("candidate_commit"),
        "approval commits: challenge={ch_commit} approve={ap_commit} task candidate={}",
        t1.data.s("candidate_commit")
    );
    let dec = e.view("decisions");
    let mut saw = false;
    for d in dec.a("approvals") {
        if d.s("target_kind") == "task"
            && d["target"].s("id") == t1.id
            && d.s("verdict") == "challenge"
        {
            saw = true;
            chk!(
                s,
                !d.b("current")
                    && d.s("candidate_commit") == ch_commit
                    && !d.a("conditions").is_empty(),
                "challenge item: {d}"
            );
        }
    }
    chk!(s, saw, "review challenge missing from the decisions view");
    // The integrated candidate contains the fixed commit only.
    let cands = records_of(&snap, "candidate");
    assert_eq!(cands.len(), 1, "candidates");
    for tc in cands[0].data.a("tasks") {
        if tc.s("task_id") == t1.id {
            chk!(
                s,
                tc.s("commit") == ap_commit,
                "candidate integrates {}, not the approved {ap_commit}",
                tc.s("commit")
            );
        }
    }
    for tk in e.work().a("tasks") {
        if tk.s("key") == "t1-writer" {
            chk!(
                s,
                tk.s("review_cycles") == "1/4",
                "work view review cycles {:?}",
                tk.s("review_cycles")
            );
        }
    }
    s.finish(&e);
}
