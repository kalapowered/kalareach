// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! nano, and pico which macOS calls nano: its text without its own title and key rows, what it
//! asks, and the keys for its buttons.

use crate::agents::{button, fill};
use crate::term::{View, key_bytes};
use kr_wire::{PaletteCommand, ScreenText, Spot};

/// What nano waits for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Prompt {
    /// Nothing: the person edits the text.
    #[default]
    Text,
    /// "Save modified buffer?" and other questions with yes and no.
    YesNo,
    /// The name to write the file as.
    Name,
    /// A search, a line number and the like.
    Line,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub pico: bool,
    pub prompt: Prompt,
    /// The file has a name, so saving doesn't ask for one.
    pub named: bool,
}

pub struct Read {
    pub screen: ScreenText,
    pub state: State,
    /// The row of the screen that the first row of the text is on.
    pub top: u16,
}

/// Reads a screen that nano or pico drew. Nothing for any other screen.
pub fn read(view: &View) -> Option<Read> {
    let plain = view.text_rows();
    let head = plain.first()?.trim();
    let pico = head.starts_with("UW PICO");
    let rest = head.strip_prefix(if pico { "UW PICO" } else { "GNU nano" })?.trim_start();
    let (version, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    let name = rest.trim().trim_start_matches("File:").trim_start();
    let name = name.trim_end_matches("Modified").trim_end_matches('*').trim_end();
    let name = if name == "New Buffer" { "" } else { name };

    // pico and nano before version 5 leave a row empty under the title.
    let old = pico || version.split('.').next().is_some_and(|major| major < "5");
    let top = 1 + usize::from(old && plain.get(1).is_some_and(|row| row.is_empty()));
    let height = plain.len();
    let keys = |row: &String| {
        let row = row.trim_start();
        ["^", "M-", "Y ", "N "].iter().any(|start| row.starts_with(start))
    };
    let help = height >= 8 && plain[height - 2..].iter().any(keys);
    let message = plain.last().is_some_and(|row| row.trim_start().starts_with("[ "));
    let bottom = if help { height - 3 } else { height - usize::from(message) };
    let line = plain.get(bottom).map_or("", String::as_str);
    // A message is centred in brackets. A question starts at the left.
    let asks = !line.is_empty() && !line.starts_with([' ', '[']) && (help || message);
    let status = line.trim().trim_start_matches("[ ").trim_end_matches(" ]").to_owned();
    let prompt = match () {
        () if !asks => Prompt::Text,
        () if status.starts_with("Save modified buffer") || status.contains("this instance?") => {
            Prompt::YesNo
        }
        () if status.starts_with("File Name to") || status.starts_with("Write Selection") => {
            Prompt::Name
        }
        () => Prompt::Line,
    };

    let (row, col) = view.cursor();
    let inside = (top..bottom).contains(&usize::from(row));
    let cursor = inside.then(|| Spot { row: u32::from(row) - top as u32, col: col.into() });
    let mut rows = view.rows();
    rows.truncate(bottom);
    rows.drain(..top.min(rows.len()));
    let used = (top..bottom).rev().find(|&row| view.row_end(row as u16) > 0);
    let used = used.map_or(0, |row| row + 1 - top);
    rows.truncate(used.max(cursor.map_or(0, |cursor| cursor.row as usize + 1)));
    let screen = ScreenText { title: name.to_owned(), rows, cursor, status };
    let state = State { pico, prompt, named: !name.is_empty() };
    Some(Read { screen, state, top: top as u16 })
}

pub fn palette(state: State) -> Vec<PaletteCommand> {
    let cancel = button("nano/cancel", "Cancel", "^C", "");
    match state.prompt {
        Prompt::Text => {
            let mut all = vec![
                button("nano/save", "Save", "^O", "save"),
                button("nano/exit", "Exit", "^X", "exit"),
                fill("nano/find", "Find", "^W", "search", "Text to find"),
                button("nano/cut", "Cut line", "^K", ""),
                button("nano/paste", "Paste", "^U", "paste"),
                button("nano/page-up", "Page up", "^Y", ""),
                button("nano/page-down", "Page down", "^V", ""),
                button("nano/justify", "Justify", "^J", ""),
                button("nano/help", "Help", "^G", "help"),
                button("nano/up", "Up", "↑", ""),
                button("nano/down", "Down", "↓", ""),
                button("nano/left", "Left", "←", ""),
                button("nano/right", "Right", "→", ""),
            ];
            if !state.pico {
                all.insert(7, fill("nano/line", "Go to line", "^_", "", "Line number"));
                all.push(button("nano/word-left", "Word left", "^←", ""));
                all.push(button("nano/word-right", "Word right", "^→", ""));
            }
            all
        }
        Prompt::YesNo => {
            vec![button("nano/yes", "Yes", "Y", "save"), button("nano/no", "No", "N", ""), cancel]
        }
        Prompt::Name => vec![button("nano/ok", "Save", "Enter", "save"), cancel],
        Prompt::Line => vec![button("nano/ok", "OK", "Enter", ""), cancel],
    }
}

/// What to type for a button.
pub fn keys(command: &str, value: &str, state: State, app_cursor: bool) -> Option<Vec<u8>> {
    let typed = |key: &str| key.as_bytes().to_vec();
    Some(match command.strip_prefix("nano/")? {
        "save" if state.named => typed("\x0f\r"),
        "save" => typed("\x0f"),
        "exit" => typed("\x18"),
        "find" => typed(&format!("\x17{value}\r")),
        "cut" => typed("\x0b"),
        "paste" => typed("\x15"),
        "page-up" => typed("\x19"),
        "page-down" => typed("\x16"),
        "line" => typed(&format!("\x1f{value}\r")),
        "justify" => typed("\x0a"),
        "help" => typed("\x07"),
        "word-left" => typed("\x1b[1;5D"),
        "word-right" => typed("\x1b[1;5C"),
        "yes" => typed("y"),
        "no" => typed("n"),
        "cancel" => typed("\x03"),
        "ok" => typed("\r"),
        key @ ("up" | "down" | "left" | "right") => key_bytes(key, app_cursor)?,
        _ => return None,
    })
}
