// Shell: sign-in, navigation, the unsaved-changes guard and shared page parts.

import { api, getToken, setToken, cachedTools, scanTools } from './api.js';
import { h, clear, button, badge, errorState, dialog, toast, dismissToast, icon, shortId } from './dom.js';
import { plansList, planEditor } from './plans.js';
import { selectorPage } from './selector.js';
import { projectsPage } from './projects.js';
import { skillsPage } from './skills.js';
import { usagePage } from './usage.js';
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
    refreshStatus();
    return r;
  } catch (e) {
    if (e.problems && e.problems.length) toast(`Not saved: ${e.problems.length} problem${e.problems.length === 1 ? '' : 's'} — ${e.problems[0].message}`, 'error');
    else toast(`Not saved: ${e.message}`, 'error');
    return null;
  }
}

// ------------------------------------------------- problems elsewhere banner

const DISMISSED = 'accord-ui-dismissed';

function dismissed() {
  try { return new Set(JSON.parse(sessionStorage.getItem(DISMISSED) || '[]')); } catch { return new Set(); }
}

function dismiss(key) {
  const s = dismissed();
  s.add(key);
  try { sessionStorage.setItem(DISMISSED, JSON.stringify([...s])); } catch { /* memory only */ }
}

/** The repository file the current page edits, if any. */
function currentFile() {
  const { parts } = parseHash();
  if (parts[0] === 'plans' && parts[1] && parts[1] !== 'new') return `plans/${parts[1]}.yaml`;
  if (parts[0] === 'selector') return 'selector.yaml';
  if (parts[0] === 'projects') return 'projects.yaml';
  if (parts[0] === 'skills' && parts[1]) return `skills/${parts[1]}/SKILL.md`;
  return null;
}

function fileHref(file) {
  let m = /^plans\/([^/]+)\.yaml$/.exec(file);
  if (m) return `#/plans/${encodeURIComponent(m[1])}`;
  if (file === 'selector.yaml') return '#/selector';
  if (file === 'projects.yaml') return '#/projects/file';
  m = /^skills\/([^/]+)\/SKILL\.md$/.exec(file);
  if (m) return `#/skills/${encodeURIComponent(m[1])}`;
  return `#/history?file=${encodeURIComponent(file)}`;
}

let statusSeq = 0;

/**
 * Banners above the page: files elsewhere in the repository with problems
 * (invalid plans cannot be selected) and edits made outside Accord that were
 * just committed. Each can be dismissed for this tab.
 */
export async function refreshStatus() {
  const mine = ++statusSeq;
  let st;
  try { st = await api.status(); } catch { return; }
  if (mine !== statusSeq) return;
  const el = main();
  if (!el) return;
  for (const old of el.querySelectorAll(':scope > .status-banners')) old.remove();
  const gone = dismissed();
  const here = currentFile();
  const banners = [];
  for (const ed of st.outside_edits || []) {
    const key = `outside:${ed.commit}`;
    if (gone.has(key)) continue;
    const bad = (ed.problems || []).length;
    banners.push(h('div', { class: ['banner', bad ? 'banner-warn' : 'banner-info'], role: 'status', dataset: { banner: 'outside' } }, icon('history', 16),
      h('div', { class: 'banner-text' },
        h('p', {}, h('strong', { text: 'Edits made outside Accord were committed ' }),
          h('a', { href: `#/history?commit=${ed.commit}`, text: shortId(ed.commit) }), h('span', { text: `: ${ed.files.join(', ')}.` })),
        bad ? h('p', { text: `${bad} file${bad === 1 ? '' : 's'} now ha${bad === 1 ? 's' : 've'} problems.` }) : null),
      button('Dismiss', () => { dismiss(key); refreshStatus(); }, { variant: 'ghost', small: true })));
  }
  const elsewhere = (st.problems || []).filter((f) => f.file !== here);
  const pkey = `problems:${elsewhere.map((f) => `${f.file}#${f.problems.length}`).join(',')}`;
  if (elsewhere.length && !gone.has(pkey)) {
    banners.push(h('div', { class: 'banner banner-error', role: 'status', dataset: { banner: 'problems' } }, icon('alert', 16),
      h('div', { class: 'banner-text' },
        h('p', {}, h('strong', { text: `${elsewhere.length} file${elsewhere.length === 1 ? '' : 's'} elsewhere in the configuration ha${elsewhere.length === 1 ? 's' : 've'} problems. ` }),
          h('span', { text: 'Invalid plans cannot be selected.' })),
        h('ul', { class: 'banner-list' }, elsewhere.map((f) => h('li', {},
          h('a', { class: 'mono', href: fileHref(f.file), text: f.file }),
          h('span', { text: ` — ${f.problems[0] ? f.problems[0].message : 'invalid'}${f.problems.length > 1 ? ` (+${f.problems.length - 1} more)` : ''}` }))))),
      button('Dismiss', () => { dismiss(pkey); refreshStatus(); }, { variant: 'ghost', small: true })));
  }
  if (!banners.length) return;
  const box = h('div', { class: 'status-banners' }, banners);
  const headEl = el.querySelector(':scope > .page-head');
  if (headEl) headEl.after(box); else el.prepend(box);
}

export function navigate(hash, { force = false } = {}) {
  if (force) skipGuard = true;
  if (location.hash === hash) route();
  else location.hash = hash;
}

// ----------------------------------------------------------------- routing

function hermesCatalog(providers) {
  const groups = Object.entries(providers);
  const total = groups.reduce((sum, [, ids]) => sum + ids.length, 0);
  const list = h('div');
  const search = h('input', { type: 'search', class: 'input', placeholder: 'Filter models', 'aria-label': 'Filter Hermes models' });
  const summary = h('span', { class: 'hint', 'aria-live': 'polite' });
  const names = new Map([['anthropic', 'Anthropic'], ['openai-api', 'OpenAI API'], ['openai-codex', 'OpenAI Codex']]);
  function filter() {
    const query = search.value.trim().toLowerCase();
    let count = 0;
    clear(list);
    for (const [id, models] of groups) {
      const name = names.get(id) || id;
      const matches = models.filter(model => (name + ' ' + model).toLowerCase().includes(query));
      if (!matches.length && query) continue;
      count += matches.length;
      list.append(h('details', { class: 'tool-provider', open: true },
        h('summary', {}, name, ' ', badge(String(matches.length))),
        matches.length ? h('ul', {}, matches.map(model => h('li', { class: 'mono', text: model })))
          : h('p', { class: 'hint', text: 'Model list unavailable for this provider.' })));
    }
    if (query && !count) list.append(h('p', { class: 'model-empty', text: 'No matching models.' }));
    summary.textContent = (query ? `${count} of ` : '') + `${total} ${total === 1 ? 'model' : 'models'}`;
  }
  search.addEventListener('input', filter);
  filter();
  return h('section', { class: 'card tools-list' },
    h('div', { class: 'model-head' }, h('h2', {}, 'Hermes models ', summary), total ? search : null),
    h('p', { class: 'hint model-note' }, 'Hermes can direct Accord over MCP. Its models are unavailable as worker profiles. Run ', h('code', { text: 'accord connect' }), ' for setup.'),
    list, h('p', { class: 'hint model-note', text: 'Hermes may include cached or suggested models. Access can vary by account. No prompts were sent.' }));
}

function toolsPage(el) {
  const tools = [
    ['claude', 'Claude Code', 'Worker and MCP client'],
    ['codex', 'Codex', 'Worker and MCP client'],
    ['hermes', 'Hermes', 'MCP client only'],
  ];
  const body = h('div', { class: 'page-body tools-page' });
  const note = h('span', { class: 'hint', role: 'status' });
  const refresh = button('Check again', scan);
  clear(el).append(pageHead('Local tools', 'Commands and sign-in status for the Accord service.', note, refresh), body);
  let last = cachedTools();
  function display({ flags, report }) {
    const count = tools.filter(([key]) => flags[key]).length;
    const filter = body.querySelector('input[type=search]');
    const active = filter && document.activeElement === filter;
    clear(body).append(h('section', { class: 'card tools-list' },
      h('h2', { text: `${count} of ${tools.length} commands found` }),
      tools.map(([key, name, role]) => {
        const login = key === 'hermes' ? report?.hermes?.login : report?.[key];
        const state = h('div', { class: 'badges' }, flags[key]
          ? [badge('Found'), login === true ? badge('Signed in', 'success')
            : login === false ? badge('Signed out', 'warn') : badge('Sign-in unknown')]
          : badge('Not found', 'warn'));
        return h('div', { class: 'tool-row' },
          h('div', {}, h('strong', { text: name }), ' ', h('code', { text: key }), h('p', { class: 'hint', text: role })), state);
      })));
    if (count < tools.length) body.append(h('p', {}, 'Install missing commands on the service’s PATH. Restart the service if PATH changes.'));
    if (flags.hermes && report?.hermes?.login) body.append(hermesCatalog(report.hermes.providers));
    body.append(h('p', { class: 'hint', text: 'Hermes sign-in reflects its provider credentials. Claude Code and Codex use their own logins.' }),
      h('p', {}, 'Run ', h('code', { text: 'accord connect' }), ' in your terminal for MCP setup instructions.'));
    const search = body.querySelector('input[type=search]');
    if (search && filter) {
      search.value = filter.value;
      search.dispatchEvent(new Event('input'));
      if (active) search.focus({ preventScroll: true });
    }
  }
  async function scan() {
    refresh.disabled = true;
    if (last) note.textContent = 'Refreshing…';
    else clear(body).append(loading('Checking local tools…'));
    try {
      last = await scanTools();
      display(last);
      note.textContent = '';
    } catch (err) {
      if (last) note.textContent = 'Refresh failed. Showing previous results.';
      else clear(body).append(errorState('Could not check local tools', err, scan));
    } finally {
      refresh.disabled = false;
    }
  }
  if (last) display(last);
  const age = last && Date.now() - last.checkedAt;
  if (!last || !(age >= 0 && age < 60_000)) scan();
}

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
  // A forced navigation (after a save, delete or rollback) keeps its toast.
  if (!skipGuard) dismissToast();
  if (location.hash !== currentHash && currentHash) {
    const target = location.hash;
    const ask = !skipGuard && current.dirty && current.dirty();
    // The old page is still shown while asking: so is its address.
    if (ask) history.replaceState(null, '', currentHash);
    const ok = await confirmLeave();
    if (!ok) {
      history.replaceState(null, '', currentHash);
      return;
    }
    if (ask) history.replaceState(null, '', target);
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
    else if (section === 'projects') page = await projectsPage(el, parts[1], params);
    else if (section === 'skills') page = await skillsPage(el, parts[1], params);
    else if (section === 'tools') toolsPage(el);
    else if (section === 'usage') page = usagePage(el, params);
    else if (section === 'history') page = await historyPage(el, params);
    else {
      clear(el).append(pageHead('Not found', 'There is no page at this address.'),
        h('div', { class: 'page-body' }, button('Go to plans', () => navigate('#/plans'), { variant: 'primary' })));
    }
  } catch (e) {
    clear(el).append(pageHead('Something went wrong', e.message || String(e)));
  }
  current = page || {};
  refreshStatus();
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
  h('p', { class: 'signin-text' }, 'Run ', h('code', { text: 'accord ui' }), ' to open a fresh editor link. Keep your owner token private.'),
  h('div', { class: 'field' }, h('label', { class: 'field-label', for: 'token', text: 'User token' }), input,
    h('p', { class: 'hint', id: 'token-hint', text: 'Kept for this tab only and sent as a bearer header.' })),
  err,
  button('Sign in', null, { variant: 'primary', type: 'submit', class: 'btn-block' }));
  box.append(form);
  input.focus();
}

let startSeq = 0;

async function start() {
  // The token tried, read before the request: a refusal clears it.
  const tried = getToken();
  const mine = ++startSeq;
  let session;
  try {
    session = await api.session();
  } catch (e) {
    if (mine !== startSeq) return; // a newer sign-in superseded this one
    if (e.status === 401) {
      if (getToken() === tried) setToken('');
      showSignIn(tried ? 'That token was not accepted. Run accord ui to open a fresh editor link.' : '');
    } else {
      showSignIn(e.message);
    }
    return;
  }
  if (mine !== startSeq) return;
  document.getElementById('signin').hidden = true;
  document.getElementById('app').hidden = false;
  const who = document.getElementById('who');
  if (who) who.textContent = session.principal;
  const notice = document.getElementById('update');
  notice.hidden = true;
  api.update().then(({ available, release_url }) => {
    if (mine !== startSeq || !available) return;
    notice.replaceChildren(h('a', {
      href: release_url, target: '_blank', rel: 'noopener noreferrer',
      title: 'View release notes on GitHub (opens in a new tab)',
    }, 'New version ', h('span', {}, available), ' available'));
    notice.hidden = false;
  }).catch(() => { /* The editor works offline. */ });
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
  window.addEventListener('accord:unauthorized', (e) => {
    // Only for a session that was working; start() reports its own failure.
    if (document.getElementById('app').hidden) return;
    // A late refusal of a request sent with an older token is not this
    // session's end.
    const refused = e.detail ? e.detail.token : undefined;
    if (refused !== undefined && refused !== getToken()) return;
    setToken('');
    showSignIn('Your session ended. Run accord ui to open a fresh editor link.');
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
