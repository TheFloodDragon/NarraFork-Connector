"""Create unmeasured device worksheets and verify a candidate-bound release archive."""
import argparse
import hashlib
import itertools
import json
import math
import re
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
POLICY = json.loads((ROOT / 'evidence/release/contract.json').read_text(encoding='utf-8'))
SAMPLES = POLICY['upstream']
REPORT_TEMPLATE = json.loads((ROOT / 'evidence/release/report-template.json').read_text(encoding='utf-8'))
MIB = 1048576
MAX_FILE = 16 * MIB
MAX_ARCHIVE = 128 * MIB
MAX_DEVICES = 96
MAX_INVENTORY = 2500
DATA_KINDS = ('check', 'install', 'route', 'performance', 'resources', 'discovery')
TIMINGS = ('first_readable_ms', 'first_interactive_ms', 'increment_display_ms', 'switch_frame_ms', 'actual_rtt_ms')
PERF_AXES = tuple(itertools.product(POLICY['groups'], POLICY['states'], POLICY['networks']))
DOMAINS = ('core', 'narrator_body', 'narrator_status', 'chat', 'git', 'plans', 'knowledge', 'assets', 'site_webview')
FAIL_REASONS = ('observed-mismatch', 'threshold-exceeded', 'external-only', 'permission-error', 'incorrect-data')
BLOCK_REASONS = ('not-run', 'no-device', 'no-signing', 'no-account', 'policy-restriction', 'unknown-entry', 'capture-missing', 'unavailable')


class Problem(ValueError):
    def __init__(self, message, status='failed'):
        super().__init__(message)
        self.status = status


def need(value, message, status='failed'):
    if not value:
        raise Problem(message, status)


def exact(obj, keys, label):
    need(isinstance(obj, dict) and set(obj) == set(keys), label + ': missing, extra or invalid fields')


def items(value, label, limit=100000):
    need(isinstance(value, list) and len(value) <= limit, label + ': invalid list')
    return value


def word(value, label, pattern=r'[A-Za-z0-9][A-Za-z0-9._+-]{0,79}'):
    need(isinstance(value, str) and re.fullmatch(pattern, value) and
         value.lower() not in {'unknown', 'untested', 'unmeasured', 'placeholder', 'null', 'todo', 'tbd', 'n/a'},
         label + ': missing or invalid code')
    return value


def number(value, label, low=0, high=2**53-1, integer=False):
    kinds = (int,) if integer else (int, float)
    need(type(value) in kinds and low <= value <= high, label + ': invalid numeric measurement')
    return value


def digest(value, label, length=64):
    word(value, label, rf'[a-f0-9]{{{length}}}')
    need(len(set(value)) > 1, label + ': placeholder digest')
    return value


def unique(values, label):
    need(len(values) == len(set(values)), label + ': duplicate entry')


def date(value, label):
    word(value, label, r'[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z')
    try:
        time = datetime.strptime(value, '%Y-%m-%dT%H:%M:%SZ').replace(tzinfo=timezone.utc)
    except ValueError:
        raise Problem(label + ': invalid calendar time') from None
    need(time <= datetime.now(timezone.utc), label + ': observation is in the future')


def unlinked(path):
    return not path.is_symlink() and not (hasattr(path, 'is_junction') and path.is_junction())


def raw_file(path, limit=MAX_FILE):
    need(path.is_file(), 'required file missing: ' + path.name, 'blocked')
    need(unlinked(path) and path.stat().st_size <= limit, 'attachment is linked or over size limit')
    with path.open('rb') as stream:
        data = stream.read(limit + 1)
    need(len(data) <= limit, 'attachment exceeds size limit')
    return data


def decode(data):
    def pairs(values):
        result = dict(values)
        need(len(values) == len(result), 'duplicate JSON key')
        return result

    def invalid(_):
        raise Problem('non-finite JSON value')

    try:
        return json.loads(data.decode('utf-8'), object_pairs_hook=pairs, parse_constant=invalid)
    except (ValueError, RecursionError) as exc:
        if isinstance(exc, Problem):
            raise
        raise Problem('invalid UTF-8 JSON document') from None


def file_hash(data):
    return hashlib.sha256(data).hexdigest()


def primary(platform, artifacts):
    return {'windows': 'standard', 'android': 'apk', 'harmony': 'app' if 'app' in artifacts else 'hap'}[platform]


def pairs(options, allowed):
    output = {}
    for option in options or []:
        key, sep, val = option.partition('=')
        need(sep and key in allowed and key not in output, 'unknown, duplicate or malformed binding')
        output[key] = digest(val, key)
    return output


def identity(platform, arch, version, source_sha, artifact_args, windows_versions, draft=False):
    allowed = {'windows': ('x64', 'arm64'), 'android': ('arm64-v8a', 'armeabi-v7a', 'x86', 'x86_64'), 'harmony': ('arm64', 'arm64-v8a')}
    need(platform in allowed and arch in allowed[platform], 'unsupported or non-native platform/ABI')
    version = word(version, 'candidate version') if version is not None else None
    if source_sha is not None:
        word(source_sha, 'source SHA', r'(?:[0-9a-f]{40}|[0-9a-f]{64})')
        digest(source_sha, 'source SHA', len(source_sha))
    names = {'windows': ('standard', 'offline'), 'android': ('apk',), 'harmony': ('hap', 'app')}[platform]
    artifacts = pairs(artifact_args, names)
    if not draft:
        need(version and source_sha, 'missing independent candidate version or source SHA', 'blocked')
        need((platform == 'harmony' and artifacts) or set(artifacts) == set(names),
             'missing independently verified formal artifact digests', 'blocked')
        unique(list(artifacts.values()), 'formal artifacts')
    elif not artifacts:
        artifacts = dict.fromkeys(names if platform != 'harmony' else ('hap',))
    versions = list(windows_versions or [])
    need(len(versions) <= 48, 'too many Windows version declarations')
    for v in versions:
        word(v, 'Windows release (use 10-22H2 / 11-24H2 etc.)', r'(?i)(?:win(?:dows)?[-_. ]?)?(?:10|11)(?:[-_. ][A-Za-z0-9]+)+')
    unique(versions, 'declared Windows versions')
    if platform == 'windows':
        need(draft or any(re.match(r'(?i)(?:win(?:dows)?[-_. ]?)?11[-_. ]', v) for v in versions),
             'Windows needs independent Win11 plus every declared Win10/11 version', 'blocked')
    else:
        need(not versions, 'Windows version declarations on a mobile platform')
    return {'platform': platform, 'arch': arch, 'version': version, 'source_sha': source_sha,
            'artifacts': artifacts, 'windows_versions': sorted(versions)}


def locked(path, key):
    # The independent scanner owns the schema, source commits and frozen-entry integrity.
    try:
        try:
            from .routes import validate_locked
        except ImportError:
            from routes import validate_locked
    except ImportError:
        raise Problem('independent route validator is unavailable', 'blocked') from None
    try:
        doc = validate_locked(path, key, SAMPLES[key])
    except (OSError, ValueError, TypeError, KeyError) as exc:
        raise Problem('independent ' + key + ' route lock rejected (' + type(exc).__name__ + ')') from None
    need(isinstance(doc, dict) and doc.get('instance') == key and doc.get('upstream_commit') == SAMPLES[key], 'route lock identity mismatch')
    digest(doc.get('entry_fingerprint'), 'source entry fingerprint')
    entries = items(doc.get('routes'), 'route inventory', MAX_INVENTORY)
    need(entries, 'empty route inventory', 'blocked')
    ids = [word(row.get('id'), 'route ID', r'[A-Za-z0-9][A-Za-z0-9._:-]{0,127}') for row in entries if isinstance(row, dict)]
    need(len(ids) == len(entries), 'invalid route entry')
    unique(ids, 'route inventory')
    items(doc.get('uncertainties'), 'source uncertainties')
    return doc


def device_stub(alias):
    return dict.fromkeys(('model', 'system', 'os_version', 'build', 'sdk', 'engine', 'engine_version', 'provider',
                          'gms', 'low_memory', 'ram_bytes', 'physical', 'native_arch', 'privilege', 'signing', 'channel',
                          'browser', 'browser_version'), None) | {'id': alias}


def default_slots(candidate):
    p = candidate['platform']
    if p == 'windows':
        versions = candidate['windows_versions'] or [None]
        result = [device_stub('device-' + str(i + 1)) for i in range(len(versions))]
        for row, version in zip(result, versions):
            row['os_version'] = version    # Planned scope, not a device observation.
        return result
    return [device_stub('device-' + str(i + 1)) for i in range(2 if p == 'android' else 1)]


def checklist(candidate, inventories, alias):
    rows = []
    for sample in SAMPLES:
        for suite, spec in POLICY['checks'].items():
            rows.extend(('check', alias, sample, spec['task'], 'user', suite + ':' + case) for case in spec['cases'])
        if sample in inventories:
            for route in inventories[sample]['routes']:
                rows.extend(('route', alias, sample, 'T50-5', role, route['id']) for role in POLICY['roles'])
        rows.append(('discovery', alias, sample, 'T50-5', 'user', 'runtime-route-audit'))
        rows.extend(('performance', alias, sample, 'T60-5', 'user', ':'.join(axes)) for axes in PERF_AXES)
        rows.append(('resources', alias, sample, 'T60-5', 'user', 'network-memory-power-size'))
    p = candidate['platform']
    task = 'T60-2' if p == 'windows' else 'T60-3'
    rows.extend(('install', alias, 'device', task, 'user', case) for case in POLICY['install'][p])
    return rows


FIELDS = ('kind', 'device', 'sample', 'task', 'role', 'case')


def as_row(key):
    return dict(zip(FIELDS, key))


def base_name(device, kind):
    return 'reports/' + device + '-' + kind + '.json'


def write_json(path, obj, compact=False):
    with path.open('x', encoding='utf-8', newline='\n') as out:
        json.dump(obj, out, ensure_ascii=True, indent=None if compact else 2, allow_nan=False)
        out.write('\n')


def template(bundle, candidate, pins, inventory_dir=None):
    need(not bundle.exists() or (bundle.is_dir() and not any(bundle.iterdir())), 'template requires a new or empty directory')
    need(unlinked(bundle) and unlinked(bundle.parent), 'cannot write a template through a link')
    sources = inventory_dir or ROOT / 'evidence/routes'
    inventories, inputs, issues = {}, {}, []
    for key in SAMPLES:
        path = sources / ('inventory-' + key + '.json')
        if not path.is_file():
            issues.append('missing independent inventory ' + key)
            continue
        data = raw_file(path)
        if key in pins:
            need(file_hash(data) == pins[key], 'independent inventory pin mismatch')
        inventories[key] = locked(path, key)
        inputs[key] = data
        if inventories[key]['uncertainties']:
            issues.append('independent inventory ' + key + ' has unresolved classifications')
    bundle.mkdir(parents=True, exist_ok=True)
    (bundle / 'reports').mkdir()
    devices = default_slots(candidate)
    for key, data in inputs.items():
        (bundle / ('inventory-' + key + '.json')).write_bytes(data)
    deployment = {s: {'upstream_commit': c, 'server_version': None, 'deployed_entry_sha256': None} for s, c in SAMPLES.items()}
    reports = {}
    for dev in devices:
        alias = dev['id']
        keys = checklist(candidate, inventories, alias)
        for kind in DATA_KINDS:
            name = base_name(alias, kind)
            report = REPORT_TEMPLATE | {'candidate': candidate, 'device': dev, 'kind': kind,
                                        'deployments': deployment, 'rows': []}
            for key in keys:
                if key[0] == kind:
                    report['rows'].append(as_row(key) | {'status': 'unmeasured', 'reason': 'not-run',
                                                        'observation': blank_observation(key, candidate)})
            write_json(bundle / name, report, compact=kind == 'route')
            reports[name] = None   # Do not generate a seal or a passing attestation.
    write_json(bundle / 'matrix.json', {'schema': 'nf-device-matrix/v1', 'candidate': candidate, 'deployments': deployment,
                                       'devices': devices, 'reports': reports, 'inventories': {k: file_hash(v) for k, v in inputs.items()}})
    return {'status': 'unmeasured', 'errors': issues, 'devices': len(devices), 'reports': len(reports),
            'routes': {k: len(v['routes']) for k, v in inventories.items()}}


def verify_device(dev, candidate):
    p = candidate['platform']
    exact(dev, device_stub('unused'), 'device')
    alias = word(dev['id'], 'pseudonymous device ID', r'device-[a-z0-9][a-z0-9-]{0,23}')
    for key in ('model', 'build', 'sdk', 'engine_version', 'provider', 'browser', 'browser_version'):
        word(dev[key], 'device.' + key, r'[A-Za-z0-9][A-Za-z0-9 ._()+-]{0,79}')
        need(not re.search(r'(?i)\b(?:bearer|password|token|cookie|secret|private key)\b|eyJ[A-Za-z0-9_-]+\.', dev[key]),
             'credential-like device metadata is forbidden')
        need(not re.search(r'(?i)emulator|simulator|qemu|virtualbox|vmware|openharmony|windows server', dev[key]),
             'simulated, server or OpenHarmony environment cannot substitute for target hardware')
    number(dev['ram_bytes'], 'actual device RAM bytes', 1, integer=True)
    word(dev['os_version'], 'OS version', r'[A-Za-z0-9][A-Za-z0-9 ._+-]{0,63}')
    need(dev['physical'] is True and dev['native_arch'] == candidate['arch'] and dev['privilege'] == 'ordinary',
         'device requires physical hardware, native ABI and ordinary user')
    need(dev['signing'] == 'formal-release' and dev['channel'] in {'direct', 'enterprise', 'store', 'formal-distribution'},
         'device did not install through a formal channel')
    need(dev['system'] == {'windows': 'windows-client', 'android': 'android', 'harmony': 'commercial-harmonyos'}[p]
         and dev['engine'] == {'windows': 'webview2', 'android': 'android-webview', 'harmony': 'arkweb'}[p],
         'wrong OS flavor or system web engine')
    if p == 'windows':
        need(dev['os_version'] in candidate['windows_versions'], 'device Windows version was not declared')
    if p == 'harmony':
        need(re.fullmatch(r'7(?:[.][A-Za-z0-9]+)*', dev['os_version']), 'commercial HarmonyOS 7 hardware required')
    if p == 'android':
        word(dev['provider'], 'WebView provider package ID (version is separate)', r'[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+')
        need(type(dev['gms']) is bool and type(dev['low_memory']) is bool, 'Android GMS/low-memory observations missing')
    else:
        need(dev['gms'] is None and (dev['low_memory'] is None or type(dev['low_memory']) is bool), 'inapplicable device fields')
    return alias


def verify_deployments(deployments):
    exact(deployments, SAMPLES, 'live deployments')
    for key, dep in deployments.items():
        exact(dep, ('upstream_commit', 'server_version', 'deployed_entry_sha256'), 'live deployment')
        need(dep['upstream_commit'] == SAMPLES[key], 'wrong upstream commit for live deployment')
        word(dep['server_version'], 'observed server version')
        digest(dep['deployed_entry_sha256'], 'observed deployed entry SHA-256')


def verify_report_header(doc, candidate, device, kind, deployments):
    exact(doc, ('schema', 'candidate', 'device', 'kind', 'deployments', 'captured_at', 'operator_role', 'collection', 'privacy', 'rows'), 'report')
    need(doc['schema'] == 'nf-device-report/v1' and doc['candidate'] == candidate and doc['device'] == device
         and doc['kind'] == kind and doc['deployments'] == deployments, 'report candidate/device/deployment/kind binding mismatch')
    date(doc['captured_at'], 'capture UTC')
    need(doc['operator_role'] in {'device-qa', 'release-qa', 'accessibility-qa', 'network-qa', 'platform-qa'}, 'missing accountable QA role')
    methods = {'check': 'witnessed-device-procedure', 'install': 'system-installer-observation', 'route': 'in-shell-action-walkthrough',
               'performance': 'monotonic-device-timing', 'resources': 'process-tree-and-network-counter', 'discovery': 'runtime-route-enumeration'}
    need(doc['collection'] == methods[kind], 'missing or invalid real-device collection method')
    need(doc['privacy'] == 'isolated-test-data-reviewed-redacted', 'missing review for privacy-safe dedicated test data')


def percentile(values, pct):
    values = sorted(values)
    return values[math.ceil(len(values) * pct / 100) - 1] if values else None


def timing_summary(attempts):
    ok = [a['ms'] for a in attempts if a['result'] == 'ok']
    stats = {}
    for key in TIMINGS:
        values = [m[key] for m in ok if m[key] is not None]
        stats[key] = {'measured': len(values), 'p50_ms': percentile(values, 50), 'p95_ms': percentile(values, 95)}
    return {'attempts': len(attempts), 'completed': len(ok), 'failed': len(attempts) - len(ok), 'metrics': stats}


def verify_performance(obs, case, candidate):
    group, state, network = case.split(':')
    exact(obs, ('conditions', 'attempts', 'summary'), 'performance')
    need(obs['conditions'] == conditions(group, state, network), 'benchmark conditions do not match the planned comparison')
    attempts = items(obs['attempts'], 'benchmark attempts', 1000)
    need(len(attempts) >= POLICY['minimum_attempts'], 'fewer than 30 attempts in comparison cell', 'blocked')
    offline_baseline = network == 'offline' and group != 'shell-enhancements-on'
    previous = 0
    for a in attempts:
        exact(a, ('trial', 'result', 'ms'), 'timing trial')
        previous += 1
        need(type(a['trial']) is int and a['trial'] == previous, 'duplicate, missing or unordered trial number')
        if a['result'] != 'ok':
            need(a['result'] in {'timeout', 'render-failed', 'permission-failed', 'disconnected', 'unavailable-offline'} and a['ms'] is None,
                 'failed trial must use a bounded reason and no invented latency')
            need(a['result'] != 'unavailable-offline' or offline_baseline, 'unexpected offline-only result')
            continue
        exact(a['ms'], TIMINGS, 'timing fields')
        for metric, value in a['ms'].items():
            if network == 'offline' and metric in ('first_interactive_ms', 'increment_display_ms', 'actual_rtt_ms'):
                need(value is None, 'offline trial claims online timing')
            else:
                number(value, metric, 0.000001, 3600000)
        if network != 'offline':
            need(a['ms']['first_interactive_ms'] >= a['ms']['first_readable_ms'], 'interactive time precedes first visible row')
    summary = timing_summary(attempts)
    encoded = json.dumps(obs['summary'], sort_keys=True, allow_nan=False)
    need(obs['summary'] == summary and not re.search(r'\b(?:true|false)\b', encoded),
         'P50/P95, denominator, or failure count does not match raw trials')
    if network != 'offline':
        expected_rtt = 50 if network == 'rtt-50ms' else 200
        actual_rtt = summary['metrics']['actual_rtt_ms']['p50_ms']
        need(actual_rtt is not None and abs(actual_rtt - expected_rtt) <= expected_rtt * 0.2,
             'measured RTT does not support the declared 50/200 ms profile')
    need(summary['failed'] == 0 or (offline_baseline and all(a['result'] in {'ok', 'unavailable-offline'} for a in attempts)),
         'benchmark has unexplained or unexpected failed trials')
    if group == 'shell-enhancements-on':
        stats = summary['metrics']
        read_limit = 250 if candidate['platform'] == 'windows' else 400
        need(stats['first_readable_ms']['p95_ms'] <= read_limit, 'first readable P95 exceeds device budget')
        need(stats['switch_frame_ms']['p95_ms'] <= 20, '60 Hz switching P95 exceeds 20 ms')
        if network != 'offline':
            need(stats['increment_display_ms']['p95_ms'] <= 1000, 'increment P95 exceeds 1 second')
    return summary


def verify_resources(obs, platform):
    exact(obs, ('background', 'foreground', 'rss', 'power', 'install'), 'resources')
    bg = obs['background']
    exact(bg, ('settled_after_ms', 'continuous_window_ms', 'business_counts', 'os_update_bytes', 'shutdown_close_count', 'source'), 'background')
    need(bg['source'] == 'device-network-and-server-counters', 'both device network and dedicated server observation required')
    number(bg['settled_after_ms'], 'settle time (5 seconds maximum)', 0, 5000)
    number(bg['continuous_window_ms'], 'continuous quiescent window (10 minutes minimum)', 600000)
    exact(bg['business_counts'], ('heartbeat', 'poll', 'prefetch', 'renewal', 'body', 'other'), 'background business counts')
    for value in bg['business_counts'].values():
        number(value, 'post-quiescence business traffic must be zero', 0, 0, True)
    number(bg['os_update_bytes'], 'separate OS traffic', integer=True)
    number(bg['shutdown_close_count'], 'separate shutdown close', 0, 1, True)
    fg = obs['foreground']
    exact(fg, ('first_screen_download_bytes', 'ws_domain_bytes', 'server_request_count'), 'foreground')
    exact(fg['ws_domain_bytes'], DOMAINS, 'WebSocket byte domains')
    for v in [fg['first_screen_download_bytes'], *fg['ws_domain_bytes'].values(), fg['server_request_count']]:
        number(v, 'foreground bytes/requests', integer=True)
    rss = obs['rss']
    exact(rss, ('empty_shell', 'one_page', 'five_sessions'), 'process-tree RSS loads')
    for label, load in rss.items():
        exact(load, ('processes', 'tree_rss_bytes'), 'RSS load')
        totals, renderers = [], 0
        for proc in items(load['processes'], 'process tree', 512):
            exact(proc, ('class', 'rss_bytes'), 'anonymous process observation')
            need(proc['class'] in {'host', 'webview', 'other-child'}, 'unsupported process class')
            renderers += proc['class'] == 'webview'
            totals.append(number(proc['rss_bytes'], 'per-process RSS bytes', 1, integer=True))
        need(any(pr['class'] == 'host' for pr in load['processes']) and (renderers or label == 'empty_shell'), 'missing host/WebView child RSS')
        need(number(load['tree_rss_bytes'], 'process-tree RSS', 1, integer=True) == sum(totals), 'process tree sum mismatch')
    power = obs['power']
    if platform == 'windows':
        need(power is None, 'mobile-only power field on Windows')
    else:
        exact(power, ('duration_s', 'consumed_mwh', 'mwh_per_hour', 'state'), 'mobile power')
        need(power['state'] == 'background-screen-locked', 'mobile power needs a real locked background interval')
        duration = number(power['duration_s'], 'power sample duration', 3600)
        energy = number(power['consumed_mwh'], 'measured power consumption', 0.000001)
        need(math.isclose(number(power['mwh_per_hour'], 'background mWh per hour'), energy * 3600 / duration, rel_tol=0.001), 'background power normalization mismatch')
    verify_footprint(obs['install'], platform)


# Counter values are captured on the isolated test systems. A range is inclusive;
# None as its upper bound means the count is not capped by the release plan.
ONE = (1, None)
TWO = (2, None)
CHECK_COUNTERS = {
    'same-origin-different-mount': {'distinct_nfs': 2, 'distinct_identities': 2, 'same_origin': 1, 'distinct_mounts': 2, 'cross_reads': 0, 'cross_writes': 0},
    'last-window-and-cold-start': {'password_saved': 0, 'background_enabled': 0, 'last_window_original_marker': 1, 'cold_start_original_marker': 1, 'validated_same_identity_both': 2, 'password_submissions': 0, 'login_pages': 0, 'logout_requests': 0},
    'canonical-duplicate': {'equivalent_add_attempts': TWO, 'unique_records': 1, 'unique_partitions': 1, 'current_bindings': 1},
    'explicit-logout-and-other-nf': {'old_identity_restores': 0, 'old_notification_execution': 0, 'late_rebindings': 0, 'other_nf_still_authenticated': 1},
    'lock-public-subframe-late-callback': {'unauthorized_reads': 0, 'stale_callbacks_applied': 0, 'unselected_nf_business_requests': 0, 'attempted_contexts': (4, None)},
    'page-sw-worker-ownership': {'request_origins_tested': (3, None), 'semantic_differences': 0},
    'unknown-owner-original-network': {'unknown_substitutions': 0, 'original_fallbacks': ONE},
    'same-commit-rebuild-ab-rollback': {'generations_observed': TWO, 'mixed_generations': 0, 'rollback_completed': 1},
    '503-power-loss-missing-block': {'partial_publications': 0, 'update_loops': 0, 'original_or_recovery_paths': ONE},
    'cold-resume-history-anchor': {'tested_transitions': (3, None), 'lost_drafts_or_anchors': 0, 'cached_writes': 0},
    'http-ok-document-not-ready': {'premature_unlabels': 0, 'stale_pane_results': 0, 'clean_page_opens': ONE},
    'browser-diff-ordered-history': {'compared_rows': ONE, 'authorized_content_differences': 0, 'ordered_block_differences': 0},
    'acl-gap-revocation-no-replay': {'unconfirmed_windows_marked': ONE, 'revoked_replays': 0},
    'five-sessions-core-connections': {'active_sessions': 5, 'core_sockets_for_connected_nf': 1, 'webview_sockets': (0, None), 'implicit_read_or_presence': 0},
    'body-status-and-no-presence': {'body_bytes': (0, None), 'status_bytes': (0, None), 'server_requests': ONE, 'false_low_traffic_claims': 0, 'presence_writes': 0},
    'hidden-60s-restore-and-low-memory': {'hidden_seconds': (61, None), 'restored_identity_and_marker': 1, 'hidden_read_or_sound': 0},
    'geometry-ime-reduced-motion': {'input_or_layout_failures': 0, 'reduced_motion_delay_frames': 0, 'tested_transitions': ONE},
    'target-native-tls-wss-private-ca': {'trusted_sessions': TWO, 'invalid_cert_connections': 0, 'bad_hosts_rejected': ONE, 'local_service_listeners': 0},
    'sqlite-wal-callback-cancel-restart': {'post_cancel_callbacks': 0, 'committed_transactions_lost': 0, 'process_restarts': ONE},
    'allowed-denied-dnd-lock': {'delivered_when_permitted': ONE, 'suppressed_when_required': ONE, 'denied_permission_inbox_recovery': 1, 'lockscreen_content_leaks': 0},
    'reclaim-expire-resume': {'unavailable_without_process': ONE, 'resume_catchups': ONE, 'duplicate_alerts': 0},
    'stale-click-no-automatic-approval': {'stale_writes': 0, 'automatic_approvals': 0, 'uncertain_retries': 0, 'old_clicks_tested': ONE},
    'inventory-parity-review': {'unclassified': 0, 'external_completions_claimed': 0, 'roles_reviewed': 4},
    'shared-blob-last-reference': {'shared_nfs': 2, 'live_reference_deletions': 0, 'final_reclaimed_bytes': ONE},
    'quota-full-and-no-store': {'disk_full_trials': ONE, 'unauthorized_bytes': 0, 'private_bytes_inspected': ONE},
    'same-signer-upgrade-and-failed-rollback': {'same_signer_verified': 1, 'forced_failure': ONE, 'rollback_completed': 1, 'credentials_lost': 0, 'other_nf_modified': 0},
    'account-recovery-key-loss': {'recovery_trials': ONE, 'key_loss_trials': ONE, 'plaintext_fallbacks': 0, 'other_nf_damage': 0},
    'db-and-config-migration': {'db_migrated': 1, 'config_migrated': 1, 'failed_migration_recovered': 1, 'old_format_unsafe_writes': 0},
    'selective-cache-corruption': {'partitions_rebuilt': 1, 'unaffected_partitions_changed': 0, 'sessions_erased': 0},
    'diagnostic-consent-and-release-docs': {'automatic_diagnostic_exports': 0, 'sensitive_fields': 0, 'bounded_manual_export': 1, 'instructions_limits_support_reviewed': 1},
}
STEP_CODES = ('navigate', 'open-panel', 'open-window', 'activate-control', 'authorize', 'attempt-access', 'change-state', 'type-input',
              'transfer-file', 'cancel-transfer', 'use-device-permission', 'exchange-binary-frames', 'resize', 'verify-result', 'verify-denial')
FOOTPRINT = ('private_files_bytes', 'private_unpacked_bytes', 'private_initial_data_bytes', 'private_total_bytes',
             'shared_runtime_delta_bytes', 'total_delta_bytes', 'first_launch_extra_download_bytes', 'first_nf_download_bytes', 'first_nf_cache_bytes', 'sample_point')


def conditions(group, state, network):
    return {'group': group, 'process_state': state, 'network': network, 'sessions': 5, 'display_hz': 60,
            'cache_state': 'browser-prewarmed' if group == 'browser-warm-cache' else 'matched-authorized-dataset',
            'clock': 'monotonic', 'first_readable': 'visible-authorized-first-row', 'first_interactive': 'permission-checked-action-ready'}


def blank_observation(key, candidate):
    kind, _, _, _, _, case = key
    if kind == 'check':
        return {'procedure': case, 'input': None, 'expected': 'contract-assertions-hold', 'actual': None,
                'counters': dict.fromkeys(CHECK_COUNTERS[case.split(':')[1]])}
    if kind == 'install':
        p = candidate['platform']
        clean = 'clean-user-install' in POLICY['install'][p][case]
        return {'installed_artifact_sha256': None, 'prior_release_sha256': None, 'observed_events': [],
                'engine_download_bytes': None,
                'footprint': dict.fromkeys(FOOTPRINT) if clean else None}
    if kind == 'route':
        return {'input': None, 'steps': [], 'baseline': None, 'expected': None, 'actual': None, 'differences': None}
    if kind == 'discovery':
        return {'inventory_sha256': None, 'method': None, 'observed_ids': [], 'unknown_ids': [], 'missing_ids': []}
    if kind == 'performance':
        return {'conditions': conditions(*case.split(':')), 'attempts': [], 'summary': None}
    return {'background': {'settled_after_ms': None, 'continuous_window_ms': None, 'business_counts': dict.fromkeys(('heartbeat', 'poll', 'prefetch', 'renewal', 'body', 'other')),
                           'os_update_bytes': None, 'shutdown_close_count': None, 'source': None},
            'foreground': {'first_screen_download_bytes': None, 'ws_domain_bytes': dict.fromkeys(DOMAINS), 'server_request_count': None},
            'rss': {load: {'processes': [], 'tree_rss_bytes': None} for load in ('empty_shell', 'one_page', 'five_sessions')},
            'power': dict.fromkeys(('duration_s', 'consumed_mwh', 'mwh_per_hour', 'state')) if candidate['platform'] != 'windows' else None,
            'install': dict.fromkeys(FOOTPRINT)}


def verify_footprint(install, platform):
    exact(install, FOOTPRINT, 'clean install footprint')
    need(install['sample_point'] == 'clean-install-one-empty-launch', 'wrong installation measurement point')
    for k, v in install.items():
        if k != 'sample_point':
            number(v, k, integer=True)
    private = sum(install[k] for k in ('private_files_bytes', 'private_unpacked_bytes', 'private_initial_data_bytes'))
    need(install['private_files_bytes'] > 0 and 0 < private == install['private_total_bytes'] <= POLICY['private_install_limit_bytes'][platform],
         'private clean installation total invalid or above limit')
    need(install['total_delta_bytes'] == private + install['shared_runtime_delta_bytes'], 'shared runtime hidden or double counted in install delta')


def verify_install(obs, case, candidate):
    p = candidate['platform']
    exact(obs, ('installed_artifact_sha256', 'prior_release_sha256', 'observed_events', 'engine_download_bytes', 'footprint'), 'install record')
    alias, *expected = POLICY['install'][p][case]
    installed = digest(obs['installed_artifact_sha256'], 'tested installation media SHA-256')
    if alias == 'debug':
        need(installed not in candidate['artifacts'].values(), 'debug cannot be used as commercial release evidence')
    else:
        if alias == 'primary':
            alias = primary(p, candidate['artifacts'])
        need(installed == candidate['artifacts'][alias], 'install scenario tested different candidate media')
    events = items(obs['observed_events'], 'observed installer events', 32)
    need(all(isinstance(e, str) for e in events) and len(events) == len(expected) and set(events) == set(expected), 'missing or unexpected observed installer events')
    if 'failed-upgrade-rollback' in expected or 'same-signer-upgrade' in expected:
        prior = digest(obs['prior_release_sha256'], 'previous signed release digest')
        need(prior not in candidate['artifacts'].values(), 'upgrade must have a distinct signed predecessor')
    else:
        need(obs['prior_release_sha256'] is None, 'unexpected predecessor digest')
    if p == 'windows':
        minimum = 1 if 'consented-engine-download' in expected else 0
        maximum = 2**53-1 if minimum else 0
        number(obs['engine_download_bytes'], 'runtime download measurement for scenario', minimum, maximum, True)
    else:
        need(obs['engine_download_bytes'] is None, 'Windows engine-download measurement on mobile')
    if 'clean-user-install' in expected:
        verify_footprint(obs['footprint'], p)
    else:
        need(obs['footprint'] is None, 'invalid installed footprint for non-clean attempt')


def verify_observation(key, obs, candidate, inventories, inventory_ids, hashes):
    kind, _, sample, _, role, case = key
    if kind == 'check':
        exact(obs, ('procedure', 'input', 'expected', 'actual', 'counters'), 'specialty check')
        need(obs['procedure'] == case and obs['input'] == 'isolated-dedicated-fixtures' and
             obs['actual'] == obs['expected'] == 'contract-assertions-hold', 'missing case input or mismatch with expected outcome')
        limits = CHECK_COUNTERS[case.split(':')[1]]
        exact(obs['counters'], limits, 'specialty observation counters')
        for name, bound in limits.items():
            lo, hi = bound if isinstance(bound, tuple) else (bound, bound)
            number(obs['counters'][name], case + ':' + name, lo, 2**53-1 if hi is None else hi, True)
    elif kind == 'route':
        exact(obs, ('input', 'steps', 'baseline', 'expected', 'actual', 'differences'), 'route/action result')
        need(obs['input'] == 'isolated-role-' + role and obs['baseline'] == 'independent-browser-same-deployment-role', 'route prerequisites or independent baseline absent')
        need(obs['expected'] in {'operation-completed', 'access-denied', 'authentication-required'} and obs['actual'] == obs['expected'], 'route state differs from independent original site')
        steps = items(obs['steps'], 'observed action sequence', 32)
        need(2 <= len(steps) and all(step in STEP_CODES for step in steps), 'route action sequence absent or invalid')
        if obs['actual'] == 'operation-completed':
            need(steps[-1] == 'verify-result', 'operation needs an observed in-shell effect')
            if inventory_ids[sample][case].get('kind') != 'route':
                need(any(s not in {'navigate', 'verify-result'} for s in steps), 'opening a page does not exercise a dynamic route action')
        else:
            need(steps[-1] == 'verify-denial' and 'attempt-access' in steps, 'missing actual role denial test')
        number(obs['differences'], 'browser-to-shell differences', 0, 0, True)
    elif kind == 'discovery':
        exact(obs, ('inventory_sha256', 'method', 'observed_ids', 'unknown_ids', 'missing_ids'), 'downstream route inventory')
        need(obs['inventory_sha256'] == hashes[sample] and obs['method'] == 'runtime-walk-and-host-panel-enumeration',
             'runtime inventory is not bound to the frozen upstream route/action set')
        ids = items(obs['observed_ids'], 'observed downstream route IDs', MAX_INVENTORY)
        need(all(isinstance(i, str) for i in ids) and len(ids) == len(inventory_ids[sample]) and set(ids) == set(inventory_ids[sample]),
             'unknown, duplicate or missing downstream route/action entry', 'blocked')
        need(obs['unknown_ids'] == [] and obs['missing_ids'] == [], 'unclassified or missing downstream route/action entry', 'blocked')
    elif kind == 'performance':
        return verify_performance(obs, case, candidate)
    elif kind == 'resources':
        verify_resources(obs, candidate['platform'])
    else:
        verify_install(obs, case, candidate)


def verify_archive_layout(bundle, names):
    need(bundle.is_dir() and unlinked(bundle), 'approved bundle directory missing or linked', 'blocked')
    need((bundle / 'reports').is_dir() and unlinked(bundle / 'reports'), 'missing or linked reports directory', 'blocked')
    expected_top = {'matrix.json', 'reports', 'inventory-A.json', 'inventory-B.json'}
    actual_top = {p.name for p in bundle.iterdir()}
    need(not actual_top - expected_top, 'unexpected archive entry (raw attachments are forbidden)')
    need(actual_top == expected_top, 'archive inventory or report index missing', 'blocked')
    entries = {('reports/' + p.name): p for p in (bundle / 'reports').iterdir()}
    need(not set(entries) - names, 'unindexed report/attachment forbidden')
    need(set(entries) == names, 'missing indexed report', 'blocked')
    total = 0
    for p in [bundle / 'matrix.json', bundle / 'inventory-A.json', bundle / 'inventory-B.json', *entries.values()]:
        need(unlinked(p) and p.is_file(), 'linked or non-regular archive entry')
        size = p.stat().st_size
        need(size <= MAX_FILE, 'individual record exceeds archive limit')
        total += size
    need(total <= MAX_ARCHIVE, 'release evidence archive exceeds size limit')


def verify(bundle, candidate, pins):
    need(set(pins) == set(SAMPLES), 'both independent route inventory SHA-256 pins required', 'blocked')
    need(bundle.is_dir() and unlinked(bundle), 'approved evidence bundle missing or linked', 'blocked')
    matrix_bytes = raw_file(bundle / 'matrix.json', MIB)
    matrix = decode(matrix_bytes)
    exact(matrix, ('schema', 'candidate', 'deployments', 'devices', 'reports', 'inventories'), 'matrix')
    need(matrix['schema'] == 'nf-device-matrix/v1' and matrix['candidate'] == candidate, 'matrix belongs to another candidate, architecture, OS declaration or formal artifact')
    need(matrix['inventories'] == pins, 'matrix inventories differ from independent pins')
    inventories, ids = {}, {}
    for key in SAMPLES:
        path = bundle / ('inventory-' + key + '.json')
        data = raw_file(path)
        need(file_hash(data) == pins[key], 'archived inventory differs from independent ' + key + ' pin')
        inv = locked(path, key)
        need(not inv['uncertainties'], 'unclassified entries in upstream inventory ' + key, 'blocked')
        inventories[key] = inv
        ids[key] = {r['id']: r for r in inv['routes']}
    devices = items(matrix['devices'], 'device inventory', MAX_DEVICES)
    need(devices, 'no real devices in inventory', 'blocked')
    aliases = []
    for dev in devices:
        need(isinstance(dev, dict), 'device inventory entries must be objects')
        aliases.append(word(dev.get('id'), 'device ID', r'device-[a-z0-9][a-z0-9-]{0,23}'))
    unique(aliases, 'device inventory')
    names = {base_name(alias, kind) for alias in aliases for kind in DATA_KINDS}
    exact(matrix['reports'], names, 'indexed report set')
    verify_archive_layout(bundle, names)
    need(all(v is not None for v in matrix['reports'].values()), 'unmeasured template: no reviewed report digests', 'blocked')
    verify_deployments(matrix['deployments'])
    for sample, dep in matrix['deployments'].items():
        need(dep['deployed_entry_sha256'] != inventories[sample]['entry_fingerprint'], 'source fingerprint cannot substitute for a live deployed entry')
    for dev in devices:
        verify_device(dev, candidate)
    p = candidate['platform']
    if p == 'windows':
        need({d['os_version'] for d in devices} == set(candidate['windows_versions']), 'missing a declared Windows release on native architecture', 'blocked')
    if p == 'android':
        need({d['gms'] for d in devices} == {True, False} and any(d['low_memory'] for d in devices) and
             any(a['gms'] != b['gms'] and a['provider'].strip().casefold() != b['provider'].strip().casefold() for a in devices for b in devices),
             'need physical Android devices with and without GMS, distinct providers and a low-memory device', 'blocked')
    counts, failures, blocked = Counter(), Counter(), Counter()
    for dev in devices:
        alias = dev['id']
        expected = checklist(candidate, inventories, alias)
        for kind in DATA_KINDS:
            name = base_name(alias, kind)
            doc_bytes = raw_file(bundle / name)
            need(file_hash(doc_bytes) == digest(matrix['reports'][name], 'reviewed report SHA-256'), 'reviewed report digest mismatch: ' + name)
            doc = decode(doc_bytes)
            verify_report_header(doc, candidate, dev, kind, matrix['deployments'])
            remain = {k for k in expected if k[0] == kind}
            exercised = set()
            for row in items(doc['rows'], 'report rows'):
                exact(row, (*FIELDS, 'status', 'reason', 'observation'), 'report row')
                key = tuple(row[f] for f in FIELDS)
                need(all(isinstance(k, str) for k in key) and key in remain, 'extra, unknown, duplicate or mismatched row in ' + name)
                remain.remove(key)
                status, reason, obs = row['status'], row['reason'], row['observation']
                passed = 'in-shell' if kind == 'route' else 'observed'
                if status == passed:
                    need(reason is None and isinstance(obs, dict), 'passing observation is absent or has a blocker reason')
                    try:
                        verify_observation(key, obs, candidate, inventories, ids, pins)
                    except Problem as exc:
                        raise Problem(name + ' [' + ':'.join((key[2], key[4], key[5])) + ']: ' + str(exc), exc.status) from None
                    if kind == 'route' and obs['actual'] == 'operation-completed':
                        exercised.add((key[2], key[5]))
                    counts[kind] += 1
                else:
                    # For non-passing rows accept only fixed reasons and empty or blank typed worksheets.
                    need(obs is None or obs == blank_observation(key, candidate), 'non-passing record must not carry unreviewed observations')
                    if status == 'failed' or (kind == 'route' and status == 'external'):
                        need(reason in FAIL_REASONS, 'missing sanitized failure category')
                        failures[(kind, status, reason)] += 1
                    else:
                        allowed = {'unmeasured', 'blocked'} | ({'unavailable', 'unknown'} if kind == 'route' else set())
                        need(status in allowed and reason in BLOCK_REASONS, 'unsupported result or missing sanitized blocker category')
                        blocked[(kind, status, reason)] += 1
            if remain:
                blocked[(kind, 'missing', 'unreported-row')] += len(remain)
            if kind == 'route':
                required = {(s, r) for s in SAMPLES for r in ids[s]}
                if required - exercised:
                    blocked[(kind, 'unexercised', 'no-role-completed-action')] += len(required - exercised)
    problems = [{'kind': k, 'status': s, 'reason': r, 'count': n} for (k, s, r), n in sorted((failures + blocked).items())]
    return {'status': 'failed' if failures else 'blocked' if blocked else 'passed', 'errors': problems,
            'candidate': candidate, 'matrix_sha256': file_hash(matrix_bytes), 'devices': len(devices), 'observed': dict(counts)}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    subs = parser.add_subparsers(dest='command', required=True)
    for command in ('template', 'verify'):
        x = subs.add_parser(command, help='create an unmeasured worksheet' if command == 'template' else 'verify a sealed, human-reviewed lab archive')
        x.add_argument('--bundle', type=Path, required=True)
        x.add_argument('--platform', choices=('windows', 'android', 'harmony'), required=True)
        x.add_argument('--arch', required=True)
        x.add_argument('--version')
        x.add_argument('--source-sha')
        x.add_argument('--artifact', action='append', metavar='KIND=SHA256')
        x.add_argument('--windows-version', action='append', metavar='RELEASE')
        x.add_argument('--inventory', action='append', metavar='A_OR_B=SHA256')
        if command == 'template':
            x.add_argument('--inventory-dir', type=Path, help='independently reviewed route lock directory (default: repository lock)')
    x = subs.add_parser('hashes', help='print hashes for named report slots; never verifies results or changes the archive')
    x.add_argument('--bundle', type=Path, required=True)
    args = parser.parse_args(argv)
    try:
        if args.command == 'hashes':
            matrix = decode(raw_file(args.bundle / 'matrix.json', MIB))
            devices = items(matrix.get('devices'), 'device inventory', MAX_DEVICES)
            aliases = [word(d['id'], 'device ID', r'device-[a-z0-9][a-z0-9-]{0,23}') for d in devices]
            names = {base_name(d, k) for d in aliases for k in DATA_KINDS}
            verify_archive_layout(args.bundle, names)
            result = {'status': 'not-verified', 'reports': {n: file_hash(raw_file(args.bundle / n)) for n in sorted(names)}}
        else:
            draft = args.command == 'template'
            candidate = identity(args.platform, args.arch, args.version, args.source_sha, args.artifact, args.windows_version, draft)
            pins = pairs(args.inventory, SAMPLES)
            result = template(args.bundle, candidate, pins, args.inventory_dir) if draft else verify(args.bundle, candidate, pins)
    except Problem as exc:
        result = {'status': exc.status, 'errors': [str(exc)]}
    except (KeyError, TypeError, OSError, ValueError, OverflowError, RecursionError, AttributeError):
        result = {'status': 'failed', 'errors': ['unreadable archive or unexpected evidence structure']}
    print(json.dumps(result, ensure_ascii=True, allow_nan=False, sort_keys=True))
    return 1 if result['status'] == 'failed' else 2 if result['status'] == 'blocked' else 0


if __name__ == '__main__':
    raise SystemExit(main())
