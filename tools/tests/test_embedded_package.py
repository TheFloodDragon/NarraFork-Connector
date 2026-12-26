"""Small regression fixtures for embedded APK auditing; no SDK, engine or native build."""
import copy
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import struct
import tempfile
import unittest
from xml.etree import ElementTree
import zipfile


ROOT = Path(__file__).resolve().parents[2]
MODULE = ROOT / "apps/android/embedded"
SPEC = importlib.util.spec_from_file_location("embedded_package", MODULE / "verify-package.py")
audit = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(audit)
LOCK = json.loads((MODULE / "engine-lock.json").read_text(encoding="utf-8"))


def elf_header(abi_name="arm64-v8a", alignment=16384, file_offset=0, address=0):
    abi = LOCK["abis"][abi_name]
    is64 = abi["elfClass"] == 2
    data = bytearray(128)
    data[:7] = b"\x7fELF" + bytes([abi["elfClass"], 1, 1])
    struct.pack_into("<HHI", data, 16, 3, abi["elfMachine"], 1)
    if is64:
        struct.pack_into("<Q", data, 32, 64)
        struct.pack_into("<HH", data, 54, 56, 1)
        struct.pack_into("<IIQQQQQQ", data, 64, 1, 5, file_offset, address, address, 128, 128, alignment)
    else:
        struct.pack_into("<I", data, 28, 52)
        struct.pack_into("<HH", data, 42, 32, 1)
        struct.pack_into("<IIIIIIII", data, 52, 1, file_offset, address, address, 128, 128, 5, alignment)
    return bytes(data)


def elf_symbol_fixture(exports, *, dependency="libconnector_app.so", undefined=False):
    data = bytearray(8192)
    data[:128] = elf_header()
    struct.pack_into("<Q", data, 40, 128)
    struct.pack_into("<HH", data, 58, 64, 4)
    strings = bytearray(b"\0")
    symbols = bytearray(24)
    for name in sorted(exports):
        offset = len(strings)
        strings.extend(name.encode() + b"\0")
        symbols.extend(struct.pack("<IBBHQQ", offset, 0x12, 0, 0 if undefined else 1, 0, 8))
    dependency_offset = len(strings)
    strings.extend(dependency.encode() + b"\0")
    data[512:512 + len(strings)] = strings
    data[2048:2048 + len(symbols)] = symbols
    struct.pack_into("<IIQQQQIIQQ", data, 192, 0, 3, 0, 0, 512, len(strings), 0, 0, 1, 0)
    struct.pack_into("<IIQQQQIIQQ", data, 256, 0, 11, 0, 0, 2048, len(symbols), 1, 0, 8, 24)
    struct.pack_into("<IIQQQQIIQQ", data, 320, 0, 6, 0, 0, 4096, 32, 1, 0, 8, 16)
    struct.pack_into("<qQqQ", data, 4096, 1, dependency_offset, 0, 0)
    return bytes(data)


def archive_file(path, entries):
    with zipfile.ZipFile(path, "w") as archive:
        for name, data in entries.items():
            archive.writestr(name, data)


def fake_aar(path, *, omit=None, minor=2, license_present=True):
    lock = copy.deepcopy(LOCK)
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        archive.writestr("chrome/toolkit/content/global/" + ("license.html" if license_present else "missing.html"), b"license fixture")
    omni = buffer.getvalue()
    lock["omni"]["bytes"] = len(omni)
    entries = {f"jni/{abi}/{name}": elf_header(abi, LOCK["abis"][abi]["upstreamLoadAlignment"])
               for abi in lock["abis"] for name in lock["nativeLibraries"]}
    entries.update({"classes.jar": b"java fixture", "assets/omni.ja": omni,
                    "META-INF/com/android/build/gradle/aar-metadata.properties":
                        f"minCompileSdk=37\nminCompileMinorSdk={minor}\n".encode()})
    if omit is not None:
        del entries[omit]
    archive_file(path, entries)
    lock["aar"] = {"bytes": path.stat().st_size, "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}
    return lock


def badging(path, abi="arm64-v8a", build_type="debug", package=None):
    package = package or "dev.narrafork.connector" + (".debug" if build_type == "debug" else "")
    path.write_text(f"package: name='{package}' versionCode='5' versionName='0.2.0'\n"
                    "sdkVersion:'26'\ntargetSdkVersion:'36'\n"
                    "application-label:'NarraFork Connector'\n"
                    f"native-code: '{abi}'\n", encoding="utf-8")


class EmbeddedAuditTests(unittest.TestCase):
    def test_engine_metadata_uses_actual_minor_sdk_key_and_license(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "engine.aar"
            lock = fake_aar(path)
            self.assertEqual(audit.verify_engine(path, lock)["engineAarSha256"], lock["aar"]["sha256"])

    def test_changed_hash_is_rejected_even_at_same_size(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "engine.aar"
            lock = fake_aar(path)
            content = bytearray(path.read_bytes())
            content[35] ^= 1
            path.write_bytes(content)
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                audit.verify_engine(path, lock)

    def test_missing_engine_library_is_rejected_with_valid_container_hash(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "engine.aar"
            lock = fake_aar(path, omit="jni/arm64-v8a/libxul.so")
            with self.assertRaisesRegex(ValueError, "inventory differs"):
                audit.verify_engine(path, lock)

    def test_higher_minor_sdk_cannot_be_silently_accepted(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "engine.aar"
            lock = fake_aar(path, minor=3)
            with self.assertRaisesRegex(ValueError, "minor compile SDK"):
                audit.verify_engine(path, lock)

    def test_missing_engine_license_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "engine.aar"
            lock = fake_aar(path, license_present=False)
            with self.assertRaises(KeyError):
                audit.verify_engine(path, lock)

    def test_each_native_architecture_accepts_correct_16k_headers(self):
        for abi in LOCK["abis"]:
            with self.subTest(abi=abi):
                loads = audit.elf_loads(elf_header(abi), LOCK["abis"][abi], "core.so")
                audit.check_page_alignment(loads, 16384, "core.so")

    def test_wrong_abi_and_truncated_headers_are_rejected(self):
        with self.assertRaisesRegex(ValueError, "Wrong native ABI"):
            audit.elf_loads(elf_header(), LOCK["abis"]["x86_64"], "libxul.so")
        with self.assertRaisesRegex(ValueError, "program table"):
            audit.elf_loads(elf_header()[:65], LOCK["abis"]["arm64-v8a"], "libxul.so")

    def test_arm32_4k_engine_is_truthful_but_not_a_16k_core(self):
        loads = audit.elf_loads(elf_header("armeabi-v7a", 4096), LOCK["abis"]["armeabi-v7a"], "libxul.so")
        audit.check_page_alignment(loads, 4096, "libxul.so")
        with self.assertRaisesRegex(ValueError, "16384-byte"):
            audit.check_page_alignment(loads, 16384, "libconnector_app.so")

    def test_64bit_4k_library_and_misaligned_virtual_address_are_rejected(self):
        for data in (elf_header(alignment=4096), elf_header(address=4096)):
            with self.subTest(header=data):
                loads = audit.elf_loads(data, LOCK["abis"]["arm64-v8a"], "libxul.so")
                with self.assertRaisesRegex(ValueError, "16384-byte"):
                    audit.check_page_alignment(loads, 16384, "libxul.so")

    def test_editions_use_one_launcher_name_and_icon(self):
        android = "{http://schemas.android.com/apk/res/android}"
        declarations = []
        for module in ("app", "embedded"):
            source = ROOT / "apps/android" / module / "src"
            app = ElementTree.parse(source / "main/AndroidManifest.xml").find("application")
            self.assertEqual(app.get(android + "label"), "@string/app_name")
            self.assertEqual(app.get(android + "icon"), "@drawable/connector_mark")
            for path in source.glob("*/res/values*/*.xml"):
                for name in ElementTree.parse(path).findall("string[@name='app_name']"):
                    declarations.append((module, name.text))
        self.assertEqual(declarations, [("app", "NarraFork Connector")])

    def test_embedded_engine_has_two_non_exported_profile_slots(self):
        android = "{http://schemas.android.com/apk/res/android}"
        app = ElementTree.parse(MODULE / "src/main/AndroidManifest.xml").find("application")
        declarations = {node.get(android + "name"): node for node in app if node.tag in {"activity", "service", "receiver"}}
        expected = {
            "activity": (".EmbeddedBrowserActivity", ".EmbeddedBrowserActivity1"),
            "service": (".EmbeddedPageBindingService", ".EmbeddedPageBindingService1"),
            "receiver": (".EmbeddedBrowserControlReceiver", ".EmbeddedBrowserControlReceiver1"),
        }
        for kind, names in expected.items():
            for slot, name in enumerate(names):
                node = declarations[name]
                self.assertEqual(node.tag, kind)
                self.assertEqual(node.get(android + "exported"), "false")
                self.assertEqual(node.get(android + "process"), f":embeddedbrowser{slot}")
                self.assertEqual(node.get(android + "permission"), "${applicationId}.permission.ENGINE_CONTROL")
        edition = (MODULE / "src/main/java/dev/narrafork/connector/BundledBrowserEdition.kt").read_text(encoding="utf-8")
        self.assertIn("const val MAX_SERVERS = EmbeddedBrowserSlots.COUNT", edition)

    def test_baseline_reuses_the_ordinary_application_identity(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "package.txt"
            for kind, package in (("debug", "dev.narrafork.connector.debug"),
                                  ("release", "dev.narrafork.connector")):
                badging(path, build_type=kind)
                self.assertEqual(audit.verify_badging(path, "arm64-v8a", kind), (package, "0.2.0", 5))
                original = path.read_text(encoding="utf-8")
                for invalid in (original.replace("NarraFork Connector", "NarraFork 兼容版"),
                                original.replace("application-label:'NarraFork Connector'", ""),
                                original + "application-label-zh-CN:'NarraFork'\n",
                                original + "launchable-activity: name='.MainActivity' label='NarraFork'\n"):
                    path.write_text(invalid, encoding="utf-8")
                    with self.assertRaisesRegex(ValueError, "launcher name"):
                        audit.verify_badging(path, "arm64-v8a", kind)
                for invalid in (original.replace("0.2.0", "0.3.0"), original.replace("versionCode='5'", "versionCode='4'")):
                    path.write_text(invalid, encoding="utf-8")
                    with self.assertRaisesRegex(ValueError, "app version"):
                        audit.verify_badging(path, "arm64-v8a", kind)
            badging(path, package="dev.narrafork.connector.embedded.debug")
            with self.assertRaisesRegex(ValueError, "application ID"):
                audit.verify_badging(path, "arm64-v8a", "debug")

    def test_runner_in_main_dex_is_rejected_before_native_processing(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            aar, apk, metadata = root / "engine.aar", root / "app.apk", root / "package.txt"
            lock = fake_aar(aar)
            badging(metadata)
            entries = {f"lib/arm64-v8a/{name}": b"placeholder" for name in set(lock["nativeLibraries"]) | audit.CORE_LIBRARIES}
            entries.update({"AndroidManifest.xml": b"manifest", "classes.dex": b"dex\n038\0EmbeddedSmokeInstrumentation"})
            archive_file(apk, entries)
            with self.assertRaisesRegex(ValueError, "Test runner/dependency leaked"):
                audit.verify_apk(apk, aar, "arm64-v8a", "debug", metadata, lock)

    def test_missing_native_core_and_foreign_abi_are_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            aar, apk, metadata = root / "engine.aar", root / "app.apk", root / "package.txt"
            lock = fake_aar(aar)
            badging(metadata)
            archive_file(apk, {"AndroidManifest.xml": b"manifest", "classes.dex": b"dex\n038\0", "lib/x86_64/libxul.so": b"foreign"})
            with self.assertRaisesRegex(ValueError, "Incomplete/foreign native payload"):
                audit.verify_apk(apk, aar, "arm64-v8a", "debug", metadata, lock)

    def test_zip_alignment_is_checked_in_the_real_local_header(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "app.apk"
            archive_file(path, {"lib/arm64-v8a/libxul.so": b"native"})
            with zipfile.ZipFile(path) as archive:
                with self.assertRaisesRegex(ValueError, "ZIP entry lacks"):
                    audit.check_zip_alignment(path, archive.infolist()[0], 16384)

    def test_jni_requires_defined_entry_points_and_real_core_dependency(self):
        audit.check_core(elf_symbol_fixture(audit.JNI_EXPORTS), "libnf_connector_jni.so")
        with self.assertRaisesRegex(ValueError, "does not link"):
            audit.check_core(elf_symbol_fixture(audit.JNI_EXPORTS, dependency="libfake.so"), "libnf_connector_jni.so")
        with self.assertRaisesRegex(ValueError, "Missing JNI"):
            audit.check_core(elf_symbol_fixture(audit.JNI_EXPORTS, undefined=True), "libnf_connector_jni.so")

    def test_tiny_stub_with_all_exports_still_fails_core_size_gate(self):
        with self.assertRaisesRegex(ValueError, "test stub"):
            audit.check_core(elf_symbol_fixture(audit.CORE_EXPORTS), "libconnector_app.so")

    def test_native_stub_has_no_valid_dynamic_function_table(self):
        with self.assertRaisesRegex(ValueError, "section table"):
            audit.check_core(elf_header(), "libconnector_app.so")


if __name__ == "__main__":
    unittest.main()
