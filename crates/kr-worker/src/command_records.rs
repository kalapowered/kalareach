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
//! # Which command is which
//!
//! A shell reports its commands one at a time and in order, from one registration, and its counter
//! of prompts only goes up. For each command it sends a start, maybe that start again with more
//! text and the same stamp, and at most one end, which carries its start's stamp. The worker gives
//! each command a serial when the command starts, from 1, and never gives one twice.
//!
//! The worker settles first which of three kinds a report is. A report whose line is above every
//! line taken before, kept or left out, begins a new line: it gives up every command that has not
//! ended, and a start that is kept takes the next serial. A report that carries the line and the
//! start stamp of the command that runs belongs to that command: a start replaces its text, an
//! ending completes it, and a report that is left out gives it up. Every other report is about no
//! command that runs here: a later report of a command that was left out, given up or removed, or
//! a report outside the order that the shell reports in. It keeps nothing, completes nothing and
//! gives nothing up. A command that was given up reads `gone` for ever after.
//!
//! No clock orders commands: the time that a shell reports for a command's start tells which
//! command a report is about, with the line, and decides no order, because a shell's clock can step
//! back or repeat. The time is kept and shown. The other use of a clock is the rule above, which
//! decides whether a command is kept. An ending that begins a new line with no start is still the
//! last command that the readers of the session show. Its record has no serial, so it can never be
//! answered as the end of a command that a wait is bound to. Where the worker cannot tell which
//! command is meant, [`CommandRecords::standing`] says `gone`.
//!
//! A report of a new line that is not a kept start takes no serial, and a report about no command
//! that runs here takes none either. When a wait is bound to the serial that the next command
//! would have had, that serial is spent, once, for such a report. The wait reads `gone` from then
//! on, and no command that is kept takes the serial. With no such wait nothing is spent, so
//! the serials hold no count of the commands that were left out while privacy mode was on. A late
//! start that the time boundary leaves out after the turn-off can still be counted, one at a time,
//! by waits bound at rest between such reports.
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

use kr_protocol::ids::CommandWaitId;
use kr_protocol::root::{PromptGeneration, RootCommandBlockParams};
use kr_protocol::scalars::{Nullable, TimestampMs, U64};
use kr_protocol::session_command_result::{CommandResultState, SessionCommandResultResult};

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
/// and in order, so only the newest line's reports are still to come. If the slot's line was left
/// out, that line's start and its end are left out with it, and its failure notice too when the
/// slot's line had ended already. A report of another line that is about no command that runs
/// leaves the slot as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Newest {
    /// The prompt generation the line was accepted at.
    generation: PromptGeneration,
    /// Whether its ending has been taken.
    ended: bool,
    /// Whether the line was left out, or its record was removed.
    left_out: bool,
}

/// Which of three kinds a report is, settled by [`CommandRecords::take`] before it changes anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// The report's line is above every line the records have taken: the shell went on to a new
    /// line.
    NewLine,
    /// The report carries the line and the start stamp of the command that runs, which is the
    /// record at this place.
    OfRunning(usize),
    /// Any other report: it is about no command that runs here, whether it is a later report of a
    /// command that was left out, given up or removed, or a report outside the order that a shell
    /// reports in.
    Other,
}

/// One command's record, and the serial the worker gave the command when it started.
///
/// A record made by an ending whose start the worker never saw has no serial: readers of the
/// session see it, and no wait can read it as the end of its command. A record that was given up
/// keeps its serial, and that serial reads `gone`.
#[derive(Debug)]
struct Record {
    serial: Option<u64>,
    block: RootCommandBlockParams,
    /// Whether the worker gave this command up before its ending came: the shell went on to a later
    /// line, a report of its own line and stamp was left out, or another command started after it.
    /// A record is marked only while its command has not ended, and nothing clears the mark. Every
    /// answer for its serial is `gone`, no ending completes it, and no report that comes
    /// afterwards, whatever its line, brings the command back.
    given_up: bool,
}

/// A session's command records, oldest first.
#[derive(Debug, Default)]
pub struct CommandRecords {
    /// Bounded: a session that runs for a week must not grow a record of every command it ever
    /// ran in memory. What a reader of this needs is what happened recently, and the durable
    /// record of a command is its own.
    blocks: VecDeque<Record>,
    /// The newest line taken, whether or not its record was kept.
    newest: Option<Newest>,
    /// The greatest line the records have taken, kept or left out. A report of a greater line
    /// begins a new line. A report of the line and stamp of the command that runs is in the order
    /// too. Every other report is about no command that runs here. It holds no content, and
    /// privacy mode leaves it as it is.
    furthest: Option<PromptGeneration>,
    /// The latest moment this session resumed keeping records, once it has resumed.
    resumed_at: Option<TimestampMs>,
    /// How many serials the worker has spent: one for each command kept. A report of a new line
    /// that is not a kept start, a report about no command that runs here and a removal spend one
    /// more while a wait is bound to the serial next in line. The next command to start has the
    /// serial after it.
    issued: u64,
    /// What each wait was bound to by its first question, oldest first, and none for a wait that
    /// was answered `gone`. A serial and an identifier are no content, so privacy mode leaves this
    /// as it is: a wait that asks again is told its first binding and never gets a later command.
    /// Only the newest `BOUND_WAITS` are held: the binding of an older wait is dropped.
    bindings: VecDeque<(CommandWaitId, Option<u64>)>,
}

impl CommandRecords {
    /// The most records one session keeps.
    const RETAINED: usize = 64;

    /// The most waits whose binding is remembered. A question that names a serial, from a wait
    /// whose binding was dropped because more than this many others have bound since, or from a
    /// wait that never bound here, is answered from the records alone. A question that names none,
    /// the repeat of a first question whose answer was lost after the binding was dropped, is bound
    /// again as a new wait, to what runs then.
    const BOUND_WAITS: usize = 256;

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
    /// A shell reports a command at its start with no status, again at its start when a
    /// continuation line goes on, and at most once at its end. It reports its commands one at a
    /// time and in order, so each report is one of three kinds, settled first (`Kind`):
    ///
    /// * A report of a line above every line taken before begins a new line. It gives up every
    ///   command that has not ended, and then, if it is kept, a start makes the record of a new
    ///   command with the next serial and an ending is kept for the readers with no serial. A
    ///   report that is left out, and an ending with no start, take no serial.
    /// * A report that carries the line and the start stamp of the command that runs belongs to it:
    ///   a kept start replaces its text, a kept ending completes it, and a report that is left out
    ///   gives it up.
    /// * Every other report is about no command that runs here. It keeps nothing, completes
    ///   nothing and gives nothing up, and no command takes a serial for it.
    ///
    /// A report of a new line that is not a kept start, or that is about no command that runs
    /// here, spends the serial that a wait at rest holds (`Self::spend_when_bound`). Every block
    /// sets the newest line, kept or left out, except a report of another line that is about no
    /// command that runs here.
    ///
    /// Returns the status of a command that ended with one other than nought and whose ending was
    /// not taken before: the attention store reads it, once, whether or not the block is kept.
    pub fn take(&mut self, block: RootCommandBlockParams, admission: Admission) -> Option<U64> {
        let generation = block.prompt_generation;
        let finished = block.finished();
        let kept = admission == Admission::Keep;
        let kind = self.kind_of(&block);
        let failed = block.exit_status.0.filter(|status| status.get() != 0);
        let repeated = self
            .newest
            .is_some_and(|newest| newest.generation == generation && newest.ended);
        let notice = match kind {
            Kind::NewLine => {
                // The shell went on to a new line: no command that has not ended can end as told.
                // The give-up comes before any record is pushed out, so a command that runs is
                // never pushed out while it can still end.
                self.give_up();
                self.furthest = Some(generation);
                if !kept {
                    // The line is above every line taken, so it has not ended before.
                    self.spend_when_bound();
                    failed
                } else if finished {
                    self.spend_when_bound();
                    self.push(None, block);
                    failed
                } else {
                    self.start(block);
                    None
                }
            }
            Kind::OfRunning(index) => {
                if kept {
                    self.blocks[index].block = block;
                    failed
                } else {
                    // A report of the command that runs that is left out, the end of a start that
                    // was kept above all, leaves no ending that could complete it: the worker
                    // gives it up.
                    self.give_up();
                    failed.filter(|_| !repeated)
                }
            }
            Kind::Other => {
                // This report is about no command that runs here, so a wait that was bound to the
                // next serial never reads the next command as its own.
                self.spend_when_bound();
                if kept {
                    // An ending whose command ended before is not noticed again.
                    let ended_before = repeated
                        || self.blocks.iter().any(|held| {
                            held.block.prompt_generation == generation && held.block.finished()
                        });
                    failed.filter(|_| !ended_before)
                } else {
                    failed.filter(|_| !repeated)
                }
            }
        };
        // A report about no command that runs here, of another line than the slot's, changes
        // nothing but the spend: the slot goes on holding the newest line.
        if kind == Kind::Other && self.line() != Some(generation) {
            return notice;
        }
        if kept {
            self.newest = Some(Newest {
                generation,
                ended: finished,
                left_out: false,
            });
            return notice;
        }
        self.newest = Some(Newest {
            generation,
            ended: repeated || finished,
            left_out: true,
        });
        notice
    }

    /// Settles which kind of report `block` is, before anything changes. A line above every line
    /// taken is a new line. A report that carries the line and the start stamp of the command that
    /// runs belongs to that command. Every other report is about no command that runs here. The
    /// stamp says which command a report is about; it decides no order.
    fn kind_of(&self, block: &RootCommandBlockParams) -> Kind {
        if self
            .furthest
            .is_none_or(|furthest| block.prompt_generation > furthest)
        {
            return Kind::NewLine;
        }
        match self.running().and_then(|_| self.newest_serial()) {
            Some(index)
                if self.blocks[index].block.prompt_generation == block.prompt_generation
                    && self.blocks[index].block.started_at_ms == block.started_at_ms =>
            {
                Kind::OfRunning(index)
            }
            _ => Kind::Other,
        }
    }

    /// Makes the record of a command that starts, with the next serial. The caller has given up
    /// every command before it that has not ended.
    fn start(&mut self, block: RootCommandBlockParams) {
        // The add stops at the top value, so a start after 2^64 - 1 serials repeats the top serial:
        // a named limit that no code guards.
        self.issued = self.issued.saturating_add(1);
        self.push(Some(self.issued), block);
    }

    /// Keeps `block` as the newest record, and drops the oldest when the records are full.
    fn push(&mut self, serial: Option<u64>, block: RootCommandBlockParams) {
        if self.blocks.len() == Self::RETAINED {
            self.blocks.pop_front();
        }
        self.blocks.push_back(Record {
            serial,
            block,
            given_up: false,
        });
    }

    /// Gives up every command that has not ended: the mark is permanent. Every place that gives a
    /// command up calls this, and nothing else sets the mark.
    fn give_up(&mut self) {
        for record in &mut self.blocks {
            if !record.block.finished() {
                record.given_up = true;
            }
        }
    }

    /// Returns where the newest record that has a serial stands among the records.
    fn newest_serial(&self) -> Option<usize> {
        self.blocks
            .iter()
            .rposition(|record| record.serial.is_some())
    }

    /// Returns the record of the command that was accepted last and is kept. It returns the last
    /// record's block whatever the mark.
    #[must_use]
    pub fn newest(&self) -> Option<&RootCommandBlockParams> {
        self.blocks.back().map(|record| &record.block)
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

    /// Returns the serial the next command to start will have.
    #[must_use]
    pub const fn next_serial(&self) -> u64 {
        self.issued.saturating_add(1)
    }

    /// Returns whether a wait is bound to the serial the next command to start will have: it was
    /// asked while no command ran, and waits for the next one.
    fn next_is_bound(&self) -> bool {
        let next = self.next_serial();
        self.bindings.iter().any(|(_, bound)| *bound == Some(next))
    }

    /// Spends the serial the next command to start would have, once, where a wait is bound to it:
    /// the wait reads `gone` from then on, and no command takes the serial. `take` spends it for a
    /// report that is left out, that comes outside the order, or that is an ending with no start,
    /// and `remove_all` spends it at a removal.
    fn spend_when_bound(&mut self) {
        if !self.next_is_bound() {
            return;
        }
        self.issued = self.issued.saturating_add(1);
    }

    /// Returns the serial of the command that runs now: the newest record that has one, when it
    /// has not ended and the worker has not given it up. A report for a later line, an ending that
    /// has no start of its own among them, shows that the shell went on, so the command is over and
    /// no ending of it will come. A report of its own line and stamp that was left out, as the
    /// ending of a start is when the worker's clock is behind its stamp, leaves no ending that
    /// could complete it. A report for an earlier line, the late ending of a command that another
    /// followed, changes nothing for the command that runs.
    #[must_use]
    pub fn running(&self) -> Option<u64> {
        let record = &self.blocks[self.newest_serial()?];
        record
            .serial
            .filter(|_| !record.block.finished() && !record.given_up)
    }

    /// Returns whether the newest line taken was left out and has not ended, so that a command runs
    /// of which the worker keeps nothing.
    #[must_use]
    pub fn withheld_runs(&self) -> bool {
        self.newest
            .is_some_and(|newest| newest.left_out && !newest.ended)
    }

    /// Answers one question of the wait `wait`, which `asked` names the serial of, or none for the
    /// question that binds it.
    ///
    /// The first question binds the wait to the command that runs, or to the serial the next
    /// command to start will have, and to nothing when this session is not keeping content or a
    /// command runs of which it keeps nothing. The binding is remembered under the wait's
    /// identifier, and a later question is answered for that binding alone: a question for another
    /// serial is `gone`. A question that names a serial of a wait the worker holds no binding for,
    /// because more than `BOUND_WAITS` others bound after it, or because it never bound here, is
    /// answered from the records alone: a long wait does not end because other waits came.
    /// Every answer is `gone` while `keeping` is false.
    pub fn answer(
        &mut self,
        wait: CommandWaitId,
        asked: Option<u64>,
        keeping: bool,
    ) -> SessionCommandResultResult {
        let known = self
            .bindings
            .iter()
            .find(|(held, _)| *held == wait)
            .map(|(_, bound)| *bound);
        let bound = match known {
            Some(bound) => bound,
            None if asked.is_none() => {
                let bound = (keeping && !self.withheld_runs())
                    .then(|| self.running().unwrap_or_else(|| self.next_serial()));
                if self.bindings.len() == Self::BOUND_WAITS {
                    self.bindings.pop_front();
                }
                self.bindings.push_back((wait, bound));
                bound
            }
            // The serial is the asker's own. This serves a wait whose binding was dropped, which is
            // no reason to end a wait, and an identifier that never bound here: the table holds
            // neither. Both are answered from the records for that serial alone, which is more
            // than a bound wait gets, since no binding limits the serial to the wait's own.
            None => asked,
        };
        match bound {
            Some(serial) if keeping && asked.is_none_or(|asked| asked == serial) => {
                self.standing(serial)
            }
            _ => SessionCommandResultResult::only(CommandResultState::Gone),
        }
    }

    /// Where the command with `serial` stands: `running` while its record is the newest and has
    /// not ended, `ended` with what its record holds, `none_yet` for the serial the next command
    /// will have, and `gone` for every other case: a serial the worker does not hold, a record that
    /// does not say how long the command ran, a start and duration whose sum does not fit, and a
    /// command that the worker gave up before it ended. The worker gives a command up when another
    /// command starts after it, when a report of a new line shows that the shell went on, and when
    /// a report of its own line and stamp is left out. It stays `gone` for ever after, whatever
    /// report comes next.
    #[must_use]
    pub fn standing(&self, serial: u64) -> SessionCommandResultResult {
        use CommandResultState::{Ended, Gone, NoneYet, Running};
        if serial > self.issued {
            return if serial == self.next_serial() {
                SessionCommandResultResult::of(NoneYet, serial)
            } else {
                SessionCommandResultResult::only(Gone)
            };
        }
        let Some(index) = self
            .blocks
            .iter()
            .position(|record| record.serial == Some(serial))
        else {
            return SessionCommandResultResult::only(Gone);
        };
        let record = &self.blocks[index];
        let block = &record.block;
        if !block.finished() {
            return if self.newest_serial() == Some(index) && !record.given_up {
                SessionCommandResultResult::of(Running, serial)
            } else {
                SessionCommandResultResult::only(Gone)
            };
        }
        let (Some(status), Some(duration)) = (block.exit_status.0, block.duration_ms.0) else {
            return SessionCommandResultResult::only(Gone);
        };
        let Some(ended) = block.started_at_ms.get().checked_add(duration.get()) else {
            return SessionCommandResultResult::only(Gone);
        };
        SessionCommandResultResult {
            state: Ended,
            serial: Nullable::some(U64::new(serial)),
            exit_status: Nullable::some(status),
            duration_ms: Nullable::some(duration),
            started_at_ms: Nullable::some(block.started_at_ms),
            ended_at_ms: Nullable::some(TimestampMs::new(ended)),
        }
    }

    /// Removes every record, and marks the newest line as left out so that its ending is left out
    /// when it arrives. A serial given before reads `gone` from then on, and so does the one the
    /// next command to start would have had, when a wait was bound to it: that serial is spent. A
    /// removal spends at most one serial, whatever was typed before it.
    fn remove_all(&mut self) -> Removed {
        let mut removed = Removed::default();
        for record in &self.blocks {
            removed.records += 1;
            removed.bytes += (record.block.command.len() + record.block.cwd.len()) as u64;
        }
        if let Some(newest) = self.newest.as_mut() {
            newest.left_out = true;
        }
        self.blocks.clear();
        self.spend_when_bound();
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
