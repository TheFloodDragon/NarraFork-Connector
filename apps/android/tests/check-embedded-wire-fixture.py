"""Compile and exercise the same HTTP fixture used on API28; this is not Gecko/device evidence."""
import argparse
import os
from pathlib import Path
import runpy
import subprocess
import tempfile


def main():
    here = Path(__file__).resolve().parent
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--jdk', required=True, type=Path)
    parser.add_argument('--libs', required=True, type=Path, help='Same pinned compiler/json jars as check-host.py')
    args = parser.parse_args()
    java = args.jdk / 'bin' / ('java.exe' if os.name == 'nt' else 'java')
    compiler = runpy.run_path(str(here / 'check-host.py'))['COMPILER']

    def classpath(names):
        return os.pathsep.join(str(args.libs / (name + '.jar')) for name in names)

    deps = classpath(('kotlin-stdlib', 'json'))
    fixture = here.parent / 'embedded/src/androidTest/java/dev/narrafork/connector/EmbeddedFixture.kt'
    with tempfile.TemporaryDirectory(prefix='nf-embedded-wire-protocol-') as output:
        jar = Path(output) / 'protocol.jar'
        subprocess.run([java, '-cp', classpath(compiler), 'org.jetbrains.kotlin.cli.jvm.K2JVMCompiler',
                        '-no-stdlib', '-no-reflect', '-jvm-target', '17', '-classpath', deps, '-d', jar,
                        fixture, here / 'EmbeddedWireFixtureCheck.kt'], check=True, timeout=120)
        subprocess.run([java, '-cp', str(jar) + os.pathsep + deps, 'dev.narrafork.connector.EmbeddedWireFixtureCheckKt'],
                       check=True, timeout=30)


if __name__ == '__main__':
    main()
