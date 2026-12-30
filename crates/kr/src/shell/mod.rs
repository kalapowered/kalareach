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

/// The programs that `kr` stands in front of, to connect them. A name goes in here only together
/// with `kr` acting as that program when it is run by it, or the program stops working. On Windows
/// Claude Code is connected by its environment, which reaches it however it is started.
pub const SHIMS: &[&str] =
    if cfg!(windows) { &["codex", "opencode"] } else { &["claude", "codex", "opencode"] };

/// Typed into the shell's prompt, this puts what is on the line aside until the next prompt. It is
/// a key that no keyboard has: one from the private range, in the one form that fish reads too. On
/// Windows it is F24 for PowerShell, going down and up as a pseudoconsole is told a key, and for
/// Git Bash the same key as elsewhere with each character spelled out, so that the pseudoconsole
/// hands it over whole. `reads` is the shell at the prompt.
pub fn set_aside(reads: &str) -> Vec<u8> {
    const KEY: &[u8] = b"\x1b[57999u";
    if !cfg!(windows) {
        KEY.to_vec()
    } else if reads != "bash" {
        b"\x1b[135;0;0;1;0;1_\x1b[135;0;0;0;0;1_".to_vec()
    } else {
        KEY.iter().flat_map(|byte| format!("\x1b[0;0;{byte};1;0;1_").into_bytes()).collect()
    }
}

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
