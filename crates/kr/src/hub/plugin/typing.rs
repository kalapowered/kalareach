// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Typing for a plugin: for its own process and no other, for something that a person wants, and
//! only while the screen, the desk and that person's own Stop are as it took them to be.

use super::screen::pack;
use super::{Follower, people};
use crate::hold::{self, TypedIf};
use crate::hub::call::no;
use crate::hub::terminal_card::Key;
use crate::hub::typing::{self, type_to};
use crate::hub::within;
use crate::plugins;
use crate::system;
use crate::term::key_bytes;
use kr_engine::Asked;
use kr_plugin_api::{Not, On, Only, Reads, Reply, Type, Typed};
use kr_wire::{Got, Why};
use std::collections::BTreeMap;
use std::sync::Weak;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout_at};

/// Words go in like this, so that what comes up between them is seen. Each piece costs a look, and an
/// agent takes a much longer one for a paste.
const PIECE: usize = 256;
/// The time in which a program can open a dialog over one piece, before the next one.
const BETWEEN: Duration = Duration::from_millis(10);
/// How long it may take where the plugin doesn't say, and how much longer for each piece: a program
/// may draw all of the words anew after every one.
const WITHIN: Duration = Duration::from_secs(20);
const EACH: Duration = Duration::from_millis(250);
/// How long a picture may be behind what was printed.
const BEHIND: Duration = Duration::from_millis(300);
/// How long a key of a card may take to go in.
const PRESSES: Duration = Duration::from_secs(2);
/// How long a key that somebody pressed at the computer may take to show.
const SHOWS: Duration = Duration::from_secs(2);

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
        let lasts = || wanted() && follower.lasts(&what.on);
        let typed = follower.types(&what, &bytes, &lasts).await;
        if wanted() {
            follower.state().wanted.remove(&id);
        }
        let refused = matches!(typed, Typed::No { .. });
        asked.reply(Reply::Typed(typed), Vec::new());
        if let (On::Message { item }, true, true) = (&what.on, what.words, refused) {
            follower.tell_if_held(item);
        }
    }
}

/// Presses a key for the host itself, by its name: "esc".
pub async fn press(follower: &Follower, key: &str) -> Got {
    let app_cursor = follower.state().picture.now().app_cursor;
    match key_bytes(key, app_cursor) {
        Some(bytes) => type_to(&follower.cx, follower.program(), &bytes).await,
        None => no(Why::Unsupported, "This key doesn't work here."),
    }
}

/// Presses the program's own Stop, if it has one. It waits for no other typing.
pub async fn stop(follower: &Follower) -> Got {
    match plugins::stop_key(Some(&follower.module().manifest)) {
        None => no(Why::NotNow, "It couldn't be stopped. Look in Terminal."),
        Some(key) => press(follower, key).await,
    }
}

/// What is typed for these words.
fn as_words(what: &Type, bytes: &[u8], paste: bool) -> Vec<u8> {
    let text = String::from_utf8_lossy(bytes);
    // Its own Enter at the end is no line break of the words.
    let (text, enter) = text.strip_suffix('\r').map_or((&*text, false), |text| (text, true));
    let mut typed = typing::typed(text, paste && !what.by_hand);
    if what.by_hand {
        // Ctrl+J: a line break that sends nothing.
        typed.iter_mut().filter(|byte| **byte == b'\r').for_each(|byte| *byte = b'\n');
    }
    if enter {
        typed.push(b'\r');
    }
    typed
}

/// The next piece of what is left of the words. It never ends in the middle of a letter.
fn piece(left: &[u8]) -> &[u8] {
    if left.len() <= PIECE {
        return left;
    }
    let at = (1..=PIECE).rev().find(|&at| left[at] & 0xc0 != 0x80);
    &left[..at.unwrap_or(PIECE)]
}

/// Why nothing more goes in, after so many bytes.
fn stopped(read: usize, why: Not) -> Typed {
    match read {
        0 => Typed::No { why },
        read => Typed::Part { read: read as u32 },
    }
}

/// What was so at a look, which the holder asks for again as the bytes go in.
struct Seen {
    /// How much had been printed.
    printed: u64,
    stops: u64,
}

impl Follower {
    /// Presses the key of a card, only while these rows read as the person has read them and nobody
    /// has typed since they did.
    pub(super) async fn presses(&self, rows: BTreeMap<u16, String>, key: &Key) -> Typed {
        let (since, until) = (Instant::now(), Instant::now() + PRESSES);
        // Also where the instance has the keyboard: it is another writer.
        let Ok(_keyboard) = timeout_at(until, self.keyboard.lock()).await else {
            return Typed::No { why: Not::Late };
        };
        // What was typed right before, at the computer or on a phone, may be the answer as well.
        let desk = self.state().desk;
        let just = desk.last.is_some_and(|last| within(SHOWS, last));
        // A page waits for no answer, so what was typed before doesn't matter there. Only a key right
        // after it came may be closing it, and then this one is for what comes next.
        let (held, keys) = match key.on_a_page {
            true => (just && desk.keys != key.typed.terminal, desk.keys),
            false => (just, key.typed.terminal),
        };
        let first = || key.on_a_page || self.cx.typed_below() == key.typed.below;
        if held || !first() {
            return Typed::No { why: Not::Desk };
        }
        // Its answer is noted before it goes in: the main process after this one would take another.
        if key.answers && timeout_at(until, self.keeps()).await != Ok(true) {
            return Typed::No { why: Not::Late };
        }
        let only = Only { rows, desk: Some(keys), ..Only::default() };
        let what = Type { only, ..Type::default() };
        let lasts = || !self.cx.stopped_since(since) && first();
        match self.types_pieces(&what, &key.bytes, until, &lasts).await {
            Typed::No { .. } if !first() => Typed::No { why: Not::Desk },
            typed => typed,
        }
    }

    /// `lasts`: whether anybody still wants it.
    async fn types(&self, what: &Type, bytes: &[u8], lasts: &(dyn Fn() -> bool + Sync)) -> Typed {
        let within = what.within.map(|ms| Duration::from_millis(ms.into()));
        let within = within.unwrap_or_else(|| WITHIN + EACH * (bytes.len() / PIECE) as u32);
        let until = Instant::now() + within;
        let until = self.by(&what.on).map_or(until, |by| by.min(until));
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
        let typed = self.types_pieces(what, bytes, until, lasts).await;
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
        lasts: &(dyn Fn() -> bool + Sync),
    ) -> Typed {
        let Only { rows, picture, printed, .. } = &what.only;
        // Nobody can say which program of a group reads, so nothing is typed without a look.
        if rows.is_empty() && picture.is_none() && printed.is_none() {
            return Typed::No { why: Not::Screen };
        }
        let paste = self.state().picture.now().paste;
        let typed = match what.words {
            true => as_words(what, bytes, paste),
            false => bytes.to_vec(),
        };
        // From the second piece on, what was typed has changed the screen.
        let later = Only { desk: what.only.desk, ..Only::default() };
        // The words of a dialog that none of the rows had at the first byte.
        let mut opens = Vec::new();
        let (mut read, mut stops) = (0, None);
        // An earlier version holds the session, and can't look at the moment in which it types.
        // Remove this once none of those is open.
        let mut old = false;
        loop {
            let next = if what.words { piece(&typed[read..]) } else { &typed };
            let seen = match read {
                0 => self.sees(&what.only, until.min(Instant::now() + BEHIND)).await.map(Some),
                _ if !opens.is_empty() => self.sees(&later, until).await.map(Some),
                _ if old => self.stands(&later).await.map(Some),
                _ => Ok(None),
            };
            let seen = match seen {
                Ok(seen) => seen,
                Err(_) if Instant::now() >= until => return stopped(read, Not::Late),
                Err(why) => return stopped(read, why),
            };
            if let Some(seen) = &seen {
                if *stops.get_or_insert(seen.stops) != seen.stops {
                    return stopped(read, Not::Stopped);
                }
                let screen = self.state().picture.packed();
                if read == 0 {
                    let unless = what.unless.iter().map(|words| pack(words));
                    opens = unless.filter(|words| !screen.contains(words.as_str())).collect();
                } else if opens.iter().any(|words| screen.contains(words.as_str())) {
                    return stopped(read, Not::Screen);
                }
            }
            // After the looks, which take a moment.
            if !lasts() {
                return stopped(read, Not::Stopped);
            }
            let program = self.program();
            let done = if old {
                match self.cx.type_to(program, next).await {
                    Ok(true) => Ok(TypedIf::Done),
                    // It doesn't say how much was read.
                    Ok(false) => return Typed::Unknown,
                    Err(closed) => Err(closed),
                }
            } else {
                let only = hold::If {
                    program: Some(program),
                    printed: seen.map(|seen| seen.printed),
                    keys: what.only.desk,
                    stops,
                    reads: what.only.reads.filter(|_| read == 0).and_then(reads),
                };
                self.cx.hold.type_if(&only, next, until).await
            };
            match done {
                Ok(TypedIf::Done) => read += next.len(),
                // Something was printed since: it is looked at again.
                Ok(TypedIf::Refused { failed }) if failed == "printed" => continue,
                Ok(TypedIf::Refused { failed }) => return stopped(read, not(&failed)),
                Ok(TypedIf::Part { read: Some(more), .. }) => {
                    return Typed::Part { read: read as u32 + more as u32 };
                }
                // All of the looks again, right before it is typed without them.
                Ok(TypedIf::Unsupported) => {
                    old = true;
                    continue;
                }
                Ok(TypedIf::Part { read: None, .. }) | Err(hold::Closed) => return Typed::Unknown,
            }
            if read == typed.len() {
                return Typed::Read;
            }
            if !opens.is_empty() {
                sleep(BETWEEN).await;
            }
        }
    }

    /// The key that stops its program, which is all that may be typed for a Stop of before.
    fn is_stop_key(&self, bytes: &[u8]) -> bool {
        let app_cursor = self.state().picture.now().app_cursor;
        let module = self.module();
        let key = plugins::stop_key(Some(&module.manifest));
        key.and_then(|key| key_bytes(key, app_cursor)).is_some_and(|key| key == bytes)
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

    /// When the phone that waits for it gives up. It says then that nobody knows, and the person
    /// goes on, so nothing goes in behind that. A Stop may come late, and a message waits by itself.
    fn by(&self, on: &On) -> Option<Instant> {
        let state = self.state();
        match on {
            On::Person { person } => state.people.get(person).map(|person| person.by),
            On::Answer { ask, .. } => {
                let answered = state.asks.get(ask).and_then(|open| open.answered_at());
                answered.map(|at| at + people::TO_A_QUESTION)
            }
            On::Message { .. } | On::Stop | On::Nobody => None,
        }
    }

    /// How the desk and the terminal are at this moment.
    async fn stands(&self, only: &Only) -> Result<Seen, Not> {
        let info = self.cx.hold.info().await.map_err(|hold::Closed| Not::Gone)?;
        if let Some(keys) = only.desk {
            let heard = self.state().desk;
            // One that an earlier version holds counts nothing, so what was heard from it counts.
            if keys != info.desk.keys.max(heard.keys)
                || info.desk.typed > heard.last.unwrap_or_default()
            {
                return Err(Not::Desk);
            }
        }
        if let Some(how) = only.reads
            && reads(how).is_none_or(|how| system::reads(&info.tty) != Some(how))
        {
            return Err(Not::Reads);
        }
        Ok(Seen { printed: info.next, stops: info.desk.stops })
    }

    /// Looks whether all of this is so, on a picture of all that was printed. The one at hand may be
    /// behind that for a moment.
    async fn sees(&self, only: &Only, behind: Instant) -> Result<Seen, Not> {
        loop {
            let Seen { printed: all, stops } = self.stands(only).await?;
            {
                let state = self.state();
                if state.front.is_none() {
                    return Err(Not::Gone);
                }
                let printed = state.picture.now().printed;
                if all <= printed {
                    return match state.picture.is(only) {
                        true => Ok(Seen { printed, stops }),
                        false => Err(Not::Screen),
                    };
                }
            }
            if Instant::now() >= behind {
                return Err(Not::Screen);
            }
            sleep(Duration::from_millis(10)).await;
        }
    }
}

/// None for a word of a later interface: nobody can say here whether that is so.
fn reads(how: Reads) -> Option<hold::Reads> {
    match how {
        Reads::Lines => Some(hold::Reads::Lines),
        Reads::Keys => Some(hold::Reads::Keys),
        Reads::Unshown => Some(hold::Reads::Unshown),
        Reads::Unknown => None,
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
