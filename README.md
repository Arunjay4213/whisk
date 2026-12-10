# Whisk

A native ARM64 Alt+Tab replacement for Windows 11, written in Rust.

Whisk shows a list of your open windows next to one large live preview of the selected window.
It is built for Windows on ARM (Snapdragon X) and runs without emulation.

Status: early.
It works on the author's laptop and passes its own end-to-end suite, but it has not been tested on other machines yet.

## What it does

- Alt+Tab opens the switcher, Shift reverses, releasing Alt switches.
- A quick Alt+Tab tap flips between the two most recent windows.
- Tab, arrow keys, Home and End move the selection; Enter switches; Esc cancels.
- Typing filters the list by window title and app name.
- Delete or Q closes the selected window; the backtick key jumps to the next window of the same app.
- Mouse: hover selects, click switches, the wheel scrolls, middle click closes.
- A tray icon offers Pause, Open config, Reload config, Start with Windows and Exit.

## How it stays fast and small

- The window list is kept current in the background, so opening the switcher does no searching.
- The live preview is drawn by the Windows compositor (the DWM thumbnail API); Whisk never captures or stores window images.
- The keyboard hook does no allocation, locking or I/O; if the rest of the program stops responding, Alt+Tab is handed back to Windows.

## Measurements

Measured on a Snapdragon X Elite laptop (Windows 11 build 26300, one 2560x1440 display at 125%), release build, by the suite in `tools/e2e`.

| | Result |
|---|---|
| Alt+Tab keypress to switcher on screen (p95, 200 runs) | 20 ms |
| Selection change to screen (p95) | 8.4 ms |
| Memory when idle (private bytes) | 8 to 13 MB |
| CPU when idle (60 s) | 0 |
| Handle growth over 500 open/close cycles | 0 |
| Executable size | 799 KB |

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
