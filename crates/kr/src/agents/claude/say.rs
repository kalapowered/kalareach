// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A message from a phone, typed into Claude Code as somebody at the desk would.

use super::{Screen, lock, screen};
use crate::agents::no;
use crate::hold;
use crate::hub::Cx;
use crate::system;
use kr_wire::{Got, Why};
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// Claude Code takes a bigger piece for a paste, and reads a paste as material, not as words of
/// the person.
const PIECE: usize = 64;
/// How long Claude Code may take to draw what was typed.
const DRAW: Duration = Duration::from_secs(2);
/// How long it may take to clear its prompt, or to end, once it has Enter.
const TAKE: Duration = Duration::from_secs(5);

/// What became of a message.
pub enum Said {
    /// Claude Code took it from its prompt.
    Sent,
    /// The words are still in the prompt, unsent.
    Kept,
    /// Something else was in front, so nothing was typed.
    Held,
    /// Claude Code ended or stopped reading midway, and the rest was thrown away.
    Cut,
}

/// `draft`: somebody may have left a half-written line at the desk. `now`: don't wait for what
/// Claude Code does at the moment. Every key goes to Claude Code alone: once it has ended or left
/// the terminal to another program, the rest is dropped, or a shell would run it.
pub async fn message(
    cx: &Cx,
    screen: &Screen,
    text: &str,
    files: &[String],
    draft: bool,
    now: bool,
) -> Result<Said, hold::Closed> {
    // Something may have come up while this waited for its turn at the keyboard.
    if !screen::input(&screen.rows()) {
        return Ok(Said::Held);
    }
    if draft {
        // Ctrl+S puts the line aside, and Claude Code brings it back after the message.
        if !screen.type_in(cx, b"\x13").await? {
            return Ok(Said::Cut);
        }
        sleep(Duration::from_millis(80)).await;
    }
    let before = tail(&typed(&std::mem::replace(&mut *lock(&screen.last), text.to_owned())));
    // Claude Code puts a message back into its prompt when a hook of the person's blocks it, and
    // this one would be added to it. Ctrl+C empties the prompt.
    if !draft && !before.is_empty() && holds(&screen.rows(), &before) {
        if !screen.type_in(cx, b"\x03").await? {
            return Ok(Said::Cut);
        }
        until(screen, DRAW, |rows| !holds(rows, &before)).await;
    }
    for file in files {
        // As a file that is dragged in, so that a picture is attached.
        let pasted = format!("\x1b[200~{} \x1b[201~", dragged(file));
        if !screen.type_in(cx, pasted.as_bytes()).await? {
            return Ok(Said::Cut);
        }
        sleep(Duration::from_millis(150)).await;
    }
    let words = typed(text);
    for piece in pieces(&words) {
        // A line break is Ctrl+J, which starts a new line and sends nothing.
        if !screen.type_in(cx, piece.as_bytes()).await? {
            return Ok(Said::Cut);
        }
        sleep(Duration::from_millis(10)).await;
    }
    // Enter has to reach Claude Code on its own. What it reads in one go with the words, it takes
    // for a paste, and there Enter only starts a new line. So first see that it has drawn them.
    let end = tail(&words);
    let held = |rows: &[String]| !end.is_empty() && holds(rows, &end);
    let drawn = !end.is_empty() && until(screen, DRAW, held).await;
    sleep(Duration::from_millis(150)).await;
    // Neither the words nor the footer of the prompt: something else is in front, and Enter would
    // answer it.
    let rows = screen.rows();
    if !(drawn && held(&rows)) && (screen::mode(&rows).is_none() || screen::panel(&rows).is_some())
    {
        return Ok(Said::Kept);
    }
    if !screen.type_in(cx, b"\r").await? {
        return Ok(Said::Cut);
    }
    // `/exit` ends Claude Code, and its screen stays as it was.
    let sent = |rows: &[String]| !held(rows) || !system::alive(screen.program);
    let mut taken = until(screen, TAKE, sent).await;
    // Once more, if the prompt is still there with the words in it: no dialog is in front then.
    let rows = screen.rows();
    if !taken && screen::mode(&rows).is_some() && screen::panel(&rows).is_none() {
        taken = screen.type_in(cx, b"\r").await? && until(screen, TAKE, sent).await;
    }
    if taken && now {
        sleep(Duration::from_millis(200)).await;
        // Claude Code's "send now": Ctrl+X Ctrl+S.
        screen.type_in(cx, b"\x18\x13").await?;
    }
    Ok(if taken { Said::Sent } else { Said::Kept })
}

/// Types the sign-in code into the field that asks for it, as a paste, and Enter after it.
pub async fn code(cx: &Cx, screen: &Screen, code: &str) -> Got {
    if !screen::asks_code(&screen.rows()) {
        return no(Why::NotNow, "Nothing was sent: Claude Code doesn't ask for a code now.");
    }
    // Ctrl+U first: what was left in the field is not part of it.
    let pasted = if screen.paste() {
        format!("\x15\x1b[200~{code}\x1b[201~")
    } else {
        format!("\x15{code}")
    };
    for keys in [pasted.as_str(), "\r"] {
        match screen.type_in(cx, keys.as_bytes()).await {
            Ok(true) => sleep(Duration::from_millis(300)).await,
            Ok(false) => return no(Why::Gone, "Claude Code isn't in front now."),
            Err(_) => return no(Why::Gone, "This session has ended."),
        }
    }
    Got::Done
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
        // A last "\" would turn Enter into a line break. A last digit would rate the session, if
        // Claude Code asks just then how it went.
        _ if text.ends_with(|c: char| c == '\\' || c.is_ascii_digit()) => format!("{text} "),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_typed_so_that_it_is_only_words() {
        assert_eq!(typed("!ls"), " !ls");
        assert_eq!(typed("C:\\"), "C:\\ ");
        assert_eq!(typed("2"), "2 ");
        assert_eq!(typed("fix it\r\n"), "fix it");
    }
}
