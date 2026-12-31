// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Web apps on this machine: an address with a port in the output.

use crate::hub::Cx;
use std::collections::BTreeMap;

/// A longer address isn't one that a person opens.
const LONGEST: usize = 2048;

/// Tells of the addresses in the text, styled or not: the last one of each port.
pub fn look(cx: &Cx, text: &str) {
    let last: BTreeMap<_, _> = find(text).into_iter().map(|(url, port)| (port, url)).collect();
    for (port, url) in last {
        cx.web_app(port, Some(url));
    }
}

/// The addresses of this machine with a port: what to open, and the port.
fn find(text: &str) -> Vec<(String, u16)> {
    let plain = plain(text);
    let mut found = Vec::new();
    for (at, _) in plain.match_indices("http") {
        let rest = &plain[at..];
        // Looked at first: a flood of output may have the word very often.
        if !rest.starts_with("http://") && !rest.starts_with("https://") {
            continue;
        }
        // Its end, or as much of it as any address has.
        let end = rest
            .char_indices()
            .enumerate()
            .find(|&(count, (_, c))| count == LONGEST || c.is_whitespace() || "\"'<>`".contains(c));
        let url = rest[..end.map_or(rest.len(), |(_, (at, _))| at)]
            .trim_end_matches(['.', ',', ';', ':', ')', ']']);
        let Some((scheme, after)) = url.split_once("://") else { continue };
        if scheme != "http" && scheme != "https" {
            continue;
        }
        let here = ["localhost", "127.0.0.1", "0.0.0.0", "[::1]", "[::]"];
        let Some(after) = here.iter().find_map(|host| after.strip_prefix(host)) else { continue };
        let Some(after) = after.strip_prefix(':') else { continue };
        let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let Ok(port) = after[..digits].parse::<u16>() else { continue };
        let path = &after[digits..];
        if port != 0 && (path.is_empty() || path.starts_with(['/', '?', '#'])) {
            found.push((format!("{scheme}://localhost:{port}{path}"), port));
        }
    }
    found
}

/// The text as it reads, without what tells a terminal how to show it.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\x1b') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let skip = match rest.chars().next() {
            // A control sequence ends at a letter or sign of this range.
            Some('[') => {
                let end = rest[1..].find(|c| matches!(c, '\x40'..='\x7e'));
                // Colour, weight, modes and clearing a line leave what follows where it is.
                // Anything else may put it somewhere else.
                if end.is_some_and(|end| !rest[1 + end..].starts_with(['m', 'K', 'h', 'l'])) {
                    out.push(' ');
                }
                end.map_or(rest.len(), |end| end + 2)
            }
            // A title or a link's target: up to BEL, or to the escape that ends it.
            Some(']' | 'P' | '^' | '_') => rest
                .find(['\x07', '\x1b'])
                .map_or(rest.len(), |end| end + usize::from(rest.as_bytes()[end] == 0x07)),
            // The choice of a character set has one more.
            Some('(' | ')') => rest.char_indices().nth(2).map_or(rest.len(), |(at, _)| at),
            Some(other) => other.len_utf8(),
            None => 0,
        };
        rest = &rest[skip..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_address_is_read_through_what_styles_and_places_it() {
        let printed = "\x1b]0;web\x07\x1b[2K\x1b(B\x1b[1mLocal:\x1b[0m http://\x1b[1mlocalhost\x1b[m\x1b[K:5173/\x1b[40Gready";
        assert_eq!(super::find(printed), [("http://localhost:5173/".to_owned(), 5173)]);
    }
}
