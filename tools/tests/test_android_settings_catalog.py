"""Detect Android policy inventory/scope drift against the Rust definitions, without an SDK."""
from pathlib import Path
import re
from textwrap import dedent
import unittest


ROOT = Path(__file__).resolve().parents[2]
RUST = ROOT / "crates/policy/src/settings.rs"
ANDROID = ROOT / "apps/android/app/src/main/java/dev/narrafork/connector/SettingsCatalog.kt"


class AndroidSettingsCatalogTest(unittest.TestCase):
    def test_each_rust_policy_has_one_android_home_with_the_same_scope(self):
        rust = RUST.read_text(encoding="utf-8")
        table = re.search(r"^const DEFS\b.*?=\s*&\[(.*?)^\];", rust, re.MULTILINE | re.DOTALL)
        self.assertIsNotNone(table, "Rust policy definition table not found")
        definitions = dedent(table.group(1))
        constructors = re.findall(r"^(\w+)", definitions, re.MULTILINE)
        entries = re.findall(r'^([a-z]+)\s*\(\s*"(\w+)"', definitions, re.MULTILINE)
        self.assertTrue(entries)
        self.assertEqual(constructors, [kind for kind, _ in entries], "Unrecognised Rust definition")
        self.assertLessEqual(set(constructors), {"global", "both", "cap"})
        self.assertEqual(len(entries), len({key for _, key in entries}), "Duplicate Rust policy key")

        android = ANDROID.read_text(encoding="utf-8")
        rows = re.findall(r'^\s*(device|shared)\s*\(\s*"(\w+)"', android, re.MULTILINE)
        self.assertCountEqual(rows, [("device" if kind == "global" else "shared", key) for kind, key in entries])


if __name__ == "__main__":
    unittest.main()
