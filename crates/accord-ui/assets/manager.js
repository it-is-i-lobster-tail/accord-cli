// The plan-level Manager section (docs/PLANS.md, "Manager").

import { h } from './dom.js';
import { field, select, toggle, numberInput, setKey, section } from './docedit.js';
import { isObj, yamlNote } from './fields.js';

export const ABILITIES = [
  { value: 'add_context', label: 'Add context', hint: 'Rewrites items for you with what is blocked, what was tried and the options; merges duplicates.' },
  { value: 'answer_from_record', label: 'Answer from the record', hint: 'Answers an agent itself when a recorded decision, answer, criterion or rule settles it.' },
  { value: 'digest', label: 'Digest', hint: 'Writes a status report when each phase finishes.' },
  { value: 'guide', label: 'Guide', hint: 'Sends non-binding guidance to a working agent.' },
  { value: 'rule_disputes', label: 'Rule disputes', hint: 'Can be a “Consult the manager” step when author and checker reach no accord.' },
  { value: 'approve_interfaces', label: 'Approve interfaces', hint: 'Agrees an interface request for the current objective (saving to the plan still needs you).' },
  { value: 'approve_phases', label: 'Approve phases', hint: 'Gives the approval “When I am needed” asks for, on the phases you pick.' },
];
export const NEVER = 'Never, whatever the plan says: override a failing check, accept an exception, add, change or remove a criterion, accept the objective, change or save a plan, re-plan, record evidence, stand in for the checker, or write to a repository.';

/** The abilities in `can`: { names: Set, phases: [ids] | null, odd: [entries the form cannot show] }. */
export function abilitiesOf(can) {
  const names = new Set();
  let phases = null;
  const odd = [];
  for (const a of Array.isArray(can) ? can : []) {
    if (typeof a === 'string' && ABILITIES.some((x) => x.value === a && a !== 'approve_phases')) names.add(a);
    else if (isObj(a) && Object.keys(a).length === 1 && Array.isArray(a.approve_phases)) { names.add('approve_phases'); phases = a.approve_phases; } else odd.push(a);
  }
  return { names, phases, odd };
}

function writeCan(mg, names, phases, odd) {
  const can = [];
  for (const a of ABILITIES) {
    if (!names.has(a.value)) continue;
    can.push(a.value === 'approve_phases' ? { approve_phases: phases || [] } : a.value);
  }
  setKey(mg, 'can', can.concat(odd));
}

/** `env`: { profiles }. */
export function managerSection(ctx) {
  const model = ctx.model;
  const raw = model.manager;
  const mgr = isObj(raw) ? raw : {};
  const enabled = mgr.enabled !== false;
  const ui = ctx.ui;
  const agents = Object.keys(isObj(model.agents) ? model.agents : {});
  const { names, phases, odd } = abilitiesOf(mgr.can);
  const ids = (model.phases || []).map((p) => p && p.id).filter((id) => typeof id === 'string' && id);
  const upd = (fn, rr = true) => ctx.update((m) => {
    m.manager = isObj(m.manager) ? m.manager : {};
    fn(m.manager, m);
    if (!Object.keys(m.manager).length) delete m.manager;
  }, { rerender: rr });

  const toggleEnabled = toggle('Manager on', enabled, (on) => upd((mg) => {
    if (!on) {
      ui.stashManager = { ...mg };
      for (const k of Object.keys(mg)) delete mg[k];
      mg.enabled = false;
    } else {
      delete mg.enabled;
      Object.assign(mg, ui.stashManager || {});
      delete mg.enabled;
      ui.stashManager = null;
    }
  }), { path: 'manager.enabled', hint: enabled ? 'The single point of contact between you and the agents.' : 'Requests go straight to you; there is nobody to ask for a report.' });

  const extra = Object.keys(mgr).filter((k) => !['enabled', 'agent', 'can', 'max_turns'].includes(k));
  const neverLine = h('p', { class: 'never-line' }, h('strong', { text: 'Limits. ' }), h('span', { text: NEVER }));
  if (!enabled) {
    return section('Manager', 'Passes questions, approvals and interface requests to you and routes your answers back. Thin unless you widen it.',
      h('div', { dataset: { path: 'manager' } }, h('div', { class: 'field-errors' })),
      toggleEnabled,
      extra.length ? yamlNote(`Also set in YAML: ${extra.join(', ')}.`) : null,
      neverLine);
  }

  const abilityRows = ABILITIES.map((a) => {
    const on = names.has(a.value);
    const id = `ability-${a.value}`;
    const row = h('li', { class: ['ability', on && 'ability-on'], dataset: { path: a.value === 'approve_phases' ? 'manager.can.approve_phases' : undefined } },
      h('label', { class: 'ability-label', for: id },
        h('input', {
          type: 'checkbox', id, checked: on, 'aria-describedby': `${id}-hint`,
          on: {
            change: (e) => upd((mg) => {
              const next = new Set(names);
              if (e.target.checked) next.add(a.value); else next.delete(a.value);
              writeCan(mg, next, a.value === 'approve_phases' && e.target.checked ? (phases || []) : phases, odd);
            }),
          },
        }),
        h('span', { class: 'ability-name', text: a.label, title: a.value })),
      h('p', { class: 'ability-hint', id: `${id}-hint`, text: a.hint }));
    if (a.value === 'approve_phases' && on) {
      const set = new Set(phases || []);
      row.append(h('div', { class: 'chip-toggles ability-phases', role: 'group', 'aria-label': 'Phases the manager may approve' },
        ids.length ? ids.map((pid) => h('button', {
          type: 'button', class: 'chip-toggle', 'aria-pressed': set.has(pid) ? 'true' : 'false', text: pid,
          on: {
            click: () => upd((mg) => {
              if (set.has(pid)) set.delete(pid); else set.add(pid);
              writeCan(mg, names, ids.filter((x) => set.has(x)).concat([...set].filter((x) => !ids.includes(x))), odd);
            }),
          },
        })) : h('span', { class: 'hint', text: 'Add phases first.' })),
      h('div', { class: 'field-errors' }));
    }
    return row;
  });

  return section('Manager', 'Passes questions, approvals and interface requests to you and routes your answers back. Thin unless you widen it.',
    h('div', { dataset: { path: 'manager' } }, h('div', { class: 'field-errors' })),
    toggleEnabled,
    h('div', { class: 'grid grid-2' },
      field('Agent', select(mgr.agent, [{ value: '', label: 'Built-in manager (profile claude)', group: 'Default' }].concat(agents.map((a) => ({ value: a, label: a, group: 'Plan agents' }))),
        (v) => upd((mg) => setKey(mg, 'agent', v), false), { label: 'Manager agent' }), { path: 'manager.agent', hint: 'Runs a model only when it needs one; the thin manager only when you ask it something.' }),
      field('Max turns', numberInput(mgr.max_turns, (v) => upd((mg) => setKey(mg, 'max_turns', v), false), { placeholder: '200' }), { path: 'manager.max_turns', hint: 'Bound on manager model runs per objective.' })),
    h('div', { class: 'field field-wide', dataset: { path: 'manager.can' } },
      h('span', { class: 'field-label', text: names.size ? `Abilities (${names.size})` : 'Abilities — none: a thin manager' }),
      h('ul', { class: 'abilities' }, abilityRows),
      odd.length ? yamlNote(`Also listed: ${odd.map((x) => JSON.stringify(x)).join(', ')} — edit in YAML.`) : null,
      h('div', { class: 'field-errors' })),
    extra.length ? yamlNote(`Also set in YAML: ${extra.join(', ')}.`) : null,
    neverLine);
}
