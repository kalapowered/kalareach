// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Typing for a plugin: for its own process and no other, and only while the screen, the desk and
//! the person's own Stop are as it took them to be.

use super::{Asked, Follower};
use crate::agents;
use crate::hold;
use crate::term::key_bytes;
use kr_plugin_api::{Not, Only, Reply, Type, Typed};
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
}

/// Types what the plugin asks for, one thing after the other.
pub async fn type_all(follower: Weak<Follower>, mut jobs: mpsc::UnboundedReceiver<Job>) {
    while let Some(Job { what, bytes, asked }) = jobs.recv().await {
        let Some(follower) = follower.upgrade() else { return };
        let typed = follower.types(&what, &bytes).await;
        asked.reply(Reply::Typed(typed));
    }
}

/// Presses a key for the host itself, as it is written: "esc".
pub async fn press(follower: &Arc<Follower>, key: &str) -> Got {
    let app_cursor = follower.state().picture.now().app_cursor;
    match key_bytes(key, app_cursor) {
        Some(bytes) => agents::type_to(&follower.cx, follower.process.pid, &bytes).await,
        None => agents::no(Why::Unsupported, "This key isn't known here."),
    }
}

/// What is typed, in the pieces that go in one after the other.
fn pieces(what: &Type, bytes: &[u8], paste: bool) -> Vec<Vec<u8>> {
    if !what.words {
        return vec![bytes.to_vec()];
    }
    let text = String::from_utf8_lossy(bytes);
    let mut typed = agents::typed(&text, paste && !what.by_hand);
    if what.by_hand {
        // Ctrl+J: a line break that sends nothing.
        typed.iter_mut().filter(|byte| **byte == b'\r').for_each(|byte| *byte = b'\n');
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
    async fn types(&self, what: &Type, bytes: &[u8]) -> Typed {
        let within = what.within.map_or(WITHIN, |ms| Duration::from_millis(ms.into()));
        let until = Instant::now() + within;
        // One writer at a time, also where the plugin didn't ask for the keyboard first.
        let has = self.state().typing.is_some();
        let _keyboard = match has {
            true => None,
            false => match timeout_at(until, self.keyboard.lock()).await {
                Ok(guard) => Some(guard),
                Err(_) => return Typed::No { why: Not::Late },
            },
        };
        if let Some(why) = self.stopped(what.person) {
            return Typed::No { why };
        }
        if let Some(why) = self.is_not(&what.only, until).await {
            return Typed::No { why };
        }
        let paste = self.state().picture.now().paste;
        let unless: Vec<String> = {
            let screen = self.state().picture.packed();
            what.unless.iter().filter(|words| !screen.contains(words.as_str())).cloned().collect()
        };
        let mut read = 0;
        for (number, piece) in pieces(what, bytes, paste).iter().enumerate() {
            if number > 0 {
                let screen = self.state().picture.packed();
                let opened = unless.iter().any(|words| screen.contains(words.as_str()));
                if opened || self.stopped(what.person).is_some() {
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

    /// Why nothing may be typed for this wish any more.
    fn stopped(&self, person: Option<u64>) -> Option<Not> {
        let person = person?;
        let read = self.state().people.get(&person).map(|person| person.read);
        // It has had its answer, so nothing more is done for it.
        let stopped = read.is_none_or(|read| self.cx.stopped_since(read));
        stopped.then_some(Not::Stopped)
    }

    /// What of this isn't so. The screen that the plugin looked at may be behind, so it is waited
    /// for what was printed since.
    async fn is_not(&self, only: &Only, until: Instant) -> Option<Not> {
        if only.desk.is_some_and(|keys| keys != self.cx.desk().typed) {
            return Some(Not::Desk);
        }
        let looks = !only.rows.is_empty()
            || only.cursor.is_some()
            || only.picture.is_some()
            || only.printed.is_some()
            || only.reads.is_some();
        if !looks {
            return None;
        }
        let until = until.min(Instant::now() + BEHIND);
        loop {
            let Ok(info) = self.cx.hold.info().await else { return Some(Not::Gone) };
            {
                let state = self.state();
                if info.next <= state.picture.now().printed {
                    return (!state.picture.is(only)).then_some(Not::Screen);
                }
            }
            if Instant::now() >= until {
                return Some(Not::Screen);
            }
            sleep(Duration::from_millis(10)).await;
        }
    }
}
