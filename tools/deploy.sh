#!/usr/bin/env bash
# Copy a built whisk.exe (and whisk-testwin.exe) from the Linux build host to
# this Windows machine. Runs in WSL on the Windows machine.
# Usage: tools/deploy.sh <key> [worktree-on-build-host] [release|debug]
#   key       destination folder name, also the --instance name to use
#   worktree  path on the build host, relative to its home (default projects/whisk)
# Environment: WHISK_BUILD_HOST (ssh name of the build host, default devbox),
#   WHISK_DEV_DIR (destination folder; default %LOCALAPPDATA%\Whisk\dev\<key>).
# Result: <destination>/whisk.exe
set -euo pipefail
key="${1:?usage: deploy.sh <key> [worktree] [release|debug]}"
wt="${2:-projects/whisk}"
profile="${3:-release}"
WHISK_BUILD_HOST="${WHISK_BUILD_HOST:-devbox}"
# Accept "~/x", "$HOME/x" or "/home/<user>/x" as given on the build host: keep the part under home.
wt="${wt#\~/}"; wt="$(printf '%s' "$wt" | sed -E 's#^/home/[^/]+/##')"
if [ -n "${WHISK_DEV_DIR:-}" ]; then
  dest="$WHISK_DEV_DIR"
else
  win="$(cd /mnt/c && cmd.exe /d /c 'echo %LOCALAPPDATA%' 2>/dev/null | tr -d '\r')"
  [ -n "$win" ] && [ "$win" != "%LOCALAPPDATA%" ] || { echo "ERROR: cannot read %LOCALAPPDATA%; set WHISK_DEV_DIR" >&2; exit 1; }
  dest="$(wslpath -u "$win")/Whisk/dev/$key"
fi
mkdir -p "$dest"
# A running exe cannot be overwritten on Windows; refuse rather than kill.
if tasklist.exe 2>/dev/null | tr -d '\r' | grep -qi '^whisk.exe'; then
  for f in whisk.exe whisk-testwin.exe; do
    if [ -f "$dest/$f" ] && ! mv -f "$dest/$f" "$dest/$f.old" 2>/dev/null; then
      echo "ERROR: $dest/$f is in use (a test instance is still running?)" >&2; exit 1
    fi
  done
fi
src="$WHISK_BUILD_HOST:$wt/target/aarch64-pc-windows-msvc/$profile"
scp -q "$src/whisk.exe" "$src/whisk-testwin.exe" "$dest/" 2>/dev/null || scp -q "$src/whisk.exe" "$dest/"
echo "$dest/whisk.exe"
