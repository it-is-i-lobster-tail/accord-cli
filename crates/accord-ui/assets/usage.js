import { references, communicationGraph } from './trace.js';
// Activity follows the event sequence. A later edit must never rewrite what
// an earlier reviewer saw or turn a reopened approval into a second vote.
import { connections, laneDiagram } from './lanes.js';
import { api } from './api.js';
import { h, clear, button, badge, emptyState, errorState, relativeTime, absoluteTime } from './dom.js';
import { pageHead, loading } from './app.js';

const words = s => String(s || '').replace(/[._]/g, ' ');
const money = n => !n ? 'No USD cost recorded' : 'Provider cost ' + (n < 0.01 ? '<$0.01' : '$' + n.toFixed(2));
const search = label => h('input', { class: 'input', type: 'search', placeholder: label, 'aria-label': label });
const text = value => typeof value === 'string' ? value : JSON.stringify(value, null, 2);
const ref = id => id?.slice(-6);
const name = agent => agent.agent || words(agent.persona);

export function usagePage(main, params) {
  const pane = h('section', { class: 'detail-pane', 'aria-label': 'Objective activity' });
  const sidebar = h('div', { class: 'master-pane' });
  const layout = h('div', { class: 'master-detail usage' }, sidebar, pane);
  let selected = params.get('objective');
  let generation = 0;
  clear(main).append(pageHead('Usage history', 'Communication timeline by phase',
    button('Refresh', load)), layout);

  async function load() {
    const mine = ++generation;
    clear(sidebar).append(loading());
    clear(pane);
    try {
      const objectives = await api.usage();
      if (mine !== generation) return;
      if (!objectives.length) {
        clear(sidebar).append(h('p', { class: 'hint', text: 'No objectives' }));
        pane.append(emptyState('No activity yet', 'Create an objective with Accord to start recording activity.'));
        return;
      }
      const filter = search('Find an objective');
      const list = h('ul', { class: 'commit-list', 'aria-label': 'Objectives' });
      clear(sidebar).append(filter, list);
      function draw() {
        clear(list);
        for (const o of objectives) {
          if (![o.title, o.id, o.plan, o.state].join(' ').toLowerCase().includes(filter.value.trim().toLowerCase())) continue;
          const href = '#/usage?' + new URLSearchParams({ objective: o.id });
          list.append(h('li', {}, h('a', { class: 'commit', href, title: o.id,
            'aria-current': o.id === selected ? 'true' : null,
            on: { click(e) {
              if (e.ctrlKey || e.metaKey || e.shiftKey) return;
              e.preventDefault();
              history.replaceState(null, '', href);
              selected = o.id;
              draw();
              show(o);
            } } },
          h('span', { class: 'commit-msg', text: o.title || o.id }),
          h('span', { class: 'commit-meta' }, badge(words(o.state)), o.plan,
            h('time', { title: absoluteTime(o.updated), text: relativeTime(o.updated) })))));
        }
        if (!list.childElementCount) list.append(h('li', { class: 'hint', text: 'No matching objectives' }));
      }
      filter.addEventListener('input', draw);
      const objective = objectives.find(o => o.id === selected) || objectives[0];
      selected = objective.id;
      draw();
      show(objective);
    } catch (err) {
      if (mine === generation) clear(sidebar).append(errorState('Could not load objectives', err, load));
    }
  }

  async function show(o) {
    const mine = ++generation;
    clear(pane).append(loading('Loading activity…'));
    try {
      const snapshot = await api.usage(o.id, 0);
      let page = snapshot;
      while (mine === generation && page.more) {
        clear(pane).append(loading(`Loaded ${snapshot.events.length} events…`));
        page = await api.usage(o.id, snapshot.events.at(-1).seq);
        snapshot.events.push(...page.events);
      }
      if (mine === generation) timeline(clear(pane), o, snapshot);
    } catch (err) {
      if (mine === generation) clear(pane).append(errorState('Could not load activity', err, () => show(o)));
    }
  }
  load();
  return { destroy() { generation++; } };
}

function describe(event, actor, job) {
  const d = event.data || {};
  const p = event.payload || {};
  const kind = event.data ? p.kind : event.type;
  let label = words(kind);
  let route = actor(event.actor);
  let tone = 'neutral';
  let group = 'Records';
  const lines = [];
  function line(key, value) {
    if (value != null && value !== '') lines.push([key, text(value)]);
  }
  if (kind === 'approval') {
    group = 'Reviews';
    const reopened = p.state === 'reopened';
    label = reopened ? 'Reopened' : d.verdict === 'approve' ? 'Approved' : 'Challenged';
    tone = reopened ? 'warn' : d.verdict === 'approve' ? 'success' : 'danger';
    route += ` → ${words(d.target_kind)} · v${d.target.rev}`;
    line(reopened ? 'Previous verdict' : '', reopened ? words(d.verdict) : d.rationale);
    if (d.conditions?.length) line('Conditions', d.conditions.join('\n'));
    line('Commit', d.candidate_commit);
  } else if (['consultation', 'question', 'manager_request'].includes(kind)) {
    group = d.dispute ? 'Reviews' : 'Conversation';
    const from = actor(d.asker || d.source || (kind === 'manager_request' && d.trigger === 'ask' ? 'user' : event.actor));
    const to = d.target || (kind === 'manager_request' ? 'manager' : 'inbox');
    route = d.answer || d.ruling ? `${actor(d.answered_by || event.actor)} → ${from}` : `${from} → ${to}`;
    label = d.ruling ? 'Ruling' : d.dispute ? 'Dispute' : d.answer ? 'Reply' : words(d.trigger || kind);
    tone = d.dispute && !d.ruling ? 'danger' : 'accent';
    line(d.answer ? 'In reply to' : 'Question', d.question || d.title);
    line('Context', d.context);
    line('Recommendation', d.recommendation);
    line('Author', d.dispute?.author_position);
    line('Checker', d.dispute?.checker_position);
    line('Ruling', words(d.ruling));
    line('Answer', d.answer?.text || d.answer?.option_key || d.answer);
    if (d.data) line('Shared data', d.data);
    line('Failure', d.failure);
    if (d.chain?.length) line('Path', d.chain.join(' → '));
  } else if (kind === 'report.accepted' && p.note) {
    group = 'Conversation';
    label = 'Report';
    line('', p.note);
  } else if (kind === 'manager_note') {
    group = 'Conversation';
    label = words(d.kind);
    route = 'manager' + (d.target ? ' → ' + d.target : '');
    line('', d.text);
  } else if (kind === 'finding' || kind === 'decision') {
    group = 'Reviews';
    tone = d.severity === 'blocking' ? 'danger' : 'warn';
    line('', d.title || d.plan);
    line('', d.detail || d.rationale);
    line('Resolution', d.resolution);
  } else if (job || kind === 'assignment.created') {
    group = 'Handoffs';
    const agent = actor(job?.assignment_id || p.assignment_id);
    route = event.type === 'job.queued' ? `${route} → ${agent}` : agent;
    line('', [words(job?.kind || p.kind), p.round && 'round ' + p.round, p.reason || p.why].filter(Boolean).join(' · '));
    if (kind === 'job.queued' && job?.handoff?.inputs?.length) {
      line('Stored inputs', job.handoff.inputs.map(i => i.path + ' ← ' + ref(i.source?.id) + ' v' + i.source?.rev).join('\n'));
    }
  } else {
    if (['output', 'published'].includes(kind)) group = 'Handoffs';
    line('', d.title || d.phase_id || d.phase);
    line('', d.summary || d.description || d.text || d.rationale || d.status_reason || p.reason);
    if (d.round) line('Round', d.round);
    if (kind === 'evidence') {
      line('Procedure', d.procedure);
      line(words(d.result), d.details || d.command || words(d.result));
    }
    line('', d.body);
    if (kind === 'published') {
      line('Submitted', d.submitted);
      line('Supplied', d.supplied);
      line('Service', d.service);
    }
  }
  return { group, label, tone, route, lines };
}

// Resolve the plan active at the time, including renamed built-in phases.
// A consultation carries its own endpoints, even while another phase runs.
function phaseTracker(jobs) {
  const kinds = { planning: 'breakdown', implementation: 'implement', integration: 'integrate', verification: 'verify' };
  const requests = new Map();
  const records = new Map();
  let plan = new Map();
  let active = 'Unassigned';
  return e => {
    const d = e.data || {};
    const p = e.payload || {};
    if (e.data && p.kind === 'objective') {
      plan = new Map((d.phases || []).map(item => [item.kind, item.id]));
      active = d.phase_id || plan.get(kinds[d.phase] || d.phase) || d.phase || active;
    }
    const job = jobs.get(p.job_id || d.ticket?.job_id);
    const assigned = job?.phase || job?.handoff?.phase || plan.get(job?.phase_kind);
    if (e.type === 'job.started' && e.request_id && assigned) requests.set(e.request_id, assigned);
    // Tasks are often drafted during planning, then worked in a later phase.
    if (assigned && e.type === 'job.queued' && e.record_id && e.record_id !== e.objective_id) {
      records.set(e.record_id, assigned);
    }
    const phase = d.phase_id || (p.kind !== 'objective' && d.phase) || d.dispute?.phase ||
      d.asker_phase || assigned || requests.get(e.request_id) || records.get(d.target?.id) ||
      (p.kind !== 'objective' && records.get(e.record_id)) || active;
    if (e.data && p.kind !== 'objective') records.set(e.record_id, phase);
    if (p.kind === 'consultation' && d.target && d.target !== 'manager' && d.target !== phase) {
      return d.answer || d.ruling ? [d.target, phase] : [phase, d.target];
    }
    return [phase];
  };
}

function communication(e, group) {
  if (group === 'Reviews' || group === 'Conversation') return true;
  if (!e.data) return e.type === 'job.queued' || e.type === 'escalated';
  if (e.payload.kind === 'objective') return e.record_rev === 1;
  if (e.payload.kind === 'task' && e.actor === 'coordinator' && e.record_rev > 1) return false;
  return true;
}

// Use the same hue on the timeline rail, phase tags and filter controls.
// Only generated numbers reach CSS, never agent-provided strings.
function phaseColors(phases) {
  const hues = new Map(Object.entries({
    research: 205, design: 251, breakdown: 313, implement: 38, integrate: 355, verify: 170,
    selecting: 280, acceptance: 98, done: 140, Unassigned: 220,
  }));
  for (const phase of phases) {
    if (hues.has(phase)) continue;
    // Keep custom IDs stable between runs and apart from neighboring hues.
    let hue = Array.from(phase).reduce((n, c) => (n * 31 + c.codePointAt(0)) % 360, 0);
    const used = new Set(hues.values());
    for (let i = 0; i < 360 && used.has(hue); i++) hue = (hue + 137) % 360;
    hues.set(phase, hue);
  }
  return (node, phase) => {
    node.style.setProperty('--phase-hue', String(hues.get(phase)));
    return node;
  };
}

function timeline(pane, o, snapshot) {
  const { agents, jobs, events, attempts, cost } = snapshot;
  const assignments = new Map(agents.map(a => [a.id, a]));
  const byJob = new Map(jobs.map(j => [j.id, j]));
  function actor(raw) {
    const a = assignments.get(raw?.split(':').at(-1));
    return a ? name(a) : raw;
  }
  const labels = new Map(jobs.map(j => [j.id, words(j.kind)]));
  const phasesFor = phaseTracker(byJob);
  const endpointsFor = connections(events, assignments, byJob);
  const threads = new Map();
  const reports = new Map();
  for (const e of events) {
    if (e.type === 'job.started' && e.request_id) reports.set(e.request_id, e.payload?.job_id);
    if (['consultation', 'question', 'manager_request'].includes(e.payload?.kind) && e.data) {
      if (!threads.has(e.record_id)) threads.set(e.record_id, new Set());
      const people = threads.get(e.record_id);
      for (const raw of [e.actor, e.data.asker, e.data.source, e.data.answered_by]) {
        if (raw) people.add(raw.split(':').at(-1));
      }
    }
  }
  const entries = events.map(e => {
    const job = byJob.get(e.payload?.job_id);
    if (e.data) labels.set(e.record_id, words(e.payload.kind));
    const info = describe(e, actor, job);
    const refs = references(e, job);
    const ids = new Set([e.record_id, job?.id, e.data?.job_id, e.data?.ticket?.job_id,
      ...refs.map(v => v.id || v)].filter(v => typeof v === 'string' && v));
    const reportedJob = reports.get(e.request_id);
    if (reportedJob) ids.add(reportedJob);
    const endpoints = endpointsFor(e, job);
    const participants = new Set([...endpoints, e.actor?.split(':').at(-1), e.payload?.assignment_id,
      e.data?.assignment_id, job?.assignment_id, byJob.get(reportedJob)?.assignment_id,
      ...(threads.get(e.record_id) || [])]);
    const phases = phasesFor(e);
    const raw = JSON.stringify(e);
    return { e, job, ids, refs, reportedJob, endpoints, participants, phases, ...info, index: [raw, ...endpoints.map(actor), ...phases, info.route, info.label].join(' ').toLowerCase() };
  });
  // Preserve left-to-right order even if a filter hides the initial question.
  const order = [...new Set(entries.flatMap(item => item.endpoints).filter(Boolean))];
  const phases = [...new Set(entries.flatMap(x => x.phases))];
  const color = phaseColors(phases);
  let chosen = '';
  const legend = h('div', { class: 'usage-row phase-filters', role: 'group', 'aria-label': 'Filter by phase' });
  for (const phase of ['', ...phases]) {
    const control = h('button', { type: 'button', class: 'phase-filter', text: phase || 'All phases',
      'aria-pressed': String(!phase), on: { click() {
        chosen = chosen === phase ? '' : phase;
        draw();
      } } });
    legend.append(phase ? color(control, phase) : control);
  }
  const query = search('Search activity');
  const group = h('select', { class: 'input select', 'aria-label': 'Activity type' },
    ['Communication', 'All activity', 'Conversation', 'Reviews', 'Approved', 'Challenged', 'Handoffs', 'Records'].map(g => h('option', { text: g })));
  const participant = h('select', { class: 'input select', 'aria-label': 'Agent' }, h('option', { value: '', text: 'All agents' }),
    agents.map(a => h('option', { value: a.id, text: name(a) + ' · ' + ref(a.id) })));
  const status = h('div', { class: 'usage-row hint', 'aria-live': 'polite' });
  const feed = h('ol', { class: 'activity-list', 'aria-label': 'Timeline' });
  let lanes = true;
  const modes = h('div', { class: 'segmented', role: 'group', 'aria-label': 'Timeline layout' },
    ['Agent lanes', 'List'].map((title, i) => h('button', {
      type: 'button', class: 'seg', text: title, 'aria-pressed': String(!i),
      on: { click() { lanes = !i; draw(); } },
    })));
  const controls = h('div', { class: 'usage-row usage-controls' }, query, group, participant);
  const reviews = entries.filter(x => x.e.data && x.e.payload.kind === 'approval' && x.e.record_rev === 1);
  const approved = reviews.filter(x => x.e.data.verdict === 'approve').length;
  pane.append(h('div', { class: 'usage-summary' },
    h('h2', { text: o.title || o.id }),
    h('div', { class: 'commit-meta' }, h('span', { class: 'mono', text: o.id }), [o.phase_id || words(o.phase), o.plan].filter(Boolean).join(' · '), badge(words(o.state))),
    h('div', { class: 'usage-row' }, badge(approved + ' approved', 'success'), badge((reviews.length - approved) + ' challenged', 'danger'),
      `${attempts} attempts · ${money(cost)}`),
    h('p', { class: 'hint', text: 'Only provider-reported costs are included. Codex does not report USD costs.' }),
    agents.length ? h('details', {}, h('summary', { text: `Agent assignments (${agents.length})` }),
      agents.map(a => h('div', { class: 'usage-row' }, h('strong', { text: name(a) }), [ref(a.id), a.provider, a.model, a.attempts + ' attempts', money(a.cost)].filter(Boolean).join(' · ')))) : null),
  legend, controls, h('div', { class: 'usage-row lane-toolbar' }, modes, status),
  h('div', { class: 'timeline-window' }, feed));

  const traceFor = communicationGraph(entries);
  let focus = '';
  let trace = null;
  let limit = 60;
  function selectMessage(seq, node) {
    const top = node.getBoundingClientRect().top;
    const left = pane.scrollLeft;
    const innerLeft = feed.parentElement.scrollLeft;
    trace = trace?.seq === seq ? null : traceFor(seq);
    renderTimeline();
    pane.scrollLeft = left;
    feed.parentElement.scrollLeft = innerLeft;
    const target = feed.querySelector(`[data-seq="${seq}"] .lane-summary`);
    if (!target) return;
    target.focus({ preventScroll: true });
    const scroller = feed.parentElement.scrollHeight > feed.parentElement.clientHeight ? feed.parentElement : pane;
    scroller.scrollTop += target.getBoundingClientRect().top - top;
  }
  feed.addEventListener('click', event => {
    const summary = event.target.closest('.lane-summary');
    if (!summary) return;
    event.preventDefault();
    selectMessage(Number(summary.closest('.lane-event').dataset.seq), summary);
  });
  feed.addEventListener('keydown', event => {
    if (event.key === 'Escape' && trace) {
      event.preventDefault();
      selectMessage(trace.seq, feed.querySelector('[data-chain="selected"] .lane-summary'));
    }
  });
  function reset(id = '') {
    focus = id;
    query.value = participant.value = '';
    chosen = '';
    group.selectedIndex = id ? 1 : 0;
    draw();
    query.focus();
    pane.scrollTop = 0;
  }
  function card(item, tag = 'li') {
    const { e, job, ids, label, tone, route, lines, phases } = item;
    const p = e.payload || {};
    const details = h('details', {}, h('summary', { text: 'Event details' }));
    details.addEventListener('toggle', () => {
      if (details.open && !details.querySelector('pre')) {
        details.append(h('pre', { text: text(e) }));
        if (job?.handoff) details.append(h('strong', { text: 'Stored job handoff' }), h('pre', { text: text(job.handoff) }));
      }
    });
    const date = new Date(e.at);
    const tags = phases.map((phase, i) => [
      i ? '→' : null, color(h('span', { class: 'phase-tag', text: phase }), phase),
    ]);
    return color(h(tag, { class: 'activity-item' },
      h('time', { datetime: e.at, title: absoluteTime(e.at) },
        h('strong', { text: date.toLocaleTimeString([], { hour12: false }) }),
        h('span', { text: '#' + e.seq })),
      h('div', { class: 'usage-row activity-head' }, h('strong', { text: route }), badge(label, tone),
        h('div', { class: 'usage-row phase-route' }, tags)),
      lines.map(([key, value]) => h('p', {}, key ? h('strong', { text: key + '  ' }) : null, value)),
      h('div', { class: 'usage-row hint' },
        e.data ? `${words(p.state)} · v${e.record_rev}` : null,
        [...ids].filter(id => labels.has(id)).map(id => button(
          `${labels.get(id)} · ${ref(id)}${e.data?.target?.id === id ? ' v' + e.data.target.rev : ''}`,
          () => reset(id), { small: true, title: 'Trace related activity for ' + id })), details)), phases[0]);
  }
  function draw() {
    trace = null;
    limit = 60;
    renderTimeline();
  }
  function renderTimeline() {
    [...legend.children].forEach((control, i) => control.setAttribute('aria-pressed', String(chosen === (phases[i - 1] || ''))));
    const term = query.value.trim().toLowerCase();
    const chain = new Map();
    if (trace) {
      chain.set(trace.seq, 'selected');
      for (const seq of trace.before) chain.set(seq, 'before');
      for (const seq of trace.after) chain.set(seq, 'after');
    }
    const filtered = entries.filter(x => (!focus || x.ids.has(focus))
      && (!chosen || x.phases.includes(chosen))
      && (group.selectedIndex === 0 ? communication(x.e, x.group) :
        group.value === 'All activity' || x.group === group.value || x.label === group.value)
      && (!participant.value || x.participants.has(participant.value))
      && x.index.includes(term));
    // Trace through all pages and hidden phases, keeping the usual context.
    const context = trace && new Set(filtered.slice(0, limit));
    const matches = trace ? entries.filter(x => context.has(x) || chain.has(x.e.seq)) : filtered;
    clear(status);
    if (!trace) status.append(`${matches.length} of ${events.length} events`);
    if (trace) {
      status.append(h('strong', { text: `#${trace.seq} · ${trace.before.size} upstream · ${trace.after.size} downstream` }),
        button('Clear trace', () => {
          trace = null;
          renderTimeline();
        }, { small: true }));
    } else if (focus) status.append('Tracing ' + focus);
    if (focus || chosen || term || group.selectedIndex || participant.value) status.append(button('Clear filters', () => reset(), { small: true, variant: 'ghost' }));
    clear(feed);
    for (const [i, control] of [...modes.children].entries()) control.setAttribute('aria-pressed', String(lanes === !i));
    const diagram = lanes && matches.length ? laneDiagram(matches, order, assignments, actor, color, card) : null;
    feed.className = diagram ? 'lane-diagram' : 'activity-list';
    pane.scrollLeft = feed.parentElement.scrollLeft = 0;
    if (diagram) {
      feed.style.setProperty('--lanes', diagram.count);
      feed.append(diagram.header);
    }
    let count = 0;
    let day;
    function more() {
      const batch = trace ? matches : matches.slice(count, limit);
      for (const item of batch) {
        const nextDay = new Date(item.e.at).toLocaleDateString([], { dateStyle: 'long' });
        if (day !== nextDay) feed.append(h('li', { class: 'activity-day', text: nextDay }));
        day = nextDay;
        const row = diagram ? diagram.row(item) : card(item);
        const seq = item.e.seq;
        row.dataset.seq = seq;
        if (trace) {
          const role = chain.get(seq) || 'other';
          row.dataset.chain = role;
          const time = row.querySelector('time');
          if (role !== 'other') time.append(h('span', { class: 'chain-tag',
            text: { before: 'Upstream', after: 'Downstream', selected: 'Selected' }[role] }));
          if (role === 'selected') row.querySelector('details').open = true;
        }
        feed.append(row);
      }
      count += batch.length;
      if (count < matches.length) {
        const next = h('li', {}, button('Show more events', () => { next.remove(); limit += 60; more(); }));
        feed.append(next);
      }
    }
    more();
    if (!matches.length) feed.append(h('li', { class: 'muted', text: 'No matching events.' }));
  }
  query.addEventListener('input', draw);
  group.addEventListener('change', draw);
  participant.addEventListener('change', draw);
  draw();
}
