// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A program that is shown as what is on the screen: a full-screen program, or one that reads what
//! the person types by itself, such as a shell over ssh or a REPL.

pub mod text;
mod way;

use crate::agents::{self, NAME_THE_FILE, button, fill, pick, typed, unnamed};
use crate::hub::{Cx, Done};
use crate::plugins::{self, Module, Plugin, module};
use crate::shells::{Shell, plain};
use crate::system;
use crate::term::{Mark, Marked, View, key_bytes};
use kr_wire::{Got, PaletteCommand, PickChoice, SessionKind, Spot, When, Why};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::sleep;
use way::{Next, Way};

/// How long after typed words their Enter follows.
pub const BEFORE_ENTER: Duration = Duration::from_millis(200);
/// A `<pause>` in a button's keys: enough for tmux, which takes keys a millisecond apart for a paste.
const PAUSE: Duration = Duration::from_millis(30);

pub struct Screen {
    /// The program in front, and its name.
    pid: u32,
    program: String,
    /// The cursor is on its way to where a person tapped, with what the desk had typed when it set
    /// out, and a look at it is due.
    way: Option<(Way, u64)>,
    looking: bool,
    /// From the last output: what typing has to look like.
    app_cursor: bool,
    paste: bool,
    /// A shell with our marks runs inside it, so the commands show and not the screen.
    shell: bool,
}

impl Screen {
    pub fn new(pid: u32, program: &str) -> Screen {
        Screen {
            pid,
            program: program.to_owned(),
            way: None,
            looking: false,
            app_cursor: false,
            paste: false,
            shell: false,
        }
    }

    pub fn output(&mut self, cx: &Cx, view: &View, _at: u64, _bytes: &[u8], marks: &[Marked]) {
        if !self.shell && marks.iter().any(|marked| matches!(marked.mark, Mark::Ready { .. })) {
            self.shell = true;
            cx.kind(SessionKind::Shell);
        }
        if !self.shell {
            self.look(cx, view);
        }
    }

    pub fn shown(&mut self, cx: &Cx, view: &View) {
        self.shell = false;
        cx.kind(SessionKind::Screen);
        self.look(cx, view);
        cx.commands(self.palette());
        cx.takes_files(self.takes_files());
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
        // A phone shows a screen in place of the conversation, where what we say about an
        // OpenCode that we can't follow would be lost.
        if !self.is_opencode() {
            let pager = plugins::is_pager(&self.program);
            cx.show_screen(self.pid, if pager { text::paged(view) } else { text::of(view) });
        }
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

    /// The module of a program that draws here in another one's process, as an editor does under git
    /// or over ssh.
    pub fn drawn_by(&self, view: &View) -> Option<Arc<Module>> {
        // Not where a person writes or reads any text, which may begin with those words.
        let shows_text = plugins::is_pager(&self.program)
            || self.plugin().is_some_and(|plugin| plugin.program.agent || plugin.screen.edits);
        if shows_text || !view.full_screen() {
            return None;
        }
        module::with_id(&plugins::drawn_by(&view.text_row(0))?.id)
    }

    /// Whether its screen is what shows: not while a shell of its own lists its commands.
    pub fn shows(&self) -> bool {
        !self.shell
    }

    /// An agent is given their paths. Anything else would lose those that the text doesn't name.
    pub fn takes_files(&self) -> bool {
        self.plugin().is_some_and(|plugin| plugin.program.agent)
    }

    fn palette(&self) -> Vec<PaletteCommand> {
        let plugin = self.plugin();
        let mut all: Vec<PaletteCommand> = plugin.iter().flat_map(own).collect();
        all.extend(keys_palette());
        if let Some(plugin) = &plugin {
            leave_first(plugin, &mut all);
        }
        if self.is_opencode() {
            all.retain(|button| takes_nothing(&button.id));
        }
        agents::numbered(all)
    }

    pub async fn say(&mut self, cx: &Cx, text: &str, files: &[String], _when: When) -> Got {
        if self.is_opencode() {
            return only_in_the_terminal();
        }
        let plugin = self.plugin();
        let agent = plugin.as_ref().is_some_and(|plugin| plugin.program.agent);
        if !agent && unnamed(text, files) {
            return agents::no(Why::Unsupported, NAME_THE_FILE);
        }
        let Some(words) = self.words(text, files, agent) else {
            return agents::no(Why::Other, agents::NOT_WRITTEN);
        };
        // Where the terminal keeps typing until a line ends, nothing says before Enter whether the
        // words were read.
        let each_key = !cx.line_mode().await;
        let got = agents::type_in(cx, &typed(&words, self.paste)).await;
        if got != Got::Done || plugin.is_some_and(|plugin| plugin.screen.text) {
            return got;
        }
        // Enter goes by itself a moment later, as from a person: Codex and others take one that
        // comes with the words for a line of a paste.
        sleep(BEFORE_ENTER).await;
        let got = agents::type_in(cx, b"\r").await;
        // A word such as less's "q" ends the program by itself: it was read, and nobody is left to
        // take Enter.
        let ended = each_key && got != Got::Done && !system::alive(self.pid);
        if ended { Got::Done } else { got }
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

    pub async fn run(&mut self, cx: &Cx, command: &str, value: Option<&str>, done: Done) {
        // Whoever asked may be gone, and that is fine.
        let _ = done.send(self.press(cx, command, value).await);
    }

    async fn press(&mut self, cx: &Cx, command: &str, value: Option<&str>) -> Got {
        if self.is_opencode() && !takes_nothing(command) {
            return only_in_the_terminal();
        }
        let value = value.unwrap_or_default();
        let parts = match self.own_keys(command) {
            Some(keys) => plugins::key_bytes(&keys, value, self.app_cursor),
            None => screen_keys(command, &self.program, self.app_cursor),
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
        if plugins::is_pager(&self.program) {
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
        if self.edits(view) && (view.mouse() || view.cursor_shown()) {
            return self.edit_at(cx, view, to).await;
        }
        if !view.cursor_shown() {
            // Arrows would do something else there, such as go to the next pane.
            return agents::no(Why::NotNow, "This program shows no cursor to move.");
        }
        let (row, from) = view.cursor();
        if to.row != u32::from(row) {
            return agents::no(Why::NotNow, "Only the line with the cursor can be changed.");
        }
        let arrow =
            |key, times| key_bytes(key, view.app_cursor()).unwrap_or_default().repeat(times);
        let column = u16::try_from(to.col).unwrap_or(u16::MAX);
        let mut bytes = arrow("left", view.chars(row, column, from));
        bytes.extend(arrow("right", view.chars(row, from, column)));
        agents::type_in(cx, &bytes).await
    }

    /// An editor shows its file, and arrow keys move the cursor in it.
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
        let back = rows < 0;
        let count = rows.unsigned_abs().min(200) as usize;
        let page = count >= usize::from(view.dimensions().rows) / 2;
        let key = |key| key_bytes(key, view.app_cursor()).unwrap_or_default();
        let bytes = if view.mouse() {
            // A wheel step is about three rows.
            let step = if back { "\x1b[<64;1;1M" } else { "\x1b[<65;1;1M" };
            step.repeat(count.div_ceil(3)).into()
        } else if !view.full_screen() && !plugins::is_pager(&self.program) {
            // What only reads lines has nothing above to scroll, and an arrow would bring back an
            // old command. A pager scrolls wherever it draws.
            return Got::Done;
        } else if page {
            key(if back { "pageup" } else { "pagedown" })
        } else {
            key(if back { "up" } else { "down" }).repeat(count)
        };
        agents::type_in(cx, &bytes).await
    }

    pub async fn full_output(&mut self, _cx: &Cx, _item: &str) -> Got {
        agents::not_now()
    }

    pub fn stash(&self) -> Option<Vec<u8>> {
        None
    }
}

/// The buttons that a plugin gives its program.
pub fn own(of: &str, buttons: &[Button]) -> impl Iterator<Item = PaletteCommand> {
    buttons.iter().map(move |own| {
        let id = format!("{of}/{}", own.id);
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
