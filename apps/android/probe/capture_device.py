"""M0 probe only. Build/install :probe:assembleDebug first. No install, clear, signing or root.

python capture_device.py --serial SERIAL --gms present --apk PATH --apksigner PATH --out NEW_DIR
Repeat on the authorized non-GMS device with --gms absent and a different directory.
0 = all five stores match; 2 = failed, unavailable, or incomplete, with the actual evidence retained.
"""
import argparse
import hashlib
import json
import os
import re
import tempfile
import subprocess
import sys
import time
import uuid
import zipfile
from pathlib import Path

PACKAGE = 'dev.narrafork.probe'
ORIGIN = 'https://appassets.androidplatform.net'
STORES = ('localStorage', 'cookie', 'indexedDB', 'cacheStorage', 'serviceWorker')
VALUES = {'A', 'B', 'empty', 'error', 'timeout', 'unexpected', 'unavailable'}
A, B, C = 'm0_nf_a', 'm0_nf_b', 'm0_shared_control'
TARGET = {'A-1': ('a', A), 'B-1': ('b', B), 'A-2': ('a', A), 'B-2': ('b', B),
          'A-reopen': ('a', A), 'B-reopen': ('b', B), 'control-A': ('a', C), 'control-B': ('b', C),
          'A-cold': ('a', A), 'B-cold': ('b', B), 'A-after-logout': ('a', A), 'B-after-logout': ('b', B)}
# Independent oracle: don't accept the APK merely because its own expected/observed fields agree.
ROWS = [
    ('baseline-a', 'A-1', 'read', 'empty'), ('baseline-b', 'B-1', 'read', 'empty'),
    ('write-a', 'A-1', 'write-a', 'A'), ('other-mount-empty', 'B-1', 'read', 'empty'),
    ('write-b', 'B-1', 'write-b', 'B'), ('a-after-b-write', 'A-1', 'read', 'A'), ('b-after-a-write', 'B-1', 'read', 'B'),
    ('same-profile-second-a', 'A-2', 'read', 'A'), ('same-profile-second-b', 'B-2', 'read', 'B'),
    ('last-window-reopen-a', 'A-reopen', 'read', 'A'), ('last-window-reopen-b', 'B-reopen', 'read', 'B'),
    ('shared-a-baseline', 'control-A', 'read', 'empty'), ('shared-b-baseline', 'control-B', 'read', 'empty'),
    ('shared-a-write', 'control-A', 'write-a', 'A'), ('shared-b-sees-a', 'control-B', 'read', 'A'),
    ('shared-b-write', 'control-B', 'write-b', 'B'), ('shared-a-sees-b', 'control-A', 'read', 'B'),
    ('cold-original-a', 'A-cold', 'read', 'A'), ('cold-original-b', 'B-cold', 'read', 'B'),
    ('logout-original-b', 'B-after-logout', 'read', 'B'), ('logout-fresh-a', 'A-after-logout', 'read', 'empty'),
    ('logout-recheck-b', 'B-after-logout', 'read', 'B')]


def need(condition, reason):
    if not condition:
        raise ValueError(reason)


def validate(report, run, stops, gms):
    need(report['schema'] == 1 and report['origin'] == ORIGIN and report['run'] == run, 'wrong run/schema/origin')
    need(report['state'] == 'complete' and report['localStorageVerdict'] == 'pass', 'incomplete: ' + report['state'])
    need(report['device']['gms'] == gms and report['device']['abis'] and report['device']['model'], 'device mismatch')
    need(bool(report['provider']['package']) and bool(report['provider']['version']), 'missing provider')
    proc = [report['processes'][p] for p in ('prepare', 'cold', 'logout')]
    need(all(re.fullmatch('[a-f0-9]{32}', p['token']) and p['pid'] > 0 and p['startedElapsedMs'] > 0 for p in proc), 'invalid process')
    need(len({p['token'] for p in proc}) == 3 and proc[0]['startedElapsedMs'] < proc[1]['startedElapsedMs'] < proc[2]['startedElapsedMs'], 'process reused')
    need(len(stops) == 2 and all(s['before'] == [p['pid']] and s['after'] == [] and s['phase'] == phase
         for s, p, phase in zip(stops, proc, ('cold', 'logout'))), 'missing external force-stop proof')
    events = report['events']
    need([x['event'] for x in events] == ['last-window-destroyed', 'renderers-terminated', 'explicit-logout'], 'missing lifecycle steps')
    closed, gone, delete = events
    need(set(closed['views']) == {'A-1', 'A-2', 'B-1', 'B-2'} and closed['remaining'] == 0, 'not all views closed')
    render_views = {'A-reopen', 'B-reopen', 'control-A', 'control-B'}
    need(set(gone['views']) == render_views == set(gone['gone']) and 0 < gone['accepted'] <= gone['handles'] <= 4 and
         all(v['didCrash'] is False for v in gone['gone'].values()), 'missing clean renderer callbacks')
    need(delete['profile'] == A and all(delete[k] is True for k in ('deleted', 'absentBeforeRecreation', 'bStillListed')), 'wrong logout target')
    need(len(report['rows']) == len(ROWS), 'wrong number of observations')
    misses = {store: [] for store in STORES}
    for row, (name, view, op, expected) in zip(report['rows'], ROWS):
        mount, profile = TARGET[view]
        phase = 'logout' if 'after-logout' in view else 'cold' if '-cold' in view else 'prepare'
        need((row['phase'], row['step'], row['view'], row['operation'], row['expected'], row['profile'], row['url']) ==
             (phase, name, view, op, expected, profile, f'{ORIGIN}/nf-{mount}/page.html'), 'wrong operation or partition: ' + name)
        obs = row['observed']
        need(set(obs) == set(STORES) and set(obs.values()) <= VALUES and obs['localStorage'] == expected, 'localStorage/observation mismatch: ' + name)
        if name in ('shared-b-sees-a', 'shared-a-sees-b'):
            need(row['intentionallyShared'] is True and row['isolationWouldReject'] is True, 'negative control did not detect leakage')
        for store in STORES:
            if obs[store] != expected:
                misses[store].append(name)
    for store in STORES:
        actual = report['stores'][store]
        need(actual['matchedAll'] is (not misses[store]) and actual['nonmatchingSteps'] == misses[store], 'invalid summary: ' + store)
    return misses


def command(args, codes=(0,)):
    proc = subprocess.run([str(x) for x in args], capture_output=True, timeout=45, encoding='utf-8', errors='replace', check=False)
    if proc.returncode not in codes:
        raise ValueError(f'{args[0]}: exit {proc.returncode}: {(proc.stderr or proc.stdout)[:300]}')
    return proc.stdout.strip()


WORKSPACE = Path(__file__).resolve().parents[3]
OUTPUT_ROOTS = (WORKSPACE / 'apps/android/probe/build/evidence', WORKSPACE / 'evidence/android/m0')


def checked_output(path, roots=OUTPUT_ROOTS):
    target = path.absolute()
    need('..' not in target.parts and target == target.resolve(), 'output traverses a link, junction or parent')
    for root in roots:
        if root == root.resolve() and target != root and target.is_relative_to(root):
            for part in target.relative_to(root).parts:
                need(re.fullmatch('[A-Za-z0-9][A-Za-z0-9_-]{0,79}', part) and not re.fullmatch(r'(?i:CON|PRN|AUX|NUL|COM\d|LPT\d)', part), 'invalid output directory name')
            return target
    raise ValueError('output must be a new run directory inside apps/android/probe/build/evidence or evidence/android/m0')


def write_text(path, text):
    checked_output(path.parent)
    need(path == path.resolve(), 'output file redirects outside its directory')
    # Replace instead of truncating. Even a pre-existing hard link cannot redirect the write.
    with tempfile.NamedTemporaryFile(mode='w', encoding='utf-8', dir=path.parent, delete=False) as tmp:
        tmp.write(text)
    try: os.replace(tmp.name, path)
    finally: Path(tmp.name).unlink(missing_ok=True)


def write(path, data):
    write_text(path, json.dumps(data, ensure_ascii=False, indent=2) + '\n')


def capture(args, host):
    adb = lambda *x, **kw: command([args.adb, '-s', args.serial, *x], **kw)
    need(adb('get-state') == 'device', 'device is not authorized and ready')
    raw = args.apk.read_bytes()
    with zipfile.ZipFile(args.apk) as apk:
        files = apk.namelist()
    need(all('assets/probe/' + f in files for f in ('page.html', 'step.js', 'steps.json', 'worker.js')), 'not the probe APK')
    signature = command([args.apksigner, 'verify', '--verbose', '--print-certs', args.apk])
    need('SHA-256' in signature, 'missing verified signer digest')
    write_text(args.out / 'apksigner.txt', signature + '\n')
    host['apk'] = {'bytes': len(raw), 'sha256': hashlib.sha256(raw).hexdigest(),
                   'nativeAbis': sorted({p.split('/')[1] for p in files if re.fullmatch(r'lib/[^/]+/[^/]+\.so', p)})}
    path = adb('shell', 'pm', 'path', PACKAGE).removeprefix('package:')
    need(re.fullmatch(r'/[a-zA-Z0-9_./~+=-]+/base\.apk', path), 'install the standalone probe debug APK first; split APKs are not accepted')
    installed = adb('shell', 'sha256sum', path).split()[0]
    need(host['apk']['sha256'] == installed, 'installed APK differs from local APK'); host['installedSha256'] = installed
    need(adb('shell', 'run-as', PACKAGE, 'id', '-u').isdigit(), 'debug run-as unavailable')
    package = adb('shell', 'pm', 'list', 'packages', 'com.google.android.gms').splitlines()
    gms = 'present' if 'package:com.google.android.gms' in package else 'absent'
    need(args.gms == gms, 'wrong GMS device'); host['gms'] = gms
    host['adbVersion'] = command([args.adb, 'version'])

    def pid():
        v = adb('shell', 'pidof', PACKAGE, codes=(0, 1))
        need(all(s.isdecimal() for s in v.split()), 'pidof failed'); return list(map(int, v.split()))

    def stop(phase):
        before = pid()
        adb('shell', 'am', 'force-stop', PACKAGE)
        deadline = time.monotonic() + 10
        while (after := pid()) and time.monotonic() < deadline:
            time.sleep(0.2)
        need(after == [], 'application survived force-stop')
        return {'phase': phase, 'before': before, 'after': after, 'observedUtcMs': round(time.time() * 1000)}

    def snapshot():
        s = adb('exec-out', 'run-as', PACKAGE, 'cat', 'files/m0-evidence.json', codes=(0, 1))
        return json.loads(s) if s.startswith('{') else {}

    initial = snapshot()
    need(initial.get('state') not in ('await-cold', 'await-logout', 'preparing', 'reading-cold', 'logging-out'),
         'an earlier run is pending; finish that run on-device, do not overwrite its evidence')
    run = host['run']
    for phase, checkpoint in [('prepare', 'await-cold'), ('cold', 'await-logout'), ('logout', 'complete')]:
        proof = stop(phase)
        if phase != 'prepare': host['stops'].append(proof)
        launch = adb('shell', 'am', 'start', '-W', '-n', PACKAGE + '/.ProbeActivity', '--es', 'phase', phase, '--es', 'run', run)
        write_text(args.out / (phase + '-start.txt'), launch + '\n')
        need('Error:' not in launch, 'activity not started')
        deadline = time.monotonic() + args.timeout
        while True:
            report = snapshot()
            if report.get('run') == run:
                write(args.out / (phase + '.json'), report)
                if report.get('state') in (checkpoint, 'failed', 'unsupported'):
                    break
            need(time.monotonic() < deadline, 'timed out waiting for ' + phase); time.sleep(0.4)
        need(report['state'] == checkpoint, f"{report['state']}: {report.get('reason')}")
        need(pid() == [report['processes'][phase]['pid']], 'live OS PID differs from reported PID')
    misses = validate(report, run, host['stops'], gms)
    host['storeMismatches'] = misses
    need(not any(misses.values()), 'localStorage passed but another store was incomplete or mismatched; see individual rows')


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--serial', required=True); p.add_argument('--gms', required=True, choices=['present', 'absent'])
    p.add_argument('--apk', required=True, type=Path); p.add_argument('--apksigner', required=True)
    p.add_argument('--out', required=True, type=Path); p.add_argument('--adb', default='adb'); p.add_argument('--timeout', type=int, default=240)
    args = p.parse_args(argv)
    try:
        args.out = checked_output(args.out)
        args.out.mkdir(parents=True, exist_ok=False)
    except (OSError, ValueError) as e:
        p.error(str(e))
    host = {'run': uuid.uuid4().hex, 'scope': 'debug synthetic storage; no real session or credentials',
            'deviceIdHash': hashlib.sha256(args.serial.encode()).hexdigest(), 'stops': [], 'verdict': 'not-passed'}
    try:
        capture(args, host); host['verdict'] = 'all-five-matched'; return 0
    except (OSError, ValueError, IndexError, KeyError, TypeError, subprocess.SubprocessError, zipfile.BadZipFile) as e:
        host['reason'] = str(e); print(host['reason'], file=sys.stderr); return 2
    finally:
        write(args.out / 'capture.json', host)


if __name__ == '__main__':
    sys.exit(main())
