# Whisk

A native ARM64 Alt+Tab replacement for Windows 11, written in Rust.

Whisk shows a list of your open windows next to one large live preview of the selected window, on a frosted-glass panel that blurs the desktop behind it (`theme = "glass"`, the default; `dark`, `light` and `auto` give a solid panel).
It is built for Windows on ARM (Snapdragon X) and runs without emulation.

Status: early.
It works on the author's laptop and passes its own end-to-end suite, but it has not been tested on other machines yet.

## What it does

- Alt+Tab opens the switcher, Shift reverses, releasing Alt switches.
- A quick Alt+Tab tap flips between the two most recent windows.
- Tab, arrow keys, Home and End move the selection; Enter switches; Esc cancels.
- Ctrl+Alt+Tab opens a sticky switcher that stays open after you let go of the keys: type to filter with no key held, move with Tab, Shift+Tab or the arrows, press Enter or click a row to switch, Esc or a click outside to close.
- Page Up and Page Down move a page at a time.
- Typing filters the list by window title and app name (with Alt held, or freely in the sticky switcher).
- While you type, up to 6 installed apps that are not running and whose name matches closely (a part of the name, or the first letters of its words) are listed after the matching windows, marked "Open" at the right edge; Enter or a click starts the app (`launch_apps = false` turns this off).
- While the switcher is open it owns the keyboard: keys it does not use (Alt+F4, F-keys) never reach the window underneath, except Print Screen, volume and media keys and Win shortcuts.
- Over a remote desktop, virtual machine or full-screen game window, Alt+Tab is left to that window.
- Delete or Q closes the selected window (in the sticky switcher Q is a letter and Delete closes); the backtick key jumps to the next window of the same app.
- Switching to an app that shows a dialog (Save As, a message box) puts you in the dialog.
- Mouse: hover selects, click switches, the wheel scrolls, middle click closes.
- A tray icon offers Pause, Open config, Reload config, Start with Windows and Exit.

## How it stays fast and small

- The window list is kept current in the background, so opening the switcher does no searching.
- The live preview is drawn by the Windows compositor (the DWM thumbnail API); Whisk never captures or stores window images.
- The list of installed apps is read from the shell's Apps folder on a background thread at start and refreshed in the background when it is older than 5 minutes; it holds names only (icons load for the rows on screen).
- The keyboard hook does no allocation, locking or I/O; if the rest of the program stops responding, Alt+Tab is handed back to Windows, and keys pressed during the hang are never replayed later.

## Measurements

Measured on a Snapdragon X Elite laptop (Windows 11 build 26300, one 2560x1440 display at 125%), release build, by the suite in `tools/e2e`.

| | Result |
|---|---|
| Alt+Tab keypress to switcher on screen (p95) | 29 ms (36 runs, measured while the laptop was busy; the command-to-screen part alone: p95 17.2 ms over 200 runs) |
| Selection change to screen (p95, 200 runs) | 11.5 ms |
| Memory when idle right after start (private bytes, 7 windows open, app index built) | 10.4 MB (9.8 MB before the app index) |
| Memory at rest 10 s after the switcher closes (private bytes, 6 to 7 windows) | 11.0 MB (10.5 MB before the app index, same conditions) |
| CPU when idle (60 s) | 0 |
| Handle growth over 500 open/close cycles | 0 |
| Executable size | 855 KB |

## Building

Whisk is cross-compiled from Linux for `aarch64-pc-windows-msvc`.
The toolchain setup, the build and test commands and the design are described in `docs/ARCHITECTURE.md`.

The pure logic lives in `crates/whisk-core` and is unit-tested on any platform:

```
cargo test -p whisk-core
```

## Layout

- `crates/whisk-core`: key filter, switcher state machine, search, layout and config, with no OS dependencies.
- `crates/whisk`: the Windows program (keyboard hook, window list, icons, rendering, tray).
- `crates/whisk-testwin`: a helper that opens test windows for the end-to-end suite.
- `tools/e2e`: the end-to-end suite and benchmark scripts.

## License

MIT, see `LICENSE`.
