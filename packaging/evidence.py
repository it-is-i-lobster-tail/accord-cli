#!/usr/bin/env python3
"""Prepare and validate offline release qualification records."""
import argparse
import hashlib
import json
import re
import sys
import tarfile
from pathlib import Path

ARTIFACTS = ('macos-pkg', 'amd64-deb', 'arm64-deb', 'source')
ROUTE_CHECKS = ('clean_install', 'paired_binaries', 'service_start_restart', 'trust_grant_refuse_revoke',
                'scripted_workflow', 'update', 'rollback', 'uninstall_data_preserved')
WSL_CHECKS = ('distro_selection', 'linux_storage', 'custom_windows_mount_refused',
              'linked_git_metadata_refused_on_windows', 'windows_shutdown_and_guest_restart')
HARNESSES = ('claude', 'codex', 'hermes')
HARNESS_CHECKS = ('local_manager', 'open_session_reconnect', 'private_reply_correct_session',
                  'concurrent_asks_isolated', 'lost_request_replay_one_receipt',
                  'fallback_status_and_questions', 'proactive_capability_probe')
WORKFLOW = ('claude_worker', 'codex_worker', 'observed_commit', 'scoped_file_and_network_access',
            'process_cleanup', 'human_decisions_and_receipt', 'spending_limit_and_billing')
VERIFIED = WORKFLOW + ('provider_independence', 'explicit_final_verification')
PAID_CHECKS = {'quick': WORKFLOW + ('owner_acceptance_without_verification_claim',),
               'standard': VERIFIED, 'full': VERIFIED}
SIGNING = {'macos-pkg': ('build_from_pinned_revision', 'both_binary_signatures', 'installer_signature', 'notarization_and_stapling',
                         'homebrew_cask_digest'),
           'amd64-deb': ('build_from_pinned_revision', 'signed_package_manifest', 'signed_apt_indexes'),
           'arm64-deb': ('build_from_pinned_revision', 'signed_package_manifest', 'signed_apt_indexes'),
           'source': ('git_commit_and_archive_digest',)}
BLOCKED = {'', 'pending', 'unknown', 'skipped', 'unavailable', 'n/a', 'todo', 'none'}


def need(condition, message):
    if not condition:
        raise ValueError(message)


def value(obj, key):
    text = obj.get(key)
    need(isinstance(text, str) and text.strip().lower() not in BLOCKED, f'missing {key}')
    return text.strip()


def exact(obj, keys, field):
    need(isinstance(obj, dict) and set(obj) == set(keys), f'{field} must have exactly {", ".join(keys)}')


def matrix():
    targets = [('macos', 'macos', ('26', '27'), ('arm64',))]
    for family in ('linux', 'wsl2'):
        for distro, versions in [('ubuntu', ('24.04', '26.04')), ('debian', ('12', '13'))]:
            targets.append((family, distro, versions, ('amd64', 'arm64')))
    for family, distro, versions, arches in targets:
        for version in versions:
            for arch in arches:
                env = f'{family}-{distro}-{version}-{arch}' if family != 'macos' else f'macos-{version}-{arch}'
                direct = 'macos-pkg' if family == 'macos' else f'{arch}-deb'
                channel = 'homebrew' if family == 'macos' else 'apt'
                for route, artifact in [('direct', direct), (channel, direct), ('source', 'source')]:
                    yield env + '/' + route, (family, distro, version, arch, artifact)


def reference():
    return {'path': '', 'sha256': ''}


def checks(names):
    return {name: {'status': 'pending', **reference()} for name in names}


def template(revision, version):
    need(re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', revision), 'supply a full lowercase Git commit ID')
    need(re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', version), 'supply the candidate version')
    routes = {}
    for route, (family, _, _, _, _) in matrix():
        row = {'revision': '', 'artifact_sha256': '', 'runner': '', 'runner_kind': '', 'system': '', 'distribution': '',
               'os_version': '', 'architecture': '', 'accord_version': '', 'accordd_version': '',
               'installed_sha256': {'accord': '', 'accordd': ''},
               'checks': checks(ROUTE_CHECKS + (WSL_CHECKS if family == 'wsl2' else ()))}
        if family == 'wsl2':
            row.update(windows_host='', windows_build='', wsl_generation='', wsl_version='', kernel='')
        routes[route] = row
    return {'format': 1, 'revision': revision, 'version': version, 'artifacts': {a: {**reference(), 'manifest': reference()} for a in ARTIFACTS},
            'routes': routes,
            'signing': {a: {'revision': '', 'artifact_sha256': '', 'checks': checks(names)} for a, names in SIGNING.items()},
            'harnesses': {h: {'revision': '', 'harness_version': '', 'transport': '', 'proactive': None,
                              'checks': checks(HARNESS_CHECKS)} for h in HARNESSES},
            'paid': {plan: {'revision': '', 'objective_id': '', 'accepted_report_id': '',
                            'checks': checks(names)} for plan, names in PAID_CHECKS.items()}}


class Files:
    """Hash files on first use. One transcript may support several observations."""
    def __init__(self, root):
        self.root = root
        self.digests = {}

    def verify(self, ref):
        rel, expected = Path(value(ref, 'path')), value(ref, 'sha256')
        need(re.fullmatch('[a-f0-9]{64}', expected), 'expected a lowercase SHA-256')
        need(rel.parts and not rel.is_absolute() and '..' not in rel.parts, f'unsafe evidence path {rel}')
        if rel not in self.digests:
            path = self.root
            for part in rel.parts:
                path = path / part
                need(not path.is_symlink(), f'symlink in {rel}')
            need(path.is_file() and path.stat().st_size > 0, f'missing or empty file {rel}')
            digest = hashlib.sha256()
            with path.open('rb') as source:
                for buf in iter(lambda: source.read(1 << 20), b''):
                    digest.update(buf)
            self.digests[rel] = digest.hexdigest()
        need(self.digests[rel] == expected, f'digest mismatch for {rel}')
        return expected


def observations(row, names, files):
    entries = row['checks']
    exact(entries, names, 'checks')
    for name in names:
        obs = entries[name]
        need(obs.get('status') == 'pass', f'{name} did not pass')
        try:
            files.verify(obs)
        except ValueError as e:
            raise ValueError(f'{name}: {e}') from e


def candidate(files, ref, artifact, revision, version):
    digest = files.verify(ref)
    files.verify(ref['manifest'])
    m = json.loads((files.root / ref['manifest']['path']).read_text(), object_pairs_hook=unique_pairs)
    path = files.root / ref['path']
    source = artifact == 'source'
    obj = m['source' if source else 'package']
    need(m['version'] == version and obj == {'name': path.name, 'sha256': digest, 'bytes': path.stat().st_size},
         f'{artifact} package manifest mismatch')
    if source:
        need(m.get('commit') == revision, 'source manifest commit mismatch')
        with tarfile.open(path, 'r|gz') as archive:
            first = archive.next()
            need(first and first.name == f'accord-{version}' and archive.pax_headers.get('comment') == revision,
                 'source archive commit or prefix mismatch')
        return digest, {}
    target = {'macos-pkg': 'aarch64-apple-darwin', 'amd64-deb': 'x86_64-unknown-linux-gnu',
              'arm64-deb': 'aarch64-unknown-linux-gnu'}[artifact]
    name = (f'accord-{version}-macos-arm64.pkg' if artifact == 'macos-pkg' else
            f"accord_{version}-1_{artifact.split('-')[0]}.deb")
    need(m['mode'] == 'release' and m['target'] == target and path.name == name, f'{artifact} is not a release package')
    exact(m['binaries'], ('accord', 'accordd'), 'packaged binaries')
    return digest, {name: b['sha256'] for name, b in m['binaries'].items()}


def validate(doc, root, revision):
    version = value(doc, 'version')
    expected = template(revision, version)
    need(doc.get('format') == 1 and doc.get('revision') == revision, 'wrong format or candidate revision')
    files = Files(root)
    for group in ('artifacts', 'routes', 'signing', 'harnesses', 'paid'):
        exact(doc.get(group), expected[group], group)
    candidates = {}
    for artifact in ARTIFACTS:
        try:
            candidates[artifact] = candidate(files, doc['artifacts'][artifact], artifact, revision, version)
        except (ValueError, tarfile.TarError) as error:
            raise ValueError(f'{artifact}: {error}') from error
    need(len({d for d, _ in candidates.values()}) == len(ARTIFACTS), 'candidate artifacts must be distinct')

    def record(group, name, artifact=None):
        row = doc[group][name]
        need(row.get('revision') == revision, f'{name} revision mismatch')
        if artifact:
            need(row.get('artifact_sha256') == candidates[artifact][0], f'{name} must use candidate {artifact}')
        return row

    for route, (family, distro, ver, arch, artifact) in matrix():
        row = record('routes', route, artifact)
        try:
            value(row, 'runner')
            allowed = ('wsl2_guest',) if family == 'wsl2' else ('physical', 'virtual_machine')
            need(row.get('runner_kind') in allowed, 'requires a clean supported host or guest')
            need(row.get('system') == family and row.get('distribution') == distro and row.get('architecture') == arch,
                 'runner system, distribution or architecture differs')
            need(re.fullmatch(re.escape(ver) + r'(?:\.[0-9]+)*', value(row, 'os_version')), 'wrong OS version')
            need(row.get('accord_version') == row.get('accordd_version') == version, 'binary versions differ')
            hashes = row['installed_sha256']
            exact(hashes, ('accord', 'accordd'), 'installed binary hashes')
            need(all(re.fullmatch(r'[0-9a-f]{64}', h) for h in hashes.values()) and hashes['accord'] != hashes['accordd'],
                 'invalid installed executable hashes')
            need(artifact == 'source' or hashes == candidates[artifact][1], 'installed binaries differ from package')
            if family == 'wsl2':
                need(row.get('windows_host') == 'Windows 11' and row.get('wsl_generation') == 2, 'requires Windows 11 WSL 2')
                need(re.fullmatch(r'[0-9]+(?:\.[0-9]+)*', value(row, 'windows_build')), 'missing Windows build')
                value(row, 'wsl_version')
                value(row, 'kernel')
            observations(row, ROUTE_CHECKS + (WSL_CHECKS if family == 'wsl2' else ()), files)
        except ValueError as e:
            raise ValueError(f'{route}: {e}') from e
    for artifact, names in SIGNING.items():
        observations(record('signing', artifact, artifact), names, files)
    for harness in HARNESSES:
        row = record('harnesses', harness)
        value(row, 'harness_version')
        value(row, 'transport')
        need(type(row.get('proactive')) is bool, f'{harness} must record measured proactive capability')
        additional = 'proactive_correct_session' if row['proactive'] else 'verified_polling_fallback'
        observations(row, HARNESS_CHECKS + (additional,), files)
    objective_ids, report_ids = set(), set()
    for plan in expected['paid']:
        row = record('paid', plan)
        objective = value(row, 'objective_id')
        report = value(row, 'accepted_report_id')
        need(objective not in objective_ids and report not in report_ids, 'paid plans need distinct objectives and reports')
        objective_ids.add(objective)
        report_ids.add(report)
        observations(row, PAID_CHECKS[plan], files)


def unique_pairs(pairs):
    result = {}
    for key, val in pairs:
        need(key not in result, f'duplicate JSON key {key}')
        result[key] = val
    return result


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cmds = cli.add_subparsers(dest='command', required=True)
    init = cmds.add_parser('init')
    init.add_argument('--version', required=True)
    for sub in [init, cmds.add_parser('check')]:
        sub.add_argument('--revision', required=True)
        sub.add_argument('record', type=Path)
    a = cli.parse_args()
    if a.command == 'init':
        doc = template(a.revision, a.version)
        with a.record.open('x') as dest:
            json.dump(doc, dest, indent=2)
            dest.write('\n')
    else:
        doc = json.loads(a.record.read_text(), object_pairs_hook=unique_pairs)
        validate(doc, a.record.resolve().parent, a.revision)
        print('Validated local evidence for 18 environments, 54 routes, signing, harness delivery and paid workflows.')


if __name__ == '__main__':
    try:
        main()
    except (AttributeError, KeyError, OSError, TypeError, ValueError, tarfile.TarError) as exc:
        sys.exit(f'accord evidence: {exc}')
