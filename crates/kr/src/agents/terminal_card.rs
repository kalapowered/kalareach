// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Something in a program's terminal waits for a key, and no hook or interface of it says what. A
//! phone gets that piece of the screen as it is, and can press keys on it. Nothing on it is read as
//! an answer, and no key is typed that a person didn't press.

use super::no;
use crate::hold::TypedIf;
use crate::hub::{AskTicket, Cx, Tap};
use crate::term::key_bytes;
use crate::{plugins, system};
use kr_wire::{AskWhat, Got, Why};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::slice;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// How long something has to wait before a phone hears of it: a program draws a screen in pieces.
const WAITS: Duration = Duration::from_millis(1200);
/// How long a key may take to show. Until then, or until the screen changes, no other key goes in:
/// two phones would answer two dialogs with what one of them saw.
const SHOWS: Duration = Duration::from_secs(2);
/// The keys that only move, on what they are pressed on.
const MOVES: [&str; 4] = ["up", "down", "left", "right"];
/// The lines that fit on a phone's card, and how much of a row goes on one of them. A card with more
/// holds its buttons back until the person has scrolled to the top.
const LINES: usize = 7;
const WIDE: usize = 36;

/// Words of screens where a key buys something or agrees to terms, as they read without spaces. A
/// phone may only back out of one: what it costs or says is answered in the terminal. A program's
/// own words come on top of them, from its plugin.
const BUYS: [&str; 9] = [
    "acceptterms",
    "consumerterms",
    "youagreeto",
    "addfunds",
    "addcredits",
    "buycredits",
    "upgradeyourplan",
    "upgradetopro",
    "upgradetoplus",
];

/// Those of them that only agree to terms. winget and installers ask that as a plain question of
/// their own, which names its answers and can be typed in the message box all the same.
const AGREES: [&str; 3] = ["acceptterms", "consumerterms", "youagreeto"];

/// `plain`: a command asks it, and no agent.
pub fn buys(rows: &[String], plain: bool) -> bool {
    let shown = unspaced(rows);
    BUYS.iter().any(|words| shown.contains(words) && !(plain && AGREES.contains(words)))
        || plugins::all().iter().any(|one| says_any(rows, &one.screen.buys))
}

/// Whether any of these words is there, however the rows break them.
pub fn says_any(rows: &[String], words: &[String]) -> bool {
    let shown = unspaced(rows);
    words.iter().any(|words| shown.contains(&unspaced(std::slice::from_ref(words))))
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
    /// The picture and the id of the card that the main process before this one had up. The same
    /// screen is the same question to the phones, which have rung for it.
    known: Option<(u64, String)>,
    /// A digit that on the screen at hand only moves to its choice: Enter goes in with it, so that
    /// its button does what it says.
    pub confirms: Option<char>,
    /// Set where the rows are a menu of our own over the screen's: its choices are the only keys,
    /// and the button of choice N types the Nth of these.
    pub menu: Option<&'static [char]>,
    /// Whoever knows the program says which keys answer what is on the screen.
    pub given: Option<Vec<String>>,
    /// What the person reads in place of the rows, where whoever knows the program says it better.
    pub says: Vec<String>,
    /// The keys that go in for one of `given`, where that isn't the key itself.
    pub types: BTreeMap<String, Vec<String>>,
    /// What to offer in place of the usual keys, where whoever shows the card knows better.
    pub offer: Option<Offer>,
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
    /// The card says it in our words, about the shell's line: no key on it buys anything.
    pub own: bool,
}

struct Up {
    id: String,
    ticket: AskTicket,
    headline: String,
    /// Which picture of the screen the phone has.
    seen: u64,
    /// Only Esc is offered and taken: the rest is for the terminal.
    back_only: bool,
    /// The last key of a phone that went in.
    pressed: Option<Pressed>,
    /// A key that `tapped` has taken in and `look` has not.
    next: Option<Tap>,
}

struct Pressed {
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
    done: oneshot::Sender<Got>,
}

impl Key {
    /// Says to the phone what became of it.
    pub fn done(self, got: Got) {
        let _ = self.done.send(got);
    }

    /// Types it for this program only, while whoever shows the card looks at the screen again.
    /// `printed`: only while nothing has been printed since this offset. An agent's screen moves
    /// while its dialog waits, so there it isn't asked.
    pub fn types(self, cx: &Cx, program: u32, printed: Option<u64>) {
        let cx = cx.clone();
        tokio::spawn(async move {
            let got = press(&cx, program, printed, &self.bytes).await;
            self.done(got);
        });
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

    /// What a later main process needs, to tell that its card is this one.
    pub fn kept(&self) -> Option<(u64, String)> {
        let up = self.up.as_ref().map(|up| (up.seen, up.id.clone()));
        up.or_else(|| self.known.clone())
    }

    pub fn restore(&mut self, kept: Option<(u64, String)>) {
        self.known = kept;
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
    /// `app_cursor`: how the program wants the arrows. `cut`: the top of what waits has left the
    /// screen, so nothing may be said yes to. The key that a phone pressed is the caller's to type.
    pub fn look(
        &mut self,
        cx: &Cx,
        rows: &[String],
        app_cursor: bool,
        app_name: &str,
        waits: Option<&str>,
        cut: bool,
    ) -> Option<Key> {
        let Some(headline) = waits else {
            self.close();
            return None;
        };
        let since = *self.since.get_or_insert_with(Instant::now);
        let offer = self.offer.as_ref();
        let near = offer.map(|offer| near(rows, offer.from));
        let rows = piece(rows);
        let seen = match offer {
            Some(offer) => of_command(&rows, offer.stamp),
            None if self.given.is_none() => picture(&rows),
            // Whoever reads other words, or whose key does something else, sees another card.
            None => {
                let mut hasher = DefaultHasher::new();
                (&rows, headline, &self.says, &self.given, &self.types).hash(&mut hasher);
                hasher.finish()
            }
        };
        let says: Vec<String> = self.says.iter().take(rows.len()).cloned().collect();
        let back_only =
            cut || !offer.is_some_and(|offer| offer.own) && buys(&rows, offer.is_some());
        let menu = self.menu;
        let keys: Vec<String> = match offer {
            // Only where the program knows of Esc: elsewhere it may be "any key".
            Some(offer) if back_only => {
                offer.keys.iter().filter(|key| *key == "esc").cloned().collect()
            }
            _ if back_only => vec!["esc".to_owned()],
            Some(offer) => offer.keys.clone(),
            None => match (menu, &self.given) {
                (Some(digits), _) => (1..=digits.len()).map(|choice| choice.to_string()).collect(),
                (None, Some(keys)) => keys.clone(),
                (None, None) => keys(&rows),
            },
        };
        let shown = |rows: Vec<String>| {
            let text = match headline {
                "" if back_only => "Answer this one in the terminal.",
                headline => headline,
            };
            // What only the terminal may answer is shown whole.
            let rows = match near {
                Some(near) if !back_only => near,
                None if !back_only && !says.is_empty() => says.clone(),
                _ => rows,
            };
            AskWhat::InTerminal { text: text.to_owned(), keys: keys.clone(), rows, seen }
        };
        let mut key = None;
        match &mut self.up {
            None if since.elapsed() >= WAITS && !rows.is_empty() => {
                let known = self.known.take().filter(|(was, _)| *was == seen);
                let id = known.map(|(_, id)| id).unwrap_or_else(|| {
                    system::random::<16>().iter().map(|byte| format!("{byte:02x}")).collect()
                });
                let ticket = cx.ask(id.clone(), app_name, shown(rows));
                let headline = headline.to_owned();
                let (pressed, next) = (None, None);
                self.up = Some(Up { id, ticket, headline, seen, back_only, pressed, next });
            }
            None => {}
            Some(up) => {
                if up.seen != seen || up.headline != headline || up.back_only != back_only {
                    up.seen = seen;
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
                        None => match menu {
                            Some(digits) => digit_of(digits, &tap.key),
                            None => key_bytes(&tap.key, app_cursor),
                        },
                    };
                    match bytes {
                        _ if tap.seen != seen => {
                            let text = "The screen changed. Look again.";
                            let _ = tap.done.send(no(Why::NotNow, text));
                        }
                        None => {
                            let _ = tap.done.send(no(Why::Unsupported, "That isn't a key."));
                        }
                        Some(_) if self.given.is_some() && !keys.contains(&tap.key) => {
                            let text = "This key isn't on the card. Look again.";
                            let _ = tap.done.send(no(Why::NotNow, text));
                        }
                        Some(_) if up.back_only && tap.key != "esc" => {
                            let text = "Answer this one in the terminal.";
                            let _ = tap.done.send(no(Why::NotNow, text));
                        }
                        Some(_)
                            if up.pressed.as_ref().is_some_and(|pressed| {
                                pressed.on == seen
                                    && (pressed.answers || pressed.at.elapsed() < SHOWS)
                            }) =>
                        {
                            let text = match self.given {
                                // Until its rows change, however long that takes.
                                Some(_) => {
                                    "It was answered just now. If it still asks, use the terminal."
                                }
                                None => "A key was just pressed. Look again.",
                            };
                            let _ = tap.done.send(no(Why::NotNow, text));
                        }
                        Some(mut bytes) => {
                            if self.confirms.is_some_and(|digit| tap.key == digit.to_string()) {
                                bytes.push(b'\r');
                            }
                            self.stopped |= tap.key == "ctrl+c";
                            let pressed = stands_for.map_or(slice::from_ref(&tap.key), |keys| keys);
                            let enter = pressed.iter().any(|key| key == "enter" || key == "esc");
                            let moves = pressed.iter().all(|key| MOVES.contains(&key.as_str()));
                            up.pressed = Some(Pressed {
                                on: seen,
                                at: Instant::now(),
                                // An agent's dialog may stay on the same picture for its next step.
                                // A plugin's card is another one then.
                                answers: self.given.is_some() && !moves
                                    || offer.is_some() && (enter || typed.is_some()),
                                sends: enter || typed.is_some_and(|offer| offer.enter),
                            });
                            // Whatever else was pressed on this picture is refused above.
                            key = Some(Key { bytes, done: tap.done });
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

/// Types what a phone pressed, for this program only.
async fn press(cx: &Cx, program: u32, printed: Option<u64>, bytes: &[u8]) -> Got {
    let typed = match printed {
        Some(printed) => cx.type_answer(program, printed, bytes).await,
        None => cx.type_to(program, bytes).await.map(|all| match all {
            true => TypedIf::Done,
            false => TypedIf::Refused { failed: "program".into() },
        }),
    };
    match typed {
        Ok(TypedIf::Done) => Got::Done,
        Ok(TypedIf::Refused { failed }) if failed == "printed" => {
            no(Why::NotNow, "The screen changed. Look again.")
        }
        Ok(_) => no(Why::Gone, "It isn't waiting any more."),
        Err(_) => no(Why::Gone, "This session has ended."),
    }
}

/// What the button of a choice of our own menu types.
fn digit_of(menu: &[char], choice: &str) -> Option<Vec<u8>> {
    let at = choice.parse::<usize>().ok()?.checked_sub(1)?;
    menu.get(at).map(|&digit| digit.to_string().into_bytes())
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

/// The same for two screens that differ only in what moves by itself: spinners, what they count,
/// and countdowns.
pub fn picture(rows: &[String]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for row in rows {
        // A spinner's row counts seconds and tokens. Elsewhere only a time that something is "in"
        // moves by itself: "file-12" and "file-13" are two questions, and so are "sleep 10s" and
        // "sleep 90s".
        let spinning = row.trim_start().starts_with(spins);
        let mut still: Vec<char> = row.chars().map(|c| if spins(c) { '*' } else { c }).collect();
        let mut end = 0;
        while end < still.len() {
            let start = end;
            while still.get(end).is_some_and(char::is_ascii_digit) {
                end += 1;
            }
            let counts_down = still[..start].ends_with(&[' ', 'i', 'n', ' '])
                && matches!(still.get(end), Some('s' | 'm' | 'h'))
                && still.get(end + 1).is_none_or(|c| !c.is_alphanumeric());
            if end > start && (spinning || counts_down) {
                still.splice(start..end, ['0']);
                end = start + 1;
            }
            end += usize::from(end == start);
        }
        still.hash(&mut hasher);
    }
    hasher.finish()
}

/// The keys to offer: the ones that every dialog takes, and what the screen names.
fn keys(rows: &[String]) -> Vec<String> {
    let mut keys: Vec<String> =
        ["up", "down", "left", "right", "enter", "esc"].map(str::to_owned).to_vec();
    let text: Vec<char> = rows.join("\n").to_lowercase().chars().collect();
    // A screen that only waits for Enter numbers its notes, not its choices.
    let words: String = text.iter().filter(|c| !c.is_whitespace()).collect();
    let numbered = if words.contains("pressentertocontinue") { 0 } else { text.len() };
    let digits = (0..numbered).filter(|&at| {
        let starts = at == 0 || " \n❯›([".contains(text[at - 1]);
        let marked = text.get(at + 1).is_some_and(|c| ".):]".contains(*c));
        let ends = text.get(at + 2).is_none_or(|c| c.is_whitespace());
        starts && marked && ends && text[at].is_ascii_digit()
    });
    let mut digits: Vec<String> = digits.map(|at| text[at].to_string()).collect();
    digits.sort();
    digits.dedup();
    keys.append(&mut digits);
    let text: String = text.into_iter().collect();
    for (words, more) in [("y/n", &["y", "n"][..]), ("tab ", &["tab"]), ("space to", &["space"])] {
        if text.contains(words) {
            keys.extend(more.iter().map(|key| (*key).to_owned()));
        }
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn takes_every_drawn_row_and_its_keys() {
        let screen = rows(
            "\n Do you want to go on? (y/n)  \n❯ 1. Yes\n   2. No\n Enter to confirm · Tab to amend\n\n\n",
        );
        let piece = piece(&screen);
        assert_eq!(piece[0], " Do you want to go on? (y/n)");
        assert_eq!(piece.len(), 4);
        let keys = keys(&piece);
        assert_eq!(
            keys,
            ["up", "down", "left", "right", "enter", "esc", "1", "2", "y", "n", "tab"]
        );
    }

    #[test]
    fn a_screen_that_sells_or_binds_is_only_backed_out_of() {
        let dialog = |screen: &str| buys(&rows(screen), false);
        assert!(dialog(" Fast mode\n Draws from usage  credits at a higher rate.\n esc to cancel"));
        assert!(dialog(" Updates to Consumer Terms and Policies\n ❯ Accept terms"));
        assert!(dialog("  Use this reset?\n› 1. Use reset\n  2. Cancel"));
        assert!(dialog("Data shared with this app is subject to the app's terms of\n service"));
        // OpenCode's own words, from its plugin, and a line that only speaks of its plan.
        assert!(dialog("   Free limit reached        esc\n\n   Subscribe to OpenCode Go for"));
        assert!(!dialog("Free usage limit reached. Subscribe to OpenCode Go to keep going"));
        assert!(!dialog(" Select model\n ❯ 1. Haiku\n enter to confirm"));
        // A command's own question may agree to terms, as winget's does, but never buys.
        let ask = "Do you agree to all the source agreements terms?\n[Y] Yes  [N] No:";
        assert!(dialog(ask) && !buys(&rows(ask), true));
        assert!(buys(&rows("Add funds to go on? [y/N]"), true));
    }

    #[test]
    fn numbered_notes_that_only_wait_for_enter_are_no_choices() {
        let notes = rows(
            " Security notes:\n\n 1. It can make mistakes.\n 2. Only code you trust\n\n Press Enter to continue",
        );
        assert_eq!(keys(&notes), ["up", "down", "left", "right", "enter", "esc"]);
    }

    #[test]
    fn counts_and_spinners_don_t_make_another_picture() {
        let one = rows("⠋ Waiting 9 (12s · 800 tokens)\n Closes in 5s\n❯ 1. Yes");
        let same = rows("⠙ Waiting 10 (13s · 950 tokens)\n Closes in 14s\n❯ 1. Yes");
        let moved = rows("⠋ Waiting 9 (12s · 800 tokens)\n  1. Yes\n❯ 2. No");
        assert_eq!(picture(&one), picture(&same));
        assert_ne!(picture(&one), picture(&moved));
        for (one, other) in [
            ("Delete file-12? (y/n)", "Delete file-13? (y/n)"),
            ("Run: sleep 10s? (y/n)", "Run: sleep 90s? (y/n)"),
            ("Delete 5% of rows? (y/n)", "Delete 95% of rows? (y/n)"),
            ("backup --retain 9h? (y/n)", "backup --retain 1h? (y/n)"),
        ] {
            assert_ne!(picture(&rows(one)), picture(&rows(other)), "{one}");
        }
    }
}
