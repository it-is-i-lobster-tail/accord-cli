// Projects: per-repository defaults (projects.yaml).

import { api } from './api.js';
import { h, clear, button, icon, errorState, badge } from './dom.js';
import { docEditor, field, textInput, textArea, select, toggle, segmented, chipToggles, setKey, pruneEmpty, section } from './docedit.js';
import { DIFFICULTIES } from './planform.js';
import { pageHead, saveFlow, loading, navigate } from './app.js';
import { rulesTable, statusFor, MODES } from './selector.js';

function projectCard(p, i, ctx, env) {
  const base = `projects[${i}]`;
  const mut = (fn, rerender) => ctx.update((m) => fn(m.projects[i]), { rerender });
  const planOpts = env.plans.filter((x) => x.valid).map((x) => ({ value: x.name, label: x.name }));
  const plan = env.plans.find((x) => x.name === p.plan);
  const sel = p.selector && typeof p.selector === 'object' ? p.selector : null;
  const label = p.name || `project ${i + 1}`;
  return h('li', { class: 'card project-card', dataset: { path: base } },
    h('div', { class: 'phase-head' },
      h('div', { class: 'phase-title' },
        h('span', { class: 'phase-id', text: label }),
        p.repo ? h('span', { class: 'muted mono project-repo', text: p.repo }) : null),
      h('div', { class: 'phase-actions' },
        button('', () => ctx.update((m) => { m.projects.splice(i, 1); }, { rerender: true }), { variant: 'ghost', icon: 'trash', small: true, label: `Remove ${label}`, class: 'btn-sq btn-danger-text' }))),
    h('div', { class: 'field-errors' }),
    h('div', { class: 'grid grid-2' },
      field('Name', textInput(p.name, (v) => mut((x) => setKey(x, 'name', v))), { path: `${base}.name` }),
      field('Repository', textInput(p.repo, (v) => mut((x) => setKey(x, 'repo', v)), { mono: true, placeholder: '/path/to/repo' }), { path: `${base}.repo`, hint: 'Matched against the objective’s repository.' })),
    h('div', { class: 'grid grid-2' },
      field('Plan', select(p.plan, planOpts, (v) => mut((x) => { setKey(x, 'plan', v); delete x.skip_phases; }, true), { placeholder: 'Let the selector decide' }), { path: `${base}.plan` }),
      field('Difficulty', select(p.difficulty, DIFFICULTIES, (v) => mut((x) => setKey(x, 'difficulty', v)), { placeholder: 'From the selector' }), { path: `${base}.difficulty` })),
    plan && plan.phases.length ? field('Skip phases', chipToggles(p.skip_phases, plan.phases.map((x) => x.id), (v) => mut((x) => setKey(x, 'skip_phases', v)), { label: 'Skip phases' }), { path: `${base}.skip_phases` }) : null,
    field('Notes', textArea(p.notes, (v) => mut((x) => setKey(x, 'notes', v)), { rows: 2, placeholder: 'Shown to apps choosing a plan for this project' }), { path: `${base}.notes` }),
    toggle('Override selector settings for this project', !!sel, (v) => mut((x) => {
      if (v) x.selector = { mode: 'agent' };
      else delete x.selector;
    }, true), { path: `${base}.selector` }),
    sel ? h('div', { class: 'subpanel' },
      field('Mode', segmented(`pm${i}`, sel.mode || 'agent', MODES, (v) => mut((x) => { x.selector.mode = v; }, true), { label: 'Mode' }), { path: `${base}.selector.mode` }),
      h('div', { class: 'field-label', text: 'Rules' }),
      rulesTable(sel.rules, env.plans, (fn, rerender) => mut((x) => { x.selector.rules = x.selector.rules || {}; fn(x.selector.rules); pruneEmpty(x.selector, 'rules'); }, rerender), `${base}.selector.rules`)) : null);
}

function projectsForm(env) {
  return (ctx) => {
    const m = ctx.model;
    if (!Array.isArray(m.projects)) m.projects = [];
    return h('div', { class: 'form' }, section('Projects', 'A project’s entry wins over selector.yaml; a plan given when the objective starts wins over both.',
      h('div', { dataset: { path: 'projects' } }, h('div', { class: 'field-errors' })),
      m.projects.length
        ? h('ol', { class: 'phase-list' }, m.projects.map((p, i) => projectCard(p && typeof p === 'object' ? p : {}, i, ctx, env)))
        : h('div', { class: 'empty empty-inline' }, h('p', { text: 'No projects yet. Without an entry, the selector decides.' })),
      h('div', { class: 'adder' }, button('Add project', () => ctx.update((x) => {
        x.projects = x.projects || [];
        x.projects.push({ name: `project-${x.projects.length + 1}`, repo: '' });
      }, { rerender: true }), { icon: 'plus' }))));
  };
}

export async function projectsPage(main) {
  clear(main);
  main.append(loading());
  let doc; let plans;
  try {
    [doc, plans] = await Promise.all([api.projects(), api.plans()]);
  } catch (e) {
    clear(main).append(pageHead('Projects', null), h('div', { class: 'page-body' }, errorState('Could not load projects', e, () => projectsPage(main))));
    return {};
  }
  const saveBtn = button('Save', () => onSave(), { variant: 'primary', disabled: true });
  const status = h('span', { class: 'save-status', 'aria-live': 'polite' });
  const head = pageHead('Projects', 'Defaults for the repositories Accord works on.', status,
    button('History', () => navigate('#/history?file=projects.yaml'), { icon: 'history' }), saveBtn);
  if (!doc.exists) head.querySelector('.page-title').append(badge('Not created yet', 'neutral'));
  const editor = docEditor({
    doc: 'projects',
    yaml: doc.yaml, parsed: doc.parsed, problems: doc.problems,
    validate: (y) => api.validateProjects(y),
    renderForm: projectsForm({ plans }),
    formBanner: () => (doc.exists ? null : h('div', { class: 'banner banner-info' }, icon('book', 16),
      h('span', { text: 'projects.yaml does not exist yet. Saving creates it.' }))),
    onChange: (st) => statusFor(st, saveBtn, status),
  });
  async function onSave() {
    const st = editor.state();
    const r = await saveFlow({ file: 'projects.yaml', save: (msg) => api.saveProjects(st.yaml, msg) });
    if (r) { doc.exists = true; editor.markSaved(st.yaml); }
  }
  clear(main).append(head, editor.el);
  return { dirty: () => editor.state().dirty };
}
