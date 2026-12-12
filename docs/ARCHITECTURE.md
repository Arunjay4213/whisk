# Whisk architecture

Whisk is a native ARM64 Alt+Tab replacement for Windows 11, written in Rust.
The layout is a list of open windows on the left and one large live preview of the selected window on the right.

This document is the contract between module owners.
Change a frozen contract only by requesting it in your report; the integrator applies it on main.

## Priorities and targets

Priorities, in order:

1. Never break or delay the keyboard.
2. Appear instantly.
3. Look excellent.
4. Use tiny memory.

| Target | Value |
|---|---|
| Alt+Tab keypress to switcher visible, p95 | under 30 ms (stretch 16 ms) |
| Idle private memory | under 10 MB (hard ceiling 15 MB) |
| Idle CPU | 0% (no polling timers while hidden) |
| Exe size | under 1.5 MB (foundation build: 215 KB) |
| GDI/USER handles over 500 open/close cycles | no growth |
| Architecture | native ARM64, PE machine 0xAA64, no emulation |

## Threads

1. **Hook thread** owns the `WH_KEYBOARD_LL` hook and a message pump, runs at `THREAD_PRIORITY_TIME_CRITICAL`, runs `whisk_core::keyfilter::KeyFilter`, and posts Commands to the UI thread with `PostMessageW`.
   The hook callback never allocates, never locks a contended mutex, never does I/O and never calls anything that can block.
   If the UI thread hangs, posts queue up and the keyboard keeps working.
2. **UI thread** owns a message-only router window, the switcher window, the `Switcher` state machine, rendering, the DWM thumbnail, activation, the tray icon, and the out-of-context WinEvent hooks that keep the window cache current.
3. **Worker thread** does icon extraction and anything slow, and posts results back to the UI thread.
4. **App scan thread** (`whisk-apps`, short-lived, `crates/whisk/src/apps.rs`) enumerates the shell's Apps folder (`FOLDERID_AppsFolder`, `IShellItem` / `IEnumShellItems`) in a COM STA, sends names and parsing names over a channel and posts `WM_WHISK_APPS_READY` (`WM_APP + 9`). It runs at start and when the switcher opens with an index older than 5 minutes (after the show; opening never scans).
5. **Launch thread** (`whisk-launch`, short-lived) runs `ShellExecuteExW` on `shell:AppsFolder\<parsing name>` (default verb, never elevation), after the UI thread injected an empty tagged mouse input and called `AllowSetForegroundWindow` so the new app may take the foreground.

All cross-thread messages are defined in `crates/whisk/src/msg.rs` and always go through `PostMessageW` to the router window, never `SendMessage`.

Showing the switcher does no enumeration work.
The window list is kept current in the background by WinEvent hooks, the window is created once and stays hidden, and icons are loaded on the worker and cached.
The live preview is the DWM thumbnail API (`DwmRegisterThumbnail`); Whisk never captures or stores window images.

## Workspace

| Crate | What | Rules |
|---|---|---|
| `crates/whisk-core` | Pure logic: model, commands, key filter, switcher state machine, view model, search, layout, config | `#![forbid(unsafe_code)]`, no OS dependencies, no external crates, unit-tested natively on the Linux build host |
| `crates/whisk` | The Windows binary on the `windows` crate (0.101.0, pinned), no GUI framework | `unsafe` only at FFI boundaries, every block with a `// SAFETY:` comment |
| `crates/whisk-testwin` | Test-window helper exe for end-to-end tests | testkit owns it |

State is explicit everywhere: named enum states and named transitions, never combinations of flags or sentinel values.

## Contracts in whisk-core

- `model`: `WindowId(u64)` (an HWND value); `WindowInfo { id, title, app_name, app_key, pid, minimized }`.
  Window lists are always MRU order: index 0 is the foreground window, index 1 is the quick-tap target.
- `command`: `Command` = `Open { reverse }`, `Next`, `Prev`, `First`, `Last`, `Commit`, `Cancel`, `CloseSelected`, `SameAppNext`, `Char(char)`, `Backspace`, `Hover(usize)`, `Click(usize)`, `WindowsChanged`, `ShowDelayElapsed`.
  `Command::encode()` packs a command into (WPARAM, LPARAM) without allocating; `Command::decode()` reverses it.
- `keyfilter`: `KeyFilter` (states `FilterState::Idle`, `FilterState::Session` (held, Alt+Tab) and `FilterState::Sticky` (Ctrl+Alt+Tab)) is fed `KeyEvent { vk, direction, source }` and returns `KeyVerdict { swallow, command }`.
  Alt+Tab opens a held session (Shift reverses; Win held means pass through).
  Ctrl+Alt+Tab opens a sticky session that stays open after every key is released; Enter switches, Esc cancels, a click on a row switches and a click outside the panel cancels. AltGr (synthetic left Ctrl + right Alt) never opens it.
  While a session is open: Tab/Shift+Tab, arrows, Home/End, PageUp/PageDown, Enter, Esc, Delete or the close key (Q, held sessions only; in a sticky session Q is a letter), backtick (same app), Backspace and printable characters are swallowed and become Commands.
  The session is modal for the keyboard: every other key is swallowed too (so Alt+F4 never closes the window under the switcher), except system keys (Print Screen, volume, media, launch, Sleep), Win chords, and in a sticky session Ctrl chords that are not switcher keys.
  Releasing Alt commits a held session.
  Modifier events are never swallowed, and a key-up is swallowed exactly when its key-down was, so no modifier or key can be left logically stuck.
  `KeySource::OwnInjection` (Whisk's own `SendInput`, tagged with `OWN_INJECTION_TAG` in `dwExtraInfo`) always passes and never changes state.
  Other injected input is accepted by default (`InjectedPolicy::Accept`) so remappers and e2e tests work.
  `KeyFilter::resync_keys(is_down)` recovers if the OS dropped events (hook timeout, secure desktop, elevated foreground window); `reset(is_down)` starts over from the real key state. Both record only side-specific modifier codes (`SIDE_MODIFIERS`), because the hook never delivers a release for a generic code.
  Every key is in one of three named states, `HeldKey::{Released, DownPassed, DownSwallowed}`, kept in two fixed 256-bit sets (no allocation).
  A key's first down decides its class; its auto-repeats and its up keep that class.
  Commit, Cancel and CloseSelected never repeat (holding Q closes one window); Tab, arrows, Backspace and characters do.
  Additions: `MENU_MASK_VK` (0xE8) and `KeyVerdict::needs_menu_mask()` (the hook thread injects vkE8 when a session opens so the Alt release never opens an app's menu bar), `resync_keys(is_down)`, `end_session()` (the UI ended a session by itself), `reset(mods)` (session lock, hung-UI bypass; returns Cancel if a session was open), `held()`, `all_released()`, `config()`, `set_config()`.
  **Close key decision:** Q closes by default as specified, which means Q cannot be typed into the filter; `close_key = "delete"` in config frees Q for typing.
  Type-to-filter characters are mapped with a US layout table (`printable_char`); other text keys are swallowed but produce no command.
- `switcher`: `Switcher` with `Phase::{Hidden, Pending, Visible, Sticky}`, fed `handle(Command, &[WindowInfo])`, returns `Vec<Effect>`.
  The transition table is in the module docs.
  A quick Alt+Tab tap switches to the previous window even if the UI never became visible.
- `Effect`: `Show`, `Hide`, `Redraw`, `SetPreview(Option<WindowId>)`, `Activate(WindowId)`, `Close(WindowId)`, `StartShowTimer { delay_ms }`, `Launch(String)` (an Apps folder parsing name; always after Hide). `Effect` is `Clone`, no longer `Copy`, because `Launch` carries a string.
  `Switcher::set_apps(Arc<[AppEntry]>)` hands it the installed apps; a session snapshots them at Open.
- `view`: `ViewModel { rows, selected: Option<usize>, query, scroll, total, window_rows }`; `Row { kind, title, app_name, app_key, title_matches, app_matches }` (byte ranges), where `kind` is `RowKind::Window { id, minimized }` or `RowKind::App { parsing_name }` (a launch row: title empty, `app_key` = `shell:AppsFolder\<parsing name>`, also its icon key).
  Rows are every matching window first, then (only while the query is not empty and `launch_apps` is on) matching installed apps that have no open window.
- `search`: `rank(query, &[WindowInfo]) -> Vec<Match>`; case-insensitive, substring above fuzzy, word starts above mid-word, stable on ties.
  Addition: `rank_apps(query, &[AppEntry]) -> Vec<Match>` scores app names with the same tiers but is stricter: every token must be a substring of the name or a fuzzy match whose every hit is on a word start ("vsc" finds Visual Studio Code, "pai" does not find Performance Monitor); an empty query returns nothing.
  The switcher shows at most `apps::MAX_LAUNCH_ROWS` (6) launch rows, the best scoring ones.
- `apps`: `AppEntry { name, parsing_name, exe_path }`; `is_running(app, windows)` (parsing name equals a window's app key, an AUMID, or the shortcut's exe path equals it, case-insensitive); `is_launchable` drops uninstallers, documents, links and non-program paths.
  The index is `AppIndex::{Empty, Scanning { serving, then: AfterScan::{Done, Rescan} }, Ready { apps, scanned_at_ms }}` with the named steps `begin_scan` and `scan_finished`; a search during a rescan uses the previous list.
  It stores names, parsing names and exe paths only (185 apps on the target laptop); icons for launch rows are requested lazily for the rows on screen and share the icon cache's 64-entry LRU bound.
- `layout`: `compute(&LayoutInput) -> Layout` from (work area, DPI scale, row count, scroll, preview source size, metrics) to the window, list, search field, row rects, preview area and the aspect-fitted preview; `scroll_to_show` and `aspect_fit` helpers are implemented.
- `config`: `Config` with defaults; `parse(text) -> (Config, Vec<ConfigWarning>)` never fails.
  `parse_onto(text, last_good)` is what reloads use: a missing key gets its default, a key with a bad value keeps its last good value, so a typo while editing never silently resets a setting.
  `monitor` defaults to `foreground` (the monitor of the active window), as the brief asks.
  `Config::switcher_config()`, `key_filter_config()` and `layout_metrics()` feed the switcher, the hook thread and the layout.
  Keys: `show_delay_ms`, `theme` (glass/auto/dark/light, default glass), `monitor` (cursor/foreground/primary), `list_width`, `row_height`, `max_rows`, `size_percent` (50 to 200, multiplies the DPI scale so everything grows together), `text_percent` (60 to 160, font sizes only), `animation`, `close_key` (q/delete), `same_app_key` (backtick or `vk:0xNN`), `launch_apps` (true by default: list installed apps without a window while typing).
  No TOML crate: a flat subset parser lives in core to keep the exe small.

Additions the foundation made beyond the original brief, and why:

- `Command::ShowDelayElapsed` and `Effect::StartShowTimer` make the Pending phase's timer explicit instead of hidden in the app.
- `Row.app_key` lets the renderer look up icons without a second map.
- `KeySource` replaces a bare injected flag so Whisk's own injected keys can never feed back into the filter.

## Module ownership

| Owner key | Files |
|---|---|
| integrator | `crates/whisk/src/main.rs`, `app.rs`, `msg.rs`, `apps.rs` |
| core | `crates/whisk-core/src/{keyfilter,switcher,view,search,apps}.rs`, `crates/whisk-core/tests/` |
| input | `hook.rs`, `activate.rs`, `crates/whisk/examples/input_e2e.rs` |
| winlist | `winlist.rs`, `winevents.rs` |
| icons | `icons.rs`, `icons/pixels.rs` |
| ui | `crates/whisk/src/ui/`, `crates/whisk-core/src/layout.rs` |
| shell | `crates/whisk/src/shell/`, `build.rs`, `whisk.manifest`, `crates/whisk-core/src/config.rs`, `tools/install.ps1`, `tools/make_icon.py` |
| testkit | `ctl.rs`, `bench.rs`, `crates/whisk-testwin/`, `tools/e2e/` |
| foundation (frozen) | `Cargo.toml`, `.cargo/config.toml`, `msg.rs`, `crates/whisk-core/src/model.rs`, `command.rs`, `lib.rs` |

Merge decisions (integration, 2026-12-10): where two owners changed the same core file, `keyfilter.rs`, `switcher.rs` and `search.rs` come from core (input's `reset` was re-added on top), `config.rs` from shell (core's `switcher_config` added), and `layout.rs` from ui, because the renderer is built on its caption strip, `dip` constants and `preview_box`.
No `unimplemented!` stub is left. Modules that expose diagnostics or test entry points carry `#[allow(dead_code)]` on their `mod` line in `main.rs`; the rest of the binary is warning-free under clippy.
If you need a new `windows` crate feature, add it to `crates/whisk/Cargo.toml` and mention it in your report (the integrator resolves merge conflicts there).

## Command line

```
whisk.exe [--instance NAME]                         run the switcher
whisk.exe ctl <show|next|prev|commit|cancel|quit|state> [--instance NAME]
whisk.exe --demo [--instance NAME] [--exit-after MS]  the real app without hook or tray; opens at once
whisk.exe --dump-windows                            print the window list as JSON
whisk.exe --dump-icons DIR                          write every open app's icons, a contact sheet and an index to DIR
whisk.exe --bench [--instance NAME]                 run the latency benchmark, print JSON
whisk.exe --version
```

`--instance` namespaces the single-instance mutex (`Local\Whisk-<instance>`), the control pipe (`\\.\pipe\whisk-<instance>`) and the log file (`%LOCALAPPDATA%\Whisk\logs\<instance>.log`).
`--exit-after MS` makes any long-running mode exit by itself (tests).
`--demo` runs the real pipeline (window cache, icons, switcher, control pipe) without the keyboard hook and tray, opens the switcher at once, and exits when the session ends or after `--exit-after` (default 5000 ms).
With `WHISK_UI_DEMO=1` it runs the ui owner's rendering harness instead (`ui/demo.rs`, knobs documented there).
`ctl` also accepts `cmd <command>` (`char:X`, `close`, `first`, `last`, `same-app`, `backspace`, `hover:N`, `click:N`, `open-reverse`, `windows-changed`), `ping` and `probe ...` (see `ctl.rs`).
The exe uses the GUI subsystem (no console flash); CLI modes attach to the parent console when there is no stdout (`shell/console.rs`).

## Toolchain

Whisk is cross-compiled on a Linux arm64 build host, reached over ssh (its ssh name is `$WHISK_BUILD_HOST` in the scripts), for `aarch64-pc-windows-msvc`.

- Linker: `rust-lld` (ships with rustup) in its lld-link flavour; set in `.cargo/config.toml`. It finds the import libraries through `LIB`, set by `tools/xwin-env.sh` (`$XWIN_DIR`, default `~/.local/share/xwin`), so no path in the repo depends on the user name.
- Windows SDK and MSVC CRT: downloaded and unpacked by `xwin 0.10.0` (prebuilt, `~/.local/bin/xwin`) into `~/.local/share/xwin` with `xwin --accept-license --arch aarch64 splat --output ~/.local/share/xwin`.
- CRT: statically linked (`+crt-static`), so the exe needs no VC++ redistributable.
- Resources: lld-link cannot embed a manifest without `mt.exe`, but it accepts `.res` files, so `crates/whisk/build.rs` writes the `.res` binary format directly (manifest now; icon and version info next, owner shell).
  The manifest sets per-monitor-v2 DPI awareness, `asInvoker` (never a UAC prompt) and the UTF-8 code page.
- Why this route: it is the first choice from the brief and it worked first time; it produces true MSVC-ABI binaries with no C compiler, no Wine and no MinGW runtime.
  `cargo-xwin` was not needed because no crate compiles C code.
- sccache 0.21.0 (prebuilt, `~/.local/bin/sccache`) is used by `tools/build.sh` with `SCCACHE_DIR=~/.cache/sccache-whisk`, so parallel worktrees share compiled dependencies (the `windows` crate is the only heavy one).

## Commands

Inner loop on the build host (seconds):

```
export PATH=$HOME/.cargo/bin:$HOME/.local/bin:$PATH
cd <your worktree>
cargo tcore                      # whisk-core unit tests, native Linux
cargo ccore                      # check whisk-core only
cargo check -p whisk             # check the Windows binary (target from .cargo/config.toml)
cargo clippy -p whisk            # lints, including undocumented unsafe blocks
```

Build on the build host (about 45 s cold, faster with sccache warm):

```
tools/build.sh            # release; prints path, PE machine (must be 0xaa64) and size
tools/build.sh dev        # debug build
```

Deploy on the Windows machine (in WSL), from a checkout of this repo:

```
WHISK_BUILD_HOST=<ssh name of the build host> bash tools/deploy.sh <key> projects/whisk-wt/<key>
# -> %LOCALAPPDATA%\Whisk\dev\<key>\whisk.exe (+ whisk-testwin.exe); WHISK_DEV_DIR overrides the folder
```

Run on the Windows machine:

```
. tools/devpaths.sh; d="$(whisk_dev_root)/<key>"
"$d/whisk.exe" --version
flock -w 900 /tmp/whisk-desktop.lock "$d/whisk.exe" --demo --instance <key>
```

Desktop rules for every GUI test: hold `flock -w 900 /tmp/whisk-desktop.lock` for under 90 s, use `--instance <key>`, touch only windows you or `whisk-testwin` created, restore the previous foreground window, end with quit and verify by process list that no `whisk.exe` you started is alive.

## Worktree convention

Owners work in `~/projects/whisk-wt/<key>` on the build host, on branch `mod/<key>` created from `main`:

```
cd ~/projects/whisk && git worktree add ../whisk-wt/<key> -b mod/<key> main
```

Each worktree has its own `target/`; sccache shares dependency builds between them.
Commits are small, with plain messages and no attribution or co-author lines, using the repo's configured identity.
There is no remote; never push.

## Verified by the foundation (2026-12-10)

- `cargo tcore`: 18 tests pass (command encoding, key filter, layout helpers).
- `tools/build.sh`: release `whisk.exe` is 215,552 bytes, PE machine 0xAA64, manifest embedded.
- On the laptop: `whisk.exe --version` prints `whisk 0.1.0 (aarch64)` in 55 ms; bad arguments exit 2 with usage.
- `--demo --instance foundation` showed a 525x147 px (420x118 DIP at 125%) borderless rounded dark window centred on screen, exited by itself with code 0 after 2.1 s, and no `whisk.exe` was left running.

## UI rendering decision (owner ui, measured 2026-12-10)

Measured on the target laptop (Snapdragon X Elite, Windows 11 ARM64, 2560x1440 at 125%), release build, switcher window 1620x783 px.
Private bytes come from `GetProcessMemoryInfo(PrivateUsage)` and times from `QueryPerformanceCounter`, using the `ui::demo` harness with real desktop windows.

| Path | Extra private memory | Time |
|---|---|---|
| Chosen: software `ID2D1DCRenderTarget`, banded into a <=1 MB DIB, `BitBlt` to the window | +0.0 MB at create (Direct2D loaded lazily), +12.2 MB peak while shown (first show), 6.6 MB for the whole demo process 8.7 s after hide | cold first show 21.9 ms, warm show 12.1-12.7 ms; selection change p50 5.2 ms, p95 6.5 ms (35 changes, 2 damage rects, 8% of the window) |
| Rejected: hardware Direct3D 11 device + Direct2D device context | +23.8 MB | 15.1 ms device creation before the first frame |
| Rejected: DC render target bound straight to the window DC | about the same memory | warm show 33 ms, selection change p50 9.5 ms (it reads the redirection surface back on every bind) |
| Rejected: one full-window DIB | +5 MB more while shown | same speed as the chosen path |

Findings that shaped the design:

- The first Direct2D software draw commits about 8 MB (rasteriser and glyph caches) that stays until the factory is released.
  Releasing only the render target gives nothing back.
  So the renderer lives in `RendererSlot::{Cold, Warm}`: it is created on the first show and released by a one-shot timer 8 s after hide (`RENDERER_KEEP_MS`).
  Idle memory after the cool-down drops from 11.1 MB to 4.7 MB (no icons) or 6.6 MB (with demo icons and window list) for the whole demo process.
- The redirection surface of the window is not charged to our private bytes (`SetWindowPos` to 1620x783 added 8 KB).
- Selection changes repaint only damaged rectangles: the two rows, the preview caption, and the thin strips around the thumbnail when its frame moves.
  Neighbouring rows merge into one band.
- The DWM system backdrop (`DWMSBT_TRANSIENTWINDOW`) never showed: the switcher never activates, so DWM draws its inactive fallback colour (measured (43,43,43) over a white page and over a red window alike); forcing `WM_NCACTIVATE(TRUE)` did not change that.
  Replaced in round 1 by the glass material below.

## Glass look (owner ui, round 1, measured 2026-12-10)

`theme = "glass"` is the default (`auto`, `dark` and `light` are the solid panels).
Screenshots of every case below are in `%LOCALAPPDATA%\Whisk\dev\fix-ui\shots\` (`glass_*.png`, experiments in `experiments\`).

- **Blur:** the composition accent (`SetWindowCompositionAttribute`, `ACCENT_ENABLE_ACRYLICBLURBEHIND`) blurs what is behind the window whether or not the window is active, in DWM's process, at no cost to ours.
  With `ACCENT_FLAG_GRADIENT` (2) the blur layer came out almost black for every gradient alpha from 0x01 to 0x30 (a 40 % dark tint over a white page gave (26,27,30)); with flags 0 the blurred page shows as it is ((94,95,98) under the same tint), so flags are 0 and the accent adds no tint of its own.
  Our premultiplied pixels do all the tinting: a thin tint over the whole panel, a denser nested surface under the list and the preview card, a top sheen (gradient), a 1 px edge highlight brightest at the top-left, and a 1 px outer outline.
  Text on the list surface, measured over a white page: title 6.2:1, app name 4.7:1, hint text 3.6:1; on the selected pill 5.1 / 4.0 / 3.1:1; over the red and dark backdrops all above 5.8:1.
  Text on glass gets a 1 px shadow.
  Backdrop text cannot be read through the panel.
- **Fallback:** `Material::{Glass, Solid}`; glass becomes solid when transparency effects are off, high contrast is on, battery saver is on (re-checked on `WM_POWERBROADCAST` and `WM_SETTINGCHANGE`), or the accent call fails.
- **Corners:** a 20 DIP panel radius was tried with a window region (`SetWindowRgn`) plus our own anti-aliased edge.
  The accent blur ignores the region and fills the full window rectangle, so every corner showed a square patch of blurred backdrop outside the rounded shape (`experiments\r_busy.png`).
  So the panel uses DWM's rounded corners (`DWMWCP_ROUND`, 8 DIP), which clip the blur too and add DWM's shadow, and the radii follow one scale: panel 8, nested surfaces 6, controls, selection pill and live preview 4.
- **Rounded live preview:** a DWM thumbnail is a rectangle composed above the window's own pixels, so painted corner masks are invisible and a region would alias.
  The thumbnail is registered on an owned popup (the preview host) exactly over the thumbnail rectangle with `DWMWCP_ROUNDSMALL`; DWM clips the window, thumbnail included, with anti-aliased rounded corners and draws a 1 px border in our colour.
  Cost: one window (+2 USER objects, 0 GDI), no pixel memory in our process (private bytes before and after creating the hidden switcher and host: +53 KB, the same as before the host existed); placing it adds about 1.2 ms to a show.
  The composition-visual route (DirectComposition with a rounded clip) would need the undocumented shared-thumbnail visual and a composition device, and was not tried.
- **No refraction:** bending the backdrop like real glass needs the screen captured through the GPU, which would break the memory target, so it is not done; the look is a strong blur with a light tint, sheen and edge light.
- **Layout:** the list drives the height (sized for the unfiltered count, so filtering never resizes the panel), with a 360 DIP minimum and a key-hint footer; the preview width follows the height; caption and thumbnail are centred as one block.
- **Renderer lifetime:** the render target, band buffer and icon bitmaps stay alive until the cool-down timer, which also shrinks the window to 1x1; `PerfStats::show_stages_us` splits a show into layout, `SetWindowPos`, render, preview host and uncloak (first show in the harness: 6 us, 1.8 ms, 24.0 ms, 1.2 ms, 0.1 ms).

Measured on the target laptop, interleaved with the main build (c9034c1) under the same conditions, real app, 6 to 7 windows: private bytes at rest 10 s after a show 12.7 MB (main 13.5 MB, two runs each); idle before any show 9.8 to 10.6 MB (main 11.1 MB); `ctl show` to frame presented p50 17.0 ms in both; harness selection repaint p50 7.2 ms (main 11.2 ms; the laptop was busier than in the measurements above, main measured 2.1 ms then).

## Integration (integrator, 2026-12-10)

### Messages

All ids are in `msg.rs`.
Reserved ranges: `WM_APP + 1..=7` (foundation), `WM_APP + 0x20..=0x2F` shell (`WM_WHISK_SHELL` +0x20 to the router, `WM_WHISK_CONFIG_DIRTY` +0x21 to the shell window), `WM_APP + 0x40..=0x4F` private thread messages of the hook thread (session opened, set config, end session).
WinEvent ids `0x7FFF_0001` (`EVENT_WHISK_RESYNC`) and `0x7FFF_0002` (`EVENT_WHISK_NAMES_READY`) travel inside `WM_WHISK_WINEVENT` with `wParam` = 0.
The router is message-only, so it never receives broadcasts: the tray, `TaskbarCreated` and the second-instance signal live in the shell's hidden top-level window (class `WhiskShell`, title `Whisk-<instance>`).

### Startup and shutdown (`app.rs`)

Logging and the panic hook, the single-instance mutex, config, the router window, the hidden switcher window, the window cache (one enumeration, about 7 ms), the icon cache (prewarmed for every listed app), the WinEvent hooks, the tray, the control pipe, and last the keyboard hook thread.
Shutdown runs in reverse and stops the keyboard hook first.
The hook thread registers its hook with `shell::panic`, so a crash unhooks before anything else.

### Routing

One function, `App::dispatch(cmd, source)`, takes every command: from the hook (`Keyboard`), the switcher window's mouse handling (`Mouse`), the control pipe (`Control`), and the show timer and list changes (`Internal`).
Before an Open from Hidden it calls `WindowCache::revalidate()` (titles, minimised state; 26-70 us).
It runs the switcher's effects in the order given: Show (set visible rows from the layout, paint, `bench::probe::frame_presented`), Redraw, Hide, SetPreview, Activate (`activate::activate_window`, failures logged), Close (`WM_CLOSE`), StartShowTimer (one fixed router timer id).
When a session ends because of the mouse or the control pipe, the hook thread is told (`HookThread::end_session`) so Tab and letters are not swallowed while Alt is still held.
Commands from the hook arrive as `WM_WHISK_HOOK_COMMAND` (`WM_APP + 8`) with a sequence number and the key's event time; the UI acknowledges the sequence number with `hook::ack_hook_command()`, which arms the hook's hung-UI fallback from the first post, and drops a command older than `hook::STALE_COMMAND_MS` (500 ms) instead of replaying it (a stale Commit becomes a Cancel).
`WM_WHISK_COMMAND` now carries only mouse, demo and test commands, which are never acknowledged.
During a session the UI watches the foreground window: if another window forces itself to the front, the session is cancelled. On every foreground change it also decides whether to stand down (remote desktop, virtual machine or full-screen Direct3D window in front, `whisk_core::standdown`), in which case the hook passes Alt+Tab through.
Pause from the tray stops the hook thread (Alt+Tab goes to Windows); Resume starts it again.
A config change is applied to the hook thread, the switcher and the window without a restart.
Every session transition is logged (`session Hidden -> Visible on Open from Keyboard`).

### Measured on the laptop (release build, 2026-12-10)

| What | Result |
|---|---|
| Exe | 799,232 bytes, PE machine 0xAA64 |
| Ctl `show` to frame presented (200 runs) | p50 16.6 ms, p95 17.2 ms, max 29.2 ms |
| Injected Alt+Tab key to frame presented (200 runs) | p95 20.0 ms (hook callback to frame: p95 19.9 ms) |
| Selection change to frame presented | p95 8.4 ms |
| Idle private bytes after startup | 8.0 MB (6 windows) to 11.0 MB (9 windows) |
| Idle private bytes after shows and the 8 s renderer cool-down | 10.9-13.4 MB (about 6 MB of it is the shell's icon extraction; a run without icons rests at 5.9 MB) |
| Idle CPU over 60 s (no Alt+Tab pressed) | 0.000 ms |
| 500 show/next/cancel cycles after a 500-cycle warm-up, compared at rest | GDI 0, USER 0, kernel 0, private bytes +120 KB; flat over 2,000 cycles |
| Hook callback | p50 about 1 us, p99 22-51 us |

The e2e suite (`tools/e2e/run.sh`) passes all 18 scenarios.
The idle CPU scenario re-measures if the user presses Alt+Tab during the window (the hook is live on the real desktop), and the handle-cycle scenario warms up with 500 cycles and compares memory after the renderer cool-down, because a warm Direct2D renderer jitters by about 2 MB and the heap reaches its high-water mark once (+0.4 MB) in the first few hundred cycles.

## Launching apps that are not running (2026-12-12)

While the user types, installed apps without an open window are listed after the matching windows; Enter or a click starts the app.
Rows draw like window rows (app icon, app name on one line) with a quiet "Open" at the right edge in the secondary text colour; they are not dimmed or badged.
The preview pane of a launch row shows the app's icon and name only.
The search count ("1 of 7") counts windows only.

Measured on the target laptop with the same 7 windows, the release build before (b3597de) and after, private bytes from `ctl state`:

| What | Before | After |
|---|---|---|
| Idle, 6 s after start (scan finished) | 9.78 MB | 10.44 MB |
| At rest, 11 s after a show and cancel | 10.53 MB | 11.04 MB |
| Exe size | 833,024 bytes | 875,520 bytes |

The scan itself takes 0.6 to 1.1 s on its thread and briefly raises private bytes to about 13.1 MB (shell DLLs and their heaps); most of it is returned when the thread leaves COM.
Launching Character Map from a launch row took 97 to 166 ms in `ShellExecuteExW`, and the started app took the foreground.
