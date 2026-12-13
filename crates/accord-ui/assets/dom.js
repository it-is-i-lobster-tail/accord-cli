// DOM helpers. Text is always inserted as text nodes; nothing here (or
// anywhere in the app) parses HTML strings.

let uid = 0;
/** A unique element id with a readable prefix. */
export function nextId(prefix = 'f') {
  uid += 1;
  return `${prefix}-${uid}`;
}

/**
 * Create an element. `attrs` keys:
 *  - class: string or array (falsy entries dropped)
 *  - text: textContent
 *  - on: { event: handler }
 *  - dataset: { key: value }
 *  - any other key: set as attribute (booleans toggle the attribute;
 *    `value`, `checked`, `disabled`, `selected` are set as properties)
 * Children: nodes, strings (text nodes), arrays, null/false (skipped).
 */
export function h(tag, attrs = {}, ...children) {
  const el = document.createElement(tag);
  applyAttrs(el, attrs);
  append(el, children);
  return el;
}

const PROPS = new Set(['value', 'checked', 'disabled', 'selected', 'indeterminate', 'open', 'hidden']);

function applyAttrs(el, attrs) {
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === undefined || v === null) continue;
    if (k === 'class') {
      const cls = Array.isArray(v) ? v.filter(Boolean).join(' ') : v;
      if (cls) el.className = cls;
    } else if (k === 'text') {
      el.textContent = String(v);
    } else if (k === 'on') {
      for (const [ev, fn] of Object.entries(v)) el.addEventListener(ev, fn);
    } else if (k === 'dataset') {
      for (const [dk, dv] of Object.entries(v)) if (dv !== undefined && dv !== null) el.dataset[dk] = String(dv);
    } else if (PROPS.has(k)) {
      el[k] = v;
    } else if (typeof v === 'boolean') {
      if (v) el.setAttribute(k, '');
    } else {
      el.setAttribute(k, String(v));
    }
  }
}

export function append(el, children) {
  for (const c of children.flat(Infinity)) {
    if (c === null || c === undefined || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return el;
}

export function clear(el) {
  while (el.firstChild) el.removeChild(el.firstChild);
  return el;
}

const SVG_NS = 'http://www.w3.org/2000/svg';
const ICONS = {
  plans: ['M4 5h16', 'M4 12h10', 'M4 19h13'],
  selector: ['M4 6h10', 'M18 6h2', 'M4 12h4', 'M12 12h8', 'M4 18h12', 'M20 18h0', 'M14 4v4', 'M8 10v4', 'M16 16v4'],
  projects: ['M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z'],
  skills: ['M5 4h11l3 3v13H5z', 'M9 10h6', 'M9 14h6'],
  history: ['M12 7v5l3 2', 'M3.5 12a8.5 8.5 0 1 0 2.5-6', 'M3 4v4h4'],
  plus: ['M12 5v14', 'M5 12h14'],
  up: ['M12 19V5', 'M6 11l6-6 6 6'],
  down: ['M12 5v14', 'M6 13l6 6 6-6'],
  trash: ['M4 7h16', 'M10 11v6', 'M14 11v6', 'M6 7l1 13h10l1-13', 'M9 7V4h6v3'],
  copy: ['M8 8h11v11H8z', 'M5 16V5h11'],
  x: ['M6 6l12 12', 'M18 6L6 18'],
  check: ['M5 12l4 4 10-10'],
  alert: ['M12 8v5', 'M12 16.5v.5', 'M10.3 3.9L2.5 18a2 2 0 0 0 1.7 3h15.6a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z'],
  undo: ['M9 14L4 9l5-5', 'M4 9h10a6 6 0 0 1 0 12h-3'],
  back: ['M15 6l-6 6 6 6'],
  logout: ['M15 4h4v16h-4', 'M10 8l-4 4 4 4', 'M6 12h10'],
  book: ['M4 5a2 2 0 0 1 2-2h13v16H6a2 2 0 0 0-2 2z', 'M4 21V5'],
  info: ['M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18z', 'M12 11v6', 'M12 7.5v.5'],
  key: ['M14.5 9.5a4 4 0 1 0-3.9 3.9L6 18v3h3v-2h2v-2h2l1.6-1.6'],
};

/** A stroke icon (decorative: aria-hidden). */
export function icon(name, size = 16) {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('width', String(size));
  svg.setAttribute('height', String(size));
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');
  svg.classList.add('icon');
  for (const d of ICONS[name] || []) {
    const p = document.createElementNS(SVG_NS, 'path');
    p.setAttribute('d', d);
    svg.append(p);
  }
  return svg;
}

/** A button. `opts`: variant (primary|secondary|ghost|danger), icon, label (aria-label for icon-only). */
export function button(text, onClick, opts = {}) {
  const b = h('button', {
    type: opts.type || 'button',
    class: ['btn', `btn-${opts.variant || 'secondary'}`, opts.small && 'btn-sm', !text && 'btn-icon', opts.class],
    'aria-label': opts.label,
    title: opts.title || opts.label,
    disabled: opts.disabled,
    on: onClick ? { click: onClick } : undefined,
  });
  if (opts.icon) b.append(icon(opts.icon, opts.small ? 14 : 16));
  if (text) b.append(h('span', { text }));
  return b;
}

export function badge(text, kind = 'neutral', title) {
  return h('span', { class: ['badge', `badge-${kind}`], text, title });
}

// ------------------------------------------------------------------ toast

let toastTimer = 0;
export function toast(message, kind = 'info') {
  const el = document.getElementById('toast');
  if (!el) return;
  clear(el);
  el.className = `toast toast-${kind} show`;
  el.append(icon(kind === 'error' ? 'alert' : 'check', 16), h('span', { text: message }));
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { el.className = 'toast'; }, kind === 'error' ? 6000 : 3200);
}

/** Hides the toast at once (a dialog opens, the user goes elsewhere). */
export function dismissToast() {
  const el = document.getElementById('toast');
  clearTimeout(toastTimer);
  if (el) el.className = 'toast';
}

// ----------------------------------------------------------------- dialog

/**
 * A modal dialog. Resolves with `false` on cancel, `true` on confirm, or
 * the input's value when `input` is given.
 * opts: title, body (string | Node | array), confirm, cancel, danger,
 *       input: { label, placeholder, value }, choices: [{value, label, hint, checked}]
 */
export function dialog(opts) {
  dismissToast();
  return new Promise((resolve) => {
    const d = h('dialog', { class: 'dialog', 'aria-labelledby': 'dlg-title' });
    let inputEl = null;
    let choiceName = nextId('choice');
    const bodyNodes = [];
    for (const part of [].concat(opts.body || [])) {
      bodyNodes.push(typeof part === 'string' ? h('p', { text: part }) : part);
    }
    if (opts.choices) {
      const fs = h('fieldset', { class: 'choices' }, h('legend', { class: 'sr-only', text: opts.title }));
      for (const c of opts.choices) {
        const id = nextId('ch');
        fs.append(h('label', { class: 'choice', for: id },
          h('input', { type: 'radio', name: choiceName, id, value: c.value, checked: !!c.checked }),
          h('span', { class: 'choice-text' },
            h('span', { class: 'choice-label', text: c.label }),
            c.hint ? h('span', { class: 'choice-hint', text: c.hint }) : null)));
      }
      bodyNodes.push(fs);
    }
    if (opts.input) {
      const id = nextId('dlg-input');
      inputEl = h('input', { id, type: 'text', class: 'input', placeholder: opts.input.placeholder || '', value: opts.input.value || '', autocomplete: 'off' });
      bodyNodes.push(h('div', { class: 'field' }, h('label', { for: id, text: opts.input.label }), inputEl));
    }
    const confirmBtn = button(opts.confirm || 'OK', null, { variant: opts.danger ? 'danger' : 'primary', type: 'submit' });
    const cancelBtn = button(opts.cancel || 'Cancel', () => finish(false), { variant: 'secondary' });
    const form = h('form', { method: 'dialog', class: 'dialog-form' },
      h('h2', { id: 'dlg-title', class: 'dialog-title', text: opts.title }),
      h('div', { class: 'dialog-body' }, bodyNodes),
      h('div', { class: 'dialog-actions' }, opts.cancel === null ? null : cancelBtn, confirmBtn));
    let done = false;
    function finish(value) {
      if (done) return;
      done = true;
      d.close();
      d.remove();
      resolve(value);
    }
    form.addEventListener('submit', (e) => {
      e.preventDefault();
      if (opts.choices) {
        const sel = form.querySelector(`input[name="${choiceName}"]:checked`);
        finish(sel ? sel.value : false);
      } else {
        finish(inputEl ? inputEl.value : true);
      }
    });
    d.addEventListener('cancel', (e) => { e.preventDefault(); finish(false); });
    d.append(form);
    document.body.append(d);
    d.showModal();
    (inputEl || (opts.danger ? cancelBtn : confirmBtn)).focus();
  });
}

// ----------------------------------------------------------------- misc

export function shortId(id) {
  return String(id || '').slice(0, 7);
}

export function relativeTime(iso) {
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return '';
  const s = Math.round((Date.now() - t) / 1000);
  if (s < 45) return 'just now';
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min ago`;
  const hr = Math.round(m / 60);
  if (hr < 24) return `${hr} h ago`;
  const d = Math.round(hr / 24);
  if (d < 30) return d === 1 ? 'yesterday' : `${d} days ago`;
  return new Date(t).toLocaleDateString();
}

export function absoluteTime(iso) {
  const t = Date.parse(iso);
  return Number.isNaN(t) ? '' : new Date(t).toLocaleString();
}

export function debounce(fn, ms) {
  let t = 0;
  const wrapped = (...args) => {
    clearTimeout(t);
    t = setTimeout(() => fn(...args), ms);
  };
  wrapped.cancel = () => clearTimeout(t);
  return wrapped;
}

/** Empty-state block. */
export function emptyState(title, text, action) {
  return h('div', { class: 'empty' },
    h('div', { class: 'empty-mark' }, icon('book', 22)),
    h('h3', { text: title }),
    text ? h('p', { text }) : null,
    action || null);
}

/** Error-state block with a retry button. */
export function errorState(title, err, retry) {
  return h('div', { class: 'empty empty-error', role: 'alert' },
    h('div', { class: 'empty-mark' }, icon('alert', 22)),
    h('h3', { text: title }),
    h('p', { text: err && err.message ? err.message : String(err || 'Something went wrong.') }),
    retry ? button('Try again', retry, { variant: 'secondary' }) : null);
}
