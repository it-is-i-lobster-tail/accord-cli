// Who a phase may talk to, what happens when there is no accord, and when
// the user is needed (docs/PLANS.md, "Who a phase may talk to" and "When a
// human is needed").

import { h, button } from './dom.js';
import { field, select, segmented, setKey, pruneEmpty, numberInput } from './docedit.js';
import { isObj, yamlNote, scalarOutputs, typeLabel } from './fields.js';

export const DIFFICULTIES = ['trivial', 'small', 'medium', 'large'];
const TERMINALS = [
  { value: 'ask_human', label: 'Ask me' },
  { value: 'accept', label: 'Accept the latest result' },
  { value: 'fail', label: 'Fail the objective' },
];
const TERMINAL_SET = new Set(TERMINALS.map((t) => t.value));
const HUMAN = '__human';

/** Ids of the phases before `i` (only they can be consulted). */
function earlierIds(model, i) {
  return model.phases.slice(0, i).map((p) => p && p.id).filter((id) => typeof id === 'string' && id);
}

/** Whether the plan's manager may rule disputes ({consult: manager}). */
export function managerRules(model) {
  const m = model.manager;
  if (!isObj(m) || m.enabled === false) return false;
  return Array.isArray(m.can) && m.can.includes('rule_disputes');
}

// -------------------------------------------------------------- talk_to

function talkRow(entry, j, i, ctx) {
  const base = `phases[${i}].talk_to[${j}]`;
  const model = ctx.model;
  const list = model.phases[i].talk_to;
  const earlier = earlierIds(model, i);
  const set = (fn, rr) => ctx.update((m) => fn(m.phases[i].talk_to[j], m.phases[i]), { rerender: rr });
  if (!isObj(entry) || (entry.phase === undefined && entry.human !== true)) {
    return h('li', { class: 'talk-row', dataset: { path: base } }, yamlNote('An entry the form cannot show — edit in YAML.'), h('div', { class: 'field-errors' }));
  }
  const target = entry.human === true ? HUMAN : entry.phase;
  const taken = new Set(list.map((e, k) => (k === j || !isObj(e) ? null : (e.human === true ? HUMAN : e.phase))));
  const opts = earlier.filter((id) => !taken.has(id)).map((id) => ({ value: id, label: `Phase ${id}`, group: 'Earlier phases' }));
  if (!taken.has(HUMAN)) opts.push({ value: HUMAN, label: 'The user', group: 'People' });
  const who = entry.human === true ? 'the user' : entry.phase;
  return h('li', { class: 'talk-row', dataset: { path: base } },
    h('div', { class: 'talk-cell', dataset: { path: `${base}.${entry.human === true ? 'human' : 'phase'}` } },
      select(target, opts, (v) => set((e) => {
        if (v === HUMAN) { delete e.phase; e.human = true; } else { delete e.human; e.phase = v; }
      }, true), { label: `Contact ${j + 1}` })),
    h('div', { class: 'talk-cell', dataset: { path: `${base}.when` } },
      segmented(`when-${i}-${j}`, entry.when === 'no_accord' ? 'no_accord' : 'anytime', [
        { value: 'anytime', label: 'Anytime', title: 'The agent may ask while it works' },
        { value: 'no_accord', label: 'No accord', title: 'Only as an escalation step when there is no accord' },
      ], (v) => set((e) => { e.when = v; }), { label: `When ${who} may be asked` })),
    h('div', { class: 'talk-cell talk-max', dataset: { path: `${base}.max` } },
      numberInput(entry.max, (v) => set((e) => setKey(e, 'max', v)), { placeholder: 'No limit', label: `Most consultations of ${who}` })),
    button('', () => ctx.update((m) => {
      const p = m.phases[i];
      p.talk_to.splice(j, 1);
      if (!p.talk_to.length) delete p.talk_to;
    }, { rerender: true }), { variant: 'ghost', icon: 'x', small: true, label: `Remove contact ${who}`, class: 'btn-sq' }),
    h('div', { class: 'field-errors' }));
}

function talkBlock(phase, i, ctx) {
  const base = `phases[${i}]`;
  const list = Array.isArray(phase.talk_to) ? phase.talk_to : [];
  const earlier = earlierIds(ctx.model, i);
  const taken = new Set(list.map((e) => (isObj(e) ? (e.human === true ? HUMAN : e.phase) : null)));
  const nextTarget = earlier.find((id) => !taken.has(id)) || (taken.has(HUMAN) ? null : HUMAN);
  const notArray = phase.talk_to !== undefined && !Array.isArray(phase.talk_to);
  return h('div', { class: 'data-block', dataset: { path: `${base}.talk_to` } },
    h('div', { class: 'block-head' },
      h('span', { class: 'block-title', text: 'Talks to' }),
      list.length ? null : h('span', { class: 'pill', text: 'Nobody' })),
    list.length ? h('div', { class: 'talk-head', 'aria-hidden': 'true' }, h('span', { text: 'Who' }), h('span', { text: 'When' }), h('span', { text: 'At most' }), h('span'))
      : h('p', { class: 'hint', text: earlier.length
        ? 'Its agents may consult no other phase. They may still ask you if questions are allowed.'
        : 'The first phase can only ask you: there is no earlier phase to consult.' }),
    notArray ? yamlNote('Not a list — edit in YAML.') : null,
    list.length ? h('ul', { class: 'talk-list' }, list.map((e, j) => talkRow(e, j, i, ctx))) : null,
    h('div', { class: 'field-errors' }),
    notArray ? null : h('div', {}, button('Add contact', () => ctx.update((m) => {
      const p = m.phases[i];
      p.talk_to = Array.isArray(p.talk_to) ? p.talk_to : [];
      p.talk_to.push(nextTarget === HUMAN ? { human: true, when: 'anytime' } : { phase: nextTarget, when: 'anytime' });
    }, { rerender: true }), { icon: 'plus', small: true, disabled: !nextTarget, title: nextTarget ? undefined : 'Every earlier phase and the user are listed' })));
}

// ---------------------------------------------------------- no accord

/** Splits a chain into consult targets and the final step, or null when the form cannot show it. */
export function parseChain(v) {
  if (v === undefined || v === null) return { consults: [], terminal: undefined };
  if (typeof v === 'string') return TERMINAL_SET.has(v) ? { consults: [], terminal: v } : null;
  if (!Array.isArray(v)) return null;
  const consults = [];
  let terminal;
  for (let k = 0; k < v.length; k += 1) {
    const s = v[k];
    if (terminal !== undefined) return null;
    if (typeof s === 'string' && TERMINAL_SET.has(s)) terminal = s;
    else if (isObj(s) && Object.keys(s).length === 1 && typeof s.consult === 'string') consults.push(s.consult);
    else return null;
  }
  return { consults, terminal };
}

/** The YAML value of a chain: nothing, a plain terminal, or a list. */
export function chainValue(consults, terminal) {
  if (!consults.length) return terminal;
  return consults.map((c) => ({ consult: c })).concat(terminal ? [terminal] : []);
}

/** A human label for a chain value. */
export function chainText(v) {
  const c = parseChain(v);
  if (!c) return 'custom (see YAML)';
  const parts = c.consults.map((x) => `consult ${x}`);
  parts.push((TERMINALS.find((t) => t.value === c.terminal) || { label: 'ask me' }).label.toLowerCase());
  return parts.join(' → ');
}

/**
 * The ordered step editor. `get(phase)` / `put(phase, value)` read and write
 * the chain; `path` is where problems land.
 */
export function chainEditor({ phase, i, ctx, path, get, put, title }) {
  const value = get(phase);
  const parsed = parseChain(value);
  const model = ctx.model;
  if (!parsed) {
    return h('div', { class: 'chain', dataset: { path } },
      h('span', { class: 'block-sub', text: title }),
      yamlNote(`The steps written in YAML (${JSON.stringify(value)}) are not something the form can edit — edit in YAML.`),
      h('div', { class: 'field-errors' }));
  }
  const { consults, terminal } = parsed;
  const write = (nextConsults, nextTerminal) => ctx.update((m) => put(m.phases[i], chainValue(nextConsults, nextTerminal)), { rerender: true });
  const move = (k, d) => {
    const next = consults.slice();
    const [x] = next.splice(k, 1);
    next.splice(k + d, 0, x);
    write(next, terminal).then(() => focusStep(path, x, d));
  };
  const earlier = earlierIds(model, i);
  const rules = managerRules(model);
  const addOpts = earlier.filter((id) => !consults.includes(id)).map((id) => ({ value: id, label: `Consult ${id}`, group: 'Consult an earlier phase' }));
  const steps = consults.map((c, k) => {
    const name = c === 'manager' ? 'the manager' : c;
    return h('li', { class: 'chain-step', dataset: { path: `${path}[${k}]` } },
      h('span', { class: 'chain-num', text: String(k + 1), 'aria-hidden': 'true' }),
      h('span', { class: 'chain-text' }, 'Consult ', h('strong', { text: name }), h('span', { class: 'chain-sub', text: c === 'manager' ? ' — rules the dispute' : ' — its author rules, one more round runs' })),
      h('span', { class: 'chain-actions' },
        button('', () => move(k, -1), { variant: 'ghost', icon: 'up', small: true, label: `Move consult ${c} up`, disabled: k === 0, class: 'btn-sq' }),
        button('', () => move(k, 1), { variant: 'ghost', icon: 'down', small: true, label: `Move consult ${c} down`, disabled: k === consults.length - 1, class: 'btn-sq' }),
        button('', () => write(consults.filter((_, x) => x !== k), terminal), { variant: 'ghost', icon: 'x', small: true, label: `Remove consult ${c}`, class: 'btn-sq' })),
      h('div', { class: 'field-errors' }));
  });
  const adder = h('select', { class: 'input select select-sm', 'aria-label': `Add a step to: ${title}`, on: { change: (e) => { if (e.target.value) write(consults.concat(e.target.value), terminal); } } },
    h('option', { value: '', text: 'Add a step…' }));
  const groups = {};
  for (const o of addOpts) {
    groups[o.group] = groups[o.group] || h('optgroup', { label: o.group });
    groups[o.group].append(h('option', { value: o.value, text: o.label }));
  }
  Object.values(groups).forEach((g) => adder.append(g));
  if (!consults.includes('manager')) {
    adder.append(h('optgroup', { label: 'Manager' }, h('option', {
      value: 'manager', disabled: !rules,
      text: rules ? 'Consult the manager' : 'Consult the manager (needs the manager ability “rule disputes”)',
    })));
  }
  const terminalSel = select(terminal, TERMINALS, (v) => write(consults, v), { placeholder: consults.length ? 'Ask me (default)' : 'Default (ask me)', label: `Final step: ${title}` });
  return h('div', { class: 'chain', dataset: { path } },
    h('div', { class: 'block-head' }, h('span', { class: 'block-sub', text: title })),
    steps.length ? h('ol', { class: 'chain-list' }, steps) : null,
    h('div', { class: 'chain-add' }, adder),
    h('div', { class: 'chain-final', dataset: { path: `${path}[${consults.length}]` } },
      h('span', { class: 'chain-num chain-num-end', text: String(consults.length + 1), 'aria-hidden': 'true' }),
      h('span', { class: 'chain-final-label', text: consults.length ? 'Then' : 'Finally' }),
      terminalSel),
    h('p', { class: 'hint', text: 'Steps run in order, each after one more round without accord. The final step ends the chain: nothing can follow it.' }),
    h('div', { class: 'field-errors' }));
}

function focusStep(path, target, d) {
  const btns = [...document.querySelectorAll(`[data-path^="${CSS.escape(path)}"] .chain-actions button`)];
  const pick = (dir) => btns.find((b) => b.getAttribute('aria-label') === `Move consult ${target} ${dir}` && !b.disabled);
  const b = pick(d < 0 ? 'up' : 'down') || pick(d < 0 ? 'down' : 'up');
  if (b) b.focus();
}

/** The Communication group body. */
export function communicationGroup(phase, i, ctx, env) {
  const base = `phases[${i}]`;
  const mut = (fn, rr) => ctx.update((m) => fn(m.phases[i], m), { rerender: rr });
  const check = isObj(phase.check) ? phase.check : null;
  const corrections = phase.kind === 'verify' || phase.max_correction_rounds !== undefined || phase.on_no_accord !== undefined;
  const defaults = isObj(ctx.model.defaults) ? ctx.model.defaults : {};
  const chains = [];
  if (check) {
    chains.push(chainEditor({
      phase, i, ctx, path: `${base}.check.on_no_accord`, title: 'If author and checker reach no accord',
      get: (p) => p.check && p.check.on_no_accord,
      put: (p, v) => setKey(p.check, 'on_no_accord', v),
    }));
  }
  if (corrections) {
    chains.push(chainEditor({
      phase, i, ctx, path: `${base}.on_no_accord`, title: 'If corrections run out (implementer and tester disagree)',
      get: (p) => p.on_no_accord,
      put: (p, v) => setKey(p, 'on_no_accord', v),
    }));
  }
  return h('div', { class: 'group-body' },
    talkBlock(phase, i, ctx),
    h('div', { class: 'grid grid-2' },
      field('Agents may ask me questions', select(phase.questions, [{ value: 'allowed', label: 'Allowed' }, { value: 'forbidden', label: 'Forbidden' }],
        (v) => mut((p) => setKey(p, 'questions', v)), { placeholder: `Plan default (${defaults.questions || 'allowed'})` }),
      { path: `${base}.questions`, hint: 'A “the user” contact above decides on its own.' }),
      field('Interface requests', numberInput(phase.max_interface_requests, (v) => mut((p) => setKey(p, 'max_interface_requests', v)), {
        min: 0, placeholder: String(defaults.max_interface_requests ?? 3),
      }), { path: `${base}.max_interface_requests`, hint: `How often its agents may ask you to extend the plan. Empty: the plan default (${defaults.max_interface_requests ?? 3}); 0 turns it off.` })),
    h('div', { class: 'data-block' },
      h('div', { class: 'block-head' }, h('span', { class: 'block-title', text: 'If no accord' })),
      chains.length ? chains : h('p', { class: 'hint', text: 'Turn on “Checked by a second agent” to set what happens when author and checker disagree.' }),
      env && env.chainNote ? h('p', { class: 'hint', text: env.chainNote }) : null));
}

// ------------------------------------------------------- when needed

const COND_KINDS = [
  { value: 'difficulty', label: 'Difficulty is…' },
  { value: 'output', label: 'An output has a value…' },
  { value: 'rounds_over', label: 'Rounds went over…' },
  { value: 'consulted', label: 'A consultation was needed' },
];

function condKind(c) {
  if (!isObj(c) || Object.keys(c).length !== 1) return null;
  const k = Object.keys(c)[0];
  return COND_KINDS.some((x) => x.value === k) ? k : null;
}

function valueChips(values, options, onChange, label) {
  const set = new Set(values);
  return h('div', { class: 'chip-toggles', role: 'group', 'aria-label': label }, options.map((o) => {
    const opt = typeof o === 'string' ? { value: o, label: o } : o;
    const b = h('button', {
      type: 'button', class: 'chip-toggle', 'aria-pressed': set.has(opt.value) ? 'true' : 'false', text: opt.label,
      on: {
        click: () => {
          if (set.has(opt.value)) set.delete(opt.value); else set.add(opt.value);
          onChange(options.map((x) => (typeof x === 'string' ? x : x.value)).filter((v) => set.has(v)));
        },
      },
    });
    return b;
  }));
}

/** The editor of one `output` condition field's value(s), typed by the field. */
function outputValue(decl, value, onChange, label) {
  const values = Array.isArray(value) ? value : (value === undefined ? [] : [value]);
  if (decl.type === 'bool') {
    return segmented('bool', value === false ? 'false' : 'true', [{ value: 'true', label: 'Yes' }, { value: 'false', label: 'No' }],
      (v) => onChange(v === 'true'), { label });
  }
  if (decl.type === 'enum') {
    return valueChips(values, Array.isArray(decl.values) ? decl.values : [], (v) => onChange(v.length === 1 ? v[0] : (v.length ? v : undefined)), label);
  }
  const num = decl.type === 'int' || decl.type === 'float';
  return h('input', {
    type: 'text', class: ['input', 'mono'], value: values.join(', '), 'aria-label': label,
    placeholder: num ? 'e.g. 3, 5' : 'value, or several separated by commas', autocomplete: 'off', spellcheck: 'false',
    on: {
      change: (e) => {
        const parts = e.target.value.split(',').map((s) => s.trim()).filter(Boolean).map((s) => (num && s !== '' && !Number.isNaN(Number(s)) ? Number(s) : s));
        onChange(parts.length === 1 ? parts[0] : (parts.length ? parts : undefined));
      },
    },
  });
}

function condRow(c, k, i, ctx, outs) {
  const base = `phases[${i}].human.when[${k}]`;
  const kind = condKind(c);
  const set = (fn, rr = true) => ctx.update((m) => fn(m.phases[i].human.when, m), { rerender: rr });
  const remove = button('', () => set((w) => { w.splice(k, 1); }), { variant: 'ghost', icon: 'x', small: true, label: `Remove condition ${k + 1}`, class: 'btn-sq' });
  let body;
  if (kind === 'difficulty' && Array.isArray(c.difficulty)) {
    body = valueChips(c.difficulty, DIFFICULTIES, (v) => set((w) => { w[k].difficulty = v; }, false), 'Difficulties');
  } else if (kind === 'rounds_over' && typeof c.rounds_over === 'number') {
    body = h('span', { class: 'cond-inline' }, numberInput(c.rounds_over, (v) => set((w) => { w[k].rounds_over = v ?? 1; }, false), { label: 'More rounds than', min: 0 }), h('span', { class: 'hint', text: 'rounds' }));
  } else if (kind === 'consulted' && c.consulted === true) {
    body = h('span', { class: 'hint', text: 'The phase needed a consultation or a ruling.' });
  } else if (kind === 'output' && isObj(c.output)) {
    const names = Object.keys(c.output);
    const unknown = names.filter((n) => !outs[n]);
    if (unknown.length) {
      body = yamlNote(`Tests ${unknown.join(', ')}, not a declared scalar output of this phase — edit in YAML or declare it.`);
    } else {
      const free = Object.keys(outs).filter((n) => !names.includes(n));
      body = h('div', { class: 'cond-output' },
        names.map((n) => h('div', { class: 'cond-field', dataset: { path: `${base}.output.${n}` } },
          h('code', { class: 'cond-name', text: n }),
          h('span', { class: 'cond-eq', text: '=' }),
          outputValue(outs[n], c.output[n], (v) => set((w) => { if (v === undefined) delete w[k].output[n]; else w[k].output[n] = v; }, outs[n].type !== 'enum'), `Value of ${n}`),
          names.length > 1 ? button('', () => set((w) => { delete w[k].output[n]; }), { variant: 'ghost', icon: 'x', small: true, label: `Stop testing ${n}`, class: 'btn-sq' }) : null,
          h('div', { class: 'field-errors' }))),
        free.length ? (() => {
          const s = select(undefined, free.map((n) => ({ value: n, label: `${n} (${typeLabel(outs[n])})` })), (v) => set((w) => { if (v) w[k].output[v] = defaultValue(outs[v]); }), { placeholder: 'And also…', label: 'Also test another output' });
          s.classList.add('select-sm');
          return s;
        })() : null);
    }
  } else {
    body = yamlNote('A condition the form cannot show — edit in YAML.');
  }
  const label = (COND_KINDS.find((x) => x.value === kind) || { label: 'Condition' }).label;
  return h('li', { class: 'cond-row', dataset: { path: base } },
    h('span', { class: 'cond-kind', text: label }),
    h('div', { class: 'cond-body' }, body),
    remove,
    h('div', { class: 'field-errors' }));
}

function defaultValue(decl) {
  if (decl.type === 'bool') return true;
  if (decl.type === 'enum') return Array.isArray(decl.values) && decl.values.length ? decl.values[decl.values.length - 1] : '';
  if (decl.type === 'int' || decl.type === 'float') return 0;
  return '';
}

function approveOf(human) {
  if (!isObj(human)) return 'never';
  const a = human.approve;
  if (a === true || a === 'always') return 'always';
  if (a === 'when') return 'when';
  return 'never';
}

/** The "When I am needed" group body. */
export function humanGroup(phase, i, ctx) {
  const base = `phases[${i}]`;
  const human = isObj(phase.human) ? phase.human : {};
  const approve = approveOf(phase.human);
  const ui = ctx.ui;
  ui.stashWhen = ui.stashWhen || {};
  const key = `${i}`;
  const outs = scalarOutputs(phase);
  const hasLoop = isObj(phase.check) || phase.kind === 'verify' || phase.max_correction_rounds !== undefined;
  const when = Array.isArray(human.when) ? human.when : [];
  const usedKinds = new Set(when.map(condKind));
  const manager = isObj(ctx.model.manager) ? ctx.model.manager : {};
  const managerApproves = manager.enabled !== false && Array.isArray(manager.can)
    && manager.can.some((a) => isObj(a) && Array.isArray(a.approve_phases) && a.approve_phases.includes(phase.id));

  const setApprove = (v) => ctx.update((m) => {
    const p = m.phases[i];
    const hm = isObj(p.human) ? p.human : {};
    if (approveOf(hm) === 'when' && Array.isArray(hm.when)) ui.stashWhen[key] = hm.when;
    if (v === 'never') { delete hm.approve; delete hm.when; } else if (v === 'always') { hm.approve = 'always'; delete hm.when; } else {
      hm.approve = 'when';
      hm.when = ui.stashWhen[key] && ui.stashWhen[key].length ? ui.stashWhen[key] : [{ difficulty: ['large'] }];
    }
    p.human = hm;
    pruneEmpty(p, 'human');
  }, { rerender: true });

  const addCond = (kind) => ctx.update((m) => {
    const hm = m.phases[i].human;
    hm.when = Array.isArray(hm.when) ? hm.when : [];
    if (kind === 'difficulty') hm.when.push({ difficulty: ['large'] });
    else if (kind === 'rounds_over') hm.when.push({ rounds_over: 2 });
    else if (kind === 'consulted') hm.when.push({ consulted: true });
    else if (kind === 'output') {
      const n = Object.keys(outs)[0];
      hm.when.push({ output: { [n]: defaultValue(outs[n]) } });
    }
  }, { rerender: true });

  const addOpts = [
    { value: 'difficulty', label: 'Difficulty is…', disabled: false },
    { value: 'output', label: Object.keys(outs).length ? 'An output has a value…' : 'An output has a value… (declare a scalar output first)', disabled: !Object.keys(outs).length },
    { value: 'rounds_over', label: hasLoop ? 'Rounds went over…' : 'Rounds went over… (needs a check or corrections)', disabled: !hasLoop },
    { value: 'consulted', label: 'A consultation was needed', disabled: usedKinds.has('consulted') },
  ];
  const adder = h('select', { class: 'input select select-sm', 'aria-label': 'Add a condition', on: { change: (e) => { if (e.target.value) addCond(e.target.value); } } },
    h('option', { value: '', text: 'Add a condition…' }),
    addOpts.map((o) => h('option', { value: o.value, text: o.label, disabled: o.disabled })));

  const notes = [];
  const extra = Object.keys(human).filter((k) => k !== 'approve' && k !== 'when');
  if (extra.length) notes.push(yamlNote(`Also set in YAML: ${extra.join(', ')}.`));
  if (human.approve !== undefined && !['always', 'never', 'when', true, false].includes(human.approve)) notes.push(yamlNote(`approve: ${JSON.stringify(human.approve)} is not a value the form knows.`));

  return h('div', { class: 'group-body' },
    field('I approve the result', segmented(`approve-${i}`, approve, [
      { value: 'never', label: 'Never', title: 'The next phase starts on its own' },
      { value: 'always', label: 'Always', title: 'Before the next phase starts' },
      { value: 'when', label: 'When…', title: 'Only when one of the conditions matches' },
    ], setApprove, { label: 'When I approve the result' }), {
      path: `${base}.human.approve`,
      hint: approve === 'never' ? 'The next phase starts without asking you.'
        : approve === 'always' ? 'You approve before the next phase starts.'
          : 'You approve only when any condition below matches.',
    }),
    notes,
    approve === 'when' ? h('div', { class: 'conds', dataset: { path: `${base}.human.when` } },
      h('span', { class: 'block-sub', text: 'Ask me when any of these matches' }),
      when.length ? h('ul', { class: 'cond-list' }, when.map((c, k) => condRow(c, k, i, ctx, outs))) : h('p', { class: 'hint', text: 'Add at least one condition.' }),
      h('div', { class: 'field-errors' }),
      h('div', { class: 'chain-foot' }, adder)) : null,
    managerApproves && approve !== 'never' ? h('p', { class: 'hint hint-accent', text: 'The manager may give this approval for you (ability “approve phases”).' }) : null,
    h('p', { class: 'hint', text: 'You are also asked when a no-accord chain reaches “Ask me”, when attempts run out, and when an agent with “the user” as a contact asks.' }));
}
