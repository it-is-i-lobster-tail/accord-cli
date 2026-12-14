#!/usr/bin/env python3
"""Run bounded local soak checks in a fresh directory. No provider accounts."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import time


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def record(event, **values):
    print(json.dumps(dict(at=int(time.time()), event=event, **values)), flush=True)


def load_trial(cli, create, root, home, start, stop):
    """Separate one-shot test. Race duplicate creates and then restore a larger history."""
    from concurrent.futures import ThreadPoolExecutor

    count, size, clients = 32, 2 << 20, 8
    history = root / 'bulk'

    def submit(i):
        return cli(*create[:-1], f'concurrent-{i}')

    def upload(i):
        path = root / f'upload-{i}'
        data = os.urandom(size)
        path.write_bytes(data)
        cli('artifact', 'put', path)
        return hashlib.sha256(data).hexdigest()

    with ThreadPoolExecutor(max_workers=clients) as pool:
        responses = list(pool.map(submit, [i for i in range(count) for _ in range(clients)]))
        hashes = list(pool.map(upload, range(count)))
    ids = set()
    for i in range(count):
        group = responses[i * clients:(i + 1) * clients]
        require(len({r['objective_id'] for r in group}) == 1, 'divergent receipts')
        require(sum(r['receipt'].get('replayed') is True for r in group) == clients - 1, 'unexpected replay count')
        ids.add(group[0]['objective_id'])
    require(len(ids) == count and len(cli('objective', 'list')) == count, 'wrong objective count')
    record('concurrency', requests=len(responses), clients=clients, objectives=len(ids))
    cli('backup', history)
    require((history / '.accord-complete').is_file(), 'missing backup marker')
    for digest in hashes:
        data = history / 'artifacts' / digest[:2] / digest
        require(hashlib.sha256(data.read_bytes()).hexdigest() == digest, 'damaged artifact')
    shutil.copytree(home / 'config', history / 'config')
    restored = start(history)
    try:
        require({o['id'] for o in cli('objective', 'list', state=history)} == ids, 'lost objective')
        for i in range(count):
            result = cli(*create[:-1], f'concurrent-{i}', state=history)
            require(result['receipt']['replayed'] and
                    result['objective_id'] == responses[i * clients]['objective_id'], 'lost receipt')
    finally:
        stop(restored)
    record('bulk_restore', replayed=count, verified_bytes=count * size)


def main(args):
    os.umask(0o077)
    root = args.workspace.resolve()
    root.mkdir(mode=0o700)
    home = root / 'Accord data'
    home.mkdir()
    repo = root / 'test repo'
    env = dict(HOME=str(root), PATH='/usr/bin:/bin:/usr/sbin:/sbin',
               GIT_CONFIG_NOSYSTEM='1', GIT_TERMINAL_PROMPT='0', ACCORD_LOG='warn')
    tools = args.bin_dir.resolve()
    fake = args.worker
    if fake:
        control = root / 'fixture.json'
        control.write_text(json.dumps({'questions': {'implement': [
            dict(title='Fixture decision', context='Pause here', recommendation='A', blocks='result')]}}))
        provider = dict(kind='script', binary=str(fake.resolve(strict=True)),
                        env={'ACCORD_FAKE_CONTROL': str(control)})
        (home / 'config.json').write_text(json.dumps({'providers': dict(claude=provider, codex=provider)}))

    def run(*cmd, key=None):
        return subprocess.run(cmd, cwd=root, env={**env, **({'ACCORD_TOKEN': key} if key else {})},
                              timeout=60, stdin=subprocess.DEVNULL, capture_output=True, text=True)

    def cli(*params, key=None, refuse=None, state=home):
        out = run(tools / 'accord', '--home', state, *params, key=key)
        if refuse:
            require(out.returncode == 1 and refuse in out.stderr.lower(), 'expected refusal: ' + params[0])
            return
        require(out.returncode == 0, f'{params[0]} exited {out.returncode}')
        return json.loads(out.stdout)

    def start(state):
        cmd = [tools / 'accordd', '--home', state, '--bind', '127.0.0.1:0']
        if not fake or state != home:
            cmd.append('--no-scheduler')
        with (root / 'daemon.log').open('ab') as log:
            child = subprocess.Popen(cmd, cwd=root, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log)
        try:
            endpoint = state / 'endpoint.json'
            for _ in range(300):
                require(child.poll() is None, 'daemon exited during startup')
                if endpoint.is_file() and json.loads(endpoint.read_text())['pid'] == child.pid:
                    return child
                time.sleep(.2)
            raise RuntimeError('startup timeout')
        except BaseException:
            stop(child)
            raise

    def stop(child, crash=False):
        child.kill() if crash else child.terminate()
        try:
            result = child.wait(timeout=25)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()
            raise
        require(result == (-9 if crash else 0), 'unexpected exit')

    for cmd in [('init', '-q', '-b', 'main', repo),
                ('-C', repo, '-c', 'user.name=QA', '-c', 'user.email=qa@accord.invalid',
                 'commit', '-q', '--allow-empty', '-m', 'base')]:
        require(run('git', *cmd).returncode == 0, 'fixture repository')
    create = ['objective', 'create', '--title', 'Fixture', '--description', 'Recovery',
              '--repo', repo, '--plan', 'quick', '--criterion', 'One receipt', '--request-id', 'exercise']
    record('starting', stop_at=args.until, scripted=bool(fake),
           binaries={name: hashlib.sha256((tools / name).read_bytes()).hexdigest() for name in ['accord', 'accordd']})
    daemon = start(home)
    try:
        cli(*create, refuse='trust')
        cli('trust', 'grant', repo)
        if args.load:
            load_trial(cli, create, root, home, start, stop)
            return
        obj = cli(*create)['objective_id']
        artifact = root / 'sample'
        artifact.write_bytes(os.urandom(4096))
        digest = hashlib.sha256(artifact.read_bytes()).hexdigest()
        cli('artifact', 'put', artifact)
        if fake:
            for _ in range(90):
                if 'Fixture decision' in json.dumps(cli('questions', obj)):
                    break
                time.sleep(1)
            else:
                raise RuntimeError('worker did not park')
        n, previous = 0, time.time()
        while time.time() < args.until:
            now = time.time()
            if n and n % 120 == 0:
                crash = n % 240 == 0
                stop(daemon, crash)
                daemon = start(home)
                record('restart', forced=crash)
            check = cli('status')
            require(check['scheduler_on'] == bool(fake), 'scheduler mismatch')
            if n % 5 == 0:
                replay = cli(*create)
                require(replay['receipt']['replayed'] and replay['objective_id'] == obj, 'wrong receipt')
                require(len(cli('objective', 'list')) == 1, 'duplicate objective')
                if fake:
                    require('Fixture decision' in json.dumps(cli('questions', obj)), 'lost parked question')
            if n % 30 == 0:
                token = cli('client', 'issue', 'probe')['token']
                cli('status', key=token)
                cli('client', 'revoke', 'probe')
                cli('status', key=token, refuse='unauthorized')
                history = root / 'history'
                cli('backup', history)
                require((history / '.accord-complete').exists(), 'unfinished backup')
                require((history / 'artifacts' / digest[:2] / digest).read_bytes() == artifact.read_bytes(),
                        'artifact mismatch')
                require(not any((history / name).exists() for name in ('client-tokens', 'trust', 'user.token')),
                        'private state in backup')
                shutil.copytree(home / 'config', history / 'config')
                copy = start(history)
                try:
                    result = cli(*create, state=history)
                    require(result['receipt']['replayed'] and result['objective_id'] == obj, 'restore mismatch')
                    require((home / 'user.token').read_bytes() != (history / 'user.token').read_bytes(), 'token reuse')
                finally:
                    stop(copy)
                shutil.rmtree(history)
                record('restored', cycle=n)
            record('healthy', cycle=n, gap_s=round(now - previous, 1),
                   elapsed_s=round(time.time() - now, 2), db_bytes=(home / 'accord.sqlite3').stat().st_size)
            previous, n = now, n + 1
            time.sleep(max(0, min(args.until, now + 60) - time.time()))
        require(n > 0, 'no checks completed')
    finally:
        stop(daemon)
    record('finished', cycles=n, stop_at=args.until)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--workspace', type=Path, required=True, help='new disposable directory')
    parser.add_argument('--bin-dir', type=Path, required=True)
    parser.add_argument('--worker', type=Path, help='trusted accord-fakeworker executable only')
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--until', type=int, help='stop at this Unix time')
    mode.add_argument('--load', action='store_true', help='one concurrent creation and 64 MiB restore test')
    try:
        options = parser.parse_args()
        if options.load and options.worker:
            parser.error('--load requires the scheduler to be disabled. Omit --worker.')
        main(options)
        if options.load:
            record('load_passed')
    except Exception as exc:
        record('failed', reason=str(exc) if isinstance(exc, RuntimeError) else type(exc).__name__)
        raise
