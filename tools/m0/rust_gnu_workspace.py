"""Prepare and smoke-test the pinned Windows x64 GNU toolchain (Python 3.11+).

    python tools/m0/rust_gnu_workspace.py
    python tools/m0/rust_gnu_workspace.py --offline
    python tools/m0/rust_gnu_workspace.py --rustfmt-only

The release manifest and component tarballs stay in the versioned workspace.
No rustup installer, machine configuration, root Cargo files or user cache is used.
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import platform
import shutil
import struct
import subprocess
import tarfile
import tempfile
import tomllib
from urllib.request import urlopen


VERSION = '1.100.1'
DATE = '2026-11-27'
HOST = 'x86_64-pc-windows-gnu'
DIST = f'https://static.rust-lang.org/dist/{DATE}'
MANIFEST = 'channel-rust-stable.toml'
MANIFEST_SHA256 = '5b7037aed7436905b9c8ebc5af92554df9e045408a294a8f08f216ff7687d273'
COMPONENTS = ('rustc', 'cargo', 'rust-std', 'rust-mingw')
ROOT = Path(__file__).resolve().parents[2] / '.m0-tools' / f'rust-gnu-{VERSION}'
CACHE = ROOT / 'downloads'
PREFIX = ROOT / 'toolchain'


def sha256(path: Path) -> str:
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def fetch(name: str, expected: str, offline: bool) -> Path:
    path = CACHE / name
    if path.is_file() and sha256(path) == expected:
        return path
    if offline:
        raise SystemExit(f'Missing or incorrect cached SHA-256 for {path}')
    print(f'Downloading {name}', flush=True)
    with tempfile.NamedTemporaryFile(dir=CACHE, suffix='.part', delete=False) as tmp:
        temp = Path(tmp.name)
    try:
        with urlopen(f'{DIST}/{name}', timeout=90) as response, temp.open('wb') as out:
            shutil.copyfileobj(response, out, 1024 * 1024)
        if sha256(temp) != expected:
            raise ValueError(f'SHA-256 mismatch: {name}')
        temp.replace(path)
    finally:
        temp.unlink(missing_ok=True)
    return path


def release(offline: bool) -> dict[str, tuple[Path, str]]:
    path = fetch(MANIFEST, MANIFEST_SHA256, offline)
    manifest = tomllib.loads(path.read_text(encoding='utf-8'))
    if manifest['date'] != DATE or manifest['pkg']['rust']['version'].split()[0] != VERSION:
        raise ValueError('Unexpected Rust release metadata')

    def component(name: str) -> tuple[str, tuple[Path, str]]:
        part = manifest['pkg'][name]['target'][HOST]
        filename = f'{name}-{VERSION}-{HOST}.tar.xz'
        if not part['available'] or part['xz_url'] != f'{DIST}/{filename}':
            raise ValueError(f'Unexpected component or origin: {name}')
        digest = part['xz_hash']
        return name, (fetch(filename, digest, offline), digest)

    with ThreadPoolExecutor(max_workers=len(COMPONENTS)) as pool:
        return dict(pool.map(component, COMPONENTS))


def install(parts: dict[str, tuple[Path, str]]) -> None:
    receipt = json.dumps({'manifest': f'{DIST}/{MANIFEST}', 'sha256': MANIFEST_SHA256,
                          'archives': {file.name: digest for file, digest in parts.values()}},
                         indent=2) + '\n'
    if PREFIX.exists():
        marker = PREFIX / 'receipt.json'
        if not marker.is_file() or marker.read_text(encoding='utf-8') != receipt:
            raise ValueError(f'Refusing to modify an unrecognized toolchain: {PREFIX}')
        return
    # Build in a fresh directory; never overlay a previous or half-extracted prefix.
    with tempfile.TemporaryDirectory(dir=ROOT, prefix='stage-') as stage:
        dest = Path(stage) / 'toolchain'
        for name, (archive, _) in parts.items():
            print(f'Extracting {archive.name}', flush=True)
            component = f'rust-std-{HOST}' if name == 'rust-std' else name
            with tarfile.open(archive, 'r|xz') as package:
                for entry in package:
                    p = PurePosixPath(entry.name).parts
                    if (len(p) < 4 or p[:2] != (archive.name.removesuffix('.tar.xz'), component)
                            or p[2] not in ('bin', 'lib', 'libexec') or not entry.isfile()):
                        continue
                    if any(s in ('.', '..') or ':' in s or '\\' in s for s in p):
                        raise ValueError(f'Unexpected path in verified archive: {entry.name}')
                    target = dest.joinpath(*p[2:])
                    target.parent.mkdir(parents=True, exist_ok=True)
                    with package.extractfile(entry) as source, target.open('wb') as out:
                        shutil.copyfileobj(source, out, 1024 * 1024)
        (dest / 'receipt.json').write_text(receipt, encoding='utf-8')
        dest.rename(PREFIX)


def smoke() -> None:
    crate = ROOT / 'smoke'
    (crate / 'src').mkdir(parents=True, exist_ok=True)
    (crate / 'Cargo.toml').write_text('[package]\nname = "rust-gnu-smoke"\n'
        'version = "0.0.0"\nedition = "2024"\n\n[workspace]\n', encoding='utf-8')
    (crate / 'src/main.rs').write_text('''#[link(name = "kernel32")]
unsafe extern "system" { fn GetCurrentProcessId() -> u32; }

fn main() {
    let pid = unsafe { GetCurrentProcessId() };
    assert_eq!(pid, std::process::id());
    assert_eq!(std::env::consts::OS, "windows");
    assert_eq!(std::env::consts::ARCH, "x86_64");
    println!("Rust GNU smoke OK: x86_64 Windows / kernel32 GetCurrentProcessId={pid}");
}
''', encoding='utf-8')
    env = os.environ.copy()
    for key, name in {'CARGO_HOME': 'cargo-home', 'RUSTUP_HOME': 'rustup-home',
                      'CARGO_TARGET_DIR': 'target-smoke', 'TMP': 'tmp', 'TEMP': 'tmp'}.items():
        path = ROOT / name
        path.mkdir(exist_ok=True)
        env[key] = str(path)
    rustc, cargo = [str(PREFIX / 'bin' / f'{name}.exe') for name in ('rustc', 'cargo')]
    env.update(PATH=str(PREFIX / 'bin') + os.pathsep + env.get('PATH', ''),
               RUSTC=rustc, RUSTDOC=str(PREFIX / 'bin/rustdoc.exe'), CARGO_NET_OFFLINE='true')
    for key in ('RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER'):
        env.pop(key, None)

    def run(args: list[str]) -> str:
        result = subprocess.run(args, env=env, cwd=crate, text=True, stdout=subprocess.PIPE,
                                check=True).stdout.strip()
        if result:
            print(result, flush=True)
        return result

    rust, cargo_version = run([rustc, '-vV']), run([cargo, '-V'])
    if (f'release: {VERSION}' not in rust.splitlines() or f'host: {HOST}' not in rust.splitlines()
            or cargo_version.split()[:2] != ['cargo', VERSION]):
        raise ValueError('Unexpected installed toolchain')
    run([cargo, 'generate-lockfile', '--offline'])
    run([cargo, 'build', '--offline', '--locked', '--target', HOST])
    exe = Path(env['CARGO_TARGET_DIR']) / HOST / 'debug/rust-gnu-smoke.exe'
    with exe.open('rb') as pe:
        if pe.read(2) != b'MZ':
            raise ValueError('Missing DOS executable header')
        pe.seek(0x3c)
        pe.seek(struct.unpack('<I', pe.read(4))[0])
        if pe.read(6) != b'PE\0\0\x64\x86':
            raise ValueError('Smoke binary is not a native AMD64 PE')
    output = run([str(exe)])
    record = {'rustc': rust, 'cargo': cargo_version, 'target': HOST, 'pe_machine': 'AMD64',
              'exe': str(exe.relative_to(ROOT)), 'sha256': sha256(exe), 'output': output,
              'exit_code': 0, 'scope': 'standalone Rust/Win32 crate only; not Tauri or MSVC'}
    (ROOT / 'smoke-result.json').write_text(json.dumps(record, indent=2) + '\n', encoding='utf-8')
    print(f'Toolchain: {PREFIX}\nResult: {ROOT / "smoke-result.json"}')


def rustfmt_only(offline: bool) -> None:
    if not (PREFIX / 'bin/rustc.exe').is_file():
        raise SystemExit('Set up the workspace Rust toolchain first; formatter-only never changes it.')
    manifest = tomllib.loads(fetch(MANIFEST, MANIFEST_SHA256, offline).read_text(encoding='utf-8'))
    name = f'rustfmt-{VERSION}-{HOST}.tar.xz'
    info = manifest['pkg']['rustfmt-preview']['target'][HOST]
    if not info['available'] or info['xz_url'] != f'{DIST}/{name}':
        raise ValueError('Unexpected rustfmt component or origin')
    archive = fetch(name, info['xz_hash'], offline)
    bin = ROOT / f'rustfmt-{VERSION}' / 'bin'
    bin.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive, 'r:xz') as tar:
        for tool in ('rustfmt.exe', 'cargo-fmt.exe'):
            entry = tar.getmember(f'{name.removesuffix(".tar.xz")}/rustfmt-preview/bin/{tool}')
            if not entry.isfile():
                raise ValueError(f'Expected regular formatter executable: {tool}')
            with tar.extractfile(entry) as stream:
                data = stream.read()
            dest = bin / tool
            if dest.exists():
                if sha256(dest) != hashlib.sha256(data).hexdigest():
                    raise ValueError(f'Refusing to overwrite unrecognized formatter: {dest}')
            else:
                with dest.open('xb') as out:
                    out.write(data)
    env = dict(os.environ, PATH=os.pathsep.join([str(bin), str(PREFIX / 'bin'), os.environ['PATH']]))
    exe = str(bin / 'rustfmt.exe')
    subprocess.run([exe, '--version'], cwd=bin, env=env, check=True)
    result = subprocess.run([exe, '--edition', '2024', '--emit', 'stdout'], cwd=bin, env=env,
                            input='fn main(){let _a=1;}', text=True, capture_output=True, check=True)
    if 'let _a = 1;' not in result.stdout:
        raise ValueError('Unexpected formatter output')
    print(f'Formatter: {exe}\nArchive SHA-256: {info["xz_hash"]}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--offline', action='store_true', help='require verified local downloads')
    parser.add_argument('--rustfmt-only', action='store_true', help='add or check only the separate formatter')
    args = parser.parse_args()
    if os.name != 'nt' or platform.machine().lower() not in ('amd64', 'x86_64'):
        parser.error('Windows x64 is required')
    CACHE.mkdir(parents=True, exist_ok=True)
    if args.rustfmt_only:
        rustfmt_only(args.offline)
    else:
        install(release(args.offline))
        smoke()
