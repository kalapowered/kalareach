// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The instance of the program that has the terminal: it sees the screen, gets what persons want
//! from the program, and what it shows is what phones show. What the module leaves to the host is
//! done as for any program on the screen.

use super::{Follower, lock, process, talk, typing};
use crate::hold;
use crate::hub::buttons::numbered;
use crate::hub::call::{no, not_now};
use crate::hub::screen::{Screen, text, ways_out};
use crate::hub::terminal_card::Keys;
use crate::hub::{Cx, Done, Mail};
use crate::plugins::{self, Module};
use crate::system::{self, Program};
use crate::term::{Marked, View};
use kr_plugin_api::{Card, Event, Reads, Show, Shown, Wish, talk as api};
use kr_wire::{Got, ScreenText, SessionKind, Spot, When, Why};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// The shortest time between two pictures of the screen, and the one when nobody looks.
const PICTURE: Duration = Duration::from_millis(30);
const UNSEEN: Duration = Duration::from_millis(250);
/// How long a module that sees the screen has to say what is to be shown of it. The host shows
/// nothing until then: a program's whole screen would be there for a moment.
const FIRST: Duration = Duration::from_millis(300);

/// Dropping it says that the program isn't in front any more.
pub struct InFront {
    follower: Arc<Follower>,
    /// The host's own way to show it, for when the module leaves that to the host.
    plain: Box<Screen>,
    /// When the module last saw the screen, and when it is to see it next.
    sent: Option<Instant>,
    due: Option<Instant>,
    /// Until when it is waited for the module's first word on the screen.
    first: Option<Instant>,
    /// How the terminal read at the last look.
    reads: Option<Reads>,
}

impl Drop for InFront {
    fn drop(&mut self) {
        self.follower.behind();
    }
}

impl Cx {
    /// The instance for the program that is in front now. `drawn`: it draws in this one.
    pub fn in_front(
        &self,
        module: &Arc<Module>,
        program: &Program,
        shell: u32,
        drawn: bool,
    ) -> InFront {
        let front = self.info().map(|info| info.front).unwrap_or_default();
        let follower = self.follower(module, process(module, program), Some(front), shell, drawn);
        let mut state = follower.state();
        if drawn {
            // It may have drawn here before, and something else since.
            state.show.screen = None;
        }
        let quiet =
            !module.is_agent() && module.manifest.screen.events && state.show.screen.is_none();
        state.quiet = quiet;
        drop(state);
        InFront {
            follower,
            first: quiet.then(|| Instant::now() + FIRST),
            plain: Box::new(Screen::of(program)),
            sent: None,
            due: None,
            reads: None,
        }
    }
}

impl InFront {
    pub fn program(&self) -> hold::Program {
        self.follower.program()
    }

    /// Hooks that come now go to this one first.
    pub fn follower(&self) -> &Arc<Follower> {
        &self.follower
    }

    /// What the module saved last.
    pub fn stash(&self) -> Option<Vec<u8>> {
        self.follower.state().saved.as_ref().map(|(_, blob)| blob.clone())
    }

    /// An agent whose module leaves everything to the host.
    pub fn unfollowed(&self) -> bool {
        self.follower.module().is_agent() && self.is_plain()
    }

    pub fn is_plain(&self) -> bool {
        self.follower.is_plain()
    }

    /// The next instance is on its way.
    fn comes_back(&self) -> bool {
        let state = self.follower.state();
        state.down && state.hears
    }

    /// Its module does more than show its screen.
    pub fn speaks(&self) -> bool {
        !self.is_plain() && (self.follower.module().is_agent() || self.kind() == SessionKind::Agent)
    }

    /// It draws in another program's process.
    pub fn draws_in_another(&self) -> bool {
        self.follower.drawn
    }

    /// It drew in another program's process, and something else draws there now.
    pub fn draws_no_more(&self) -> bool {
        self.follower.drawn && matches!(self.follower.state().show.screen, Some(Shown::Plain))
    }

    /// How Conversation shows the session.
    pub fn kind(&self) -> SessionKind {
        let shown = self.follower.state().show.screen.clone();
        let agent = self.follower.module().is_agent();
        match (self.is_plain(), shown) {
            (true, _) if agent && self.comes_back() => SessionKind::Agent,
            // A shell with our lines inside it shows its commands.
            (true, _) if !self.plain.shows() => SessionKind::Shell,
            (true, _) | (_, Some(Shown::Rows { .. })) => SessionKind::Screen,
            // Its module hasn't said yet that it has messages.
            (_, None) if !agent => SessionKind::Screen,
            _ => SessionKind::Agent,
        }
    }

    pub fn takes_files(&self) -> bool {
        match self.is_plain() && !self.follower.module().is_agent() {
            true => self.plain.takes_files(),
            false => self.follower.state().show.takes_files.unwrap_or(false),
        }
    }

    /// Its program is in front now, or what it shows has to be said again.
    pub fn shown(&mut self, cx: &Cx, view: &View) {
        let number = cx.info().map(|info| info.front).unwrap_or_default();
        let follower = Arc::clone(&self.follower);
        let _showing = lock(&follower.showing);
        let (news, show) = {
            let mut state = self.follower.state();
            let news = state.front != Some(number);
            // Whoever comes back to it has seen by then what had finished. Before it is in front the
            // first time, nobody has: a turn can end while no `kr` is there, and phones ring for it.
            if news && state.was_front && finished(&state.show) {
                state.show.state = Some(api::SessionState::Idle);
            }
            state.was_front = true;
            state.front = Some(number);
            if news {
                state.picture.anew();
            }
            let mut show = state.show.clone();
            // The phones have that already, and somebody may have looked since.
            if !news && finished(&show) {
                show.state = None;
            }
            (news, show)
        };
        if news {
            self.follower.tell(Event::Front { number });
        }
        self.look(view, self.reads);
        let plain = self.is_plain();
        if plain {
            // The conversation, where the same is said, isn't there beside a screen.
            let lost = self.unfollowed() && self.follower.state().down && !self.comes_back();
            self.plain.under = lost.then(|| self.follower.lost_words());
            self.plain.shown(cx, view);
        }
        cx.kind(self.kind());
        self.follower.show(&show);
        if !plain && show.commands.is_none() {
            cx.commands(Vec::new());
        }
        if plain && self.follower.module().is_agent() {
            cx.commands(numbered(ways_out(Some(&self.follower.module().manifest))));
        }
    }

    /// Something was printed.
    pub fn output(&mut self, cx: &Cx, view: &View, at: u64, bytes: &[u8], marks: &[Marked]) {
        if self.is_plain() {
            self.plain.output(cx, view, at, bytes, marks);
        }
        let every = match self.follower.is_watched() {
            true => PICTURE,
            false => UNSEEN,
        };
        match self.sent.map(|sent| sent + every) {
            Some(next) if next > Instant::now() => self.due = Some(next),
            _ => self.look(view, self.reads),
        }
    }

    /// The terminal has another size.
    pub fn resized(&mut self, view: &View) {
        self.look(view, self.reads);
    }

    /// When it is to look at the screen once more.
    pub fn due(&self) -> Option<Instant> {
        [self.due, self.first].into_iter().flatten().min()
    }

    /// `reads`: how the terminal reads now, or did when that was last looked at.
    pub fn look(&mut self, view: &View, reads: Option<Reads>) {
        (self.sent, self.due, self.reads) = (Some(Instant::now()), None, reads);
        let below = self.follower.cx.typed_below();
        let mut state = self.follower.state();
        if self.first.take_if(|first| *first <= Instant::now()).is_some()
            && std::mem::take(&mut state.quiet)
        {
            self.follower.shows_another_way();
        }
        let typed = Keys { terminal: state.desk.keys, below };
        let news = state.picture.of(view, reads, typed);
        if matches!(state.show.screen, Some(Shown::Rows { .. })) {
            let picture = state.picture.now().picture;
            state.drawn = Some((picture, text::of(view)));
        }
        drop(state);
        if let Some(screen) = news.filter(|_| self.follower.module().manifest.screen.events) {
            self.follower.tell(Event::Screen(screen));
        }
        self.follower.cards.send_if_modified(|wanted| wanted.card.is_some());
    }

    pub fn say(&self, cx: &Cx, words: &str, files: &[String], when: When, done: Done) {
        if self.unfollowed() && !self.comes_back() {
            let _ = done.send(self.not_followed());
            return;
        }
        let files = files.iter().map(|path| talk::file_ref(crate::link::file_ref(path))).collect();
        let wish = Wish::Say { text: words.to_owned(), files, now: when == When::Now };
        self.follower.wish(wish, read(cx), done);
    }

    /// Whether these keys only dismiss something or stop it.
    pub fn leaves(&self, keys: &[String]) -> bool {
        let module = self.follower.module();
        let stop = plugins::stop_key(Some(&module.manifest));
        matches!(keys, [key] if key == "esc" || Some(key.as_str()) == stop)
    }

    pub fn not_followed(&self) -> Got {
        let module = self.follower.module();
        let name = module.name();
        no(
            Why::NotNow,
            &format!("Nothing was sent. This {name} shows only in Terminal: type it there."),
        )
    }

    /// A button of the palette, by its whole id.
    pub async fn run(&self, cx: &Cx, command: &str, value: Option<&str>, done: Done) {
        let read = read(cx);
        if command == "held/send" {
            if self.unfollowed() && !self.comes_back() {
                let _ = done.send(self.not_followed());
                return;
            }
            return self.follower.send_held(value.unwrap_or_default(), read, done);
        }
        let value = value.map(str::to_owned);
        let own = command.strip_prefix(&self.follower.module().id);
        match own.and_then(|rest| rest.strip_prefix('/')) {
            Some("stop") => self.follower.stops(read, done).await,
            Some(button) => {
                let button = button.to_owned();
                self.follower.wish(Wish::Run { button, value }, read, done);
            }
            // One of the host's own, for any screen.
            None => {
                let wish = Wish::Run { button: command.to_owned(), value };
                self.follower.plainly(wish, read, done);
            }
        }
    }

    /// Whether it takes these keys itself, and then it answers.
    pub fn takes(&self, keys: &[String]) -> bool {
        let takes = &self.follower.module().manifest.screen.takes;
        matches!(keys, [key] if takes.contains(key)) && !self.is_plain()
    }

    pub fn press(&self, cx: &Cx, keys: &[String], done: Done) {
        self.follower.wish(Wish::Keys { keys: keys.to_vec() }, read(cx), done);
    }

    pub fn move_cursor(&self, cx: &Cx, to: Spot, done: Done) {
        let state = self.follower.state();
        // The person sees only the part of the screen that the module shows.
        let (picture, first, margin) = match &state.show.screen {
            Some(Shown::Rows { picture, first, margin, .. }) => (*picture, *first, *margin),
            _ => (state.picture.now().picture, 0, 0),
        };
        drop(state);
        let at = |at: u32, from: u16| u16::try_from(at).unwrap_or(u16::MAX).saturating_add(from);
        let (row, col) = (at(to.row, first), at(to.col, margin));
        self.follower.wish(Wish::MoveTo { picture, row, col }, read(cx), done);
    }

    pub fn scroll(&self, cx: &Cx, rows: i32, done: Done) {
        let rows = rows.clamp(-200, 200) as i16;
        self.follower.wish(Wish::Scroll { rows }, read(cx), done);
    }

    /// The whole output behind an item of the conversation.
    pub fn output_of(&self, cx: &Cx, item: &str, done: Done) {
        self.follower.wish(Wish::Output { item: item.to_owned() }, read(cx), done);
    }

    /// Does what the module left to the host.
    pub async fn plainly(&mut self, cx: &Cx, view: &View, wish: Wish, done: Done) {
        let agent = self.follower.module().is_agent();
        let own = |button: &str| match button.contains('/') {
            true => button.to_owned(),
            false => format!("{}/{button}", self.follower.module().id),
        };
        let got = match wish {
            Wish::Stop => typing::stop(&self.follower).await,
            Wish::Run { button, .. }
                if agent
                    && !ways_out(Some(&self.follower.module().manifest))
                        .iter()
                        .any(|way| way.id == button) =>
            {
                not_now()
            }
            Wish::Run { button, value } => {
                return self.plain.run(cx, &own(&button), value.as_deref(), done).await;
            }
            Wish::Say { .. } if agent => self.not_followed(),
            Wish::Say { text, files, now } => {
                let files: Vec<String> = files.into_iter().map(|file| file.path).collect();
                let when = if now { When::Now } else { When::Queue };
                self.plain.say(cx, &text, &files, when, None).await
            }
            // Another key, or a click, could allow what its screen asks.
            Wish::Keys { keys } if self.unfollowed() && !self.leaves(&keys) => self.not_followed(),
            Wish::MoveTo { .. } if self.unfollowed() => self.not_followed(),
            Wish::Keys { keys } => self.presses(&keys).await,
            Wish::MoveTo { row, col, .. } => {
                let to = Spot { row: row.into(), col: col.into() };
                self.plain.move_cursor(cx, view, to).await
            }
            Wish::Scroll { rows } => self.plain.scroll(cx, view, rows.into()).await,
            _ => not_now(),
        };
        // Whoever asked may be gone, and that is fine.
        let _ = done.send(got);
    }

    async fn presses(&self, keys: &[String]) -> Got {
        for key in keys {
            let got = typing::press(&self.follower, key).await;
            if got != Got::Done {
                return got;
            }
        }
        Got::Done
    }

    /// The plugins changed, and with them the buttons that the host makes from them.
    pub fn new_buttons(&self, cx: &Cx) {
        if self.is_plain() && !self.follower.module().is_agent() {
            self.plain.new_buttons(cx);
        }
    }
}

/// When the request came in that is being done.
fn read(cx: &Cx) -> Instant {
    cx.read.unwrap_or_else(Instant::now)
}

impl Follower {
    /// Another program has the terminal.
    fn behind(&self) {
        let _showing = lock(&self.showing);
        if self.state().front.take().is_some() {
            self.tell(Event::Behind);
        }
        self.cards.send_modify(|wanted| wanted.card = None);
        self.stirred.notify_one();
    }

    /// The host shows the screen, as it does for any program.
    fn is_plain(&self) -> bool {
        let state = self.state();
        match &state.show.screen {
            _ if state.down => true,
            Some(Shown::Plain) => true,
            Some(_) => false,
            None => !self.module().is_agent() && !state.quiet,
        }
    }

    /// Somebody looks at the session, or the instance types.
    fn is_watched(&self) -> bool {
        self.state().phones.look || self.keyboard.try_lock().is_err()
    }

    /// It is shown in another way from now on, which the session's task has the screen for.
    pub(super) fn shows_another_way(&self) {
        let program = self.program();
        self.cx.mail_later(&self.runtime, Mail::Shows { program });
    }

    /// Something new that the module wants to be shown.
    pub(super) fn wants_shown(self: &Arc<Self>, show: Show) {
        let way = |shown: &Option<Shown>| shown.as_ref().map(std::mem::discriminant);
        let _showing = lock(&self.showing);
        let mut state = self.state();
        let before = way(&state.show.screen);
        note(&mut state.show, show.clone());
        let another = way(&state.show.screen) != before;
        state.quiet &= state.show.screen.is_none();
        let (front, was_front) = (state.front.is_some(), state.was_front);
        drop(state);
        if show.ready == Some(true) {
            self.ready(true);
        }
        if was_front {
            self.looks_for_web_apps();
        }
        if front {
            self.show(&show);
            if another {
                self.shows_another_way();
            }
        }
    }

    pub(super) fn wants_card(&self, card: Option<Card>) {
        let _showing = lock(&self.showing);
        let card = card.filter(|_| self.state().front.is_some());
        self.cards.send_modify(|wanted| wanted.card = card);
    }

    /// Shows what the instance wants to be shown, while it is in front.
    fn show(&self, show: &Show) {
        let cx = &self.cx;
        // Before the state: phones ring for a turn that has ended, and show its last line.
        if let Some(line) = &show.line {
            cx.line(line.clone());
        }
        if let Some(state) = show.state {
            cx.state(talk::state(state));
        }
        // Those of another program are for its own screen. The host has some for any other.
        let own = self.module().is_agent() || !self.is_plain();
        if let Some(commands) = show.commands.as_ref().filter(|_| own) {
            cx.commands(talk::commands(&self.module().id, commands));
        }
        if let Some(can_queue) = show.can_queue {
            cx.can_queue(can_queue);
        }
        if let Some(takes) = show.takes_files.filter(|_| own) {
            cx.takes_files(takes);
        }
        if let Some(Shown::Rows { picture, .. }) = &show.screen {
            let drawn = self.state().drawn.clone().filter(|(drawn, _)| drawn == picture);
            // None: the next picture is on its way to the module, or the first of them is to come.
            if let Some((_, whole)) = drawn
                && let Some(mut rows) = show.screen.as_ref().and_then(|shown| rows(shown, whole))
            {
                rows.edits = self.module().manifest.screen.edits;
                cx.show_screen(self.process.pid, rows);
            }
        }
    }
}

/// Whether it says that a turn has ended.
fn finished(show: &Show) -> bool {
    matches!(show.state, Some(api::SessionState::Finished { .. }))
}

/// Keeps what an instance wants to be shown for when it is in front again.
fn note(last: &mut Show, show: Show) {
    let Show { state, line, commands, can_queue, takes_files, screen, ready } = show;
    last.state = state.or(last.state);
    last.line = line.or(last.line.take());
    last.commands = commands.or(last.commands.take());
    last.can_queue = can_queue.or(last.can_queue);
    last.takes_files = takes_files.or(last.takes_files);
    last.screen = screen.or(last.screen.take());
    last.ready = ready.or(last.ready);
}

/// The part of the screen that the module wants to be seen.
fn rows(shown: &Shown, whole: ScreenText) -> Option<ScreenText> {
    let Shown::Rows { first, last, margin, cursor, wraps, title, status, .. } = shown else {
        return None;
    };
    let (first, last) = (usize::from(*first), usize::from(*last));
    let rows = whole.rows.into_iter().take(last + 1).skip(first);
    let rows: Vec<String> = rows.map(|row| text::without_margin(&row, *margin)).collect();
    let spot = whole.cursor.filter(|_| *cursor).and_then(|spot| {
        let row = (spot.row as usize).checked_sub(first).filter(|row| *row < rows.len())?;
        Some(Spot { row: row as u32, col: spot.col.saturating_sub((*margin).into()) })
    });
    let goes_on = |row: &u32| *wraps && (*row as usize) >= first && (*row as usize) < last;
    let wraps = whole.wraps.into_iter().filter(goes_on).map(|row| row - first as u32).collect();
    let (title, status) = (title.clone(), status.clone());
    Some(ScreenText { title, rows, cursor: spot, status, wraps, ..ScreenText::default() })
}

/// Whether what runs is somewhere else than the session's own terminal, as in a pane.
pub(super) fn in_another_terminal(pid: u32, shell: u32) -> bool {
    shell != 0 && !system::same_terminal(pid, shell)
}
