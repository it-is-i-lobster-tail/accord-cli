// Follow explicit links in the recorded data, in either direction.
export function references(e, job) {
  const d = e.data || {};
  const ids = [d.target, d.parent, d.decision, d.decision_id, d.redirected_to, ...(d.manager?.based_on || []),
    d.ticket?.insist, d.task_id, d.candidate_id, d.question_id, d.corrective_task_id, d.subject_id,
    d.dispute?.subject, d.baseline, d.brief, d.criterion, e.payload?.subject_id];
  for (const key of ['refs', 'based_on', 'blocks', 'criteria', 'tasks', 'sections', 'merges', 'deps']) {
    if (Array.isArray(d[key])) ids.push(...d[key]);
  }
  if (job?.handoff && e.type === 'job.queued') {
    const m = job.handoff;
    for (const [id, rev] of Object.entries(m.guidance_revisions || {})) ids.push({ id, rev });
    ids.push(m.task?.source, m.brief, m.plan_decision, ...(m.sections || []), ...(m.criteria || []),
      ...(m.inputs || []).map(i => i.source), ...(m.dependencies || []).map(i => i.source));
  }
  for (const stamp of d.supplied_revision || []) {
    const pin = /:([^:@]+)@(\d+)$/.exec(stamp);
    if (pin) ids.push({ id: pin[1], rev: Number(pin[2]) });
  }
  for (const key of ['submitted', 'service']) ids.push(...Object.keys(d[key] || {}));
  if (e.type === 'job.queued') {
    ids.push({ id: e.record_id, rev: e.record_rev }, ...(job?.requests || []));
  }
  return ids.filter(Boolean);
}

// Build once from the complete ordered log, before filtering or paginating.
// Walk each direction separately. Sharing an ancestor does not make another
// branch a consequence of the selected event.
export function communicationGraph(entries) {
  const parents = new Map();
  const children = new Map();
  const latest = new Map();
  const revisions = new Map();
  const jobs = new Map();
  const reports = new Map();
  const followups = new Map();
  function add(map, key, value) {
    if (!map.has(key)) map.set(key, new Set());
    map.get(key).add(value);
  }
  function link(from, to) {
    if (from == null || from >= to) return;
    add(parents, to, from);
    add(children, from, to);
  }

  for (const { e, refs, reportedJob } of entries) {
    const { seq, record_id: id, record_rev: rev, request_id: request } = e;
    const d = e.data || {};
    const kind = e.payload?.kind;
    for (const ref of refs) {
      const key = ref.id || ref;
      if (key === e.objective_id) continue;
      link(ref.rev ? revisions.get(key + '@' + ref.rev) : latest.get(key), seq);
    }
    if (e.data) {
      link(latest.get(id), seq);
      for (const prior of followups.get(id) || []) link(prior, seq);
      followups.delete(id);
      revisions.set(id + '@' + rev, seq);
      latest.set(id, seq);
      // A nested consult returns to its parent. A ruling, a review or a
      // redirected ticket can be recorded before its resulting revision.
      if (d.parent && (d.answer || d.ruling)) add(followups, d.parent, seq);
      if (kind === 'approval' && e.payload.state === 'recorded' && latest.has(d.target.id) &&
          latest.get(d.target.id) === revisions.get(d.target.id + '@' + d.target.rev)) {
        add(followups, d.target.id, seq);
      }
      for (const next of [d.redirected_to, d.decision, d.corrective_task_id, d.question_id]) {
        if (next && !latest.has(next)) add(followups, next, seq);
      }
      if (request) add(reports, request, seq);
    }
    if (e.type === 'report.accepted') {
      for (const prior of reports.get(request) || []) link(prior, seq);
      reports.delete(request);
    }
    // Dispatch, execution and the records returned by a job. A ticket's
    // answer is an input to the resumed job, including its terminal report.
    const job = e.payload?.job_id;
    for (const key of [job, reportedJob, d.job_id, d.ticket?.job_id, d.manager?.job_id]) {
      if (!key) continue;
      for (const prior of jobs.get(key) || []) link(prior, seq);
    }
    if (job) jobs.set(job, new Set([seq]));
    if (d.ticket?.job_id && (d.answer || d.ruling)) add(jobs, d.ticket.job_id, seq);
  }
  function walk(edges, start) {
    const found = new Set();
    const queue = [start];
    while (queue.length) {
      for (const seq of edges.get(queue.pop()) || []) {
        if (found.has(seq)) continue;
        found.add(seq);
        queue.push(seq);
      }
    }
    return found;
  }
  return seq => ({ seq, before: walk(parents, seq), after: walk(children, seq) });
}
