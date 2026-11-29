"""Run the built M0 packages on Windows x64 (CPython 3.11+, standard library).

From the checkout root: python tools/m0/run_windows_probe.py [--evidence NEW.json]
--check-only verifies the built packages and runs in-memory negative controls; no GUI or writes.
Live exit codes: 0 = all measured controls passed; 1 = failure; 3 = four stores passed
but service-worker registration was not demonstrated. No output file is ever replaced.
"""
from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import struct
import subprocess
import sys
import tempfile
import time
import uuid
import zipfile

ROOT = Path(__file__).resolve().parents[2]
ARTIFACTS = ROOT / 'artifacts' / 'windows'
EXE = 'NarraFork.M0.exe'
FILES = (EXE, 'Microsoft.Web.WebView2.Core.dll', 'Microsoft.Web.WebView2.WinForms.dll',
         'WebView2Loader.dll', 'LICENSE.txt', 'NOTICE.txt')
ORIGIN = 'https://m0.connector.invalid'
STORES = ('cookie', 'localStorage', 'indexedDB', 'cacheStorage')
PHASES = ('single', 'seed', 'cold', 'verify')
TWO, MIRROR, NATIVE, EMPTY = ('two-live-user-data-folders', 'two-native-a-windows-share-profile',
                              'native-window-and-synthetic-document', 'empty-document-in-native-view')
# ID, partition, operation, expected marker alias, mount, prerequisite positive SW seed.
SAMPLES = {
    'single': (),
    'seed': (
        ('a-fresh', 'A', 'read', None, 'a', None),
        ('b-fresh', 'B', 'read', None, 'b', None),
        ('a-write', 'A', 'write', 'A', 'a', None),
        ('b-cannot-read-a', 'B', 'read', None, 'b', 'A'),
        ('second-a-window-shares-at-b-mount', 'A', 'read', 'A', 'b', 'A'),
        ('b-at-identical-url-still-empty', 'B', 'read', None, 'b', 'A'),
        ('b-write', 'B', 'write', 'B', 'b', None),
        ('a-after-b-write', 'A', 'read', 'A', 'a', 'A'),
        ('only-a-window-still-shares', 'A', 'read', 'A', 'b', 'A'),
        ('b-live-with-no-a-windows', 'B', 'read', 'B', 'b', 'B'),
        ('a-after-last-window-closed', 'A', 'read', 'A', 'shared', 'A'),
    ),
    'cold': (
        ('cold-a-before-any-write', 'A', 'read', 'A', 'shared', 'A'),
        ('cold-b-before-any-write', 'B', 'read', 'B', 'shared', 'B'),
        ('a-explicitly-cleared', 'A', 'read', None, 'shared', 'A'),
        ('b-after-a-clear', 'B', 'read', 'B', 'shared', 'B'),
    ),
    'verify': (
        ('a-clear-remains', 'A', 'read', None, 'shared', 'A'),
        ('b-marker-remains', 'B', 'read', 'B', 'shared', 'B'),
        ('a-reseed-for-reciprocal-control', 'A', 'write', 'A', 'shared', None),
        ('b-explicitly-cleared', 'B', 'read', None, 'shared', 'B'),
        ('a-after-b-clear', 'A', 'read', 'A', 'shared', 'A'),
        ('b-clear-remains-after-last-close', 'B', 'read', None, 'shared', 'B'),
        ('a-marker-remains-after-b-close', 'A', 'read', 'A', 'shared', 'A'),
    ),
}
EXPECTED = {p: [TWO, *(r[0] for r in rows), NATIVE] for p, rows in SAMPLES.items()}
EXPECTED['single'] = [EMPTY, NATIVE]
EXPECTED['seed'].insert(EXPECTED['seed'].index('second-a-window-shares-at-b-mount'), MIRROR)
# The middle A in seed is a second controller in the first A browser, not a second exit.
ENV_SLOTS = {'single': 'A', 'seed': 'ABAA', 'cold': 'AB', 'verify': 'ABAB'}
EXIT_ENVS = {'single': (0,), 'seed': (0, 3, 1), 'cold': (0, 1), 'verify': (0, 1, 2, 3)}
RESOURCE_KEYS = ('documents', 'scripts', 'deniedResources', 'deniedNavigations', 'processFailures')
MISSING = object()
VERSION = r'[0-9]{1,5}(?:\.[0-9]{1,5}){3}'
RUN_ID = r'[a-f0-9]{32}'
SW_STATUSES = {'observed', 'unavailable', 'no-worker', 'not-activated'} | {
    'registration-' + e for e in ('TypeError', 'Error', 'DOMException', 'SecurityError', 'NotAllowedError',
                                  'InvalidStateError', 'NetworkError', 'AbortError', 'NotSupportedError',
                                  'NotFoundError', 'TimeoutError', 'QuotaExceededError', 'UnknownError',
                                  'InvalidAccessError', 'OperationError', 'SyntaxError', 'DataError')}


class Invalid(ValueError):
    """Only locally defined diagnostic codes may reach public evidence."""


def need(ok: bool, code: str) -> None:
    if not ok:
        raise Invalid(code)


def matches(pattern, value):
    return isinstance(value, str) and re.fullmatch(pattern, value, re.ASCII) is not None


def uint(value, positive=False):
    return type(value) is int and value >= int(positive)


def obj(value):
    return value if type(value) is dict else {}


def arr(value):
    return value if type(value) is list else []


def reject_constant(_):
    raise Invalid('nonstandard-json-number')


def unique_pairs(pairs):
    data = {}
    for key, value in pairs:
        need(key not in data, 'duplicate-json-key')
        data[key] = value
    return data


def plain(path, directory=False):
    s = path.lstat()
    need(not getattr(s, 'st_file_attributes', 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT and
         (stat.S_ISDIR(s.st_mode) if directory else stat.S_ISREG(s.st_mode)), 'not-a-plain-file-or-directory')
    return s


def plain_ancestors(path):
    for entry in (*reversed(path.parents), path):
        plain(entry, True)


def read_json(path):
    need(0 < plain(path).st_size <= 4 * 1024 * 1024, 'bad-json-size')
    data = path.read_bytes()
    value = json.loads(data.decode('utf-8-sig'), object_pairs_hook=unique_pairs, parse_constant=reject_constant)
    need(type(value) is dict, 'expected-json-object')
    return value, hashlib.sha256(data).hexdigest()


def file_measure(path):
    size = plain(path).st_size
    with path.open('rb') as f:
        return {'bytes': size, 'sha256': hashlib.file_digest(f, 'sha256').hexdigest()}


def pe_info(path):
    with path.open('rb') as f:
        need(f.read(2) == b'MZ', 'bad-pe-header')
        f.seek(60)
        pe, = struct.unpack('<I', f.read(4))
        f.seek(pe)
        need(f.read(4) == b'PE\0\0', 'bad-pe-signature')
        machine, = struct.unpack('<H', f.read(2))
        optional = pe + 24
        f.seek(optional)
        magic, = struct.unpack('<H', f.read(2))
        need(magic in (0x10b, 0x20b), 'bad-pe-optional-header')
        f.seek(optional + 68)
        subsystem, = struct.unpack('<H', f.read(2))
        dirs = optional + (96 if magic == 0x10b else 112)
        f.seek(dirs - 4)
        count, = struct.unpack('<I', f.read(4))
        cert_bytes = 0
        if count > 4:
            f.seek(dirs + 4 * 8 + 4)
            cert_bytes, = struct.unpack('<I', f.read(4))
    return {'machine': f'0x{machine:04X}', 'subsystem': subsystem, 'embeddedCertificateTableBytes': cert_bytes}


def packages():
    """Cross-check the manifest, pinned SDK, actual loose files, ZIP and every ZIP member."""
    plain_ancestors(ARTIFACTS)
    m, sha = read_json(ARTIFACTS / 'package-report.json')
    lock, _ = read_json(ROOT / 'apps' / 'windows' / 'sdk.lock.json')
    sdk = obj(m.get('sdk'))
    need(m.get('schemaVersion') == 1 and m.get('platform') == 'Windows' and m.get('architecture') == 'x64',
         'package-report-format')
    need(sdk == lock and sdk.get('id') == 'Microsoft.Web.WebView2' and matches(VERSION, sdk.get('version')) and
         uint(sdk.get('bytes'), True) and matches(r'[A-Za-z0-9+/]{86}==', sdk.get('sha512Base64')), 'sdk-lock')
    deps = obj(m.get('runtimeDependencies'))
    need(all(deps.get(k) is False for k in ('browserEngineIncluded', 'bootstrapperIncluded',
                                               'standaloneRuntimeInstallerIncluded')), 'runtime-package-boundary')
    ps = arr(m.get('packages'))
    need(len(ps) == 2, 'package-count')
    measured = {}
    for variant in ('empty', 'probe'):
        rows = [obj(p) for p in ps if obj(p).get('variant') == variant]
        need(len(rows) == 1, 'package-identity')
        p = rows[0]
        name = 'x64-' + variant
        folder = ARTIFACTS / name
        plain(folder, True)
        need(p.get('directory') == name and p.get('architecture') == 'x64' and p.get('executable') == EXE and
             p.get('executableSignature') == 'unsigned', 'package-identity')
        need(set(f.name for f in folder.iterdir()) == set(FILES), 'unexpected-loose-package-inventory')
        meta = arr(p.get('files'))
        need(len(meta) == len(FILES), 'package-inventory-count')
        archive = ARTIFACTS / (name + '.zip')
        archive_info = {'path': archive.name, **file_measure(archive)}
        need(archive_info == p.get('zip'), 'zip-does-not-match-manifest')
        payload = []
        with zipfile.ZipFile(archive) as z:
            need(Counter(z.namelist()) == Counter(FILES), 'unexpected-zip-inventory')
            for filename in FILES:
                rows = [obj(record) for record in meta if obj(record).get('path') == filename]
                need(len(rows) == 1, 'manifest-file-missing-or-duplicated')
                f = folder / filename
                info = {'path': filename, **file_measure(f)}
                if f.suffix in ('.exe', '.dll'):
                    info['pe'] = pe_info(f)
                need(rows[0] == info, 'loose-file-does-not-match-manifest')
                need(z.getinfo(filename).file_size == info['bytes'], 'zip-entry-size')
                with z.open(filename) as member:
                    need(hashlib.file_digest(member, 'sha256').hexdigest() == info['sha256'], 'zip-entry-sha256')
                payload.append(info)
        need(payload[0]['pe'] == {'machine': '0x8664', 'subsystem': 2, 'embeddedCertificateTableBytes': 0} and
             payload[3]['pe']['machine'] == '0x8664', 'not-unsigned-x64-gui-with-x64-loader')
        raw = sum(f['bytes'] for f in payload)
        need(p.get('rawBytes') == raw and all(p.get(k, MISSING) is None for k in
             ('installedBytes', 'firstRunAdditionalDownloadBytes')), 'manifest-measurement-boundary')
        measured[variant] = {'files': payload, 'rawBytes': raw, 'zip': archive_info,
                             'installedBytes': None, 'firstRunAdditionalDownloadBytes': None}
    need(measured['empty']['files'][1:] == measured['probe']['files'][1:], 'different-sdk-payloads')
    delta = {k: a - b for k, a, b in [('raw', measured['probe']['rawBytes'], measured['empty']['rawBytes']),
                                      ('zip', measured['probe']['zip']['bytes'], measured['empty']['zip']['bytes'])]}
    need(m.get('probeMinusEmptyBytes') == delta, 'manifest-package-delta')
    return {'packageReportSha256': sha, 'architecture': 'x64',
            'sdk': {k: sdk[k] for k in ('id', 'version', 'bytes', 'sha512Base64')},
            'packages': measured, 'probeMinusEmptyBytes': delta, 'evergreenEngineIncluded': False,
            'runtimeInstallerIncluded': False, 'incrementalEvergreenDownloadBytes': None}


@dataclass
class ProcessResult:
    pid: int
    start_ticks: int
    exit_code: int
    job_processes: int
    job_drained: bool
    forced: bool


def launch(argv, cwd, env, timeout):
    """Assign our suspended process to a private non-breakaway kill-on-close Job before it runs."""
    import _winapi
    import ctypes as c
    from ctypes import wintypes as w

    class BasicLimits(c.Structure):
        _fields_ = [('user', c.c_int64), ('job_time', c.c_int64), ('flags', w.DWORD),
                    ('min_ws', c.c_size_t), ('max_ws', c.c_size_t), ('active_limit', w.DWORD),
                    ('affinity', c.c_size_t), ('priority', w.DWORD), ('scheduling', w.DWORD)]

    class ExtendedLimits(c.Structure):
        _fields_ = [('basic', BasicLimits), ('io', c.c_uint64 * 6), ('memory_limits', c.c_size_t * 4)]

    class Accounting(c.Structure):
        _fields_ = [('times', c.c_int64 * 4), ('page_faults', w.DWORD), ('total', w.DWORD),
                    ('active', w.DWORD), ('terminated', w.DWORD)]

    k = c.WinDLL('kernel32', use_last_error=True)

    def native(name, result, *args):
        proc = getattr(k, name)
        proc.restype, proc.argtypes = result, args
        return proc

    handle, ptr, dw = w.HANDLE, c.c_void_p, w.DWORD
    create_job = native('CreateJobObjectW', handle, ptr, w.LPCWSTR)
    set_job = native('SetInformationJobObject', w.BOOL, handle, c.c_int, ptr, dw)
    assign = native('AssignProcessToJobObject', w.BOOL, handle, handle)
    query_job = native('QueryInformationJobObject', w.BOOL, handle, c.c_int, ptr, dw, ptr)
    stop_job = native('TerminateJobObject', w.BOOL, handle, w.UINT)
    get_times = native('GetProcessTimes', w.BOOL, handle, ptr, ptr, ptr, ptr)
    resume = native('ResumeThread', dw, handle)

    def checked(result):
        if not result:
            raise c.WinError(c.get_last_error())
        return result

    job = checked(create_job(None, None))
    proc = thread = None
    assigned = False
    try:
        limits = ExtendedLimits()
        limits.basic.flags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE; no breakaway flags.
        checked(set_job(job, 9, c.byref(limits), c.sizeof(limits)))
        proc, thread, pid, _ = _winapi.CreateProcess(str(argv[0]), subprocess.list2cmdline(list(map(str, argv))),
            None, None, False, 0x4 | 0x400, env, str(cwd), subprocess.STARTUPINFO())
        checked(assign(job, proc))
        assigned = True
        stamps = [c.c_uint64() for _ in range(4)]
        checked(get_times(proc, *(c.byref(t) for t in stamps)))
        need(resume(thread) == 1, 'could-not-resume-owned-process')
        waited = _winapi.WaitForSingleObject(proc, timeout * 1000)
        forced = waited != _winapi.WAIT_OBJECT_0
        if forced:
            checked(stop_job(job, 124))
            need(_winapi.WaitForSingleObject(proc, 15000) == _winapi.WAIT_OBJECT_0, 'host-timeout-drain')
        code = _winapi.GetExitCodeProcess(proc)
        counts = Accounting()
        deadline = time.monotonic() + 20
        while True:
            checked(query_job(job, 1, c.byref(counts), c.sizeof(counts), None))
            if not counts.active or time.monotonic() >= deadline:
                break
            time.sleep(0.05)
        return ProcessResult(pid, stamps[0].value, code, counts.total, counts.active == 0, forced)
    finally:
        if proc is not None and not assigned:  # Never let an uncontained, still-suspended child run.
            _winapi.TerminateProcess(proc, 125)
            _winapi.WaitForSingleObject(proc, 15000)
        for h in (thread, proc, job):
            if h is not None:
                _winapi.CloseHandle(h)


def filetime(utc):
    if not matches(r'[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{7}Z', utc):
        return None
    try:
        seconds = datetime.fromisoformat(utc[:19]).replace(tzinfo=timezone.utc) - datetime(1601, 1, 1, tzinfo=timezone.utc)
    except ValueError:
        return None
    return (seconds.days * 86400 + seconds.seconds) * 10_000_000 + int(utc[20:27])


def alias(value, run_id):
    if value is None:
        return None
    if value is MISSING:
        return 'not-reported'
    for name in 'AB':
        if value == 'm0-' + name.lower() + '-' + run_id:
            return name
    return 'invalid-marker'  # Never copy arbitrary storage/registration values, even on failure.


def worker_control(sample, sw, run_id, seeded):
    cid, slot, op, expected, _, requires = sample
    status = sw.get('status')
    known = type(status) is str and status in SW_STATUSES
    value = alias(sw.get('value', MISSING), run_id)
    observed = known and status == 'observed'
    group = ('writePositive' if op == 'write' else 'markerReadPositive' if expected else
             'absenceNegative' if requires else 'freshBaseline')
    if not known or value in ('invalid-marker', 'not-reported') or (value is not None and (not observed or value != expected)):
        verdict = 'failed'
    elif op == 'write':
        if observed and value == expected:
            seeded.add(slot)
            verdict = 'passed'
        else:
            verdict = 'failed' if slot in seeded else 'not-demonstrated'
    elif requires and requires not in seeded:
        verdict = 'not-demonstrated'
    elif observed and value == expected:
        verdict = 'passed' if requires else 'observed-empty'
    else:
        verdict = 'failed' if requires or slot in seeded else 'not-demonstrated'
    return {'status': status if known else 'unrecognized-or-missing', 'value': value, 'control': group,
            'requiresPriorSeed': requires, 'verdict': verdict}


class Audit:
    def __init__(self):
        self.errors = []

    def test(self, condition, code):
        if not condition and code not in self.errors:
            self.errors.append(code)
        return bool(condition)


def clean_machine(m, test):
    out = {}
    os_name = m.get('os')
    os_re = (r'(?:Microsoft )?Windows (?:Server 20[0-9]{2}(?: R2)?|10|11)'
             r'(?: (?:Standard|Datacenter|Enterprise|Azure Edition|Evaluation|Essentials|Foundation|Core|'
             r'Professional|Pro|Home|Education|IoT|LTSC|N|for Workstations|Single Language))*')
    if test(matches(os_re, os_name), 'machine.os'):
        out['os'] = os_name
    for key in ('build', 'revision', 'frameworkRelease'):
        v = m.get(key)
        if test((uint(v) and v <= 99_999_999) or matches(r'[0-9]{1,8}', v), 'machine.' + key):
            out[key] = int(v)
    for key in ('elevated', 'interactive', 'remoteSession'):
        v = m.get(key)
        if test(type(v) is bool, 'machine.' + key):
            out[key] = v
    if test(m.get('processArchitecture') == 'x64', 'machine.processArchitecture'):
        out['processArchitecture'] = 'x64'
    if test(matches(VERSION, m.get('clr')), 'machine.clr'):
        out['clr'] = m['clr']
    return out


def inspect_phase(raw, phase, run_id, proc, package, audit, history, phase_dir):
    """Keep independent measurements even when the host exits on its first failed assertion."""
    variant = 'empty' if phase == 'single' else 'probe'
    errors = Audit()
    test = errors.test
    test(raw.get('schemaVersion') == 2 and raw.get('variant') == variant and raw.get('phase') == phase, 'host-identity')
    test(matches(RUN_ID, run_id) and raw.get('runId') == run_id, 'run-id')
    start = filetime(raw.get('hostStartUtc'))
    identity = (proc.pid, proc.start_ticks)
    bound = uint(raw.get('hostProcessId'), True) and raw['hostProcessId'] == proc.pid and start == proc.start_ticks
    test(bound and identity not in history['hosts'], 'host-pid-and-creation-time')
    history['hosts'].add(identity)
    test(proc.job_drained and not proc.forced and proc.job_processes >= 1 + len(EXIT_ENVS[phase]),
         'host-or-descendants-not-fully-exited')
    test(proc.exit_code == 0, 'nonzero-host-exit')
    test(raw.get('result') == 'pass' and 'error' not in raw, 'host-reported-failure')
    retain = phase in ('seed', 'cold')
    test(raw.get('profilesRetainedForNextPhase') is retain and raw.get('profilesRemoved') is (not retain), 'profile-transition')
    test(raw.get('origin') == ORIGIN and raw.get('visibleNativeForm') is True, 'origin-or-native-form')
    exe_sha = package['packages'][variant]['files'][0]['sha256']
    exe_ok = test(raw.get('executableSha256') == exe_sha, 'host-executable-sha256')
    sdk = package['sdk']['version']
    test(raw.get('sdkAssembly') == sdk, 'host-sdk-assembly')
    machine = clean_machine(obj(raw.get('machine')), test)
    if history['machine'] is None:
        history['machine'] = machine
    test(machine == history['machine'], 'machine-changed')
    resources = {}
    for k in RESOURCE_KEYS:
        v = obj(raw.get('resources')).get(k)
        if test(uint(v), 'resources.' + k):
            resources[k] = v
    test(resources.get('documents', 0) >= (1 if phase == 'single' else 2) and resources.get('processFailures') == 0
         and (phase == 'single' or resources.get('scripts', 0) > 0), 'document-resources-or-process-failure')
    envs = [obj(e) for e in arr(raw.get('environments'))]
    env_slots = ENV_SLOTS[phase]
    test([e.get('slot') for e in envs] == list(env_slots), 'environment-inventory')
    for i, (slot, e) in enumerate(zip(env_slots, envs)):
        rel = e.get('profileRelativeToRun')
        valid_rel = (isinstance(rel, str) and rel.startswith('partition-' + slot + '/') and '\\' not in rel and
                     ':' not in rel and not set(rel.split('/')).intersection(('', '.', '..')))
        test(e.get('controllerHandleCreated') is True and e.get('userDataFolder') == 'partition-' + slot and
             valid_rel and uint(e.get('browserProcessId'), True), 'environment.' + str(i))
        if valid_rel:
            key = (variant, slot)
            test(history['profiles'].setdefault(key, rel) == rel, 'logical-profile-changed')
        rt = e.get('runtime')
        if test(matches(VERSION, rt), 'runtime-version'):
            if history['runtime'] is None:
                history['runtime'] = rt
            test(history['runtime'] == rt, 'runtime-version-changed')
    if phase == 'seed' and len(envs) >= 3:
        test(envs[0].get('browserProcessId') == envs[2].get('browserProcessId'), 'mirror-browser-identity')
    exit_clock = EXIT_ENVS[phase]
    exits = [obj(e) for e in arr(raw.get('browserExits'))]
    test(len(exits) == len(exit_clock), 'browser-exit-count')
    exit_proof = []
    for i, e in enumerate(exits):
        idx = exit_clock[i] if i < len(exit_clock) else -1
        slot = env_slots[idx] if idx >= 0 else None
        count = e.get('observedProcessCount')
        mapped = (0 <= idx < len(envs) and e.get('slot') == slot and uint(e.get('browserProcessId'), True)
                  and e['browserProcessId'] == envs[idx].get('browserProcessId'))
        test(mapped and e.get('kind') == 'Normal' and uint(count, True) and e.get('allObservedExited') is True,
             'browser-exit.' + str(i))
        exit_proof.append({'slot': slot, 'matchedOpenedBrowser': mapped, 'normal': e.get('kind') == 'Normal',
                           'observedProcessCount': count if uint(count) else None,
                           'allObservedExited': e.get('allObservedExited') is True})
    check_rows = [obj(r) for r in arr(raw.get('checks'))]
    ids = [r.get('id') for r in check_rows]
    test(ids == EXPECTED[phase], 'missing-duplicate-unexpected-or-out-of-order-checks')
    known = {r[0]: r for r in SAMPLES[phase]}
    checks = []
    for row in check_rows:
        cid = row.get('id')
        if not isinstance(cid, str) or cid not in EXPECTED[phase]:
            continue
        actual = obj(row.get('actual'))
        passed = row.get('passed') is True
        test(passed, cid + '.host-check')
        item = {'id': cid, 'hostPassed': passed}
        if cid in known:
            definition = known[cid]
            _, slot, op, expect, mount, _ = definition
            doc = obj(actual.get('document'))
            context = (actual.get('slot') == slot and actual.get('operation') == op and
                       alias(actual.get('expected', MISSING), run_id) == expect and doc.get('origin') == ORIGIN and
                       doc.get('href') == ORIGIN + '/' + mount + '/' and doc.get('topLevel') is True and
                       doc.get('secureContext') is True)
            test(context, cid + '.document-context')
            values = obj(doc.get('values'))
            observed = {k: alias(values.get(k, MISSING), run_id) for k in STORES}
            same = set(values) == set(STORES) and all(v == expect for v in observed.values())
            test(same, cid + '.four-store-values')
            sw = worker_control(definition, obj(doc.get('serviceWorker')), run_id, history['swSeeded'])
            history['sw'].append((phase, cid, slot, sw))
            item.update(slot=slot, operation=op, expected=expect, mount='/' + mount + '/', contextMatched=context,
                        values=observed, allFourMatched=same, serviceWorker=sw)
        elif cid == TWO:
            left, right = actual.get('leftBrowser'), actual.get('rightBrowser')
            ok = (len(envs) >= 2 and actual.get('left') == 'partition-A' and actual.get('right') == 'partition-B' and
                  uint(left, True) and uint(right, True) and left != right and left == envs[0].get('browserProcessId') and
                  right == envs[1].get('browserProcessId'))
            item['distinctAssignedFoldersAndLiveBrowsers'] = test(ok, cid + '.actual')
        elif cid == MIRROR:
            for k in ('separateNativeWindows', 'sameRuntimeProcess', 'sameProfile'):
                item[k] = test(actual.get(k) is True, cid + '.' + k)
        elif cid == EMPTY:
            item['nativeFixtureDocumentMatched'] = test(actual.get('top') is True and actual.get('title') == 'M0 empty'
                and actual.get('href') == ORIGIN + '/empty/', cid + '.actual')
        elif cid == NATIVE:
            item['nativeDocumentMatched'] = test(actual.get('nativeWindowVisible') is True and
                uint(actual.get('documents'), True) and (1 if phase == 'single' else 2) <= actual['documents'] <= resources.get('documents', 0)
                and type(actual.get('processFailures')) is int and actual['processFailures'] == 0, cid + '.actual')
        checks.append(item)
    captures = [obj(r) for r in arr(raw.get('captures'))]
    slots = ('A',) if phase == 'single' else ('A', 'B')
    test(len(captures) == len(slots), 'capture-count')
    hashes = {}
    for slot in slots:
        name = variant + '-' + slot + '.png'
        rows = [r for r in captures if r.get('file') == name]
        if not test(len(rows) == 1, 'capture-inventory.' + slot):
            continue
        try:
            path = phase_dir / name  # Never construct a path from a report field.
            info = file_measure(path)
            with path.open('rb') as f:
                png = f.read(8) == b'\x89PNG\r\n\x1a\n'
            if test(png and info['bytes'] > 8 and all(rows[0].get(k) == v for k, v in info.items()), 'capture-hash.' + slot):
                hashes[slot] = info['sha256']
        except (OSError, Invalid):
            test(False, 'capture-unreadable.' + slot)
    public = {'variant': variant, 'phase': phase, 'result': 'passed' if not errors.errors else 'failed',
              'hostResult': raw.get('result') if raw.get('result') in ('pass', 'fail') else 'not-reported',
              'hostExitCode': proc.exit_code, 'hostMatchedByProcessHandleAndCreationTime': bound,
              'jobObservedProcesses': proc.job_processes, 'jobActiveProcessesReachedZero': proc.job_drained,
              'forcedTermination': proc.forced, 'executableSha256': exe_sha if exe_ok else None,
              'profilesRetainedForNextPhase': raw.get('profilesRetainedForNextPhase') if type(raw.get('profilesRetainedForNextPhase')) is bool else None,
              'profilesRemoved': raw.get('profilesRemoved') if type(raw.get('profilesRemoved')) is bool else None,
              'resources': resources, 'browserExits': exit_proof, 'captureSha256': hashes, 'checks': checks,
              'validationErrors': errors.errors}
    failure = obj(raw.get('error'))
    if failure:
        safe_stages = [*EXPECTED[phase], 'startup', 'profile-override-preflight', 'open-A', 'open-B', 'navigate-A',
                       'navigate-B', 'clear-profile-A', 'clear-profile-B']
        safe_exceptions = ['InvalidOperationException', 'IOException', 'TimeoutException', 'COMException',
                           'UnauthorizedAccessException', 'OperationCanceledException', 'ArgumentException',
                           'DirectoryNotFoundException', 'FileNotFoundException', 'PathTooLongException']
        public['hostFailure'] = {'stage': failure.get('stage') if failure.get('stage') in safe_stages else 'other',
                                 'type': failure.get('type') if failure.get('type') in safe_exceptions else 'other'}
    reported_bytes = raw.get('profileLogicalBytesAfterShutdown')
    public['profileLogicalBytesAfterShutdown'] = reported_bytes if uint(reported_bytes) else None
    for error in errors.errors:
        audit.test(False, phase + ':' + error)
    return public


def history():
    return {'hosts': set(), 'profiles': {}, 'machine': None, 'runtime': None, 'sw': [], 'swSeeded': set()}


def worker_summary(h):
    all_rows = h['sw']
    required = [(p, s[0]) for p in PHASES for s in SAMPLES[p]]
    inventory_ok = [(p, cid) for p, cid, _, _ in all_rows] == required
    controls = {}
    for group in ('writePositive', 'markerReadPositive', 'absenceNegative', 'freshBaseline'):
        rows = [sw['verdict'] for _, _, _, sw in all_rows if sw['control'] == group]
        controls[group] = dict(Counter(rows))
    if any(sw['verdict'] == 'failed' for _, _, _, sw in all_rows):
        result = 'failed'
    elif (inventory_ok and h['swSeeded'] == {'A', 'B'} and all(controls.values()) and
          all(sw['verdict'] in ('passed', 'observed-empty') for _, _, _, sw in all_rows)):
        result = 'passed'
    else:
        result = 'not-demonstrated'
    return {'result': result, 'partitionsWithSuccessfulWrite': sorted(h['swSeeded']), 'controls': controls,
            'allExpectedObservationsPresent': inventory_ok, 'fetchOwnership': 'not-tested',
            'scope': 'Registration/activated script marker only. An empty read is not a positive registration or proof of fetch ownership.'}


def finish(evidence, audit, h):
    phases = evidence['phases']
    hard = not audit.errors and [p['phase'] for p in phases] == list(PHASES) and len(h['hosts']) == len(PHASES)
    sw = worker_summary(h)
    stores = [c for p in phases for c in p.get('checks', []) if 'values' in c]
    complete_stores = [c['id'] for c in stores] == [r[0] for p in PHASES for r in SAMPLES[p]]
    store_results = {}
    for key in STORES:
        mismatches = [c['id'] for c in stores if c['values'][key] != c['expected'] or not c['contextMatched']]
        store_results[key] = {'result': 'failed' if mismatches else 'passed' if hard and complete_stores else 'not-demonstrated',
                              'mismatches': mismatches, 'observations': len(stores)}
    for phase in phases:
        # The signed-off host/fixture assertions intentionally do not adjudicate SW registration.
        phase['hostAndFixtureResult'] = phase['result']
        rows = [r['verdict'] for p, _, _, r in h['sw'] if p == phase['phase']]
        if 'failed' in rows:
            phase['result'] = 'failed'
        elif 'not-demonstrated' in rows and phase['result'] == 'passed':
            phase['result'] = 'partial'
    machine = h['machine']
    evidence.update(machine=machine, webView2RuntimeVersion=h['runtime'], fourStoreControls=store_results,
                    serviceWorkerRegistration=sw, validationErrors=audit.errors,
                    serverAdministratorRun=bool(machine and 'Server' in machine.get('os', '') and machine.get('elevated')),
                    result='failed' if not hard or not complete_stores or sw['result'] == 'failed'
                           else 'passed' if sw['result'] == 'passed' else 'partial')
    return {'passed': 0, 'failed': 1, 'partial': 3}[evidence['result']]


def profile_transition(temp, run_id, phase, exe_hash, before):
    """Inspect only the private run's direct children and known synthetic ownership files, never a user profile."""
    need(matches(RUN_ID, run_id), 'invalid-profile-token')
    prefix = 'NarraFork-Connector-M0-'
    root = temp / (prefix + run_id)
    retained = phase in (('cold', 'verify') if before else ('seed', 'cold'))
    expected = {root.name} if retained else set()
    plain(temp, True)
    need({p.name for p in temp.iterdir() if p.name.lower().startswith(prefix.lower())} == expected,
         'unexpected-owned-profile-root-state')
    if retained:
        plain(root, True)
        for slot in 'AB':
            plain(root / ('partition-' + slot), True)
        handoff = ('seed' if phase == 'cold' else 'cold') if before else phase
        token = ('nf-synthetic-webview-m0/v2:' + run_id + ':' + exe_hash).encode('ascii')
        for name in ('m0-owner', 'completed-' + handoff):
            marker = root / name
            need(plain(marker).st_size == len(token) and marker.read_bytes() == token, 'missing-or-wrong-profile-handoff')
    return 'present-with-matching-owner-and-completion' if retained else 'absent'


def evidence_target(arg):
    if arg is None:
        return None
    path = Path(os.path.abspath(arg))
    # The caller may publish one new file in the checkout, not append to an old run or payload.
    need(path.is_relative_to(ROOT) and path.suffix.lower() == '.json' and not os.path.lexists(path),
         'evidence-must-be-a-new-checkout-json')
    for part in path.relative_to(ROOT).parts:
        need(part == part.rstrip('. ') and ':' not in part and part.casefold() != '.git' and not matches(
            r'(?i)(?:con|prn|aux|nul|conin\$|conout\$|(?:com|lpt)[0-9\xb9\xb2\xb3])(?:\..*)?', part), 'invalid-evidence-name')
    if path.is_relative_to(ARTIFACTS):
        parts = path.relative_to(ARTIFACTS).parts
        need(len(parts) == 1, 'do-not-modify-existing-run-or-package')
    plain_ancestors(path.parent)
    return path


def safe_problem(exc):
    # All Invalid codes in this module are constant. Other exceptions can contain paths, usernames or raw data.
    if isinstance(exc, Invalid):
        return str(exc)
    if isinstance(exc, OSError):
        return 'os-error-' + str(getattr(exc, 'winerror', None) or exc.errno or 'unknown')
    return {zipfile.BadZipFile: 'invalid-zip', json.JSONDecodeError: 'invalid-json',
            UnicodeDecodeError: 'invalid-utf8', struct.error: 'invalid-pe'}.get(type(exc), 'invalid-input')


INPUT_ERRORS = (OSError, ValueError, struct.error, zipfile.BadZipFile, RuntimeError, RecursionError)


def live(export):
    need(os.name == 'nt', 'windows-required-for-live-execution')
    plain_ancestors(ARTIFACTS)
    work = Path(tempfile.mkdtemp(prefix='run-', dir=ARTIFACTS))
    relative = work.relative_to(ROOT).as_posix()
    print('Private raw reports/screenshots and public.json: ' + relative, flush=True)
    temp = work / 'temp'
    temp.mkdir()
    env = dict(os.environ, TEMP=str(temp), TMP=str(temp))
    audit, h = Audit(), history()
    evidence = {'schemaVersion': 1, 'measurementDateUtc': datetime.now(timezone.utc).date().isoformat(),
        'experiment': 'M0 Windows engine isolation and cold restart (T00-2 / T00-3)',
        'implementation': 'Unsigned x64 C# WinForms verification host; portable ZIP, not Tauri or a signed distribution.',
        'input': 'Synthetic fixture only; same origin and keys, distinct mounts/profiles A and B; empty, A and B are the only valid values.',
        'provenance': 'Checked host PID and exact creation time from its retained handle. Each suspended host was assigned before resume to a fresh Windows Job without breakaway; subsequent phases require zero active processes and a verified profile handoff.',
        'processSequence': ['x64-empty/NarraFork.M0.exe --self-test <new-report>',
                            *['x64-probe/NarraFork.M0.exe --self-test <new-report> ' + p + ' <same-run-token>' for p in PHASES[1:]]],
        'notEstablished': ['Production login/session, real NF or user profile', 'Tauri host', 'ordinary-user Windows 11',
                           'Windows ARM64', 'signed installer/upgrade', 'service-worker fetch ownership',
                           'incremental Evergreen installation/download size'],
        'packageMeasurement': None, 'phases': []}
    probe_id = uuid.uuid4().hex
    location = 'packages'
    try:
        package = evidence['packageMeasurement'] = packages()
        for phase in PHASES:
            location = phase
            variant = 'empty' if phase == 'single' else 'probe'
            phase_dir = work / ('empty' if phase == 'single' else phase)
            phase_dir.mkdir()
            raw_file = phase_dir / 'host.json'
            exe = ARTIFACTS / ('x64-' + variant) / EXE
            exe_hash = package['packages'][variant]['files'][0]['sha256']
            prior = profile_transition(temp, probe_id, phase, exe_hash, True)
            print('Starting ' + variant + '/' + phase, flush=True)
            proc = launch([exe, '--self-test', raw_file, *([] if phase == 'single' else [phase, probe_id])],
                          phase_dir, env, 300)
            raw, raw_sha = {}, None
            try:
                raw, raw_sha = read_json(raw_file)
            except INPUT_ERRORS as exc:
                audit.test(False, phase + ':raw-report:' + safe_problem(exc))
            run_id = probe_id
            if phase == 'single':
                candidate = raw.get('runId')
                if audit.test(matches(RUN_ID, candidate) and candidate != probe_id, 'single:missing-or-not-independent-run-id'):
                    run_id = candidate
            pub = inspect_phase(raw, phase, run_id, proc, package, audit, h, phase_dir)
            evidence['phases'].append(pub)
            pub.update(rawReportSha256=raw_sha, ownedProfileBeforeLaunch=prior, ownedProfileAfterExit=None)
            try:
                pub['ownedProfileAfterExit'] = profile_transition(temp, run_id, phase, exe_hash, False)
            except INPUT_ERRORS as exc:
                audit.test(False, phase + ':' + safe_problem(exc))
                pub['result'] = 'failed'
            if audit.errors:  # Preserve incomplete evidence; never open an unverified prior profile.
                break
        location = 'post-run-packages'
        audit.test(package == packages(), 'packages-changed-during-run')
    except INPUT_ERRORS as exc:
        audit.test(False, location + ':' + safe_problem(exc))
    exit_code = finish(evidence, audit, h)
    data = (json.dumps(evidence, ensure_ascii=True, indent=2, allow_nan=False) + '\n').encode('utf-8')
    with (work / 'public.json').open('xb') as f:
        f.write(data)
    if export:
        with export.open('xb') as f:
            f.write(data)
        print('Public copy: ' + export.relative_to(ROOT).as_posix())
    print('Result: ' + evidence['result'] + '; four stores: ' + ', '.join(k + '=' + v['result'] for k, v in evidence['fourStoreControls'].items())
          + '; SW registration: ' + evidence['serviceWorkerRegistration']['result'])
    if audit.errors:
        print('Validation: ' + ', '.join(audit.errors))
    return exit_code


def self_check(package):
    """In-memory staged host-shaped inputs, never evidence of engine or profile behavior."""
    from io import BytesIO
    from types import SimpleNamespace

    png = b'\x89PNG\r\n\x1a\n' + b'mock-not-an-engine-screenshot'

    class MockCaptureDirectory:
        def __truediv__(self, _):
            return self

        def open(self, mode):
            return BytesIO(png)

        def lstat(self):
            return SimpleNamespace(st_mode=stat.S_IFREG, st_size=len(png))

    token = '1' * 32
    before = 'a' * 32

    def marker(k, ident):
        return None if k is None else 'm0-' + k.lower() + '-' + ident

    def fixture(phase, h):
        variant = 'empty' if phase == 'single' else 'probe'
        ident = before if phase == 'single' else token
        clock = '2020-01-01T00:00:00.000000' + str(PHASES.index(phase) + 1) + 'Z'
        # Same PID in successive host/browser generations is legal; the retained process handles are distinct.
        proc = ProcessResult(7, filetime(clock), 0, 12, True, False)
        envs = [{'slot': s, 'userDataFolder': 'partition-' + s, 'profileRelativeToRun': 'partition-' + s + '/Default',
                 'browserProcessId': {'A': 30, 'B': 31}[s], 'runtime': '1.2.3.4', 'controllerHandleCreated': True}
                for s in ENV_SLOTS[phase]]
        resources = dict.fromkeys(RESOURCE_KEYS, 0)
        resources.update(documents=4, scripts=3)
        new = {'schemaVersion': 2, 'phase': phase, 'variant': variant, 'runId': ident, 'result': 'pass',
               'origin': ORIGIN, 'visibleNativeForm': True, 'hostProcessId': proc.pid, 'hostStartUtc': clock,
               'sdkAssembly': package['sdk']['version'], 'executableSha256': package['packages'][variant]['files'][0]['sha256'],
               'machine': dict(os='Windows Server 2022 Standard', build='20348', revision=42, frameworkRelease=528449,
                               elevated=True, interactive=True, remoteSession=False, processArchitecture='x64', clr='4.0.30319.42000'),
               'resources': resources, 'environments': envs, 'profilesRetainedForNextPhase': phase in ('seed', 'cold'),
               'profilesRemoved': phase in ('single', 'verify'), 'browserExits': [
                   dict(slot=envs[i]['slot'], browserProcessId=envs[i]['browserProcessId'], kind='Normal',
                        observedProcessCount=2, allObservedExited=True) for i in EXIT_ENVS[phase]],
               'captures': [dict(file=variant + '-' + s + '.png', bytes=len(png), sha256=hashlib.sha256(png).hexdigest())
                            for s in ('A' if phase == 'single' else 'AB')], 'checks': []}
        table = {TWO: dict(left='partition-A', right='partition-B', leftBrowser=30, rightBrowser=31),
                 MIRROR: dict(separateNativeWindows=True, sameRuntimeProcess=True, sameProfile=True),
                 NATIVE: dict(nativeWindowVisible=True, documents=4, processFailures=0),
                 EMPTY: dict(top=True, href=ORIGIN + '/empty/', title='M0 empty')}
        for cid, slot, op, expected, mount, _ in SAMPLES[phase]:
            value = marker(expected, ident)
            table[cid] = dict(slot=slot, operation=op, expected=value, document=dict(href=ORIGIN + '/' + mount + '/',
                origin=ORIGIN, secureContext=True, topLevel=True, values=dict.fromkeys(STORES, value),
                serviceWorker=dict(status='observed', value=value)))
        new['checks'] = [dict(id=cid, passed=True, actual=table[cid]) for cid in EXPECTED[phase]]
        return new, proc, ident

    def stage(edit=None):
        h, audit, e = history(), Audit(), {'phases': []}
        for p in PHASES:
            r, proc, ident = fixture(p, h)
            if edit:
                edit(p, r, proc)
            e['phases'].append(inspect_phase(r, p, ident, proc, package, audit, h, MockCaptureDirectory()))
        code = finish(e, audit, h)
        body = json.dumps(e)
        need(token not in body and before not in body and 'DO-NOT-EXPORT' not in body, 'self-check-public-redaction')
        return code, e

    def seed(edit):
        return lambda p, r, proc: edit(r, proc) if p == 'seed' else None

    def check(r, cid):
        return next(row for row in r['checks'] if row['id'] == cid)

    def doc(r, cid):
        return check(r, cid)['actual']['document']

    need(stage()[0] == 0, 'self-check-complete-positive')
    cases = {
        'missing-check': lambda r, _: r['checks'].pop(2),
        'duplicate': lambda r, _: r['checks'].append(r['checks'][0]),
        'host-check-failed': lambda r, _: check(r, 'a-write').update(passed=False),
        'missing-null-key': lambda r, _: doc(r, 'a-fresh')['values'].pop('cookie'),
        'foreign-marker': lambda r, _: doc(r, 'a-write')['values'].update(cookie='DO-NOT-EXPORT'),
        'stale-token': lambda r, _: doc(r, 'a-write')['values'].update(indexedDB=marker('A', before)),
        'wrong-partition': lambda r, _: doc(r, 'b-cannot-read-a')['values'].update(localStorage=marker('A', token)),
        'wrong-page': lambda r, _: doc(r, 'a-write').update(href='DO-NOT-EXPORT'),
        'false-native-control': lambda r, _: check(r, MIRROR)['actual'].update(sameProfile=False),
        'missing-browser-exit': lambda r, _: r['browserExits'].pop(),
        'missing-browser-count': lambda r, _: r['browserExits'][0].pop('observedProcessCount'),
        'browser-still-live': lambda r, _: r['browserExits'][0].update(allObservedExited=False),
        'unknown-browser': lambda r, _: r['browserExits'][0].update(browserProcessId=88),
        'wrong-creation-time': lambda r, _: r.update(hostStartUtc='2020-01-01T00:00:00.0000001Z'),
        'wrong-pid': lambda r, _: r.update(hostProcessId=8),
        'undrained-job': lambda _, proc: setattr(proc, 'job_drained', False),
        'host-nonzero': lambda _, proc: setattr(proc, 'exit_code', 1),
        'wrong-phase': lambda r, _: r.update(phase='cold'),
        'wrong-run': lambda r, _: r.update(runId=before),
        'wrong-binary': lambda r, _: r.update(executableSha256='0' * 64),
        'wrong-sdk': lambda r, _: r.update(sdkAssembly='2.3.4.5'),
        'wrong-runtime': lambda r, _: r['environments'][0].update(runtime='2.3.4.5'),
        'broken-handoff': lambda r, _: r.update(profilesRetainedForNextPhase=False),
        'screenshot-mismatch': lambda r, _: r['captures'][0].update(sha256='DO-NOT-EXPORT'),
        'missing-machine-key': lambda r, _: r['machine'].pop('remoteSession'),
        'missing-sw': lambda r, _: doc(r, 'a-write').pop('serviceWorker'),
        'sw-leak-after-seed': lambda r, _: doc(r, 'b-cannot-read-a')['serviceWorker'].update(value=marker('A', token)),
        'sw-wrong-positive-read': lambda r, _: doc(r, 'a-after-b-write')['serviceWorker'].update(value=None),
        'sw-stale-token': lambda r, _: doc(r, 'a-write')['serviceWorker'].update(value=marker('A', before)),
    }
    for key, edit in cases.items():
        code, result = stage(seed(edit))
        need(code == 1 and result['result'] == 'failed', 'self-check-negative:' + key)
    def unavailable(p, r, _):
        for row in SAMPLES[p]:
            doc(r, row[0])['serviceWorker'] = dict(status='registration-SecurityError' if row[2] == 'write' else 'observed', value=None)
    code, result = stage(unavailable)
    sw = result['serviceWorkerRegistration']
    need(code == 3 and sw['result'] == 'not-demonstrated' and sw['controls']['absenceNegative'].get('passed', 0) == 0
         and all(v['result'] == 'passed' for v in result['fourStoreControls'].values()), 'self-check-no-positive-controls')
    code, result = stage(lambda p, r, _: doc(r, 'a-reseed-for-reciprocal-control')['serviceWorker'].update(
        status='registration-SecurityError', value=None) if p == 'verify' else None)
    need(code == 1 and result['serviceWorkerRegistration']['result'] == 'failed' and
         all(v['result'] == 'passed' for v in result['fourStoreControls'].values()), 'self-check-lost-write-after-seed')
    print(f'Package bytes, SHA-256 and ZIP contents verified. In-memory staged validator: {len(cases) + 3} cases passed (no WebView run).')


def main():
    cli = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    group = cli.add_mutually_exclusive_group()
    group.add_argument('--check-only', action='store_true', help='Read built packages; run in-memory staged validator tests only.')
    group.add_argument('--evidence', metavar='NEW.json', help='Also write the anonymous result to a new file inside the checkout.')
    args = cli.parse_args()
    try:
        need(Path.cwd() == ROOT, 'run-from-checkout-root')
        if args.check_only:
            self_check(packages())
            return 0
        return live(evidence_target(args.evidence))
    except INPUT_ERRORS as exc:
        print('M0 runner: ' + safe_problem(exc), file=sys.stderr)
        return 1


if __name__ == '__main__':
    sys.exit(main())
