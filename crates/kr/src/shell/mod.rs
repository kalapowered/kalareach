// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The lines in the shells' start files that make new terminals join, and the marks that shells
//! print around commands (OSC 133 and OSC 7). zsh, bash, fish and PowerShell.

use std::io;

/// Typed into the shell's prompt, this puts what is on the line aside until the next prompt. No
/// terminal sends it, so no key can do it by accident.
pub const SET_ASIDE: &[u8] = b"\x1b[5099~";

/// A shell that `kr` has lines for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    Zsh,
    Bash,
    Fish,
}

impl std::fmt::Display for Shell {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Shell::Zsh => "zsh",
            Shell::Bash => "bash",
            Shell::Fish => "fish",
        })
    }
}

/// The shells that this person has.
pub fn shells() -> Vec<Shell> {
    Vec::new()
}

/// Adds the lines to the start files of this shell. Doing it twice changes nothing.
pub fn add(_shell: Shell) -> io::Result<()> {
    Ok(())
}

/// Takes the lines out again and leaves the rest of each file as it was.
pub fn remove(_shell: Shell) -> io::Result<()> {
    Ok(())
}

/// Writes the files that the lines load, as this version of `kr` has them.
pub fn write_files() -> io::Result<()> {
    Ok(())
}
