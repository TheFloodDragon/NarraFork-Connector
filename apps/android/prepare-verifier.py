"""Stage only the JVM companion of the locked Android rustls verifier (Python 3.11+)."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import urllib.request


NAME = "rustls-platform-verifier-android"
VERSION = "0.2.0"
SOURCE = "registry+https://github.com/rust-lang/crates.io-index"
CRATE_SHA256 = "eec689c0bc40ff2458a5977b6619cb718087084a18e02a131c599b62d05e1a5f"
COMMIT = "1aa691352a5e0c215210dfc9a3c2f2078639dc91"
AAR_SHA256 = "aa021794230fbc2f0be355999e2cf67398dd563de066a2e17001ffbd0b69101b"
AAR_BYTES = 10295
REPO = "https://raw.githubusercontent.com/rustls/rustls-platform-verifier"
ARCHIVE = f"{REPO}/{COMMIT}/android-release-support/maven/org/rustls/rustls-platform-verifier"
AAR_URL = f"{ARCHIVE}/{VERSION}/rustls-platform-verifier-{VERSION}.aar"
POM_SHA256 = "78dcb69a1a20e91e72017de9a67104bba1874a7ecc8e6dcdfb2fe1a85de6b362"
# Verbatim public metadata from COMMIT (the upstream POM has no trailing newline).
POM = b"""<?xml version="1.0" encoding="UTF-8"?>
<project xsi:schemaLocation="http://maven.apache.org/POM/4.0.0 https://maven.apache.org/xsd/maven-4.0.0.xsd" xmlns="http://maven.apache.org/POM/4.0.0"
    xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
    <modelVersion>4.0.0</modelVersion>
    <groupId>org.rustls</groupId>
    <artifactId>rustls-platform-verifier</artifactId>
    <version>0.2.0</version>
    <packaging>aar</packaging>
    <description>The internal JVM support component of the rustls-platform-verifier Rust crate</description>
</project>"""


def verify_lock(root):
    with (root / "Cargo.lock").open("rb") as lock:
        packages = [p for p in tomllib.load(lock)["package"] if p["name"] == NAME]
    if len(packages) != 1 or any(packages[0].get(k) != v for k, v in
                                  {"version": VERSION, "source": SOURCE, "checksum": CRATE_SHA256}.items()):
        raise SystemExit(f"Cargo.lock does not uniquely pin the reviewed {NAME} {VERSION}; review both components")


def verify_metadata(root, offline):
    cmd = ["cargo", "metadata", "--locked", "--format-version=1", "--filter-platform", "aarch64-linux-android"]
    if offline:
        cmd.append("--offline")
    meta = json.loads(subprocess.check_output(cmd, cwd=root))
    app = next(p["id"] for p in meta["packages"] if p["name"] == "connector-app" and p["source"] is None)
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    seen, todo = set(), [app]
    while todo:
        node = todo.pop()
        if node in seen:
            continue
        seen.add(node)
        todo.extend(d["pkg"] for d in nodes[node]["deps"] if any(k["kind"] is None for k in d["dep_kinds"]))
    if not any(p["id"] in seen and (p["name"], p["version"], p["source"]) == (NAME, VERSION, SOURCE)
               for p in meta["packages"]):
        raise SystemExit("The reviewed verifier is not a production Android dependency of connector-app")


def checked(data):
    if len(data) != AAR_BYTES or hashlib.sha256(data).hexdigest() != AAR_SHA256:
        raise SystemExit("Android verifier AAR SHA-256 mismatch")
    return data


def write_atomic(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        try:
            tmp.write(data)
            tmp.close()
            os.replace(tmp.name, path)
        finally:
            Path(tmp.name).unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--cache", type=Path, required=True)
    parser.add_argument("--input", type=Path)
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    verify_lock(args.root)
    verify_metadata(args.root, args.offline)
    cached = args.cache / (AAR_SHA256 + ".aar")
    if args.input or cached.is_file():
        with (args.input or cached).open("rb") as source:
            data = checked(source.read(AAR_BYTES + 1))
    elif args.offline:
        raise SystemExit("Offline Android verifier AAR missing; provide -PnfVerifierAar=<reviewed .aar>")
    else:
        with urllib.request.urlopen(AAR_URL, timeout=30) as remote:
            data = checked(remote.read(AAR_BYTES + 1))
    if hashlib.sha256(POM).hexdigest() != POM_SHA256:
        raise SystemExit("Android verifier POM SHA-256 mismatch")
    module = args.output / "org/rustls/rustls-platform-verifier" / VERSION / f"rustls-platform-verifier-{VERSION}"
    write_atomic(cached, data)
    write_atomic(Path(str(module) + ".aar"), data)
    write_atomic(Path(str(module) + ".pom"), POM)


if __name__ == "__main__":
    main()
