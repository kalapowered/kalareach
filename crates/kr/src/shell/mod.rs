// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Our line in the shells' start files, which makes new terminals join, and the scripts that it
//! loads. Which files and scripts a shell has stands in its plugin. Some have a start file that is
//! not safe to touch, or none: there a person types `kr`.
//!
//! - `start.rs`: which start files get the line, at setup, after an update and at uninstall.
//! - `block.rs`: puts lines into a file and takes them out again.
//! - `files.rs`: writes the scripts, and the names that `kr` stands in for programs under.
//! - `unix.rs`, `windows.rs`: which shells a person has, and what only that system needs.

mod block;
mod files;
mod start;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

pub use files::{missing as files_missing, write_files};
pub use start::{Stage, Start, has_lines, kr_in, refresh, remove, stages, typed, wanted, without};
#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;
#[cfg(windows)]
pub use windows::undo_check;
