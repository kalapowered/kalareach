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
    /// It shows its own help.
    Help,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub pico: bool,
    /// ^T opens a menu to run a command, and spelling is in there: GNU nano 5 and later.
    pub menu: bool,
    pub prompt: Prompt,
    /// The file has a name, so saving doesn't ask for one.
    pub named: bool,
    /// The title says that there are changes to save.
    pub modified: bool,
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
    if let Some(read) = help_of(view, &plain) {
        return Some(read);
    }
    let rest = head.strip_prefix(if pico { "UW PICO" } else { "GNU nano" })?.trim_start();
    let (version, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    let name = rest.trim().trim_start_matches("File:").trim_start();
    // Set apart from the name, so that a file called `lastModified` isn't taken for a changed one.
    let modified = name == "Modified" || name.ends_with(" Modified") || name.ends_with('*');
    let name = match modified {
        true => name.trim_end_matches("Modified").trim_end_matches('*').trim_end(),
        false => name,
    };
    let name = if name == "New Buffer" { "" } else { name };

    // pico and nano before version 5 leave a row empty under the title.
    let major = version.split('.').next().and_then(|major| major.parse::<u32>().ok());
    let old = pico || major.is_some_and(|major| major < 5);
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
    // The file's own name: a path, as of a file sent from a phone, is too long for a title.
    let file = name.rsplit('/').find(|part| !part.is_empty()).unwrap_or_default();
    // nano marks its own long lines, and none of its rows runs on.
    let screen = ScreenText { title: file.to_owned(), rows, cursor, status, wraps: Vec::new() };
    let menu = !old;
    let state = State { pico, menu, prompt, named: !name.is_empty(), modified };
    Some(Read { screen, state, top: top as u16 })
}

/// nano's help has a title of its own, pico's keeps the title of the file. Both say at the bottom
/// how to leave it.
fn help_of(view: &View, plain: &[String]) -> Option<Read> {
    let head = plain.first()?.trim();
    let pico = head.starts_with("UW PICO");
    let end = plain.len().checked_sub(2)?;
    let bottom = |wanted| plain[end..].iter().any(|row| row.contains(wanted));
    let nano = head.to_ascii_lowercase().ends_with("help text") && bottom("^X Close");
    if !(nano || pico && bottom("^X Exit Help")) {
        return None;
    }
    let first = (1..end).find(|&row| !plain[row].is_empty())?;
    let last = (first..end).rev().find(|&row| !plain[row].is_empty())?;
    let mut rows = view.rows();
    rows.truncate(last + 1);
    rows.drain(..first);
    let title = "Help".into();
    let screen = ScreenText { title, rows, cursor: None, status: String::new(), wraps: Vec::new() };
    let state = State { pico, menu: false, prompt: Prompt::Help, named: false, modified: false };
    Some(Read { screen, state, top: first as u16 })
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
                fill("nano/insert", "Read file", "^R", "", "File name"),
                button("nano/position", "Cursor position", "^C", ""),
                button("nano/spell", "Check spelling", "^T", ""),
                button("nano/help", "Help", "^G", "help"),
                button("nano/up", "Up", "↑", ""),
                button("nano/down", "Down", "↓", ""),
                button("nano/left", "Left", "←", ""),
                button("nano/right", "Right", "→", ""),
                button("nano/word-left", "Word left", "^←", ""),
                button("nano/word-right", "Word right", "^→", ""),
            ];
            if !state.pico {
                all.insert(7, fill("nano/line", "Go to line", "^_", "", "Line number"));
            }
            all
        }
        Prompt::YesNo => {
            vec![button("nano/yes", "Yes", "Y", "save"), button("nano/no", "No", "N", ""), cancel]
        }
        Prompt::Name => vec![button("nano/ok", "Save", "Enter", "save"), cancel],
        Prompt::Help => vec![
            button("nano/close", "Close help", "^X", "exit"),
            button("nano/page-up", "Page up", "^Y", ""),
            button("nano/page-down", "Page down", "^V", ""),
        ],
        Prompt::Line => vec![button("nano/ok", "OK", "Enter", ""), cancel],
    }
}

/// What to type for a button.
pub fn keys(command: &str, value: &str, state: State, app_cursor: bool) -> Option<Vec<u8>> {
    let typed = |key: &str| key.as_bytes().to_vec();
    Some(match command.strip_prefix("nano/")? {
        "save" if state.named => typed("\x0f\r"),
        "save" => typed("\x0f"),
        "exit" | "close" => typed("\x18"),
        "find" => typed(&format!("\x17{value}\r")),
        "cut" => typed("\x0b"),
        "paste" => typed("\x15"),
        "page-up" => typed("\x19"),
        "page-down" => typed("\x16"),
        "line" => typed(&format!("\x1f{value}\r")),
        "justify" => typed("\x0a"),
        // pico reads it into the open file. nano does too, unless it was asked for a new one.
        "insert" => typed(&format!("\x12{value}\r")),
        "position" => typed("\x03"),
        "spell" if state.menu => typed("\x14\x14"),
        "spell" => typed("\x14"),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// What the screen says after each step of a recording of nano and of macOS's pico. Run with
    /// `KR_BLESS=1` to write the files again.
    #[test]
    fn reads_recordings() {
        let nano = [708, 823, 917, 1300, 1758, 2147, 2561, 2637, 2708, 2752, 4498, 5176, 5254];
        let pico = [1353, 1939, 2914, 2995, 3472, 4194, 4200, 4433, 4830];
        golden("nano", &nano);
        golden("pico", &pico);
        golden("pico-help", &[2786]);
    }

    fn golden(name: &str, cuts: &[usize]) {
        let folder = format!("{}/testdata/term", env!("CARGO_MANIFEST_DIR"));
        let output = std::fs::read(format!("{folder}/{name}.raw")).unwrap();
        let mut view = View::new(kr_wire::TermSize { cols: 80, rows: 24 }, 0, "");
        let mut fed = 0;
        let mut text = String::new();
        for &cut in cuts {
            view.output(&output[fed..cut]);
            fed = cut;
            text += &format!("== after {cut} bytes\n");
            let Some(Read { screen, state, top }) = read(&view) else {
                text += "not nano\n";
                continue;
            };
            let cursor = screen.cursor.map(|c| (c.row, c.col));
            text += &format!(
                "title {:?}, status {:?}, cursor {cursor:?}, top {top}, {:?}\n",
                screen.title, screen.status, state.prompt
            );
            for row in &screen.rows {
                text += &format!("|{}\n", plain(row));
            }
        }
        let expected = format!("{folder}/{name}.txt");
        if std::env::var_os("KR_BLESS").is_some() {
            std::fs::write(&expected, &text).unwrap();
        }
        assert_eq!(text, std::fs::read_to_string(&expected).unwrap_or_default(), "{name}");
    }

    fn plain(styled: &str) -> String {
        let mut parts = styled.split('\x1b');
        let mut out = parts.next().unwrap_or_default().to_owned();
        out.extend(parts.map(|part| part.split_once('m').map_or("", |(_, text)| text)));
        out
    }
}
