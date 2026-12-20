"""Validate the checked-in distribution matrix and expose its CI build rows."""
import argparse
import hashlib
import json
import os
import re
import stat
import sys
import tomllib
import zipfile
from pathlib import Path
from xml.etree import ElementTree

ROOT = Path(__file__).resolve().parents[2]
MATRIX = ROOT / "distribution-matrix.json"
EXPECTED_VARIANTS = {"standard", "baseline", "standalone", "standalone-baseline"}
EXPECTED_ROWS = {
    ("windows", variant, arch)
    for variant in ("standard", "baseline", "standalone", "standalone-baseline")
    for arch in ("x64", "arm64")
} | {
    ("android", variant, abi)
    for variant in ("standard", "baseline")
    for abi in ("armeabi-v7a", "arm64-v8a", "x86_64")
} | {("harmony", "standard", "arm64")}


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key}")
        result[key] = value
    return result


def _json(path):
    return json.loads((ROOT / path).read_text(encoding="utf-8"), object_pairs_hook=_unique_object)


def _toml(path):
    return tomllib.loads((ROOT / path).read_text(encoding="utf-8"))


def _validate_product(data):
    """The matrix version is authoritative; reject stale platform metadata before staging any build."""
    version = _artifact_version(data["version"])
    android = data["androidVersion"]
    # The previous Android preview used 0.3.0 (code 4). Upgrades depend on the code, not the name.
    if type(android["versionCode"]) is not int or not 4 < android["versionCode"] <= 2_100_000_000:
        raise ValueError("Android versionCode must allow upgrades from code 4")
    props = {}
    for line in (ROOT / "apps/android/gradle.properties").read_text(encoding="utf-8").splitlines():
        if "=" in line and not line.lstrip().startswith("#"):
            key, value = line.split("=", 1)
            props[key.strip()] = value.strip()
    if data["packageNames"]["android"] != props.get("nfApplicationId"):
        raise ValueError("Android package identity differs from shared Gradle properties")
    if str(android["versionCode"]) != props.get("nfVersionCode"):
        raise ValueError("Android versionCode differs from shared Gradle properties")

    tauri = _json("apps/windows/shell/tauri.conf.json")
    harmony = _json("apps/harmony/AppScope/app.json5")["app"]
    if data["packageNames"]["windows"] != tauri["identifier"] or data["product"] != tauri["productName"]:
        raise ValueError("Windows identity differs from Tauri configuration")
    if data["packageNames"]["harmony"] != harmony["bundleName"]:
        raise ValueError("Harmony identity differs from AppScope configuration")
    if (type(data["harmonyVersionCode"]) is not int or not 1 < data["harmonyVersionCode"] <= 2_147_483_647
            or type(harmony["versionCode"]) is not int or harmony["versionCode"] != data["harmonyVersionCode"]):
        raise ValueError("Harmony versionCode must match the matrix and allow upgrades from code 1")
    try:
        resources = ElementTree.parse(ROOT / "apps/android/app/src/main/res/values/resources.xml")
    except ElementTree.ParseError as error:
        raise ValueError("invalid Android application resources") from error
    labels = resources.findall("string[@name='app_name']")
    if len(labels) != 1 or labels[0].text != data["product"] or labels[0].get("translatable") != "false":
        raise ValueError("Android editions must share one non-translatable Connector launcher name")

    binding = _toml("crates/connector-app/Cargo.toml")["package"]
    shell = _toml("apps/windows/shell/Cargo.toml")["package"]
    if binding["name"] != "connector-app" or binding["version"] != {"workspace": True} or shell["name"] != "connector-windows":
        raise ValueError("unexpected Connector Cargo package identity or version inheritance")
    versions = {
        "Cargo.toml": _toml("Cargo.toml")["workspace"]["package"]["version"],
        "apps/windows/shell/Cargo.toml": shell["version"],
        "tauri.conf.json": tauri["version"],
        "androidVersion": android["versionName"],
        "gradle.properties": props.get("nfVersionName"),
        "AppScope": harmony["versionName"],
        "apps/harmony/oh-package.json5": _json("apps/harmony/oh-package.json5")["version"],
        "apps/harmony/entry/oh-package.json5": _json("apps/harmony/entry/oh-package.json5")["version"],
    }
    for source, actual in versions.items():
        if actual != version:
            raise ValueError(f"{source} version differs from Connector {version}")
    # Only the product crates have to track the release. Libraries and probes version independently.
    for lock, names in (("Cargo.lock", ("connector-app",)),
                        ("apps/windows/shell/Cargo.lock", ("connector-app", "connector-windows"))):
        packages = _toml(lock)["package"]
        for name in names:
            if [p["version"] for p in packages if p["name"] == name and "source" not in p] != [version]:
                raise ValueError(f"{lock} must pin {name} to Connector {version}")


def validate_matrix(path=MATRIX):
    data = _json(Path(path))
    if data.get("schemaVersion") != 1:
        raise ValueError("unsupported distribution matrix schema")
    if set(data.get("variants", {})) != EXPECTED_VARIANTS:
        raise ValueError("distribution matrix must declare exactly the four product variants")
    if any(facts.get("status") != "available" for facts in data["variants"].values()):
        raise ValueError("all four implemented product variants must be available")
    standalone_id = data.get("packageNames", {}).get("windowsStandalone")
    if standalone_id != "app.narrafork.connector.standalone" or standalone_id == data["packageNames"].get("windows"):
        raise ValueError("Standalone must have its own Windows application identity")
    for variant in ("standalone", "standalone-baseline"):
        facts = data["variants"][variant]
        artifact = facts.get("artifacts", {}).get("windows", {})
        if (facts.get("platforms") != ["windows"] or artifact.get("applicationId") != standalone_id
                or artifact.get("bundledServer") is not False or artifact.get("ciSigning") != "unsigned"
                or artifact.get("ciInstallable") is not True or artifact.get("format") != "exe"
                or set(facts.get("notApplicable", {})) != {"android", "harmony"}):
            raise ValueError("Standalone variants require Windows-only unsigned installers without a bundled NF server")
    rows = data.get("ciMatrix")
    if not isinstance(rows, list):
        raise ValueError("ciMatrix must be a list")
    identities = [(row.get("platform"), row.get("variant"), row.get("arch")) for row in rows]
    if len(identities) != len(set(identities)) or set(identities) != EXPECTED_ROWS:
        raise ValueError("CI matrix does not match all implemented platform/variant/architecture combinations")
    for variant, facts in data["variants"].items():
        platforms = {platform for platform, name, _ in identities if name == variant}
        if set(facts["platforms"]) != platforms or set(facts.get("artifacts", {})) != platforms:
            raise ValueError(f"variant platform/artifact mismatch: {variant}")
    if len({(ci_target(row), row["variant"]) for row in rows}) != len(rows):
        raise ValueError("duplicate CI build target")
    _validate_product(data)
    for row in rows:
        runner = row.get("runner")
        if not isinstance(runner, (str, list)) or not runner:
            raise ValueError("every CI matrix row needs a runner")
        if row["platform"] == "android" and (runner != "ubuntu-24.04" or row.get("protectedOnly") is not False):
            raise ValueError("Android builds must use a hosted runner on all CI events")
        if row["platform"] == "windows":
            if row.get("protectedOnly") is not True or row.get("requiresApprovedInputs") is not True:
                raise ValueError("Windows builds must require protected refs and approved runtime inputs")
            if row.get("runnerGroup") != "nf-isolated-build" or not row.get("policyVariable"):
                raise ValueError("Windows builds must use the isolated build runner and pinned input policy")
            arch = row["arch"]
            target = {"x64": "x86_64-pc-windows-msvc", "arm64": "aarch64-pc-windows-msvc"}[arch]
            if (runner != ["self-hosted", "Windows", f"nf-windows-{arch}"] or row.get("target") != target
                    or row["policyVariable"] != f"NF_POLICY_WINDOWS_{arch.upper()}"):
                raise ValueError("Windows builds must use the matching native architecture, target and input policy")
        if row["platform"] == "harmony":
            if (row.get("requiresLicensedSdk") is not True or row.get("runnerGroup") != "nf-isolated-build"
                    or not row.get("policyVariable")):
                raise ValueError("Harmony builds must use the isolated licensed SDK runner and pinned input policy")

    props = {}
    for line in (ROOT / "apps/android/gradle.properties").read_text(encoding="utf-8").splitlines():
        if "=" in line and not line.lstrip().startswith("#"):
            key, value = line.split("=", 1)
            props[key.strip()] = value.strip()
    if data["packageNames"]["android"] != props.get("nfApplicationId"):
        raise ValueError("Android package identity differs from shared Gradle properties")
    version = data["androidVersion"]
    if str(version["versionCode"]) != props.get("nfVersionCode") or version["versionName"] != props.get("nfVersionName"):
        raise ValueError("Android version differs from shared Gradle properties")

    tauri = json.loads((ROOT / "apps/windows/shell/tauri.conf.json").read_text(encoding="utf-8"))
    harmony = json.loads((ROOT / "apps/harmony/AppScope/app.json5").read_text(encoding="utf-8"))
    if data["packageNames"]["windows"] != tauri["identifier"]:
        raise ValueError("Windows identity differs from Tauri configuration")
    for variant in ("standalone", "standalone-baseline"):
        overlay = json.loads((ROOT / f"apps/windows/shell/tauri.{variant}.conf.json").read_text(encoding="utf-8"),
                             object_pairs_hook=_unique_object)
        if (overlay.get("identifier") != standalone_id or overlay.get("productName") != "NarraFork Connector Standalone"
                or overlay.get("mainBinaryName") != "connector-windows-standalone"
                or overlay.get("bundle", {}).get("windows", {}).get("nsis", {}).get("installerHooks")
                != f"installer/{variant}.nsh"):
            raise ValueError(f"Standalone identity or installer hook differs from Tauri overlay: {variant}")
    if data["packageNames"]["harmony"] != harmony["app"]["bundleName"]:
        raise ValueError("Harmony identity differs from AppScope configuration")
    return data


def ci_target(row):
    return f"{row['platform']}-{row.get('artifactArch', row['arch'])}"


def build_row(data, target, variant):
    for row in data["ciMatrix"]:
        if (ci_target(row), row["variant"]) == (target, variant):
            return row
    raise ValueError(f"no implemented build for {target}/{variant}")


def _artifact_version(version):
    pattern = r'[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z]+(?:[.-][0-9A-Za-z]+)*)?(?:\+[0-9A-Za-z]+(?:[.-][0-9A-Za-z]+)*)?'
    if not isinstance(version, str) or len(version) > 80 or not re.fullmatch(pattern, version):
        raise ValueError("invalid artifact version")
    return version


def application_version(platform, data=None):
    """Use the distribution matrix's product version for every platform artifact."""
    if platform not in {"android", "windows", "harmony"}:
        raise ValueError("unsupported artifact platform")
    data = validate_matrix() if data is None else data
    return _artifact_version(data["version"])


def artifact_name(version, platform, variant, arch, role, flavour):
    """One CI filename contract, distinct from installed package or binary names."""
    version = _artifact_version(version)
    if not all(isinstance(value, str) for value in (platform, variant, arch, role, flavour)):
        raise ValueError("invalid artifact identity")
    architectures = {"android": {"armv7", "arm64", "x86_64"},
                     "windows": {"x64", "arm64"}, "harmony": {"arm64"}}
    roles = {"android": {"app": "apk", "test": "apk"},
             "windows": {"installer": "exe", "shell": "exe"}, "harmony": {"app": "hap"}}
    if platform not in architectures or arch not in architectures[platform]:
        raise ValueError("unsupported artifact platform or architecture")
    supported_variants = EXPECTED_VARIANTS if platform == "windows" else {"standard", "baseline"}
    if variant not in supported_variants or platform == "harmony" and variant != "standard":
        raise ValueError("unsupported artifact variant")
    if role not in roles[platform] or role == "shell" and variant not in {"standard", "standalone"}:
        raise ValueError("unsupported artifact role")
    if flavour != ("debug" if platform == "android" else "unsigned"):
        raise ValueError("unsupported CI artifact build type")
    name = f"NarraFork-Connector-{version}-{platform}-{variant}-{arch}-{role}-{flavour}.{roles[platform][role]}"
    if len(name) > 200:
        raise ValueError("artifact filename too long")
    return name


def artifact_manifest_name(version, platform, variant, arch, role, flavour):
    primary = artifact_name(version, platform, variant, arch, role, flavour)
    return primary.rsplit(".", 1)[0] + "-build.json"


def _regular_artifact(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
        raise ValueError("artifact is not a regular file")
    return info.st_size


def _artifact_digest(path):
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            value.update(block)
    return value.hexdigest()


def _check_hap_identity(path, record):
    # The CI receipt is based on AppScope. Verify the built HAP rather than just its filename.
    try:
        with zipfile.ZipFile(path) as archive:
            manifests = [entry for entry in archive.infolist() if entry.filename == "module.json"]
            if len(manifests) != 1 or not 0 < manifests[0].file_size <= 1024 * 1024:
                raise ValueError("missing or invalid compiled HAP manifest")
            module = json.loads(archive.read(manifests[0]), object_pairs_hook=_unique_object)
    except (zipfile.BadZipFile, RuntimeError) as error:
        raise ValueError("cannot read compiled HAP manifest") from error
    app = module.get("app") if isinstance(module, dict) else None
    if (not isinstance(app, dict) or app.get("bundleName") != record["applicationId"]
            or app.get("versionName") != record["version"] or type(app.get("versionCode")) is not int
            or app["versionCode"] != record["versionCode"]):
        raise ValueError("compiled HAP identity or version differs from the build manifest")


def inspect_artifacts(directory, target, variant, data=None):
    """Bind exactly the staged files to their provenance before raw uploads."""
    data = validate_matrix() if data is None else data
    directory = Path(directory)
    if (directory.is_symlink() or not directory.is_dir()
            or getattr(directory.lstat(), "st_file_attributes", 0) & 0x400):
        raise ValueError("invalid artifact directory")
    entries = list(directory.iterdir())
    for entry in entries:
        _regular_artifact(entry)
    manifests = [entry for entry in entries if entry.name.endswith("-build.json")]
    if len(manifests) != 1 or manifests[0].stat().st_size > 16 * 1024 * 1024:
        raise ValueError("expected exactly one bounded build manifest")
    manifest = manifests[0]
    record = json.loads(manifest.read_text(encoding="utf-8"), object_pairs_hook=_unique_object)
    if not isinstance(record, dict) or type(record.get("schemaVersion")) is not int or record["schemaVersion"] != 1:
        raise ValueError("unsupported artifact manifest schema")
    row = build_row(data, target, variant)
    platform, arch = row["platform"], row.get("artifactArch", row["arch"])
    if (record.get("platform"), record.get("variant"), record.get("architecture")) != (platform, variant, arch):
        raise ValueError("artifact manifest differs from the selected build row")
    if record.get("version") != application_version(platform, data):
        raise ValueError("artifact version differs from platform configuration")
    package_key = "windowsStandalone" if platform == "windows" and variant in {
        "standalone", "standalone-baseline"} else platform
    package = data["packageNames"][package_key] + (".debug" if platform == "android" else "")
    if record.get("applicationId") != package:
        raise ValueError("artifact application identity differs")
    if platform in {"android", "harmony"}:
        code = data["androidVersion"]["versionCode"] if platform == "android" else data["harmonyVersionCode"]
        if type(record.get("versionCode")) is not int or record["versionCode"] != code:
            raise ValueError(f"artifact {platform} versionCode differs from the shared product configuration")
    role, flavour = record["role"], record["flavour"]
    identity = (record["version"], platform, variant, arch, role, flavour)
    primary = artifact_name(*identity)
    if record.get("artifact") != primary or manifest.name != artifact_manifest_name(*identity):
        raise ValueError("noncanonical artifact or manifest filename")
    if record.get("signing") != ("debug-development" if platform == "android" else "unsigned-ci"):
        raise ValueError("unexpected CI signing classification")
    source = record.get("sourceCommit")
    if not isinstance(source, str) or not re.fullmatch(r"[0-9a-f]{40}", source):
        raise ValueError("invalid artifact source commit")
    for field, env in [("sourceCommit", "GITHUB_SHA"), ("runId", "GITHUB_RUN_ID"), ("runAttempt", "GITHUB_RUN_ATTEMPT")]:
        value = record.get(field)
        if field != "sourceCommit" and (not isinstance(value, str) or not value.isdecimal() or int(value) <= 0):
            raise ValueError("invalid artifact run identity")
        if env in os.environ and value != os.environ[env]:
            raise ValueError("artifact belongs to another workflow execution")
    expected = {primary, manifest.name}
    outputs = {"primary_name": primary, "primary_path": (directory / primary).as_posix(),
               "companion_name": "", "companion_path": "",
               "manifest_name": manifest.name, "manifest_path": manifest.as_posix(),
               "primary_sha256": record["sha256"], "manifest_sha256": _artifact_digest(manifest)}
    payloads = [(primary, record["bytes"], record["sha256"])]
    companion = record.get("testArtifact")
    if companion is not None:
        if platform != "android" or role != "app" or companion != artifact_name(
                record["version"], platform, variant, arch, "test", flavour):
            raise ValueError("invalid test companion")
        expected.add(companion)
        payloads.append((companion, record["testArtifactBytes"], record["testArtifactSha256"]))
        outputs["companion_name"] = companion
        outputs["companion_path"] = (directory / companion).as_posix()
    if {entry.name for entry in entries} != expected:
        raise ValueError("unexpected or missing staged artifact files")
    for name, size, digest in payloads:
        if type(size) is not int or size <= 0 or not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise ValueError("invalid artifact byte or hash record")
        path = directory / name
        if _regular_artifact(path) != size or _artifact_digest(path) != digest:
            raise ValueError("staged artifact differs from the audited bytes")
    if platform == "harmony":
        _check_hap_identity(directory / primary, record)
    if any("\n" in value or "\r" in value for value in outputs.values()):
        raise ValueError("invalid artifact output path")
    return outputs, record


def github_artifact_outputs(directory, target, variant):
    outputs, record = inspect_artifacts(directory, target, variant)
    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8", newline="\n") as stream:
        stream.write("".join(f"{key}={value}\n" for key, value in outputs.items()))
    if "GITHUB_STEP_SUMMARY" in os.environ:
        with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8", newline="\n") as stream:
            stream.write(f"\n## {record['platform']} {record['variant']} {record['role']} artifacts\n\n"
                         f"Source: `{record['sourceCommit']}`; run {record['runId']}.{record['runAttempt']}.\n\n"
                         f"Primary: `{record['artifact']}`; SHA256 `{record['sha256']}`.\n\n"
                         "Files are uploaded separately without an outer ZIP. CI builds are not release acceptance.\n")


def workflow_summary(data, env):
    default_branch = env.get("NF_DEFAULT_BRANCH")
    trusted = (default_branch and env.get("GITHUB_EVENT_NAME") == "push"
               and env.get("GITHUB_REF_PROTECTED") == "true"
               and env.get("GITHUB_REF") == f"refs/heads/{default_branch}")
    lines = ["## Distribution matrix", "", "These are scheduling decisions, not build or acceptance results.", "",
             "| Target | Variant | Build job |", "| --- | --- | --- |"]
    for row in data["ciMatrix"]:
        target = ci_target(row)
        if row["protectedOnly"] and not trusted:
            status = "Not scheduled: requires protected default-branch push"
        elif row["protectedOnly"] and (
            env.get("NF_HAS_INPUT_ROOT") != "true"
            or env.get("NF_HAS_" + target.upper().replace("-", "_")) != "true"
        ):
            status = "Not scheduled: isolated runner inputs not configured"
        else:
            status = "Scheduled"
        lines.append(f"| {target} | {row['variant']} | {status} |")
    lines += ["", "Harmony baseline: not applicable (system ArkWeb).",
              "Standalone variants: Windows x64/ARM64 only; no bundled NarraFork server.",
              "Windows installers require independently approved per-variant NSIS policies.",
              "CI artifacts are unsigned development previews, not signed or device-accepted releases.", ""]
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--github-output", action="store_true", help="write settings for one selected build row")
    mode.add_argument("--github-summary", action="store_true", help="report scheduled and omitted targets")
    mode.add_argument("--artifact-name", action="store_true", help="print the canonical filename for a build role")
    mode.add_argument("--github-artifact-output", action="store_true", help="verify staged files and expose their paths")
    parser.add_argument("--target")
    parser.add_argument("--variant")
    parser.add_argument("--role", choices=("app", "test", "installer", "shell"))
    parser.add_argument("--flavour", choices=("debug", "unsigned"))
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    if args.github_output and not (args.target and args.variant):
        parser.error("--github-output requires both --target and --variant")
    if args.artifact_name and not (args.target and args.variant and args.role and args.flavour):
        parser.error("--artifact-name requires target, variant, role and flavour")
    if args.github_artifact_output and not (args.out and args.target and args.variant):
        parser.error("--github-artifact-output requires out, target and variant")
    try:
        if args.github_artifact_output:
            github_artifact_outputs(args.out, args.target, args.variant)
            return 0
        data = validate_matrix()
        if args.artifact_name:
            row = build_row(data, args.target, args.variant)
            print(artifact_name(application_version(row["platform"], data), row["platform"], row["variant"],
                                row.get("artifactArch", row["arch"]), args.role, args.flavour))
            return 0
        if args.github_output:
            row = build_row(data, args.target, args.variant)
            with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8", newline="\n") as stream:
                stream.write(f"arch={row['arch']}\nrust_target={row['target']}\n")
        elif args.github_summary:
            with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8", newline="\n") as stream:
                stream.write(workflow_summary(data, os.environ))
        print(f"Validated {len(data['ciMatrix'])} platform/variant/architecture build rows.")
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"Invalid distribution matrix: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
