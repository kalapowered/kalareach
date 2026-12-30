// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The files that a plugin brings, a shell's scripts for example. They stand in a section of its
//! module, so they are there before any of its code runs.

/// The section: for each file the length of its name (4 bytes, the lowest first), the name, the
/// length of the file in the same way, and the file. All of it is text.
pub const SECTION: &str = "kalareach.files";

/// The names and files. None if the section is cut off or isn't text.
pub fn files(mut section: &[u8]) -> Option<Vec<(String, String)>> {
    let mut files = Vec::new();
    while !section.is_empty() {
        files.push((text(&mut section)?, text(&mut section)?));
    }
    Some(files)
}

fn text(from: &mut &[u8]) -> Option<String> {
    let (length, rest) = from.split_first_chunk::<4>()?;
    let (text, rest) = rest.split_at_checked(u32::from_le_bytes(*length) as usize)?;
    *from = rest;
    String::from_utf8(text.to_vec()).ok()
}
