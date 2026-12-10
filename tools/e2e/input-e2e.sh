#!/usr/bin/env bash
# Keyboard hook + activation end-to-end test (owner: input).
# On the build host:  tools/e2e/input-e2e.sh build   -> builds target/.../release/examples/input_e2e.exe
# On the Windows machine (WSL): copy that exe to the dev folder (%LOCALAPPDATA%\Whisk\dev\<key>, see
# tools/devpaths.sh) and run it from there, for example
#   . tools/devpaths.sh; d="$(whisk_dev_root)/<key>"
#   scp "$WHISK_BUILD_HOST:projects/whisk/target/aarch64-pc-windows-msvc/release/examples/input_e2e.exe" "$d/"
#   cd /mnt/c && flock -w 900 /tmp/whisk-desktop.lock "$d/input_e2e.exe" run --cycles 200
# It spawns its own three test windows and a separate host process (hook + mini switcher),
# drives Alt+Tab with SendInput, checks the real foreground window, restores the original
# foreground window, closes its windows with WM_CLOSE and prints one JSON line (exit 0 = pass).
# `input_e2e.exe send alt_ tab alt^` injects any key sequence (see the example source for syntax).
set -euo pipefail
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
cd "$(dirname "$0")/../.."
[ "${1:-build}" = build ] || { echo "usage: $0 build" >&2; exit 2; }
command -v sccache >/dev/null && export RUSTC_WRAPPER=sccache SCCACHE_DIR="${SCCACHE_DIR:-$HOME/.cache/sccache-whisk}"
. tools/xwin-env.sh
cargo build --release --target aarch64-pc-windows-msvc -p whisk --example input_e2e
ls -l target/aarch64-pc-windows-msvc/release/examples/input_e2e.exe
