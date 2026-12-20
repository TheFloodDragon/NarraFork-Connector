from contextlib import redirect_stderr, redirect_stdout
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import call, patch

import ci_android_build
import distribution_matrix as matrix
from release_policy import GateError


class DistributionMatrixTests(unittest.TestCase):
    def test_checked_in_matrix_covers_only_implemented_builds(self):
        data = matrix.validate_matrix()
        rows = {(row["platform"], row["variant"], row["arch"]) for row in data["ciMatrix"]}
        self.assertEqual(rows, matrix.EXPECTED_ROWS)
        self.assertEqual(len(rows), 15)
        for variant in ("standalone", "standalone-baseline"):
            self.assertEqual(data["variants"][variant]["status"], "available")
            self.assertEqual(data["variants"][variant]["platforms"], ["windows"])
            artifact = data["variants"][variant]["artifacts"]["windows"]
            self.assertEqual(artifact["applicationId"], "app.narrafork.connector.standalone")
            self.assertFalse(artifact["bundledServer"])
            for arch in ("x64", "arm64"):
                self.assertIn(("windows", variant, arch), rows)
        self.assertEqual(data["variants"]["baseline"]["notApplicable"].keys(), {"harmony"})
        self.assertEqual(data["version"], "0.2.0")
        self.assertEqual(data["androidVersion"], {"versionCode": 5, "versionName": data["version"]})
        self.assertEqual(data["harmonyVersionCode"], 2)

    def test_platform_version_drift_is_rejected_before_build_staging(self):
        data = matrix.validate_matrix()
        for change in ({"version": "0.3.0"}, {"androidVersion": {"versionCode": 4, "versionName": "0.2.0"}},
                       {"harmonyVersionCode": 1}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                matrix._validate_product({**data, **change})
        self.assertEqual({matrix.application_version(platform, data) for platform in ("android", "windows", "harmony")},
                         {data["version"]})

    def test_stale_version_metadata_and_product_locks_are_rejected(self):
        original = Path.read_text
        for source in ("Cargo.toml", "Cargo.lock", "apps/windows/shell/Cargo.toml", "apps/windows/shell/Cargo.lock",
                       "apps/windows/shell/tauri.conf.json", "apps/harmony/AppScope/app.json5",
                       "apps/harmony/oh-package.json5", "apps/harmony/entry/oh-package.json5",
                       "apps/android/gradle.properties"):
            def stale(path, *args, **kwargs):
                text = original(path, *args, **kwargs)
                return text.replace("0.2.0", "0.1.0") if path == matrix.ROOT / source else text

            with self.subTest(source=source), patch.object(Path, "read_text", stale), self.assertRaises(ValueError):
                matrix.validate_matrix()

    def test_duplicate_rows_and_unknown_variants_are_rejected(self):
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
        self.assertEqual(summary.count("| Scheduled |"), 10)
        self.assertIn("Not scheduled: isolated runner inputs not configured", summary)
        self.assertIn("standalone-baseline", summary)
        self.assertIn("no bundled NarraFork server", summary)
        self.assertIn("not signed or device-accepted releases", summary)
        self.assertNotIn("Deferred:", summary)
        for change in ({"GITHUB_EVENT_NAME": "pull_request"}, {"GITHUB_REF_PROTECTED": "false"},
                       {"GITHUB_REF": "refs/tags/main"}, {"GITHUB_REF": "refs/heads/other"}):
            with self.subTest(change=change):
                summary = matrix.workflow_summary(data, {**env, **change})
                self.assertEqual(summary.count("| Scheduled |"), 6)
                self.assertEqual(summary.count("requires protected default-branch push"), 9)

    def test_row_selection_rejects_unsupported_variants(self):
        data = matrix.validate_matrix()
        self.assertEqual(matrix.build_row(data, "android-armv7", "baseline")["arch"], "armeabi-v7a")
        for target in ("windows-x64", "windows-arm64"):
            for variant in ("standalone", "standalone-baseline"):
                row = matrix.build_row(data, target, variant)
                self.assertTrue(row["protectedOnly"] and row["requiresApprovedInputs"])
                self.assertEqual(row["runnerGroup"], "nf-isolated-build")
        for target, variant in (("harmony-arm64", "baseline"), ("harmony-arm64", "standalone"),
                                ("android-x86_64", "standalone-baseline"), ("windows-x64", "unknown")):
            with self.subTest(target=target, variant=variant), self.assertRaisesRegex(ValueError, "no implemented build"):
                matrix.build_row(data, target, variant)


class ArtifactNamingTests(unittest.TestCase):
    def test_main_test_shell_and_installer_have_distinct_canonical_names(self):
        cases = [
            (("0.2.0", "android", "standard", "arm64", "app", "debug"),
             "NarraFork-Connector-0.2.0-android-standard-arm64-app-debug.apk"),
            (("0.2.0", "android", "standard", "arm64", "test", "debug"),
             "NarraFork-Connector-0.2.0-android-standard-arm64-test-debug.apk"),
            (("0.2.0", "windows", "standard", "x64", "shell", "unsigned"),
             "NarraFork-Connector-0.2.0-windows-standard-x64-shell-unsigned.exe"),
            (("0.2.0", "windows", "baseline", "x64", "installer", "unsigned"),
             "NarraFork-Connector-0.2.0-windows-baseline-x64-installer-unsigned.exe"),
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
        valid = ("0.2.0", "android", "standard", "arm64", "app", "debug")
        for index, value in [(0, "../0.2.0"), (0, "0.2.0\n"), (0, True), (0, "x" * 81),
                             (1, "unknown"), (2, "standalone"), (2, "standalone-baseline"),
                             (3, "arm64-v8a"), (4, "installer"), (5, "signed"), (4, [])]:
            identity = list(valid)
            identity[index] = value
            with self.subTest(identity=identity), self.assertRaises(ValueError):
                matrix.artifact_name(*identity)
        with self.assertRaises(ValueError):
            matrix.artifact_name("0.2.0", "windows", "baseline", "x64", "shell", "unsigned")
        with self.assertRaises(ValueError):
            matrix.artifact_name("0.2.0", "harmony", "baseline", "arm64", "app", "unsigned")

    def test_platform_artifacts_use_the_single_product_version(self):
        data = {"version": "1.2.3-beta.1+build.2"}
        self.assertEqual({matrix.application_version(platform, data) for platform in ("android", "windows", "harmony")},
                         {"1.2.3-beta.1+build.2"})
        self.assertIn("1.2.3-beta.1+build.2", matrix.artifact_name(
            "1.2.3-beta.1+build.2", "android", "standard", "arm64", "app", "debug"))


class ArtifactInspectionTests(unittest.TestCase):
    def setUp(self):
        self.execution = patch.dict(os.environ, {"GITHUB_SHA": "a" * 40,
                                               "GITHUB_RUN_ID": "123", "GITHUB_RUN_ATTEMPT": "1"})
        self.execution.start()
        self.addCleanup(self.execution.stop)

    def staged(self, root, platform="android", role="app", companion=False, hap_overrides=None):
        data = matrix.validate_matrix()
        arch = "x64" if platform == "windows" else "arm64"
        flavour = "debug" if platform == "android" else "unsigned"
        identity = (matrix.application_version(platform, data), platform, "standard", arch, role, flavour)
        name = matrix.artifact_name(*identity)
        payload = b"inert artifact inspection fixture"
        if platform == "harmony":
            app = {"bundleName": data["packageNames"][platform], "versionName": identity[0],
                   "versionCode": data["harmonyVersionCode"], **(hap_overrides or {})}
            buffer = io.BytesIO()
            with zipfile.ZipFile(buffer, "w") as archive:
                archive.writestr("module.json", json.dumps({"app": app}))
            payload = buffer.getvalue()
        (root / name).write_bytes(payload)
        record = {"schemaVersion": 1, "sourceCommit": "a" * 40, "runId": "123", "runAttempt": "1",
                  "platform": platform, "variant": "standard", "architecture": arch,
                  "version": identity[0], "role": role, "flavour": flavour,
                  "applicationId": data["packageNames"][platform] + (".debug" if platform == "android" else ""),
                  "signing": "debug-development" if platform == "android" else "unsigned-ci",
                  "artifact": name, "bytes": len(payload), "sha256": hashlib.sha256(payload).hexdigest()}
        if platform == "android":
            record["versionCode"] = data["androidVersion"]["versionCode"]
        elif platform == "harmony":
            record["versionCode"] = data["harmonyVersionCode"]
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

    def test_compiled_hap_identity_must_match_even_with_a_valid_hash(self):
        for change in ({"versionName": "0.1.0"}, {"versionCode": 1}, {"bundleName": "org.narrafork.connector.test"}):
            with self.subTest(change=change), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                _, _, target = self.staged(root, "harmony", hap_overrides=change)
                with self.assertRaisesRegex(ValueError, "compiled HAP identity or version"):
                    matrix.inspect_artifacts(root, target, "standard")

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
                             ("version", "999.0.0"), ("versionCode", 4),
                             ("testArtifact", "../outside.apk")]:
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


class WindowsCiFixtureTests(unittest.TestCase):
    def test_notification_fixture_uses_an_exactly_32_byte_identifier(self):
        source = (matrix.ROOT / "apps/windows/shell/src/os/notifications.rs").read_text(encoding="utf-8")
        fixture = source.split("fn real_winrt_toast_has_fixed_text_and_only_an_opaque_identifier()", 1)[1]
        identifier = re.search(r'let id = "([^"]+)";', fixture).group(1)
        self.assertRegex(identifier, r"^[0-9a-f]{32}$")

    def test_activation_fixtures_exercise_case_not_an_invalid_length(self):
        source = (matrix.ROOT / "apps/windows/shell/src/os/notifications/activation.rs").read_text(encoding="utf-8")
        pair = re.search(r'let \(t1, t2\) = \(\s*"([^"]+)",\s*"([^"]+)",\s*\);', source)
        self.assertIsNotNone(pair)
        valid, uppercase = pair.groups()
        self.assertRegex(valid, r"^[0-9a-f]{32}$")
        self.assertEqual(len(uppercase), 32)
        self.assertEqual(uppercase.lower(), valid)
        self.assertNotRegex(uppercase, r"^[0-9a-f]{32}$")

    def test_zoom_fixture_establishes_overlap_without_activating_a_window(self):
        source = (matrix.ROOT / "apps/windows/shell/src/native/desktop.rs").read_text(encoding="utf-8")
        fixture = source.split("fn zoom_readout_composes_above_overlapping_native_children_without_activation()", 1)[1]
        before_zoom = fixture.split("surface.zoom_changed(1.25).unwrap();", 1)[0]
        self.assertIn("assert_ne!(", before_zoom)
        self.assertIn("SetWindowPos(content, HWND_TOP, 0, 0, 640, 360, SWP_NOACTIVATE)", before_zoom)
        self.assertIn("GetTopWindow(surface.hwnd) }, content", before_zoom)
        self.assertIn("GetTopWindow(surface.hwnd) }, surface.badge.hwnd", fixture)
        self.assertIn("GetFocus()", fixture)


class AndroidBuildTests(unittest.TestCase):
    @staticmethod
    def summary(code=429, url="https://repo.maven.apache.org/maven2/example/dependency.pom", method="GET"):
        return ("A problem occurred configuring project ':app'.\n"
                "> Could not resolve all artifacts for configuration 'classpath'.\n"
                "   > Could not resolve example:dependency:1.0.\n"
                f"      > Could not {method} '{url}'. Received status code {code} from server: transient error\n")

    def run_with_output(self, output, status=1):
        with patch.object(ci_android_build.subprocess, "Popen") as launch, redirect_stdout(io.StringIO()) as shown:
            process = launch.return_value.__enter__.return_value
            process.stdout = io.StringIO(output)
            process.wait.return_value = status
            result = ci_android_build.run_gradle(["bash", "gradlew"])
            return result, shown.getvalue(), launch

    def test_all_six_rows_preserve_the_original_gradle_command(self):
        abis = {"armv7": "armeabi-v7a", "arm64": "arm64-v8a", "x86_64": "x86_64"}
        for arch, abi in abis.items():
            for variant in ("standard", "baseline"):
                with self.subTest(arch=arch, variant=variant):
                    expected = ["bash", "gradlew", "--no-daemon", "--console=plain", "--stacktrace",
                                "--max-workers=2", f"-PnfAbis={abi}"]
                    module = "app"
                    if variant == "baseline":
                        expected.append("-PnfEmbedded=true")
                        module = "embedded"
                    expected.extend(f":{module}:{task}" for task in
                                    ("lintDebug", "testDebugUnitTest", "assembleDebug", "assembleDebugAndroidTest"))
                    if arch == "arm64" and variant == "standard":
                        expected.append(":probe:assembleDebug")
                    self.assertEqual(ci_android_build.gradle_command(f"android-{arch}", variant), expected)

    def test_non_android_or_unimplemented_rows_do_not_launch_a_build(self):
        with patch.object(ci_android_build, "run_gradle") as run:
            for target, variant in (("windows-x64", "standard"), ("harmony-arm64", "standard"),
                                    ("android-armv7", "standalone"), ("android-x86", "standard")):
                with self.subTest(target=target, variant=variant), self.assertRaises(ValueError):
                    ci_android_build.build(target, variant)
            run.assert_not_called()

    def test_only_known_https_repository_transient_codes_are_retryable(self):
        for host in ("repo.maven.apache.org/maven2", "repo1.maven.org/maven2",
                     "dl.google.com/dl/android/maven2", "plugins.gradle.org/m2", "maven.mozilla.org/maven2"):
            for code in (429, 502, 503, 504):
                for method in ("GET", "HEAD"):
                    with self.subTest(host=host, code=code, method=method):
                        self.assertTrue(ci_android_build.transient_dependency_failure(
                            [self.summary(code, f"https://{host}/example/dependency.pom", method)]))
        for code in (400, 401, 403, 404, 500):
            with self.subTest(code=code):
                self.assertFalse(ci_android_build.transient_dependency_failure([self.summary(code)]))
        for url in ("http://repo.maven.apache.org/maven2/example.pom", "https://mirror.invalid/example.pom",
                    "https://repo.maven.apache.org.evil.invalid/maven2/example.pom"):
            with self.subTest(url=url):
                self.assertFalse(ci_android_build.transient_dependency_failure([self.summary(url=url)]))

    def test_only_exact_final_top_level_identical_cause_folding_is_recognized(self):
        folded = self.summary() + "> There are 45 more failures with identical causes.\n"
        self.assertTrue(ci_android_build.transient_dependency_failure([folded]))
        for marker in ("There are 45 more failures with different causes.",
                       "There are 0 more failures with identical causes.",
                       "There are 45 more failures."):
            with self.subTest(marker=marker):
                self.assertFalse(ci_android_build.transient_dependency_failure([self.summary() + f"> {marker}\n"]))
        self.assertFalse(ci_android_build.transient_dependency_failure(
            [self.summary() + "   > There are 45 more failures with identical causes.\n"]))
        self.assertFalse(ci_android_build.transient_dependency_failure(
            [folded + "> Compilation error.\n"]))
        self.assertFalse(ci_android_build.transient_dependency_failure(
            ["Could not resolve all artifacts for configuration 'classpath'.\n"
             "> There are 45 more failures with identical causes.\n"]))

    def test_nested_pom_download_failure_is_retryable_but_invalid_pom_is_not(self):
        summary = self.summary().replace("   > Could not resolve example:dependency:1.0.\n",
                                       "   > Could not parse POM https://dl.google.com/dl/android/maven2/example.pom\n"
                                       "     Required by:\n       buildscript of project ':app'\n")
        self.assertTrue(ci_android_build.transient_dependency_failure([summary]))
        invalid_pom = summary + "   > Could not parse POM: invalid XML.\n"
        self.assertFalse(ci_android_build.transient_dependency_failure([invalid_pom]))

    def test_every_failure_leaf_and_every_summary_must_be_retryable(self):
        for permanent in ("Compilation error. See log for more details.", "There were failing tests.",
                          "Lint found errors in the project.", "Permission denied", "PKIX path building failed",
                          "Could not find example:missing:1.0.", "APK signature mismatch"):
            with self.subTest(permanent=permanent):
                mixed = self.summary() + f"   > {permanent}\n"
                self.assertFalse(ci_android_build.transient_dependency_failure([mixed]))
                self.assertFalse(ci_android_build.transient_dependency_failure([self.summary(), permanent]))
        self.assertFalse(ci_android_build.transient_dependency_failure([]))
        self.assertFalse(ci_android_build.transient_dependency_failure([""]))
        self.assertFalse(ci_android_build.transient_dependency_failure([self.summary().splitlines()[-1]]))

    def test_success_never_retries_even_if_earlier_output_mentioned_429(self):
        with patch.object(ci_android_build, "run_gradle", return_value=(0, [self.summary()])) as run, \
                patch.object(ci_android_build.time, "sleep") as sleep:
            self.assertEqual(ci_android_build.build("android-armv7", "standard"), 0)
            run.assert_called_once_with(ci_android_build.gradle_command("android-armv7", "standard"))
            sleep.assert_not_called()

    def test_transient_failure_recovers_without_changing_the_command(self):
        with patch.object(ci_android_build, "run_gradle", side_effect=[(1, [self.summary()]), (0, [])]) as run, \
                patch.object(ci_android_build.time, "sleep") as sleep, redirect_stderr(io.StringIO()) as shown:
            self.assertEqual(ci_android_build.build("android-armv7", "baseline"), 0)
            command = ci_android_build.gradle_command("android-armv7", "baseline")
            self.assertEqual(run.call_args_list, [call(command), call(command)])
            sleep.assert_called_once_with(20)
            self.assertIn("attempt 2/4", shown.getvalue())

    def test_rate_limit_can_recover_after_the_original_short_retry_window(self):
        failures = [(1, [self.summary()])] * 3 + [(0, [])]
        with patch.object(ci_android_build, "run_gradle", side_effect=failures) as run, \
                patch.object(ci_android_build.time, "sleep") as sleep, redirect_stderr(io.StringIO()) as shown:
            self.assertEqual(ci_android_build.build("android-armv7", "standard"), 0)
            command = ci_android_build.gradle_command("android-armv7", "standard")
            self.assertEqual(run.call_args_list, [call(command)] * 4)
            self.assertEqual(sleep.call_args_list, [call(20), call(60), call(120)])
            self.assertIn("attempt 4/4", shown.getvalue())

    def test_persistent_transient_failure_is_bounded_and_keeps_the_final_exit_code(self):
        self.assertEqual(ci_android_build.BUILD_RETRY_DELAYS, (20, 60, 120))
        failures = [(7, [self.summary()]), (23, [self.summary(503)]),
                    (37, [self.summary(504)]), (49, [self.summary()])]
        with patch.object(ci_android_build, "run_gradle", side_effect=failures) as run, \
                patch.object(ci_android_build.time, "sleep") as sleep, redirect_stderr(io.StringIO()):
            self.assertEqual(ci_android_build.build("android-arm64", "standard"), 49)
            self.assertEqual(run.call_count, 4)
            self.assertEqual(sleep.call_args_list, [call(20), call(60), call(120)])

    def test_permanent_failure_after_a_transient_download_stops_immediately(self):
        failures = [(1, [self.summary()]), (23, ["There were failing tests."])]
        with patch.object(ci_android_build, "run_gradle", side_effect=failures) as run, \
                patch.object(ci_android_build.time, "sleep") as sleep, redirect_stderr(io.StringIO()):
            self.assertEqual(ci_android_build.build("android-arm64", "baseline"), 23)
            self.assertEqual(run.call_count, 2)
            sleep.assert_called_once_with(20)

    def test_compilation_test_and_missing_summary_failures_never_retry(self):
        for summaries in ([], ["Compilation error; Received status code 429 from server"],
                          [self.summary(404)], [self.summary(), "There were failing tests."]):
            with self.subTest(summaries=summaries), \
                    patch.object(ci_android_build, "run_gradle", return_value=(23, summaries)) as run, \
                    patch.object(ci_android_build.time, "sleep") as sleep:
                self.assertEqual(ci_android_build.build("android-armv7", "standard"), 23)
                self.assertEqual(run.call_count, 1)
                sleep.assert_not_called()

    def test_signalled_build_preserves_shell_signal_status_without_retry(self):
        for status in (-9, -15, 130, 137, 143):
            with self.subTest(status=status), \
                    patch.object(ci_android_build, "run_gradle", return_value=(status, [self.summary()])) as run, \
                    patch.object(ci_android_build.time, "sleep") as sleep:
                self.assertEqual(ci_android_build.build("android-armv7", "standard"),
                                 128 - status if status < 0 else status)
                self.assertEqual(run.call_count, 1)
                sleep.assert_not_called()

    def test_failure_summary_is_complete_and_all_original_output_is_streamed(self):
        summary = self.summary()
        output = "> Task :app:configure\n* What went wrong:\n" + summary + "\n* Try:\nstack trace mentions 429\n"
        result, shown, launch = self.run_with_output(output, 23)
        self.assertEqual(result, (23, [summary + "\n"]))
        self.assertEqual(shown, output)
        launch.assert_called_once_with(["bash", "gradlew"], cwd=ci_android_build.ANDROID,
                                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                       text=True, encoding="utf-8", errors="replace", bufsize=1)

    def test_missing_nested_and_oversized_summaries_fail_closed(self):
        summary = self.summary()
        for output in (summary, "* What went wrong:\n" + summary,
                       "* What went wrong:\n" + summary + "* What went wrong:\n" + summary + "* Try:\n"):
            with self.subTest(output=output):
                result, shown, _ = self.run_with_output(output)
                self.assertEqual(result, (1, []))
                self.assertEqual(shown, output)
        with patch.object(ci_android_build, "MAX_FAILURE_SUMMARY", 8):
            result, _, _ = self.run_with_output("* What went wrong:\n" + summary + "* Try:\n")
            self.assertEqual(result, (1, []))
        with patch.object(ci_android_build, "MAX_FAILURE_SUMMARY", 4):
            result, _, _ = self.run_with_output("* What went wrong:\n汉字\n* Try:\n")
            self.assertEqual(result, (1, []))
        output = "* What went wrong:\n* Try:\n" * (ci_android_build.MAX_FAILURE_SUMMARIES + 1)
        result, _, _ = self.run_with_output(output)
        self.assertEqual(result, (1, []))

    def test_multiple_gradle_failures_are_all_checked(self):
        output = "FAILURE: Build completed with 2 failures.\n"
        summaries = [self.summary(), self.summary(403)]
        for summary in summaries:
            output += "* What went wrong:\n" + summary + "* Try:\n* Exception is:\n"
        result, shown, _ = self.run_with_output(output)
        self.assertEqual(result, (1, summaries))
        self.assertEqual(shown, output)
        self.assertFalse(ci_android_build.transient_dependency_failure(result[1]))

    def test_streaming_works_with_a_real_child_without_java_or_sdk(self):
        output = "* What went wrong:\n" + self.summary() + "* Try:\n"
        command = [sys.executable, "-B", "-c", f"import sys; sys.stdout.write({output!r}); sys.exit(23)"]
        with redirect_stdout(io.StringIO()) as shown:
            result = ci_android_build.run_gradle(command)
        self.assertEqual(result, (23, [self.summary()]))
        self.assertEqual(shown.getvalue(), output)

    def test_cli_build_and_original_stage_modes_remain_separate(self):
        base = ["ci_android_build.py", "--target", "android-armv7", "--variant", "standard"]
        with patch.object(sys, "argv", base + ["--build"]), \
                patch.object(ci_android_build, "build", return_value=23) as build, \
                patch.object(ci_android_build, "stage") as stage:
            self.assertEqual(ci_android_build.main(), 23)
            build.assert_called_once_with("android-armv7", "standard")
            stage.assert_not_called()
        with patch.object(sys, "argv", base + ["--out", "dist"]), \
                patch.object(ci_android_build, "build") as build, patch.object(ci_android_build, "stage") as stage:
            self.assertEqual(ci_android_build.main(), 0)
            stage.assert_called_once_with("android-armv7", "standard", Path("dist"))
            build.assert_not_called()
        for args in (base, base + ["--build", "--out", "dist"]):
            with patch.object(sys, "argv", args), redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as exit:
                ci_android_build.main()
            self.assertEqual(exit.exception.code, 2)

    def test_workflow_bounds_download_fan_out_without_dropping_build_rows(self):
        workflow = (matrix.ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        checks, builds = workflow.split("\n  build:\n", 1)
        strategy = builds.split("\n    runs-on:", 1)[0]
        self.assertIn("max-parallel: 3", strategy)
        self.assertIn("fail-fast: false", strategy)
        self.assertIn("variant: [standard, baseline, standalone, standalone-baseline]", strategy)
        for target in ("android-armv7", "android-arm64", "android-x86_64"):
            self.assertIn(target, strategy)
        self.assertNotIn("max-parallel:", checks)

    def test_workflow_cache_is_scoped_and_all_build_gates_remain(self):
        workflow = (matrix.ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        blocks = re.split(r"(?m)^      - ", workflow)
        cache = next(block for block in blocks if "name: Cache Android Gradle dependencies" in block)
        self.assertIn("gradle/actions/setup-gradle@8da46b539cd8fe6ab27ca75128919a18d757604c", cache)
        self.assertIn("if: startsWith(matrix.target, 'android-')", cache)
        self.assertIn("cache-provider: basic", cache)
        self.assertIn("github.event_name != 'push'", cache)
        self.assertIn("github.event.repository.default_branch", cache)
        self.assertIn("build-scan-publish: false", cache)
        self.assertIn("dependency-graph: disabled", cache)
        build = next(block for block in blocks if "name: Build the Android APK and instrumentation companion" in block)
        self.assertIn("ci_android_build.py --build --target", build)
        self.assertIn("CARGO_BUILD_JOBS: '2'", build)
        self.assertIn("working-directory: apps/android", build)
        self.assertNotIn("continue-on-error", build)
        self.assertIn('test -f "$ANDROID_HOME/licenses/android-sdk-license"', workflow)
        self.assertIn('ci_android_build.py --target "$BUILD_TARGET" --variant "$BUILD_VARIANT" --out dist', workflow)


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
