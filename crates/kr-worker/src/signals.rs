//! What the worker holds of the agents that tell it, through their hooks, that they work, wait or
//! are done.
//!
//! A signal is a hint from a program of the session. It is never proof that a permission prompt
//! exists and it carries no text of the caller: only the agent's state and two opaque digests, the
//! conversation's (`source`) and, for a wait, the one wait's (`key`). This module decides two
//! things and keeps one record.
//!
//! * **Who counts** ([`counts`]). A signal changes a record only when the process that started the
//!   hook, through at most one shell, is the session's foreground program or a direct child of it.
//!   The caller's place in the session is decided before, from the kernel, by the same checks that
//!   bind a question's source; this is the narrower test that comes after it.
//! * **What a signal does to a record** ([`Signals::apply`]). A record is kept for the foreground
//!   program and the conversation. Waits are counted for each key: a `blocked` signal adds one, a
//!   `clear` takes one away, so two identical parallel waits need two clears, and a turn-level
//!   signal (`working`, `done`, `idle`) clears the waits of its own conversation and no other.
//! * **The journal** gets one [`AgentSignalNotice`] for each change that the attention store and
//!   the daemon's sleep rule read: the time of the row is the time of the change. A renewal of the
//!   working state is journaled at most once a minute, so a busy agent writes one row a minute.
//! * **The end of a record** is the first of: the program leaving the foreground, the program
//!   ending, and 24 hours ([`Signals::sweep`]).

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::scalars::{Digest256, Nullable};
use kr_protocol::signal::{
    AgentSignalChange, AgentSignalNotice, AgentSignalState, SignalAgent, TYPED_WINDOW_MS,
};

/// How long a record lives at the most, from its first signal.
pub const RECORD_LIFE_MS: u64 = 24 * 60 * 60 * 1_000;

/// How long a renewal of the working state waits before it is journaled again.
pub const RENEWAL_JOURNAL_MS: u64 = 60 * 1_000;

/// The product a program's name belongs to, in the host's own table, and none for a name the table
/// does not know. A raw name never reaches a person: only a product in this table does.
#[must_use]
pub fn product_of(program: &str) -> Option<SignalAgent> {
    match program {
        "claude" | "claude-code" => Some(SignalAgent::ClaudeCode),
        "codex" => Some(SignalAgent::Codex),
        _ => None,
    }
}

/// What the held records say the session's application is doing, which the session's rows show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evidence {
    /// An agent works and none of its waits stands.
    Working,
    /// At least one wait of an agent stands. This wins over working.
    Blocked,
}

/// What a signal is, to one record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Working,
    Done,
}

#[derive(Debug)]
struct Record {
    product: Option<SignalAgent>,
    phase: Phase,
    waits: BTreeMap<Digest256, u32>,
    began_ms: u64,
    journaled_ms: u64,
    /// Whether local input has reached the session since the wait that stands now began.
    attended: bool,
}

/// How many records a session holds at once. A program in the session that invents conversations
/// cannot make the worker hold more than this.
pub const MAX_RECORDS: usize = 16;

/// How many distinct waits one record counts at once.
pub const MAX_WAITS: usize = 64;

/// What the worker read of the session when it recorded a change: facts of its own, never a word
/// of the caller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// A terminal attachment that can give input was open.
    pub terminal: bool,
    /// Local input reached the session within [`TYPED_WINDOW_MS`].
    pub typed: bool,
}

/// A record's identity: the foreground program and the conversation.
type RecordKey = (ProcessStartIdentity, Digest256);

/// The records of one session.
#[derive(Debug, Default)]
pub struct Signals {
    records: Mutex<BTreeMap<RecordKey, Record>>,
}

/// One admitted signal.
#[derive(Clone, Copy, Debug)]
pub struct Signal<'a> {
    /// The foreground program the signal counted under.
    pub process: &'a ProcessStartIdentity,
    /// The product the program's name belongs to, in the host's own table.
    pub product: Option<SignalAgent>,
    /// The digest of the conversation.
    pub source: Digest256,
    /// The state the hook said.
    pub state: AgentSignalState,
    /// The wait's digest, for `blocked` and `clear`.
    pub key: Option<Digest256>,
    /// What the worker read of the session.
    pub facts: Facts,
}

/// Where one signal came from and what the worker read of the session when it arrived.
#[derive(Clone, Copy, Debug)]
pub struct Arrival<'a> {
    /// The process that called, as the kernel names it.
    pub caller: &'a ProcessStartIdentity,
    /// The session's foreground program now, when it can be named.
    pub program: Option<&'a ProcessStartIdentity>,
    /// The product the foreground program's name belongs to, in the host's own table.
    pub product: Option<SignalAgent>,
    /// Whether a terminal attachment that can give input is open.
    pub terminal: bool,
}

impl Signals {
    /// Applies one admitted signal and returns the changes to journal, oldest first.
    #[must_use]
    pub fn apply(&self, now_ms: u64, signal: Signal<'_>) -> Vec<AgentSignalNotice> {
        let Signal {
            process,
            product,
            source,
            state,
            key,
            facts,
        } = signal;
        let mut records = self.lock();
        let record_key = (process.clone(), source);
        // An idle or a clear acts on a record that exists; neither starts one.
        if matches!(state, AgentSignalState::Idle | AgentSignalState::Clear)
            && !records.contains_key(&record_key)
        {
            return Vec::new();
        }
        if records.len() >= MAX_RECORDS && !records.contains_key(&record_key) {
            return Vec::new();
        }
        let record = records.entry(record_key).or_insert_with(|| Record {
            product,
            phase: Phase::Working,
            waits: BTreeMap::new(),
            began_ms: now_ms,
            // Older than any renewal bound, so the first signal is journaled whatever it is.
            journaled_ms: 0,
            attended: false,
        });
        record.product = product;
        let was_waiting = !record.waits.is_empty();
        let was_phase = record.phase;
        let mut change = None;
        let mut leading = None;
        match state {
            AgentSignalState::Working => {
                record.waits.clear();
                record.phase = Phase::Working;
                if was_waiting
                    || was_phase != Phase::Working
                    || record.journaled_ms == 0
                    || now_ms.saturating_sub(record.journaled_ms) >= RENEWAL_JOURNAL_MS
                {
                    change = Some(AgentSignalChange::Working);
                }
            }
            AgentSignalState::Blocked => {
                if let Some(key) = key
                    && (record.waits.len() < MAX_WAITS || record.waits.contains_key(&key))
                {
                    let count = record.waits.entry(key).or_insert(0);
                    *count = count.saturating_add(1);
                }
                if !was_waiting && !record.waits.is_empty() {
                    record.attended = false;
                    change = Some(AgentSignalChange::Waiting);
                }
            }
            AgentSignalState::Clear => {
                if let Some(key) = key
                    && let Some(count) = record.waits.get_mut(&key)
                {
                    *count -= 1;
                    if *count == 0 {
                        record.waits.remove(&key);
                    }
                }
                if was_waiting && record.waits.is_empty() {
                    record.phase = Phase::Working;
                    change = Some(AgentSignalChange::Working);
                }
            }
            AgentSignalState::Done => {
                record.waits.clear();
                record.phase = Phase::Done;
                // The waits that stood end first, so the item that told the person of them ends
                // before the turn is reported as finished.
                if was_waiting {
                    leading = Some(AgentSignalChange::Working);
                }
                if was_waiting || was_phase != Phase::Done || record.journaled_ms == 0 {
                    change = Some(AgentSignalChange::Done);
                }
            }
            AgentSignalState::Idle => {
                // A turn that was cut short has nothing to review. Where a wait stood it ends first,
                // as it does at `done`, so that its item ends before the record says `done`; where
                // the record says `done` already and no wait stands, nothing changes.
                if was_waiting || was_phase == Phase::Working {
                    record.waits.clear();
                    if was_waiting {
                        leading = Some(AgentSignalChange::Working);
                    }
                    record.phase = Phase::Done;
                    change = Some(AgentSignalChange::Idle);
                }
            }
        }
        let Some(change) = change else {
            return Vec::new();
        };
        record.journaled_ms = now_ms.max(1);
        leading
            .into_iter()
            .chain(Some(change))
            .map(|change| AgentSignalNotice {
                process: process.clone(),
                source,
                change,
                product: Nullable(record.product),
                terminal: facts.terminal,
                typed: facts.typed,
            })
            .collect()
    }

    /// Takes one local input to the session, and returns the changes to journal: one `Attended`
    /// for each record whose wait stands and has not yet been attended since it began.
    #[must_use]
    pub fn attend(&self) -> Vec<AgentSignalNotice> {
        let mut records = self.lock();
        records
            .iter_mut()
            .filter(|(_, record)| !record.waits.is_empty() && !record.attended)
            .map(|((process, source), record)| {
                record.attended = true;
                AgentSignalNotice {
                    process: process.clone(),
                    source: *source,
                    change: AgentSignalChange::Attended,
                    product: Nullable(record.product),
                    terminal: false,
                    typed: false,
                }
            })
            .collect()
    }

    /// Whether a wait stands that local input has not yet attended, which is the only state in
    /// which local input changes anything here.
    #[must_use]
    pub fn awaits_attention(&self) -> bool {
        self.lock()
            .values()
            .any(|record| !record.waits.is_empty() && !record.attended)
    }

    /// Whether any record is held.
    #[must_use]
    pub fn holds_records(&self) -> bool {
        !self.lock().is_empty()
    }

    /// Ends every record whose program is not the session's foreground program now, and every
    /// record that has lived 24 hours, and returns the `Ended` changes to journal.
    #[must_use]
    pub fn sweep(
        &self,
        now_ms: u64,
        foreground: Option<&ProcessStartIdentity>,
    ) -> Vec<AgentSignalNotice> {
        let mut records = self.lock();
        let ended: Vec<RecordKey> = records
            .iter()
            .filter(|((process, _), record)| {
                !foreground.is_some_and(|program| program.matches(process))
                    || now_ms.saturating_sub(record.began_ms) >= RECORD_LIFE_MS
            })
            .map(|(key, _)| key.clone())
            .collect();
        ended
            .into_iter()
            .filter_map(|key| {
                let record = records.remove(&key)?;
                Some(AgentSignalNotice {
                    process: key.0,
                    source: key.1,
                    change: AgentSignalChange::Ended,
                    product: Nullable(record.product),
                    terminal: false,
                    typed: false,
                })
            })
            .collect()
    }

    /// Ends the records of one conversation, as its end was signalled, and returns the changes.
    #[must_use]
    pub fn end_source(
        &self,
        process: &ProcessStartIdentity,
        source: Digest256,
    ) -> Vec<AgentSignalNotice> {
        self.lock()
            .remove(&(process.clone(), source))
            .map(|record| AgentSignalNotice {
                process: process.clone(),
                source,
                change: AgentSignalChange::Ended,
                product: Nullable(record.product),
                terminal: false,
                typed: false,
            })
            .into_iter()
            .collect()
    }

    /// What the held records say the application is doing, with a wait over work.
    #[must_use]
    pub fn evidence(&self) -> Option<Evidence> {
        let records = self.lock();
        if records.values().any(|record| !record.waits.is_empty()) {
            Some(Evidence::Blocked)
        } else if records
            .values()
            .any(|record| record.phase == Phase::Working)
        {
            Some(Evidence::Working)
        } else {
            None
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<RecordKey, Record>> {
        // Every change is made whole under the lock, so a panic elsewhere leaves nothing half done.
        self.records.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The agents of one session: their records, the queue their changes are journaled through, and
/// what the worker has read of local input.
///
/// Three places change the records and every one of them journals what changed: a signal that
/// counted, the look at the foreground program that ends a record, and a person's local input that
/// attends a wait. The queue's lock is the last any of them takes.
#[derive(Debug)]
pub struct Agents {
    signals: Signals,
    notices: std::sync::Arc<crate::notices::SessionNotices>,
    /// When local input last reached the session, in milliseconds of wall time, or none.
    last_input_ms: std::sync::atomic::AtomicU64,
}

impl Agents {
    /// Builds the agents of a session whose journal takes its notices from `notices`.
    #[must_use]
    pub fn new(notices: std::sync::Arc<crate::notices::SessionNotices>) -> Self {
        Self {
            signals: Signals::default(),
            notices,
            last_input_ms: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Takes one signal from `caller`, and says whether it counted.
    ///
    /// Records whose program no longer holds the foreground end first. The signal then counts only
    /// when the process that started the hook, through at most one shell, is `program`, the
    /// session's foreground program, or a direct child of it ([`counts`]); any other signal
    /// changes no record, journals nothing and raises nothing. `terminal` says whether a terminal
    /// attachment that can give input is open.
    pub fn signal(
        &self,
        now_ms: u64,
        processes: &impl Processes,
        arrival: Arrival<'_>,
        params: &kr_protocol::signal::AgentSignalSetParams,
    ) -> bool {
        self.sweep(now_ms, arrival.program);
        let Some(program) = arrival
            .program
            .filter(|program| counts(processes, arrival.caller, program))
        else {
            return false;
        };
        let facts = Facts {
            terminal: arrival.terminal,
            typed: self.typed_at(now_ms),
        };
        let notices = self.signals.apply(
            now_ms,
            Signal {
                process: program,
                product: arrival.product,
                source: params.source,
                state: params.state,
                key: params.key.0,
                facts,
            },
        );
        self.write(notices);
        true
    }

    /// Ends the records whose program no longer holds the foreground, at one look at it, and
    /// journals each end. Returns whether any record ended.
    pub fn sweep(&self, now_ms: u64, foreground: Option<&ProcessStartIdentity>) -> bool {
        let ended = self.signals.sweep(now_ms, foreground);
        let any = !ended.is_empty();
        self.write(ended);
        any
    }

    /// Takes one local input to the session. It is remembered for the finished-turn rule, and
    /// where a wait stands that no input has attended since it began, journaled once.
    pub fn local_input(&self, now_ms: u64) {
        self.last_input_ms
            .store(now_ms.max(1), std::sync::atomic::Ordering::Relaxed);
        if self.signals.awaits_attention() {
            let attended = self.signals.attend();
            self.write(attended);
        }
    }

    /// What the held records say the application is doing.
    #[must_use]
    pub fn evidence(&self) -> Option<Evidence> {
        self.signals.evidence()
    }

    /// Whether any record is held.
    #[must_use]
    pub fn holds_records(&self) -> bool {
        self.signals.holds_records()
    }

    fn typed_at(&self, now_ms: u64) -> bool {
        let last = self
            .last_input_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        last != 0 && now_ms.saturating_sub(last) <= TYPED_WINDOW_MS
    }

    /// Queues each notice for the journal, with no order stamp. A signal's row holds digests, a
    /// process identity and two facts, and no words of the person's work, so no order of its
    /// decision can change what it may be shown as; and a stamp read here would be read after the
    /// notice was decided, which is the late reading a stamp must never be.
    fn write(&self, notices: Vec<AgentSignalNotice>) {
        for notice in notices {
            self.notices.push(
                kr_protocol::attention::SessionEventNotice::AgentSignal(notice),
                None,
            );
        }
    }
}

/// What the admission reads of the process table: a parent, checked by start identity, and whether
/// a process is a shell.
pub trait Processes {
    /// The parent of `child`, read from the kernel and checked, or none when it cannot be said.
    fn parent(&self, child: &ProcessStartIdentity) -> Option<ProcessStartIdentity>;
    /// Whether `process` runs a shell.
    fn is_shell(&self, process: &ProcessStartIdentity) -> bool;
}

/// Whether a signal from `caller` counts under `program`, the session's foreground program: the
/// process that started the hook, through at most one shell, is the program or a direct child of
/// it. A deeper chain, and a parent that cannot be read, do not count.
#[must_use]
pub fn counts(
    processes: &impl Processes,
    caller: &ProcessStartIdentity,
    program: &ProcessStartIdentity,
) -> bool {
    let Some(first) = processes.parent(caller) else {
        return false;
    };
    if first.matches(program) {
        return true;
    }
    let starter = if processes.is_shell(&first) {
        let Some(above) = processes.parent(&first) else {
            return false;
        };
        above
    } else {
        first
    };
    starter.matches(program)
        || processes
            .parent(&starter)
            .is_some_and(|parent| parent.matches(program))
}

/// The kernel's answer to [`Processes`].
#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
pub struct Kernel;

#[cfg(unix)]
impl Processes for Kernel {
    fn parent(&self, child: &ProcessStartIdentity) -> Option<ProcessStartIdentity> {
        crate::questions::binding::parent_of(child)
    }

    fn is_shell(&self, process: &ProcessStartIdentity) -> bool {
        let Ok(pid) = u32::try_from(process.pid.get()) else {
            return false;
        };
        crate::questions::binding::executable_of(pid)
            .and_then(|path| {
                std::path::Path::new(&path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .is_some_and(|name| matches!(name.as_str(), "sh" | "bash" | "dash" | "zsh" | "ksh"))
    }
}

#[cfg(test)]
mod tests {
    use kr_protocol::identity::ProcessStartSource;

    use super::*;

    fn process(pid: u64) -> ProcessStartIdentity {
        ProcessStartIdentity::new(pid, ProcessStartSource::LinuxProcStat, pid * 10)
    }

    fn digest(byte: u8) -> Digest256 {
        Digest256::from_bytes([byte; 32])
    }

    const AT: u64 = 1_000_000;

    fn apply(
        signals: &Signals,
        at: u64,
        source: u8,
        state: AgentSignalState,
        key: Option<u8>,
    ) -> Vec<AgentSignalChange> {
        signals
            .apply(
                at,
                Signal {
                    process: &process(100),
                    product: Some(SignalAgent::ClaudeCode),
                    source: digest(source),
                    state,
                    key: key.map(digest),
                    facts: Facts::default(),
                },
            )
            .iter()
            .map(|notice| notice.change)
            .collect()
    }

    /// A parent table of one test: `(child, parent, child is a shell)`.
    struct Table(Vec<(u64, u64, bool)>);

    impl Processes for Table {
        fn parent(&self, child: &ProcessStartIdentity) -> Option<ProcessStartIdentity> {
            self.0
                .iter()
                .find(|(pid, ..)| *pid == child.pid.get())
                .map(|(_, parent, _)| process(*parent))
        }

        fn is_shell(&self, candidate: &ProcessStartIdentity) -> bool {
            self.0
                .iter()
                .any(|(pid, _, shell)| *pid == candidate.pid.get() && *shell)
        }
    }

    #[test]
    fn a_hook_counts_under_the_program_that_started_it_directly_or_through_one_shell() {
        let program = process(100);
        // hook 9 -> program 100.
        assert!(counts(&Table(vec![(9, 100, false)]), &process(9), &program));
        // hook 9 -> shell 8 -> program 100.
        assert!(counts(
            &Table(vec![(9, 8, false), (8, 100, true)]),
            &process(9),
            &program
        ));
        // hook 9 -> helper 8 -> program 100: a direct child of the program started it.
        assert!(counts(
            &Table(vec![(9, 8, false), (8, 100, false)]),
            &process(9),
            &program
        ));
        // hook 9 -> shell 8 -> helper 7 -> program 100: a shell and a helper.
        assert!(counts(
            &Table(vec![(9, 8, false), (8, 7, true), (7, 100, false)]),
            &process(9),
            &program
        ));
    }

    #[test]
    fn a_deeper_chain_an_outside_chain_and_an_unreadable_parent_do_not_count() {
        let program = process(100);
        // hook 9 -> shell 8 -> helper 7 -> helper 6 -> program 100: too deep.
        assert!(!counts(
            &Table(vec![
                (9, 8, false),
                (8, 7, true),
                (7, 6, false),
                (6, 100, false)
            ]),
            &process(9),
            &program
        ));
        // hook 9 -> helper 8 -> helper 7 -> program 100: two non-shell links.
        assert!(!counts(
            &Table(vec![(9, 8, false), (8, 7, false), (7, 100, false)]),
            &process(9),
            &program
        ));
        // hook 9 -> shell 8 -> something else.
        assert!(!counts(
            &Table(vec![(9, 8, false), (8, 50, true)]),
            &process(9),
            &program
        ));
        // A parent that cannot be read.
        assert!(!counts(&Table(vec![]), &process(9), &program));
        assert!(!counts(&Table(vec![(9, 8, false)]), &process(9), &program));
    }

    #[test]
    fn two_identical_waits_need_two_clears_and_one_clear_leaves_another_key() {
        let signals = Signals::default();
        assert_eq!(
            apply(&signals, AT, 1, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting]
        );
        assert_eq!(
            apply(&signals, AT + 1, 1, AgentSignalState::Blocked, Some(7)),
            [],
            "a second identical wait is no new change"
        );
        assert_eq!(
            apply(&signals, AT + 2, 1, AgentSignalState::Blocked, Some(8)),
            []
        );
        assert_eq!(
            apply(&signals, AT + 3, 1, AgentSignalState::Clear, Some(7)),
            [],
            "one clear of two identical waits leaves one"
        );
        assert_eq!(signals.evidence(), Some(Evidence::Blocked));
        assert_eq!(
            apply(&signals, AT + 4, 1, AgentSignalState::Clear, Some(8)),
            [],
            "the key 7 still holds its second count"
        );
        assert_eq!(signals.evidence(), Some(Evidence::Blocked));
        assert_eq!(
            apply(&signals, AT + 5, 1, AgentSignalState::Clear, Some(7)),
            [AgentSignalChange::Working],
            "the last clear ends the wait"
        );
        assert_eq!(signals.evidence(), Some(Evidence::Working));
        assert_eq!(
            apply(&signals, AT + 6, 1, AgentSignalState::Clear, Some(7)),
            [],
            "a clear of a key that is not held changes nothing"
        );
        // A key whose count reaches nothing leaves the other key standing.
        assert_eq!(
            apply(&signals, AT + 7, 1, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting]
        );
        assert_eq!(
            apply(&signals, AT + 8, 1, AgentSignalState::Blocked, Some(8)),
            []
        );
        assert_eq!(
            apply(&signals, AT + 9, 1, AgentSignalState::Clear, Some(7)),
            [],
            "the key 8 still stands"
        );
        assert_eq!(signals.evidence(), Some(Evidence::Blocked));
        assert_eq!(
            apply(&signals, AT + 10, 1, AgentSignalState::Clear, Some(8)),
            [AgentSignalChange::Working],
            "the last key's clear ends the wait"
        );
        assert_eq!(signals.evidence(), Some(Evidence::Working));
    }

    #[test]
    fn a_turn_level_signal_clears_only_the_waits_of_its_own_source() {
        let signals = Signals::default();
        let _ = apply(&signals, AT, 1, AgentSignalState::Blocked, Some(7));
        let _ = apply(&signals, AT, 2, AgentSignalState::Blocked, Some(7));
        assert_eq!(
            apply(&signals, AT + 1, 1, AgentSignalState::Working, None),
            [AgentSignalChange::Working]
        );
        assert_eq!(
            signals.evidence(),
            Some(Evidence::Blocked),
            "the other source's wait stands"
        );
        assert_eq!(
            apply(&signals, AT + 2, 2, AgentSignalState::Done, None),
            [AgentSignalChange::Working, AgentSignalChange::Done],
            "the waits end before the turn is reported finished"
        );
        assert_eq!(signals.evidence(), Some(Evidence::Working));
    }

    #[test]
    fn done_is_journaled_once_and_idle_ends_only_a_working_turn_with_nothing_to_review() {
        let signals = Signals::default();
        assert_eq!(
            apply(&signals, AT, 1, AgentSignalState::Idle, None),
            [],
            "an idle starts no record"
        );
        let _ = apply(&signals, AT, 1, AgentSignalState::Working, None);
        assert_eq!(
            apply(&signals, AT + 1, 1, AgentSignalState::Done, None),
            [AgentSignalChange::Done]
        );
        assert_eq!(
            apply(&signals, AT + 2, 1, AgentSignalState::Done, None),
            [],
            "a second end of the same turn raises nothing"
        );
        assert_eq!(
            apply(&signals, AT + 3, 1, AgentSignalState::Idle, None),
            [],
            "the record says done already"
        );
        let _ = apply(&signals, AT + 4, 1, AgentSignalState::Working, None);
        assert_eq!(
            apply(&signals, AT + 5, 1, AgentSignalState::Idle, None),
            [AgentSignalChange::Idle],
            "a turn that was cut short is ended, quietly"
        );
        assert_eq!(signals.evidence(), None);
        assert_eq!(
            apply(&signals, AT + 6, 1, AgentSignalState::Done, None),
            [],
            "the turn has ended already: a done after it raises no review item"
        );
    }

    /// An idle ends the waits of its own conversation as a done does, ends the wait's item before
    /// the record says `done`, and raises no review item; another conversation's waits stand, and
    /// a record that says `done` already is not changed.
    #[test]
    fn idle_ends_the_waits_of_its_own_conversation_and_raises_no_review_item() {
        let signals = Signals::default();
        assert_eq!(
            apply(&signals, AT, 1, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting]
        );
        assert_eq!(
            apply(&signals, AT + 1, 2, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting]
        );
        assert_eq!(
            apply(&signals, AT + 2, 3, AgentSignalState::Idle, None),
            [],
            "an idle of a conversation with no record starts none and changes nothing"
        );
        assert_eq!(signals.evidence(), Some(Evidence::Blocked));
        assert_eq!(
            apply(&signals, AT + 3, 1, AgentSignalState::Idle, None),
            [AgentSignalChange::Working, AgentSignalChange::Idle],
            "the wait ends as it does at done, and the turn is reported to no one"
        );
        assert_eq!(
            signals.evidence(),
            Some(Evidence::Blocked),
            "the other conversation's wait stands"
        );
        assert_eq!(
            apply(&signals, AT + 4, 1, AgentSignalState::Clear, Some(7)),
            [],
            "the wait was ended with the turn: its clear finds nothing"
        );
        assert_eq!(
            apply(&signals, AT + 5, 1, AgentSignalState::Idle, None),
            [],
            "the record says done already"
        );
        assert_eq!(
            apply(&signals, AT + 6, 2, AgentSignalState::Idle, None),
            [AgentSignalChange::Working, AgentSignalChange::Idle]
        );
        assert_eq!(signals.evidence(), None);
    }

    #[test]
    fn a_renewal_of_the_working_state_is_journaled_at_most_once_a_minute() {
        let signals = Signals::default();
        assert_eq!(
            apply(&signals, AT, 1, AgentSignalState::Working, None),
            [AgentSignalChange::Working]
        );
        assert_eq!(
            apply(
                &signals,
                AT + RENEWAL_JOURNAL_MS - 1,
                1,
                AgentSignalState::Working,
                None
            ),
            []
        );
        assert_eq!(
            apply(
                &signals,
                AT + RENEWAL_JOURNAL_MS,
                1,
                AgentSignalState::Working,
                None
            ),
            [AgentSignalChange::Working]
        );
    }

    #[test]
    fn a_record_ends_when_its_program_leaves_the_foreground_or_after_a_day() {
        let signals = Signals::default();
        let _ = apply(&signals, AT, 1, AgentSignalState::Blocked, Some(7));
        let program = process(100);
        assert!(signals.sweep(AT + 1, Some(&program)).is_empty());
        let other = process(200);
        let ended = signals.sweep(AT + 2, Some(&other));
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].change, AgentSignalChange::Ended);
        assert_eq!(signals.evidence(), None);

        let _ = apply(&signals, AT, 1, AgentSignalState::Working, None);
        assert_eq!(
            signals.sweep(AT + RECORD_LIFE_MS - 1, Some(&program)).len(),
            0
        );
        assert_eq!(signals.sweep(AT + RECORD_LIFE_MS, Some(&program)).len(), 1);
        let _ = apply(&signals, AT, 1, AgentSignalState::Working, None);
        assert_eq!(
            signals.sweep(AT + 1, None).len(),
            1,
            "no foreground program ends every record"
        );
    }

    #[test]
    fn local_input_attends_a_standing_wait_once_and_a_later_wait_again() {
        let signals = Signals::default();
        assert!(signals.attend().is_empty(), "no record, nothing to attend");
        let _ = apply(&signals, AT, 1, AgentSignalState::Working, None);
        assert!(!signals.awaits_attention(), "work is not a wait");
        let _ = apply(&signals, AT + 1, 1, AgentSignalState::Blocked, Some(7));
        assert!(signals.awaits_attention());
        let attended = signals.attend();
        assert_eq!(attended.len(), 1);
        assert_eq!(attended[0].change, AgentSignalChange::Attended);
        assert!(!signals.awaits_attention(), "the wait is attended once");
        assert!(signals.attend().is_empty());
        let _ = apply(&signals, AT + 2, 1, AgentSignalState::Clear, Some(7));
        let _ = apply(&signals, AT + 3, 1, AgentSignalState::Blocked, Some(8));
        assert_eq!(
            signals.attend().len(),
            1,
            "a wait that begins later is not attended by input that came before it"
        );
    }

    #[test]
    fn the_facts_the_worker_read_ride_on_the_change_they_belong_to() {
        let signals = Signals::default();
        let facts = Facts {
            terminal: true,
            typed: true,
        };
        let notices = signals.apply(
            AT,
            Signal {
                process: &process(100),
                product: None,
                source: digest(1),
                state: AgentSignalState::Blocked,
                key: Some(digest(7)),
                facts,
            },
        );
        assert_eq!(notices.len(), 1);
        assert!(notices[0].terminal && notices[0].typed);
        let ended = signals.sweep(AT + 1, None);
        assert!(
            !ended[0].terminal && !ended[0].typed,
            "an end carries no fact of the terminal"
        );
    }

    #[test]
    fn a_program_that_invents_conversations_and_waits_fills_no_more_than_the_bounds() {
        let signals = Signals::default();
        for source in 0..=u8::try_from(MAX_RECORDS * 2).expect("a small count") {
            let _ = apply(&signals, AT, source, AgentSignalState::Working, None);
        }
        assert_eq!(signals.lock().len(), MAX_RECORDS);
        for key in 0..=u8::try_from(MAX_WAITS * 2).expect("a small count") {
            let _ = apply(&signals, AT, 0, AgentSignalState::Blocked, Some(key));
        }
        let held = signals.lock();
        let record = held.values().find(|record| !record.waits.is_empty());
        assert_eq!(record.map(|record| record.waits.len()), Some(MAX_WAITS));
    }

    /// A row of an agent's signal is queued with no order stamp, whichever of the three places
    /// that change a record made it: a signal that counted, a person's local input, and the end of
    /// a record. The journal then keeps the row with neither column and reads it as having none.
    #[test]
    fn a_signal_row_is_queued_with_no_order_stamp_for_each_change_that_makes_one() {
        use crate::notices::SessionNotices;
        use kr_protocol::attention::SessionEventNotice;

        let notices = std::sync::Arc::new(SessionNotices::default());
        let agents = Agents::new(std::sync::Arc::clone(&notices));
        let program = process(100);
        let hook = process(101);
        let table = Table(vec![(101, 100, false)]);
        let params = kr_protocol::signal::AgentSignalSetParams {
            session_id: kr_protocol::ids::SessionId::new(kr_protocol::scalars::Uuid::from_bytes(
                [3; 16],
            )),
            agent: SignalAgent::ClaudeCode,
            state: AgentSignalState::Blocked,
            source: digest(1),
            key: Nullable(Some(digest(7))),
        };
        assert!(agents.signal(
            AT,
            &table,
            Arrival {
                caller: &hook,
                program: Some(&program),
                product: Some(SignalAgent::ClaudeCode),
                terminal: true,
            },
            &params,
        ));
        agents.local_input(AT + 1);
        assert!(
            agents.sweep(AT + 2, None),
            "the record ends with its program"
        );

        let mut changes = Vec::new();
        for _ in 0..8 {
            let Some((notice, stamp)) = notices.front() else {
                break;
            };
            let SessionEventNotice::AgentSignal(notice) = notice else {
                panic!("only signal rows are queued here");
            };
            assert!(
                stamp.is_none(),
                "{:?} is queued with no stamp",
                notice.change
            );
            changes.push(notice.change);
            notices.taken();
        }
        assert_eq!(
            changes,
            [
                AgentSignalChange::Waiting,
                AgentSignalChange::Attended,
                AgentSignalChange::Ended
            ]
        );
    }

    /// Cases that run real processes: children of the test program only, started and ended by the
    /// case through its own handles. Nothing here signals a process it did not start.
    #[cfg(unix)]
    mod real_processes {
        use std::io::BufRead as _;
        use std::process::{Child, ChildStdin, Command, Stdio};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        use kr_protocol::attention::SessionEventNotice;
        use kr_protocol::ids::SessionId;
        use kr_protocol::signal::AgentSignalSetParams;

        use super::*;
        use crate::notices::SessionNotices;

        /// What each process of a tree runs. With a depth above nought it starts the same program
        /// one level down and waits for it; at nought it prints its own process number and becomes
        /// `cat`, which holds until the case closes its input. So the process at the bottom is the
        /// one that prints, `depth` levels below the one the case started.
        const TREE: &str = r#"n=$1
if [ "$n" -le 0 ]; then echo $$; exec cat; fi
sh -c "$TREE" _ "$((n - 1))"; true"#;

        /// A tree of real processes: the top one is a child of the test program, and the one at
        /// the bottom, `depth` levels below it, is the process that would run a hook.
        struct Tree {
            top: Child,
            input: Option<ChildStdin>,
            hook: u32,
        }

        impl Tree {
            fn start(depth: u32) -> Self {
                let mut top = Command::new("sh")
                    .arg("-c")
                    .arg(TREE)
                    .arg("_")
                    .arg(depth.to_string())
                    .env("TREE", TREE)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("a shell starts");
                let input = top.stdin.take();
                let output = top.stdout.take().expect("the output is piped");
                let mut tree = Self {
                    top,
                    input,
                    hook: 0,
                };
                let (told, heard) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let mut line = String::new();
                    let _ = std::io::BufReader::new(output).read_line(&mut line);
                    let _ = told.send(line);
                });
                let line = heard
                    .recv_timeout(Duration::from_secs(30))
                    .expect("the process at the bottom names itself");
                tree.hook = line.trim().parse().expect("a process number");
                tree
            }

            fn identity(pid: u32) -> ProcessStartIdentity {
                kr_ipc::identity::process_start_identity(pid).expect("the process is running")
            }

            /// The process the case started.
            fn program(&self) -> ProcessStartIdentity {
                Self::identity(self.top.id())
            }

            /// The process at the bottom.
            fn caller(&self) -> ProcessStartIdentity {
                Self::identity(self.hook)
            }

            /// Ends the tree through its own input, and waits for the top process to be gone.
            fn end(&mut self) {
                drop(self.input.take());
                let began = Instant::now();
                while self
                    .top
                    .try_wait()
                    .expect("the top process is the case's own")
                    .is_none()
                {
                    if began.elapsed() > Duration::from_secs(20) {
                        let _ = self.top.kill();
                        let _ = self.top.wait();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }

        impl Drop for Tree {
            fn drop(&mut self) {
                self.end();
            }
        }

        fn agents() -> (Agents, Arc<SessionNotices>) {
            let notices = Arc::new(SessionNotices::default());
            (Agents::new(Arc::clone(&notices)), notices)
        }

        fn params(state: AgentSignalState, key: Option<u8>) -> AgentSignalSetParams {
            AgentSignalSetParams {
                session_id: SessionId::new(kr_protocol::scalars::Uuid::from_bytes([3; 16])),
                agent: SignalAgent::ClaudeCode,
                state,
                source: digest(1),
                key: Nullable(key.map(digest)),
            }
        }

        /// What the journal's queue holds, oldest first, and empties it. The count is bounded.
        fn journaled(notices: &SessionNotices) -> Vec<AgentSignalChange> {
            let mut changes = Vec::new();
            for _ in 0..16 {
                let Some((SessionEventNotice::AgentSignal(notice), _)) = notices.front() else {
                    break;
                };
                changes.push(notice.change);
                notices.taken();
            }
            changes
        }

        fn blocked_from(
            agents: &Agents,
            caller: &ProcessStartIdentity,
            program: Option<&ProcessStartIdentity>,
        ) -> bool {
            agents.signal(
                AT,
                &Kernel,
                Arrival {
                    caller,
                    program,
                    product: None,
                    terminal: false,
                },
                &params(AgentSignalState::Blocked, Some(7)),
            )
        }

        #[test]
        fn only_a_caller_under_the_records_program_changes_it() {
            // The hook's process is the program's own child, a child of a shell that is the
            // program's child, or the child of a shell that is a child of the program's child.
            for depth in 1..=3 {
                let tree = Tree::start(depth);
                let (agents, notices) = agents();
                assert!(
                    blocked_from(&agents, &tree.caller(), Some(&tree.program())),
                    "a hook {depth} levels under the program counts"
                );
                assert_eq!(agents.evidence(), Some(Evidence::Blocked), "depth {depth}");
                assert_eq!(
                    journaled(&notices),
                    [AgentSignalChange::Waiting],
                    "depth {depth}"
                );
            }
        }

        #[test]
        fn a_deeper_or_outside_chain_changes_no_record_and_raises_nothing() {
            for depth in [4, 5] {
                let tree = Tree::start(depth);
                let (agents, notices) = agents();
                assert!(
                    !blocked_from(&agents, &tree.caller(), Some(&tree.program())),
                    "a hook {depth} levels under the program does not count"
                );
                assert!(!agents.holds_records(), "depth {depth}");
                assert_eq!(agents.evidence(), None, "depth {depth}");
                assert_eq!(journaled(&notices), [], "no notice at depth {depth}");
            }
            // A process of another tree, with the same shape, is outside the program altogether.
            let inside = Tree::start(1);
            let outside = Tree::start(1);
            let (agents, notices) = agents();
            assert!(!blocked_from(
                &agents,
                &outside.caller(),
                Some(&inside.program())
            ));
            // And with no foreground program to count under, nothing counts.
            assert!(!blocked_from(&agents, &inside.caller(), None));
            assert!(!agents.holds_records());
            assert_eq!(journaled(&notices), []);
        }

        #[test]
        fn the_end_of_the_agent_process_ends_the_record_and_its_wait() {
            let mut tree = Tree::start(1);
            let (agents, notices) = agents();
            let program = tree.program();
            assert!(blocked_from(&agents, &tree.caller(), Some(&program)));
            assert_eq!(agents.evidence(), Some(Evidence::Blocked));
            let pid = tree.top.id();
            tree.end();
            assert!(
                kr_ipc::identity::process_start_identity(pid).is_err(),
                "the agent's process has ended"
            );
            // The shell holds the terminal again, which is what the look at the foreground finds.
            assert!(
                agents.sweep(AT + 1, None),
                "the record ended with no new signal"
            );
            assert_eq!(agents.evidence(), None);
            assert!(!agents.holds_records());
            assert_eq!(
                journaled(&notices),
                [AgentSignalChange::Waiting, AgentSignalChange::Ended]
            );
        }

        #[test]
        fn local_input_after_a_signal_that_counted_attends_the_wait_once() {
            let tree = Tree::start(1);
            let (agents, notices) = agents();
            let program = tree.program();
            // Input before any wait stands attends nothing.
            agents.local_input(AT);
            assert_eq!(journaled(&notices), []);
            assert!(blocked_from(&agents, &tree.caller(), Some(&program)));
            // Input after the wait began attends it, once, however often the person types.
            for step in 1..=3 {
                agents.local_input(AT + step);
            }
            assert_eq!(
                journaled(&notices),
                [AgentSignalChange::Waiting, AgentSignalChange::Attended]
            );
            // The wait still stands: attending it does not clear it.
            assert_eq!(agents.evidence(), Some(Evidence::Blocked));
        }
    }

    #[test]
    fn only_a_known_program_name_gives_a_product() {
        assert_eq!(product_of("claude"), Some(SignalAgent::ClaudeCode));
        assert_eq!(product_of("codex"), Some(SignalAgent::Codex));
        for other in ["", "node", "2.1.295", "Claude", "the deploy key rotates"] {
            assert_eq!(product_of(other), None, "{other:?}");
        }
    }
}
