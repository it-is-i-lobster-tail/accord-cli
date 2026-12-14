// The form + YAML editor shared by plans, the selector and projects.
//
// The form edits a model (the document in its JSON form). Every form edit
// regenerates the YAML with the emitter. Every YAML edit is sent to the
// server's validate (debounced); when it parses, the model is replaced by the
// server's `parsed` and the form is rebuilt. Problems come only from the
// server and are shown at their field and in the list under the YAML.

import { h, clear, icon, button, debounce, nextId, dialog } from './dom.js';
import { emit, countComments } from './yaml.js';

// ------------------------------------------------------------ code editor

export function codeEditor({ value, label, onInput }) {
  const gutter = h('div', { class: 'code-gutter', 'aria-hidden': 'true' });
  const hintId = nextId('code-hint');
  const ta = h('textarea', {
    class: 'code-text',
    spellcheck: 'false',
    autocapitalize: 'off',
    autocomplete: 'off',
    wrap: 'off',
    'aria-label': label,
    'aria-describedby': hintId,
    value,
  });
  const wrap = h('div', { class: 'code' }, gutter, ta);
  const hint = h('p', { id: hintId, class: 'code-hint', text: 'Tab indents. Press Esc, then Tab, to move on.' });
  let problemLines = new Map();
  let lineCount = -1;
  let escaped = false;

  function renderGutter(force) {
    const n = ta.value.split('\n').length;
    if (!force && n === lineCount) return;
    lineCount = n;
    clear(gutter);
    const frag = document.createDocumentFragment();
    for (let i = 1; i <= n; i += 1) {
      const msg = problemLines.get(i);
      frag.append(h('div', { class: ['ln', msg && 'ln-err'], title: msg || undefined, text: String(i) }));
    }
    gutter.append(frag);
    gutter.scrollTop = ta.scrollTop;
  }

  ta.addEventListener('scroll', () => { gutter.scrollTop = ta.scrollTop; });
  ta.addEventListener('input', () => { renderGutter(false); onInput(ta.value); });
  ta.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') { escaped = true; return; }
    if (e.key === 'Tab' && !escaped && !e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey) {
      e.preventDefault();
      insertText('  ');
    } else if (e.key === 'Enter' && !e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey) {
      // Keep the current line's indentation.
      const start = ta.selectionStart;
      const lineStart = ta.value.lastIndexOf('\n', start - 1) + 1;
      const indent = /^[ ]*(- )?/.exec(ta.value.slice(lineStart, start))[0].replace('- ', '  ');
      e.preventDefault();
      insertText(`\n${indent}`);
    }
    escaped = false;
  });

  function insertText(text) {
    // execCommand keeps the browser's undo history; fall back to setRangeText.
    if (!document.execCommand || !document.execCommand('insertText', false, text)) {
      ta.setRangeText(text, ta.selectionStart, ta.selectionEnd, 'end');
      ta.dispatchEvent(new Event('input'));
    }
  }

  renderGutter(true);
  return {
    el: h('div', { class: 'code-wrap' }, wrap, hint),
    textarea: ta,
    get value() { return ta.value; },
    setValue(v) {
      if (ta.value === v) return;
      const top = ta.scrollTop;
      ta.value = v;
      ta.scrollTop = top;
      renderGutter(true);
    },
    setProblems(problems) {
      problemLines = new Map();
      for (const p of problems) {
        if (p.line) problemLines.set(p.line, (problemLines.get(p.line) ? `${problemLines.get(p.line)}\n` : '') + p.message);
      }
      renderGutter(true);
    },
    focusLine(line, column) {
      const lines = ta.value.split('\n');
      const idx = Math.max(0, Math.min(lines.length, line) - 1);
      let pos = 0;
      for (let i = 0; i < idx; i += 1) pos += lines[i].length + 1;
      const start = pos + Math.max(0, (column || 1) - 1);
      ta.focus();
      ta.setSelectionRange(start, pos + lines[idx].length);
      const lh = parseFloat(getComputedStyle(ta).lineHeight) || 20;
      ta.scrollTop = Math.max(0, idx * lh - ta.clientHeight / 3);
    },
  };
}

// --------------------------------------------------------------- problems

/** Ancestors of a path, nearest first: a.b[2].c → a.b[2].c, a.b[2], a.b, a. */
export function pathAncestors(path) {
  const out = [];
  let p = path;
  while (p) {
    out.push(p);
    const dot = p.lastIndexOf('.');
    const br = p.lastIndexOf('[');
    const cut = Math.max(dot, br);
    if (cut <= 0) break;
    p = p.slice(0, cut);
  }
  return out;
}

/** Attach problem messages to the form fields they belong to; returns the problems no field took. */
export function applyProblems(root, problems) {
  for (const el of root.querySelectorAll('.field-error')) el.remove();
  for (const el of root.querySelectorAll('[aria-invalid="true"]')) el.removeAttribute('aria-invalid');
  for (const el of root.querySelectorAll('.has-error')) el.classList.remove('has-error');
  // Lazily built groups (the plan form's phase groups) that hold a problem are built first.
  for (const d of root.querySelectorAll('details[data-lazy]')) {
    const prefixes = d.dataset.lazy.split(' ').filter(Boolean);
    const hit = problems.some((p) => prefixes.some((px) => p.path === px || p.path.startsWith(`${px}.`) || p.path.startsWith(`${px}[`)));
    if (hit && d.buildNow) d.buildNow();
  }
  const index = new Map();
  for (const el of root.querySelectorAll('[data-path]')) {
    if (!index.has(el.dataset.path)) index.set(el.dataset.path, el);
  }
  const rest = [];
  for (const p of problems) {
    const target = pathAncestors(p.path).map((a) => index.get(a)).find(Boolean);
    if (!target) { rest.push(p); continue; }
    target.classList.add('has-error');
    const id = nextId('err');
    const msg = h('p', { class: 'field-error', id }, icon('alert', 13), h('span', { text: p.message }));
    const slot = target.querySelector(':scope > .field-errors') || target;
    slot.append(msg);
    const control = target.matches('input,select,textarea') ? target : target.querySelector(':scope > input, :scope > select, :scope > textarea, :scope > .control > input, :scope > .control > select');
    if (control) {
      control.setAttribute('aria-invalid', 'true');
      const prev = control.getAttribute('aria-describedby');
      control.setAttribute('aria-describedby', prev ? `${prev} ${id}` : id);
    }
    // Reveal problems inside collapsed sections.
    let d = target.closest('details');
    while (d) { d.open = true; d = d.parentElement && d.parentElement.closest('details'); }
  }
  return rest;
}

function problemList(problems, { validating, parsed, onJump }) {
  const box = h('div', { class: 'problems', 'aria-live': 'polite' });
  if (validating && !problems.length) {
    box.append(h('p', { class: 'problems-ok muted', text: 'Checking…' }));
    return box;
  }
  if (!problems.length) {
    box.append(h('p', { class: 'problems-ok' }, icon('check', 14), h('span', { text: 'Valid' })));
    return box;
  }
  box.append(h('h3', { class: 'problems-title' },
    icon('alert', 14),
    h('span', { text: parsed ? `${problems.length} problem${problems.length === 1 ? '' : 's'}` : 'The YAML does not parse' })));
  const ul = h('ul', { class: 'problems-list' });
  for (const p of problems) {
    const where = p.line ? `Line ${p.line}` : 'Document';
    // The path is shown once, as code: drop it when the message repeats it.
    const msg = p.path && p.message.startsWith(`${p.path}: `) ? p.message.slice(p.path.length + 2) : p.message;
    const content = [h('span', { class: 'problem-where', text: where }), h('span', { class: 'problem-msg' },
      p.path ? h('code', { text: p.path }) : null, p.path ? ' ' : null, msg)];
    ul.append(h('li', {}, p.line
      ? h('button', { type: 'button', class: 'problem', on: { click: () => onJump(p) } }, content)
      : h('div', { class: 'problem' }, content)));
  }
  box.append(ul);
  return box;
}

// ----------------------------------------------------------------- editor

/**
 * opts:
 *  doc: 'plan' | 'selector' | 'projects'
 *  yaml, parsed, problems: the initial state (from get)
 *  dirty: start dirty (new documents)
 *  validate(yaml) -> Promise<{parsed, problems, agent_order?}>
 *  normalize(model, yaml, order) -> model   (optional; `order` is the server's
 *    agent_order when it sent one)
 *  agentOrder: the initial document's agent_order (optional)
 *  renderForm(ctx) -> Node        ctx: { model, ui, update(fn, opts), rerender() }
 *  formBanner(model) -> Node|null extra banner above the form (optional)
 *  tabs: [{ id, label, render(api) -> Node }]  extra side tabs (e.g. Preview)
 *  onChange(state): {dirty, valid, validating, model, yaml}
 */
export function docEditor(opts) {
  let yaml = opts.yaml;
  let savedYaml = opts.dirty ? null : opts.yaml;
  let model = opts.parsed && typeof opts.parsed === 'object' ? structuredClone(opts.parsed) : {};
  if (opts.normalize && opts.parsed) model = opts.normalize(model, opts.yaml, opts.agentOrder);
  let problems = opts.problems || [];
  let parsedOk = opts.parsed !== null && opts.parsed !== undefined;
  let validating = false;
  let seq = 0;
  let commentWarned = false;
  const ui = {};

  const formHost = h('div', { class: 'form-host' });
  const formBanner = h('div', { class: 'form-banners' });
  const formPane = h('section', { class: 'pane form-pane', 'aria-label': 'Form' }, formBanner, formHost);
  const code = codeEditor({ value: yaml, label: 'YAML', onInput: onYamlInput });
  const problemsHost = h('div', { class: 'problems-host' });

  const tabs = [{ id: 'yaml', label: 'YAML' }].concat(opts.tabs || []);
  let activeTab = 'yaml';
  const tabButtons = {};
  const tabPanels = {};
  const tablist = h('div', { class: 'tabs', role: 'tablist', 'aria-label': 'Views' });
  for (const t of tabs) {
    const id = nextId(`tab-${t.id}`);
    const btn = h('button', {
      type: 'button', role: 'tab', id, class: 'tab', 'aria-selected': t.id === activeTab ? 'true' : 'false',
      tabindex: t.id === activeTab ? '0' : '-1', text: t.label,
      on: { click: () => showTab(t.id), keydown: tabKeys },
    });
    tabButtons[t.id] = btn;
    tablist.append(btn);
    const panel = h('div', { role: 'tabpanel', class: ['tabpanel', `tabpanel-${t.id}`], 'aria-labelledby': id, hidden: t.id !== activeTab });
    tabPanels[t.id] = panel;
  }
  tabPanels.yaml.append(code.el, problemsHost);
  const extraApis = {};
  for (const t of opts.tabs || []) {
    extraApis[t.id] = t.render({ getYaml: () => yaml, isValid: () => parsedOk && problems.length === 0, getModel: () => model });
    tabPanels[t.id].append(extraApis[t.id].el);
  }
  const sidePane = h('section', { class: 'pane side-pane', 'aria-label': 'YAML and preview' }, tablist, Object.values(tabPanels));

  function tabKeys(e) {
    const ids = tabs.map((t) => t.id);
    const i = ids.indexOf(activeTab);
    let next = null;
    if (e.key === 'ArrowRight') next = ids[(i + 1) % ids.length];
    if (e.key === 'ArrowLeft') next = ids[(i - 1 + ids.length) % ids.length];
    if (next) { e.preventDefault(); showTab(next); tabButtons[next].focus(); }
  }

  function showTab(id) {
    activeTab = id;
    for (const t of tabs) {
      tabButtons[t.id].setAttribute('aria-selected', t.id === id ? 'true' : 'false');
      tabButtons[t.id].tabIndex = t.id === id ? 0 : -1;
      tabPanels[t.id].hidden = t.id !== id;
    }
    if (extraApis[id] && extraApis[id].onShow) extraApis[id].onShow();
  }

  function state() {
    return {
      dirty: savedYaml === null || yaml !== savedYaml,
      valid: parsedOk && problems.length === 0,
      validating,
      model,
      yaml,
    };
  }

  function notify() {
    renderProblems();
    if (opts.onChange) opts.onChange(state());
    for (const api of Object.values(extraApis)) if (api.onYaml) api.onYaml(yaml, state());
  }

  function renderProblems() {
    clear(problemsHost);
    problemsHost.append(problemList(problems, {
      validating,
      parsed: parsedOk,
      onJump: (p) => { showTab('yaml'); code.focusLine(p.line, p.column); },
    }));
    code.setProblems(problems);
    const rest = applyProblems(formHost, parsedOk ? problems : []);
    renderBanners(rest);
  }

  function renderBanners(unplaced) {
    clear(formBanner);
    if (!parsedOk) {
      formBanner.append(h('div', { class: 'banner banner-warn', role: 'status' }, icon('alert', 16),
        h('div', {}, h('strong', { text: 'The form is paused. ' }),
          h('span', { text: validating ? 'Checking the latest YAML…' : 'The YAML has a syntax error, so the form shows the last version that parsed. Fix the YAML to continue.' }))));
    } else if (unplaced.length) {
      formBanner.append(h('div', { class: 'banner banner-error', role: 'status' }, icon('alert', 16),
        h('div', {}, unplaced.map((p) => h('p', { text: p.path && !p.message.startsWith(`${p.path}: `) ? `${p.path}: ${p.message}` : p.message })))));
    }
    if (opts.formBanner) {
      const extra = opts.formBanner(model);
      if (extra) formBanner.append(extra);
    }
    formHost.querySelectorAll('fieldset.form-root').forEach((fs) => { fs.disabled = !parsedOk; });
  }

  function renderForm() {
    const top = formPane.scrollTop;
    clear(formHost);
    const fs = h('fieldset', { class: 'form-root', disabled: !parsedOk }, h('legend', { class: 'sr-only', text: 'Form' }));
    fs.append(opts.renderForm(ctx));
    formHost.append(fs);
    formPane.scrollTop = top;
    renderProblems();
  }

  const runValidate = debounce(async (source) => {
    const mine = ++seq;
    const text = yaml;
    try {
      const v = await opts.validate(text);
      if (mine !== seq || text !== yaml) return;
      validating = false;
      problems = v.problems || [];
      if (v.parsed && typeof v.parsed === 'object' && !Array.isArray(v.parsed)) {
        parsedOk = true;
        if (source === 'yaml') {
          model = opts.normalize ? opts.normalize(v.parsed, text, v.agent_order) : v.parsed;
          renderForm();
        }
      } else {
        parsedOk = false;
      }
      notify();
    } catch (e) {
      if (mine !== seq) return;
      validating = false;
      problems = [{ path: '', message: `Could not validate: ${e.message}` }];
      notify();
    }
  }, 350);

  function onYamlInput(value) {
    yaml = value;
    validating = true;
    parsedOk = false;
    seq += 1;
    notify();
    runValidate('yaml');
  }

  async function update(mutate, { rerender = false } = {}) {
    if (!parsedOk) return;
    const version = seq;
    if (!commentWarned) {
      const n = countComments(yaml);
      if (n > 0) {
        const go = await dialog({
          title: 'Edit with the form?',
          body: [
            `The YAML has ${n} comment${n === 1 ? '' : 's'}. Form edits rewrite the YAML from the form, so ${n === 1 ? 'it' : 'they'} will be removed.`,
            'To keep comments, make this change in the YAML instead.',
          ],
          confirm: 'Edit with the form',
          cancel: 'Keep comments',
        });
        if (!go) { renderForm(); return; }
      }
      commentWarned = true;
    }
    if (!parsedOk || version !== seq) return;
    mutate(model);
    yaml = emit(opts.doc, model);
    code.setValue(yaml);
    validating = true;
    seq += 1;
    if (rerender) renderForm();
    if (opts.onChange) opts.onChange(state());
    runValidate('form');
  }

  const ctx = {
    get model() { return model; },
    ui,
    update,
    rerender: renderForm,
  };

  renderForm();
  notify();

  return {
    el: h('div', { class: 'editor-split' }, formPane, sidePane),
    state,
    get yaml() { return yaml; },
    markSaved(text) {
      savedYaml = text;
      notify();
    },
    revalidate() { validating = true; runValidate('yaml'); },
    showTab,
  };
}

// ------------------------------------------------------- form primitives

/** A labelled field. `control` is an input/select/textarea or a wrapper. */
export function field(label, control, { path, hint, wide, inline } = {}) {
  const input = control.matches && control.matches('input,select,textarea') ? control : control.querySelector && control.querySelector('input,select,textarea');
  if (input && !input.id) input.id = nextId('in');
  const hintId = hint ? nextId('hint') : null;
  if (hint && input) input.setAttribute('aria-describedby', hintId);
  return h('div', { class: ['field', wide && 'field-wide', inline && 'field-inline'], dataset: { path } },
    h('label', { class: 'field-label', for: input ? input.id : undefined, text: label }),
    control,
    hint ? h('p', { class: 'hint', id: hintId, text: hint }) : null);
}

export function textInput(value, onInput, attrs = {}) {
  return h('input', {
    type: 'text', class: ['input', attrs.mono && 'mono'], value: value ?? '', placeholder: attrs.placeholder, autocomplete: 'off', spellcheck: attrs.spellcheck ?? 'false',
    on: { input: (e) => onInput(e.target.value), change: attrs.onChange ? (e) => attrs.onChange(e.target.value) : undefined },
    'aria-label': attrs.label,
  });
}

export function numberInput(value, onInput, attrs = {}) {
  return h('input', {
    type: 'number', class: 'input input-num', value: value ?? '', min: attrs.min ?? 1, step: 1, placeholder: attrs.placeholder,
    inputmode: 'numeric', 'aria-label': attrs.label,
    on: { input: (e) => onInput(e.target.value === '' ? undefined : Number(e.target.value)) },
  });
}

export function textArea(value, onInput, attrs = {}) {
  const ta = h('textarea', {
    class: ['input', 'textarea', attrs.mono && 'mono'], rows: attrs.rows || 3, value: value ?? '', placeholder: attrs.placeholder,
    'aria-label': attrs.label,
    on: { input: (e) => onInput(e.target.value) },
  });
  return ta;
}

/** A select. options: [{value, label, group?}] or strings. `value` undefined → the placeholder option. */
export function select(value, options, onChange, attrs = {}) {
  const sel = h('select', { class: 'input select', 'aria-label': attrs.label, on: { change: (e) => onChange(e.target.value === '' ? undefined : e.target.value) } });
  if (attrs.placeholder !== undefined) sel.append(h('option', { value: '', text: attrs.placeholder }));
  const groups = new Map();
  let found = false;
  for (const o of options) {
    const opt = typeof o === 'string' ? { value: o, label: o } : o;
    const el = h('option', { value: opt.value, text: opt.label });
    if (opt.value === value) { el.selected = true; found = true; }
    if (opt.group) {
      if (!groups.has(opt.group)) {
        const g = h('optgroup', { label: opt.group });
        groups.set(opt.group, g);
        sel.append(g);
      }
      groups.get(opt.group).append(el);
    } else sel.append(el);
  }
  if (value !== undefined && value !== null && value !== '' && !found) {
    // Keep an unknown value visible (the server reports it).
    const el = h('option', { value, text: `${value} (unknown)`, selected: true });
    sel.append(el);
  }
  if ((value === undefined || value === '') && attrs.placeholder !== undefined) sel.value = '';
  return sel;
}

/** A switch (checkbox). */
export function toggle(label, checked, onChange, { path, hint } = {}) {
  const id = nextId('sw');
  const hintId = hint ? nextId('hint') : null;
  return h('div', { class: 'field field-toggle', dataset: { path } },
    h('label', { class: 'switch', for: id },
      h('input', { type: 'checkbox', id, role: 'switch', checked: !!checked, 'aria-describedby': hintId || undefined, on: { change: (e) => onChange(e.target.checked) } }),
      h('span', { class: 'switch-track', 'aria-hidden': 'true' }),
      h('span', { class: 'switch-label', text: label })),
    hint ? h('p', { class: 'hint', id: hintId, text: hint }) : null);
}

/** Segmented single choice (radio group). */
export function segmented(name, value, options, onChange, { label } = {}) {
  const group = h('div', { class: 'segmented', role: 'radiogroup', 'aria-label': label });
  const radioName = nextId(name);
  for (const o of options) {
    const opt = typeof o === 'string' ? { value: o, label: o } : o;
    const id = nextId('seg');
    group.append(
      h('input', { type: 'radio', class: 'seg-input', name: radioName, id, value: opt.value, checked: opt.value === value, on: { change: () => onChange(opt.value) } }),
      h('label', { class: 'seg', for: id, text: opt.label, title: opt.title }));
  }
  return group;
}

/** Toggle chips for a fixed set (multi-select). */
export function chipToggles(values, options, onChange, { label } = {}) {
  const set = new Set(values || []);
  const box = h('div', { class: 'chip-toggles', role: 'group', 'aria-label': label });
  for (const o of options) {
    const opt = typeof o === 'string' ? { value: o, label: o } : o;
    const b = h('button', {
      type: 'button', class: 'chip-toggle', 'aria-pressed': set.has(opt.value) ? 'true' : 'false', text: opt.label, title: opt.title,
      on: {
        click: () => {
          if (set.has(opt.value)) set.delete(opt.value); else set.add(opt.value);
          b.setAttribute('aria-pressed', set.has(opt.value) ? 'true' : 'false');
          onChange(options.map((x) => (typeof x === 'string' ? x : x.value)).filter((v) => set.has(v)));
        },
      },
    });
    box.append(b);
  }
  return box;
}

/**
 * Editable chips: a list of strings with remove buttons and an adder.
 * `suggestions`: values for a select adder; otherwise a free-text input.
 */
export function chipList(values, onChange, { label, suggestions, placeholder, mono } = {}) {
  const list = [...(values || [])];
  const box = h('div', { class: 'chips' });
  const chips = h('ul', { class: 'chip-list', 'aria-label': label });
  function emitChange() { onChange(list.length ? [...list] : undefined); }
  function renderChips() {
    clear(chips);
    list.forEach((v, i) => {
      chips.append(h('li', { class: ['chip', mono && 'mono'] },
        h('span', { text: v }),
        h('button', {
          type: 'button', class: 'chip-x', 'aria-label': `Remove ${v}`, title: `Remove ${v}`,
          on: { click: () => { list.splice(i, 1); renderChips(); emitChange(); renderAdder(); } },
        }, icon('x', 12))));
    });
  }
  const adderHost = h('div', { class: 'chip-adder' });
  function renderAdder() {
    clear(adderHost);
    if (suggestions) {
      const left = suggestions.filter((s) => !list.includes(typeof s === 'string' ? s : s.value));
      if (!suggestions.length && !list.length) {
        // Nothing to choose from (only skills offer suggestions): say how to get some.
        adderHost.append(h('p', { class: 'hint' }, 'No skills exist yet. ', h('a', { href: '#/skills', text: 'Add one on the Skills page' }), '.'));
        return;
      }
      if (!left.length) return;
      const sel = select(undefined, left, (v) => {
        if (v && !list.includes(v)) { list.push(v); renderChips(); emitChange(); renderAdder(); }
      }, { placeholder: placeholder || 'Add…', label: `Add to ${label}` });
      sel.classList.add('select-sm');
      adderHost.append(sel);
    } else {
      const inp = h('input', {
        type: 'text', class: ['input', 'input-sm', mono && 'mono'], placeholder: placeholder || 'Add…', 'aria-label': `Add to ${label}`, autocomplete: 'off', spellcheck: 'false',
        on: {
          keydown: (e) => {
            if (e.key === 'Enter' || e.key === ',') {
              e.preventDefault();
              const v = inp.value.trim();
              if (v && !list.includes(v)) { list.push(v); renderChips(); emitChange(); }
              inp.value = '';
            } else if (e.key === 'Backspace' && !inp.value && list.length) {
              list.pop(); renderChips(); emitChange();
            }
          },
          blur: () => {
            const v = inp.value.trim();
            if (v && !list.includes(v)) { list.push(v); renderChips(); emitChange(); inp.value = ''; }
          },
        },
      });
      adderHost.append(inp);
    }
  }
  renderChips();
  renderAdder();
  box.append(chips, adderHost);
  return box;
}

/** Set or delete a key: empty strings, undefined and empty arrays delete. */
export function setKey(obj, key, value) {
  if (value === undefined || value === '' || (Array.isArray(value) && value.length === 0)) delete obj[key];
  else obj[key] = value;
}

/** Remove an object key if the object became empty. */
export function pruneEmpty(obj, key) {
  const v = obj[key];
  if (v && typeof v === 'object' && !Array.isArray(v) && Object.keys(v).length === 0) delete obj[key];
}

export function section(title, description, ...children) {
  return h('section', { class: 'form-section' },
    h('div', { class: 'form-section-head' },
      h('h2', { class: 'form-section-title', text: title }),
      description ? h('p', { class: 'form-section-desc', text: description }) : null),
    children);
}

export { button };
