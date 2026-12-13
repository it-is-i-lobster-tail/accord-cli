// Shared helpers of the black-box browser tests (authoring.test.js,
// access.test.js): a REAL accordd (with the scheduler and the fake worker of
// crates/accord-systest when asked), the real `accord` CLI, git as the
// oracle, and Playwright pages that record every console error, page error,
// failed request, external request and CSP violation.
//
// Not a test itself. Binaries: argv[2] or $CARGO_TARGET_DIR/debug (needs
// accordd, accord and accord-fakeworker: cargo build -p accordd -p accord
// -p accord-systest --bins). Screenshots: argv[3], $UI_SHOTS or
// ./ui-shots-test.
'use strict';

const { spawn, execFileSync, spawnSync } = require('child_process');
const path = require('path');
const fs = require('fs');
const os = require('os');

const root = path.resolve(__dirname, '../../../..');
const binDir = process.argv[2]
  || path.join(process.env.CARGO_TARGET_DIR || path.join(root, 'target'), 'debug');
const shotsDir = process.argv[3] || process.env.UI_SHOTS || path.join(process.cwd(), 'ui-shots-test');
fs.mkdirSync(shotsDir, { recursive: true });

const GIT_ENV = {
  GIT_AUTHOR_NAME: 'Test', GIT_AUTHOR_EMAIL: 'test@example.com',
  GIT_COMMITTER_NAME: 'Test', GIT_COMMITTER_EMAIL: 'test@example.com',
  GIT_CONFIG_GLOBAL: '/dev/null', GIT_CONFIG_SYSTEM: '/dev/null',
};

let failures = 0;
let passes = 0;
function check(cond, what) {
  if (cond) { passes += 1; console.log(`  ok   ${what}`); } else { failures += 1; console.log(`  FAIL ${what}`); }
  return !!cond;
}
function section(title) { console.log(title); }
function summary(extra) {
  console.log(`\n${passes} passed, ${failures} failed; screenshots in ${shotsDir}${extra ? `; ${extra}` : ''}`);
  return failures ? 1 : 0;
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Polls `fn` (sync or async) until it returns truthy; throws after `ms`. */
async function until(what, fn, ms = 30000, every = 100) {
  const end = Date.now() + ms;
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out after ${ms} ms waiting for ${what}`);
    await sleep(every);
  }
}

/**
 * Starts accordd on a fresh home. opts: { scheduler: true, fake: true,
 * extra: [] }. With `fake`, config.json runs the claude and codex providers
 * as the fake worker (a script provider), as the Rust system tests do.
 */
async function startDaemon(opts = {}) {
  const { scheduler = true, fake = true, extra = [] } = opts;
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'accord-bt-'));
  const ctl = path.join(home, '..', `${path.basename(home)}-ctl`);
  fs.mkdirSync(ctl, { recursive: true });
  fs.writeFileSync(path.join(ctl, 'control.json'), '{}');
  if (fake) {
    const prov = { kind: 'script', binary: path.join(binDir, 'accord-fakeworker'), env: { ACCORD_FAKE_CONTROL: path.join(ctl, 'control.json') } };
    fs.writeFileSync(path.join(home, 'config.json'), JSON.stringify({
      providers: { claude: prov, codex: prov },
      limits: { retry_backoff_base: '100ms', retry_backoff_max: '1s' },
    }));
  }
  const args = ['--home', home, '--bind', '127.0.0.1:0', '--tick', '100ms', ...(scheduler ? [] : ['--no-scheduler']), ...extra];
  const logPath = `${home}.log`;
  const log = fs.openSync(logPath, 'a');
  const child = spawn(path.join(binDir, 'accordd'), args, { stdio: ['ignore', log, log], env: { ...process.env, ...GIT_ENV } });
  const ep = path.join(home, 'endpoint.json');
  const info = await until('accordd to write endpoint.json', () => {
    if (child.exitCode !== null) throw new Error(`accordd exited ${child.exitCode}: ${fs.readFileSync(logPath, 'utf8')}`);
    try {
      const j = JSON.parse(fs.readFileSync(ep, 'utf8'));
      const token = fs.readFileSync(path.join(home, 'user.token'), 'utf8').trim();
      if (j.pid === child.pid && token) return { url: j.url, token };
    } catch { /* being written */ }
    return null;
  }, 30000, 50);
  const base = `${info.url.replace(/\/mcp$/, '')}/ui/`;
  const d = {
    home, ctl, child, base, token: info.token, logPath, cfg: path.join(home, 'config'),
    accord(...a) {
      return execFileSync(path.join(binDir, 'accord'), ['--home', home, ...a], { encoding: 'utf8', env: { ...process.env, ...GIT_ENV } });
    },
    /** Like accord() but returns {code, stdout, stderr} instead of throwing. */
    accordRaw(...a) {
      const r = spawnSync(path.join(binDir, 'accord'), ['--home', home, ...a], { encoding: 'utf8', env: { ...process.env, ...GIT_ENV } });
      return { code: r.status, stdout: r.stdout, stderr: r.stderr };
    },
    json(...a) { return JSON.parse(d.accord(...a)); },
    git(...a) { return execFileSync('git', ['-C', d.cfg, ...a], { encoding: 'utf8', env: { ...process.env, ...GIT_ENV } }); },
    log() { return fs.readFileSync(logPath, 'utf8'); },
    runs() {
      try {
        return fs.readFileSync(path.join(ctl, 'runs.jsonl'), 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l));
      } catch { return []; }
    },
    repo(name) {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), `accord-bt-${name}-`));
      const g = (...a) => execFileSync('git', ['-C', dir, ...a], { env: { ...process.env, ...GIT_ENV } });
      g('init', '-q', '-b', 'main');
      fs.writeFileSync(path.join(dir, 'README.md'), '# demo\n');
      g('add', '-A');
      g('commit', '-q', '-m', 'initial');
      return dir;
    },
    stop() { try { child.kill(); } catch { /* gone */ } },
  };
  return d;
}

/**
 * Starts an objective with the CLI and drives it to completion, answering
 * the plan's own questions (phase approval, user acceptance) like the user.
 * Returns { id, overview }.
 */
async function runObjective(d, repo, extraArgs = [], title = 'Browser-test objective') {
  const created = d.json('objective', 'create', '--title', title, '--description', 'created by the browser test',
    '--repo', repo, '--criterion', 'the README mentions the new flag', ...extraArgs);
  const id = created.objective_id;
  const answered = new Set();
  let ov = null;
  await until(`objective ${id} to complete`, () => {
    ov = d.json('board', id);
    if (ov.state === 'completed') return true;
    if (['failed', 'cancelled', 'blocked'].includes(ov.state)) throw new Error(`objective ${id} ended ${ov.state}: ${JSON.stringify(ov).slice(0, 600)}`);
    for (const q of ov.open_questions || []) {
      if (answered.has(q.id)) continue;
      answered.add(q.id);
      const opt = q.options.find((o) => o.key === 'approve' || o.key === 'accept');
      if (!opt) throw new Error(`question without an approve/accept option: ${JSON.stringify(q)}`);
      d.accord('answer', q.id, '--option', opt.key);
    }
    return false;
  }, 120000, 200);
  return { id, overview: ov, answered: [...answered] };
}

// ----------------------------------------------------------------- pages

/** Console errors/warnings, page errors, failed and external requests, CSP violations. */
function watch(page, problems, { allow = [] } = {}) {
  const keep = (m) => !allow.some((re) => re.test(m));
  page.on('console', (m) => { if (['error', 'warning'].includes(m.type()) && keep(m.text())) problems.push(`console ${m.type()}: ${m.text()}`); });
  page.on('pageerror', (e) => problems.push(`page error: ${e.message}`));
  page.on('requestfailed', (r) => { if (keep(r.failure()?.errorText || '')) problems.push(`request failed: ${r.url()} ${r.failure()?.errorText}`); });
  page.on('request', (r) => {
    const u = r.url();
    if (!u.startsWith('http://127.0.0.1') && !u.startsWith('data:') && !u.startsWith('blob:') && u !== 'about:blank') problems.push(`external request: ${u}`);
  });
}

async function newPage(browser, { scheme = 'light', width = 1440, height = 900, scale = 2, problems, allow } = {}) {
  const ctx = await browser.newContext({ viewport: { width, height }, deviceScaleFactor: scale, colorScheme: scheme });
  await ctx.addInitScript(() => {
    window.__csp = [];
    document.addEventListener('securitypolicyviolation', (e) => window.__csp.push(`${e.violatedDirective} ${e.blockedURI}`));
  });
  const page = await ctx.newPage();
  if (problems) watch(page, problems, { allow });
  return page;
}

async function cspViolations(page) {
  return page.evaluate(() => window.__csp || []);
}

async function shot(page, name, opts = {}) {
  await page.waitForTimeout(250);
  await page.screenshot({ path: path.join(shotsDir, `${name}.png`), ...opts });
}

module.exports = {
  root, binDir, shotsDir, GIT_ENV, check, section, summary, sleep, until, startDaemon, runObjective,
  watch, newPage, cspViolations, shot, fs, path, os,
};
