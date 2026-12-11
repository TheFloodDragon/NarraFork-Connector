"""SDK-free configuration and policy checks for private HarmonyOS development builds.

Preflight never installs an SDK, reads signing secrets, or creates a HAP. A policy
result is not a cryptographic signature check or an on-device installation result.
"""
import argparse
import base64
import binascii
import hashlib
import json
import os
import stat
import struct
import subprocess
import time
import zipfile
from pathlib import Path, PureWindowsPath
import re
import sys

ROOT = Path(__file__).resolve().parents[2]
TEST_BUNDLE = "org.narrafork.connector.test"
HEX_SHA256 = re.compile(r"[0-9a-fA-F]{64}")
TOOLSET_HVIGOR = {"26.0.0.821": "6.26.4", "26.0.0.851": "6.26.8", "26.0.0.865": "6.26.9"}
PATH_SETTINGS = ("NF_HARMONY_TEST_SDK_HOME", "NF_HARMONY_TEST_INPUT_ROOT")
HASH_SETTINGS = ("NF_HARMONY_TEST_INVENTORY_SHA256", "NF_HARMONY_TEST_SIGN_TOOL_SHA256",
                 "NF_HARMONY_TEST_PROFILE_SHA256", "NF_HARMONY_TEST_CERT_SHA256")
SECRET_KINDS = ("KEYSTORE", "CERTIFICATE", "PROFILE", "KEY_ALIAS", "KEYSTORE_PASSWORD", "KEY_PASSWORD")
PREPARATION_HELP = """准备顺序（当前未配置时不会生成HAP）：
1. 使用可信私有构建仓库和受保护默认分支，准备已授权商业鸿蒙7 SDK的Windows环境；
   只在该私有仓库注册隔离的 nf-harmony7-test-build 与 nf-harmony7-test-sign runner，
   签名环境不承接编译进程，不向公开PR暴露SDK/密钥。
2. 核对真实SDK与Rust/OHPM/Hvigor工具配套，生成并独立审核OHPM锁与第三方声明。
   SDK实际version与IDE/Command Line工具集version是不同身份，不能混用。
3. 在华为开发者中心创建 org.narrafork.connector.test，申请配套调试证书和调试Profile，
   登记需要测试的真机。新增设备后须下载新Profile、重签并重新审核指纹。
4. 私有只读输入目录提供 harmony-test.json 和 THIRD-PARTY-NOTICES.txt。
   库存schemaVersion=1、sourceCommit=当前提交；sdk字段含真实version、apiVersion=26、
   runtimeOS=HarmonyOS、releaseType=Release、toolsetVersion、signToolSha256；
   notices字段含file=THIRD-PARTY-NOTICES.txt与sha256。独立审核库存/SDK工具摘要。
5. 私有CI变量：NF_HARMONY_TEST_SDK_HOME、NF_HARMONY_TEST_INPUT_ROOT、
   NF_HARMONY_TEST_INVENTORY_SHA256、NF_HARMONY_TEST_SIGN_TOOL_SHA256、
   NF_HARMONY_TEST_TOOLSET_VERSION、NF_HARMONY_TEST_PROFILE_SHA256、NF_HARMONY_TEST_CERT_SHA256。
   Secrets：NF_HARMONY_TEST_KEYSTORE_B64、NF_HARMONY_TEST_CERTIFICATE_B64、
   NF_HARMONY_TEST_PROFILE_B64、NF_HARMONY_TEST_KEY_ALIAS、NF_HARMONY_TEST_KEYSTORE_PASSWORD、
   NF_HARMONY_TEST_KEY_PASSWORD。私钥/密码/UDID不要发到聊天、仓库或公开产物。
6. 完成审核与真实环境验证后再设 NF_HARMONY_TEST_ENABLED=true，手动请求build。
   SDK签名/验签通过也不代表真机已安装；使用已授权注册设备通过DevEco/hdc验收。
   不自动接受SDK许可、申请证书、连接设备或卸载正式应用；原网页资格门禁仍保留。
"""


class PolicyError(ValueError):
    """A fixed diagnostic code; never include private metadata or secret values."""


def require(condition, code):
    if not condition:
        raise PolicyError(code)


def enabled(value):
    return isinstance(value, str) and value.lower() == "true"


def valid_windows_root(value):
    return (isinstance(value, str) and 0 < len(value) <= 1024 and
            not any(ord(char) < 32 for char in value) and PureWindowsPath(value).is_absolute())


def preflight(env, request_build=False, signing_required=True):
    """Check declared configuration only, without reading SDK or credential files."""
    missing = []
    if not enabled(env.get("GITHUB_ACTIONS", "")):
        missing.append("github_actions_context_required")
    if env.get("GITHUB_EVENT_NAME") != "workflow_dispatch":
        missing.append("manual_dispatch_required")
    branch = env.get("NF_DEFAULT_BRANCH", "")
    if not branch or env.get("GITHUB_REF") != f"refs/heads/{branch}":
        missing.append("default_branch_required")
    if not enabled(env.get("GITHUB_REF_PROTECTED", "")):
        missing.append("protected_branch_required")
    if not enabled(env.get("NF_REPOSITORY_PRIVATE", "")):
        missing.append("private_repository_required")
    if not enabled(env.get("NF_HARMONY_TEST_ENABLED", "")):
        missing.append("NF_HARMONY_TEST_ENABLED")
    for name in PATH_SETTINGS:
        if not valid_windows_root(env.get(name, "")):
            missing.append(name)
    for name in HASH_SETTINGS if signing_required else HASH_SETTINGS[:2]:
        if not HEX_SHA256.fullmatch(env.get(name, "")):
            missing.append(name)
    if env.get("NF_HARMONY_TEST_TOOLSET_VERSION") not in TOOLSET_HVIGOR:
        missing.append("NF_HARMONY_TEST_TOOLSET_VERSION")
    if env.get("NF_HARMONY_TEST_BUNDLE_NAME", TEST_BUNDLE) != TEST_BUNDLE:
        missing.append("independent_test_bundle_required")
    for kind in SECRET_KINDS if signing_required else ():
        name = f"NF_HARMONY_TEST_{kind}_PRESENT"
        if not enabled(env.get(name, "")):
            missing.append(name)
    return {
        "state": "not-configured" if missing else "configuration-present",
        "canAttemptBuild": bool(request_build and not missing),
        "requestedBuild": bool(request_build),
        "missing": missing,
        "sdkVerified": False,
        "hapProduced": False,
        "deviceTested": False,
    }


def github_file(env, name):
    require(enabled(env.get("GITHUB_ACTIONS", "")), "github_context_required")
    target = Path(env.get(name, ""))
    temporary = Path(env.get("RUNNER_TEMP", ""))
    require(bool(env.get(name)) and bool(env.get("RUNNER_TEMP")), "github_file_missing")
    require(target.is_absolute() and target.is_file() and not target.is_symlink(), "github_file_invalid")
    require(target.resolve().is_relative_to(temporary.resolve()), "github_file_outside_runner_temp")
    return target


def report_preflight(result, env, github_output=False, github_summary=False):
    if github_output:
        target = github_file(env, "GITHUB_OUTPUT")
        with target.open("a", encoding="utf-8") as stream:
            stream.write(f"state={result['state']}\ncan_attempt_build={str(result['canAttemptBuild']).lower()}\n")
    if github_summary:
        target = github_file(env, "GITHUB_STEP_SUMMARY")
        with target.open("a", encoding="utf-8") as stream:
            stream.write("## HarmonyOS development build preflight\n\n")
            stream.write(f"State: **{result['state']}**. SDK verified: **false**. HAP produced: **false**.\n\n")
            if result["missing"]:
                stream.write("Missing declared configuration:\n" +
                             "".join(f"- `{name}`\n" for name in result["missing"]) + "\n")
            stream.write("No SDK installation, signing, device connection, or placeholder HAP was performed. "
                         "Configuration presence alone is not SDK validation. Development HAPs contain a "
                         "device-scoped profile and must remain private.\n")
    print(json.dumps(result, ensure_ascii=True, indent=2))


MAX_JSON = 2 * 1024 * 1024
MAX_NOTICE = 16 * 1024 * 1024
MAX_HAP = 256 * 1024 * 1024
SOURCE_ID = re.compile(r"[0-9a-f]{40}")
VERSION = re.compile(r"[0-9][0-9A-Za-z._+-]{0,63}")
UDID = re.compile(r"[0-9a-fA-F]{64}")


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, "duplicate_json_key")
        result[key] = value
    return result


def read_json(path, with_digest=False):
    path = Path(path)
    require(path.is_file() and not path.is_symlink() and path.stat().st_size <= MAX_JSON, "json_input_invalid")
    try:
        with path.open("rb") as stream:
            data = stream.read(MAX_JSON + 1)
        require(len(data) <= MAX_JSON, "json_input_oversized")
        parsed = json.loads(data, object_pairs_hook=unique_object)
        return (parsed, hashlib.sha256(data).hexdigest()) if with_digest else parsed
    except (UnicodeError, json.JSONDecodeError):
        raise PolicyError("invalid_json") from None


def file_digest(path, limit=MAX_HAP):
    path = Path(path)
    require(path.is_file() and not path.is_symlink() and path.stat().st_size <= limit, "file_input_invalid")
    digest, total = hashlib.sha256(), 0
    with path.open("rb") as stream:
        while chunk := stream.read(1024 * 1024):
            total += len(chunk)
            require(total <= limit, "file_input_oversized")
            digest.update(chunk)
    return digest.hexdigest()


def sha(value, code):
    require(isinstance(value, str) and HEX_SHA256.fullmatch(value), code)
    return value.lower()


def integer(value, code):
    require(type(value) is int and value >= 0, code)
    return value


def validate_inventory(path, expected_digest, source, toolset, sign_tool):
    require(SOURCE_ID.fullmatch(source), "source_identity_invalid")
    data, actual_digest = read_json(path, with_digest=True)
    require(actual_digest == sha(expected_digest, "inventory_pin_invalid"), "inventory_pin_mismatch")
    require(isinstance(data, dict) and type(data.get("schemaVersion")) is int and data["schemaVersion"] == 1,
            "inventory_schema_invalid")
    require(data.get("sourceCommit") == source, "inventory_source_mismatch")
    sdk, notices = data.get("sdk"), data.get("notices")
    require(isinstance(sdk, dict) and isinstance(notices, dict), "inventory_components_missing")
    require(type(sdk.get("apiVersion")) is int and sdk["apiVersion"] == 26 and
            sdk.get("runtimeOS") == "HarmonyOS" and sdk.get("releaseType") == "Release", "commercial_sdk_identity_invalid")
    version = sdk.get("version")
    require(isinstance(version, str) and re.fullmatch(r"[0-9A-Za-z][0-9A-Za-z._+-]{0,79}", version), "sdk_version_invalid")
    require(toolset in TOOLSET_HVIGOR and sdk.get("toolsetVersion") == toolset, "toolset_identity_mismatch")
    require(sha(sdk.get("signToolSha256"), "sign_tool_pin_invalid") == sha(sign_tool, "sign_tool_pin_invalid"),
            "sign_tool_pin_mismatch")
    require(notices.get("file") == "THIRD-PARTY-NOTICES.txt", "notice_filename_invalid")
    notice_pin = sha(notices.get("sha256"), "notice_pin_invalid")
    require(file_digest(Path(path).parent / notices["file"], MAX_NOTICE) == notice_pin, "notice_pin_mismatch")
    return {"sourceCommit": source, "sdkVersion": version, "toolsetVersion": toolset,
            "hvigorVersion": TOOLSET_HVIGOR[toolset], "noticeSha256": notice_pin}


def certificate_der(value):
    require(isinstance(value, str) and 0 < len(value) <= MAX_JSON, "profile_certificate_invalid")
    text = value.strip()
    if text.startswith("-----BEGIN CERTIFICATE-----"):
        match = re.fullmatch(r"-----BEGIN CERTIFICATE-----\s*([A-Za-z0-9+/=\s]+?)\s*-----END CERTIFICATE-----", text)
        require(match is not None, "profile_certificate_invalid")
        text = match.group(1)
    try:
        der = base64.b64decode(re.sub(r"\s", "", text), validate=True)
    except (ValueError, binascii.Error):
        raise PolicyError("profile_certificate_invalid") from None
    require(0 < len(der) <= 262144, "profile_certificate_invalid")
    return der


def validate_profile_metadata(data, profile_pin, cert_pin, now=None):
    """Policy only. The SDK bridge must first verify the actual HAP, CMS and X509."""
    now = int(time.time()) if now is None else integer(now, "clock_invalid")
    profile_pin, cert_pin = sha(profile_pin, "profile_pin_invalid"), sha(cert_pin, "cert_pin_invalid")
    require(isinstance(data, dict), "metadata_invalid")
    require(sha(data.get("profileSha256"), "profile_hash_invalid") == profile_pin, "profile_pin_mismatch")
    profile, cert = data.get("profile"), data.get("certificate")
    require(isinstance(profile, dict) and isinstance(cert, dict), "metadata_components_missing")
    require(profile.get("type") == "debug", "debug_profile_required")
    bundle = profile.get("bundle-info")
    require(isinstance(bundle, dict) and bundle.get("bundle-name") == TEST_BUNDLE, "test_bundle_mismatch")
    require(sha(cert.get("sha256"), "certificate_hash_invalid") == cert_pin, "certificate_pin_mismatch")
    require(hashlib.sha256(certificate_der(bundle.get("development-certificate"))).hexdigest() == cert_pin,
            "profile_certificate_mismatch")
    require(cert.get("algorithm") == "1.2.840.10045.2.1", "ecdsa_certificate_required")
    before = integer(cert.get("notBefore"), "certificate_time_invalid")
    after = integer(cert.get("notAfter"), "certificate_time_invalid")
    require(before <= now <= after and before < after, "certificate_not_currently_valid")
    validity = profile.get("validity")
    require(isinstance(validity, dict), "profile_validity_missing")
    before = integer(validity.get("not-before"), "profile_time_invalid")
    after = integer(validity.get("not-after"), "profile_time_invalid")
    require(before <= now <= after and before < after, "profile_not_currently_valid")
    debug = profile.get("debug-info")
    require(isinstance(debug, dict) and debug.get("device-id-type") == "udid", "udid_profile_required")
    devices = debug.get("device-ids")
    require(isinstance(devices, list) and 0 < len(devices) <= 100, "registered_devices_required")
    require(all(isinstance(device, str) and UDID.fullmatch(device) for device in devices), "device_identifier_invalid")
    normalized = sorted(device.upper() for device in devices)
    require(len(set(normalized)) == len(normalized), "duplicate_device_identifier")
    roster = json.dumps(normalized, separators=(",", ":"), ensure_ascii=True).encode("ascii")
    return {"policyOnly": True, "sdkVerificationRequired": True, "bundleName": TEST_BUNDLE,
            "profileType": "debug", "profileSha256": profile_pin, "certificateSha256": cert_pin,
            "registeredDeviceCount": len(normalized), "registeredDeviceSetSha256": hashlib.sha256(roster).hexdigest(),
            "deviceTested": False}


def audit_payload(path, notice):
    """Check real package structure, not its cryptographic signature or installation."""
    digest = file_digest(path)
    notice_hash = file_digest(notice, MAX_NOTICE)
    with zipfile.ZipFile(path) as archive:
        entries, names, expanded = archive.infolist(), set(), 0
        require(len(entries) <= 4096, "package_entry_limit")
        for entry in entries:
            name = entry.filename
            parts = name.rstrip("/").split("/")
            require(name and not name.startswith("/") and not any(ord(char) < 32 for char in name) and
                    "\\" not in name and ":" not in name and all(part not in ("", ".", "..") for part in parts),
                    "package_path_invalid")
            require(name.casefold() not in names and not stat.S_ISLNK(entry.external_attr >> 16), "package_entry_ambiguous")
            names.add(name.casefold())
            require(not re.search(r"(?i)(^|/)(probe|persistent[_-]?probe|m0probe|m0-probe)(/|\.|$)|\.(p12|pfx|jks|pem|key|p7b)$", name),
                    "package_private_or_probe_material")
            require(not name.startswith("libs/") or len(parts) < 2 or parts[1] == "arm64-v8a", "package_abi_mismatch")
            expanded += entry.file_size
            require(expanded <= MAX_HAP and not entry.flag_bits & 1, "package_expansion_invalid")
        require("libs/arm64-v8a/libnf_host.so" in archive.namelist(), "native_host_missing")
        with archive.open("libs/arm64-v8a/libnf_host.so") as stream:
            header = stream.read(64)
        require(len(header) == 64 and header[:6] == b"\x7fELF\x02\x01" and
                struct.unpack_from("<HH", header, 16) == (3, 183), "native_host_not_arm64_elf")
        require("module.json" in archive.namelist(), "compiled_manifest_missing")
        module = archive.getinfo("module.json")
        require(0 < module.file_size <= MAX_JSON, "compiled_manifest_invalid")
        try:
            data = json.loads(archive.read(module), object_pairs_hook=unique_object)
        except (UnicodeError, json.JSONDecodeError):
            raise PolicyError("compiled_manifest_invalid") from None
        require(isinstance(data, dict), "compiled_manifest_invalid")
        app, target = data.get("app"), data.get("module")
        require(isinstance(app, dict) and isinstance(target, dict) and app.get("bundleName") == TEST_BUNDLE and
                target.get("name") == "entry" and target.get("type") == "entry", "test_entry_identity_invalid")
        for record in (app, target):
            require("debug" not in record or type(record["debug"]) is bool, "debug_flag_invalid")
        version, code = app.get("versionName"), app.get("versionCode")
        require(isinstance(version, str) and VERSION.fullmatch(version), "app_version_invalid")
        require(type(code) is int and 0 < code <= 2147483647, "app_version_code_invalid")
        require("resources/rawfile/THIRD-PARTY-NOTICES.txt" in archive.namelist(), "packaged_notices_missing")
        packaged_notice = archive.getinfo("resources/rawfile/THIRD-PARTY-NOTICES.txt")
        require(0 < packaged_notice.file_size <= MAX_NOTICE, "packaged_notices_invalid")
        with archive.open(packaged_notice) as stream:
            packaged_hash = hashlib.sha256(stream.read(MAX_NOTICE + 1)).hexdigest()
        require(packaged_hash == notice_hash, "packaged_notice_mismatch")
        require(archive.testzip() is None, "package_crc_invalid")
    return {"policyOnly": True, "bundleName": TEST_BUNDLE, "version": version, "versionCode": code,
            "bytes": Path(path).stat().st_size, "sha256": digest, "noticeSha256": notice_hash}


def prepare_test_identity(env):
    """Only alter this job's clean private checkout, never a user's working copy."""
    require(not preflight(env, signing_required=False)["missing"], "private_configured_ci_required")
    workspace = env.get("GITHUB_WORKSPACE", "")
    require(workspace and Path(workspace).resolve() == ROOT.resolve(), "owned_checkout_required")
    status = subprocess.run(["git", "status", "--porcelain", "--untracked-files=normal"], cwd=ROOT,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=True, timeout=30)
    require(not status.stdout.strip(), "clean_checkout_required")
    source = subprocess.run(["git", "rev-parse", "HEAD"], cwd=ROOT, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True, check=True, timeout=30).stdout.strip()
    require(SOURCE_ID.fullmatch(source) and source == env.get("GITHUB_SHA"), "checkout_source_mismatch")
    require(not (ROOT / "apps/harmony/.sign").exists(), "existing_signing_directory_forbidden")
    run = env.get("GITHUB_RUN_NUMBER", "")
    require(run.isdecimal() and 0 < int(run) <= 2147483647, "test_version_code_invalid")
    app_path = ROOT / "apps/harmony/AppScope/app.json5"
    app_data = read_json(app_path)
    require(isinstance(app_data, dict) and isinstance(app_data.get("app"), dict), "source_app_invalid")
    app = app_data["app"]
    require(app.get("bundleName") == "org.narrafork.connector", "source_bundle_invalid")
    version = app.get("versionName")
    require(isinstance(version, str) and VERSION.fullmatch(version) and len(version) + 5 <= 32, "source_version_invalid")
    edits = {app_path: app_data}
    for folder, label in (("base", "NarraFork 连接器（测试）"), ("en", "NarraFork Connector (test)")):
        path = ROOT / f"apps/harmony/AppScope/resources/{folder}/element/string.json"
        data = read_json(path)
        require(isinstance(data, dict) and isinstance(data.get("string"), list), "source_labels_invalid")
        entries = [entry for entry in data["string"] if isinstance(entry, dict) and entry.get("name") == "app_name"]
        require(len(entries) == 1, "source_label_missing")
        entries[0]["value"] = label
        edits[path] = data
    app.update(bundleName=TEST_BUNDLE, versionName=version + "-test", versionCode=int(run))
    for path, data in edits.items():
        path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return {"bundleName": TEST_BUNDLE, "version": app["versionName"], "versionCode": app["versionCode"]}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, epilog=PREPARATION_HELP,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    check = commands.add_parser("preflight", help="Report missing configuration without creating any artifact",
                                epilog=PREPARATION_HELP, formatter_class=argparse.RawDescriptionHelpFormatter)
    check.add_argument("--request-build", action="store_true", help="Fail if a real build was requested without prerequisites")
    check.add_argument("--github-output", action="store_true")
    check.add_argument("--github-summary", action="store_true")
    inventory = commands.add_parser("inventory", help="Validate independently pinned build inputs")
    inventory.add_argument("--file", type=Path, required=True)
    inventory.add_argument("--digest", required=True)
    inventory.add_argument("--source", required=True)
    inventory.add_argument("--toolset", required=True)
    inventory.add_argument("--sign-tool", required=True)
    payload = commands.add_parser("payload", help="Check HAP structure, never cryptographic installation eligibility")
    payload.add_argument("--hap", type=Path, required=True)
    payload.add_argument("--notice", type=Path, required=True)
    profile = commands.add_parser("profile", help="Policy only; SDK verification of the actual HAP and CMS is mandatory")
    profile.add_argument("--metadata", type=Path, required=True)
    profile.add_argument("--profile-pin", required=True)
    profile.add_argument("--cert-pin", required=True)
    profile.add_argument("--now", type=int)
    commands.add_parser("prepare-test", help="Prepare independent identity only in this job's clean private checkout")
    args = parser.parse_args(argv)
    try:
        if args.command == "preflight":
            result = preflight(os.environ, args.request_build)
            report_preflight(result, os.environ, args.github_output, args.github_summary)
            return 2 if args.request_build and result["missing"] else 0
        if args.command == "inventory":
            result = validate_inventory(args.file, args.digest, args.source, args.toolset, args.sign_tool)
        elif args.command == "payload":
            result = audit_payload(args.hap, args.notice)
        elif args.command == "profile":
            result = validate_profile_metadata(read_json(args.metadata), args.profile_pin, args.cert_pin, args.now)
        else:
            result = prepare_test_identity(os.environ)
        print(json.dumps(result, ensure_ascii=True, indent=2))
        return 0
    except PolicyError as error:
        print(f"Harmony test policy failed: {error}", file=sys.stderr)
        return 1
    except (OSError, TypeError, KeyError, subprocess.SubprocessError, zipfile.BadZipFile):
        print("Harmony test check failed: input_or_io_error", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
