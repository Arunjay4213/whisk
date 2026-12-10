//! Whisk entry point: command-line parsing and dispatch. Owner: integrator
//! (the `Cli` grammar is shared with testkit and shell; change it through the integrator).
#![windows_subsystem = "windows"]
// Module stubs are wired up incrementally by their owners; drop this once all are live.
#![allow(dead_code, unused_variables)]

mod activate;
mod app;
mod bench;
mod ctl;
mod hook;
mod icons;
mod msg;
mod shell;
mod ui;
mod winevents;
mod winlist;

use std::process::ExitCode;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Control-channel verbs: `whisk.exe ctl <verb>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtlVerb {
    Show,
    Next,
    Prev,
    Commit,
    Cancel,
    Quit,
    State,
}

impl CtlVerb {
    pub fn parse(s: &str) -> Option<CtlVerb> {
        Some(match s {
            "show" => CtlVerb::Show,
            "next" => CtlVerb::Next,
            "prev" => CtlVerb::Prev,
            "commit" => CtlVerb::Commit,
            "cancel" => CtlVerb::Cancel,
            "quit" => CtlVerb::Quit,
            "state" => CtlVerb::State,
            _ => return None,
        })
    }
}

/// What this process was asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Normal operation: hook installed, tray icon, runs until quit.
    Run,
    /// Show the UI without installing the keyboard hook.
    Demo,
    /// Client for a running instance's control channel.
    Ctl(CtlVerb),
    /// Print the window list as JSON and exit.
    DumpWindows,
    /// Run the latency benchmark and print JSON.
    Bench,
    Version,
    Help,
}

/// Parsed command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cli {
    pub mode: Mode,
    /// Namespaces the single-instance mutex, the control pipe and the log file.
    /// Letters, digits, '-' and '_' only; default "default".
    pub instance: String,
    /// Exit by itself after this many milliseconds (tests and `--demo`).
    pub exit_after_ms: Option<u32>,
}

pub const USAGE: &str = "\
whisk - fast Alt+Tab replacement

USAGE:
  whisk.exe [--instance NAME]              run the switcher
  whisk.exe ctl <show|next|prev|commit|cancel|quit|state> [--instance NAME]
  whisk.exe --demo [--exit-after MS]       show the UI without the keyboard hook
  whisk.exe --dump-windows                 print the window list as JSON
  whisk.exe --bench [--instance NAME]      run the latency benchmark, print JSON
  whisk.exe --version
";

fn valid_instance(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Cli, String> {
    let mut cli = Cli { mode: Mode::Run, instance: "default".to_owned(), exit_after_ms: None };
    let mut mode_set = false;
    let mut set_mode = |cli: &mut Cli, m: Mode| -> Result<(), String> {
        if mode_set {
            return Err("more than one mode given".into());
        }
        mode_set = true;
        cli.mode = m;
        Ok(())
    };
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--version" | "-V" => set_mode(&mut cli, Mode::Version)?,
            "--help" | "-h" => set_mode(&mut cli, Mode::Help)?,
            "--demo" => set_mode(&mut cli, Mode::Demo)?,
            "--dump-windows" => set_mode(&mut cli, Mode::DumpWindows)?,
            "--bench" => set_mode(&mut cli, Mode::Bench)?,
            "ctl" => {
                let v = it.next().ok_or("ctl needs a verb")?;
                let verb = CtlVerb::parse(&v).ok_or_else(|| format!("unknown ctl verb '{v}'"))?;
                set_mode(&mut cli, Mode::Ctl(verb))?;
            }
            "--instance" => {
                let v = it.next().ok_or("--instance needs a name")?;
                if !valid_instance(&v) {
                    return Err(format!("invalid instance name '{v}'"));
                }
                cli.instance = v;
            }
            "--exit-after" => {
                let v = it.next().ok_or("--exit-after needs milliseconds")?;
                cli.exit_after_ms = Some(v.parse().map_err(|_| format!("bad --exit-after '{v}'"))?);
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
    }
    Ok(cli)
}

fn main() -> ExitCode {
    shell::console::attach_parent_console();
    let cli = match parse_args(std::env::args().skip(1)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("whisk: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match cli.mode {
        Mode::Version => {
            println!("whisk {VERSION} ({})", std::env::consts::ARCH);
            ExitCode::SUCCESS
        }
        Mode::Help => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Mode::Run => app::run(&cli),
        Mode::Demo => app::run_demo(&cli),
        Mode::Ctl(verb) => ctl::run_client(&cli.instance, verb),
        Mode::DumpWindows => winlist::dump_windows_json(),
        Mode::Bench => bench::run(&cli),
    }
}
