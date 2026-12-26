"""Offline API 28 web continuity and bundled manager regressions; no SDK or engine traffic.

Usage: python apps/android/tests/web-continuity/run.py --jdk JDK17 --libs COMPILE_ONLY --robo-libs ROBO_LIBS
For the Gecko manager contract, add --bundled --host-jar PATH_TO_EMBEDDED_HOST_TESTS_JAR.
Defaults use the local app/build/compile-only and app/build/ui-sandbox/libs caches. --libs is
as in ../check-host.py plus android-test.jar (Robolectric's API 34 compile resources). --robo-libs
contains the flattened public org.robolectric:robolectric:4.13 runtime dependencies, including
classes.jar extracted from androidx.test:monitor:1.7.1 and espresso-idling-resource:3.6.1, and
org.robolectric:android-all-instrumented:9-robolectric-4913185-2-i6. No artifacts are downloaded.
"""
import argparse
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
APP = HERE.parents[1] / 'app'
SDK28 = '9-robolectric-4913185-2-i6'
SDK34 = '14-robolectric-10818077-i6'


def main():
    sys.stdout.reconfigure(errors='backslashreplace')
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--jdk', type=Path, help='JDK 17 home; defaults to JAVA_HOME or cached JDK')
    p.add_argument('--libs', type=Path, default=APP / 'build/compile-only')
    p.add_argument('--robo-libs', type=Path, default=APP / 'build/ui-sandbox/libs')
    p.add_argument('--host-jar', type=Path, help='use an edition-specific host built by check-host.py')
    p.add_argument('--bundled', action='store_true', help='exercise the bundled manager using a shadow browser process')
    args = p.parse_args()
    if args.bundled and not args.host_jar:
        p.error('--bundled requires --host-jar from check-host.py --edition embedded')
    libs, robo = args.libs.resolve(), args.robo_libs.resolve()
    homes = sorted(libs.glob('jdk-17*'))
    jdk = args.jdk or (Path(os.environ['JAVA_HOME']) if os.environ.get('JAVA_HOME') else next(iter(homes), None))
    if not jdk:
        p.error('supply --jdk JDK17')
    jdk = jdk.resolve() / 'bin'
    java = jdk / ('java.exe' if os.name == 'nt' else 'java')
    javac = jdk / ('javac.exe' if os.name == 'nt' else 'javac')
    sdk = robo / f'android-all-instrumented-{SDK28}.jar'
    sdk_resources = libs / 'android-test.jar'
    jars = lambda folder, names: [folder / (n + '.jar') for n in names.split()]
    tools = jars(libs, 'kotlin-compiler-embeddable kotlin-stdlib kotlin-script-runtime kotlin-reflect kotlin-daemon-embeddable kotlinx-coroutines-core-jvm trove4j annotations')
    compile_libs = jars(libs, 'json android36-test webkit118 kotlin-stdlib annotations')
    runtime = jars(libs, 'junit hamcrest-core kotlin-stdlib android-test webkit118')
    required = [java, javac, sdk, *runtime, robo / 'robolectric-4.13.jar',
                *([args.host_jar] if args.host_jar else tools + compile_libs)]
    missing = [str(x) for x in required if not x.is_file()]
    if missing:
        p.error('missing input: ' + ', '.join(missing))
    out = APP / 'build/web-continuity'
    out.mkdir(parents=True, exist_ok=True)
    report = out / ('last-bundled-run.log' if args.bundled else 'last-run.log')
    cp = lambda paths: os.pathsep.join(map(str, paths))
    # Robolectric's offline dependency properties resolve paths relative to the file, even on Windows.
    with tempfile.TemporaryDirectory(dir=out, prefix='run-') as name, report.open('w', encoding='utf-8') as log:
        work = Path(name); classes = work / 'classes'; classes.mkdir()
        tmp = work / 'tmp'; tmp.mkdir(); props = work / 'sdk.properties'
        def path_for_properties(path):
            try:
                return Path(os.path.relpath(path, work)).as_posix()
            except ValueError:
                return path.as_posix()  # a cache on another Windows volume
        props.write_text(''.join(f'org.robolectric\\:android-all-instrumented\\:{v}={path_for_properties(x)}\n'
                                 for v, x in [(SDK28, sdk), (SDK34, sdk_resources)]), encoding='utf-8')
        def run(argv, timeout):
            r = subprocess.run(argv, cwd=work, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout)
            message = r.stdout.decode('utf-8', 'replace'); log.write(message); log.flush(); print(message, end='')
            if r.returncode:
                raise SystemExit(r.returncode)
        host = args.host_jar.resolve() if args.host_jar else work / 'host.jar'
        if not args.host_jar:
            sources = sorted((APP / 'src/main/java').rglob('*.kt'))
            run([java, '-Xmx680m', '-Djava.io.tmpdir='+str(tmp), '-cp', cp(tools), 'org.jetbrains.kotlin.cli.jvm.K2JVMCompiler',
                 '-no-reflect', '-no-stdlib', '-jvm-target', '17', '-classpath', cp(compile_libs), '-d', host, *sources], 150)
        identity = 'Host SHA-256: ' + hashlib.sha256(host.read_bytes()).hexdigest()
        print(identity); log.write(identity+'\n')
        deps = sorted(x for x in robo.glob('*.jar') if not x.name.startswith('android-all'))
        path = cp([classes, host, *runtime, *deps])
        fixtures = sorted(f for f in HERE.glob('*.java') if args.bundled or f.name != 'BundledManagerTest.java')
        run([javac, '-J-Duser.language=en', '-J-Duser.country=US', '-J-Dfile.encoding=UTF-8', '-encoding', 'UTF-8', '-cp', path, '-d', classes, *fixtures], 45)
        suite = 'BundledManagerTest' if args.bundled else 'WebContinuityTest'
        run([java, '-Xmx768m', '-Dfile.encoding=UTF-8', '-Djava.io.tmpdir='+str(tmp), '-Duser.home='+str(work),
             '-Drobolectric.offline=true', '-Drobolectric-deps.properties='+str(props), '-cp', path,
             'org.junit.runner.JUnitCore', 'dev.narrafork.connector.' + suite], 150)
    print('Receipt:', report)


if __name__ == '__main__':
    try:
        main()
    except subprocess.TimeoutExpired as e:
        sys.exit(f'test command timed out after {e.timeout}s')
