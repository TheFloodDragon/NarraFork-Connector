"""Exercise the shipping embedded-engine APK and its test APK on a fresh, owned API28 AVD.

Requires an already licensed SDK, installed Google APIs x86_64 API28 image, and 10 GiB
free space. Does not install SDK packages or attach to an existing/physical device.
The tests use synthetic loopback documents, real Gecko processes and actual proxy
sockets; remote accounts, TLS/WSS proxy transport and ARM execution are not covered.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import time
import zipfile

PACKAGE = 'dev.narrafork.connector.embedded.debug'
RUNNER = PACKAGE + '.test/dev.narrafork.connector.EmbeddedSmokeInstrumentation'
IMAGE = 'system-images;android-28;google_apis;x86_64'
POSITIVE_CASES = ('home_resume', 'pending_open_home', 'preload_http', 'preload_socks')
OUTAGE_CASES = ('preload_http_outage', 'preload_socks_outage')
REVOKE_CASES = ('background_close', 'background_clear', 'lock_revoke', 'process_loss', 'pending_cancel')
WIRE_CASES = POSITIVE_CASES + OUTAGE_CASES + REVOKE_CASES + ('pending_manager_cancel',)
REQUIRED_CASES = (
    'render', 'direct', 'mount_filter', 'storage_isolation', 'cold_restart',
    'http_cache_isolation', 'targeted_clear', 'clear_other_live', 'stale_close', 'active_clear',
    'http_proxy', 'http_fail_closed', 'socks_proxy', 'socks_dns', 'socks_fail_closed', 'direct_recovery',
    'restricted_domains',
) + WIRE_CASES
MIN_FREE_BYTES = 10 * 1024 ** 3


def execute(command, *, timeout=60, env=None, check=True, input=None):
    result = subprocess.run([str(value) for value in command], capture_output=True,
                            text=True, errors='replace', timeout=timeout,
                            env=env, input=input)
    if check and result.returncode:
        raise RuntimeError(f'{command[0]} exited {result.returncode}: '
                           f'{result.stdout}\n{result.stderr}')
    return result


def digest(path):
    value = hashlib.sha256()
    with path.open('rb') as source:
        for block in iter(lambda: source.read(1024 * 1024), b''):
            value.update(block)
    return value.hexdigest()


def wire_evidence(fields):
    """Verify origin-monotonic order and the two synthetic in-memory proofs, not a UI label."""
    def unique(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError('duplicate key')
            result[key] = value
        return result

    evidence, pids, nonces, challenges = {}, set(), set(), set()
    for name in WIRE_CASES:
        def require(valid):
            if not valid:
                raise RuntimeError('Missing or inconsistent real wire evidence: ' + name)

        try:
            item = json.loads(fields['nf_wire_' + name], object_pairs_hook=unique)
        except (KeyError, TypeError, ValueError) as error:
            raise RuntimeError('Missing or invalid wire receipt: ' + name) from error
        require(isinstance(item, dict))

        def number(key):
            result = item.get(key)
            require(type(result) is int and result >= 0)
            return result

        def ordered(*keys):
            values = [number(key) for key in keys]
            return 0 < values[0] and all(a < b for a, b in zip(values, values[1:]))

        if name in POSITIVE_CASES:
            require(ordered('start', 'home', 'firstRelease', 'firstReport', 'return', 'shown', 'secondRelease', 'tap', 'secondReport')
                    and item.get('trustedTap') is True)
            require(ordered('start', 'documentAt', 'firstRequest', 'firstRelease'))
            if name == 'home_resume':
                require(number('documentRelease') == 0 and ordered('firstRequest', 'home'))
            else:
                require(ordered('home', 'documentRelease', 'firstRequest'))
            nonce = item.get('firstNonce')
            require(isinstance(nonce, str) and re.fullmatch(r'[0-9a-f]{32}', nonce) and nonce == item.get('secondNonce') and nonce not in nonces)
            nonces.add(nonce)
            for which in ('first', 'second'):
                value = item.get(which + 'Challenge')
                require(isinstance(value, str) and re.fullmatch(r'[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}', value)
                        and item.get(which + 'Proof') == value and value not in challenges)
                challenges.add(value)
            pid = number('hiddenPid')
            require(pid == number('shownPid') and number('documents') == 1 and number('blocked') == 0 and number('blockedAttempts') == 1)
            preload = name.startswith('preload_')
            storage = ('cookie', 'local', 'indexed')
            marker = 'wire-b' if name == 'preload_socks' else 'wire-a'
            prior = None if name in ('home_resume', 'preload_socks') else marker
            require(item.get('prior') == dict.fromkeys(storage, prior) and item.get('saved') == dict.fromkeys(storage, marker))
            require(not preload or number('earlyBrowserWindows') == 0)
            require(tuple(number(k) for k in ('relayDocuments', 'relayChallenges', 'relayReports')) == ((1, 2, 2) if preload else (0, 0, 0)))
        elif name in OUTAGE_CASES:
            pid = number('pid')
            require(number('home') > 0 and number('denials') > 0 and number('originRequests') == 0 and number('quietMs') >= 15000)
        elif name in REVOKE_CASES:
            pid = number('pid')
            require(ordered('home', 'stop', 'revoked', 'lateRelease', 'gone') and ordered('priorRequest', 'stop'))
            if name == 'pending_cancel':
                require(number('firstReport') == number('priorReports') == 0)
            else:
                require(ordered('home', 'firstReport', 'priorRequest', 'stop') and number('priorReports') == 1)
            require(number('documents') == 1 and number('lateReports') == number('lateRequests') == 0 and
                    number('quietMs') >= 2500 and number('returnQuietMs') >= 2500 and
                    item.get('exit') == ('killed' if name == 'process_loss' else 'shutdown'))
        else:
            pid = None
            require(ordered('start', 'home') and item.get('registered') is True and number('requests') == number('ready') == 0 and
                    number('quietMs') >= 12000 and number('returnQuietMs') >= 2500)
        if pid is not None:
            require(pid > 0 and pid not in pids)
            pids.add(pid)
        evidence[name] = item
    return evidence


def result_fields(output):
    """Require explicit final evidence for every case; a marker alone cannot pass."""
    if re.findall(r'^INSTRUMENTATION_CODE:[ \t]*(-?\d+)[ \t\r]*$', output, re.MULTILINE) != ['-1']:
        raise RuntimeError('Instrumentation did not finish with RESULT_OK')
    if 'NF_EMBEDDED_SMOKE_OK' not in output or 'NF_EMBEDDED_SMOKE_FAILED' in output:
        raise RuntimeError('Embedded instrumentation did not pass')
    fields = {}
    for name, value in re.findall(r'^INSTRUMENTATION_RESULT:\s*(nf_[a-z_]+)=(.*)$',
                                  output, re.MULTILINE):
        if name in fields:
            raise RuntimeError('Duplicate final instrumentation result field')
        fields[name] = value.strip()
    for name in REQUIRED_CASES:
        if fields.get('nf_case_' + name) != 'passed':
            raise RuntimeError('Required embedded case did not pass: ' + name)
    if fields.get('nf_api') != '28':
        raise RuntimeError('Instrumentation did not run on API28')
    counts = {}
    for key in ('cold_processes', 'shutdown_broadcasts', 'shutdown_receipts', 'http_absolute_requests', 'socks_connections',
                'socks_domain_connections', 'proxy_failure_observations',
                'proxy_live_failure_observations', 'proxy_load_errors', 'restricted_domain_observations',
                'restricted_domain_proxy_requests', 'proxy_observation_ms', 'passed_steps'):
        raw = fields.get('nf_' + key, '')
        if not raw.isdigit():
            raise RuntimeError('Missing numeric instrumentation evidence: ' + key)
        counts[key] = int(raw)
    if counts['cold_processes'] < 19 or counts['http_absolute_requests'] < 4:
        raise RuntimeError('Missing cold-process or HTTP wire evidence')
    if counts['shutdown_broadcasts'] + counts['shutdown_receipts'] != counts['cold_processes']:
        raise RuntimeError('Each cold browser process requires its real shutdown callback evidence')
    if counts['socks_connections'] < 2 or counts['socks_domain_connections'] < 1:
        raise RuntimeError('Missing SOCKS5 handshake or proxy DNS evidence')
    if (counts['proxy_failure_observations'] != 2 or
            counts['proxy_live_failure_observations'] != 2 or counts['proxy_observation_ms'] < 15000):
        raise RuntimeError('Both proxies require cold and active-page failure observations')
    if counts['restricted_domain_observations'] != 2 or counts['restricted_domain_proxy_requests'] != 0:
        raise RuntimeError('Both proxies require restricted-domain filtering with zero escaped requests')
    if fields.get('nf_scope') != 'synthetic_loopback_documents_no_remote_accounts':
        raise RuntimeError('Unknown instrumentation scope')
    if fields.get('nf_tls_proxy') != 'not_tested_http_and_ws_only':
        raise RuntimeError('Unknown TLS/WSS evidence scope')
    markers = re.findall(r'^NF_EMBEDDED_SMOKE_OK steps=(\d+) cases=(\d+)\s*$', output, re.MULTILINE)
    if markers != [(str(counts['passed_steps']), str(len(REQUIRED_CASES)))] or counts['passed_steps'] < len(REQUIRED_CASES):
        raise RuntimeError('Final case/step count does not match the required run')
    return {'cases': {name: 'passed' for name in REQUIRED_CASES}, 'counts': counts, 'wire': wire_evidence(fields),
            'scope': fields['nf_scope'], 'tlsProxy': fields['nf_tls_proxy']}


def required_file(path):
    if not path.is_file():
        raise RuntimeError('Missing required input: ' + str(path))
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--sdk', required=True, type=Path)
    parser.add_argument('--apk', required=True, type=Path)
    parser.add_argument('--test-apk', required=True, type=Path)
    parser.add_argument('--output', required=True, type=Path)
    args = parser.parse_args()
    sdk, apk, test_apk = (path.resolve() for path in (args.sdk, args.apk, args.test_apk))
    adb = required_file(sdk / 'platform-tools/adb')
    emulator = required_file(sdk / 'emulator/emulator')
    manager = required_file(sdk / 'cmdline-tools/latest/bin/avdmanager')
    required_file(sdk / 'system-images/android-28/google_apis/x86_64/system.img')
    required_file(apk)
    required_file(test_apk)
    source = os.getenv('NF_APK_SOURCE') or os.getenv('GITHUB_SHA')
    if not source or not re.fullmatch(r'[0-9a-fA-F]{40}', source):
        raise RuntimeError('NF_APK_SOURCE or GITHUB_SHA must identify the APK source commit')
    with zipfile.ZipFile(apk) as package:
        names = set(package.namelist())
        if 'lib/x86_64/libxul.so' not in names:
            raise RuntimeError('Main APK does not contain the real x86_64 Gecko engine')
        if any('embedded-smoke' in name for name in names):
            raise RuntimeError('Synthetic fixture assets leaked into the main APK')
    with zipfile.ZipFile(test_apk) as package:
        if 'assets/embedded-smoke.js' not in package.namelist():
            raise RuntimeError('Test APK is missing its server-served document script')
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    avd_home = out / 'avd'
    avd_home.mkdir(exist_ok=True)
    env = dict(os.environ, ANDROID_AVD_HOME=str(avd_home))
    serial = 'emulator-5554'
    name = 'nf-embedded-api28'
    process = None
    receipt = {
        'schema': 1, 'sourceCommit': source,
        'buildRunId': os.getenv('NF_APK_BUILD_RUN') or os.getenv('GITHUB_RUN_ID'),
        'validationCommit': os.getenv('GITHUB_SHA'), 'validationRunId': os.getenv('GITHUB_RUN_ID'),
        'package': PACKAGE, 'runner': RUNNER, 'apkSha256': digest(apk),
        'testApkSha256': digest(test_apk), 'expectedApi': 28, 'expectedAbi': 'x86_64',
        'result': 'failed', 'physicalDevice': False, 'armRuntimeTested': False,
        'tlsProxyTested': False, 'wssProxyTested': False,
        'remoteAccountTested': False, 'freeDiskBytesBeforeBoot': shutil.disk_usage(out).free,
        'requiredCases': list(REQUIRED_CASES),
    }

    def adb_command(*command, timeout=30, check=True):
        return execute([adb, '-s', serial, *command], timeout=timeout, check=check)

    def store(name, result):
        (out / name).write_text(result.stdout + result.stderr, encoding='utf-8')

    try:
        if receipt['freeDiskBytesBeforeBoot'] < MIN_FREE_BYTES:
            raise RuntimeError('Dedicated embedded API28 runner requires at least 10 GiB free before boot')
        if serial in execute([adb, 'devices']).stdout:
            raise RuntimeError('The dedicated emulator port is already in use')
        if (avd_home / (name + '.avd')).exists() or (avd_home / (name + '.ini')).exists():
            raise RuntimeError('Use a fresh output directory; an existing AVD must not be reused')
        created = execute([manager, 'create', 'avd', '--name', name,
                           '--package', IMAGE, '--device', 'pixel_2'],
                          input='no\n', env=env, timeout=120)
        store('avd-create.txt', created)
        config = avd_home / (name + '.avd') / 'config.ini'
        properties = {}
        for line in config.read_text(encoding='utf-8').splitlines():
            if '=' in line:
                key, value = line.split('=', 1)
                properties[key.strip()] = value.strip()
        properties.update({'disk.dataPartition.size': '2048M', 'hw.ramSize': '3072',
                           'hw.cpu.ncore': '2', 'hw.camera.back': 'none', 'hw.camera.front': 'none'})
        config.write_text(''.join(f'{key}={value}\n' for key, value in properties.items()), encoding='utf-8')
        with (out / 'emulator.txt').open('w', encoding='utf-8') as log:
            process = subprocess.Popen([str(emulator), '-avd', name, '-port', '5554',
                '-no-window', '-no-audio', '-no-boot-anim', '-no-snapshot', '-no-metrics',
                '-gpu', 'swiftshader_indirect', '-feature', '-Vulkan', '-accel', 'on',
                '-memory', '3072', '-cores', '2', '-camera-back', 'none', '-camera-front', 'none',
                '-partition-size', '2048'], stdout=log, stderr=subprocess.STDOUT, env=env)
            deadline = time.monotonic() + 300
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise RuntimeError('Owned emulator exited before boot')
                try:
                    boot = adb_command('shell', 'getprop', 'sys.boot_completed', timeout=10, check=False)
                    if boot.returncode == 0 and boot.stdout.strip() == '1':
                        break
                except subprocess.TimeoutExpired:
                    pass
                time.sleep(2)
            else:
                raise RuntimeError('Embedded API28 emulator boot timed out')
            api = adb_command('shell', 'getprop', 'ro.build.version.sdk').stdout.strip()
            abi = adb_command('shell', 'getprop', 'ro.product.cpu.abilist').stdout.strip()
            if api != '28' or 'x86_64' not in abi.split(','):
                raise RuntimeError(f'Unexpected emulator identity API={api}, ABI={abi}')
            receipt.update(actualApi=int(api), actualAbis=abi.split(','))
            ready_deadline = time.monotonic() + 120
            while time.monotonic() < ready_deadline:
                if process.poll() is not None:
                    raise RuntimeError('Owned emulator exited during service startup')
                try:
                    package = adb_command('shell', 'pm', 'path', 'android', timeout=15, check=False)
                    animation = adb_command('shell', 'getprop', 'init.svc.bootanim', timeout=10, check=False)
                    if 'package:' in package.stdout and animation.stdout.strip() == 'stopped':
                        break
                except subprocess.TimeoutExpired:
                    pass
                time.sleep(2)
            else:
                raise RuntimeError('API28 package/window services were not ready after boot')
            store('webview.txt', adb_command('shell', 'dumpsys', 'webviewupdate', timeout=60))
            adb_command('shell', 'settings', 'put', 'global', 'device_provisioned', '1', timeout=60)
            adb_command('shell', 'settings', 'put', 'secure', 'user_setup_complete', '1', timeout=60)
            adb_command('shell', 'locksettings', 'set-disabled', 'false', timeout=60)
            adb_command('shell', 'settings', 'put', 'secure', 'lock_screen_lock_after_timeout', '0', timeout=60)
            adb_command('shell', 'settings', 'put', 'system', 'screen_off_timeout', '1800000', timeout=60)
            adb_command('shell', 'wm', 'dismiss-keyguard', timeout=60)
            adb_command('logcat', '-c')
            installed = adb_command('install', '--no-incremental', str(apk), timeout=180)
            store('install.txt', installed)
            if 'Success' not in installed.stdout:
                raise RuntimeError('Main APK installation did not report Success')
            # -t is only allowed for the separate instrumentation APK, never the shipped main APK.
            installed_tests = adb_command('install', '--no-incremental', '-t', str(test_apk), timeout=180)
            store('install-tests.txt', installed_tests)
            if 'Success' not in installed_tests.stdout:
                raise RuntimeError('Test APK installation did not report Success')
            installed_path = adb_command('shell', 'pm', 'path', PACKAGE).stdout
            if not installed_path.startswith('package:'):
                raise RuntimeError('Expected embedded package was not installed')
            try:
                instrumented = adb_command('shell', 'am', 'instrument', '-w', '-r', '-e',
                                           'expectedAbi', 'x86_64', RUNNER, timeout=2400)
            except subprocess.TimeoutExpired as error:
                partial = error.stdout or b''
                if isinstance(partial, bytes):
                    partial = partial.decode('utf-8', errors='replace')
                (out / 'instrumentation.txt').write_text(partial, encoding='utf-8')
                raise RuntimeError('Embedded instrumentation exceeded its bounded 40 minute run') from error
            output = instrumented.stdout + instrumented.stderr
            store('instrumentation.txt', instrumented)
            evidence = result_fields(output)
            # A successful test must leave no engine process or lock owner behind.
            processes = adb_command('shell', 'ps', '-A').stdout
            (out / 'processes-after.txt').write_text(processes, encoding='utf-8')
            if PACKAGE + ':embeddedbrowser' in processes:
                raise RuntimeError('Browser process survived successful instrumentation cleanup')
            crashes = adb_command('logcat', '-b', 'crash', '-d', check=False).stdout
            (out / 'crash.txt').write_text(crashes, encoding='utf-8')
            if f'Process: {PACKAGE}' in crashes or f'>>> {PACKAGE}' in crashes:
                raise RuntimeError('Application or Gecko process crash found in API28 crash buffer')
            receipt.update(result='passed', install=True, appCrashObserved=False, **evidence)
            print('NF_EMBEDDED_SMOKE_OK cases=' + str(len(REQUIRED_CASES)), flush=True)
            print('INSTRUMENTATION_CODE: -1', flush=True)
    except Exception as error:
        receipt['error'] = str(error)
        raise
    finally:
        (out / 'result.json').write_text(json.dumps(receipt, indent=2) + '\n', encoding='utf-8')
        if process is not None:
            try:
                store('logcat.txt', adb_command('logcat', '-d', timeout=15, check=False))
                store('activities.txt', adb_command('shell', 'dumpsys', 'activity', 'activities', timeout=15, check=False))
                store('processes.txt', adb_command('shell', 'ps', '-A', timeout=15, check=False))
            except Exception:
                pass
            if process.poll() is None:
                try:
                    adb_command('emu', 'kill', timeout=15, check=False)
                    process.wait(timeout=15)
                except Exception:
                    process.kill()
                    process.wait(timeout=15)


if __name__ == '__main__':
    main()
