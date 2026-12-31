// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Something in a program's terminal waits for a key, and no hook or interface of it says what. A
//! phone gets that piece of the screen as it is, and can press keys on it. Nothing on it is read as
//! an answer, and no key is typed that a person didn't press.

use crate::hold::TypedIf;
use crate::hub::call::no;
use crate::hub::{AskTicket, Cx, Tap};
use crate::system;
use crate::term::key_bytes;
use kr_plugin_api::manifest::Manifest;
use kr_wire::{AskWhat, Got, Why};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// How long something has to wait before a phone hears of it: a program draws a screen in pieces.
const WAITS: Duration = Duration::from_millis(1200);
/// How long a key may take to show. Until then, or until the screen changes, no other key goes in:
/// two phones would answer two dialogs with what one of them saw.
const SHOWS: Duration = Duration::from_secs(2);
/// The keys that only move, on what they are pressed on.
const MOVES: [&str; 6] = ["up", "down", "left", "right", "pageup", "pagedown"];
/// Who opens a page waits for it, so it comes sooner.
const PAGE_WAITS: Duration = Duration::from_millis(300);
/// The keys that a page may have: they show more of it or close it. None says yes to anything,
/// whatever stands there, so what is read on a page needs no care about money or terms.
const ON_A_PAGE: [&str; 5] = ["esc", "left", "right", "pageup", "pagedown"];
const PAGE_LINES: usize = 500;
/// The lines that fit on a phone's card, and how much of a row goes on one of them. A card with more
/// holds its buttons back until the person has scrolled to the top.
const LINES: usize = 7;
const WIDE: usize = 36;

/// Words of screens where a key buys something or agrees to terms, as they read without spaces. A
/// phone may only back out of one: what it costs or says is answered in the terminal. On a program's
/// own screens the words of its plugin count as well.
const BUYS: [&str; 6] =
    ["acceptterms", "youagreeto", "addfunds", "addcredits", "buycredits", "upgradeyourplan"];

/// Those of them that only agree to terms. Installers ask that as a plain question of
/// their own, which names its answers and can be typed in the message box all the same.
const AGREES: [&str; 2] = ["acceptterms", "youagreeto"];

/// Whether a key on this screen of the plugin's program would do one of them, however the rows
/// break the words.
pub fn buys(rows: &[String], plugin: Option<&Manifest>) -> bool {
    let shown = unspaced(rows);
    let agent = plugin.is_some_and(|plugin| plugin.program.agent);
    let own = plugin.map(|plugin| plugin.screen.buys.as_slice()).unwrap_or_default();
    BUYS.iter().any(|words| shown.contains(words) && (agent || !AGREES.contains(words)))
        || own.iter().any(|words| shown.contains(&unspaced(slice::from_ref(words))))
}

fn unspaced(rows: &[String]) -> String {
    let chars = rows.iter().flat_map(|row| row.chars()).filter(|c| !c.is_whitespace());
    chars.flat_map(char::to_lowercase).collect()
}

#[derive(Default)]
pub struct TerminalCard {
    /// A phone pressed Stop on the card, and it went in.
    stopped: bool,
    since: Option<Instant>,
    up: Option<Up>,
    /// The card that was up before, also in the main process before this one. The same screen is the
    /// same question to the phones, which have rung for it.
    known: Option<Known>,
    /// Whoever knows the program says which keys answer what is on the screen.
    pub given: Vec<String>,
    /// What the person reads in place of the rows, where whoever knows the program says it better.
    pub says: Vec<String>,
    /// The keys that go in for one of `given`, where that isn't the key itself.
    pub types: BTreeMap<String, Vec<String>>,
    /// The name of what the person opened to read, where nothing waits. See [`AskWhat::is_page`].
    pub page: Option<String>,
    /// How often somebody had typed when the screen came to read as it does. A key after that may
    /// have answered it.
    pub typed: Keys,
    /// Since which picture the rows read as they do, where somebody counts the pictures.
    pub stands_since: u64,
    /// What a command asks that no plugin knows, in place of all of `given`.
    pub offer: Option<Offer>,
}

pub fn new_id() -> String {
    system::random::<16>().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// How often somebody had typed.
#[derive(Clone, Copy, Default)]
pub struct Keys {
    /// In the terminal, at the computer or on a phone, as the holder counts it.
    pub terminal: u64,
    /// Below a conversation, since this main process started: with the keys there, or as a line
    /// that a program was given.
    pub below: u64,
}

impl Keys {
    fn min(self, other: Keys) -> Keys {
        Keys { terminal: self.terminal.min(other.terminal), below: self.below.min(other.below) }
    }
}

/// What a later card needs, to tell that it is this one and may be answered.
#[derive(Clone)]
pub struct Known {
    /// The picture that the phones have, and the card's id.
    pub seen: u64,
    pub id: String,
    /// See [`TerminalCard::typed`].
    pub typed: Keys,
    /// By a phone, on that picture.
    pub answered: bool,
    /// See [`TerminalCard::stands_since`]. Later rows that read the same are another dialog.
    pub stands_since: u64,
}

pub struct Offer {
    pub keys: Vec<String>,
    /// Those of them that are typed as they are written: "y", or "yes".
    pub typed: Vec<String>,
    /// With Enter behind them, where the system reads the line.
    pub enter: bool,
    /// What a phone pressed goes in at this look. Not at one that only shows what is new, which may
    /// come before it is known that nothing more was printed.
    pub answer: bool,
    /// Part of which picture this is: it goes up when something else has typed.
    pub stamp: u64,
    /// The row where what asks begins.
    pub from: usize,
}

struct Up {
    id: String,
    ticket: AskTicket,
    headline: String,
    /// Which picture of the screen the phone has.
    seen: u64,
    /// What `TerminalCard::typed` was for that one.
    typed: Keys,
    /// Only Esc is offered and taken: the rest is for the terminal.
    back_only: bool,
    /// It is a page, see [`TerminalCard::page`].
    page: bool,
    /// The last key of a phone that went in.
    pressed: Option<Pressed>,
    /// A key that `tapped` has taken in and `look` has not.
    next: Option<Tap>,
}

struct Pressed {
    /// It didn't go in after all.
    refused: Arc<AtomicBool>,
    /// The picture that it went in on.
    on: u64,
    at: Instant,
    /// It answers, so that no second key goes in on the same picture, however long that one stays.
    answers: bool,
    /// It sends the answer, so that whatever the screen holds next is something else.
    sends: bool,
}

/// What a phone pressed, for whoever showed the card to type.
#[must_use]
pub struct Key {
    pub bytes: Vec<u8>,
    /// It doesn't only move, so the card takes no other one.
    pub answers: bool,
    /// See [`TerminalCard::typed`].
    pub typed: Keys,
    /// Nothing is answered by it, whatever was typed before.
    pub on_a_page: bool,
    done: oneshot::Sender<Got>,
    refused: Arc<AtomicBool>,
}

impl Key {
    /// Says to the phone what became of it.
    pub fn done(self, got: Got) {
        let _ = self.done.send(got);
    }

    /// Types it for this program only, and only while nothing has been printed since this offset,
    /// while whoever shows the card looks at the screen again.
    pub fn types(self, cx: &Cx, program: u32, printed: u64) {
        let cx = cx.clone();
        tokio::spawn(async move {
            let got = self.press(&cx, program, printed).await;
            self.done(got);
        });
    }
}

impl Key {
    async fn press(&self, cx: &Cx, program: u32, printed: u64) -> Got {
        let typed = cx.type_answer(program, printed, self.typed, &self.bytes).await;
        // Then another key may go in.
        self.refused.store(matches!(typed, Ok(TypedIf::Refused { .. })), Ordering::Relaxed);
        match typed {
            Ok(TypedIf::Done) => Got::Done,
            Ok(TypedIf::Refused { failed }) => match failed.as_str() {
                "printed" => no(Why::NotNow, "The screen changed. Look again."),
                "keys" => typed_there(),
                _ => no(Why::Gone, "It isn't waiting any more."),
            },
            Ok(_) => no(Why::Gone, "It isn't waiting any more."),
            Err(_) => no(Why::Gone, "This session has ended."),
        }
    }
}

impl TerminalCard {
    /// Whether what is on the screen now is another thing to answer than what the card shows: other
    /// words, or anything at all after a key that sent an answer.
    pub fn moved_on(&self, headline: &str, rows: &[String], offer: &Offer) -> bool {
        self.up.as_ref().is_some_and(|up| {
            up.headline != headline
                || up.pressed.as_ref().is_some_and(|pressed| pressed.sends)
                    && up.seen != of_command(&piece(rows), offer.stamp)
        })
    }

    /// The same for what a plugin says that it is called. Without a name it may just be hard to read.
    pub fn is_another(&self, headline: &str) -> bool {
        let named = |up: &&Up| !up.headline.is_empty() && !headline.is_empty();
        self.up.as_ref().filter(named).is_some_and(|up| up.headline != headline)
    }

    /// Whether this is what waited before the last start.
    pub fn knows(&self, rows: &[String], offer: &Offer) -> bool {
        let known = self.known.as_ref();
        known.is_some_and(|known| known.seen == of_command(&piece(rows), offer.stamp))
    }

    /// Takes it off the phone, as answered.
    pub fn close(&mut self) {
        self.since = None;
        // Only what was up here: right after a restart, what waited before may not count yet.
        if let Some(up) = self.up.take() {
            self.known = None;
            // Not by whom: after a phone's arrow key, the person may have finished at the desk.
            up.ticket.answered_here("Closed");
        }
    }

    pub fn up(&self) -> bool {
        self.up.is_some()
    }

    pub fn kept(&self) -> Option<Known> {
        let Some(up) = &self.up else { return self.known.clone() };
        let (seen, id, typed) = (up.seen, up.id.clone(), up.typed);
        let answered = up.pressed.as_ref().is_some_and(|pressed| {
            pressed.on == seen && pressed.answers && !pressed.refused.load(Ordering::Relaxed)
        });
        Some(Known { seen, id, typed, answered, stands_since: self.stands_since })
    }

    pub fn restore(&mut self, kept: Option<Known>) {
        self.known = kept;
    }

    /// Takes it off the phone as well where nobody says any more that something waits. If it is said
    /// again of the same rows, it is the same dialog, and one answer is all that it gets.
    pub fn rests(&mut self) {
        let (was_up, mut known) = (self.up(), self.kept());
        self.close();
        // A phone that has put a card away takes none with that id any more.
        if was_up && let Some(known) = &mut known {
            known.id = new_id();
        }
        self.known = known;
    }

    /// What waits has waited long enough already, so that its card goes up at the next look.
    pub fn settled(&mut self) {
        self.since = self.since.or_else(|| Instant::now().checked_sub(WAITS));
    }

    /// Refuses what a phone pressed before it could have seen what was printed last.
    pub fn turn_away(&mut self) {
        let Some(up) = &mut self.up else { return };
        while let Some(tap) = up.next.take().or_else(|| up.ticket.taps().try_recv().ok()) {
            let _ = tap.done.send(no(Why::NotNow, "The screen changed. Look again."));
        }
    }

    /// Something waits, and its card comes when it has waited a moment.
    pub fn coming(&self) -> bool {
        self.since.is_some() && self.up.is_none()
    }

    /// Returns when a phone has pressed a key on the card, for a follower that doesn't look often.
    /// The next `look` takes the key.
    pub async fn tapped(&mut self) {
        if let Some(up) = &mut self.up
            && up.next.is_none()
        {
            up.next = up.ticket.taps().recv().await;
            if up.next.is_some() {
                return;
            }
        }
        std::future::pending().await
    }

    /// Call it on every look at the screen. `waits`: what to call it, while something on the screen
    /// waits for a key that nothing else explains. Once it is `None` again, it was answered.
    /// `app_cursor`: how the program wants the arrows. `back_only`: nothing on it may be said yes to,
    /// see [`buys`]. The key that a phone pressed is the caller's to type.
    pub fn look(
        &mut self,
        cx: &Cx,
        rows: &[String],
        app_cursor: bool,
        app_name: &str,
        waits: Option<&str>,
        back_only: bool,
    ) -> Option<Key> {
        let Some(headline) = waits else {
            self.close();
            return None;
        };
        let page = self.page.is_some();
        // A phone that has put a dialog away would ring for no other with its id.
        if self.up.as_ref().is_some_and(|up| up.page != page) {
            self.close();
        }
        let since = *self.since.get_or_insert_with(Instant::now);
        let on_a_page = |key: &String| ON_A_PAGE.contains(&key.as_str());
        if page {
            self.given.retain(on_a_page);
            self.types.retain(|_, keys| keys.iter().all(on_a_page));
            // However it was made, it can be closed.
            if !self.given.iter().any(|key| key == "esc") {
                self.given.push("esc".to_owned());
            }
        }
        let back_only = back_only && !page;
        let offer = self.offer.as_ref();
        let near = offer.map(|offer| near(rows, offer.from));
        let rows = piece(rows);
        let seen = match offer {
            Some(offer) => of_command(&rows, offer.stamp),
            // Whoever reads other words, or whose key does something else, sees another card.
            None => {
                let mut hasher = DefaultHasher::new();
                (&rows, headline, &self.says, &self.given, &self.types).hash(&mut hasher);
                // Only there: an earlier version has kept this of what else was answered.
                if page {
                    self.page.hash(&mut hasher);
                }
                hasher.finish()
            }
        };
        // A page is told whole, with more lines than its rows where two of them share one.
        let most = if page { PAGE_LINES } else { rows.len() };
        let says: Vec<String> = self.says.iter().take(most).cloned().collect();
        let keys: Vec<String> = match offer {
            // Only where the program knows of Esc: elsewhere it may be "any key".
            Some(offer) if back_only => {
                offer.keys.iter().filter(|key| *key == "esc").cloned().collect()
            }
            _ if back_only => vec!["esc".to_owned()],
            Some(offer) => offer.keys.clone(),
            None => self.given.clone(),
        };
        let shown = |rows: Vec<String>| {
            let text = match headline {
                "" if back_only => "Answer this one in Terminal.",
                headline => headline,
            };
            // What only the terminal may answer is shown whole.
            let rows = match near {
                Some(near) if !back_only => near,
                None if !back_only && !says.is_empty() => says.clone(),
                _ => rows,
            };
            AskWhat::InTerminal {
                text: text.to_owned(),
                keys: keys.clone(),
                rows,
                seen,
                page: self.page.clone(),
            }
        };
        let mut key = None;
        match &mut self.up {
            None if since.elapsed() >= if page { PAGE_WAITS } else { WAITS }
                && !rows.is_empty() =>
            {
                let same =
                    |known: &Known| known.seen == seen && self.stands_since <= known.stands_since;
                let known = self.known.take().filter(same);
                // Keys in a session that an earlier version holds are counted anew.
                let typed = known.as_ref().map_or(self.typed, |known| known.typed.min(self.typed));
                let answered = known.as_ref().is_some_and(|known| known.answered);
                let pressed = answered.then(|| Pressed {
                    refused: Arc::default(),
                    on: seen,
                    at: Instant::now(),
                    answers: true,
                    sends: false,
                });
                let id = known.map_or_else(new_id, |known| known.id);
                let ticket = cx.ask(id, app_name, shown(rows));
                let id = ticket.id().to_owned();
                let headline = headline.to_owned();
                let next = None;
                let up = Up { id, ticket, headline, seen, typed, back_only, page, pressed, next };
                self.up = Some(up);
            }
            None => {}
            Some(up) => {
                if up.seen != seen || up.headline != headline || up.back_only != back_only {
                    up.seen = seen;
                    up.typed = self.typed;
                    up.back_only = back_only;
                    headline.clone_into(&mut up.headline);
                    up.ticket.show(shown(rows));
                }
                while offer.is_none_or(|offer| offer.answer)
                    && let Some(tap) = up.next.take().or_else(|| up.ticket.taps().try_recv().ok())
                {
                    let typed = offer.filter(|offer| offer.typed.contains(&tap.key));
                    // Never where only the way back is left: "esc" is Esc there.
                    let stands_for = self.types.get(&tap.key).filter(|_| !back_only);
                    let bytes = match typed {
                        Some(offer) if offer.enter => Some(format!("{}\r", tap.key).into_bytes()),
                        Some(_) => Some(tap.key.clone().into_bytes()),
                        None if let Some(keys) = stands_for => {
                            let keys = keys.iter().map(|key| key_bytes(key, app_cursor));
                            keys.collect::<Option<Vec<_>>>().map(|keys| keys.concat())
                        }
                        None => key_bytes(&tap.key, app_cursor),
                    };
                    match bytes {
                        // A page may count while it is read, and its keys do the same on each.
                        _ if tap.seen != seen && !page => {
                            let text = "The screen changed. Look again.";
                            let _ = tap.done.send(no(Why::NotNow, text));
                        }
                        None => {
                            let _ = tap.done.send(no(Why::Unsupported, "That isn't a key."));
                        }
                        // One at a time, also on a page.
                        Some(_) if key.is_some() => {
                            let text = "A key was just pressed. Look again.";
                            let _ = tap.done.send(no(Why::NotNow, text));
                        }
                        Some(_) if offer.is_none() && !keys.contains(&tap.key) => {
                            let text = "This key isn't on the card. Look again.";
                            let _ = tap.done.send(no(Why::NotNow, text));
                        }
                        Some(_) if up.back_only && tap.key != "esc" => {
                            let text = "Answer this one in Terminal.";
                            let _ = tap.done.send(no(Why::NotNow, text));
                        }
                        Some(_)
                            if up.pressed.as_ref().is_some_and(|pressed| {
                                // A page may count on while it closes.
                                (page || pressed.on == seen)
                                    && !pressed.refused.load(Ordering::Relaxed)
                                    && match page {
                                        true => pressed.answers && pressed.at.elapsed() < SHOWS,
                                        false => pressed.answers || pressed.at.elapsed() < SHOWS,
                                    }
                            }) =>
                        {
                            let text = match offer {
                                Some(_) => "A key was just pressed. Look again.",
                                None if page => "It was closed just now.",
                                // Until its rows change, however long that takes.
                                None => "It was answered just now. If it still asks, use Terminal.",
                            };
                            let _ = tap.done.send(no(Why::NotNow, text));
                        }
                        Some(bytes) => {
                            self.stopped |= tap.key == "ctrl+c";
                            let pressed = stands_for.map_or(slice::from_ref(&tap.key), |keys| keys);
                            let enter = pressed.iter().any(|key| key == "enter" || key == "esc");
                            let moves = pressed.iter().all(|key| MOVES.contains(&key.as_str()));
                            let refused = Arc::<AtomicBool>::default();
                            let answers = match offer {
                                Some(_) => enter || typed.is_some(),
                                None => !moves,
                            };
                            up.pressed = Some(Pressed {
                                refused: Arc::clone(&refused),
                                on: seen,
                                at: Instant::now(),
                                // An agent's dialog may stay on the same picture for its next step.
                                // A plugin's card is another one then.
                                answers,
                                sends: enter || typed.is_some_and(|offer| offer.enter),
                            });
                            // Whatever else was pressed on this picture is refused above.
                            let (done, typed) = (tap.done, up.typed);
                            let on_a_page = page;
                            key = Some(Key { bytes, answers, typed, on_a_page, done, refused });
                        }
                    }
                }
            }
        }
        key
    }

    /// The key that `look` gave last didn't go in, so another one may.
    pub fn not_pressed(&mut self) {
        if let Some(up) = &mut self.up {
            up.pressed = None;
        }
    }

    /// Whether Stop went in since this was last asked.
    pub fn take_stopped(&mut self) -> bool {
        std::mem::take(&mut self.stopped)
    }

    /// Takes it off the phone without an answer: the program is gone, or something else tells the
    /// phone what waits.
    pub fn withdraw(&mut self) {
        self.since = None;
        self.known = None;
        self.up = None;
    }
}

/// What a phone hears where a key beside the card may have answered it.
pub fn typed_there() -> Got {
    no(Why::NotNow, "Something was typed already. If it still asks, answer it in Terminal.")
}

/// Every drawn row. A key is pressed on what a person has read, so nothing is left out.
fn piece(rows: &[String]) -> Vec<String> {
    let end = rows.iter().rposition(|row| !row.trim().is_empty()).map_or(0, |at| at + 1);
    let rows = rows[..end].iter().map(|row| row.trim_end().to_owned());
    rows.skip_while(String::is_empty).collect()
}

/// The end of the screen: all of what asks, and what stands above it while that fits.
fn near(rows: &[String], from: usize) -> Vec<String> {
    let end = rows.iter().rposition(|row| !row.trim().is_empty()).map_or(0, |at| at + 1);
    let tall = |row: &String| row.trim_end().chars().count().div_ceil(WIDE).max(1);
    let mut from = from.min(end);
    let mut lines: usize = rows[from..end].iter().map(tall).sum();
    while from > 0 && lines + tall(&rows[from - 1]) <= LINES {
        from -= 1;
        lines += tall(&rows[from]);
    }
    piece(&rows[from..end])
}

/// Which picture of a command's screen this is. Two of its questions may differ by a number
/// alone, so only a spinner's own glyphs are left out, which turn under a question that waits.
fn of_command(rows: &[String], stamp: u64) -> u64 {
    let mut hasher = DefaultHasher::new();
    stamp.hash(&mut hasher);
    for row in rows {
        for c in row.chars() {
            (if spins(c) { '*' } else { c }).hash(&mut hasher);
        }
        '\n'.hash(&mut hasher);
    }
    hasher.finish()
}

fn spins(c: char) -> bool {
    matches!(c, '\u{2800}'..='\u{28ff}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins;

    fn rows(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_screen_that_sells_or_binds_is_only_backed_out_of() {
        let asks = |program: &str, screen: &str| {
            let plugin = plugins::for_command(program);
            buys(&rows(screen), plugin.as_ref().map(|plugin| &plugin.manifest))
        };
        let dialog = |screen: &str| asks("claude", screen);
        assert!(dialog(" Fast mode\n Draws from usage  credits at a higher rate.\n esc to cancel"));
        assert!(dialog(" Updates to Consumer Terms and Policies\n ❯ Continue"));
        assert!(dialog(" ❯ Upgrade to Pro\n   Not now"));
        assert!(!dialog(" Select model\n ❯ 1. Haiku\n enter to confirm"));
        let dialog = |screen: &str| asks("codex", screen);
        assert!(dialog(" › Upgrade to Plus\n   Later"));
        assert!(dialog("  Use this reset?\n› 1. Use reset\n  2. Cancel"));
        assert!(dialog("Data shared with this app is subject to the app's terms of\n service"));
        // Its plugin's words, and a line that only speaks of its plan.
        let dialog = |screen: &str| asks("opencode", screen);
        assert!(dialog("   Free limit reached        esc\n\n   Subscribe to OpenCode Go for"));
        assert!(!dialog("Free usage limit reached. Subscribe to OpenCode Go to keep going"));
        // They say nothing about what another program asks.
        assert!(!asks("make", "Free limit reached. Use this reset? [y/N]"));
        // A command's own question may agree to terms, as winget's does, but never buys.
        let ask = "Do you agree to all the source agreements terms?\n[Y] Yes  [N] No:";
        assert!(dialog(ask) && !asks("winget", ask));
        assert!(asks("winget", "Add funds to go on? [y/N]"));
    }
}
