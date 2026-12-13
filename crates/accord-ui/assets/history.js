// History: commits of the configuration repository, diffs, rollback.

import { api } from './api.js';
import { h, append, clear, button, toast, dialog, emptyState, errorState, shortId, relativeTime, absoluteTime, icon, nextId } from './dom.js';
import { pageHead, loading, navigate } from './app.js';

function firstLine(s) {
  return String(s || '').split('\n')[0];
}

function renderDiff(text) {
  const box = h('div', { class: 'diff' });
  if (!text.trim()) {
    box.append(h('p', { class: 'muted', text: 'No textual changes.' }));
    return box;
  }
  let file = null;
  let pre = null;
  let oldNo = 0;
  let newNo = 0;
  let inHunk = false;
  for (const line of text.replace(/\n$/, '').split('\n')) {
    if (line.startsWith('diff --git ')) {
      inHunk = false;
      const m = / b\/(.+)$/.exec(line);
      pre = h('div', { class: 'diff-lines', role: 'table', 'aria-label': m ? `Changes to ${m[1]}` : 'Changes' });
      file = h('section', { class: 'diff-file' }, h('h3', { class: 'diff-file-name mono', text: m ? m[1] : line }), pre);
      box.append(file);
      continue;
    }
    if (!pre) continue;
    // git's extended headers (index, new/deleted file mode, Binary files …).
    if (!inHunk && !line.startsWith('@@')) {
      if (line.startsWith('new file mode') || line === 'new file' || line === '--- /dev/null') file.querySelector('.diff-file-name').dataset.state = 'added';
      if (line.startsWith('deleted file mode') || line === '+++ /dev/null') file.querySelector('.diff-file-name').dataset.state = 'deleted';
      continue;
    }
    if (line.startsWith('\\ ')) continue;
    const hunk = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(line);
    if (hunk) {
      inHunk = true;
      oldNo = Number(hunk[1]);
      newNo = Number(hunk[2]);
      pre.append(h('div', { class: 'dl dl-hunk', role: 'row' },
        h('span', { class: 'dn', role: 'cell' }), h('span', { class: 'dn', role: 'cell' }), h('span', { class: 'dt', role: 'cell', text: line })));
      continue;
    }
    const kind = line[0] === '+' ? 'add' : line[0] === '-' ? 'del' : 'ctx';
    const a = kind === 'add' ? '' : String(oldNo || '');
    const b = kind === 'del' ? '' : String(newNo || '');
    if (kind !== 'add') oldNo += 1;
    if (kind !== 'del') newNo += 1;
    pre.append(h('div', { class: ['dl', `dl-${kind}`], role: 'row' },
      h('span', { class: 'dn', role: 'cell', text: a }),
      h('span', { class: 'dn', role: 'cell', text: b }),
      h('span', { class: 'dt', role: 'cell' },
        h('span', { class: 'dm', 'aria-label': kind === 'add' ? 'added' : kind === 'del' ? 'removed' : undefined, text: kind === 'add' ? '+' : kind === 'del' ? '−' : ' ' }),
        line.slice(1))));
  }
  return box;
}

export async function historyPage(main, params) {
  const file = params.get('file') || '';
  let selected = params.get('commit') || '';
  clear(main);
  main.append(loading());
  let commits; let all;
  try {
    [commits, all] = await Promise.all([api.history(file || undefined), file ? api.history() : null]);
    all = all || commits;
  } catch (e) {
    clear(main).append(pageHead('History', null), h('div', { class: 'page-body' }, errorState('Could not load the history', e, () => historyPage(main, params))));
    return {};
  }
  const files = [...new Set(all.flatMap((c) => c.files))].sort();
  const filterId = nextId('filter');
  const filter = h('select', { id: filterId, class: 'input select', on: { change: (e) => navigate(e.target.value ? `#/history?file=${encodeURIComponent(e.target.value)}` : '#/history') } },
    h('option', { value: '', text: 'All files' }),
    files.map((f) => h('option', { value: f, text: f, selected: f === file })));
  const head = pageHead('History', 'Every change to the configuration is a commit. Rolling back adds a new commit; history is never rewritten.',
    h('div', { class: 'filter' }, h('label', { class: 'field-label', for: filterId, text: 'File' }), filter));

  if (!commits.length) {
    clear(main).append(head, h('div', { class: 'page-body' }, emptyState('No commits yet', file ? `${file} has no history.` : 'Changes you save appear here.')));
    return {};
  }
  if (!selected || !commits.some((c) => c.id.startsWith(selected))) selected = commits[0].id;
  // The current version: of the file when filtered, else of the repository.
  const headId = file ? commits[0].id : all[0] && all[0].id;

  const list = h('ol', { class: 'commit-list', 'aria-label': 'Commits' });
  const pane = h('section', { class: 'detail-pane', 'aria-label': 'Commit' });
  const layout = h('div', { class: 'master-detail master-wide' }, h('nav', { class: 'master-pane', 'aria-label': 'Commit list' }, list), pane);

  const items = new Map();
  for (const c of commits) {
    const a = h('a', {
      class: 'commit', href: `#/history?${new URLSearchParams({ ...(file ? { file } : {}), commit: c.id }).toString()}`,
      on: { click: (e) => { e.preventDefault(); select(c.id, true); } },
    },
    h('span', { class: 'commit-msg', text: firstLine(c.message) }),
    h('span', { class: 'commit-meta' },
      h('span', { class: 'mono commit-id', text: shortId(c.id) }),
      h('span', { text: c.author }),
      h('time', { datetime: c.time, title: absoluteTime(c.time), text: relativeTime(c.time) })),
    h('span', { class: 'commit-files' }, c.files.slice(0, 3).map((f) => h('span', { class: 'file-chip mono', text: f })),
      c.files.length > 3 ? h('span', { class: 'file-chip', text: `+${c.files.length - 3}` }) : null),
    c.id === headId ? h('span', { class: 'badge badge-accent commit-current', text: 'Current' }) : null);
    items.set(c.id, a);
    list.append(h('li', {}, a));
  }

  let seq = 0;
  async function select(id, push) {
    selected = id;
    for (const [cid, el] of items) {
      if (cid === id) el.setAttribute('aria-current', 'true'); else el.removeAttribute('aria-current');
    }
    if (push) {
      const q = new URLSearchParams({ ...(file ? { file } : {}), commit: id }).toString();
      history.replaceState(null, '', `#/history?${q}`);
    }
    const c = commits.find((x) => x.id === id);
    const mine = ++seq;
    clear(pane).append(loading('Loading diff…'));
    let d;
    try {
      d = await api.diff(id, file || undefined);
    } catch (e) {
      if (mine === seq) clear(pane).append(errorState('Could not load the diff', e, () => select(id, false)));
      return;
    }
    if (mine !== seq) return;
    const isHead = id === headId;
    const rollBtn = button('Roll back to this version', () => rollback(c), {
      icon: 'undo', disabled: isHead, title: isHead ? 'This is the current version' : undefined,
    });
    append(clear(pane), [
      h('div', { class: 'detail-head' },
        h('div', { class: 'detail-title' },
          h('h2', { text: firstLine(c.message) }),
          h('p', { class: 'commit-meta' },
            h('span', { class: 'mono commit-id', text: shortId(c.id), title: c.id }),
            h('span', { text: c.author }),
            h('time', { datetime: c.time, text: absoluteTime(c.time) }))),
        h('div', { class: 'page-actions' }, rollBtn)),
      c.message.includes('\n') ? h('p', { class: 'commit-body', text: c.message.split('\n').slice(1).join('\n').trim() }) : null,
      renderDiff(d.diff)]);
  }

  async function rollback(c) {
    const when = absoluteTime(c.time);
    const label = `${shortId(c.id)} “${firstLine(c.message)}” (${when})`;
    let target;
    if (file) {
      const ok = await dialog({
        title: 'Roll back this file?',
        body: [
          h('p', {}, 'Restores ', h('code', { text: file }), ` to its content at commit ${label}.`),
          'Nothing else changes. The rollback is a new commit, so you can undo it the same way.',
        ],
        confirm: 'Roll back',
      });
      if (!ok) return;
      target = file;
    } else {
      const newer = all.slice(0, all.findIndex((x) => x.id === c.id));
      const changedSince = [...new Set(newer.flatMap((x) => x.files))].sort();
      const choices = c.files.map((f) => ({ value: `file:${f}`, label: `Only ${f}`, hint: `Restore this file to its content at ${shortId(c.id)}.` }));
      choices.push({
        value: 'repo',
        label: 'The whole repository',
        hint: changedSince.length ? `Every file returns to its state at ${shortId(c.id)}. Files changed since: ${changedSince.join(', ')}.` : 'Every file returns to its state at this commit.',
      });
      choices[0].checked = true;
      const choice = await dialog({
        title: 'Roll back to this version?',
        body: [`Choose what to restore to commit ${label}. The rollback is a new commit; history is kept.`],
        choices,
        confirm: 'Roll back',
      });
      if (!choice) return;
      target = choice === 'repo' ? null : choice.slice(5);
    }
    try {
      const r = await api.rollback(c.id, target);
      toast(`Rolled back · commit ${shortId(r.commit)}`, 'success');
      navigate(file ? `#/history?file=${encodeURIComponent(file)}&commit=${r.commit}` : `#/history?commit=${r.commit}`, { force: true });
    } catch (e) {
      toast(e.message, 'error');
    }
  }

  clear(main).append(head, layout);
  await select(commits.find((c) => c.id.startsWith(selected)).id, false);
  return {};
}

export { icon };
