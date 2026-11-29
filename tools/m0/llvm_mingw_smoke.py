"""Native Win32 C/C++/RC and offline cc-rs smoke for the private UCRT toolchain.

Run llvm_mingw_workspace.py and rust_gnu_workspace.py first. First run of
this script downloads its three lock-pinned build dependencies into its private
Cargo home; --offline forbids that download and rechecks the crate archives.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from llvm_mingw_workspace import PREFIX, ROOT
from rust_gnu_workspace import HOST, PREFIX as RUST

BASE = ROOT / 'smoke'
NAMES = {'CC': 'x86_64-w64-mingw32-clang', 'CXX': 'x86_64-w64-mingw32-clang++',
         'AR': 'llvm-ar', 'WINDRES': 'x86_64-w64-mingw32-windres'}
DEPS = {'cc': ('1.12.0', '95e45cf2980b2d467be49a9ed942c9179b701063a7ca3d037de7ee9bd67f8d66'),
        'find-msvc-tools': ('0.1.16', '3e44f110d1777dc6559a51e7d45083945ded4f1bf3305494350f693b6d20b9c8'),
        'shlex': ('2.0.1', 'f8fadd59c855ef2080decdef8ff161eb6661b86933c9d82e5ba29dc602a55aba')}
C = '''#include <windows.h>
#include <string.h>
unsigned payload_ok(void) {
    const HMODULE m = GetModuleHandleW(NULL);
    HRSRC r = FindResourceW(m, MAKEINTRESOURCEW(207), MAKEINTRESOURCEW(10));
    if (!r || SizeofResource(m, r) != 8) return 0;
    const void *p = LockResource(LoadResource(m, r));
    return p && memcmp(p, "RC-WIN32", 8) == 0;
}
'''
CPP = '''#include <windows.h>
#include <algorithm>
#include <array>
extern "C" unsigned pipe_value(void) {
    std::array<unsigned char, 3> input{1, 9, 4}, out{};
    std::sort(input.begin(), input.end());
    HANDLE rx = NULL, tx = NULL;
    DWORD written = 0, read = 0;
    if (!CreatePipe(&rx, &tx, NULL, 0)) return 0;
    const auto ok = WriteFile(tx, input.data(), 3, &written, NULL) && written == 3
                 && ReadFile(rx, out.data(), 3, &read, NULL) && read == 3;
    CloseHandle(tx); CloseHandle(rx);
    return ok ? out[0] * 100 + out[1] * 10 + out[2] : 0;
}
'''
MAIN = '''#include <windows.h>
#include <stdio.h>
unsigned payload_ok(void);
unsigned pipe_value(void);
int main(void) {
    unsigned res = payload_ok(), io = pipe_value();
    printf("native: pid=%lu RCDATA=%u Win32-pipe=%u\\n", GetCurrentProcessId(), res, io);
    return res == 1 && io == 149 ? 0 : 1;
}
'''
BUILD = '''fn main() {
    cc::Build::new().file("payload.c").compile("smoke_c");
    cc::Build::new().cpp(true).std("c++17").flag("-fno-exceptions").flag("-fno-rtti")
        .file("pipe.cpp").compile("smoke_cpp");
    let obj = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("probe.o");
    let ok = std::process::Command::new(std::env::var_os("WINDRES").unwrap())
        .args(["--input-format=rc", "--output-format=coff", "-i", "probe.rc", "-o"])
        .arg(&obj).status().unwrap();
    assert!(ok.success());
    println!("cargo:rustc-link-arg={}", obj.display());
    for file in ["payload.c", "pipe.cpp", "probe.rc", "payload.bin"] {
        println!("cargo:rerun-if-changed={file}");
    }
}
'''
RS = '''unsafe extern "C" { fn payload_ok() -> u32; fn pipe_value() -> u32; }
fn main() {
    let (resource, io) = unsafe { (payload_ok(), pipe_value()) };
    assert_eq!((resource, io), (1, 149));
    println!("cc-rs: pid={} RCDATA={resource} Win32-pipe={io}", std::process::id());
}
'''


def environment() -> dict[str, str]:
    env = os.environ.copy()
    for key, sub in {'CARGO_HOME': 'cargo-home', 'RUSTUP_HOME': 'rustup-home',
                     'CARGO_TARGET_DIR': 'target-cc', 'TMP': 'tmp', 'TEMP': 'tmp'}.items():
        path = BASE / sub
        path.mkdir(parents=True, exist_ok=True)
        env[key] = str(path)
    bin = PREFIX / 'bin'
    env['PATH'] = os.pathsep.join([str(bin), str(RUST / 'bin'), env.get('PATH', '')])
    env.update(RUSTC=str(RUST / 'bin/rustc.exe'), RUSTDOC=str(RUST / 'bin/rustdoc.exe'))
    for key, name in NAMES.items():
        env[key] = env[f'{key}_{HOST.replace("-", "_")}'] = str(bin / f'{name}.exe')
    for key in ('RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER', 'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS',
                'CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER'):
        env.pop(key, None)
    return env


def run(env: dict[str, str], *args: object) -> str:
    proc = subprocess.run([str(a) for a in args], env=env, cwd=BASE, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, encoding='utf-8', errors='replace')
    print(proc.stdout.rstrip(), flush=True)
    proc.check_returncode()
    return proc.stdout.strip()


def sources() -> None:
    (BASE / 'src').mkdir(parents=True, exist_ok=True)
    for name, data in {'payload.c': C, 'pipe.cpp': CPP, 'main.c': MAIN, 'probe.rc':
                       '207 RCDATA "payload.bin"\n', 'build.rs': BUILD, 'src/main.rs': RS,
                       'Cargo.toml': '[package]\nname="ucrt-cc-smoke"\nversion="0.0.0"\n'
                       'edition="2024"\n[build-dependencies]\ncc="=1.12.0"\n[workspace]\n'}.items():
        (BASE / name).write_text(data, encoding='ascii')
    (BASE / 'payload.bin').write_bytes(b'RC-WIN32')
    pkgs = ['version = 4\n', '[[package]]\nname="ucrt-cc-smoke"\nversion="0.0.0"\ndependencies=["cc"]\n']
    for name, (version, checksum) in DEPS.items():
        pkgs.append(f'[[package]]\nname="{name}"\nversion="{version}"\n'
                    f'source="registry+https://github.com/rust-lang/crates.io-index"\nchecksum="{checksum}"\n'
                    + ('dependencies=["find-msvc-tools", "shlex"]\n' if name == 'cc' else ''))
    (BASE / 'Cargo.lock').write_text('\n'.join(pkgs), encoding='ascii')


def native(env: dict[str, str]) -> dict:
    run(env, env['CC'], '-std=c17', '-c', 'payload.c', '-o', 'payload.o')
    run(env, env['CC'], '-std=c17', '-c', 'main.c', '-o', 'main.o')
    run(env, env['CXX'], '-std=c++17', '-fno-exceptions', '-fno-rtti', '-c', 'pipe.cpp', '-o', 'pipe.o')
    run(env, env['AR'], 'rcs', 'libprobe.a', 'payload.o', 'pipe.o')
    run(env, env['WINDRES'], '--input-format=rc', '--output-format=coff', '-i', 'probe.rc', '-o', 'rc.o')
    run(env, env['CXX'], 'main.o', 'rc.o', 'libprobe.a', '-o', 'native.exe')
    return {'output': run(env, BASE / 'native.exe'), 'sha256': hashfile(BASE / 'native.exe')}


def hashfile(file: Path) -> str:
    with file.open('rb') as src:
        return hashlib.file_digest(src, 'sha256').hexdigest()


def rust_cc(env: dict[str, str], offline: bool) -> dict:
    cargo = RUST / 'bin/cargo.exe'
    run(env, cargo, 'fetch', '--locked', *(['--offline'] if offline else []), '--target', HOST)
    cache = Path(env['CARGO_HOME']) / 'registry/cache'
    for name, (v, h) in DEPS.items():
        files = list(cache.glob(f'*/{name}-{v}.crate'))
        if len(files) != 1 or hashfile(files[0]) != h:
            raise ValueError(f'Missing or invalid pinned crate: {name} {v}')
    env['CARGO_NET_OFFLINE'] = 'true'
    # Expose only the libc++ DLL import library. Adding LLVM's whole target lib
    # directory would let its CRT and startup files shadow Rust's GNU libraries.
    imports = ROOT / 'rust-native-imports'
    imports.mkdir(exist_ok=True)
    source = PREFIX / 'x86_64-w64-mingw32/lib/libc++.dll.a'
    link = imports / source.name
    if not link.is_file() or hashfile(link) != hashfile(source):
        shutil.copyfile(source, link)
    env['CXXSTDLIB'] = env['CXXSTDLIB_x86_64_pc_windows_gnu'] = 'c++'
    env['CARGO_ENCODED_RUSTFLAGS'] = f'-Lnative={imports}'
    # Explicitly choose Rust's bundled GNU linker driver for this Rust target;
    # PATH contains other GCC aliases. C and C++ are built by LLVM via cc-rs.
    env['CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER'] = str(
        RUST / 'lib/rustlib' / HOST / 'bin/self-contained/x86_64-w64-mingw32-gcc.exe')
    run(env, cargo, 'build', '--offline', '--locked', '--target', HOST)
    exe = Path(env['CARGO_TARGET_DIR']) / HOST / 'debug/ucrt-cc-smoke.exe'
    return {'output': run(env, exe), 'sha256': hashfile(exe), 'cargo_linker':
            env['CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER']}


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--offline', action='store_true')
    p.add_argument('--native-only', action='store_true')
    opts = p.parse_args()
    e = environment()
    sources()
    report = {'target': HOST, 'native': native(e), 'tools': {k: e[k] for k in NAMES}}
    report['clang'] = run(e, e['CC'], '--version').splitlines()[0]
    report['scope'] = 'C/C++/Win32 RCDATA and cc-rs probe only, not a Tauri build'
    if not opts.native_only:
        report['cc_rs'] = rust_cc(e, opts.offline)
    (BASE / 'result.json').write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    print(BASE / 'result.json')
