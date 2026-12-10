#!/usr/bin/env bash
# Build Whisk for Windows ARM64 on the Linux build host.
# Usage: tools/build.sh [release|dev]   (default release; run from any worktree)
# Output: target/aarch64-pc-windows-msvc/<profile>/whisk.exe (+ whisk-testwin.exe)
set -euo pipefail
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
cd "$(dirname "$0")/.."
profile="${1:-release}"
if command -v sccache >/dev/null; then
  export RUSTC_WRAPPER=sccache
  export SCCACHE_DIR="${SCCACHE_DIR:-$HOME/.cache/sccache-whisk}"
fi
# Import libraries of the Windows SDK and CRT unpacked by xwin (see docs/ARCHITECTURE.md).
. tools/xwin-env.sh
if [ "$profile" = release ]; then
  cargo build --release --target aarch64-pc-windows-msvc -p whisk -p whisk-testwin
  dir=target/aarch64-pc-windows-msvc/release
else
  cargo build --target aarch64-pc-windows-msvc -p whisk -p whisk-testwin
  dir=target/aarch64-pc-windows-msvc/debug
fi
exe="$dir/whisk.exe"
# PE machine field: offset of PE header at 0x3C, machine u16 right after "PE\0\0".
pe=$(od -An -tu4 -j60 -N4 "$exe" | tr -d ' ')
machine=$(od -An -tx2 -j$((pe + 4)) -N2 "$exe" | tr -d ' ')
size=$(stat -c %s "$exe")
echo "built $(realpath "$exe") machine=0x$machine size=$size bytes"
[ "$machine" = "aa64" ] || { echo "ERROR: not ARM64 (0xAA64)" >&2; exit 1; }
