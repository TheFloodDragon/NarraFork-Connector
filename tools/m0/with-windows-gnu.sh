#!/usr/bin/env bash
# For optional workspace-private Windows development tools, not an installer.
set -euo pipefail
root=$(cygpath -au "$(git rev-parse --show-toplevel)")
rust="$root/.m0-tools/rust-gnu-1.100.1"
llvm="$root/.m0-tools/llvm-mingw-20261117/toolchain/bin"
link="$llvm/ld.lld.exe"
for component in "$rust/toolchain/bin/cargo.exe" "$link" "$llvm/llvm-dlltool.exe"; do
  [[ -f "$component" ]] || { printf 'Missing private build tool: %s\n' "$component" >&2; exit 2; }
done
export PATH="$rust/rustfmt-1.100.1/bin:$rust/toolchain/bin:$llvm:$PATH"
export CARGO_HOME="$(cygpath -am "$rust/cargo-home")"
export CC="$(cygpath -am "$llvm/x86_64-w64-mingw32-clang.exe")"
export CXX="$(cygpath -am "$llvm/x86_64-w64-mingw32-clang++.exe")"
export AR="$(cygpath -am "$llvm/llvm-ar.exe")"
export WINDRES="$(cygpath -am "$llvm/x86_64-w64-mingw32-windres.exe")"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$(cygpath -am "$link")"
dlltool="-Cdlltool=$(cygpath -am "$llvm/llvm-dlltool.exe")"
linkflags="-Clinker=$(cygpath -am "$link")"$'\x1f''-Clinker-flavor=ld.lld'$'\x1f''-Clink-self-contained=yes'
dlltool="${linkflags}"$'\x1f'"${dlltool}"
if [[ -v CARGO_ENCODED_RUSTFLAGS ]]; then
  export CARGO_ENCODED_RUSTFLAGS="${CARGO_ENCODED_RUSTFLAGS:+$CARGO_ENCODED_RUSTFLAGS$'\x1f'}$dlltool"
elif [[ -n ${RUSTFLAGS:-} ]]; then
  # Cargo splits RUSTFLAGS on whitespace; allow paths containing spaces via encoded flags.
  read -ra parts <<< "$RUSTFLAGS"
  printf -v encoded '%s\x1f' "${parts[@]}"
  export CARGO_ENCODED_RUSTFLAGS="${encoded}${dlltool}"
else
  export CARGO_ENCODED_RUSTFLAGS="$dlltool"
fi
exec "$@"
