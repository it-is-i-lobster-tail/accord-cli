// JSON API client. The token lives in sessionStorage (this tab only) and is
// sent as a bearer header; it is never put in a URL.

const KEY = 'accord-ui-token';

export function getToken() {
  try { return sessionStorage.getItem(KEY) || ''; } catch { return memoryToken; }
}

const TOOLS_KEY = 'accord-tools-v1';
let toolsCache;
let pending;

export function cachedTools() {
  if (!toolsCache) {
    try { toolsCache = JSON.parse(sessionStorage.getItem(TOOLS_KEY)); } catch { /* storage unavailable */ }
  }
  return toolsCache;
}

export function scanTools() {
  if (!pending) {
    const token = getToken();
    const scan = (async () => {
      const flags = await api.tools();
      if (getToken() !== token) throw new Error('Session changed');
      const report = flags.claude || flags.codex || flags.hermes ? await api.toolStatus() : null;
      const result = { flags, report, checkedAt: Date.now() };
      if (pending === scan && getToken() === token) {
        toolsCache = result;
        try { sessionStorage.setItem(TOOLS_KEY, JSON.stringify(result)); } catch { /* memory only */ }
      }
      return result;
    })().finally(() => { if (pending === scan) pending = null; });
    pending = scan;
  }
  return pending;
}

export function setToken(token) {
  if (token !== getToken()) {
    pending = toolsCache = null;
    try { sessionStorage.removeItem(TOOLS_KEY); } catch { /* memory only */ }
  }
  try {
    if (token) sessionStorage.setItem(KEY, token);
    else sessionStorage.removeItem(KEY);
  } catch { /* storage unavailable: keep the token in memory only */ }
  memoryToken = token || '';
}

let memoryToken = '';

export class ApiError extends Error {
  constructor(status, code, message, problems) {
    super(message);
    this.status = status;
    this.code = code;
    this.problems = problems || [];
  }
}

async function request(method, path, body) {
  const token = getToken() || memoryToken;
  const headers = { Accept: 'application/json' };
  if (token) headers.Authorization = `Bearer ${token}`;
  const init = { method, headers, cache: 'no-store', credentials: 'omit', redirect: 'error' };
  if (body !== undefined) {
    headers['Content-Type'] = 'application/json';
    init.body = JSON.stringify(body);
  }
  let res;
  try {
    res = await fetch(`api${path}`, init);
  } catch {
    throw new ApiError(0, 'network', 'Accord is not reachable. Is the daemon running?');
  }
  let data = null;
  const text = await res.text();
  if (text) {
    try { data = JSON.parse(text); } catch { data = null; }
  }
  if (!res.ok) {
    const err = new ApiError(res.status, data?.code || 'error', data?.message || `${res.status} ${res.statusText}`, data?.problems);
    // detail.token: the token that was refused (a late answer to a request
    // sent with an older token must not end the current session).
    if (res.status === 401) window.dispatchEvent(new CustomEvent('accord:unauthorized', { detail: { token } }));
    throw err;
  }
  return data;
}

const enc = encodeURIComponent;
const q = (params) => {
  const parts = Object.entries(params).filter(([, v]) => v !== undefined && v !== null && v !== '').map(([k, v]) => `${enc(k)}=${enc(v)}`);
  return parts.length ? `?${parts.join('&')}` : '';
};

export async function revision(text) {
  if (text == null) return '';
  const bytes = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text));
  return Array.from(new Uint8Array(bytes), b => b.toString(16).padStart(2, '0')).join('');
}

export const api = {
  update: () => request('GET', '/update'),
  session: () => request('GET', '/session'),
  plans: () => request('GET', '/plans'),
  plan: (name) => request('GET', `/plans/${enc(name)}`),
  validatePlan: (yaml) => request('POST', '/plans/validate', { yaml }),
  previewPlan: (yaml, skips) => request('POST', '/plans/preview', { yaml, skips: skips || [] }),
  savePlan: (name, yaml, message, expected_sha256) => request('PUT', `/plans/${enc(name)}`, { yaml, message, expected_sha256 }),
  deletePlan: (name, expected_sha256) => request('DELETE', `/plans/${enc(name)}${expected_sha256 === undefined ? '' : `?expected_sha256=${enc(expected_sha256)}`}`),
  selector: () => request('GET', '/selector'),
  validateSelector: (yaml) => request('POST', '/selector/validate', { yaml }),
  saveSelector: (yaml, message, expected_sha256) => request('PUT', '/selector', { yaml, message, expected_sha256 }),
  chooseFolder: () => request('POST', '/choose-folder'),
  projects: () => request('GET', '/projects'),
  validateProjects: (yaml) => request('POST', '/projects/validate', { yaml }),
  saveProjects: (yaml, message, expected_sha256) => request('PUT', '/projects', { yaml, message, expected_sha256 }),
  saveProject: (name, project, message, expected_sha256) => request('PUT', `/projects/${enc(name)}`, { project, message, expected_sha256 }),
  deleteProject: (name, expected_sha256) => request('DELETE', `/projects/${enc(name)}${expected_sha256 === undefined ? '' : `?expected_sha256=${enc(expected_sha256)}`}`),
  toolStatus: () => request('POST', '/tools/status'),
  tools: () => request('GET', '/tools'),
  status: () => request('GET', '/status'),
  skills: () => request('GET', '/skills'),
  skill: (name) => request('GET', `/skills/${enc(name)}`),
  saveSkill: (name, markdown, message, expected_sha256) => request('PUT', `/skills/${enc(name)}`, { markdown, message, expected_sha256 }),
  deleteSkill: (name, expected_sha256) => request('DELETE', `/skills/${enc(name)}${expected_sha256 === undefined ? '' : `?expected_sha256=${enc(expected_sha256)}`}`),
  profiles: () => request('GET', '/profiles'),
  schema: () => request('GET', '/schema'),
  usage: (objective, after) => request('GET', `/usage${q({ objective, after })}`),
  history: (file) => request('GET', `/history${q({ file })}`),
  diff: (commit, file) => request('GET', `/history/${enc(commit)}/diff${q({ file })}`),
  rollback: (commit, file, message) => request('POST', `/history/${enc(commit)}/rollback`, { file: file || null, message }),
};
