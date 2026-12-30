// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Stop, and the messages that waited then. Esc alone would run them at once, so Stop first takes
//! them back into the box, as Up does at the desk, and clears it. Where that can't be, as under a
//! dialog, it presses Esc again until nothing runs. Nothing sends them then until the person says
//! so. What it takes to send one is kept with its row.

use super::follow::{Back, Follow, Msg, Now, UNTAKEN, Waiting};
use super::transcript::Typed;
use super::{Screen, say, screen};
use crate::agents::no;
use crate::hold;
use crate::hub::{Cx, Done, now};
use kr_wire::{Got, Why};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{OwnedMutexGuard, mpsc, oneshot};
use tokio::time::{Instant, sleep};

const UP: &[u8] = b"\x1b[A";
const DOWN: &[u8] = b"\x1b[B";
const ESC: &[u8] = b"\x1b";
/// Puts a half-typed line aside, and brings it back.
const STASH: &[u8] = b"\x13";
const CLEAR: &[u8] = b"\x03";

/// How long Claude Code may take to close what stood over its prompt after Esc, to begin what
/// waited, and to end a turn that a command holds up.
const CLOSES: Duration = Duration::from_millis(400);
const BEGINS: Duration = Duration::from_millis(150);
/// How long it may take to show what a key did, on a computer that is busy.
const SLOW: Duration = Duration::from_millis(1500);
const ENDS: Duration = Duration::from_secs(4);

/// Who stops Claude Code.
#[derive(Clone, Copy, PartialEq)]
pub enum By {
    Button,
    /// Esc as a key, which closes what stands over the prompt and no more.
    Key,
    /// A turn began by itself after a person's stop.
    Itself,
}

enum Stopped {
    Rests,
    GoesOn,
    /// Claude Code isn't in front.
    Gone,
    /// Something else is on the screen.
    Elsewhere(&'static str),
}

type Follower = mpsc::WeakUnboundedSender<Msg>;

fn tell(me: &Follower, message: Msg) {
    if let Some(me) = me.upgrade() {
        let _ = me.send(message);
    }
}

/// The number of the next message that is typed.
pub fn serial() -> u64 {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    SERIAL.fetch_add(1, Ordering::Relaxed)
}

/// How things are, for whoever has the keyboard in hand: neither a stop nor a button that changes
/// the conversation comes between this and what is typed then.
pub async fn now_of(me: &Follower) -> Option<Now> {
    let (reply, answer) = oneshot::channel();
    tell(me, Msg::Now(reply));
    answer.await.ok()
}

/// Types a phone's message, told to the follower first, so that it knows it when Claude Code
/// writes it down. `row`: the one of a message that was held, or that waited for an answer, which is
/// the second. `now`: how things were when this had the keyboard.
pub async fn type_told(
    cx: &Cx,
    screen: &Screen,
    me: &Follower,
    row: Option<(String, bool)>,
    (text, files): (&str, &[String]),
    &Now { draft, idle, stops, .. }: &Now,
    send_now: bool,
) -> Result<say::Said, hold::Closed> {
    let serial = serial();
    let (held, later) = (row.is_some(), row.as_ref().is_some_and(|(_, later)| *later));
    let id = row.map(|(id, _)| id);
    let words = say::typed(text).trim().to_owned();
    // A command that was held, sent at rest.
    let command = held && idle && words.starts_with(['/', '!']);
    let row = id.clone();
    let typed = Typed { serial, id, words, files: files.to_vec(), at: now(), taken: false };
    let (heard, told) = oneshot::channel();
    tell(me, Msg::Typing(typed, stops, heard));
    if told.await != Ok(true) {
        row.iter().for_each(|id| cx.hold(id));
        return Ok(say::Said::Stopped);
    }
    let said = say::message(cx, screen, text, files, draft, idle, send_now).await;
    let in_box = match said {
        Ok(say::Said::Sent) => {
            tell(me, Msg::Sent { serial, command });
            return said;
        }
        // A held message would be there twice, so the box is emptied of it where that is sure.
        Ok(say::Said::Kept) if held => !say::take_out(cx, screen, idle).await,
        _ => false,
    };
    let again = later && matches!(said, Ok(say::Said::Held));
    tell(me, Msg::Unsent { serial, in_box, again });
    said
}

/// What waits in Claude Code's queue now, and whether it works.
async fn look(me: &Follower) -> Waiting {
    let (reply, answer) = oneshot::channel();
    tell(me, Msg::Queue(reply));
    answer.await.unwrap_or_default()
}

/// The same, once what a phone sent just before is written down.
async fn waiting(me: &Follower) -> Waiting {
    let end = Instant::now() + say::DRAW;
    loop {
        let waiting = look(me).await;
        if !waiting.coming || Instant::now() > end {
            return waiting;
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// What stands in the box at the desk, if it is these words: a long message shows its end, and a
/// picture alone has no words to look for. `was`: what stood there before. If that was somebody's,
/// it has to be all of the words, or a draft that ends the same would count.
fn in_box(screen: &Screen, words: &str, was: Option<&str>) -> Option<String> {
    let words = say::typed(words);
    let end = say::tail(&words);
    let clean = was.is_none_or(say::empty);
    let these = |held: &String| match end.is_empty() {
        true => clean && held.contains("[image#"),
        false if clean => held.ends_with(&end) || say::pasted_in(held),
        false => was != Some(held) && held.strip_prefix('❯') == Some(&say::packed(&words)),
    };
    screen::prompt(&screen.rows()).filter(these)
}

/// Takes what waits into the box, as Up does at the desk. Gives what the box shows then.
async fn take_back(
    cx: &Cx,
    screen: &Screen,
    me: &Follower,
    waits: &Waiting,
) -> Result<Option<String>, hold::Closed> {
    let Some(last) = waits.queued.last() else { return Ok(None) };
    if !screen.type_in(cx, UP).await? {
        return Ok(None);
    }
    // Claude Code writes down each message that it takes back.
    let until = Instant::now() + say::DRAW;
    while Instant::now() < until {
        sleep(Duration::from_millis(100)).await;
        let now = look(me).await;
        // It began them before the key came, which then only recalls the last one.
        if now.left > waits.left {
            break;
        }
        if now.queued.is_empty()
            && let Some(back) = in_box(screen, last, None)
        {
            return Ok(Some(back));
        }
    }
    // Up did something else, such as recall an earlier message: undo it.
    screen.type_in(cx, DOWN).await?;
    Ok(None)
}

/// Whether there is something for an Esc to end. At rest two of them open the list of what to go
/// back to, so only a person's first may go where that isn't sure. What just began takes a moment
/// to show.
async fn has_work(screen: &Screen, me: &Follower, by: By, first: bool) -> bool {
    let until = Instant::now() + CLOSES;
    loop {
        let now = look(me).await;
        // The person has said something meanwhile.
        if by == By::Itself && !now.halted {
            return false;
        }
        // Twice in a row, such as from two phones, is too much where it isn't sure.
        let unsure = first && !now.just && (!now.rests || !screen::input(&screen.rows()));
        if now.works || now.begun.is_some() || unsure {
            return true;
        }
        if Instant::now() > until {
            return false;
        }
        sleep(Duration::from_millis(50)).await;
    }
}

/// What an Esc came to.
enum After {
    Rests,
    /// It only closed something in front of the work, or Claude Code went on with what waited.
    Again,
    GoesOn,
}

/// `over`: something stood over the prompt. `before`: how things were. `was`: what stood in the
/// box.
async fn after_esc(
    screen: &Screen,
    me: &Follower,
    over: bool,
    before: &Waiting,
    was: Option<&str>,
) -> After {
    let pressed = Instant::now();
    loop {
        sleep(Duration::from_millis(50)).await;
        let now = look(me).await;
        let back = now.begun.as_ref().and_then(|last| in_box(screen, last, was));
        // The next turn: for what waited, or because work in the background has ended.
        let unasked = now.unasked > before.unasked;
        let quiet = !now.works && now.queued.is_empty() && now.begun.is_none() && !unasked;
        if back.is_some() || quiet {
            return After::Rests;
        }
        let since = pressed.elapsed();
        if (now.left > before.left || unasked) && since > BEGINS {
            return After::Again;
        }
        // What still waits may take longer to begin on a computer that is busy.
        let calm = if now.queued.is_empty() { CLOSES } else { SLOW };
        if since > calm && !now.works {
            return After::Rests;
        }
        // Not before the key has done something: the next one would come too late, and be one of
        // two at rest.
        let closed = screen::input(&screen.rows());
        if over && since > if closed { calm } else { SLOW } {
            return After::Again;
        }
        if since > ENDS {
            return After::GoesOn;
        }
    }
}

/// Empties the box of these words. Just after an Esc, Claude Code may still take this key for the
/// turn that it stopped, so it is pressed once more. Never a third time: two on an empty box quit.
async fn clear(cx: &Cx, screen: &Screen, words: &Option<String>) -> Result<bool, hold::Closed> {
    let gone = |rows: &[String]| screen::prompt(rows) != *words;
    for _ in 0..2 {
        sleep(CLOSES).await;
        // Only with the words in the box: on an empty one this key is the first of two that quit.
        if gone(&screen.rows()) {
            return Ok(false);
        }
        screen.type_in(cx, CLEAR).await?;
        if say::until(screen, SLOW, gone).await {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Stops Claude Code, and what waited doesn't run after it.
async fn stop_all(
    cx: &Cx,
    screen: &Screen,
    me: &Follower,
    (by, draft): (By, bool),
    back: &mut Back,
) -> Result<Stopped, hold::Closed> {
    // An app from before shows a held message as one that waits, with no way to send it.
    let holds = cx.shows_held();
    let mut now = waiting(me).await;
    // Claude Code takes what still waits after an Esc, one after another or all at once, also the
    // news of what ended in the background. Stopped again before it has answered, it puts a
    // person's words back into the box.
    let mut most = now.queued.len() + 5;
    let (mut boxed, mut aside, mut up, mut first) = (None, false, true, by != By::Itself);
    let stopped = loop {
        // The person has said something meanwhile, and that turn is theirs.
        if by == By::Itself && !now.halted {
            break Stopped::Rests;
        }
        let rows = screen.rows();
        let over = !screen::input(&rows);
        // Under a dialog nobody sees the box, and the keys at the desk tell whether it is empty.
        let mut was = screen::prompt(&rows).or_else(|| draft.then(String::new));
        // Where a dialog takes the keys, Up moves in it. What can't all be held stays with Claude
        // Code, which has more of it than kr.
        if !over && up && now.keeps && !now.queued.is_empty() {
            up = false;
            // What somebody left in the box at the desk is put aside and stays. Where a draft is
            // put aside already that would lose it, and then nothing can come back into the box.
            let theirs = was.as_deref().is_some_and(|held| !say::empty(held));
            if theirs && !say::stashed(&rows) {
                if !screen.type_in(cx, STASH).await? {
                    break Stopped::Gone;
                }
                aside = true;
                sleep(Duration::from_millis(150)).await;
                was = screen::prompt(&screen.rows());
            }
            if was.as_deref().is_none_or(say::empty) {
                boxed = take_back(cx, screen, me, &now).await?;
                now = look(me).await;
            }
        }
        // As a key it goes where the person sends it.
        let key = first && by == By::Key;
        let after = match key || has_work(screen, me, by, first).await {
            false => After::Rests,
            true if !screen.type_in(cx, ESC).await? => break Stopped::Gone,
            true => after_esc(screen, me, over, &now, was.as_deref()).await,
        };
        (first, most) = (false, most - 1);
        now = look(me).await;
        match after {
            After::Again if most > 0 => {}
            After::Again | After::GoesOn => break Stopped::GoesOn,
            After::Rests => {
                if boxed.is_none() {
                    let last = now.begun.as_ref();
                    boxed = last.and_then(|last| in_box(screen, last, was.as_deref()));
                }
                break Stopped::Rests;
            }
        }
    };
    if boxed.is_some() {
        *back = Back::InBox;
        // These words are the person's now: the next message mustn't take them for its own.
        *super::lock(&screen.last) = None;
        let rests = matches!(stopped, Stopped::Rests);
        if holds && now.keeps && rests && clear(cx, screen, &boxed).await? {
            *back = Back::Held;
        }
    }
    // Where something stands in the box, this key would put that aside and lose what is aside.
    if aside && screen::prompt(&screen.rows()).is_some_and(|held| say::empty(&held)) {
        screen.type_in(cx, STASH).await?;
    }
    Ok(stopped)
}

impl Follow {
    /// Stops Claude Code, and nothing that waits runs after it.
    pub(super) fn stop(&mut self, by: By, done: Done) {
        let closes = by == By::Key
            && (screen::panel(&self.screen.rows()).is_some() || self.elsewhere().is_some());
        if by != By::Itself && !closes {
            self.stops += 1;
            self.halted |= self.working.is_some() || !self.asks.is_empty();
            self.drop_waiting(UNTAKEN);
            self.hold_later();
            self.keep();
        }
        let halts = self.halted;
        let (cx, screen, me) = (self.cx.clone(), self.screen.clone(), self.me.clone());
        let keyboard = Arc::clone(&self.keyboard);
        tokio::spawn(async move {
            // Nothing else is being typed once this has the keyboard, and then it is known what
            // waits.
            let _turn = keyboard.lock().await;
            let stopped = if closes {
                let pressed = screen.type_in(&cx, ESC).await;
                pressed.map(|pressed| if pressed { Stopped::Rests } else { Stopped::Gone })
            } else {
                match now_of(&me).await {
                    None => Ok(Stopped::Gone),
                    // Its keys would reach another conversation, or close the list.
                    Some(Now { elsewhere: Some(why), .. }) => Ok(Stopped::Elsewhere(why)),
                    Some(now) => {
                        let mut back = Back::Begun;
                        tell(&me, Msg::Taking { halts: halts && by != By::Itself });
                        let how = (by, now.draft);
                        let stopped = stop_all(&cx, &screen, &me, how, &mut back).await;
                        let rests = matches!(stopped, Ok(Stopped::Rests));
                        tell(&me, Msg::Took { back, rests });
                        stopped
                    }
                }
            };
            let got = match stopped {
                Ok(Stopped::Rests) => Got::Done,
                Ok(Stopped::GoesOn) => no(Why::NotNow, "Claude Code still works. Tap Stop again."),
                Ok(Stopped::Gone) => no(Why::Gone, "Claude Code isn't in front now."),
                Ok(Stopped::Elsewhere(why)) => no(Why::NotNow, why),
                Err(hold::Closed) => no(Why::Gone, "This session has ended."),
            };
            let _ = done.send(got);
        });
    }

    /// "Send" on a held message: Claude Code takes it at once, or queues it if it works again.
    pub(super) fn send_held(&mut self, id: &str, done: Done) {
        if let Some(why) = self.held() {
            let _ = done.send(no(Why::NotNow, why));
            return;
        }
        self.send_row(id, None, done);
    }

    /// Claude Code has its answer, and what waited for that comes now. `turn`: at the keyboard.
    pub(super) fn send_later(&mut self, id: &str, turn: OwnedMutexGuard<()>) {
        // Nobody waits to hear of it: if it isn't sent, its row has the buttons of a held message.
        self.send_row(id, Some(turn), oneshot::channel().0);
    }

    fn send_row(&mut self, id: &str, turn: Option<OwnedMutexGuard<()>>, done: Done) {
        let (cx, screen, me) = (self.cx.clone(), self.screen.clone(), self.me.clone());
        let (keyboard, id, stops) = (Arc::clone(&self.keyboard), id.to_owned(), self.stops);
        tokio::spawn(async move {
            let later = turn.is_some();
            let _turn = match turn {
                Some(turn) => turn,
                None => keyboard.lock_owned().await,
            };
            // One that nobody sees refused is held, with the buttons to send or delete it.
            let refused = |got: Got| {
                if later {
                    cx.hold(&id);
                }
                got
            };
            let got = 'got: {
                let now = now_of(&me).await;
                if now.as_ref().is_some_and(|now| now.stops != stops) {
                    break 'got refused(no(Why::NotNow, UNTAKEN));
                }
                let Some(now @ Now { conversation: Some(_), elsewhere: None, .. }) = now else {
                    let text = "Claude Code is in another conversation, so this wasn't sent.";
                    break 'got refused(no(Why::NotNow, text));
                };
                let conversation = now.conversation.as_deref().unwrap_or_default();
                let message = match later {
                    true => cx.waits(&id, conversation).ok_or(no(Why::NothingThere, UNTAKEN)),
                    false => cx.claim(&id, conversation),
                };
                let message = match message {
                    Ok(message) => message,
                    Err(not_now) => break 'got refused(not_now),
                };
                let files = message.send["files"].as_array().into_iter().flatten();
                let files: Vec<String> =
                    files.filter_map(|file| file.as_str()).map(str::to_owned).collect();
                let what = (message.text.as_str(), files.as_slice());
                let row = Some((id.clone(), later));
                say::got(type_told(&cx, &screen, &me, row, what, &now, false).await)
            };
            let _ = done.send(got);
        });
    }
}
