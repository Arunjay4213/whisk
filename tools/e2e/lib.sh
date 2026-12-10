# Shared helpers for the Whisk end-to-end suite. Sourced by run.sh; runs on
# the laptop in WSL and drives Windows exes directly (no powershell in the hot
# path: whisk.exe and whisk-testwin.exe start in about 50 ms each).
#
# Safety rules enforced here:
# - every Whisk we start uses --instance "$INST" and is quit (then verified
#   gone, by process list filtered to our own folder) on every exit path;
# - tests only switch to, minimise or close windows of our own whisk-testwin
#   helpers, closed by helper pid so parallel testers are never touched;
# - the foreground window from before a desktop scenario is restored after it;
# - the desktop lock is held only around the part of a scenario that shows
#   windows, injects keys or takes screenshots.

KEY="${WHISK_KEY:-testkit}"
INST="${WHISK_INSTANCE:-$KEY}"
# shellcheck source=../devpaths.sh
. "$(dirname "${BASH_SOURCE[0]}")/../devpaths.sh"
DEV="${WHISK_DEV_DIR:-$(whisk_dev_root)/$KEY}"
WHISK="$DEV/whisk.exe"
TW="$DEV/whisk-testwin.exe"
LOCK=/tmp/whisk-desktop.lock
RUN_ID="$(date +%Y%m%d-%H%M%S)"
RESULTS="${WHISK_RESULTS:-$DEV/results/$RUN_ID}"
mkdir -p "$RESULTS"
RESULTS_WIN="$(wslpath -w "$RESULTS")"
# Windows exes resolve relative paths against their cwd; run from C:.
cd /mnt/c || exit 2

log() { printf '  %s\n' "$*" >&2; }

# ------------------------------------------------------------------ JSON / tools

ctl() { "$WHISK" ctl "$1" --instance "$INST" 2>/dev/null | tr -d '\r'; }
wire() { "$TW" ctl "$INST" "$@" 2>/dev/null | tr -d '\r'; }
tw() { "$TW" "$@" 2>/dev/null | tr -d '\r'; }
jget() { jq -r "$1" 2>/dev/null; }

state_field() { ctl state | jget "$1"; }

# Poll until `jq` expression $2 over `ctl state` prints "true"; $1 = timeout ms.
wait_state() {
  local deadline=$(( $(date +%s%3N) + $1 )) expr="$2"
  while [ "$(date +%s%3N)" -lt "$deadline" ]; do
    [ "$(ctl state | jget "$expr")" = true ] && return 0
    sleep 0.02
  done
  return 1
}

# ------------------------------------------------------------------ desktop lock

LOCK_T0=0
desktop_lock() {
  exec 9>"$LOCK"
  flock -w 900 9 || { log "could not get the desktop lock in 900 s"; return 1; }
  LOCK_T0=$(date +%s%3N)
}
desktop_unlock() {
  local held=$(( $(date +%s%3N) - LOCK_T0 ))
  flock -u 9; exec 9>&-
  [ "$held" -gt 90000 ] && log "WARNING: desktop lock held ${held} ms (> 90 s)"
  LOCK_HELD_MS=$held
}

session_locked() {
  tasklist.exe /FI "IMAGENAME eq LogonUI.exe" /NH 2>/dev/null | tr -d '\r' | grep -qi '^LogonUI.exe'
}

# ------------------------------------------------------------------ whisk process

# Windows pids of whisk.exe processes started from our folder.
our_whisk_pids() {
  tw procs whisk.exe | jq -r --arg d "$(wslpath -w "$DEV")" \
    '.processes[] | select((.path // "") | ascii_downcase | startswith($d | ascii_downcase)) | .pid' 2>/dev/null
}

WHISK_STARTED=0
APP_STATE="unknown"   # unknown | integrated | missing:<reason>
# Starts `whisk.exe --instance $INST` and waits for its control pipe.
start_whisk() {
  if [ "$(ctl state | jget .ok)" = true ]; then
    log "instance $INST already running; quitting it first"; stop_whisk
  fi
  # A config file of our own, so a test never creates, reads or edits the user's.
  "$WHISK" --instance "$INST" --config "$(wslpath -w "$DEV")\\e2e-config.toml" >"$RESULTS/whisk-$INST.out" 2>&1 &
  WHISK_STARTED=1
  local i
  for i in $(seq 1 150); do
    [ "$(wire ping | jget .ok)" = true ] && { APP_STATE=integrated; return 0; }
    # The process died (stub panic or startup error): no point waiting.
    [ "$i" -gt 10 ] && [ -z "$(our_whisk_pids)" ] && break
    sleep 0.02
  done
  local why; why="$(tr -d '\r' <"$RESULTS/whisk-$INST.out" | grep -m1 -E 'panicked|not implemented|error' | cut -c1-160)"
  APP_STATE="missing:${why:-control pipe never came up}"
  stop_whisk
  return 1
}

# Quits our instance and verifies by process list that it is gone.
stop_whisk() {
  ctl quit >/dev/null 2>&1
  local i
  for i in $(seq 1 100); do
    [ -z "$(our_whisk_pids)" ] && { WHISK_STARTED=0; return 0; }
    sleep 0.03
  done
  local p
  for p in $(our_whisk_pids); do
    log "whisk.exe pid $p did not quit; terminating our own test process"
    taskkill.exe /PID "$p" /F >/dev/null 2>&1
  done
  sleep 0.3
  [ -z "$(our_whisk_pids)" ] && WHISK_STARTED=0
  [ "$WHISK_STARTED" = 0 ]
}

# ------------------------------------------------------------------ test windows

TW_PIDS=()
# open_testwins NAME COUNT [extra args] -> sets TW_JSON, TW_HWNDS (array), TW_PID
open_testwins() {
  local out="$RESULTS/tw-$1.json"
  : >"$out"
  "$TW" open --title "$1" --count "$2" --exit-after 600000 "${@:3}" >"$out" 2>/dev/null &
  local i
  for i in $(seq 1 200); do
    grep -q '"ok"' "$out" 2>/dev/null && break
    sleep 0.02
  done
  TW_JSON="$(tr -d '\r' <"$out")"
  TW_PID="$(jget .pid <<<"$TW_JSON")"
  mapfile -t TW_HWNDS < <(jget '.windows[].hwnd' <<<"$TW_JSON")
  [ -n "$TW_PID" ] && [ "$TW_PID" != null ] && TW_PIDS+=("$TW_PID")
  [ "${#TW_HWNDS[@]}" -eq "$2" ]
}

close_testwins() {
  local p
  for p in "${TW_PIDS[@]}"; do tw close --pid "$p" >/dev/null; done
  TW_PIDS=()
}

FG_SAVED=""
save_foreground() { FG_SAVED="$(tw fg | jget '.foreground.hwnd // empty')"; }
restore_foreground() { [ -n "$FG_SAVED" ] && tw activate "$FG_SAVED" >/dev/null; }

fg_hwnd() { tw fg | jget '.foreground.hwnd'; }

shot() { tw shot "$RESULTS_WIN\\$1.png" | jget .ok; }

# ------------------------------------------------------------------ results

declare -a R_NAMES=() R_STATUS=() R_MS=() R_DETAIL=()
DETAIL=""
note() { DETAIL="${DETAIL:+$DETAIL; }$*"; log "$*"; }
# check DESCRIPTION CONDITION-COMMAND...: records a failed assertion.
FAILED=0
check() {
  local what="$1"; shift
  if "$@"; then return 0; fi
  FAILED=1; note "FAIL: $what"; return 1
}

record() { # name status ms detail
  R_NAMES+=("$1"); R_STATUS+=("$2"); R_MS+=("$3"); R_DETAIL+=("$4")
  printf '%-22s %-8s %7s ms  %s\n' "$1" "$2" "$3" "$4" >&2
}

# Always: no Whisk of ours left running, no helper windows left, lock released.
cleanup_all() {
  close_testwins
  [ -n "$(our_whisk_pids)" ] && stop_whisk
  flock -u 9 2>/dev/null
}
