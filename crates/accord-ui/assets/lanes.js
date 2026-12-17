// Keep identity separate from display names. Two assignments with the same
// persona can be working on different tasks at the same time.
import { h, badge } from './dom.js';

export function connections(events, assignments, jobs) {
  function identity(raw) {
    const id = raw?.split(':').at(-1);
    return assignments.has(id) ? id : raw;
  }
  const responders = new Map();
  const askers = new Map();
  const authors = new Map();
  for (const job of jobs.values()) {
    if (job.kind === 'manage') {
      for (const request of job.requests || []) responders.set(request, job.assignment_id);
    }
    if (job.kind === 'consult' && job.subject_id) responders.set(job.subject_id, job.assignment_id);
  }
  for (const e of events) {
    if (!e.data) continue;
    const d = e.data;
    authors.set(e.record_id + '@' + e.record_rev, identity(e.actor));
    if (!['consultation', 'question', 'manager_request'].includes(e.payload.kind)) continue;
    if (!askers.has(e.record_id)) askers.set(e.record_id, identity(d.asker || d.source || e.actor));
    if (d.answer || d.ruling) responders.set(e.record_id, identity(d.answered_by || e.actor));
  }
  return (e, job) => {
    const d = e.data || {};
    const kind = e.data ? e.payload.kind : e.type;
    const sender = identity(e.actor) || 'Unknown';
    const assigned = job?.assignment_id || e.payload?.assignment_id;
    if (askers.has(e.record_id) && e.data) {
      const asker = askers.get(e.record_id);
      if (d.answer || d.ruling) return [identity(d.answered_by) || sender, asker];
      const fallback = kind === 'question' ? 'Inbox' :
        kind === 'manager_request' || d.target === 'manager' ? 'Manager' : d.target && 'Phase · ' + d.target;
      return [asker, responders.get(e.record_id) || fallback];
    }
    if (kind === 'approval' && e.payload.state !== 'reopened') {
      // The arrow indicates the author whose work was reviewed, not a read receipt.
      return [sender, authors.get(d.target.id + '@' + d.target.rev)];
    }
    if (kind === 'job.queued') return [sender, assigned];
    if (assigned && (job || kind === 'assignment.created')) return [assigned];
    if (kind === 'report.accepted') return [sender, 'coordinator'];
    return [sender];
  };
}

// Every row shares one column grid. Endpoints use lane centers so arrows
// remain aligned when the viewport changes or a filter removes a lane.
export function laneDiagram(matches, order, assignments, actor, color, card) {
  const visible = new Set(matches.flatMap(item => item.endpoints));
  const ids = order.filter(id => visible.has(id));
  const positions = new Map(ids.map((id, i) => [id, i]));
  const counts = new Map();
  for (const id of order) counts.set(actor(id), (counts.get(actor(id)) || 0) + 1);
  const label = id => actor(id) + (counts.get(actor(id)) > 1 ? ' · ' + id.slice(-6) : '');
  const header = h('li', { class: 'lane-header' }, h('span', { text: 'Time' }),
    ids.map(id => {
      const a = assignments.get(id);
      return h('div', { class: 'lane-name', title: [id, a?.provider, a?.model].filter(Boolean).join(' · ') },
        h('strong', { text: label(id) }));
    }), h('span', { class: 'lane-message-title', text: 'Message' }));
  function row(item) {
    const { e, endpoints: [from, to], phases, lines, tone } = item;
    const start = positions.get(from);
    const end = positions.get(to) ?? start;
    const directed = start !== end;
    const route = directed ? label(from) + ' → ' + label(to) : label(from);
    const rail = h('span', { class: ['lane-link', directed && 'directed', end < start && 'backward'],
      'aria-hidden': 'true' }, h('span', { class: 'lane-point' }),
      directed ? color(h('span', { class: 'lane-tip' }), phases.at(-1)) : null);
    rail.style.left = (Math.min(start, end) + 0.5) * 100 / ids.length + '%';
    rail.style.width = Math.abs(start - end) * 100 / ids.length + '%';
    const caption = h('span', { class: 'lane-caption' }, badge(item.label, tone));
    caption.style.left = (start + end + 1) * 50 / ids.length + '%';
    const preview = lines.find(([key]) => key === 'Answer') || lines[0];
    const excerpt = preview && (['Round', 'Previous verdict'].includes(preview[0])
      ? preview.join(' · ') : preview[1]);
    const summary = h('summary', { class: 'lane-summary', title: route },
      h('time', { datetime: e.at }, new Date(e.at).toLocaleTimeString([], { hour12: false }),
        h('small', { text: '#' + e.seq })),
      h('span', { class: 'lane-tracks' }, rail, caption),
      h('span', { class: 'lane-message' },
        h('span', { class: 'usage-row lane-phases' }, phases.map((phase, i) => [
          i ? '→' : null, color(h('span', { class: 'phase-tag', text: phase }), phase),
        ])),
        h('span', { class: 'lane-route', text: route }),
        excerpt ? h('span', { class: 'lane-preview', text: excerpt.slice(0, 320) }) : null));
    const details = h('details', {}, summary);
    details.addEventListener('toggle', () => {
      if (details.open && details.childElementCount === 1) details.append(card(item, 'div'));
    });
    return color(h('li', { class: 'lane-event' }, details), phases[0]);
  }
  return { header, row, count: ids.length };
}
