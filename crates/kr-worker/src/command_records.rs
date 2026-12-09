//! The command records one session keeps, and what privacy mode does to them.
//!
//! A command record is what the shell's hooks report for one command: the line as the editor
//! accepted it, the directory it ran in, when it started, how long it ran and how it ended. The
//! line is content, and can hold a secret. The session keeps the newest few for the readers that
//! serve its last command and its foreground line.
//!
//! # Privacy mode
//!
//! Enabling privacy mode removes every record at once, in the same step as every other
//! subsystem's removal: [`CommandRecordsPrivacy`] is the subsystem the session drives. While
//! privacy mode is on, and while a session cannot say whether it is, no record is kept. A command
//! that was accepted before privacy mode turned on, or under it, is never kept by its ending
//! either: retention starts again from the next command, and a record removed or left out is not
//! rebuilt.
//!
//! What is not content goes on. The shell's own counter of prompts is kept for the newest command
//! taken, so that the foreground read still knows the line the shell runs, and for the newest
//! command left out, so that the ending of that command is known for the one it is. A command that
//! failed is queued for the attention store once, with its status and nothing of the line.

use std::collections::VecDeque;

use kr_protocol::root::{PromptGeneration, RootCommandBlockParams};
use kr_protocol::scalars::U64;

use crate::privacy::{
    Cancelled, Fenced, PrivacyGeneration, PrivacySubsystem, Removed, Unavailable,
};

/// The newest command whose record was left out.
///
/// The prompt generation is the shell's counter of prompts and holds no content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Withheld {
    /// The prompt generation the command was accepted at.
    generation: PromptGeneration,
    /// Whether its ending has been taken.
    ended: bool,
}

/// A session's command records, oldest first.
#[derive(Debug, Default)]
pub struct CommandRecords {
    /// Bounded: a session that runs for a week must not grow a record of every command it ever
    /// ran in memory. What a reader of this needs is what happened recently, and the durable
    /// record of a command is its own.
    blocks: VecDeque<RootCommandBlockParams>,
    /// The newest command that was removed or left out, so that its own ending is not kept.
    withheld: Option<Withheld>,
    /// The prompt generation of the newest command taken, kept or not: a number of the shell's own
    /// counter, with no text and no folder, so that the line the shell runs is known while records
    /// are not kept.
    line: Option<PromptGeneration>,
}

impl CommandRecords {
    /// The most records one session keeps.
    const RETAINED: usize = 64;

    /// Takes one command block as the shell's hook reports it, and keeps it when `retaining`.
    ///
    /// A block arrives twice for one command: once when it starts, with no status, and once when
    /// it ends. The second replaces the first rather than joining it, so a reader sees one entry
    /// per command. A block of a command that was left out or removed is left out as well, whether
    /// or not records are kept now.
    ///
    /// Returns the status of a command that ended with one other than nought and whose ending was
    /// not taken before: the attention store reads it, once, whether or not the block is kept.
    pub fn take(&mut self, block: RootCommandBlockParams, retaining: bool) -> Option<U64> {
        let generation = block.prompt_generation;
        let failed = block.exit_status.0.filter(|status| status.get() != 0);
        let of_withheld = self
            .withheld
            .filter(|withheld| withheld.generation == generation);
        if self.leaves_out(generation, retaining) {
            if of_withheld.is_none() {
                self.line = Some(generation);
            }
            let repeated = of_withheld.is_some_and(|withheld| withheld.ended);
            self.withheld = Some(Withheld {
                generation,
                ended: repeated || block.finished(),
            });
            return failed.filter(|_| !repeated);
        }
        // A command that is kept: the one that was left out is over.
        self.withheld = None;
        let held = self
            .blocks
            .iter()
            .position(|held| held.prompt_generation == generation);
        if let Some(index) = held {
            let repeated = self.blocks[index].finished();
            self.blocks[index] = block;
            return failed.filter(|_| !repeated);
        }
        if self.blocks.len() == Self::RETAINED {
            self.blocks.pop_front();
        }
        self.blocks.push_back(block);
        self.line = Some(generation);
        failed
    }

    /// Returns whether the command accepted at `generation` is left out: records are not kept now,
    /// or it is the command that was left out last.
    ///
    /// What a command that is left out reports goes to no other store either, so the caller asks
    /// this before it hands a report to one.
    #[must_use]
    pub fn leaves_out(&self, generation: PromptGeneration, retaining: bool) -> bool {
        !retaining
            || self
                .withheld
                .is_some_and(|withheld| withheld.generation == generation)
    }

    /// Returns the record of the command that was accepted last.
    #[must_use]
    pub fn newest(&self) -> Option<&RootCommandBlockParams> {
        self.blocks.back()
    }

    /// Returns the prompt generation of the newest command taken, whether or not its record was
    /// kept: the line the shell is running, which the foreground read needs and which holds no
    /// content.
    #[must_use]
    pub const fn line(&self) -> Option<PromptGeneration> {
        self.line
    }

    /// Returns how many records are kept.
    #[must_use]
    pub fn retained(&self) -> u64 {
        self.blocks.len() as u64
    }

    /// Removes every record, and remembers the newest one's command so that its ending is left
    /// out when it arrives.
    fn remove(&mut self) -> Removed {
        let mut removed = Removed::default();
        for block in &self.blocks {
            removed.records += 1;
            removed.bytes += (block.command.len() + block.cwd.len()) as u64;
        }
        if let Some(newest) = self.blocks.back() {
            self.withheld = Some(Withheld {
                generation: newest.prompt_generation,
                ended: newest.finished(),
            });
        }
        self.blocks.clear();
        removed
    }
}

/// The privacy subsystem of a session's command records.
#[derive(Debug)]
pub struct CommandRecordsPrivacy<'a> {
    records: &'a mut CommandRecords,
}

impl<'a> CommandRecordsPrivacy<'a> {
    /// Builds the subsystem over one session's records.
    #[must_use]
    pub fn over(records: &'a mut CommandRecords) -> Self {
        Self { records }
    }
}

impl PrivacySubsystem for CommandRecordsPrivacy<'_> {
    fn name(&self) -> &'static str {
        "command_records"
    }

    fn fence(&mut self, _generation: PrivacyGeneration) -> Result<Fenced, Unavailable> {
        // The session keeps no record once privacy mode is on, so the capture is stopped before
        // this step runs; what is held from before is removed below.
        Ok(Fenced {
            queues: 1,
            items: 0,
        })
    }

    fn cancel_undispatched(
        &mut self,
        _generation: PrivacyGeneration,
    ) -> Result<Cancelled, Unavailable> {
        Ok(Cancelled::default())
    }

    fn remove_retained(&mut self, _generation: PrivacyGeneration) -> Result<Removed, Unavailable> {
        Ok(self.records.remove())
    }

    fn outstanding(&self) -> Result<u64, Unavailable> {
        Ok(0)
    }
}
