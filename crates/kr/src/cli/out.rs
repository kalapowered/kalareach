// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Small things for what is printed: colours where they help, plain when piped, and times in words.

use std::io::IsTerminal;

#[derive(Clone, Copy)]
pub enum Tone {
    Plain,
    Good,
    Look,
    Bad,
    Faint,
}

/// Colours only on a terminal, and not for somebody who asked for none.
pub fn colours() -> bool {
    std::io::stdout().is_terminal()
        && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
        && std::env::var_os("TERM").is_none_or(|term| term != "dumb")
}

pub fn paint(text: &str, tone: Tone, colours: bool) -> String {
    let code = match tone {
        Tone::Plain => return text.to_owned(),
        Tone::Good => "32",
        Tone::Look => "1;33",
        Tone::Bad => "31",
        Tone::Faint => "2",
    };
    if colours { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_owned() }
}

/// Text that came from somewhere else, safe to print.
pub fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// "40 s", "5 min", "3 h", "2 days".
pub fn length(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min", seconds / 60),
        3600..172_800 => format!("{} h", seconds / 3600),
        _ => format!("{} days", seconds / 86_400),
    }
}

/// A folder as a person writes it.
pub fn folder(folder: &str, home: &str) -> String {
    match folder.strip_prefix(home) {
        Some("") => "~".to_owned(),
        Some(rest) if rest.starts_with(['/', '\\']) && !home.is_empty() => format!("~{rest}"),
        _ => folder.to_owned(),
    }
}

/// Cut to a width, keeping the start.
pub fn fit(text: &str, width: usize) -> String {
    match text.char_indices().nth(width) {
        Some(_) => {
            let keep = text.char_indices().nth(width.saturating_sub(1)).map_or(0, |(at, _)| at);
            format!("{}…", &text[..keep])
        }
        None => text.to_owned(),
    }
}
