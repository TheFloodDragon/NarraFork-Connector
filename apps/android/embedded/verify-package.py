#!/usr/bin/env python3
"""Verify the locked official engine and a complete ABI-specific embedded-edition APK.

AAR-only (also run by Gradle preBuild):
  python3 verify-package.py --engine-aar /path/to/geckoview.aar
APK (aapt badging and apksigner/zipalign must be run against this same APK by CI):
  python3 verify-package.py app.apk --abi arm64-v8a --engine-aar geckoview.aar \
      --badging package.txt --build-type debug --report build.json

ARM32 is explicitly a legacy 4 KiB engine package. All NarraFork core libraries,
plus every engine library on ARM64/x86_64, must support 16 KiB ELF pages. The
script never downloads an engine and never treats a package audit as a device test.
"""
import argparse
import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import re
import struct
import sys
import zipfile


ROOT = Path(__file__).resolve().parent
CORE_LIBRARIES = {"libconnector_app.so", "libnf_connector_jni.so"}
CORE_EXPORTS = {
    "nf_open", "nf_call", "nf_call_native", "nf_free", "nf_close", "nf_authenticate",
    "nf_mfa", "nf_restore", "nf_cache_key", "nf_session_copy",
}
JNI_EXPORTS = {
    "Java_dev_narrafork_connector_CoreBindings_" + method
    for method in ("open", "request", "nativeRequest", "close", "authenticate", "mfa", "restore", "cacheKey", "copySession")
}
TEST_MARKERS = (
    b"Api28SmokeInstrumentation", b"EmbeddedSmokeInstrumentation", b"JniHost",
    b"Lorg/junit/", b"Landroidx/test/", b"Lorg/robolectric/",
)
DEX_MAGICS = {b"dex\n035\0", b"dex\n037\0", b"dex\n038\0"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def stream_digest(stream):
    digest = hashlib.sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        digest.update(chunk)
    return digest.hexdigest()


def file_digest(path):
    with path.open("rb") as stream:
        return stream_digest(stream)


def member_digest(archive, name):
    with archive.open(name) as stream:
        return stream_digest(stream)


def checked_members(archive):
    names = archive.namelist()
    require(len(names) == len(set(names)), "Duplicate ZIP members")
    for name in names:
        parts = PurePosixPath(name)
        require(not parts.is_absolute() and ".." not in parts.parts and "\\" not in name,
                f"Invalid archive path: {name}")
    return set(names)


def check_locked_file(path, record, label):
    require(path.is_file() and not path.is_symlink(), f"{label} is missing or a symlink: {path}")
    require(path.stat().st_size == record["bytes"], f"{label} size differs from engine-lock.json")
    actual = file_digest(path)
    require(actual == record["sha256"], f"{label} SHA-256 mismatch: {actual}")
    return actual


def verify_engine(path, lock, sources=None):
    digest = check_locked_file(path, lock["aar"], "Official engine AAR")
    with zipfile.ZipFile(path) as archive:
        names = checked_members(archive)
        native = {name for name in names if name.startswith("jni/") and name.endswith(".so")}
        expected = {f"jni/{abi}/{name}" for abi in lock["abis"] for name in lock["nativeLibraries"]}
        require(native == expected, f"Official engine native inventory differs: missing={sorted(expected-native)}, extra={sorted(native-expected)}")
        require(all(archive.getinfo(name).file_size > 0 for name in expected), "Empty engine library")
        omni = lock["omni"]["path"]
        require(archive.getinfo(omni).file_size == lock["omni"]["bytes"], "Missing/incomplete engine omni.ja")
        require(archive.getinfo("classes.jar").file_size > 0, "Missing GeckoView Java API")
        metadata = archive.read("META-INF/com/android/build/gradle/aar-metadata.properties").decode("utf-8")
        properties = dict(line.split("=", 1) for line in metadata.splitlines() if "=" in line and not line.startswith("#"))
        require(int(properties.get("minCompileSdk", "0")) == lock["minCompileSdk"], "Changed GeckoView minCompileSdk")
        require(int(properties.get("minCompileMinorSdk", "0")) == lock["minCompileMinorSdk"], "Changed GeckoView minor compile SDK")
        with zipfile.ZipFile(io.BytesIO(archive.read(omni))) as engine_assets:
            license_path = lock["license"]["engineThirdPartyNotices"].split("!/", 1)[1]
            require(engine_assets.getinfo(license_path).file_size > 0, "Missing upstream engine third-party licenses")
    source_digest = None
    if sources is not None:
        source_digest = check_locked_file(sources, lock["sources"], "Official GeckoView sources")
        with zipfile.ZipFile(sources) as archive:
            require(any(name.endswith("GeckoRuntime.java") for name in checked_members(archive)), "Missing GeckoView Java sources")
    return {"engineAarSha256": digest, "engineSourcesSha256Verified": source_digest}


def elf_loads(data, abi, name):
    require(len(data) >= 64 and data[:4] == b"\x7fELF", f"Invalid native ELF: {name}")
    require(data[4:6] == bytes([abi["elfClass"], 1]) and struct.unpack_from("<H", data, 18)[0] == abi["elfMachine"],
            f"Wrong native ABI: {name}")
    require(struct.unpack_from("<H", data, 16)[0] == 3, f"Not an ELF shared object: {name}")
    is64 = data[4] == 2
    offset = struct.unpack_from("<Q" if is64 else "<I", data, 32 if is64 else 28)[0]
    size, count = struct.unpack_from("<HH", data, 54 if is64 else 42)
    require(size >= (56 if is64 else 32) and count > 0 and offset + size * count <= len(data),
            f"Invalid ELF program table: {name}")
    loads = []
    for index in range(count):
        row = struct.unpack_from("<IIQQQQQQ" if is64 else "<IIIIIIII", data, offset + index * size)
        if row[0] == 1:
            off, va, filesz, memsz, align = (row[2], row[3], row[5], row[6], row[7]) if is64 else (row[1], row[2], row[4], row[5], row[7])
            require(filesz <= memsz and align > 0 and align & (align - 1) == 0, f"Invalid ELF load segment: {name}")
            loads.append((off, va, align))
    require(loads, f"Missing ELF load segments: {name}")
    return loads


def check_page_alignment(loads, minimum, name):
    require(all(align >= minimum and offset % minimum == address % minimum for offset, address, align in loads),
            f"{name} does not support {minimum}-byte ELF pages")


def dynamic_symbols(data):
    """Read defined dynamic functions and DT_NEEDED entries; no ambient readelf needed."""
    is64 = data[4] == 2
    offset = struct.unpack_from("<Q" if is64 else "<I", data, 40 if is64 else 32)[0]
    size, count = struct.unpack_from("<HH", data, 58 if is64 else 46)
    require(size >= (64 if is64 else 40) and count > 0 and offset + size * count <= len(data), "Invalid ELF section table")
    sections = [struct.unpack_from("<IIQQQQIIQQ" if is64 else "<IIIIIIIIII", data, offset + index * size) for index in range(count)]

    def contents(section):
        start, length = section[4:6]
        require(start + length <= len(data), "Truncated ELF section")
        return data[start:start + length]

    def string(table, start):
        end = table.find(b"\0", start)
        require(0 <= start < len(table) and end >= start, "Invalid ELF string")
        return table[start:end].decode("ascii", errors="strict")

    exports, needed = {}, set()
    executable_bytes = sum(row[5] for row in sections if row[1] == 1 and row[2] & 4)
    for section in sections:
        if section[1] not in (6, 11):
            continue
        require(section[6] < len(sections), "Invalid ELF section link")
        strings = contents(sections[section[6]])
        entries = contents(section)
        stride = section[9]
        minimum_stride = (24 if is64 else 16) if section[1] == 11 else (16 if is64 else 8)
        require(stride >= minimum_stride and len(entries) % stride == 0, "Invalid ELF dynamic entry size")
        for entry in range(0, len(entries), stride):
            if section[1] == 11:
                row = struct.unpack_from("<IBBHQQ" if is64 else "<IIIBBH", entries, entry)
                name, info, defined, function_size = (row[0], row[1], row[3], row[5]) if is64 else (row[0], row[3], row[5], row[2])
                if defined and info & 15 == 2 and info >> 4 in (1, 2):
                    exports[string(strings, name)] = function_size
            else:
                tag, value = struct.unpack_from("<qQ" if is64 else "<iI", entries, entry)
                if tag == 1:
                    needed.add(string(strings, value))
    return exports, needed, executable_bytes


def check_core(data, name):
    exports, needed, executable_bytes = dynamic_symbols(data)
    if name == "libconnector_app.so":
        require(len(data) >= 1024 * 1024 and executable_bytes >= 256 * 1024, "Native core is too small; a test stub is not a deliverable")
        require(CORE_EXPORTS <= exports.keys(), f"Missing native core functions: {sorted(CORE_EXPORTS-exports.keys())}")
        # Optimized exported wrappers may be short tail calls; judge the complete text
        # payload and defined API, not an arbitrary per-wrapper instruction count.
        require(all(exports[name] > 0 for name in CORE_EXPORTS), "Native core entry points have no defined code")
    else:
        require(JNI_EXPORTS <= exports.keys(), f"Missing JNI bridge entry points: {sorted(JNI_EXPORTS-exports.keys())}")
        require("libconnector_app.so" in needed, "JNI bridge does not link the actual NarraFork core")
    return {"definedFunctions": len(exports), "executableBytes": executable_bytes}


def check_zip_alignment(path, member, minimum):
    require(member.compress_type == zipfile.ZIP_STORED, f"Native library must be uncompressed: {member.filename}")
    with path.open("rb") as stream:
        stream.seek(member.header_offset)
        header = stream.read(30)
    require(header[:4] == b"PK\x03\x04", "Invalid native ZIP local header")
    name_size, extra_size = struct.unpack_from("<HH", header, 26)
    start = member.header_offset + 30 + name_size + extra_size
    require(start % minimum == 0, f"Native ZIP entry lacks {minimum}-byte alignment: {member.filename}")


def verify_badging(path, abi, build_type):
    badging = path.read_text(encoding="utf-8-sig")
    package_line = next((line for line in badging.splitlines() if line.startswith("package: ")), "")
    package = dict(re.findall(r"(\w+)='([^']*)'", package_line))
    props = dict(line.split("=", 1) for line in (ROOT.parent / "gradle.properties").read_text(encoding="utf-8").splitlines()
                 if "=" in line and not line.lstrip().startswith("#"))
    expected_package = props["nfApplicationId"] + (".debug" if build_type == "debug" else "")
    require(package.get("name") == expected_package, f"Unexpected application ID: {package.get('name')}")
    require(package.get("versionName") == props["nfVersionName"] and package.get("versionCode") == props["nfVersionCode"],
            "Unexpected app version")
    require(re.search(r"^sdkVersion:'26'$", badging, re.MULTILINE), "APK must preserve minSdk 26")
    require(re.search(r"^targetSdkVersion:'36'$", badging, re.MULTILINE), "Unexpected target SDK")
    native_line = next((line for line in badging.splitlines() if line.startswith("native-code:")), "")
    require(re.findall(r"'([^']*)'", native_line) == [abi], "APK must contain exactly its selected ABI")
    labels = [line for line in badging.splitlines() if line.startswith("application-label")]
    require("application-label:'NarraFork Connector'" in labels and
            all(line.partition(":")[2] == "'NarraFork Connector'" for line in labels),
            "Unexpected or missing Connector launcher name")
    for activity in re.findall(r"^launchable-activity: .*?\blabel='([^']*)'", badging, re.MULTILINE):
        require(activity in ("", "NarraFork Connector"), "Activity overrides Connector launcher name")
    return expected_package, package["versionName"], int(package["versionCode"])


def app_payload(archive, abi_name, library_names):
    names = checked_members(archive)
    require({"AndroidManifest.xml", "classes.dex"} <= names, "Missing main app manifest/DEX")
    native = {name for name in names if name.startswith("lib/") and name.endswith(".so")}
    expected = {f"lib/{abi_name}/{name}" for name in library_names}
    require(native == expected, f"Incomplete/foreign native payload: missing={sorted(expected-native)}, extra={sorted(native-expected)}")
    require(not any(name.startswith(("assets/probe/", "assets/fixtures/", "assets/androidTest/")) or
                    any(marker.decode() in name for marker in TEST_MARKERS[:3]) for name in names),
            "Test fixtures leaked into the main APK")
    for name in sorted(names):
        if name.endswith(".dex"):
            dex = archive.read(name)
            require(dex[:8] in DEX_MAGICS, f"DEX version incompatible with minSdk 26: {name}")
            require(not any(marker in dex for marker in TEST_MARKERS), f"Test runner/dependency leaked into main DEX: {name}")
    return names, native


def verify_apk(path, aar_path, abi_name, build_type, badging_path, lock):
    require(path.is_file() and not path.is_symlink(), f"APK is missing or a symlink: {path}")
    package, version, version_code = verify_badging(badging_path, abi_name, build_type)
    abi = lock["abis"][abi_name]
    engine_minimum = abi["upstreamLoadAlignment"]
    native_report = {}
    with zipfile.ZipFile(path) as archive, zipfile.ZipFile(aar_path) as upstream:
        names, native = app_payload(archive, abi_name, CORE_LIBRARIES | set(lock["nativeLibraries"]))
        for name in sorted(native):
            member = archive.getinfo(name)
            basename = PurePosixPath(name).name
            is_core = basename in CORE_LIBRARIES
            minimum = 16384 if is_core else engine_minimum
            with archive.open(name) as stream:
                header = stream.read(65536)
            loads = elf_loads(header, abi, name)
            check_page_alignment(loads, minimum, name)
            check_zip_alignment(path, member, engine_minimum)
            details = {"bytes": member.file_size, "loadAlignmentBytes": min(row[2] for row in loads)}
            if is_core:
                details.update(check_core(archive.read(name), basename))
            else:
                original = f"jni/{abi_name}/{basename}"
                require(member.file_size == upstream.getinfo(original).file_size and member_digest(archive, name) == member_digest(upstream, original),
                        f"Packaged engine library differs from reviewed AAR: {name}")
            native_report[name] = details
        omni = lock["omni"]["path"]
        require(omni in names and archive.getinfo(omni).file_size == lock["omni"]["bytes"], "Missing/incomplete bundled omni.ja")
        require(member_digest(archive, omni) == member_digest(upstream, omni), "Packaged engine assets differ from reviewed AAR")
        require(json.loads(archive.read("assets/licenses/engine-lock.json")) == lock, "Packaged engine lock differs from reviewed lock")
        for name in ("mpl_2_0.txt", "geckoview_notice.txt"):
            local = (ROOT / "src/main/res/raw" / name).read_bytes()
            require(archive.read(f"assets/licenses/{name}") == local and local, f"Missing/modified engine license text: {name}")
        if build_type == "release":
            require(archive.getinfo("assets/licenses/THIRD-PARTY-NOTICES.txt").file_size > 0, "Missing release third-party notices")
        require(archive.testzip() is None, "APK ZIP CRC failure")
    return {
        "apk": path.name, "bytes": path.stat().st_size, "sha256": file_digest(path),
        "package": package, "versionName": version, "versionCode": version_code,
        "minSdk": 26, "targetSdk": 36, "abis": [abi_name], "buildType": build_type,
        "engineVersion": lock["version"], "engineAarSha256": lock["aar"]["sha256"],
        "engineSourceRevision": lock["sourceRevision"], "completeBundledEngine": True,
        "pageSizeCompatibilityBytes": engine_minimum, "engine16KiB": engine_minimum >= 16384,
        "core16KiB": True, "nativeCoreStructuralChecks": True, "nativeLibraries": native_report,
        "deviceTested": False, "signatureVerifiedByThisScript": False,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("apk", nargs="?", type=Path)
    parser.add_argument("--engine-aar", required=True, type=Path)
    parser.add_argument("--engine-sources", type=Path, help="Optional official sources JAR to verify against its pinned SHA-256")
    parser.add_argument("--lock", type=Path, default=ROOT / "engine-lock.json")
    parser.add_argument("--abi", choices=("armeabi-v7a", "arm64-v8a", "x86_64"))
    parser.add_argument("--badging", type=Path, help="aapt dump badging output for this exact APK")
    parser.add_argument("--build-type", choices=("debug", "release"), default="debug")
    parser.add_argument("--report", type=Path)
    args = parser.parse_args(argv)
    if args.apk is not None and (args.abi is None or args.badging is None):
        parser.error("APK verification requires --abi and --badging from the same APK")
    lock = json.loads(args.lock.read_text(encoding="utf-8"))
    require(lock["schemaVersion"] == 1, "Unsupported engine lock schema")
    require(re.fullmatch(r"org\.mozilla\.geckoview:geckoview:[0-9]+\.[0-9]+\.[0-9]+", lock["coordinate"]), "Engine dependency must use an exact release coordinate")
    result = verify_engine(args.engine_aar, lock, args.engine_sources)
    if args.apk is not None:
        result.update(verify_apk(args.apk, args.engine_aar, args.abi, args.build_type, args.badging, lock))
    output = json.dumps(result, indent=2, ensure_ascii=False) + "\n"
    if args.report is not None:
        args.report.write_text(output, encoding="utf-8")
    print(output, end="")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, struct.error, zipfile.BadZipFile) as error:
        print(f"Embedded package verification failed: {error}", file=sys.stderr)
        sys.exit(1)
