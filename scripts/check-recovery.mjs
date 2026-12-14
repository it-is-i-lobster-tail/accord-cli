// Exercise the release binaries with no workers, credentials or persistent home.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { parseArgs } from 'node:util';

const { values } = parseArgs({ options: { 'bin-dir': { type: 'string' } } });
const bin = resolve(values['bin-dir'] ?? join(process.env.CARGO_TARGET_DIR || 'target', 'release'));
const root = mkdtempSync(join(tmpdir(), 'accord-recovery-'));
const env = {
  HOME: root, PATH: process.env.PATH, ACCORD_LOG: 'warn',
  GIT_CONFIG_NOSYSTEM: '1', GIT_TERMINAL_PROMPT: '0',
};

function run(file, args, discard = false) {
  const result = spawnSync(file, args, {
    env, cwd: root, encoding: 'utf8', timeout: 60_000,
    stdio: ['ignore', discard ? 'ignore' : 'pipe', 'pipe'],
  });
  if (result.error) throw result.error;
  assert.equal(result.status, 0, result.stderr);
  return discard ? result.stderr : result.stdout;
}

function checkCredential(home, token, command, allowed) {
  const result = spawnSync(join(bin, 'accord'), ['--home', home, command], {
    env: { ...env, ACCORD_TOKEN: token }, cwd: root, encoding: 'utf8', timeout: 30_000,
  });
  if (result.error) throw result.error;
  assert.equal(result.status, allowed ? 0 : 1, `unexpected ${command} authorization result`);
  if (!allowed) assert.match(result.stderr, /unauthorized/i);
  assert(!result.stderr.includes(token) && !result.stdout.includes(token), 'credential leaked');
}

async function withDaemon(home, check) {
  const proc = spawn(join(bin, 'accordd'), [
    '--home', home, '--no-scheduler', '--bind', '127.0.0.1:0',
  ], { env, cwd: root, stdio: ['ignore', 'ignore', 'inherit'] });
  await once(proc, 'spawn');
  const exited = once(proc, 'exit');
  try {
    const deadline = Date.now() + 30_000;
    while (!existsSync(join(home, 'endpoint.json'))) {
      assert(proc.exitCode === null && !proc.signalCode, 'daemon exited during startup');
      assert(Date.now() < deadline, 'timed out waiting for the endpoint');
      await sleep(50);
    }
    const cli = (args, discard) => run(join(bin, 'accord'), ['--home', home, ...args], discard);
    JSON.parse(cli(['status']));
    check(cli);
  } finally {
    proc.kill('SIGTERM');
    const timer = setTimeout(() => proc.kill('SIGKILL'), 20_000);
    const [code, signal] = await exited;
    clearTimeout(timer);
    assert.equal(code, 0, `daemon shutdown failed (${signal || code})`);
  }
}

try {
  const repo = join(root, 'repo');
  const home = join(root, 'original');
  const backup = join(root, 'backup');
  const restored = join(root, 'restored');
  run('git', ['init', '-b', 'main', repo]);
  run('git', ['-C', repo, '-c', 'user.name=Test', '-c', 'user.email=test@example.com',
    'commit', '--allow-empty', '-m', 'fixture']);
  const create = ['objective', 'create', '--title', 'Recovery', '--description', 'Recovery check',
    '--repo', repo, '--plan', 'quick', '--criterion', 'One objective'];
  let request, objectives;
  function checkReplay(cli) {
    const replay = JSON.parse(cli([...create, '--request-id', request]));
    assert.equal(replay.request_id, request);
    assert.equal(replay.receipt.replayed, true);
    assert.equal(replay.objective_id, objectives[0].id);
    assert.deepEqual(JSON.parse(cli(['objective', 'list'])), objectives);
  }

  await withDaemon(home, cli => {
    const editor = new URL(cli(['ui']).trim()).hash.slice('#token='.length);
    assert(editor.startsWith('ui_'));
    checkCredential(home, editor, 'status', false);
    const { token } = JSON.parse(cli(['client', 'issue', 'rehearsal']));
    checkCredential(home, token, 'status', true);
    checkCredential(home, token, 'ui', false);
    cli(['client', 'revoke', 'rehearsal']);
    checkCredential(home, token, 'status', false);
    cli(['client', 'issue', 'excluded']);
    assert.throws(() => cli(create), /trust/i);
    assert.deepEqual(JSON.parse(cli(['objective', 'list'])), []);
    cli(['trust', 'grant', repo]);
    // Simulate losing stdout. Only the locally printed request ID survives.
    const stderr = cli(create, true);
    request = stderr.match(/^request_id: (\S+)$/m)?.[1];
    assert(request, 'missing request ID on stderr');
    objectives = JSON.parse(cli(['objective', 'list']));
    assert.equal(objectives.length, 1);
    assert.match(objectives[0].id, /^obj_/);
    checkReplay(cli);
    const file = join(root, 'note.txt');
    const content = 'recovery fixture';
    writeFileSync(file, content);
    cli(['artifact', 'put', file]);
    cli(['backup', backup]);
    assert(existsSync(join(backup, '.accord-complete')));
    for (const entry of ['client-tokens', 'trust', 'user.token', 'endpoint.json']) {
      assert(!existsSync(join(backup, entry)), `backup contains ${entry}`);
    }
    const hash = createHash('sha256').update(content).digest('hex');
    assert.equal(readFileSync(join(backup, 'artifacts', hash.slice(0, 2), hash), 'utf8'), content);
  });

  cpSync(backup, restored, { recursive: true });
  cpSync(join(home, 'config'), join(restored, 'config'), { recursive: true });
  await withDaemon(restored, checkReplay);
  console.log('Release check passed. One objective, matching artifact and replayed receipt after restore.');
} finally {
  rmSync(root, { recursive: true, force: true });
}
