// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The lines in the shells' start files that make new terminals join, and the marks that shells
//! print around commands (OSC 133 and OSC 7). zsh, bash and fish, and on Windows the two
//! PowerShells and Git Bash. cmd has no start file: what holds its session gives it a `PROMPT` that
//! marks where prompts are. Plain sh only finds the `kr` command.
//!
//! - `scripts/`: what the shells run. `start.*` is what the few lines in a start file load.
//! - `files.rs`: writes them, and the links that stand in for `claude` and `codex`.
//! - `unix.rs`, `windows.rs`: which start files there are.
//! - `block.rs`: puts the lines into a start file and takes them out again.

mod block;
#[cfg(unix)]
mod files;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use files::{quoted, write_files};
#[cfg(unix)]
pub use unix::{add, has_lines, remove, reread, shells};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{add, forget_policy, has_lines, refresh, remove, shells, write_files};

/// Whether the shell that a new session runs has our lines, which put the shims first on its PATH.
pub fn login_joins() -> bool {
    let login = crate::system::login_shell();
    let name = login.file_name();
    Shell::ALL
        .into_iter()
        .any(|shell| shell.joins() && name.is_some_and(|name| name == shell.name()))
}

/// A shell that `kr` has lines for.
// The names are those of the programs.
#[cfg_attr(windows, allow(clippy::enum_variant_names))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    #[cfg(unix)]
    Zsh,
    #[cfg(unix)]
    Bash,
    #[cfg(unix)]
    Fish,
    /// sh, ash and dash.
    #[cfg(unix)]
    Sh,
    /// The PowerShell that is part of Windows, 5.1.
    #[cfg(windows)]
    WindowsPowerShell,
    /// PowerShell 7, which a person installs.
    #[cfg(windows)]
    PowerShell,
    /// The bash that comes with Git for Windows.
    #[cfg(windows)]
    GitBash,
}

impl Shell {
    #[cfg(unix)]
    pub const ALL: [Shell; 4] = [Shell::Zsh, Shell::Bash, Shell::Fish, Shell::Sh];
    #[cfg(windows)]
    pub const ALL: [Shell; 3] = [Shell::WindowsPowerShell, Shell::PowerShell, Shell::GitBash];

    /// Whether a new terminal with this shell becomes a session.
    pub fn joins(self) -> bool {
        #[cfg(unix)]
        return self != Shell::Sh;
        #[cfg(windows)]
        true
    }

    fn name(self) -> &'static str {
        match self {
            #[cfg(unix)]
            Shell::Zsh => "zsh",
            #[cfg(unix)]
            Shell::Bash => "bash",
            #[cfg(unix)]
            Shell::Fish => "fish",
            #[cfg(unix)]
            Shell::Sh => "sh",
            #[cfg(windows)]
            Shell::WindowsPowerShell => "Windows PowerShell",
            #[cfg(windows)]
            Shell::PowerShell => "PowerShell",
            #[cfg(windows)]
            Shell::GitBash => "Git Bash",
        }
    }
}

impl std::fmt::Display for Shell {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(self.name())
    }
}
