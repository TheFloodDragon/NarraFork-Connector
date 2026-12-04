"""Compile the whole Kotlin host and run JVM tests. Does not build an APK, fetch an SDK or use a device.

Provide the existing test jars under --libs: Kotlin compiler + its runtime dependencies,
android36-test.jar (org.robolectric:android-all:16-robolectric-13921718-2),
webkit118.jar (classes.jar from the official androidx.webkit:webkit:1.18.0 AAR),
json.jar (org.json:json:20260814), junit.jar (4.13.2), hamcrest-core.jar (1.3) and annotations.jar. Compiler filenames
are listed below. The Kotlin 2.0.21 command-line check supplements, not replaces, AGP.
"""
import argparse
import os
from pathlib import Path
import subprocess
import sys

ANDROID = Path(__file__).resolve().parents[1]
COMPILER = ('kotlin-compiler-embeddable', 'kotlin-stdlib', 'kotlin-script-runtime',
            'kotlin-reflect', 'kotlin-daemon-embeddable', 'kotlinx-coroutines-core-jvm',
            'trove4j', 'annotations')
# Place the real, Java-8-compatible JSON implementation before Android's Java-21 runtime classes.
LIBS = ('json', 'android36-test', 'webkit118', 'kotlin-stdlib', 'annotations', 'junit', 'hamcrest-core')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--jdk', required=True, type=Path, help='JDK 17 home')
    parser.add_argument('--libs', required=True, type=Path, help='Directory containing reviewable input jars')
    args = parser.parse_args()
    java = args.jdk.resolve() / 'bin' / ('java.exe' if os.name == 'nt' else 'java')
    jars = {k: args.libs.resolve() / (k + '.jar') for k in set(COMPILER + LIBS)}
    for p in [java, *jars.values()]:
        if not p.is_file():
            parser.error(f'missing input: {p}')
    base = ANDROID / 'app' / 'src'
    tests = sorted((base / 'test' / 'java').rglob('*Test.kt'))
    sources = sorted((base / 'main' / 'java').rglob('*.kt')) + sorted((base / 'test' / 'java').rglob('*.kt'))
    if not tests or not sources:
        parser.error('no host tests or Kotlin sources')
    build = ANDROID / 'app' / 'build' / 'host-tests'
    if not build.resolve().is_relative_to(ANDROID):
        parser.error('output must remain in the Android project')
    build.mkdir(parents=True, exist_ok=True)
    artifact = build / 'host-tests.jar'
    cp = lambda keys: os.pathsep.join(str(jars[k]) for k in keys)
    subprocess.run([java, '-cp', cp(COMPILER), 'org.jetbrains.kotlin.cli.jvm.K2JVMCompiler',
                    '-no-stdlib', '-no-reflect', '-jvm-target', '17', '-classpath', cp(LIBS),
                    '-d', artifact, *sources], check=True)
    print(f'Compiled {len(sources)} Kotlin sources (JVM only).', flush=True)
    classes = ['.'.join(p.relative_to(base / 'test' / 'java').with_suffix('').parts) for p in tests]
    subprocess.run([java, '-cp', str(artifact) + os.pathsep + cp(LIBS),
                    'org.junit.runner.JUnitCore', *classes], check=True)


if __name__ == '__main__':
    try:
        main()
    except subprocess.CalledProcessError as error:
        sys.exit(error.returncode)
