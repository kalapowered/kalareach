// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! How what a person wrote is typed into a terminal.

use crate::hub::Cx;
use kr_wire::{Got, Why};
use std::path::Path;

/// Text as keys. Several lines go in as one paste when the program takes pastes, so that a line
/// break in it doesn't submit it.
pub fn typed(text: &str, paste: bool) -> Vec<u8> {
    // A control character in it would be read as a key, or would end the paste.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text: String =
        text.chars().filter(|&c| matches!(c, '\n' | '\t') || !c.is_control()).collect();
    // A tab would be taken for a press of Tab, which completes what stands before it.
    if paste && text.contains(['\n', '\t']) {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.replace('\n', "\r").into_bytes()
    }
}

fn file_name(path: &str) -> String {
    let name = Path::new(path).file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// The name in brackets that stands for an attached file in what a person wrote. A file whose name
/// was taken got a number, as in `notes-2.txt`, and the text still says `notes.txt`.
pub fn mention(text: &str, file: &str) -> Option<String> {
    let name = file_name(file);
    let exact = format!("[{name}]");
    if text.contains(&exact) {
        return Some(exact);
    }
    let dot = name.rfind('.').filter(|&at| at > 0).unwrap_or(name.len());
    let (stem, extension) = name.split_at(dot);
    let (stem, number) = stem.rsplit_once('-')?;
    number.parse::<u16>().ok()?;
    let original = format!("[{stem}{extension}]");
    text.contains(&original).then_some(original)
}

/// Whether one of the files that came with these words has no name in brackets among them.
pub fn unnamed(text: &str, files: &[String]) -> bool {
    // Each name in the text stands for one file only.
    let mut rest = text.to_owned();
    files.iter().any(|file| match mention(&rest, file) {
        Some(name) => {
            rest = rest.replacen(&name, "", 1);
            false
        }
        None => true,
    })
}

/// Said where such a file would be dropped without a word.
pub const NAME_THE_FILE: &str = "Put the file's name in [brackets] in your text, where it goes.";

/// Said where the plugin of a shell gives no answer.
pub const NOT_WRITTEN: &str = "KalaReach can't write that for this shell, so nothing was typed.";

/// Puts the path of each attached file where its name stands in brackets, as `write` writes it.
/// Other brackets stay.
pub fn with_files(
    text: &str,
    files: &[String],
    write: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let mut text = text.to_owned();
    for (i, file) in files.iter().enumerate() {
        let Some(name) = mention(&text, file) else { continue };
        // Files that had the same name take one mention each.
        let shared = files[i + 1..].iter().any(|next| mention(&text, next).as_ref() == Some(&name));
        let file = write(file)?;
        text = match shared {
            true => text.replacen(&name, &file, 1),
            false => text.replace(&name, &file),
        };
    }
    Some(text)
}

/// Types for one program only. If it no longer reads, nothing of this is left for what comes
/// after it.
pub async fn type_to(cx: &Cx, program: u32, bytes: &[u8]) -> Got {
    match cx.type_to(program, bytes).await {
        Ok(true) => Got::Done,
        Ok(false) => super::no(Why::NotNow, "The program didn't take it, so nothing was typed."),
        Err(_) => super::no(Why::Gone, "This session has ended."),
    }
}

pub async fn type_in(cx: &Cx, bytes: &[u8]) -> Got {
    match cx.type_in(bytes).await {
        Ok(true) => Got::Done,
        Ok(false) => unread(),
        Err(_) => super::no(Why::Gone, "This session has ended."),
    }
}

pub fn unread() -> Got {
    super::no(Why::NotNow, "The program didn't read all of that. Look before you try again.")
}
