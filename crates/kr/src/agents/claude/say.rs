// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A message from a phone, typed into Claude Code as somebody at the desk would.

use super::{Screen, screen};
use crate::hold;
use crate::hub::Cx;
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// Claude Code takes a bigger piece for a paste, and reads a paste as material, not as words of
/// the person.
const PIECE: usize = 64;
/// How long Claude Code may take to draw what was typed.
const DRAW: Duration = Duration::from_secs(2);
/// How long it may take to clear its prompt, or to end, once it has Enter.
const TAKE: Duration = Duration::from_secs(5);

/// `draft`: somebody may have left a half-written line at the desk. `now`: don't wait for what
/// Claude Code does at the moment. `gone`: Claude Code has ended, which leaves its last screen as
/// it was. False: the words are still in the prompt, unsent.
pub async fn message(
    cx: &Cx,
    screen: &Screen,
    text: &str,
    files: &[String],
    draft: bool,
    now: bool,
    gone: impl Fn() -> bool,
) -> Result<bool, hold::Closed> {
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
    let words = typed(text);
    for piece in pieces(&words) {
        // A line break is Ctrl+J, which starts a new line and sends nothing.
        cx.type_in(piece.as_bytes()).await?;
        sleep(Duration::from_millis(10)).await;
    }
    // Enter has to reach Claude Code on its own. What it reads in one go with the words, it takes
    // for a paste, and there Enter only starts a new line. So first see that it has drawn them.
    let end = tail(&words);
    let held = |rows: &[String]| !end.is_empty() && holds(rows, &end);
    let drawn = !end.is_empty() && until(screen, DRAW, held).await;
    // Neither the words nor the footer of the prompt: something else is in front, and Enter would
    // answer it.
    if !drawn && screen::mode(&screen.rows()).is_none() {
        return Ok(false);
    }
    sleep(Duration::from_millis(150)).await;
    cx.type_in(b"\r").await?;
    let sent = |rows: &[String]| !held(rows) || gone();
    let mut taken = until(screen, TAKE, sent).await;
    // Once more, if the prompt is still there with the words in it: no dialog is in front then.
    if !taken && screen::mode(&screen.rows()).is_some() {
        cx.type_in(b"\r").await?;
        taken = until(screen, TAKE, sent).await;
    }
    if taken && now {
        sleep(Duration::from_millis(200)).await;
        // Claude Code's "send now": Ctrl+X Ctrl+S.
        cx.type_in(b"\x18\x13").await?;
    }
    Ok(taken)
}

/// Looks at the screen until it says so, for no longer than `most`.
async fn until(screen: &Screen, most: Duration, so: impl Fn(&[String]) -> bool) -> bool {
    let end = Instant::now() + most;
    while !so(&screen.rows()) {
        if Instant::now() > end {
            return false;
        }
        sleep(Duration::from_millis(40)).await;
    }
    true
}

/// The last words of a message, as the screen is read: enough to know it by.
fn tail(words: &str) -> String {
    let packed: Vec<char> =
        words.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    packed[packed.len().saturating_sub(24)..].iter().collect()
}

/// True while the prompt holds the message that ends so, or the paste that Claude Code made of it.
fn holds(rows: &[String], end: &str) -> bool {
    screen::prompt(rows).is_some_and(|held| held.ends_with(end) || held.contains("[pastedtext#"))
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
