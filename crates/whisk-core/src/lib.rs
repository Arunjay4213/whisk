//! Pure logic for Whisk. No OS calls, no unsafe, no I/O.
//!
//! Everything here is unit-tested natively on Linux (`cargo tcore`).
//! The Windows binary (`crates/whisk`) is a thin shell that feeds OS events
//! into these state machines and executes the [`switcher::Effect`]s they return.
//!
//! Frozen contracts (change only through a request in your report):
//! [`model`], [`command`], [`keyfilter`] types, [`switcher`] types,
//! [`view`], [`search`] signature, [`layout`] types, [`config`] types.
#![forbid(unsafe_code)]

pub mod appname;
pub mod apps;
pub mod command;
pub mod config;
pub mod keyfilter;
pub mod layout;
pub mod model;
pub mod search;
pub mod standdown;
pub mod switcher;
pub mod view;

pub use command::Command;
pub use model::{WindowId, WindowInfo};
pub use switcher::{Effect, Switcher};
