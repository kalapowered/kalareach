// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A small file that must never be there in part.

use std::fs::File;
use std::io::{self, Write as _};
use std::path::Path;

/// Writes it beside the old one, for this person alone, and puts it in its place once the disk has
/// all of it. After a power cut there is the one or the other.
pub fn write_whole(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let new = file.with_extension("new");
    let written = (|| {
        let mut out = File::create(&new)?;
        super::make_private(&new)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        super::replace(&new, file)
    })();
    if written.is_err() {
        // It would take room that the next try needs.
        let _ = std::fs::remove_file(&new);
    }
    written
}
