// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a stand-in reads of a message that it passes on. A conversation can come as one line of
//! many megabytes, so nothing is built from it: this only finds where things begin and end.

use std::borrow::Cow;
use std::ops::Range;

/// A string in a message that is shortened keeps so many bytes.
const STRING: usize = 1024;
/// And an array so many entries, the last ones.
const ENTRIES: usize = 8;
/// All of it together can't be much longer than this, whatever it is made of. What is further inside
/// has less, down to an eighth, so that what stands outside is always there.
const ALL: usize = 2 << 20;

/// The id and the method of a JSON-RPC message.
#[derive(Debug, Default, PartialEq)]
pub struct Head {
    /// Where the id stands: a number, or a string with its quotes.
    id: Option<Range<usize>>,
    method: Option<Range<usize>>,
}

impl Head {
    /// None if this isn't an object.
    pub fn of(message: &[u8]) -> Option<Head> {
        let mut head = Head::default();
        let mut at = space(message, 0);
        if message.get(at) != Some(&b'{') {
            return None;
        }
        loop {
            at = space(message, at + 1);
            if message.get(at) != Some(&b'"') {
                return (message.get(at) == Some(&b'}')).then_some(head);
            }
            let key = at..value(message, at)?;
            let colon = space(message, key.end);
            if message.get(colon) != Some(&b':') {
                return None;
            }
            let start = space(message, colon + 1);
            let range = start..value(message, start)?;
            at = space(message, range.end);
            match &message[key] {
                b"\"id\"" => head.id = Some(range),
                b"\"method\"" => head.method = Some(range),
                _ => {}
            }
            match message.get(at)? {
                b',' => {}
                b'}' => return Some(head),
                _ => return None,
            }
        }
    }

    pub fn id(&self, message: &[u8]) -> Option<String> {
        let id = std::str::from_utf8(&message[self.id.clone()?]).ok()?;
        (id != "null").then(|| id.to_owned())
    }

    pub fn method(&self, message: &[u8]) -> Option<String> {
        serde_json::from_slice(&message[self.method.clone()?]).ok()
    }

    /// The message with another id in the place of its own.
    pub fn with_id<'a>(&self, message: &'a [u8], id: &str) -> Cow<'a, [u8]> {
        let Some(old) = &self.id else { return Cow::Borrowed(message) };
        Cow::Owned([&message[..old.start], id.as_bytes(), &message[old.end..]].concat())
    }
}

/// The message with long strings cut, and of each array only its last entries.
pub fn shortened(message: &[u8]) -> Vec<u8> {
    let mut to = Vec::new();
    // For each array or object that is open: where its entries begin in `to`, if it is an array.
    let mut open: Vec<Option<Vec<usize>>> = Vec::new();
    let mut at = 0;
    while let Some(&byte) = message.get(at) {
        match byte {
            b'"' => {
                let end = string(message, at).unwrap_or(message.len());
                let inside = &message[at + 1..end.max(at + 2) - 1];
                to.push(b'"');
                to.extend_from_slice(&inside[..fits(inside, STRING)]);
                to.push(b'"');
                at = end;
                continue;
            }
            b'[' => {
                to.push(byte);
                open.push(Some(vec![to.len()]));
            }
            b'{' => {
                to.push(byte);
                open.push(None);
            }
            b',' => {
                let most = ALL >> open.len().saturating_sub(1).min(3);
                if let Some(Some(entries)) = open.last_mut() {
                    to.push(byte);
                    entries.push(to.len());
                    // Now and then, so that this never holds much more than it keeps.
                    if entries.len() > 2 * ENTRIES {
                        forget(&mut to, entries, ENTRIES);
                    }
                    // The last ones count, so earlier ones make room for them.
                    while entries.len() > 1 && to.len() > most / 2 {
                        let fewer = entries.len() - 1;
                        forget(&mut to, entries, fewer);
                    }
                } else if to.len() > most {
                    at = end_of_all(message, at).unwrap_or(message.len());
                    continue;
                } else {
                    to.push(byte);
                }
            }
            b']' | b'}' => {
                if let Some(Some(mut entries)) = open.pop() {
                    forget(&mut to, &mut entries, ENTRIES);
                }
                to.push(byte);
            }
            _ => to.push(byte),
        }
        at += 1;
    }
    to
}

/// Where the array or object ends that this comma stands in.
fn end_of_all(message: &[u8], comma: usize) -> Option<usize> {
    let mut at = comma;
    while matches!(message.get(at)?, b',' | b':') {
        at = space(message, value(message, space(message, at + 1))?);
    }
    Some(at)
}

/// Drops the first entries of an array, but for this many.
fn forget(to: &mut Vec<u8>, entries: &mut Vec<usize>, most: usize) {
    let Some(from) = entries.len().checked_sub(most).filter(|&many| many > 0) else { return };
    let (start, keep) = (entries[0], entries[from]);
    to.drain(start..keep);
    entries.drain(..from);
    entries.iter_mut().for_each(|entry| *entry -= keep - start);
}

/// How much of the inside of a string stays, so that it ends between two characters.
fn fits(inside: &[u8], most: usize) -> usize {
    if inside.len() <= most {
        return inside.len();
    }
    let mut at = 0;
    loop {
        let long = match inside[at] {
            // Two halves of one character are an escape each.
            b'\\' if inside.get(at + 1) == Some(&b'u') => {
                let half = matches!(
                    inside.get(at + 2..at + 4),
                    Some([b'd' | b'D', b'8'..=b'9' | b'a'..=b'b' | b'A'..=b'B'])
                );
                if half { 12 } else { 6 }
            }
            b'\\' => 2,
            byte => match byte.leading_ones() {
                0 | 1 => 1,
                more => more as usize,
            },
        };
        if at + long > most {
            return at;
        }
        at += long;
    }
}

fn space(message: &[u8], from: usize) -> usize {
    let rest = message.get(from..).unwrap_or_default();
    from + rest.iter().take_while(|byte| byte.is_ascii_whitespace()).count()
}

/// The end of the value that begins here.
fn value(message: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0_usize;
    let mut at = start;
    loop {
        match message.get(at)? {
            b'"' => at = string(message, at)?,
            b'{' | b'[' => {
                depth += 1;
                at += 1;
                continue;
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                at += 1;
            }
            b',' | b':' if depth == 0 => return None,
            b',' | b':' => {
                at += 1;
                continue;
            }
            byte if byte.is_ascii_whitespace() => {
                at += 1;
                continue;
            }
            _ => {
                let plain = |byte: &&u8| {
                    !matches!(byte, b',' | b'}' | b']' | b':') && !byte.is_ascii_whitespace()
                };
                at += message[at..].iter().take_while(plain).count();
            }
        }
        if depth == 0 {
            return Some(at);
        }
    }
}

/// The end of the string that begins here, behind its quote.
fn string(message: &[u8], start: usize) -> Option<usize> {
    let mut at = start + 1;
    loop {
        at += message.get(at..)?.iter().position(|&byte| byte == b'"' || byte == b'\\')?;
        if message[at] == b'"' {
            return Some(at + 1);
        }
        at += 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    fn head(message: &str) -> Option<(Option<String>, Option<String>)> {
        let message = message.as_bytes();
        Head::of(message).map(|head| (head.id(message), head.method(message)))
    }

    #[test]
    fn finds_the_id_and_the_method_wherever_they_stand() {
        let found = |id: &str, method: &str| {
            let some = |text: &str| (!text.is_empty()).then(|| text.to_owned());
            Some((some(id), some(method)))
        };
        assert_eq!(
            head(r#"{"id":5,"method":"turn/start","params":{"id":7}}"#),
            found("5", "turn/start")
        );
        let late = r#" { "params" : [{"id": "x"}, "}\"", 1.5e3, null] , "method" : "a\/b" , "id" : "kr-1" } "#;
        assert_eq!(head(late), found("\"kr-1\"", "a/b"));
        assert_eq!(head(r#"{"id":null,"result":{}}"#), found("", ""));
        assert_eq!(head("{}"), found("", ""));
        for wrong in
            ["", "[1]", "{", r#"{"id""#, r#"{"id":}"#, r#"{"id":1"#, r#"{"a" "b"}"#, "{1:2}"]
        {
            assert_eq!(head(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn puts_another_id_in_its_place() {
        let message = r#"{"method":"x","id":"kr-12","params":{"id":"kr-12"}}"#.as_bytes();
        let new = Head::of(message).unwrap().with_id(message, "7");
        assert_eq!(&*new, br#"{"method":"x","id":7,"params":{"id":"kr-12"}}"#);
        let without = br#"{"method":"x"}"#;
        assert_eq!(&*Head::of(without).unwrap().with_id(without, "7"), without);
    }

    #[test]
    fn a_shortened_message_is_still_json_and_has_its_ends() {
        let turns: Vec<Value> = (0..100)
            .map(|turn| {
                let items: Vec<Value> =
                    (0..30).map(|item| json!({ "id": item, "n": [] })).collect();
                json!({ "id": turn, "items": items, "text": "\u{1F600}\\\"é\n".repeat(400) })
            })
            .collect();
        let message =
            json!({ "id": "a", "result": { "cwd": "/x, [y]", "turns": turns, "last": true } });
        let whole = message.to_string();
        for message in [&whole, &whole.replace('\u{1F600}', "\\ud83d\\ude00")] {
            let short = shortened(message.as_bytes());
            assert!(short.len() < 40_000, "{}", short.len());
            let short: Value = serde_json::from_slice(&short).unwrap();
            assert_eq!(short["result"]["last"], true);
            assert_eq!(short["result"]["cwd"], "/x, [y]");
            let turns = short["result"]["turns"].as_array().unwrap();
            assert_eq!(turns.len(), 8);
            assert_eq!(turns[7]["id"], 99);
            assert_eq!(turns[7]["items"].as_array().unwrap().last().unwrap()["id"], 29);
            assert!(turns[7]["text"].as_str().unwrap().len() > 300);
        }
        let small = br#"{"a":[],"b":[1, 2],"c":"x"}"#;
        assert_eq!(shortened(small), small);
    }

    #[test]
    fn the_last_turn_is_there_however_much_the_others_hold() {
        let item = |item: u32| {
            let field = |at: u32| (format!("f{at}"), json!("x".repeat(5000)));
            json!({ "id": item, "all": (0..12).map(field).collect::<BTreeMap<_, _>>() })
        };
        let turn =
            |turn: u32| json!({ "id": turn, "items": (0..12).map(item).collect::<Vec<_>>() });
        let turns: Vec<Value> = (0..40).map(turn).collect();
        let message = json!({ "id": 1, "result": { "thread": { "turns": turns, "z": 1 } } });
        let short = shortened(message.to_string().as_bytes());
        assert!(short.len() < ALL, "{}", short.len());
        let short: Value = serde_json::from_slice(&short).unwrap();
        assert_eq!(short["result"]["thread"]["z"], 1);
        let last = short["result"]["thread"]["turns"].as_array().unwrap().last().unwrap();
        assert_eq!(last["id"], 39);
        assert_eq!(last["items"].as_array().unwrap().last().unwrap()["id"], 11);
    }

    #[test]
    fn a_shortened_message_has_a_limit_whatever_it_is_made_of() {
        let many: BTreeMap<String, Value> =
            (0..1_000_000).map(|at| (format!("field-{at}"), json!([at]))).collect();
        let message = json!({ "id": 1, "result": { "a": { "b": many }, "z": "last" }, "z": true });
        let short = shortened(message.to_string().as_bytes());
        assert!(short.len() < ALL, "{}", short.len());
        let short: Value = serde_json::from_slice(&short).unwrap();
        assert_eq!((&short["result"]["z"], &short["z"]), (&json!("last"), &json!(true)));
        assert!(short["result"]["a"]["b"].as_object().unwrap().len() > 1000);
    }
}
