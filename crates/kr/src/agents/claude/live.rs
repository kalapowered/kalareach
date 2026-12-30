// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The text that Claude Code is writing now, from its `MessageDisplay` hook. The transcript gets
//! a message only once it is done, and by then the item is there, under the same id.

use kr_wire::What;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// How many messages are kept to match the transcript with.
const KEPT: usize = 16;

/// One message as far as it has come.
#[derive(Clone, Serialize, Deserialize)]
pub struct Message {
    id: String,
    parts: BTreeMap<u64, String>,
    writing: bool,
    /// The last piece has come, so this is all of it.
    whole: bool,
    /// The transcript has it, so pieces that come late change nothing.
    done: bool,
}

impl Message {
    fn text(&self) -> String {
        self.parts.values().map(String::as_str).collect::<String>().trim().to_owned()
    }

    fn item(&self) -> (String, What) {
        let what = What::Wrote { text: self.text(), writing: self.writing };
        (format!("live:{}", self.id), what)
    }
}

#[derive(Default)]
pub struct Live {
    messages: Vec<Message>,
    /// What the transcript said before any piece of it came.
    told: Vec<String>,
}

impl Live {
    /// Takes one piece and gives the item as it is now.
    pub fn piece(&mut self, event: &Value) -> Option<(String, What)> {
        let id = event["message_id"].as_str()?;
        let delta = event["delta"].as_str()?;
        let at = self.messages.iter().position(|message| message.id == id).unwrap_or_else(|| {
            self.messages.push(Message {
                id: id.to_owned(),
                parts: BTreeMap::new(),
                writing: true,
                whole: false,
                done: false,
            });
            if self.messages.len() > KEPT {
                self.messages.remove(0);
            }
            self.messages.len() - 1
        });
        let message = &mut self.messages[at];
        message.parts.insert(event["index"].as_u64().unwrap_or(0), delta.to_owned());
        message.whole |= event["final"] == true;
        message.writing &= !message.whole;
        let text = message.text();
        let told = self.told.iter().any(|told| told.starts_with(&text));
        // Its item is there under another id. Left open, it would be taken for a later message with
        // the same words, and that one would show twice.
        message.done |= told && message.whole;
        (!message.done && !told && !text.is_empty()).then(|| message.item())
    }

    /// The transcript has a message with this text. Gives the id of the item that shows it.
    pub fn taken(&mut self, text: &str) -> Option<String> {
        let shown = self.messages.iter_mut().filter(|message| !message.done).find(|message| {
            let shown = message.text();
            // The turn may end, and the transcript be read, before the last piece is here.
            shown == text || !message.whole && !shown.is_empty() && text.starts_with(&shown)
        });
        match shown {
            Some(message) => {
                message.done = true;
                Some(message.item().0)
            }
            None => {
                self.told.push(text.to_owned());
                if self.told.len() > KEPT {
                    self.told.remove(0);
                }
                None
            }
        }
    }

    /// What the transcript doesn't have yet, for a later main process to go on with.
    pub fn unwritten(&self) -> Vec<Message> {
        let unwritten = self.messages.iter().filter(|message| !message.done);
        unwritten.filter(|message| !message.text().is_empty()).cloned().collect()
    }

    /// Goes on with what an earlier main process had. Pieces that came here already join theirs.
    pub fn restore(&mut self, mut earlier: Vec<Message>) {
        for new in self.messages.drain(..) {
            match earlier.iter_mut().find(|old| old.id == new.id) {
                Some(old) => {
                    old.parts.extend(new.parts);
                    old.whole |= new.whole;
                    old.writing &= new.writing;
                    old.done |= new.done;
                }
                None => earlier.push(new),
            }
        }
        self.messages = earlier;
    }

    /// The turn is over, so nothing is being written any more.
    pub fn stop(&mut self) -> Vec<(String, What)> {
        for message in self.messages.iter_mut().filter(|message| !message.done) {
            let text = message.text();
            message.done = !text.is_empty() && self.told.iter().any(|told| told.starts_with(&text));
        }
        let writing = self.messages.iter_mut().filter(|message| message.writing && !message.done);
        writing
            .map(|message| {
                message.writing = false;
                message.item()
            })
            .collect()
    }

    /// A new turn may say again what an earlier one said.
    pub fn new_turn(&mut self) {
        self.told.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::Live;
    use serde_json::json;

    #[test]
    fn a_turn_that_ends_before_the_last_piece_leaves_one_message() {
        let mut live = Live::default();
        live.piece(&json!({ "message_id": "m", "index": 0, "delta": "Done.", "final": false }));
        live.stop();
        assert_eq!(live.taken("Done. All is well."), Some("live:m".to_owned()));
    }

    #[test]
    fn a_reply_with_the_words_of_an_earlier_one_shows_once() {
        // Whether the last piece of the earlier one came or not.
        for last in [true, false] {
            let mut live = Live::default();
            let piece = |id: &str, last: bool| json!({ "message_id": id, "index": 0, "delta": "It is there.", "final": last });
            live.new_turn();
            assert_eq!(live.taken("It is there."), None);
            assert!(live.piece(&piece("m1", last)).is_none());
            assert!(live.stop().is_empty());
            live.new_turn();
            let shown = live.piece(&piece("m2", true)).map(|(id, _)| id);
            assert_eq!(shown.as_deref(), Some("live:m2"));
            assert_eq!(live.taken("It is there."), shown);
        }
    }
}
