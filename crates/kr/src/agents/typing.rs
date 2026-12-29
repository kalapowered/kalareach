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
    if paste && text.contains('\n') {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.replace('\n', "\r").into_bytes()
    }
}

/// Whether every shell reads a path or a word as it stands.
pub fn plain(text: &str) -> bool {
    text.chars().all(|c| c.is_alphanumeric() || "/._+-".contains(c))
}

/// A path or a word as the shell reads it back: a POSIX shell, or PowerShell on Windows.
pub fn quote(text: &str) -> String {
    if cfg!(not(windows)) {
        return format!("'{}'", text.replace('\'', r"'\''"));
    }
    let mut word = String::from("'");
    for c in text.chars() {
        word.push(c);
        // PowerShell takes the curly ones for single quotes too.
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            word.push(c);
        }
    }
    word.push('\'');
    word
}

/// The same for cmd, which has no single quotes. Inside double quotes `%` still reads a variable,
/// so it stands outside them. No file name on Windows has a `"`.
pub fn quote_cmd(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "").replace('%', "\"^%\""))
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

/// Puts the path of each attached file where its name stands in brackets. Other brackets stay.
pub fn with_files(text: &str, files: &[String], write: fn(&str) -> String) -> String {
    let mut text = text.to_owned();
    for (i, file) in files.iter().enumerate() {
        let Some(name) = mention(&text, file) else { continue };
        // Files that had the same name take one mention each.
        let shared = files[i + 1..].iter().any(|next| mention(&text, next).as_ref() == Some(&name));
        text = match shared {
            true => text.replacen(&name, &write(file), 1),
            false => text.replace(&name, &write(file)),
        };
    }
    text
}

pub async fn type_in(cx: &Cx, bytes: &[u8]) -> Got {
    match cx.type_in(bytes).await {
        Ok(()) => Got::Done,
        Err(_) => super::no(Why::Gone, "This session has ended."),
    }
}
