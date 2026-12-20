"""Offline API28/API34 notification sandbox. No SDK, server, JNI or background delivery evidence.

Use the same reviewed JDK17/compiler/Robolectric jars as check-web-task-service.py. Run
check-host.py first (both editions can be supplied as --host-jar). No dependencies are fetched.
"""
import argparse
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import zipfile

ANDROID = Path(__file__).resolve().parents[1]
BUILD = ANDROID / "app/build"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jdk", required=True, type=Path)
    parser.add_argument("--compiler-libs", required=True, type=Path)
    parser.add_argument("--sandbox-libs", required=True, type=Path)
    parser.add_argument("--host-jar", type=Path, default=BUILD / "host-tests/host-tests.jar")
    parser.add_argument("--sdk", choices=("28", "34"), nargs="+", default=("28", "34"))
    args = parser.parse_args()
    libs, sandbox, host = args.compiler_libs.resolve(), args.sandbox_libs.resolve(), args.host_jar.resolve()
    java = args.jdk.resolve() / "bin" / ("java.exe" if os.name == "nt" else "java")
    compiler = [libs / (name + ".jar") for name in runpy.run_path(str(ANDROID / "tests/check-host.py"))["COMPILER"]]
    android34, android36 = (libs / name for name in ("android-test.jar", "android36-test.jar"))
    android28 = sandbox / "android-all-instrumented-9-robolectric-4913185-2-i6.jar"
    jars = [libs / (name + ".jar") for name in ("kotlin-stdlib", "junit", "hamcrest-core", "annotations")]
    robo = sorted(p for p in sandbox.glob("*.jar") if not p.name.startswith("android-all") and zipfile.is_zipfile(p))
    for path in [java, host, *compiler, *jars, android34, android36, sandbox / "robolectric-4.13.jar",
                 *([android28] if "28" in args.sdk else [])]:
        if not path.is_file():
            parser.error(f"missing reviewed local input: {path}")
    cp = lambda paths: os.pathsep.join(map(str, paths))
    BUILD.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="host-notifications-", dir=BUILD) as directory:
        output = Path(directory)
        tests = output / "tests.jar"
        subprocess.run([java, "-Xmx640m", "-cp", cp(compiler), "org.jetbrains.kotlin.cli.jvm.K2JVMCompiler",
                        "-no-stdlib", "-no-reflect", "-jvm-target", "17", f"-Xfriend-paths={host}",
                        "-classpath", cp([host, android36, *jars, *robo]), "-d", tests,
                        ANDROID / "tests/HostNotificationsSandbox.kt"], check=True, timeout=150)
        properties = output / "sdk.properties"
        mapping = {
            "org.robolectric:android-all-instrumented:9-robolectric-4913185-2-i6": android28,
            "org.robolectric:android-all-instrumented:14-robolectric-10818077-i6": android34,
            "org.robolectric:android-all:14-robolectric-10818077": android34,
        }
        properties.write_text("".join(f'{key.replace(":", chr(92) + ":")}={path.as_posix()}\n'
                                      for key, path in mapping.items()), encoding="utf-8")
        for sdk in args.sdk:
            print(f"Running notification sandbox on API {sdk}: {host.name}", flush=True)
            subprocess.run([java, "-Xmx768m", "-Drobolectric.offline=true", f"-Drobolectric.enabledSdks={sdk}",
                            f'-Drobolectric.usePreinstrumentedJars={str(sdk == "28").lower()}',
                            f"-Drobolectric-deps.properties={properties}", f"-Djava.io.tmpdir={output}",
                            "-cp", cp([tests, host, *jars, android34, *robo]), "org.junit.runner.JUnitCore",
                            "dev.narrafork.connector.HostNotificationsSandbox"], check=True, timeout=150)


if __name__ == "__main__":
    main()
