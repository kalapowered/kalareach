// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A program that is shown as what is on the screen: a full-screen program, or one that reads what
//! the person types by itself, such as a shell over ssh or a REPL.

pub mod now;
pub mod text;
mod way;

use crate::hub::buttons::{button, fill, numbered, pick};
use crate::hub::call::{no, not_now};
use crate::hub::typing::{NAME_THE_FILE, NOT_WRITTEN, type_in, typed, unnamed, with_files};
use crate::hub::{Cx, Done};
use crate::plugins::{self, Module, Plugin, module};
use crate::shells::{Button, Shell, plain};
use crate::system::{self, Program};
use crate::term::{Mark, Marked, View, asks_yes_or_no, key_bytes};
use kr_plugin_api::manifest::Manifest;
use kr_wire::{Got, PaletteCommand, PickChoice, SessionKind, Spot, When, Why};
use now::Now;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::sleep;
use way::{Next, Way};

/// How long after typed words their Enter follows.
pub const BEFORE_ENTER: Duration = Duration::from_millis(200);
/// A `<pause>` in a button's keys: enough for a program that takes keys right behind each other for
/// a paste.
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
    /// An agent runs behind it, which nothing follows.
    hides_agent: bool,
    /// Its key for Stop does something now.
    stops: bool,
    /// What a phone shows under the screen, whatever the program says there.
    pub under: Option<String>,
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
            hides_agent: false,
            stops: true,
            under: None,
        }
    }

    /// The screen of this process, which can be that of the program behind its options.
    pub fn of(program: &Program) -> Screen {
        let name = plugins::led_to(program).unwrap_or_else(|| program.name.clone());
        let hides_agent = plugins::hides_agent(program);
        Screen { hides_agent, ..Screen::new(program.pid, &name) }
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
        let pager = plugins::is_pager(&self.program);
        let mut screen = if pager { text::paged(view) } else { text::of(view) };
        screen.edits = self.edits(view);
        if let Some(under) = &self.under {
            screen.status.clone_from(under);
        }
        cx.show_screen(self.pid, screen);
        let stops = self.can_stop(view);
        if std::mem::replace(&mut self.stops, stops) != stops {
            cx.commands(self.palette());
        }
    }

    /// A pager listens to Ctrl+C only while it waits for more, and says so.
    fn can_stop(&self, view: &View) -> bool {
        self.plugin().is_none_or(|plugin| {
            let says = &plugin.screen.stop_while;
            if says.is_empty() {
                return true;
            }
            let (above, row) = view.cursor_line();
            let line = above.clone() + &row;
            // What ends above the cursor is the page, whose last line can run into the row of its own
            // words below.
            let last = |one: &String| line.rfind(one).map(|at| at + one.len());
            says.iter().filter_map(last).any(|end| end > above.len())
        })
    }

    pub fn is_agent(&self) -> bool {
        self.plugin().is_some_and(|plugin| plugin.program.agent)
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
        if !view.full_screen() {
            return None;
        }
        let draws = plugins::drawn_by(&view.text_row(0))?;
        // Not where a person writes or reads any text, which may begin with those words, nor where it
        // is one of several panes: the keys may be another one's. `sudo nano` is nano all the same.
        let shows_text = plugins::is_pager(&self.program)
            || self.plugin().is_some_and(|plugin| {
                let edits = plugin.screen.edits && plugin.id != draws.id;
                plugin.program.agent || edits || plugin.program.panes
            });
        if shows_text { None } else { module::with_id(&draws.id) }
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
        if self.hides_agent {
            return numbered(ways_out(None));
        }
        let mut all: Vec<PaletteCommand> =
            plugin.iter().flat_map(|plugin| own(&plugin.id, &plugin.buttons)).collect();
        let manifest = plugin.as_ref().map(|plugin| &plugin.manifest);
        all.extend(keys_palette(manifest));
        all.retain(|key| self.stops || key.id != "screen/stop");
        if let Some(plugin) = &plugin {
            leave_first(plugin, &mut all);
        }
        numbered(all)
    }

    /// Why nothing can be said to an agent now: it asks for a permission, and a letter can answer
    /// that as well as Enter.
    pub fn waits_for_yes(&self, now: &mut Now<'_>) -> Option<String> {
        let plugin = self.plugin().filter(|plugin| plugin.program.agent)?;
        asks_yes_or_no(&now.rows(), "").then(|| {
            format!(
                "Nothing was sent: {} is asking something. Answer that first, with the arrows and \
                 Enter.",
                plugin.name
            )
        })
    }

    /// `now`: where an agent can begin to ask while this types.
    pub async fn say(
        &mut self,
        cx: &Cx,
        text: &str,
        files: &[String],
        _when: When,
        now: Option<&mut Now<'_>>,
    ) -> Got {
        if self.hides_agent {
            let text = "Nothing was sent. An agent that another program runs shows only in \
                        Terminal: type it there.";
            return no(Why::NotNow, text);
        }
        let plugin = self.plugin();
        let agent = plugin.as_ref().is_some_and(|plugin| plugin.program.agent);
        if !agent && unnamed(text, files) {
            return no(Why::Unsupported, NAME_THE_FILE);
        }
        let Some(words) = self.words(text, files, agent) else {
            return no(Why::Other, NOT_WRITTEN);
        };
        // Where the terminal keeps typing until a line ends, nothing says before Enter whether the
        // words were read.
        let each_key = !cx.line_mode().await;
        let got = type_in(cx, &typed(&words, self.paste)).await;
        if got != Got::Done || plugin.as_ref().is_some_and(|plugin| plugin.screen.text) {
            return got;
        }
        // Enter goes by itself a moment later, as from a person: some programs take one that
        // comes with the words for a line of a paste.
        match (now, &plugin) {
            (Some(now), Some(plugin)) if agent => {
                now.wait(BEFORE_ENTER).await;
                // It can have asked since, and Enter would say yes.
                if asks_yes_or_no(&now.rows(), &words) {
                    let text = format!(
                        "Typed but not sent: {} began to ask something. Look in Terminal before \
                         you try again.",
                        plugin.name
                    );
                    return no(Why::NotNow, &text);
                }
            }
            _ => sleep(BEFORE_ENTER).await,
        }
        let got = type_in(cx, b"\r").await;
        // A word such as "q" can end the program by itself: it was read, and nobody is left to
        // take Enter.
        let ended = each_key && got != Got::Done && !system::alive(self.pid);
        if ended { Got::Done } else { got }
    }

    /// The words with the files that they name written for what reads them. An agent reads the
    /// paths it is given, so it gets those that aren't named too.
    fn words(&self, text: &str, files: &[String], agent: bool) -> Option<String> {
        let login = Shell::login();
        let mut words = with_files(text, files, |path| login.quote(path))?;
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

    pub async fn run(&mut self, cx: &Cx, command: &str, value: Option<&str>, done: Done) {
        // Whoever asked may be gone, and that is fine.
        let _ = done.send(self.press(cx, command, value).await);
    }

    async fn press(&mut self, cx: &Cx, command: &str, value: Option<&str>) -> Got {
        if self.hides_agent && !ways_out(None).iter().any(|way| way.id == command) {
            return not_now();
        }
        let value = value.unwrap_or_default();
        let plugin = self.plugin();
        let manifest = plugin.as_ref().map(|plugin| &plugin.manifest);
        let parts = match self.own_keys(command) {
            Some(keys) => plugins::key_bytes(&keys, value, self.app_cursor),
            None => screen_keys(command, manifest, self.app_cursor),
        };
        match parts {
            Some(parts) => type_parts(cx, &parts).await,
            None => not_now(),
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
        if self.hides_agent {
            return not_now();
        }
        // A pager's page has no cursor: a tap that hits no address does nothing.
        if plugins::is_pager(&self.program) {
            return Got::Done;
        }
        if let Some(plugin) = self.plugin() {
            if !plugin.screen.cursor {
                return no(Why::NotNow, "This program has no cursor to move.");
            }
            let no_tap = &plugin.screen.no_tap;
            if !no_tap.is_empty()
                && let Some(file) = system::exe(self.pid)
                && no_tap.iter().any(|name| file.ends_with(name))
            {
                let why = "A tap can't move the cursor in this program. Use the arrow keys.";
                return no(Why::NotNow, why);
            }
        }
        if self.edits(view) && (view.mouse() || view.cursor_shown()) {
            return self.edit_at(cx, view, to).await;
        }
        if !view.cursor_shown() {
            // Arrows would do something else there, such as go to the next pane.
            return no(Why::NotNow, "This program has no cursor to move.");
        }
        let (row, from) = view.cursor();
        if to.row != u32::from(row) {
            return no(Why::NotNow, "Only the line with the cursor can be changed.");
        }
        let arrow =
            |key, times| key_bytes(key, view.app_cursor()).unwrap_or_default().repeat(times);
        let column = u16::try_from(to.col).unwrap_or(u16::MAX);
        let mut bytes = arrow("left", view.chars(row, column, from));
        bytes.extend(arrow("right", view.chars(row, from, column)));
        type_in(cx, &bytes).await
    }

    /// An editor shows its file, and arrow keys move the cursor in it.
    fn edits(&self, view: &View) -> bool {
        view.full_screen() && self.plugin().is_some_and(|own| own.screen.edits)
    }

    async fn edit_at(&mut self, cx: &Cx, view: &View, to: Spot) -> Got {
        let last = view.dimensions().rows.saturating_sub(1);
        let row = u16::try_from(to.row).unwrap_or(u16::MAX);
        // Some editors draw their cursor themselves, and the terminal's is hidden somewhere.
        let cursor = view.cursor_shown().then(|| view.cursor());
        // Editors talk on the last row, and while the cursor is there, arrows bring back what was
        // typed there before.
        if row >= last || cursor.is_some_and(|at| at.0 == last) {
            return no(Why::NotNow, "The cursor can't go there now.");
        }
        let to = view.place(row, u16::try_from(to.col).unwrap_or(u16::MAX));
        if cursor == Some(to) {
            return Got::Done;
        }
        // One that listens to the mouse is told the place itself.
        if view.mouse() {
            let (row, column) = (to.0 + 1, to.1 + 1);
            let click = format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m");
            return type_in(cx, click.as_bytes()).await;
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
            Next::Keys(keys) => type_in(cx, &keys).await,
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
        // Arrows choose an answer.
        if self.hides_agent {
            return wheel(cx, view, rows).await;
        }
        if self.is_agent() {
            return wheel(cx, view, rows).await;
        }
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
        type_in(cx, &bytes).await
    }

    pub async fn full_output(&mut self, _cx: &Cx, _item: &str) -> Got {
        not_now()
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

/// An agent that draws the whole screen scrolls its own text by the wheel, and only where the text
/// is: its first and last rows stand still. One without the mouse gets nothing, as an arrow key would
/// bring an old message back into its box.
async fn wheel(cx: &Cx, view: &View, rows: i32) -> Got {
    if !view.full_screen() || !view.mouse() {
        return not_now();
    }
    let size = view.dimensions();
    let button = if rows < 0 { 64 } else { 65 };
    let step = format!("\x1b[<{button};{};{}M", size.cols / 2 + 1, size.rows / 2 + 1);
    // One is about three rows.
    let count = rows.unsigned_abs().min(200).div_ceil(3) as usize;
    type_in(cx, step.repeat(count).as_bytes()).await
}

/// The buttons for any program that is shown as its screen. One that no key stops has no Stop.
pub fn keys_palette(plugin: Option<&Manifest>) -> Vec<PaletteCommand> {
    let mut all = vec![
        button("screen/enter", "Enter", "⏎", ""),
        button("screen/escape", "Escape", "Esc", ""),
        button("screen/tab", "Tab", "⇥", ""),
        button("screen/up", "Up", "↑", ""),
        button("screen/down", "Down", "↓", ""),
        button("screen/left", "Left", "←", ""),
        button("screen/right", "Right", "→", ""),
    ];
    if let Some(key) = plugins::stop_key(plugin) {
        let hint = match key.strip_prefix("ctrl+") {
            Some(letter) => format!("^{}", letter.to_uppercase()),
            None => key[..1].to_uppercase() + &key[1..],
        };
        all.push(button("screen/stop", "Stop", &hint, ""));
    }
    all.push(button("screen/quit", "Quit", "", "exit"));
    all
}

/// The keys that dismiss something or leave, for an agent that nothing follows: Enter could allow
/// what it asks.
pub fn ways_out(plugin: Option<&Manifest>) -> Vec<PaletteCommand> {
    let ways = keys_palette(plugin).into_iter();
    ways.filter(|key| ["screen/escape", "screen/stop"].contains(&key.id.as_str())).collect()
}

/// Types what a button stands for, with the pauses that it asks for.
pub async fn type_parts(cx: &Cx, parts: &[Vec<u8>]) -> Got {
    for (number, part) in parts.iter().enumerate() {
        if number > 0 {
            sleep(PAUSE).await;
        }
        let got = type_in(cx, part).await;
        if got != Got::Done {
            return got;
        }
    }
    Got::Done
}

/// What to type for one of those buttons, in the parts that a pause divides.
pub fn screen_keys(
    command: &str,
    plugin: Option<&Manifest>,
    app_cursor: bool,
) -> Option<Vec<Vec<u8>>> {
    let key = match command.strip_prefix("screen/")? {
        "enter" => "enter",
        "escape" => "escape",
        "tab" => "tab",
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        "stop" => plugins::stop_key(plugin)?,
        "quit" => return quit(plugin, app_cursor),
        _ => return None,
    };
    key_bytes(key, app_cursor).map(|all| vec![all])
}

/// How a program is left. Where no plugin says it, by the end of input, which shells and REPLs take
/// as leaving.
fn quit(plugin: Option<&Manifest>, app_cursor: bool) -> Option<Vec<Vec<u8>>> {
    match plugin.and_then(|plugin| plugin.screen.quit.as_ref()) {
        Some(keys) => plugins::key_bytes(keys, "", app_cursor),
        None => Some(vec![b"\x04".to_vec()]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_wire::TermSize;

    #[test]
    fn a_pager_has_a_stop_while_it_waits_however_narrow_the_terminal_is() {
        let stops = |cols: u16, shown: &str| {
            let mut view = View::new(TermSize { cols, rows: 24 }, 0, "here");
            view.output(shown.as_bytes());
            Screen::new(1, "less").can_stop(&view)
        };
        for cols in 10..=80 {
            for key in ["", "^X or "] {
                let waits = format!("Waiting for data... ({key}interrupt to abort)");
                assert!(stops(cols, &format!("one\r\n\r\x1b[K\x1b[7m{waits}\x1b[27m")), "{cols}");
                // On a terminal that has no such looks.
                assert!(stops(cols, &format!("one\r\n\r\x1b[K{waits}")), "{cols}");
            }
            // A line of the page that goes on below the last row.
            let wide = usize::from(cols) * 2;
            let page = format!("{:>wide$} \x08", "(interrupt to abort)");
            assert!(!stops(cols, &format!("{page}\r\x1b[K:")), "{cols}");
        }
    }
}
