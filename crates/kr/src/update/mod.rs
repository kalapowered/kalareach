// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Finds, checks and installs a newer `kr` without ending anything that runs.
//!
//! The main process calls [`on_start`] before anything else, runs [`follow`] for as long as it
//! lives and calls [`healthy`] once it listens. Every process calls [`mark_in_use`].
//!
//! - `manifest.rs`: the signed file that says what the newest version is.
//! - `fetch.rs`: downloads it and the program.
//! - `versions.rs`: `versions/<version>`, `bin/kr`, and which versions are still in use.
//! - `state.rs`: `update.json`.
//! - `guard.rs`: a new version that fails gives way to the one before.
//! - `run.rs`: in the main process, and when a person runs `kr`.
//! - `selftest.rs`: what a new version has to manage before it takes over.

mod command;
pub mod fetch;
mod guard;
mod install;
pub mod manifest;
mod run;
mod selftest;
pub mod state;
pub mod versions;

pub use command::{HELP, command};
pub use guard::{healthy, on_start, stopped};
pub use install::{check, put_on_trial};
#[cfg(windows)]
pub use run::RESTART;
pub use run::{ask, end, follow, kill, main_process, nudge, restart};
pub use selftest::run as selftest;
pub use versions::mark_in_use;

/// The release script sets it. A build of your own has the version of the source.
pub const VERSION: &str = match option_env!("KR_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// A build of your own changes when you build it, so it never looks for updates: whoever built it
/// keeps it.
pub const RELEASED: bool = option_env!("KR_VERSION").is_some();

/// Said after the version of a build that doesn't update itself.
pub const FROM_SOURCE: &str = if RELEASED { "" } else { " (built from source, updates are off)" };

/// Set for the window that the self-test opens.
pub const IN_SELFTEST: &str = "KR_IN_SELFTEST";

/// Whether this program is one that updates itself.
fn updates() -> bool {
    RELEASED && versions::running_installed()
}
