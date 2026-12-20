"""Build and audit unsigned Windows CI installers from independently approved public inputs."""
import argparse
import ctypes
import json
import mmap
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import tomllib
from types import SimpleNamespace

import package_audit as audit
from distribution_matrix import artifact_manifest_name, artifact_name
from release_policy import (
    ROOT, SOURCE, VERSION, approved_url, checked, digest, dump, existing_root,
    external_tool, load, member, must, pinned,
)

HERE = Path(__file__).resolve().parent
TARGETS = {
    "windows-x64": ("x64", "x86_64-pc-windows-msvc"),
    "windows-arm64": ("arm64", "aarch64-pc-windows-msvc"),
}
APPLICATION_ID = "app.narrafork.connector"
STANDALONE_ID = "app.narrafork.connector.standalone"
STANDALONE_NAME = "NarraFork Connector Standalone"
STANDALONE_VARIANTS = {"standalone", "standalone-baseline"}
BASELINE_VARIANTS = {"baseline", "standalone-baseline"}
COMPONENT_POLICIES = {"standard": "nsis_components", "baseline": "baseline_nsis_components",
                      "standalone": "standalone_nsis_components",
                      "standalone-baseline": "standalone_baseline_nsis_components"}


def run(*args, cwd=ROOT, capture=False, env=None):
    result = subprocess.run(list(map(str, args)), cwd=cwd, check=False,
                            stdout=subprocess.PIPE if capture else None,
                            stderr=subprocess.STDOUT if capture else None,
                            env=env, stdin=subprocess.DEVNULL, timeout=5400)
    text = result.stdout.decode("utf-8-sig", "replace").strip() if result.stdout else ""
    if result.returncode:
        raise RuntimeError(f"{Path(str(args[0])).name} failed ({result.returncode}): {text[-4000:]}")
    return text


def native_windows_machine():
    # PROCESSOR_ARCHITECTURE and platform.machine() can report an emulated process
    # or its host, respectively. Require native Python on the matching native OS.
    must(os.name == "nt", "Windows installers require a native Windows runner")
    query = getattr(ctypes.windll.kernel32, "IsWow64Process2", None)
    must(query, "Windows native architecture API is unavailable")
    query.argtypes = (ctypes.c_void_p, ctypes.POINTER(ctypes.c_ushort), ctypes.POINTER(ctypes.c_ushort))
    process, machine = ctypes.c_ushort(), ctypes.c_ushort()
    must(query(ctypes.c_void_p(-1), ctypes.byref(process), ctypes.byref(machine)) and process.value == 0,
         "Windows packaging does not support an emulated Python process")
    return machine.value


def checkout(source):
    must(run("git", "rev-parse", "HEAD", capture=True) == source, "checkout HEAD differs from workflow source commit")
    must(not run("git", "status", "--porcelain=v1", "--untracked-files=normal", capture=True),
         "Windows packaging requires a clean source checkout")


def workflow_identity(arch):
    env = os.environ
    must(native_windows_machine() == audit.MACHINE[arch] and env.get("RUNNER_OS") == "Windows" and
         env.get("RUNNER_ARCH") == arch.upper() and env.get("RUNNER_ENVIRONMENT") == "self-hosted",
         "matching native self-hosted Windows runner required")
    default = env.get("NF_DEFAULT_BRANCH")
    must(env.get("GITHUB_ACTIONS") == "true" and env.get("GITHUB_EVENT_NAME") == "push" and
         env.get("GITHUB_REF_PROTECTED") == "true" and env.get("GITHUB_REF_TYPE") == "branch" and
         default and env.get("GITHUB_REF") == f"refs/heads/{default}",
         "Windows packaging requires a protected default-branch push")
    source = env.get("GITHUB_SHA", "")
    run_id, attempt = env.get("GITHUB_RUN_ID", ""), env.get("GITHUB_RUN_ATTEMPT", "")
    must(SOURCE.fullmatch(source), "invalid workflow source commit")
    must(all(re.fullmatch(r"[1-9][0-9]*", v) for v in (run_id, attempt)), "workflow run identity missing")
    workspace = Path(env.get("GITHUB_WORKSPACE", ""))
    must(workspace.is_absolute() and workspace.resolve(strict=True) == ROOT and
         Path(run("git", "rev-parse", "--show-toplevel", capture=True)).resolve(strict=True) == ROOT,
         "Windows packaging must use the Actions checkout root")
    checkout(source)
    return source, run_id, attempt


def windows_policy(target, app_version):
    # Reuse the external layout and protected digest contract without requiring
    # a candidate signer, timestamp service, or private key on the CI machine.
    base = existing_root(os.environ.get("NF_RELEASE_INPUT_ROOT"))
    root = (base / "windows").resolve(strict=True)
    must(root.is_relative_to(base), "invalid Windows input directory")
    file = member(root, f"{target}.json")
    policy_sha = checked(os.environ.get("NF_POLICY_SHA256"))
    must(digest(file) == policy_sha, "approved release-policy digest mismatch")
    policy = load(file)
    must(type(policy["schema"]) is int and policy["schema"] == 1 and policy["target"] == target and
         policy["version"] == app_version, "Windows release policy scope mismatch")
    pinned(root, {"file": "inventory.json", "sha256": policy["inventory_sha256"]})
    return root, policy, policy_sha


def application_config(shell, variant="standard"):
    must(variant in COMPONENT_POLICIES, "unsupported Windows variant")
    config = load(shell / "tauri.conf.json")
    app_version = config["version"]
    must(config["identifier"] == APPLICATION_ID and isinstance(app_version, str) and VERSION.fullmatch(app_version),
         "unexpected Tauri application identity or version")
    cargo = tomllib.loads((shell / "Cargo.toml").read_text(encoding="utf-8"))["package"]
    must(cargo["name"] + ".exe" == audit.APP and cargo["version"] == app_version and
         config.get("mainBinaryName", cargo["name"]) + ".exe" == audit.APP and
         config["productName"] == "NarraFork Connector",
         "Cargo and Tauri application identities differ")
    must(not any(os.path.lexists(shell / filename) for filename in (
        "tauri.windows.conf.json", "tauri.conf.json5", "tauri.windows.conf.json5", "Tauri.toml", "Tauri.windows.toml")),
         "unexpected Tauri configuration overlay")
    bundle = config["bundle"]
    windows = bundle["windows"]
    nsis = windows["nsis"]
    must(bundle["active"] is True and bundle["targets"] == ["nsis"] and
         bundle.get("createUpdaterArtifacts", False) is False and
         windows["webviewInstallMode"] == {"type": "skip"} and not windows.get("minimumWebview2Version") and
         not {"signCommand", "certificateThumbprint", "timestampUrl"} & windows.keys() and
         nsis["installMode"] == "currentUser" and nsis["installerHooks"] == "installer/hooks.nsh" and
         not nsis.get("template"), "unexpected Tauri signing, runtime, updater or elevation configuration")
    if variant in STANDALONE_VARIANTS:
        overlay = load(shell / f"tauri.{variant}.conf.json")
        expected = {"$schema": "https://schema.tauri.app/config/2", "productName": STANDALONE_NAME,
                    "mainBinaryName": audit.STANDALONE_APP.removesuffix(".exe"), "identifier": STANDALONE_ID,
                    "bundle": {"windows": {"nsis": {"installerHooks": f"installer/{variant}.nsh"}}}}
        must(overlay == expected, "unexpected Standalone Tauri identity, executable or installer configuration")
        config.update({key: overlay[key] for key in ("productName", "mainBinaryName", "identifier")})
        nsis["installerHooks"] = overlay["bundle"]["windows"]["nsis"]["installerHooks"]
    elif variant == "baseline":
        nsis["installerHooks"] = "installer/baseline.nsh"
    return config


def tauri_arguments(shell, work, variant, triple):
    arguments = ["--target", triple, "--bundles", "nsis"]
    if variant in STANDALONE_VARIANTS:
        arguments += ["--features", "standalone", "--config", shell / f"tauri.{variant}.conf.json"]
    elif variant == "baseline":
        overlay = work / "baseline.json"
        dump(overlay, {"bundle": {"windows": {"nsis": {"installerHooks": str(shell / "installer/baseline.nsh")}}}})
        arguments += ["--config", overlay]
    return arguments


def powershell():
    system = Path(os.environ["SystemRoot"])
    must(system.is_absolute(), "Windows system directory required")
    return system / "System32/WindowsPowerShell/v1.0/powershell.exe"


def verify_microsoft(file, certificate, signtool):
    env = {**os.environ, "NF_VERIFIED_SIGNTOOL": signtool}
    run(powershell(), "-NoProfile", "-NonInteractive", "-File", HERE / "authenticode.ps1",
        "-Mode", "Verify", "-File", file, "-ExpectedCert", certificate, "-Microsoft", env=env, capture=True)


def approved_inputs(root, policy, arch, signtool, work):
    references, records = {}, {}
    runtime_name = f"MicrosoftEdgeWebView2RuntimeInstaller{arch.upper()}.exe"
    for role, name in (("bootstrapper", audit.BOOT), ("loader", audit.LOADER), ("runtime", runtime_name)):
        record = policy[role]
        source = pinned(root, record)
        must(source.name == name and record["arch"] == ("any" if role == "bootstrapper" else arch),
             f"wrong approved {role} filename or architecture")
        approved_url(record["source_url"], microsoft=True)
        if role == "runtime":
            engine = record["version"]
            must(isinstance(engine, str) and re.fullmatch(r"[0-9]{1,5}(?:\.[0-9]{1,5}){3}", engine) and
                 tuple(map(int, engine.split("."))) >= (132, 0, 0, 0), "invalid or outdated standalone runtime")
        audit.regular(source, audit.MAX_RUNTIME if role == "runtime" else audit.MAX_MEMBER)
        reference = work / name
        shutil.copyfile(source, reference)
        sha = checked(record["sha256"])
        must(digest(reference) == sha, f"approved {role} changed while copying")
        with reference.open("rb") as stream:
            machine = audit.pe(stream.read(audit.MIB), reference.stat().st_size)
        if role == "loader":
            must(machine == audit.MACHINE[arch], "WebView2 loader architecture mismatch")
        elif role == "runtime":
            # Microsoft may ship an x86 installer wrapper for either native engine.
            must(machine in (0x14c, audit.MACHINE[arch]), "standalone runtime wrapper architecture mismatch")
        verify_microsoft(reference, checked(record["cert_sha256"]), signtool)
        references[role] = reference
        records[role] = {"name": name, "sha256": sha}
    must(len({r["sha256"] for r in records.values()}) == len(records), "approved Microsoft roles must use distinct files")
    return references, records


def application_identity(app, config, arch):
    app = audit.regular(app, audit.MAX_MEMBER)
    with app.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as image:
        must(audit.pe(image) == audit.MACHINE[arch], "wrong application architecture")
        p = struct.unpack_from("<I", image, 60)[0] + 24
        opt = struct.unpack_from("<H", image, p - 4)[0]
        dirs = p + 112  # Both supported application architectures use PE32+.
        if dirs + 40 <= p + opt and struct.unpack_from("<I", image, dirs - 4)[0] >= 5:
            must(struct.unpack_from("<II", image, dirs + 32) == (0, 0), "CI application must be unsigned")
        must(image.find(config["identifier"].encode("ascii")) >= 0, "missing Tauri application ID in the native binary")
    info = json.loads(run(powershell(), "-NoProfile", "-NonInteractive", "-Command",
                          "$ErrorActionPreference = 'Stop'; [Console]::OutputEncoding = [Text.UTF8Encoding]::new(); "
                          "$v = [Diagnostics.FileVersionInfo]::GetVersionInfo($env:NF_CI_APP); "
                          "@{name=$v.ProductName;version=$v.ProductVersion} | ConvertTo-Json -Compress",
                          env={**os.environ, "NF_CI_APP": str(app)}, capture=True))
    must(info == {"name": config["productName"], "version": config["version"]},
         "PE product identity or version differs from the checked-in Tauri configuration")
    return info, digest(app)


def audit_installer(installer, app, notice, references, components_policy, sevenzip, arch, variant, work):
    baseline = variant in BASELINE_VARIANTS
    role = "runtime" if baseline else "bootstrapper"
    limit = references[role].stat().st_size + 25 * audit.MIB if baseline else 20 * audit.MIB
    installer = audit.regular(installer, limit)
    artifact_sha = digest(installer)
    with installer.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as image:
        machine, end = audit.check_nsis_image(image)
        must(machine in (0x14c, audit.MACHINE[arch]) and end == len(image),
             "unexpected installer stub architecture or Authenticode signature")
    args = SimpleNamespace(seven_zip=sevenzip, loader=references["loader"], verified_app=app, baseline_app=app,
                           bootstrapper=references.get("bootstrapper"), runtime=references.get("runtime"),
                           nsis_components=components_policy, baseline_nsis_components=components_policy)
    components = {}
    audit.windows_installer(installer, arch, args, work, components, [], baseline=baseline, variant=variant)
    must(components["notices"]["sha256"] == digest(notice), "installer notices differ from reviewed inventory")
    must(digest(installer) == artifact_sha, "installer changed during audit")
    return artifact_sha, components


def publish(output, installer, manifest):
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".nf-windows-output-", dir=output.parent) as temporary:
        delivery = Path(temporary) / "delivery"
        delivery.mkdir()
        artifact = delivery / manifest["artifact"]
        shutil.copyfile(installer, artifact)
        manifest["bytes"] = artifact.stat().st_size
        must(digest(artifact) == manifest["sha256"], "published installer differs from audited installer")
        manifest_name = artifact_manifest_name(manifest["version"], manifest["platform"], manifest["variant"],
                                               manifest["architecture"], manifest["role"], manifest["flavour"])
        dump(delivery / manifest_name, manifest)
        must(not os.path.lexists(output), "refusing to replace an existing Windows output")
        delivery.rename(output)


def build(variant, target, output):
    must(variant in COMPONENT_POLICIES, "unsupported Windows variant")
    must(target in TARGETS, "unsupported Windows target")
    arch, triple = TARGETS[target]
    source, run_id, attempt = workflow_identity(arch)
    output = Path(output).absolute()
    must(not os.path.lexists(output), "refusing to replace an existing Windows output")
    shell = ROOT / "apps/windows/shell"
    inputs = shell / "release-inputs"
    must(not os.path.lexists(inputs), "release-inputs already exists; refusing to overwrite runner data")
    config = application_config(shell, variant)
    app_version = config["version"]
    root, policy, policy_sha = windows_policy(target, app_version)
    signtool, sevenzip = (external_tool(policy, key) for key in ("signtool", "sevenzip"))
    channel = tomllib.loads((ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
    rust = run("rustc", "-vV", cwd=shell, capture=True).splitlines()
    must(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", channel) and rust and rust[0].startswith(f"rustc {channel} ") and
         f"host: {triple}" in rust, "matching native, pinned Rust toolchain required")
    must(re.fullmatch(r"(?:tauri-cli|cargo-tauri) 2\.13\.0", run("cargo", "tauri", "--version", cwd=shell, capture=True)),
         "pinned tauri-cli 2.13.0 is required")

    with tempfile.TemporaryDirectory(prefix="nf-ci-windows-") as temporary:
        work = Path(temporary)
        must(COMPONENT_POLICIES[variant] in policy, "missing independently approved per-variant NSIS component policy")
        components_policy = pinned(root, policy[COMPONENT_POLICIES[variant]])
        audit.auxiliary_refs(components_policy, arch, variant)
        references, records = approved_inputs(root, policy, arch, signtool, work)
        inventory = work / "inventory"
        inventory.mkdir()
        inventory_arguments = ["--platform", "windows", "--source-id", source, "--build-id", f"{run_id}.{attempt}",
                               "--version", app_version, "--target", triple, "--windows-variant", variant,
                               "--cargo-manifest", "apps/windows/shell/Cargo.toml", "--out", inventory]
        if variant in STANDALONE_VARIANTS:
            inventory_arguments += ["--features", "standalone"]
        run(sys.executable, "-B", HERE / "inventory.py", *inventory_arguments)
        notice = audit.regular(inventory / audit.NOTICE, audit.MAX_MEMBER)

        cargo_target = work / "tauri-target"
        env = os.environ.copy()
        for key in ("TAURI_CONFIG", "TAURI_SIGNING_PRIVATE_KEY", "TAURI_SIGNING_PRIVATE_KEY_PASSWORD",
                    "NF_WINDOWS_CERT_STORE_SHA1", "NF_WINDOWS_TIMESTAMP_URL", "NF_EXPECTED_CERT_SHA256",
                    "NF_SIGNED_APP_REFERENCE", "NF_PRESIGNED_NSIS_MAP", "NF_VERIFIED_SIGNTOOL"):
            env.pop(key, None)
        env["CARGO_TARGET_DIR"] = str(cargo_target)
        arguments = tauri_arguments(shell, work, variant, triple)
        payload = "runtime" if variant in BASELINE_VARIANTS else "bootstrapper"
        inputs.mkdir()
        try:
            for file in (references[payload], references["loader"], notice):
                shutil.copyfile(file, inputs / file.name)
            run("cargo", "tauri", "build", *arguments, "--", "--locked", cwd=shell, env=env)
        finally:
            shutil.rmtree(inputs)

        release = cargo_target / triple / "release"
        installers = list((release / "bundle/nsis").glob("*-setup.exe"))
        must(len(installers) == 1, "expected one freshly generated Windows NSIS installer")
        application_name = audit.STANDALONE_APP if variant in STANDALONE_VARIANTS else audit.APP
        app = release / application_name
        identity, app_sha = application_identity(app, config, arch)
        artifact_sha, components = audit_installer(installers[0], app, notice, references, components_policy,
                                                   sevenzip, arch, variant, work)
        must(components["app"]["sha256"] == app_sha and all(components[r]["sha256"] == records[r]["sha256"]
             for r in (payload, "loader")), "packaged application or approved input changed")
        must(digest(components_policy) == policy[COMPONENT_POLICIES[variant]]["sha256"], "NSIS policy changed during build")
        checkout(source)
        publish(output, installers[0], {
            "schemaVersion": 1, "sourceCommit": source, "runId": run_id, "runAttempt": attempt,
            "platform": "windows", "variant": variant, "architecture": arch,
            "applicationId": config["identifier"], "applicationName": identity["name"],
            "applicationExecutable": application_name, "version": identity["version"], "applicationSha256": app_sha,
            "cargoFeatures": ["standalone"] if variant in STANDALONE_VARIANTS else [], "bundledServer": False,
            "role": "installer", "flavour": "unsigned", "signing": "unsigned-ci",
            "packageType": "nsis-installer", "acceptance": "not-accepted",
            "artifact": artifact_name(app_version, "windows", variant, arch, "installer", "unsigned"),
            "sha256": artifact_sha, "policySha256": policy_sha,
            "runtime": policy["runtime"]["version"] if variant in BASELINE_VARIANTS else "WebView2 bootstrapper",
            "approvedInputs": {role: records[role] for role in (payload, "loader")},
        })


def stage_shell(target, variant, output):
    """Stage the hosted test binary, never invoke or admit an installer build."""
    must(target in TARGETS and variant in {"standard", "standalone"},
         "only standard and standalone Windows test shells can be staged")
    arch, triple = TARGETS[target]
    env = os.environ
    must(sys.platform == "win32" and env.get("GITHUB_ACTIONS") == "true" and
         env.get("RUNNER_OS") == "Windows" and env.get("RUNNER_ARCH") == arch.upper() and
         env.get("RUNNER_ENVIRONMENT") == "github-hosted" and
         env.get("GITHUB_EVENT_NAME") in ("push", "pull_request"),
         "Windows shell staging requires the matching hosted CI test runner")
    source, run_id, attempt = (env.get(key, "") for key in ("GITHUB_SHA", "GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT"))
    must(SOURCE.fullmatch(source) and all(re.fullmatch(r"[1-9][0-9]*", value) for value in (run_id, attempt)),
         "invalid Windows shell workflow identity")
    workspace = Path(env.get("GITHUB_WORKSPACE", ""))
    must(workspace.is_absolute() and workspace.resolve(strict=True) == ROOT,
         "Windows shell staging must use the Actions checkout")
    checkout(source)
    shell = ROOT / "apps/windows/shell"
    config = application_config(shell, variant)
    # Cargo does not apply Tauri's mainBinaryName rename. The raw artifact name
    # distinguishes the products; the PE identity must already match the overlay.
    app = shell / "target" / triple / "release" / audit.APP
    identity, app_sha = application_identity(app, config, arch)
    publish(Path(output).absolute(), app, {
        "schemaVersion": 1, "sourceCommit": source, "runId": run_id, "runAttempt": attempt,
        "platform": "windows", "variant": variant, "architecture": arch,
        "applicationId": config["identifier"], "applicationName": identity["name"],
        "applicationExecutable": audit.STANDALONE_APP if variant == "standalone" else audit.APP,
        "version": identity["version"], "applicationSha256": app_sha,
        "cargoFeatures": ["standalone"] if variant == "standalone" else [], "bundledServer": False,
        "role": "shell", "flavour": "unsigned", "signing": "unsigned-ci",
        "packageType": "bare-executable", "acceptance": "not-accepted",
        "artifact": artifact_name(identity["version"], "windows", variant, arch, "shell", "unsigned"),
        "sha256": app_sha, "runtime": "Requires installed WebView2 Evergreen 132 or later",
        "installer": False, "deviceTested": False,
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--variant", choices=tuple(COMPONENT_POLICIES), required=True)
    parser.add_argument("--target", choices=tuple(TARGETS), required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--stage-shell", action="store_true", help="stage the already compiled hosted test shell")
    args = parser.parse_args()
    try:
        if args.stage_shell:
            stage_shell(args.target, args.variant, args.out)
        else:
            build(args.variant, args.target, args.out)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, RuntimeError) as error:
        print(f"BLOCKED: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
