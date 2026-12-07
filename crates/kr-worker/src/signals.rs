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
use kr_protocol::signal::{AgentSignalChange, AgentSignalNotice, AgentSignalState, SignalAgent};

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
}

/// A record's identity: the foreground program and the conversation.
type RecordKey = (ProcessStartIdentity, Digest256);

/// The records of one session.
#[derive(Debug, Default)]
pub struct Signals {
    records: Mutex<BTreeMap<RecordKey, Record>>,
}

impl Signals {
    /// Applies one admitted signal and returns the changes to journal, oldest first.
    ///
    /// `process` is the foreground program the signal counted under and `product` the product its
    /// name belongs to. `key` is the wait's digest for `blocked` and `clear`.
    #[must_use]
    pub fn apply(
        &self,
        now_ms: u64,
        process: &ProcessStartIdentity,
        product: Option<SignalAgent>,
        source: Digest256,
        state: AgentSignalState,
        key: Option<Digest256>,
    ) -> Vec<AgentSignalNotice> {
        let mut records = self.lock();
        let record_key = (process.clone(), source);
        // An idle notice or a clear heals a record that exists; neither starts one.
        if matches!(state, AgentSignalState::Idle | AgentSignalState::Clear)
            && !records.contains_key(&record_key)
        {
            return Vec::new();
        }
        let record = records.entry(record_key).or_insert_with(|| Record {
            product,
            phase: Phase::Working,
            waits: BTreeMap::new(),
            began_ms: now_ms,
            // Older than any renewal bound, so the first signal is journaled whatever it is.
            journaled_ms: 0,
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
                if let Some(key) = key {
                    let count = record.waits.entry(key).or_insert(0);
                    *count = count.saturating_add(1);
                }
                if !was_waiting && !record.waits.is_empty() {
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
                // Only a turn the host still takes for a working one is healed, and quietly.
                if !was_waiting && was_phase == Phase::Working {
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
            })
            .collect()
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
                &process(100),
                Some(SignalAgent::ClaudeCode),
                digest(source),
                state,
                key.map(digest),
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
            apply(&signals, AT + 4, 1, AgentSignalState::Clear, Some(7)),
            [],
            "the key 8 still stands"
        );
        assert_eq!(signals.evidence(), Some(Evidence::Blocked));
        assert_eq!(
            apply(&signals, AT + 5, 1, AgentSignalState::Clear, Some(8)),
            [AgentSignalChange::Working],
            "the last clear ends the wait"
        );
        assert_eq!(signals.evidence(), Some(Evidence::Working));
        assert_eq!(
            apply(&signals, AT + 6, 1, AgentSignalState::Clear, Some(7)),
            [],
            "a clear of a key that is not held changes nothing"
        );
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
    fn done_is_journaled_once_and_the_idle_notice_heals_only_a_working_record() {
        let signals = Signals::default();
        assert_eq!(
            apply(&signals, AT, 1, AgentSignalState::Idle, None),
            [],
            "an idle notice starts no record"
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
            "a lost end is healed, quietly"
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
    fn only_a_known_program_name_gives_a_product() {
        assert_eq!(product_of("claude"), Some(SignalAgent::ClaudeCode));
        assert_eq!(product_of("codex"), Some(SignalAgent::Codex));
        for other in ["", "node", "2.1.295", "Claude", "the deploy key rotates"] {
            assert_eq!(product_of(other), None, "{other:?}");
        }
    }
}
