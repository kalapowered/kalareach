// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! How what a person wrote is typed into a terminal.

use crate::hub::Cx;
use kr_wire::{Got, Why};
use std::path::Path;

/// Text as keys. Several lines go in as one paste when the program takes pastes, so that a line
/// break in it doesn't submit it.
pub fn typed(text: &str, paste: bool) -> Vec<u8> {
    if paste && text.contains('\n') {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.replace('\n', "\r").into_bytes()
    }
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

pub fn file_name(path: &str) -> String {
    let name = Path::new(path).file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// Puts the path of each attached file where its name stands in brackets. Other brackets stay.
pub fn with_files(text: &str, files: &[String], write: fn(&str) -> String) -> String {
    files.iter().fold(text.to_owned(), |text, file| {
        text.replace(&format!("[{}]", file_name(file)), &write(file))
    })
}

pub async fn type_in(cx: &Cx, bytes: &[u8]) -> Got {
    match cx.type_in(bytes).await {
        Ok(()) => Got::Done,
        Err(_) => super::no(Why::Gone, "This session has ended."),
    }
}
