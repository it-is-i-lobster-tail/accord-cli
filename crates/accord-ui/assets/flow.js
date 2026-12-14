// The read-only Flow view: phases in order, the data they pick from earlier
// phases, who they may consult, and where you and the manager come in.
// Pure SVG built with DOM calls; a text version carries the same content.

import { h, clear } from './dom.js';
import { isObj, ITEMS } from './fields.js';
import { parseChain } from './comms.js';
import { abilitiesOf } from './manager.js';

const SVG = 'http://www.w3.org/2000/svg';
const MAX_PHASES = 20;
const SHORT = {
  'may ask you': 'asks', 'asked on no accord': 'asked', 'decides on no accord': 'decides', approves: 'approves', 'approves when…': 'approves?',
  'rules disputes': 'rules', 'may approve for you': 'approves',
};

function s(tag, attrs = {}, ...kids) {
  const el = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs)) if (v !== undefined && v !== null) el.setAttribute(k, String(v));
  for (const c of kids.flat()) if (c) el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  return el;
}

/** What the flow shows about each phase, read from the plan model. */
export function flowModel(model) {
  const phases = (Array.isArray(model.phases) ? model.phases : []).filter(isObj);
  const ids = phases.map((p) => p.id);
  const mgr = isObj(model.manager) ? model.manager : {};
  const mgrOn = mgr.enabled !== false;
  const { names, phases: approvable } = abilitiesOf(mgr.can);
  return phases.map((p, i) => {
    const earlier = new Set(ids.slice(0, i));
    const list = Array.isArray(p.inputs) ? p.inputs : (Array.isArray(p.handoff) ? p.handoff : null);
    const data = new Map();
    for (const e of list || []) {
      if (typeof e !== 'string') continue;
      const dot = e.indexOf('.');
      const src = dot > 0 ? e.slice(0, dot) : e;
      if (dot < 0 && ITEMS.includes(e)) continue;
      if (!earlier.has(src)) continue;
      if (!data.has(src)) data.set(src, []);
      if (dot > 0) data.get(src).push(e.slice(dot + 1));
    }
    const talk = new Map();
    const you = [];
    const manager = [];
    for (const t of Array.isArray(p.talk_to) ? p.talk_to : []) {
      if (!isObj(t)) continue;
      if (t.human === true) you.push(t.when === 'no_accord' ? 'asked on no accord' : 'may ask you');
      else if (earlier.has(t.phase)) talk.set(t.phase, t.when === 'no_accord' ? 'on no accord' : 'anytime');
    }
    const chains = [];
    if (isObj(p.check)) chains.push(p.check.on_no_accord);
    if (p.kind === 'verify' || p.on_no_accord !== undefined) chains.push(p.on_no_accord);
    let asksOnNoAccord = false;
    for (const c of chains) {
      const parsed = parseChain(c);
      if (!parsed) continue;
      for (const t of parsed.consults) {
        if (t === 'manager') { if (mgrOn && names.has('rule_disputes')) manager.push('rules disputes'); } else if (earlier.has(t)) {
          if (!talk.has(t)) talk.set(t, 'on no accord');
        }
      }
      if (!parsed.terminal || parsed.terminal === 'ask_human') asksOnNoAccord = true;
    }
    if (asksOnNoAccord) you.push('decides on no accord');
    const hm = isObj(p.human) ? p.human : {};
    if (hm.approve === true || hm.approve === 'always') you.push('approves');
    else if (hm.approve === 'when') you.push('approves when…');
    if (mgrOn && names.has('approve_phases') && Array.isArray(approvable) && approvable.includes(p.id) && (hm.approve === true || hm.approve === 'always' || hm.approve === 'when')) manager.push('may approve for you');
    return {
      id: typeof p.id === 'string' && p.id ? p.id : `phase ${i + 1}`,
      kind: p.kind || '?',
      agent: typeof p.agent === 'string' ? p.agent : '',
      inputs: list,
      data,
      talk,
      you: [...new Set(you)],
      manager: [...new Set(manager)],
    };
  });
}

function truncate(text, px) {
  const max = Math.max(4, Math.floor(px / 7.2));
  return text.length > max ? `${text.slice(0, max - 1)}…` : text;
}

function describe(n, i) {
  const parts = [`Phase ${i + 1}: ${n.id}, ${n.kind}${n.agent ? `, agent ${n.agent}` : ''}.`];
  if (n.inputs === null) parts.push('Inputs: the default for its kind.');
  else if (n.data.size) parts.push(`Data from ${[...n.data].map(([src, f]) => (f.length ? `${src} (${f.join(', ')})` : src)).join('; ')}.`);
  else if (n.inputs.length) parts.push(`Inputs: ${n.inputs.join(', ')}.`);
  if (n.talk.size) parts.push(`May consult ${[...n.talk].map(([t, w]) => `${t} (${w})`).join(', ')}.`);
  if (n.you.length) parts.push(`You: ${n.you.join(', ')}.`);
  if (n.manager.length) parts.push(`Manager: ${n.manager.join(', ')}.`);
  return parts.join(' ');
}

function markers(svg) {
  const defs = s('defs');
  for (const [id, cls] of [['fa-seq', 'flow-mk-seq'], ['fa-data', 'flow-mk-data'], ['fa-talk', 'flow-mk-talk']]) {
    defs.append(s('marker', { id, viewBox: '0 0 10 10', refX: 9, refY: 5, markerWidth: 7, markerHeight: 7, orient: 'auto-start-reverse' },
      s('path', { d: 'M0 0 L10 5 L0 10 z', class: cls })));
  }
  svg.append(defs);
}

/** Renders the flow into a container of the given width. */
export function renderFlow(model, width) {
  const nodes = flowModel(model);
  const box = h('div', { class: 'flow' });
  if (!nodes.length) {
    box.append(h('div', { class: 'empty empty-inline' }, h('p', { text: 'No phases yet.' })));
    return box;
  }
  const text = h('details', { class: 'flow-text' },
    h('summary', { text: 'Text version' }),
    h('ol', { class: 'flow-text-list' }, nodes.map((n, i) => h('li', { text: describe(n, i) }))));
  if (nodes.length > MAX_PHASES) {
    box.append(h('p', { class: 'hint', text: `The drawing is left out for plans with more than ${MAX_PHASES} phases; the text version lists the same.` }));
    text.open = true;
    box.append(text);
    return box;
  }
  const compact = width < 460;
  const W = Math.max(compact ? 260 : 460, Math.floor(width));
  const L = compact ? 40 : 52; const R = compact ? 40 : 52; const LANE = compact ? 0 : 80; const GAP = compact ? 0 : 10;
  const NW = W - L - R - 2 * LANE - GAP;
  const NH = compact ? 62 : 46; const VG = 24; const TOP = 34;
  const H = TOP + nodes.length * (NH + VG) + 4;
  const x0 = L; const x1 = L + NW;
  const youX = x1 + R + GAP + LANE / 2;
  const mgrX = youX + LANE;
  const y = (i) => TOP + i * (NH + VG);
  const cy = (i) => y(i) + NH / 2;
  const index = new Map(nodes.map((n, i) => [n.id, i]));

  const svg = s('svg', { class: 'flow-svg', viewBox: `0 0 ${W} ${H}`, width: W, height: H, role: 'group', 'aria-label': 'Flow of the plan; each phase is focusable and described' });
  markers(svg);
  // Lanes for you and the manager.
  for (const [x, label] of compact ? [] : [[youX, 'You'], [mgrX, 'Manager']]) {
    svg.append(s('rect', { class: 'flow-lane', x: x - LANE / 2 + 4, y: 0, width: LANE - 8, height: H, rx: 8 }));
    svg.append(s('text', { class: 'flow-lane-title', x, y: 20, 'text-anchor': 'middle' }, label));
  }
  svg.append(s('text', { class: 'flow-lane-title flow-lane-left', x: 4, y: 20 }, 'Data'));
  if (!compact) svg.append(s('text', { class: 'flow-lane-title', x: x1 + R - 4, y: 20, 'text-anchor': 'end' }, 'Consults'));

  const edges = s('g', { class: 'flow-edges', 'aria-hidden': 'true' });
  nodes.forEach((n, i) => {
    if (i > 0) edges.append(s('path', { class: 'flow-seq', d: `M${x0 + NW / 2} ${y(i - 1) + NH} L${x0 + NW / 2} ${y(i) - 2}`, 'marker-end': 'url(#fa-seq)' }));
    for (const [src] of n.data) {
      const j = index.get(src);
      if (j === undefined) continue;
      const bend = Math.min(L - 6, 12 + 7 * (i - j));
      const a = cy(j) - 6; const b = cy(i) + 6;
      edges.append(s('path', { class: 'flow-data', d: `M${x0} ${a} C${x0 - bend} ${a} ${x0 - bend} ${b} ${x0 - 1} ${b}`, 'marker-end': 'url(#fa-data)' }));
    }
    for (const [t, when] of n.talk) {
      const j = index.get(t);
      if (j === undefined) continue;
      const bend = Math.min(R - 6, 12 + 7 * (i - j));
      const a = cy(i) - 6; const b = cy(j) + 6;
      edges.append(s('path', { class: ['flow-talk', when === 'on no accord' && 'flow-talk-na'].filter(Boolean).join(' '), d: `M${x1} ${a} C${x1 + bend} ${a} ${x1 + bend} ${b} ${x1 + 1} ${b}`, 'marker-end': 'url(#fa-talk)' }));
    }
    for (const [list, x] of compact ? [] : [[n.you, youX], [n.manager, mgrX]]) {
      if (!list.length) continue;
      edges.append(s('path', { class: 'flow-side', d: `M${x1} ${cy(i)} L${x - 7} ${cy(i)}` }));
    }
  });
  svg.append(edges);

  nodes.forEach((n, i) => {
    const g = s('g', { class: 'flow-node', tabindex: 0, role: 'img', 'aria-label': describe(n, i) });
    g.append(s('title', {}, describe(n, i)));
    g.append(s('rect', { class: 'flow-node-box', x: x0, y: y(i), width: NW, height: NH, rx: 8 }));
    g.append(s('text', { class: 'flow-node-id', x: x0 + 12, y: y(i) + 19 }, truncate(n.id, NW - 24)));
    g.append(s('text', { class: 'flow-node-sub', x: x0 + 12, y: y(i) + 36 }, truncate(`${n.kind}${n.agent ? ` · ${n.agent}` : ''}${n.inputs === null ? '' : ` · ${n.inputs.length} input${n.inputs.length === 1 ? '' : 's'}`}`, NW - 24)));
    if (compact && (n.you.length || n.manager.length)) {
      const bits = [];
      if (n.you.length) bits.push(`you: ${n.you.map((x) => SHORT[x] || x).join(', ')}`);
      if (n.manager.length) bits.push(`manager: ${n.manager.map((x) => SHORT[x] || x).join(', ')}`);
      g.append(s('text', { class: 'flow-node-who', x: x0 + 12, y: y(i) + 53 }, truncate(bits.join(' · '), NW - 24)));
    }
    svg.append(g);
    for (const [list, x, cls] of compact ? [] : [[n.you, youX, 'flow-dot-you'], [n.manager, mgrX, 'flow-dot-mgr']]) {
      if (!list.length) continue;
      svg.append(s('circle', { class: `flow-dot ${cls}`, cx: x, cy: cy(i), r: 6, 'aria-hidden': 'true' }));
      const short = list.length > 1 ? `${SHORT[list[0]] || list[0]} +${list.length - 1}` : (SHORT[list[0]] || list[0]);
      svg.append(s('text', { class: 'flow-dot-label', x, y: cy(i) + 19, 'text-anchor': 'middle', 'aria-hidden': 'true' }, truncate(short, LANE)));
    }
  });

  const legend = h('ul', { class: 'flow-legend', 'aria-label': 'Legend' },
    h('li', {}, h('span', { class: 'lg lg-seq', 'aria-hidden': 'true' }), 'order'),
    h('li', {}, h('span', { class: 'lg lg-data', 'aria-hidden': 'true' }), 'data it picks (explicit inputs)'),
    h('li', {}, h('span', { class: 'lg lg-talk', 'aria-hidden': 'true' }), 'may consult'),
    h('li', {}, h('span', { class: 'lg lg-dot', 'aria-hidden': 'true' }), 'you or the manager come in'));
  box.append(legend, h('div', { class: 'flow-scroll' }, svg), text);
  return box;
}

/** The Flow tab of the plan editor. */
export function flowTab() {
  let getModel = () => ({});
  let visible = false;
  const host = h('div', { class: 'flow-host' });
  const el = h('div', { class: 'flow-tab' },
    h('p', { class: 'hint', text: 'Read-only. Edit the phases in the form or the YAML.' }), host);
  function render() {
    if (!visible) return;
    const width = host.clientWidth || el.clientWidth || 480;
    const focused = Array.from(host.querySelectorAll('.flow-node')).indexOf(document.activeElement);
    clear(host).append(renderFlow(getModel(), width - 2));
    if (focused >= 0) host.querySelectorAll('.flow-node')[focused]?.focus({ preventScroll: true });
  }
  let ro = null;
  return (apiArg) => {
    ({ getModel } = apiArg);
    return {
      el,
      onShow() {
        visible = true;
        render();
        if (!ro && typeof ResizeObserver !== 'undefined') {
          let last = host.clientWidth;
          ro = new ResizeObserver(() => { const w = host.clientWidth; if (visible && Math.abs(w - last) > 8) { last = w; render(); } });
          ro.observe(host);
        }
      },
      onYaml() { if (el.closest('[hidden]')) { visible = false; return; } visible = true; render(); },
    };
  };
}
