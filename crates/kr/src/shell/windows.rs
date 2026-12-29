// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Not built yet: PowerShell.

use super::Shell;
use std::io;

pub fn shells() -> Vec<Shell> {
    Vec::new()
}

pub fn add(_shell: Shell) -> io::Result<()> {
    Ok(())
}

pub fn remove(_shell: Shell) -> io::Result<()> {
    Ok(())
}

pub fn write_files() -> io::Result<()> {
    Ok(())
}
