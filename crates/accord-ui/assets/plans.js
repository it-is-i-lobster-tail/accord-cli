// Plans: the list and the plan editor.

import { api, revision } from './api.js';
import { h, clear, button, badge, toast, dialog, emptyState, errorState, shortId, icon, debounce } from './dom.js';
import { docEditor, chipToggles, segmented } from './docedit.js';
import { planForm, DIFFICULTIES } from './planform.js';
import { emit } from './yaml.js';
import { flowTab } from './flow.js';
import { typeLabel } from './fields.js';
import { NEVER, ABILITIES } from './manager.js';
import { navigate, pageHead, saveFlow, loading } from './app.js';

const SOURCE = {
  builtin: ['Built-in', 'neutral', 'Compiled into Accord'],
  user: ['Custom', 'accent', 'Your plan'],
  override: ['Override', 'warn', 'Your file replaces the built-in plan of the same name'],
};

// --------------------------------------------------------------------- list

export async function plansList(main) {
  clear(main);
  const head = pageHead('Plans', 'The phases an objective goes through, who does each one and how agreement is checked.',
    button('New plan', () => navigate('#/plans/new'), { variant: 'primary', icon: 'plus' }));
  const body = h('div', { class: 'page-body' }, loading());
  main.append(head, body);
  let plans;
  try {
    plans = await api.plans();
  } catch (e) {
    clear(body).append(errorState('Could not load plans', e, () => plansList(main)));
    return {};
  }
  clear(body);
  if (!plans.length) {
    body.append(emptyState('No plans yet', 'Create a plan to describe how objectives are run.', button('New plan', () => navigate('#/plans/new'), { variant: 'primary', icon: 'plus' })));
    return {};
  }
  const grid = h('ul', { class: 'plan-grid', 'aria-label': 'Plans' });
  for (const p of plans) {
    const [srcLabel, srcKind, srcTitle] = SOURCE[p.source] || SOURCE.user;
    const phases = h('ul', { class: 'phase-chips', 'aria-label': 'Phases' },
      p.phases.map((ph) => h('li', { class: ['phase-chip', ph.optional && 'phase-chip-optional'], title: `${ph.id} (${ph.kind})${ph.optional ? ', optional' : ''}`, text: ph.id })));
    grid.append(h('li', {},
      h('a', { class: ['plan-card', !p.valid && 'plan-card-invalid'], href: `#/plans/${encodeURIComponent(p.name)}` },
        h('div', { class: 'plan-card-head' },
          h('h2', { class: 'plan-card-name', text: p.name }),
          h('div', { class: 'badges' },
            p.valid ? null : badge('Invalid', 'danger', `${p.problems.length} problem${p.problems.length === 1 ? '' : 's'}`),
            badge(srcLabel, srcKind, srcTitle))),
        p.description ? h('p', { class: 'plan-card-desc', text: p.description }) : h('p', { class: 'plan-card-desc muted', text: 'No description.' }),
        p.use_when ? h('p', { class: 'plan-card-use' }, h('span', { class: 'label', text: 'Use when' }), h('span', { text: p.use_when })) : null,
        p.phases.length ? phases : null,
        !p.valid && p.problems[0] ? h('p', { class: 'plan-card-problem' }, icon('alert', 13), h('span', { text: p.problems[0].message })) : null)));
  }
  body.append(grid);
  return {};
}

// ------------------------------------------------------------------ preview

// -------------------------------------------------------- preview details

const STEP_LABEL = { ask_human: 'ask you', accept: 'accept the latest', fail: 'fail the objective' };
function stepText(st) { return st.step === 'consult' ? `consult ${st.target === 'manager' ? 'the manager' : st.target}` : (STEP_LABEL[st.step] || st.step); }
function chainLabel(na) { return na && na.steps ? na.steps.map(stepText).join(' → ') : '—'; }
function chainNode(na) {
  if (!na || !na.steps) return h('span', { class: 'muted', text: '—' });
  return h('span', { class: 'pv-chain' },
    na.steps.map((st, k) => [k ? h('span', { class: 'pv-arrow', text: ' → ', 'aria-hidden': 'true' }) : null, h('span', { class: ['pv-step', st.step === 'consult' && 'pv-step-consult'], text: stepText(st) })]),
    na.passed_over && na.passed_over.length ? h('span', { class: 'pv-passed', text: ` (passed over: ${na.passed_over.map(stepText).join(', ')})` }) : null);
}
function row(label, value) {
  return [h('dt', { text: label }), h('dd', {}, value)];
}
function detailMeta(ph, r) {
  const parts = [ph.kind, ph.agent.name];
  const outs = Object.keys(ph.outputs.declared || {}).length;
  if (outs) parts.push(`${outs} output${outs === 1 ? '' : 's'}`);
  if (ph.talk_to.length) parts.push(`talks to ${ph.talk_to.map((t) => (t.human ? 'you' : t.phase)).join(', ')}`);
  const need = neededText(ph, r);
  if (need !== 'not for approval') parts.push(`you: ${need}`);
  return parts.join(' · ');
}
function receives(inputs) {
  if (!inputs) return h('span', { class: 'muted', text: 'Default' });
  if (!inputs.length) return h('span', { class: 'muted', text: 'None' });
  return h('span', { class: 'pv-chips' }, inputs.map((x) => h('code', { class: 'pv-chip', text: x === '$defaults' ? 'Defaults' : x.replace('.', ' → ') })));
}
function fieldList(map) {
  return Object.entries(map).map(([n, d]) => h('code', { class: 'pv-chip', title: (d && d.description) || undefined },
    `${n}: ${typeLabel(d)}${d && d.required === false ? '?' : ''}`));
}
function publishes(ph) {
  const o = ph.outputs || {};
  const declared = fieldList(o.declared || {});
  const builtin = fieldList(o.builtin || {});
  if (!declared.length && !builtin.length) return h('span', { class: 'muted', text: 'no typed fields' });
  return h('div', { class: 'pv-pub' },
    declared.length ? h('div', {}, h('span', { class: 'pv-sub', text: `declared, per ${o.scope || 'phase'}: ` }), h('span', { class: 'pv-chips' }, declared)) : null,
    builtin.length ? h('div', {}, h('span', { class: 'pv-sub', text: `built-in, per ${o.builtin_scope || 'phase'}: ` }), h('span', { class: 'pv-chips' }, builtin)) : null);
}
function talks(ph) {
  const items = ph.talk_to.map((t) => `${t.human ? 'you' : t.phase} (${t.when === 'no_accord' ? 'on no accord' : 'anytime'}${t.max ? `, at most ${t.max}` : ''})`);
  const q = ph.questions === 'forbidden' ? 'may not ask you questions' : 'may ask you questions';
  const hasHuman = ph.talk_to.some((t) => t.human);
  return h('span', { text: [items.length ? items.join(', ') : 'no other phase', hasHuman ? null : q, `interface requests: ${ph.max_interface_requests || 'off'}`].filter(Boolean).join(' · ') });
}
/** Whether a condition can match at this difficulty; `null` = not decided by difficulty. */
function condText(c, level) {
  if (c.difficulty) return c.difficulty.includes(level) ? 'always at this difficulty' : null;
  if (c.output) return `output ${Object.entries(c.output).map(([k, v]) => `${k} = ${Array.isArray(v) ? v.join(' | ') : v}`).join(' and ')}`;
  if (c.rounds_over !== undefined) return `more than ${c.rounds_over} round${c.rounds_over === 1 ? '' : 's'}`;
  if (c.consulted) return 'a consultation was needed';
  return JSON.stringify(c);
}
function neededText(ph, r) {
  const hm = ph.human || {};
  if (hm.approve === 'always' || ph.human_approve) return 'approve every result';
  if (hm.approve === 'when') {
    const texts = (hm.when || []).map((c) => condText(c, r.difficulty)).filter(Boolean);
    if (texts.includes('always at this difficulty')) return 'approve every result at this difficulty';
    return texts.length ? `approve when ${texts.join(', or ')}` : 'not for approval at this difficulty';
  }
  return 'not for approval';
}
function needed(ph, r) {
  const parts = [neededText(ph, r)];
  const chains = [ph.check && ph.check.no_accord, ph.corrections && ph.corrections.no_accord].filter(Boolean);
  if (chains.some((na) => na.steps.some((st) => st.step === 'ask_human'))) parts.push('decide when there is no accord');
  if (ph.talk_to.some((t) => t.human)) parts.push('answer questions');
  return h('span', { text: parts.join(' · ') });
}
function managerRole(ph, r) {
  const m = r.manager;
  if (!m || !m.enabled) return h('span', { class: 'muted', text: 'off — requests go straight to you' });
  const parts = ['passes your questions and answers on'];
  const chains = [ph.check && ph.check.no_accord, ph.corrections && ph.corrections.no_accord].filter(Boolean);
  if (chains.some((na) => na.steps.some((st) => st.target === 'manager'))) parts.push('rules disputes');
  if (ph.human && ph.human.manager_approves) parts.push('may approve for you');
  return h('span', { text: parts.join(' · ') });
}
function managerSummary(m) {
  if (!m) return null;
  const abilityName = (a) => {
    if (typeof a === 'string') return (ABILITIES.find((x) => x.value === a) || { label: a }).label.toLowerCase();
    if (a && a.approve_phases) return `approve phases (${a.approve_phases.join(', ')})`;
    return JSON.stringify(a);
  };
  return h('section', { class: 'pv-manager', 'aria-label': 'Manager' },
    h('h3', { class: 'pv-section-title', text: 'Manager' }),
    m.enabled
      ? h('p', {}, h('span', { text: `${m.default_agent ? 'Built-in manager' : `Agent ${m.agent ? m.agent.name : '?'}`}${m.agent && m.agent.profiles.length ? ` (${m.agent.profiles.join(' | ')})` : ''} · ` }),
        h('span', { text: m.can.length ? `can ${m.can.map(abilityName).join(', ')}` : 'thin: passes items to you and routes answers' }),
        h('span', { text: ` · at most ${m.max_turns} turns` }))
      : h('p', { text: 'Off: requests go straight to you.' }),
    m.enabled ? h('p', { class: 'hint', text: NEVER }) : null);
}

function previewTab() {
  let getYaml = () => '';
  let isValid = () => false;
  let getModel = () => ({});
  let visible = false;
  let skips = [];
  let seq = 0;
  const controls = h('div', { class: 'preview-controls' });
  const out = h('div', { class: 'preview-out', 'aria-live': 'polite' });
  const el = h('div', { class: 'preview' }, controls, out);

  function renderControls() {
    clear(controls);
    const ids = (getModel().phases || []).map((p) => p && p.id).filter(Boolean);
    skips = skips.filter((s) => ids.includes(s));
    if (!ids.length) return;
    controls.append(h('span', { class: 'field-label', text: 'Skip' }),
      chipToggles(skips, ids, (v) => { skips = v; refresh(); }, { label: 'Phases to skip in the preview' }));
  }

  const refresh = debounce(async () => {
    if (!visible) return;
    renderControls();
    if (!isValid()) {
      clear(out).append(h('div', { class: 'empty empty-inline' }, h('p', { text: 'Fix the problems in the plan to see the preview.' })));
      return;
    }
    const mine = ++seq;
    try {
      const pv = await api.previewPlan(getYaml(), skips);
      if (mine !== seq) return;
      renderPreview(pv);
    } catch (e) {
      if (mine !== seq) return;
      clear(out).append(errorState('Could not build the preview', e));
    }
  }, 250);

  function profileCell(agent) {
    if (!agent) return h('span', { class: 'muted', text: '—' });
    if (agent.selection === 'ask') return h('span', { class: 'pv-ask', text: 'ask' });
    if (agent.selection === 'pick') {
      return h('span', { class: 'pv-pick', title: 'A deterministic pick per objective' },
        h('span', { class: 'pv-pick-label', text: 'pick one' }),
        agent.profiles.map((p) => h('span', { class: 'pv-prof', text: p })));
    }
    return h('span', { class: 'pv-prof', text: agent.profiles[0] || '—' });
  }

  function renderPreview(pv) {
    clear(out);
    if (pv.problems.length) {
      out.append(h('div', { class: 'banner banner-error' }, icon('alert', 16), h('div', {}, pv.problems.map((p) => h('p', { text: p.message })))));
    }
    if (!pv.resolved.length) return;
    const first = pv.resolved[0];
    out.append(h('p', { class: 'preview-summary' },
      h('span', { text: `Acceptance: ${first.acceptance}` }),
      first.skipped.length ? h('span', { text: ` · Skipped: ${first.skipped.join(', ')}` }) : null));
    const table = h('table', { class: 'pv-table' });
    table.append(h('thead', {}, h('tr', {},
      h('th', { scope: 'col', text: 'Phase' }),
      pv.resolved.map((r) => h('th', { scope: 'col', text: r.difficulty })))));
    const tbody = h('tbody');
    const byId = pv.resolved.map((r) => new Map(r.phases.map((p) => [p.id, p])));
    for (const ph of first.phases) {
      const meta = [];
      if (ph.check) {
        meta.push(`checked by ${ph.check.agent.name}`);
        meta.push(`${ph.check.max_rounds} round${ph.check.max_rounds === 1 ? '' : 's'}${ph.check.independent_provider ? ', other provider' : ''}`);
        meta.push(`no accord: ${chainLabel(ph.check.no_accord)}`);
      }
      if (ph.produces) meta.push(ph.produces === 'changes' ? 'produces a commit' : 'produces a document');
      if (ph.human && ph.human.approve === 'when') meta.push('you approve when…');
      else if (ph.human_approve) meta.push('you approve');
      tbody.append(h('tr', { class: 'pv-author' },
        h('th', { scope: 'row', rowspan: ph.check ? 2 : 1 },
          h('div', { class: 'pv-phase' }, h('span', { text: ph.id }), ph.kind !== ph.id ? h('span', { class: ['kind-chip', ph.produces && 'kind-chip-custom'], text: ph.kind }) : null),
          h('div', { class: 'pv-agent', text: ph.agent.name }),
          meta.length ? h('ul', { class: 'pv-meta' }, meta.map((t) => h('li', { text: t }))) : null),
        byId.map((m, i) => {
          const p = m.get(ph.id);
          const prev = i > 0 ? byId[i - 1].get(ph.id) : null;
          const changed = prev && p && JSON.stringify(prev.agent.profiles) !== JSON.stringify(p.agent.profiles);
          return h('td', { class: changed && 'pv-changed' }, profileCell(p && p.agent));
        })));
      if (ph.check) {
        tbody.append(h('tr', { class: 'pv-check' }, byId.map((m, i) => {
          const p = m.get(ph.id);
          const prev = i > 0 ? byId[i - 1].get(ph.id) : null;
          const changed = prev && p && p.check && prev.check && JSON.stringify(prev.check.agent.profiles) !== JSON.stringify(p.check.agent.profiles);
          return h('td', { class: ['pv-checkcell', changed && 'pv-changed'] }, h('span', { class: 'pv-role', title: 'Checker' }, icon('check', 12)), profileCell(p && p.check && p.check.agent));
        })));
      }
    }
    table.append(tbody);
    out.append(h('div', { class: 'table-wrap' }, table),
      h('p', { class: 'hint', text: 'Each cell is the author’s profile; ticked rows are the checker’s. Highlighted cells change from the level before. “Pick one” is decided per objective.' }));
    out.append(managerSummary(first.manager), detailsSection(pv));
  }

  let detailLevel = null;
  const openDetails = new Set();
  function detailsSection(pv) {
    const levels = pv.resolved.map((r) => r.difficulty);
    if (!levels.includes(detailLevel)) detailLevel = levels.includes('medium') ? 'medium' : levels[0];
    const host = h('div', { class: 'pv-details-host' });
    const draw = () => {
      clear(host);
      const r = pv.resolved.find((x) => x.difficulty === detailLevel);
      host.append(h('ul', { class: 'pv-details' }, r.phases.map((ph) => phaseDetail(ph, r))));
    };
    draw();
    return h('section', { class: 'pv-section', 'aria-label': 'Phase details' },
      h('div', { class: 'pv-section-head' },
        h('h3', { class: 'pv-section-title', text: 'Phase details' }),
        segmented('pvlevel', detailLevel, levels, (v) => { detailLevel = v; draw(); }, { label: 'Difficulty of the details' })),
      host);
  }

  function phaseDetail(ph, r) {
    const d = h('details', { class: 'pv-detail', open: openDetails.has(ph.id) },
      h('summary', { class: 'pv-detail-sum' },
        h('span', { class: 'pv-detail-id mono', text: ph.id }),
        h('span', { class: 'pv-detail-meta', text: detailMeta(ph, r) })),
      h('dl', { class: 'pv-dl' },
        row('Author inputs', receives(ph.inputs)),
        row('Author fields', receives(ph.input_fields)),
        ph.check ? row('Checker fields', receives(ph.check.input_fields)) : null,
        row('Publishes', publishes(ph)),
        row('Talks to', talks(ph)),
        ph.check ? row('No accord', chainNode(ph.check.no_accord)) : null,
        ph.corrections ? row('Corrections run out', [h('span', { text: `after ${ph.corrections.max_rounds} round${ph.corrections.max_rounds === 1 ? '' : 's'}: ` }), chainNode(ph.corrections.no_accord)]) : null,
        row('You are needed', needed(ph, r)),
        row('Manager', managerRole(ph, r))));
    d.addEventListener('toggle', () => { if (d.open) openDetails.add(ph.id); else openDetails.delete(ph.id); });
    return h('li', {}, d);
  }

  return (apiArg) => {
    ({ getYaml, isValid, getModel } = apiArg);
    return {
      el,
      onShow() { visible = true; refresh(); },
      onYaml() { if (visible && !el.closest('[hidden]')) refresh(); else visible = false; },
    };
  };
}

// ------------------------------------------------------------------- editor

/**
 * The server's JSON sorts mapping keys; put `agents` and `kinds` back in the
 * order the YAML lists them, so form edits do not reorder the file. `order`
 * is the server's `agent_order` (authoritative); without it, and always for
 * `kinds`, the block-style YAML is scanned.
 */
export function keepAgentOrder(model, yaml, order) {
  if (!model || typeof model !== 'object') return model;
  const reorder = (key, names) => {
    const obj = model[key];
    if (!obj || typeof obj !== 'object' || Array.isArray(obj)) return;
    const ordered = {};
    for (const n of names) if (n in obj) ordered[n] = obj[n];
    for (const [k, v] of Object.entries(obj)) if (!(k in ordered)) ordered[k] = v;
    model[key] = ordered;
  };
  reorder('agents', Array.isArray(order) ? order.slice() : scanKeyOrder(yaml, 'agents'));
  reorder('kinds', scanKeyOrder(yaml, 'kinds'));
  return model;
}

function scanKeyOrder(yaml, top) {
  const names = [];
  let inside = false;
  let indent = -1;
  const head = new RegExp(`^${top}\\s*:\\s*(#.*)?$`);
  for (const line of String(yaml).split('\n')) {
    if (/^\S/.test(line)) { inside = head.test(line); indent = -1; continue; }
    if (!inside || !line.trim() || line.trim().startsWith('#')) continue;
    const m = /^( +)("[^"]+"|'[^']+'|[^\s:#][^:]*?)\s*:/.exec(line);
    if (!m) continue;
    if (indent < 0) indent = m[1].length;
    if (m[1].length === indent) names.push(m[2].replace(/^["']|["']$/g, ''));
  }
  return names;
}

function newPlanModel() {
  return {
    version: 1,
    name: 'new-plan',
    description: '',
    use_when: '',
    acceptance: 'user',
    agents: { implementer: { profile: undefined } },
    phases: [{ id: 'implement', kind: 'implement', agent: 'implementer' }],
  };
}

export async function planEditor(main, name, params) {
  clear(main);
  main.append(loading());
  let doc;
  let profiles;
  let skills;
  let schemaData = null;
  let summary = null;
  const isNew = name === 'new';
  try {
    [profiles, skills, schemaData] = await Promise.all([api.profiles(), api.skills(), api.schema().catch(() => null)]);
    if (isNew) {
      let model;
      if (params.get('from')) {
        const src = await api.plan(params.get('from'));
        model = src.parsed ? keepAgentOrder(structuredClone(src.parsed), src.yaml, src.agent_order) : newPlanModel();
        model.name = `${params.get('from')}-copy`;
      } else {
        model = newPlanModel();
        const first = profiles[0] && profiles[0].name;
        model.agents.implementer.profile = first || 'ask';
      }
      const yaml = emit('plan', model);
      const v = await api.validatePlan(yaml);
      doc = { yaml, parsed: v.parsed, problems: v.problems, agent_order: v.agent_order };
    } else {
      doc = await api.plan(name);
      const list = await api.plans();
      summary = list.find((p) => p.name === name) || null;
    }
  } catch (e) {
    clear(main).append(pageHead(isNew ? 'New plan' : name, null), h('div', { class: 'page-body' },
      errorState(e.status === 404 ? `No plan named “${name}”` : 'Could not load the plan', e, e.status === 404 ? null : () => planEditor(main, name, params))));
    return {};
  }

  const saveBtn = button('Save', () => onSave(), { variant: 'primary', disabled: true });
  const status = h('span', { class: 'save-status', 'aria-live': 'polite' });
  const actions = [];
  if (!isNew) {
    actions.push(button('Duplicate', () => navigate(`#/plans/new?from=${encodeURIComponent(name)}`), { icon: 'copy' }));
    actions.push(button('History', () => navigate(`#/history?file=${encodeURIComponent(`plans/${name}.yaml`)}`), { icon: 'history' }));
    if (summary && summary.source !== 'builtin') {
      actions.push(button(summary.source === 'override' ? 'Remove override' : 'Delete', () => onDelete(), { icon: 'trash', class: 'btn-danger-text' }));
    }
  }
  const [srcLabel, srcKind, srcTitle] = summary ? SOURCE[summary.source] : ['New', 'accent', 'Not saved yet'];
  const head = pageHead(isNew ? 'New plan' : name, null, status, ...actions, saveBtn);
  head.querySelector('.page-title').append(badge(srcLabel, srcKind, srcTitle));
  head.prepend(h('a', { class: 'crumb', href: '#/plans' }, icon('back', 14), h('span', { text: 'Plans' })));

  const env = { profiles, skills: skills.map((s) => ({ value: s.name, label: s.name, group: s.source || 'Accord' })), builtins: schemaData && schemaData.builtin_outputs };
  let lastCommit = null;
  const editor = docEditor({
    doc: 'plan',
    yaml: doc.yaml,
    parsed: doc.parsed,
    problems: doc.problems,
    agentOrder: doc.agent_order,
    dirty: isNew,
    validate: (y) => api.validatePlan(y),
    normalize: keepAgentOrder,
    renderForm: planForm(env),
    tabs: [{ id: 'preview', label: 'Preview', render: previewTab() }, { id: 'flow', label: 'Flow', render: flowTab() }],
    onChange: (st) => {
      saveBtn.disabled = !st.dirty || !st.valid || st.validating;
      saveBtn.title = !st.valid ? 'Fix the problems first' : (!st.dirty ? 'No changes' : '');
      clear(status);
      // Known problems are listed while a re-check runs: say so, not "Checking…".
      if (!st.valid) status.append(h('span', { class: 'status-bad' }, icon('alert', 14), h('span', { text: 'Invalid — cannot save' })));
      else if (st.validating) status.append(h('span', { class: 'muted', text: 'Checking…' }));
      else if (st.dirty) status.append(h('span', { class: 'status-dirty', text: 'Unsaved changes' }));
      else if (lastCommit) status.append(h('a', { class: 'status-ok', href: `#/history?commit=${lastCommit}` }, icon('check', 14), h('span', { text: `Saved · ${shortId(lastCommit)}` })));
    },
  });

  async function onSave() {
    const st = editor.state();
    if (!st.valid || st.validating) return;
    const target = st.model.name;
    const renamed = !isNew && target !== name;
    const expected = await revision(isNew || renamed ? null : doc.yaml);
    const saved = await saveFlow({
      file: `plans/${target}.yaml`,
      note: renamed ? `This saves a new plan “${target}”; “${name}” stays as it is.` : (isNew ? null : null),
      save: (message) => api.savePlan(target, st.yaml, message, expected),
    });
    if (!saved) return;
    lastCommit = saved.commit;
    doc.yaml = st.yaml;
    editor.markSaved(st.yaml);
    if ((isNew || renamed) && editor.state().yaml === st.yaml) {
      navigate(`#/plans/${encodeURIComponent(target)}`, { force: true });
    }
  }

  async function onDelete() {
    const override = summary.source === 'override';
    const ok = await dialog({
      title: override ? `Remove your override of “${name}”?` : `Delete plan “${name}”?`,
      body: override
        ? [`plans/${name}.yaml is deleted and the built-in “${name}” plan is used again.`, 'This is a commit; you can roll it back from History.']
        : [`plans/${name}.yaml is deleted. Objectives already running keep the plan they started with.`, 'This is a commit; you can roll it back from History.'],
      confirm: override ? 'Remove override' : 'Delete plan',
      danger: true,
    });
    if (!ok) return;
    try {
      const r = await api.deletePlan(name, await revision(doc.yaml));
      toast(`Deleted · ${shortId(r.commit)}`, 'success');
      editor.markSaved(editor.yaml);
      navigate('#/plans', { force: true });
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  clear(main).append(head, editor.el);
  // A new document can be saved as it is, but leaving it untouched loses
  // nothing: only an edit makes it dirty for the guard.
  return { dirty: () => (isNew ? editor.state().yaml !== doc.yaml : editor.state().dirty) };
}

export { DIFFICULTIES };
