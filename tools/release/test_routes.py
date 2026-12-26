"""Public, offline tests. All source content below is synthetic, in a temporary bare Git repo."""
from contextlib import redirect_stderr, redirect_stdout
import copy
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

try:
    from . import routes as r
except ImportError:
    import routes as r


def invoke(args):
    out, err = io.StringIO(), io.StringIO()
    with redirect_stdout(out), redirect_stderr(err):
        code = r.main(args)
    return code, out.getvalue(), err.getvalue()


def page(path):
    # Grammar sample, intentionally no upstream imports, user data, or URL values.
    return f'export const Route = createFileRoute({path!r})({{}});\n'


def panel_source(*lines):
    return 'const narratorDockComponents: Record<string, Synthetic> = {\n' + '\n'.join(lines) + '\n};\n'


class SyntheticRepo(unittest.TestCase):
    @classmethod
    def git(cls, *args, data=None):
        env = {k: v for k, v in os.environ.items() if not k.upper().startswith('GIT_')}
        env.update(GIT_AUTHOR_NAME='Fixture', GIT_AUTHOR_EMAIL='fixture@example.invalid',
                   GIT_COMMITTER_NAME='Fixture', GIT_COMMITTER_EMAIL='fixture@example.invalid',
                   GIT_AUTHOR_DATE='2001-01-01T00:00:00Z', GIT_COMMITTER_DATE='2001-01-01T00:00:00Z',
                   GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', GIT_ALLOW_PROTOCOL='', GIT_TERMINAL_PROMPT='0')
        return subprocess.run(['git', '-C', str(cls.repo), *args], input=data, timeout=12,
                              env=env, capture_output=True, check=True).stdout.strip().decode('ascii')

    @classmethod
    def tree_object(cls, items):
        children = {}
        for path, body in items.items():
            if '/' not in path:
                children[path] = body
            else:
                stem, rest = path.split('/', 1)
                children.setdefault(stem, {})[rest] = body
        parts = []
        for name, value in sorted(children.items()):
            if type(value) is dict:
                mode, kind, oid = '040000', 'tree', cls.tree_object(value)
            else:
                mode, body = value if type(value) is tuple else ('100644', value)
                if body not in cls.blobs:
                    cls.blobs[body] = cls.git('hash-object', '-w', '--stdin', data=body.encode())
                kind, oid = 'blob', cls.blobs[body]
            parts.append(f'{mode} {kind} {oid}\t{name}\0')
        packed = ''.join(parts).encode()
        if packed not in cls.trees:
            cls.trees[packed] = cls.git('mktree', '-z', data=packed)
        return cls.trees[packed]

    @classmethod
    def commit(cls, files):
        return cls.git('commit-tree', cls.tree_object(files), '-m', 'synthetic local route fixture')

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.tmp.cleanup)
        cls.repo = Path(cls.tmp.name, 'synthetic.git')
        cls.repo.mkdir()
        cls.git('init', '--bare', '--object-format=sha1', '--template=')
        cls.blobs, cls.trees = {}, {}
        cls.base = {p: '// synthetic file\n' for p in r.ENTRIES}
        cls.base.update({r.DOCK: panel_source(' chat: SyntheticChat,', ' search: SyntheticSearch,'),
                         'frontend/vite.config.ts': "TanStackRouterVite({routesDirectory: './routes',});\n",
                         r.ROUTE_DIR + '__root.tsx': 'export const Route = createRootRoute({});\n',
                         r.ROUTE_DIR + 'index.tsx': page('/'),
                         r.ROUTE_DIR + 'settings.tsx': page('/settings'),
                         r.ROUTE_DIR + 'settings/index.tsx': page('/settings/'),
                         r.ROUTE_DIR + 'projects/$privateThing.teams.$privateMember.tsx': page('/projects/$privateThing/teams/$privateMember'),
                         r.ROUTE_DIR + 'settings/proxy.test.tsx': "import { describe } from 'bun:test';\ndescribe('synthetic', () => {});\n"})
        cls.base_commit = cls.commit(cls.base)
        cls.catalog = r.scan(cls.repo, 'A', cls.base_commit)

    def test_fixed_commit_layout_params_and_cold_rebuild(self):
        doc = self.catalog
        self.assertEqual(doc['uncertainties'], [])
        self.assertEqual(doc['upstream_commit'], self.base_commit)
        self.assertEqual(doc['runtime_discovery'], 'required')
        self.assertEqual([x['template'] for x in doc['routes'] if x['kind'] == 'route'],
                         ['/projects/:param/teams/:param', '/', '/settings'])
        self.assertTrue(all(x['observed'] == 'unmeasured' for x in doc['routes']))
        self.assertNotIn('private', r.canonical(doc).decode().lower())
        self.assertEqual(r.canonical(doc), r.canonical(r.scan(self.repo, 'A', self.base_commit)))

    def test_nf_011_settings_projects_and_artifacts_have_reviewed_names(self):
        files = self.base.copy()
        for route in ('artifacts', 'shared/artifacts/$shareId', 'projects/$projectId_/knowledge',
                      'projects/$projectId_/settings', 'settings/account', 'settings/address',
                      'settings/conversation', 'settings/data', 'settings/environment',
                      'settings/general', 'settings/maintenance'):
            files[r.ROUTE_DIR + route + '.tsx'] = page('/' + route)
        doc = r.scan(self.repo, 'A', self.commit(files))
        self.assertEqual(doc['uncertainties'], [])
        added = r.reviewed_diff(self.catalog, doc)['added_ids']
        self.assertEqual(len(added), 11)
        self.assertIn('r-settings.account', added)
        self.assertIn('r-projects.arg.settings', added)
        self.assertIn('r-shared.artifacts.arg', added)

    def test_source_modification_changes_fingerprint_even_for_identical_rows(self):
        files = self.base | {'frontend/App.tsx': 'changed synthetic source only\n'}
        doc = r.scan(self.repo, 'A', self.commit(files))
        self.assertEqual(doc['routes'], self.catalog['routes'])
        self.assertNotEqual(doc['entry_fingerprint'], self.catalog['entry_fingerprint'])
        self.assertEqual(r.scan(self.repo, 'A', self.base_commit), self.catalog)

    def test_unknown_entries_redacted_and_runtime_panels_not_inferred(self):
        secret = 'syntheticNeverPublish'
        files = self.base | {
            r.ROUTE_DIR + secret + '.tsx': page('/' + secret),
            r.ROUTE_DIR + 'login.tsx': page('/login?' + secret + '=1'),
            r.ROUTE_DIR + 'search.tsx': 'export const Route = createFileRoute(computedName)({});',
            r.ROUTE_DIR + 'knowledge/route.tsx': 'export const Route = createFileRoute("/unmatched")({});',
            r.ROUTE_DIR + 'shared.narrators.$a.tsx': page('/shared/narrators/$a'),
            r.ROUTE_DIR + 'shared.narrators.$b.tsx': page('/shared/narrators/$b'),
            r.ROUTE_DIR + 'settings/proxy.test.tsx': page('/settings/proxy/test'),
            r.ROUTE_DIR + 'devices.tsx': ('120000', secret),
            r.DOCK: panel_source(' chat: Example,', ' newunknown: Other,', ' ...runtimePanels,', ' chat: Again,'),
            r.REMOTE_ENTRIES[0]: 'synthetic',
        }
        doc = r.scan(self.repo, 'B', self.commit(files))
        self.assertEqual({x['code']: x['count'] for x in doc['uncertainties']}, {
            'route-vocabulary': 1, 'route-declaration': 4, 'route-ambiguous': 1, 'entry-type': 1,
            'panel-entry': 2, 'panel-vocabulary': 1, 'remote-entry-incomplete': 1})
        public = r.canonical(doc).decode()
        for word in (secret, 'newunknown', 'unmatched', 'runtimePanels', '?', '$a', '$b', 'computedName'):
            self.assertNotIn(word, public)
        self.assertNotIn('h-remote-entry', public)
        self.assertIn('p-chat', public)

    def test_missing_root_config_dynamic_and_entry_bounds_are_not_success(self):
        files = self.base.copy()
        del files[r.ENTRIES[0]], files[r.ROUTE_DIR + '__root.tsx'], files[r.ROUTE_DIR + 'index.tsx']
        files['frontend/vite.config.ts'] = 'TanStackRouterVite({routesDirectory: compute()});'
        files[r.DOCK] = 'register(computedPlugins);'
        files[r.ROUTE_DIR + 'about.tsx'] = 'x' * (r.MAX_BLOB + 1)
        files.update({k: 'synthetic remote entry\n' for k in r.REMOTE_ENTRIES})
        doc = r.scan(self.repo, 'B', self.commit(files))
        reasons = {x['code'] for x in doc['uncertainties']}
        self.assertEqual(reasons, {'entry-missing', 'route-root-missing', 'route-tree-empty',
                                   'route-build-config', 'panel-registry', 'entry-size'})
        self.assertIn('h-remote-entry', [x['id'] for x in doc['routes']])
        self.assertEqual(r.validate(doc, 'B', doc['upstream_commit']), doc)

    def test_cli_rebuild_without_moving_checkout_or_trusting_edited_lock(self):
        digest = r.sha(r.canonical(self.catalog))
        with tempfile.TemporaryDirectory() as lock, tempfile.TemporaryDirectory() as export, \
                patch.dict(r.COMMITS, A=self.base_commit), patch.dict(r.LOCK_SHA256, A=digest), \
                patch.object(r, 'LOCK_DIR', Path(lock)):
            stored = Path(lock, 'inventory-A.json')
            stored.write_bytes(r.canonical(self.catalog))
            args = ['rebuild', '--repo', str(self.repo), '--instance', 'A']
            self.assertEqual(invoke(args)[0], 0)
            self.assertEqual(invoke(args + ['--export-dir', export])[0], 0)
            self.assertEqual(Path(export, stored.name).read_bytes(), stored.read_bytes())
            self.assertNotEqual(invoke(args + ['--export-dir', export])[0], 0)
            self.assertNotEqual(invoke(args + ['--export-dir', str(self.repo)])[0], 0)
            stored.write_bytes(b'{}\n')
            self.assertNotEqual(invoke(args)[0], 0)
            stored.unlink()
            self.assertNotEqual(invoke(args)[0], 0)


class PublicLocks(unittest.TestCase):
    def test_offline_both_different_and_runtime_unmeasured(self):
        with patch.object(subprocess, 'Popen', side_effect=AssertionError('offline check tried to run Git')):
            self.assertEqual(invoke(['check'])[0], 0)
            self.assertEqual(invoke(['diff', '--inventory-dir', str(r.LOCK_DIR)])[0], 0)
            docs = {k: r.validate_locked(r.LOCK_DIR / ('inventory-' + k + '.json'), k, c) for k, c in r.COMMITS.items()}
        self.assertNotEqual(docs['A']['entry_fingerprint'], docs['B']['entry_fingerprint'])
        for k, counts in [('A', (84, 16, 12, 36)), ('B', (91, 18, 13, 36))]:
            rows = docs[k]['routes']
            self.assertEqual(tuple(sum(x['kind'] == t for x in rows) for t in ('route', 'panel', 'host', 'action')), counts)
            self.assertFalse(docs[k]['uncertainties'])
            self.assertTrue(all(x['observed'] == 'unmeasured' for x in rows))

    def test_exchanged_missing_or_tampered_inputs_are_blocked_without_git(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = r.LOCK_DIR / 'inventory-A.json'
            dest = Path(tmp, 'inventory-A.json')
            args = ['check', '--instance', 'A', '--inventory-dir', tmp]
            self.assertNotEqual(invoke(args)[0], 0)
            for data in ((r.LOCK_DIR / 'inventory-B.json').read_bytes(), src.read_bytes().replace(b'\n', b'\r\n'),
                         b'{}', b'{' * (r.MAX_LOCK + 1)):
                dest.write_bytes(data)
                self.assertNotEqual(invoke(args)[0], 0)
            dest.write_bytes(src.read_bytes())
            with self.assertRaises(ValueError):
                r.validate_locked(dest, 'A', r.COMMITS['B'])
            with self.assertRaises(ValueError):
                r.validate_locked(dest, 'B', r.COMMITS['B'])
            self.assertNotEqual(invoke(['check', '--inventory-dir', tmp])[0], 0)

    def test_difference_identifies_missing_and_changed_without_echoing_unknown_rows(self):
        doc = r.validate_locked(r.LOCK_DIR / 'inventory-A.json', 'A', r.COMMITS['A'])
        candidate = copy.deepcopy(doc)
        victim = candidate['routes'].pop(0)['id']
        changed = candidate['routes'][0]
        changed['observed'] = 'synthetic-private-observation'
        extra = r.row('route', '/devices/about')
        candidate['routes'].extend([extra, {'id': 'synthetic-private-name', 'kind': 'route', 'template': '/synthetic-private-name'}])
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp, 'inventory-A.json')
            args = ['diff', '--instance', 'A', '--inventory-dir', tmp]
            p.write_bytes(r.canonical(candidate))
            code, out, err = invoke(args)
            self.assertNotEqual(code, 0)
            self.assertNotIn('synthetic-private', out + err)
            diff = json.loads(out)
            self.assertEqual(diff['missing_ids'], [victim])
            self.assertEqual(diff['changed_ids'], [changed['id']])
            self.assertEqual(diff['added_ids'], [extra['id']])
            self.assertEqual(diff['unknown_rows'], 1)
            self.assertFalse(diff['byte_match'])
            p.write_bytes(b'{"routes":[],"routes":[]}')
            self.assertNotEqual(invoke(args)[0], 0)
        with self.assertRaises(ValueError):
            r.validate(candidate, 'A', r.COMMITS['A'])

    def test_independent_hash_does_not_replace_semantic_validation(self):
        doc = r.validate_locked(r.LOCK_DIR / 'inventory-A.json', 'A', r.COMMITS['A'])
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp, 'inventory-A.json')
            for transform in (lambda d: d['routes'].pop(0), lambda d: d['routes'].append(d['routes'][-1]),
                              lambda d: d['routes'][0].update(observed='passed'),
                              lambda d: d.update(schema_version=True), lambda d: d.update(runtime_discovery='complete')):
                changed = copy.deepcopy(doc)
                transform(changed)
                data = r.canonical(changed)
                path.write_bytes(data)
                with patch.dict(r.LOCK_SHA256, A=r.sha(data)), self.assertRaises(ValueError):
                    r.validate_locked(path, 'A', r.COMMITS['A'])
            changed = copy.deepcopy(doc)
            changed['uncertainties'] = [{'code': 'route-vocabulary', 'count': 1}]
            data = r.canonical(changed)
            path.write_bytes(data)
            with patch.dict(r.LOCK_SHA256, A=r.sha(data)):
                self.assertEqual(r.validate_locked(path, 'A', r.COMMITS['A']), changed)
                self.assertNotEqual(invoke(['check', '--instance', 'A', '--inventory-dir', tmp])[0], 0)


if __name__ == '__main__':
    unittest.main()
