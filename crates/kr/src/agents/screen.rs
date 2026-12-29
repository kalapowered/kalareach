// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Any full-screen program: a live copy of its text with its cursor. nano has its own palette.

use crate::hub::Cx;
use crate::term::{Marked, View};
use kr_wire::{Got, Spot, When};

pub struct Screen {}

impl Screen {
    pub fn output(&mut self, _cx: &Cx, _view: &View, _at: u64, _bytes: &[u8], _marks: &[Marked]) {}

    pub async fn say(&mut self, _cx: &Cx, _text: &str, _files: &[String], _when: When) -> Got {
        super::not_now()
    }

    pub async fn run(&mut self, _cx: &Cx, _command: &str, _value: Option<&str>) -> Got {
        super::not_now()
    }

    pub async fn move_cursor(&mut self, _cx: &Cx, _view: &View, _to: Spot) -> Got {
        super::not_now()
    }

    pub async fn scroll(&mut self, _cx: &Cx, _view: &View, _rows: i32) -> Got {
        super::not_now()
    }

    pub async fn full_output(&mut self, _cx: &Cx, _item: &str) -> Got {
        super::not_now()
    }

    pub fn stash(&self) -> Option<Vec<u8>> {
        None
    }
}
