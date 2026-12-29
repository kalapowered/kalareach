// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Escape sequences that make an empty terminal of the same size look and behave like this one.

use super::draw::{self, Pen};
use super::emu::{Emulator, kitty_flags};
use super::view::Extra;
use alacritty_terminal::Grid;
use alacritty_terminal::grid::{Cursor, Dimensions};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{CharsetIndex, StandardCharset};
use std::fmt::Write;

/// An operating system command that only [`super::View`] reads: what a main process that starts
/// again can't see on the screen. Terminals ignore numbers that they don't know.
pub const STATE: &str = "7717";

/// `lines` is how much of the scrollback to draw at most.
pub fn draw(emulator: &mut Emulator, extra: &Extra, lines: usize) -> Vec<u8> {
    let mut out = String::new();
    colors(emulator, &mut out);
    if let Some(title) = &extra.title {
        let _ = write!(out, "\x1b]2;{title}\x07");
    }
    let alt = emulator.alt();
    emulator.with_primary(|grid, mode| {
        if !alt {
            saved(grid, &mut out);
        }
        history(grid, lines, &mut out);
        if alt {
            // What the program goes back to when it leaves: the cursor and the keyboard.
            place(grid, &mut out, 0);
            charsets(&grid.cursor, &mut out);
            keyboard(mode, &extra.keys[0], &mut out);
            out.push_str("\x1b[?1049h");
            // The other screen starts with the pen of this one, also for its empty cells.
            // Its cells are written as they look, so no character set may change them.
            out.push_str("\x1b[0m\x1b]8;;\x1b\\\x1b[2J");
            plain_charsets(&mut out);
        }
    });
    let mode = *emulator.term.mode();
    let grid = emulator.term.grid();
    if alt {
        saved(grid, &mut out);
        screen(grid, &mut out);
    }
    let origin = mode.contains(TermMode::ORIGIN);
    let top = extra.region.map_or(0, |(top, _)| i32::from(top) - 1);
    if let Some((top, bottom)) = extra.region {
        let _ = write!(out, "\x1b[{top};{bottom}r");
    }
    if origin {
        out.push_str("\x1b[?6h");
    }
    place(grid, &mut out, if origin { top } else { 0 });
    charsets(&grid.cursor, &mut out);
    if extra.shifted {
        out.push('\x0e');
    }
    modes(mode, extra, &mut out);
    keyboard(mode, &extra.keys[usize::from(alt)], &mut out);
    let _ = write!(out, "\x1b]{STATE}");
    if let Some(aid) = &extra.aid {
        let _ = write!(out, ";aid={aid}");
    }
    if extra.running {
        out.push_str(";running");
    }
    out.push('\x07');
    out.into_bytes()
}

fn colors(emulator: &Emulator, out: &mut String) {
    let colors = emulator.term.colors();
    for index in 0..259 {
        let Some(c) = colors[index] else { continue };
        let command = match index {
            0..256 => format!("4;{index}"),
            _ => format!("{}", index - 246),
        };
        let _ = write!(out, "\x1b]{command};rgb:{:02x}/{:02x}/{:02x}\x07", c.r, c.g, c.b);
    }
}

/// The scrollback and the screen, written as they were so that wrapped rows stay wrapped.
fn history(grid: &Grid<Cell>, lines: usize, out: &mut String) {
    let top = -(grid.history_size().min(lines) as i32);
    let mut last = grid.screen_lines() as i32 - 1;
    // Without scrollback nothing has to be pushed off the top, so empty rows at the end are left out,
    // but not the one that a wrapped row goes on in.
    while top == 0
        && last > 0
        && draw::used(draw::row(grid, last), true) == 0
        && !draw::wrapped(draw::row(grid, last - 1))
    {
        last -= 1;
    }
    let mut pen = Pen::default();
    // This row scrolled in while a background was set, which filled all of it.
    let mut filled = false;
    for line in top..=last {
        let row = draw::row(grid, line);
        let wraps = draw::wrapped(row) && line < last;
        let used = draw::used(row, true);
        let end = if wraps {
            // A wide character that didn't fit leaves a gap, and wraps by itself again. The gap
            // takes its looks, so only when they are the same.
            let next = &draw::row(grid, line + 1)[0];
            let gap = row.last().filter(|c| c.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER));
            let moves = gap.is_some_and(|gap| {
                next.flags.contains(Flags::WIDE_CHAR) && Pen::of(gap) == Pen::of(next)
            });
            row.len() - usize::from(moves)
        } else {
            used
        };
        draw::cells(out, row, end, &mut pen, true);
        if filled && used < row.len() {
            pen.end(out, true);
            // Clears the rest of the row. The cursor of an empty row is still at its start.
            out.push_str("\x1b[K");
        }
        filled = false;
        if wraps {
            let next = draw::row(grid, line + 1);
            if draw::used(next, true) == 0 {
                // Nothing would follow to make it wrap.
                pen.end(out, true);
                out.push_str(" \r");
            } else {
                // The wrap happens in the looks of the first cell of the next row.
                filled = Pen::of(&next[0]).has_background();
            }
        } else if line < last {
            pen.end(out, true);
            out.push_str("\r\n");
        }
    }
    pen.end(out, true);
}

/// A full-screen program's screen, row by row. It never scrolls and never reflows.
fn screen(grid: &Grid<Cell>, out: &mut String) {
    for line in 0..grid.screen_lines() as i32 {
        let row = draw::row(grid, line);
        let used = draw::used(row, true);
        if used == 0 {
            continue;
        }
        let _ = write!(out, "\x1b[{};1H", line + 1);
        let mut pen = Pen::default();
        draw::cells(out, row, used, &mut pen, true);
        pen.end(out, true);
    }
}

/// Puts the cursor where it is, with the pen that it has. `top` is the row that positions count from.
fn place(grid: &Grid<Cell>, out: &mut String, top: i32) {
    at(grid, &grid.cursor, out, top);
}

fn at(grid: &Grid<Cell>, cursor: &Cursor<Cell>, out: &mut String, top: i32) {
    let line = cursor.point.line.0;
    let mut column = cursor.point.column.0;
    let mut pen = Pen::default();
    if cursor.input_needs_wrap {
        // Printing the last cell again leaves the cursor waiting to wrap, as it was.
        let row = draw::row(grid, line);
        if row[column].flags.contains(Flags::WIDE_CHAR_SPACER) && column > 0 {
            column -= 1;
        }
        let _ = write!(out, "\x1b[{};{}H", line - top + 1, column + 1);
        draw::one(out, row, column, &mut pen, true);
    } else {
        let _ = write!(out, "\x1b[{};{}H", line - top + 1, column + 1);
    }
    pen.change(out, Pen::of(&cursor.template), true);
}

/// What `ESC 7` kept, so that `ESC 8` still finds it. It goes before anything is drawn, because
/// leaving the cursor waiting to wrap takes printing a space.
fn saved(grid: &Grid<Cell>, out: &mut String) {
    let saved = &grid.saved_cursor;
    if *saved == Cursor::default() {
        return;
    }
    let line = saved.point.line.0.clamp(0, grid.screen_lines() as i32 - 1);
    let column = saved.point.column.0.min(grid.columns() - 1);
    let _ = write!(out, "\x1b[{};{}H", line + 1, column + 1);
    if saved.input_needs_wrap {
        out.push(' ');
    }
    Pen::default().change(out, Pen::of(&saved.template), true);
    charsets(saved, out);
    out.push_str("\x1b7");
    Pen::of(&saved.template).end(out, true);
    plain_charsets(out);
    out.push_str("\x1b[H");
}

fn plain_charsets(out: &mut String) {
    for (_, open) in CHARSETS {
        let _ = write!(out, "\x1b{open}B");
    }
}

const CHARSETS: [(CharsetIndex, char); 4] = [
    (CharsetIndex::G0, '('),
    (CharsetIndex::G1, ')'),
    (CharsetIndex::G2, '*'),
    (CharsetIndex::G3, '+'),
];

fn charsets(cursor: &Cursor<Cell>, out: &mut String) {
    for (index, open) in CHARSETS {
        if cursor.charsets[index] == StandardCharset::SpecialCharacterAndLineDrawing {
            let _ = write!(out, "\x1b{open}0");
        }
    }
}

fn modes(mode: TermMode, extra: &Extra, out: &mut String) {
    // Each with what it is when nothing was said.
    let private = [
        (TermMode::SHOW_CURSOR, 25, true),
        (TermMode::APP_CURSOR, 1, false),
        (TermMode::BRACKETED_PASTE, 2004, false),
        (TermMode::MOUSE_REPORT_CLICK, 1000, false),
        (TermMode::MOUSE_DRAG, 1002, false),
        (TermMode::MOUSE_MOTION, 1003, false),
        (TermMode::UTF8_MOUSE, 1005, false),
        (TermMode::SGR_MOUSE, 1006, false),
        (TermMode::FOCUS_IN_OUT, 1004, false),
        (TermMode::ALTERNATE_SCROLL, 1007, true),
        (TermMode::LINE_WRAP, 7, true),
    ];
    for (flag, number, usual) in private {
        let on = mode.contains(flag);
        if on != usual {
            let _ = write!(out, "\x1b[?{number}{}", if on { 'h' } else { 'l' });
        }
    }
    for number in &extra.modes {
        let _ = write!(out, "\x1b[?{number}h");
    }
    if mode.contains(TermMode::APP_KEYPAD) {
        out.push_str("\x1b=");
    }
    if mode.contains(TermMode::INSERT) {
        out.push_str("\x1b[4h");
    }
    if mode.contains(TermMode::LINE_FEED_NEW_LINE) {
        out.push_str("\x1b[20h");
    }
    if let Some(shape) = extra.cursor_shape {
        let _ = write!(out, "\x1b[{shape} q");
    }
    if let Some(level) = extra.other_keys {
        let _ = write!(out, "\x1b[>4;{level}m");
    }
}

/// The kitty keyboard protocol keeps a stack of these for each screen.
fn keyboard(mode: TermMode, stack: &[u16], out: &mut String) {
    for flags in stack {
        let _ = write!(out, "\x1b[>{flags}u");
    }
    // Set without pushing.
    let flags = kitty_flags(mode);
    if u16::from(flags) != stack.last().copied().unwrap_or(0) {
        let _ = write!(out, "\x1b[={flags};1u");
    }
}
