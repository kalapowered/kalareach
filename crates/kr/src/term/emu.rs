// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The terminal emulator of Alacritty, without a window: bytes go in, a grid of cells comes out.

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::{Processor, Rgb, Timeout};
use alacritty_terminal::{Grid, Term, term::cell::Cell};
use kr_wire::TermSize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Synchronized output (mode 2026) is for drawing without tearing. Nothing draws here, and what is
/// held back would be missing from a snapshot, so it is never held back.
#[derive(Default)]
struct NoSync;

impl Timeout for NoSync {
    fn set_timeout(&mut self, _: Duration) {}
    fn clear_timeout(&mut self) {}
    fn pending_timeout(&self) -> bool {
        false
    }
}

#[derive(Clone, Default)]
pub struct Events(Arc<Mutex<Vec<Event>>>);

impl EventListener for Events {
    fn send_event(&self, event: Event) {
        let answer = matches!(
            event,
            Event::PtyWrite(_) | Event::ColorRequest(..) | Event::TextAreaSizeRequest(_)
        );
        if answer {
            self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(event);
        }
    }
}

struct Dim(TermSize);

impl Dimensions for Dim {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        usize::from(self.0.rows)
    }
    fn columns(&self) -> usize {
        usize::from(self.0.cols)
    }
}

/// What the emulator can work with, whatever a screen says it has.
pub fn sane(size: TermSize) -> TermSize {
    TermSize { cols: size.cols.clamp(2, 1000), rows: size.rows.clamp(1, 1000) }
}

pub struct Emulator {
    pub term: Term<Events>,
    parser: Processor<NoSync>,
    events: Events,
    /// It gets nothing: what comes would be kept without end.
    muted: bool,
    /// The screen that shows the session draws light text on a dark ground.
    pub dark: bool,
    /// The ground that the last answer named is dark.
    pub told: Option<bool>,
    /// Lines of scrollback that it keeps for this many columns.
    history: fn(u16) -> usize,
}

impl Emulator {
    pub fn new(size: TermSize, history: fn(u16) -> usize) -> Emulator {
        let size = sane(size);
        let events = Events::default();
        let term = Term::new(config(history(size.cols)), &Dim(size), events.clone());
        Emulator {
            term,
            parser: Processor::new(),
            events,
            muted: false,
            dark: false,
            told: None,
            history,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if !self.muted {
            self.parser.advance(&mut self.term, bytes);
        }
    }

    /// Ends the sequence it is in with what it has, and takes nothing more until `unmute`.
    pub fn mute(&mut self) {
        self.feed(b"\x18");
        self.muted = true;
    }

    pub fn unmute(&mut self) {
        self.muted = false;
    }

    pub fn resize(&mut self, size: TermSize) {
        let size = sane(size);
        // Room for scrollback is made before the rows are wrapped again and taken back after, so
        // that no row is dropped which the new width has room for. A shorter screen puts its top
        // rows there before it wraps them.
        let had = (self.history)(self.term.columns() as u16);
        let has = (self.history)(size.cols);
        self.term.set_options(config(has.max(had) + self.term.screen_lines()));
        self.term.resize(Dim(size));
        self.term.set_options(config(has));
    }

    /// What the programs' questions are answered with.
    pub fn answers(&mut self, out: &mut Vec<u8>) {
        let events = std::mem::take(
            &mut *self.events.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        let cell = WindowSize {
            num_lines: self.term.screen_lines() as u16,
            num_cols: self.term.columns() as u16,
            cell_width: 8,
            cell_height: 16,
        };
        for event in events {
            match event {
                Event::PtyWrite(text) => out.extend(text.bytes()),
                Event::ColorRequest(index, answer) => {
                    let set = self.term.colors()[index];
                    let color = set.unwrap_or_else(|| default_color(index, self.dark));
                    if index == GROUND {
                        self.told = Some(kr_vt::dark([color.r, color.g, color.b]));
                    }
                    out.extend(answer(color).bytes());
                }
                Event::TextAreaSizeRequest(answer) => out.extend(answer(cell).bytes()),
                _ => {}
            }
        }
    }

    pub fn alt(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// Looks at the primary screen, also while a full-screen program covers it.
    pub fn with_primary<T>(&mut self, look: impl FnOnce(&Grid<Cell>, TermMode) -> T) -> T {
        if !self.alt() {
            return look(self.term.grid(), *self.term.mode());
        }
        // Swapping twice wipes the other screen, so it is put back.
        let other = self.term.grid().clone();
        self.term.swap_alt();
        let seen = look(self.term.grid(), *self.term.mode());
        self.term.swap_alt();
        *self.term.grid_mut() = other;
        seen
    }
}

/// The kitty keyboard protocol stays with the [`super::View`]: the emulator's own stack of its
/// modes panics when a program pushes more than 4096.
fn config(history: usize) -> Config {
    Config { scrolling_history: history, ..Config::default() }
}

/// The number that the emulator gives the ground.
const GROUND: usize = 257;

/// The colours that a program hears about when no window is there to say its own: those that a
/// phone draws its terminal with.
fn default_color(index: usize, dark: bool) -> Rgb {
    let (text, ground) = if dark { (0xe6eae7, 0x050d11) } else { (0x0e1b22, 0xfdfdfc) };
    const BASE: [u32; 16] = [
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666,
        0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
    ];
    let rgb = |value: u32| Rgb { r: (value >> 16) as u8, g: (value >> 8) as u8, b: value as u8 };
    match index {
        0..16 => rgb(BASE[index]),
        16..232 => {
            let n = index - 16;
            let level = |v: usize| if v == 0 { 0 } else { 55 + 40 * v as u8 };
            Rgb { r: level(n / 36), g: level(n / 6 % 6), b: level(n % 6) }
        }
        232..=255 => {
            let grey = 8 + 10 * (index - 232) as u8;
            Rgb { r: grey, g: grey, b: grey }
        }
        // 256 is the text, 257 the ground, and the cursor and the rest are like the text.
        GROUND => rgb(ground),
        _ => rgb(text),
    }
}
