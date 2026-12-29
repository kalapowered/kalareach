// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A program that is shown as what is on the screen: a full-screen program, nano, or a program that
//! reads what the person types by itself, such as a shell over ssh or a REPL.

mod nano;
pub mod text;

use crate::agents::{self, button, choice, fill, pick, plain, quoter, typed};
use crate::hub::Cx;
use crate::plugins::{self, Plugin, Submit};
use crate::system;
use crate::term::{Mark, Marked, View, key_bytes};
use kr_wire::{Got, PaletteCommand, SessionKind, Spot, When, Why};
use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;

/// How long after typed words their Enter follows.
const BEFORE_ENTER: Duration = Duration::from_millis(200);

pub struct Screen {
    /// The command of the program in front.
    program: String,
    sender: text::Sender,
    nano: Option<nano::State>,
    /// nano opens a file in a buffer of its own now, which `^R M-F` switches on and off.
    new_buffer: bool,
    /// For pico: a file that waits for the open one to be saved, and what was written with it.
    waiting: Option<(String, String)>,
    /// From the last output: what typing has to look like.
    app_cursor: bool,
    paste: bool,
    /// A shell with our marks runs inside it, so the commands show and not the screen.
    shell: bool,
}

impl Screen {
    pub fn new(program: &str) -> Screen {
        Screen {
            program: program.to_owned(),
            sender: text::Sender::default(),
            nano: None,
            new_buffer: false,
            waiting: None,
            app_cursor: false,
            paste: false,
            shell: false,
        }
    }

    pub fn output(&mut self, cx: &Cx, view: &View, _at: u64, _bytes: &[u8], marks: &[Marked]) {
        if !self.shell && marks.iter().any(|marked| marked.mark == Mark::Prompt) {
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

    fn look(&mut self, cx: &Cx, view: &View) {
        self.app_cursor = view.app_cursor();
        self.paste = view.bracketed_paste();
        let screen = match nano::read(view) {
            Some(read) => {
                self.nano = Some(read.state);
                read.screen
            }
            None => {
                self.nano = None;
                self.waiting = None;
                if system::is_pager(&self.program) { text::paged(view) } else { text::of(view) }
            }
        };
        self.sender.send(cx, screen);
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

    /// nano opens every file and an agent is given their paths. Anything else would lose those
    /// that the text doesn't name.
    pub fn takes_files(&self) -> bool {
        self.nano.is_some() || self.plugin().is_some_and(|plugin| plugin.agent)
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
                all
            }
        })
    }

    pub async fn say(&mut self, cx: &Cx, text: &str, files: &[String], _when: When) -> Got {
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
                if files.iter().any(|file| agents::mention(text, file).is_none()) {
                    return agents::no(Why::NotNow, "Answer nano first, then send the file.");
                }
                bytes.extend(typed(&agents::with_files(text, files, str::to_owned), false));
                bytes.push(b'\r');
            }
            None => {
                let write = login_quoter();
                let plugin = self.plugin();
                let mut words = agents::with_files(text, files, write);
                // An agent reads the paths it is given, so it gets those that aren't named too.
                if plugin.as_ref().is_some_and(|plugin| plugin.agent) {
                    for path in files {
                        if words.contains(&write(path)) {
                            continue;
                        }
                        if !words.is_empty() {
                            // Without pastes a new line would send each on its own.
                            words.push(if self.paste { '\n' } else { ' ' });
                        }
                        let path = if plain(path) { path.clone() } else { write(path) };
                        words.push_str(&path);
                    }
                }
                bytes.extend(typed(&words, self.paste));
                if plugin.is_none_or(|plugin| plugin.submit == Submit::Line) {
                    // Enter goes by itself a moment later, as from a person: Codex and others
                    // take one that comes with the words for a line of a paste.
                    let got = agents::type_in(cx, &bytes).await;
                    if got != Got::Done {
                        return got;
                    }
                    tokio::time::sleep(BEFORE_ENTER).await;
                    bytes = vec![b'\r'];
                }
            }
        }
        agents::type_in(cx, &bytes).await
    }

    async fn open_instead(
        &mut self,
        cx: &Cx,
        state: nano::State,
        text: &str,
        files: &[String],
    ) -> Got {
        // Only a pico that the shell itself started gives the shell back to start the next one.
        // Under `git commit` or `crontab -e` the line would go to something else.
        if !matches!(self.program.as_str(), "nano" | "pico") {
            return agents::no(Why::Unsupported, "This nano can't open a second file.");
        }
        let [file] = files else {
            return agents::no(Why::Unsupported, "This nano opens one file at a time.");
        };
        if !is_text(file) {
            return agents::no(Why::Unsupported, "nano can only open text files.");
        }
        let mut rest = text.to_owned();
        if let Some(name) = agents::mention(&rest, file) {
            rest = rest.replacen(&name, "", 1);
        }
        if state.modified {
            if !state.named {
                return agents::no(Why::NotNow, "Save the open file under a name first.");
            }
            self.waiting = Some((rest.trim().to_owned(), file.clone()));
            cx.commands(self.palette());
            return agents::no(Why::Held, "The open file has unsaved changes.");
        }
        self.open(cx, b"\x18", rest.trim(), file).await
    }

    /// Leaves pico with the keys `leave`, starts it again with `file` and types `rest` there. All
    /// of it goes at once: the shell and then pico read it when they are there.
    async fn open(&mut self, cx: &Cx, leave: &[u8], rest: &str, file: &str) -> Got {
        self.waiting = None;
        let mut bytes = leave.to_vec();
        bytes.extend(format!("nano {}\r", login_quoter()(file)).into_bytes());
        bytes.extend(typed(rest, false));
        agents::type_in(cx, &bytes).await
    }

    pub async fn run(&mut self, cx: &Cx, command: &str, value: Option<&str>) -> Got {
        if command == "nano/save-open" {
            let state = self.nano.filter(|state| state.prompt == nano::Prompt::Text);
            let (Some(state), Some((rest, file))) = (state, self.waiting.clone()) else {
                return agents::not_now();
            };
            // With changes, Ctrl+X asks whether to save them: y, and Enter for the same name.
            let leave: &[u8] = if state.modified { b"\x18y\r" } else { b"\x18" };
            return self.open(cx, leave, &rest, &file).await;
        }
        let value = value.unwrap_or_default();
        let bytes = match self.nano {
            Some(state) => nano::keys(command, value, state, self.app_cursor),
            None => match self.own_keys(command) {
                Some(keys) => plugins::key_bytes(&keys, value, self.app_cursor),
                None => screen_keys(command, &self.program, self.app_cursor),
            },
        };
        match bytes {
            Some(bytes) => agents::type_in(cx, &bytes).await,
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
        // A pager's page has no cursor: a tap that hits no address does nothing.
        if system::is_pager(&self.program) {
            return Got::Done;
        }
        if self.plugin().is_some_and(|plugin| !plugin.cursor) {
            return agents::no(Why::NotNow, "This program has no cursor to move.");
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

    /// Scrolls the program. Negative rows show what comes before.
    pub async fn scroll(&mut self, cx: &Cx, view: &View, rows: i32) -> Got {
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
            None if !view.full_screen() && !system::is_pager(&self.program) => return Got::Done,
            None if page => key(if back { "pageup" } else { "pagedown" }),
            _ => key(if back { "up" } else { "down" }).repeat(count),
        };
        agents::type_to(cx, self.pid, &bytes).await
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
                let choices = choices.iter().map(|value| choice(value)).collect();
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
    if plugin.agent || (plugin.quit.is_none() && !plugin.stays) {
        return;
    }
    let own = plugin.buttons.iter().find(|button| plugin.quit.as_ref() == Some(&button.keys));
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
fn login_quoter() -> fn(&str) -> String {
    let shell = system::login_shell();
    quoter(&shell.file_name().unwrap_or_default().to_string_lossy())
}

/// A tab ends at every fourth column or every eighth, as it is set up, and shows as spaces. One
/// space is too common to count, and going by the column is wrong where long lines are wrapped.
fn may_hold_tab(view: &View, row: u16, column: u16) -> bool {
    let rows = view.text_rows();
    let row = rows.get(usize::from(row)).map(String::as_str).unwrap_or_default();
    let before: Vec<char> = row.chars().take(usize::from(column)).collect();
    before.chunks_exact(4).any(|four| four[2..] == [' ', ' '])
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

/// What to type for one of those buttons.
pub fn screen_keys(command: &str, program: &str, app_cursor: bool) -> Option<Vec<u8>> {
    let key = match command.strip_prefix("screen/")? {
        "enter" => "enter",
        "escape" => "escape",
        "tab" => "tab",
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        "stop" => return Some(vec![0x03]),
        "quit" => return quit(program, app_cursor),
        _ => return None,
    };
    key_bytes(key, app_cursor)
}

/// How a program is left: its plugin says, and these few need no plugin of their own.
fn quit(program: &str, app_cursor: bool) -> Option<Vec<u8>> {
    if let Some(keys) = plugins::for_command(program).and_then(|plugin| plugin.quit.clone()) {
        return plugins::key_bytes(&keys, "", app_cursor);
    }
    Some(match program {
        "top" => b"q".to_vec(),
        // End of input, which shells and REPLs take as leaving.
        _ => b"\x04".to_vec(),
    })
}

/// pico shows any bytes as they are, so a picture would fill the screen with noise.
fn is_text(path: &str) -> bool {
    let mut start = [0; 8192];
    let read = std::fs::File::open(path).and_then(|mut file| file.read(&mut start));
    read.is_ok_and(|n| !start[..n].contains(&0))
}
