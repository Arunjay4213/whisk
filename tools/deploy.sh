#!/usr/bin/env bash
# Copy a built whisk.exe from devbox to the laptop. Runs on the laptop (WSL).
# Usage: tools/deploy.sh <key> [devbox-worktree-path] [release|debug]
#   key       destination folder name, also the --instance name to use
#   worktree  default ~/projects/whisk (on devbox)
# Result: /mnt/c/Users/arunj/AppData/Local/Whisk/dev/<key>/whisk.exe
set -euo pipefail
key="${1:?usage: deploy.sh <key> [devbox-worktree] [release|debug]}"
wt="${2:-projects/whisk}"
profile="${3:-release}"
wt="${wt#\~/}"; wt="${wt#/home/ubuntu/}"
dest="/mnt/c/Users/arunj/AppData/Local/Whisk/dev/$key"
mkdir -p "$dest"
# A running exe cannot be overwritten on Windows; refuse rather than kill.
if tasklist.exe 2>/dev/null | tr -d '\r' | grep -qi '^whisk.exe'; then
  for f in whisk.exe whisk-testwin.exe; do
    if [ -f "$dest/$f" ] && ! mv -f "$dest/$f" "$dest/$f.old" 2>/dev/null; then
      echo "ERROR: $dest/$f is in use (a test instance is still running?)" >&2; exit 1
    fi
  done
fi
scp -q "devbox:$wt/target/aarch64-pc-windows-msvc/$profile/whisk.exe" "devbox:$wt/target/aarch64-pc-windows-msvc/$profile/whisk-testwin.exe" "$dest/" 2>/dev/null \
  || scp -q "devbox:$wt/target/aarch64-pc-windows-msvc/$profile/whisk.exe" "$dest/"
echo "$dest/whisk.exe"
