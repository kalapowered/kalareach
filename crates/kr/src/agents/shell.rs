// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The shell itself: a command and its output for each item, and buttons that start programs.

use crate::hub::Cx;
use crate::term::{Marked, View};
use kr_wire::{Got, When};

#[derive(Default)]
pub struct Shell {}

impl Shell {
    pub fn new() -> Shell {
        Shell {}
    }

    pub fn output(&mut self, _cx: &Cx, _view: &View, _at: u64, _bytes: &[u8], _marks: &[Marked]) {}

    pub async fn say(&mut self, _cx: &Cx, _text: &str, _files: &[String], _when: When) -> Got {
        super::not_now()
    }

    pub async fn run(&mut self, _cx: &Cx, _command: &str, _value: Option<&str>) -> Got {
        super::not_now()
    }

    pub async fn full_output(&mut self, _cx: &Cx, _item: &str) -> Got {
        super::not_now()
    }

    pub fn stash(&self) -> Option<Vec<u8>> {
        None
    }
}
