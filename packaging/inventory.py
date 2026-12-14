#!/usr/bin/env python3
"""Inventory the complete Cargo and browser lockfiles using available offline Cargo metadata."""
import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TARGETS = ('aarch64-apple-darwin', 'aarch64-unknown-linux-gnu', 'x86_64-unknown-linux-gnu')
BROWSER = 'crates/accord-ui/tests/browser/package-lock.json'


def cargo_metadata():
    known, errors = {}, {}
    for target in (None, *TARGETS):
        flags = ['--filter-platform', target] if target else []
        proc = subprocess.run(['cargo', 'metadata', '--format-version', '1', '--locked', '--offline', *flags],
                              cwd=ROOT, capture_output=True, text=True)
        if proc.returncode:
            errors[target or 'all-targets'] = proc.stderr.strip()
            continue
        for p in json.loads(proc.stdout)['packages']:
            entry = {'license': p.get('license')}
            if p.get('license_file'):
                license_file = Path(p['manifest_path']).parent / p['license_file']
                if license_file.is_file():
                    entry['license_file_sha256'] = hashlib.sha256(license_file.read_bytes()).hexdigest()
            known[(p['name'], p['version'], p['source'])] = entry
        if target is None:
            break
    return known, errors


def collect(locked, browser, known):
    cargo, npm, gaps = [], [], []
    for p in locked['package']:
        key = (p['name'], p['version'], p.get('source'))
        entry = {k: p[k] for k in ('name', 'version', 'source', 'checksum') if k in p}
        entry.update(known.get(key, {'license': None}))
        cargo.append(entry)
        if not entry['license'] and 'license_file_sha256' not in entry:
            gaps.append(f"cargo {p['name']} {p['version']}: license unavailable")
    for path, p in sorted(browser['packages'].items()):
        if not path:
            continue
        entry = {k: p[k] for k in ('version', 'license', 'resolved', 'integrity', 'optional', 'dev') if k in p}
        entry.update(name=p.get('name') or path.rsplit('node_modules/', 1)[-1], path=path)
        npm.append(entry)
        if not entry.get('license') or not entry.get('integrity'):
            gaps.append(f'browser {path}: missing license or integrity')
    return {'cargo': cargo, 'browser': npm, 'gaps': gaps}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--require-complete', action='store_true')
    a = parser.parse_args()
    try:
        import tomllib
    except ImportError:
        sys.exit('Accord inventory requires Python 3.11 or later for tomllib')
    locks = [(ROOT / name).read_bytes() for name in ['Cargo.lock', BROWSER]]
    known, errors = cargo_metadata()
    result = collect(tomllib.loads(locks[0].decode()), json.loads(locks[1]), known)
    result['lock_sha256'] = {name: hashlib.sha256(data).hexdigest() for name, data in zip(['Cargo.lock', BROWSER], locks)}
    result['metadata_errors'] = errors
    with a.out.open('x') as f:
        json.dump(result, f, indent=2, sort_keys=True)
        f.write('\n')
    print(f"{len(result['cargo'])} Cargo packages, {len(result['browser'])} browser packages, {len(result['gaps'])} licensing/integrity gaps, {len(errors)} metadata errors")
    if a.require_complete and (result['gaps'] or errors):
        sys.exit('Inventory incomplete; inspect gaps and metadata_errors')


if __name__ == '__main__':
    try:
        main()
    except (KeyError, OSError, ValueError) as exc:
        sys.exit(f'accord inventory: {exc}')
