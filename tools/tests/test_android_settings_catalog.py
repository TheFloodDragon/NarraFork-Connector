"""Detect Android policy inventory/scope drift against the Rust definitions, without an SDK."""
from pathlib import Path
import re
from textwrap import dedent
import unittest


ROOT = Path(__file__).resolve().parents[2]
RUST = ROOT / "crates/policy/src/settings.rs"
ANDROID = ROOT / "apps/android/app/src/main/java/dev/narrafork/connector/SettingsCatalog.kt"
# These Rust policies describe desktop windows, hotkeys, and shell audio controls.
WINDOWS_ONLY = {
    "keepRunningOnClose", "askOnClose", "openMode", "keySave", "keySearch", "keyNextTab",
    "keyPrevTab", "keyCloseTab", "keyDownloads", "soundMasterMuted", "soundMasterVolume",
    "soundVolumeDone", "soundVolumeWaiting", "soundVolumeChat", "soundVolumeReview",
    "soundVolumeError", "soundVolumeDownload", "soundToneDone", "soundToneWaiting",
    "soundToneChat", "soundToneReview", "soundToneError", "soundToneDownload",
}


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
        scoped = {key: ("device" if kind == "global" else "shared") for kind, key in entries}
        android_keys = {key for _, key in rows}
        rust_keys = set(scoped)
        self.assertEqual(rust_keys - android_keys, WINDOWS_ONLY, "Classify every non-Android policy explicitly")
        self.assertEqual(android_keys - rust_keys, set(), "Android references an undefined Rust policy")
        self.assertCountEqual(rows, [(scoped[key], key) for key in android_keys])


if __name__ == "__main__":
    unittest.main()
