// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A program that is shown as what is on the screen: a full-screen program, nano, or a program that
//! reads what the person types by itself, such as a shell over ssh or a REPL.

mod nano;
pub mod text;

use crate::agents::{self, button, quote, typed};
use crate::hub::Cx;
use crate::term::{Mark, Marked, View, key_bytes};
use kr_wire::{Got, PaletteCommand, ScreenText, SessionKind, Spot, When, Why};

/// In these, what the person writes is text of a file, so it isn't followed by Enter.
const EDITORS: &[&str] = &["vim", "nvim", "vi", "hx", "helix", "micro", "emacs"];

pub struct Screen {
    /// The command of the program in front.
    program: String,
    sender: text::Sender,
    nano: Option<nano::State>,
    /// nano opens a file in a buffer of its own now, which `^R M-F` switches on and off.
    new_buffer: bool,
    /// From the last output: what typing has to look like.
    app_cursor: bool,
    paste: bool,
    /// A shell with our marks runs inside it, so the commands show and not the screen.
    shell: bool,
    /// Said under the screen, for a program that has no view of its own here.
    note: &'static str,
}

impl Screen {
    pub fn new(program: &str) -> Screen {
        Screen {
            program: program.to_owned(),
            sender: text::Sender::default(),
            nano: None,
            new_buffer: false,
            app_cursor: false,
            paste: false,
            shell: false,
            note: "",
        }
    }

    pub fn saying(mut self, note: &'static str) -> Screen {
        self.note = note;
        self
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
            }
        }
    }

    pub fn shown(&mut self, cx: &Cx, view: &View) {
        self.shell = false;
        cx.kind(SessionKind::Screen);
        self.look(cx, view);
        cx.commands(self.palette());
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
                ScreenText { status: self.note.into(), ..text::of(view) }
            }
        };
        self.sender.send(cx, screen);
    }

    fn palette(&self) -> Vec<PaletteCommand> {
        agents::numbered(match self.nano {
            Some(state) => nano::palette(state),
            None => keys_palette(),
        })
    }

    pub async fn say(&mut self, cx: &Cx, text: &str, files: &[String], _when: When) -> Got {
        let mut bytes = Vec::new();
        match self.nano {
            // pico, which macOS calls nano, can only pour a file into the one that is open.
            Some(state)
                if state.pico && state.prompt == nano::Prompt::Text && !files.is_empty() =>
            {
                return agents::no(Why::Unsupported, "This nano can't open a second file.");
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
                bytes.extend(typed(&agents::with_files(text, files, str::to_owned), false));
                bytes.push(b'\r');
            }
            None => {
                bytes.extend(typed(&agents::with_files(text, files, quote), self.paste));
                if !EDITORS.contains(&self.program.as_str()) {
                    bytes.push(b'\r');
                }
            }
        }
        agents::type_in(cx, &bytes).await
    }

    pub async fn run(&mut self, cx: &Cx, command: &str, value: Option<&str>) -> Got {
        let bytes = match self.nano {
            Some(state) => nano::keys(command, value.unwrap_or_default(), state, self.app_cursor),
            None => screen_keys(command, &self.program, self.app_cursor),
        };
        match bytes {
            Some(bytes) => agents::type_in(cx, &bytes).await,
            None => agents::not_now(),
        }
    }

    /// Puts the cursor where the person tapped, with arrow keys.
    pub async fn move_cursor(&mut self, cx: &Cx, view: &View, to: Spot) -> Got {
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
            // Home, then right. Not past the end of the line, where nano goes on to the next one.
            let row = read.top + row as u16;
            bytes.push(0x01);
            bytes.extend(arrow("right", view.chars(row, 0, column.min(view.row_end(row)))));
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
        "quit" => return Some(quit(program).to_vec()),
        _ => return None,
    };
    key_bytes(key, app_cursor)
}

/// How each program is left.
fn quit(program: &str) -> &'static [u8] {
    match program {
        "vim" | "nvim" | "vi" | "hx" | "helix" => b"\x1b:q\r",
        "emacs" => b"\x18\x03",
        "micro" => b"\x11",
        "mc" => b"\x1b[21~",
        "less" | "man" | "more" | "most" | "top" | "htop" | "btop" | "tig" | "lazygit"
        | "lazydocker" | "k9s" | "ncdu" | "git" => b"q",
        // End of input, which shells and REPLs take as leaving.
        _ => b"\x04",
    }
}
