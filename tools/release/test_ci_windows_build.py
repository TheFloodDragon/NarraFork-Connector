"""Exercise the Windows CI gates without a Cargo build or an Authenticode key."""
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import ci_windows_build as ci
from test_package_audit import NOTICE, nsis, pe


class WindowsCIBuildTests(unittest.TestCase):
    target = "windows-arm64"

    def setUp(self):
        self.temp = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.repo = self.temp / "checkout"
        self.shell = self.repo / "apps/windows/shell"
        self.shell.mkdir(parents=True)
        self.inputs = self.shell / "release-inputs"
        self.dist = self.repo / "dist"
        self.source = "a" * 40
        self.app_version = "1.2.3"
        self.runtime_version = "132.0.1234.56"
        self.product = "NarraFork Connector"
        self.arch, self.triple = ci.TARGETS[self.target]
        self.app = pe(self.arch, 7) + ci.APPLICATION_ID.encode()
        self.installer = nsis()
        self.git_head, self.git_status = self.source, ""
        self.pe_version = self.app_version
        self.extra_member = None
        self.packaged_payload = None
        self.variant = None
        self.write_json(self.shell / "tauri.conf.json", {
            "identifier": ci.APPLICATION_ID, "productName": self.product, "version": self.app_version,
            "bundle": {"active": True, "targets": ["nsis"], "windows": {
                "webviewInstallMode": {"type": "skip"}, "nsis": {
                    "installMode": "currentUser", "installerHooks": "installer/hooks.nsh"}}},
        })
        for variant in ci.STANDALONE_VARIANTS:
            self.write_json(self.shell / f"tauri.{variant}.conf.json", {
                "$schema": "https://schema.tauri.app/config/2", "identifier": ci.STANDALONE_ID,
                "productName": ci.STANDALONE_NAME, "mainBinaryName": ci.audit.STANDALONE_APP.removesuffix(".exe"),
                "bundle": {"windows": {"nsis": {"installerHooks": f"installer/{variant}.nsh"}}},
            })
        self.compiled_id = None
        self.compiled_name = None
        (self.shell / "Cargo.toml").write_text(f'[package]\nname = "connector-windows"\nversion = "{self.app_version}"\n')
        (self.repo / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.2.3"\n')
        approved = self.temp / "approved"
        self.root = approved / "windows"
        self.root.mkdir(parents=True)
        (self.root / "inventory.json").write_text("{}")
        self.runtime_name = f"MicrosoftEdgeWebView2RuntimeInstaller{self.arch.upper()}.exe"
        self.policy = {"schema": 1, "target": self.target, "version": self.app_version,
                       "inventory_sha256": ci.digest(self.root / "inventory.json")}
        for role, name, machine, marker in (("bootstrapper", ci.audit.BOOT, "x86", 3),
                                             ("loader", ci.audit.LOADER, self.arch, 4),
                                             ("runtime", self.runtime_name, "x86", 5)):
            binary = self.root / name
            binary.write_bytes(pe(machine, marker))
            self.policy[role] = {"file": name, "arch": "any" if role == "bootstrapper" else self.arch,
                                 "source_url": "https://go.microsoft.com/fwlink/?linkid=12345",
                                 "sha256": ci.digest(binary), "cert_sha256": "b" * 64}
        self.policy["runtime"]["version"] = self.runtime_version
        for tier, key in ci.COMPONENT_POLICIES.items():
            components = self.root / f"components-{tier}.json"
            self.write_json(components, {"schema_version": 1, "kind": f"{self.target}-{tier}", "members": {}})
            self.policy[key] = {"file": components.name, "sha256": ci.digest(components)}
        self.enterContext(patch.dict(os.environ, {
            "NF_RELEASE_INPUT_ROOT": str(approved), "NF_DEFAULT_BRANCH": "main", "GITHUB_ACTIONS": "true",
            "GITHUB_EVENT_NAME": "push", "GITHUB_REF_PROTECTED": "true", "GITHUB_REF_TYPE": "branch",
            "GITHUB_REF": "refs/heads/main", "GITHUB_SHA": self.source, "GITHUB_RUN_ID": "24",
            "GITHUB_RUN_ATTEMPT": "1", "GITHUB_WORKSPACE": str(self.repo), "RUNNER_OS": "Windows",
            "RUNNER_ARCH": self.arch.upper(), "RUNNER_ENVIRONMENT": "self-hosted", "TAURI_CONFIG": '{"version":"wrong"}',
            "TAURI_SIGNING_PRIVATE_KEY": "fixture-not-a-key",
        }))
        self.pin_policy()
        self.enterContext(patch.object(ci, "ROOT", self.repo))
        self.enterContext(patch.object(ci, "native_windows_machine", return_value=ci.audit.MACHINE[self.arch]))
        self.enterContext(patch.object(ci, "run", side_effect=self.run_fixture))
        self.enterContext(patch.object(ci, "external_tool", return_value=sys.executable))
        self.enterContext(patch.object(ci, "powershell", return_value="mock-powershell"))
        self.verify_microsoft = self.enterContext(patch.object(ci, "verify_microsoft"))
        self.enterContext(patch.object(ci.audit, "bounded_tool", side_effect=self.mock_7z))

    @staticmethod
    def write_json(path, obj):
        path.write_text(json.dumps(obj), encoding="utf-8")

    def pin_policy(self):
        file = self.root / f"{self.target}.json"
        self.write_json(file, self.policy)
        os.environ["NF_POLICY_SHA256"] = ci.digest(file)

    def run_fixture(self, *args, **kwargs):
        if args[:2] == ("git", "status"):
            return self.git_status
        if args[:2] == ("git", "rev-parse"):
            return self.git_head if args[2] == "HEAD" else str(self.repo)
        if args[:2] == ("rustc", "-vV"):
            return f"rustc 1.2.3 (fixture date)\nhost: {self.triple}"
        if args[:3] == ("cargo", "tauri", "--version"):
            return "tauri-cli 2.13.0"
        if args[0] == sys.executable and args[1] == "-B" and args[2].name == "inventory.py":
            self.assertEqual(args[args.index("--version") + 1], self.app_version)
            self.inventory_variant = args[args.index("--windows-variant") + 1]
            self.assertEqual("--features" in args, self.inventory_variant in ci.STANDALONE_VARIANTS)
            if "--features" in args:
                self.assertEqual(args[args.index("--features") + 1], "standalone")
            (args[args.index("--out") + 1] / ci.audit.NOTICE).write_bytes(NOTICE)
            return ""
        if args[:3] == ("cargo", "tauri", "build"):
            self.assertEqual(args[-2:], ("--", "--locked"))
            builder_env = kwargs["env"]
            self.assertNotIn("TAURI_CONFIG", builder_env)
            self.assertNotIn("TAURI_SIGNING_PRIVATE_KEY", builder_env)
            self.variant = "standard"
            if "--config" in args:
                overlay = args[args.index("--config") + 1]
                self.variant = "baseline" if overlay.name == "baseline.json" else overlay.name.removeprefix("tauri.").removesuffix(".conf.json")
                if self.variant == "baseline":
                    self.assertEqual(json.loads(overlay.read_text()), {
                        "bundle": {"windows": {"nsis": {"installerHooks": str(self.shell / "installer/baseline.nsh")}}}})
                else:
                    self.assertEqual(overlay, self.shell / f"tauri.{self.variant}.conf.json")
            standalone = self.variant in ci.STANDALONE_VARIANTS
            self.assertEqual("--features" in args, standalone)
            if standalone:
                self.assertEqual(args[args.index("--features") + 1], "standalone")
            identifier = self.compiled_id or (ci.STANDALONE_ID if standalone else ci.APPLICATION_ID)
            self.built_app = self.app.replace(ci.APPLICATION_ID.encode(), identifier.encode())
            self.app_name = ci.audit.STANDALONE_APP if standalone else ci.audit.APP
            self.payload_name = self.runtime_name if self.variant in ci.BASELINE_VARIANTS else ci.audit.BOOT
            self.assertEqual({x.name for x in self.inputs.iterdir()}, {self.payload_name, ci.audit.LOADER, ci.audit.NOTICE})
            release = Path(builder_env["CARGO_TARGET_DIR"]) / self.triple / "release"
            bundle = release / "bundle/nsis"
            bundle.mkdir(parents=True)
            (release / self.app_name).write_bytes(self.built_app)
            (bundle / "fixture-setup.exe").write_bytes(self.installer)
            return ""
        if args[0] == "mock-powershell":
            product = self.compiled_name or (ci.STANDALONE_NAME if self.variant in ci.STANDALONE_VARIANTS else self.product)
            return json.dumps({"name": product, "version": self.pe_version})
        raise AssertionError(f"unexpected external command: {args}")

    def mock_7z(self, args, work, limit, timeout=60, sink=None):
        payload = self.packaged_payload or (self.root / self.payload_name).read_bytes()
        members = {self.app_name: self.built_app, ci.audit.LOADER: (self.root / ci.audit.LOADER).read_bytes(),
                   "$PLUGINSDIR/" + self.payload_name: payload, ci.audit.NOTICE: NOTICE}
        if self.extra_member:
            members[self.extra_member] = b"unexpected payload"
        if args[1] == "l":
            return ("Type = Nsis\n----------\n" + "\n".join(
                f"Path = {name}\nSize = {len(data)}\n" for name, data in members.items())).encode()
        data = members[args[-1]]
        if sink:
            sink(data)
            return b""
        return data

    def test_all_installer_variants_publish_measured_application_identity(self):
        for variant, payload in (("standard", "bootstrapper"), ("baseline", "runtime"),
                                 ("standalone", "bootstrapper"), ("standalone-baseline", "runtime")):
            with self.subTest(variant=variant):
                output = self.repo / variant
                self.verify_microsoft.reset_mock()
                ci.build(variant, self.target, output)
                self.assertEqual(self.variant, variant)
                self.assertEqual(self.inventory_variant, variant)
                self.assertEqual(self.verify_microsoft.call_count, 3)
                name = ci.artifact_name(self.app_version, "windows", variant, self.arch, "installer", "unsigned")
                manifest_name = ci.artifact_manifest_name(self.app_version, "windows", variant, self.arch, "installer", "unsigned")
                manifest = json.loads((output / manifest_name).read_text())
                self.assertEqual({x.name for x in output.iterdir()}, {manifest_name, name})
                self.assertEqual(manifest["role"], "installer")
                self.assertEqual(manifest["flavour"], "unsigned")
                self.assertEqual(manifest["artifact"], name)
                self.assertEqual(manifest["architecture"], self.arch)
                standalone = variant in ci.STANDALONE_VARIANTS
                self.assertEqual(manifest["applicationId"], ci.STANDALONE_ID if standalone else ci.APPLICATION_ID)
                self.assertEqual(manifest["applicationName"], ci.STANDALONE_NAME if standalone else self.product)
                self.assertEqual(manifest["applicationExecutable"], ci.audit.STANDALONE_APP if standalone else ci.audit.APP)
                self.assertEqual(manifest["cargoFeatures"], ["standalone"] if standalone else [])
                self.assertEqual(manifest["signing"], "unsigned-ci")
                self.assertEqual(manifest["packageType"], "nsis-installer")
                self.assertEqual(manifest["acceptance"], "not-accepted")
                self.assertFalse(manifest["bundledServer"])
                self.assertEqual(manifest["version"], self.app_version)
                self.assertEqual(manifest["applicationSha256"], hashlib.sha256(self.built_app).hexdigest())
                self.assertEqual(manifest["sha256"], ci.digest(output / name))
                self.assertEqual(manifest["bytes"], len(self.installer))
                self.assertEqual(manifest["runtime"], self.runtime_version if payload == "runtime" else "WebView2 bootstrapper")
                self.assertEqual(set(manifest["approvedInputs"]), {payload, "loader"})
                self.assertFalse(self.inputs.exists())

    def test_standalone_installer_rejects_hosted_application_identity(self):
        for variant in ("standalone", "standalone-baseline"):
            for app_id, product, error in ((ci.APPLICATION_ID, ci.STANDALONE_NAME, "missing Tauri application ID"),
                                           (ci.STANDALONE_ID, self.product, "PE product identity")):
                with self.subTest(variant=variant, app_id=app_id, product=product):
                    self.compiled_id, self.compiled_name = app_id, product
                    with self.assertRaisesRegex(ValueError, error):
                        ci.build(variant, self.target, self.dist)
                    self.assertFalse(self.dist.exists())
                    self.assertFalse(self.inputs.exists())

    def test_hosted_shell_has_a_separate_name_and_no_packaging_inputs(self):
        release = self.shell / "target" / self.triple / "release"
        release.mkdir(parents=True)
        for variant, app_id, product, binary in (("standard", ci.APPLICATION_ID, self.product, ci.audit.APP),
                                                 ("standalone", ci.STANDALONE_ID, ci.STANDALONE_NAME, ci.audit.STANDALONE_APP)):
            with self.subTest(variant=variant), patch.object(ci.sys, "platform", "win32"), \
                    patch.dict(os.environ, {"RUNNER_ENVIRONMENT": "github-hosted"}):
                output = self.repo / variant
                self.compiled_name = product
                (release / ci.audit.APP).write_bytes(pe(self.arch, 7) + app_id.encode())
                ci.stage_shell(self.target, variant, output)
                name = ci.artifact_name(self.app_version, "windows", variant, self.arch, "shell", "unsigned")
                manifest_name = ci.artifact_manifest_name(self.app_version, "windows", variant, self.arch, "shell", "unsigned")
                record = json.loads((output / manifest_name).read_text())
                self.assertEqual({p.name for p in output.iterdir()}, {name, manifest_name})
                self.assertEqual(record["artifact"], name)
                self.assertEqual(record["role"], "shell")
                self.assertEqual(record["applicationId"], app_id)
                self.assertEqual(record["applicationExecutable"], binary)
                self.assertIs(record["installer"], False)
                self.assertEqual(record["sha256"], ci.digest(output / name))
                self.assertIn("Requires installed", record["runtime"])
        self.assertFalse(self.inputs.exists())
        self.verify_microsoft.assert_not_called()

    def test_shell_cannot_bypass_installer_admission_or_use_wrong_runner(self):
        for variant in ("baseline", "standalone-baseline"):
            with self.subTest(variant=variant), self.assertRaisesRegex(ValueError, "only standard"):
                ci.stage_shell(self.target, variant, self.dist)
        with patch.object(ci.sys, "platform", "win32"), self.assertRaisesRegex(ValueError, "hosted CI"):
            ci.stage_shell(self.target, "standard", self.dist)
        self.assertFalse(self.dist.exists())
        self.verify_microsoft.assert_not_called()

    def test_wrong_checkout_or_runner_blocks_before_inputs_are_used(self):
        wrong_arch = "X64" if self.arch == "arm64" else "ARM64"
        for key, value, message in (("RUNNER_ARCH", wrong_arch, "native self-hosted"),
                                    ("GITHUB_REF", "refs/heads/feature", "default-branch"),
                                    ("GITHUB_REF_PROTECTED", "false", "default-branch"),
                                    ("GITHUB_EVENT_NAME", "pull_request", "default-branch")):
            with self.subTest(key=key), patch.dict(os.environ, {key: value}), self.assertRaisesRegex(ValueError, message):
                ci.build("standard", self.target, self.dist)
        self.git_head = "c" * 40
        with self.assertRaisesRegex(ValueError, "HEAD differs"):
            ci.build("standard", self.target, self.dist)
        self.git_head, self.git_status = self.source, "?? leftover"
        with self.assertRaisesRegex(ValueError, "clean source"):
            ci.build("standard", self.target, self.dist)
        self.verify_microsoft.assert_not_called()
        self.assertFalse(self.dist.exists())

    def test_unapproved_microsoft_input_blocks_publication(self):
        self.policy["loader"]["source_url"] = "https://microsoft.com.example.org/loader"
        self.pin_policy()
        with self.assertRaisesRegex(ValueError, "official Microsoft origin"):
            ci.build("baseline", self.target, self.dist)
        self.assertFalse(self.dist.exists())
        self.assertFalse(self.inputs.exists())

    def test_unexpected_package_contents_or_signed_installer_are_not_published(self):
        self.extra_member = "$PLUGINSDIR/" + ci.audit.BOOT
        with self.assertRaisesRegex(ValueError, "unapproved NSIS component"):
            ci.build("baseline", self.target, self.dist)
        self.extra_member = None
        self.packaged_payload = pe("x86", 9)
        with self.assertRaisesRegex(ValueError, "differs from independent reference"):
            ci.build("baseline", self.target, self.dist)
        self.packaged_payload = None
        self.installer = nsis(cert=True)
        with self.assertRaisesRegex(ValueError, "Authenticode signature"):
            ci.build("baseline", self.target, self.dist)
        self.assertFalse(self.dist.exists())
        self.assertFalse(self.inputs.exists())

    def test_wrong_pe_version_and_preexisting_output_are_not_published(self):
        self.pe_version = self.runtime_version
        with self.assertRaisesRegex(ValueError, "PE product identity or version"):
            ci.build("baseline", self.target, self.dist)
        self.assertFalse(self.dist.exists())
        self.dist.mkdir()
        sentinel = self.dist / "previous.exe"
        sentinel.write_bytes(b"prior output")
        with self.assertRaisesRegex(ValueError, "refusing to replace"):
            ci.build("baseline", self.target, self.dist)
        self.assertEqual(sentinel.read_bytes(), b"prior output")

    def test_policy_digest_and_scope_checked_before_external_tools(self):
        with patch.dict(os.environ, {"NF_POLICY_SHA256": "0" * 64}):
            with self.assertRaisesRegex(ValueError, "release-policy digest mismatch"):
                ci.build("standard", self.target, self.dist)
        self.policy["version"] = self.runtime_version
        self.pin_policy()
        with self.assertRaisesRegex(ValueError, "policy scope mismatch"):
            ci.build("baseline", self.target, self.dist)
        self.verify_microsoft.assert_not_called()
        self.assertFalse(self.dist.exists())


class WindowsX64CIBuildTests(WindowsCIBuildTests):
    target = "windows-x64"
