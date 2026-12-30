// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A message from a phone, typed into Claude Code as somebody at the desk would.

use super::follow::UNTAKEN;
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
pub(super) const DRAW: Duration = Duration::from_secs(2);
/// How long it may take to clear its prompt, or to end, once it has Enter.
const TAKE: Duration = Duration::from_secs(5);

/// What became of a message.
#[derive(Clone, Copy)]
pub enum Said {
    /// Claude Code took it from its prompt.
    Sent,
    /// The words are still in the prompt, unsent.
    Kept,
    /// Something else was in front, so nothing was typed.
    Held,
    /// Somebody's unsent words stand in the prompt and couldn't be put aside: nothing was typed.
    Occupied,
    /// Claude Code ended or stopped reading midway, and the rest was thrown away.
    Cut,
    /// A stop came first, so nothing was typed.
    Stopped,
}

/// `draft`: somebody typed at the desk since the last message. `idle`: no turn runs. `now`:
/// don't wait for what Claude Code does at the moment. Every key goes to Claude Code alone: once it has ended or left
/// the terminal to another program, the rest is dropped, or a shell would run it.
pub async fn message(
    cx: &Cx,
    screen: &Screen,
    text: &str,
    files: &[String],
    draft: bool,
    idle: bool,
    now: bool,
) -> Result<Said, hold::Closed> {
    // Something may have come up while this waited for its turn at the keyboard.
    if !screen::input(&screen.rows()) {
        return Ok(Said::Held);
    }
    let rows = screen.rows();
    if screen::command_prompt(&rows) {
        return Ok(Said::Occupied);
    }
    let mut there = screen::prompt(&rows);
    let ours = lock(&screen.last).clone();
    // Claude Code puts a message back into its prompt when a hook of the person's blocks it, and
    // this one would be added to it. Ctrl+C empties the prompt, but it stops a turn too, so only
    // at rest and only while the prompt is exactly what that message was.
    let returned = there.is_some() && there == ours;
    let clear = returned && !draft && idle && !turns(&rows);
    // A draft that the person put aside with Ctrl+S themselves: another Ctrl+S would bring it back
    // under the message, or lose it for a line that stands there. So bring it back first, and it
    // is theirs like any other line.
    if !clear && stashed(&rows) {
        if !there.as_deref().is_some_and(empty) {
            return Ok(Said::Occupied);
        }
        if !screen.type_in(cx, b"\x13").await? {
            return Ok(Said::Cut);
        }
        sleep(Duration::from_millis(150)).await;
        there = screen::prompt(&screen.rows());
    }
    let mut aside = false;
    if clear {
        if !screen.type_in(cx, b"\x03").await? {
            return Ok(Said::Cut);
        }
        until(screen, DRAW, |rows| screen::prompt(rows) != there).await;
    } else if there.as_deref() != Some("❯") {
        // Whatever stands there is somebody's, or an example that Claude Code shows in an empty
        // prompt, where this key does nothing. Ctrl+S puts it aside, and Claude Code brings it
        // back after the message.
        if !screen.type_in(cx, b"\x13").await? {
            return Ok(Said::Cut);
        }
        sleep(Duration::from_millis(150)).await;
        let left = screen::prompt(&screen.rows());
        if left.as_deref().is_some_and(pasted_in) {
            return Ok(Said::Occupied);
        }
        aside = left != there;
    }
    // There the words would be a command of the person's shell, waiting for their Enter.
    if screen::command_prompt(&screen.rows()) {
        return Ok(Said::Occupied);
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
    // Once a line was put aside, a paste in the prompt says nothing about this message.
    let held = |rows: &[String]| {
        !end.is_empty()
            && screen::prompt(rows)
                .is_some_and(|held| held.ends_with(&end) || !aside && pasted_in(&held))
    };
    let drawn = !end.is_empty() && until(screen, DRAW, held).await;
    sleep(Duration::from_millis(150)).await;
    // Neither the words nor the footer of the prompt: something else is in front, and Enter would
    // answer it.
    let rows = screen.rows();
    if !(drawn && held(&rows)) && (screen::mode(&rows).is_none() || screen::panel(&rows).is_some())
    {
        return Ok(Said::Kept);
    }
    let entered = screen::prompt(&rows).filter(|_| held(&rows));
    // What was put aside comes back once the message is taken, and can look just like it: then
    // only the notice that goes with it says so, and nothing in the prompt is this message.
    let marked = aside && stashed(&rows);
    lock(&screen.last).clone_from(if aside { &None } else { &entered });
    if !screen.type_in(cx, b"\r").await? {
        return Ok(Said::Cut);
    }
    // Taken once the prompt is no longer what it was at Enter: Claude Code may bring a paste back
    // at once, which looks much the same. `/exit` ends it, and its screen stays as it was.
    let sent = |rows: &[String]| {
        let gone = match &entered {
            Some(entered) => screen::prompt(rows).as_ref() != Some(entered),
            None => !held(rows),
        };
        gone || marked && !stashed(rows) || !system::alive(screen.program)
    };
    let mut taken = until(screen, TAKE, sent).await;
    // Once more, if the prompt is still exactly that: no dialog is in front then.
    let rows = screen.rows();
    if !taken && screen::mode(&rows).is_some() && screen::panel(&rows).is_none() {
        taken = screen.type_in(cx, b"\r").await? && until(screen, TAKE, sent).await;
    }
    if taken && now {
        // Claude Code's "send now": Ctrl+X Ctrl+S.
        screen.type_in(cx, b"\x18\x13").await?;
    }
    Ok(if taken { Said::Sent } else { Said::Kept })
}

/// What a phone that sent a message hears.
pub fn got(said: Result<Said, hold::Closed>) -> Got {
    match said {
        Ok(Said::Sent) => Got::Done,
        Ok(Said::Kept) => {
            no(Why::NotNow, "Your message waits in Claude Code's prompt. Look at the terminal.")
        }
        Ok(Said::Occupied) => no(
            Why::NotNow,
            "Something unsent stands in Claude Code's prompt, so nothing was typed.",
        ),
        Ok(Said::Stopped) => no(Why::NotNow, UNTAKEN),
        Ok(Said::Held) => no(Why::NotNow, "Claude Code asks in the terminal. Answer that first."),
        Ok(Said::Cut) => {
            no(Why::Gone, "Claude Code stopped reading. The rest of the message was dropped.")
        }
        Err(hold::Closed) => no(Why::Gone, "This session has ended."),
    }
}

/// Empties the prompt of the message that was just typed and not taken, where that is sure: the
/// prompt is exactly what it was at Enter, nothing is in front of it and no turn runs.
pub async fn take_out(cx: &Cx, screen: &Screen, idle: bool) -> bool {
    let ours = lock(&screen.last).clone();
    let rows = screen.rows();
    let in_front = screen::mode(&rows).is_some() && screen::panel(&rows).is_none();
    let sure = idle && in_front && !turns(&rows) && ours.is_some() && screen::prompt(&rows) == ours;
    sure && matches!(screen.type_in(cx, b"\x03").await, Ok(true))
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
pub(super) async fn until(screen: &Screen, most: Duration, so: impl Fn(&[String]) -> bool) -> bool {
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
pub(super) fn tail(words: &str) -> String {
    let packed: Vec<char> = packed(words).chars().collect();
    packed[packed.len().saturating_sub(24)..].iter().collect()
}

/// A message as the prompt is read.
pub(super) fn packed(words: &str) -> String {
    words.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

/// Whether nothing stands in the prompt. While messages wait, it says there how to take them back.
pub(super) fn empty(held: &str) -> bool {
    held == "❯" || held.contains("pressuptoeditqueued")
}

/// Whether the prompt shows the sign of a paste or a picture, which stands for more than it shows.
pub(super) fn pasted_in(held: &str) -> bool {
    held.contains("[pastedtext#") || held.contains("[image#")
}

/// What Claude Code says below its prompt, without spaces.
fn footer(rows: &[String]) -> String {
    let rule = |row: &String| row.trim_start().starts_with("────");
    let below = rows.iter().rposition(rule).map_or(0, |at| at + 1);
    rows[below..].concat().split_whitespace().collect()
}

/// Whether Claude Code holds a draft that somebody put aside. It says so below its prompt, or,
/// where other notices are there, on the row above it.
pub(super) fn stashed(rows: &[String]) -> bool {
    let above = rows
        .iter()
        .rev()
        .skip_while(|row| !row.trim_start().starts_with("────"))
        .skip(1)
        .skip_while(|row| !row.trim_start().starts_with("────"))
        .skip(1)
        .find(|row| !row.trim().is_empty());
    let above = above.is_some_and(|row| row.trim_end().ends_with("draft stashed"));
    above || footer(rows).contains("draftstashed")
}

/// Whether the footer says that a turn runs. A narrow terminal cuts these words.
pub(super) fn turns(rows: &[String]) -> bool {
    let (footer, words) = (footer(rows), "esctointerrupt");
    let cut = |part: &str| {
        part.split_once('…').is_some_and(|(cut, _)| !cut.is_empty() && words.starts_with(cut))
    };
    footer.contains(words) || footer.split('·').any(cut)
}

/// The text as keys that only write it.
pub(super) fn typed(text: &str) -> String {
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

    #[test]
    fn a_turn_and_a_paste_show_on_the_screen() {
        let rows = |footer: &str| {
            let rule = "\u{2500}".repeat(20);
            ["esc to interrupt", &rule, "\u{276f} [Pasted text #1 +40 lines]", &rule, footer]
                .map(str::to_owned)
        };
        assert!(turns(&rows("  manual mode on \u{b7} esc to interrupt")));
        assert!(turns(&rows("  bypass permissions on \u{b7} esc to i\u{2026}")));
        assert!(!turns(&rows("  bypass permissions on \u{b7} \u{2193} to man\u{2026}")));
        // Only the footer says it, not what the conversation shows above the prompt.
        assert!(!turns(&rows("  manual mode on")));
        assert!(stashed(&rows("  ? for shortcuts      draft stashed ")));
        assert!(!stashed(&rows("  ? for shortcuts")));
        let mut above = rows("  ? for shortcuts");
        above[0] = "              \u{25d0} medium \u{b7} /effort \u{b7} draft stashed".to_owned();
        assert!(stashed(&above));
        assert!(pasted_in(&screen::prompt(&rows("")).unwrap()));
    }
}
