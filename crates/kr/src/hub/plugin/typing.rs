// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Typing for a plugin: for its own process and no other, for something that a person wants, and
//! only while the screen, the desk and that person's own Stop are as it took them to be.

use super::{Follower, people};
use crate::agents;
use crate::hold;
use crate::term::key_bytes;
use kr_engine::Asked;
use kr_plugin_api::{Not, On, Only, Reply, Type, Typed};
use kr_wire::{Got, Why};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout_at};

/// Words go in like this, so that what comes up between them is seen.
const PIECE: usize = 64;
/// How long it may take where the plugin doesn't say.
const WITHIN: Duration = Duration::from_secs(20);
/// How long a picture may be behind what was printed.
const BEHIND: Duration = Duration::from_millis(200);

pub struct Job {
    pub what: Type,
    pub bytes: Vec<u8>,
    pub asked: Asked,
    /// Of its own, because each life of a module counts its requests anew.
    pub number: u64,
}

/// Types what the plugin asks for, one thing after the other.
pub async fn type_all(follower: Weak<Follower>, mut jobs: mpsc::UnboundedReceiver<Job>) {
    while let Some(Job { what, bytes, asked, number }) = jobs.recv().await {
        let Some(follower) = follower.upgrade() else { return };
        let wanted = || follower.state().wanted.get(&asked.id()) == Some(&number);
        let typed = follower.types(&what, &bytes, &wanted).await;
        if wanted() {
            follower.state().wanted.remove(&asked.id());
        }
        asked.reply(Reply::Typed(typed), Vec::new());
    }
}

/// Presses a key for the host itself, by its name: "esc".
pub async fn press(follower: &Follower, key: &str) -> Got {
    let app_cursor = follower.state().picture.now().app_cursor;
    match key_bytes(key, app_cursor) {
        Some(bytes) => agents::type_to(&follower.cx, follower.process.pid, &bytes).await,
        None => agents::no(Why::Unsupported, "This key isn't known here."),
    }
}

/// Presses the program's own Stop, if it has one. It waits for no other typing.
pub async fn stop(follower: &Follower) -> Got {
    match follower.module.manifest.screen.stop.as_deref() {
        Some("") => agents::no(Why::NotNow, "It couldn't be stopped. Look at the terminal."),
        key => press(follower, key.unwrap_or("ctrl+c")).await,
    }
}

/// What is typed, in the pieces that go in one after the other.
fn pieces(what: &Type, bytes: &[u8], paste: bool) -> Vec<Vec<u8>> {
    if !what.words {
        return vec![bytes.to_vec()];
    }
    let text = String::from_utf8_lossy(bytes);
    // Its own Enter at the end is no line break of the words.
    let (text, enter) = text.strip_suffix('\r').map_or((&*text, false), |text| (text, true));
    let mut typed = agents::typed(text, paste && !what.by_hand);
    if what.by_hand {
        // Ctrl+J: a line break that sends nothing.
        typed.iter_mut().filter(|byte| **byte == b'\r').for_each(|byte| *byte = b'\n');
    }
    if enter {
        typed.push(b'\r');
    }
    let mut pieces = Vec::new();
    while typed.len() > PIECE {
        // Never in the middle of a letter.
        let at = (1..=PIECE).rev().find(|&at| typed[at] & 0xc0 != 0x80).unwrap_or(PIECE);
        let rest = typed.split_off(at);
        pieces.push(std::mem::replace(&mut typed, rest));
    }
    pieces.push(typed);
    pieces
}

impl Follower {
    async fn types(&self, what: &Type, bytes: &[u8], wanted: &dyn Fn() -> bool) -> Typed {
        let within = what.within.map_or(WITHIN, |ms| Duration::from_millis(ms.into()));
        let until = Instant::now() + within;
        let over = || !wanted() || !self.lasts(&what.on);
        // One writer at a time, also where the plugin didn't ask for the keyboard first.
        let has = self.state().typing.is_some();
        let _keyboard = match has {
            true => None,
            false => match timeout_at(until, self.keyboard.lock()).await {
                Ok(guard) => Some(guard),
                Err(_) => return Typed::No { why: Not::Late },
            },
        };
        let mut why = match over() {
            true => Some(Not::Stopped),
            false => self.is_not(&what.only, until).await,
        };
        if why.is_none() && over() {
            why = Some(Not::Stopped);
        }
        if let Some(why) = why {
            return Typed::No { why };
        }
        let (paste, screen) = {
            let state = self.state();
            (state.picture.now().paste, state.picture.packed())
        };
        let unless: Vec<String> = what.unless.iter().map(|words| super::screen::pack(words)).collect();
        let opens: Vec<&String> =
            unless.iter().filter(|words| !screen.contains(words.as_str())).collect();
        let mut read = 0;
        for (number, piece) in pieces(what, bytes, paste).iter().enumerate() {
            if number > 0 {
                let screen = self.state().picture.packed();
                if over() || opens.iter().any(|words| screen.contains(words.as_str())) {
                    return Typed::Part { read };
                }
            }
            match timeout_at(until, self.cx.typed_to(self.process.pid, piece)).await {
                Ok(Ok(hold::Typed::Read)) => read += piece.len() as u32,
                Ok(Ok(hold::Typed::Gone)) | Ok(Err(hold::Closed)) if number == 0 => {
                    return Typed::No { why: Not::Gone };
                }
                Ok(Ok(hold::Typed::Gone)) => return Typed::Part { read },
                _ => return Typed::Unknown,
            }
        }
        Typed::Read
    }

    /// Whether what this is for is still wanted: nobody pressed Stop since, and it isn't over.
    pub(super) fn lasts(&self, on: &On) -> bool {
        let since = match on {
            On::Nobody => return false,
            On::Message { item } => return self.may_go(item),
            On::Person { person } => self.state().people.get(person).map(|person| person.read),
            On::Answer { ask } => self.state().asks.get(ask).and_then(|ask| ask.answered_at()),
        };
        let lasts = |since: Instant| since.elapsed() < people::ANSWER;
        since.is_some_and(|since| lasts(since) && !self.cx.stopped_since(since))
    }

    /// What of this isn't so. The screen that the plugin looked at may be behind, so it is waited
    /// for what was printed since.
    async fn is_not(&self, only: &Only, until: Instant) -> Option<Not> {
        // Nobody can say which program of a group reads, so nothing is typed without a look.
        let looks = !only.rows.is_empty() || only.picture.is_some() || only.printed.is_some();
        if !looks {
            return Some(Not::Screen);
        }
        let until = until.min(Instant::now() + BEHIND);
        loop {
            if only.desk.is_some_and(|keys| keys != self.cx.desk().typed) {
                return Some(Not::Desk);
            }
            let Ok(info) = self.cx.hold.info().await else { return Some(Not::Gone) };
            {
                let state = self.state();
                if state.front.is_none() {
                    return Some(Not::Gone);
                }
                if info.next <= state.picture.now().printed {
                    return state.picture.isnt(only);
                }
            }
            if Instant::now() >= until {
                return Some(Not::Screen);
            }
            sleep(Duration::from_millis(10)).await;
        }
    }
}
