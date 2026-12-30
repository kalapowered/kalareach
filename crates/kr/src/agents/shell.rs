// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The shell itself: an item for each command with its output, and buttons that start programs.
//!
//! A command starts only at the mark for it, so a prompt that redraws adds nothing.

mod block;
mod files;
mod half;
pub(super) mod links;
mod palette;
mod run;
mod typing;
mod waiting;
use typing::{Of, Typing, answer};
pub use waiting::{Reader, SHELL_LINES, Told};

use crate::agents::aliases::{self, Alias};
use crate::agents::{self, NAME_THE_FILE, apps, quoter, screen, to_run, unnamed};
use crate::hub::{Cx, Done};
use crate::paths;
use crate::plugins;
use crate::system;
use crate::term::{Mark, Marked, Place, View, key_bytes};
use block::Block;
use data_encoding::BASE64;
use kr_wire::{Got, PaletteCommand, SessionKind, What, Why};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::time::Duration;
use tokio::sync::oneshot;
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
    /// It shows that a line goes on, and can't put aside what it has of that.
    goes_on: bool,
    /// Lines that wait for that mark.
    asking: Option<typing::Asking>,
    /// The shell is cmd, which reads quotes and folders in its own way. Once it is known.
    cmd: Option<bool>,
    /// The program that the shell is, such as `zsh`. Once it is known.
    name: String,
    /// By now a shell with our lines would have printed a mark.
    overdue: bool,
    /// It isn't at its first prompt yet, so a line waits for that.
    begins: bool,
    /// From the last output: what typing has to look like.
    paste: bool,
    app_cursor: bool,
    unrun: Option<Unrun>,
    half: Option<half::Half>,
    /// The last command has ended, and the shell hasn't begun to draw its prompt yet.
    between: bool,
    /// Its line editor reads at that prompt.
    ready: bool,
    /// Lines that wait for the prompt while a command runs.
    waiting: waiting::Waiting,
    /// The program reads what the person types by itself, or the shell has no marks, so the screen
    /// shows.
    live: Option<screen::text::Sender>,
    /// Output before this offset has been taken. A restarted main process reads some of it again.
    seen: u64,
    /// One of the agents is in front.
    agent: bool,
    /// A program is in front that shows its own screen.
    covered: bool,
    files: files::Files,
    /// By the kind of shell that knows them: the session's own, and others started inside it.
    /// What was saved before the last start of the main process is under the empty name, until a
    /// shell says its own again.
    aliases: BTreeMap<String, Vec<Alias>>,
    /// The kind of the one that is in front, if it is not the session's own.
    inner: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Stash {
    marked: bool,
    asides: Option<bool>,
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
    interactive: bool,
    raw: String,
}

/// How long a line typed at the prompt may neither start a command nor bring a new prompt before
/// the shell is taken to hold it.
pub const UNRUN: Duration = Duration::from_millis(2500);
/// What bash and zsh say of a line that they refuse, unlike what a line that ran may report.
pub const STUCK: &str = "Nothing was sent, because the shell still has the line before this one. Tap \
                     Stop on its card to drop that line.";
const REFUSES: [&str; 5] =
    ["syntax error", "parse error", "event not found", "unexpected", "unmatched"];

/// What the shell said about a line that it didn't run, as in "bash: syntax error near unexpected
/// token `)'". A login shell signs with a "-" before its name. fish has nothing else to say there.
fn refusal(said: &str, shell: &str) -> Option<String> {
    let says = format!("{shell}: ");
    let why = said.lines().rev().find_map(|row| row.trim_start_matches('-').strip_prefix(&says))?;
    let why = why.trim();
    let refused = shell == "fish" || REFUSES.iter().any(|words| why.contains(words));
    Some(why.to_owned()).filter(|why| refused && !why.is_empty())
}

/// A line that goes on by design: what is sent after it is the rest of it.
fn asks_for_more(line: &str) -> bool {
    ["&&", "||", "|", "\\"].iter().any(|end| line.trim_end().ends_with(end))
}

/// A line that a phone typed at the prompt and that hasn't run.
struct Unrun {
    since: Instant,
    /// It goes on by design, so what is sent next belongs to it.
    more: bool,
    /// So does everything after that, until this is closed.
    block: Block,
    /// What the shell has printed since.
    said: run::Output,
}

/// What says which start files a shell reads, and so which aliases it knows.
fn kind(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    if name == "pwsh" { "powershell".to_owned() } else { name }
}

/// Whether this button types a line at the prompt.
pub fn is_line(command: &str) -> bool {
    ["shell/continue", "shell/history", "shell/folder"].contains(&command)
        || ["start/", "alias/"].iter().any(|kind| command.starts_with(kind))
}

impl Shell {
    pub fn new() -> Shell {
        Shell::default()
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// `process` is the shell that runs in this session.
    pub fn runs_in(&mut self, process: u32) {
        // Also what that shell has turned into since, as after `exec fish`.
        if let Some(program) = system::program(process)
            && (self.cmd.is_none() || system::is_shell(&program.name))
        {
            self.name = program.name.to_ascii_lowercase();
            self.cmd = Some(self.name == "cmd");
        }
    }

    /// The kind of the shell that a line typed now would be read by.
    fn reads(&self) -> String {
        self.inner.clone().unwrap_or_else(|| kind(&self.name))
    }

    /// The line that goes to a folder.
    fn go(&self, folder: &str) -> String {
        let reads = self.reads();
        let quoted = quoter(&reads)(folder);
        match reads.as_str() {
            // Also to another drive.
            "cmd" => format!("cd /d {quoted}"),
            // PowerShell takes brackets for wildcards otherwise.
            "powershell" => format!("cd -LiteralPath {quoted}"),
            _ => format!("cd {quoted}"),
        }
    }

    /// What is in front of the shell, said before the output that it prints and once it has come.
    /// A screen of ours that waits to be sent would go out after its own, and stay if that one
    /// draws only once.
    pub fn under(&mut self, agent: bool, covered: bool) {
        (self.agent, self.covered) = (agent, covered);
        if covered && let Some(live) = &self.live {
            live.forget();
        }
    }

    /// `at` is the offset of the first byte.
    pub fn output(&mut self, cx: &Cx, view: &View, at: u64, bytes: &[u8], marks: &[Marked]) {
        let again = (self.seen.saturating_sub(at) as usize).min(bytes.len());
        let (at, bytes) = (at + again as u64, &bytes[again..]);
        self.seen = at + bytes.len() as u64;
        self.paste = view.bracketed_paste();
        self.app_cursor = view.app_cursor();
        let cols = view.dimensions().cols;
        let place = |offset: u64| (offset.saturating_sub(at) as usize).min(bytes.len());
        // Where the output that belongs to the running command goes on.
        let mut next = 0;
        for marked in marks {
            let before = &bytes[next..place(marked.from).max(next)];
            match &marked.mark {
                Mark::Started { line } => {
                    self.goes_on = false;
                    self.not_behind(typing::STARTED);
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
                    self.half_way_prompt();
                    self.add(cx, before, cols);
                    (self.between, self.goes_on) = (false, false);
                    // A line that the shell couldn't read runs nothing, so there is no item of it.
                    // What the shell said about it is all there is to show.
                    if let Some(line) = self.unrun.take()
                        && let Some(why) = refusal(&line.said.text(), &self.name)
                    {
                        let text = format!("Not run: {why}");
                        let id = format!("refused-{}", marked.from);
                        cx.put(id, What::Note { text, bad: true });
                    }
                    // cmd marks only its prompts and not its commands, so its screen goes on showing.
                    self.marked |= self.reads() != "cmd";
                    self.ready = false;
                    self.waiting.typed = None;
                    self.waiting.prompted = Some(Instant::now());
                    // A prompt while a command is open: another shell has taken this one's place,
                    // and what waits was not written for it.
                    if self.run.is_some() {
                        self.hold_waiting(cx);
                    }
                    self.end(cx, None);
                    cx.commands(self.palette(cx));
                }
                Mark::Ready { asides } => {
                    self.reads_key();
                    (self.marked, self.ready, self.asides) = (true, true, Some(*asides));
                    self.goes_on = false;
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
                    if self.run.is_some() {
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
            self.live = None;
        }
        self.add(cx, &bytes[next..], cols);
        // The first mark says that this shell has them after all.
        if self.marked && self.run.is_none() && self.live.take().is_some() {
            cx.kind(SessionKind::Shell);
            cx.commands(self.palette(cx));
        }
        if !self.agent {
            self.show_typing(cx, view);
        }
    }

    /// The aliases of the session's own shell are also what a new session can start with.
    pub fn aliases(&mut self, cx: &Cx, from: &str, inner: bool, aliases: Vec<Alias>) {
        let from = kind(from);
        if !inner {
            cx.offer_aliases(aliases.clone());
        } else if from == kind(&self.name) {
            // It has read the same start files, so those of the outer one stand.
            return;
        }
        self.aliases.insert(from, aliases);
    }

    /// Those of the session's own shell.
    fn own_aliases(&self) -> Option<&Vec<Alias>> {
        self.aliases.get(&kind(&self.name)).or_else(|| self.aliases.get(""))
    }

    pub fn at_shell(&mut self, inner: Option<&str>) -> bool {
        let inner = inner.map(kind).filter(|inner| *inner != kind(&self.name));
        let changed = inner != self.inner;
        self.inner = inner;
        changed
    }

    /// Those of the shell that a line would be typed into now.
    fn aliases_now(&self) -> &[Alias] {
        let list = match &self.inner {
            Some(inner) => self.aliases.get(inner),
            None => self.own_aliases(),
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
            if self.live.is_none() {
                self.live = Some(screen::text::Sender::default());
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
        Some((line.since, refusal(&line.said.text(), &self.name)))
    }

    /// The shell holds a line that a phone typed and that never ran, so whatever is typed next
    /// becomes a part of it.
    pub fn stuck(&self) -> bool {
        self.run.is_none()
            && self.unrun.as_ref().is_some_and(|line| !line.more && line.since.elapsed() >= UNRUN)
    }

    /// Somebody else types at the prompt now, and what stands there is theirs. `stops`: they drop it.
    pub fn taken_over(&mut self, stops: bool) {
        self.half_way(stops);
        if self.unrun.take().is_some() {
            // The shell reads on, and needn't draw a new prompt. bash does once it has dropped a line
            // that went on.
            self.ready = !self.goes_on;
        }
        self.goes_on &= !stops;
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
        self.live.is_some()
    }

    /// What the person is told about a shell that has printed no mark at all.
    fn silent(&self) -> String {
        let mut says = "This shell doesn't tell KalaReach what it does. Open Terminal".to_owned();
        // Git Bash is the only one of these three Unix shells that kr sets up on Windows.
        let has_lines: &[&str] = if cfg!(windows) {
            &["bash", "pwsh", "powershell"]
        } else {
            &["zsh", "bash", "fish", "pwsh", "powershell"]
        };
        if has_lines.contains(&self.name.as_str()) {
            // Without our lines a Unix shell doesn't find `kr` either.
            let kr = paths::bin();
            let home = std::env::home_dir().unwrap_or_default();
            let kr = match kr.strip_prefix(&home) {
                _ if cfg!(windows) => "kr".to_owned(),
                Ok(rest) => format!("~/{}", rest.display()),
                Err(_) => quoter(&kind(&self.name))(&kr.to_string_lossy()),
            };
            says.push_str(&format!(", or run {kr} setup on the computer"));
        }
        says.push('.');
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
        let mut command = run::Command::new(id, title, output);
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
        if self.live.take().is_some() {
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
        if self.covered || view.full_screen() {
            return;
        }
        if self.live.is_none()
            && self.run.is_some()
            && view.reads_lines()
            && cx.info().is_some_and(|info| info.kind == SessionKind::Shell)
        {
            self.live = Some(screen::text::Sender::default());
            cx.commands(self.palette(cx));
        }
        if let Some(live) = &self.live {
            // Said again each time, because what is in front is described anew now and then.
            cx.kind(SessionKind::Screen);
            let mut screen = screen::text::of(view);
            if self.overdue && !self.marked {
                screen.status = self.silent();
            }
            live.send(cx, screen);
        }
    }

    fn palette(&self, cx: &Cx) -> Vec<PaletteCommand> {
        if self.live.is_some() {
            agents::numbered(screen::keys_palette())
        } else if let Some(run) = &self.run {
            match (run.asking(), run.waiting()) {
                (true, _) => palette::asking(),
                (false, waits) => palette::running(waits),
            }
        } else {
            let folders = (&self.folders, self.folder.as_str());
            let stopped = cx.stopped_agent();
            let stopped = stopped.as_ref().map(|agent| agent.name.as_str());
            palette::prompt(&cx.apps(), self.aliases_now(), &self.history, folders, stopped)
        }
    }

    pub fn shown(&mut self, cx: &Cx, view: &View) {
        self.paste = view.bracketed_paste();
        if self.live.is_some() {
            cx.kind(SessionKind::Screen);
        }
        cx.commands(self.palette(cx));
    }

    /// Starts pico again with a file, once it was left for that. Gives the line it typed.
    pub async fn reopen(&mut self, cx: &Cx, command: &str, file: &str) -> String {
        let line = format!("{command} {}", quoter(&self.reads())(file));
        // Nobody waits to hear of it: nano is there to be seen.
        self.say(cx, &line, &[], oneshot::channel().0).await;
        line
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
        let first = !self.marked && self.begins;
        if self.run.is_some() || !self.marked && !first {
            return self.type_line(cx, line, b"", None).await;
        }
        let early = match &self.unrun {
            _ if first => true,
            // The shell still has the line before this one, which this isn't the rest of. Where
            // something was put aside, it comes back in between.
            Some(before) => !before.more,
            // It draws the prompt. One that an earlier version set up may not have told of that:
            // see `asides`.
            None => self.between || self.asides != Some(false) && !self.ready && !self.goes_on,
        };
        match line {
            Typing { text, files, of: Of::Phone(done), .. } if early => {
                self.say_later(cx, None, false, &text, &files, done);
            }
            line => self.type_at_prompt(cx, line).await,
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
            ("shell/folder", Some(folder)) => return Some(self.go(folder)),
            _ => {}
        }
        if let Some(app) = command.strip_prefix("start/") {
            let reads = self.reads();
            let word = |program: String| to_run(&program, &reads);
            return apps::start_line(app, value.unwrap_or_default(), word, quoter(&reads));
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
        let aliases = self.aliases_now();
        let alias = |word: &str| {
            let starts = |alias: &Alias| alias.agent && alias.only_starts(&agent.app);
            aliases.iter().find(|alias| alias.name == word && starts(alias))
        };
        let reads = self.reads();
        let start = match agent.typed.split(' ').find_map(alias) {
            Some(alias) => Some(alias.name.clone()),
            None => {
                let word = |program: String| to_run(&program, &reads);
                apps::start_line(&agent.app, "", word, quoter(&reads))
            }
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
            "shell/clear" if self.run.is_none() => agents::type_in(cx, b"\x0c").await,
            _ => match screen::screen_keys(command, "", self.app_cursor) {
                Some(parts) if self.live.is_some() => screen::type_parts(cx, &parts).await,
                _ => agents::not_now(),
            },
        }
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
                interactive: command.interactive,
                raw: BASE64.encode(end),
            }
        });
        serde_json::to_vec(&Stash {
            marked: self.marked,
            asides: self.asides,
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
        let Some(saved) = stash.run else { return };
        let mut output = run::Output::new(saved.cols);
        output.raw = BASE64.decode(saved.raw.as_bytes()).unwrap_or_default();
        output.trimmed = saved.trimmed;
        output.place = saved.place;
        let dropped = !cx.has(&saved.id);
        let mut command = run::Command::new(saved.id, saved.title, output);
        command.dropped = dropped;
        command.agent = saved.agent;
        command.interactive = saved.interactive;
        command.folder = saved.folder;
        let now = Instant::now();
        command.since = now.checked_sub(Duration::from_millis(saved.ran)).unwrap_or(now);
        self.run = Some(run::Run::start(cx, command));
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
    plugins::for_command(name).is_some_and(|app| app.agent)
}

#[cfg(test)]
#[path = "shell/quoting.rs"]
mod quoting;
