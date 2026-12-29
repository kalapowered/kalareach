// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Claude Code, through its own hooks and transcript.

use crate::hub::{Cx, Hook};
use crate::term::{Marked, View};
use kr_wire::{Got, When};

pub struct Claude {}

impl Claude {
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

    pub async fn hook(&mut self, _cx: &Cx, _hook: Hook) {}

    pub fn stash(&self) -> Option<Vec<u8>> {
        None
    }
}
