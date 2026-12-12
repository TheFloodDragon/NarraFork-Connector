"""Build CI APKs with bounded download retries, then audit their exact app and test bytes."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
import zipfile

from distribution_matrix import ROOT, artifact_manifest_name, artifact_name, build_row, validate_matrix
from release_policy import SOURCE, digest, dump, must

ANDROID = ROOT / "apps/android"
EMBEDDED = ANDROID / "embedded"
ABI_ELF = {"armeabi-v7a": (1, 40), "arm64-v8a": (2, 183), "x86_64": (2, 62)}
# Shared hosted-runner egress can remain rate-limited beyond a few seconds.
# Allow recovery without changing repositories or retrying non-download failures.
BUILD_RETRY_DELAYS = (20, 60, 120)
MAX_FAILURE_SUMMARY = 65536
MAX_FAILURE_SUMMARIES = 16
TRANSIENT_DOWNLOAD = re.compile(
    r"Could not (?:GET|HEAD) 'https://(?:repo\.maven\.apache\.org/maven2|repo1\.maven\.org/maven2|"
    r"dl\.google\.com/dl/android/maven2|plugins\.gradle\.org/m2|maven\.mozilla\.org/maven2)"
    r"/[^'\r\n]+'\. Received status code (?:429|502|503|504) from server: [^\r\n]+"
)


def load_package_audit():
    spec = importlib.util.spec_from_file_location("android_package_audit", EMBEDDED / "verify-package.py")
    audit = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(audit)
    return audit


def run(*args):
    result = subprocess.run(list(map(str, args)), check=True, stdout=subprocess.PIPE,
                            encoding="utf-8", timeout=120)
    return result.stdout


def signer_digest(text):
    signers = re.findall(r"^Signer #\d+ certificate SHA-256 digest: ([0-9a-fA-F]{64})$", text, re.MULTILINE)
    must(len(signers) == 1, "expected exactly one verified APK signer")
    return signers[0].lower()


def gradle_command(target, variant):
    row = build_row(validate_matrix(), target, variant)
    must(row["platform"] == "android", "expected an Android build row")
    command = ["bash", "gradlew", "--no-daemon", "--console=plain", "--stacktrace",
               "--max-workers=2", f"-PnfAbis={row['arch']}"]
    module = "app"
    if variant == "baseline":
        command.append("-PnfEmbedded=true")
        module = "embedded"
    command.extend(f":{module}:{task}" for task in
                   ("lintDebug", "testDebugUnitTest", "assembleDebug", "assembleDebugAndroidTest"))
    if target == "android-arm64" and variant == "standard":
        command.append(":probe:assembleDebug")
    return command


def transient_dependency_failure(summaries):
    """Retry only when every complete dependency-resolution failure has HTTP-only leaves."""
    if not summaries:
        return False
    for summary in summaries:
        if not re.search(r"Could not resolve all (?:artifacts|files|dependencies) for configuration", summary):
            return False
        causes = []
        for line in summary.splitlines():
            text = line.lstrip()
            if text.startswith("> "):
                causes.append((len(line) - len(text), text[2:]))
        # Gradle folds repeated identical causes after the last displayed top-level failure.
        if causes and causes[-1][0] == 0 and re.fullmatch(
                r"There are [1-9]\d* more failures with identical causes\.", causes[-1][1]):
            causes.pop()
        leaves = [message for index, (indent, message) in enumerate(causes)
                  if index + 1 == len(causes) or causes[index + 1][0] <= indent]
        if not leaves or not all(TRANSIENT_DOWNLOAD.fullmatch(leaf) for leaf in leaves):
            return False
    return True


def run_gradle(command):
    """Stream the original output, retaining only bounded, complete failure summaries."""
    summaries, active, size, complete = [], None, 0, True
    with subprocess.Popen(command, cwd=ANDROID, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, encoding="utf-8", errors="replace", bufsize=1) as process:
        try:
            for line in process.stdout:
                sys.stdout.write(line)
                sys.stdout.flush()
                marker = line.strip()
                if marker == "* What went wrong:":
                    if active is not None:
                        complete = False
                    active = []
                elif marker in ("* Try:", "* Exception is:") and active is not None:
                    complete = complete and len(summaries) < MAX_FAILURE_SUMMARIES
                    if complete:
                        summaries.append("".join(active))
                    active = None
                elif active is not None and complete:
                    size += len(line.encode("utf-8"))
                    if size > MAX_FAILURE_SUMMARY:
                        complete = False
                        active = []
                    else:
                        active.append(line)
            status = process.wait()
        except BaseException:
            process.terminate()
            raise
    return status, summaries if complete and active is None else []


def build(target, variant):
    command = gradle_command(target, variant)
    for attempt in range(len(BUILD_RETRY_DELAYS) + 1):
        status, summaries = run_gradle(command)
        if status <= 0:
            return 128 - status if status < 0 else 0
        if status >= 128 or attempt == len(BUILD_RETRY_DELAYS) or not transient_dependency_failure(summaries):
            return status
        delay = BUILD_RETRY_DELAYS[attempt]
        print(f"::warning::Android dependency download failed transiently; retrying in {delay}s "
              f"(attempt {attempt + 2}/{len(BUILD_RETRY_DELAYS) + 1}).", file=sys.stderr, flush=True)
        time.sleep(delay)


def standard_payload(audit, apk, abi):
    elf_class, machine = ABI_ELF[abi]
    descriptor = {"elfClass": elf_class, "elfMachine": machine}
    with zipfile.ZipFile(apk) as archive:
        names, native = audit.app_payload(archive, abi, audit.CORE_LIBRARIES)
        must("assets/omni.ja" not in names and "assets/licenses/engine-lock.json" not in names,
             "standard APK contains bundled engine assets")
        for name in sorted(native):
            with archive.open(name) as stream:
                header = stream.read(65536)
            audit.check_page_alignment(audit.elf_loads(header, descriptor, name), 16384, name)
        must(archive.testzip() is None, "APK ZIP CRC failure")
    return sorted(native)


def stage(target, variant, output):
    matrix = validate_matrix()
    row = build_row(matrix, target, variant)
    must(row["platform"] == "android", "expected an Android build row")
    abi, arch = row["arch"], row["artifactArch"]
    release = matrix["androidVersion"]
    version, code = release["versionName"], release["versionCode"]
    package = matrix["packageNames"]["android"] + ".debug"
    source, run_id, attempt = (os.environ[key] for key in ("GITHUB_SHA", "GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT"))
    must(SOURCE.fullmatch(source) and run_id.isdecimal() and attempt.isdecimal(), "invalid CI build identity")
    tools = Path(os.environ["ANDROID_HOME"]) / "build-tools" / "36.0.0"
    module = "embedded" if variant == "baseline" else "app"
    apk_root = ANDROID / module / "build/outputs/apk"
    apk_name = f"NarraFork-Baseline-{version}-{arch}-debug.apk" if variant == "baseline" else "app-debug.apk"
    identity = (version, "android", variant, arch, "app", "debug")
    output.mkdir(exist_ok=False)
    apk = output / artifact_name(*identity)
    test = output / artifact_name(version, "android", variant, arch, "test", "debug")
    shutil.copyfile(apk_root / "debug" / apk_name, apk)
    shutil.copyfile(apk_root / "androidTest/debug" / f"{module}-debug-androidTest.apk", test)

    certs, evidence = [], {}
    with tempfile.TemporaryDirectory(prefix="nf-ci-android-audit-") as temporary:
        for file, label in ((apk, "app"), (test, "test")):
            run(tools / "zipalign", "-c", "-P", "16", "4", file)
            signature = run(tools / "apksigner", "verify", "--verbose", "--print-certs", file)
            certs.append(signer_digest(signature))
            api28 = run(tools / "apksigner", "verify", "--min-sdk-version", "28", "--max-sdk-version", "28", "--verbose", file)
            evidence[label] = {"signature": signature, "api28Signature": api28}
        must(certs[0] == certs[1], "app and instrumentation APKs have different signing certificates")
        badging_path = Path(temporary) / "package.txt"
        evidence["badging"] = run(tools / "aapt", "dump", "badging", apk)
        badging_path.write_text(evidence["badging"], encoding="utf-8")
        audit = load_package_audit()
        actual_package, actual_version, actual_code = audit.verify_badging(
            badging_path, abi, "debug", require_baseline_label=variant == "baseline")
        must((actual_package, actual_version, actual_code) == (package, version, code), "unexpected Android app identity")
        if variant == "baseline":
            lock = json.loads((EMBEDDED / "engine-lock.json").read_text(encoding="utf-8"))
            group, artifact, engine_version = lock["coordinate"].split(":")
            home = Path(os.environ.get("GRADLE_USER_HOME") or Path.home() / ".gradle")
            cache = home / "caches/modules-2/files-2.1" / group / artifact / engine_version
            archives = list(cache.glob("*/*.aar"))
            must(len(archives) == 1, "expected one exact reviewed GeckoView AAR in the Gradle cache")
            audit.verify_engine(archives[0], lock)
            report = audit.verify_apk(apk, archives[0], abi, "debug", badging_path, lock)
            evidence["packageAudit"] = report
            libraries = sorted(report["nativeLibraries"])
        else:
            libraries = standard_payload(audit, apk, abi)
    dump(output / artifact_manifest_name(*identity), {
        "schemaVersion": 1, "sourceCommit": source, "runId": run_id, "runAttempt": attempt,
        "platform": "android", "variant": variant, "architecture": arch, "abi": abi,
        "role": "app", "flavour": "debug",
        "applicationId": package, "version": version, "versionCode": code,
        "minSdk": 26, "nativeLibraries": libraries, "signing": "debug-development",
        "certificateSha256": certs[0], "api28SignatureVerified": True, "deviceTested": False,
        "artifact": apk.name, "bytes": apk.stat().st_size, "sha256": digest(apk),
        "testArtifact": test.name, "testArtifactBytes": test.stat().st_size,
        "testArtifactSha256": digest(test), "evidence": evidence,
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True)
    parser.add_argument("--variant", choices=("standard", "baseline"), required=True)
    operation = parser.add_mutually_exclusive_group(required=True)
    operation.add_argument("--build", action="store_true", help="Build APKs; retry only transient dependency downloads")
    operation.add_argument("--out", type=Path, help="Audit and stage already built APKs")
    args = parser.parse_args()
    try:
        if args.build:
            return build(args.target, args.variant)
        stage(args.target, args.variant, args.out)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, zipfile.BadZipFile) as error:
        operation_name = "build" if args.build else "package audit"
        print(f"Android {operation_name} failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
