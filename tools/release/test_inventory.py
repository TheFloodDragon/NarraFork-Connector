"""Offline tests. Every license, approval and binary made here is a test fixture only."""
import base64
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import inventory as m


TEXT = ('This is synthetic public test material for the inventory unit test only. '
        'It is deliberately not a grant of rights or a production license for any software.\n').encode()
TARGET = 'aarch64-linux-android'
VERSION = '1.0.0'


def sha(data):
    return hashlib.sha256(data).hexdigest()


class Fixtures(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(); self.addCleanup(temp.cleanup)
        self.base = Path(temp.name).resolve(); self.repo = self.base / 'repo'; self.input = self.base / 'approved' / 'android'
        self.repo.mkdir(); self.input.mkdir(parents=True)
        self.doc = self.put(self.input, 'legal/full.txt', TEXT)
        self.terms = [{'kind': 'license', 'path': 'legal/full.txt', 'sha256': m.digest(self.doc)}]
        self.facts = {'platform': 'android', 'sourceId': 'a' * 40, 'buildId': '1.1', 'version': VERSION,
                      'tools': {}, 'review': {}, 'locksSha256': {}}

    def put(self, root, rel, data):
        path = root / rel; path.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(data, dict):
            data = json.dumps(data).encode()
        elif isinstance(data, str):
            data = data.encode()
        path.write_bytes(data); return path

    def review(self, scope='distributed'):
        return {'license': 'LicenseRef-OnlyForInventoryTest', 'approval': m.APPROVAL[scope], 'texts': self.terms}

    def roles(self, platform):
        items = []
        for role, scope in m.PLATFORMS[platform][2].items():
            path = self.put(self.input, 'archives/' + role, role + '-fixture-payload')
            row = {'id': role, 'role': role, 'scope': scope, 'name': role, 'version': VERSION,
                   'source': 'https://downloads.flathub.org/' + role, 'artifact': {'path': 'archives/' + role, 'sha256': m.digest(path)},
                   **self.review(scope)}
            items.append(row)
        return items

    def crate(self, name='leaf'):
        tag = name + '-' + VERSION; src = self.base / 'registry/src/test' / tag
        files = {'Cargo.toml': b'[package]\nname="leaf"\nversion="1.0.0"\n', 'LICENSE': TEXT, 'NOTICE': b'Attribution to synthetic tests only.\n', 'src/lib.rs': b'// Only for tests\n'}
        archive = self.base / 'registry/cache/test' / (tag + '.crate'); archive.parent.mkdir(parents=True, exist_ok=True)
        with tarfile.open(archive, 'w:gz') as tf:
            for k, data in files.items():
                self.put(src, k, data)
                f = tarfile.TarInfo(tag + '/' + k); f.size = len(data); tf.addfile(f, io.BytesIO(data))
        return self.pkg(name, src / 'Cargo.toml', m.REGISTRY), m.digest(archive), src

    def pkg(self, n, manifest, source=None):
        return {'id': n, 'name': n, 'manifest_path': str(manifest), 'version': VERSION, 'source': source,
                'license': 'MIT' if source else None, 'targets': [{'kind': ['lib']}]}

    def metadata(self, pkgs, deps, ws=None):
        return {'workspace_root': str(ws or self.repo), 'workspace_members': ['connector-app'], 'packages': pkgs,
                'resolve': {'nodes': [{'id': name, 'deps': [{'pkg': child, 'dep_kinds': [{'kind': kind}]} for child, kind in edges]} for name, edges in deps.items()]}}

    def cargo_setup(self, source=m.REGISTRY):
        root = self.put(self.repo, m.PLATFORMS['android'][0], '[package]\nname="connector-app"\nversion="1.0.0"\n')
        self.put(self.repo, 'Cargo.toml', '[workspace]\nmembers=["crates/connector-app"]\n')
        self.put(self.repo, 'rust-toolchain.toml', '[toolchain]\nchannel="1.87.0"\n')
        leaf, archive_sha, src = self.crate(); leaf['source'] = source
        pkgs = [self.pkg('connector-app', root), leaf]; graph = self.metadata(pkgs, {'connector-app': [('leaf', None)], 'leaf': []})
        lock = f'version=4\n[[package]]\nname="connector-app"\nversion="{VERSION}"\n[[package]]\nname="leaf"\nversion="{VERSION}"\n'
        if source:
            lock += f'source="{source}"\nchecksum="{archive_sha}"\n'
        self.put(self.repo, 'Cargo.lock', lock)
        cat = {'firstPartyCargo': {m.PLATFORMS['android'][0]: 'connector-app'}, 'cargo': {
            'leaf@1.0.0': {'sha256': archive_sha, 'license': 'MIT', 'approval': 'redistribution-approved',
                          'archiveTexts': {'LICENSE': 'license', 'NOTICE': 'notice'}}}}
        a = m.argparse.Namespace(target=[TARGET], features=[], no_default_features=False, package='connector-app', manifest=m.PLATFORMS['android'][0], version=VERSION)
        return cat, graph, a, src

    def collect(self, cat, graph, args):
        calls = []
        def execute(cmd, cwd):
            calls.append(cmd)
            if cmd[0] == 'rustc':
                return 'release: 1.87.0\nhost: x86_64-unknown-linux-gnu'
            if cmd[1] == '--version':
                return 'cargo 1.87.0 (test)'
            return json.dumps(graph)
        inv = m.Inventory(self.facts)
        with patch.object(m, 'run', side_effect=execute):
            m.collect_rust(inv, cat, self.input, self.repo, 'android', args, self.facts['locksSha256'])
        return inv, calls

    def test_cargo_locked_target_host_hashes_and_complete_notices(self):
        cat, g, a, _ = self.cargo_setup(); a.features = ['a,b']; a.no_default_features = True
        inv, cmds = self.collect(cat, g, a)
        actual = [c for c in cmds if c[:2] == ['cargo', 'metadata']]
        self.assertEqual({c[c.index('--filter-platform') + 1] for c in actual}, {TARGET, 'x86_64-unknown-linux-gnu'})
        self.assertTrue(all('--locked' in c and '--no-default-features' in c and 'a,b' in c for c in actual))
        self.assertEqual(inv.items['cargo:leaf@1.0.0'].sha, cat['cargo']['leaf@1.0.0']['sha256'])
        self.assertIn('Cargo.lock', inv.facts['locksSha256'])
        docs = m.make_documents(inv, VERSION, '2026-01-01T00:00:00Z'); notices = docs[m.NAMES[0]]
        self.assertIn(TEXT.decode().strip(), notices); self.assertIn('Attribution to synthetic tests only.', notices)
        spdx = json.loads(docs[m.NAMES[1]]); cdx = json.loads(docs[m.NAMES[2]])
        self.assertEqual(spdx['packages'][0]['licenseConcluded'], 'NOASSERTION'); self.assertEqual(spdx['spdxVersion'], 'SPDX-2.3')
        self.assertEqual(cdx['specVersion'], '1.6'); self.assertEqual(len(cdx['dependencies']), len(spdx['packages']))
        self.assertEqual(docs, m.make_documents(inv, VERSION, '2026-01-01T00:00:00Z'))

    def test_build_graph_excludes_dev_and_uses_host_for_proc_macro(self):
        root = self.repo / m.PLATFORMS['android'][0]
        names = ('connector-app', 'shared', 'derive', 'hlib', 'tlib', 'dev-only', 'unrelated')
        pkgs = [self.pkg(n, root if n == 'connector-app' else self.repo / n / 'Cargo.toml') for n in names]
        pkgs[2]['targets'] = [{'kind': ['proc-macro']}]
        deps = {n: [] for n in names}; deps['connector-app'] = [('shared', None), ('derive', None), ('dev-only', 'dev')]
        deps['derive'] = [('tlib', None)]; target = self.metadata(pkgs, deps)
        deps['derive'] = [('hlib', None), ('shared', 'build')]; host = self.metadata(pkgs, deps)
        used, edges, root_id = m.rust_graph({TARGET: target, 'host': host}, root, 'connector-app', 'host')
        self.assertEqual(set(used), {'connector-app', 'shared', 'derive', 'hlib'}); self.assertFalse(used['shared'][1]); self.assertTrue(used['hlib'][1])
        self.assertIn(('derive', 'hlib', True), edges); self.assertEqual(root_id, 'connector-app')

    def test_local_git_or_replaced_source_not_assumed_to_be_first_party(self):
        cat, g, a, _ = self.cargo_setup('git+https://github.com/rust-lang/unreviewed')
        with self.assertRaisesRegex(m.Gate, 'unsupported/unreviewed'):
            self.collect(cat, g, a)
        g['packages'][1]['source'] = None
        fake = self.put(self.repo, 'vendor/leaf/Cargo.toml', 'unreviewed source'); g['packages'][1]['manifest_path'] = str(fake)
        self.put(self.repo, 'Cargo.lock', 'version=4\n[[package]]\nname="connector-app"\nversion="1.0.0"\n[[package]]\nname="leaf"\nversion="1.0.0"\n')
        cat['firstPartyCargo']['vendor/leaf/Cargo.toml'] = 'leaf'
        with self.assertRaisesRegex(m.Gate, 'path source'):
            self.collect(cat, g, a)

    def test_missing_review_wrong_archive_or_edited_unpack_fails(self):
        cat, g, a, src = self.cargo_setup(); row = cat['cargo']['leaf@1.0.0']
        with self.assertRaisesRegex(m.Gate, 'missing crates.io legal review'):
            self.collect({**cat, 'cargo': {}}, g, a)
        with self.assertRaisesRegex(m.Gate, 'locked archive'):
            self.collect({**cat, 'cargo': {'leaf@1.0.0': {**row, 'sha256': sha(b'other')}}}, g, a)
        with self.assertRaisesRegex(m.Gate, 'unresolved archive legal'):
            self.collect({**cat, 'cargo': {'leaf@1.0.0': {**row, 'archiveTexts': {'NOTICE': 'notice'}}}}, g, a)
        (src / 'src/lib.rs').write_bytes(b'different')
        with self.assertRaisesRegex(m.Gate, 'modified cached'):
            self.collect(cat, g, a)

    def test_unknown_placeholder_or_missing_redistribution_authorization_fails(self):
        for expression in ('NOASSERTION', 'UNLICENSED', 'FooLicense', 'MIT OR', 'MIT @ BSD-2-Clause', 'LicenseRef-unknown'):
            with self.subTest(expression=expression), self.assertRaises(m.Gate): m.expr(expression)
        self.assertEqual(m.expr('MIT/Apache-2.0'), 'MIT OR Apache-2.0')
        self.assertEqual(m.expr('Apache-2.0 / MIT'), 'Apache-2.0 OR MIT')
        public = 'https://go.microsoft.com/fwlink/p/?LinkId=2124703'
        self.assertEqual(m.url(public, 'origin'), public)
        for url in (public + '&token=x', 'https://user:mypassword@host.test/file', 'https://any.test/file?token=hidden'):
            with self.assertRaises(m.Gate): m.url(url, 'origin')
        with self.assertRaisesRegex(m.Gate, 'authorization'):
            m.accepted(self.review('build'), 'distributed', 'redistributable')
        with self.assertRaisesRegex(m.Gate, 'full redistribution'):
            m.legal(b'https://unused.test/' + b'a' * 130, 'main.txt', 'license')

    def test_independent_materials_are_not_optional(self):
        inv = m.Inventory(self.facts)
        with self.assertRaises(m.Gate): m.static_components(inv, {'components': []}, self.input, 'windows')
        rows = self.roles('windows'); rows = [r for r in rows if r['role'] != 'nsis-plugin']
        with self.assertRaisesRegex(m.Gate, 'nsis-plugin'):
            m.static_components(inv, {'components': rows}, self.input, 'windows')
        rows[0]['artifact']['sha256'] = sha(b'stale')
        with self.assertRaisesRegex(m.Gate, 'actual SHA-256'):
            m.static_components(m.Inventory(self.facts), {'components': rows}, self.input, 'windows')

    def test_failure_does_not_publish_output(self):
        a = m.argparse.Namespace(platform='android', input_root=str(self.input.parent), out=str(self.base / 'out'))
        with self.assertRaises(m.Gate): m.build(a, self.repo)
        self.assertFalse(Path(a.out).exists())
        out = self.base / 'fresh'; m.publish(out, {k: k for k in m.NAMES})
        with self.assertRaisesRegex(m.Gate, 'existing inventory'): m.publish(out, {k: 'changed' for k in m.NAMES})
        self.assertEqual((out / m.NAMES[1]).read_text(), m.NAMES[1])

    def test_path_and_json_duplicates_rejected(self):
        for path in ('../leak', 'C:/s', '/absolute', 'a' + chr(92) + 'file', 'a//file', 'a/./file', 'AUX.json', 'NUL'):
            with self.subTest(path=path), self.assertRaises(m.Gate): m.safe_rel(path)
        with self.assertRaises(m.Gate): m.jread(self.put(self.input, 'bad.json', '{"x":1,"x":2}'))
        mixed = self.put(self.input, 'sample.json5', "{/*comment */'url':'https://host.test/s//x', trailing:true,} //end")
        self.assertEqual(m.ohread(mixed), {'url': 'https://host.test/s//x', 'trailing': True})

    def test_maven_actual_files_companion_pin_and_graph(self):
        webkit = 'androidx.webkit:webkit:1.18.0'; other = 'com.vendor:lib:2.0'; gavs = [webkit, other, m.VERIFIER_GAV]
        files = ['webkit-1.18.0.aar', 'lib-2.0.jar', 'rustls-platform-verifier-0.2.0.aar']
        bases = ['https://dl.google.com/dl/android/maven2/androidx/webkit/webkit/1.18.0',
                 'https://repo.maven.apache.org/maven2/com/vendor/lib/2.0', m.VERIFIER_BASE]
        rows, reviews = [], {}; tools = {k: VERSION for k in ('gradle', 'jdk', 'android-sdk', 'android-build-tools', 'android-ndk', 'android-gradle-plugin', 'cmake')}
        for gav, fn, base in zip(gavs, files, bases):
            f = self.put(self.base / 'gradle-cache', fn, gav); h = m.digest(f)
            rows.append({'coordinate': gav, 'dependencies': [other] if gav == webkit else [], 'artifacts': [{'name': fn, 'path': str(f), 'usage': 'runtime', 'sha256': h}]})
            reviews[gav] = {'source': base, 'files': {fn: h}, **self.review()}
        payload = {'schemaVersion': 1, 'sourceId': self.facts['sourceId'], 'buildId': '1.1', 'project': ':app', 'configuration': 'releaseRuntimeClasspath',
                   'roots': [webkit, m.VERIFIER_GAV], 'components': rows, 'tools': tools, 'sdkLevels': {'min': 26, 'target': 36}}
        roles = {k: [('build', v)] for k, v in tools.items()}
        def run(doc=payload, catalog=reviews, test_pin=True):
            inv = m.Inventory(self.facts); inv.items[m.VERIFIER_CRATE] = m.Component(m.VERIFIER_CRATE, 'crate', '0.2.0', 's', 'eec689c0bc40ff2458a5977b6619cb718087084a18e02a131c599b62d05e1a5f')
            report = self.put(self.input, 'test-report.json', doc)
            with patch.object(m, 'VERIFIER_SHA', rows[2]['artifacts'][0]['sha256'] if test_pin else m.VERIFIER_SHA):
                m.android_components(inv, {'maven': catalog}, self.input, report, roles)
            return inv
        inv = run(); self.assertEqual(len(inv.items), 4); self.assertTrue(any(a == m.VERIFIER_CRATE and 'rustls' in b for a, b, _ in inv.edges))
        with self.assertRaisesRegex(m.Gate, 'unreviewed local Android AAR'): run(test_pin=False)
        with self.assertRaisesRegex(m.Gate, 'GAV set'): run(catalog={k: v for k, v in reviews.items() if k != other})
        with self.assertRaisesRegex(m.Gate, 'stale Gradle'): run({**payload, 'buildId': 'other-build'})
        with self.assertRaisesRegex(m.Gate, 'actual SHA-256'):
            self.put(self.base / 'gradle-cache', files[1], 'changed bytes'); run()

    def test_ohpm_local_files_registry_closure_integrity_and_full_terms(self):
        base = self.repo / 'apps/harmony'; local = 'entry/src/main/cpp/types/libnf_host'; lib = 'libnf_host.so'; ext = '@ohos/reviewed'; selector = ext + '@1.0.0'
        source = 'https://ohpm.openharmony.cn/ohpm/reviewed-1.0.0.har'; blob = b'only a test package'; path = self.put(self.input, 'har/pinned', blob)
        self.put(base, 'build-profile.json5', {'app': {'products': [{'name': 'default', 'runtimeOS': 'HarmonyOS', 'compileSdkVersion': '26.0.0', 'targetSdkVersion': '26.0.0', 'compatibleSdkVersion': '26.0.0'}]}, 'modules': [{'srcPath': './entry'}]})
        self.put(base, 'oh-package.json5', {'dependencies': {}}); self.put(base, 'hvigor/hvigor-config.json5', {'dependencies': {}})
        self.put(base, 'entry/oh-package.json5', {'dependencies': {lib: 'file:./src/main/cpp/types/libnf_host', ext: '^1.0.0'}})
        self.put(base, local + '/oh-package.json5', {'name': lib, 'version': VERSION})
        lock = {'lockfileVersion': 3, 'specifiers': {ext + '@^1.0.0': selector}, 'packages': {
            lib + '@file:' + local: {'name': lib, 'version': VERSION, 'registryType': 'local', 'resolved': local},
            selector: {'name': ext, 'version': VERSION, 'registryType': 'ohpm', 'resolved': source, 'integrity': 'sha512-' + base64.b64encode(hashlib.sha512(blob).digest()).decode()}}}
        review = {selector: {'source': source, 'artifact': {'path': 'har/pinned', 'sha256': m.digest(path)}, **self.review()}}
        cat = {'firstPartyOh': {'apps/harmony/' + local + '/oh-package.json5': lib}, 'ohpm': review}
        def run():
            inv = m.Inventory(self.facts); locks = {}; m.harmony_components(inv, cat, self.input, self.repo, {'harmony-sdk': [('build', '26.0.0.821')]}, locks); return inv, locks
        with self.assertRaisesRegex(m.Gate, 'oh-package-lock'): run()
        self.put(base, 'oh-package-lock.json5', lock); inv, locks = run(); self.assertEqual(len(inv.items), 2)
        self.assertEqual(inv.items['ohpm:' + selector].sha, sha(blob)); self.assertIn('apps/harmony/oh-package-lock.json5', locks)
        lock['packages'][selector]['integrity'] = 'sha512-' + base64.b64encode(bytes(64)).decode(); self.put(base, 'oh-package-lock.json5', lock)
        with self.assertRaisesRegex(m.Gate, 'integrity'): run()

    def test_separate_windows_target_catalog_and_packaging_policy(self):
        x64, arm = m.PLATFORMS['windows'][1], 'aarch64-pc-windows-msvc'; headers = {'targets': {x64: {'test': 64}, arm: {'test': 'arm'}}}
        self.assertEqual(m.target_catalog(headers, 'windows', [arm]), {'test': 'arm'})
        with self.assertRaises(m.Gate): m.target_catalog(headers, 'windows', [arm, x64])
        rows = self.roles('windows'); catalog = {'components': rows}; aux_name = '$PLUGINSDIR/System.dll'; by_role = {r['role']: r for r in rows}
        by_role['nsis-plugin']['member'] = aux_name
        by_role['webview2-loader']['member'] = 'WebView2Loader.dll'
        inv = m.Inventory(self.facts); roles = m.static_components(inv, catalog, self.input, 'windows')
        self.facts['review']['catalogSha256'] = sha(b'catalog'); files = {'schema_version': 1, 'kind': 'windows-arm64-standard', 'members': {aux_name: by_role['nsis-plugin']['artifact']['sha256']}}
        auxiliary = self.put(self.input, 'nsis-members.json', files); policy = {'target': 'windows-arm64', 'version': VERSION,
               'nsis_components': {'file': 'nsis-members.json', 'sha256': m.digest(auxiliary)}, 'inventory_sha256': sha(b'catalog')}
        files['members']['WebView2Loader.dll'] = by_role['webview2-loader']['artifact']['sha256']
        self.put(self.input, 'nsis-members.json', files); policy['nsis_components']['sha256'] = m.digest(auxiliary)
        baseline_file = self.put(self.input, 'baseline-members.json', {**files, 'kind': 'windows-arm64-baseline'})
        policy['baseline_nsis_components'] = {'file': baseline_file.name, 'sha256': m.digest(baseline_file)}
        for key, role, arch in [('runtime', 'webview2-redistributable', 'arm64'), ('bootstrapper', 'webview2-bootstrapper', 'any'),
                                ('loader', 'webview2-loader', 'arm64')]:
            r = by_role[role]; policy[key] = {'file': r['artifact']['path'], 'sha256': r['artifact']['sha256'], 'source_url': r['source'], 'arch': arch}
        policy['runtime']['version'] = by_role['webview2-redistributable']['version']
        def run():
            f = self.put(self.input, 'windows-arm64.json', policy)
            with patch.dict(os.environ, {'NF_POLICY_SHA256': m.digest(f)}), patch.object(m, 'run', return_value='cargo-tauri ' + VERSION):
                m.verify_windows(inv, catalog, self.input, arm, roles)
        run(); self.assertEqual(inv.items['external:webview2-redistributable'].delivery, 'offline-kit-only-runtime')
        files['members'][aux_name] = sha(b'other'); self.put(self.input, 'nsis-members.json', files); policy['nsis_components']['sha256'] = m.digest(auxiliary)
        with self.assertRaisesRegex(m.Gate, 'same DLL'): run()
        policy['runtime']['arch'] = 'x64'
        with self.assertRaisesRegex(m.Gate, 'architecture'): run()
        policy['runtime']['arch'] = 'arm64'; policy['runtime']['version'] = '0.0.0.0'
        with self.assertRaisesRegex(m.Gate, 'version'): run()

    @unittest.skipUnless(shutil.which('cargo') and shutil.which('rustc'), 'requires installed Rust; other tests mock resolver output')
    def test_real_cargo_metadata_locked_offline_in_temp_workspace(self):
        bin = shutil.which('cargo'); rust = subprocess.check_output(['rustc', '-vV'], text=True)
        version = next(line[9:] for line in rust.splitlines() if line.startswith('release: '))
        rel = m.PLATFORMS['android'][0]; self.put(self.repo, 'Cargo.toml', '[workspace]\nresolver="2"\nmembers=["crates/connector-app"]')
        self.put(self.repo, rel, '[package]\nname="connector-app"\nversion="1.0.0"\nedition="2021"'); self.put(self.repo, 'crates/connector-app/src/lib.rs', '// fixture\n')
        self.put(self.repo, 'rust-toolchain.toml', f'[toolchain]\nchannel="{version}"\n')
        subprocess.run([bin, 'generate-lockfile', '--offline'], cwd=self.repo, check=True, capture_output=True)
        a = m.argparse.Namespace(target=[TARGET], features=[], no_default_features=False, package='connector-app', manifest=rel, version=VERSION)
        inv = m.Inventory(self.facts)
        with patch.dict(os.environ, {'CARGO_NET_OFFLINE': 'true'}):
            m.collect_rust(inv, {'firstPartyCargo': {rel: 'connector-app'}, 'cargo': {}}, self.input, self.repo, 'android', a, {})
        self.assertEqual(set(inv.items), {'local:' + rel}); self.assertEqual(inv.facts['tools']['rustc'], version)


if __name__ == '__main__':
    unittest.main()
