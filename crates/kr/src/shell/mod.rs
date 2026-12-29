// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The lines in the shells' start files that make new terminals join, and the marks that shells
//! print around commands (OSC 133 and OSC 7). zsh, bash and fish. Plain sh only finds the `kr`
//! command. PowerShell comes with Windows.
//!
//! - `scripts/`: what the shells run. `start.*` is what the few lines in a start file load.
//! - `files.rs`: writes them, and the links that stand in for `claude` and `codex`.
//! - `block.rs`: puts the lines into a start file and takes them out again.

#[cfg(unix)]
mod block;
#[cfg(unix)]
mod files;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use files::write_files;
#[cfg(unix)]
pub use unix::{add, remove, shells};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{add, remove, shells, write_files};

/// Typed into the shell's prompt, this puts what is on the line aside until the next prompt. It is
/// a key from the private range, which no keyboard sends, in the one form that fish reads too.
pub const SET_ASIDE: &[u8] = b"\x1b[57999u";

/// A shell that `kr` has lines for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    Zsh,
    Bash,
    Fish,
    /// sh, ash and dash.
    Sh,
}

impl Shell {
    pub const ALL: [Shell; 4] = [Shell::Zsh, Shell::Bash, Shell::Fish, Shell::Sh];

    /// Whether a new terminal with this shell becomes a session.
    pub fn joins(self) -> bool {
        self != Shell::Sh
    }

    fn name(self) -> &'static str {
        match self {
            Shell::Zsh => "zsh",
            Shell::Bash => "bash",
            Shell::Fish => "fish",
            Shell::Sh => "sh",
        }
    }
}

impl std::fmt::Display for Shell {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(self.name())
    }
}
