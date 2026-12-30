// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The line between the two halves of a plugin: the one here, and the one that stands in for the
//! program in the terminal.

use super::Follower;
use crate::plugins::Module;
use crate::{stand_in, system};
use kr_engine::{Asked, Stream};
use kr_plugin_api::Error;
use std::sync::Arc;

/// Windows keeps the stand-in as the parent of the plain program. One of an earlier version doesn't
/// say when that runs, so only the time says that it won't make its line any more, and a start with
/// a virus scan can take a while. Remove this once no terminal can have one of those.
const TRIES: usize = if cfg!(windows) { 3 } else { 1 };

/// What finds the stand-in of this process, if it has one.
pub fn stand_in(module: &Module, program: &system::Program) -> Option<u32> {
    let rules = module.manifest.stand_in.as_ref()?;
    stand_in::of(&rules.command, program)
}

impl Follower {
    pub fn joins(&self, asked: Asked) {
        let (module, pid) = (self.module(), self.process.pid);
        let started = self.process.started;
        let mine = Arc::new(());
        // A line made for one that has given it up would take the place of the next one's.
        let wanted = Arc::downgrade(&mine);
        self.state().joining = Some((asked.id(), mine));
        self.runtime.spawn(async move {
            // The program itself may have come in the place of the stand-in, as the same process.
            let whose = || {
                let program = system::process(pid).filter(|now| now.started == started)?;
                stand_in(&module, &program).filter(|_| wanted.strong_count() > 0)
            };
            let command = module.manifest.stand_in.as_ref().map(|rules| rules.command.as_str());
            for _ in 0..TRIES {
                if let (Some(command), Some(group)) = (command, whose())
                    && let Some((reads, writes)) =
                        stand_in::join(command, group, || whose() == Some(group)).await
                {
                    return asked.stream(Stream::new(Box::new(reads), Some(Box::new(writes))));
                }
            }
            let there = |group| command.is_some_and(|name| stand_in::socket(name, group).exists());
            match whose() {
                // One of an earlier version, which has the plain program running and no line any more.
                Some(group) if cfg!(windows) && !there(group) => {
                    asked.failed(Error::Gone, "nothing stands in for this program any more");
                }
                Some(_) => asked.failed(Error::Failed, "the one in the terminal doesn't answer"),
                // Its follower hears of the end by itself, and no plain program runs.
                None if !system::alive(pid) => asked.failed(Error::Failed, "it has ended"),
                None => asked.failed(Error::Gone, "nothing stands in for this program"),
            }
        });
    }
}
