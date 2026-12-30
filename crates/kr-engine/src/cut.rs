// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Shortens long strings in JSON. A pasted picture in a transcript has megabytes that no plugin
//! reads.

use crate::api::CUT;
use ring::digest::{SHA256, digest};
use std::borrow::Cow;
use std::fmt::Write;

/// Adds `line` to `to`, with each string that has more than `most` bytes cut as [`CUT`] says.
pub fn strings(line: &[u8], most: usize, to: &mut Vec<u8>) {
    let mut rest = line;
    while let Some(open) = rest.iter().position(|&byte| byte == b'"') {
        to.extend_from_slice(&rest[..open]);
        rest = &rest[open..];
        let end = end_of(rest);
        let (string, behind) = rest.split_at(end);
        // Its two quotes, and escapes only make it longer.
        match (string.len() > most + 2).then(|| short(string, most)).flatten() {
            Some(short) => to.extend_from_slice(&short),
            None => to.extend_from_slice(string),
        }
        rest = behind;
    }
    to.extend_from_slice(rest);
}

/// Where a string that begins with its quote ends.
fn end_of(string: &[u8]) -> usize {
    let mut at = 1;
    while let Some(found) = string[at..].iter().position(|&byte| byte == b'"' || byte == b'\\') {
        at += found;
        if string[at] == b'"' {
            return at + 1;
        }
        at = (at + 2).min(string.len());
    }
    string.len()
}

/// A string in short, as JSON. None if it isn't too long, or has no end.
fn short(string: &[u8], most: usize) -> Option<Vec<u8>> {
    let whole: Cow<str> = match serde_json::from_slice::<String>(string) {
        Ok(whole) => whole.into(),
        // Half of a letter in it: JavaScript writes such a one, and no plugin can read it.
        Err(_) if string.ends_with(b"\"") => {
            let inner = &string[1..string.len() - 1];
            return Some(noted("", inner, ""));
        }
        Err(_) => return None,
    };
    if whole.len() <= most {
        return None;
    }
    let start = whole.floor_char_boundary(most / 2);
    let end = whole.ceil_char_boundary(whole.len() - (most - most / 2));
    Some(noted(&whole[..start], whole.as_bytes(), &whole[end..]))
}

fn noted(start: &str, whole: &[u8], end: &str) -> Vec<u8> {
    let mut text = format!("{start}{CUT}{} ", whole.len());
    for byte in &digest(&SHA256, whole).as_ref()[..8] {
        let _ = write!(text, "{byte:02x}");
    }
    text.push(CUT);
    text.push_str(end);
    serde_json::to_vec(&text).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn cut(line: &str, most: usize) -> String {
        let mut to = Vec::new();
        strings(line.as_bytes(), most, &mut to);
        String::from_utf8(to).unwrap()
    }

    #[test]
    fn a_cut_line_is_still_json() {
        let text = "ab\"\\\n\u{1F600}é\u{7}".repeat(9);
        let line = json!({ "text": text, "n": [1, "short"], "a\"b": {} }).to_string();
        let escaped = line.replace('\u{1F600}', "\\ud83d\\ude00");
        for line in [&line, &escaped] {
            for most in 5..text.len() {
                let short: Value = serde_json::from_str(&cut(line, most)).unwrap();
                let parts: Vec<&str> = short["text"].as_str().unwrap().split(CUT).collect();
                let [start, note, end] = parts[..] else { panic!("{most}: {short}") };
                assert!(text.starts_with(start) && text.ends_with(end), "{most}: {short}");
                assert!(start.len() + end.len() <= most, "{most}: {short}");
                assert!(note.starts_with(&format!("{} ", text.len())) && note.ends_with(HASH));
                assert_eq!(short["n"][1], "short");
            }
            assert_eq!(&cut(line, text.len()), line);
        }
        assert_eq!(cut("not \"JSON at all, but long", 4), "not \"JSON at all, but long");
        let half = cut(r#"{"a":"0123456\ud83d"}"#, 4);
        let half: Value = serde_json::from_str(&half).unwrap();
        assert!(half["a"].as_str().unwrap().starts_with("\u{0}13 "), "{half}");
    }

    /// The first 16 digits of the text's SHA-256.
    const HASH: &str = "c309f537b5731857";
}
