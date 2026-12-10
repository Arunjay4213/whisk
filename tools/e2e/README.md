# End-to-end tests

Owner: testkit.
Scripts here drive a deployed `whisk.exe` on the Windows machine (from WSL) through the control pipe and `whisk-testwin.exe`, under the desktop lock.

## Run

```
# on the Linux build host: build both exes (and optionally the Windows unit-test exe)
tools/build.sh && cargo test -p whisk --no-run
# on the Windows machine, in WSL, from a checkout of this repo
# (WHISK_BUILD_HOST = ssh name of the build host; the dev folder is %LOCALAPPDATA%\Whisk\dev\<key>)
WHISK_BUILD_HOST=<host> bash tools/deploy.sh <key> projects/whisk-wt/<key>
WHISK_KEY=<key> bash tools/e2e/run.sh              # all scenarios
WHISK_KEY=<key> bash tools/e2e/run.sh quick_tap     # just some
```

The run prints a table to stderr and a JSON summary to stdout; both, plus screenshots, `bench.json` and `handle-cycles.json`, land in `%LOCALAPPDATA%\Whisk\dev\<key>\results\<run>\`.
Exit code 0 means nothing FAILed.
Statuses: PASS, FAIL, BLOCKED (needs the integrated app), SKIP (desktop locked or not applicable).

## Safety

- Every Whisk started uses `--instance $WHISK_INSTANCE` (default: the key) and `--config <dev folder>\e2e-config.toml`, so the user's own config file is never created, read or edited, is quit on every exit path, and the run ends with a process-list check (`no_orphans`).
- Tests only switch to, minimise or close windows of their own `whisk-testwin` helpers; helpers are closed by pid, so parallel testers are never touched; `whisk-testwin close` refuses any window not of class `WhiskTestWin`.
- The foreground window from before each desktop scenario is restored afterwards.
- `flock /tmp/whisk-desktop.lock` is held only while a scenario shows windows, injects keys or takes screenshots (each well under 90 s); the table reports how long.

## Scenarios

| Name | Needs | Asserts |
|---|---|---|
| exe_static | - | both exes PE machine 0xAA64, whisk.exe < 1.5 MB, `--version` |
| unit_windows | - | `whisk-unittests.exe` (ctl pipe round trip with a fake UI thread, probe, stats) passes on real Windows |
| ctl_not_running | - | `ctl` to an absent instance exits 3 with `{"ok":false}` |
| alttabter_memory | - | records Alt-Tab Terminator private bytes, working set, handles (comparison only) |
| testwin_selftest | desktop | helper opens, orders, activates, minimises, closes its windows; refuses foreign windows; screenshot |
| startup_memory | app | hidden at start, idle private bytes < 15 MB (warns above 10 MB) |
| navigation_wrap | app, desktop | opens on MRU #1, next/prev, wraparound both ways, cancel hides |
| commit_foreground | app, desktop | commit makes the selected helper the real foreground window |
| cancel_restores | app, desktop | cancel leaves the original foreground window |
| quick_tap | app, desktop | injected Alt+Tab tap toggles between the two most recent windows; hook stats change |
| type_to_filter | app, desktop | `cmd char:` filter, every row matches, selection, backspace, commit; then the same typed through the hook with Alt held |
| sticky_session | app, desktop | Ctrl+Alt+Tab (injected keys) opens a sticky switcher that stays open with no key held; Down/Up/Tab move, typing filters and skips the current window, Backspace edits, Esc closes without switching, Enter switches; Alt+F4 in a held session does not close the window underneath; the tested instance's hook posted every command |
| close_selected | app, desktop | `cmd close` closes the selected helper, list updates while visible |
| live_update | app, desktop | a window opened / closed while visible appears / disappears |
| minimized_restore | app, desktop | a minimised helper is listed as minimised and restored on commit |
| handle_cycles_500 | app, desktop | 500 show/next/cancel cycles: no GDI/USER growth, kernel <= +2, private bytes < +256 KB |
| bench_latency | app, desktop | `whisk.exe --bench`: open-to-present and injected-key-to-present p95 < 30 ms |
| idle_cpu_60s | app | under 0.05% of one core over 60 s while hidden |
| no_orphans | - | no whisk.exe from the dev folder is left running |

## Helpers

`whisk-testwin.exe` subcommands: `open`, `list`, `fg`, `wait-fg`, `activate`, `close`, `minimize`, `keys`, `procs`, `cpu`, `shot`, `ctl` (raw pipe request, `--repeat N` for loops).
See the module docs in `crates/whisk-testwin/src/main.rs`.
