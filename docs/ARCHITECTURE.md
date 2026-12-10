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

All cross-thread messages are defined in `crates/whisk/src/msg.rs` and always go through `PostMessageW` to the router window, never `SendMessage`.

Showing the switcher does no enumeration work.
The window list is kept current in the background by WinEvent hooks, the window is created once and stays hidden, and icons are loaded on the worker and cached.
The live preview is the DWM thumbnail API (`DwmRegisterThumbnail`); Whisk never captures or stores window images.

## Workspace

| Crate | What | Rules |
|---|---|---|
| `crates/whisk-core` | Pure logic: model, commands, key filter, switcher state machine, view model, search, layout, config | `#![forbid(unsafe_code)]`, no OS dependencies, no external crates, unit-tested natively on devbox |
| `crates/whisk` | The Windows binary on the `windows` crate (0.101.0, pinned), no GUI framework | `unsafe` only at FFI boundaries, every block with a `// SAFETY:` comment |
| `crates/whisk-testwin` | Test-window helper exe for end-to-end tests | testkit owns it |

State is explicit everywhere: named enum states and named transitions, never combinations of flags or sentinel values.

## Contracts in whisk-core

- `model`: `WindowId(u64)` (an HWND value); `WindowInfo { id, title, app_name, app_key, pid, minimized }`.
  Window lists are always MRU order: index 0 is the foreground window, index 1 is the quick-tap target.
- `command`: `Command` = `Open { reverse }`, `Next`, `Prev`, `First`, `Last`, `Commit`, `Cancel`, `CloseSelected`, `SameAppNext`, `Char(char)`, `Backspace`, `Hover(usize)`, `Click(usize)`, `WindowsChanged`, `ShowDelayElapsed`.
  `Command::encode()` packs a command into (WPARAM, LPARAM) without allocating; `Command::decode()` reverses it.
- `keyfilter`: `KeyFilter` (states `FilterState::Idle` and `FilterState::Session`) is fed `KeyEvent { vk, direction, source }` and returns `KeyVerdict { swallow, command }`.
  Alt+Tab opens (Shift reverses; Ctrl or Win held means pass through).
  While a session is open: Tab/Shift+Tab, arrows, Home/End, Enter, Esc, Delete or the close key (Q), backtick (same app), Backspace and printable characters are swallowed and become Commands.
  Releasing Alt commits.
  Everything else passes through untouched.
  Modifier events are never swallowed, and a key-up is swallowed exactly when its key-down was, so no modifier or key can be left logically stuck.
  `KeySource::OwnInjection` (Whisk's own `SendInput`, tagged with `OWN_INJECTION_TAG` in `dwExtraInfo`) always passes and never changes state.
  Other injected input is accepted by default (`InjectedPolicy::Accept`) so remappers and e2e tests work.
  `KeyFilter::resync()` recovers if the OS dropped events (hook timeout).
  **Close key decision:** Q closes by default as specified, which means Q cannot be typed into the filter; `close_key = "delete"` in config frees Q for typing.
  Type-to-filter characters are mapped with a US layout table (`printable_char`); other text keys are swallowed but produce no command.
- `switcher`: `Switcher` with `Phase::{Hidden, Pending, Visible}`, fed `handle(Command, &[WindowInfo])`, returns `Vec<Effect>`.
  The transition table is in the module docs.
  A quick Alt+Tab tap switches to the previous window even if the UI never became visible.
- `Effect`: `Show`, `Hide`, `Redraw`, `SetPreview(Option<WindowId>)`, `Activate(WindowId)`, `Close(WindowId)`, `StartShowTimer { delay_ms }`.
- `view`: `ViewModel { rows, selected: Option<usize>, query, scroll, total }`; `Row { id, title, app_name, app_key, minimized, title_matches, app_matches }` (byte ranges).
- `search`: `rank(query, &[WindowInfo]) -> Vec<Match>`; case-insensitive, substring above fuzzy, word starts above mid-word, stable on ties.
- `layout`: `compute(&LayoutInput) -> Layout` from (work area, DPI scale, row count, scroll, preview source size, metrics) to the window, list, search field, row rects, preview area and the aspect-fitted preview; `scroll_to_show` and `aspect_fit` helpers are implemented.
- `config`: `Config` with defaults; `parse(text) -> (Config, Vec<ConfigWarning>)` never fails.
  Keys: `show_delay_ms`, `theme` (auto/dark/light), `monitor` (cursor/foreground/primary), `list_width`, `row_height`, `max_rows`, `animation`, `close_key` (q/delete), `same_app_key` (backtick or `vk:0xNN`).
  No TOML crate: a flat subset parser lives in core to keep the exe small.

Additions the foundation made beyond the original brief, and why:

- `Command::ShowDelayElapsed` and `Effect::StartShowTimer` make the Pending phase's timer explicit instead of hidden in the app.
- `Row.app_key` lets the renderer look up icons without a second map.
- `KeySource` replaces a bare injected flag so Whisk's own injected keys can never feed back into the filter.

## Module ownership

| Owner key | Files |
|---|---|
| integrator | `crates/whisk/src/main.rs`, `app.rs`, `crates/whisk-core/src/switcher.rs`, `view.rs` |
| input | `hook.rs`, `activate.rs`, `crates/whisk-core/src/keyfilter.rs` |
| winlist | `winlist.rs`, `winevents.rs` |
| icons | `icons.rs` |
| ui | `crates/whisk/src/ui/`, `crates/whisk-core/src/search.rs`, `layout.rs` |
| shell | `crates/whisk/src/shell/`, `build.rs`, `whisk.manifest`, `crates/whisk-core/src/config.rs`, `tools/install.ps1` |
| testkit | `ctl.rs`, `bench.rs`, `crates/whisk-testwin/`, `tools/e2e/` |
| foundation (frozen) | `Cargo.toml`, `.cargo/config.toml`, `msg.rs`, `crates/whisk-core/src/model.rs`, `command.rs`, `lib.rs` |

Every stub that is not implemented yet is `unimplemented!("<name> (owner: <key>)")`, so a grep shows what is left.
`main.rs` carries `#![allow(dead_code, unused_variables)]` until all modules are wired; the integrator removes it at the end.
If you need a new `windows` crate feature, add it to `crates/whisk/Cargo.toml` and mention it in your report (the integrator resolves merge conflicts there).

## Command line

```
whisk.exe [--instance NAME]                         run the switcher
whisk.exe ctl <show|next|prev|commit|cancel|quit|state> [--instance NAME]
whisk.exe --demo [--instance NAME] [--exit-after MS]  show the UI without the keyboard hook
whisk.exe --dump-windows                            print the window list as JSON
whisk.exe --bench [--instance NAME]                 run the latency benchmark, print JSON
whisk.exe --version
```

`--instance` namespaces the single-instance mutex (`Local\Whisk-<instance>`), the control pipe (`\\.\pipe\whisk-<instance>`) and the log file (`%LOCALAPPDATA%\Whisk\logs\<instance>.log`).
`--exit-after MS` makes any long-running mode exit by itself (tests); the foundation `--demo` defaults to 2000 ms.
The exe uses the GUI subsystem (no console flash); CLI modes attach to the parent console when there is no stdout (`shell/console.rs`).

## Toolchain

Whisk is cross-compiled on devbox (Linux arm64) for `aarch64-pc-windows-msvc`.

- Linker: `rust-lld` (ships with rustup) in its lld-link flavour; set in `.cargo/config.toml`.
- Windows SDK and MSVC CRT: downloaded and unpacked by `xwin 0.10.0` (prebuilt, `~/.local/bin/xwin`) into `~/.local/share/xwin` with `xwin --accept-license --arch aarch64 splat --output ~/.local/share/xwin`.
- CRT: statically linked (`+crt-static`), so the exe needs no VC++ redistributable.
- Resources: lld-link cannot embed a manifest without `mt.exe`, but it accepts `.res` files, so `crates/whisk/build.rs` writes the `.res` binary format directly (manifest now; icon and version info next, owner shell).
  The manifest sets per-monitor-v2 DPI awareness, `asInvoker` (never a UAC prompt) and the UTF-8 code page.
- Why this route: it is the first choice from the brief and it worked first time; it produces true MSVC-ABI binaries with no C compiler, no Wine and no MinGW runtime.
  `cargo-xwin` was not needed because no crate compiles C code.
- sccache 0.21.0 (prebuilt, `~/.local/bin/sccache`) is used by `tools/build.sh` with `SCCACHE_DIR=~/.cache/sccache-whisk`, so parallel worktrees share compiled dependencies (the `windows` crate is the only heavy one).

## Commands

Inner loop on devbox (seconds):

```
export PATH=$HOME/.cargo/bin:$HOME/.local/bin:$PATH
cd ~/projects/whisk-wt/<key>
cargo tcore                      # whisk-core unit tests, native Linux
cargo ccore                      # check whisk-core only
cargo check -p whisk             # check the Windows binary (target from .cargo/config.toml)
cargo clippy -p whisk            # lints, including undocumented unsafe blocks
```

Build on devbox (about 45 s cold, faster with sccache warm):

```
tools/build.sh            # release; prints path, PE machine (must be 0xaa64) and size
tools/build.sh dev        # debug build
```

Deploy on the laptop (WSL), from a checkout of this repo or by copying the script:

```
ssh devbox cat projects/whisk/tools/deploy.sh > /tmp/whisk-deploy.sh
bash /tmp/whisk-deploy.sh <key> ~/projects/whisk-wt/<key>
# -> /mnt/c/Users/arunj/AppData/Local/Whisk/dev/<key>/whisk.exe (+ whisk-testwin.exe)
```

Run on the laptop:

```
/mnt/c/Users/arunj/AppData/Local/Whisk/dev/<key>/whisk.exe --version
flock -w 900 /tmp/whisk-desktop.lock /mnt/c/Users/arunj/AppData/Local/Whisk/dev/<key>/whisk.exe --demo --instance <key>
```

Desktop rules for every GUI test: hold `flock -w 900 /tmp/whisk-desktop.lock` for under 90 s, use `--instance <key>`, touch only windows you or `whisk-testwin` created, restore the previous foreground window, end with quit and verify by process list that no `whisk.exe` you started is alive.

## Worktree convention

Owners work in `devbox:~/projects/whisk-wt/<key>` on branch `mod/<key>` created from `main`:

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
- Translucent acrylic (`DWMSBT_TRANSIENTWINDOW` with glass margins) is set, but the switcher never activates, so DWM draws its inactive fallback colour and the background looks solid.
  Forcing `WM_NCACTIVATE(TRUE)` did not change that. Not solved.
