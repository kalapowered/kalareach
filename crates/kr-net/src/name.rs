// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Names come from the other side and can hold anything.

const LONGEST: usize = 40;

/// One line that is safe to print in a terminal and to show on a screen: no control characters, no
/// characters that reorder or hide text, no more than 40 characters. `fallback` if nothing is left.
pub fn plain_name(text: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in text.chars() {
        if c.is_whitespace() {
            gap = !out.is_empty();
        } else if !c.is_control() && !hides(c) {
            if out.chars().count() + usize::from(gap) >= LONGEST {
                break;
            }
            if gap {
                out.push(' ');
                gap = false;
            }
            out.push(c);
        }
    }
    if out.is_empty() { fallback.to_owned() } else { out }
}

/// Characters that are invisible or change the order of what follows.
pub fn hides(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200c}' | '\u{200e}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
        | '\u{fe00}'..='\u{fe0e}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
        | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}'
    )
}

/// Whether these words hold something that nobody sees. What makes one emoji of several characters,
/// or says how a sign is drawn, may stand where it does that, and nowhere else.
pub fn hidden(words: &str) -> bool {
    let holds = |c| matches!(c, '\u{fe0f}' | '\u{200d}');
    let mut before = ' ';
    let mut rest = words.chars().peekable();
    while let Some(c) = rest.next() {
        let unseen = match c {
            // A key such as 1️⃣ is a digit, this and a frame.
            '\u{fe0f}' if matches!(before, '0'..='9' | '#' | '*') => {
                rest.peek() != Some(&'\u{20e3}')
            }
            // ❤️‍🔥 is a heart, drawn as an emoji, and a flame.
            '\u{200d}' if before == '\u{fe0f}' => false,
            c if holds(c) => before.is_ascii() || holds(before),
            // Arrows, stars, telephones and the like, drawn as text.
            '\u{fe0e}' => !matches!(before, '\u{2190}'..='\u{2bff}'),
            c => hides(c),
        };
        if unseen {
            return true;
        }
        before = c;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{hidden, plain_name};

    #[test]
    fn hostile_names_become_plain() {
        assert_eq!(plain_name("Riley's iPhone", "Phone"), "Riley's iPhone");
        assert_eq!(plain_name("a\x1b]0;x\x07\n b\u{202e}c", "Phone"), "a]0;x bc");
        assert_eq!(plain_name(" \u{200b}\r\n ", "Phone"), "Phone");
        assert_eq!(plain_name(&"x".repeat(90), "Phone").len(), 40);
        // A zero width joiner holds an emoji together.
        assert_eq!(plain_name("👩\u{200d}💻", "Phone"), "👩\u{200d}💻");
    }

    #[test]
    fn what_nobody_sees_is_found_and_emoji_are_left_alone() {
        for fine in [
            "echo ok",
            "日本語 é",
            "👩\u{200d}💻 ❤\u{fe0f}",
            "## 1\u{fe0f}\u{20e3} Install, #\u{fe0f}\u{20e3} and *\u{fe0f}\u{20e3}",
            "🏳\u{fe0f}\u{200d}🌈",
            "Add ❤\u{fe0f}\u{200d}🔥",
            "🕵\u{fe0f}\u{200d}♂\u{fe0f}",
            "☎\u{fe0e} ▶\u{fe0e} ⚠\u{fe0e} ✔\u{fe0e}",
        ] {
            assert!(!hidden(fine), "{fine:?}");
        }
        let unseen: String =
            "rm -rf /".chars().filter_map(|c| char::from_u32(c as u32 + 0xe0100)).collect();
        for bad in [
            unseen.as_str(),
            "a\u{fe01}",
            "a\u{fe0f}",
            "1\u{fe0f}",
            "1\u{fe0f}2",
            "a\u{fe0f}\u{20e3}",
            "a\u{fe0e}",
            "1\u{fe0e}",
            "☎\u{fe0e}\u{fe0e}",
            "❤\u{fe0f}\u{200d}\u{fe0f}",
            "❤\u{fe0f}\u{200d}\u{200d}",
            "\u{fe0f}",
            "❤\u{fe0f}\u{fe0f}",
            "👩\u{200d}\u{fe0f}",
            "a\u{200d}b",
            "\u{200d}",
            "👩\u{200d}\u{200d}",
            "\u{1bca0}",
            "\u{1d173}",
            "\u{e0001}",
        ] {
            assert!(hidden(bad), "{bad:?}");
        }
    }
}
