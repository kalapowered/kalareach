// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Typing for a plugin: for its own process and no other, for something that a person wants, and
//! only while the screen, the desk and that person's own Stop are as it took them to be.

use super::screen::pack;
use super::{Follower, people};
use crate::hold::{self, TypedIf};
use crate::term::key_bytes;
use crate::{agents, system};
use kr_engine::Asked;
use kr_plugin_api::{Not, On, Only, Process, Reads, Reply, Type, Typed};
use kr_wire::{Got, Why};
use std::sync::Weak;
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
        let id = asked.id();
        let wanted = || follower.state().wanted.get(&id) == Some(&number);
        let typed = follower.types(&what, &bytes, &wanted).await;
        if wanted() {
            follower.state().wanted.remove(&id);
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

/// What was looked at before the first byte, which the holder asks for again as that goes in.
struct Seen {
    printed: u64,
    stops: u64,
}

impl Follower {
    async fn types(&self, what: &Type, bytes: &[u8], wanted: &(dyn Fn() -> bool + Sync)) -> Typed {
        let within = what.within.map_or(WITHIN, |ms| Duration::from_millis(ms.into()));
        let until = Instant::now() + within;
        let allowed = match &what.on {
            On::Stop => self.is_stop_key(bytes),
            // The Enter that sends a message follows its words. Another key may empty the box first.
            On::Message { item } => what.words || !bytes.contains(&b'\r') || self.has_begun(item),
            _ => true,
        };
        if !allowed {
            return Typed::No { why: Not::Stopped };
        }
        // One writer at a time, also where the plugin didn't ask for the keyboard first.
        let has = self.state().typing.is_some();
        let _keyboard = match has {
            true => None,
            false => match timeout_at(until, self.keyboard.lock()).await {
                Ok(guard) => Some(guard),
                Err(_) => return Typed::No { why: Not::Late },
            },
        };
        // From the first letter on its words are where only the program knows what becomes of them.
        let message = match &what.on {
            On::Message { item } if what.words => Some(item),
            _ => None,
        };
        if let Some(item) = message
            && !self.sends(item).await
        {
            return Typed::No { why: Not::Stopped };
        }
        let typed = self.types_pieces(what, bytes, until, wanted).await;
        if let (Some(item), Typed::No { .. }) = (message, &typed) {
            self.waits_again(item).await;
        }
        typed
    }

    async fn types_pieces(
        &self,
        what: &Type,
        bytes: &[u8],
        until: Instant,
        wanted: &(dyn Fn() -> bool + Sync),
    ) -> Typed {
        let over = || !wanted() || !self.lasts(&what.on);
        let paste = self.state().picture.now().paste;
        let pieces = pieces(what, bytes, paste);
        let mut opens = Vec::new();
        let (mut read, mut number, mut stops) = (0, 0, None);
        while let Some(piece) = pieces.get(number) {
            let printed = match number {
                0 => {
                    let seen = match self.sees(&what.only, until).await {
                        Ok(seen) => seen,
                        Err(why) => return Typed::No { why },
                    };
                    let screen = self.state().picture.packed();
                    let unless = what.unless.iter().map(|words| pack(words));
                    opens = unless.filter(|words| !screen.contains(words.as_str())).collect();
                    stops = Some(seen.stops);
                    Some(seen.printed)
                }
                _ => {
                    let screen = self.state().picture.packed();
                    if opens.iter().any(|words| screen.contains(words.as_str())) {
                        return Typed::Part { read };
                    }
                    None
                }
            };
            // After the looks, which take a moment.
            match over() {
                true if number == 0 => return Typed::No { why: Not::Stopped },
                true => return Typed::Part { read },
                false => {}
            }
            let Process { pid, started, .. } = self.process;
            let only = hold::If {
                program: Some(hold::Program { pid, started }),
                printed,
                keys: what.only.desk,
                stops,
                reads: what.only.reads.filter(|_| number == 0).map(reads),
            };
            let left = until.saturating_duration_since(Instant::now());
            match self.cx.hold.type_if(&only, piece, left).await {
                Ok(TypedIf::Done) => {}
                // Something was printed since: it is looked at again.
                Ok(TypedIf::Refused { failed }) if number == 0 && failed == "printed" => continue,
                Ok(TypedIf::Refused { failed }) if number == 0 => {
                    return Typed::No { why: not(&failed) };
                }
                Ok(TypedIf::Refused { .. }) => return Typed::Part { read },
                Ok(TypedIf::Part { read: Some(more), .. }) => {
                    return Typed::Part { read: read + more as u32 };
                }
                // A session that an earlier version holds, which only asks which program reads.
                // Remove this once none of those is open.
                Ok(TypedIf::Unsupported) => match self.cx.type_to(pid, piece).await {
                    Ok(true) => {}
                    _ => return Typed::Unknown,
                },
                Ok(TypedIf::Part { read: None, .. }) | Err(hold::Closed) => return Typed::Unknown,
            }
            read += piece.len() as u32;
            number += 1;
        }
        Typed::Read
    }

    /// The key that stops its program, which is all that may be typed for a Stop of before.
    fn is_stop_key(&self, bytes: &[u8]) -> bool {
        let app_cursor = self.state().picture.now().app_cursor;
        let key = self.module.manifest.screen.stop.as_deref().unwrap_or("ctrl+c");
        key_bytes(key, app_cursor).is_some_and(|key| key == bytes)
    }

    /// Whether what this is for is still wanted: nobody pressed Stop since, and it isn't over.
    pub(super) fn lasts(&self, on: &On) -> bool {
        let since = match on {
            On::Nobody => return false,
            On::Message { item } => return self.may_go(item),
            On::Stop => {
                let state = self.state();
                let now = (state.wished, state.desk.keys);
                return state.stopped.is_some_and(|then| then == now);
            }
            On::Person { person } => {
                let person = self.state().people.get(person).map(|one| (one.read, one.by));
                return person
                    .is_some_and(|(read, by)| Instant::now() < by && !self.cx.stopped_since(read));
            }
            On::Answer { ask, of } => {
                let state = self.state();
                let open = state.asks.get(ask).filter(|open| open.of == *of);
                open.and_then(|open| open.answered_at())
            }
        };
        let lasts = |since: Instant| since.elapsed() < people::TO_A_QUESTION;
        since.is_some_and(|since| lasts(since) && !self.cx.stopped_since(since))
    }

    /// Looks whether all of this is so, on a picture of all that was printed. The one at hand may be
    /// behind that for a moment.
    async fn sees(&self, only: &Only, until: Instant) -> Result<Seen, Not> {
        // Nobody can say which program of a group reads, so nothing is typed without a look.
        if only.rows.is_empty() && only.picture.is_none() && only.printed.is_none() {
            return Err(Not::Screen);
        }
        let behind = until.min(Instant::now() + BEHIND);
        loop {
            let info = self.cx.hold.info().await.map_err(|hold::Closed| Not::Gone)?;
            if only.desk.is_some_and(|keys| keys != info.desk.keys) {
                return Err(Not::Desk);
            }
            if only.reads.is_some_and(|how| system::reads(&info.tty) != Some(reads(how))) {
                return Err(Not::Reads);
            }
            {
                let state = self.state();
                if state.front.is_none() {
                    return Err(Not::Gone);
                }
                let printed = state.picture.now().printed;
                if info.next <= printed {
                    return match state.picture.is(only) {
                        true => Ok(Seen { printed, stops: info.desk.stops }),
                        false => Err(Not::Screen),
                    };
                }
            }
            if Instant::now() >= behind {
                return Err(if behind == until { Not::Late } else { Not::Screen });
            }
            sleep(Duration::from_millis(10)).await;
        }
    }
}

fn reads(how: Reads) -> hold::Reads {
    match how {
        Reads::Lines => hold::Reads::Lines,
        Reads::Keys => hold::Reads::Keys,
        Reads::Unshown | Reads::Unknown => hold::Reads::Unshown,
    }
}

/// The holder's word for what wasn't so.
fn not(failed: &str) -> Not {
    match failed {
        "keys" | "half" => Not::Desk,
        "stops" => Not::Stopped,
        "reads" => Not::Reads,
        "late" => Not::Late,
        _ => Not::Gone,
    }
}
