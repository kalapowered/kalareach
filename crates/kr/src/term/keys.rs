// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a terminal sends when a key is pressed.

/// The bytes that a terminal sends for a key such as "up", "ctrl+o", "alt+right", "enter" or "x".
/// Nothing for a name that isn't a key.
///
/// `app_cursor`: the program asked for the other kind of arrow keys (DECCKM).
pub fn key_bytes(key: &str, app_cursor: bool) -> Option<Vec<u8>> {
    let (mut shift, mut alt, mut ctrl) = (false, false, false);
    let mut name = key;
    // A "+" on its own, or after the last modifier, is the key itself.
    while let Some((modifier, rest)) = name.split_once('+').filter(|(_, rest)| !rest.is_empty()) {
        match modifier {
            "shift" => shift = true,
            "alt" => alt = true,
            "ctrl" => ctrl = true,
            _ => return None,
        }
        name = rest;
    }
    // Arrows and the keys around them say their modifiers as a number.
    let number = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let letter = |last: char| {
        if number > 1 {
            format!("\x1b[1;{number}{last}")
        } else if app_cursor || matches!(last, 'P'..='S') {
            format!("\x1bO{last}")
        } else {
            format!("\x1b[{last}")
        }
    };
    let tilde = |code: u8| {
        if number > 1 { format!("\x1b[{code};{number}~") } else { format!("\x1b[{code}~") }
    };
    let special = match name {
        "up" => Some(letter('A')),
        "down" => Some(letter('B')),
        "right" => Some(letter('C')),
        "left" => Some(letter('D')),
        "home" => Some(letter('H')),
        "end" => Some(letter('F')),
        "f1" => Some(letter('P')),
        "f2" => Some(letter('Q')),
        "f3" => Some(letter('R')),
        "f4" => Some(letter('S')),
        "insert" => Some(tilde(2)),
        "delete" => Some(tilde(3)),
        "pageup" => Some(tilde(5)),
        "pagedown" => Some(tilde(6)),
        "f5" => Some(tilde(15)),
        "f6" => Some(tilde(17)),
        "f7" => Some(tilde(18)),
        "f8" => Some(tilde(19)),
        "f9" => Some(tilde(20)),
        "f10" => Some(tilde(21)),
        "f11" => Some(tilde(23)),
        "f12" => Some(tilde(24)),
        _ => None,
    };
    if let Some(special) = special {
        return Some(special.into_bytes());
    }
    let mut bytes = match name {
        "enter" => vec![b'\r'],
        "tab" if shift => b"\x1b[Z".to_vec(),
        "tab" => vec![b'\t'],
        "escape" | "esc" => vec![0x1b],
        "backspace" if ctrl => vec![0x08],
        "backspace" => vec![0x7f],
        "space" if ctrl => vec![0],
        "space" => vec![b' '],
        _ => {
            let mut chars = name.chars();
            let c = chars.next().filter(|c| chars.next().is_none() && !c.is_control())?;
            if ctrl {
                vec![control(c)?]
            } else if shift {
                c.to_uppercase().collect::<String>().into_bytes()
            } else {
                c.to_string().into_bytes()
            }
        }
    };
    // Alt sends an escape first.
    if alt {
        bytes.insert(0, 0x1b);
    }
    Some(bytes)
}

fn control(c: char) -> Option<u8> {
    match c {
        'a'..='z' | 'A'..='Z' => Some(c as u8 & 0x1f),
        '@' | '[' | '\\' | ']' | '^' | '_' => Some(c as u8 & 0x1f),
        ' ' => Some(0),
        '/' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}
