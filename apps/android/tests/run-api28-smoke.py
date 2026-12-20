"""Install and exercise the complete shipping APK on a fresh, owned Android 9 AVD.

Requires an already licensed SDK and preinstalled API 28 Google APIs x86_64 image.
Never downloads SDK packages, accepts licenses, or connects to a physical device.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import time
import shutil

PACKAGE = 'dev.narrafork.connector.debug'
RUNNER = PACKAGE + '.test/dev.narrafork.connector.Api28SmokeInstrumentation'
IMAGE = 'system-images;android-28;google_apis;x86_64'


def execute(args, *, timeout=60, env=None, check=True, input=None):
    result = subprocess.run([str(a) for a in args], capture_output=True, text=True,
                            errors='replace', timeout=timeout, env=env, input=input)
    if check and result.returncode:
        raise RuntimeError(f'{args[0]} exited {result.returncode}: {result.stdout}\n{result.stderr}')
    return result


def verify_result(output):
    """Require the registered runner's own final API, service and success results."""
    lines = output.splitlines()
    for prefix, expected in [('INSTRUMENTATION_CODE: ', '-1'),
                             ('INSTRUMENTATION_RESULT: nf_api=', '28'),
                             ('INSTRUMENTATION_RESULT: nf_target_package=', PACKAGE),
                             ('INSTRUMENTATION_RESULT: nf_native_sync=', 'passed')]:
        if [line[len(prefix):].strip() for line in lines if line.startswith(prefix)] != [expected]:
            raise RuntimeError('Missing or inconsistent instrumentation result: ' + prefix)
    if 'NF_API28_SMOKE_OK' not in output or 'NF_API28_SMOKE_FAILED' in output:
        raise RuntimeError('Real-core/API28 instrumentation did not pass')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--sdk', required=True, type=Path)
    parser.add_argument('--apk', required=True, type=Path)
    parser.add_argument('--test-apk', required=True, type=Path)
    parser.add_argument('--output', required=True, type=Path)
    args = parser.parse_args()
    sdk, apk, test_apk = (p.resolve() for p in (args.sdk, args.apk, args.test_apk))
    adb = sdk / 'platform-tools/adb'
    emulator = sdk / 'emulator/emulator'
    manager = sdk / 'cmdline-tools/latest/bin/avdmanager'
    for path in (adb, emulator, manager, apk, test_apk,
                 sdk / 'system-images/android-28/google_apis/x86_64/system.img'):
        if not path.is_file():
            raise RuntimeError(f'Missing required input: {path}')
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    avd_home = out / 'avd'
    avd_home.mkdir(exist_ok=True)
    env = dict(os.environ, ANDROID_AVD_HOME=str(avd_home))
    serial = 'emulator-5554'
    existing = execute([adb, 'devices']).stdout
    if serial in existing:
        raise RuntimeError('The dedicated emulator port is already in use')
    name = 'nf-api28-install'
    created = execute([manager, 'create', 'avd', '--force', '--name', name,
                       '--package', IMAGE, '--device', 'pixel_2'],
                      input='no\n', env=env, timeout=120)
    (out / 'avd-create.txt').write_text(created.stdout + created.stderr)
    # Request a small data partition, but API 28 images can enforce a larger minimum.
    # Reserve enough space on the dedicated emulator runner instead of assuming shrinkage.
    config = avd_home / (name + '.avd') / 'config.ini'
    lines = [line for line in config.read_text().splitlines()
             if line.split('=', 1)[0].strip() != 'disk.dataPartition.size']
    config.write_text('\n'.join(lines + ['disk.dataPartition.size=2048M']) + '\n')
    receipt = {'schema': 1, 'sourceCommit': os.getenv('NF_APK_SOURCE', os.getenv('GITHUB_SHA')),
               'buildRunId': os.getenv('NF_APK_BUILD_RUN', os.getenv('GITHUB_RUN_ID')),
               'validationCommit': os.getenv('GITHUB_SHA'), 'validationRunId': os.getenv('GITHUB_RUN_ID'),
               'package': PACKAGE, 'apkSha256': hashlib.sha256(apk.read_bytes()).hexdigest(),
               'expectedApi': 28, 'expectedAbi': 'x86_64', 'result': 'failed',
               'physicalDevice': False, 'armRuntimeTested': False,
               'freeDiskBytesBeforeBoot': shutil.disk_usage(out).free}

    def shell(*command, timeout=30, check=True):
        return execute([adb, '-s', serial, *command], timeout=timeout, check=check)

    process = None
    try:
        if receipt['freeDiskBytesBeforeBoot'] < 10 * 1024 ** 3:
            raise RuntimeError('Dedicated API28 emulator requires at least 10 GiB free before boot')
        with (out / 'emulator.txt').open('w') as log:
            process = subprocess.Popen([str(emulator), '-avd', name, '-port', '5554',
                '-no-window', '-no-audio', '-no-boot-anim', '-no-snapshot', '-no-metrics',
                '-gpu', 'swiftshader_indirect', '-feature', '-Vulkan',
                '-accel', 'on', '-memory', '3072', '-cores', '2',
                '-camera-back', 'none', '-camera-front', 'none', '-partition-size', '2048'],
                stdout=log, stderr=subprocess.STDOUT, env=env)
            deadline = time.monotonic() + 240
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise RuntimeError('Owned emulator exited before boot')
                result = shell('shell', 'getprop', 'sys.boot_completed', timeout=10, check=False)
                if result.returncode == 0 and result.stdout.strip() == '1':
                    break
                time.sleep(2)
            else:
                raise RuntimeError('API 28 emulator boot timed out')
            api = shell('shell', 'getprop', 'ro.build.version.sdk').stdout.strip()
            abi = shell('shell', 'getprop', 'ro.product.cpu.abilist').stdout.strip()
            if api != '28' or 'x86_64' not in abi.split(','):
                raise RuntimeError(f'Unexpected emulator identity API={api}, ABI={abi}')
            receipt.update(actualApi=int(api), actualAbis=abi.split(','))
            # sys.boot_completed can precede a responsive package/window service on slow CI.
            # Wait for the actual package service; do not inject input into a busy SystemUI.
            ready_deadline = time.monotonic() + 120
            while time.monotonic() < ready_deadline:
                try:
                    package_ready = shell('shell', 'pm', 'path', 'android', timeout=15, check=False)
                    animation = shell('shell', 'getprop', 'init.svc.bootanim', timeout=10, check=False)
                    if 'package:' in package_ready.stdout and animation.stdout.strip() == 'stopped':
                        break
                except subprocess.TimeoutExpired:
                    pass
                time.sleep(2)
            else:
                raise RuntimeError('API28 package service did not become ready after boot')
            (out / 'webview.txt').write_text(shell('shell', 'dumpsys', 'webviewupdate', timeout=60).stdout)
            shell('shell', 'settings', 'put', 'global', 'device_provisioned', '1', timeout=60)
            shell('shell', 'settings', 'put', 'secure', 'user_setup_complete', '1', timeout=60)
            shell('shell', 'wm', 'dismiss-keyguard', timeout=60)
            shell('logcat', '-c')
            installed = shell('install', '--no-incremental', str(apk), timeout=120)
            (out / 'install.txt').write_text(installed.stdout + installed.stderr)
            if 'Success' not in installed.stdout:
                raise RuntimeError('Main APK installation did not report Success')
            # Only the separate instrumentation APK may carry android:testOnly.
            # Install the delivered main APK normally so that a test-only main package fails.
            test_installed = shell('install', '--no-incremental', '-t', str(test_apk), timeout=120)
            (out / 'install-tests.txt').write_text(test_installed.stdout + test_installed.stderr)
            if 'Success' not in test_installed.stdout:
                raise RuntimeError('Test APK installation did not report Success')
            # Raw mode retains INSTRUMENTATION_CODE even when the runner supplies stream text.
            instrumented = shell('shell', 'am', 'instrument', '-w', '-r', '-e', 'expectedAbi',
                                 'x86_64', RUNNER, timeout=150)
            output = instrumented.stdout + instrumented.stderr
            (out / 'instrumentation.txt').write_text(output)
            verify_result(output)
            # A second install with the same certificate must not report a signature mismatch.
            reinstalled = shell('install', '--no-incremental', '-r', str(apk), timeout=120)
            (out / 'reinstall.txt').write_text(reinstalled.stdout + reinstalled.stderr)
            if 'Success' not in reinstalled.stdout:
                raise RuntimeError('Same-signer package reinstall failed')
            crashes = shell('logcat', '-b', 'crash', '-d', check=False).stdout
            (out / 'crash.txt').write_text(crashes)
            if f'Process: {PACKAGE}' in crashes or f'>>> {PACKAGE} <<<' in crashes:
                raise RuntimeError('Application crash found in the API28 crash buffer')
            receipt.update(result='passed', install=True, activityAndRealJni=True, nativeSync=True,
                           sameSignerReinstall=True, appCrashObserved=False)
            print('API28 install, Activity, verifier, Rust/JNI, native sync job, inbox cards and same-signer reinstall passed.', flush=True)
    except Exception as error:
        receipt['error'] = str(error)
        raise
    finally:
        (out / 'result.json').write_text(json.dumps(receipt, indent=2) + '\n')
        if process is not None:
            try:
                (out / 'logcat.txt').write_text(shell('logcat', '-d', timeout=15, check=False).stdout)
            except Exception:
                pass
            if process.poll() is None:
                try:
                    shell('emu', 'kill', timeout=15, check=False)
                    process.wait(timeout=15)
                except Exception:
                    process.kill()
                    process.wait(timeout=15)


if __name__ == '__main__':
    main()
