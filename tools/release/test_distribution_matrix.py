import hashlib
import json
import os
import re
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import ci_android_build
import distribution_matrix as matrix
from release_policy import GateError


class DistributionMatrixTests(unittest.TestCase):
    def test_checked_in_matrix_covers_only_implemented_builds(self):
        data = matrix.validate_matrix()
        rows = {(row["platform"], row["variant"], row["arch"]) for row in data["ciMatrix"]}
        self.assertEqual(rows, matrix.EXPECTED_ROWS)
        self.assertEqual(data["variants"]["standalone"]["status"], "deferred")
        self.assertEqual(data["variants"]["standalone-baseline"]["status"], "deferred")
        self.assertEqual(data["variants"]["baseline"]["notApplicable"].keys(), {"harmony"})

    def test_duplicate_rows_and_unknown_variants_are_rejected(self):
        import json

        data = matrix.validate_matrix()
        data["ciMatrix"].append(dict(data["ciMatrix"][0]))
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "matrix.json"
            path.write_text(json.dumps(data), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "CI matrix"):
                matrix.validate_matrix(path)

        data = matrix.validate_matrix()
        data["variants"]["other"] = {"status": "available"}
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "matrix.json"
            path.write_text(json.dumps(data), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "four product variants"):
                matrix.validate_matrix(path)

    def test_workflow_summary_reports_gates_without_claiming_a_build_passed(self):
        data = matrix.validate_matrix()
        env = {"GITHUB_EVENT_NAME": "push", "GITHUB_REF_PROTECTED": "true", "GITHUB_REF": "refs/heads/main",
               "NF_DEFAULT_BRANCH": "main", "NF_HAS_INPUT_ROOT": "true", "NF_HAS_WINDOWS_X64": "true"}
        summary = matrix.workflow_summary(data, env)
        self.assertEqual(summary.count("| Scheduled |"), 8)
        self.assertIn("Not scheduled: isolated runner inputs not configured", summary)
        self.assertIn("standalone-baseline", summary)
        for change in ({"GITHUB_EVENT_NAME": "pull_request"}, {"GITHUB_REF_PROTECTED": "false"},
                       {"GITHUB_REF": "refs/tags/main"}, {"GITHUB_REF": "refs/heads/other"}):
            with self.subTest(change=change):
                summary = matrix.workflow_summary(data, {**env, **change})
                self.assertEqual(summary.count("| Scheduled |"), 6)
                self.assertEqual(summary.count("requires protected default-branch push"), 5)

    def test_row_selection_rejects_unsupported_variants(self):
        data = matrix.validate_matrix()
        self.assertEqual(matrix.build_row(data, "android-armv7", "baseline")["arch"], "armeabi-v7a")
        for target, variant in (("harmony-arm64", "baseline"), ("windows-x64", "standalone"),
                                ("android-x86_64", "standalone-baseline")):
            with self.subTest(target=target, variant=variant), self.assertRaisesRegex(ValueError, "no implemented build"):
                matrix.build_row(data, target, variant)


class ArtifactNamingTests(unittest.TestCase):
    def test_main_test_shell_and_installer_have_distinct_canonical_names(self):
        cases = [
            (("0.3.0", "android", "standard", "arm64", "app", "debug"),
             "NarraFork-Connector-0.3.0-android-standard-arm64-app-debug.apk"),
            (("0.3.0", "android", "standard", "arm64", "test", "debug"),
             "NarraFork-Connector-0.3.0-android-standard-arm64-test-debug.apk"),
            (("0.1.0", "windows", "standard", "x64", "shell", "unsigned"),
             "NarraFork-Connector-0.1.0-windows-standard-x64-shell-unsigned.exe"),
            (("0.1.0", "windows", "baseline", "x64", "installer", "unsigned"),
             "NarraFork-Connector-0.1.0-windows-baseline-x64-installer-unsigned.exe"),
        ]
        for identity, expected in cases:
            with self.subTest(identity=identity):
                self.assertEqual(matrix.artifact_name(*identity), expected)
                self.assertEqual(matrix.artifact_manifest_name(*identity),
                                 expected.rsplit(".", 1)[0] + "-build.json")

    def test_all_implemented_rows_and_roles_are_unique(self):
        data = matrix.validate_matrix()
        names = []
        for row in data["ciMatrix"]:
            platform = row["platform"]
            roles = ["app", "test"] if platform == "android" else ["app"] if platform == "harmony" else ["installer"]
            if platform == "windows" and row["variant"] == "standard":
                roles.append("shell")
            for role in roles:
                identity = (matrix.application_version(platform, data), platform, row["variant"],
                            row.get("artifactArch", row["arch"]), role,
                            "debug" if platform == "android" else "unsigned")
                names.extend([matrix.artifact_name(*identity), matrix.artifact_manifest_name(*identity)])
        self.assertEqual(len(names), len(set(names)))
        self.assertTrue(all(not name.endswith(".zip") for name in names))

    def test_invalid_versions_roles_and_unimplemented_variants_are_rejected(self):
        valid = ("0.3.0", "android", "standard", "arm64", "app", "debug")
        for index, value in [(0, "../0.3.0"), (0, "0.3.0\n"), (0, True), (0, "x" * 81),
                             (1, "unknown"), (2, "standalone"), (2, "standalone-baseline"),
                             (3, "arm64-v8a"), (4, "installer"), (5, "signed"), (4, [])]:
            identity = list(valid)
            identity[index] = value
            with self.subTest(identity=identity), self.assertRaises(ValueError):
                matrix.artifact_name(*identity)
        with self.assertRaises(ValueError):
            matrix.artifact_name("0.1.0", "windows", "baseline", "x64", "shell", "unsigned")
        with self.assertRaises(ValueError):
            matrix.artifact_name("0.1.0", "harmony", "baseline", "arm64", "app", "unsigned")

    def test_platform_versions_are_read_without_unifying_them(self):
        import json
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            windows = root / "apps/windows/shell/tauri.conf.json"
            harmony = root / "apps/harmony/AppScope/app.json5"
            windows.parent.mkdir(parents=True)
            harmony.parent.mkdir(parents=True)
            windows.write_text(json.dumps({"version": "1.2.3"}), encoding="utf-8")
            harmony.write_text(json.dumps({"app": {"versionName": "2.3.4"}}), encoding="utf-8")
            with patch.object(matrix, "ROOT", root):
                self.assertEqual(matrix.application_version("android", {"androidVersion": {"versionName": "3.4.5"}}), "3.4.5")
                self.assertEqual(matrix.application_version("windows"), "1.2.3")
                self.assertEqual(matrix.application_version("harmony"), "2.3.4")
        self.assertIn("1.2.3-beta.1+build.2", matrix.artifact_name(
            "1.2.3-beta.1+build.2", "android", "standard", "arm64", "app", "debug"))


class ArtifactInspectionTests(unittest.TestCase):
    def setUp(self):
        self.execution = patch.dict(os.environ, {"GITHUB_SHA": "a" * 40,
                                               "GITHUB_RUN_ID": "123", "GITHUB_RUN_ATTEMPT": "1"})
        self.execution.start()
        self.addCleanup(self.execution.stop)

    def staged(self, root, platform="android", role="app", companion=False):
        data = matrix.validate_matrix()
        arch = "x64" if platform == "windows" else "arm64"
        flavour = "debug" if platform == "android" else "unsigned"
        identity = (matrix.application_version(platform, data), platform, "standard", arch, role, flavour)
        name = matrix.artifact_name(*identity)
        payload = b"inert artifact inspection fixture"
        (root / name).write_bytes(payload)
        record = {"schemaVersion": 1, "sourceCommit": "a" * 40, "runId": "123", "runAttempt": "1",
                  "platform": platform, "variant": "standard", "architecture": arch,
                  "version": identity[0], "role": role, "flavour": flavour,
                  "applicationId": data["packageNames"][platform] + (".debug" if platform == "android" else ""),
                  "signing": "debug-development" if platform == "android" else "unsigned-ci",
                  "artifact": name, "bytes": len(payload), "sha256": hashlib.sha256(payload).hexdigest()}
        if companion:
            test = matrix.artifact_name(identity[0], platform, "standard", arch, "test", flavour)
            (root / test).write_bytes(b"inert test fixture")
            record.update(testArtifact=test, testArtifactBytes=18,
                          testArtifactSha256=hashlib.sha256(b"inert test fixture").hexdigest())
        manifest = root / matrix.artifact_manifest_name(*identity)
        manifest.write_text(json.dumps(record), encoding="utf-8")
        return manifest, record, f"{platform}-{arch}"

    def test_primary_companion_and_manifest_are_individual_files(self):
        for platform, role, companion in [("android", "app", True), ("windows", "installer", False),
                                           ("windows", "shell", False), ("harmony", "app", False)]:
            with self.subTest(platform=platform, role=role), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                manifest, record, target = self.staged(root, platform, role, companion)
                outputs, checked = matrix.inspect_artifacts(root, target, "standard")
                self.assertEqual(checked, record)
                self.assertEqual(outputs["primary_name"], record["artifact"])
                self.assertEqual(outputs["manifest_name"], manifest.name)
                self.assertEqual(outputs["primary_path"], (root / record["artifact"]).as_posix())
                self.assertEqual(outputs["manifest_path"], manifest.as_posix())
                self.assertEqual(bool(outputs["companion_path"]), companion)
                self.assertTrue(all(not value.endswith(".zip") for value in outputs.values()))

    def test_changed_bytes_extra_files_and_other_run_are_rejected(self):
        for change in ["bytes", "extra", "run", "name", "boolean-size"]:
            with self.subTest(change=change), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                manifest, record, target = self.staged(root)
                if change == "bytes":
                    (root / record["artifact"]).write_bytes(b"changed")
                elif change == "extra":
                    (root / "old-group.zip").write_bytes(b"inert old group")
                elif change == "run":
                    record["runAttempt"] = "2"
                elif change == "name":
                    record["artifact"] = "../outside.apk"
                else:
                    record["bytes"] = True
                manifest.write_text(json.dumps(record), encoding="utf-8")
                with self.assertRaises(ValueError):
                    matrix.inspect_artifacts(root, target, "standard")

    def test_directories_and_symlinks_are_not_uploadable(self):
        for kind in ["directory", "symlink"]:
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                _, record, target = self.staged(root)
                extra = root / "unexpected"
                if kind == "directory":
                    extra.mkdir()
                else:
                    try:
                        extra.symlink_to(root / record["artifact"])
                    except OSError:
                        self.skipTest("symlinks are unavailable on this test host")
                with self.assertRaises(ValueError):
                    matrix.inspect_artifacts(root, target, "standard")

    def test_invalid_schema_identity_and_companion_are_rejected(self):
        for field, value in [("schemaVersion", True), ("applicationId", "wrong.application"),
                             ("architecture", "x64"), ("signing", "verified-release"),
                             ("version", "999.0.0"), ("testArtifact", "../outside.apk")]:
            with self.subTest(field=field), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                manifest, record, target = self.staged(root)
                record[field] = value
                manifest.write_text(json.dumps(record), encoding="utf-8")
                with self.assertRaises(ValueError):
                    matrix.inspect_artifacts(root, target, "standard")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            manifest, _, target = self.staged(root)
            manifest.write_text("[]", encoding="utf-8")
            with self.assertRaises(ValueError):
                matrix.inspect_artifacts(root, target, "standard")

    def test_failed_inspection_does_not_write_github_output(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            delivery = root / "delivery"
            delivery.mkdir()
            _, _, target = self.staged(delivery)
            (delivery / "unexpected.txt").write_text("inert extra", encoding="utf-8")
            output = root / "github-output"
            with patch.dict(os.environ, {"GITHUB_OUTPUT": str(output)}), self.assertRaises(ValueError):
                matrix.github_artifact_outputs(delivery, target, "standard")
            self.assertFalse(output.exists())


class RawWorkflowTests(unittest.TestCase):
    def test_all_uploads_are_single_file_raw_and_exact_name_retry_safe(self):
        workflow = (matrix.ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        blocks = re.split(r"(?m)^      - ", workflow)
        uploads = [block for block in blocks if "uses: actions/upload-artifact@" in block]
        self.assertEqual(len(uploads), 5)
        for block in uploads:
            self.assertRegex(block, r"(?m)^\s+archive: false$")
            self.assertRegex(block, r"(?m)^\s+overwrite: true$")
            self.assertRegex(block, r"(?m)^\s+if-no-files-found: error$")
            self.assertNotIn("compression-level:", block)
            path = re.search(r"(?m)^\s+path: (\$\{\{.*\}\})$", block)
            name = re.search(r"(?m)^\s+name: (\$\{\{.*\}\})$", block)
            self.assertIsNotNone(path)
            self.assertIsNotNone(name)
            self.assertEqual(name.group(1), path.group(1).replace("_path", "_name"))
        self.assertNotIn("path: dist/", workflow)
        self.assertNotIn("name: ci-unsigned-shell-", workflow)
        self.assertIn("if: steps.artifacts.outputs.companion_path != ''", workflow)


class DevelopmentApkAuditTests(unittest.TestCase):
    def test_ci_requires_one_verified_certificate(self):
        signer = "ab" * 32
        line = f"Signer #1 certificate SHA-256 digest: {signer.upper()}\n"
        self.assertEqual(ci_android_build.signer_digest(line), signer)
        for report in ("", line + line.replace("#1", "#2"), line.replace(signer.upper(), "abc")):
            with self.subTest(report=report), self.assertRaisesRegex(GateError, "exactly one"):
                ci_android_build.signer_digest(report)


if __name__ == "__main__":
    unittest.main()
