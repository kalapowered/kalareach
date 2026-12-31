// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The shell itself: an item for each command with its output, and buttons that start programs.
//!
//! A command starts only at the mark for it, so a prompt that redraws adds nothing.

mod files;
pub(super) mod links;
mod palette;
mod run;
mod typing;
mod waiting;
mod wipe;
use typing::{Of, Typing, answer};
pub use waiting::{Reader, SHELL_LINES, Told, Unstarted};

use crate::agents::aliases::{self, Alias};
use crate::agents::{self, NAME_THE_FILE, apps, screen, unnamed};
use crate::hub::{Cx, Done};
use crate::plugins;
use crate::shell::kr_in;
use crate::shells::{self, Marks};
use crate::system;
use crate::term::{Gift, Mark, Marked, Place, View, key_bytes};
use data_encoding::BASE64;
use kr_wire::{Got, PaletteCommand, SessionKind, What, Why};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::time::Duration;
use tokio::time::Instant;

const HISTORY: usize = 50;
const FOLDERS: usize = 20;
/// The output of ended commands that is kept for when somebody wants all of one, and of how many.
const KEPT: usize = 2 << 20;
const KEPT_COMMANDS: usize = 200;
/// How much of a running command's output is kept over a restart of the main process.
const SAVED: usize = 64 << 10;

#[derive(Default)]
pub struct Shell {
    run: Option<run::Run>,
    kept: VecDeque<(String, run::Output)>,
    history: VecDeque<String>,
    folders: VecDeque<String>,
    folder: String,
    /// The folder of the last item that said one.
    told: String,
    /// The shell prints our marks, so it can be asked to put a half typed line aside.
    marked: bool,
    /// It answers that with a mark. Once it is known.
    asides: Option<bool>,
    /// It has a key that throws away what was typed at its prompt.
    wipes: bool,
    /// It shows that a line goes on, and can't put aside what it has of that.
    goes_on: bool,
    /// Lines that wait for that mark.
    asking: Option<typing::Asking>,
    /// The session's own shell. Once it is known.
    own: Option<shells::Shell>,
    /// The one that the session was started with, whatever its start file has made of it.
    first: Option<shells::Shell>,
    /// By now a shell with our lines would have printed a mark.
    overdue: bool,
    /// It isn't at its first prompt yet, so a line waits for that.
    begins: bool,
    /// Somebody has begun a line in a shell that only says where its prompts are, and can't put it
    /// aside.
    begun: bool,
    /// From the last output: what typing has to look like.
    paste: bool,
    app_cursor: bool,
    unrun: Option<Unrun>,
    wipe: Option<wipe::Wipe>,
    /// Somebody has typed by hand since the last command started.
    theirs: bool,
    /// The last command has ended, and the shell hasn't begun to draw its prompt yet.
    between: bool,
    /// Its line editor reads at that prompt.
    ready: bool,
    /// Lines that wait for the prompt while a command runs.
    waiting: waiting::Waiting,
    /// The program reads what the person types by itself, or the shell has no marks, so the screen
    /// shows.
    live: bool,
    /// Output before this offset has been taken. A restarted main process reads some of it again.
    seen: u64,
    /// One of the agents is in front.
    agent: bool,
    files: files::Files,
    /// By the kind of shell that knows them: the session's own, and others started inside it.
    /// What was saved before the last start of the main process is under the empty name, until a
    /// shell says its own again.
    aliases: BTreeMap<String, Vec<Alias>>,
    /// The kind of the one that is in front, if it is not the session's own.
    inner: Option<shells::Shell>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Stash {
    marked: bool,
    asides: Option<bool>,
    wipes: bool,
    /// The prompt is still to be cleaned after a Stop.
    wiping: bool,
    goes_on: bool,
    ready: bool,
    folder: String,
    told: String,
    seen: u64,
    history: VecDeque<String>,
    folders: VecDeque<String>,
    #[serde(default)]
    aliases: Vec<Alias>,
    run: Option<Saved>,
    offered: Option<waiting::Line>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    id: String,
    title: String,
    folder: Option<String>,
    ran: u64,
    trimmed: bool,
    cols: u16,
    #[serde(default)]
    place: Option<Place>,
    #[serde(default)]
    agent: bool,
    #[serde(default)]
    followed: Option<bool>,
    #[serde(default)]
    interactive: bool,
    raw: String,
}

/// How long a line typed at the prompt may neither start a command nor bring a new prompt before
/// the shell is taken to hold it.
pub const UNRUN: Duration = Duration::from_millis(2500);
pub const STUCK: &str = "Nothing was sent, because the shell still has the line before this one. Tap \
                     Stop on its card to drop that line.";

/// A line that a phone typed at the prompt and that hasn't run.
struct Unrun {
    since: Instant,
    /// It goes on by design, so what is sent next belongs to it.
    more: bool,
    /// What was typed since the prompt.
    typed: String,
    /// What the shell has printed since.
    said: run::Output,
    /// The shell that it was typed into.
    reads: shells::Shell,
}

/// Whether this button types a line at the prompt.
pub fn is_line(command: &str) -> bool {
    ["shell/continue", "shell/history", "shell/folder"].contains(&command)
        || ["start/", "alias/"].iter().any(|kind| command.starts_with(kind))
}

impl Shell {
    /// The session's own, once it is known.
    pub fn own(&self) -> Option<&shells::Shell> {
        self.own.as_ref()
    }

    /// The program that the session was started with.
    pub fn started_as(&mut self, program: &str) {
        self.first = shells::Shell::called(plugins::command_name(program));
    }

    /// `process` is the shell that runs in this session.
    pub fn runs_in(&mut self, process: u32) {
        // Also what that shell has turned into since, as after `exec fish`.
        if let Some(program) = system::program(process)
            && (self.own.is_none() || plugins::is_shell(&program.name))
        {
            self.own = Some(shells::Shell::reading(&program.name));
        }
    }

    /// The shell that a line typed now would be read by.
    pub fn reads(&self) -> shells::Shell {
        let known = self.inner.as_ref().or(self.own.as_ref());
        known.cloned().unwrap_or_else(|| shells::Shell::reading(""))
    }

    /// What the shell said about the line that it didn't run.
    fn refused(&self, line: &Unrun) -> Option<String> {
        line.reads.refused(&line.said.text())
    }

    /// The command that runs has taken the keyboard, so what a phone sends is for it.
    pub fn is_open(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.command().interactive)
    }

    /// Said before the output that an agent in front of the shell prints. `followed`: whether the
    /// module of the program in front shows what it does, if there is such a program.
    pub fn under(&mut self, agent: bool, followed: Option<bool>) {
        self.agent = agent;
        if let (Some(run), Some(followed)) = (&self.run, followed) {
            // Once it has shown some of it, nothing of that comes twice.
            *run.command().followed.get_or_insert_default() |= followed;
        }
    }

    /// `at` is the offset of the first byte.
    pub fn output(&mut self, cx: &Cx, view: &View, at: u64, bytes: &[u8], marks: &[Marked]) {
        let again = (self.seen.saturating_sub(at) as usize).min(bytes.len());
        let (at, bytes) = (at + again as u64, &bytes[again..]);
        self.seen = at + bytes.len() as u64;
        self.look(view);
        let cols = view.dimensions().cols;
        let place = |offset: u64| (offset.saturating_sub(at) as usize).min(bytes.len());
        // Where the output that belongs to the running command goes on.
        let mut next = 0;
        for marked in marks {
            let before = &bytes[next..place(marked.from).max(next)];
            match &marked.mark {
                Mark::Started { line } => {
                    (self.goes_on, self.theirs) = (false, false);
                    self.wipes_later();
                    (self.unrun, self.between, self.ready) = (None, false, false);
                    self.not_typed(typing::STARTED);
                    self.waiting.prompted = None;
                    self.add(cx, before, cols);
                    self.end(cx, None);
                    self.begin(cx, marked.at, line.as_deref(), view);
                }
                Mark::OutputOver => {
                    self.add(cx, before, cols);
                    if let Some(run) = &self.run {
                        run.close();
                    }
                }
                Mark::Ended { exit } => {
                    (self.unrun, self.between, self.ready) = (None, true, false);
                    self.waiting.prompted = None;
                    self.add(cx, before, cols);
                    self.marked = true;
                    self.end(cx, *exit);
                    // It may have installed something.
                    apps::look_again();
                }
                Mark::Prompt => {
                    self.wipes_at_prompt();
                    self.add(cx, before, cols);
                    (self.between, self.goes_on) = (false, false);
                    // A line that the shell couldn't read runs nothing, so there is no item of it.
                    // What the shell said about it is all there is to show.
                    if let Some(line) = self.unrun.take()
                        && let Some(why) = self.refused(&line)
                    {
                        let text = format!("Not run: {why}");
                        let id = format!("refused-{}", marked.from);
                        cx.put(id, What::Note { text, bad: true });
                    }
                    // Where only prompts are marked, the screen goes on showing.
                    self.marked |= self.reads().marks() != Marks::Prompts;
                    self.ready = false;
                    self.waiting.typed = None;
                    self.waiting.prompted = Some(Instant::now());
                    // A prompt while a command is open: the mark for its end was lost to a Ctrl-C. Or
                    // another shell has taken this one's place, and what waits was not written for it.
                    let stopped = self.wipe.is_some();
                    if self.run.is_some() && !stopped {
                        self.hold_waiting(cx);
                    }
                    self.end(cx, stopped.then_some(130));
                    cx.commands(self.palette(cx));
                }
                Mark::Ready { asides, wipes } => {
                    self.reads_key();
                    (self.marked, self.ready, self.asides) = (true, true, Some(*asides));
                    (self.wipes, self.goes_on, self.between) = (*wipes, false, false);
                    if !self.wipes {
                        // Another shell, from before.
                        self.wipe = None;
                    }
                    continue;
                }
                Mark::Wiped => {
                    self.wiped();
                    continue;
                }
                Mark::GoesOn => {
                    self.goes_on = self.run.is_none();
                    continue;
                }
                Mark::Aside => {
                    self.aside();
                    continue;
                }
                Mark::Folder(folder) => {
                    remember(&mut self.folders, folder, FOLDERS);
                    self.folder.clone_from(folder);
                    continue;
                }
                Mark::Gave(gift) => {
                    // An agent also links what the person gave it. Its plugin tells of what it made.
                    let linked = self.agent && matches!(gift, Gift::Path(_));
                    if self.run.is_some() && !linked {
                        self.files.give(cx, marked.at, gift);
                    }
                    continue;
                }
                Mark::FullScreen(drawing) => {
                    self.add(cx, before, cols);
                    if let Some(run) = &self.run {
                        let reset = bytes[..place(marked.at)].ends_with(b"c");
                        run.draws(*drawing, reset);
                    }
                }
                Mark::Title(_) | Mark::Bell => continue,
            }
            next = place(marked.at);
        }
        // Also for what started it, when the line didn't say so.
        if self.agent
            && let Some(run) = &self.run
        {
            run.command().agent = true;
            self.live = false;
        }
        self.add(cx, &bytes[next..], cols);
        // The first mark says that this shell has them after all.
        if self.marked && self.run.is_none() && std::mem::take(&mut self.live) {
            cx.kind(SessionKind::Shell);
            cx.commands(self.palette(cx));
        }
        if !self.agent {
            self.show_typing(cx, view);
        }
    }

    /// The aliases of the session's own shell are also what a new session can start with.
    pub fn aliases(&mut self, cx: &Cx, from: &str, inner: bool, aliases: Vec<Alias>) {
        let from = shells::Shell::reading(from);
        if !inner {
            // A new session is one with the person's own shell, and another one's mean nothing there.
            // Its start file may end in another shell, as `exec fish` does, and then it is that one's.
            if *self.first.as_ref().unwrap_or(&from) == shells::Shell::login() {
                cx.offer_aliases(aliases.clone());
            }
        } else if Some(&from) == self.own.as_ref() {
            // It has read the same start files, so those of the outer one stand.
            return;
        }
        self.aliases.insert(from.id().to_owned(), aliases);
    }

    /// Those of the session's own shell.
    fn own_aliases(&self) -> Option<&Vec<Alias>> {
        let own = self.own.as_ref().and_then(|own| self.aliases.get(own.id()));
        own.or_else(|| self.aliases.get(""))
    }

    pub fn at_shell(&mut self, inner: Option<shells::Shell>) -> bool {
        // Two versions of one shell can read a line differently.
        let own = self.own.as_ref().map(shells::Shell::kind);
        let inner = inner.filter(|inner| Some(inner.kind()) != own);
        let changed = inner != self.inner;
        self.inner = inner;
        changed
    }

    /// Those of the shell that a line would be typed into now.
    fn aliases_now(&self) -> &[Alias] {
        let list = match &self.inner {
            Some(inner) if Some(inner) != self.own.as_ref() => self.aliases.get(inner.id()),
            _ => self.own_aliases(),
        };
        list.map_or(&[], Vec::as_slice)
    }

    /// The program that runs took the keyboard, so its command waits for the person.
    pub fn open(&mut self, cx: &Cx) {
        if let Some(run) = &self.run {
            run.open(cx);
        }
    }

    /// A shell that has printed no mark says nothing about commands, so its screen shows.
    pub fn unmarked(&mut self, cx: &Cx, view: &View) {
        if !self.marked {
            if !std::mem::replace(&mut self.live, true) {
                cx.commands(self.palette(cx));
            }
            self.show_typing(cx, view);
        }
    }

    /// Something is asked in the line, or no longer is: a command that waits can be stopped by a
    /// button, as apps show their own only while one works.
    pub fn waits(&mut self, cx: &Cx, waits: bool, alone: bool) {
        if let Some(run) = &self.run
            && run.waits(cx, waits)
            // A program in front that has buttons of its own keeps them.
            && alone
        {
            cx.commands(self.palette(cx));
        }
    }

    /// A password is asked for, so the running command waits.
    pub fn asks(&mut self, cx: &Cx, asks: bool, alone: bool) {
        if let Some(run) = &self.run {
            run.asks(cx, asks);
            // A program in front, such as ssh, keeps its own buttons.
            if alone {
                cx.commands(self.palette(cx));
            }
        }
    }

    /// Since when a line that a phone typed at the prompt has neither started a command nor brought
    /// a new prompt: the shell waits for the rest of it, as after an open quote or a "\" at its end,
    /// or shows what it made of a "!!" before it runs that.
    pub fn unrun(&self) -> Option<(Instant, Option<String>)> {
        let line = self.unrun.as_ref()?;
        Some((line.since, self.refused(line)))
    }

    /// The shell holds a line that a phone typed and that never ran, so whatever is typed next
    /// becomes a part of it.
    pub fn stuck(&self) -> bool {
        self.run.is_none()
            && self.unrun.as_ref().is_some_and(|line| !line.more && line.since.elapsed() >= UNRUN)
    }

    /// Somebody else types at the prompt now, and what stands there is theirs. `stops`: they drop it.
    pub fn taken_over(&mut self, stops: bool) {
        self.theirs |= !stops;
        if self.unrun.take().is_some() {
            // The shell reads on, and needn't draw a new prompt. bash does once it has dropped a line
            // that went on.
            self.ready = !self.goes_on;
        }
        self.goes_on &= !stops;
        self.wipe = None;
        if stops {
            self.wipe_after_stop();
        }
        self.not_typed(typing::TYPED);
    }

    /// From here on a shell without a mark says so on its screen.
    pub fn overdue(&mut self) {
        self.overdue = true;
    }

    pub fn begins(&mut self, begins: bool) {
        self.begins = begins;
    }

    pub fn is_overdue(&self) -> bool {
        self.overdue
    }

    pub fn shows_screen(&self) -> bool {
        self.live
    }

    /// What the person is told about a shell that has printed no mark at all.
    fn silent(&self) -> String {
        let mut says = "This shell shows only in Terminal.".to_owned();
        if let Some(own) = self.own.as_ref().filter(|own| own.marks() == Marks::Commands) {
            let kr = kr_in(own);
            says.push_str(&format!(" To change that, type {kr} setup at the computer."));
        }
        says
    }

    fn add(&mut self, cx: &Cx, bytes: &[u8], cols: u16) {
        if let Some(line) = &mut self.unrun {
            line.said.add(bytes);
        }
        if !bytes.is_empty() {
            self.waiting.printed();
        }
        if let Some(run) = &self.run
            && !bytes.is_empty()
        {
            run.add(cx, bytes, cols);
        }
    }

    fn begin(&mut self, cx: &Cx, at: u64, line: Option<&str>, view: &View) {
        let line = line.map(str::trim).filter(|line| !line.is_empty());
        if let Some(line) = line {
            remember(&mut self.history, line, HISTORY);
        }
        let title = line.unwrap_or("Command").to_owned();
        let agent = is_agent(&title);
        // A line that waited stood in the conversation already, and its command takes that place.
        let waited = self.waiting.typed.take_if(|(_, typed)| *typed == title).map(|(row, _)| row);
        let waited = waited.or_else(|| self.waiting.started(&title));
        let id = waited.unwrap_or_else(|| format!("run-{at}"));
        let size = view.dimensions();
        let mut output = run::Output::new(size.cols);
        // See `Settler::at`.
        if cfg!(windows) {
            output.place = Some(Place { rows: size.rows, row: view.began });
        }
        let shown = Some(&title).filter(|title| title.contains('$'));
        let shown = shown.and_then(|title| self.reads().shown(title)).unwrap_or(title);
        let mut command = run::Command::new(id, shown, output);
        command.agent = agent;
        if !self.folder.is_empty() && self.folder != self.told {
            self.told.clone_from(&self.folder);
            command.folder = Some(self.folder.clone());
        }
        self.run = Some(run::Run::start(cx, command));
        // An agent that is in front before this was read has its own buttons.
        if !self.agent {
            cx.commands(palette::running(false));
        }
    }

    fn end(&mut self, cx: &Cx, exit: Option<i32>) {
        let Some(run) = self.run.take() else { return };
        self.command_over(cx);
        let ended = run.end(cx, exit);
        if !ended.1.raw.is_empty() {
            self.kept.push_back(ended);
        }
        while self.kept.len() > 1
            && (self.kept.len() > KEPT_COMMANDS
                || self.kept.iter().map(|(_, output)| output.raw.len()).sum::<usize>() > KEPT)
        {
            self.kept.pop_front();
        }
        if std::mem::take(&mut self.live) {
            cx.kind(SessionKind::Shell);
        }
        cx.commands(self.palette(cx));
    }

    /// A program that turns bracketed paste on while it runs reads lines itself: a shell over ssh,
    /// `sudo -s`, a REPL, an agent that we don't know. Its screen shows.
    fn show_typing(&mut self, cx: &Cx, view: &View) {
        let reads = view.reads_lines() || view.full_screen();
        if let Some(run) = &self.run {
            if reads {
                run.open(cx);
            }
            if run.command().agent {
                return;
            }
        }
        if view.full_screen() {
            return;
        }
        if !self.live
            && self.run.is_some()
            && view.reads_lines()
            && cx.info().is_some_and(|info| info.kind == SessionKind::Shell)
        {
            self.live = true;
            cx.commands(self.palette(cx));
        }
        if self.live {
            // Said again each time, because what is in front is described anew now and then.
            cx.kind(SessionKind::Screen);
            let mut screen = screen::text::of(view);
            if self.overdue && !self.marked {
                screen.status = self.silent();
            }
            cx.show_screen(0, screen);
        }
    }

    fn palette(&self, cx: &Cx) -> Vec<PaletteCommand> {
        if self.live {
            agents::numbered(screen::keys_palette(None))
        } else if let Some(run) = &self.run {
            match (run.asking(), run.waiting()) {
                (true, _) => palette::asking(),
                (false, waits) => palette::running(waits),
            }
        } else {
            let folders = (&self.folders, self.folder.as_str());
            let stopped = cx.stopped_agent();
            let stopped = stopped.as_ref().map(|agent| agent.name.as_str());
            let (apps, reads) = (cx.apps(), self.reads());
            let (aliases, own) = (self.aliases_now(), reads.buttons());
            palette::prompt(&apps, aliases, &self.history, folders, own, stopped)
        }
    }

    /// What the screen says about how to type there.
    fn look(&mut self, view: &View) {
        self.paste = view.bracketed_paste();
        self.app_cursor = view.app_cursor();
        self.begun = view.begun() && self.reads().marks() == Marks::Prompts;
    }

    pub fn shown(&mut self, cx: &Cx, view: &View) {
        self.look(view);
        if self.live {
            cx.kind(SessionKind::Screen);
        }
        cx.commands(self.palette(cx));
    }

    /// Starts a program again with a file, once it was left for that. Gives the line that does it.
    pub async fn reopen(
        &mut self,
        cx: &Cx,
        command: &str,
        file: Option<&str>,
        done: Done,
    ) -> Option<String> {
        let text = match file {
            Some(file) => format!("{command} {}", self.reads().quote(file)?),
            None => command.to_owned(),
        };
        if self.begun || self.run.is_some() || self.asking.is_some() || self.is_early() {
            // It would wait for something else first, and nobody knows how long.
            return None;
        }
        let line =
            Typing { text: text.clone(), files: Vec::new(), of: Of::Phone(done), own: false };
        self.type_at_prompt(cx, line).await;
        Some(text)
    }

    /// Types the line and submits it. While a command runs, it goes to that command.
    pub async fn say(&mut self, cx: &Cx, text: &str, files: &[String], done: Done) {
        if unnamed(text, files) {
            return answer(cx, done, agents::no(Why::Unsupported, NAME_THE_FILE));
        }
        let (text, files) = (text.to_owned(), files.to_vec());
        self.say_line(cx, Typing { text, files, of: Of::Phone(done), own: false }).await;
    }

    /// Types it at the prompt, or has it wait for the next one.
    async fn say_line(&mut self, cx: &Cx, line: Typing) {
        if self.begun {
            return typing::give_back(cx, line, agents::no(Why::NotNow, typing::IN_THE_WAY));
        }
        let first = !self.marked && self.begins;
        if self.run.is_some() || !self.marked && !first {
            return self.type_line(cx, line, b"", None).await;
        }
        match line {
            Typing { text, files, of: Of::Phone(done), .. } if first || self.is_early() => {
                self.say_later(cx, None, false, &text, &files, done);
            }
            line => self.type_at_prompt(cx, line).await,
        }
    }

    /// The prompt that a line could be typed at now is still to come.
    fn is_early(&self) -> bool {
        self.wipe.is_some()
            || match &self.unrun {
                // The shell still has the line before this one, which this isn't the rest of. Where
                // something was put aside, it comes back in between.
                Some(before) => !before.more,
                // It draws the prompt. One that an earlier version set up may not have told of that:
                // see `asides`.
                None => self.between || self.asides != Some(false) && !self.ready && !self.goes_on,
            }
    }

    /// Types a command at the prompt.
    async fn submit(&mut self, cx: &Cx, line: &str, done: Done) {
        if self.run.is_some() {
            return answer(cx, done, agents::no(Why::NotNow, "A command is still running."));
        }
        if self.stuck() {
            return answer(cx, done, agents::no(Why::NotNow, STUCK));
        }
        let (text, of) = (line.to_owned(), Of::Phone(done));
        self.say_line(cx, Typing { text, files: Vec::new(), of, own: true }).await;
    }

    pub async fn run(&mut self, cx: &Cx, command: &str, value: Option<&str>, done: Done) {
        let line = match command {
            "shell/continue" => match self.stopped_agent_line(cx).await {
                Ok(line) => Some(line),
                Err(why) => return answer(cx, done, why),
            },
            _ => self.line_of(command, value),
        };
        if let Some(line) = line {
            return self.submit(cx, &line, done).await;
        }
        let got = self.press(cx, command).await;
        answer(cx, done, got);
    }

    /// The line that a button types at the prompt.
    fn line_of(&self, command: &str, value: Option<&str>) -> Option<String> {
        match (command, value) {
            ("shell/history", Some(line)) => return Some(line.to_owned()),
            ("shell/folder", Some(folder)) => return self.reads().go_to(folder),
            _ => {}
        }
        if let Some(app) = command.strip_prefix("start/") {
            return apps::start_line(app, value.unwrap_or_default(), &self.reads());
        }
        // Its name and Enter, as if the person had typed it.
        let name = command.strip_prefix("alias/")?;
        let known = self.aliases_now().iter().any(|alias| alias.name == name);
        known.then(|| name.to_owned())
    }

    /// The line that starts the agent again that a restart of the computer ended.
    async fn stopped_agent_line(&self, cx: &Cx) -> Result<String, Got> {
        let agent = cx.stopped_agent().ok_or_else(agents::not_now)?;
        let here = cx.info().map(|info| info.folder).unwrap_or_default();
        let there = agent.folder.clone();
        let same = move || crate::hub::same_folder(&there, &here);
        if system::aside(same).await != Some(true) {
            let text = format!("Go to {} first. The conversation is there.", agent.folder);
            return Err(agents::no(Why::NotNow, &text));
        }
        // An alias of the person's may do more than start it.
        let (aliases, reads) = (self.aliases_now(), self.reads());
        let alias = |word: &str| {
            let starts = |alias: &Alias| alias.agent && alias.only_starts(&agent.app, &reads);
            aliases.iter().find(|alias| alias.name == word && starts(alias))
        };
        let start = match agent.typed.split(' ').find_map(alias) {
            Some(alias) => Some(alias.name.clone()),
            None => apps::start_line(&agent.app, "", &reads),
        };
        let start = start.ok_or_else(agents::not_now)?;
        let past = aliases::past(aliases, &start, &agent.app, &reads);
        Ok(format!("{past}{start} {}", agent.opens))
    }

    /// A button that presses keys.
    async fn press(&mut self, cx: &Cx, command: &str) -> Got {
        match command {
            // They answer what a command asks, and the prompt asks nothing.
            "shell/enter" | "shell/yes" | "shell/no" | "shell/stop" | "shell/up" | "shell/down"
            | "shell/tab" | "shell/escape"
                if self.run.is_none() && self.marked =>
            {
                if self.theirs {
                    // Nothing was stopped, and they go on typing.
                    self.wipe = None;
                }
                agents::no(Why::NotNow, "That command has ended.")
            }
            "shell/up" | "shell/down" | "shell/tab" | "shell/escape" => {
                match key_bytes(command.trim_start_matches("shell/"), self.app_cursor) {
                    Some(keys) => agents::type_in(cx, &keys).await,
                    None => agents::not_now(),
                }
            }
            "shell/enter" => agents::type_in(cx, b"\r").await,
            "shell/yes" => agents::type_in(cx, b"y\r").await,
            "shell/no" => agents::type_in(cx, b"n\r").await,
            "shell/stop" => agents::type_in(cx, b"\x03").await,
            _ => match self.own_keys(command) {
                Some(parts) => screen::type_parts(cx, &parts).await,
                None => agents::not_now(),
            },
        }
    }

    /// The keys of a button of the shell's plugin, or of one that any screen has.
    fn own_keys(&self, command: &str) -> Option<Vec<Vec<u8>>> {
        if self.live {
            return screen::screen_keys(command, None, self.app_cursor);
        }
        let (reads, id) = (self.reads(), command.strip_prefix("shell/")?);
        let button = reads.buttons().iter().find(|own| self.run.is_none() && own.id == id)?;
        plugins::key_bytes(&button.keys, "", self.app_cursor)
    }

    pub async fn full_output(&mut self, _cx: &Cx, item: &str) -> Got {
        let running = self.run.as_ref().map(run::Run::command);
        let running = running.filter(|command| command.id == item);
        let text = running.map(|command| command.output.text()).or_else(|| {
            self.kept.iter().rev().find(|(id, _)| id == item).map(|(_, output)| output.text())
        });
        match text {
            Some(text) => Got::Text { text },
            None => agents::no(Why::Gone, "That output isn't kept any more."),
        }
    }

    pub fn stash(&self) -> Option<Vec<u8>> {
        let run = self.run.as_ref().map(|run| {
            let command = run.command();
            let end = command.output.end(SAVED);
            Saved {
                id: command.id.clone(),
                title: command.title.clone(),
                folder: command.folder.clone(),
                ran: command.since.elapsed().as_millis() as u64,
                trimmed: command.output.trimmed || end.len() < command.output.raw.len(),
                cols: command.output.cols,
                place: command.output.place,
                agent: command.agent,
                followed: command.followed,
                interactive: command.interactive,
                raw: BASE64.encode(end),
            }
        });
        serde_json::to_vec(&Stash {
            marked: self.marked,
            asides: self.asides,
            wipes: self.wipes,
            wiping: self.wipe.is_some(),
            goes_on: self.goes_on,
            ready: self.ready,
            folder: self.folder.clone(),
            told: self.told.clone(),
            seen: self.seen,
            history: self.history.clone(),
            folders: self.folders.clone(),
            aliases: self.own_aliases().cloned().unwrap_or_default(),
            run,
            offered: self.offered(),
        })
        .ok()
    }

    pub fn restore(&mut self, cx: &Cx, blob: &[u8]) {
        let Ok(stash) = serde_json::from_slice::<Stash>(blob) else { return };
        (self.marked, self.goes_on, self.ready) = (stash.marked, stash.goes_on, stash.ready);
        self.wipes = stash.wipes;
        // An earlier version said nothing of it. See `type_at_prompt`.
        self.asides = Some(stash.asides.unwrap_or_default());
        if self.marked && !self.ready {
            // What it waited for may have come and gone, so it is asked in a moment.
            self.waiting.prompted = Some(Instant::now());
        }
        self.folder = stash.folder;
        self.told = stash.told;
        self.seen = stash.seen;
        self.history = stash.history;
        self.folders = stash.folders;
        // Not offered for new sessions: another session may have handed over newer ones since.
        self.aliases.insert(String::new(), stash.aliases);
        if let Some(line) = stash.offered {
            self.cut_off(cx, &line);
        }
        let Some(saved) = stash.run else {
            if stash.wiping {
                self.wipe_after_stop();
            }
            return;
        };
        let mut output = run::Output::new(saved.cols);
        output.raw = BASE64.decode(saved.raw.as_bytes()).unwrap_or_default();
        output.trimmed = saved.trimmed;
        output.place = saved.place;
        let dropped = !cx.has(&saved.id);
        let mut command = run::Command::new(saved.id, saved.title, output);
        command.dropped = dropped;
        command.agent = saved.agent;
        command.followed = saved.followed;
        command.interactive = saved.interactive;
        command.folder = saved.folder;
        let now = Instant::now();
        command.since = now.checked_sub(Duration::from_millis(saved.ran)).unwrap_or(now);
        self.run = Some(run::Run::start(cx, command));
        if stash.wiping {
            self.wipe_after_stop();
        }
    }
}

/// Puts it at the end of the list, once.
fn remember(list: &mut VecDeque<String>, entry: &str, most: usize) {
    list.retain(|old| old != entry);
    list.push_back(entry.to_owned());
    if list.len() > most {
        list.pop_front();
    }
}

/// The command line starts a coding agent.
fn is_agent(line: &str) -> bool {
    let first = line.split_whitespace().next().unwrap_or_default();
    let name = first.rsplit(['/', '\\']).next().unwrap_or(first);
    plugins::for_command(name).is_some_and(|app| app.program.agent)
}
