// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The screen as a plugin gets it: a picture with a number, and of each next one the rows that
//! changed. What a plugin says about a picture is looked up here, also when others came after it.

use crate::term::View;
use kr_plugin_api::{Not, Only, Reads, Row, Screen};
use std::collections::{BTreeMap, VecDeque};

/// So many pictures back a plugin can still name the rows of one.
const BEFORE: usize = 100;

#[derive(Default)]
pub struct Picture {
    /// As it is now, with all of its rows.
    now: Screen,
    /// For each of the last pictures the rows that it changed, as they had been.
    before: VecDeque<(u64, BTreeMap<u16, String>)>,
    /// The plugin has none of it.
    unknown: bool,
}

impl Picture {
    /// Whoever sees the next one gets all of it.
    pub fn anew(&mut self) {
        self.unknown = true;
    }

    /// Takes the screen as it is. What is new of it, if anything is.
    pub fn of(&mut self, view: &View, reads: Option<Reads>) -> Option<Screen> {
        let size = view.dimensions();
        let rows: BTreeMap<u16, Row> = (0..).zip(view.plugin_rows()).collect();
        let next = Screen {
            picture: self.now.picture,
            printed: view.offset(),
            cols: size.cols,
            lines: size.rows,
            rows,
            cursor: view.cursor(),
            cursor_shown: view.cursor_shown(),
            full: view.full_screen(),
            app_cursor: view.app_cursor(),
            paste: view.bracketed_paste(),
            mouse: view.mouse(),
            reads,
            title: view.title().unwrap_or_default().to_owned(),
        };
        let unknown = std::mem::take(&mut self.unknown);
        let resized = (next.cols, next.lines) != (self.now.cols, self.now.lines);
        let printed = Screen { printed: next.printed, ..self.now.clone() };
        if !unknown && printed == next {
            // The same picture, and only more behind it.
            let news = next.printed != self.now.printed;
            self.now.printed = next.printed;
            return news.then(|| Screen { rows: BTreeMap::new(), ..next });
        }
        let changed = |(line, row): (&u16, &Row)| self.now.rows.get(line) != Some(row);
        let new = next.rows.iter().filter(|(line, row)| changed((line, row)));
        let new: BTreeMap<u16, Row> = new.map(|(line, row)| (*line, row.clone())).collect();
        let gone = self.now.rows.iter().filter(|(line, row)| next.rows.get(line) != Some(row));
        let old = gone.map(|(line, row)| (*line, row.text.clone())).collect();
        let number = self.now.picture + 1;
        self.before.push_back((number, old));
        if self.before.len() > BEFORE {
            self.before.pop_front();
        }
        self.now = Screen { picture: number, ..next };
        let rows = if unknown || resized { self.now.rows.clone() } else { new };
        Some(Screen { rows, ..self.now.clone() })
    }

    pub fn now(&self) -> &Screen {
        &self.now
    }

    /// What this row said in that picture. None where that is too long ago to know.
    fn row_in(&self, picture: u64, line: u16) -> Option<&str> {
        if picture < self.now.picture.saturating_sub(self.before.len() as u64)
            || picture > self.now.picture
        {
            return None;
        }
        let later = self.before.iter().filter(|(number, _)| *number > picture);
        let old = later.filter_map(|(_, rows)| rows.get(&line)).next();
        old.or_else(|| self.now.rows.get(&line).map(|row| &row.text)).map(String::as_str)
    }

    /// These rows as they were in that picture, and as they are now.
    pub fn rows(&self, picture: u64, lines: &[u16]) -> Option<(Vec<String>, Vec<String>)> {
        let now = lines.iter().map(|line| self.now.rows.get(line));
        let now = now.map(|row| row.map(|row| row.text.clone()).unwrap_or_default()).collect();
        let then = lines.iter().map(|line| self.row_in(picture, *line).map(str::to_owned));
        Some((then.collect::<Option<_>>()?, now))
    }

    /// What isn't as somebody took it to be, if anything isn't.
    pub fn isnt(&self, only: &Only) -> Option<Not> {
        let now = &self.now;
        let says = |line: &u16| now.rows.get(line).map_or("", |row| row.text.as_str());
        let same = only.rows.iter().all(|(line, text)| says(line) == text)
            && only.cursor.is_none_or(|cursor| cursor == now.cursor)
            && only.picture.is_none_or(|picture| picture == now.picture)
            && only.printed.is_none_or(|printed| printed == now.printed);
        if !same {
            return Some(Not::Screen);
        }
        only.reads.is_some_and(|reads| Some(reads) != now.reads).then_some(Not::Reads)
    }

    /// The text of all rows without spaces and in small letters, as words on it are looked for: a
    /// narrow terminal breaks them anywhere.
    pub fn packed(&self) -> String {
        self.now.rows.values().map(|row| pack(&row.text)).collect()
    }
}

pub fn pack(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}
