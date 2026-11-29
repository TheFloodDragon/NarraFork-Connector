"""Synthetic regression only. The temporary fixture uses deliberately non-release route locks."""
import copy
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

try:
    from . import evidence as e
except ImportError:
    import evidence as e


def h(label):
    return hashlib.sha256(('unit-only:' + label).encode()).hexdigest()


def put(path, obj):
    path.write_text(json.dumps(obj, separators=(',', ':')), encoding='utf-8')


def get(path):
    return json.loads(path.read_bytes())


def candidate(platform='windows', versions=None):
    arch = {'windows': 'x64', 'android': 'arm64-v8a', 'harmony': 'arm64'}[platform]
    names = {'windows': ['standard', 'offline'], 'android': ['apk'], 'harmony': ['hap']}[platform]
    return e.identity(platform, arch, '0.0.0-unit', h('source')[:40], [f'{n}={h(n)}' for n in names],
                      (versions or ['11-24H2']) if platform == 'windows' else [])


def device(c, slot):
    p = c['platform']
    d = e.default_slots(c)[slot]
    d.update(model='Unit fixture ' + str(slot), os_version=d['os_version'] or ('7.0' if p == 'harmony' else '14'),
             build='Unit.1', sdk='1', engine_version='1.0', provider='org.fixture.one' if not slot else 'org.fixture.two',
             gms=(not slot) if p == 'android' else None, low_memory=bool(slot) if p == 'android' else None,
             ram_bytes=2**30, physical=True, native_arch=c['arch'], privilege='ordinary', signing='formal-release',
             channel='direct', browser='UnitBrowser', browser_version='1',
             system={'windows': 'windows-client', 'android': 'android', 'harmony': 'commercial-harmonyos'}[p],
             engine={'windows': 'webview2', 'android': 'android-webview', 'harmony': 'arkweb'}[p])
    return d


def footprint():
    return dict(private_files_bytes=1000, private_unpacked_bytes=50, private_initial_data_bytes=15,
                private_total_bytes=1065, shared_runtime_delta_bytes=2000, total_delta_bytes=3065,
                first_launch_extra_download_bytes=2000, first_nf_download_bytes=15, first_nf_cache_bytes=13,
                sample_point='clean-install-one-empty-launch')


def perf(case, n=30):
    group, state, network = case.split(':')
    offline = network == 'offline'
    attempts = [{'trial': i, 'result': 'ok', 'ms': {
        'first_readable_ms': 100 + i, 'first_interactive_ms': None if offline else 200 + i,
        'increment_display_ms': None if offline else 30 + i, 'switch_frame_ms': 15,
        'actual_rtt_ms': None if offline else (50 if '50ms' in network else 200)}} for i in range(1, n + 1)]
    return {'conditions': e.conditions(group, state, network), 'attempts': attempts, 'summary': e.timing_summary(attempts)}


def resources(p):
    load = {'processes': [{'class': 'host', 'rss_bytes': 100}, {'class': 'webview', 'rss_bytes': 30}], 'tree_rss_bytes': 130}
    return {'background': {'settled_after_ms': 5000, 'continuous_window_ms': 600000,
                           'business_counts': dict.fromkeys(('heartbeat', 'poll', 'prefetch', 'renewal', 'body', 'other'), 0),
                           'os_update_bytes': 100, 'shutdown_close_count': 1, 'source': 'device-network-and-server-counters'},
            'foreground': {'first_screen_download_bytes': 7, 'ws_domain_bytes': dict.fromkeys(e.DOMAINS, 3), 'server_request_count': 2},
            'rss': {k: copy.deepcopy(load) for k in ('empty_shell', 'one_page', 'five_sessions')},
            'power': None if p == 'windows' else {'duration_s': 3600, 'consumed_mwh': 18, 'mwh_per_hour': 18, 'state': 'background-screen-locked'},
            'install': footprint()}


def observed(row, c, pins):
    kind, case, sample, role = (row[k] for k in ('kind', 'case', 'sample', 'role'))
    if kind == 'check':
        bounds = e.CHECK_COUNTERS[case.split(':')[1]]
        counters = {k: v[0] if isinstance(v, tuple) else v for k, v in bounds.items()}
        return {'procedure': case, 'input': 'isolated-dedicated-fixtures', 'expected': 'contract-assertions-hold',
                'actual': 'contract-assertions-hold', 'counters': counters}
    if kind == 'install':
        alias, *events = e.POLICY['install'][c['platform']][case]
        artifact = ('debug' if alias == 'debug' else e.primary(c['platform'], c['artifacts']) if alias == 'primary' else alias)
        prior = 'same-signer-upgrade' in events or 'failed-upgrade-rollback' in events
        return {'installed_artifact_sha256': h(artifact), 'prior_release_sha256': h('previous') if prior else None,
                'observed_events': events, 'engine_download_bytes': (10 if 'consented-engine-download' in events else 0) if c['platform'] == 'windows' else None,
                'footprint': footprint() if 'clean-user-install' in events else None}
    if kind == 'route':
        denied = role == 'anonymous'
        return {'input': 'isolated-role-' + role, 'steps': ['attempt-access', 'verify-denial'] if denied else ['activate-control', 'verify-result'],
                'baseline': 'independent-browser-same-deployment-role', 'expected': 'access-denied' if denied else 'operation-completed',
                'actual': 'access-denied' if denied else 'operation-completed', 'differences': 0}
    if kind == 'discovery':
        return {'inventory_sha256': pins[sample], 'method': 'runtime-walk-and-host-panel-enumeration',
                'observed_ids': ['unit-action'], 'unknown_ids': [], 'missing_ids': []}
    return perf(case) if kind == 'performance' else resources(c['platform'])


def private_archive(tmp, c):
    source, bundle = tmp / 'unit-locks', tmp / 'archive'
    source.mkdir()
    pins = {}
    for s, sha in e.SAMPLES.items():
        path = source / ('inventory-' + s + '.json')
        put(path, {'instance': s, 'upstream_commit': sha, 'entry_fingerprint': h('source-entry' + s), 'uncertainties': [],
                   'routes': [{'id': 'unit-action', 'kind': 'action', 'observed': 'unmeasured'}]})
        pins[s] = e.file_hash(path.read_bytes())
    e.template(bundle, c, pins, source)
    matrix = get(bundle / 'matrix.json')
    matrix['devices'] = [device(c, n) for n in range(len(matrix['devices']))]
    for s, dep in matrix['deployments'].items():
        dep.update(server_version='1-unit', deployed_entry_sha256=h('live' + s))
    methods = {'check': 'witnessed-device-procedure', 'install': 'system-installer-observation', 'route': 'in-shell-action-walkthrough',
               'performance': 'monotonic-device-timing', 'resources': 'process-tree-and-network-counter', 'discovery': 'runtime-route-enumeration'}
    for d in matrix['devices']:
        for kind in e.DATA_KINDS:
            name = e.base_name(d['id'], kind)
            doc = get(bundle / name)
            doc.update(device=d, deployments=matrix['deployments'], captured_at='2021-01-01T00:00:00Z', operator_role='device-qa',
                       collection=methods[kind], privacy='isolated-test-data-reviewed-redacted')
            for row in doc['rows']:
                row.update(status='in-shell' if kind == 'route' else 'observed', reason=None, observation=observed(row, c, pins))
            put(bundle / name, doc)
            matrix['reports'][name] = e.file_hash((bundle / name).read_bytes())
    put(bundle / 'matrix.json', matrix)
    return bundle, pins


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.tmp = Path(self.temp.name)

    def archive(self, c=None):
        self.c = c or candidate()
        scoped = patch.object(e, 'locked', side_effect=lambda path, _sample: get(path))
        scoped.start()
        self.addCleanup(scoped.stop)
        self.bundle, self.pins = private_archive(self.tmp, self.c)

    def revise(self, kind, change, seal=True, slot='device-1'):
        name = e.base_name(slot, kind)
        doc = get(self.bundle / name)
        change(doc)
        put(self.bundle / name, doc)
        if seal:
            m = get(self.bundle / 'matrix.json')
            m['reports'][name] = e.file_hash((self.bundle / name).read_bytes())
            put(self.bundle / 'matrix.json', m)

    def validate(self):
        return e.verify(self.bundle, self.c, self.pins)

    def test_real_lock_template_and_accept_cli(self):
        c = candidate(versions=['10-22H2', '11-24H2'])
        bundle = self.tmp / 'production-lock-template'
        args = ['--bundle', str(bundle), '--platform', 'windows', '--arch', 'x64', '--version', c['version'], '--source-sha', c['source_sha']]
        for alias, val in c['artifacts'].items():
            args.extend(['--artifact', alias + '=' + val])
        for release in c['windows_versions']:
            args.extend(['--windows-version', release])
        for s in e.SAMPLES:
            args.extend(['--inventory', s + '=' + e.file_hash((e.ROOT / 'evidence/routes' / ('inventory-' + s + '.json')).read_bytes())])
        def call(command):
            return subprocess.run([sys.executable, '-B', str(Path(e.__file__).resolve()), command, *args], capture_output=True, check=False)
        result = call('template')
        self.assertEqual(result.returncode, 0, result.stdout)
        summary = json.loads(result.stdout)
        self.assertEqual(summary['status'], 'unmeasured')
        m = get(bundle / 'matrix.json')
        self.assertEqual(m['candidate'], c)
        self.assertTrue(all(h is None for h in m['reports'].values()))
        for d in m['devices']:
            rows = get(bundle / e.base_name(d['id'], 'route'))['rows']
            self.assertEqual(len(rows), sum(summary['routes'].values()) * 4)
            self.assertTrue(all(r['status'] == 'unmeasured' and r['observation']['actual'] is None for r in rows))
        result = call('verify')
        self.assertEqual(result.returncode, 2, result.stdout)
        self.assertEqual(json.loads(result.stdout)['status'], 'blocked')

    def test_positive_private_fixture_and_real_lock_rejects_it(self):
        locked = e.locked
        self.archive()
        self.assertEqual(self.validate()['status'], 'passed')
        with patch.object(e, 'locked', side_effect=locked), self.assertRaisesRegex(e.Problem, 'lock rejected'):
            self.validate()

    def test_missing_external_and_unknown_route(self):
        self.archive()
        self.revise('route', lambda d: d['rows'].pop())
        self.assertEqual(self.validate()['status'], 'blocked')
        self.revise('route', lambda d: d['rows'][0].update(status='external', reason='external-only', observation=None))
        self.assertEqual(self.validate()['status'], 'failed')
        self.revise('discovery', lambda d: d['rows'][0]['observation']['observed_ids'].append('unit-new-entry'))
        with self.assertRaisesRegex(e.Problem, 'unknown, duplicate or missing'):
            self.validate()

    def test_all_denials_do_not_exercise_action_and_duplicate_fails(self):
        self.archive()
        def deny(d):
            for r in d['rows']:
                r['observation'].update(steps=['attempt-access', 'verify-denial'], expected='access-denied', actual='access-denied')
        self.revise('route', deny)
        self.assertEqual(self.validate()['status'], 'blocked')
        self.revise('route', lambda d: d['rows'].append(d['rows'][0]))
        with self.assertRaisesRegex(e.Problem, 'duplicate'):
            self.validate()

    def test_tampered_digest_and_other_candidate(self):
        self.archive()
        for key, val in [('version', '0.0.1'), ('source_sha', h('else')[:40]), ('artifacts', {'standard': h('else'), 'offline': h('offline')}), ('arch', 'arm64')]:
            with self.subTest(key=key), self.assertRaisesRegex(e.Problem, 'another candidate'):
                e.verify(self.bundle, self.c | {key: val}, self.pins)
        self.revise('check', lambda d: d.update(captured_at='2020-01-01T00:00:00Z'), seal=False)
        with self.assertRaisesRegex(e.Problem, 'digest mismatch'):
            self.validate()

    def test_missing_report_and_private_attachments(self):
        self.archive()
        raw = self.bundle / 'reports' / 'raw-trace.txt'
        raw.touch()
        with self.assertRaisesRegex(e.Problem, 'attachment forbidden'):
            self.validate()
        raw.unlink()
        (self.bundle / e.base_name('device-1', 'route')).unlink()
        with self.assertRaisesRegex(e.Problem, 'missing indexed'):
            self.validate()

    def test_duplicate_json_and_unapproved_observation_field(self):
        with self.assertRaisesRegex(e.Problem, 'duplicate'):
            e.decode(b'{"field":1,"field":2}')
        self.archive()
        self.revise('check', lambda d: d['rows'][0]['observation'].update(raw_message='forbidden-field'))
        with self.assertRaisesRegex(e.Problem, 'extra or invalid fields'):
            self.validate()

    def test_deployment_is_not_source_scan_and_real_downstream_required(self):
        self.archive()
        self.revise('discovery', lambda d: d['rows'][0]['observation'].update(observed_ids=[]))
        with self.assertRaisesRegex(e.Problem, 'downstream'):
            self.validate()
        m = get(self.bundle / 'matrix.json')
        m['deployments']['A']['deployed_entry_sha256'] = h('source-entryA')
        put(self.bundle / 'matrix.json', m)
        with self.assertRaisesRegex(e.Problem, 'source fingerprint'):
            self.validate()

    def test_isolation_and_action_counters_are_not_booleans_only(self):
        self.archive()
        self.revise('route', lambda d: d['rows'][0]['observation'].update(steps=['navigate', 'verify-result']))
        with self.assertRaisesRegex(e.Problem, 'does not exercise'):
            self.validate()
        def leak(doc):
            r = next(r for r in doc['rows'] if r['case'].endswith('same-origin-different-mount'))
            r['observation']['counters']['cross_reads'] = 1
        self.revise('check', leak)
        with self.assertRaisesRegex(e.Problem, 'cross_reads'):
            self.validate()

    def test_repeated_windows_versions_require_each_native_os(self):
        with self.assertRaises(e.Problem):
            candidate(versions=['10-22H2'])
        self.archive(candidate(versions=['Windows 11 24H2', 'Windows 10 22H2']))
        self.assertEqual(self.validate()['status'], 'passed')
        m = get(self.bundle / 'matrix.json')
        m['devices'][1]['os_version'] = m['devices'][0]['os_version']
        put(self.bundle / 'matrix.json', m)
        with self.assertRaisesRegex(e.Problem, 'declared Windows release'):
            self.validate()

    def test_android_distinct_providers_gms_low_memory(self):
        self.archive(candidate('android'))
        self.assertEqual(self.validate()['status'], 'passed')
        m = get(self.bundle / 'matrix.json')
        for change in [{'provider': 'org.fixture.one', 'engine_version': 'different'}, {'gms': True}, {'low_memory': False}]:
            mod = copy.deepcopy(m)
            mod['devices'][1].update(change)
            put(self.bundle / 'matrix.json', mod)
            with self.subTest(change=change), self.assertRaisesRegex(e.Problem, 'GMS'):
                self.validate()

    def test_harmony_debug_is_not_release_and_openharmony_rejected(self):
        self.archive(candidate('harmony'))
        self.assertEqual(self.validate()['status'], 'passed')
        def substitute(d):
            r = next(r for r in d['rows'] if r['case'] == 'commercial-debug-channel')
            r['observation']['installed_artifact_sha256'] = self.c['artifacts']['hap']
        self.revise('install', substitute)
        with self.assertRaisesRegex(e.Problem, 'debug cannot'):
            self.validate()
        for change in ({'system': 'openharmony'}, {'os_version': '6.1'}, {'physical': False}, {'signing': 'debug'}):
            with self.subTest(change=change), self.assertRaises(e.Problem):
                e.verify_device(device(self.c, 0) | change, self.c)

    def test_windows_offline_no_download_and_both_install_sizes(self):
        c = candidate()
        case = 'missing-runtime-offline-kit'
        obs = observed({'kind':'install', 'case':case, 'sample':'device', 'role':'user'}, c, {})
        e.verify_install(obs, case, c)
        for change in ({'engine_download_bytes': 1}, {'installed_artifact_sha256': c['artifacts']['standard']},
                       {'footprint': None}, {'observed_events': []}, {'footprint': footprint() | {'private_files_bytes': 81 * e.MIB}}):
            with self.subTest(change=change), self.assertRaises(e.Problem):
                e.verify_install(obs | change, case, c)

    def test_perf_samples_percentile_failure_count_raw_rtt(self):
        case = 'shell-enhancements-on:cold:rtt-50ms'
        c = candidate()
        obs = perf(case)
        self.assertEqual(e.verify_performance(obs, case, c)['metrics']['first_readable_ms'], {'measured':30, 'p50_ms':115, 'p95_ms':129})
        with self.assertRaisesRegex(e.Problem, '30 attempts'):
            e.verify_performance(perf(case, 29), case, c)
        for metric, value in [('first_readable_ms', 251), ('switch_frame_ms', 21), ('increment_display_ms', 1001), ('actual_rtt_ms', 200)]:
            mutated = copy.deepcopy(obs)
            for a in mutated['attempts']:
                a['ms'][metric] = value
                a['ms']['first_interactive_ms'] = 900
            mutated['summary'] = e.timing_summary(mutated['attempts'])
            with self.subTest(metric=metric), self.assertRaises(e.Problem):
                e.verify_performance(mutated, case, c)
        obs['attempts'][0].update(result='timeout', ms=None)
        with self.assertRaisesRegex(e.Problem, 'failure count'):
            e.verify_performance(obs, case, c)
        obs['summary'] = e.timing_summary(obs['attempts'])
        with self.assertRaisesRegex(e.Problem, 'failed trials'):
            e.verify_performance(obs, case, c)

    def test_offline_missing_online_metrics_is_not_zero_latency(self):
        case = 'browser-warm-cache:warm:offline'
        obs = perf(case)
        for a in obs['attempts']:
            a.update(result='unavailable-offline', ms=None)
        obs['summary'] = e.timing_summary(obs['attempts'])
        result = e.verify_performance(obs, case, candidate())
        self.assertEqual(result['failed'], 30)
        self.assertIsNone(result['metrics']['first_interactive_ms']['p95_ms'])
        case = 'shell-enhancements-on:warm:offline'
        obs = perf(case)
        obs['attempts'][0]['ms']['first_interactive_ms'] = 0
        with self.assertRaisesRegex(e.Problem, 'offline trial'):
            e.verify_performance(obs, case, candidate())

    def test_resource_limits(self):
        changes = [('background', 'settled_after_ms', 5001), ('background', 'continuous_window_ms', 599999),
                   ('background', ('business_counts','renewal'), 1), ('rss', ('five_sessions','tree_rss_bytes'), 100),
                   ('rss', ('one_page','processes'), [{'class':'host','rss_bytes':130}]), ('power','mwh_per_hour', 0)]
        for section, key, bad in changes:
            r = resources('android')
            scope = r[section]
            if isinstance(key, tuple):
                scope, key = scope[key[0]], key[1]
            scope[key] = bad
            with self.subTest(section=section, key=key), self.assertRaises(e.Problem):
                e.verify_resources(r, 'android')
        for p, limit in e.POLICY['private_install_limit_bytes'].items():
            r = footprint() | {'private_files_bytes':limit-65, 'private_total_bytes':limit, 'total_delta_bytes':limit+2000}
            e.verify_footprint(r, p)
            for k in ('private_files_bytes', 'private_total_bytes', 'total_delta_bytes'):
                r[k] += 1
            with self.assertRaisesRegex(e.Problem, 'above limit'):
                e.verify_footprint(r, p)

    def test_no_independent_pins_no_self_approval(self):
        with self.assertRaisesRegex(e.Problem, 'independent route inventory'):
            e.verify(self.tmp, candidate(), {})


if __name__ == '__main__':
    unittest.main()
