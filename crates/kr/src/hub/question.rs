// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What an agent asks at the end of a turn, in plain words. It stands in the list until somebody has
//! seen it or said something, also behind a turn that began by itself, such as for the report of a
//! helper in the background: its words are no answer. While such a helper works, the end of a turn is
//! only a word to the person.

use super::Live;
use kr_plugin_api::reply::Reply;
use kr_wire::{SessionState, What};
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct Question {
    /// The row that asks. It is the last one until the next turn has written something. None while
    /// it has only come as a word.
    item: Option<String>,
    words: String,
    at: u64,
    /// Somebody has seen the session since then, or typed in it.
    met: bool,
}

impl Live {
    /// Notes what the turn that has just ended asks, and whether anybody has met it since.
    pub(super) fn note_question(&mut self) {
        if let SessionState::Finished { at, .. } = self.state
            && let Some((item, words)) = self.last_question()
        {
            self.note(Some(item), words, at);
        }
        let open = self.talk.question.as_ref().filter(|question| !question.met);
        if open.is_some_and(|question| self.met_since(question.at))
            && let Some(question) = &mut self.talk.question
        {
            question.met = true;
        }
    }

    /// It has a word for the person.
    pub(super) fn says(&mut self, text: &str, at: u64) {
        let Some(words) = Reply::read(text).asks() else { return };
        let row = self.last_question().filter(|(_, last)| *last == words);
        self.note(row.map(|(item, _)| item), words, at);
    }

    /// The same question can come as a word and in the conversation, in any order. After an answer
    /// the same words ask anew.
    fn note(&mut self, item: Option<String>, words: String, at: u64) {
        let typed = self.phone_typed.max(self.desk.typed);
        match &mut self.talk.question {
            Some(noted) if item.is_some() && noted.item == item => noted.words = words,
            Some(noted) if noted.item.is_none() && noted.words == words && typed <= noted.at => {
                noted.item = item;
            }
            noted => *noted = Some(Question { item, words, at, met: false }),
        }
    }

    /// What it still asks, by the same rule as the notification of that turn.
    pub(super) fn asks(&self) -> Option<String> {
        let open = self.talk.question.as_ref().filter(|question| !question.met)?;
        Some(open.words.clone())
    }

    /// Since when its last words ask this.
    pub(super) fn asks_since(&self) -> Option<u64> {
        let (item, _) = self.last_question()?;
        let question = self.talk.question.as_ref()?;
        (question.item == Some(item)).then_some(question.at)
    }

    fn last_question(&self) -> Option<(String, String)> {
        let item = self.talk.last_words()?;
        let What::Wrote { text, .. } = &item.what else { return None };
        Some((item.id.clone(), Reply::read(text).asks()?))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::hub::{Hub, Word, now, tests};
    use kr_wire::{Item, SessionKind};

    /// A phone shows the session as its turn ends. Whether anybody has read that is known once it
    /// takes its leave, and never when its link dies.
    #[test]
    fn a_question_waits_until_the_phone_that_shows_it_takes_its_leave() {
        let hub = Hub::new(tests::machine());
        hub.typed_at_desk(tests::nano(), 0);
        hub.kind("s", SessionKind::Agent);
        let moment = || std::thread::sleep(std::time::Duration::from_millis(5));
        let detail = || hub.session("s").expect("it is there").detail;
        let put = |what: What| {
            let id = format!("{what:?}");
            hub.put("s", Item { id, rev: 0, place: 0, at: now(), what, from: None });
        };
        let text = "Prepare the beta".to_owned();
        put(What::Said { text, files: Vec::new(), queued: false, held: false });
        let turn = |wrote: &str| {
            put(What::Wrote { text: wrote.to_owned(), writing: false });
            let ended = SessionState::Finished { at: now(), failed: false };
            hub.update("s", |live| live.state = ended);
        };
        let looking = hub.looking("s", "p1");
        moment();
        turn("May the beta start at noon?");
        assert_eq!(detail(), "May the beta start at noon?");
        moment();
        drop(looking);
        assert_eq!(detail(), "Prepare the beta");

        let mut looking = hub.looking("s", "p1");
        moment();
        turn("Or shall it start at one?");
        moment();
        looking.to_the_end = false;
        drop(looking);
        assert_eq!(detail(), "Or shall it start at one?");

        // A helper still works, so this is no end of a turn yet.
        let text = "The tests are green. May the beta start at two?".to_owned();
        let (session, app_name) = ("s".to_owned(), "Claude Code".to_owned());
        hub.update("s", |live| live.state = SessionState::Working { since: now() });
        hub.word(Word { session, app_name, text: text.clone(), at: now() });
        put(What::Wrote { text, writing: false });
        turn("The helper has read all files.");
        assert_eq!(detail(), "May the beta start at two?");
        moment();
        drop(hub.looking("s", "p1"));
        assert_eq!(detail(), "Prepare the beta");

        // It has come before its row, and after an answer the same words ask anew.
        for (typed, asks) in [(false, "Prepare the beta"), (true, "Shall I go on?")] {
            turn(if typed { "The page is there." } else { "All is well." });
            let (session, app_name) = ("s".to_owned(), "Claude Code".to_owned());
            hub.word(Word { session, app_name, text: "Shall I go on?".to_owned(), at: now() });
            moment();
            drop(hub.looking("s", "p1"));
            if typed {
                hub.typed_on_a_phone("s", None);
            }
            moment();
            turn(if typed { "Now that is done.\n\nShall I go on?" } else { "Shall I go on?" });
            assert_eq!(detail(), asks, "typed: {typed}");
            moment();
            drop(hub.looking("s", "p1"));
        }
    }
}
