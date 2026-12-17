// Browser test of the web editor against the REAL daemon: `accordd` with a
// fresh home, the built-in plans written by `accord plan init`, and every
// change checked in the configuration repository with git.
//
//   cargo build -p accordd -p accord
//   node crates/accord-ui/tests/browser/real.test.js [target/debug dir] [screenshot-dir]
//
// Defaults: $CARGO_TARGET_DIR/debug (or target/debug), and screenshots in
// $UI_SHOTS or ./ui-shots-real. Uses the pre-installed Playwright.
'use strict';

const { spawn, execFileSync } = require('child_process');
const path = require('path');
const fs = require('fs');
const os = require('os');
const { chromium } = require('playwright');

const binDir = process.argv[2] || require('./binaries').binDir;
const shots = process.argv[3] || process.env.UI_SHOTS || path.join(process.cwd(), 'ui-shots-real');
fs.mkdirSync(shots, { recursive: true });

let failures = 0;
let passes = 0;
function check(cond, what) {
  if (cond) { passes += 1; console.log(`  ok   ${what}`); } else { failures += 1; console.log(`  FAIL ${what}`); }
}

const home = fs.mkdtempSync(path.join(os.tmpdir(), 'accord-ui-real-'));
const cfg = path.join(home, 'config');

function accord(...args) {
  return execFileSync(path.join(binDir, 'accord'), ['--home', home, ...args], { encoding: 'utf8' });
}
function git(...args) {
  return execFileSync('git', ['-C', cfg, ...args], { encoding: 'utf8' });
}

async function startDaemon() {
  const env = { ...process.env, HOME: home, ACCORD_HOME: home,
    CLAUDE_CONFIG_DIR: path.join(home, '.claude'), CODEX_HOME: path.join(home, '.codex'),
    HERMES_HOME: path.join(home, '.hermes') };
  const child = spawn(path.join(binDir, 'accordd'), ['--home', home, '--bind', '127.0.0.1:0', '--no-scheduler'],
    { env, stdio: ['ignore', 'ignore', 'pipe'] });
  let err = '';
  child.stderr.on('data', (d) => { err += d; });
  const ep = path.join(home, 'endpoint.json');
  for (let i = 0; i < 300; i += 1) {
    if (child.exitCode !== null) throw new Error(`accordd exited ${child.exitCode}: ${err}`);
    if (fs.existsSync(ep)) {
      try {
        const { url } = JSON.parse(fs.readFileSync(ep, 'utf8'));
        const token = fs.readFileSync(path.join(home, 'user.token'), 'utf8').trim();
        return { child, base: `${url.replace(/\/mcp$/, '')}/ui/`, token };
      } catch { /* being written */ }
    }
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error(`accordd did not write endpoint.json: ${err}`);
}

function watch(page, problems) {
  page.on('console', (m) => { if (m.type() === 'error' || m.type() === 'warning') problems.push(`console ${m.type()}: ${m.text()}`); });
  page.on('pageerror', (e) => problems.push(`page error: ${e.message}`));
  page.on('requestfailed', (r) => problems.push(`request failed: ${r.url()}`));
  page.on('request', (r) => { if (!r.url().startsWith('http://127.0.0.1')) problems.push(`external request: ${r.url()}`); });
}

async function newPage(browser, scheme, problems) {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2, colorScheme: scheme });
  const page = await ctx.newPage();
  watch(page, problems);
  return page;
}

async function shot(page, name) {
  await page.waitForTimeout(250);
  await page.screenshot({ path: path.join(shots, `${name}.png`) });
}

async function noToast(page) {
  await page.waitForFunction(() => !document.querySelector('.toast.show'), null, { timeout: 10000 }).catch(() => {});
}

(async () => {
  let daemon = null;
  let browser = null;
  const problems = [];
  try {
    daemon = await startDaemon();
    const { base, token } = daemon;
    console.log(`accordd at ${base} (home ${home})`);
    const uiLine = accord('ui').trim();
    const signInPrefix = `${base}#token=`;
    const editorToken = uiLine.slice(signInPrefix.length);
    if (!uiLine.startsWith(signInPrefix) || !/^[A-Za-z0-9_-]+$/.test(editorToken) || uiLine.includes(token)) {
      throw new Error('accord ui must print a link with a distinct editor token in the fragment');
    }
    check(true, 'accord ui prints the editor sign-in URL');

    browser = await chromium.launch({ executablePath: process.env.E2E_CHROMIUM_PATH });
    const page = await newPage(browser, 'light', problems);

    console.log('sign in with the fragment');
    await page.goto(uiLine);
    await page.getByRole('heading', { name: 'Plans', level: 1 }).waitFor();
    check(!page.url().includes(editorToken) && !page.url().includes(token), 'address bar has no token');
    check(await page.evaluate((session) => sessionStorage.getItem('accord-ui-token') === session, editorToken),
      'the editor runs with the session token');
    await page.getByRole('link', { name: 'Usage', exact: true }).click();
    await page.getByText('No activity yet').waitFor();
    const work = path.join(home, 'sample');
    fs.mkdirSync(work);
    execFileSync('git', ['init', '-q', work]);
    execFileSync('git', ['-C', work, '-c', 'user.name=Test', '-c', 'user.email=test@example.org', 'commit', '--allow-empty', '-qm', 'Initial']);
    accord('trust', 'grant', work);
    accord('objective', 'create', '--title', 'Export orders', '--description', 'Make order exports available to analysts.',
      '--repo', work, '--criterion', 'Export all orders', '--plan', 'quick', '--difficulty', 'small');
    await page.getByRole('button', { name: 'Refresh', exact: true }).click();
    await page.getByText('Export all orders', { exact: true }).waitFor();
    check(page.url().endsWith('#/usage') && (await page.title()).includes('Usage history'), 'real objective activity in Usage');
    await shot(page, 'usage-real');

    // Exercise both sides of a consultation and a reopened verdict without running providers.
    const agent = { id: 'asg_writer', agent: 'Writer', provider: 'local', attempts: 1, cost: 0 };
    const reviewer = { ...agent, id: 'asg_editor', agent: 'Reviewer' };
    const events = [];
    function revision(kind, id, rev, state, actor, data) {
      events.push({ seq: events.length + 1, type: rev === 1 ? 'record.created' : 'record.updated',
        record_id: id, record_rev: rev, actor, data, payload: { kind, state }, at: '2026-12-16T18:10:00Z' });
    }
    const ask = { asker_phase: 'design', asker: 'author:asg_writer', target: 'review', question: 'How should we handle cancelled orders?' };
    revision('consultation', 'con_orders', 1, 'open', ask.asker, ask);
    revision('consultation', 'con_orders', 2, 'answered', 'checker:asg_editor',
      { ...ask, answer: 'Include them with their status.', answered_by: 'checker:asg_editor' });
    revision('task', 'task_export', 1, 'submitted', ask.asker, { phase: 'implement', title: 'Write the CSV export' });
    const verdict = { verdict: 'challenge', rationale: 'The status column is missing.', target_kind: 'task', target: { id: 'task_export', rev: 1 } };
    revision('approval', 'app_status', 1, 'recorded', 'checker:asg_editor', verdict);
    revision('approval', 'app_status', 2, 'reopened', 'coordinator', verdict);
    revision('task', 'task_export', 2, 'submitted', ask.asker, { title: 'Add the status column' });
    revision('approval', 'app_second', 1, 'recorded', 'checker:asg_editor',
      { ...verdict, verdict: 'approve', rationale: 'All statuses are present.', target: { id: 'task_export', rev: 2 } });
    await page.route('**/ui/api/usage?objective=*', r => r.fulfill({ json: { events, agents: [agent, reviewer], jobs: [], attempts: 2, cost: 0 } }), { times: 1 });
    await page.getByRole('button', { name: 'Refresh', exact: true }).click();
    await page.getByText('Reviewer → Writer').first().waitFor();
    check(await page.getByText('1 challenged').isVisible(), 'reopening a verdict does not double-count it');
    check(await page.getByText('No USD cost recorded', { exact: false }).first().isVisible(), 'missing cost does not claim a free run');
    await shot(page, 'usage-conversation');
    const laneRows = page.locator('.lane-event');
    check((await page.locator('.lane-name').allTextContents()).join() === 'Writer,Reviewer,coordinator', 'one lane per participant');
    const direction = async i => laneRows.nth(i).evaluate(row => {
      const tip = row.querySelector('.lane-tip');
      const dot = row.querySelector('.lane-point');
      if (!tip) return 0;
      return Math.sign(tip.getBoundingClientRect().x - dot.getBoundingClientRect().x);
    });
    check(await direction(0) === 1 && await direction(1) === -1, 'consultation and answer have opposite arrows');
    check(await direction(2) === 0 && await direction(3) === -1, 'standalone task stays on its lane and review points to the author');
    await laneRows.nth(1).locator('.lane-summary').click();
    await laneRows.nth(1).locator('.activity-item').waitFor();
    check((await laneRows.nth(1).locator('.activity-item').innerText()).includes(ask.question), 'expand a message for the original exchange');
    await laneRows.nth(1).locator('.lane-summary').click();
    await laneRows.nth(3).locator('.lane-summary').click();
    await page.locator('[data-chain="selected"] .activity-item').waitFor();
    const chain = role => page.locator(`.lane-event[data-chain="${role}"]`).evaluateAll(nodes => nodes.map(n => n.dataset.seq).join());
    check(await chain('before') === '3' && await chain('after') === '5,6,7' && await chain('other') === '1,2',
      'challenge traces the submission, reopening, revision and approval without unrelated messages');
    await shot(page, 'usage-trace');
    await page.keyboard.press('Escape');
    check(!await page.locator('[data-chain]').count(), 'Escape clears the trace');
    const tags = page.locator('.lane-phases .phase-tag');
    const colors = await tags.evaluateAll(nodes => nodes.map(n => getComputedStyle(n).color));
    check(colors[0] !== colors[1] && colors[0] === colors[3] && colors[1] === colors[2], 'phase colors follow the reply back to the asker');
    await page.getByRole('button', { name: 'design', exact: true }).click();
    check(await laneRows.count() === 2, 'filtering by phase preserves both sides of an exchange');
    await page.getByRole('button', { name: 'All phases' }).click();
    await page.getByLabel('Agent', { exact: true }).selectOption('asg_editor');
    check(await page.getByText('Writer → Reviewer', { exact: true }).isVisible(), 'reviewer filter keeps the question they answered');
    await page.getByLabel('Agent', { exact: true }).selectOption('');
    await page.getByLabel('Activity type').selectOption('Challenged');
    check(await direction(0) === -1, 'filtering to a single verdict preserves the lane order');
    await laneRows.first().locator('.lane-summary').click();
    check(await chain('after') === '5,6,7' && await chain('before') === '3', 'trace includes messages beyond the active filter');
    await page.getByRole('button', { name: 'Clear trace' }).click();
    check(await laneRows.count() === 1, 'clearing the trace restores the active filter');
    await page.getByRole('button', { name: 'List', exact: true }).click();
    await page.getByLabel('Activity type').selectOption('Reviews');
    check(await page.locator('.activity-item').count() === 3, 'reviews include reopened verdicts');
    await page.getByRole('button', { name: 'task · export v1' }).first().click();
    check(await page.locator('.activity-item').count() === 5, 'trace includes both task revisions and their reviews');
    await page.getByLabel('Search activity').fill('All statuses');
    await page.getByText('Event details').click();
    check((await page.locator('.activity-item pre').innerText()).includes('app_second'), 'search and inspect the approval record');
    await page.getByRole('button', { name: 'Clear filters' }).click();
    await page.getByRole('button', { name: 'Agent lanes' }).click();
    await page.setViewportSize({ width: 390, height: 844 });
    await page.locator('.timeline-window').scrollIntoViewIfNeeded();
    await shot(page, 'usage-mobile');
    check(await page.evaluate(() => document.querySelector('.detail-pane').scrollWidth <= innerWidth), 'mobile activity fits the viewport');
    await page.setViewportSize({ width: 1440, height: 900 });
    const extra = Array.from({ length: 5 }, (_, i) => ({ ...reviewer, id: 'asg_other' + i }));
    const jobs = extra.map((a, i) => {
      const id = 'con_wait' + i;
      revision('consultation', id, 1, 'open', ask.asker, { ...ask, question: 'Pending review ' + i });
      return { id: 'job_' + i, kind: 'consult', subject_id: id, assignment_id: a.id };
    });
    await page.route('**/ui/api/usage?objective=*', r => r.fulfill({
      json: { events, agents: [agent, reviewer, ...extra], jobs, attempts: 2, cost: 0 },
    }), { times: 1 });
    await page.getByRole('button', { name: 'Refresh', exact: true }).click();
    await page.getByText('Pending review 4').waitFor();
    const names = await page.locator('.lane-name').allTextContents();
    check(names.length === 8 && new Set(names).size === 8, 'same-name reviewers have distinct lanes');
    const lastTip = laneRows.last().locator('.lane-tip');
    await lastTip.scrollIntoViewIfNeeded();
    const x = await lastTip.evaluate(tip => tip.getBoundingClientRect().right);
    const center = await page.locator('.lane-name').last().evaluate(el => el.getBoundingClientRect().x + el.offsetWidth / 2);
    check(Math.abs(center - x) < 1, 'pending consultation points at its assigned reviewer on a wide timeline');
    const child = { asker: 'checker:asg_other0', asker_phase: 'review', parent: 'con_wait0',
      target: 'design', question: 'What is the source of the status field?' };
    revision('consultation', 'con_child', 1, 'open', child.asker, child);
    revision('consultation', 'con_child', 2, 'answered', 'author:asg_editor',
      { ...child, answer: 'The order record.', answered_by: 'author:asg_editor' });
    revision('consultation', 'con_wait0', 2, 'answered', child.asker,
      { ...ask, answer: 'Use order.status.', answered_by: child.asker });
    revision('manager_note', 'note_export', 1, 'recorded', 'coordinator',
      { kind: 'guidance', text: 'Include status in the export.', based_on: ['con_wait0'] });
    await page.route('**/ui/api/usage?objective=*', r => r.fulfill({
      json: { events, agents: [agent, reviewer, ...extra], jobs, attempts: 2, cost: 1.25 },
    }), { times: 1 });
    await page.getByRole('button', { name: 'Refresh', exact: true }).click();
    await page.getByText('The order record.', { exact: true }).click();
    check(await chain('before') === '8,13' && await chain('after') === '15,16',
      'nested reply traces the parent request, return path and manager citation across lanes');
    check(await page.getByText(/Provider cost \$1\.25/).first().isVisible(), 'nonzero provider cost is shown');
    await page.goto(`${base}#/selector`);
    await page.getByRole('radiogroup', { name: 'Mode' }).getByText('Agent decides').click();
    const instructions = page.getByLabel('Instructions', { exact: true });
    check((await instructions.inputValue()).includes('Trivial'), 'starter instructions in a new selector');
    for (const [level, plan] of Object.entries({ trivial: 'quick', small: 'standard', medium: 'full', large: 'full' })) {
      check(await page.getByLabel(`Plan for ${level}`).inputValue() === plan, `starter rule for ${level}`);
    }
    await instructions.scrollIntoViewIfNeeded();
    await shot(page, 'selector-starter');
    await instructions.fill('My custom guidance');
    await page.getByLabel('Plan for small').selectOption('');
    await page.getByText('Fill missing defaults').click();
    check(await instructions.inputValue() === 'My custom guidance', 'fill preserves edited guidance');
    check(await page.getByLabel('Plan for small').inputValue() === 'standard', 'fill restores missing rule');
    await page.locator('.problems-ok', { hasText: 'Valid' }).waitFor();
    await page.getByRole('link', { name: 'Plans', exact: true }).click();
    await page.getByRole('button', { name: 'Discard changes' }).click();
    await page.getByRole('heading', { name: 'Plans', level: 1 }).waitFor();
    await page.locator('.plan-card').first().waitFor();
    check(!fs.existsSync(path.join(cfg, 'selector.yaml')), 'preview leaves configuration untouched');
    accord('plan', 'init');
    check(git('log', '-1', '--format=%s').includes('built-in plans'), 'accord plan init committed the built-ins');
    // Let the Plans status request finish before replacing the document.
    await page.waitForLoadState('networkidle');
    await page.reload();
    const cards = page.locator('.plan-card');
    await cards.first().waitFor();
    check((await cards.count()) === 4, 'four plans (the built-ins) listed');
    check(await page.locator('.plan-card', { hasText: 'standard' }).getByText('Override').isVisible(), 'standard is an override after init');
    await shot(page, 'real-plans-list');

    console.log('edit and save a plan');
    await page.goto(`${base}#/plans/standard`);
    const yaml = page.getByRole('textbox', { name: 'YAML', exact: true });
    await yaml.waitFor();
    await page.waitForFunction(() => document.querySelector('.code-text')?.value.includes('name: standard'));
    const before = await yaml.inputValue();
    check(before.startsWith('# Built-in plan "standard"'), 'the file is shown with its comments');
    const edited = before.replace('max_rounds: 3', 'max_rounds: 4');
    check(edited !== before, 'found a max_rounds to change');
    await yaml.fill(edited);
    await page.waitForFunction(() => !document.querySelector('.page-actions .btn-primary').disabled);
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await page.getByLabel('Message (optional)').fill('Four design rounds');
    await page.locator('dialog').getByRole('button', { name: 'Save' }).click();
    await page.locator('.toast.show', { hasText: 'Saved · commit' }).waitFor();
    check(true, 'saved through the daemon');
    await shot(page, 'real-plan-saved');
    const head = git('log', '-1', '--format=%H%n%s%n%b');
    check(head.includes('Four design rounds'), 'git log has the message');
    check(/web editor/i.test(head), 'commit records the web editor as the actor');
    check(fs.readFileSync(path.join(cfg, 'plans', 'standard.yaml'), 'utf8') === edited, 'the file on disk is the saved YAML, comments kept');

    console.log('history');
    await noToast(page);
    await page.getByRole('link', { name: 'History' }).click();
    await page.locator('.commit').first().waitFor();
    check((await page.locator('.commit .commit-msg').first().textContent()).includes('Update plan standard'), 'the save is first in History');
    await page.locator('.diff-lines').first().waitFor();
    check((await page.locator('.detail-pane, main').first().textContent()).includes('Four design rounds'), 'the commit message is shown');
    const rows = await page.locator('.diff-lines .dl-ctx .dt').allTextContents();
    check(!rows.some((t) => /^\s*(ndex|index) [0-9a-f]+\.\./.test(t)), 'git headers are not shown as diff lines');
    check(await page.locator('.dl-add', { hasText: 'max_rounds: 4' }).isVisible(), 'diff shows the added line');
    await shot(page, 'real-history');

    console.log('roll back');
    await page.getByLabel('File', { exact: true }).selectOption('plans/standard.yaml');
    await page.waitForFunction(() => location.hash.includes('file=plans%2Fstandard.yaml'));
    await page.locator('.commit', { hasText: 'built-in plans' }).click();
    await page.getByRole('button', { name: 'Roll back to this version' }).click();
    const dlg = page.locator('dialog');
    await dlg.getByRole('heading', { name: 'Roll back this file?' }).waitFor();
    await dlg.getByRole('button', { name: 'Roll back' }).click();
    await page.locator('.toast.show', { hasText: 'Rolled back' }).waitFor();
    await page.locator('.commit .commit-msg', { hasText: 'Roll back plans/standard.yaml' }).first().waitFor();
    check(true, 'rollback shown as a new commit');
    check(git('log', '-1', '--format=%s').includes('Roll back plans/standard.yaml'), 'git log has the rollback commit');
    check(fs.readFileSync(path.join(cfg, 'plans', 'standard.yaml'), 'utf8') === before, 'the file is back to the init version');
    await noToast(page);
    await shot(page, 'real-rollback');

    console.log('custom kinds');
    await page.goto(`${base}#/plans/new`);
    await yaml.waitFor();
    await page.waitForFunction(() => document.querySelector('.code-text')?.value.includes('name: new-plan'));
    await page.locator('.form-section').first().getByLabel('Name', { exact: true }).fill('secure');
    await page.getByRole('button', { name: 'Add kind' }).click();
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('\nkinds:\n  kind-1:\n'));
    check(true, 'adding a kind writes `kinds:` to the YAML');
    const instrError = page.locator('[data-path="kinds.kind-1.instructions"] .field-error');
    await instrError.waitFor();
    check(true, 'the daemon\'s problem for the missing instructions is shown at the field');
    let kcard = page.locator('.kind-card').first();
    const kname = kcard.getByLabel('Name', { exact: true });
    await kname.fill('threat-model');
    await kname.press('Tab');
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('  threat-model:'));
    kcard = page.locator('.kind-card', { hasText: 'threat-model' });
    await kcard.getByLabel('Instructions', { exact: true }).fill('List assets, entry points and trust boundaries.');
    await kcard.getByLabel('Check instructions', { exact: true }).fill('Reject if a trust boundary has no threat.');
    await page.waitForFunction(() => document.querySelector('.problems-ok')?.textContent.includes('Valid'));
    check((await page.locator('.form-pane .field-error').count()) === 0, 'the daemon accepts the completed kind');
    await page.getByLabel('Kind of the new phase').selectOption('threat-model');
    await page.getByRole('button', { name: 'Add phase' }).click();
    const tm = page.locator('[data-path="phases[1]"]');
    await tm.locator('.phase-id', { hasText: 'threat-model' }).waitFor();
    check(await tm.getByText('A document.').isVisible(), 'the custom phase says it produces a document');
    await tm.getByRole('button', { name: 'Move threat-model up' }).click();
    const implPhase = page.locator('[data-path="phases[1]"]');
    await implPhase.locator('.phase-head').click();
    await page.locator('[data-path="phases[1]"] .pgroup-summary', { hasText: 'Data' }).click();
    await implPhase.getByRole('radiogroup', { name: 'Author inputs' }).getByText('Custom').click();
    const implChip = page.locator('[data-path="phases[1]"]').getByRole('group', { name: 'Earlier phases' }).getByRole('button', { name: 'threat-model', exact: true });
    await implChip.waitFor();
    await implChip.click();
    await implPhase.getByRole('group', { name: 'Built-in items' }).getByText('Include defaults').click();
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('inputs: [threat-model]'));
    await page.waitForFunction(() => !document.querySelector('.page-actions .btn-primary').disabled);
    check(true, 'the daemon validates the input of the earlier document');
    await page.getByRole('tab', { name: 'Preview' }).click();
    await page.locator('.pv-table').waitFor();
    const pv = await page.locator('.pv-table tbody').textContent();
    check(pv.includes('threat-model') && pv.includes('produces a document'), 'the daemon\'s preview shows the custom phase');
    await shot(page, 'real-custom-preview');
    await page.getByRole('tab', { name: 'YAML' }).click();
    const kyaml = await yaml.inputValue();
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await page.getByLabel('Message (optional)').fill('Secure plan with a threat model');
    await page.locator('dialog').getByRole('button', { name: 'Save' }).click();
    await page.waitForFunction(() => location.hash === '#/plans/secure');
    check(fs.readFileSync(path.join(cfg, 'plans', 'secure.yaml'), 'utf8') === kyaml, 'the saved file has the kinds');
    check(git('log', '-1', '--format=%B').includes('Secure plan with a threat model'), 'git log has the save');
    const listed = JSON.parse(accord('plan', 'list'));
    const secure = (Array.isArray(listed) ? listed : listed.plans || []).find((p) => p.name === 'secure');
    check(secure && secure.valid !== false, 'accord plan list sees the custom-kind plan as valid');
    await noToast(page);
    await page.getByRole('link', { name: 'History' }).click();
    await page.locator('.commit').first().waitFor();
    check((await page.locator('.commit .commit-msg').first().textContent()).includes('secure'), 'the save is first in History');
    await page.locator('.diff-lines').first().waitFor();
    check(await page.locator('.dl-add', { hasText: 'produces: document' }).isVisible(), 'the diff shows the kind');
    await noToast(page);

    console.log('per-project editing');
    const repoDir = fs.mkdtempSync(path.join(os.tmpdir(), 'accord-ui-repo-'));
    accord('project', 'set', 'site', '--repo', repoDir, '--plan', 'quick');
    accord('project', 'set', 'api', '--repo', `${repoDir}-api`, '--plan', 'standard');
    await page.goto(`${base}#/projects`);
    await page.locator('.plan-card', { hasText: 'site' }).click();
    await page.getByLabel('Notes').waitFor();
    check(await page.getByLabel('Name').evaluate((e) => e.readOnly), 'an existing project\'s name is read-only');
    if (process.platform === 'darwin') {
      const pick = page.getByRole('button', { name: 'Choose folder' });
      const repo = page.getByLabel('Repository', { exact: true });
      await page.route('**/ui/api/choose-folder', r => r.fulfill({ json: { path: null } }), { times: 1 });
      await pick.click();
      await pick.waitFor();
      check(await repo.inputValue() === repoDir, 'cancelling leaves the path intact');
      await page.route('**/ui/api/choose-folder', r => r.fulfill({ json: { path: repoDir + ' with space' } }), { times: 1 });
      await pick.click();
      await page.waitForFunction(() => document.querySelector('.repository-input input').value.endsWith(' with space'));
      check(true, 'native picker response updates the editable path');
    }
    await page.getByLabel('Notes').fill('Static site. Content changes only.');
    await page.waitForFunction(() => !document.querySelector('.page-actions .btn-primary').disabled);
    await shot(page, 'real-project-edit');
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await page.locator('dialog').getByRole('button', { name: 'Save' }).click();
    await page.locator('.toast.show', { hasText: 'Saved · commit' }).waitFor();
    const projects = git('show', 'HEAD:projects.yaml');
    check(projects.includes('Static site. Content changes only.'), 'projects.yaml has the new notes');
    check(projects.includes('name: api'), 'the other project is kept');
    check(/web editor/i.test(git('log', '-1', '--format=%s%n%b')), 'project commit by the web editor');
    const shown = JSON.parse(accord('project', 'show', 'site'));
    check(shown.project.notes === 'Static site. Content changes only.', 'accord project show sees the edit');

    console.log('installed skills');
    await noToast(page);
    for (const sub of ['.claude/skills/synced/team/docs', '.codex/skills/.system/docs', '.hermes/skills/office/docs']) {
      const folder = path.join(home, sub);
      fs.mkdirSync(folder, { recursive: true });
      fs.writeFileSync(path.join(folder, 'SKILL.md'), 'Instructions from ' + sub);
    }
    await page.goto(`${base}#/skills`);
    await page.getByLabel('Search skills').fill('hermes');
    check(await page.locator('.side-list a:visible').count() === 1, 'filter installed skills by app');
    await page.locator('.side-list a', { hasText: 'hermes-docs' }).click();
    const preview = page.getByLabel('SKILL.md', { exact: true });
    check((await preview.inputValue()).includes('.hermes') && !(await preview.isEditable()), 'installed skill opens read-only');
    await page.goto(`${base}#/plans/full`);
    await page.locator('.phase-list').screenshot({ path: path.join(shots, 'phase-overview.png') });
    const research = page.locator('.phase-card').first();
    await research.locator('.phase-head').click();
    await research.locator('.pgroup-summary', { hasText: 'Tools and skills' }).click();
    await research.getByText('Edit agent skills').click();
    const mode = page.locator('[data-path="agents.researcher.skill_mode"] select');
    const picker = page.locator('[data-path="agents.researcher.skills"] select');
    check(await mode.inputValue() === 'auto', 'manager selects by default');
    await mode.selectOption('only');
    await page.getByRole('button', { name: 'Edit with the form', exact: true }).click();
    await picker.waitFor();
    for (const app of ['claude', 'codex', 'hermes']) {
      check(await picker.locator(`option[value="${app}-docs"]`).count() === 1, app + ' skill available on the agent');
    }
    await picker.selectOption('claude-docs');
    const confirm = page.getByRole('button', { name: 'Edit with the form', exact: true });
    if (await confirm.isVisible()) await confirm.click();
    await page.waitForFunction(() => document.querySelector('.code-text')?.value.includes('claude-docs'));
    await page.locator('.problems-ok', { hasText: 'Valid' }).waitFor();
    await mode.selectOption('always');
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('skill_mode: always'));
    await mode.selectOption('auto');
    await picker.waitFor({ state: 'hidden' });
    check(!(await page.locator('.code-text').inputValue()).includes('claude-docs'), 'automatic mode leaves selection to the manager');
    await mode.selectOption('only');
    await picker.waitFor();
    check((await page.locator('.code-text').inputValue()).includes('claude-docs'), 'returning to a locked list restores the selection');
    check(!fs.existsSync(path.join(cfg, 'skills', 'claude-docs')), 'validating a selection does not copy the skill');
    await page.getByLabel('Sections').getByRole('link', { name: 'Plans', exact: true }).click();
    // A status request consumes outside edits. Finish the Plans refresh
    // before creating the change that the Selector should report.
    const plansStatus = page.waitForResponse('**/ui/api/status');
    await page.getByRole('button', { name: 'Discard changes' }).click();
    await page.locator('.plan-card').first().waitFor();

    await (await plansStatus).finished();
    console.log('edits made outside Accord');
    await noToast(page);
    const broken = before.replace('name: standard', 'name: broken').replace('max_rounds: 3', 'max_rounds: 0');
    fs.writeFileSync(path.join(cfg, 'plans', 'broken.yaml'), broken);
    await page.goto(`${base}#/selector`);
    await page.getByRole('heading', { name: 'Selector', level: 1 }).waitFor();
    await page.locator('[data-banner="outside"]').waitFor();
    check((await page.locator('[data-banner="outside"]').textContent()).includes('plans/broken.yaml'), 'outside-edit banner names the file');
    await page.locator('[data-banner="problems"]').waitFor();
    check((await page.locator('[data-banner="problems"]').textContent()).includes('plans/broken.yaml'), 'problems-elsewhere banner names the file');
    check(git('log', '-1', '--format=%s').length > 0 && git('status', '--porcelain').trim() === '', 'the hand edit was committed');
    await shot(page, 'real-outside-edit');

    console.log('typed data and chains from the daemon');
    await page.goto(`${base}#/plans/full`);
    await page.locator('.code-text').waitFor();
    const fullImpl = page.locator('.phase-card', { has: page.locator('.phase-id', { hasText: /^implement$/ }) });
    await fullImpl.locator('.phase-head').scrollIntoViewIfNeeded();
    await shot(page, 'phase-list');
    await fullImpl.locator('.phase-head').click();
    await fullImpl.locator('.pgroup-summary', { hasText: 'Communication' }).click();
    await fullImpl.locator('.chain-step', { hasText: 'design' }).first().waitFor();
    check(true, 'the built-in full plan shows its consult-design chain in the form');
    check((await fullImpl.getByLabel('Contact 1').inputValue()) === 'design', 'and its talk_to entry');
    await fullImpl.locator('.pgroup-summary', { hasText: 'Data' }).click();
    await fullImpl.locator('.builtin-list').waitFor();
    check((await fullImpl.locator('.builtin-list').textContent()).includes('worktree'), 'the daemon sends the built-in fields of each kind');
    await page.getByRole('tab', { name: 'Preview' }).click();
    await page.locator('.pv-details').waitFor();
    const pvImpl = page.locator('.pv-detail', { has: page.locator('.pv-detail-id', { hasText: /^implement$/ }) });
    await pvImpl.locator('summary').click();
    check((await pvImpl.locator('.pv-chain').first().textContent()).startsWith('consult design'), 'the daemon\'s preview resolves the no-accord chain');
    check((await page.locator('.pv-manager').textContent()).includes('Built-in manager'), 'the daemon\'s preview shows the manager');
    await shot(page, 'real-full-preview-details');
    await page.getByRole('tab', { name: 'Flow' }).click();
    await page.locator('.flow-svg').waitFor();
    check((await page.locator('.flow-node').count()) >= 5, 'the flow view draws the daemon\'s plan');
    await page.getByRole('tab', { name: 'YAML' }).click();

    console.log('dark');
    const dark = await newPage(browser, 'dark', problems);
    await dark.goto(uiLine);
    await dark.locator('.plan-card').first().waitFor();
    await shot(dark, 'real-plans-list-dark');

    check(problems.length === 0, `no console errors or external requests${problems.length ? `: ${problems.join(' | ')}` : ''}`);
  } catch (e) {
    failures += 1;
    console.log(`  FAIL ${e.stack || e}`);
  } finally {
    if (browser) await browser.close();
    if (daemon) daemon.child.kill();
  }
  console.log(`\n${passes} passed, ${failures} failed; screenshots in ${shots}; home ${home}`);
  process.exit(failures ? 1 : 0);
})();
