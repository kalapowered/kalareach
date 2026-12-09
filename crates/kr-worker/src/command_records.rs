//! The command records one session keeps, and what privacy mode does to them.
//!
//! A command record is what the shell's hooks report for one command: the line as the editor
//! accepted it, the directory it ran in, when it started, how long it ran and how it ended. The
//! line is content, and can hold a secret. The session keeps the newest few for the reader that
//! serves its last command. Its foreground line needs only the number of the newest line taken,
//! which the records keep apart from them.
//!
//! # Privacy mode
//!
//! Enabling privacy mode removes every record at once, in the same step as every other
//! subsystem's removal: [`CommandRecordsPrivacy`] is the subsystem the session drives. While
//! privacy mode is on, and while a session cannot say whether it is, no record is kept.
//!
//! A shell reports a command when the editor accepts it and again when it ends, and a report can
//! reach the worker after the person turned privacy mode off. So the worker also notes the moment
//! it resumed keeping records ([`CommandRecords::note_resumed`]), and keeps a command only when
//! the shell stamped its start after that moment, and not later than the worker's own clock. A
//! command accepted under privacy mode, or accepted before it turned on, is never kept, whenever
//! its report arrives, where the clock does not step back. A command that is left out is left out
//! whole: its ending is left out too, whatever the clock says, and the stores that read a block
//! take nothing of it but the status of a failure. The one exception is the ending of a start that
//! was kept, taken while the worker's clock is behind its stamp (limit b below).
//!
//! What is not content goes on. The shell's own counter of prompts is kept for the newest line
//! taken, kept or left out, together with whether its ending came and whether it was left out, so
//! that the foreground read still knows the line the shell runs, and so that a command that failed
//! is queued for the attention store once, with its status and nothing of the line.
//!
//! # Limits
//!
//! The shell stamps a command's start where its editor accepts the line. The worker reads its own
//! clock where it resumes keeping records ([`CommandRecords::note_resumed`]) and where it takes
//! each block ([`CommandRecords::admit`]). Both are the system's wall clock, which gives no order
//! of its own. So:
//!
//! - (a) A private command whose stamp lies after the moment because the clock stepped back
//!   between its stamp and the turn-off is kept only if the worker's clock has passed that stamp
//!   again when its first report is taken. Otherwise it is left out and its line is marked, so
//!   that its ending is left out too. Several such commands can be kept when their first reports
//!   are on their way together.
//! - (b) A report taken while the worker's clock is behind its stamp is left out. That includes
//!   the ending of a start that was kept: the record then has no status, and the description
//!   facts keep the folder of the command with no completion. A failure still reaches the
//!   attention store.
//! - (c) The moment only moves forward, so a moment noted on a clock that ran ahead keeps every
//!   later command out until the clock passes it.
//! - (d) Text typed ahead under privacy mode is left out where the editor accepts it before the
//!   worker has resumed keeping records, and is a command of the time after, kept, where the
//!   editor accepts it later.
//!
//! The span between the turn-off and the worker's resuming is the time the worker takes to apply
//! it. A command the shell accepts in that span is left out.

use std::collections::VecDeque;

use kr_protocol::root::{PromptGeneration, RootCommandBlockParams};
use kr_protocol::scalars::{TimestampMs, U64};

use crate::privacy::{
    Cancelled, Fenced, PrivacyGeneration, PrivacySubsystem, Removed, Unavailable,
};

/// What the records do with one block, decided once by [`CommandRecords::admit`] before any store
/// reads the block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// The block is kept.
    Keep,
    /// The block is left out: no store keeps anything of it but the status of a failure.
    LeaveOut,
}

/// The newest line the records have taken, kept or left out: numbers and marks, nothing of its text
/// or its folder.
///
/// The slot knows one line, and rests on the premise that a shell reports one command at a time
/// and in order, so only the newest line's reports are still to come. A shell whose counter of
/// prompts starts again can bring a new line that looks like the slot's: if the slot's line was
/// left out, that line's start and its end are left out with it, and its failure notice too when
/// the slot's line had ended already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Newest {
    /// The prompt generation the line was accepted at.
    generation: PromptGeneration,
    /// Whether its ending has been taken.
    ended: bool,
    /// Whether the line was left out, or its record was removed.
    left_out: bool,
}

/// A session's command records, oldest first.
#[derive(Debug, Default)]
pub struct CommandRecords {
    /// Bounded: a session that runs for a week must not grow a record of every command it ever
    /// ran in memory. What a reader of this needs is what happened recently, and the durable
    /// record of a command is its own.
    blocks: VecDeque<RootCommandBlockParams>,
    /// The newest line taken, whether or not its record was kept.
    newest: Option<Newest>,
    /// The latest moment this session resumed keeping records, once it has resumed.
    resumed_at: Option<TimestampMs>,
}

impl CommandRecords {
    /// The most records one session keeps.
    const RETAINED: usize = 64;

    /// Notes that this session resumed keeping records at `at`: a command whose start is not after
    /// it is left out.
    ///
    /// It only moves forward. A call with an earlier moment, as a clock that stepped back gives,
    /// changes nothing.
    pub fn note_resumed(&mut self, at: TimestampMs) {
        self.resumed_at = Some(self.resumed_at.map_or(at, |held| held.max(at)));
    }

    /// Returns the moment this session last resumed keeping records, if it has.
    #[must_use]
    pub const fn resumed_at(&self) -> Option<TimestampMs> {
        self.resumed_at
    }

    /// Decides whether the records keep `block`, which the caller reads at `now` by the worker's
    /// clock and `retaining` says may be kept at all.
    ///
    /// A block is left out when records are not kept now, when it belongs to the newest line and
    /// that line was left out, and, once a moment has been noted ([`Self::note_resumed`], which a
    /// turn-off calls and the clear of an unreadable state does not), when its start is not
    /// strictly after that moment or is later than `now`. A start of nought is before every
    /// moment. Before the first moment is noted only the first two decide. The newest line's mark
    /// speaks for that line alone: a block of any other line is judged by the clock, so the first
    /// command after a line that was left out is kept.
    #[must_use]
    pub fn admit(
        &self,
        block: &RootCommandBlockParams,
        retaining: bool,
        now: TimestampMs,
    ) -> Admission {
        if !retaining || self.left_out_by_slot(block.prompt_generation) == Some(true) {
            return Admission::LeaveOut;
        }
        match self.resumed_at {
            Some(resumed_at) if block.started_at_ms <= resumed_at || block.started_at_ms > now => {
                Admission::LeaveOut
            }
            _ => Admission::Keep,
        }
    }

    /// Returns whether the shell's question before a command runs, for the line accepted at
    /// `generation`, is left out: the description facts take nothing of a line this leaves out.
    ///
    /// A question carries no start time, so what the records already know of the line decides:
    /// records are not kept now, or the newest line taken is that line and it was left out. A line
    /// the newest line does not name is one whose start the records have not taken. Before the
    /// session's first turn-off the question is not left out: the description facts drop by
    /// themselves a question about a line that is already gone by. After a turn-off it is left
    /// out, because an unseen line may be one accepted under privacy mode; so a line whose
    /// question comes before its start report loses its program name there. The shipped shells
    /// send the start report first. Where a shell cannot read its working directory as the editor
    /// accepts the line it sends no start report and still asks, and that line has no block of its
    /// own to take a program name.
    #[must_use]
    pub fn leaves_out_resolve(&self, generation: PromptGeneration, retaining: bool) -> bool {
        !retaining
            || match self.left_out_by_slot(generation) {
                Some(left_out) => left_out,
                None => self.resumed_at.is_some(),
            }
    }

    /// Returns what the newest line says of the line accepted at `generation`: nothing when it is
    /// another line, and otherwise whether that line was left out.
    ///
    /// The mark speaks for its own line alone, so the first command after a line that was left out
    /// is not left out with it.
    fn left_out_by_slot(&self, generation: PromptGeneration) -> Option<bool> {
        self.newest
            .filter(|newest| newest.generation == generation)
            .map(|newest| newest.left_out)
    }

    /// Takes one command block as the shell's hook reports it, as `admission` decides.
    ///
    /// `admission` is what [`Self::admit`] answered for this very block, asked once by the one
    /// caller, which hands the same answer to every store before it calls this.
    ///
    /// A block arrives twice for one command: once when it starts, with no status, and once when
    /// it ends. The second replaces the first rather than joining it, so a reader sees one entry
    /// per command. Every block sets the newest line, kept or left out.
    ///
    /// Returns the status of a command that ended with one other than nought and whose ending was
    /// not taken before: the attention store reads it, once, whether or not the block is kept.
    pub fn take(&mut self, block: RootCommandBlockParams, admission: Admission) -> Option<U64> {
        let generation = block.prompt_generation;
        let failed = block.exit_status.0.filter(|status| status.get() != 0);
        let finished = block.finished();
        if admission == Admission::LeaveOut {
            let repeated = self
                .newest
                .is_some_and(|newest| newest.generation == generation && newest.ended);
            self.newest = Some(Newest {
                generation,
                ended: repeated || finished,
                left_out: true,
            });
            return failed.filter(|_| !repeated);
        }
        let held = self
            .blocks
            .iter()
            .position(|held| held.prompt_generation == generation);
        let repeated = held.is_some_and(|index| self.blocks[index].finished());
        if let Some(index) = held {
            self.blocks[index] = block;
        } else {
            if self.blocks.len() == Self::RETAINED {
                self.blocks.pop_front();
            }
            self.blocks.push_back(block);
        }
        self.newest = Some(Newest {
            generation,
            ended: finished,
            left_out: false,
        });
        failed.filter(|_| !repeated)
    }

    /// Returns the record of the command that was accepted last and is kept.
    #[must_use]
    pub fn newest(&self) -> Option<&RootCommandBlockParams> {
        self.blocks.back()
    }

    /// Returns the prompt generation of the newest line taken, whether or not its record was
    /// kept: the line the shell is running, which the foreground read needs and which holds no
    /// content.
    #[must_use]
    pub fn line(&self) -> Option<PromptGeneration> {
        self.newest.map(|newest| newest.generation)
    }

    /// Returns whether the newest line taken was left out, or its record removed: its answers name
    /// no program, for as long as it is the line the shell runs.
    #[must_use]
    pub fn line_left_out(&self) -> bool {
        self.newest.is_some_and(|newest| newest.left_out)
    }

    /// Returns how many records are kept.
    #[must_use]
    pub fn retained(&self) -> u64 {
        self.blocks.len() as u64
    }

    /// Removes every record, and marks the newest line as left out so that its ending is left out
    /// when it arrives.
    fn remove_all(&mut self) -> Removed {
        let mut removed = Removed::default();
        for block in &self.blocks {
            removed.records += 1;
            removed.bytes += (block.command.len() + block.cwd.len()) as u64;
        }
        if let Some(newest) = self.newest.as_mut() {
            newest.left_out = true;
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
        Ok(self.records.remove_all())
    }

    fn outstanding(&self) -> Result<u64, Unavailable> {
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use kr_protocol::ids::SessionId;
    use kr_protocol::root::CwdRevision;
    use kr_protocol::scalars::{DurationMs, Nullable, Uuid};

    use super::*;

    /// A block of the line accepted at `generation`, stamped `started_at`, still running.
    fn block(generation: u64, started_at: u64) -> RootCommandBlockParams {
        RootCommandBlockParams {
            session_id: SessionId::new(Uuid::from_bytes([1; 16])),
            prompt_generation: PromptGeneration::new(generation),
            command: "make".to_owned(),
            started_at_ms: TimestampMs::new(started_at),
            duration_ms: Nullable(None),
            exit_status: Nullable(None),
            cwd: "/work".to_owned(),
            cwd_revision: CwdRevision::new(1),
        }
    }

    /// Whether a start of `started_at` is kept by a record that resumed at 1000, read at `now`.
    fn kept_after_1000(started_at: u64, now: u64) -> bool {
        let mut records = CommandRecords::default();
        records.note_resumed(TimestampMs::new(1000));
        records.admit(&block(1, started_at), true, TimestampMs::new(now)) == Admission::Keep
    }

    #[test]
    fn a_start_is_kept_only_strictly_after_the_moment_and_not_after_the_clock() {
        assert!(
            !kept_after_1000(0, 2000),
            "a start of nought is before every moment"
        );
        assert!(
            !kept_after_1000(999, 2000),
            "a start before the moment is left out"
        );
        assert!(
            !kept_after_1000(1000, 2000),
            "a start at the moment is left out"
        );
        assert!(
            !kept_after_1000(2001, 2000),
            "a start after the clock is left out"
        );
        assert!(
            kept_after_1000(1001, 2000),
            "the first start after the moment is kept"
        );
        assert!(kept_after_1000(2000, 2000), "a start at the clock is kept");
    }

    /// The ending, with `status`, of the command `block` made, stamped as its start was.
    fn ended(started: &RootCommandBlockParams, status: u64) -> RootCommandBlockParams {
        RootCommandBlockParams {
            duration_ms: Nullable(Some(DurationMs::new(1))),
            exit_status: Nullable(Some(U64::new(status))),
            ..started.clone()
        }
    }

    #[test]
    fn an_end_taken_while_the_clock_is_behind_its_stamp_is_left_out_and_the_kept_start_stays() {
        let mut records = CommandRecords::default();
        records.note_resumed(TimestampMs::new(1000));
        // The start is taken with the clock at 2000 and is kept.
        let start = block(7, 1500);
        let admission = records.admit(&start, true, TimestampMs::new(2000));
        assert_eq!(admission, Admission::Keep, "the start is after the moment");
        assert_eq!(records.take(start.clone(), admission), None);

        // The clock stepped back: its end, which carries the start's stamp, is taken at 1400.
        let end = ended(&start, 3);
        let admission = records.admit(&end, true, TimestampMs::new(1400));
        assert_eq!(
            admission,
            Admission::LeaveOut,
            "a report taken while the clock is behind its stamp is left out"
        );
        assert_eq!(
            records.take(end, admission),
            Some(U64::new(3)),
            "the failure still goes to the attention store, once"
        );

        // What is kept is the start alone, with no status, and its line is marked left out.
        assert_eq!(records.retained(), 1);
        let kept = records.newest().expect("the start is kept");
        assert_eq!(kept.exit_status.0, None, "nothing of the end is kept");
        assert_eq!(kept.started_at_ms, TimestampMs::new(1500));
        assert!(records.line_left_out(), "the line is marked");
        assert_eq!(records.line(), Some(PromptGeneration::new(7)));

        // The end taken again, with the clock past the stamp again, stays out by the mark.
        let again = ended(&start, 3);
        let admission = records.admit(&again, true, TimestampMs::new(2500));
        assert_eq!(admission, Admission::LeaveOut, "the mark keeps it out");
        assert_eq!(
            records.take(again, admission),
            None,
            "and it is no second notice"
        );
    }

    #[test]
    fn before_the_first_resuming_the_clock_does_not_decide() {
        let records = CommandRecords::default();
        assert_eq!(
            records.admit(&block(1, 0), true, TimestampMs::new(5)),
            Admission::Keep
        );
        assert_eq!(
            records.admit(&block(1, 50), true, TimestampMs::new(5)),
            Admission::Keep
        );
    }

    #[test]
    fn the_moment_only_moves_forward() {
        let mut records = CommandRecords::default();
        records.note_resumed(TimestampMs::new(1000));
        records.note_resumed(TimestampMs::new(500));
        assert_eq!(records.resumed_at(), Some(TimestampMs::new(1000)));
        assert_eq!(
            records.admit(&block(1, 900), true, TimestampMs::new(2000)),
            Admission::LeaveOut,
            "a start between the two moments is still left out"
        );
        records.note_resumed(TimestampMs::new(1500));
        assert_eq!(records.resumed_at(), Some(TimestampMs::new(1500)));
    }
}
