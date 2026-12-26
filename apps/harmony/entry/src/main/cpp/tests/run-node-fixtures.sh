#!/usr/bin/env bash
# Linux/POSIX N-API fixture only. Does not build/sign/install a HarmonyOS HAP or use real credentials.
set -euo pipefail
here="$(realpath "$(dirname "${BASH_SOURCE[0]}")")"
repo="$(realpath "$here/../../../../../../..")"
build="${NF_NODE_BUILD_DIR:-$here/build}"
mkdir -p "$build"
read -r -a compile_flags <<< "${CXXFLAGS:-}"
read -r -a link_flags <<< "${LDFLAGS:-}"
"${CXX:-c++}" "${compile_flags[@]}" -std=c++17 -Wall -Wextra -Werror -fPIC -pthread -shared -DNF_HOST_NODE_TEST \
  -I"${NODE_INCLUDE:-/usr/include/node}" -I"${UV_INCLUDE:-/usr/include}" -I"$repo/crates/connector-app/include" \
  "$here/../nf_host.cpp" "$here/fake_core.cpp" "${link_flags[@]}" -o "$build/nf_host_fixture.node"
for test in bridge auth startup downloads files revocation; do
  "${NODE:-node}" "$here/$test.cjs" "$build/nf_host_fixture.node"
done
