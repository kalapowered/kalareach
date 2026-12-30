// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The messages that a module may still pass on.

use super::json::Head;
use std::collections::VecDeque;

/// So many are kept for a module that wants to pass an older one on.
const MANY: usize = 1024;
/// And so many bytes of them.
const BYTES: usize = 64 << 20;
/// Those that a module hasn't got to yet stay on top of that, up to here.
const BEHIND: usize = 256 << 20;

struct Message {
    number: u64,
    head: Head,
    bytes: Vec<u8>,
}

#[derive(Default)]
pub struct Kept {
    messages: VecDeque<Message>,
    bytes: usize,
    /// The number of the last one.
    last: u64,
    /// The newest that the module has passed on, so it is done with all before that. This one it may
    /// still pass on to another side.
    passed: u64,
}

impl Kept {
    /// A number for one that is not kept.
    pub fn number(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    pub fn keep(&mut self, head: Head, bytes: Vec<u8>) -> u64 {
        let number = self.number();
        self.bytes += bytes.len();
        self.messages.push_back(Message { number, head, bytes });
        while self.messages.len() > 1 && self.full() {
            let gone = self.messages.pop_front();
            self.bytes -= gone.map_or(0, |gone| gone.bytes.len());
        }
        number
    }

    fn full(&self) -> bool {
        let had = self.messages.front().is_some_and(|first| first.number < self.passed);
        self.bytes > BEHIND || had && (self.bytes > BYTES || self.messages.len() > MANY)
    }

    /// It went to another side.
    pub fn went(&mut self, number: u64) {
        self.passed = self.passed.max(number);
    }

    /// The message, for another side.
    pub fn pass(
        &mut self,
        number: u64,
        id: Option<&str>,
        around: Option<&(String, String)>,
    ) -> Option<Vec<u8>> {
        let first = self.messages.front()?.number;
        // Some numbers were never kept, so this is where it is at the latest.
        let at = usize::try_from(number.checked_sub(first)?).ok()?.min(self.messages.len() - 1);
        let message = self.messages.range(..=at).rev().find(|message| message.number <= number)?;
        if message.number != number {
            return None;
        }
        let bytes = match id {
            Some(id) => message.head.with_id(&message.bytes, id),
            None => (&message.bytes).into(),
        };
        Some(match around {
            Some((before, behind)) => [before.as_bytes(), &bytes, behind.as_bytes()].concat(),
            None => bytes.into_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keep(kept: &mut Kept, text: &str) -> u64 {
        let bytes = text.as_bytes().to_vec();
        kept.keep(Head::of(&bytes).unwrap(), bytes)
    }

    #[test]
    fn passes_on_what_it_kept() {
        let mut kept = Kept::default();
        let one = keep(&mut kept, r#"{"id":1,"result":"a"}"#);
        let none = kept.number();
        let two = keep(&mut kept, r#"{"method":"x"}"#);
        let text = |bytes: Option<Vec<u8>>| bytes.map(|bytes| String::from_utf8(bytes).unwrap());
        assert_eq!(
            text(kept.pass(one, Some("\"b\""), None)).as_deref(),
            Some(r#"{"id":"b","result":"a"}"#)
        );
        let around = (r#"{"m":"#.to_owned(), "}".to_owned());
        assert_eq!(
            text(kept.pass(two, None, Some(&around))).as_deref(),
            Some(r#"{"m":{"method":"x"}}"#)
        );
        assert_eq!(kept.pass(none, None, None), None);
        assert_eq!(kept.pass(two + 1, None, None), None);
        assert_eq!(kept.pass(0, None, None), None);
    }

    #[test]
    fn forgets_old_ones_only_once_the_module_has_had_them() {
        let mut kept = Kept::default();
        let first = keep(&mut kept, "{}");
        for _ in 0..3 * MANY {
            keep(&mut kept, "{}");
        }
        assert!(kept.pass(first, None, None).is_some());
        let had = first + 2 * MANY as u64;
        // It was meant for somebody who had gone, so it doesn't count.
        assert!(kept.pass(had, None, None).is_some());
        keep(&mut kept, "{}");
        assert!(kept.pass(first, None, None).is_some());
        kept.went(had);
        keep(&mut kept, "{}");
        assert!(kept.pass(had, None, None).is_some(), "it goes to another side too");
        kept.went(had + 1);
        keep(&mut kept, "{}");
        assert!(kept.pass(had, None, None).is_none(), "more than {MANY} came behind it");
        assert!(kept.messages.len() >= MANY);
    }
}
