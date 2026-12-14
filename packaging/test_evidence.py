"""Synthetic, temporary fixtures for the evidence validator's acceptance and refusal paths."""
import hashlib
import io
import json
import tarfile
import tempfile
import unittest
from pathlib import Path

import evidence as e
import inventory

REV = 'a' * 40
VERSION = '0.1.0'


class QualificationTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.doc = e.template(REV, VERSION)

    def file(self, name, data):
        if isinstance(data, str):
            data = data.encode()
        (self.root / name).write_bytes(data)
        return {'path': name, 'sha256': hashlib.sha256(data).hexdigest()}

    def fill_fixture(self):
        # No real release is qualified by these records. They exist only in this test directory.
        proof = dict(status='pass', **self.file('fixture.log', 'synthetic test transcript'))
        hashes = {'accord': '1' * 64, 'accordd': '2' * 64}
        for artifact, name, target in [('macos-pkg', 'accord-0.1.0-macos-arm64.pkg', 'aarch64-apple-darwin'),
                                       ('arm64-deb', 'accord_0.1.0-1_arm64.deb', 'aarch64-unknown-linux-gnu'),
                                       ('amd64-deb', 'accord_0.1.0-1_amd64.deb', 'x86_64-unknown-linux-gnu'),
                                       ('source', 'accord-0.1.0-source.tar.gz', '')]:
            data = name.encode()
            if artifact == 'source':
                buf = io.BytesIO()
                with tarfile.open(fileobj=buf, mode='w:gz', pax_headers={'comment': REV}) as t:
                    entry = tarfile.TarInfo('accord-0.1.0')
                    entry.type = tarfile.DIRTYPE
                    t.addfile(entry)
                data = buf.getvalue()
            ref = self.file(name, data)
            blob = {'sha256': ref['sha256'], 'bytes': len(data), 'name': name}
            if artifact == 'source':
                manifest = {'version': VERSION, 'source': blob, 'commit': REV}
            else:
                manifest = {'version': VERSION, 'target': target, 'mode': 'release', 'package': blob,
                            'binaries': {k: {'sha256': v} for k, v in hashes.items()}}
            ref['manifest'] = self.file(artifact + '.json', json.dumps(manifest))
            self.doc['artifacts'][artifact] = ref
        for key, (family, distro, ver, arch, art) in e.matrix():
            row = self.doc['routes'][key]
            row.update(system=family, distribution=distro, os_version=ver, architecture=arch, runner='fixture',
                       runner_kind='wsl2_guest' if family == 'wsl2' else 'virtual_machine',
                       accord_version=VERSION, accordd_version=VERSION, installed_sha256=hashes.copy(),
                       artifact_sha256=self.doc['artifacts'][art]['sha256'])
            if family == 'wsl2':
                row.update(windows_host='Windows 11', windows_build='26100', wsl_generation=2,
                           wsl_version='2.4.1', kernel='6.6-fixture')
        for k, row in self.doc['signing'].items():
            row['artifact_sha256'] = self.doc['artifacts'][k]['sha256']
        for i, row in enumerate(self.doc['harnesses'].values()):
            row.update(harness_version='test version', transport='local stdio', proactive=bool(i))
            row['checks']['proactive_correct_session' if i else 'verified_polling_fallback'] = {}
        for plan, row in self.doc['paid'].items():
            row.update(objective_id='obj_' + plan, accepted_report_id='report_' + plan)
        for group in ('routes', 'signing', 'harnesses', 'paid'):
            for row in self.doc[group].values():
                row.update(revision=REV, checks={k: proof.copy() for k in row['checks']})

    def check(self):
        e.validate(self.doc, self.root, REV)

    def test_matrix_exact_and_initially_unqualified(self):
        matrix = dict(e.matrix())
        self.assertEqual(54, len(matrix))
        self.assertEqual(18, len({k.split('/')[0] for k in matrix}))
        self.assertEqual(24, sum(k.startswith('wsl2-') for k in matrix))
        self.assertEqual(2, sum(k.endswith('/homebrew') for k in matrix))
        with self.assertRaises(ValueError):
            self.check()
        with self.assertRaises(ValueError):
            e.template('abcdef', VERSION)

    def test_complete_synthetic_matrix_and_digest_tamper(self):
        self.fill_fixture()
        self.check()
        (self.root / 'fixture.log').write_text('changed')
        with self.assertRaisesRegex(ValueError, 'digest mismatch'):
            self.check()

    def test_revision_hash_environment_and_status_are_enforced(self):
        self.fill_fixture()
        row = self.doc['routes']['wsl2-debian-13-arm64/apt']
        for field, wrong in [('revision', 'b' * 40), ('artifact_sha256', self.doc['artifacts']['amd64-deb']['sha256']),
                             ('accord_version', '0.2.0'), ('runner_kind', 'container'), ('wsl_generation', 1),
                             ('windows_host', 'Linux'), ('kernel', 'unavailable')]:
            with self.subTest(field=field):
                previous, row[field] = row[field], wrong
                with self.assertRaises(ValueError):
                    self.check()
                row[field] = previous
        for group, key, check in [('routes', 'wsl2-debian-13-arm64/apt', 'custom_windows_mount_refused'),
                                  ('signing', 'macos-pkg', 'notarization_and_stapling'),
                                  ('harnesses', 'hermes', 'proactive_correct_session'),
                                  ('paid', 'quick', 'owner_acceptance_without_verification_claim'),
                                  ('paid', 'full', 'explicit_final_verification')]:
            with self.subTest(key=key):
                obs = self.doc[group][key]['checks'][check]
                obs['status'] = 'skipped'
                with self.assertRaisesRegex(ValueError, 'did not pass'):
                    self.check()
                obs['status'] = 'pass'

    def test_source_archive_revision_and_manifest_mode(self):
        self.fill_fixture()
        for artifact, changed, msg in [('source', {'commit': 'b' * 40}, 'commit mismatch'),
                                       ('amd64-deb', {'mode': 'local'}, 'release package')]:
            ref = self.doc['artifacts'][artifact]
            prior = ref['manifest']
            obj = json.loads((self.root / prior['path']).read_text())
            obj.update(changed)
            ref['manifest'] = self.file('modified.json', json.dumps(obj))
            with self.assertRaisesRegex(ValueError, msg):
                self.check()
            ref['manifest'] = prior

    def test_excludes_symlinks_parent_paths_and_missing_routes(self):
        self.fill_fixture()
        (self.root / 'link').symlink_to('fixture.log')
        ref = self.doc['paid']['quick']['checks']['claude_worker']
        for path in ('link', '../evidence'):
            ref['path'] = path
            with self.assertRaises(ValueError):
                self.check()
        del self.doc['routes']['macos-26-arm64/direct']
        with self.assertRaisesRegex(ValueError, 'routes must have exactly'):
            self.check()

    def test_inventory_preserves_unavailable_lock_entries(self):
        locked = {'package': [{'name': 'local', 'version': '1'}, {'name': 'other', 'version': '2', 'source': 'registry'}]}
        browser = {'packages': {'': {}, 'node_modules/@scope/example': {'version': '1', 'integrity': 'sha512-x'}}}
        result = inventory.collect(locked, browser, {('local', '1', None): {'license': 'MIT'}})
        self.assertEqual([r['name'] for r in result['cargo']], ['local', 'other'])
        self.assertEqual(result['browser'][0]['name'], '@scope/example')
        self.assertEqual(len(result['gaps']), 2)


if __name__ == '__main__':
    unittest.main()
