// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A message from a phone, typed into Claude Code as somebody at the desk would.

use crate::hold;
use crate::hub::Cx;
use std::time::Duration;
use tokio::time::sleep;

/// Claude Code takes a bigger piece for a paste, and reads a paste as material, not as words of
/// the person.
const PIECE: usize = 64;

/// `draft`: somebody may have left a half-written line at the desk. `now`: don't wait for what
/// Claude Code does at the moment.
pub async fn message(
    cx: &Cx,
    text: &str,
    files: &[String],
    draft: bool,
    now: bool,
) -> Result<(), hold::Closed> {
    if draft {
        // Ctrl+S puts the line aside, and Claude Code brings it back after the message.
        cx.type_in(b"\x13").await?;
        sleep(Duration::from_millis(80)).await;
    }
    for file in files {
        // As a file that is dragged in, so that a picture is attached.
        cx.paste(&format!("{} ", dragged(file))).await?;
        sleep(Duration::from_millis(150)).await;
    }
    for piece in pieces(&typed(text)) {
        // A line break is Ctrl+J, which starts a new line and sends nothing.
        cx.type_in(piece.as_bytes()).await?;
        sleep(Duration::from_millis(10)).await;
    }
    sleep(Duration::from_millis(60)).await;
    cx.type_in(b"\r").await?;
    if now {
        sleep(Duration::from_millis(200)).await;
        // Claude Code's "send now": Ctrl+X Ctrl+S.
        cx.type_in(b"\x18\x13").await?;
    }
    Ok(())
}

/// The text as keys that only write it.
fn typed(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ");
    let text: String = text.chars().filter(|c| !c.is_control() || *c == '\n').collect();
    let text = text.trim();
    match text.chars().next() {
        // A first "!" would run a shell command without asking anybody.
        Some('!') => format!(" {text}"),
        // A last "\" would turn Enter into a line break.
        _ if text.ends_with('\\') => format!("{text} "),
        _ => text.to_owned(),
    }
}

fn pieces(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let mut end = rest.len().min(PIECE);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (piece, after) = rest.split_at(end);
        rest = after;
        (!piece.is_empty()).then_some(piece)
    })
}

/// A path as a terminal writes it when the file is dragged in.
fn dragged(path: &str) -> String {
    if cfg!(windows) {
        return format!("\"{path}\"");
    }
    let mut out = String::with_capacity(path.len());
    for c in path.chars().filter(|c| !c.is_control()) {
        if " \\'\"()[]{}<>&;|*?$`!#~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
