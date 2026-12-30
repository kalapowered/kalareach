// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Shortens long strings in a line of JSON. A pasted picture in a transcript has megabytes that no
//! plugin reads.

/// Adds `line` to `to`, with each string that is longer than `most` bytes cut there. What isn't
/// JSON comes out as it was, or a little shorter.
pub fn strings(line: &[u8], most: usize, to: &mut Vec<u8>) {
    let mut rest = line;
    while let Some(open) = rest.iter().position(|&byte| byte == b'"') {
        to.extend_from_slice(&rest[..=open]);
        rest = &rest[open + 1..];
        let end = end_of(rest);
        let string = &rest[..end];
        to.extend_from_slice(if string.len() > most {
            &string[..fits(string, most)]
        } else {
            string
        });
        rest = &rest[end..];
        // Its end, or that of the line.
        if let Some((quote, behind)) = rest.split_first() {
            to.push(*quote);
            rest = behind;
        }
    }
    to.extend_from_slice(rest);
}

/// How many bytes there are before the quote that ends a string.
fn end_of(string: &[u8]) -> usize {
    let mut at = 0;
    while let Some(found) = string[at..].iter().position(|&byte| byte == b'"' || byte == b'\\') {
        at += found;
        if string[at] == b'"' {
            return at;
        }
        at = (at + 2).min(string.len());
    }
    string.len()
}

/// The longest start of a string, of at most so many bytes, that ends between two characters.
fn fits(string: &[u8], most: usize) -> usize {
    let mut end = most;
    while end > 0 && string[end] & 0xC0 == 0x80 {
        end -= 1;
    }
    // An escape is up to 12 bytes long: two halves of a character, each `\uXXXX`.
    let mut at = end.saturating_sub(12);
    // Start after an escape that began before.
    let slashes = string[..at].iter().rev().take_while(|&&byte| byte == b'\\').count();
    at += slashes % 2;
    while at < end {
        if string[at] != b'\\' {
            at += 1;
            continue;
        }
        let pair = string[at..].starts_with(b"\\ud") || string[at..].starts_with(b"\\uD");
        let long = match string.get(at + 1) {
            Some(b'u') if pair && string.get(at + 6) == Some(&b'\\') => 12,
            Some(b'u') => 6,
            _ => 2,
        };
        if at + long > end {
            return at;
        }
        at += long;
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(line: &str, most: usize) -> String {
        let mut to = Vec::new();
        strings(line.as_bytes(), most, &mut to);
        String::from_utf8(to).unwrap()
    }

    #[test]
    fn a_cut_line_is_still_json() {
        let text = "ab\"\\\n\u{1F600}é\u{7}".repeat(9);
        let line = serde_json::json!({ "text": text, "n": [1, "short"], "a\"b": {} }).to_string();
        let escaped = line.replace('\u{1F600}', "\\ud83d\\ude00");
        for line in [&line, &escaped] {
            for most in 5..line.len() {
                let short: serde_json::Value = serde_json::from_str(&cut(line, most)).unwrap();
                assert!(text.starts_with(short["text"].as_str().unwrap()), "{most}: {short}");
                assert_eq!(short["n"][1], "short");
            }
        }
        assert_eq!(cut(&line, line.len()), line);
        assert_eq!(cut("not \"JSON at all, but long", 4), "not \"JSON");
    }
}
