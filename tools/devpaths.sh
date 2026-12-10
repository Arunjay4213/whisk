# Shared path helpers for scripts that run on the Windows machine's WSL side.
# Source it; it defines nothing that runs by itself.
#
#   WHISK_BUILD_HOST  ssh name of the Linux build host (default: devbox)
#   WHISK_DEV_ROOT    Windows-side folder for dev builds, as a WSL path
#                     (default: %LOCALAPPDATA%\Whisk\dev, found at run time)

WHISK_BUILD_HOST="${WHISK_BUILD_HOST:-devbox}"

# Prints %LOCALAPPDATA% of the current Windows user as a WSL path.
whisk_localappdata() {
  local win
  win="$(cd /mnt/c 2>/dev/null && cmd.exe /d /c 'echo %LOCALAPPDATA%' 2>/dev/null | tr -d '\r')"
  [ -n "$win" ] && [ "$win" != "%LOCALAPPDATA%" ] || { echo "cannot read %LOCALAPPDATA% from Windows" >&2; return 1; }
  wslpath -u "$win"
}

# Prints the dev folder root (WHISK_DEV_ROOT or %LOCALAPPDATA%\Whisk\dev).
whisk_dev_root() {
  if [ -n "${WHISK_DEV_ROOT:-}" ]; then
    printf '%s\n' "$WHISK_DEV_ROOT"
  else
    printf '%s/Whisk/dev\n' "$(whisk_localappdata)"
  fi
}
