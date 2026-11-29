"""Optional workspace-local Rust toolchain for the Windows x64 M0 checks.

Run with Python 3.11+. No administrative install, shell profile or PATH changes.
Hashes below are from the official 2025-05-15 channel manifest (Rust 1.87.0).
"""
from __future__ import annotations

import concurrent.futures
import hashlib
import os
from pathlib import Path, PurePosixPath
import platform
import shutil
import subprocess
import tarfile

ROOT = Path(__file__).resolve().parents[2] / '.m0-tools'
HOST = 'x86_64-pc-windows-gnu'
DIST = 'https://static.rust-lang.org/dist/2025-05-15'
COMPONENTS = {
    'cargo': 'a21d1a25f1ce722cb8333d4cd2e04f6d6f9dcdbd54f7cf224ff14385dcccaa94',
    'rustc': '54c2e48637a521a4cab4e02da3c079e7a1e4f465c8eeb95063900235c9cffebc',
    'rustfmt': '779d0900f42465c9a4b26a48c0fb50b962d193b984b9fd8964f486b71844549b',
    'rust-std': '91d2e98d86457477783838032e8c1cdeca74f904e8daf06bd387e78d4d9080fe',
    'rust-mingw': 'a092f53d7899bd19c5992bfdf981bb78218800d715ae5bce278c15366aea5876',
}


def digest(path: Path) -> str:
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def fetch(component: str) -> tuple[str, Path]:
    name = f'{component}-1.87.0-{HOST}.tar.xz'
    archive = ROOT / 'downloads' / name
    if archive.is_file() and digest(archive) == COMPONENTS[component]:
        return component, archive
    tmp = archive.with_suffix('.partial')
    print('Downloading', name, flush=True)
    subprocess.run(['curl', '--proto', '=https', '--tlsv1.2', '-fLsS', '--retry', '2',
                    '--connect-timeout', '15', '--max-time', '240', '-o', str(tmp),
                    f'{DIST}/{name}'], check=True)
    if digest(tmp) != COMPONENTS[component]:
        raise RuntimeError(f'{name}: SHA-256 mismatch')
    tmp.replace(archive)
    return component, archive


def unpack(component: str, archive: Path) -> None:
    # Only the component payload used by the compiler. No installer scripts are run.
    prefix = f'rust-std-{HOST}' if component == 'rust-std' else component
    with tarfile.open(archive, 'r|xz') as package:
        for entry in package:
            parts = PurePosixPath(entry.name).parts
            if len(parts) < 4 or parts[1] != prefix or parts[2] not in ('bin', 'lib', 'libexec'):
                continue
            if not entry.isfile() or any(p in ('.', '..') or ':' in p or '\\' in p for p in parts):
                continue
            out = ROOT.joinpath('rust', *parts[2:])
            out.parent.mkdir(parents=True, exist_ok=True)
            with package.extractfile(entry) as source, out.open('wb') as dest:
                shutil.copyfileobj(source, dest)


if __name__ == '__main__':
    if os.name != 'nt' or platform.machine().lower() not in ('amd64', 'x86_64'):
        raise SystemExit('This helper is for Windows x64; use your installed Rust toolchain.')
    (ROOT / 'downloads').mkdir(parents=True, exist_ok=True)
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        for component, archive in pool.map(fetch, COMPONENTS):
            unpack(component, archive)
    for tool in ('rustc', 'cargo'):
        subprocess.run([str(ROOT / 'rust' / 'bin' / f'{tool}.exe'), '--version'], check=True)
