// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Cells of the emulator's grid as text with SGR, and nothing else except hyperlinks where asked.

use alacritty_terminal::index::Line;
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};
use alacritty_terminal::vte::ansi::{Color, NamedColor};
use alacritty_terminal::{Grid, grid::Dimensions};
use kr_plugin_api::Row;
use std::fmt::Write;

/// The flags that a person sees.
const LOOKS: Flags = Flags::BOLD
    .union(Flags::DIM)
    .union(Flags::ITALIC)
    .union(Flags::INVERSE)
    .union(Flags::HIDDEN)
    .union(Flags::STRIKEOUT)
    .union(Flags::ALL_UNDERLINES);

/// What the next printed cell looks like.
#[derive(Clone, PartialEq, Eq)]
pub struct Pen {
    flags: Flags,
    fg: Color,
    bg: Color,
    underline: Option<Color>,
    link: Option<Hyperlink>,
}

impl Default for Pen {
    fn default() -> Pen {
        Pen::of(&Cell::default())
    }
}

impl Pen {
    pub fn of(cell: &Cell) -> Pen {
        Pen {
            flags: cell.flags & LOOKS,
            fg: cell.fg,
            bg: cell.bg,
            underline: cell.underline_color(),
            link: cell.hyperlink(),
        }
    }

    /// A line that scrolls in takes this background.
    pub fn has_background(&self) -> bool {
        self.bg != Color::Named(NamedColor::Background)
    }

    /// Writes what changes from `self` to `next`, and becomes it.
    pub fn change(&mut self, out: &mut String, next: Pen, links: bool) {
        if links && next.link != self.link {
            match &next.link {
                Some(link) => {
                    let _ = write!(out, "\x1b]8;id={};{}\x1b\\", link.id(), link.uri());
                }
                None => out.push_str("\x1b]8;;\x1b\\"),
            }
        }
        let same = next.flags == self.flags
            && next.fg == self.fg
            && next.bg == self.bg
            && next.underline == self.underline;
        if !same {
            next.sgr(out);
        }
        *self = next;
    }

    /// Back to nothing special.
    pub fn end(&mut self, out: &mut String, links: bool) {
        self.change(out, Pen::default(), links);
    }

    fn sgr(&self, out: &mut String) {
        out.push_str("\x1b[0");
        let looks = [
            (Flags::BOLD, ";1"),
            (Flags::DIM, ";2"),
            (Flags::ITALIC, ";3"),
            (Flags::UNDERLINE, ";4"),
            (Flags::DOUBLE_UNDERLINE, ";4:2"),
            (Flags::UNDERCURL, ";4:3"),
            (Flags::DOTTED_UNDERLINE, ";4:4"),
            (Flags::DASHED_UNDERLINE, ";4:5"),
            (Flags::INVERSE, ";7"),
            (Flags::HIDDEN, ";8"),
            (Flags::STRIKEOUT, ";9"),
        ];
        for (flag, code) in looks {
            if self.flags.contains(flag) {
                out.push_str(code);
            }
        }
        color(out, 30, self.fg);
        color(out, 40, self.bg);
        match self.underline {
            Some(Color::Spec(c)) => {
                let _ = write!(out, ";58:2::{}:{}:{}", c.r, c.g, c.b);
            }
            Some(Color::Indexed(i)) => {
                let _ = write!(out, ";58:5:{i}");
            }
            _ => {}
        }
        out.push('m');
    }
}

/// `base` is 30 for the text and 40 for what is behind it.
fn color(out: &mut String, base: u16, color: Color) {
    let _ = match color {
        Color::Named(name) => {
            let n = name as u16;
            let dim = NamedColor::DimBlack as u16;
            match n {
                0..8 => write!(out, ";{}", base + n),
                8..16 => write!(out, ";{}", base + 60 + n - 8),
                _ if (dim..dim + 8).contains(&n) => write!(out, ";{}", base + n - dim),
                // The default colour, which `0` has set.
                _ => Ok(()),
            }
        }
        Color::Indexed(i) => write!(out, ";{};5;{i}", base + 8),
        Color::Spec(c) => write!(out, ";{};2;{};{};{}", base + 8, c.r, c.g, c.b),
    };
}

/// Nothing shows in this cell. `exact`: and the emulator takes it for empty, which tells how many
/// rows a later clear of the screen moves into the scrollback.
fn blank(cell: &Cell, exact: bool) -> bool {
    matches!(cell.c, ' ' | '\t')
        && cell.bg == Color::Named(NamedColor::Background)
        && !cell.flags.intersects(
            Flags::INVERSE
                .union(Flags::ALL_UNDERLINES)
                .union(Flags::STRIKEOUT)
                .union(Flags::WIDE_CHAR_SPACER),
        )
        && cell.zerowidth().is_none_or(<[char]>::is_empty)
        && !(exact
            && (cell.hyperlink().is_some() || cell.fg != Color::Named(NamedColor::Foreground)))
}

/// How many cells of a row have something to show.
pub fn used(row: &[Cell], exact: bool) -> usize {
    row.iter().rposition(|cell| !blank(cell, exact)).map_or(0, |last| last + 1)
}

/// The row goes on in the next one.
pub fn wrapped(row: &[Cell]) -> bool {
    row.last().is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE))
}

pub fn row(grid: &Grid<Cell>, line: i32) -> &[Cell] {
    &grid[Line(line)][..]
}

/// The first of the rows that are one line with this one.
pub fn first(grid: &Grid<Cell>, mut line: i32) -> i32 {
    let top = -(grid.history_size() as i32);
    while line > top && wrapped(row(grid, line - 1)) {
        line -= 1;
    }
    line
}

/// Prints the cells of a row before `end`, changing the pen where their looks change.
pub fn cells(out: &mut String, row: &[Cell], end: usize, pen: &mut Pen, links: bool) {
    let mut at = 0;
    while at < end {
        at += one(out, row, at, pen, links);
    }
}

/// Prints what is in one place of a row, in its own looks, and says how many columns that filled.
pub fn one(out: &mut String, row: &[Cell], at: usize, pen: &mut Pen, links: bool) -> usize {
    pen.change(out, Pen::of(&row[at]), links);
    shown(out, row, at)
}

/// Prints what is in one place of a row and says how many columns that filled. Erasing can leave half
/// of a wide character behind, and that must not move the rest of the row.
fn shown(out: &mut String, row: &[Cell], at: usize) -> usize {
    let cell = &row[at];
    let wide = cell.flags.contains(Flags::WIDE_CHAR);
    if cell.flags.contains(Flags::WIDE_CHAR_SPACER) || (wide && at + 1 == row.len()) {
        out.push(' ');
        return 1;
    }
    glyph(out, cell);
    1 + usize::from(wide)
}

pub fn glyph(out: &mut String, cell: &Cell) {
    // A tab is remembered in the cell where it started, and prints as the space that it looks like.
    out.push(if cell.c == '\t' { ' ' } else { cell.c });
    out.extend(cell.zerowidth().unwrap_or_default());
}

/// A row on its own, with colours and weight.
pub fn styled(row: &[Cell]) -> String {
    let mut out = String::new();
    let mut pen = Pen::default();
    // A row that goes on keeps its blanks, so that its words don't run into the next row's.
    let end = if wrapped(row) { row.len() } else { used(row, false) };
    cells(&mut out, row, end, &mut pen, false);
    pen.end(&mut out, false);
    out
}

/// A row as plain text, one character for each cell it fills.
pub fn plain(row: &[Cell]) -> String {
    before(row, used(row, false))
}

/// The same with the spaces at its end, for a row that goes on in the next one.
pub fn whole(row: &[Cell]) -> String {
    before(row, row.len())
}

fn before(row: &[Cell], end: usize) -> String {
    let mut out = String::new();
    let mut at = 0;
    while at < end {
        at += shown(&mut out, row, at);
    }
    out
}

/// A row as a plugin gets it.
pub fn for_plugins(row: &[Cell]) -> Row {
    let end = used(row, false);
    let letter = |cell: &Cell| cell.c.is_alphanumeric();
    // Behind the last letter that isn't faint, if there are any more.
    let strong = |cell: &Cell| letter(cell) && !cell.flags.contains(Flags::DIM);
    let from = row.iter().rposition(strong).map_or(0, |at| at + 1);
    let faint = row[from..].iter().position(letter).map(|at| (from + at) as u16);
    let wide = row[..end].iter().enumerate();
    let wide = wide.filter(|(_, cell)| cell.flags.contains(Flags::WIDE_CHAR_SPACER));
    let mut links: Vec<(u16, u16, String)> = Vec::new();
    for (at, cell) in (0..).zip(row) {
        let Some(link) = cell.hyperlink() else { continue };
        match links.last_mut() {
            Some((_, to, uri)) if *to == at && uri == link.uri() => *to += 1,
            _ => links.push((at, at + 1, link.uri().to_owned())),
        }
    }
    Row {
        text: plain(row),
        wraps: wrapped(row),
        end: Some(used(row, true)).filter(|used| *used > end).map(|used| used as u16),
        wide: wide.map(|(at, _)| at as u16).collect(),
        faint,
        links,
    }
}

/// The last `most` lines of everything in a grid, as they were written: rows that wrapped are one
/// line. Also says if there was more above. Of the first `above` rows the empty ones don't count,
/// as where a command's output began below them.
pub fn lines(grid: &Grid<Cell>, most: usize, above: usize) -> (Vec<String>, bool) {
    let mut top = -(grid.history_size() as i32);
    let mut last = grid.screen_lines() as i32 - 1;
    while last >= top && used(row(grid, last), false) == 0 {
        last -= 1;
    }
    let start = top + above as i32;
    while top < start && top <= last && used(row(grid, top), false) == 0 {
        top += 1;
    }
    let mut first = last + 1;
    let mut count = 0;
    while first > top && count < most {
        first -= 1;
        if first == top || !wrapped(row(grid, first - 1)) {
            count += 1;
        }
    }
    let mut out = Vec::with_capacity(count);
    let mut line = String::new();
    let mut pen = Pen::default();
    for i in first..=last {
        let row = row(grid, i);
        let end = if wrapped(row) { row.len() } else { used(row, false) };
        let skip =
            row[..end].last().is_some_and(|c| c.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER));
        cells(&mut line, row, end - usize::from(skip), &mut pen, false);
        if !wrapped(row) || i == last {
            pen.end(&mut line, false);
            out.push(std::mem::take(&mut line));
        }
    }
    (out, first > top)
}
