// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use kr_plugin_api::{Error, Reply};

/// A request that waits for its answer. Dropped, the answer is that nobody gave one.
pub struct Asked(Option<Box<dyn FnOnce(Reply, Vec<u8>) + Send>>);

impl Asked {
    pub fn new(answer: impl FnOnce(Reply, Vec<u8>) + Send + 'static) -> Asked {
        Asked(Some(Box::new(answer)))
    }

    pub fn done(self) {
        self.reply(Reply::Done);
    }

    pub fn yes(self, yes: bool) {
        self.reply(if yes { Reply::Yes } else { Reply::No });
    }

    pub fn failed(self, error: Error, words: impl Into<String>) {
        self.reply(Reply::Failed { error, words: words.into() });
    }

    pub fn reply(self, reply: Reply) {
        self.reply_with(reply, Vec::new());
    }

    pub fn reply_with(mut self, reply: Reply, tail: Vec<u8>) {
        if let Some(answer) = self.0.take() {
            answer(reply, tail);
        }
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        if let Some(answer) = self.0.take() {
            let words = "nobody answered".to_owned();
            answer(Reply::Failed { error: Error::Gone, words }, Vec::new());
        }
    }
}
