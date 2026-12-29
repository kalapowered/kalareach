// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The lines in the shells' start files that make new terminals join, and the marks that shells
//! print around commands (OSC 133 and OSC 7). zsh, bash, fish and PowerShell.

/// Typed into the shell's prompt, this puts what is on the line aside until the next prompt. No
/// terminal sends it, so no key can do it by accident.
pub const SET_ASIDE: &[u8] = b"\x1b[5099~";
