// Browser test of the web editor against `accord-ui-dev` (MemoryBackend).
//
//   cargo build -p accord-ui
//   node crates/accord-ui/tests/browser/ui.test.js [path/to/accord-ui-dev] [screenshot-dir]
//
// Defaults: $CARGO_TARGET_DIR/debug/accord-ui-dev (or target/debug), and
// screenshots in $UI_SHOTS or ./ui-shots. Uses the pre-installed Playwright.
'use strict';

const { spawn } = require('child_process');
const path = require('path');
const fs = require('fs');
const { chromium } = require('playwright');

const bin = process.argv[2] || path.join(require('./binaries').binDir, 'accord-ui-dev');
const shots = process.argv[3] || process.env.UI_SHOTS || path.join(process.cwd(), 'ui-shots');
fs.mkdirSync(shots, { recursive: true });

let failures = 0;
let passes = 0;
function check(cond, what) {
  if (cond) { passes += 1; console.log(`  ok   ${what}`); } else { failures += 1; console.log(`  FAIL ${what}`); }
}

function startServer() {
  return new Promise((resolve, reject) => {
    const child = spawn(bin, ['--port', '0', '--token', 'browser-test-token'], { stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '';
    const timer = setTimeout(() => reject(new Error(`no URL from ${bin}: ${out}`)), 15000);
    child.stdout.on('data', (d) => {
      out += d;
      const m = /(http:\/\/\S+\/ui\/)#token=(\S+)/.exec(out);
      if (m) { clearTimeout(timer); resolve({ child, base: m[1], token: m[2] }); }
    });
    child.stderr.on('data', () => {});
    child.on('exit', (code) => reject(new Error(`accord-ui-dev exited ${code}: ${out}`)));
  });
}

function watch(page, problems) {
  page.on('console', (m) => { if (m.type() === 'error' || m.type() === 'warning') problems.push(`console ${m.type()}: ${m.text()}`); });
  page.on('pageerror', (e) => problems.push(`page error: ${e.message}`));
  page.on('requestfailed', (r) => problems.push(`request failed: ${r.url()}`));
  page.on('request', (r) => { if (!r.url().startsWith('http://127.0.0.1')) problems.push(`external request: ${r.url()}`); });
}

async function cspViolations(page) {
  return page.evaluate(() => window.__csp || []);
}

async function newPage(browser, scheme, problems, width = 1440, height = 900) {
  const ctx = await browser.newContext({ viewport: { width, height }, deviceScaleFactor: 2, colorScheme: scheme });
  await ctx.addInitScript(() => {
    window.__csp = [];
    document.addEventListener('securitypolicyviolation', (e) => window.__csp.push(`${e.violatedDirective} ${e.blockedURI}`));
  });
  const page = await ctx.newPage();
  watch(page, problems);
  return page;
}

async function noToastDev(page) {
  await page.waitForFunction(() => !document.querySelector('.toast.show'), null, { timeout: 10000 }).catch(() => {});
}

async function shot(page, name) {
  await page.waitForTimeout(250);
  await page.screenshot({ path: path.join(shots, `${name}.png`) });
}

(async () => {
  const { child, base, token } = await startServer();
  const browser = await chromium.launch({ executablePath: process.env.E2E_CHROMIUM_PATH });
  const problems = [];
  try {
    const page = await newPage(browser, 'light', problems);

    console.log('sign-in');
    await page.goto(base);
    await page.getByRole('heading', { name: 'Sign in to the configuration editor' }).waitFor();
    check(true, 'sign-in form without a token');
    await page.getByLabel('User token').fill('wrong-token');
    await page.getByRole('button', { name: 'Sign in' }).click();
    await page.getByText('That token was not accepted').waitFor();
    check(true, 'a wrong token is refused');
    // The browser logs the expected 401 of the wrong token; start counting after it.
    problems.length = 0;
    let available = '0.1.0-beta.10';
    const releaseUrl = 'https://github.com/it-is-i-lobster-tail/accord-cli/releases/tag/v0.1.0-beta.10';
    await page.route('**/ui/api/update', route => route.fulfill({
      json: { available, release_url: available ? releaseUrl : null },
    }));
    await page.context().route(releaseUrl, route => route.fulfill({ body: 'Release notes' }));
    await page.goto(`${base}#token=${token}`);
    await page.getByRole('heading', { name: 'Plans', level: 1 }).waitFor();
    const notice = page.getByRole('link', { name: 'New version 0.1.0-beta.10 available' });
    const [releaseTab] = await Promise.all([page.waitForEvent('popup'), notice.click()]);
    await releaseTab.waitForURL(releaseUrl);
    check(await releaseTab.evaluate(() => !window.opener && !document.referrer), 'release notes open in an isolated tab');
    await releaseTab.close();
    check(await page.locator('#signout').isVisible(), 'update notice leaves sign out visible');
    available = null;
    check(!page.url().includes(token), 'token removed from the address bar');
    check((await page.evaluate(() => location.hash)) === '#/plans', 'lands on #/plans');
    check((await page.evaluate(() => sessionStorage.getItem('accord-ui-token'))) === token, 'token kept in sessionStorage');

    await page.route('**/ui/api/tools', route => route.fulfill({ json: { claude: true, codex: true, hermes: true } }), { times: 1 });
    await page.route('**/ui/api/tools/status', route => route.fulfill({ json: {
      claude: false, codex: true,
      hermes: { login: true, providers: { anthropic: ['claude-sonnet-4-6'], 'openai-api': ['gpt-5.4', 'gpt-5.4-mini'] } },
    } }));
    await page.getByRole('link', { name: 'Local tools' }).click();
    await page.locator('.tool-row').first().waitFor();
    check(await page.locator('.tool-row').count() === 3, 'local command inventory');
    check(await page.locator('.tool-row', { hasText: 'Hermes' }).getByText('MCP client only').isVisible(), 'Hermes role');
    const filter = page.getByLabel('Filter Hermes models');
    await filter.waitFor();
    check(await page.getByText('Signed in', { exact: true }).count() === 2, 'Codex and Hermes signed in');
    check(await page.locator('.tool-row', { hasText: 'Claude Code' }).getByText('Signed out').isVisible(), 'Claude login separate from Hermes');
    await shot(page, 'tools');
    await page.reload();
    await filter.waitFor();
    check(await page.locator('#update').isHidden(), 'no notice when up to date');
    check(await page.getByText('Signed in', { exact: true }).count() === 2, 'fresh tool results survive reload');
    await filter.fill('mini');
    check(await page.locator('.tool-provider li').count() === 1, 'model search filters providers and models');
    await filter.fill('no-match');
    check(await page.getByText('No matching models.').isVisible(), 'empty search');
    await filter.fill('');
    await page.setViewportSize({ width: 390, height: 844 });
    await shot(page, 'tools-models-mobile');
    check(await page.locator('#main').evaluate(el => el.scrollWidth <= el.clientWidth), 'catalog fits mobile');
    let release;
    const pending = new Promise(resolve => { release = resolve; });
    await page.route('**/ui/api/tools', async route => {
      await pending;
      await route.fulfill({ json: { claude: true, codex: true, hermes: true } });
    }, { times: 1 });
    await page.evaluate(() => {
      const cache = JSON.parse(sessionStorage.getItem('accord-tools-v1'));
      cache.checkedAt -= 60000;
      sessionStorage.setItem('accord-tools-v1', JSON.stringify(cache));
    });
    await page.reload();
    await page.getByText('Refreshing…').waitFor();
    check(await filter.isVisible(), 'expired catalog stays visible during refresh');
    release();
    await page.getByText('Refreshing…').waitFor({ state: 'hidden' });
    await page.unroute('**/ui/api/tools/status');
    await page.route('**/ui/api/tools/status', route => route.fulfill({ json: { codex: null } }));
    await page.route('**/ui/api/tools', route => route.fulfill({ json: { claude: false, codex: true, hermes: false } }), { times: 1 });
    await page.getByRole('button', { name: 'Check again' }).click();
    await page.getByText('1 of 3 commands found').waitFor();
    await page.getByText('Sign-in unknown').waitFor();
    check(await page.locator('.tool-provider').count() === 0, 'rescan clears stale providers');
    check(await page.getByText('Not found', { exact: true }).count() === 2, 'rescan updates missing commands');
    await page.setViewportSize({ width: 390, height: 844 });
    await shot(page, 'tools-mobile');
    check(await page.locator('#main').evaluate(el => el.scrollWidth <= el.clientWidth), 'local tools fit mobile width');
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.getByRole('link', { name: 'Plans', exact: true }).click();
    console.log('plans list');
    const cards = page.locator('.plan-card');
    await cards.first().waitFor();
    check((await cards.count()) === 5, 'five plans listed');
    check(await page.locator('.plan-card', { hasText: 'quick' }).getByText('Override').isVisible(), 'override badge on quick');
    check(await page.locator('.plan-card', { hasText: 'docs' }).getByText('Custom').isVisible(), 'custom badge on docs');
    await shot(page, 'plans-list-light');

    console.log('comment warning (built-in with comments)');
    await page.locator('.plan-card', { hasText: 'full' }).click();
    const yaml = page.getByRole('textbox', { name: 'YAML', exact: true });
    await yaml.waitFor();
    const fullYaml = await yaml.inputValue();
    if (/^\s*#/m.test(fullYaml)) {
      const desc = page.locator('.form-section').first().getByLabel('Description', { exact: true });
      await desc.fill('Changed');
      await page.getByRole('heading', { name: 'Edit with the form?' }).waitFor();
      check(true, 'warned that form edits drop YAML comments');
      await page.getByRole('button', { name: 'Keep comments' }).click();
      check((await yaml.inputValue()) === fullYaml, 'YAML unchanged after keeping comments');
      check((await desc.inputValue()) !== 'Changed', 'form restored after keeping comments');
    } else {
      check(true, 'full has no comments (warning not applicable)');
    }

    console.log('plan editor: form -> YAML');
    await page.goto(`${base}#/plans/docs`);
    await yaml.waitFor();
    await page.waitForFunction(() => document.querySelector('.code-text')?.value.includes('name: docs'));
    const desc = page.locator('.form-section').first().getByLabel('Description', { exact: true });
    await desc.fill('Docs: README, guides and comments: reviewed #1');
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('description: "Docs: README, guides and comments: reviewed #1"'));
    check(true, 'form edit regenerates YAML (with quoting)');
    const regenerated = await yaml.inputValue();
    check(regenerated.indexOf('  writer:') < regenerated.indexOf('  fact-checker:'), 'agents keep their YAML order');
    const save = page.getByRole('button', { name: 'Save', exact: true });
    await page.waitForFunction(() => !document.querySelector('.page-actions .btn-primary').disabled);
    check(await save.isEnabled(), 'save enabled after a valid edit');
    await shot(page, 'plan-editor-light');

    console.log('preview');
    await page.getByRole('tab', { name: 'Preview' }).click();
    await page.locator('.pv-table').waitFor();
    const headers = await page.locator('.pv-table thead th').allTextContents();
    check(headers.join(',') === 'Phase,trivial,small,medium,large', 'preview has a column per difficulty');
    check((await page.locator('.pv-table tbody').textContent()).includes('codex-high'), 'preview shows the checker profile');
    await shot(page, 'plan-preview-light');
    await page.getByRole('tab', { name: 'YAML' }).click();

    console.log('unsaved-changes guard');
    await page.getByRole('link', { name: 'Selector' }).click();
    await page.getByRole('heading', { name: 'Discard unsaved changes?' }).waitFor();
    await page.getByRole('button', { name: 'Keep editing' }).click();
    check((await page.evaluate(() => location.hash)) === '#/plans/docs', 'stays on the editor after Keep editing');

    console.log('break the YAML');
    const good = await yaml.inputValue();
    const paused = await yaml.evaluate((el, draft) => {
      el.value = draft;
      el.dispatchEvent(new Event('input', { bubbles: true }));
      return document.querySelector('fieldset.form-root').disabled
        && document.querySelector('[data-path="phases[0].check.max_rounds"] input').matches(':disabled');
    }, good.replace('max_rounds: 2', 'max_rounds: 0'));
    check(paused, 'form writes stop synchronously during the YAML debounce');
    check((await yaml.inputValue()).includes('max_rounds: 0'), 'pending YAML draft stays intact');
    const inline = page.locator('[data-path="phases[0].check.max_rounds"] .field-error');
    await inline.waitFor();
    check((await inline.textContent()).includes('at least 1'), 'semantic problem shown at its field');
    check(await save.isDisabled(), 'save disabled while invalid');
    const listed = page.locator('.problems-list .problem-where');
    check((await listed.first().textContent()).startsWith('Line '), 'problem listed with its line');
    check((await page.locator('.ln-err').count()) >= 1, 'gutter marks the problem line');
    await shot(page, 'plan-problem-light');

    await yaml.fill(good.replace('acceptance: user', 'acceptance: [user'));
    await page.getByText('The form is paused.').waitFor();
    check(true, 'syntax error pauses the form');
    check(await save.isDisabled(), 'save disabled on syntax error');

    console.log('fix and save');
    await yaml.fill(good.replace('max_rounds: 2', 'max_rounds: 3'));
    await page.waitForFunction(() => !document.querySelector('.page-actions .btn-primary').disabled);
    check((await page.locator('.form-pane .field-error').count()) === 0, 'inline problems cleared');
    check(await page.getByText('Valid', { exact: true }).isVisible(), 'problem list says valid');
    check((await page.locator('[data-path="phases[0].check.max_rounds"] input').inputValue()) === '3', 'form refilled from YAML');
    await save.click();
    await page.getByLabel('Message (optional)').fill('Three review rounds for docs');
    await page.locator('dialog').getByRole('button', { name: 'Save' }).click();
    await page.locator('.toast.show', { hasText: 'Saved · commit' }).waitFor();
    check(await page.locator('.save-status', { hasText: 'Saved ·' }).isVisible(), 'commit id shown after save');

    console.log('history');
    await page.getByRole('link', { name: 'History' }).click();
    await page.locator('.commit').first().waitFor();
    check((await page.locator('.commit .commit-msg').first().textContent()) === 'Three review rounds for docs', 'save appears first in history');
    await page.locator('.diff-lines').first().waitFor();
    check(await page.locator('.dl-add', { hasText: 'max_rounds: 3' }).isVisible(), 'diff shows the added line');
    check(await page.locator('.dl-del', { hasText: 'max_rounds: 2' }).isVisible(), 'diff shows the removed line');
    await page.locator('.toast.show').waitFor({ state: 'detached', timeout: 8000 }).catch(() => {});
    await page.waitForFunction(() => !document.querySelector('.toast.show'));
    await shot(page, 'history-diff-light');

    console.log('rollback');
    await page.getByLabel('File', { exact: true }).selectOption('plans/docs.yaml');
    await page.waitForFunction(() => location.hash.includes('file=plans%2Fdocs.yaml'));
    await page.locator('.commit', { hasText: 'Add a docs plan' }).click();
    await page.locator('.detail-head h2', { hasText: 'Add a docs plan' }).waitFor();
    await page.getByRole('button', { name: 'Roll back to this version' }).click();
    const dlg = page.locator('dialog');
    await dlg.getByRole('heading', { name: 'Roll back this file?' }).waitFor();
    check((await dlg.textContent()).includes('plans/docs.yaml'), 'confirm names the file');
    check((await dlg.textContent()).includes('Add a docs plan'), 'confirm names the commit');
    await dlg.getByRole('button', { name: 'Roll back' }).click();
    await page.locator('.toast.show', { hasText: 'Rolled back' }).waitFor();
    await page.locator('.commit .commit-msg', { hasText: 'Roll back plans/docs.yaml' }).first().waitFor();
    check(true, 'rollback recorded as a new commit');
    await page.goto(`${base}#/plans/docs`);
    await yaml.waitFor();
    await page.waitForFunction(() => document.querySelector('.code-text')?.value.includes('name: docs'));
    check((await yaml.inputValue()).includes('max_rounds: 2'), 'plan restored to the old content');

    await page.goto(`${base}#/projects/new`);
    await page.getByLabel('Name', { exact: true }).fill('pending-edit');
    await page.getByLabel('Repository', { exact: true }).fill('/src/pending-edit');
    for (const description of ['new', 'existing']) {
      const notes = page.getByLabel('Notes', { exact: true });
      await notes.fill(description);
      const endpoint = '**/api/projects/pending-edit';
      let release;
      const hold = new Promise(resolve => { release = resolve; });
      await page.route(endpoint, async route => { await hold; await route.continue(); });
      const request = page.waitForRequest(r => r.method() === 'PUT' && r.url().endsWith('/projects/pending-edit'));
      await page.getByRole('button', { name: 'Save', exact: true }).click();
      await page.locator('dialog').getByRole('button', { name: 'Save' }).click();
      await request;
      check(await notes.isDisabled(), `${description} project fields are locked while saving`);
      const oldField = await notes.elementHandle();
      release();
      await oldField.waitForElementState('hidden');
      await page.unroute(endpoint);
      await notes.waitFor();
      check(await notes.isEnabled() && await notes.inputValue() === description, `${description} project reloads the committed edit`);
    }

    console.log('other pages');
    for (const [hash, heading] of [['#/selector', 'Selector'], ['#/projects', 'Projects'], ['#/skills/house-style', 'Skills']]) {
      await page.goto(`${base}${hash}`);
      await page.getByRole('heading', { name: heading, level: 1 }).waitFor();
      check(true, `${heading} page renders`);
    }
    await shot(page, 'skills-light');
    const skill = page.locator('.skill-text');
    const staleTab = await page.context().newPage();
    await staleTab.goto(`${base}#token=${token}`);
    await staleTab.getByRole('heading', { name: 'Plans', level: 1 }).waitFor();
    await staleTab.goto(`${base}#/skills/house-style`);
    const staleEditor = staleTab.locator('.skill-text');
    await staleEditor.fill('Keep this conflicting draft.');
    const firstDraft = (await skill.inputValue()) + '\nUpdated guidance.';
    await skill.fill(firstDraft);
    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await page.locator('dialog').getByRole('button', { name: 'Save' }).click();
    await page.waitForFunction(() => document.querySelector('.detail-head .btn-primary').disabled);
    await staleTab.getByRole('button', { name: 'Save', exact: true }).click();
    await staleTab.locator('dialog').getByRole('button', { name: 'Save' }).click();
    await staleTab.locator('.toast.show', { hasText: 'Configuration changed' }).waitFor();
    check(await staleEditor.inputValue() === 'Keep this conflicting draft.', 'stale save keeps the skill draft');
    await staleTab.getByRole('button', { name: 'Delete', exact: true }).click();
    const deleted = staleTab.waitForResponse(r => r.request().method() === 'DELETE');
    await staleTab.locator('dialog').getByRole('button', { name: 'Delete skill' }).click();
    check((await deleted).status() === 409 && await staleEditor.inputValue() === 'Keep this conflicting draft.', 'stale delete returns conflict and preserves the draft');
    await staleTab.close();
    await skill.fill(firstDraft + ' Keep this draft.');
    await page.getByRole('link', { name: 'Selector' }).click();
    await page.getByRole('heading', { name: 'Discard unsaved changes?' }).waitFor();
    await page.getByRole('button', { name: 'Keep editing' }).click();
    check((await skill.inputValue()).endsWith('Keep this draft.'), 'navigation guard protects the second skill edit');
    await skill.fill(firstDraft);
    await page.goto(`${base}#/selector`);
    await page.locator('table.rules').waitFor();
    await shot(page, 'selector-light');

    console.log('custom kinds');
    await page.goto(`${base}#/plans/docs`);
    await yaml.waitFor();
    await page.waitForFunction(() => document.querySelector('.code-text')?.value.includes('name: docs'));
    const seeded = page.locator('.kind-card', { hasText: 'release-notes' });
    check(await seeded.isVisible(), 'the seeded docs plan shows its custom kind');
    check((await seeded.locator('.agent-used').textContent()) === 'notes', 'the kind card names the phase using it');
    check(await page.locator('.phase-card', { hasText: 'notes' }).locator('.kind-chip-custom').isVisible(), 'a custom phase has a custom kind chip');

    await page.goto(`${base}#/plans/new`);
    await yaml.waitFor();
    await page.waitForFunction(() => document.querySelector('.code-text')?.value.includes('name: new-plan'));
    const planName = page.locator('.form-section').first().getByLabel('Name', { exact: true });
    await planName.fill('secure');
    const kindsSection = page.locator('.form-section', { has: page.getByRole('heading', { name: 'Kinds', exact: true }) });
    check(await kindsSection.getByText('No custom kinds.').isVisible(), 'kinds section starts empty');
    await page.getByRole('button', { name: 'Add kind' }).click();
    await page.waitForFunction(() => /\nkinds:\n  kind-1:\n    produces: document\n/.test(document.querySelector('.code-text').value));
    check(true, 'adding a kind writes `kinds:` to the YAML');
    let card = page.locator('.kind-card').first();
    const kindName = card.getByLabel('Name', { exact: true });
    await kindName.fill('threat-model');
    await kindName.press('Tab');
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('  threat-model:'));
    check(!(await yaml.inputValue()).includes('kind-1'), 'renaming the kind renames it in the YAML');
    card = page.locator('.kind-card', { hasText: 'threat-model' });
    await card.getByLabel('Instructions', { exact: true }).waitFor();
    const instrError = page.locator('[data-path="kinds.threat-model.instructions"] .field-error');
    await instrError.waitFor();
    check((await instrError.textContent()).includes('instructions'), 'a kind without instructions shows the problem at its field');
    check(await page.getByRole('button', { name: 'Save', exact: true }).isDisabled(), 'save disabled while the kind is incomplete');
    await card.getByLabel('Description', { exact: true }).fill('Threat model for the change.');
    await card.getByLabel('Instructions', { exact: true }).fill('List assets, entry points and trust boundaries.');
    await card.getByLabel('Check instructions', { exact: true }).fill('Reject if a trust boundary has no threat.');
    await card.getByText('A commit', { exact: true }).click();
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('produces: changes'));
    await card.getByText('A document', { exact: true }).click();
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('produces: document'));
    check(true, 'the produces control switches between a document and a commit');
    await card.getByText('Network access').click();
    await page.waitForFunction(() => {
      const v = document.querySelector('.code-text').value;
      return v.includes('    description: Threat model for the change.\n    produces: document\n    instructions: List assets')
        && v.includes('    check_instructions: Reject if a trust boundary has no threat.\n    network: true');
    });
    check(true, 'the kind fields are written in order');
    await page.waitForFunction(() => document.querySelector('.problems-ok')?.textContent.includes('Valid'));

    const kindMenu = page.getByLabel('Kind of the new phase');
    const groups = await kindMenu.locator('optgroup').evaluateAll((gs) => gs.map((g) => g.label));
    check(groups.join(',') === 'Built-in,Custom', 'the kind menu lists built-in kinds, then custom ones');
    await kindMenu.selectOption('threat-model');
    await page.getByRole('button', { name: 'Add phase' }).click();
    // Appended after implement (a document may go anywhere).
    const custom = page.locator('[data-path="phases[1]"]');
    await custom.locator('.phase-id', { hasText: 'threat-model' }).waitFor();
    check(await custom.getByText('A document. Threat model for the change.').isVisible(), 'a custom phase says what it produces');
    await custom.getByRole('button', { name: 'Move threat-model up' }).click();
    await page.waitForFunction(() => /phases:\n  - id: threat-model\n    kind: threat-model\n/.test(document.querySelector('.code-text').value));
    check(true, 'the custom phase moved before implement');
    const impl = page.locator('[data-path="phases[1]"]');
    await impl.locator('.phase-head').click();
    await impl.locator('.pgroup-summary', { hasText: 'Data' }).click();
    await page.locator('[data-path="phases[0]"] .pgroup-summary', { hasText: 'Data' }).click();
    await impl.getByRole('radiogroup', { name: 'Author inputs' }).getByText('Custom').click();
    const chip = impl.getByRole('group', { name: 'Earlier phases' }).getByRole('button', { name: 'threat-model', exact: true });
    check(await chip.isVisible(), 'later phases offer the earlier phase as an input chip');
    check((await page.locator('[data-path="phases[0]"]').getByRole('group', { name: 'Earlier phases' }).count()) === 0, 'the first phase offers no earlier phase');
    await chip.click();
    await impl.getByRole('group', { name: 'Built-in items' }).getByText('Include defaults').click();
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('inputs: [threat-model]'));
    check(true, 'the input chip writes the phase id');
    await page.waitForFunction(() => !document.querySelector('.page-actions .btn-primary').disabled);
    await shot(page, 'plan-custom-phases-light');
    await kindsSection.scrollIntoViewIfNeeded();
    await page.waitForTimeout(200);
    await kindsSection.screenshot({ path: path.join(shots, 'kinds-section-light.png') });

    await page.getByRole('tab', { name: 'Preview' }).click();
    await page.locator('.pv-table').waitFor();
    const pvText = await page.locator('.pv-table tbody').textContent();
    check(pvText.includes('threat-model') && pvText.includes('produces a document'), 'the preview shows the custom phase');
    await shot(page, 'plan-custom-preview-light');
    await page.getByRole('tab', { name: 'YAML' }).click();

    await page.getByRole('button', { name: 'Save', exact: true }).click();
    await page.getByLabel('Message (optional)').fill('Secure plan with a threat model');
    await page.locator('dialog').getByRole('button', { name: 'Save' }).click();
    await page.waitForFunction(() => location.hash === '#/plans/secure');
    await page.waitForFunction(() => document.querySelector('.code-text')?.value.includes('kinds:'));
    check((await yaml.inputValue()).includes('  threat-model:'), 'the saved plan keeps its kinds');
    await noToastDev(page);
    await page.getByRole('link', { name: 'History' }).click();
    await page.locator('.commit').first().waitFor();
    check((await page.locator('.commit .commit-msg').first().textContent()) === 'Secure plan with a threat model', 'the save is first in history');
    await page.locator('.diff-lines').first().waitFor();
    check(await page.locator('.dl-add', { hasText: 'produces: document' }).isVisible(), 'the diff shows the kind');

    const dk = await newPage(browser, 'dark', problems);
    await dk.goto(`${base}#token=${token}`);
    await dk.locator('.plan-card').first().waitFor();
    await dk.goto(`${base}#/plans/secure`);
    await dk.locator('.kind-card').first().waitFor();
    await dk.locator('.kind-card summary').first().click();
    await dk.waitForTimeout(300);
    await shot(dk, 'plan-custom-phases-dark');
    const dkKinds = dk.locator('.form-section', { has: dk.getByRole('heading', { name: 'Kinds', exact: true }) });
    await dkKinds.scrollIntoViewIfNeeded();
    await dk.waitForTimeout(200);
    await dkKinds.screenshot({ path: path.join(shots, 'kinds-section-dark.png') });
    await dk.close();

    check((await cspViolations(page)).length === 0, 'no CSP violations (light)');

    console.log('typed data, chains and the flow view');
    await page.goto(`${base}#/plans/docs`);
    await page.locator('.code-text').waitFor();
    const docsYaml = await yaml.inputValue();
    const deep = '      deep: {type: object, fields: {inner: {type: object, fields: {x: {type: int}}}}}\n';
    await yaml.fill(docsYaml.replace('      headline: {type: str', `${deep}      headline: {type: str`));
    await page.waitForFunction(() => document.querySelector('.problems-ok')?.textContent.includes('Valid'));
    const notes = page.locator('.phase-card', { has: page.locator('.phase-id', { hasText: /^notes$/ }) });
    const write = page.locator('.phase-card', { has: page.locator('.phase-id', { hasText: /^write$/ }) });
    await page.locator('.phase-bulk').getByText('Expand all').click();
    await notes.locator('.pgroup-summary', { hasText: 'Data' }).click();
    await notes.locator('.nested-yaml', { hasText: 'inner' }).waitFor();
    check(await notes.locator('.nested-yaml .yaml-note').isVisible(), 'an object nested deeper than the form shows says “edit in YAML”');
    await notes.getByLabel('Description of headline').fill('The headline.');
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('description: The headline.'));
    const afterEdit = await yaml.inputValue();
    check(/deep:\n\s+type: object\n\s+fields:\n\s+inner:\n\s+type: object\n\s+fields:\n\s+x: \{type: int\}/.test(afterEdit), 'a construct the form cannot express survives a form edit elsewhere');
    // handoff is shown as inputs, rewritten as inputs only on edit
    await write.locator('.pgroup-summary', { hasText: 'Data' }).click();
    await write.getByRole('group', { name: 'Built-in items' }).waitFor();
    check(await write.locator('.yaml-note', { hasText: 'handoff' }).isVisible(), 'an old `handoff` is shown as inputs with a note');
    check((await yaml.inputValue()).includes('handoff: [objective, criteria, decisions]'), 'handoff is kept until the inputs are edited');
    await write.getByRole('group', { name: 'Built-in items' }).getByRole('button', { name: 'brief', exact: true }).click();
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('inputs: [objective, criteria, decisions, brief]'));
    check(!(await yaml.inputValue()).includes('handoff:'), 'editing writes `inputs` instead of `handoff`');
    await page.locator('.toast.show', { hasText: 'inputs' }).waitFor();
    check(true, 'the rewrite is announced once');
    check((await write.getByRole('group', { name: 'Earlier phases' }).count()) === 0, 'the first phase offers no earlier phase as input');
    // keyboard reorder of chain steps keeps focus on the moved step
    await notes.locator('.pgroup-summary', { hasText: 'Communication' }).click();
    const down = notes.getByRole('button', { name: 'Move consult write down' });
    await down.focus();
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('on_no_accord: [{consult: manager}, {consult: write}, ask_human]'));
    check(await page.evaluate(() => document.activeElement?.getAttribute('aria-label')?.startsWith('Move consult write')), 'reordering by keyboard keeps focus on the moved step');
    // an inexpressible chain is read-only with a note
    const y2 = await yaml.inputValue();
    await yaml.fill(y2.replace('on_no_accord: [{consult: manager}, {consult: write}, ask_human]', 'on_no_accord: [{consult: write}, ask_human, fail]'));
    await notes.locator('.chain .yaml-note').first().waitFor();
    check((await page.locator('.problems-list').textContent()).includes('on_no_accord'), 'a step after a final step is a problem');
    await yaml.fill(y2);
    await page.waitForFunction(() => document.querySelector('.problems-ok')?.textContent.includes('Valid'));
    await page.getByRole('tab', { name: 'Flow' }).click();
    await page.locator('.flow-svg').waitFor();
    check((await page.locator('.flow-node').count()) === 2, 'the flow view draws a node per phase');
    check((await page.locator('.flow-svg .flow-data').count()) >= 1 && (await page.locator('.flow-svg .flow-talk').count()) >= 1, 'data and consult arrows are drawn');
    await page.locator('.flow-node').first().focus();
    check(await page.evaluate(() => document.activeElement?.classList.contains('flow-node')), 'flow nodes are keyboard reachable');
    check((await page.locator('.flow-node').nth(1).getAttribute('aria-label')).includes('May consult write'), 'each node describes its connections');
    await page.locator('.flow-text summary').click();
    check((await page.locator('.flow-text-list li').count()) === 2, 'the flow has a text version');
    await page.getByRole('tab', { name: 'YAML' }).click();

    console.log('dark screenshots');
    const dark = await newPage(browser, 'dark', problems);
    await dark.goto(`${base}#token=${token}`);
    await dark.locator('.plan-card').first().waitFor();
    await shot(dark, 'plans-list-dark');
    await dark.goto(`${base}#/plans/full`);
    await dark.locator('.code-text').waitFor();
    await dark.waitForTimeout(400);
    await shot(dark, 'plan-editor-dark');
    await dark.getByRole('tab', { name: 'Preview' }).click();
    await dark.locator('.pv-table').waitFor();
    await shot(dark, 'plan-preview-dark');
    await dark.goto(`${base}#/history`);
    await dark.locator('.diff-lines').first().waitFor();
    await shot(dark, 'history-diff-dark');
    check((await cspViolations(dark)).length === 0, 'no CSP violations (dark)');

    console.log('narrow window (900px)');
    const narrow = await newPage(browser, 'light', problems, 900, 800);
    await narrow.goto(`${base}#token=${token}`);
    await narrow.locator('.plan-card').first().waitFor();
    await narrow.goto(`${base}#/plans/full`);
    await narrow.locator('.code-text').waitFor();
    await narrow.waitForTimeout(400);
    const overflow = await narrow.evaluate(() => document.documentElement.scrollWidth > window.innerWidth);
    check(!overflow, 'no horizontal page overflow at 900px');
    await shot(narrow, 'plan-editor-900');

    check(problems.length === 0, `no console errors or external requests${problems.length ? `: ${problems.join(' | ')}` : ''}`);
  } catch (e) {
    failures += 1;
    console.log(`  FAIL ${e.stack || e}`);
  } finally {
    await browser.close();
    child.kill();
  }
  console.log(`\n${passes} passed, ${failures} failed; screenshots in ${shots}`);
  process.exit(failures ? 1 : 0);
})();
