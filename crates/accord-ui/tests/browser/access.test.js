// Keyboard, layout, dark mode and scale of the web editor, against a REAL
// accordd (no scheduler needed: nothing is run here).
//
//   cargo build -p accordd -p accord --bins
//   node crates/accord-ui/tests/browser/access.test.js [bin dir] [screenshot dir]
//
// Keyboard-only pass over the plan editor (every control reachable, visible
// focus, Esc/Tab/Enter), 900 and 1440 px wide in light and dark with no
// horizontal overflow or clipped text and readable contrast, a plan with 15
// agents and long instructions, and screenshots at deviceScaleFactor 2.
'use strict';

const { chromium } = require('playwright');
const H = require('./harness');
const { check, section } = H;

const nav = (page, s) => page.locator(`.nav-link[data-section="${s}"]`);

const FOCUSABLE = 'a[href],button,input,select,textarea,summary,[tabindex]';

/** Marks every visible, enabled, tabbable element and returns the count. */
async function markTabbable(page) {
  return page.evaluate((sel) => {
    const visible = (e) => {
      if (e.disabled || e.getAttribute('tabindex') === '-1' || e.type === 'hidden') return false;
      const r = e.getBoundingClientRect();
      const st = getComputedStyle(e);
      if (st.visibility === 'hidden' || st.display === 'none') return false;
      if (e.closest('details:not([open])') && e.tagName !== 'SUMMARY' && e.parentElement.tagName !== 'DETAILS') {
        const det = e.closest('details:not([open])');
        if (!(e.tagName === 'SUMMARY' && e.parentElement === det)) return false;
      }
      return r.width > 0 || r.height > 0 || e.type === 'checkbox' || e.type === 'radio';
    };
    let n = 0;
    const groups = new Set();
    for (const e of document.querySelectorAll('[data-kb]')) e.removeAttribute('data-kb');
    for (const e of document.querySelectorAll(sel)) {
      if (!visible(e)) continue;
      // A radio group is one Tab stop: its checked radio, else its first.
      if (e.type === 'radio') {
        const g = `${e.name}`;
        if (groups.has(g)) continue;
        const checked = [...document.getElementsByName(e.name)].find((r) => r.checked && visible(r));
        groups.add(g);
        if (checked && checked !== e) { checked.setAttribute('data-kb', String(n++)); continue; }
      }
      e.setAttribute('data-kb', String(n++));
    }
    return n;
  }, FOCUSABLE);
}

async function describe(page) {
  return page.evaluate(() => {
    const a = document.activeElement;
    if (!a || a === document.body) return null;
    return { kb: a.getAttribute('data-kb'), tag: a.tagName, label: (a.getAttribute('aria-label') || a.textContent || a.name || a.id || '').trim().slice(0, 40), type: a.type || '' };
  });
}

/** Does the element show a focus indicator? Pixel difference of a clip focused vs blurred. */
async function focusVisible(page) {
  const box = await page.evaluate(() => {
    const a = document.activeElement;
    // Switches and segmented controls draw focus on a sibling or ancestor.
    const host = (a.closest('label, .segmented, .switch, .toggle') || a);
    const r = host.getBoundingClientRect();
    const rr = a.getBoundingClientRect();
    const x = Math.min(r.left, rr.left); const y = Math.min(r.top, rr.top);
    const x2 = Math.max(r.right, rr.right); const y2 = Math.max(r.bottom, rr.bottom);
    return { x: x - 6, y: y - 6, width: x2 - x + 12, height: y2 - y + 12, inView: rr.bottom > 0 && rr.top < innerHeight };
  });
  if (!box.inView || box.width <= 0 || box.height <= 0) return true;
  const clip = { x: Math.max(0, box.x), y: Math.max(0, box.y), width: Math.min(box.width, 1400), height: Math.min(box.height, 300) };
  const a = await page.screenshot({ clip });
  await page.evaluate(() => document.activeElement.blur());
  const b = await page.screenshot({ clip });
  return !a.equals(b);
}

async function overflow(page) {
  return page.evaluate(() => {
    const out = [];
    const de = document.documentElement;
    if (de.scrollWidth > de.clientWidth + 1) out.push(`page scrolls horizontally: ${de.scrollWidth} > ${de.clientWidth}`);
    for (const e of document.querySelectorAll('body *')) {
      const st = getComputedStyle(e);
      if (st.display === 'none' || st.visibility === 'hidden') continue;
      const r = e.getBoundingClientRect();
      if (r.width === 0) continue;
      const isScroller = ['auto', 'scroll'].includes(st.overflowX);
      // Text clipped without an ellipsis or a scrollbar.
      if (!e.closest('.sr-only') && ['hidden', 'clip'].includes(st.overflowX) && e.scrollWidth > e.clientWidth + 1 && st.textOverflow !== 'ellipsis' && e.textContent.trim()) {
        out.push(`clipped: <${e.tagName.toLowerCase()} class="${e.className}"> "${e.textContent.trim().slice(0, 40)}" ${e.scrollWidth}>${e.clientWidth}`);
      }
      // A control sticking out of the viewport (not inside a scroller).
      if (!isScroller && r.right > innerWidth + 1 && !e.closest('.code-wrap, textarea, pre, .table-scroll, dialog')) {
        let p = e.parentElement; let inScroller = false;
        while (p) { const ps = getComputedStyle(p); if (['auto', 'scroll'].includes(ps.overflowX)) { inScroller = true; break; } p = p.parentElement; }
        if (!inScroller) out.push(`sticks out: <${e.tagName.toLowerCase()} class="${e.className}"> right=${Math.round(r.right)} > ${innerWidth}`);
      }
    }
    return out.slice(0, 12);
  });
}

/** Text elements whose colour on the effective background is below 4.5:1 (3:1 for large text). */
async function lowContrast(page) {
  return page.evaluate(() => {
    const parse = (c) => { const m = c.match(/rgba?\(([^)]+)\)/); if (!m) return null; const p = m[1].split(/[ ,/]+/).filter(Boolean).map(Number); return { r: p[0], g: p[1], b: p[2], a: p.length > 3 ? p[3] : 1 }; };
    const over = (f, b) => ({ r: f.r * f.a + b.r * (1 - f.a), g: f.g * f.a + b.g * (1 - f.a), b: f.b * f.a + b.b * (1 - f.a), a: 1 });
    const lum = (c) => { const f = (v) => { v /= 255; return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; }; return 0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b); };
    const bgOf = (e) => {
      const chain = [];
      for (let p = e; p; p = p.parentElement) { const c = parse(getComputedStyle(p).backgroundColor); if (c && c.a > 0) { chain.push(c); if (c.a >= 1) break; } }
      let acc = parse(getComputedStyle(document.documentElement).backgroundColor) || { r: 255, g: 255, b: 255, a: 1 };
      if (acc.a < 1) acc = { r: 255, g: 255, b: 255, a: 1 };
      for (const c of chain.reverse()) acc = over(c, acc);
      return acc;
    };
    const out = [];
    const seen = new Set();
    for (const e of document.querySelectorAll('body *')) {
      if (![...e.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim())) continue;
      const st = getComputedStyle(e);
      const r = e.getBoundingClientRect();
      if (st.display === 'none' || st.visibility === 'hidden' || r.width === 0 || r.bottom < 0 || r.top > innerHeight) continue;
      if (e.disabled || e.closest('[disabled]')) continue;
      const fg0 = parse(st.color); if (!fg0) continue;
      const bg = bgOf(e);
      const fg = over({ ...fg0, a: fg0.a * (parseFloat(st.opacity) || 1) }, bg);
      const l1 = lum(fg); const l2 = lum(bg);
      const ratio = (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
      const px = parseFloat(st.fontSize); const bold = parseInt(st.fontWeight, 10) >= 700;
      const need = px >= 24 || (px >= 18.66 && bold) ? 3 : 4.5;
      const key = `${e.tagName}.${e.className}|${st.color}|${Math.round(ratio * 10)}`;
      if (ratio < need && !seen.has(key)) { seen.add(key); out.push(`${ratio.toFixed(2)} (<${need}) <${e.tagName.toLowerCase()} class="${e.className}"> "${e.textContent.trim().slice(0, 30)}"`); }
    }
    return out.slice(0, 15);
  });
}

(async () => {
  const problems = [];
  let d = null;
  let browser = null;
  try {
    d = await H.startDaemon({ scheduler: false, fake: false });
    browser = await chromium.launch({ executablePath: process.env.E2E_CHROMIUM_PATH });
    console.log(`accordd at ${d.base}`);

    // A normal plan and a long one, through the CLI.
    const plan = (name, agents, kindRows) => ({
      version: 1, name, description: `Plan ${name} for the layout tests.`, use_when: 'Only in tests.', acceptance: 'evidence',
      agents, phases: kindRows,
    });
    const dir = H.fs.mkdtempSync(H.path.join(H.os.tmpdir(), 'accord-bt-files-'));
    const writePlan = (p) => { const f = H.path.join(dir, `${p.name}.yaml`); H.fs.writeFileSync(f, JSON.stringify(p)); return f; };
    const small = plan('layout-small', { author: { profile: 'claude', instructions: 'Keep edits small.' }, tester: { profile: 'claude' } },
      [{
        id: 'implement', kind: 'implement', agent: 'author',
        outputs: { summary_line: { type: 'str', max_len: 120 }, risk: { type: 'enum', values: ['low', 'high'] }, touched: { type: 'list', of: 'file-path', required: false } },
        check: { agent: 'tester', max_rounds: 2, on_no_accord: ['ask_human'] },
        human: { approve: 'when', when: [{ difficulty: ['large'] }, { output: { risk: 'high' } }] },
      }, {
        id: 'verify', kind: 'verify', agent: 'tester', inputs: ['criteria', 'implement.risk'],
        talk_to: [{ phase: 'implement', when: 'anytime', max: 2 }], on_no_accord: [{ consult: 'implement' }, 'ask_human'],
      }]);
    small.manager = { can: ['digest', 'rule_disputes'] };
    const long = (() => {
      const agents = {};
      const words = 'Keep every change minimal, explain each decision in the commit message, never reformat unrelated files, and report anything surprising to the user before continuing. ';
      for (let i = 1; i <= 15; i += 1) agents[`agent_number_${String(i).padStart(2, '0')}_with_a_long_name`] = { description: `Agent ${i} does a very specific piece of work.`, instructions: words.repeat(6), profile: i % 2 ? 'claude' : { default: 'claude', large: 'codex' }, tools: ['WebSearch', 'Read'] };
      const n = (i) => `agent_number_${String(i).padStart(2, '0')}_with_a_long_name`;
      const outs = (i) => ({
        [`summary_${i}`]: { type: 'str', max_len: 200, description: 'A one-line summary of what this phase decided, for the phases after it.' },
        [`level_${i}`]: { type: 'enum', values: ['low', 'medium', 'high', 'critical'] },
        [`count_${i}`]: { type: 'int', min: 0, max: 1000 },
        [`files_${i}`]: { type: 'list', of: 'file-path', max_items: 50, required: false },
      });
      const notes = [];
      const kinds = {};
      for (let k = 1; k <= 6; k += 1) {
        kinds[`note_kind_${k}`] = { description: `Custom document kind ${k}.`, produces: 'document', instructions: 'Write the note for the phases after this one.' };
        notes.push({ id: `note_${k}`, kind: `note_kind_${k}`, agent: n(8 + k), outputs: outs(k + 2), talk_to: [{ phase: k === 1 ? 'design' : `note_${k - 1}`, when: 'anytime', max: 2 }] });
      }
      const p = plan('layout-long', agents, [
        { id: 'research', kind: 'research', agent: n(1), optional: true, outputs: outs(1) },
        { id: 'design', kind: 'design', agent: n(2), outputs: outs(2), check: { agent: n(3), max_rounds: 2, on_no_accord: [{ consult: 'research' }, 'ask_human'] } },
        ...notes,
        { id: 'breakdown', kind: 'breakdown', agent: n(4), inputs: ['objective', 'design.level_2', 'note_6'] },
        { id: 'implement', kind: 'implement', agent: n(5), outputs: outs(9), check: { agent: n(6), max_rounds: 3, independent_provider: true }, talk_to: [{ phase: 'design', when: 'anytime', max: 3 }] },
        { id: 'integrate', kind: 'integrate', agent: n(7) },
        { id: 'verify', kind: 'verify', agent: n(8), on_no_accord: [{ consult: 'design' }, 'ask_human'], human: { approve: 'when', when: [{ difficulty: ['large'] }, { rounds_over: 1 }] } },
      ]);
      p.kinds = kinds;
      p.manager = { can: ['add_context', 'digest', { approve_phases: ['design'] }] };
      return p;
    })();
    for (const p of [small, long]) {
      const r = d.accordRaw('plan', 'save', writePlan(p));
      if (r.code !== 0) throw new Error(`could not save ${p.name}: ${r.stderr}${r.stdout}`);
    }
    d.accord('selector', 'save', (() => { const f = H.path.join(dir, 'selector.yaml'); H.fs.writeFileSync(f, JSON.stringify({ version: 1, mode: 'fixed', default_plan: 'layout-small', default_difficulty: 'medium' })); return f; })());
    d.accord('project', 'set', 'site', '--repo', d.repo('site'), '--plan', 'layout-small', '--notes', 'Notes for the site.');
    const head0 = d.git('rev-parse', 'HEAD').trim();

    // ------------------------------------------------------ keyboard pass
    section('keyboard-only pass over the plan editor');
    const page = await H.newPage(browser, { problems, scale: 1 });
    await page.goto(`${d.base}#token=${d.token}`);
    await page.getByRole('heading', { name: 'Plans', level: 1 }).waitFor();
    await page.goto(`${d.base}#/plans/layout-small`);
    await page.getByRole('heading', { name: 'layout-small', level: 1 }).waitFor();
    // Open every agent card so their controls are part of the pass.
    for (const s of await page.locator('.phase-details > summary, .agent-card > summary, .pgroup > summary').all()) {
      if (!(await s.evaluate((e) => e.parentElement.open))) await s.click();
    }
    await page.waitForTimeout(300);
    await page.evaluate(() => { window.scrollTo(0, 0); document.querySelector('.skip-link').focus(); });
    const total = await markTabbable(page);
    check(total > 40, `the editor has ${total} tabbable controls`);

    const reached = new Map();
    reached.set(await page.evaluate(() => document.activeElement.getAttribute('data-kb')), { tag: 'A', label: 'skip' });
    const noFocusRing = [];
    const order = [];
    let guard = 0;
    for (; guard < total + 40; guard += 1) {
      await page.keyboard.press('Tab');
      const f = await describe(page);
      if (!f) break;
      if (f.kb === null) { order.push(`unmarked ${f.tag} ${f.label}`); continue; }
      if (reached.has(f.kb)) { if (reached.size >= total) break; continue; }
      reached.set(f.kb, f);
      order.push(`${f.tag.toLowerCase()}:${f.label}`);
      if (!(await focusVisible(page))) { noFocusRing.push(`${f.tag} ${f.type} "${f.label}"`); }
      // The focus-visible probe blurs the element: put focus back for the next Tab.
      await page.evaluate((kb) => document.querySelector(`[data-kb="${kb}"]`).focus(), f.kb);
    }
    const missed = [];
    for (let i = 0; i < total; i += 1) if (!reached.has(String(i))) missed.push(i);
    const names = await page.evaluate((idx) => idx.map((i) => { const e = document.querySelector(`[data-kb="${i}"]`); return e ? `${e.tagName.toLowerCase()}:${(e.getAttribute('aria-label') || e.textContent || e.name || '').trim().slice(0, 30)}` : '?'; }), missed.slice(0, 15));
    check(missed.length === 0, `Tab reaches every control (${reached.size}/${total})${missed.length ? `; missed ${names.join(' | ')}` : ''}`);
    check(noFocusRing.length === 0, `every focused control shows a visible indicator${noFocusRing.length ? `; none for ${noFocusRing.slice(0, 8).join(' | ')}` : ''}`);
    check(order.length > 0 && order[0].startsWith('a:'), `the first stop after the skip link is a navigation link: ${order[0]}`);

    // Skip link.
    await page.evaluate(() => { document.activeElement.blur(); window.scrollTo(0, 0); });
    await page.reload();
    await page.getByRole('heading', { name: 'layout-small', level: 1 }).waitFor();
    await page.keyboard.press('Tab');
    check(await page.evaluate(() => document.activeElement.classList.contains('skip-link')), 'the first Tab stop on a fresh page is the skip link');
    await page.keyboard.press('Enter');
    check(await page.evaluate(() => document.activeElement.id === 'main' || !!document.activeElement.closest('#main')), 'Enter on the skip link focuses the main content');

    // YAML textarea: Tab indents, Esc then Tab leaves, Enter keeps the indent.
    section('YAML editor keys');
    const ta = page.getByRole('textbox', { name: 'YAML', exact: true });
    await ta.focus();
    await ta.press('Control+End');
    await page.keyboard.press('Enter');
    await page.keyboard.type('# note');
    await page.keyboard.press('Tab');
    check((await ta.inputValue()).endsWith('# note  '), 'Tab inserts two spaces in the YAML editor');
    await page.keyboard.press('Escape');
    await page.keyboard.press('Tab');
    check(await page.evaluate(() => document.activeElement.tagName !== 'TEXTAREA'), 'Esc then Tab moves focus out of the YAML editor');
    await ta.focus();
    await ta.press('Control+End');
    await page.keyboard.type('\n  key: v');
    await page.keyboard.press('Enter');
    await page.keyboard.type('x');
    check((await ta.inputValue()).endsWith('  key: v\n  x'), 'Enter keeps the indentation of the line');

    // Chip adder: Enter adds, Backspace removes.
    section('chip adders and dialogs');
    await page.context().close();
    const page2 = await H.newPage(browser, { problems, scale: 1 });
    await page2.goto(`${d.base}#token=${d.token}`);
    await page2.getByRole('heading', { name: 'Plans', level: 1 }).waitFor();
    await page2.goto(`${d.base}#/plans/layout-small`);
    await page2.getByRole('heading', { name: 'layout-small', level: 1 }).waitFor();
    await page2.locator('.agent-card > summary').first().click();
    const adder = page2.getByLabel('Add to Tools', { exact: true }).first();
    await adder.fill('Grep');
    await adder.press('Enter');
    await page2.locator('.chip', { hasText: 'Grep' }).first().waitFor();
    check(true, 'Enter in the tool adder adds a chip');
    check(await H.until('chip in YAML', async () => (await page2.getByRole('textbox', { name: 'YAML', exact: true }).inputValue()).includes('Grep'), 5000, 50).then(() => true), 'the chip is in the YAML');
    // Save dialog: Esc closes it without saving and focus returns to Save.
    await page2.getByRole('button', { name: 'Save', exact: true }).waitFor();
    await H.until('Save enabled', () => page2.evaluate(() => { const b = [...document.querySelectorAll('.page-actions button')].find((x) => x.textContent.trim() === 'Save'); return b && !b.disabled; }), 15000);
    await page2.getByRole('button', { name: 'Save', exact: true }).focus();
    await page2.keyboard.press('Enter');
    const dlg = page2.locator('dialog');
    await dlg.getByRole('heading', { name: 'Save changes' }).waitFor();
    check(await dlg.evaluate((e) => e.contains(document.activeElement)), 'focus moves into the save dialog');
    await page2.keyboard.press('Escape');
    await H.until('dialog closed', () => page2.evaluate(() => !document.querySelector('dialog[open]')), 5000);
    check(await page2.evaluate(() => document.activeElement && document.activeElement.textContent.trim() === 'Save'), 'Esc closes the dialog and focus returns to Save');
    check(d.git('rev-parse', 'HEAD').trim() === head0, 'Esc did not save anything');
    // Tab inside the dialog stays inside it.
    await page2.keyboard.press('Enter');
    await dlg.getByRole('heading', { name: 'Save changes' }).waitFor();
    let escaped = false;
    for (let i = 0; i < 8; i += 1) {
      await page2.keyboard.press('Tab');
      if (await page2.evaluate(() => document.activeElement !== document.body && !document.activeElement.closest('dialog'))) { escaped = true; break; }
    }
    check(!escaped, 'Tab stays inside the open dialog');
    await page2.keyboard.press('Escape');

    // ------------------------------------------------------ viewports
    const routes = [
      ['plans', '#/plans'], ['plan-small', '#/plans/layout-small'], ['plan-new', '#/plans/new'], ['selector', '#/selector'],
      ['projects', '#/projects'], ['project-edit', '#/projects/edit?name=site'], ['projects-file', '#/projects/file'], ['skills', '#/skills'], ['history', '#/history'],
    ];
    const reportedContrast = {};
    const perf = [];
    for (const scheme of ['light', 'dark']) {
      for (const width of [1440, 900]) {
        section(`${width}px, ${scheme}`);
        const p = await H.newPage(browser, { problems, scheme, width, height: width === 900 ? 1100 : 900, scale: 2 });
        await p.goto(`${d.base}#token=${d.token}`);
        await p.getByRole('heading', { name: 'Plans', level: 1 }).waitFor();
        let prev = '';
        for (const [name, hash] of routes) {
          await p.evaluate((h) => { location.hash = h; }, hash);
          if (prev === 'plan-new') {
            // An untouched New plan page still asks before it is left.
            const asked = await p.locator('dialog[open]').waitFor({ timeout: 1500 }).then(() => true, () => false);
            check(!asked, `${scheme}/${width}: leaving an untouched New plan page does not ask to discard changes`);
            if (asked) await p.locator('dialog[open]').getByRole('button', { name: 'Discard changes' }).click();
          }
          prev = name;
          await p.waitForFunction(() => !document.querySelector('.loading, .spinner') && document.querySelector('h1'), null, { timeout: 15000 });
          if (name.startsWith('plan')) {
            for (const s of await p.locator('.phase-details > summary, .agent-card > summary, .pgroup > summary').all()) { if (!(await s.evaluate((e) => e.parentElement.open))) await s.click(); }
            await p.waitForTimeout(200);
          }
          const ov = await overflow(p);
          check(ov.length === 0, `${name}: no horizontal overflow or clipped text${ov.length ? `: ${ov.join(' ;; ')}` : ''}`);
          const lc = await lowContrast(p);
          (reportedContrast[`${scheme}/${width}`] ||= []).push(...lc.map((x) => `${name}: ${x}`));
          if (width === 1440 || name === 'plan-small' || name === 'selector') await H.shot(p, `b-${scheme}-${width}-${name}`);
        }
        const csp = await H.cspViolations(p);
        check(csp.length === 0, `no CSP violation (${csp.join(', ')})`);
        await p.context().close();
      }
    }
    for (const [k, v] of Object.entries(reportedContrast)) {
      const uniq = [...new Set(v.map((s) => s.replace(/^[^:]+: /, '')))];
      check(uniq.length === 0, `contrast ${k}: ${uniq.length} text styles below the WCAG AA ratio${uniq.length ? `: ${uniq.slice(0, 6).join(' ;; ')}` : ''}`);
    }

    // ------------------------------------------------------ long plan
    section('a plan with 15 agents, long instructions and 12 phases with typed outputs');
    for (const width of [1440, 900]) {
      const p = await H.newPage(browser, { problems, width, height: 900, scale: 2 });
      await p.goto(`${d.base}#token=${d.token}`);
      await p.getByRole('heading', { name: 'Plans', level: 1 }).waitFor();
      const t0 = Date.now();
      await p.evaluate(() => { location.hash = '#/plans/layout-long'; });
      await p.getByRole('heading', { name: 'layout-long', level: 1 }).waitFor();
      await p.locator('.agent-card').nth(14).waitFor();
      const ms = Date.now() - t0;
      check(ms < 3000, `${width}px: 15 agents render in ${ms} ms`);
      check((await p.locator('.agent-card:not(.kind-card)').count()) === 15, `${width}px: all 15 agents are listed`);
      check((await p.locator('.phase-card').count()) === 12, `${width}px: all 12 phases are listed`);
      for (const s of await p.locator('.phase-details > summary, .agent-card > summary').all()) { if (!(await s.evaluate((e) => e.parentElement.open))) await s.click(); }
      // Open all 48 phase groups at once; time until they are all built.
      const t2 = Date.now();
      await p.evaluate(() => { for (const d of document.querySelectorAll('.pgroup')) d.open = true; });
      await H.until('every group to be built', () => p.evaluate(() => [...document.querySelectorAll('.pgroup')].every((d) => d.querySelector('.group-body'))), 5000, 20);
      const openMs = Date.now() - t2;
      check(openMs < 1500, `${width}px: all 48 phase groups open in ${openMs} ms`);
      perf.push(`${width}px: render ${ms} ms, open all groups ${openMs} ms`);
      // A form edit that rebuilds the whole form (add an output) with everything open.
      const t3 = Date.now();
      await p.locator('.phase-card').nth(11).getByRole('button', { name: 'Add output' }).click();
      await H.until('the new output', () => p.evaluate(() => document.querySelectorAll('.phase-card')[11].querySelectorAll('.out-row').length === 1), 5000, 20);
      const rebuildMs = Date.now() - t3;
      check(rebuildMs < 1500, `${width}px: a full form rebuild with every group open takes ${rebuildMs} ms`);
      perf.push(`${width}px: full rebuild ${rebuildMs} ms`);
      await p.locator('.phase-card').nth(11).getByRole('button', { name: 'Remove output field_1' }).click();
      const ov = await overflow(p);
      check(ov.length === 0, `${width}px, all agents open: no overflow or clipped text${ov.length ? `: ${ov.join(' ;; ')}` : ''}`);
      // The form scrolls to its end and Save stays reachable.
      await p.evaluate(() => { for (const e of document.querySelectorAll('*')) if (e.scrollHeight > e.clientHeight + 50 && ['auto', 'scroll'].includes(getComputedStyle(e).overflowY)) e.scrollTop = e.scrollHeight; window.scrollTo(0, document.body.scrollHeight); });
      const saveBox = await p.getByRole('button', { name: 'Save', exact: true }).boundingBox();
      check(saveBox && saveBox.y >= 0 && saveBox.y + saveBox.height <= 900, `${width}px: Save is still on screen after scrolling to the end`);
      await H.shot(p, `c-long-plan-end-${width}`);
      // Typing stays responsive: edit the last agent's description, the YAML follows.
      const last = p.locator('.agent-card').nth(14);
      const desc = last.getByLabel('Description', { exact: true });
      const t1 = Date.now();
      await desc.fill('edited at the end of a long plan');
      await H.until('YAML to follow the form', async () => (await p.getByRole('textbox', { name: 'YAML', exact: true }).inputValue()).includes('edited at the end'), 5000, 50);
      check(Date.now() - t1 < 2000, `${width}px: the YAML follows an edit in ${Date.now() - t1} ms`);
      perf.push(`${width}px: YAML follows an edit in ${Date.now() - t1} ms`);
      // The preview and the flow of the long plan.
      const t4 = Date.now();
      await p.getByRole('tab', { name: 'Preview' }).click();
      await p.locator('.pv-details').waitFor();
      perf.push(`${width}px: preview ${Date.now() - t4} ms`);
      const t5 = Date.now();
      await p.getByRole('tab', { name: 'Flow' }).click();
      await p.locator('.flow-svg').waitFor();
      check((await p.locator('.flow-node').count()) === 12, `${width}px: the flow draws all 12 phases`);
      perf.push(`${width}px: flow ${Date.now() - t5} ms`);
      const ovf = await overflow(p);
      check(ovf.length === 0, `${width}px, flow open: no overflow or clipped text${ovf.length ? `: ${ovf.join(' ;; ')}` : ''}`);
      await H.shot(p, `c-long-plan-flow-${width}`);
      await p.getByRole('tab', { name: 'YAML' }).click();
      await H.until('valid again', () => p.evaluate(() => { const b = [...document.querySelectorAll('.page-actions button')].find((x) => x.textContent.trim() === 'Save'); return b && !b.disabled; }), 15000);
      await p.evaluate(() => { for (const e of document.querySelectorAll('*')) if (e.scrollTop) e.scrollTop = 0; window.scrollTo(0, 0); });
      await H.shot(p, `c-long-plan-top-${width}`);
      await p.context().close();
    }

    // -------------------------------------------------------- hygiene
    console.log(`  perf: ${perf.join('; ')}`);
    section('hygiene');
    check(problems.length === 0, `no console errors, page errors, failed or external requests${problems.length ? `: ${problems.slice(0, 5).join(' | ')}` : ''}`);
    check(!d.log().includes(d.token), 'the daemon log never holds the token');
    check(d.git('status', '--porcelain').trim() === '', 'the configuration repository is clean');
    check(d.git('rev-parse', 'HEAD').trim() === head0, 'nothing was committed by the keyboard and layout pass');
  } catch (e) {
    H.check(false, `unexpected error: ${e.stack || e}`);
  } finally {
    if (browser) await browser.close().catch(() => {});
    if (d) d.stop();
  }
  process.exit(H.summary());
})();
