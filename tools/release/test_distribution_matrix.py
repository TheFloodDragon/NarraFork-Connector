import tempfile
import unittest
from pathlib import Path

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
