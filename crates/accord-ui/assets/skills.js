// Skills: skills/<name>/SKILL.md files that plans reference.

import { api, revision } from './api.js';
import { h, append, clear, button, toast, dialog, emptyState, errorState, shortId, icon, nextId } from './dom.js';
import { pageHead, saveFlow, loading, navigate } from './app.js';

const NAME_RE = /^[a-z0-9][a-z0-9_-]{0,63}$/;

export async function skillsPage(main, selected) {
  clear(main);
  main.append(loading());
  let skills;
  try {
    skills = await api.skills();
  } catch (e) {
    clear(main).append(pageHead('Skills', null), h('div', { class: 'page-body' }, errorState('Could not load skills', e, () => skillsPage(main, selected))));
    return {};
  }
  const head = pageHead('Skills', 'Instructions delivered to agents whose plan lists the skill.',
    button('New skill', () => navigate('#/skills/new'), { variant: 'primary', icon: 'plus' }));

  const list = h('ul', { class: 'side-list', 'aria-label': 'Skills' });
  for (const s of skills) {
    list.append(h('li', {}, h('a', {
      class: 'side-item', href: `#/skills/${encodeURIComponent(s.name)}`, 'aria-current': s.name === selected ? 'page' : undefined,
    },
    h('span', { class: 'side-item-title mono', text: s.name }),
    h('span', { class: 'side-item-sub', text: s.title || 'Untitled' }),
    h('span', { class: 'side-item-meta', text: s.used_by.length ? `Used by ${s.used_by.join(', ')}` : 'Not used by any plan' }))));
  }

  const search = h('input', { type: 'search', class: 'input', placeholder: 'Search skills or apps', 'aria-label': 'Search skills' });
  const empty = h('p', { class: 'hint', hidden: true, text: 'No matching skills.' });
  search.addEventListener('input', () => {
    const q = search.value.toLowerCase().trim();
    let count = 0;
    for (const row of list.children) {
      row.hidden = !row.textContent.toLowerCase().includes(q);
      if (!row.hidden) count++;
    }
    empty.hidden = count > 0;
  });
  const pane = h('section', { class: 'detail-pane', 'aria-label': 'Skill' });
  const layout = h('div', { class: 'master-detail' },
    h('nav', { class: 'master-pane', 'aria-label': 'Skill list' }, skills.length ? [search, empty, list] : h('div', { class: 'empty empty-inline' }, h('p', { text: 'No skills yet.' }))),
    pane);
  clear(main).append(head, layout);

  if (!selected) {
    pane.append(emptyState(skills.length ? 'Choose a skill' : 'No skills yet',
      skills.length ? 'Select a skill to preview it. Skills from Claude, Codex and Hermes stay in their original apps. Add them to an agent in Plans.' : 'A skill is a SKILL.md that plans can give to their agents.',
      button('New skill', () => navigate('#/skills/new'), { variant: skills.length ? 'secondary' : 'primary', icon: 'plus' })));
    return {};
  }

  const isNew = selected === 'new';
  let original = '';
  if (!isNew) {
    try {
      original = (await api.skill(selected)).markdown;
    } catch (e) {
      pane.append(errorState(e.status === 404 ? `No skill named “${selected}”` : 'Could not load the skill', e));
      return {};
    }
  }
  const summary = skills.find((s) => s.name === selected);
  if (summary?.source) {
    pane.append(h('div', { class: 'detail-head' }, h('h2', { text: selected })),
      h('p', { class: 'hint', text: `Managed in ${summary.source}. Accord snapshots SKILL.md when a plan is selected. Scripts and supporting files stay in ${summary.source}.` }),
      h('textarea', { class: 'input textarea mono skill-text', readonly: true, 'aria-label': 'SKILL.md', value: original }));
    return {};
  }
  let saved = isNew ? null : original;
  let savedName = selected;
  const nameId = nextId('skill-name');
  const nameInput = isNew ? h('input', { id: nameId, class: 'input mono', type: 'text', placeholder: 'my-skill', autocomplete: 'off', spellcheck: 'false', 'aria-describedby': `${nameId}-hint` }) : null;
  const nameErr = h('p', { class: 'field-error', hidden: true, role: 'alert' }, icon('alert', 13), h('span', { text: 'Use lowercase letters, digits, “-” and “_”.' }));
  const ta = h('textarea', {
    class: 'input textarea mono skill-text', value: original, spellcheck: 'true', 'aria-label': 'SKILL.md',
    placeholder: '# Skill title\n\nWhat the agent should know or do.',
  });
  const saveBtn = button('Save', () => onSave(), { variant: 'primary', disabled: true });
  const status = h('span', { class: 'save-status', 'aria-live': 'polite' });
  function refresh() {
    const dirty = saved === null ? ta.value.trim() !== '' : ta.value !== saved;
    const nameOk = !isNew || NAME_RE.test(nameInput.value.trim());
    if (isNew) nameErr.hidden = nameOk || nameInput.value.trim() === '';
    saveBtn.disabled = !dirty || !nameOk || !ta.value.trim();
    clear(status);
    if (dirty) status.append(h('span', { class: 'status-dirty', text: 'Unsaved changes' }));
  }
  ta.addEventListener('input', refresh);
  if (nameInput) nameInput.addEventListener('input', refresh);

  async function onSave() {
    const name = isNew ? nameInput.value.trim() : selected;
    let baseline = name === savedName ? saved : null;
    if (isNew && name !== savedName && skills.some((s) => s.name === name)) {
      if (skills.find(s => s.name === name)?.source) {
        toast('That name belongs to an installed skill. Choose another name.', 'error');
        return;
      }
      try {
        baseline = (await api.skill(name)).markdown;
      } catch (e) {
        toast(e.message, 'error');
        return;
      }
      const ok = await dialog({ title: `Replace skill “${name}”?`, body: [h('p', { text: 'Review the current SKILL.md before replacing it.' }), h('pre', { text: baseline })], confirm: 'Replace', danger: true });
      if (!ok) return;
    }
    const submitted = ta.value;
    const r = await saveFlow({ file: `skills/${name}/SKILL.md`, save: async (msg) => api.saveSkill(name, submitted, msg, await revision(baseline)) });
    if (!r) return;
    savedName = name;
    saved = submitted;
    refresh();
    if (isNew && ta.value === submitted) navigate(`#/skills/${encodeURIComponent(name)}`, { force: true });

  }

  async function onDelete() {
    const used = summary && summary.used_by.length ? summary.used_by : [];
    const ok = await dialog({
      title: `Delete skill “${selected}”?`,
      body: used.length
        ? [`It is used by ${used.join(', ')}. Those plans become invalid until the skill is removed from them, so Accord refuses this.`]
        : [`skills/${selected}/SKILL.md is deleted. This is a commit; you can roll it back from History.`],
      confirm: 'Delete skill',
      danger: true,
    });
    if (!ok) return;
    try {
      const r = await api.deleteSkill(selected, await revision(saved));
      toast(`Deleted · commit ${shortId(r.commit)}`, 'success');
      saved = ta.value;
      navigate('#/skills', { force: true });
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  append(pane, [
    h('div', { class: 'detail-head' },
      h('div', { class: 'detail-title' },
        isNew ? h('h2', { text: 'New skill' }) : h('h2', { text: selected }),
        h('p', { class: 'muted mono', text: isNew ? 'skills/<name>/SKILL.md' : `skills/${selected}/SKILL.md` })),
      h('div', { class: 'page-actions' }, status,
        isNew ? null : button('History', () => navigate(`#/history?file=${encodeURIComponent(`skills/${selected}/SKILL.md`)}`), { icon: 'history' }),
        isNew ? null : button('Delete', onDelete, { icon: 'trash', class: 'btn-danger-text' }),
        saveBtn)),
    isNew ? h('div', { class: 'field' }, h('label', { class: 'field-label', for: nameId, text: 'Name' }), nameInput,
      h('p', { class: 'hint', id: `${nameId}-hint`, text: 'Plans refer to the skill by this name.' }), nameErr) : null,
    h('div', { class: 'field field-grow' }, h('label', { class: 'field-label', text: 'SKILL.md', for: (ta.id = nextId('skill-md')) }), ta)]);
  refresh();
  return { dirty: () => (saved === null ? ta.value.trim() !== '' : ta.value !== saved) };
}
