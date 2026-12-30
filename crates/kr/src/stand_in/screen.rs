// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The screen of a program that `kr` stands in front of, in the person's terminal.

use super::sys::{self, Stop, Terminal, Tree};
use super::{LEAVE, Place};
use crate::system;
use crate::term::SCREEN_UNDO;
use std::io;
use std::sync::atomic::{AtomicU32, Ordering};
use tokio::process::{Child, Command};

/// The process that draws now, so that it doesn't stay behind if this one breaks.
static DRAWS: AtomicU32 = AtomicU32::new(0);

/// One screen at a time, which can be ended and started again with other words.
pub struct Screen<'a> {
    place: &'a Place,
    /// The terminal as it was before the first one.
    saved: Terminal,
    now: Option<(Child, Tree)>,
    /// The process that draws. The one that we started may be a script that runs it as a child.
    draws: u32,
}

/// How a screen ended by itself.
pub enum Ended {
    Left(u8),
    /// So it didn't put the terminal back itself.
    Killed(u8),
}

impl<'a> Screen<'a> {
    pub fn new(place: &'a Place) -> Screen<'a> {
        sys::end_on_panic(&DRAWS);
        Screen { place, saved: Terminal::save(), now: None, draws: 0 }
    }

    pub fn start(&mut self, mut command: Command) -> io::Result<()> {
        let child = command.spawn()?;
        let tree = Tree::of(&child);
        self.drawn_by(child.id().unwrap_or_default());
        self.now = Some((child, tree));
        Ok(())
    }

    /// The process that draws has said who it is.
    pub fn drawn_by(&mut self, process: u32) {
        self.draws = process;
        DRAWS.store(process, Ordering::Relaxed);
        if let Some(watch) = &self.place.watch {
            watch.screen(process);
        }
    }

    pub fn runs(&self) -> bool {
        self.now.is_some()
    }

    /// Waits for as long as it runs. Gives nothing if that can't be told.
    pub async fn ended(&mut self) -> Option<Ended> {
        let Some((child, tree)) = &mut self.now else { return std::future::pending().await };
        let started = child.id();
        let status = child.wait().await;
        // On Windows a screen whose script was ended alone would stay on the console, beside the
        // shell.
        if cfg!(windows) && Some(self.draws) != started && system::alive(self.draws) {
            tree.end();
        } else {
            tree.leave();
        }
        self.gone();
        let status = status.ok()?;
        Some(match sys::killed_by(&status) {
            Some(code) => Ended::Killed(code),
            None => Ended::Left(sys::code_of(&status)),
        })
    }

    /// Ends it, and puts the terminal right.
    pub async fn stop(&mut self) {
        self.end().await;
        self.undo();
    }

    /// Ends it because we were told to end, by what may have taken the terminal away.
    pub async fn leave(&mut self, how: &Stop) {
        let ran = self.runs();
        self.end().await;
        if how.restore && ran {
            self.undo();
        }
    }

    /// Undoes what a screen that didn't end by itself left behind in the terminal.
    pub fn undo(&self) {
        self.saved.undo(SCREEN_UNDO);
    }

    async fn end(&mut self) {
        if let Some((child, tree)) = &mut self.now {
            sys::stop(child, self.draws, tree, LEAVE).await;
        }
        self.gone();
    }

    fn gone(&mut self) {
        self.now = None;
        self.drawn_by(0);
    }
}
