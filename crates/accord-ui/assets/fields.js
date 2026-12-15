// Typed data of a phase: the outputs editor, the built-in fields a kind
// publishes, and the inputs picker (docs/PLANS.md, "Data passed between
// phases"). Values are validated by the server; this only edits
// declarations.

import { h, icon, button, toast } from './dom.js';
import { field, textInput, select, chipList, setKey, segmented } from './docedit.js';

export const FIELD_TYPES = ['str', 'text', 'bool', 'int', 'float', 'enum', 'url', 'file-path', 'repo-name', 'branch-name', 'worktree-name', 'commit', 'pr', 'list', 'object'];
const TYPE_GROUPS = [
  ['Text', ['str', 'text']],
  ['Numbers and flags', ['bool', 'int', 'float']],
  ['Choice', ['enum']],
  ['References', ['url', 'file-path', 'repo-name', 'branch-name', 'worktree-name', 'commit', 'pr']],
  ['Structure', ['list', 'object']],
];
export const TYPE_HINT = {
  str: 'One line of text.',
  text: 'Markdown.',
  bool: 'Yes or no.',
  int: 'A whole number.',
  float: 'A number.',
  enum: 'One of a fixed list of values.',
  url: 'An absolute http or https address, without credentials.',
  'file-path': 'A relative path inside the repository.',
  'repo-name': 'owner/name.',
  'branch-name': 'A valid Git branch name.',
  'worktree-name': 'An Accord worktree name.',
  commit: 'A commit id (7 to 64 hex digits) that exists.',
  pr: 'A pull request: repo, number, url, and optionally title, state, head, base.',
  list: 'A list of one item type.',
  object: 'Named fields, each with its own type.',
};
/** Built-in items an agent can receive. */
export const ITEMS = ['objective', 'criteria', 'brief', 'design', 'decisions', 'work_plan', 'task', 'diff', 'findings', 'evidence', 'answers'];
const SCALAR = (t) => !['text', 'pr', 'list', 'object'].includes(t);

export const isObj = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
export const typeOf = (decl) => (typeof decl === 'string' ? decl : (isObj(decl) ? decl.type : undefined));

export function typeOptions(allowed = FIELD_TYPES) {
  const out = [];
  for (const [group, types] of TYPE_GROUPS) {
    for (const t of types) if (allowed.includes(t)) out.push({ value: t, label: t, group });
  }
  return out;
}

/** A short type label: `enum(low, high)`, `list of file-path`. */
export function typeLabel(decl) {
  const t = typeOf(decl);
  if (t === 'enum' && isObj(decl) && Array.isArray(decl.values)) return `enum(${decl.values.join(', ')})`;
  if (t === 'list' && isObj(decl) && decl.of !== undefined) return `list of ${typeLabel(decl.of)}`;
  return t || '?';
}

/** The fields a phase of `kind` publishes itself: { scope, fields }. */
export function builtinFields(model, kind, env) {
  const b = (env && env.builtins) || {};
  const custom = isObj(model.kinds) && isObj(model.kinds[kind]) ? model.kinds[kind] : null;
  const entry = custom
    ? (b.produces || {})[custom.produces === 'changes' ? 'changes' : 'document']
    : (b.kinds || {})[kind];
  return { scope: (entry && entry.scope) || 'phase', fields: (entry && isObj(entry.fields)) ? entry.fields : {} };
}

/** Every field a phase publishes: name → { decl, source: 'agent' | 'service' }. */
export function publishedFields(model, phase, env) {
  const out = {};
  for (const [n, d] of Object.entries(builtinFields(model, phase.kind, env).fields)) out[n] = { decl: d, source: 'service' };
  if (isObj(phase.outputs)) for (const [n, d] of Object.entries(phase.outputs)) out[n] = { decl: d, source: 'agent' };
  return out;
}

function numInput(value, onInput, { label, placeholder, step = 1, min } = {}) {
  return h('input', {
    type: 'number', class: 'input input-num', value: value ?? '', step, min, placeholder, 'aria-label': label,
    inputmode: step === 1 ? 'numeric' : 'decimal',
    on: { input: (e) => onInput(e.target.value === '' ? undefined : Number(e.target.value)) },
  });
}

/** A pressed/unpressed chip button (e.g. Required). */
function pressChip(on, labels, onChange, aria) {
  const b = h('button', {
    type: 'button', class: 'chip-toggle chip-req', 'aria-pressed': on ? 'true' : 'false', 'aria-label': aria, text: on ? labels[0] : labels[1],
    on: { click: () => onChange(b.getAttribute('aria-pressed') !== 'true') },
  });
  return b;
}

/** Keeps only the settings that apply to the new type. */
export function retype(decl, ty) {
  const d = isObj(decl) ? decl : {};
  const out = { type: ty };
  if (d.required === false) out.required = false;
  if (d.description) out.description = d.description;
  const carry = (keys) => { for (const k of keys) if (d[k] !== undefined) out[k] = d[k]; };
  if (ty === 'enum') out.values = Array.isArray(d.values) ? d.values : [];
  if (ty === 'int' || ty === 'float') carry(['min', 'max']);
  if (ty === 'str' || ty === 'text') carry(['max_len']);
  if (ty === 'str') carry(['pattern']);
  if (ty === 'file-path') carry(['exists']);
  if (ty === 'list') { out.of = d.of !== undefined ? d.of : 'str'; carry(['min_items', 'max_items']); }
  if (ty === 'object') out.fields = isObj(d.fields) ? d.fields : {};
  return out;
}

const ITEM_KEYS = new Set(['type', 'values']);
const NESTED_KEYS = new Set(['type', 'required', 'description', 'values']);
/** Whether a list item declaration fits the form: a type name, or {type, values?} of a non-container type. */
function simpleItem(of) {
  if (typeof of === 'string') return !['list', 'object'].includes(of);
  return isObj(of) && Object.keys(of).every((k) => ITEM_KEYS.has(k)) && !['list', 'object'].includes(of.type);
}
/** Whether an object's field fits the one-level table. */
function simpleNested(decl) {
  return isObj(decl) && Object.keys(decl).every((k) => NESTED_KEYS.has(k)) && !['list', 'object'].includes(decl.type);
}

export function yamlNote(text) {
  return h('p', { class: 'yaml-note' }, h('span', { class: 'yaml-note-tag', text: 'YAML' }), h('span', { text }));
}

/** Rebuilds `obj` with key `from` renamed to `to`, keeping the order. */
function renameKey(obj, from, to) {
  const out = {};
  for (const [k, v] of Object.entries(obj)) out[k === from ? to : k] = v;
  return out;
}

function freshName(obj, base) {
  let n = 1;
  while (obj[`${base}_${n}`] !== undefined) n += 1;
  return `${base}_${n}`;
}

// --------------------------------------------------------------- outputs

/** The constraint inputs of one declaration (`set(fn)` mutates it). */
function constraints(decl, base, set, name) {
  const ty = decl.type;
  const row = [];
  if (ty === 'enum') {
    row.push(field('Values', chipList(Array.isArray(decl.values) ? decl.values : [], (v) => set((d) => { d.values = v || []; }), {
      label: `Values of ${name}`, placeholder: 'Add value, press Enter',
    }), { path: `${base}.values`, wide: true }));
  }
  if (ty === 'int' || ty === 'float') {
    const step = ty === 'int' ? 1 : 'any';
    row.push(field('Min', numInput(decl.min, (v) => set((d) => setKey(d, 'min', v)), { label: `Smallest ${name}`, step }), { path: `${base}.min` }));
    row.push(field('Max', numInput(decl.max, (v) => set((d) => setKey(d, 'max', v)), { label: `Largest ${name}`, step }), { path: `${base}.max` }));
  }
  if (ty === 'str' || ty === 'text') {
    row.push(field('Max length', numInput(decl.max_len, (v) => set((d) => setKey(d, 'max_len', v)), { label: `Longest ${name}`, min: 1 }), { path: `${base}.max_len` }));
  }
  if (ty === 'str') {
    row.push(field('Pattern', textInput(decl.pattern, (v) => set((d) => setKey(d, 'pattern', v)), { mono: true, placeholder: 'regex, whole value', label: `Pattern of ${name}` }), { path: `${base}.pattern`, wide: true }));
  }
  if (ty === 'file-path') {
    row.push(h('div', { class: 'field field-inline-check', dataset: { path: `${base}.exists` } },
      pressChip(decl.exists === true, ['Must exist', 'May be new'], (on) => set((d) => setKey(d, 'exists', on ? true : undefined), true), `${name} must exist in the worktree`)));
  }
  if (ty === 'list') {
    const of = decl.of;
    if (simpleItem(of)) {
      const itemType = typeOf(of);
      row.push(field('Items', select(itemType, typeOptions(FIELD_TYPES.filter((t) => !['list', 'object'].includes(t))), (v) => set((d) => {
        d.of = v === 'enum' ? { type: 'enum', values: [] } : (v || 'str');
      }, true), { label: `Item type of ${name}` }), { path: `${base}.of` }));
      if (itemType === 'enum') {
        row.push(field('Item values', chipList(Array.isArray(of.values) ? of.values : [], (v) => set((d) => { d.of = { type: 'enum', values: v || [] }; }), {
          label: `Item values of ${name}`, placeholder: 'Add value, press Enter',
        }), { path: `${base}.of.values`, wide: true }));
      }
    } else {
      row.push(h('div', { class: 'field field-wide', dataset: { path: `${base}.of` } }, yamlNote(`Items: ${typeLabel(of)} with more settings — edit in YAML.`)));
    }
    row.push(field('Min items', numInput(decl.min_items, (v) => set((d) => setKey(d, 'min_items', v)), { label: `Fewest items of ${name}`, min: 0 }), { path: `${base}.min_items` }));
    row.push(field('Max items', numInput(decl.max_items, (v) => set((d) => setKey(d, 'max_items', v)), { label: `Most items of ${name}`, min: 0 }), { path: `${base}.max_items` }));
  }
  if (ty === 'object') row.push(objectFields(decl, base, set, name));
  return row.length ? h('div', { class: 'out-constraints' }, row) : null;
}

function objectFields(decl, base, set, name) {
  const fields = isObj(decl.fields) ? decl.fields : {};
  const rows = Object.entries(fields).map(([fname, fd]) => {
    const fpath = `${base}.fields.${fname}`;
    if (!simpleNested(fd)) {
      return h('li', { class: 'nested-row nested-yaml', dataset: { path: fpath } },
        h('code', { class: 'nested-name', text: fname }), h('span', { class: 'nested-type mono', text: typeLabel(fd) }),
        yamlNote('Nested further — edit in YAML.'), h('div', { class: 'field-errors' }));
    }
    const mutF = (fn, rr) => set((d) => { fn(d.fields[fname], d); }, rr);
    return h('li', { class: 'nested-row', dataset: { path: fpath } },
      textInput(fname, () => {}, {
        mono: true, label: `Name of field ${fname} of ${name}`,
        onChange: (v) => { const next = v.trim(); if (next && next !== fname && !fields[next]) set((d) => { d.fields = renameKey(d.fields, fname, next); }, true); },
      }),
      select(fd.type, typeOptions(FIELD_TYPES.filter((t) => !['list', 'object'].includes(t))), (v) => mutF((f, d) => { d.fields[fname] = retype(f, v || 'str'); }, true), { label: `Type of field ${fname}` }),
      pressChip(fd.required !== false, ['Required', 'Optional'], (on) => mutF((f) => setKey(f, 'required', on ? undefined : false), true), `${fname} is required`),
      button('', () => set((d) => { delete d.fields[fname]; }, true), { variant: 'ghost', icon: 'x', small: true, label: `Remove field ${fname}`, class: 'btn-sq' }),
      fd.type === 'enum' ? h('div', { class: 'nested-values' },
        chipList(Array.isArray(fd.values) ? fd.values : [], (v) => mutF((f) => { f.values = v || []; }), { label: `Values of field ${fname}`, placeholder: 'Add value, press Enter' })) : null,
      h('div', { class: 'field-errors' }));
  });
  return h('div', { class: 'field field-wide nested', dataset: { path: `${base}.fields` } },
    h('span', { class: 'field-label', text: 'Fields' }),
    rows.length ? h('ul', { class: 'nested-list' }, rows) : h('p', { class: 'hint', text: 'An object needs at least one field.' }),
    h('div', { class: 'field-errors' }),
    h('div', {}, button('Add field', () => set((d) => { d.fields = isObj(d.fields) ? d.fields : {}; d.fields[freshName(d.fields, 'field')] = { type: 'str' }; }, true), { icon: 'plus', small: true, variant: 'ghost' })));
}

/** Renames an output and every reference to it (later inputs, this phase's conditions). */
function renameOutput(m, i, from, to) {
  const p = m.phases[i];
  p.outputs = renameKey(p.outputs, from, to);
  const id = p.id;
  m.phases.forEach((q, j) => {
    if (j <= i || !q) return;
    for (const role of [q, q.check].filter(isObj)) {
      for (const key of ['inputs', 'handoff']) {
        if (Array.isArray(role[key])) role[key] = role[key].map((x) => (x === `${id}.${from}` ? `${id}.${to}` : x));
      }
    }
  });
  const when = p.human && Array.isArray(p.human.when) ? p.human.when : [];
  for (const c of when) {
    if (isObj(c) && isObj(c.output) && from in c.output) c.output = renameKey(c.output, from, to);
  }
}

function outputRow(name, decl, i, ctx, base) {
  const set = (fn, rr) => ctx.update((m) => { const d = m.phases[i].outputs[name]; fn(d, m); }, { rerender: rr });
  const path = `${base}.outputs.${name}`;
  if (!isObj(decl) || !FIELD_TYPES.includes(decl.type)) {
    return h('li', { class: 'out-row', dataset: { path } },
      h('div', { class: 'out-main' }, h('code', { class: 'out-name-ro', text: name }), yamlNote('Not a declaration the form can show — edit in YAML.')),
      h('div', { class: 'field-errors' }));
  }
  const extra = Object.keys(decl).filter((k) => !['type', 'required', 'description', 'values', 'min', 'max', 'max_len', 'pattern', 'exists', 'of', 'min_items', 'max_items', 'fields'].includes(k));
  return h('li', { class: 'out-row', dataset: { path } },
    h('div', { class: 'out-main' },
      h('div', { class: 'out-cell', dataset: { path: `${path}.name` } }, textInput(name, () => {}, {
        mono: true, label: 'Output name', placeholder: 'name',
        onChange: (v) => {
          const next = v.trim();
          if (!next || next === name) return;
          ctx.update((m) => { if (m.phases[i].outputs[next] === undefined) renameOutput(m, i, name, next); }, { rerender: true });
        },
      })),
      h('div', { class: 'out-cell', dataset: { path: `${path}.type` } },
        (() => { const sel = select(decl.type, typeOptions(), (v) => set((d, m) => { m.phases[i].outputs[name] = retype(d, v || 'str'); }, true), { label: `Type of ${name}` }); sel.title = TYPE_HINT[decl.type]; return sel; })()),
      pressChip(decl.required !== false, ['Required', 'Optional'], (on) => set((d) => setKey(d, 'required', on ? undefined : false), true), `${name} is required`),
      button('', () => ctx.update((m) => {
        delete m.phases[i].outputs[name];
        if (!Object.keys(m.phases[i].outputs).length) delete m.phases[i].outputs;
      }, { rerender: true }), { variant: 'ghost', icon: 'trash', small: true, label: `Remove output ${name}`, class: 'btn-sq btn-danger-text' })),
    h('div', { dataset: { path: `${path}.description` } },
      textInput(decl.description, (v) => set((d) => setKey(d, 'description', v)), { label: `Description of ${name}`, placeholder: 'Description for the agents (optional)', spellcheck: 'true' })),
    constraints(decl, path, set, name),
    extra.length ? yamlNote(`Also set in YAML: ${extra.join(', ')}.`) : null,
    h('div', { class: 'field-errors' }));
}

function scopeText(scope) {
  return scope === 'task' ? 'per task' : (scope === 'criterion' ? 'per criterion' : 'per phase');
}

/** The Outputs block: the declared table and the read-only built-in list. */
export function outputsBlock(phase, i, ctx, env) {
  const base = `phases[${i}]`;
  const outs = isObj(phase.outputs) ? phase.outputs : {};
  const names = Object.keys(outs);
  const builtin = builtinFields(ctx.model, phase.kind, env);
  const bnames = Object.keys(builtin.fields);
  const custom = isObj(ctx.model.kinds) && isObj(ctx.model.kinds[phase.kind]);
  const declaredScope = phase.kind === 'implement' || (custom && ctx.model.kinds[phase.kind].produces === 'changes') ? 'task' : 'phase';
  return h('div', { class: 'data-block' },
    h('div', { class: 'block-head' },
      h('span', { class: 'block-title', text: 'Outputs' }),
      h('span', { class: 'block-note', text: names.length ? `Submitted by the author, ${scopeText(declaredScope)}.` : 'Typed fields the author must submit. None yet.' })),
    h('div', { dataset: { path: `${base}.outputs` } }, h('div', { class: 'field-errors' })),
    names.length ? h('ul', { class: 'out-list' }, names.map((n) => outputRow(n, outs[n], i, ctx, base))) : null,
    h('div', {}, button('Add output', () => ctx.update((m) => {
      const p = m.phases[i];
      p.outputs = isObj(p.outputs) ? p.outputs : {};
      p.outputs[freshName(p.outputs, 'field')] = { type: 'str' };
    }, { rerender: true }), { icon: 'plus', small: true })),
    bnames.length ? h('div', { class: 'builtin' },
      h('span', { class: 'block-sub', text: `Published by the service, ${scopeText(builtin.scope)}` }),
      h('ul', { class: 'builtin-list', 'aria-label': `Built-in fields of ${phase.id || phase.kind}` }, bnames.map((n) => h('li', { class: 'builtin-item', title: (builtin.fields[n] && builtin.fields[n].description) || undefined },
        h('code', { text: n }), h('span', { class: 'builtin-type', text: typeLabel(builtin.fields[n]) }))))) : null);
}

// ---------------------------------------------------------------- inputs

let handoffWarned = false;

/** The Inputs picker: built-in items, earlier phases and their fields. */
export function inputsBlock(phase, i, ctx, env, checker = false) {
  const base = `phases[${i}]${checker ? '.check' : ''}`;
  const role = checker ? 'Checker' : 'Author';
  const receiver = checker ? phase.check : phase;
  const model = ctx.model;
  const usesHandoff = receiver.inputs === undefined && Array.isArray(receiver.handoff);
  const key = usesHandoff ? 'handoff' : 'inputs';
  const list = Array.isArray(receiver[key]) ? receiver[key] : [];
  const mode = receiver[key] === undefined ? 'default' : (list.length ? 'custom' : 'none');
  const earlier = model.phases.slice(0, i).filter((p) => p && typeof p.id === 'string' && p.id);
  const set = (next) => ctx.update((m) => {
    const p = checker ? m.phases[i].check : m.phases[i];
    if (p.inputs === undefined && Array.isArray(p.handoff)) {
      if (!handoffWarned) { handoffWarned = true; toast('Inputs are now written as `inputs` (the newer name of `handoff`).', 'info'); }
      delete p.handoff;
    }
    // The resolver distinguishes an empty list from an absent key.
    if (next === undefined) delete p.inputs;
    else p.inputs = next;
  }, { rerender: true });
  const toggle = (v) => set(list.includes(v) ? list.filter((x) => x !== v) : list.concat(v));

  const chip = (value, label, title) => h('button', {
    type: 'button', class: 'chip-toggle', 'aria-pressed': list.includes(value) ? 'true' : 'false', text: label, title,
    on: { click: () => toggle(value) },
  });
  const phaseChips = earlier.filter((p) => !ITEMS.includes(p.id)).map((p) => chip(p.id, p.id, `Everything phase ${p.id} published`));
  // Fields: grouped by phase, only earlier phases.
  const fieldOpts = [];
  for (const p of earlier) {
    for (const [n, f] of Object.entries(publishedFields(model, p, env))) {
      const v = `${p.id}.${n}`;
      if (list.includes(v)) continue;
      fieldOpts.push({ value: v, label: `${p.id} → ${n} (${typeLabel(f.decl)})`, group: p.id });
    }
  }
  const chosenFields = list.filter((x) => typeof x === 'string' && x.includes('.'));
  const other = list.filter((x) => typeof x === 'string' && x !== '$defaults' && !x.includes('.') && !ITEMS.includes(x) && !earlier.some((p) => p.id === x));
  const fieldChips = chosenFields.map((v) => h('li', { class: 'chip mono' }, h('span', { text: v.replace('.', ' → ') }),
    h('button', { type: 'button', class: 'chip-x', 'aria-label': `Remove ${v}`, title: `Remove ${v}`, on: { click: () => toggle(v) } }, icon('x', 12))));
  const addField = fieldOpts.length ? select(undefined, fieldOpts, (v) => { if (v) toggle(v); }, { placeholder: 'Add a field…', label: checker ? 'Add a checker field' : 'Add a field of an earlier phase' }) : null;
  if (addField) addField.classList.add('select-sm');

  return h('div', { class: 'data-block', dataset: { path: `${base}.${key}` } },
    h('div', { class: 'block-head' },
      h('span', { class: 'block-title', text: `${role} inputs` }),
      segmented('inputs', mode, [
        { value: 'default', label: 'Default' }, { value: 'none', label: 'None' },
        { value: 'custom', label: 'Custom', title: 'Start with the defaults and add or remove inputs' },
      ], (v) => set(v === 'default' ? undefined : (v === 'none' ? [] : ['$defaults'])), { label: `${role} inputs` })),
    h('p', { class: 'hint', text: mode === 'none'
      ? 'No optional inputs. Choose an item or field below to add it.'
      : (phase.kind === 'verify'
        ? 'Default verification inputs exclude breakdown, implementation and other per-task outputs. Add specific fields explicitly.'
        : 'Defaults include the usual items for this role and typed outputs from earlier phases. Preview shows the fields for each difficulty.') }),
    usesHandoff ? yamlNote('Written as `handoff`, the older name. Editing here writes `inputs` instead.') : null,
    h('div', { class: 'pick-row' }, h('span', { class: 'pick-label', id: `${base}-items` }, 'Items'),
      h('div', { class: 'chip-toggles', role: 'group', 'aria-label': checker ? 'Checker items' : 'Built-in items' },
        chip('$defaults', 'Include defaults', 'Include role defaults alongside selected fields'), ITEMS.map((it) => chip(it, it)))),
    earlier.length ? h('div', { class: 'pick-row' }, h('span', { class: 'pick-label' }, 'Earlier phases'),
      phaseChips.length ? h('div', { class: 'chip-toggles', role: 'group', 'aria-label': checker ? 'Checker sources' : 'Earlier phases' }, phaseChips) : h('span', { class: 'hint', text: 'Their ids are item names; choose the item.' })) : null,
    earlier.length ? h('div', { class: 'pick-row' }, h('span', { class: 'pick-label' }, 'Fields'),
      h('div', { class: 'chips' }, h('ul', { class: 'chip-list', 'aria-label': 'Chosen fields' }, fieldChips), addField ? h('div', { class: 'chip-adder' }, addField) : null))
      : h('p', { class: 'hint', text: 'This is the first phase: there is nothing earlier to receive.' }),
    other.length ? yamlNote(`Also listed: ${other.join(', ')} — not an item or an earlier phase; see the problems.`) : null,
    h('div', { class: 'field-errors' }));
}

/** Declared scalar outputs of a phase (what `human.when` may test): name → decl. */
export function scalarOutputs(phase) {
  const out = {};
  if (isObj(phase.outputs)) for (const [n, d] of Object.entries(phase.outputs)) if (isObj(d) && SCALAR(d.type)) out[n] = d;
  return out;
}
