# Source before linking for aarch64-pc-windows-msvc: points lld-link at the
# Windows SDK and CRT import libraries unpacked by `xwin splat`.
#   XWIN_DIR  default ~/.local/share/xwin
XWIN_DIR="${XWIN_DIR:-$HOME/.local/share/xwin}"
[ -d "$XWIN_DIR/sdk/lib/um/aarch64" ] || { echo "ERROR: no Windows SDK under $XWIN_DIR (run xwin splat, see docs/ARCHITECTURE.md)" >&2; return 1 2>/dev/null || exit 1; }
export LIB="$XWIN_DIR/crt/lib/aarch64;$XWIN_DIR/sdk/lib/um/aarch64;$XWIN_DIR/sdk/lib/ucrt/aarch64"
