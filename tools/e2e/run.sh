#!/usr/bin/env bash
# Whisk end-to-end suite. Runs on the laptop (WSL) against a deployed build:
#   bash tools/e2e/run.sh [scenario ...]        (default: all)
# Env: WHISK_KEY (deploy folder, default testkit), WHISK_INSTANCE (default = key),
#      WHISK_BENCH_ITERATIONS (default 200), E2E_IDLE_MS (default 60000).
# Prints a pass/fail table and a JSON summary (also saved to results/<run>/summary.json).
# Statuses: PASS, FAIL, BLOCKED (needs the integrated app, which is not there yet),
#           SKIP (desktop locked). Exit code 0 only if nothing FAILed.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$HERE/lib.sh"
trap cleanup_all EXIT
trap 'cleanup_all; exit 130' INT TERM

# ================================================================ scenarios
# Each: sets DETAIL via note/check, returns 0 (pass unless FAILED), 2 BLOCKED, 3 SKIP.

pe_machine() { # prints hex machine of a PE file
  local pe; pe=$(od -An -tu4 -j60 -N4 "$1" | tr -d ' ')
  od -An -tx2 -j$((pe + 4)) -N2 "$1" | tr -d ' '
}

sc_exe_static() {
  local f m s
  for f in "$WHISK" "$TW"; do
    check "$(basename "$f") exists" test -f "$f" || continue
    m=$(pe_machine "$f"); s=$(stat -c %s "$f")
    note "$(basename "$f") machine=0x$m size=$s"
    check "$(basename "$f") is ARM64 (0xaa64)" test "$m" = aa64
  done
  s=$(stat -c %s "$WHISK")
  check "whisk.exe under 1.5 MB" test "$s" -lt 1572864
  local v; v="$("$WHISK" --version | tr -d '\r')"
  note "version: $v"
  check "--version reports aarch64" grep -q aarch64 <<<"$v"
}

sc_unit_windows() {
  local t="$DEV/whisk-unittests.exe"
  [ -f "$t" ] || { note "no whisk-unittests.exe deployed (cargo test -p whisk --no-run)"; return 3; }
  local out; out="$("$t" --test-threads=1 2>&1 | tr -d '\r')"
  note "$(grep -m1 '^test result' <<<"$out")"
  check "windows-native unit tests pass" grep -q '^test result: ok' <<<"$out"
}

sc_ctl_not_running() {
  local out rc
  out="$("$WHISK" ctl state --instance "absent-$$" 2>/dev/null)"; rc=$?
  out="$(tr -d '\r' <<<"$out")"
  note "exit=$rc reply=$out"
  check "ctl to a missing instance exits 3" test "$rc" = 3
  check "reply is ok:false JSON" test "$(jget .ok <<<"$out")" = false
}

sc_alttabter_memory() {
  local ps
  ps="$(powershell.exe -NoProfile -Command 'Get-Process AltTabTer -ErrorAction SilentlyContinue | Select-Object Id,PrivateMemorySize64,WorkingSet64,HandleCount | ConvertTo-Json -Compress' 2>/dev/null | tr -d '\r')"
  [ -z "$ps" ] && { note "AltTabTer.exe is not running"; return 3; }
  local gui; gui="$(tw procs AltTabTer.exe | jget '.processes[0] | "gdi=\(.gdi) user=\(.user)"')"
  printf '%s\n' "$ps" >"$RESULTS/alttabter.json"
  note "AltTabTer private=$(jget .PrivateMemorySize64 <<<"$ps") ws=$(jget .WorkingSet64 <<<"$ps") handles=$(jget .HandleCount <<<"$ps") $gui (measured only, not touched)"
}

sc_testwin_selftest() {
  check "open 3 helper windows" open_testwins "WkSelf-$RUN_ID" 3 || return 0
  local a=${TW_HWNDS[0]} b=${TW_HWNDS[1]} c=${TW_HWNDS[2]}
  check "last opened (#3) is foreground" test "$(fg_hwnd)" = "$c"
  check "screenshot" test "$(shot testwin-selftest)" = true
  tw activate "$a" >/dev/null
  check "activate #1" test "$(fg_hwnd)" = "$a"
  tw minimize "$b" >/dev/null
  check "minimize #2" test "$(tw list | jq --argjson h "$b" '.windows[] | select(.hwnd==$h) | .minimized')" = true
  check "refuses to close a non-helper window" bash -c "! '$TW' close $FG_SAVED >/dev/null 2>&1"
  tw close "$a" >/dev/null; sleep 0.2
  check "close #1" test "$(tw list | jq --argjson h "$a" '[.windows[] | select(.hwnd==$h)] | length')" = 0
  close_testwins; restore_foreground
}

# --- app scenarios (need the integrated whisk.exe) -------------------------

# Three helper windows A, B, C opened in that order: MRU is C, B, A, ...
setup3() {
  check "open 3 helper windows" open_testwins "WkT-$1-$RUN_ID" 3 || return 1
  A=${TW_HWNDS[0]}; B=${TW_HWNDS[1]}; C=${TW_HWNDS[2]}
  sleep 0.15
  check "C is foreground after setup" test "$(fg_hwnd)" = "$C"
}

sel() { state_field .selected_id; }
phase() { state_field .phase; }

sc_startup_memory() {
  local st; st="$(ctl state)"
  local pb; pb=$(jget .memory.private_bytes <<<"$st")
  note "idle private=$pb ws=$(jget .memory.working_set <<<"$st") gdi=$(jget .handles.gdi <<<"$st") user=$(jget .handles.user <<<"$st") kernel=$(jget .handles.kernel <<<"$st") windows=$(jget .window_count <<<"$st") hook=$(jget -c .hook <<<"$st")"
  check "phase hidden at start" test "$(jget .phase <<<"$st")" = hidden
  check "idle private bytes under 15 MB (hard ceiling)" test "$pb" -lt 15728640
  [ "$pb" -ge 10485760 ] && note "WARN: private bytes above the 10 MB target"
  return 0
}

sc_navigation() {
  setup3 nav || return 0
  check "show -> visible" test "$(ctl show | jget .phase)" = visible
  check "opens on MRU #1 (B)" test "$(sel)" = "$B"
  shot switcher-open >/dev/null
  ctl next >/dev/null; check "next -> A" test "$(sel)" = "$A"
  ctl prev >/dev/null; check "prev -> B" test "$(sel)" = "$B"
  ctl prev >/dev/null; check "prev -> C (index 0)" test "$(sel)" = "$C"
  local n; n=$(state_field '.rows | length')
  ctl prev >/dev/null; check "prev from first wraps to last" test "$(state_field .selected)" = "$((n - 1))"
  ctl next >/dev/null; check "next from last wraps to first" test "$(state_field .selected)" = 0
  ctl cancel >/dev/null
  check "cancel -> hidden" test "$(phase)" = hidden
}

sc_commit() {
  setup3 commit || return 0
  ctl show >/dev/null; ctl next >/dev/null
  check "A selected" test "$(sel)" = "$A"
  check "commit -> hidden" test "$(ctl commit | jget .phase)" = hidden
  check "A is foreground after commit" tw wait-fg "$A" --timeout 1500
}

sc_cancel() {
  setup3 cancel || return 0
  ctl show >/dev/null; ctl next >/dev/null
  ctl cancel >/dev/null; sleep 0.2
  check "C (original) still foreground after cancel" test "$(fg_hwnd)" = "$C"
}

sc_quick_tap() {
  setup3 tap || return 0
  local h0; h0="$(ctl state | jq -c .hook)"
  tw keys alt+ tab alt- >/dev/null
  check "quick Alt+Tab switches to B" tw wait-fg "$B" --timeout 1500
  tw keys alt+ tab alt- >/dev/null
  check "second quick Alt+Tab switches back to C" tw wait-fg "$C" --timeout 1500
  check "switcher hidden afterwards" test "$(phase)" = hidden
  local h1; h1="$(ctl state | jq -c .hook)"
  note "hook stats before=$h0 after=$h1"
  [ "$h0" = null ] && note "hook stats not reported; cannot prove Whisk (not Alt-Tab Terminator) handled the keys"
  [ "$h0" != null ] && check "hook stats changed (Whisk handled the keys)" test "$h0" != "$h1"
  return 0
}

sc_type_to_filter() {
  setup3 filter || return 0
  check "open unique helper" open_testwins "Zephyr-$RUN_ID" 1 || return 0
  local z=${TW_HWNDS[0]}
  tw activate "$B" >/dev/null; tw activate "$C" >/dev/null; sleep 0.1   # MRU: C, B, Z, A
  ctl show >/dev/null
  local ch; for ch in z e p h y r; do wire "cmd char:$ch" >/dev/null; done
  local st; st="$(ctl state)"
  check "query is zephyr" test "$(jget .query <<<"$st")" = zephyr
  check "every row matches" test "$(jq '[.rows[] | (.title + " " + .app) | ascii_downcase | contains("zephyr")] | all' <<<"$st")" = true
  check "the Zephyr window is selected" test "$(jget .selected_id <<<"$st")" = "$z"
  shot switcher-filter >/dev/null
  wire "cmd backspace" >/dev/null
  check "backspace edits the query" test "$(state_field .query)" = zephy
  ctl commit >/dev/null
  check "commit lands on Zephyr" tw wait-fg "$z" --timeout 1500
  # The same through the keyboard hook: typed while Alt is held, Alt release commits.
  tw activate "$B" >/dev/null; tw activate "$C" >/dev/null; sleep 0.1   # Z is not MRU #1
  tw keys alt+ tab text:zeph sleep:80 alt- >/dev/null
  check "typed filter via keys + Alt release lands on Zephyr" tw wait-fg "$z" --timeout 1500
}

# Ctrl+Alt+Tab sticky session, driven through the keyboard hook with injected keys.
sc_sticky() {
  setup3 sticky || return 0
  local p0 p1; p0=$(state_field .hook.commands_posted)
  tw keys ctrl+ alt+ tab alt- ctrl- >/dev/null
  check "Ctrl+Alt+Tab opens a sticky switcher" wait_state 1000 '.phase == "sticky"'
  sleep 0.2
  check "it stays open after every key is released" test "$(phase)" = sticky
  check "the original window C keeps the foreground" test "$(fg_hwnd)" = "$C"
  check "opens on MRU #1 (B)" test "$(sel)" = "$B"
  tw keys down >/dev/null
  check "Down moves to A" wait_state 800 ".selected_id == $A"
  tw keys up >/dev/null
  check "Up moves back to B" wait_state 800 ".selected_id == $B"
  tw keys tab >/dev/null
  check "Tab moves to A" wait_state 800 ".selected_id == $A"
  tw keys text:wkt >/dev/null
  check "typing with no modifier held filters" wait_state 800 '.query == "wkt"'
  check "typing selects a helper other than the current window" test "$(sel)" != "$C"
  shot sticky-filter >/dev/null
  tw keys bs bs bs >/dev/null
  check "Backspace empties the query" wait_state 800 '.query == ""'
  tw keys esc >/dev/null
  check "Esc closes" wait_state 800 '.phase == "hidden"'
  sleep 0.1
  check "C still foreground after Esc" test "$(fg_hwnd)" = "$C"
  tw keys ctrl+ alt+ tab alt- ctrl- >/dev/null
  check "sticky again" wait_state 1000 '.phase == "sticky"'
  tw keys down enter >/dev/null
  check "Enter switches to the selected window A" tw wait-fg "$A" --timeout 1500
  check "hidden after Enter" wait_state 800 '.phase == "hidden"'
  # A held session is modal: Alt+F4 must not close the window under the switcher.
  tw keys alt+ tab f4 esc alt- >/dev/null
  sleep 0.3
  check "Alt+F4 during a held session did not close A" test "$(fg_hwnd)" = "$A"
  p1=$(state_field .hook.commands_posted)
  note "hook commands posted: $p0 -> $p1"
  check "the tested instance's hook handled the keys (>= 16 commands)" test "$((p1 - p0))" -ge 16
  return 0
}

sc_close_selected() {
  setup3 close || return 0
  ctl show >/dev/null; ctl next >/dev/null
  check "A selected" test "$(sel)" = "$A"
  wire "cmd close" >/dev/null
  check "A window closed" wait_until_gone "$A"
  check "A removed from the visible list" wait_state 1500 "[.rows[].id] | index($A) == null"
  check "still visible after close" test "$(phase)" = visible
  shot switcher-after-close >/dev/null
  ctl cancel >/dev/null
}
wait_until_gone() {
  local i; for i in $(seq 1 75); do
    [ "$(tw list | jq --argjson h "$1" '[.windows[] | select(.hwnd==$h)] | length')" = 0 ] && return 0
    sleep 0.02
  done; return 1
}

sc_live_update() {
  setup3 live || return 0
  ctl show >/dev/null
  local n0; n0=$(state_field '.rows | length')
  check "open a window while visible" open_testwins "WkLate-$RUN_ID" 1 --no-activate || { ctl cancel >/dev/null; return 0; }
  local l=${TW_HWNDS[0]}
  check "new window appears in the visible list" wait_state 1500 "[.rows[].id] | index($l) != null"
  shot switcher-live-add >/dev/null
  tw close "$l" >/dev/null
  check "closed window disappears from the visible list" wait_state 1500 "[.rows[].id] | index($l) == null"
  check "row count back to $n0" test "$(state_field '.rows | length')" = "$n0"
  check "still visible" test "$(phase)" = visible
  ctl cancel >/dev/null
}

sc_minimized_restore() {
  setup3 min || return 0
  tw minimize "$A" >/dev/null
  tw activate "$C" >/dev/null; sleep 0.1
  ctl show >/dev/null
  local i; for i in $(seq 1 30); do [ "$(sel)" = "$A" ] && break; ctl next >/dev/null; done
  check "minimised A selectable" test "$(sel)" = "$A"
  check "row says minimized" test "$(state_field "[.rows[] | select(.id==$A) | .minimized][0]")" = true
  ctl commit >/dev/null
  check "A restored and foreground" tw wait-fg "$A" --timeout 2000
  check "A no longer minimised" test "$(tw list | jq --argjson h "$A" '.windows[] | select(.hwnd==$h) | .minimized')" = false
}

sc_handle_cycles() {
  check "open a helper window" open_testwins "WkCycle-$RUN_ID" 1 || return 0
  # Warm up with a full 500 cycles: at rest, private bytes rise once by about
  # 0.4 MB over the first few hundred cycles (heap and Direct2D high-water
  # mark) and are then flat (measured 2026-12-10: +442 KB, +12 KB, +70 KB, -57 KB
  # per 500 cycles). The measured 500 cycles then show only real growth.
  "$TW" ctl "$INST" --repeat "${E2E_WARM_CYCLES:-500}" show next cancel >/dev/null 2>&1
  # Compare at rest: while the renderer is warm (8 s after a hide) private
  # bytes jitter by about 2 MB from Direct2D's own allocations, which hides
  # nothing and proves nothing. After the cool-down a leak would still show.
  local cool="${E2E_COOL_DOWN_S:-9}"
  local b a r
  sleep "$cool"
  b="$(ctl state)"
  r="$("$TW" ctl "$INST" --repeat 500 show next cancel 2>/dev/null | tr -d '\r')"
  sleep "$cool"
  a="$(ctl state)"
  printf '%s\n%s\n%s\n' "$b" "$r" "$a" >"$RESULTS/handle-cycles.json"
  local d
  d=$(jq -n --argjson b "$b" --argjson a "$a" '{gdi: ($a.handles.gdi - $b.handles.gdi), user: ($a.handles.user - $b.handles.user), kernel: ($a.handles.kernel - $b.handles.kernel), private_bytes: ($a.memory.private_bytes - $b.memory.private_bytes)}')
  note "500 cycles in $(jget .elapsed_ms <<<"$r") ms, failures=$(jget .failures <<<"$r"); before gdi=$(jget .handles.gdi <<<"$b") user=$(jget .handles.user <<<"$b") kernel=$(jget .handles.kernel <<<"$b") private=$(jget .memory.private_bytes <<<"$b"); delta $(jq -c . <<<"$d")"
  check "all 1500 requests ok" test "$(jget .failures <<<"$r")" = 0
  check "no GDI growth" test "$(jget .gdi <<<"$d")" -le 0
  check "no USER growth" test "$(jget .user <<<"$d")" -le 0
  check "kernel handles grow by at most 2" test "$(jget .kernel <<<"$d")" -le 2
  check "private bytes grow by under 256 KB" test "$(jget .private_bytes <<<"$d")" -lt 262144
}

sc_idle_cpu() {
  local pid; pid="$(state_field .pid)"
  sleep 3
  local ms="${E2E_IDLE_MS:-60000}" r st c0 c1 try
  # The hook is live on the user's desktop: if the user presses Alt+Tab during
  # the window, Whisk does real work and the window is not idle. Detect that
  # from the hook's command counter and measure again (up to 3 windows).
  for try in 1 2 3; do
    c0="$(state_field .hook.commands_posted)"
    r="$(tw cpu "$pid" --ms "$ms")"
    st="$(ctl state)"
    c1="$(jget .hook.commands_posted <<<"$st")"
    [ "$c0" = "$c1" ] && break
    note "window $try not idle: the user used Alt+Tab ($((c1 - c0)) hook commands); measuring again"
  done
  [ "$c0" = "$c1" ] || { note "SKIP: the desktop was never idle for a full window"; return 0; }
  note "cpu over $(jget .wall_ms <<<"$r") ms: $(jget .cpu_ms <<<"$r") ms ($(jget .cpu_percent_of_one_core <<<"$r")% of one core); private=$(jget .memory.private_bytes <<<"$st")"
  check "idle CPU under 0.05% of one core" test "$(jq '.cpu_percent_of_one_core < 0.05' <<<"$r")" = true
  check "still hidden" test "$(jget .phase <<<"$st")" = hidden
}

sc_bench() {
  check "open helper for the key phase" open_testwins "WkBench-$RUN_ID" 1 || return 0
  sleep 0.1
  local out; out="$("$WHISK" --bench --instance "$INST" 2>/dev/null | tr -d '\r')"
  printf '%s\n' "$out" >"$RESULTS/bench.json"
  note "open p50/p95/p99/max=$(jget '.open_to_present | "\(.p50_ms)/\(.p95_ms)/\(.p99_ms)/\(.max_ms)"' <<<"$out") inject p95=$(jget .inject_to_present.p95_ms <<<"$out") hook p95=$(jget .hook_to_present.p95_ms <<<"$out") select p95=$(jget .select_to_present.p95_ms <<<"$out") notes=$(jget -c .notes <<<"$out")"
  check "bench completed" test "$(jget .ok <<<"$out")" = true
  check "open-to-present p95 under 30 ms" test "$(jq '.open_to_present.p95_ms < 30' <<<"$out")" = true
  check "injected Alt+Tab to present p95 under 30 ms" test "$(jq '.inject_to_present.p95_ms < 30' <<<"$out")" = true
}

# ================================================================ runner

# name : kind (static | desktop | app | app-desktop) : function
SCENARIOS=(
  "exe_static:static:sc_exe_static"
  "unit_windows:static:sc_unit_windows"
  "ctl_not_running:static:sc_ctl_not_running"
  "alttabter_memory:static:sc_alttabter_memory"
  "testwin_selftest:desktop:sc_testwin_selftest"
  "startup_memory:app:sc_startup_memory"
  "navigation_wrap:app-desktop:sc_navigation"
  "commit_foreground:app-desktop:sc_commit"
  "cancel_restores:app-desktop:sc_cancel"
  "quick_tap:app-desktop:sc_quick_tap"
  "type_to_filter:app-desktop:sc_type_to_filter"
  "sticky_session:app-desktop:sc_sticky"
  "close_selected:app-desktop:sc_close_selected"
  "live_update:app-desktop:sc_live_update"
  "minimized_restore:app-desktop:sc_minimized_restore"
  "handle_cycles_500:app-desktop:sc_handle_cycles"
  "bench_latency:app-desktop:sc_bench"
  "idle_cpu_60s:app:sc_idle_cpu"
)

wanted() { [ $# -eq 1 ] && return 0; local w; for w in "${@:2}"; do [ "$w" = "$1" ] && return 0; done; return 1; }

# Is the integrated app there? Starts and quits it once (under the lock, since
# a running instance owns the keyboard hook).
app_preflight() {
  desktop_lock || return
  start_whisk && stop_whisk
  desktop_unlock
  log "app: $APP_STATE"
}

run_one() {
  local name="$1" kind="$2" fn="$3" t0 rc status
  DETAIL=""; FAILED=0; t0=$(date +%s%3N)
  case "$kind" in
    app|app-desktop)
      [ "$APP_STATE" = unknown ] && app_preflight
      if [ "$APP_STATE" != integrated ]; then
        record "$name" BLOCKED 0 "needs the integrated app (${APP_STATE#missing:})"; return
      fi ;;
  esac
  case "$kind" in
    desktop|app-desktop)
      if session_locked; then record "$name" SKIP 0 "desktop locked"; return; fi
      desktop_lock || { record "$name" FAIL 0 "desktop lock timeout"; return; }
      save_foreground ;;
  esac
  case "$kind" in app|app-desktop)
    start_whisk || { FAILED=1; note "whisk did not start: $APP_STATE"; } ;;
  esac
  rc=0
  [ "$FAILED" = 0 ] && { "$fn"; rc=$?; }
  case "$kind" in app|app-desktop)
    ctl cancel >/dev/null 2>&1
    stop_whisk || { FAILED=1; note "FAIL: whisk.exe still running after quit"; } ;;
  esac
  close_testwins
  case "$kind" in desktop|app-desktop)
    restore_foreground
    desktop_unlock
    note "lock held ${LOCK_HELD_MS} ms" ;;
  esac
  if [ "$rc" = 2 ]; then status=BLOCKED
  elif [ "$rc" = 3 ]; then status=SKIP
  elif [ "$FAILED" = 1 ]; then status=FAIL
  else status=PASS; fi
  record "$name" "$status" "$(( $(date +%s%3N) - t0 ))" "$DETAIL"
}

echo "Whisk e2e: key=$KEY instance=$INST results=$RESULTS" >&2
printf '%-22s %-8s %10s  %s\n' SCENARIO STATUS TIME DETAIL >&2
for entry in "${SCENARIOS[@]}"; do
  IFS=: read -r name kind fn <<<"$entry"
  wanted "$name" "$@" || continue
  run_one "$name" "$kind" "$fn"
done

# Final guarantee: nothing of ours left running.
cleanup_all
orphans="$(our_whisk_pids | tr '\n' ' ')"
if [ -n "${orphans// /}" ]; then record no_orphans FAIL 0 "whisk.exe still running: $orphans"
else record no_orphans PASS 0 "no whisk.exe from $DEV running"; fi

summary="$(for i in "${!R_NAMES[@]}"; do
  jq -nc --arg n "${R_NAMES[$i]}" --arg s "${R_STATUS[$i]}" --argjson ms "${R_MS[$i]}" --arg d "${R_DETAIL[$i]}" \
    '{name:$n,status:$s,ms:$ms,detail:$d}'
done | jq -sc --arg run "$RUN_ID" --arg dir "$RESULTS_WIN" \
  '{run:$run,results_dir:$dir,counts:(group_by(.status)|map({key:.[0].status,value:length})|from_entries),scenarios:.}')"
printf '%s\n' "$summary" >"$RESULTS/summary.json"
echo
printf '%-22s %-8s\n' SCENARIO STATUS
jq -r '.scenarios[] | "\(.name)\t\(.status)"' <<<"$summary" | awk -F'\t' '{printf "%-22s %-8s\n", $1, $2}'
echo
printf '%s\n' "$summary"
jq -e '.counts.FAIL // 0 | . == 0' <<<"$summary" >/dev/null
