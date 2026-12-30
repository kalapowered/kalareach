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

/// Whether every shell reads a path or a word as it stands.
pub fn plain(text: &str) -> bool {
    text.chars().all(|c| c.is_ascii_alphanumeric() || "/._+-".contains(c))
}

/// How the shell of this name reads back a path or a word: each has its own rules for what stands
/// in quotes, and a folder that somebody else named must not be read as a command. A name that
/// says nothing is taken for the usual one of the system.
pub fn quoter(shell: &str) -> fn(&str) -> String {
    match shell {
        "sh" | "zsh" | "dash" | "ash" | "ksh" | "mksh" | "busybox" | "fish" => quote_posix,
        "bash" => quote_bash,
        "pwsh" | "powershell" => quote_powershell,
        "cmd" => quote_cmd,
        _ => quote,
    }
}

/// For where no shell is known.
pub fn quote(text: &str) -> String {
    if cfg!(windows) { quote_powershell(text) } else { quote_posix(text) }
}

/// A quote and a backslash stand outside the quotes. fish reads `\\` and `\'` between them and
/// the others don't, so this is what all of them read alike, also a shell that isn't the one we
/// take it for.
fn quote_posix(text: &str) -> String {
    let mut word = String::from("'");
    for c in text.chars() {
        match c {
            '\'' | '\\' => word.extend(['\'', '\\', c, '\'']),
            c => word.push(c),
        }
    }
    word.push('\'');
    word
}

/// Where the locale says nothing, as over some connections, the line editor of bash takes a byte
/// outside ASCII for a key held with Alt, and one of those ends the line. So such bytes go in as
/// their numbers.
fn quote_bash(text: &str) -> String {
    if text.is_ascii() {
        return quote_posix(text);
    }
    let mut word = String::new();
    for run in text.as_bytes().chunk_by(|a, b| a.is_ascii() == b.is_ascii()) {
        if run.is_ascii() {
            word.push_str(&quote_posix(&String::from_utf8_lossy(run)));
        } else {
            word.push_str("$'");
            word.extend(run.iter().map(|byte| format!("\\x{byte:02x}")));
            word.push('\'');
        }
    }
    word
}

fn quote_powershell(text: &str) -> String {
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

/// cmd has no single quotes. Inside double quotes `%` still reads a variable, so it stands outside
/// them. No file name on Windows has a `"`.
fn quote_cmd(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "").replace('%', "\"^%\""))
}

/// The words that start a program, which may be a path, in the shell of this name.
pub fn to_run(program: &str, shell: &str) -> String {
    if plain(program) {
        return program.to_owned();
    }
    let quoted = quoter(shell)(program);
    // PowerShell would only print a quoted path.
    let other = matches!(shell, "cmd" | "bash");
    let powershell = matches!(shell, "pwsh" | "powershell") || (cfg!(windows) && !other);
    if powershell { format!("& {quoted}") } else { quoted }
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
