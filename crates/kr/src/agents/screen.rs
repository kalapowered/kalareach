// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A program that is shown as what is on the screen: a full-screen program, nano, or a program that
//! reads what the person types by itself, such as a shell over ssh or a REPL.

mod nano;
pub mod reopen;
pub mod text;
mod way;

use crate::agents::{self, NAME_THE_FILE, button, codex, fill, pick, typed, unnamed};
use crate::hub::{Cx, Done};
use crate::plugins::{self, Plugin};
use crate::shells::{Shell, plain};
use crate::system;
use crate::term::{Mark, Marked, View, key_bytes};
use kr_wire::{Got, PaletteCommand, PickChoice, SessionKind, Spot, When, Why};
use reopen::{Arrival, Leaving, Opening, Reopen, Step};
use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::sleep;
use way::{Next, Way};

/// How long after typed words their Enter follows.
pub const BEFORE_ENTER: Duration = Duration::from_millis(200);
/// How often a Codex that is slow to show the words is looked at again, two seconds in all.
const LOOKS: u8 = 10;
/// A `<pause>` in a button's keys: enough for tmux, which takes keys a millisecond apart for a paste.
const PAUSE: Duration = Duration::from_millis(30);
/// How long "Save and open" has to get there: the phone gives up after five seconds.
const OPENS: Duration = Duration::from_secs(4);

/// What a Codex that runs without us does, as far as words from a phone go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CodexNow {
    /// Starting, or something other than its box for a message is up.
    Asks,
    Updates,
    Works,
    /// Something is typed in its box.
    Holds,
    Rests,
}

impl CodexNow {
    /// Why words can't be typed into it.
    fn why_not(self) -> Option<&'static str> {
        match self {
            CodexNow::Asks => Some(
                "Codex is starting or asks something on its screen. Look there, then send this \
                 again.",
            ),
            CodexNow::Works => Some("Codex is working. Send this when it is done."),
            CodexNow::Holds => Some(
                "Something is typed in Codex's box on the computer. Send or clear it there, then \
                 send this again.",
            ),
            CodexNow::Updates => {
                Some("Codex is updating itself. Start it again when it says it is done.")
            }
            CodexNow::Rests => None,
        }
    }
}

/// Words that were typed into a Codex that runs without us.
enum Ours {
    /// Their Enter is still to come. With what the desk had typed by then, how often the box is
    /// looked at before it is given up, and whether the last look found the words there.
    Entering { desk: u64, looks: u8, seen: bool },
    /// Not sent while its box was away: they are taken out when it is back, unless somebody has
    /// typed at the desk since.
    Left { words: String, desk: u64 },
}

pub struct Screen {
    /// The program in front, and its name.
    pid: u32,
    program: String,
    nano: Option<nano::State>,
    /// nano opens a file in a buffer of its own now, which `^R M-F` switches on and off.
    new_buffer: bool,
    /// For pico: the word of the shell's line that started it, a file that waits for the open one
    /// to be saved, and what is left of a pico on its way out.
    command: Option<String>,
    waiting: Option<(String, String)>,
    leaving: Option<Leaving>,
    /// For a pico that was started for a file: the words that came with it.
    arrival: Option<Arrival>,
    /// The cursor is on its way to where a person tapped, with what the desk had typed when it set
    /// out, and a look at it is due.
    way: Option<(Way, u64)>,
    looking: bool,
    /// From the last output: what typing has to look like.
    app_cursor: bool,
    paste: bool,
    /// A shell with our marks runs inside it, so the commands show and not the screen.
    shell: bool,
    /// For a Codex that runs without us: its start is over, and what it did when last looked at.
    codex_up: bool,
    codex: CodexNow,
    ours: Option<Box<Ours>>,
}

impl Screen {
    pub fn new(pid: u32, program: &str) -> Screen {
        Screen {
            pid,
            program: program.to_owned(),
            nano: None,
            new_buffer: false,
            command: None,
            waiting: None,
            leaving: None,
            arrival: None,
            way: None,
            looking: false,
            app_cursor: false,
            paste: false,
            shell: false,
            codex_up: false,
            codex: CodexNow::Asks,
            ours: None,
        }
    }

    /// The line that the shell runs now. A pico that it started itself gives the shell back when
    /// it is left; under `git commit` or `crontab -e` leaving would end what is being edited.
    pub fn started_by(&mut self, line: Option<&str>) {
        // A line with more in it would run on after pico, and the next one start who knows where.
        let word = line
            .filter(|line| !line.contains([';', '&', '|']))
            .and_then(|line| line.split_whitespace().next());
        self.command = word
            .filter(|word| {
                let name = std::path::Path::new(word).file_name();
                plain(word) && name.is_some_and(|name| name == "nano" || name == "pico")
            })
            .map(str::to_owned);
    }

    pub fn output(&mut self, cx: &Cx, view: &View, _at: u64, _bytes: &[u8], marks: &[Marked]) {
        if !self.shell && marks.iter().any(|marked| matches!(marked.mark, Mark::Ready { .. })) {
            self.shell = true;
            cx.kind(SessionKind::Shell);
        }
        if !self.shell {
            let before = self.nano;
            self.look(cx, view);
            if self.nano != before {
                cx.commands(self.palette());
                cx.takes_files(self.takes_files());
            }
        }
    }

    pub fn shown(&mut self, cx: &Cx, view: &View) {
        self.shell = false;
        cx.kind(SessionKind::Screen);
        self.look(cx, view);
        cx.commands(self.palette());
        cx.takes_files(self.takes_files());
    }

    /// Types the words once nano shows its text.
    pub fn then_type(&mut self, arrival: Arrival) {
        self.arrival = Some(arrival);
    }

    /// What still waits to be typed, for the module that takes this one's place.
    pub fn untyped(&mut self) -> Option<Arrival> {
        self.arrival.take()
    }

    /// pico is on its way out, and whatever else is typed now would answer its questions.
    fn busy(&self) -> bool {
        self.leaving.as_ref().is_some_and(Leaving::busy)
    }

    fn look(&mut self, cx: &Cx, view: &View) {
        self.app_cursor = view.app_cursor();
        self.paste = view.bracketed_paste();
        if self.is_codex() {
            self.codex_up |= codex::menus::is_up(&view.text_rows(), cursor_row(view));
            self.codex = match self.codex_at(view) {
                CodexNow::Rests if !box_is_empty(view) => CodexNow::Holds,
                now => now,
            };
            self.take_back_leftover(cx, view);
        }
        let screen = match nano::read(view) {
            Some(read) => {
                self.nano = Some(read.state);
                read.screen
            }
            None => {
                self.nano = None;
                self.waiting = None;
                if plugins::is_pager(&self.program) { text::paged(view) } else { text::of(view) }
            }
        };
        let status = screen.status.clone();
        // A phone shows a screen in place of the conversation, where what we say about an
        // OpenCode that we can't follow would be lost.
        if !self.is_opencode() {
            cx.show_screen(self.pid, screen);
        }
        self.see_out(cx, &status);
        // A Mac's nano starts with an empty "New Buffer": the file is there once its name is.
        let shows_file =
            self.nano.is_some_and(|state| state.prompt == nano::Prompt::Text && state.named);
        if let Some(arrival) = self.arrival.take_if(|_| shows_file) {
            let (cx, pid, bytes) = (cx.clone(), self.pid, typed(&arrival.words, self.paste));
            let none = arrival.words.is_empty();
            tokio::spawn(async move {
                let got = if none { Got::Done } else { agents::type_to(&cx, pid, &bytes).await };
                if let Some(opening) = arrival.opening {
                    opening.answer(got);
                }
            });
        }
    }

    /// Answers what pico asks on its way out.
    fn see_out(&mut self, cx: &Cx, status: &str) {
        let (Some(leaving), Some(state)) = (&mut self.leaving, self.nano) else { return };
        if leaving.late() {
            self.leaving = None;
            return;
        }
        if let Some(opening) = leaving.failed(state.prompt, status).cloned() {
            self.leaving = None;
            // The person goes on in pico: nothing is to start by itself when they leave it.
            cx.forget_reopen();
            opening.answer(agents::no(Why::NotNow, "nano couldn't save the file."));
            return;
        }
        let keys = match leaving.asked(state.prompt) {
            Some(Step::Type(keys)) => keys,
            Some(Step::Stay) => {
                cx.forget_reopen();
                self.waiting = self.leaving.take().map(|leaving| (leaving.words, leaving.file));
                cx.commands(self.palette());
                // Ctrl+C takes the question back.
                b"\x03"
            }
            None => return,
        };
        let (cx, pid) = (cx.clone(), self.pid);
        tokio::spawn(async move { cx.type_to(pid, keys).await });
    }

    pub fn is_codex(&self) -> bool {
        self.plugin().is_some_and(|plugin| plugin.id == "codex")
    }

    pub fn is_opencode(&self) -> bool {
        self.plugin().is_some_and(|plugin| plugin.id == "opencode")
    }

    /// Looked up each time, so that a newer plugin counts at once.
    fn plugin(&self) -> Option<Arc<Plugin>> {
        plugins::for_command(&self.program)
    }

    /// The plugins changed.
    pub fn new_buttons(&self, cx: &Cx) {
        if !self.shell {
            cx.commands(self.palette());
            cx.takes_files(self.takes_files());
        }
    }

    /// Whether its screen is what shows: not while a shell of its own lists its commands.
    pub fn shows(&self) -> bool {
        !self.shell
    }

    /// nano opens every file and an agent is given their paths. Anything else would lose those
    /// that the text doesn't name.
    pub fn takes_files(&self) -> bool {
        self.nano.is_some() || self.plugin().is_some_and(|plugin| plugin.program.agent)
    }

    fn palette(&self) -> Vec<PaletteCommand> {
        agents::numbered(match self.nano {
            Some(state) => {
                let mut all = nano::palette(state);
                if self.waiting.is_some() && state.prompt == nano::Prompt::Text {
                    all.insert(0, button("nano/save-open", "Save and open", "", "save"));
                }
                all
            }
            None => {
                let plugin = self.plugin();
                let mut all: Vec<PaletteCommand> = plugin.iter().flat_map(own).collect();
                all.extend(keys_palette());
                if let Some(plugin) = &plugin {
                    leave_first(plugin, &mut all);
                }
                if self.is_opencode() {
                    all.retain(|button| takes_nothing(&button.id));
                }
                all
            }
        })
    }

    pub async fn say(&mut self, cx: &Cx, text: &str, files: &[String], _when: When) -> Got {
        if self.busy() {
            return still_opening();
        }
        if self.is_opencode() {
            return only_in_the_terminal();
        }
        let plugin = self.plugin();
        let agent = plugin.as_ref().is_some_and(|plugin| plugin.program.agent);
        let mut bytes = Vec::new();
        match self.nano {
            // pico, which macOS calls nano, can only pour a file into the one that is open, so it
            // is left and started again with the new one.
            Some(state)
                if state.pico && state.prompt == nano::Prompt::Text && !files.is_empty() =>
            {
                return self.open_instead(cx, state, text, files).await;
            }
            Some(state) if state.prompt == nano::Prompt::Text => {
                let mut rest = text.to_owned();
                for file in files {
                    if let Some(name) = agents::mention(&rest, file) {
                        rest = rest.replacen(&name, "", 1);
                    }
                    bytes.push(0x12);
                    // Opened beside the file that is being edited.
                    if !self.new_buffer {
                        bytes.extend(b"\x1bf");
                        self.new_buffer = true;
                    }
                    bytes.extend(format!("{file}\r").into_bytes());
                }
                let rest = if files.is_empty() { text } else { rest.trim() };
                bytes.extend(typed(rest, self.paste));
            }
            Some(state) if state.prompt == nano::Prompt::Help => {
                return agents::no(Why::NotNow, "Close the help first.");
            }
            Some(_) => {
                if unnamed(text, files) {
                    return agents::no(Why::NotNow, "Answer nano first, then send the file.");
                }
                let named = agents::with_files(text, files, |path| Some(path.to_owned()));
                bytes.extend(typed(&named.unwrap_or_default(), false));
                bytes.push(b'\r');
            }
            None => {
                if !agent && unnamed(text, files) {
                    return agents::no(Why::Unsupported, NAME_THE_FILE);
                }
                let Some(words) = self.words(text, files, agent) else {
                    return agents::no(Why::Other, agents::NOT_WRITTEN);
                };
                bytes.extend(typed(&words, self.paste));
                if plugin.is_none_or(|plugin| !plugin.screen.text) {
                    // Enter goes by itself a moment later, as from a person: Codex and others
                    // take one that comes with the words for a line of a paste.
                    // Where the terminal keeps typing until a line ends, nothing says before
                    // Enter whether the words were read.
                    let each_key = !cx.line_mode().await;
                    let got = agents::type_in(cx, &bytes).await;
                    if got != Got::Done {
                        return got;
                    }
                    sleep(BEFORE_ENTER).await;
                    let got = agents::type_in(cx, b"\r").await;
                    // A word such as less's "q" ends the program by itself: it was read, and
                    // nobody is left to take Enter.
                    let ended = each_key && got != Got::Done && !system::alive(self.pid);
                    return if ended { Got::Done } else { got };
                }
            }
        }
        agents::type_in(cx, &bytes).await
    }

    /// The words with the files that they name written for what reads them. An agent reads the
    /// paths it is given, so it gets those that aren't named too.
    fn words(&self, text: &str, files: &[String], agent: bool) -> Option<String> {
        let login = Shell::login();
        let mut words = agents::with_files(text, files, |path| login.quote(path))?;
        if agent {
            for path in files {
                let quoted = login.quote(path)?;
                if words.contains(&quoted) {
                    continue;
                }
                if !words.is_empty() {
                    // Without pastes a new line would send each on its own.
                    words.push(if self.paste { '\n' } else { ' ' });
                }
                words.push_str(if plain(path) { path } else { &quoted });
            }
        }
        Some(words)
    }

    /// Words for a Codex that runs without us. They are typed only while it rests, so that no
    /// approval can come before their Enter, and Enter follows once its box still holds just them.
    pub async fn say_to_codex(&mut self, cx: &Cx, text: &str, files: &[String], done: Done) {
        let why = if matches!(self.ours.as_deref(), Some(Ours::Entering { .. })) {
            Some("Your last message is on its way. Send this in a moment.")
        } else {
            self.codex.why_not()
        };
        if let Some(why) = why {
            cx.say_on_screen(why);
            let _ = done.send(agents::no(Why::NotNow, why));
            return;
        }
        // An empty line at the end would be typed for nothing, and its Enter sends without it.
        let Some(words) = self.words(text, files, true) else {
            let _ = done.send(agents::no(Why::Other, agents::NOT_WRITTEN));
            return;
        };
        let mut words = words.trim_end().to_owned();
        if let Some(why) = codex::menus::cant_type(&words) {
            cx.say_on_screen(why);
            let _ = done.send(agents::no(Why::Unsupported, why));
            return;
        }
        // Over a last word that names a file or a skill, Codex opens a list, and Enter picks
        // from it. A space closes the list.
        if words.split_whitespace().next_back().is_some_and(|last| last.starts_with(['@', '$'])) {
            words.push(' ');
        }
        let desk = cx.desk().typed;
        let got = agents::type_in(cx, &typed(&words, self.paste)).await;
        if got != Got::Done {
            let _ = done.send(got);
            return;
        }
        self.ours = Some(Box::new(Ours::Entering { desk, looks: LOOKS, seen: false }));
        cx.enter_later(BEFORE_ENTER, self.pid, words, done);
    }

    /// The Enter after `say_to_codex`, if Codex still rests and shows just those words. None while
    /// it is still to show them: look again. Words that aren't sent are taken out of its box, as
    /// the next message would be typed behind them.
    pub async fn enter(&mut self, cx: &Cx, view: &View, words: &str) -> Option<Got> {
        let now = self.codex_at(view);
        let holds = |at| codex::menus::box_holds(&view.text_rows(), at, words);
        let there = now == CodexNow::Rests && cursor_row(view).is_some_and(holds);
        let Some(&mut Ours::Entering { desk, ref mut looks, ref mut seen }) =
            self.ours.as_deref_mut()
        else {
            return Some(agents::not_now());
        };
        // A box that shows only the end of the words can't say what stands above it.
        let untouched = desk == cx.desk().typed;
        // Codex takes an Enter that comes right after what it was given for a line of it, so the
        // words have to have stood there a moment.
        let stood = std::mem::replace(seen, there);
        *looks -= 1;
        if untouched && !(there && stood) && *looks > 0 {
            return None;
        }
        let there = there && untouched;
        self.ours = None;
        if there {
            return Some(agents::type_in(cx, b"\r").await);
        }
        // What somebody typed meanwhile can't be told from ours.
        if !untouched {
            let why = "Not sent: something was typed at the computer just then. Your words may be \
                       in Codex's box there.";
            return Some(agents::no(Why::NotNow, why));
        }
        match now {
            // A key now would answer whatever stands in the box's place.
            CodexNow::Asks => {
                self.ours = Some(Box::new(Ours::Left { words: words.to_owned(), desk }));
            }
            CodexNow::Updates => {}
            _ => {
                let got = agents::type_in(cx, &erase(words)).await;
                if got != Got::Done {
                    return Some(got);
                }
            }
        }
        let why = "Not sent: Codex showed something else before Enter. Send it again.";
        Some(agents::no(Why::NotNow, why))
    }

    fn take_back_leftover(&mut self, cx: &Cx, view: &View) {
        let Some(&Ours::Left { ref words, desk }) = self.ours.as_deref() else { return };
        if desk != cx.desk().typed {
            self.ours = None;
            return;
        }
        let rows = view.text_rows();
        let holds = |at| {
            codex::menus::takes_words(&rows, Some(at)) && codex::menus::box_holds(&rows, at, words)
        };
        if !cursor_row(view).is_some_and(holds) {
            return;
        }
        let (cx, pid, keys) = (cx.clone(), self.pid, erase(words));
        self.ours = None;
        tokio::spawn(async move {
            if let Got::No { failure } = agents::type_to(&cx, pid, &keys).await {
                tracing::warn!("codex box: {}", failure.text);
            }
        });
    }

    /// Before its box is there, or while it works, Enter may answer what a person has to.
    fn codex_at(&self, view: &View) -> CodexNow {
        let rows = view.text_rows();
        if codex::menus::updating(&rows) {
            CodexNow::Updates
        } else if !self.codex_up || !codex::menus::takes_words(&rows, cursor_row(view)) {
            CodexNow::Asks
        } else if codex::menus::works(&rows, cursor_row(view), view.title()) {
            CodexNow::Works
        } else {
            CodexNow::Rests
        }
    }

    async fn open_instead(
        &mut self,
        cx: &Cx,
        state: nano::State,
        text: &str,
        files: &[String],
    ) -> Got {
        if self.command.is_none() {
            return agents::no(Why::Unsupported, "This nano can't open a second file.");
        }
        let [file] = files else {
            return agents::no(Why::Unsupported, "This nano opens one file at a time.");
        };
        if !is_text(file) {
            return agents::no(Why::Unsupported, "nano can only open text files.");
        }
        // The name goes, with the space after it, and the words stay as they were written.
        let words = match agents::mention(text, file) {
            Some(name) if text.contains(&format!("{name} ")) => {
                text.replacen(&format!("{name} "), "", 1)
            }
            Some(name) => text.replacen(&name, "", 1),
            None => text.to_owned(),
        };
        let words = if words.trim().is_empty() { String::new() } else { words };
        if state.modified {
            if !state.named {
                return agents::no(Why::NotNow, "Save the open file under a name first.");
            }
            self.waiting = Some((words, file.clone()));
            cx.commands(self.palette());
            return agents::no(Why::Held, "The open file has unsaved changes.");
        }
        self.leave(cx, words, file.clone(), None).await
    }

    /// Asks pico to close, to be started again with `file`, and `words` typed there. With
    /// `opening`, the person chose to save what is open.
    async fn leave(
        &mut self,
        cx: &Cx,
        words: String,
        file: String,
        opening: Option<Opening>,
    ) -> Got {
        let Some(command) = &self.command else { return agents::not_now() };
        // What waits keeps waiting: a save that fails leaves pico open, with its button.
        let arrival =
            Arrival { words: words.clone(), opening: opening.clone(), ..Arrival::default() };
        cx.reopen_at_prompt(Reopen::new(command, Some(file.clone()), arrival));
        self.leaving = Some(Leaving::new(file, words, opening));
        // Ctrl+X.
        let got = agents::type_to(cx, self.pid, b"\x18").await;
        if got != Got::Done {
            self.leaving = None;
            cx.forget_reopen();
        }
        got
    }

    pub async fn run(&mut self, cx: &Cx, command: &str, value: Option<&str>, done: Done) {
        if command == "nano/save-open" {
            return self.save_and_open(cx, done).await;
        }
        // Whoever asked may be gone, and that is fine.
        let _ = done.send(self.press(cx, command, value).await);
    }

    /// Answered once the new pico has the file and the words: the phone keeps the message until
    /// then, so that a save that fails loses neither.
    async fn save_and_open(&mut self, cx: &Cx, done: Done) {
        let opening = Opening::new(done);
        let asks_nothing = self.nano.is_some_and(|state| state.prompt == nano::Prompt::Text);
        let Some((words, file)) = self.waiting.clone().filter(|_| asks_nothing) else {
            return opening.answer(agents::not_now());
        };
        if self.busy() {
            return opening.answer(still_opening());
        }
        let got = self.leave(cx, words, file, Some(opening.clone())).await;
        if got != Got::Done {
            return opening.answer(got);
        }
        tokio::spawn(async move {
            sleep(OPENS).await;
            opening.answer(agents::no(Why::NotNow, "nano hasn't opened the file yet."));
        });
    }

    async fn press(&mut self, cx: &Cx, command: &str, value: Option<&str>) -> Got {
        if self.is_opencode() && !takes_nothing(command) {
            return only_in_the_terminal();
        }
        // The message that waited with its file was deleted on a phone.
        if command == "nano/forget" {
            self.waiting = None;
            cx.commands(self.palette());
            return Got::Done;
        }
        if self.busy() {
            return still_opening();
        }
        let value = value.unwrap_or_default();
        let parts = match self.nano {
            Some(state) => nano::keys(command, value, state, self.app_cursor).map(|all| vec![all]),
            None => match self.own_keys(command) {
                Some(keys) => plugins::key_bytes(&keys, value, self.app_cursor),
                None => screen_keys(command, &self.program, self.app_cursor),
            },
        };
        match parts {
            Some(parts) => type_parts(cx, &parts).await,
            None => agents::not_now(),
        }
    }

    /// The keys of a button of the program's plugin.
    fn own_keys(&self, command: &str) -> Option<String> {
        let plugin = self.plugin()?;
        let button = command.strip_prefix(&plugin.id)?.strip_prefix('/')?;
        plugin.buttons.iter().find(|own| own.id == button).map(|own| own.keys.clone())
    }

    /// Puts the cursor where the person tapped, with arrow keys.
    pub async fn move_cursor(&mut self, cx: &Cx, view: &View, to: Spot) -> Got {
        self.way = None;
        // A pager's page has no cursor: a tap that hits no address does nothing.
        if plugins::is_pager(&self.program) || self.busy() {
            return Got::Done;
        }
        if self.plugin().is_some_and(|plugin| !plugin.screen.cursor) {
            return agents::no(Why::NotNow, "This program has no cursor to move.");
        }
        // The small vi of a plain Debian takes an arrow for Escape and two letters while text is
        // typed into it, and would open a line with a "B" for each.
        #[cfg(target_os = "linux")]
        if system::exe(self.pid).is_some_and(|exe| exe.ends_with("vim.tiny")) {
            return agents::no(Why::NotNow, "This vi can't be told where to put the cursor.");
        }
        let arrow =
            |key, times| key_bytes(key, view.app_cursor()).unwrap_or_default().repeat(times);
        let column = u16::try_from(to.col).unwrap_or(u16::MAX);
        let mut bytes = Vec::new();
        if let Some(read) = nano::read(view) {
            let Some(cursor) = read.screen.cursor else {
                return agents::no(Why::NotNow, "Answer nano or close its help first.");
            };
            let rows = read.screen.rows.len().max(1) as u32;
            let row = to.row.min(rows - 1);
            bytes.extend(arrow("up", cursor.row.saturating_sub(row) as usize));
            bytes.extend(arrow("down", row.saturating_sub(cursor.row) as usize));
            let row = read.top + row as u16;
            let column = column.min(view.row_end(row));
            if !read.state.pico && may_hold_tab(view, row, column) {
                // A tab is one step over several columns, and on a screen it looks like spaces.
                // GNU nano can be told the column itself: Ctrl+_ and ",9".
                bytes.extend(format!("\x1f,{}\r", column + 1).into_bytes());
            } else {
                // Home, then right. Not past the end of the line, where nano goes on to the next
                // one. pico has no other way, so a tab puts its cursor further along.
                bytes.push(0x01);
                bytes.extend(arrow("right", view.chars(row, 0, column)));
            }
        } else if self.edits(view) && (view.mouse() || view.cursor_shown()) {
            return self.edit_at(cx, view, to).await;
        } else if !view.cursor_shown() {
            // Arrows would do something else there, such as go to the next pane.
            return agents::no(Why::NotNow, "This program shows no cursor to move.");
        } else {
            let (row, from) = view.cursor();
            if to.row != u32::from(row) {
                return agents::no(Why::NotNow, "Only the line with the cursor can be changed.");
            }
            bytes.extend(arrow("left", view.chars(row, column, from)));
            bytes.extend(arrow("right", view.chars(row, from, column)));
        }
        agents::type_in(cx, &bytes).await
    }

    /// An editor other than nano shows its file, and arrow keys move the cursor in it.
    fn edits(&self, view: &View) -> bool {
        view.full_screen()
            && self.plugin().is_some_and(|own| own.buttons.iter().any(|button| button.id == "save"))
    }

    async fn edit_at(&mut self, cx: &Cx, view: &View, to: Spot) -> Got {
        let last = view.dimensions().rows.saturating_sub(1);
        let row = u16::try_from(to.row).unwrap_or(u16::MAX);
        // Helix draws its cursor itself, and the terminal's is hidden somewhere.
        let cursor = view.cursor_shown().then(|| view.cursor());
        // Editors talk on the last row, and while the cursor is there, arrows bring back what was
        // typed there before.
        if row >= last || cursor.is_some_and(|at| at.0 == last) {
            return agents::no(Why::NotNow, "The cursor can't go there now.");
        }
        let to = view.place(row, u16::try_from(to.col).unwrap_or(u16::MAX));
        if cursor == Some(to) {
            return Got::Done;
        }
        // One that listens to the mouse is told the place itself.
        if view.mouse() {
            let (row, column) = (to.0 + 1, to.1 + 1);
            let click = format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m");
            return agents::type_in(cx, click.as_bytes()).await;
        }
        self.way = Some((Way::new(view, to), cx.desk().typed));
        self.step(cx, view).await
    }

    /// The next step of the cursor to where a person tapped.
    async fn step(&mut self, cx: &Cx, view: &View) -> Got {
        let Some((way, desk)) = &mut self.way else { return Got::Done };
        let same = *desk == cx.desk().typed && view.full_screen();
        let next = if same { way.next(view) } else { Next::End };
        let got = match next {
            Next::Look => Got::Done,
            Next::Keys(keys) => agents::type_in(cx, &keys).await,
            Next::End => {
                self.way = None;
                return Got::Done;
            }
        };
        if got != Got::Done {
            self.way = None;
        } else if !std::mem::replace(&mut self.looking, true) {
            cx.step_later(way::LOOK, self.pid);
        }
        got
    }

    /// The look at the cursor that was due.
    pub async fn look_at_cursor(&mut self, cx: &Cx, view: &View) {
        self.looking = false;
        // Whoever tapped has had an answer to the first step.
        let _ = self.step(cx, view).await;
    }

    /// The person does something else: what they type now stays where the cursor is.
    pub fn stay(&mut self) {
        self.way = None;
    }

    /// Scrolls the program. Negative rows show what comes before.
    pub async fn scroll(&mut self, cx: &Cx, view: &View, rows: i32) -> Got {
        self.way = None;
        if self.busy() {
            return Got::Done;
        }
        let back = rows < 0;
        let count = rows.unsigned_abs().min(200) as usize;
        let page = count >= usize::from(view.dimensions().rows) / 2;
        let key = |key| key_bytes(key, view.app_cursor()).unwrap_or_default();
        let bytes: Vec<u8> = match self.nano {
            // pico has no key that moves the text by a line, so a pull turns its page. A drag in
            // the Terminal view asks line by line, and those stay arrows.
            Some(state)
                if page || state.pico && count > 1 || state.prompt == nano::Prompt::Help =>
            {
                (if back { "\x19" } else { "\x16" }).into()
            }
            Some(state) if !state.pico => {
                (if back { "\x1b-" } else { "\x1b=" }).repeat(count).into()
            }
            // A wheel step is about three rows.
            None if view.mouse() => {
                let step = if back { "\x1b[<64;1;1M" } else { "\x1b[<65;1;1M" };
                step.repeat(count.div_ceil(3)).into()
            }
            // What only reads lines has nothing above to scroll, and an arrow would bring back an
            // old command. A pager scrolls wherever it draws.
            None if !view.full_screen() && !plugins::is_pager(&self.program) => return Got::Done,
            None if page => key(if back { "pageup" } else { "pagedown" }),
            _ => key(if back { "up" } else { "down" }).repeat(count),
        };
        agents::type_in(cx, &bytes).await
    }

    pub async fn full_output(&mut self, _cx: &Cx, _item: &str) -> Got {
        agents::not_now()
    }

    /// Whether nano's own buffers were switched on, which switching again would undo.
    pub fn stash(&self) -> Option<Vec<u8>> {
        self.new_buffer.then(Vec::new)
    }

    pub fn restore(&mut self, _cx: &Cx, _blob: &[u8]) {
        self.new_buffer = true;
    }
}

/// The buttons that a plugin gives its program.
fn own(plugin: &Arc<Plugin>) -> impl Iterator<Item = PaletteCommand> {
    plugin.buttons.iter().map(|own| {
        let id = format!("{}/{}", plugin.id, own.id);
        match (&own.pick, &own.ask) {
            (Some(choices), _) => {
                let choices = choices.iter().cloned().map(|one| PickChoice {
                    id: one.id,
                    name: one.name,
                    detail: one.detail,
                });
                let choices = choices.collect();
                pick(&id, &own.name, &own.hint, &own.icon, choices)
            }
            (None, Some(ask)) => fill(&id, &own.name, &own.hint, &own.icon, ask),
            (None, None) => button(&id, &own.name, &own.hint, &own.icon),
        }
    })
}

/// The way out of a program goes first, where it can be seen and tapped, unless one of its own
/// buttons already says how to leave, as "Save and quit" does.
fn leave_first(plugin: &Plugin, all: &mut [PaletteCommand]) {
    // An agent is there to be told things. A container's shell, which says nothing about how it
    // is left, is a shell.
    if plugin.program.agent || (plugin.screen.quit.is_none() && !plugin.program.stays) {
        return;
    }
    let own =
        plugin.buttons.iter().find(|button| plugin.screen.quit.as_ref() == Some(&button.keys));
    if own.is_none() && plugin.buttons.iter().any(|button| button.icon == "exit") {
        return;
    }
    let id = own
        .map_or_else(|| "screen/quit".to_owned(), |button| format!("{}/{}", plugin.id, button.id));
    if let Some(at) = all.iter().position(|command| command.id == id) {
        all[..=at].rotate_right(1);
    }
}

/// How a path is written for the account's shell: what reads it may be that shell, started by nano
/// or inside a tmux.
/// The row of the cursor, where it shows.
fn cursor_row(view: &View) -> Option<usize> {
    view.cursor_shown().then(|| view.cursor().0.into())
}

fn box_is_empty(view: &View) -> bool {
    let (row, column) = view.cursor();
    let at = (row.into(), column.into());
    view.cursor_shown()
        && codex::menus::box_is_empty(&view.text_rows(), at, view.faint_from(row, column))
}

/// Ctrl+U, Codex's key to delete back to the start of a line, for each line that was typed and each
/// break between them. It takes only what stands before the cursor, and nothing where nothing does.
fn erase(words: &str) -> Vec<u8> {
    vec![0x15; 2 * words.split(['\n', '\r']).count()]
}

/// A tab ends at every fourth column or every eighth, as it is set up, and shows as spaces. One
/// space is too common to count, and going by the column is wrong where long lines are wrapped.
fn may_hold_tab(view: &View, row: u16, column: u16) -> bool {
    let rows = view.text_rows();
    let row = rows.get(usize::from(row)).map(String::as_str).unwrap_or_default();
    let before: Vec<char> = row.chars().take(usize::from(column)).collect();
    before.chunks_exact(4).any(|four| four[2..] == [' ', ' '])
}

/// A dialog of an OpenCode that we can't follow can open at any moment, and Enter takes what
/// stands ready there, which for a permission is to allow it. Nothing says in time that one did.
/// So these alone are offered for one, which dismiss or leave.
fn takes_nothing(command: &str) -> bool {
    matches!(command, "screen/escape" | "screen/stop" | "screen/quit")
}

fn only_in_the_terminal() -> Got {
    let why = "Nothing was sent: KalaReach can't follow this OpenCode. Type it in the terminal.";
    agents::no(Why::Unsupported, why)
}

/// The buttons for any program that is shown as its screen.
pub fn keys_palette() -> Vec<PaletteCommand> {
    vec![
        button("screen/enter", "Enter", "⏎", ""),
        button("screen/escape", "Escape", "Esc", ""),
        button("screen/tab", "Tab", "⇥", ""),
        button("screen/up", "Up", "↑", ""),
        button("screen/down", "Down", "↓", ""),
        button("screen/left", "Left", "←", ""),
        button("screen/right", "Right", "→", ""),
        button("screen/stop", "Stop", "^C", ""),
        button("screen/quit", "Quit", "", "exit"),
    ]
}

/// Types what a button stands for, with the pauses that it asks for.
pub async fn type_parts(cx: &Cx, parts: &[Vec<u8>]) -> Got {
    for (number, part) in parts.iter().enumerate() {
        if number > 0 {
            sleep(PAUSE).await;
        }
        let got = agents::type_in(cx, part).await;
        if got != Got::Done {
            return got;
        }
    }
    Got::Done
}

/// What to type for one of those buttons, in the parts that a pause divides.
pub fn screen_keys(command: &str, program: &str, app_cursor: bool) -> Option<Vec<Vec<u8>>> {
    let key = match command.strip_prefix("screen/")? {
        "enter" => "enter",
        "escape" => "escape",
        "tab" => "tab",
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        "stop" => return Some(vec![vec![0x03]]),
        "quit" => return quit(program, app_cursor),
        _ => return None,
    };
    key_bytes(key, app_cursor).map(|all| vec![all])
}

/// How a program is left. Where no plugin says it, by the end of input, which shells and REPLs take
/// as leaving.
fn quit(program: &str, app_cursor: bool) -> Option<Vec<Vec<u8>>> {
    match plugins::for_command(program).and_then(|plugin| plugin.screen.quit.clone()) {
        Some(keys) => plugins::key_bytes(&keys, "", app_cursor),
        None => Some(vec![b"\x04".to_vec()]),
    }
}

/// pico shows any bytes as they are, so a picture would fill the screen with noise.
fn still_opening() -> Got {
    agents::no(Why::NotNow, "nano is opening the file. Try again in a moment.")
}

fn is_text(path: &str) -> bool {
    let mut start = [0; 8192];
    let read = std::fs::File::open(path).and_then(|mut file| file.read(&mut start));
    read.is_ok_and(|n| !start[..n].contains(&0))
}
