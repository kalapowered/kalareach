//! How long an agent's signal keeps the host awake.
//!
//! The daemon decides this from the times its own journal holds for each change of an agent's
//! record, never from what the session prints. A record that says an agent works keeps the host
//! awake for [`WORKING_LEASE_MS`] after the agent's last signal; one that says it waits keeps it
//! awake for [`BLOCKED_LEASE_MS`] after the wait was set. Output renews nothing: an agent that
//! stops signalling stops being a reason to stay awake, however much its terminal prints. A
//! session with no record has no lease here and the sleep rule treats it as it always has. The
//! power policy that the person chose is not read or changed here.

use std::collections::{BTreeMap, BTreeSet};

use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::SessionId;
use kr_protocol::scalars::Digest256;
use kr_protocol::signal::{AgentSignalChange, AgentSignalNotice};

/// How long an agent that works keeps the host awake after its last signal, in milliseconds.
pub const WORKING_LEASE_MS: u64 = 60 * 60 * 1000;

/// How long an agent that waits keeps the host awake after the wait was set, in milliseconds.
pub const BLOCKED_LEASE_MS: u64 = 2 * 60 * 60 * 1000;

/// What one record's last row says, and when it was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    Working { at_ms: u64 },
    Blocked { at_ms: u64 },
}

/// What a session's records still hold at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lease {
    /// Whether an agent's working lease still holds.
    pub work: bool,
    /// Whether an agent's waiting lease still holds.
    pub waiting: bool,
}

/// The records the journal's rows have shown, for every session the host reads.
///
/// A record is at most one entry, and the worker holds at most sixteen for a session, so a session
/// that invents records cannot make this grow beyond what the worker already bounds. An entry goes
/// with the row that ends its record and with its session.
#[derive(Debug, Default)]
pub struct SignalLeases {
    records: BTreeMap<(SessionId, ProcessStartIdentity, Digest256), Held>,
}

impl SignalLeases {
    /// Takes one journal row of a session: the change and the time the worker recorded it.
    pub fn note(&mut self, session_id: SessionId, signal: &AgentSignalNotice, at_ms: u64) {
        let key = (session_id, signal.process.clone(), signal.source);
        match signal.change {
            AgentSignalChange::Working => {
                self.records.insert(key, Held::Working { at_ms });
            }
            AgentSignalChange::Waiting => {
                self.records.insert(key, Held::Blocked { at_ms });
            }
            AgentSignalChange::Done | AgentSignalChange::Idle | AgentSignalChange::Ended => {
                self.records.remove(&key);
            }
            // Local input ends a wait's pushes, not the wait, so the lease stands as it was.
            AgentSignalChange::Attended => {}
        }
    }

    /// Forgets the records of every session that is not in `live`.
    pub fn retain_sessions(&mut self, live: &BTreeSet<SessionId>) {
        self.records
            .retain(|(session_id, ..), _| live.contains(session_id));
    }

    /// What each session with a record still holds at `now_ms`. A session with no record is not
    /// in the answer.
    #[must_use]
    pub fn at(&self, now_ms: u64) -> BTreeMap<SessionId, Lease> {
        let mut leases: BTreeMap<SessionId, Lease> = BTreeMap::new();
        for ((session_id, ..), held) in &self.records {
            let lease = leases.entry(*session_id).or_insert(Lease {
                work: false,
                waiting: false,
            });
            match *held {
                Held::Working { at_ms } => {
                    lease.work |= now_ms.saturating_sub(at_ms) < WORKING_LEASE_MS;
                }
                Held::Blocked { at_ms } => {
                    lease.waiting |= now_ms.saturating_sub(at_ms) < BLOCKED_LEASE_MS;
                }
            }
        }
        leases
    }
}

#[cfg(test)]
mod tests {
    use kr_protocol::identity::ProcessStartSource;
    use kr_protocol::scalars::Nullable;

    use super::*;

    const AT: u64 = 50_000_000;

    fn session(byte: u8) -> SessionId {
        SessionId::new(kr_protocol::scalars::Uuid::from_bytes([byte; 16]))
    }

    fn row(source: u8, change: AgentSignalChange) -> AgentSignalNotice {
        AgentSignalNotice {
            process: ProcessStartIdentity::new(41, ProcessStartSource::LinuxProcStat, 9),
            source: Digest256::from_bytes([source; 32]),
            change,
            product: Nullable(None),
            terminal: false,
            typed: false,
        }
    }

    #[test]
    fn a_working_record_holds_for_an_hour_from_its_last_row() {
        let mut leases = SignalLeases::default();
        leases.note(session(1), &row(1, AgentSignalChange::Working), AT);
        let held = |now| leases.at(now).get(&session(1)).copied();
        assert_eq!(
            held(AT + WORKING_LEASE_MS - 1),
            Some(Lease {
                work: true,
                waiting: false
            })
        );
        assert_eq!(
            held(AT + WORKING_LEASE_MS),
            Some(Lease {
                work: false,
                waiting: false
            }),
            "the lease has ended, and the session still has a record"
        );
        leases.note(
            session(1),
            &row(1, AgentSignalChange::Working),
            AT + WORKING_LEASE_MS,
        );
        assert_eq!(
            leases
                .at(AT + WORKING_LEASE_MS + 1)
                .get(&session(1))
                .map(|lease| lease.work),
            Some(true),
            "the agent's next signal renews it"
        );
    }

    #[test]
    fn a_blocked_record_holds_for_two_hours_from_when_the_wait_was_set() {
        let mut leases = SignalLeases::default();
        leases.note(session(1), &row(1, AgentSignalChange::Waiting), AT);
        let waiting = |now| leases.at(now).get(&session(1)).map(|lease| lease.waiting);
        assert_eq!(waiting(AT + BLOCKED_LEASE_MS - 1), Some(true));
        assert_eq!(waiting(AT + BLOCKED_LEASE_MS), Some(false));
    }

    #[test]
    fn a_row_that_ends_the_record_ends_its_lease_and_input_changes_nothing() {
        for ending in [
            AgentSignalChange::Done,
            AgentSignalChange::Idle,
            AgentSignalChange::Ended,
        ] {
            for began in [AgentSignalChange::Working, AgentSignalChange::Waiting] {
                let mut leases = SignalLeases::default();
                leases.note(session(1), &row(1, began), AT);
                leases.note(session(1), &row(1, AgentSignalChange::Attended), AT + 1);
                assert!(
                    leases.at(AT + 2).contains_key(&session(1)),
                    "{ending:?} after {began:?}"
                );
                leases.note(session(1), &row(1, ending), AT + 3);
                assert!(
                    !leases.at(AT + 4).contains_key(&session(1)),
                    "{ending:?} after {began:?}"
                );
            }
        }
    }

    #[test]
    fn a_session_that_is_gone_takes_its_records_with_it() {
        let mut leases = SignalLeases::default();
        leases.note(session(1), &row(1, AgentSignalChange::Working), AT);
        leases.note(session(2), &row(1, AgentSignalChange::Working), AT);
        leases.retain_sessions(&BTreeSet::from([session(2)]));
        let held = leases.at(AT);
        assert!(!held.contains_key(&session(1)));
        assert!(held.contains_key(&session(2)));
    }
}
