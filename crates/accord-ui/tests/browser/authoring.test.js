// A user authors orchestration in the browser, against a REAL accordd with
// the scheduler and the fake worker, and everything is verified outside the
// browser: with git in the configuration repository, with the `accord` CLI,
// and by objectives that actually run.
//
//   cargo build -p accordd -p accord -p accord-systest --bins
//   node crates/accord-ui/tests/browser/authoring.test.js [bin dir] [screenshot dir]
//
// Journey: a brand-new plan built entirely with the form (phases, three
// agents with different profile modes, checks, human approval), YAML kept in
// step, preview per difficulty, save; selector rules through the form; a
// project through its own form; objectives started with the CLI run the plan
// authored here (project default, selector rule, explicit); rolling the plan
// back in History makes a new objective use the old version; unsaved-changes
// guard; sign-out; wrong and expired tokens.
'use strict';

const { chromium } = require('playwright');
const H = require('./harness');
const { check, section, until } = H;

const PLAN = 'browser-flow';
const nav = (page, section) => page.locator(`.nav-link[data-section="${section}"]`);

async function openAgent(page, index) {
  const card = page.locator('.agent-card').nth(index);
  if (!(await card.evaluate((e) => e.open))) await card.locator('summary').click();
  return card;
}

async function yamlText(page) {
  return page.getByRole('textbox', { name: 'YAML', exact: true }).inputValue();
}

async function waitValid(page) {
  await page.waitForFunction(() => {
    const b = [...document.querySelectorAll('.page-actions button')].find((x) => x.textContent.trim() === 'Save');
    return b && !b.disabled;
  }, null, { timeout: 15000 });
}

async function saveDialog(page, message) {
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  const dlg = page.locator('dialog');
  await dlg.getByRole('heading', { name: 'Save changes' }).waitFor();
  if (message) await dlg.getByLabel('Message (optional)').fill(message);
  await dlg.getByRole('button', { name: 'Save' }).click();
  await page.locator('.toast.show', { hasText: 'Saved · commit' }).waitFor();
  await page.waitForFunction(() => !document.querySelector('.toast.show'), null, { timeout: 15000 }).catch(() => {});
}

(async () => {
  const problems = [];
  let d = null;
  let browser = null;
  try {
    d = await H.startDaemon({ scheduler: true, fake: true });
    const siteRepo = d.repo('site');
    const otherRepo = d.repo('other');
    console.log(`accordd at ${d.base} (home ${d.home})`);
    browser = await chromium.launch({ executablePath: process.env.E2E_CHROMIUM_PATH });
    const page = await H.newPage(browser, { problems });

    // ------------------------------------------------------------ sign in
    section('sign in through the link of `accord ui`');
    const link = d.accord('ui').trim();
    const signInPrefix = `${d.base}#token=`;
    const editorToken = link.slice(signInPrefix.length);
    if (!link.startsWith(signInPrefix) || !/^[A-Za-z0-9_-]+$/.test(editorToken) || link.includes(d.token)) {
      throw new Error('accord ui must print a link with a distinct editor token in the fragment');
    }
    check(true, 'the link carries a distinct editor token in the fragment only');
    await page.goto(link);
    await page.getByRole('heading', { name: 'Plans', level: 1 }).waitFor();
    const containsToken = (url) => url.includes(editorToken) || url.includes(d.token);
    check(!containsToken(page.url()), 'the address bar has no token');
    const cdp = await page.context().newCDPSession(page);
    const hist = await cdp.send('Page.getNavigationHistory');
    check(hist.entries.every((e) => !containsToken(e.url)), 'no history entry keeps a token');
    check(await page.evaluate((token) => sessionStorage.getItem('accord-ui-token') === token
      && sessionStorage.length === 1 && !document.cookie && localStorage.length === 0, editorToken),
    'only the editor token is kept in sessionStorage');
    await H.shot(page, 'a01-plans-list');

    // -------------------------------------------- a new plan, form only
    section('author a brand-new plan with the form');
    await page.getByRole('button', { name: 'New plan' }).click();
    await page.getByRole('heading', { name: 'New plan', level: 1 }).waitFor();
    const form = page.locator('.form-pane');
    await form.getByLabel('Name', { exact: true }).first().fill(PLAN);
    await form.getByLabel('Description', { exact: true }).first().fill('Docs and small changes: second-provider review, you approve the design.');
    await form.getByLabel('Use when', { exact: true }).fill('Changes to documentation and low-risk code in the site repository.');
    await form.getByRole('radiogroup', { name: 'Acceptance' }).getByText('Evidence', { exact: true }).click();

    // agents: rename the first, add two more
    let card = await openAgent(page, 0);
    await card.getByLabel('Name', { exact: true }).fill('author');
    await card.getByLabel('Name', { exact: true }).blur();
    await page.locator('.agent-card .agent-name', { hasText: 'author' }).waitFor();
    card = await openAgent(page, 0);
    await card.getByLabel('Description', { exact: true }).fill('Writes the change.');
    await card.getByLabel('Instructions', { exact: true }).fill('Keep every edit minimal and keep the existing tone.\nNever reformat unrelated text.');
    await card.getByRole('radiogroup', { name: 'How the profile is chosen' }).getByText('By difficulty', { exact: true }).click();
    card = await openAgent(page, 0);
    await card.getByLabel('Large', { exact: true }).selectOption('codex');
    await card.getByLabel('Network access').evaluate((e) => e.closest('label') && e.closest('label').click()).catch(() => {});

    await page.getByRole('button', { name: 'Add agent' }).click();
    card = await openAgent(page, 1);
    await card.getByLabel('Name', { exact: true }).fill('reviewer');
    await card.getByLabel('Name', { exact: true }).blur();
    await page.locator('.agent-card .agent-name', { hasText: 'reviewer' }).waitFor();
    card = await openAgent(page, 1);
    await card.getByRole('radiogroup', { name: 'How the profile is chosen' }).getByText('Pick from list', { exact: true }).click();
    card = await openAgent(page, 1);
    await card.getByLabel('Add to Profiles').selectOption('codex');
    card = await openAgent(page, 1);
    await card.getByLabel('Add to Tools').fill('WebSearch');
    await card.getByLabel('Add to Tools').press('Enter');

    await page.getByRole('button', { name: 'Add agent' }).click();
    card = await openAgent(page, 2);
    await card.getByLabel('Name', { exact: true }).fill('tester');
    await card.getByLabel('Name', { exact: true }).blur();
    await page.locator('.agent-card .agent-name', { hasText: 'tester' }).waitFor();
    await H.shot(page, 'a02-new-plan-agents');

    // phases: research (optional), design (checked, you approve), implement (checked), verify
    for (const kind of ['research', 'design', 'verify']) {
      await form.getByLabel('Kind of the new phase').selectOption(kind);
      await form.getByRole('button', { name: 'Add phase' }).click();
      await page.locator('.phase-card .phase-id', { hasText: kind }).first().waitFor();
    }
    const phases = page.locator('.phase-card');
    check((await phases.count()) === 4, 'four phases in kind order');
    check((await phases.locator('.phase-id').allTextContents()).join() === 'research,design,implement,verify', 'the phase order is research, design, implement, verify');

    await page.locator('.phase-bulk').getByText('Expand all').click();
    const research = phases.nth(0);
    await research.locator('label.switch', { hasText: 'Optional' }).click();
    const design = phases.nth(1);
    await design.locator('.pgroup-summary', { hasText: 'When I am needed' }).click();
    await design.getByRole('radiogroup', { name: 'When I approve the result' }).getByText('Always', { exact: true }).click();
    await design.locator('label.switch', { hasText: 'Checked by a second agent' }).click();
    await design.getByLabel('Checker', { exact: true }).selectOption('reviewer');
    await design.getByLabel('Max rounds', { exact: true }).fill('2');
    await design.locator('.pgroup-summary', { hasText: 'Communication' }).click();
    await design.getByLabel('Final step: If author and checker reach no accord', { exact: true }).selectOption('fail');
    await design.locator('label.switch', { hasText: 'Independent provider' }).click();
    const impl = phases.nth(2);
    await impl.locator('label.switch', { hasText: 'Checked by a second agent' }).click();
    await impl.getByLabel('Checker', { exact: true }).selectOption('reviewer');
    await impl.getByLabel('Max rounds', { exact: true }).fill('3');
    await impl.locator('label.switch', { hasText: 'Independent provider' }).click();
    const verify = phases.nth(3);
    await verify.getByLabel('Agent', { exact: true }).selectOption('tester');
    await verify.getByLabel('Correction rounds', { exact: true }).fill('2');
    await H.shot(page, 'a03-new-plan-phases');

    await waitValid(page);
    const yaml = await yamlText(page);
    for (const needle of [`name: ${PLAN}`, 'acceptance: evidence', 'large: codex', 'max_rounds: 2', 'on_no_accord: fail', 'approve: always',
      'independent_provider: true', 'optional: true', 'max_correction_rounds: 2', 'WebSearch', 'Keep every edit minimal']) {
      check(yaml.includes(needle), `the YAML shows "${needle}"`);
    }
    // the YAML written by the form is exactly what the CLI would accept
    const tmp = H.path.join(d.home, 'candidate.yaml');
    H.fs.writeFileSync(tmp, yaml);
    const v = d.accordRaw('plan', 'validate', tmp);
    check(v.code === 0, `accord plan validate accepts the form's YAML ${v.code === 0 ? '' : v.stderr}`);
    check(/Valid/.test(await page.locator('.problems').first().textContent()), 'the editor says Valid');

    // the YAML pane drives the form: edit max_rounds there, the form follows
    const ta = page.getByRole('textbox', { name: 'YAML', exact: true });
    await ta.fill(yaml.replace('max_rounds: 3', 'max_rounds: 4'));
    await page.waitForFunction(() => [...document.querySelectorAll('.phase-card')][2].querySelector('input[type=number]').value === '4');
    check(true, 'a YAML edit is reflected in the form');
    await impl.getByLabel('Max rounds', { exact: true }).fill('3');
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('max_rounds: 3'));

    // an invalid edit shows the problem at its field and in the list, blocks Save
    await design.getByLabel('Max rounds', { exact: true }).fill('0');
    await page.locator('.problems-list').waitFor();
    check((await page.locator('.problems-list').textContent()).includes('phases[1].check.max_rounds'), 'the problem lists its path');
    check(await page.getByRole('button', { name: 'Save', exact: true }).isDisabled(), 'Save is disabled while invalid');
    check((await design.locator('.field-error').allTextContents()).join(' ').includes('at least 1'), 'the problem is shown at the field');
    await H.shot(page, 'a04-invalid-round-limit');
    await design.getByLabel('Max rounds', { exact: true }).fill('2');
    await waitValid(page);

    // preview per difficulty
    await page.getByRole('tab', { name: 'Preview' }).click();
    await page.locator('.pv-table').waitFor();
    const heads = await page.locator('.pv-table thead th').allTextContents();
    check(heads.join() === 'Phase,trivial,small,medium,large', `the preview has the four levels (${heads.join()})`);
    const designRow = (await page.locator('.pv-author').nth(1).locator('td').allTextContents()).map((s) => s.trim());
    check(designRow[2].includes('claude') && !designRow[2].includes('codex') && designRow[3].includes('codex'), `the author's profile follows difficulty (${designRow.join(' | ')})`);
    check((await page.locator('.pv-table').textContent()).includes('you approve'), 'the preview shows the human approval');
    await H.shot(page, 'a05-preview');
    await page.getByRole('tab', { name: 'YAML' }).click();

    // save
    const before = d.git('rev-list', '--count', 'HEAD').trim();
    await saveDialog(page, 'Browser plan: second-provider review');
    check(Number(d.git('rev-list', '--count', 'HEAD')) === Number(before) + 1, 'exactly one commit');
    const onDisk = H.fs.readFileSync(H.path.join(d.cfg, 'plans', `${PLAN}.yaml`), 'utf8');
    check(onDisk === yaml, 'the file on disk is the YAML shown');
    const head = d.git('log', '-1', '--format=%s%n%b');
    check(head.includes('Browser plan: second-provider review') && /web editor/i.test(head), 'the commit has the message and names the web editor');
    check(page.url().endsWith(`#/plans/${PLAN}`), 'the page moved to the saved plan');
    const cli = d.json('plan', 'list').find((p) => p.name === PLAN);
    check(cli && cli.valid && cli.source === 'user' && cli.phases.map((p) => p.id).join() === 'research,design,implement,verify', 'accord plan list shows the new plan');
    const v1Commit = d.git('rev-parse', 'HEAD').trim();
    const v1Yaml = onDisk;
    await H.shot(page, 'a06-plan-saved');

    // -------------------------------------------------- selector rules
    section('set the selector rules through the UI');
    await nav(page, 'selector').click();
    await page.getByRole('heading', { name: 'Selector', level: 1 }).waitFor();
    await page.getByRole('radiogroup', { name: 'Mode' }).getByText('Fixed', { exact: true }).click();
    await page.getByLabel('Default plan', { exact: true }).selectOption('standard');
    await page.getByLabel('Plan for trivial').selectOption('quick');
    await page.getByLabel('Plan for small').selectOption('standard');
    await page.getByLabel('Plan for large').selectOption(PLAN);
    await page.getByRole('group', { name: 'Phases to skip at large' }).getByRole('button', { name: 'research' }).click();
    await waitValid(page);
    await H.shot(page, 'a07-selector');
    await saveDialog(page, 'Selector: large work uses the browser plan');
    const sel = JSON.parse(d.accord('selector', 'show', '--json'));
    check(sel.valid && sel.parsed.mode === 'fixed' && sel.parsed.rules.large.plan === PLAN && sel.parsed.rules.large.skip.join() === 'research'
      && sel.parsed.rules.trivial.plan === 'quick' && sel.parsed.default_plan === 'standard', 'accord selector show has the rules set in the browser');

    // ---------------------------------------------------- the project
    section('add a project through the per-project form');
    await nav(page, 'projects').click();
    await page.getByRole('heading', { name: 'Projects', level: 1 }).waitFor();
    await H.shot(page, 'a08-projects-empty');
    await page.getByRole('button', { name: 'Add project' }).first().click();
    await page.getByRole('heading', { name: 'New project', level: 1 }).waitFor();
    await page.getByLabel('Name', { exact: true }).fill('site');
    await page.getByLabel('Repository', { exact: true }).fill(siteRepo);
    await page.getByLabel('Plan', { exact: true }).selectOption(PLAN);
    await page.getByLabel('Notes', { exact: true }).fill('The site: content edits need no research.');
    await waitValid(page);
    await H.shot(page, 'a09-project-form');
    await saveDialog(page, 'site uses the browser plan');
    const proj = d.json('project', 'show', 'site').project;
    check(proj.repo === siteRepo && proj.plan === PLAN && proj.notes.includes('no research'), 'accord project show has the project from the form');
    check(d.json('project', 'show', siteRepo).project.name === 'site', 'it is found by repository path');
    // a second project with a selector override
    await nav(page, 'projects').click();
    await page.getByRole('button', { name: 'Add project' }).first().click();
    await page.getByLabel('Name', { exact: true }).fill('lab');
    await page.getByLabel('Repository', { exact: true }).fill(otherRepo + '-lab');
    await page.locator('label.switch', { hasText: 'Override selector settings for this project' }).click();
    await page.getByLabel('Plan for trivial').selectOption('quick');
    await waitValid(page);
    await saveDialog(page, 'lab: selector override');
    const lab = d.json('project', 'show', 'lab').project;
    check(lab.selector && lab.selector.rules.trivial.plan === 'quick' && lab.selector.mode, 'the selector override of a project is saved');
    await nav(page, 'projects').click();
    await page.locator('.plan-card').first().waitFor();
    check((await page.locator('.plan-card').count()) === 2, 'both projects are listed');
    await H.shot(page, 'a10-projects-list');

    // ------------------------------------------- objectives really run it
    section('objectives started with the CLI run the plan authored in the browser');
    const o1 = await H.runObjective(d, siteRepo);
    const p1 = o1.overview.plan;
    check(p1.name === PLAN && p1.source === 'project_default' && p1.project === 'site', `no plan named in ${siteRepo}: project default (${p1.name}, ${p1.source})`);
    check(p1.phases.join() === 'research,design,implement,verify', `the phases that ran are the plan's: ${p1.phases.join()}`);
    check(o1.answered.length >= 1, 'the plan\'s human approval asked me (answered through the CLI)');
    let kinds = d.runs().map((r) => r.kind);
    check(!kinds.includes('breakdown') && !kinds.includes('integrate'), `no breakdown or integrate job ran (the full plan has them): ${[...new Set(kinds)].join()}`);
    check(['research', 'design', 'implement', 'verify'].every((k) => kinds.includes(k)), 'the jobs of the plan ran');
    const hash1 = p1.hash;
    const designRuns1 = d.runs().filter((r) => r.kind === 'design');
    check(designRuns1.length >= 1 && designRuns1.every((r) => r.provider === 'claude' || r.provider === 'codex'), 'design jobs ran');

    const runsBefore = d.runs().length;
    const o2 = await H.runObjective(d, otherRepo, ['--difficulty', 'large']);
    const p2 = o2.overview.plan;
    check(p2.name === PLAN && p2.difficulty === 'large', `difficulty large in a repository without a project: the selector rule gives ${p2.name}`);
    check(p2.phases.join() === 'design,implement,verify' && (p2.skipped || []).join() === 'research', `the rule's skip applied: ${p2.phases.join()}`);
    const largeRuns = d.runs().slice(runsBefore).filter((r) => r.kind === 'design');
    check(largeRuns.some((r) => r.provider === 'codex'), 'at large the author runs on codex (profile by difficulty)');
    check(p2.hash === hash1, 'same plan content, same hash');

    // ---------------------------------------------- edit, then roll back
    section('edit the plan, then roll it back in History');
    await page.goto(`${d.base}#/plans/${PLAN}`);
    await page.getByRole('heading', { name: PLAN, level: 1 }).waitFor();
    await page.locator('.code-text').waitFor();
    await page.getByLabel('Description', { exact: true }).first().fill('Version two of the docs plan.');
    await page.locator('.phase-card').nth(2).locator('.phase-head').click();
    await page.locator('.phase-card').nth(2).getByLabel('Max rounds', { exact: true }).fill('4');
    await waitValid(page);
    await saveDialog(page, 'Version two');
    const v2Yaml = H.fs.readFileSync(H.path.join(d.cfg, 'plans', `${PLAN}.yaml`), 'utf8');
    check(v2Yaml !== v1Yaml && v2Yaml.includes('Version two of the docs plan.'), 'version two is on disk');
    const o3 = await H.runObjective(d, siteRepo);
    check(o3.overview.plan.hash !== hash1 && o3.overview.plan.name === PLAN, 'an objective started now uses version two (new hash)');
    check(o3.overview.plan.config_commit === d.git('rev-parse', 'HEAD').trim() || d.git('rev-parse', 'HEAD').trim().startsWith(o3.overview.plan.config_commit), 'it records the configuration commit it resolved from');

    await nav(page, 'history').click();
    await page.locator('.commit').first().waitFor();
    await page.getByLabel('File', { exact: true }).selectOption(`plans/${PLAN}.yaml`);
    await page.waitForFunction((f) => location.hash.includes(encodeURIComponent(f)), `plans/${PLAN}.yaml`);
    await page.locator('.commit', { hasText: `Create plan ${PLAN}` }).click();
    await page.locator('.diff-lines').first().waitFor();
    check(await page.locator('.dl-del', { hasText: 'Version two' }).count() + await page.locator('.dl-add', { hasText: 'Docs and small changes' }).count() >= 1, 'the diff against the older version is shown');
    await H.shot(page, 'a11-history-diff');
    await page.getByRole('button', { name: 'Roll back to this version' }).click();
    const dlg = page.locator('dialog');
    await dlg.getByRole('heading', { name: 'Roll back this file?' }).waitFor();
    await H.shot(page, 'a12-rollback-dialog');
    await dlg.getByRole('button', { name: 'Roll back' }).click();
    await page.locator('.toast.show', { hasText: 'Rolled back' }).waitFor();
    check(H.fs.readFileSync(H.path.join(d.cfg, 'plans', `${PLAN}.yaml`), 'utf8') === v1Yaml, 'the file is version one again');
    check(d.git('log', '-1', '--format=%s').includes(`Roll back plans/${PLAN}.yaml`), 'the rollback is a new commit');
    check(d.git('cat-file', '-t', v1Commit).trim() === 'commit' && d.git('merge-base', '--is-ancestor', v1Commit, 'HEAD') !== null, 'the old commits are still there');
    const o4 = await H.runObjective(d, siteRepo);
    check(o4.overview.plan.hash === hash1, 'a new objective uses the rolled-back version (same hash as the first)');
    await H.shot(page, 'a13-history-rolled-back');

    // ------------------------------------------------ unsaved changes
    section('unsaved-changes guard');
    await page.goto(`${d.base}#/plans/${PLAN}`);
    await page.locator('.code-text').waitFor();
    await page.getByLabel('Description', { exact: true }).first().fill('A change that is not saved.');
    await page.waitForFunction(() => /Unsaved changes/.test(document.querySelector('.save-status').textContent));
    await nav(page, 'selector').click();
    const guard = page.locator('dialog');
    await guard.getByRole('heading', { name: 'Discard unsaved changes?' }).waitFor();
    await H.shot(page, 'a14-unsaved-guard');
    await guard.getByRole('button', { name: 'Keep editing' }).click();
    check(page.url().endsWith(`#/plans/${PLAN}`), 'Keep editing: the address is restored');
    check((await page.getByLabel('Description', { exact: true }).first().inputValue()) === 'A change that is not saved.', 'the edit is still there');
    check(await page.evaluate(() => document.activeElement && document.activeElement.tagName !== 'BODY'), 'focus is not lost to <body> after the dialog closes');
    // a hash change by the browser's Back button is guarded too
        // closing the tab with unsaved changes asks
    let beforeUnload = false;
    page.once('dialog', async (dlgEv) => { beforeUnload = dlgEv.type() === 'beforeunload'; await dlgEv.dismiss(); });
    await page.evaluate(() => { document.body.click(); });
    await page.reload().catch(() => {});
    check(beforeUnload, 'reloading with unsaved changes raises the browser\'s own confirmation');
    await nav(page, 'selector').click();
    await guard.getByRole('heading', { name: 'Discard unsaved changes?' }).waitFor();
    await guard.getByRole('button', { name: 'Discard changes' }).click();
    await page.getByRole('heading', { name: 'Selector', level: 1 }).waitFor();
    await page.goto(`${d.base}#/plans/${PLAN}`);
    await page.locator('.code-text').waitFor();
    check((await page.getByLabel('Description', { exact: true }).first().inputValue()) !== 'A change that is not saved.', 'Discard really discards');

    // ------------------------------- typed data, talk_to, chains, manager
    section('typed outputs, inputs, talk_to, the no-accord chain, human.when and the manager through the form');
    await page.goto(`${d.base}#/plans/new?from=${PLAN}`);
    await page.locator('.code-text').waitFor();
    await page.getByLabel('Name', { exact: true }).first().fill('typed-flow');
    await page.locator('.phase-bulk').getByText('Expand all').click();
    const tcards = page.locator('.phase-card');
    const tDesign = tcards.nth(1);
    const tImpl = tcards.nth(2);
    await tDesign.locator('.pgroup-summary', { hasText: 'Data' }).click();
    for (const [name, type] of [['risk', 'enum'], ['breaking', 'bool']]) {
      await tDesign.getByRole('button', { name: 'Add output' }).click();
      const nameIn = tDesign.getByLabel('Output name').last();
      await nameIn.fill(name);
      await nameIn.press('Tab');
      await tDesign.getByLabel(`Type of ${name}`, { exact: true }).selectOption(type);
    }
    const vals = tDesign.getByLabel('Add to Values of risk');
    for (const v of ['low', 'high']) { await vals.fill(v); await vals.press('Enter'); }
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('risk: {type: enum, values: [low, high]}'));
    check((await yamlText(page)).includes('breaking: {type: bool}'), 'typed outputs built in the form are written as declarations');
    check(await tDesign.locator('.builtin-list').isVisible() && (await tDesign.locator('.builtin-list').textContent()).includes('baseline'), 'the built-in fields of the kind are listed read-only');

    await tImpl.locator('.pgroup-summary', { hasText: 'Data' }).click();
    await tImpl.getByRole('radiogroup', { name: 'Author inputs' }).getByText('Custom').click();
    const addField = tImpl.getByLabel('Add a field of an earlier phase');
    await addField.waitFor();
    const offered = await addField.locator('option').evaluateAll((os) => os.map((o) => o.value).filter(Boolean));
    check(offered.includes('design.risk') && offered.every((v) => /^(research|design)\./.test(v)), `the inputs picker offers only earlier phases' fields (${offered.length})`);
    check((await tcards.nth(0).locator('.pgroup-summary', { hasText: 'Data' }).count()) === 1, 'every phase has a Data group');
    await tImpl.getByRole('group', { name: 'Built-in items' }).getByRole('button', { name: 'objective', exact: true }).click();
    await tImpl.getByRole('group', { name: 'Built-in items' }).getByText('Include defaults').click();
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('inputs: [objective]'));
    await tImpl.getByLabel('Add a field of an earlier phase').selectOption('design.risk');
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('inputs: [objective, design.risk]'));
    check(true, 'choosing items and a field writes `inputs`');

    const tVerify = tcards.nth(3);
    await tVerify.locator('.pgroup-summary', { hasText: 'Data' }).click();
    const inputs = tVerify.getByRole('radiogroup', { name: 'Author inputs' });
    const expectInputs = async (mode, value) => {
      await page.waitForFunction((wanted) => {
        const phase = document.querySelector('.code-text').value.split('  - id: verify\n').at(-1);
        return (phase.match(/^    inputs: (.+)$/m)?.[1] || null) === wanted;
      }, value);
      await waitValid(page);
      check(await inputs.getByRole('radio', { name: mode }).isChecked(), `the picker shows ${mode} for ${value || 'omitted inputs'}`);
    };
    await expectInputs('Default', null);
    await inputs.getByText('None', { exact: true }).click();
    await expectInputs('None', '[]');
    check(!await tVerify.getByLabel('Add a field of an earlier phase').isVisible(), 'None hides custom inputs');
    await inputs.getByText('Custom').click();
    await tVerify.getByLabel('Add a field of an earlier phase').selectOption('implement.head');
    await tVerify.getByRole('group', { name: 'Built-in items' }).getByText('Include defaults').click();
    await expectInputs('Custom', '[implement.head]');
    await tVerify.getByRole('button', { name: 'Remove implement.head' }).click();
    await expectInputs('None', '[]');
    await inputs.getByText('Custom', { exact: true }).click();
    await tVerify.getByLabel('Add a field of an earlier phase').selectOption('implement.head');
    await expectInputs('Custom', '[$defaults, implement.head]');
    check(!(await tVerify.textContent()).includes('Also listed: $defaults'), 'defaults are recognized alongside explicit fields');
    await H.shot(page, 'a06d-custom-inputs');
    await inputs.getByText('Default', { exact: true }).click();
    await expectInputs('Default', null);

    await tImpl.locator('.pgroup-summary', { hasText: 'Communication' }).click();
    await tImpl.getByRole('button', { name: 'Add contact' }).click();
    await tImpl.getByLabel('Contact 1', { exact: true }).selectOption('design');
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('talk_to:\n      - {phase: design, when: anytime}'));
    check(true, 'a talk_to row is written as one flow entry');
    const chainTitle = 'If author and checker reach no accord';
    let adder = tImpl.getByLabel(`Add a step to: ${chainTitle}`);
    check(await adder.locator('option[value="manager"]').isDisabled(), 'consult manager is disabled while the manager cannot rule disputes');
    check((await adder.locator('option[value="manager"]').textContent()).includes('rule disputes'), 'the disabled option says why');
    await tImpl.getByLabel(`Final step: ${chainTitle}`, { exact: true }).selectOption('fail');
    await page.waitForFunction(() => /\n {6}on_no_accord: fail\n/.test(document.querySelector('.code-text').value));
    await tImpl.getByLabel(`Add a step to: ${chainTitle}`).selectOption('research');
    await tImpl.getByLabel(`Add a step to: ${chainTitle}`).selectOption('design');
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('on_no_accord: [{consult: research}, {consult: design}, fail]'));
    check(true, 'steps added after a final step go before it: the final step stays last');
    await tImpl.getByRole('button', { name: 'Move consult design up' }).click();
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('on_no_accord: [{consult: design}, {consult: research}, fail]'));
    check(true, 'steps reorder with the buttons');

    const mgr = page.locator('.form-section', { has: page.getByRole('heading', { name: 'Manager', exact: true }) });
    check((await mgr.locator('.never-line').textContent()).includes('override a failing check'), 'the manager section always states what it can never do');
    await mgr.getByLabel('Rule disputes').check();
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('manager:\n  can: [rule_disputes]'));
    adder = tImpl.getByLabel(`Add a step to: ${chainTitle}`);
    check(!(await adder.locator('option[value="manager"]').isDisabled()), 'with rule disputes, consult manager is offered');
    await adder.selectOption('manager');
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('[{consult: design}, {consult: research}, {consult: manager}, fail]'));
    await mgr.getByLabel('Approve phases').check();
    await mgr.getByRole('group', { name: 'Phases the manager may approve' }).getByRole('button', { name: 'design', exact: true }).click();
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('can: [rule_disputes, {approve_phases: [design]}]'));
    check(true, 'manager abilities are written, approve_phases with its phases');

    await tDesign.locator('.pgroup-summary', { hasText: 'When I am needed' }).click();
    await tDesign.getByRole('radiogroup', { name: 'When I approve the result' }).getByText('When…', { exact: true }).click();
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('approve: when'));
    await tDesign.getByLabel('Add a condition').selectOption('output');
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('- output: {risk: high}'));
    await tDesign.getByRole('group', { name: 'Value of risk' }).getByRole('button', { name: 'low', exact: true }).click();
    await page.waitForFunction(() => document.querySelector('.code-text').value.includes('- output: {risk: [low, high]}'));
    check((await yamlText(page)).includes('- difficulty: [large]'), 'the condition builder writes difficulty and typed output conditions');
    check(await tDesign.locator('.hint-accent', { hasText: 'manager may give this approval' }).isVisible(), 'the builder says the manager may approve for you');
    await waitValid(page);
    const typedYaml = await yamlText(page);
    const typedTmp = H.path.join(d.home, 'typed.yaml');
    H.fs.writeFileSync(typedTmp, typedYaml);
    const tv = d.accordRaw('plan', 'validate', typedTmp);
    check(tv.code === 0, `accord plan validate accepts the typed plan written by the form ${tv.code === 0 ? '' : tv.stderr}`);
    await H.shot(page, 'a06b-typed-plan');

    await page.getByRole('tab', { name: 'Preview' }).click();
    await page.locator('.pv-details').waitFor();
    await page.getByRole('group', { name: 'Phases to skip in the preview' }).getByRole('button', { name: 'research', exact: true }).click();
    await page.waitForFunction(() => document.querySelector('.preview-summary')?.textContent.includes('Skipped: research'));
    const implDetail = page.locator('.pv-detail', { has: page.locator('.pv-detail-id', { hasText: /^implement$/ }) });
    await implDetail.locator('summary').click();
    const chainShown = await implDetail.locator('.pv-chain').first().textContent();
    check(chainShown.startsWith('consult design → consult the manager → fail') && chainShown.includes('passed over: consult research'), `the preview shows the effective chain after the skip (${chainShown})`);
    check((await implDetail.textContent()).includes('design → risk'), 'the preview lists the inputs');
    check((await implDetail.textContent()).includes('Checker fields') && (await implDetail.textContent()).includes('design → breaking'), 'checker defaults remain independent of author inputs');
    const verifierDetail = page.locator('.pv-detail', { has: page.locator('.pv-detail-id', { hasText: /^verify$/ }) });
    await verifierDetail.locator('summary').click();
    const verifierFields = await verifierDetail.textContent();
    check(verifierFields.includes('design → risk') && !verifierFields.includes('implement → head'), 'the default verifier preview excludes implementation fields');
    await H.shot(page, 'a06c-typed-preview');
    await page.getByRole('tab', { name: 'Flow' }).click();
    await page.locator('.flow-svg').waitFor();
    check((await page.locator('.flow-node').count()) === 4, 'the flow view draws the four phases');
    check((await page.locator('.flow-text-list li').nth(2).textContent()).includes('May consult design'), 'the flow view has a text version');
    await page.getByRole('tab', { name: 'YAML' }).click();
    await saveDialog(page, 'Typed plan from the form');
    check(d.json('plan', 'list').some((p) => p.name === 'typed-flow' && p.valid), 'the daemon lists the typed plan as valid');

    // ---------------------------------------------------- sign out
    section('sign out, wrong token, expired token');
    await page.getByRole('button', { name: 'Sign out' }).click();
    await page.getByRole('heading', { name: 'Sign in to the configuration editor' }).waitFor();
    check(await page.evaluate(() => sessionStorage.length === 0 && localStorage.length === 0 && !document.cookie), 'sign out clears sessionStorage (and nothing was in localStorage or cookies)');
    check((await page.locator('#main').textContent()).trim() === '' || (await page.locator('#app').isHidden()), 'the app content is hidden after sign out');
    await H.shot(page, 'a15-signed-out');
    await page.reload();
    await page.getByRole('heading', { name: 'Sign in to the configuration editor' }).waitFor();
    check(await page.evaluate(() => sessionStorage.length === 0), 'a reload after sign out stays signed out');

    let bad = await H.newPage(browser, { problems, allow: [/401/] });
    await bad.goto(d.base);
    await bad.getByLabel('User token').fill('not-the-token');
    await bad.getByRole('button', { name: 'Sign in' }).click();
    await bad.locator('.signin-error').waitFor();
    check((await bad.locator('.signin-error').textContent()).includes('not accepted'), 'a wrong token is explained');
    check(await bad.evaluate(() => sessionStorage.length === 0), 'a refused token is not kept');
    await H.shot(bad, 'a16-wrong-token');
    await bad.getByLabel('User token').fill(editorToken);
    await bad.getByRole('button', { name: 'Sign in' }).click();
    await bad.getByRole('heading', { name: 'Plans', level: 1 }).waitFor();
    check(true, 'the editor token then signs in');
    // (same tab, already signed in: a link with a bad token in its fragment)
    await bad.evaluate(() => { location.hash = '#token=also-wrong'; });
    await bad.getByRole('heading', { name: 'Sign in to the configuration editor' }).waitFor();
    await bad.waitForTimeout(500);
    check(!bad.url().includes('also-wrong'), 'a wrong token in the fragment is removed from the address bar too');
    check(await bad.locator('.signin-error').isVisible() && (await bad.locator('.signin-error').textContent()).trim().length > 0,
      'a bad-token link opened in a tab that is already signed in says why it returned to sign-in');
    await H.shot(bad, 'a16b-bad-token-link-while-signed-in');
    // a session whose token stops working returns to sign-in
    // (a fresh tab: after the bad-token case above the first tab is in an odd state)
    await bad.context().close();
    bad = await H.newPage(browser, { problems, allow: [/401/] });
    await bad.goto(link);
    await bad.getByRole('heading', { name: 'Plans', level: 1 }).waitFor();
    await bad.locator('.plan-card').first().waitFor();
    await H.until('the shell to stop re-rendering', () => bad.evaluate(() => {
      const a = document.querySelector('.nav-link[data-section="selector"]');
      const r = a && a.getBoundingClientRect();
      const key = r ? `${r.x},${r.y},${r.width},${r.height}` : '';
      const same = window.__navKey === key; window.__navKey = key; return same && !!key;
    }), 10000, 150);
    // Expire the session only after all initial navigation requests finished.
    await bad.route('**/ui/api/**', (route) => route.fulfill({ status: 401, contentType: 'application/json', body: '{"code":"unauthorized","message":"the token is not valid"}' }));
    await nav(bad, 'selector').click();
    await bad.locator('.signin-error').waitFor({ timeout: 8000 }).catch(async (e) => {
      console.log('DEBUG', bad.url(), await bad.evaluate(() => document.body.innerText.slice(0, 300) + ' | ss=' + sessionStorage.length));
      throw e;
    });
    check((await bad.locator('.signin-error').textContent()).includes('session ended'), 'an expired token returns to sign-in with an explanation');
    check(await bad.evaluate(() => sessionStorage.getItem('accord-ui-token') === null), 'the dead token is dropped');
    await H.shot(bad, 'a17-session-ended');

    // ----------------------------------------------- hygiene of the run
    section('hygiene');
    check((await H.cspViolations(page)).length === 0, 'no CSP violations');
    check((await H.cspViolations(bad)).length === 0, 'no CSP violations (second page)');
    check(problems.length === 0, `no console errors, failed or external requests${problems.length ? `: ${problems.slice(0, 5).join(' | ')}` : ''}`);
    check(!containsToken(d.log()), 'the daemon log contains neither credential');
    check(d.git('status', '--porcelain').trim() === '', 'the configuration repository is clean');
  } catch (e) {
    console.log(`  FAIL ${e.stack || e}`);
    H.check(false, 'the journey ran to the end');
  } finally {
    if (browser) await browser.close();
    if (d) d.stop();
  }
  process.exit(H.summary(`home ${d ? d.home : '-'}`));
})();
