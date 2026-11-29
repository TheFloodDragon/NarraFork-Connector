"""Unpack the official native LLVM-MinGW UCRT release inside .m0-tools only.

Run with Python 3.11+. Use --offline to reuse (and hash-check) the archive.
No installer, registry writes, shell profile edits, or Rust toolchain changes.
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import os
from pathlib import Path, PurePosixPath
import platform
import shutil
import stat
import tempfile
from urllib.request import Request, urlopen
import zipfile

TAG = '20261117'
NAME = f'llvm-mingw-{TAG}-ucrt-x86_64.zip'
URL = f'https://github.com/mstorsjo/llvm-mingw/releases/download/{TAG}/{NAME}'
SIZE = 191082415
SHA256 = '4d002e330a0f703625aa5ccbc37e96f8f824413e163bfc7336774aabd2c3a412'
ROOT = Path(__file__).resolve().parents[2] / '.m0-tools' / f'llvm-mingw-{TAG}'
CACHE = ROOT / 'downloads'
PREFIX = ROOT / 'toolchain'
CHUNK = 2 * 1024 * 1024


def digest(path: Path) -> str:
    with path.open('rb') as src:
        return hashlib.file_digest(src, 'sha256').hexdigest()


def download(offline: bool) -> Path:
    target = CACHE / ('verified-' + NAME)
    if target.is_file() and target.stat().st_size == SIZE and digest(target) == SHA256:
        return target
    if offline:
        raise SystemExit(f'Missing verified archive: {target}')
    CACHE.mkdir(parents=True, exist_ok=True)
    chunks = CACHE / 'parts'
    chunks.mkdir(exist_ok=True)
    with urlopen(Request(URL, method='HEAD'), timeout=30) as response:
        asset_url = response.geturl()
    if not asset_url.startswith(('https://release-assets.githubusercontent.com/',
                                 'https://objects.githubusercontent.com/', URL)):
        raise ValueError('Unexpected release asset host')

    def part(start: int) -> Path:
        end = min(start + CHUNK, SIZE) - 1
        size = end - start + 1
        dst = chunks / f'{start:012d}.bin'
        if dst.is_file() and dst.stat().st_size == size:
            return dst
        req = Request(asset_url, headers={'Range': f'bytes={start}-{end}',
                                          'Accept-Encoding': 'identity'})
        for attempt in range(3):
            try:
                with urlopen(req, timeout=75) as src:
                    if src.status != 206 or src.headers.get('Content-Range') != f'bytes {start}-{end}/{SIZE}':
                        raise ValueError(f'Incorrect HTTP range {start}-{end}')
                    data = src.read(size + 1)
                if len(data) != size:
                    raise ValueError(f'Incorrect byte count for range {start}-{end}')
                with tempfile.NamedTemporaryFile(dir=chunks, delete=False) as tmp:
                    name = Path(tmp.name)
                    tmp.write(data)
                name.replace(dst)
                return dst
            except (OSError, ValueError) as error:
                if attempt == 2:
                    raise
                print(f'Retrying {start}-{end}: {error}', flush=True)
        raise AssertionError('unreachable')

    starts = list(range(0, SIZE, CHUNK))
    with ThreadPoolExecutor(max_workers=20) as pool:
        files = list(pool.map(part, starts))
    with tempfile.NamedTemporaryFile(dir=CACHE, suffix='.part', delete=False) as out:
        assembled = Path(out.name)
        for file in files:
            with file.open('rb') as src:
                shutil.copyfileobj(src, out)
    try:
        if assembled.stat().st_size != SIZE or digest(assembled) != SHA256:
            raise ValueError('Official asset SHA-256 mismatch; not extracting')
        assembled.replace(target)
    finally:
        assembled.unlink(missing_ok=True)
    for file in files:
        file.unlink()
    return target


def install(archive: Path) -> None:
    marker = PREFIX / 'release.sha256'
    receipt = f'{SHA256}  {NAME}\n{URL}\n'
    if PREFIX.exists():
        if not marker.is_file() or marker.read_text(encoding='utf-8') != receipt:
            raise ValueError(f'Refusing to modify an unknown prefix: {PREFIX}')
        return
    with zipfile.ZipFile(archive) as src, tempfile.TemporaryDirectory(dir=ROOT, prefix='stage-') as stage:
        dest = Path(stage) / 'toolchain'
        for entry in src.infolist():
            parts = PurePosixPath(entry.filename).parts
            if (not parts or parts[0] != NAME.removesuffix('.zip') or
                    any(p in ('.', '..') or ':' in p or '\\' in p for p in parts) or
                    stat.S_ISLNK(entry.external_attr >> 16)):
                raise ValueError(f'Unexpected ZIP member: {entry.filename}')
            if entry.is_dir():
                continue
            target = dest.joinpath(*parts[1:])
            target.parent.mkdir(parents=True, exist_ok=True)
            with src.open(entry) as inp, target.open('wb') as out:
                shutil.copyfileobj(inp, out, 1024 * 1024)
        (dest / marker.name).write_text(receipt, encoding='utf-8')
        dest.rename(PREFIX)


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--offline', action='store_true')
    args = p.parse_args()
    if os.name != 'nt' or platform.machine().lower() not in ('amd64', 'x86_64'):
        p.error('Windows x64 is required')
    archive = download(args.offline)
    print(f'Verified {SHA256} {archive.name}; extracting complete distribution.', flush=True)
    install(archive)
    print(PREFIX / 'bin')
