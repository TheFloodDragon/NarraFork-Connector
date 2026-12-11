"""Stage development APKs only after verifying the exact app and test APK bytes."""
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
import zipfile

from distribution_matrix import ROOT, artifact_manifest_name, artifact_name, build_row, validate_matrix
from release_policy import SOURCE, digest, dump, must

ANDROID = ROOT / "apps/android"
EMBEDDED = ANDROID / "embedded"
ABI_ELF = {"armeabi-v7a": (1, 40), "arm64-v8a": (2, 183), "x86_64": (2, 62)}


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
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    try:
        stage(args.target, args.variant, args.out)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, zipfile.BadZipFile) as error:
        print(f"Android package audit failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
