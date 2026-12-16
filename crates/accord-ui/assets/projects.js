// Projects: per-repository defaults (projects.yaml).
//
//   #/projects             one card per project
//   #/projects/edit?name=  the form for one project (saved with save_project)
//   #/projects/new         a new project
//   #/projects/file        the whole file: form and YAML side by side

import { api, revision } from './api.js';
import { h, clear, button, icon, errorState, badge, toast, dialog, emptyState, debounce, shortId } from './dom.js';
import { docEditor, field, textInput, textArea, select, toggle, segmented, setKey, pruneEmpty, section, applyProblems } from './docedit.js';
import { emit } from './yaml.js';
import { pageHead, saveFlow, loading, navigate } from './app.js';
import { rulesTable, statusFor, MODES } from './selector.js';

const editHref = (name) => `#/projects/edit?name=${encodeURIComponent(name)}`;

function repositoryInput(value, onChange, available) {
  const input = textInput(value, onChange, { mono: true, placeholder: '/path/to/repo' });
  if (!available) return input;
  const pick = button('Choose folder', async () => {
    const before = input.value;
    pick.disabled = true;
    pick.setAttribute('aria-busy', 'true');
    pick.querySelector('span').textContent = 'Choosing…';
    try {
      const { path } = await api.chooseFolder();
      if (path && input.isConnected && !input.matches(':disabled') && input.value === before) {
        input.value = path;
        input.dispatchEvent(new Event('input', { bubbles: true }));
        input.focus();
      }
    } catch (err) {
      if (input.isConnected) toast(err.message, 'error');
    } finally {
      pick.disabled = false;
      pick.removeAttribute('aria-busy');
      pick.querySelector('span').textContent = 'Choose folder';
    }
  }, { icon: 'projects' });
  return h('div', { class: 'control repository-input' }, input, pick);
}

/** The fields of one project. `base` is the problem path prefix. */
function projectFields(p, base, mut, env, { nameEditable = true } = {}) {
  const planOpts = env.plans.filter((x) => x.valid).map((x) => ({ value: x.name, label: x.name }));
  const sel = p.selector && typeof p.selector === 'object' ? p.selector : null;
  const nameInput = textInput(p.name, (v) => mut((x) => setKey(x, 'name', v)), { mono: true });
  if (!nameEditable) {
    nameInput.readOnly = true;
    nameInput.title = 'Rename a project in projects.yaml (Edit file)';
  }
  return [
    h('div', { class: 'grid grid-2' },
      field('Name', nameInput, { path: `${base}.name`, hint: nameEditable ? 'Lowercase letters, digits, - and _.' : null }),
      field('Repository', repositoryInput(p.repo, (v) => mut((x) => setKey(x, 'repo', v)), env.folderPicker), { path: `${base}.repo`, hint: 'Use the repository root. Saving this path does not grant trust.' })),
    field('Plan', select(p.plan, planOpts, (v) => mut((x) => setKey(x, 'plan', v), true), { placeholder: 'Let the selector decide' }), { path: `${base}.plan`, hint: 'Objectives in this repository run this plan unless one is given when they start.' }),
    field('Notes', textArea(p.notes, (v) => mut((x) => setKey(x, 'notes', v)), { rows: 2, placeholder: 'Shown to apps and the selector agent choosing a plan for this project' }), { path: `${base}.notes` }),
    toggle('Override selector settings for this project', !!sel, (v) => mut((x) => {
      if (v) x.selector = { mode: 'agent' };
      else delete x.selector;
    }, true), { path: `${base}.selector` }),
    sel ? h('div', { class: 'subpanel' },
      field('Mode', segmented(`pm-${base}`, sel.mode || 'agent', MODES, (v) => mut((x) => { x.selector.mode = v; }, true), { label: 'Mode' }), { path: `${base}.selector.mode` }),
      h('div', { class: 'field-label', text: 'Rules' }),
      rulesTable(sel.rules, env.plans, (fn, rerender) => mut((x) => { x.selector.rules = x.selector.rules || {}; fn(x.selector.rules); pruneEmpty(x.selector, 'rules'); }, rerender), `${base}.selector.rules`)) : null,
  ];
}

// --------------------------------------------------------------- list page

function selectorSummary(sel) {
  if (!sel || typeof sel !== 'object') return null;
  const parts = [];
  if (sel.mode) parts.push(`mode ${sel.mode}`);
  if (sel.default_plan) parts.push(`default ${sel.default_plan}`);
  const rules = sel.rules && typeof sel.rules === 'object' ? Object.entries(sel.rules) : [];
  for (const [d, r] of rules) if (r && r.plan) parts.push(`${d} → ${r.plan}`);
  return parts.join(' · ');
}

async function projectList(main) {
  clear(main);
  main.append(loading());
  let doc; let plans;
  try {
    [doc, plans] = await Promise.all([api.projects(), api.plans()]);
  } catch (e) {
    clear(main).append(pageHead('Projects', null), h('div', { class: 'page-body' }, errorState('Could not load projects', e, () => projectList(main))));
    return {};
  }
  const head = pageHead('Projects', 'Defaults for the repositories Accord works on. A project’s entry wins over the selector; a plan given when an objective starts wins over both.',
    button('History', () => navigate('#/history?file=projects.yaml'), { icon: 'history' }),
    button('Edit file', () => navigate('#/projects/file'), { icon: 'book', title: 'Edit projects.yaml as a whole, form and YAML' }),
    button('Add project', () => navigate('#/projects/new'), { variant: 'primary', icon: 'plus' }));
  if (!doc.exists) head.querySelector('.page-title').append(badge('Not created yet', 'neutral'));
  const body = h('div', { class: 'page-body' });
  const projects = doc.parsed && Array.isArray(doc.parsed.projects) ? doc.parsed.projects : [];
  if (doc.problems.length) {
    body.append(h('div', { class: 'banner banner-error', role: 'status' }, icon('alert', 16),
      h('div', {}, h('p', {}, h('strong', { text: `projects.yaml has ${doc.problems.length} problem${doc.problems.length === 1 ? '' : 's'}. ` }),
        h('a', { href: '#/projects/file', text: 'Fix them in the file editor.' })),
      doc.problems.slice(0, 5).map((p) => h('p', { text: p.path ? `${p.path}: ${p.message}` : p.message })))));
  }
  if (!doc.parsed) {
    main.replaceChildren(head, body);
    return {};
  }
  if (!projects.length) {
    body.append(emptyState('No projects yet', 'Without an entry, the selector decides which plan a repository’s objectives run.',
      button('Add project', () => navigate('#/projects/new'), { variant: 'primary', icon: 'plus' })));
  } else {
    const grid = h('ul', { class: 'plan-grid project-grid', 'aria-label': 'Projects' });
    projects.forEach((p, i) => {
      const mine = doc.problems.filter((x) => x.path === `projects[${i}]` || x.path.startsWith(`projects[${i}].`));
      const plan = plans.find((x) => x.name === p.plan);
      const sel = selectorSummary(p.selector);
      grid.append(h('li', {},
        h('a', { class: ['plan-card', mine.length && 'plan-card-invalid'], href: editHref(p.name || ''), 'aria-label': `Edit project ${p.name}` },
          h('div', { class: 'plan-card-head' },
            h('h2', { class: 'plan-card-name', text: p.name || `project ${i + 1}` }),
            h('div', { class: 'badges' },
              mine.length ? badge('Invalid', 'danger', `${mine.length} problem${mine.length === 1 ? '' : 's'}`) : null,
              p.plan ? badge(p.plan, plan && plan.valid ? 'accent' : 'danger', 'Default plan') : badge('Selector decides', 'neutral'))),
          h('p', { class: 'plan-card-desc mono project-repo', text: p.repo || '—' }),
          p.notes ? h('p', { class: 'plan-card-desc', text: p.notes }) : null,
          sel ? h('p', { class: 'plan-card-use' }, h('span', { class: 'label', text: 'Selector override' }), h('span', { text: sel })) : null,
          mine[0] ? h('p', { class: 'plan-card-problem' }, icon('alert', 13), h('span', { text: mine[0].message })) : null)));
    });
    body.append(grid);
  }
  main.replaceChildren(head, body);
  return {};
}

// ----------------------------------------------------------- one project

async function projectEditor(main, name) {
  clear(main);
  main.append(loading());
  const isNew = name === null;
  let doc; let plans;
  try {
    [doc, plans] = await Promise.all([api.projects(), api.plans()]);
  } catch (e) {
    clear(main).append(pageHead('Project', null), h('div', { class: 'page-body' }, errorState('Could not load projects', e, () => projectEditor(main, name))));
    return {};
  }
  const all = doc.parsed && Array.isArray(doc.parsed.projects) ? doc.parsed.projects : [];
  let index = isNew ? all.length : all.findIndex((p) => p && p.name === name);
  if (index < 0) {
    clear(main).append(pageHead(`No project “${name}”`, null), h('div', { class: 'page-body' },
      button('Back to projects', () => navigate('#/projects'), { variant: 'primary' })));
    return {};
  }
  if (!doc.parsed) {
    clear(main).append(pageHead(name || 'New project', null), h('div', { class: 'page-body' },
      h('div', { class: 'banner banner-error' }, icon('alert', 16), h('span', {}, 'projects.yaml does not parse. ', h('a', { href: '#/projects/file', text: 'Fix it in the file editor first.' })))));
    return {};
  }
  let model = isNew ? { name: '', repo: '' } : structuredClone(all[index]);
  const saved = JSON.stringify(model);
  let problems = [];
  let others = [];
  let validating = false;
  let seq = 0;

  const saveBtn = button('Save', () => onSave(), { variant: 'primary', disabled: true });
  const status = h('span', { class: 'save-status', 'aria-live': 'polite' });
  const actions = [button('History', () => navigate('#/history?file=projects.yaml'), { icon: 'history' })];
  if (!isNew) actions.push(button('Delete', () => onDelete(), { icon: 'trash', class: 'btn-danger-text' }));
  const head = pageHead(isNew ? 'New project' : name, isNew ? 'Saved as one entry of projects.yaml.' : `Entry ${index + 1} of projects.yaml`, status, ...actions, saveBtn);
  head.prepend(h('a', { class: 'crumb', href: '#/projects' }, icon('back', 14), h('span', { text: 'Projects' })));
  const banner = h('div', { class: 'form-banners' });
  const formHost = h('fieldset', { class: 'form form-root' });
  const body = h('div', { class: 'page-body project-page' }, banner, formHost);

  const dirty = () => JSON.stringify(model) !== saved;
  function mut(fn, rerender) {
    fn(model);
    if (rerender) render();
    revalidate();
  }
  function render() {
    clear(formHost).append(h('div', { class: 'card project-card', dataset: { path: 'project' } },
      h('div', { class: 'field-errors' }),
      projectFields(model, 'project', mut, { plans, folderPicker: doc.folder_picker }, { nameEditable: isNew })));
    paint();
  }
  function paint() {
    const rest = applyProblems(formHost, problems);
    clear(banner);
    const listed = rest.concat(others);
    if (listed.length) {
      banner.append(h('div', { class: 'banner banner-error', role: 'status' }, icon('alert', 16),
        h('div', {}, others.length ? h('p', {}, h('strong', { text: 'Other entries of projects.yaml have problems; the file cannot be saved until they are fixed. ' }), h('a', { href: '#/projects/file', text: 'Open the file editor.' })) : null,
          listed.map((p) => h('p', { text: p.path ? `${p.path}: ${p.message}` : p.message })))));
    }
    const valid = !problems.length && !others.length && !validating;
    saveBtn.disabled = formHost.disabled || !valid || !dirty() || !model.name;
    clear(status);
    if (formHost.disabled) status.append(h('span', { text: 'Saving…' }));
    else if (problems.length || others.length) status.append(h('span', { class: 'status-bad' }, icon('alert', 14), h('span', { text: 'Invalid — cannot save' })));
    else if (validating) status.append(h('span', { class: 'muted', text: 'Checking…' }));
    else if (dirty()) status.append(h('span', { class: 'status-dirty', text: 'Unsaved changes' }));
  }
  const runValidate = debounce(async () => {
    const mine = ++seq;
    const list = all.slice();
    list[index] = model;
    const yaml = emit('projects', { ...doc.parsed, version: doc.parsed.version || 1, projects: list });
    try {
      const v = await api.validateProjects(yaml);
      if (mine !== seq) return;
      const prefix = `projects[${index}]`;
      problems = [];
      others = [];
      for (const p of v.problems || []) {
        if (p.path === prefix || p.path.startsWith(`${prefix}.`)) problems.push({ ...p, path: `project${p.path.slice(prefix.length)}` });
        else others.push(p);
      }
    } catch (e) {
      if (mine !== seq) return;
      problems = [{ path: '', message: e.message }];
    }
    validating = false;
    paint();
  }, 250);
  function revalidate() { validating = true; paint(); runValidate(); }

  async function onSave() {
    const target = model.name;
    const r = await saveFlow({
      file: 'projects.yaml',
      note: h('p', {}, 'Only the entry ', h('code', { text: target }), ' changes. The file is rewritten from its parsed form, so YAML comments in it are not kept.'),
      save: (msg) => {
        formHost.disabled = true;
        for (const action of actions) action.disabled = true;
        paint();
        return api.saveProject(target, model, msg, isNew ? '' : (doc.project_revisions?.[name] ?? ''));
      },
    });
    if (!r) {
      formHost.disabled = false;
      for (const action of actions) action.disabled = false;
      paint();
      return;
    }
    if (formHost.isConnected) navigate(editHref(target), { force: true });
  }

  async function onDelete() {
    const ok = await dialog({
      title: `Delete project “${name}”?`,
      body: ['Its repository then follows the selector. This is a commit; you can roll it back from History.'],
      confirm: 'Delete project',
      danger: true,
    });
    if (!ok) return;
    try {
      const r = await api.deleteProject(name, (doc.project_revisions?.[name] ?? ''));
      toast(`Deleted · ${shortId(r.commit)}`, 'success');
      navigate('#/projects', { force: true });
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  main.replaceChildren(head, body);
  render();
  revalidate();
  return { dirty };
}

// ---------------------------------------------------------- whole file

function projectsForm(env) {
  return (ctx) => {
    const m = ctx.model;
    if (!Array.isArray(m.projects)) m.projects = [];
    return h('div', { class: 'form' }, section('Projects', 'A project’s entry wins over selector.yaml; a plan given when the objective starts wins over both.',
      h('div', { dataset: { path: 'projects' } }, h('div', { class: 'field-errors' })),
      m.projects.length
        ? h('ol', { class: 'phase-list' }, m.projects.map((p, i) => {
          const proj = p && typeof p === 'object' ? p : {};
          const base = `projects[${i}]`;
          const label = proj.name || `project ${i + 1}`;
          const mut = (fn, rerender) => ctx.update((x) => fn(x.projects[i]), { rerender });
          return h('li', { class: 'card project-card', dataset: { path: base } },
            h('div', { class: 'phase-head' },
              h('div', { class: 'phase-title' }, h('span', { class: 'phase-id', text: label })),
              h('div', { class: 'phase-actions' },
                button('', () => ctx.update((x) => { x.projects.splice(i, 1); }, { rerender: true }), { variant: 'ghost', icon: 'trash', small: true, label: `Remove ${label}`, class: 'btn-sq btn-danger-text' }))),
            h('div', { class: 'field-errors' }),
            projectFields(proj, base, mut, env));
        }))
        : h('div', { class: 'empty empty-inline' }, h('p', { text: 'No projects yet. Without an entry, the selector decides.' })),
      h('div', { class: 'adder' }, button('Add project', () => ctx.update((x) => {
        x.projects = x.projects || [];
        x.projects.push({ name: `project-${x.projects.length + 1}`, repo: '' });
      }, { rerender: true }), { icon: 'plus' }))));
  };
}

async function projectsFile(main) {
  clear(main);
  main.append(loading());
  let doc; let plans;
  try {
    [doc, plans] = await Promise.all([api.projects(), api.plans()]);
  } catch (e) {
    clear(main).append(pageHead('projects.yaml', null), h('div', { class: 'page-body' }, errorState('Could not load projects', e, () => projectsFile(main))));
    return {};
  }
  const saveBtn = button('Save', () => onSave(), { variant: 'primary', disabled: true });
  const status = h('span', { class: 'save-status', 'aria-live': 'polite' });
  const head = pageHead('projects.yaml', 'The whole file: every project, form and YAML side by side.', status,
    button('History', () => navigate('#/history?file=projects.yaml'), { icon: 'history' }), saveBtn);
  head.prepend(h('a', { class: 'crumb', href: '#/projects' }, icon('back', 14), h('span', { text: 'Projects' })));
  if (!doc.exists) head.querySelector('.page-title').append(badge('Not created yet', 'neutral'));
  const editor = docEditor({
    doc: 'projects',
    yaml: doc.yaml, parsed: doc.parsed, problems: doc.problems,
    validate: (y) => api.validateProjects(y),
    renderForm: projectsForm({ plans, folderPicker: doc.folder_picker }),
    formBanner: () => (doc.exists ? null : h('div', { class: 'banner banner-info' }, icon('book', 16),
      h('span', { text: 'projects.yaml does not exist yet. Saving creates it.' }))),
    onChange: (st) => statusFor(st, saveBtn, status),
  });
  async function onSave() {
    const st = editor.state();
    const baseline = doc.exists ? doc.yaml : null;
    const r = await saveFlow({ file: 'projects.yaml', save: async (msg) => api.saveProjects(st.yaml, msg, await revision(baseline)) });
    if (r) { doc.exists = true; doc.yaml = st.yaml; editor.markSaved(st.yaml); }
  }
  clear(main).append(head, editor.el);
  return { dirty: () => editor.state().dirty };
}

export async function projectsPage(main, sub, params) {
  if (sub === 'file') return projectsFile(main);
  if (sub === 'new') return projectEditor(main, null);
  if (sub === 'edit' && params && params.get('name') !== null) return projectEditor(main, params.get('name'));
  return projectList(main);
}
