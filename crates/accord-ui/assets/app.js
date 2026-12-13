// Shell: sign-in, navigation, the unsaved-changes guard and shared page parts.

import { api, getToken, setToken } from './api.js';
import { h, clear, button, dialog, toast, icon, shortId } from './dom.js';
import { plansList, planEditor } from './plans.js';
import { selectorPage } from './selector.js';
import { projectsPage } from './projects.js';
import { skillsPage } from './skills.js';
import { historyPage } from './history.js';

const main = () => document.getElementById('main');
let current = {};
let currentHash = '';
let skipGuard = false;

// ------------------------------------------------------------ shared parts

export function pageHead(title, subtitle, ...actions) {
  return h('header', { class: 'page-head' },
    h('div', { class: 'page-heading' },
      h('h1', { class: 'page-title' }, h('span', { text: title })),
      subtitle ? h('p', { class: 'page-sub', text: subtitle }) : null),
    actions.length ? h('div', { class: 'page-actions' }, actions) : null);
}

export function loading(text = 'Loading…') {
  return h('div', { class: 'loading', role: 'status' }, h('span', { class: 'spinner', 'aria-hidden': 'true' }), h('span', { text }));
}

/**
 * Ask for an optional commit message, then save. Returns the result or null.
 * opts: { file, note, save(message) }
 */
export async function saveFlow({ file, note, save }) {
  const message = await dialog({
    title: 'Save changes',
    body: [h('p', {}, 'Saves ', h('code', { text: file }), ' as one commit in the configuration repository.'), note || null].filter(Boolean),
    input: { label: 'Message (optional)', placeholder: 'What changed and why' },
    confirm: 'Save',
  });
  if (message === false) return null;
  try {
    const r = await save(message.trim() || undefined);
    toast(`Saved · commit ${shortId(r.commit)}`, 'success');
    return r;
  } catch (e) {
    if (e.problems && e.problems.length) toast(`Not saved: ${e.problems.length} problem${e.problems.length === 1 ? '' : 's'} — ${e.problems[0].message}`, 'error');
    else toast(`Not saved: ${e.message}`, 'error');
    return null;
  }
}

export function navigate(hash, { force = false } = {}) {
  if (force) skipGuard = true;
  if (location.hash === hash) route();
  else location.hash = hash;
}

// ----------------------------------------------------------------- routing

function parseHash() {
  const raw = location.hash.replace(/^#\/?/, '');
  const [path, query] = raw.split('?');
  const parts = path.split('/').filter(Boolean).map(decodeURIComponent);
  return { parts, params: new URLSearchParams(query || '') };
}

async function confirmLeave() {
  if (skipGuard) { skipGuard = false; return true; }
  if (!current.dirty || !current.dirty()) return true;
  return dialog({
    title: 'Discard unsaved changes?',
    body: 'You have changes that are not saved. Leaving this page discards them.',
    confirm: 'Discard changes',
    cancel: 'Keep editing',
    danger: true,
  });
}

async function route() {
  if (location.hash !== currentHash && currentHash) {
    const ok = await confirmLeave();
    if (!ok) {
      history.replaceState(null, '', currentHash);
      return;
    }
  }
  skipGuard = false;
  currentHash = location.hash;
  const { parts, params } = parseHash();
  const section = parts[0] || 'plans';
  for (const a of document.querySelectorAll('.nav-link')) {
    if (a.dataset.section === section) a.setAttribute('aria-current', 'page');
    else a.removeAttribute('aria-current');
  }
  const el = main();
  if (current.destroy) current.destroy();
  current = {};
  let page;
  try {
    if (section === 'plans' && parts[1]) page = await planEditor(el, parts[1], params);
    else if (section === 'plans') page = await plansList(el);
    else if (section === 'selector') page = await selectorPage(el);
    else if (section === 'projects') page = await projectsPage(el);
    else if (section === 'skills') page = await skillsPage(el, parts[1], params);
    else if (section === 'history') page = await historyPage(el, params);
    else {
      clear(el).append(pageHead('Not found', 'There is no page at this address.'),
        h('div', { class: 'page-body' }, button('Go to plans', () => navigate('#/plans'), { variant: 'primary' })));
    }
  } catch (e) {
    clear(el).append(pageHead('Something went wrong', e.message || String(e)));
  }
  current = page || {};
  document.title = `${(document.querySelector('.page-title span') || {}).textContent || 'Accord'} · Accord configuration`;
}

// ----------------------------------------------------------------- sign-in

function showSignIn(message) {
  document.getElementById('app').hidden = true;
  const box = document.getElementById('signin');
  box.hidden = false;
  clear(box);
  const input = h('input', { id: 'token', type: 'password', class: 'input', autocomplete: 'off', spellcheck: 'false', required: true, 'aria-describedby': 'token-hint' });
  const err = h('p', { class: 'field-error signin-error', role: 'alert', hidden: !message }, icon('alert', 13), h('span', { text: message || '' }));
  const form = h('form', { class: 'signin-card', on: { submit: async (e) => {
    e.preventDefault();
    const t = input.value.trim();
    if (!t) return;
    setToken(t);
    await start();
  } } },
  h('div', { class: 'brand brand-lg' }, h('span', { class: 'brand-mark', 'aria-hidden': 'true' }), h('span', { text: 'Accord' })),
  h('h1', { class: 'signin-title', text: 'Sign in to the configuration editor' }),
  h('p', { class: 'signin-text' }, 'Run ', h('code', { text: 'accord ui' }), ' to open this page already signed in, or paste your user token.'),
  h('div', { class: 'field' }, h('label', { class: 'field-label', for: 'token', text: 'User token' }), input,
    h('p', { class: 'hint', id: 'token-hint', text: 'Kept for this tab only and sent as a bearer header.' })),
  err,
  button('Sign in', null, { variant: 'primary', type: 'submit', class: 'btn-block' }));
  box.append(form);
  input.focus();
}

async function start() {
  let session;
  try {
    session = await api.session();
  } catch (e) {
    if (e.status === 401) {
      const had = !!getToken();
      setToken('');
      showSignIn(had ? 'That token was not accepted. Check it and try again.' : '');
    } else {
      showSignIn(e.message);
    }
    return;
  }
  document.getElementById('signin').hidden = true;
  document.getElementById('app').hidden = false;
  const who = document.getElementById('who');
  if (who) who.textContent = session.principal;
  if (!location.hash || location.hash === '#' || location.hash === '#/') history.replaceState(null, '', '#/plans');
  currentHash = '';
  await route();
}

function consumeTokenFragment() {
  const m = /^#token=([^&]*)/.exec(location.hash);
  if (!m) return false;
  setToken(decodeURIComponent(m[1]));
  history.replaceState(null, '', `${location.pathname}${location.search}#/plans`);
  return true;
}

function boot() {
  // Sign-in link: /ui/#token=… — read it, keep it for this tab, and remove
  // it from the address bar (and so from history) at once.
  consumeTokenFragment();
  window.addEventListener('hashchange', () => {
    if (consumeTokenFragment()) start();
    else route();
  });
  const skip = document.querySelector('.skip-link');
  if (skip) skip.addEventListener('click', (e) => { e.preventDefault(); main().focus(); });
  window.addEventListener('beforeunload', (e) => {
    if (current.dirty && current.dirty()) { e.preventDefault(); e.returnValue = ''; }
  });
  window.addEventListener('accord:unauthorized', () => {
    // Only for a session that was working; start() reports its own failure.
    if (document.getElementById('app').hidden) return;
    setToken('');
    showSignIn('Your session ended. Sign in again.');
  });
  document.getElementById('signout').addEventListener('click', () => {
    setToken('');
    current = {};
    showSignIn('');
  });
  if (!getToken()) { showSignIn(''); return; }
  start();
}

boot();
