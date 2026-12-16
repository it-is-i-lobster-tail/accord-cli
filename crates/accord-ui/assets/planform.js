// The structured plan form (left side of the plan editor).

import { h, icon, button } from './dom.js';
import {
  field, textInput, numberInput, textArea, select, toggle, segmented, chipList, setKey, pruneEmpty, section,
} from './docedit.js';
import { outputsBlock, inputsBlock, yamlNote, isObj } from './fields.js';
import { communicationGroup, humanGroup, chainText } from './comms.js';
import { managerSection } from './manager.js';

export const KINDS = ['research', 'design', 'breakdown', 'implement', 'integrate', 'verify'];
const PRODUCES_HINT = { document: 'A document.', changes: 'A commit.' };
export const DIFFICULTIES = ['trivial', 'small', 'medium', 'large'];
const KIND_HINT = {
  research: 'Produces a brief.',
  design: 'Produces design sections and a baseline.',
  breakdown: 'Produces the work plan and tasks.',
  implement: 'A commit per task.',
  integrate: 'Produces the integration candidate.',
  verify: 'Evidence per criterion.',
};

/** The plan's custom kinds (`kinds:`) as an object, or {}. */
function kindsOf(model) {
  const k = model && model.kinds;
  return k && typeof k === 'object' && !Array.isArray(k) ? k : {};
}

/** What a custom kind produces (`document` by default), or null for built-ins and unknown kinds. */
function producesOf(model, kind) {
  if (!kind || KINDS.includes(kind)) return null;
  const def = kindsOf(model)[kind];
  if (!def || typeof def !== 'object') return null;
  return def.produces === 'changes' ? 'changes' : 'document';
}

/** The options of the phase kind menu: built-in kinds, then the plan's own. */
function kindOptions(model, builtins) {
  return builtins.map((k) => ({ value: k, label: k, group: 'Built-in' }))
    .concat(Object.keys(kindsOf(model)).map((k) => ({ value: k, label: k, group: 'Custom' })));
}

export function profileOptions(profiles) {
  return profiles.map((p) => ({
    value: p.name,
    label: `${p.name} — ${p.model || 'default model'}${p.effort ? ` · ${p.effort}` : ''}`,
    group: p.provider,
  }));
}

export function profileSummary(profile) {
  if (profile === undefined || profile === null || profile === '') return 'no profile';
  if (typeof profile === 'string') return profile;
  if (Array.isArray(profile)) return `pick: ${profile.join(' | ')}`;
  if (typeof profile === 'object') {
    const parts = [profile.default ?? '—'];
    for (const d of DIFFICULTIES) if (profile[d]) parts.push(`${d}: ${profile[d]}`);
    return parts.join(', ');
  }
  return String(profile);
}

function profileMode(p) {
  if (p === 'ask') return 'ask';
  if (Array.isArray(p)) return 'list';
  if (p && typeof p === 'object') return 'map';
  return 'single';
}

function firstProfile(p) {
  if (typeof p === 'string' && p !== 'ask') return p;
  if (Array.isArray(p)) return p[0];
  if (p && typeof p === 'object') return p.default;
  return undefined;
}

function profileEditor(agent, path, ctx, env) {
  const mode = profileMode(agent.profile);
  const opts = profileOptions(env.profiles);
  const mut = (fn, rerender) => ctx.update((m) => fn(m.agents[path.name]), { rerender });
  const modeCtl = segmented('pmode', mode, [
    { value: 'single', label: 'One profile' },
    { value: 'list', label: 'Pick from list', title: 'A deterministic pick per objective, filtered by provider independence' },
    { value: 'map', label: 'By difficulty' },
    { value: 'ask', label: 'Ask', title: 'Raise a question when the agent is needed' },
  ], (next) => mut((a) => {
    const first = firstProfile(a.profile) || (env.profiles[0] && env.profiles[0].name);
    if (next === 'single') a.profile = first;
    else if (next === 'list') a.profile = first ? [first] : [];
    else if (next === 'map') a.profile = { default: first };
    else a.profile = 'ask';
  }, true), { label: 'How the profile is chosen' });

  let body = null;
  if (mode === 'single') {
    body = field('Profile', select(agent.profile, opts, (v) => mut((a) => { a.profile = v; }), { placeholder: 'Choose a profile…' }), { path: `${path.base}.profile`, hint: 'Claude Code and Codex run workers. Hermes connects as an MCP client.' });
  } else if (mode === 'list') {
    body = field('Profiles', chipList(agent.profile, (v) => mut((a) => { a.profile = v || []; }), { label: 'Profiles', suggestions: opts, placeholder: 'Add profile…' }),
      { path: `${path.base}.profile`, hint: 'Picked deterministically per objective and subject.' });
  } else if (mode === 'map') {
    const grid = h('div', { class: 'grid grid-5' });
    for (const d of ['default'].concat(DIFFICULTIES)) {
      grid.append(field(d === 'default' ? 'Default' : d[0].toUpperCase() + d.slice(1),
        select(agent.profile[d], opts, (v) => mut((a) => { setKey(a.profile, d, v); }), { placeholder: d === 'default' ? 'Choose…' : 'Default' }),
        { path: `${path.base}.profile.${d}` }));
    }
    body = h('div', { dataset: { path: `${path.base}.profile` } }, grid, h('div', { class: 'field-errors' }));
  } else {
    body = h('p', { class: 'hint', dataset: { path: `${path.base}.profile` }, text: 'The user is asked which profile to use each time this agent is needed.' });
  }
  return h('div', { class: 'profile-editor' }, h('div', { class: 'field-label', text: 'Profile' }), modeCtl, body);
}

function usage(model, name) {
  const out = [];
  (model.phases || []).forEach((p) => {
    if (p && p.agent === name) out.push(p.id || p.kind);
    if (p && p.check && p.check.agent === name) out.push(`${p.id || p.kind} check`);
  });
  return out;
}

function agentCard(name, agent, ctx, env) {
  const model = ctx.model;
  const base = `agents.${name}`;
  const used = usage(model, name);
  const mode = agent.skill_mode || (agent.skills?.length ? 'only' : 'auto');
  const modeHint = mode === 'only' ? 'Use exactly the skills you select. Leave empty for none.'
    : model.manager?.enabled === false ? 'Manager disabled. Only required skills will run.'
    : 'The manager may make a paid call per job to choose up to three additional skills.';
  const ui = ctx.ui;
  ui.openAgents = ui.openAgents || new Set();
  const mut = (fn, rerender) => ctx.update((m) => fn(m.agents[name], m), { rerender });

  const body = h('div', { class: 'card-body' },
    h('div', { class: 'grid grid-2' },
      field('Name', textInput(name, () => {}, {
        mono: true,
        onChange: (v) => {
          const next = v.trim();
          if (!next || next === name) return;
          ctx.update((m) => {
            const renamed = {};
            for (const [k, val] of Object.entries(m.agents)) renamed[k === name ? next : k] = val;
            m.agents = renamed;
            for (const p of m.phases || []) {
              if (p.agent === name) p.agent = next;
              if (p.check && p.check.agent === name) p.check.agent = next;
            }
            ui.openAgents.delete(name);
            ui.openAgents.add(next);
          }, { rerender: true });
        },
      }), { path: base, hint: 'Renaming updates the phases that use it.' }),
      field('Description', textInput(agent.description, (v) => mut((a) => setKey(a, 'description', v))), { path: `${base}.description` })),
    field('Instructions', textArea(agent.instructions, (v) => mut((a) => setKey(a, 'instructions', v)), { rows: 3, placeholder: 'Appended to the built-in instructions for the phase role.' }), { path: `${base}.instructions` }),
    profileEditor(agent, { name, base }, ctx, env),
    h('div', { class: 'grid grid-2' },
      field('Tools', chipList(agent.tools, (v) => mut((a) => setKey(a, 'tools', v)), { label: 'Tools', mono: true, placeholder: 'Add tool, press Enter' }), { path: `${base}.tools`, hint: 'Provider tools added to what the role gets.' }),
      field('Denied tools', chipList(agent.tools_deny, (v) => mut((a) => setKey(a, 'tools_deny', v)), { label: 'Denied tools', mono: true, placeholder: 'Add tool, press Enter' }), { path: `${base}.tools_deny` })),
    h('div', { class: 'grid grid-2' },
      field('Skill selection', select(mode, [
        { value: 'auto', label: 'Automatic' },
        { value: 'only', label: 'Only these' },
        { value: 'always', label: 'Always include' },
      ], (v) => mut((a) => {
        a.skill_mode = v;
        if (v === 'auto') {
          ui.skillLists ??= new Map();
          ui.skillLists.set(name, a.skills);
          delete a.skills;
        } else if (mode === 'auto' && ui.skillLists?.has(name)) {
          setKey(a, 'skills', ui.skillLists.get(name));
        }
      }, true)), { path: `${base}.skill_mode`, hint: modeHint }),
      mode === 'auto' && !agent.skills?.length ? null :
        field(mode === 'always' ? 'Required skills' : 'Skills', chipList(agent.skills, (v) => mut((a) => { a.skill_mode = mode; setKey(a, 'skills', v); }), { label: 'Skills', suggestions: env.skills, placeholder: 'Add skill…' }), { path: `${base}.skills` })),
      toggle('Network access', agent.network === true, (v) => mut((a) => setKey(a, 'network', v)), { path: `${base}.network`, hint: 'Codex sandbox network setting.' }),
    h('div', { class: 'card-foot' },
      button('Remove agent', () => ctx.update((m) => { delete m.agents[name]; pruneEmpty(m, 'agents'); }, { rerender: true }), { variant: 'ghost', icon: 'trash', small: true, class: 'btn-danger-text' })));

  const details = h('details', { class: 'card agent-card', dataset: { path: base }, open: ui.openAgents.has(name) },
    h('summary', { class: 'card-summary' },
      h('span', { class: 'agent-name mono', text: name }),
      h('span', { class: 'agent-profile', text: profileSummary(agent.profile) }),
      h('span', { class: 'agent-used', text: used.length ? used.join(', ') : 'unused' })),
    h('div', { class: 'field-errors' }),
    body);
  details.addEventListener('toggle', () => { if (details.open) ui.openAgents.add(name); else ui.openAgents.delete(name); });
  return details;
}

function kindUsage(model, name) {
  return (model.phases || []).filter((p) => p && p.kind === name).map((p) => p.id || p.kind);
}

function kindCard(name, def, ctx) {
  const model = ctx.model;
  const base = `kinds.${name}`;
  const used = kindUsage(model, name);
  const ui = ctx.ui;
  ui.openKinds = ui.openKinds || new Set();
  const mut = (fn, rerender) => ctx.update((m) => fn(m.kinds[name], m), { rerender });
  const produces = def.produces === 'changes' ? 'changes' : 'document';

  const body = h('div', { class: 'card-body' },
    h('div', { class: 'grid grid-2' },
      field('Name', textInput(name, () => {}, {
        mono: true,
        onChange: (v) => {
          const next = v.trim();
          if (!next || next === name) return;
          ctx.update((m) => {
            const renamed = {};
            for (const [k, val] of Object.entries(m.kinds)) renamed[k === name ? next : k] = val;
            m.kinds = renamed;
            for (const p of m.phases || []) if (p && p.kind === name) p.kind = next;
            ui.openKinds.delete(name);
            ui.openKinds.add(next);
          }, { rerender: true });
        },
      }), { path: base, hint: 'Renaming updates the phases that use it.' }),
      field('Description', textInput(def.description, (v) => mut((k) => setKey(k, 'description', v))), { path: `${base}.description` })),
    field('Produces', segmented('produces', produces, [
      { value: 'document', label: 'A document', title: 'Read-only: the agent submits a document that later phases receive' },
      { value: 'changes', label: 'A commit', title: 'The agent commits in a task worktree; reviewed like a task and merged into the candidate' },
    ], (v) => mut((k) => { k.produces = v; }, true), { label: 'What the kind produces' }), {
      path: `${base}.produces`,
      hint: produces === 'document'
        ? 'The agent reads the repository and submits a title, summary, body and optional data.'
        : 'The agent works in a task worktree like an implementer; must come before integrate and verify.',
    }),
    field('Instructions', textArea(def.instructions, (v) => mut((k) => setKey(k, 'instructions', v)), { rows: 3, placeholder: 'What the author of a phase of this kind must do.' }), { path: `${base}.instructions` }),
    field('Check instructions', textArea(def.check_instructions, (v) => mut((k) => setKey(k, 'check_instructions', v)), { rows: 2, placeholder: 'What the checker judges, when a phase of this kind is checked.' }), { path: `${base}.check_instructions` }),
    toggle('Network access', def.network === true, (v) => mut((k) => setKey(k, 'network', v ? true : undefined)), { path: `${base}.network`, hint: 'For every agent of a phase of this kind.' }),
    h('div', { class: 'card-foot' },
      button('Remove kind', () => ctx.update((m) => { delete m.kinds[name]; pruneEmpty(m, 'kinds'); }, { rerender: true }), { variant: 'ghost', icon: 'trash', small: true, class: 'btn-danger-text' })));

  const details = h('details', { class: 'card agent-card kind-card', dataset: { path: base }, open: ui.openKinds.has(name) },
    h('summary', { class: 'card-summary' },
      h('span', { class: 'agent-name mono', text: name }),
      h('span', { class: 'agent-profile' }, h('span', { class: 'kind-chip kind-chip-custom', text: produces === 'document' ? 'document' : 'commit' }),
        def.description ? h('span', { class: 'kind-desc', text: def.description }) : null),
      h('span', { class: 'agent-used', text: used.length ? used.join(', ') : 'unused' })),
    h('div', { class: 'field-errors' }),
    body);
  details.addEventListener('toggle', () => { if (details.open) ui.openKinds.add(name); else ui.openKinds.delete(name); });
  return details;
}

const PHASE_KEYS = new Set(['id', 'kind', 'agent', 'optional', 'handoff', 'inputs', 'outputs', 'tools', 'skills', 'talk_to', 'questions', 'check', 'human', 'max_correction_rounds', 'on_no_accord', 'max_interface_requests']);
const CHECK_KEYS = new Set(['agent', 'max_rounds', 'on_no_accord', 'independent_provider', 'tools', 'handoff', 'inputs']);

/** A collapsible group of a phase card; its open state survives re-renders. */
function group(ctx, key, title, summary, prefixes, render) {
  const ui = ctx.ui;
  ui.openGroups = ui.openGroups || new Set();
  const open = ui.openGroups.has(key);
  const d = h('details', { class: 'pgroup', open },
    h('summary', { class: 'pgroup-summary' },
      h('span', { class: 'pgroup-title', text: title }),
      h('span', { class: 'pgroup-sub', text: summary })));
  // The body is built on first open (long plans stay fast) and re-built by re-renders.
  let built = false;
  const build = () => { if (!built) { built = true; d.append(render()); } };
  if (open) build();
  d.addEventListener('toggle', () => {
    if (d.open) { ui.openGroups.add(key); build(); } else ui.openGroups.delete(key);
  });
  // A problem inside reveals the group: build eagerly when it carries one.
  d.dataset.lazy = prefixes.join(' ');
  d.buildNow = build;
  return d;
}

function humanSummary(phase) {
  const hm = isObj(phase.human) ? phase.human : {};
  if (hm.approve === true || hm.approve === 'always') return 'you approve every result';
  if (hm.approve === 'when') {
    const n = Array.isArray(hm.when) ? hm.when.length : 0;
    return `you approve when ${n} condition${n === 1 ? '' : 's'} match${n === 1 ? 'es' : ''}`;
  }
  return 'no approval';
}

function dataSummary(phase) {
  const outs = isObj(phase.outputs) ? Object.keys(phase.outputs) : [];
  const ins = Array.isArray(phase.inputs) ? phase.inputs : (Array.isArray(phase.handoff) ? phase.handoff : null);
  const parts = [outs.length ? `${outs.length} output${outs.length === 1 ? '' : 's'}` : 'No custom outputs'];
  parts.push(ins ? `${ins.length} input${ins.length === 1 ? '' : 's'}` : 'default inputs');
  return parts.join(' · ');
}

function commsSummary(phase) {
  const parts = [];
  const talk = Array.isArray(phase.talk_to) ? phase.talk_to.filter(isObj).map((e) => (e.human === true ? 'you' : e.phase)) : [];
  parts.push(talk.length ? `talks to ${talk.join(', ')}` : 'No contacts');
  if (isObj(phase.check)) parts.push(`no accord: ${chainText(phase.check.on_no_accord)}`);
  else if (phase.kind === 'verify' || phase.on_no_accord !== undefined) parts.push(`no accord: ${chainText(phase.on_no_accord)}`);
  return parts.join(' · ');
}

function phaseCard(phase, i, ctx, env) {
  const model = ctx.model;
  const base = `phases[${i}]`;
  const count = model.phases.length;
  const agents = Object.keys(model.agents || {});
  const mut = (fn, rerender) => ctx.update((m) => {
    const oldId = phase.id;
    fn(m.phases[i], m);
    if (oldId !== phase.id && open.delete(oldId)) open.add(phase.id);
    describe();
  }, { rerender });
  const label = phase.id || phase.kind || `phase ${i + 1}`;
  const gkey = (g) => `${phase.id || `#${i}`}:${g}`;

  const move = async (delta) => {
    await ctx.update((m) => {
      const [p] = m.phases.splice(i, 1);
      m.phases.splice(i + delta, 0, p);
    }, { rerender: true });
    const find = (dir) => [...document.querySelectorAll('.phase-actions button')]
      .find((b) => b.getAttribute('aria-label') === `Move ${label} ${dir}` && !b.disabled);
    const target = find(delta < 0 ? 'up' : 'down') || find(delta < 0 ? 'down' : 'up');
    if (target) target.focus();
  };

  const check = isObj(phase.check) ? phase.check : null;
  const checkExtra = check ? Object.keys(check).filter((k) => !CHECK_KEYS.has(k)) : [];
  const checkBody = check ? h('div', { class: 'subpanel', dataset: { path: `${base}.check` } },
    h('div', { class: 'grid grid-3' },
      field('Checker', select(check.agent, agents, (v) => mut((p) => setKey(p.check, 'agent', v)), { placeholder: 'Choose agent…' }), { path: `${base}.check.agent` }),
      field('Max rounds', numberInput(check.max_rounds, (v) => mut((p) => setKey(p.check, 'max_rounds', v)), { placeholder: '3' }), { path: `${base}.check.max_rounds`, hint: 'Rejections allowed.' }),
      toggle('Independent provider', check.independent_provider === true, (v) => mut((p) => setKey(p.check, 'independent_provider', v ? true : undefined)),
        { path: `${base}.check.independent_provider`, hint: 'A different provider from the author.' })),
    field('Checker tools', chipList(check.tools, (v) => mut((p) => setKey(p.check, 'tools', v)), { label: 'Checker tools', mono: true, placeholder: 'Add tool, press Enter' }), { path: `${base}.check.tools` }),
    checkExtra.length ? yamlNote(`Also set in YAML for the check: ${checkExtra.join(', ')}.`) : null,
    h('p', { class: 'hint', text: 'What happens when they reach no accord is under Communication.' }),
    h('div', { class: 'field-errors' })) : null;

  const showCorrections = phase.kind === 'verify' || phase.max_correction_rounds !== undefined || phase.on_no_accord !== undefined;
  const produces = producesOf(model, phase.kind);
  const kindDef = produces ? kindsOf(model)[phase.kind] : null;
  const kindHint = produces
    ? `${PRODUCES_HINT[produces]}${kindDef && kindDef.description ? ` ${kindDef.description}` : ''}`
    : KIND_HINT[phase.kind];
  const hm = isObj(phase.human) ? phase.human : {};
  const approves = hm.approve === true || hm.approve === 'always' || hm.approve === 'when';
  const extra = Object.keys(phase).filter((k) => !PHASE_KEYS.has(k));

  const open = ctx.ui.openPhases ||= new Set();
  const owner = h('span', { class: 'phase-owner' });
  const id = h('span', { class: 'phase-id', text: label });
  const describe = () => {
    id.textContent = phase.id || phase.kind || `Phase ${i + 1}`;
    owner.textContent = [phase.agent || 'Choose an agent', check && `Review by ${check.agent || 'unassigned'}`].filter(Boolean).join(' · ');
  };
  describe();
  const summary = h('summary', { class: 'phase-head' },
    h('span', { class: 'phase-num', text: String(i + 1), 'aria-hidden': 'true' }),
    h('div', { class: 'phase-title' }, id,
      phase.kind && (produces || phase.kind !== label) ? h('span', { class: ['kind-chip', produces && 'kind-chip-custom'], text: phase.kind }) : null,
      phase.optional ? h('span', { class: 'tag', text: 'Optional' }) : null,
      approves ? h('span', { class: 'tag tag-accent', text: 'Your approval' }) : null,
      owner));
  const details = h('details', { class: 'phase-details', open: open.has(label) }, summary,
    h('div', { class: 'phase-settings' },
    h('div', { class: 'field-errors' }),
    h('div', { class: 'grid grid-3' },
      field('Id', textInput(phase.id, (v) => mut((p) => setKey(p, 'id', v)), { mono: true }), { path: `${base}.id` }),
      field('Kind', select(phase.kind, kindOptions(model, KINDS), (v) => mut((p) => setKey(p, 'kind', v), true), { placeholder: 'Choose kind…' }), { path: `${base}.kind`, hint: kindHint }),
      field('Agent', select(phase.agent, agents, (v) => mut((p) => setKey(p, 'agent', v), true), { placeholder: agents.length ? 'Choose agent…' : 'Define an agent first' }), { path: `${base}.agent` })),
    h('div', { class: 'toggles' },
      toggle('Optional', phase.optional === true, (v) => mut((p) => setKey(p, 'optional', v ? true : undefined), true), { path: `${base}.optional`, hint: 'Can be skipped.' }),
      toggle('Checked by a second agent', !!check, (v) => mut((p) => {
        if (v) p.check = { agent: agents.find((a) => a !== p.agent) || agents[0], max_rounds: 3 };
        else delete p.check;
      }, true), { path: `${base}.check`, hint: check ? null : 'Accept the submitted result directly.' }),
      showCorrections ? field('Correction rounds', numberInput(phase.max_correction_rounds, (v) => mut((p) => setKey(p, 'max_correction_rounds', v)), { placeholder: '3' }),
        { path: `${base}.max_correction_rounds`, hint: 'Fix-and-retest rounds before no accord.' }) : null),
    checkBody,
    extra.length ? yamlNote(`Also set in YAML: ${extra.join(', ')}.`) : null,
    h('div', { class: 'pgroups' },
      group(ctx, gkey('tools'), 'Tools and skills', [phase.tools, phase.skills].flat().filter(Boolean).join(', ') || 'Use agent settings', [`${base}.tools`, `${base}.skills`],
        () => h('div', { class: 'group-body' }, h('div', { class: 'grid grid-2' },
      field('Extra tools', chipList(phase.tools, (v) => mut((p) => setKey(p, 'tools', v)), { label: 'Extra tools', mono: true, placeholder: 'Add tool, press Enter' }), { path: `${base}.tools` }),
      h('div', { class: 'field' }, h('span', { class: 'field-label', text: 'Agent skills' }),
        button('Edit agent skills', (e) => {
          const fields = e.currentTarget.closest('.form-root').querySelectorAll('[data-path]');
          const target = [...fields].find(el => el.dataset.path === `agents.${phase.agent}.skill_mode`);
          if (target) {
            target.closest('details').open = true;
            target.scrollIntoView({ block: 'center' });
            target.querySelector('select,button,a')?.focus({ preventScroll: true });
          }
        }, { small: true, disabled: !agents.includes(phase.agent) }))))),

      group(ctx, gkey('data'), 'Data', dataSummary(phase), [`${base}.outputs`, `${base}.inputs`, `${base}.handoff`, `${base}.check.inputs`, `${base}.check.handoff`], () => h('div', { class: 'group-body' },
        outputsBlock(phase, i, ctx, env), inputsBlock(phase, i, ctx, env),
        check ? inputsBlock(phase, i, ctx, env, true) : null)),
      group(ctx, gkey('comms'), 'Communication', commsSummary(phase), [`${base}.talk_to`, `${base}.questions`, `${base}.max_interface_requests`, `${base}.on_no_accord`, `${base}.check.on_no_accord`], () => communicationGroup(phase, i, ctx, env)),
      group(ctx, gkey('human'), 'When I am needed', humanSummary(phase), [`${base}.human`], () => humanGroup(phase, i, ctx))),
    h('div', { class: 'phase-actions' },
        button('', () => move(-1), { variant: 'ghost', icon: 'up', small: true, label: `Move ${label} up`, disabled: i === 0, class: 'btn-sq' }),
        button('', () => move(1), { variant: 'ghost', icon: 'down', small: true, label: `Move ${label} down`, disabled: i === count - 1, class: 'btn-sq' }),
        button('', () => ctx.update((m) => { m.phases.splice(i, 1); }, { rerender: true }), { variant: 'ghost', icon: 'trash', small: true, label: `Remove ${label}`, class: 'btn-sq btn-danger-text' })),
    ));
  details.addEventListener('toggle', () => {
    if (!details.isConnected) return;
    if (details.open) open.add(phase.id || label); else open.delete(phase.id || label);
  });
  return h('li', { class: 'card phase-card', dataset: { path: base } }, details);
}

/** `env`: { profiles, skills (names) } → renderForm(ctx). */
export function planForm(env) {
  return (ctx) => {
    const m = ctx.model;
    if (!Array.isArray(m.phases)) m.phases = m.phases ? [] : [];
    const agentsObj = m.agents && typeof m.agents === 'object' && !Array.isArray(m.agents) ? m.agents : {};
    const defaults = m.defaults && typeof m.defaults === 'object' ? m.defaults : {};

    const general = section('Plan', 'What the plan is for. Apps and the selector read the description and when to use it.',
      h('div', { class: 'grid grid-2' },
        field('Name', textInput(m.name, (v) => ctx.update((x) => setKey(x, 'name', v)), { mono: true, placeholder: 'my-plan' }), { path: 'name', hint: 'Also the file name: plans/<name>.yaml' }),
        field('Acceptance', segmented('acc', m.acceptance || 'evidence', [
          { value: 'evidence', label: 'Evidence', title: 'Every required criterion has passing evidence (needs verify)' },
          { value: 'user', label: 'User', title: 'You accept the result' },
          { value: 'none', label: 'None', title: 'Done when every phase is done' },
        ], (v) => ctx.update((x) => { x.acceptance = v; }), { label: 'Acceptance' }), { path: 'acceptance', hint: 'How the objective completes.' })),
      field('Description', textInput(m.description, (v) => ctx.update((x) => setKey(x, 'description', v)), { spellcheck: 'true' }), { path: 'description' }),
      field('Use when', textArea(m.use_when, (v) => ctx.update((x) => setKey(x, 'use_when', v)), { rows: 2 }), { path: 'use_when' }),
      h('div', { class: 'grid grid-2', dataset: { path: 'defaults' } },
        field('Agents may ask me questions', select(defaults.questions, [{ value: 'allowed', label: 'Allowed' }, { value: 'forbidden', label: 'Forbidden' }],
          (v) => ctx.update((x) => { x.defaults = x.defaults || {}; setKey(x.defaults, 'questions', v); pruneEmpty(x, 'defaults'); }), { placeholder: 'Default (allowed)' }), { path: 'defaults.questions' }),
        field('When attempts run out', select(defaults.on_attempts_exhausted, [{ value: 'ask_human', label: 'Ask me' }, { value: 'fail', label: 'Fail' }],
          (v) => ctx.update((x) => { x.defaults = x.defaults || {}; setKey(x.defaults, 'on_attempts_exhausted', v); pruneEmpty(x, 'defaults'); }), { placeholder: 'Default (ask me)' }), { path: 'defaults.on_attempts_exhausted' }),
        field('Interface requests per phase', numberInput(defaults.max_interface_requests,
          (v) => ctx.update((x) => { x.defaults = x.defaults || {}; setKey(x.defaults, 'max_interface_requests', v); pruneEmpty(x, 'defaults'); }), { min: 0, placeholder: 'Default (3)' }),
        { path: 'defaults.max_interface_requests', hint: 'Times an agent may ask you to extend the plan. 0 turns it off.' })));

    const used = new Set(m.phases.map((p) => p && p.kind));
    const free = KINDS.filter((k) => !used.has(k));
    const addOptions = kindOptions(m, free);
    let addKind = addOptions[0] && addOptions[0].value;
    const adder = addOptions.length ? h('div', { class: 'adder' },
      select(addKind, addOptions, (v) => { addKind = v; }, { label: 'Kind of the new phase' }),
      button('Add phase', async () => {
        await ctx.update((x) => {
          x.phases = x.phases || [];
          const agentNames = Object.keys(x.agents || {});
          const ids = new Set(x.phases.map((q) => q && q.id));
          let id = addKind;
          for (let n = 2; ids.has(id); n += 1) id = `${addKind}-${n}`;
          (ctx.ui.openPhases ||= new Set()).add(id);
          const p = { id, kind: addKind };
          if (agentNames.length) p.agent = agentNames[0];
          let at;
          if (KINDS.includes(addKind)) {
            at = x.phases.findIndex((q) => KINDS.indexOf(q.kind) > KINDS.indexOf(addKind));
          } else if (producesOf(x, addKind) === 'changes') {
            // A commit must be merged before integrate and verify.
            at = x.phases.findIndex((q) => q.kind === 'integrate' || q.kind === 'verify');
          } else {
            at = -1;
          }
          if (at < 0) x.phases.push(p); else x.phases.splice(at, 0, p);
        }, { rerender: true });
      }, { icon: 'plus' })) : h('p', { class: 'hint', text: 'Every built-in kind is used; each may appear once. Define a kind of your own below to add more phases.' });

    const phases = section('Phases', 'Open a phase to edit its agent, review settings and handoff.',
      h('div', { dataset: { path: 'phases' } }, h('div', { class: 'field-errors' })),
      m.phases.length > 1 ? h('div', { class: 'phase-bulk' }, ['Expand all', 'Collapse all'].map((label, index) =>
        button(label, (e) => {
          for (const d of e.currentTarget.closest('.form-section').querySelectorAll('.phase-details')) d.open = index === 0;
        }, { small: true, variant: 'ghost' }))) : null,
      m.phases.length
        ? h('ol', { class: 'phase-list' }, m.phases.map((p, i) => phaseCard(p && typeof p === 'object' ? p : {}, i, ctx, env)))
        : h('div', { class: 'empty empty-inline' }, h('p', { text: 'No phases yet. A plan needs at least one.' })),
      adder);

    const agentNames = Object.keys(agentsObj);
    const agents = section('Agents', 'Named agents; phases and checks refer to them. The profile can follow difficulty.',
      h('div', { dataset: { path: 'agents' } }, h('div', { class: 'field-errors' })),
      agentNames.length
        ? h('div', { class: 'agent-list' }, agentNames.map((n) => agentCard(n, agentsObj[n] && typeof agentsObj[n] === 'object' ? agentsObj[n] : {}, ctx, env)))
        : h('div', { class: 'empty empty-inline' }, h('p', { text: 'No agents yet.' })),
      h('div', { class: 'adder' }, button('Add agent', async () => {
        let n = 1;
        while ((ctx.model.agents || {})[`agent-${n}`]) n += 1;
        const name = `agent-${n}`;
        ctx.ui.openAgents = ctx.ui.openAgents || new Set();
        ctx.ui.openAgents.add(name);
        await ctx.update((x) => {
          x.agents = x.agents || {};
          x.agents[name] = { profile: env.profiles[0] ? env.profiles[0].name : 'ask' };
        }, { rerender: true });
      }, { icon: 'plus' })));

    const kindsObj = kindsOf(m);
    const kindNames = Object.keys(kindsObj);
    const kinds = section('Kinds', 'Phase kinds of your own, for steps the built-in kinds do not cover. Phases use them like built-in kinds.',
      h('div', { dataset: { path: 'kinds' } }, h('div', { class: 'field-errors' })),
      kindNames.length
        ? h('div', { class: 'agent-list kind-list' }, kindNames.map((n) => kindCard(n, kindsObj[n] && typeof kindsObj[n] === 'object' ? kindsObj[n] : {}, ctx)))
        : h('div', { class: 'empty empty-inline' }, h('p', { text: 'No custom kinds. A kind produces a document (like a threat model) or a commit (like user docs).' })),
      h('div', { class: 'adder' }, button('Add kind', async () => {
        let n = 1;
        while (kindsOf(ctx.model)[`kind-${n}`] || KINDS.includes(`kind-${n}`)) n += 1;
        const name = `kind-${n}`;
        ctx.ui.openKinds = ctx.ui.openKinds || new Set();
        ctx.ui.openKinds.add(name);
        await ctx.update((x) => {
          x.kinds = kindsOf(x);
          x.kinds[name] = { produces: 'document' };
        }, { rerender: true });
      }, { icon: 'plus' })));

    return h('div', { class: 'form' }, general, phases, managerSection(ctx), agents, kinds);
  };
}

export { icon };
