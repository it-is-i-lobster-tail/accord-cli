#!/bin/sh
# Guest half of check-wsl.ps1. Keep private state, command output and Git trace in the guest.
set -eu
exec /usr/bin/python3 - "$@" <<'PY'
import contextlib, hashlib, json, os, platform, re, shutil, stat, subprocess, sys, time
from pathlib import Path


def require(condition):
    if not condition:
        raise ValueError('failed check')


def run(args, **kwargs):
    return subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=45, **kwargs)


def checked(args, **kwargs):
    proc = run(args, **kwargs)
    require(proc.returncode == 0)
    return proc.stdout.strip()


def check_phase(phase, distro, version, run_id, windows, restart, alternate_mount=None):
    global stage
    require(phase in ('prepare', 'resume', 'authorize', 'cleanup') and version in ('24.04', '26.04'))
    require(re.fullmatch('[a-f0-9]{32}', run_id) and restart in ('yes', 'no'))
    require(platform.machine() == 'x86_64' and os.environ.get('WSL_DISTRO_NAME') == distro)
    info = platform.freedesktop_os_release()
    require(info['ID'] == 'ubuntu' and info['VERSION_ID'] == version)
    kernel = platform.release()
    require(re.search(r'(?:^|[-_])wsl2(?:$|[-_.+])', kernel, re.I))
    parent = Path.home().resolve(strict=True)
    work = parent / ('.accord-wsl-check-' + run_id)
    marker = work / '.rehearsal'
    if phase == 'authorize' or (phase == 'prepare' and restart == 'yes'):
        stage = 'disposable_guest_marker'
        require(restart == 'yes')
        opt = parent / '.accord-wsl-disposable'
        meta = opt.lstat()
        require(stat.S_ISREG(meta.st_mode) and meta.st_uid == os.getuid() and meta.st_mode & 0o077 == 0)
        require(opt.read_text().strip() == distro)
    if phase == 'prepare':
        stage = 'linux_storage'
        require(checked(['/usr/bin/findmnt', '-n', '-o', 'FSTYPE', '-T', parent]) in ('ext4', 'xfs', 'btrfs'))
        work.mkdir(mode=0o700)
        marker.write_text(run_id)
    elif phase == 'cleanup' and not work.exists():
        return {'ok': True}
    require(work.is_dir() and not work.is_symlink() and work.stat().st_uid == os.getuid())
    require(not marker.is_symlink() and marker.is_file() and marker.read_text() == run_id)
    if phase == 'authorize':
        return {'ok': True}
    if phase == 'cleanup':
        shutil.rmtree(work)
        return {'ok': True}
    stage = 'installed_binaries'
    home, state, repo = work / 'home', work / 'data', work / 'repo'
    home.mkdir(exist_ok=True, mode=0o700)
    env = dict(HOME=str(home), PATH='/usr/local/bin:/usr/bin:/bin', LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_TERMINAL_PROMPT='0', WSL_DISTRO_NAME=distro)
    def command(*args):
        return checked(args, cwd=work, env=env)
    def bininfo(name):
        p = shutil.which(name, path=env['PATH'])
        require(p)
        with open(p, 'rb') as f:
            head = f.read(20)
            require(head[:6] == b'\x7fELF\x02\x01' and head[18:20] == b'\x3e\x00')
            f.seek(0)
            digest = hashlib.file_digest(f, 'sha256').hexdigest()
        version = command(p, '--version').split()
        require(len(version) == 2 and version[0] == name and re.fullmatch(r'\d+\.\d+\.\d+', version[1]))
        return p, {'version': version[1], 'sha256': digest}
    cli, a = bininfo('accord')
    daemon, d = bininfo('accordd')
    require(a['version'] == d['version'])
    git_version = command('git', '--version')
    require(re.fullmatch(r'git version [\w.()+-]+', git_version))
    result = dict(ok=True, os='ubuntu', version=version, architecture='amd64', kernel=kernel,
                  git=git_version, accord=a, accordd=d, checks=[])
    report = result['checks'].append
    def cli_json(*args):
        return json.loads(command(cli, '--home', state, *args))
    def reject(args, reason):
        r = run([cli, '--home', state, *args], env=env, cwd=work)
        require(r.returncode != 0 and reason in r.stderr)
    trace = work / 'git-trace'
    def git_calls():
        lines = [json.loads(line) for line in trace.read_text().splitlines()]
        return sum(e.get('worktree') == str(repo) or str(repo) in e.get('argv', []) for e in lines)
    @contextlib.contextmanager
    def service():
        endpoint = state / 'endpoint.json'
        proc = subprocess.Popen([daemon, '--home', state, '--no-scheduler', '--bind', '127.0.0.1:0'],
                                env={**env, 'GIT_TRACE2_EVENT': str(trace)}, cwd=work,
                                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            for _ in range(200):
                require(proc.poll() is None)
                if endpoint.is_file() and json.loads(endpoint.read_text()).get('pid') == proc.pid:
                    break
                time.sleep(.1)
            else:
                raise TimeoutError()
            status = cli_json('status')
            require(status['version'] == a['version'] and status['scheduler_on'] is False and status['running_jobs'] == 0)
            yield status['instance']
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(20)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
                    raise
            require(proc.returncode == 0)
    create = ['objective', 'create', '--title', 'WSL fixture', '--description', 'Disposable local check',
              '--repo', str(repo), '--plan', 'quick', '--criterion', 'Fixture accepted', '--request-id', run_id]
    receipt = work / 'objective-id'
    if phase == 'prepare':
        stage = 'windows_storage'
        win = Path(windows)
        require((win / '.rehearsal').read_text() == run_id)
        filesystem = command('findmnt', '-n', '-o', 'FSTYPE', '-T', win)
        require(filesystem in ('9p', 'drvfs'))
        for r in [win / 'repo', repo]:
            command('git', 'init', '-q', '-b', 'main', r)
        command('git', '-C', repo, '-c', 'user.name=WSL Fixture', '-c', 'user.email=test@accord.invalid',
                'commit', '-q', '--allow-empty', '-m', 'Disposable fixture')
        reject(['trust', 'grant', win / 'repo'], 'outside supported WSL Linux storage')
        report('mounted_windows_repo_refused')
        def mountinfo(path):
            return json.loads(command('findmnt', '--json', '-o', 'TARGET,FSTYPE', '-T', path))['filesystems'][0]
        mount = Path(mountinfo(win)['target'])
        if alternate_mount:
            alt = Path(alternate_mount)
            require(alt.is_absolute() and alt.resolve(strict=True) == alt and not re.fullmatch(r'/mnt/[A-Za-z]', str(alt)))
            target = alt / win.relative_to(mount)
            info = mountinfo(target)
            require(info['fstype'] in ('drvfs', '9p') and Path(info['target']) == alt)
            require((target / '.rehearsal').read_text() == run_id)
            reject(['trust', 'grant', target / 'repo'], 'outside supported WSL Linux storage')
            report('custom_windows_mount_refused')
        elif not re.fullmatch(r'/mnt/[A-Za-z]', str(mount)):
            report('custom_windows_mount_refused')
        command('git', 'init', '-q', '--separate-git-dir', win / 'linked-git', work / 'linked')
        reject(['trust', 'grant', work / 'linked'], 'outside supported WSL Linux storage')
        report('windows_linked_git_metadata_refused')
        trace.touch()
        stage = 'trust_before_execution'
        with service() as first:
            reject(create, 'accord trust grant')
            require(not cli_json('objective', 'list') and git_calls() == 0)
            require(cli_json('trust', 'grant', repo)['trusted'] is True)
            created = cli_json(*create)
            require(created['objective_id'].startswith('obj_') and git_calls() > 0)
            receipt.write_text(created['objective_id'])
            report('trust_before_git')
            report('create_with_explicit_approval')
        (work / 'first-instance').write_text(first)
    stage = 'resume_after_distro_restart' if phase == 'resume' else 'daemon_restart'
    with service() as instance:
        require(instance != (work / 'first-instance').read_text())
        replay = cli_json(*create)
        oid = receipt.read_text()
        require(replay['objective_id'] == oid and replay['receipt']['replayed'] is True)
        require([o['id'] for o in cli_json('objective', 'list')] == [oid])
        (work / 'first-instance').write_text(instance)
        if phase == 'resume' or restart == 'no':
            calls = git_calls()
            require(cli_json('trust', 'revoke', repo)['trusted'] is False)
            reject([*create[:-1], run_id + '-revoked'], 'accord trust grant')
            require(git_calls() == calls)
            report('revocation_before_git')
    report(stage)
    report('replayed_single_objective')
    return result


stage = 'guest_preflight'
try:
    os.umask(0o077)
    print(json.dumps(check_phase(*sys.argv[1:])))
except Exception:
    # Native command errors can contain account names, tokens or paths. Export only a fixed stage identifier.
    print(json.dumps({'ok': False, 'stage': stage}))
    sys.exit(1)
PY
