// Selector: which plan runs, at which difficulty, with which skips.

import { emit } from './yaml.js';
import { api, revision } from './api.js';
import { h, clear, button, icon, errorState, badge } from './dom.js';
import { docEditor, field, select, textArea, toggle, segmented, chipToggles, setKey, pruneEmpty, section } from './docedit.js';
import { profileOptions, DIFFICULTIES } from './planform.js';
import { pageHead, saveFlow, loading, navigate } from './app.js';

export const MODES = [
  { value: 'agent', label: 'Agent decides', title: 'A selector agent judges the difficulty; the rules map it to a plan' },
  { value: 'fixed', label: 'Fixed', title: 'Use the default difficulty without asking an agent' },
  { value: 'ask', label: 'Ask me', title: 'You pick plan and difficulty for each objective' },
];

const MODE_HINT = {
  agent: 'The first job of an objective is “select”: an agent reads the objective and reports a difficulty. The rules below turn it into a plan and skips.',
  fixed: 'No selector job. The default difficulty selects a plan using the rules below.',
  ask: 'You are asked for the plan and difficulty when an objective starts.',
};

/** Per-difficulty rules: plan dropdown + skip toggles limited to that plan's phases. */
export function rulesTable(rules, plans, onChange, basePath) {
  const r = rules && typeof rules === 'object' ? rules : {};
  const planOpts = plans.filter((p) => p.valid).map((p) => ({ value: p.name, label: p.name }));
  const table = h('table', { class: 'rules', dataset: { path: basePath } });
  table.append(h('thead', {}, h('tr', {},
    h('th', { scope: 'col', text: 'Difficulty' }), h('th', { scope: 'col', text: 'Plan' }), h('th', { scope: 'col', text: 'Skip phases' }))));
  const tbody = h('tbody');
  for (const d of DIFFICULTIES) {
    const rule = r[d] && typeof r[d] === 'object' ? r[d] : null;
    const plan = rule ? plans.find((p) => p.name === rule.plan) : null;
    const path = `${basePath}.${d}`;
    const planSel = select(rule ? rule.plan : undefined, planOpts, (v) => onChange((rs) => {
      if (!v) delete rs[d];
      else rs[d] = { plan: v };
    }, true), { placeholder: 'No rule', label: `Plan for ${d}` });
    const skipCell = plan && plan.phases.length
      ? chipToggles(rule.skip, plan.phases.map((p) => ({ value: p.id, label: p.id, title: `${p.kind}${p.optional ? ', optional' : ''}` })),
        (v) => onChange((rs) => { setKey(rs[d], 'skip', v); }), { label: `Phases to skip at ${d}` })
      : h('span', { class: 'muted', text: rule ? '—' : 'Uses the default plan' });
    tbody.append(h('tr', {},
      h('th', { scope: 'row' }, h('span', { class: ['diff-chip', `diff-${d}`], text: d })),
      h('td', { dataset: { path: `${path}.plan` } }, h('div', { dataset: { path } }, planSel, h('div', { class: 'field-errors' })), h('div', { class: 'field-errors' })),
      h('td', { dataset: { path: `${path}.skip` } }, skipCell, h('div', { class: 'field-errors' }))));
  }
  table.append(tbody);
  return h('div', { class: 'table-wrap' }, table, h('div', { class: 'field-errors' }));
}

function selectorForm(env) {
  return (ctx) => {
    const m = ctx.model;
    const mode = m.mode || 'fixed';
    const agent = m.agent && typeof m.agent === 'object' ? m.agent : {};
    const planOpts = env.plans.filter((p) => p.valid).map((p) => ({ value: p.name, label: p.name }));
    const up = (fn, rerender) => ctx.update(fn, { rerender });

    const modeSec = section('Mode', null,
      field('How a plan is chosen', segmented('mode', mode, MODES, (v) => up((x) => { x.mode = v; }, true), { label: 'Mode' }), { path: 'mode', hint: MODE_HINT[mode] }));

    const defaults = section('Defaults', 'The default plan applies when the chosen difficulty has no rule.',
      h('div', { class: 'grid grid-2' },
        field('Default plan', select(m.default_plan, planOpts, (v) => up((x) => setKey(x, 'default_plan', v)), { placeholder: 'full (built-in default)' }), { path: 'default_plan' }),
        field('Default difficulty', select(m.default_difficulty, DIFFICULTIES, (v) => up((x) => setKey(x, 'default_difficulty', v)), { placeholder: 'medium (built-in default)' }), { path: 'default_difficulty' })));

    const starter = env.starter;
    const missing = DIFFICULTIES.filter((d) => !m.rules?.[d] && starter?.rules[d]);
    const fill = starter && (!String(agent.instructions ?? "").trim() || missing.length)
      ? button('Fill missing defaults', () => up((x) => {
        x.agent ||= {};
        if (!String(x.agent.instructions ?? "").trim()) x.agent.instructions = starter.agent.instructions;
        x.rules ||= {};
        for (const d of missing) x.rules[d] = structuredClone(starter.rules[d]);
      }, true), { small: true, title: 'Add starter instructions and rules only where blank' }) : null;
    const agentSec = mode === 'agent' ? section('Selector agent', 'Reads the objective and the repository read-only and reports a difficulty with a rationale.',
      fill ? h('div', {}, fill) : null,
      field('Profile', select(agent.profile, profileOptions(env.profiles), (v) => up((x) => { x.agent = x.agent || {}; setKey(x.agent, 'profile', v); pruneEmpty(x, 'agent'); }), { placeholder: 'Choose a profile…' }), { path: 'agent.profile' }),
      field('Instructions', textArea(agent.instructions, (v) => up((x) => { x.agent = x.agent || {}; setKey(x.agent, 'instructions', v); pruneEmpty(x, 'agent'); }), { rows: 9, placeholder: 'How to judge difficulty' }), { path: 'agent.instructions' }),
      h('div', { class: 'toggles' },
        toggle('Agent levels follow difficulty', m.agent_levels !== false, (v) => up((x) => setKey(x, 'agent_levels', v ? undefined : false)), { path: 'agent_levels', hint: 'Off: every agent uses its default profile.' }),
        toggle('May skip optional phases', m.may_skip_optional !== false, (v) => up((x) => setKey(x, 'may_skip_optional', v ? undefined : false)), { path: 'may_skip_optional', hint: 'Phases marked optional in the plan.' }))) : null;

    const confirmSec = section('Confirmation', null,
      field('Ask me to confirm the selection', segmented('confirm', m.confirm || 'never', [
        { value: 'never', label: 'Never' }, { value: 'large', label: 'Large only' }, { value: 'always', label: 'Always' },
      ], (v) => up((x) => { x.confirm = v; }), { label: 'Confirm' }), { path: 'confirm', hint: 'You can accept or pick a different plan, difficulty or skips.' }));

    const rulesSec = section('Rules', 'Map each difficulty to a plan. Skips must exist in that plan and leave a valid plan.',
      rulesTable(m.rules, env.plans, (fn, rerender) => up((x) => { x.rules = x.rules || {}; fn(x.rules); pruneEmpty(x, 'rules'); }, rerender), 'rules'));

    return h('div', { class: 'form' }, modeSec, defaults, agentSec, rulesSec, confirmSec);
  };
}

export async function selectorPage(main) {
  clear(main);
  main.append(loading());
  let doc; let plans; let profiles;
  try {
    [doc, plans, profiles] = await Promise.all([api.selector(), api.plans(), api.profiles()]);
    if (!doc.exists && doc.starter) {
      doc.parsed = doc.starter;
      doc.yaml = emit('selector', doc.starter);
      doc.problems = (await api.validateSelector(doc.yaml)).problems;
    }
  } catch (e) {
    clear(main).append(pageHead('Selector', null), h('div', { class: 'page-body' }, errorState('Could not load the selector', e, () => selectorPage(main))));
    return {};
  }
  const starter = doc.starter;
  const env = { plans, profiles, starter };
  const saveBtn = button('Save', () => onSave(), { variant: 'primary', disabled: true });
  const status = h('span', { class: 'save-status', 'aria-live': 'polite' });
  const head = pageHead('Selector', 'Which plan an objective runs, at which difficulty, and which phases it skips.', status,
    button('History', () => navigate('#/history?file=selector.yaml'), { icon: 'history' }), saveBtn);
  const draft = badge('Not created yet', 'neutral');
  if (!doc.exists) head.querySelector('.page-title').append(draft);
  const editor = docEditor({
    doc: 'selector',
    yaml: doc.yaml, parsed: doc.parsed, problems: doc.problems,
    dirty: false,
    validate: (y) => api.validateSelector(y),
    renderForm: selectorForm(env),
    formBanner: () => (doc.exists ? null : h('div', { class: 'banner banner-info' }, icon('info', 16),
      h('div', {}, h('span', { text: 'Accord currently runs full at medium. Choose Agent decides to review the starter instructions. Save to activate your changes.' })))),
    onChange: (st) => statusFor(st, saveBtn, status),
  });
  async function onSave() {
    const st = editor.state();
    const baseline = doc.exists ? doc.yaml : null;
    const r = await saveFlow({ file: 'selector.yaml', save: async (msg) => api.saveSelector(st.yaml, msg, await revision(baseline)) });
    if (r) { draft.remove(); doc.exists = true; doc.yaml = st.yaml; editor.markSaved(st.yaml); }
  }
  clear(main).append(head, editor.el);
  return { dirty: () => editor.state().dirty };
}

export function statusFor(st, saveBtn, status) {
  saveBtn.disabled = !st.dirty || !st.valid || st.validating;
  saveBtn.title = !st.valid ? 'Fix the problems first' : (!st.dirty ? 'No changes' : '');
  clear(status);
  if (!st.valid) status.append(h('span', { class: 'status-bad' }, icon('alert', 14), h('span', { text: 'Invalid — cannot save' })));
  else if (st.validating) status.append(h('span', { class: 'muted', text: 'Checking…' }));
  else if (st.dirty) status.append(h('span', { class: 'status-dirty', text: 'Unsaved changes' }));
}
