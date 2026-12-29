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
        | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{feff}'
        | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}'
    )
}

#[cfg(test)]
mod tests {
    use super::plain_name;

    #[test]
    fn hostile_names_become_plain() {
        assert_eq!(plain_name("Riley's iPhone", "Phone"), "Riley's iPhone");
        assert_eq!(plain_name("a\x1b]0;x\x07\n b\u{202e}c", "Phone"), "a]0;x bc");
        assert_eq!(plain_name(" \u{200b}\r\n ", "Phone"), "Phone");
        assert_eq!(plain_name(&"x".repeat(90), "Phone").len(), 40);
        // A zero width joiner holds an emoji together.
        assert_eq!(plain_name("👩\u{200d}💻", "Phone"), "👩\u{200d}💻");
    }
}
