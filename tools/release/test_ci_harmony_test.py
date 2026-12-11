"""SDK-free fixtures only: no real HAP, provisioning profile, key or device is produced."""
from contextlib import redirect_stderr, redirect_stdout
import base64
import copy
import hashlib
import io
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import ci_harmony_test as policy


def configuration():
    env = {"GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": "workflow_dispatch",
           "NF_DEFAULT_BRANCH": "master", "GITHUB_REF": "refs/heads/master",
           "GITHUB_REF_PROTECTED": "true", "NF_REPOSITORY_PRIVATE": "true",
           "NF_HARMONY_TEST_ENABLED": "true", "GITHUB_SHA": "a" * 40, "GITHUB_RUN_NUMBER": "7",
           "NF_HARMONY_TEST_SDK_HOME": r"C:\licensed sdk", "NF_HARMONY_TEST_INPUT_ROOT": r"C:\approved inputs",
           "NF_HARMONY_TEST_TOOLSET_VERSION": "26.0.0.865"}
    env.update({name: "b" * 64 for name in policy.HASH_SETTINGS})
    env.update({f"NF_HARMONY_TEST_{kind}_PRESENT": "true" for kind in policy.SECRET_KINDS})
    return env


class PreflightTests(unittest.TestCase):
    def test_unconfigured_preflight_has_no_artifact_or_success_claim(self):
        result = policy.preflight({})
        self.assertEqual(result["state"], "not-configured")
        self.assertFalse(result["canAttemptBuild"])
        for name in ("sdkVerified", "hapProduced", "deviceTested"):
            self.assertFalse(result[name])
        with tempfile.TemporaryDirectory() as temporary, patch.dict(os.environ, {}, clear=True), \
                patch.object(policy, "ROOT", Path(temporary)), redirect_stdout(io.StringIO()) as shown:
            self.assertEqual(policy.main(["preflight"]), 0)
            self.assertEqual(policy.main(["preflight", "--request-build"]), 2)
            self.assertEqual(list(Path(temporary).iterdir()), [])
            self.assertNotIn("signatureVerified", shown.getvalue())

    def test_configuration_is_not_sdk_validation_and_requires_explicit_build(self):
        env = configuration()
        result = policy.preflight(env)
        self.assertEqual(result["state"], "configuration-present")
        self.assertFalse(result["canAttemptBuild"])
        self.assertFalse(result["sdkVerified"])
        self.assertTrue(policy.preflight(env, True)["canAttemptBuild"])

    def test_all_trust_material_and_hash_gates_are_required(self):
        changes = {"GITHUB_ACTIONS": "false", "GITHUB_EVENT_NAME": "pull_request",
                   "GITHUB_REF": "refs/heads/other", "NF_DEFAULT_BRANCH": "",
                   "GITHUB_REF_PROTECTED": "false", "NF_REPOSITORY_PRIVATE": "false",
                   "NF_HARMONY_TEST_ENABLED": "false", "NF_HARMONY_TEST_SDK_HOME": "relative",
                   "NF_HARMONY_TEST_INPUT_ROOT": "C:\\input\nprivate", "NF_HARMONY_TEST_TOOLSET_VERSION": "7.0.0.865",
                   "NF_HARMONY_TEST_BUNDLE_NAME": "org.narrafork.connector"}
        changes.update({name: "not-a-sha" for name in policy.HASH_SETTINGS})
        changes.update({f"NF_HARMONY_TEST_{kind}_PRESENT": "false" for kind in policy.SECRET_KINDS})
        for name, value in changes.items():
            with self.subTest(name=name):
                env = configuration()
                env[name] = value
                result = policy.preflight(env, True)
                self.assertTrue(result["missing"])
                self.assertFalse(result["canAttemptBuild"])

    def test_unsigned_preparation_does_not_require_signing_material(self):
        env = configuration()
        for kind in policy.SECRET_KINDS:
            env.pop(f"NF_HARMONY_TEST_{kind}_PRESENT")
        env.pop("NF_HARMONY_TEST_PROFILE_SHA256")
        env.pop("NF_HARMONY_TEST_CERT_SHA256")
        self.assertTrue(policy.preflight(env, True)["missing"])
        self.assertEqual(policy.preflight(env, signing_required=False)["missing"], [])
        env["NF_REPOSITORY_PRIVATE"] = "false"
        self.assertTrue(policy.preflight(env, signing_required=False)["missing"])

    def test_report_does_not_read_or_echo_credentials_or_private_paths(self):
        env = configuration()
        env["NF_HARMONY_TEST_SDK_HOME"] = r"C:\PRIVATE-PATH-SECRET"
        env["NF_HARMONY_TEST_KEYSTORE_B64"] = "PRIVATE-KEY-CONTENT"
        env["NF_HARMONY_TEST_KEYSTORE_PASSWORD"] = "PRIVATE-PASSWORD"
        with redirect_stdout(io.StringIO()) as shown:
            policy.report_preflight(policy.preflight(env), env)
        for secret in ("PRIVATE-PATH-SECRET", "PRIVATE-KEY-CONTENT", "PRIVATE-PASSWORD"):
            self.assertNotIn(secret, shown.getvalue())

    def test_github_files_are_existing_owned_runner_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            output, summary = root / "output", root / "summary"
            output.touch()
            summary.touch()
            env = dict(configuration(), RUNNER_TEMP=str(root), GITHUB_OUTPUT=str(output), GITHUB_STEP_SUMMARY=str(summary))
            result = policy.preflight(env)
            with redirect_stdout(io.StringIO()):
                policy.report_preflight(result, env, True, True)
            self.assertIn("can_attempt_build=false", output.read_text())
            self.assertIn("HAP produced: **false**", summary.read_text())
            with self.assertRaises(policy.PolicyError):
                policy.github_file(dict(env, RUNNER_TEMP=str(root / "other")), "GITHUB_OUTPUT")
            with self.assertRaises(policy.PolicyError):
                policy.github_file(dict(env, GITHUB_ACTIONS="false"), "GITHUB_OUTPUT")
            link = root / "link"
            try:
                link.symlink_to(output)
            except OSError:
                return
            with self.assertRaises(policy.PolicyError):
                policy.github_file(dict(env, GITHUB_OUTPUT=str(link)), "GITHUB_OUTPUT")


class ProfilePolicyTests(unittest.TestCase):
    def setUp(self):
        # These bytes are not an X509 certificate: this intentionally tests policy, not SDK crypto.
        self.der = b"\x30synthetic-policy-only-certificate"
        self.cert = hashlib.sha256(self.der).hexdigest()
        self.profile_pin = "b" * 64
        self.metadata = {"profileSha256": self.profile_pin,
                         "certificate": {"sha256": self.cert, "notBefore": 0, "notAfter": 200,
                                         "algorithm": "1.2.840.10045.2.1"},
                         "profile": {"type": "debug", "validity": {"not-before": 0, "not-after": 200},
                                     "bundle-info": {"bundle-name": policy.TEST_BUNDLE,
                                                     "development-certificate": base64.b64encode(self.der).decode()},
                                     "debug-info": {"device-id-type": "udid", "device-ids": ["A" * 64, "B" * 64]}}}

    def check(self, data=None):
        return policy.validate_profile_metadata(data or self.metadata, self.profile_pin, self.cert, 100)

    def test_policy_result_never_claims_crypto_or_device_success(self):
        result = self.check()
        self.assertTrue(result["policyOnly"])
        self.assertTrue(result["sdkVerificationRequired"])
        self.assertFalse(result["deviceTested"])
        self.assertEqual(result["registeredDeviceCount"], 2)
        text = json.dumps(result)
        for private in ("A" * 64, "B" * 64, base64.b64encode(self.der).decode()):
            self.assertNotIn(private, text)
        self.assertNotIn("signatureVerified", result)
        forged = dict(self.metadata, sdkSignatureVerified=True, deviceTested=True)
        self.assertTrue(self.check(forged)["sdkVerificationRequired"])
        self.assertFalse(self.check(forged)["deviceTested"])

    def test_pem_and_base64_certificates_use_the_same_leaf_fingerprint(self):
        data = copy.deepcopy(self.metadata)
        data["profile"]["bundle-info"]["development-certificate"] = (
            "-----BEGIN CERTIFICATE-----\n" + base64.b64encode(self.der).decode() + "\n-----END CERTIFICATE-----\n")
        self.assertEqual(self.check(data), self.check())
        for value in ("not-a-certificate", "-----BEGIN CERTIFICATE-----\ninvalid!\n-----END CERTIFICATE-----", ""):
            with self.subTest(value=value), self.assertRaises(policy.PolicyError):
                policy.certificate_der(value)

    def test_release_wrong_bundle_and_wrong_fingerprints_are_rejected(self):
        mutations = (("profile", "type", "release"), ("profile", "type", "enterprise"),
                     ("certificate", "sha256", "c" * 64), ("certificate", "algorithm", "RSA"))
        for section, name, value in mutations:
            with self.subTest(section=section, name=name):
                data = copy.deepcopy(self.metadata)
                data[section][name] = value
                with self.assertRaises(policy.PolicyError):
                    self.check(data)
        for name, value in (("bundle-name", "org.narrafork.connector"),
                            ("development-certificate", base64.b64encode(b"another fixture").decode())):
            data = copy.deepcopy(self.metadata)
            data["profile"]["bundle-info"][name] = value
            with self.assertRaises(policy.PolicyError):
                self.check(data)
        with self.assertRaises(policy.PolicyError):
            policy.validate_profile_metadata(self.metadata, "c" * 64, self.cert, 100)

    def test_profile_and_certificate_must_both_be_current(self):
        for section, name in (("certificate", "notBefore"), ("certificate", "notAfter"),
                              ("validity", "not-before"), ("validity", "not-after")):
            for value in (True, -1, "100", 201 if "Before" in name or name == "not-before" else 99):
                with self.subTest(section=section, name=name, value=value):
                    data = copy.deepcopy(self.metadata)
                    target = data["certificate"] if section == "certificate" else data["profile"]["validity"]
                    target[name] = value
                    with self.assertRaises(policy.PolicyError):
                        self.check(data)

    def test_device_roster_is_registered_nonempty_bounded_and_unique(self):
        for devices in ([], None, ["invalid"], [True], ["A" * 64, "a" * 64], ["A" * 64] * 101):
            with self.subTest(devices=devices):
                data = copy.deepcopy(self.metadata)
                data["profile"]["debug-info"]["device-ids"] = devices
                with self.assertRaises(policy.PolicyError):
                    self.check(data)
        data = copy.deepcopy(self.metadata)
        data["profile"]["debug-info"]["device-id-type"] = "serial"
        with self.assertRaises(policy.PolicyError):
            self.check(data)
        data = copy.deepcopy(self.metadata)
        data["profile"]["debug-info"]["device-ids"] = ["b" * 64, "a" * 64]
        self.assertEqual(self.check(data)["registeredDeviceSetSha256"], self.check()["registeredDeviceSetSha256"])


class InputAndPayloadTests(unittest.TestCase):
    def fixture(self, root, changes=None, extra=()):
        # A ZIP policy fixture, never a real or published .hap.
        path, notice = root / "fixture.zip", root / "notice.txt"
        notice.write_bytes(b"synthetic reviewed notices")
        header = bytearray(64)
        header[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<HH", header, 16, 3, 183)
        module = {"app": {"bundleName": policy.TEST_BUNDLE, "versionName": "0.1.0-test", "versionCode": 1},
                  "module": {"name": "entry", "type": "entry"}}
        if changes:
            changes(module, header)
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr("module.json", json.dumps(module))
            archive.writestr("libs/arm64-v8a/libnf_host.so", header)
            archive.writestr("resources/rawfile/THIRD-PARTY-NOTICES.txt", notice.read_bytes())
            for name, value in extra:
                archive.writestr(name, value)
        return path, notice

    def test_payload_is_structure_only_not_installation_or_crypto(self):
        with tempfile.TemporaryDirectory() as temporary:
            path, notice = self.fixture(Path(temporary))
            result = policy.audit_payload(path, notice)
            self.assertTrue(result["policyOnly"])
            self.assertEqual(result["sha256"], hashlib.sha256(path.read_bytes()).hexdigest())
            self.assertNotIn("sdkSignatureVerified", result)
            self.assertNotIn("installable", result)

    def test_wrong_app_module_elf_and_version_are_rejected(self):
        mutations = [lambda m, h: m["app"].update(bundleName="org.narrafork.connector"),
                     lambda m, h: m["module"].update(type="feature"),
                     lambda m, h: m["app"].update(versionCode=True),
                     lambda m, h: m["app"].update(versionName="../version"),
                     lambda m, h: m["module"].update(debug="true"),
                     lambda m, h: struct.pack_into("<H", h, 18, 62)]
        for mutate in mutations:
            with self.subTest(mutate=mutate), tempfile.TemporaryDirectory() as temporary:
                path, notice = self.fixture(Path(temporary), mutate)
                with self.assertRaises(policy.PolicyError):
                    policy.audit_payload(path, notice)

    def test_ambiguous_private_probe_and_other_abi_entries_are_rejected(self):
        for name in ("../escape", "C:/absolute", "resources\\escape", "MODULE.JSON", "libs/x86_64/other.so",
                     "private.p12", "certificate.pem", "profile.p7b", "assets/m0probe/page.html"):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as temporary:
                path, notice = self.fixture(Path(temporary), extra=((name, b"fixture"),))
                with self.assertRaises(policy.PolicyError):
                    policy.audit_payload(path, notice)
        with tempfile.TemporaryDirectory() as temporary:
            path, notice = self.fixture(Path(temporary))
            notice.write_bytes(b"changed input")
            with self.assertRaises(policy.PolicyError):
                policy.audit_payload(path, notice)

    def test_symlink_and_expansion_bounds_are_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            link = zipfile.ZipInfo("assets/link")
            link.create_system = 3
            link.external_attr = 0o120777 << 16
            path, notice = self.fixture(root, extra=((link, b"destination"),))
            with self.assertRaises(policy.PolicyError):
                policy.audit_payload(path, notice)
        with tempfile.TemporaryDirectory() as temporary:
            path, notice = self.fixture(Path(temporary))
            with patch.object(policy, "MAX_HAP", 16), self.assertRaises(policy.PolicyError):
                policy.audit_payload(path, notice)

    def test_sdk_identity_and_toolset_are_separate_reviewed_fields(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            notice = root / "THIRD-PARTY-NOTICES.txt"
            notice.write_bytes(b"reviewed input fixture")
            data = {"schemaVersion": 1, "sourceCommit": "a" * 40,
                    "sdk": {"version": "7.0.0.123-fixture", "apiVersion": 26, "runtimeOS": "HarmonyOS",
                            "releaseType": "Release", "toolsetVersion": "26.0.0.865", "signToolSha256": "d" * 64},
                    "notices": {"file": notice.name, "sha256": policy.file_digest(notice)}}
            path = root / "harmony-test.json"
            path.write_text(json.dumps(data))
            result = policy.validate_inventory(path, policy.file_digest(path), "a" * 40, "26.0.0.865", "d" * 64)
            self.assertEqual(result["sdkVersion"], "7.0.0.123-fixture")
            self.assertEqual(result["hvigorVersion"], "6.26.9")
            for section, name, value in (("sdk", "runtimeOS", "OpenHarmony"), ("sdk", "apiVersion", True),
                                         ("sdk", "toolsetVersion", "7.0.0.123-fixture"),
                                         ("sdk", "signToolSha256", "e" * 64), ("notices", "file", "../notice.txt")):
                changed = copy.deepcopy(data)
                changed[section][name] = value
                path.write_text(json.dumps(changed))
                with self.subTest(name=name), self.assertRaises(policy.PolicyError):
                    policy.validate_inventory(path, policy.file_digest(path), "a" * 40, "26.0.0.865", "d" * 64)
            path.write_text(json.dumps(data))
            with self.assertRaises(policy.PolicyError):
                policy.validate_inventory(path, "f" * 64, "a" * 40, "26.0.0.865", "d" * 64)
            with self.assertRaises(policy.PolicyError):
                policy.validate_inventory(path, policy.file_digest(path), "b" * 40, "26.0.0.865", "d" * 64)

    def test_duplicate_json_and_sensitive_error_values_are_not_exposed(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "metadata.json"
            path.write_text('{"private":"SENSITIVE-VALUE","private":2}')
            with self.assertRaises(policy.PolicyError):
                policy.read_json(path)
            with redirect_stderr(io.StringIO()) as shown:
                result = policy.main(["profile", "--metadata", str(path), "--profile-pin", "b" * 64, "--cert-pin", "a" * 64])
            self.assertEqual(result, 1)
            self.assertNotIn("SENSITIVE-VALUE", shown.getvalue())
            self.assertNotIn(str(path), shown.getvalue())


class InputSecurityAndHelpTests(unittest.TestCase):
    def test_json_digest_binds_the_same_bounded_bytes_that_are_parsed(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "input.json"
            path.write_bytes(b'{"sdk":"fixture"}')
            data, digest = policy.read_json(path, with_digest=True)
            self.assertEqual(data, {"sdk": "fixture"})
            self.assertEqual(digest, hashlib.sha256(path.read_bytes()).hexdigest())
            with patch.object(policy, "MAX_JSON", 4), self.assertRaises(policy.PolicyError):
                policy.read_json(path)
            link = path.parent / "link.json"
            try:
                link.symlink_to(path)
            except OSError:
                return
            with self.assertRaises(policy.PolicyError):
                policy.read_json(link)

    def test_help_explains_materials_and_does_not_generate_them(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(policy, "ROOT", Path(temporary)), \
                redirect_stdout(io.StringIO()) as shown, self.assertRaises(SystemExit) as exit:
            policy.main(["--help"])
        self.assertEqual(exit.exception.code, 0)
        text = shown.getvalue()
        for required in (policy.TEST_BUNDLE, "NF_HARMONY_TEST_INPUT_ROOT", "NF_HARMONY_TEST_PROFILE_B64",
                         "NF_HARMONY_TEST_ENABLED", "SDK", "UDID", "harmony-test.json", "DevEco/hdc"):
            self.assertIn(required, text)
        self.assertIn("不会生成HAP", text)
        self.assertIn("不自动接受SDK许可", text)


class CheckoutAndWorkflowTests(unittest.TestCase):
    def test_prepare_changes_only_clean_owned_ci_identity_not_signing_config(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            app = root / "apps/harmony/AppScope/app.json5"
            app.parent.mkdir(parents=True)
            app.write_text(json.dumps({"app": {"bundleName": "org.narrafork.connector", "versionName": "0.1.0", "versionCode": 1}}))
            for folder in ("base", "en"):
                path = root / f"apps/harmony/AppScope/resources/{folder}/element/string.json"
                path.parent.mkdir(parents=True)
                path.write_text(json.dumps({"string": [{"name": "app_name", "value": "source label"}]}))
            env = dict(configuration(), GITHUB_WORKSPACE=str(root))
            for kind in policy.SECRET_KINDS:
                env.pop(f"NF_HARMONY_TEST_{kind}_PRESENT")
            env.pop("NF_HARMONY_TEST_PROFILE_SHA256")
            env.pop("NF_HARMONY_TEST_CERT_SHA256")
            outputs = [subprocess.CompletedProcess([], 0, "", ""), subprocess.CompletedProcess([], 0, "a" * 40, "")]
            with patch.object(policy, "ROOT", root), patch.object(policy.subprocess, "run", side_effect=outputs):
                result = policy.prepare_test_identity(env)
            self.assertEqual(result["bundleName"], policy.TEST_BUNDLE)
            self.assertEqual(result["versionCode"], 7)
            self.assertEqual(json.loads(app.read_text())["app"]["versionName"], "0.1.0-test")
            self.assertFalse((root / "apps/harmony/.sign").exists())
            before = app.read_bytes()
            with patch.object(policy, "ROOT", root), patch.object(policy.subprocess, "run", return_value=
                    subprocess.CompletedProcess([], 0, " M apps/harmony/AppScope/app.json5", "")), self.assertRaises(policy.PolicyError):
                policy.prepare_test_identity(env)
            self.assertEqual(app.read_bytes(), before)

    def test_local_or_public_prepare_never_modifies_the_repository(self):
        for env in ({}, dict(configuration(), NF_REPOSITORY_PRIVATE="false")):
            with self.subTest(env=env), patch.object(policy.subprocess, "run") as run, self.assertRaises(policy.PolicyError):
                policy.prepare_test_identity(env)
            run.assert_not_called()

    def test_sdk_bridge_requires_real_crypto_private_inputs_and_preserves_outputs(self):
        text = (policy.ROOT / "apps/harmony/scripts/build-test-hap.ps1").read_text()
        self.assertIn("$script:DistDir = Join-Path $Repo 'dist-harmony-test'", text)
        self.assertIn("$script:BuildSuccess = $true", text)
        self.assertIn("$Mode -eq 'BuildUnsigned' -and -not $script:BuildSuccess", text)
        self.assertIn("$metadataCandidates = @(", text)
        self.assertIn("$jarCandidates = @(", text)
        self.assertIn("sdkVersion -cne [string]$sdkData.version", text)
        for token in ("'sign-app'", "'verify-app'", "'-outCertChain'", "'verify-profile'", "$cms.CheckSignature($true)",
                      "Get-ByteSha256 $leaf.RawData", "$sha.ComputeHash($Bytes)", "psi.ArgumentList.Add",
                      "CopyToAsync([IO.Stream]::Null)", "'-profileSigned','1'", "'-signCode','1'"):
            self.assertIn(token, text)
        self.assertIn("policy.sdkVerificationRequired -ne $true", text)
        self.assertIn("policy.profileType -cne 'debug'", text)
        self.assertIn("Remove-PrivateTempDirectory", text)
        self.assertIn("Remove-Item -LiteralPath $script:PrivateTemp -Recurse -Force -ErrorAction Stop", text)
        self.assertNotIn("CryptographicOperations]::ZeroMemory", text)
        self.assertNotIn("Write-Error $_.Exception.Message", text)
        self.assertNotIn("'generate-keypair'", text)
        self.assertNotIn("'sign-profile'", text)
        self.assertIn("deviceTested=$false", text)
        self.assertIn("Assert-OutsideCheckout $unsignedPath", text)
        self.assertIn("Assert-OutsideCheckout $intermediatePath", text)
        release = (policy.ROOT / "apps/harmony/scripts/build-hap-verify.ps1").read_text()
        self.assertIn("$p.type -cne 'release'", release)
        self.assertIn("$m.app.debug -eq $true", release)

    def test_workflow_is_manual_default_disabled_private_and_raw(self):
        text = (policy.ROOT / ".github/workflows/harmony-test.yml").read_text()
        self.assertIn("workflow_dispatch:", text)
        self.assertIn("default: false", text)
        self.assertNotIn("pull_request:", text)
        self.assertNotIn("  push:", text)
        build, sign = text.split("  unsigned:\n", 1)[1].split("  signed:\n", 1)
        for section in (build, sign):
            for guard in ("github.event.repository.private", "github.ref_protected", "github.event.repository.default_branch",
                          "can_attempt_build == 'true'", "needs.checks.result == 'success'"):
                self.assertIn(guard, section)
            self.assertNotIn("nf-isolated-build", section)
            self.assertEqual(section.count("archive: false"), 2)
            self.assertEqual(section.count("overwrite: true"), 2)
            self.assertEqual(section.count("retention-days: 1"), 2)
            self.assertNotIn("continue-on-error", section)
        self.assertIn("runs-on: [self-hosted, Windows, nf-harmony7-test-build]", build)
        self.assertIn("runs-on: [self-hosted, Windows, nf-harmony7-test-sign]", sign)
        self.assertNotIn("secrets.", build)
        self.assertIn("needs.unsigned.result == 'success'", sign)
        self.assertEqual(sign.count("actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333"), 2)
        self.assertEqual(sign.count("skip-decompress: true"), 2)
        self.assertEqual(sign.count("digest-mismatch: error"), 2)
        self.assertIn("$file.IsReadOnly = $true", sign)
        self.assertIn("-UnsignedHap", sign)
        self.assertIn("-IntermediateManifest", sign)
        self.assertIn("$env:RUNNER_TEMP", sign)


if __name__ == "__main__":
    unittest.main()
