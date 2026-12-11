"""Validate the checked-in distribution matrix and expose its CI build rows."""
import argparse
import json
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MATRIX = ROOT / "distribution-matrix.json"
EXPECTED_VARIANTS = {"standard", "baseline", "standalone", "standalone-baseline"}
EXPECTED_ROWS = {
    ("windows", variant, arch)
    for variant in ("standard", "baseline")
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


def validate_matrix(path=MATRIX):
    data = json.loads(Path(path).read_text(encoding="utf-8"), object_pairs_hook=_unique_object)
    if data.get("schemaVersion") != 1:
        raise ValueError("unsupported distribution matrix schema")
    if set(data.get("variants", {})) != EXPECTED_VARIANTS:
        raise ValueError("distribution matrix must declare exactly the four product variants")
    if data["variants"]["standard"].get("status") != "available":
        raise ValueError("standard variant must be available")
    if data["variants"]["baseline"].get("status") != "available":
        raise ValueError("baseline variant must be available")
    if any(data["variants"][name].get("status") != "deferred" for name in ("standalone", "standalone-baseline")):
        raise ValueError("standalone variants must remain deferred until implemented")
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
              "Deferred: standalone and standalone-baseline. No placeholder artifacts.", ""]
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--github-output", action="store_true", help="write settings for one selected build row")
    mode.add_argument("--github-summary", action="store_true", help="report scheduled and omitted targets")
    parser.add_argument("--target")
    parser.add_argument("--variant")
    args = parser.parse_args()
    if args.github_output and not (args.target and args.variant):
        parser.error("--github-output requires both --target and --variant")
    try:
        data = validate_matrix()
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
