// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Follows one session's output.

use super::contain::contained;
use super::draw;
use super::emu::{Emulator, sane};
use super::marks::{self, Mark, Marked};
use super::scan::{Found, Scanner, Sequence};
use super::snapshot;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use kr_wire::TermSize;
use std::collections::BTreeSet;

/// Scrollback is at most 5000 lines, and fewer on very wide screens so that a session stays small.
fn history(cols: u16) -> usize {
    (500_000 / usize::from(cols.max(1))).clamp(1000, 5000)
}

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
    /// The session that the local shell's marks name. Marks that name another one come from
    /// somewhere else, such as a shell over ssh.
    pub aid: Option<String>,
    /// Between a command's start and its end.
    pub running: bool,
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
    /// Reading a snapshot of its own, which also says which session this is.
    restoring: bool,
}

impl View {
    pub fn new(size: TermSize, offset: u64) -> View {
        View {
            emulator: Emulator::new(size, history),
            scanner: Scanner::new(offset),
            found: Vec::new(),
            extra: Extra::default(),
            kitty: marks::Kitty::default(),
            replies: Vec::new(),
            size: sane(size),
            restoring: false,
        }
    }

    /// Goes on from a snapshot that an earlier main process left.
    pub fn restore(size: TermSize, offset: u64, snapshot: &[u8]) -> View {
        let mut view = View::new(size, 0);
        view.restoring = true;
        view.output(snapshot);
        view.restoring = false;
        view.replies.clear();
        view.scanner = Scanner::new(offset);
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
        *self = View::new(self.size, offset);
        self.restoring = restoring;
    }

    pub fn dimensions(&self) -> TermSize {
        self.size
    }

    /// What comes next starts at `offset`, because the holder dropped what was before it.
    pub fn skip_to(&mut self, offset: u64) {
        if offset > self.scanner.consumed() {
            // Cancels a sequence that was only half there.
            if contained(|| self.emulator.feed(b"\x18")).is_none() {
                self.start_over(offset);
            }
            self.scanner = Scanner::new(offset);
        }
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
            match what {
                Sequence::Bell => mark(Mark::Bell),
                Sequence::Shift(out) => self.extra.shifted = out,
                Sequence::Apc(apc) => {
                    if let Some(gift) = self.kitty.take(&apc) {
                        mark(Mark::Gave(gift));
                    }
                }
                Sequence::Osc(osc) => self.osc(&osc, &mut mark),
                Sequence::Csi { params, last } => {
                    if self.csi(&params, last) {
                        let end = (at - base) as usize;
                        self.screens(&params, last, bytes, &mut fed, end, &mut mark);
                    }
                    if last == b'u' && matches!(params.first(), Some(b'>' | b'<' | b'=' | b'?')) {
                        // Which screen it is for is only known once the emulator is this far, and
                        // an answer comes after the answers to what was asked before.
                        let end = (at - base) as usize;
                        self.emulator.feed(&bytes[fed..end]);
                        fed = end;
                        self.keys(&params);
                    }
                }
                Sequence::Esc { inner, last: b'c' } if inner.is_empty() => {
                    let end = (at - base) as usize;
                    let was = self.emulator.alt();
                    self.emulator.feed(&bytes[fed..end]);
                    fed = end;
                    self.extra = Extra {
                        aid: self.extra.aid.take(),
                        running: self.extra.running,
                        ..Extra::default()
                    };
                    if was {
                        mark(Mark::FullScreen(false));
                    }
                }
                Sequence::Esc { .. } => {}
            }
        }
        self.found = found;
        self.emulator.feed(&bytes[fed..]);
        self.emulator.answers(&mut self.replies);
        marked
    }

    fn osc(&mut self, osc: &[u8], mark: &mut impl FnMut(Mark)) {
        // A long one can only be a file, which is mostly not text that fits the others.
        let text = if osc.len() < 16 * 1024 { std::str::from_utf8(osc).ok() } else { None };
        if let Some(text) = text {
            if let Some(shell) = marks::shell(text) {
                let ours = match (&self.extra.aid, shell.aid) {
                    (Some(ours), aid) => aid == Some(ours.as_str()),
                    (None, aid) => {
                        self.extra.aid = aid.map(str::to_owned);
                        true
                    }
                };
                if ours {
                    match shell.mark {
                        Mark::Started { .. } => self.extra.running = true,
                        Mark::Ended { .. } | Mark::Prompt => self.extra.running = false,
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
                self.extra.title = (!title.is_empty()).then(|| title.to_owned());
                mark(Mark::Title(title.to_owned()));
                return;
            }
            if let Some(state) = text.strip_prefix(snapshot::STATE) {
                if self.restoring {
                    let aid = state.strip_prefix(";aid=").and_then(|rest| rest.split(';').next());
                    self.extra.aid = aid.map(str::to_owned);
                    self.extra.running = state.ends_with(";running");
                }
                return;
            }
        }
        if let Some(gift) = marks::gift(osc) {
            mark(Mark::Gave(gift));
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
            (first, b'r') if !matches!(first, Some(b'?' | b'>' | b'<' | b'=')) => {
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
            (Some(b'!'), b'p') => {
                self.extra.region = None;
                self.extra.modes.clear();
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
        self.emulator.feed(&bytes[*fed..end]);
        *fed = end;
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
        contained(|| self.drawn()).unwrap_or_else(|| {
            self.start_over(self.scanner.consumed());
            Vec::new()
        })
    }

    fn drawn(&mut self) -> Vec<u8> {
        // A phone takes no more than this at once, so with a lot of colour the oldest lines go.
        let mut lines = history(self.size.cols);
        loop {
            let drawn = snapshot::draw(&mut self.emulator, &self.extra, lines);
            if drawn.len() <= kr_wire::term::MAX - 1024 || lines == 0 {
                return drawn;
            }
            lines /= 2;
        }
    }

    /// What to type back for the queries in the last output (cursor position, colours, device).
    /// The session's task sends it only when no window is there to answer.
    pub fn replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies)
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

    pub fn bracketed_paste(&self) -> bool {
        self.mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// The program wants to hear about the mouse wheel, in the way that can be typed (SGR).
    pub fn mouse(&self) -> bool {
        self.mode().intersects(TermMode::MOUSE_MODE) && self.mode().contains(TermMode::SGR_MOUSE)
    }

    #[cfg(test)]
    pub fn title(&self) -> Option<&str> {
        self.extra.title.as_deref()
    }

    /// The rows on the screen, as text with colours and weight (SGR) and nothing else.
    pub fn rows(&self) -> Vec<String> {
        self.each_row(draw::styled)
    }

    /// The rows on the screen as plain text.
    pub fn text_rows(&self) -> Vec<String> {
        self.each_row(draw::plain)
    }

    fn each_row(&self, show: fn(&[Cell]) -> String) -> Vec<String> {
        let grid = self.emulator.term.grid();
        let rows =
            || (0..i32::from(self.size.rows)).map(|line| show(draw::row(grid, line))).collect();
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

    /// How many characters of a screen row are between two columns: as often as an arrow key has
    /// to be pressed to get from one to the other.
    pub fn chars(&self, row: u16, from: u16, to: u16) -> usize {
        let row = self.row(row);
        let to = usize::from(to).min(row.len());
        let from = usize::from(from).min(to);
        row[from..to].iter().filter(|cell| !cell.flags.contains(Flags::WIDE_CHAR_SPACER)).count()
    }

    fn row(&self, row: u16) -> &[Cell] {
        draw::row(self.emulator.term.grid(), i32::from(row.min(self.size.rows - 1)))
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
