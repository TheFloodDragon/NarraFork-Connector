"""Offline native sync and inbox sandbox. Uses JDK17, the check-host compiler jars and Robolectric 4.13.

Example: python apps/android/tests/check-native-sync.py
 --compiler-libs defaults to app/build/compile-only (android-test.jar is the raw API34 android-all).
 --sandbox-libs defaults to app/build/ui-sandbox/libs (Robolectric's runtime + preinstrumented API28).
With other local cache layouts supply these paths explicitly. No APK, accounts or network are used.
"""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
TESTS = ROOT / 'tests'
BUILD = ROOT / 'app/build'
COMPILER = ('kotlin-compiler-embeddable', 'kotlin-stdlib', 'kotlin-script-runtime', 'kotlin-reflect',
            'kotlin-daemon-embeddable', 'kotlinx-coroutines-core-jvm', 'trove4j', 'annotations')


def classpath(paths):
    return os.pathsep.join(map(str, paths))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--compiler-libs', type=Path, default=BUILD / 'compile-only')
    parser.add_argument('--sandbox-libs', type=Path, default=BUILD / 'ui-sandbox/libs')
    parser.add_argument('--jdk', type=Path)
    parser.add_argument('--sdk', choices=('28', '34'), nargs='+', default=('28', '34'))
    args = parser.parse_args()
    libs, sandbox = args.compiler_libs.resolve(), args.sandbox_libs.resolve()
    jdk = args.jdk.resolve() if args.jdk else libs / 'jdk-17.0.21.1+2'
    java = jdk / 'bin' / ('java.exe' if os.name == 'nt' else 'java')
    javac = java.with_name('javac.exe' if os.name == 'nt' else 'javac')
    compiler = [libs / f'{name}.jar' for name in COMPILER]
    android34, android36 = (libs / name for name in ('android-test.jar', 'android36-test.jar'))
    android28 = sandbox / 'android-all-instrumented-9-robolectric-4913185-2-i6.jar'
    jars = [libs / f'{name}.jar' for name in ('junit', 'hamcrest-core', 'kotlin-stdlib', 'annotations')]
    robo = sorted(p for p in sandbox.glob('*.jar') if not p.name.startswith('android-all') and zipfile.is_zipfile(p))
    for path in [java, javac, *compiler, *jars, android34, android36, libs / 'webkit118.jar', libs / 'json.jar', sandbox / 'robolectric-4.13.jar',
                 *([android28] if '28' in args.sdk else [])]:
        if not path.is_file():
            parser.error(f'missing local input: {path}')
    src = ROOT / 'app/src/main/java/dev/narrafork/connector'
    test = TESTS / 'NativeSyncSandbox.java'
    BUILD.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='native-sync-', dir=BUILD) as temp:
        out = Path(temp)
        service = out / 'host.jar'
        webkit = libs / 'webkit118.jar'
        subprocess.run([java, '-cp', classpath(compiler), 'org.jetbrains.kotlin.cli.jvm.K2JVMCompiler',
                        '-no-stdlib', '-no-reflect', '-jvm-target', '17', '-classpath', classpath([libs / 'json.jar', android36, webkit, *jars]),
                        '-d', service, *sorted(src.glob('*.kt')),
                        ROOT / 'app/src/androidTest/java/dev/narrafork/connector/NativeSyncInstrumentation.kt'], check=True)
        cp = classpath([out, service, *jars, android34, webkit, *robo])
        subprocess.run([javac, '-proc:none', '-encoding', 'UTF-8', '-cp', cp, '-d', out, test], check=True)
        deps = out / 'deps.properties'
        deps.write_text('\n'.join(f'{key.replace(":", chr(92) + ":")}={path.as_posix()}' for key, path in {
            'org.robolectric:android-all-instrumented:9-robolectric-4913185-2-i6': android28,
            'org.robolectric:android-all-instrumented:14-robolectric-10818077-i6': android34,
            'org.robolectric:android-all:14-robolectric-10818077': android34,
        }.items()) + '\n', encoding='utf-8')
        for sdk in args.sdk:
            print(f'Running native sync and inbox sandbox on API {sdk}', flush=True)
            subprocess.run([java, '-Xmx1g', '-Drobolectric.areWindowsMarkedVisible=true', f'-Drobolectric.enabledSdks={sdk}',
                            f'-Drobolectric.usePreinstrumentedJars={str(sdk == "28").lower()}',
                            f'-Drobolectric-deps.properties={deps}', f'-Djava.io.tmpdir={out}',
                            '-cp', cp, 'org.junit.runner.JUnitCore', 'dev.narrafork.connector.NativeSyncSandbox'], check=True)


if __name__ == '__main__':
    main()
