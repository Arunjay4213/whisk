//! `--bench`: drives a running or in-process instance with injected Alt+Tab
//! and measures keypress-to-visible latency (first DWM frame containing the
//! switcher, via `DwmGetCompositionTimingInfo` / present stats), memory and
//! handle counts. Prints one JSON object. Owner: testkit.

use crate::Cli;

pub fn run(cli: &Cli) -> std::process::ExitCode {
    unimplemented!("bench::run (owner: testkit)")
}
