// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The terminal emulator of Alacritty, without a window: bytes go in, a grid of cells comes out.

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::{
    Handler, KeyboardModes, KeyboardModesApplyBehavior, Processor, Rgb, Timeout,
};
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
    /// Lines of scrollback that it keeps for this many columns.
    history: fn(u16) -> usize,
}

impl Emulator {
    pub fn new(size: TermSize, history: fn(u16) -> usize) -> Emulator {
        let size = sane(size);
        let events = Events::default();
        let term = Term::new(config(history(size.cols)), &Dim(size), events.clone());
        Emulator { term, parser: Processor::new(), events, history }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    pub fn resize(&mut self, size: TermSize) {
        let size = sane(size);
        self.term.set_options(config((self.history)(size.cols)));
        self.term.resize(Dim(size));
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
                    let color = self.term.colors()[index].unwrap_or_else(|| default_color(index));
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
        // Swapping twice wipes the other screen and the keyboard mode, so both are put back.
        let other = self.term.grid().clone();
        let keys = *self.term.mode() & TermMode::KITTY_KEYBOARD_PROTOCOL;
        self.term.swap_alt();
        let seen = look(self.term.grid(), *self.term.mode());
        self.term.swap_alt();
        *self.term.grid_mut() = other;
        Handler::set_keyboard_mode(
            &mut self.term,
            KeyboardModes::from_bits_truncate(kitty_flags(keys)),
            KeyboardModesApplyBehavior::Replace,
        );
        seen
    }
}

/// The kitty keyboard protocol's number for the flags in a mode.
pub fn kitty_flags(mode: TermMode) -> u8 {
    [
        TermMode::DISAMBIGUATE_ESC_CODES,
        TermMode::REPORT_EVENT_TYPES,
        TermMode::REPORT_ALTERNATE_KEYS,
        TermMode::REPORT_ALL_KEYS_AS_ESC,
        TermMode::REPORT_ASSOCIATED_TEXT,
    ]
    .iter()
    .enumerate()
    .filter(|(_, flag)| mode.contains(**flag))
    .map(|(bit, _)| 1 << bit)
    .sum()
}

fn config(history: usize) -> Config {
    Config { scrolling_history: history, kitty_keyboard: true, ..Config::default() }
}

/// The colours that a program hears about when no screen can say its own: a dark one.
fn default_color(index: usize) -> Rgb {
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
        // Text and cursor are light, the background (257) is dark.
        256 => rgb(0xd4d4d4),
        257 => rgb(0x1e1e1e),
        _ => rgb(0xd4d4d4),
    }
}
