// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Follows one session's output.

use super::contain::contained;
use super::draw;
use super::emu::{Emulator, sane};
use super::marks::{self, Mark, Marked};
use super::scan::{Found, Scanner, Sequence};
use super::snapshot;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use kr_plugin_api::Row;
use kr_wire::TermSize;
use std::collections::BTreeSet;

/// Scrollback is at most 5000 lines, and fewer on very wide screens so that a session stays small.
fn history(cols: u16) -> usize {
    (500_000 / usize::from(cols.max(1))).clamp(1000, 5000)
}

/// A title is a line of a list, not a text.
const TITLE: usize = 1024;
/// How many keyboard modes are remembered on each screen.
const PUSHED: usize = 64;

/// Modes that the emulator keeps itself.
const KNOWN_MODES: [u16; 16] =
    [1, 3, 6, 7, 12, 25, 47, 1000, 1002, 1003, 1004, 1005, 1006, 1007, 1047, 1049];
/// Modes that the emulator keeps too, or that only matter while drawing.
const PASSING_MODES: [u16; 3] = [1042, 2004, 2026];

/// What a snapshot needs and the grid doesn't say.
#[derive(Default)]
pub struct Extra {
    pub title: Option<String>,
    /// Rows from one that the program scrolls in, when not all of them.
    pub region: Option<(u16, u16)>,
    /// The number of `CSI Ps SP q`.
    pub cursor_shape: Option<u16>,
    /// xterm's `modifyOtherKeys`.
    pub other_keys: Option<u16>,
    /// The other character set is in use (`SO`).
    pub shifted: bool,
    /// Private modes that are on and that the emulator doesn't know, such as 2031.
    pub modes: BTreeSet<u16>,
    /// The kitty keyboard protocol's flags on the primary and the other screen: the one that is set
    /// without pushing, then what programs pushed. The last is in force.
    pub keys: [Vec<u16>; 2],
    /// Between a command's start and its end.
    pub running: bool,
    /// Bracketed paste may be on from before the command started: nothing has set it since. A shell
    /// may turn it off just after the mark, and a connection that was lost leaves it on.
    paste_before: bool,
    /// The kind of string that the next byte belongs to, when that string is too long to be read
    /// again from its start.
    pub long: Option<u8>,
}

/// Follows one session's output.
pub struct View {
    emulator: Emulator,
    scanner: Scanner,
    found: Vec<Found>,
    pub(super) extra: Extra,
    kitty: marks::Kitty,
    replies: Vec<u8>,
    size: TermSize,
    /// The session, which its shell's marks name. Marks that name another one, or none, come from
    /// somewhere else, such as a shell over ssh.
    session: String,
    /// Reading a snapshot of its own.
    restoring: bool,
    /// Where the cursor stood at the end of the prompt that is on the screen: its row, from the top
    /// of the scrollback, how many cells of its line are before it, and what that line and all
    /// below it showed.
    pub prompt_end: Option<(usize, usize, String)>,
    /// The row, from zero, where the cursor stood as the newest command started.
    pub began: u16,
}

impl View {
    pub fn new(size: TermSize, offset: u64, session: &str) -> View {
        View {
            emulator: Emulator::new(size, history),
            scanner: Scanner::new(offset),
            found: Vec::new(),
            extra: Extra::default(),
            kitty: marks::Kitty::default(),
            replies: Vec::new(),
            size: sane(size),
            session: session.to_owned(),
            restoring: false,
            prompt_end: None,
            began: 0,
        }
    }

    /// Goes on from a snapshot that an earlier main process left.
    pub fn restore(size: TermSize, offset: u64, snapshot: &[u8], session: &str) -> View {
        let mut view = View::new(size, 0, session);
        view.restoring = true;
        view.output(snapshot);
        view.restoring = false;
        view.replies.clear();
        view.scanner = match view.extra.long {
            Some(kind) => {
                view.emulator.mute();
                Scanner::in_long_string(offset, kind)
            }
            None => Scanner::new(offset),
        };
        view
    }

    pub fn size(&mut self, size: TermSize) {
        let size = sane(size);
        if size != self.size {
            self.size = size;
            self.extra.region = None;
            if contained(|| self.emulator.resize(size)).is_none() {
                self.start_over(self.scanner.consumed());
            }
        }
    }

    /// A new view in place of one whose emulator panicked. It shows what comes from here on.
    fn start_over(&mut self, offset: u64) {
        tracing::warn!("a session's screen started over after an error in the terminal emulator");
        let restoring = self.restoring;
        *self = View::new(self.size, offset, &self.session);
        self.restoring = restoring;
    }

    pub fn dimensions(&self) -> TermSize {
        self.size
    }

    /// What comes next starts at `offset`. True if the holder dropped something before it.
    pub fn skip_to(&mut self, offset: u64) -> bool {
        let dropped = offset > self.scanner.consumed();
        if dropped {
            // Cancels a sequence that was only half there.
            self.emulator.unmute();
            if contained(|| self.emulator.feed(b"\x18")).is_none() {
                self.start_over(offset);
            }
            self.scanner = Scanner::new(offset);
        }
        dropped
    }

    /// Takes the next output and says which marks were in it.
    pub fn output(&mut self, bytes: &[u8]) -> Vec<Marked> {
        let end = self.scanner.consumed() + bytes.len() as u64;
        contained(|| self.take(bytes)).unwrap_or_else(|| {
            self.start_over(end);
            Vec::new()
        })
    }

    fn take(&mut self, bytes: &[u8]) -> Vec<Marked> {
        let base = self.scanner.consumed();
        let mut found = std::mem::take(&mut self.found);
        self.scanner.scan(bytes, &mut found);
        let mut marked = Vec::new();
        let mut fed = 0;
        for Found { from, at, what } in found.drain(..) {
            let mut mark = |mark| marked.push(Marked { from, at, mark });
            // Where the next byte of the sequence is, in these bytes.
            let end = at.saturating_sub(base) as usize;
            match what {
                Sequence::Cancel => {
                    self.feed(bytes, &mut fed, end - 1);
                    self.emulator.feed(b"\x18");
                    fed = end;
                }
                Sequence::Skip => {
                    self.feed(bytes, &mut fed, from.saturating_sub(base) as usize);
                    fed = fed.max(end);
                }
                Sequence::Mute => {
                    self.feed(bytes, &mut fed, end);
                    self.emulator.mute();
                }
                Sequence::Unmute => {
                    self.feed(bytes, &mut fed, end);
                    self.emulator.unmute();
                    // The `ESC` that ended a string came with the bytes before.
                    if at < base {
                        self.emulator.feed(b"\x1b");
                    }
                }
                Sequence::Bell => mark(Mark::Bell),
                Sequence::Shift(out) => self.extra.shifted = out,
                Sequence::Apc(apc) => {
                    if let Some(gift) = self.kitty.take(&apc) {
                        mark(Mark::Gave(gift));
                    }
                }
                Sequence::Osc(osc) => {
                    if osc.starts_with(b"133;") {
                        // Some of these are about what is on the screen now.
                        self.feed(bytes, &mut fed, end);
                    }
                    self.osc(&osc, &mut mark);
                }
                Sequence::Csi { params, last } => {
                    let paste = |params: &[u8]| params.split(|&b| b == b';').any(|n| n == b"2004");
                    if matches!(last, b'h' | b'l') && params.strip_prefix(b"?").is_some_and(paste) {
                        self.extra.paste_before = false;
                    }
                    if self.csi(&params, last) {
                        self.screens(&params, last, bytes, &mut fed, end, &mut mark);
                    }
                    if last == b'u' && matches!(params.first(), Some(b'>' | b'<' | b'=' | b'?')) {
                        // Which screen it is for is only known once the emulator is this far, and
                        // an answer comes after the answers to what was asked before.
                        self.feed(bytes, &mut fed, end);
                        self.keys(&params);
                    }
                }
                Sequence::Esc { inner, last: b'c' } if inner.is_empty() => {
                    let was = self.emulator.alt();
                    self.feed(bytes, &mut fed, end);
                    self.extra = Extra { running: self.extra.running, ..Extra::default() };
                    if was {
                        mark(Mark::FullScreen(false));
                    }
                }
                Sequence::Esc { .. } => {}
            }
        }
        self.found = found;
        self.feed(bytes, &mut fed, bytes.len());
        self.emulator.answers(&mut self.replies);
        marked
    }

    /// The cursor's row, how many cells of its line are before it, and what that line and all below
    /// it show.
    fn around_cursor(&self) -> (usize, usize, String) {
        let grid = self.emulator.term.grid();
        let at = grid.cursor.point;
        let first = draw::first(grid, at.line.0);
        let cells = (at.line.0 - first) as usize * self.cols() + at.column.0;
        let rows = (first..grid.screen_lines() as i32).flat_map(|row| draw::row(grid, row));
        let row = grid.history_size() as i32 + at.line.0;
        (row as usize, cells, text(rows))
    }

    /// Whether the cursor stands right behind the prompt, so that nothing is typed or shown there.
    pub fn at_prompt(&self) -> bool {
        self.prompt_end.as_ref().is_some_and(|(row, cells, shown)| {
            let now = self.around_cursor();
            // A change of size may move the row of a prompt at rest, so that only counts where
            // the line says nothing, as behind a prompt that ends with a new line.
            (cells, shown) == (&now.1, &now.2) && (*row == now.0 || !shown.is_empty())
        })
    }

    /// Something stands behind the prompt in its own line, wherever the cursor is in it: somebody has
    /// begun to type there. What runs shows what it has to say below that.
    pub fn begun(&self) -> bool {
        self.prompt_end.as_ref().is_some_and(|(_, cells, shown)| {
            let grid = self.emulator.term.grid();
            let at = grid.cursor.point.line.0;
            let mut last = at;
            while last + 1 < grid.screen_lines() as i32 && draw::wrapped(draw::row(grid, last)) {
                last += 1;
            }
            let line = || (draw::first(grid, at)..=last).flat_map(|row| draw::row(grid, row));
            !shown.is_empty()
                && text(line().take(*cells)) == *shown
                && !text(line().skip(*cells)).is_empty()
        })
    }

    /// Something has been shown since the prompt: a shell without marks can show each line of a
    /// script behind its prompt, and then work or ask there.
    pub fn left_prompt(&self) -> bool {
        self.prompt_end.is_some() && !self.at_prompt()
    }

    /// Gives the emulator the bytes up to `end` that it doesn't have yet.
    fn feed(&mut self, bytes: &[u8], fed: &mut usize, end: usize) {
        if end > *fed {
            self.emulator.feed(&bytes[*fed..end]);
            *fed = end;
        }
    }

    fn osc(&mut self, osc: &[u8], mark: &mut impl FnMut(Mark)) {
        // A long one is a file, or a mark for a very long command line.
        let short = osc.len() < 16 * 1024 || osc.starts_with(b"133;");
        let text = if short { std::str::from_utf8(osc).ok() } else { None };
        if let Some(text) = text {
            if let Some(mut shell) = marks::shell(text) {
                if shell.aid == Some(self.session.as_str()) {
                    match &mut shell.mark {
                        Mark::Started { line } => {
                            self.extra.running = true;
                            self.extra.paste_before = true;
                            self.began =
                                self.emulator.term.grid().cursor.point.line.0.max(0) as u16;
                            if shell.again {
                                *line = line.take().filter(|line| self.typed(line));
                            }
                        }
                        Mark::Ended { .. } => self.extra.running = false,
                        Mark::Prompt => {
                            self.extra.running = false;
                            self.prompt_end = None;
                        }
                        Mark::Ready { .. } => {
                            // The person's own settings may have left out the marks for the end of a
                            // command and for a new prompt.
                            if shell.ps1 && self.extra.running {
                                self.extra.running = false;
                                self.prompt_end = None;
                                mark(Mark::Prompt);
                            }
                            let (row, cells, shown) = self.around_cursor();
                            // Without a new prompt, the same one is drawn again, also in front of
                            // what is typed there.
                            let shown = self.prompt_end.take().map_or(shown, |first| first.2);
                            self.prompt_end = (!shell.typed).then_some((row, cells, shown));
                            // It says nothing of its commands, so it is not followed as a shell
                            // that does.
                            if shell.silent {
                                return;
                            }
                        }
                        _ => {}
                    }
                    mark(shell.mark);
                }
                return;
            }
            if let Some(folder) = marks::folder(text) {
                // While a command runs, only something else can say where it is, such as ssh.
                if !self.extra.running {
                    mark(Mark::Folder(folder));
                }
                return;
            }
            if let Some(title) = marks::title(text) {
                let title: String = title.chars().take(TITLE).collect();
                self.extra.title = (!title.is_empty()).then(|| title.clone());
                mark(Mark::Title(title));
                return;
            }
            if let Some(state) = text.strip_prefix(snapshot::STATE) {
                if self.restoring {
                    self.extra.running = state.split(';').any(|part| part == "running");
                    self.extra.long = state
                        .split(';')
                        .find_map(|part| part.strip_prefix("long=")?.bytes().next());
                }
                return;
            }
        }
        if let Some(gift) = marks::gift(osc) {
            mark(Mark::Gave(gift));
        }
    }

    /// Whether this is the line that was just typed at the prompt. It ends in the row above the
    /// cursor.
    fn typed(&self, line: &str) -> bool {
        let grid = self.emulator.term.grid();
        let last = grid.cursor.point.line.0 - 1;
        if last < -(grid.history_size() as i32) {
            return false;
        }
        let shown = |skip: usize| {
            let rows = (draw::first(grid, last)..=last).flat_map(|row| draw::row(grid, row));
            text(rows.skip(skip))
        };
        let line: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        match &self.prompt_end {
            // For `!!`, a shell shows the line that it stands for in a row of its own.
            Some((_, prompt, _)) => shown(*prompt) == line || shown(0) == line,
            None => shown(0).ends_with(&line),
        }
    }

    /// Keeps what a CSI sequence changes. Says if it may switch screens.
    fn csi(&mut self, params: &[u8], last: u8) -> bool {
        match (params.first(), last) {
            (Some(b'?'), b'h' | b'l') => {
                let on = last == b'h';
                let mut screens = false;
                for mode in numbers(&params[1..]) {
                    screens |= matches!(mode, 47 | 1047 | 1049);
                    if !KNOWN_MODES.contains(&mode) && !PASSING_MODES.contains(&mode) {
                        if on && self.extra.modes.len() < 32 {
                            self.extra.modes.insert(mode);
                        } else if !on {
                            self.extra.modes.remove(&mode);
                        }
                    }
                }
                screens
            }
            (_, b'r') if params.iter().all(|&b| b.is_ascii_digit() || b == b';') => {
                let mut sides = numbers(params);
                let top = sides.next().unwrap_or(0).max(1);
                let bottom = sides.next().filter(|&n| n > 0).unwrap_or(self.size.rows);
                let bottom = bottom.min(self.size.rows);
                if top < bottom {
                    self.extra.region =
                        (top > 1 || bottom < self.size.rows).then_some((top, bottom));
                }
                false
            }
            (_, b'q') if params.ends_with(b" ") => {
                self.extra.cursor_shape = numbers(params).next();
                false
            }
            (Some(b'>'), b'm') => {
                let mut values = numbers(&params[1..]);
                if values.next() == Some(4) {
                    self.extra.other_keys = values.next().filter(|&level| level > 0);
                }
                false
            }
            _ => false,
        }
    }

    /// The kitty keyboard protocol: `CSI > flags u` pushes, `CSI < count u` pops,
    /// `CSI = flags ; how u` sets and `CSI ? u` asks.
    fn keys(&mut self, params: &[u8]) {
        let stack = &mut self.extra.keys[usize::from(self.emulator.alt())];
        if stack.is_empty() {
            stack.push(0);
        }
        let mut values = numbers(&params[1..]);
        let value = values.next().unwrap_or(0);
        match params[0] {
            b'>' if stack.len() <= PUSHED => stack.push(value & 31),
            b'<' => {
                let left = stack.len().saturating_sub(value.max(1).into());
                stack.truncate(left.max(1));
                // Popping more than was pushed resets everything.
                if left == 0 {
                    stack[0] = 0;
                }
            }
            b'=' => {
                if let Some(flags) = stack.last_mut() {
                    *flags = match values.next() {
                        Some(2) => *flags | value & 31,
                        Some(3) => *flags & !value,
                        _ => value & 31,
                    };
                }
            }
            b'?' => {
                let flags = stack.last().copied().unwrap_or(0);
                self.emulator.answers(&mut self.replies);
                self.replies.extend(format!("\x1b[?{flags}u").bytes());
            }
            _ => {}
        }
        let stack = &mut self.extra.keys[usize::from(self.emulator.alt())];
        if stack == &[0] {
            stack.clear();
        }
    }

    /// Feeds up to the end of a sequence that may switch screens, and says if it did.
    fn screens(
        &mut self,
        params: &[u8],
        last: u8,
        bytes: &[u8],
        fed: &mut usize,
        end: usize,
        mark: &mut impl FnMut(Mark),
    ) {
        let was = self.emulator.alt();
        self.feed(bytes, fed, end);
        // The emulator only knows 1049. The older numbers mean the same screen.
        let older = numbers(&params[1..]).any(|mode| matches!(mode, 47 | 1047));
        if older && self.emulator.alt() != (last == b'h') {
            self.emulator.term.swap_alt();
        }
        if self.emulator.alt() != was {
            mark(Mark::FullScreen(!was));
        }
    }

    /// The next byte that it needs: a sequence that is only half there is asked for again.
    pub fn offset(&self) -> u64 {
        self.scanner.pending()
    }

    /// Escape sequences that draw the scrollback and the screen in an empty terminal, and set the
    /// modes that the program in it uses.
    pub fn snapshot(&mut self) -> Vec<u8> {
        // A phone takes no more than this at once.
        self.snapshot_within(kr_wire::term::MAX - 1024)
    }

    /// A snapshot of at most `most` bytes, where less of the scrollback does that. With 0 it is the
    /// screen alone, however much that takes.
    pub fn snapshot_within(&mut self, most: usize) -> Vec<u8> {
        contained(|| self.drawn(most)).unwrap_or_else(|| {
            self.start_over(self.scanner.consumed());
            Vec::new()
        })
    }

    fn drawn(&mut self, most: usize) -> Vec<u8> {
        self.extra.long = self.scanner.inside_long_string();
        // With a lot of colour the oldest lines go.
        let mut lines = if most == 0 { 0 } else { history(self.size.cols) };
        loop {
            let drawn = snapshot::draw(&mut self.emulator, &self.extra, lines);
            if drawn.len() <= most || lines == 0 {
                return drawn;
            }
            lines /= 2;
        }
    }

    /// Which colours the next answers name: those of a dark screen or of a light one.
    pub fn dark(&mut self, dark: bool) {
        self.emulator.dark = dark;
    }

    /// What to type back for the queries in the last output (cursor position, colours, device).
    /// The session's task sends it only when no window is there to answer.
    pub fn replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies)
    }

    /// Whether the ground is dark that these replies name. None if nothing asked for it.
    pub fn told(&mut self) -> Option<bool> {
        self.emulator.told.take()
    }

    fn mode(&self) -> TermMode {
        *self.emulator.term.mode()
    }

    pub fn app_cursor(&self) -> bool {
        self.mode().contains(TermMode::APP_CURSOR)
    }

    pub fn full_screen(&self) -> bool {
        self.emulator.alt()
    }

    /// The program that runs has turned on what a program turns on to read lines itself.
    pub fn reads_lines(&self) -> bool {
        self.bracketed_paste() && !self.extra.paste_before
    }

    pub fn bracketed_paste(&self) -> bool {
        self.mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// The program wants to hear about the mouse wheel, in the way that can be typed (SGR).
    pub fn mouse(&self) -> bool {
        self.mode().intersects(TermMode::MOUSE_MODE) && self.mode().contains(TermMode::SGR_MOUSE)
    }

    pub fn title(&self) -> Option<&str> {
        self.extra.title.as_deref()
    }

    /// The rows on the screen, as text with colours and weight (SGR) and nothing else.
    pub fn rows(&self) -> Vec<String> {
        self.each_row(draw::styled)
    }

    /// The rows on the screen whose line goes on in the next one.
    pub fn wraps(&self) -> Vec<u32> {
        let grid = self.emulator.term.grid();
        (0..self.size.rows)
            .filter(|&line| draw::wrapped(draw::row(grid, line.into())))
            .map(u32::from)
            .collect()
    }

    /// The rows on the screen as plain text.
    pub fn text_rows(&self) -> Vec<String> {
        self.each_row(draw::plain)
    }

    /// One of them. Empty where the screen has no such row.
    pub fn text_row(&self, row: u16) -> String {
        let grid = self.emulator.term.grid();
        let there = row < self.size.rows;
        let text = || there.then(|| draw::plain(draw::row(grid, row.into())));
        contained(text).flatten().unwrap_or_default()
    }

    /// The row with the cursor, and before it what the rows above hold of its line.
    pub fn cursor_line(&self) -> (String, String) {
        let grid = self.emulator.term.grid();
        let line = || {
            let at = grid.cursor.point.line.0;
            let above = draw::first(grid, at).max(0)..at;
            let above = above.map(|line| draw::whole(draw::row(grid, line))).collect();
            (above, draw::plain(draw::row(grid, at)))
        };
        contained(line).unwrap_or_default()
    }

    fn each_row(&self, show: fn(&[Cell]) -> String) -> Vec<String> {
        let grid = self.emulator.term.grid();
        let rows =
            || (0..i32::from(self.size.rows)).map(|line| show(draw::row(grid, line))).collect();
        contained(rows).unwrap_or_default()
    }

    /// The rows on the screen as a plugin gets them.
    pub fn plugin_rows(&self) -> Vec<Row> {
        let grid = self.emulator.term.grid();
        let rows = || {
            let rows = 0..i32::from(self.size.rows);
            rows.map(|line| draw::for_plugins(draw::row(grid, line))).collect()
        };
        contained(rows).unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn emulator(&mut self) -> &mut Emulator {
        &mut self.emulator
    }

    /// The program hasn't hidden the cursor.
    pub fn cursor_shown(&self) -> bool {
        self.mode().contains(TermMode::SHOW_CURSOR)
    }

    /// The column after the last character that shows on a screen row.
    pub fn row_end(&self, row: u16) -> u16 {
        draw::used(self.row(row), false) as u16
    }

    /// The column after the last letter of a screen row, whatever ground the blanks behind it have.
    pub fn text_end(&self, row: u16) -> u16 {
        let blank = |cell: &Cell| {
            matches!(cell.c, ' ' | '\t') && !cell.flags.contains(Flags::WIDE_CHAR_SPACER)
        };
        self.row(row).iter().rposition(|cell| !blank(cell)).map_or(0, |last| last as u16 + 1)
    }

    /// How many characters of a screen row are between two columns: as often as an arrow key has
    /// to be pressed to get from one to the other.
    pub fn chars(&self, row: u16, from: u16, to: u16) -> usize {
        let row = self.row(row);
        let to = usize::from(to).min(row.len());
        let from = usize::from(from).min(to);
        row[from..to].iter().filter(|cell| !cell.flags.contains(Flags::WIDE_CHAR_SPACER)).count()
    }

    /// The same between two places of one line that goes over several rows. `blanks`: as many of
    /// them as stand together count as one, as they may be a tab, which is one step.
    pub fn chars_along(&self, from: (u16, u16), to: (u16, u16), blanks: bool) -> usize {
        let (from, to) = (from.min(to), from.max(to));
        let cells = (from.0..=to.0).flat_map(|row| {
            let cells = self.row(row);
            let end = if row == to.0 { usize::from(to.1).min(cells.len()) } else { cells.len() };
            let start = if row == from.0 { usize::from(from.1).min(end) } else { 0 };
            &cells[start..end]
        });
        let half = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
        let mut blank = false;
        let counts = |cell: &&Cell| {
            let after_blank = std::mem::replace(&mut blank, matches!(cell.c, ' ' | '\t'));
            !(blanks && blank && after_blank)
        };
        cells.filter(|cell| !cell.flags.intersects(half)).filter(counts).count()
    }

    /// The place on the screen where a cursor can stand for this one: at the first half of a wide
    /// letter, and not behind the end of the row.
    pub fn place(&self, row: u16, column: u16) -> (u16, u16) {
        let column = column.min(self.text_end(row)).min(self.size.cols.saturating_sub(1));
        let half = self
            .row(row)
            .get(usize::from(column))
            .is_some_and(|cell| cell.flags.contains(Flags::WIDE_CHAR_SPACER));
        (row, column - u16::from(half && column > 0))
    }

    fn row(&self, row: u16) -> &[Cell] {
        draw::row(self.emulator.term.grid(), i32::from(row.min(self.size.rows - 1)))
    }

    /// How many columns the screen has.
    pub fn cols(&self) -> usize {
        self.size.cols.into()
    }

    /// Row and column, from zero.
    pub fn cursor(&self) -> (u16, u16) {
        let point = self.emulator.term.grid().cursor.point;
        (point.line.0.max(0) as u16, point.column.0 as u16)
    }
}

/// The numbers in a sequence's parameters, in order. An empty one is zero.
fn numbers(params: &[u8]) -> impl Iterator<Item = u16> {
    params.split(|&b| b == b';').map(|part| {
        part.iter()
            .filter(|b| b.is_ascii_digit())
            .fold(0u16, |n, &b| n.saturating_mul(10).saturating_add(u16::from(b - b'0')))
    })
}

/// What the cells show, without the spaces.
fn text<'a>(cells: impl Iterator<Item = &'a Cell>) -> String {
    let mut text = String::new();
    for cell in cells {
        draw::glyph(&mut text, cell);
    }
    text.retain(|c| !c.is_whitespace());
    text
}
