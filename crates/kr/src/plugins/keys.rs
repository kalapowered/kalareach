// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin writes for the keys of a button: `<esc>:w<enter>`. A key in `<>` has the names
//! that [`crate::term::key_bytes`] knows, every other character is typed as it is, `<<` is `<`,
//! `{{` is `{`, and `{value}` is what the person wrote or chose. `<pause>` waits a moment before
//! the rest, for a program such as tmux that takes keys typed at once for pasted text.

use crate::term::key_bytes;

const VALUE: &str = "{value}";

/// What the terminal gets, in the parts that each `<pause>` divides. Nothing if `keys` isn't well
/// formed.
///
/// `app_cursor`: the program asked for the other kind of arrow keys.
pub fn bytes(keys: &str, value: &str, app_cursor: bool) -> Option<Vec<Vec<u8>>> {
    let mut parts = Vec::new();
    let mut bytes = Vec::new();
    let mut rest = keys;
    while let Some(next) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix("<<").or_else(|| rest.strip_prefix("{{")) {
            bytes.push(next as u8);
            rest = after;
        } else if let Some(after) = rest.strip_prefix(VALUE) {
            // What a person wrote stays text: it can't press keys.
            let text: String = value.chars().filter(|c| !c.is_control()).collect();
            bytes.extend(text.into_bytes());
            rest = after;
        } else if let Some(after) = rest.strip_prefix("<pause>") {
            parts.push(std::mem::take(&mut bytes));
            rest = after;
        } else if let Some(inside) = rest.strip_prefix('<') {
            let (name, after) = inside.split_once('>')?;
            bytes.extend(key_bytes(name, app_cursor)?);
            rest = after;
        } else {
            let mut buffer = [0; 4];
            bytes.extend(next.encode_utf8(&mut buffer).as_bytes());
            rest = &rest[next.len_utf8()..];
        }
    }
    parts.push(bytes);
    Some(parts)
}

/// Whether what a person writes or chooses goes somewhere in it.
pub fn takes_value(keys: &str) -> bool {
    keys.replace("{{", "").contains(VALUE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_keys_and_text() {
        let typed = |keys, value, app_cursor| bytes(keys, value, app_cursor).unwrap().concat();
        assert_eq!(typed("<esc>:w<enter>", "", false), b"\x1b:w\r");
        assert_eq!(typed("<ctrl+o><up>", "", true), b"\x0f\x1bOA");
        assert_eq!(typed("a<<b{{value}", "x", false), b"a<b{value}");
        assert_eq!(typed("/{value}<enter>", "é\x1b\r", false), "/é\r".as_bytes());
        let parts = bytes("<ctrl+b>o<pause><ctrl+b>z", "", false).unwrap();
        assert_eq!(parts, [b"\x02o".to_vec(), b"\x02z".to_vec()]);
        for wrong in ["<nokey>", "<enter", "<>"] {
            assert_eq!(bytes(wrong, "", false), None, "{wrong}");
        }
        assert!(takes_value("f{value}") && !takes_value("f{{value}"));
    }
}
