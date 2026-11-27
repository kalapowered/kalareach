//! What a refused signal is, as a value.
//!
//! The held send ([`crate::identity::stop_process`]) and the signal door
//! (`kr_ipc::signal`, on Unix) each refuse a number before any signal leaves this
//! process. The refusal is a value, not a sentence: a caller reads which number was refused,
//! whether it named a group or one process, and why, and the sentence is what [`Refused`]
//! displays.
//!
//! Only this crate makes a [`Refused`]. A caller cannot forge one, so a value of this type says
//! that a check of this crate refused.

use std::fmt;

/// What a refused signal was aimed at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A process group, by its number.
    Group,
    /// One process, by its number.
    Process,
}

impl fmt::Display for Target {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Group => "process group",
            Self::Process => "process",
        })
    }
}

/// Why a number was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The number is 1 or less.
    TooLow,
    /// This process's own group could not be read, so no number can be compared with it.
    OwnGroupUnreadable,
    /// The number is the group this process runs in.
    OwnGroup,
    /// This process's own session could not be read, so no number can be compared with it.
    OwnSessionUnreadable,
    /// The number is the number of the session this process runs in.
    OwnSession,
    /// The number is the number of the session this process runs in, and names one process.
    SessionLeader,
    /// The number is this process's own.
    ItSelf,
    /// The number is the parent of this process.
    Parent,
    /// The group of the parent of this process could not be read.
    ParentGroupUnreadable,
    /// The number is the group of the parent of this process.
    ParentGroup,
    /// The number is the number of the group this process runs in, and names one process.
    OwnGroupLeader,
    /// The number is the number of the group of the parent of this process, and names one
    /// process.
    ParentGroupLeader,
    /// The number is a thread that does not lead its thread group. On Linux and Android a send to
    /// the number of such a thread reaches the whole process the thread belongs to, which can be
    /// this process or one this process holds no handle of.
    NotGroupLeader,
    /// Whether the number leads its thread group could not be read.
    GroupLeaderUnreadable,
}

/// A number that a check refused to signal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    target: Target,
    number: i64,
    reason: Reason,
}

impl Refused {
    /// Only the checks of this crate refuse a number.
    pub(crate) const fn new(target: Target, number: i64, reason: Reason) -> Self {
        Self {
            target,
            number,
            reason,
        }
    }

    /// Whether the refused number named a group or one process.
    #[must_use]
    pub const fn target(&self) -> Target {
        self.target
    }

    /// The number the caller gave.
    #[must_use]
    pub const fn number(&self) -> i64 {
        self.number
    }

    /// Why the number was refused.
    #[must_use]
    pub const fn reason(&self) -> Reason {
        self.reason
    }
}

/// The words after the number for a pair a check produces, and none for any other pair.
const fn tail(target: Target, reason: Reason) -> Option<&'static str> {
    Some(match (target, reason) {
        (_, Reason::TooLow) => "this door does not accept a number of 1 or less",
        (_, Reason::OwnGroupUnreadable) => "this process's own group could not be read",
        (_, Reason::OwnSessionUnreadable) => "this process's own session could not be read",
        (_, Reason::ParentGroupUnreadable) => {
            "the group of the parent of this process could not be read"
        }
        (Target::Group, Reason::OwnGroup) => "it is the group this process runs in",
        (Target::Group, Reason::OwnSession) | (Target::Process, Reason::SessionLeader) => {
            "its number is the number of the session this process runs in"
        }
        (Target::Group, Reason::Parent) => "its number is the number of the parent of this process",
        (Target::Group, Reason::ParentGroup) => "it is the group of the parent of this process",
        (Target::Process, Reason::ItSelf) => "it is this process itself",
        (Target::Process, Reason::Parent) => "it is the parent of this process",
        (Target::Process, Reason::OwnGroupLeader) => {
            "its number is the number of the group this process runs in"
        }
        (Target::Process, Reason::ParentGroupLeader) => {
            "its number is the number of the group of the parent of this process"
        }
        (Target::Process, Reason::NotGroupLeader) => {
            "its number names a thread that does not lead its thread group"
        }
        (Target::Process, Reason::GroupLeaderUnreadable) => {
            "whether its number leads its thread group could not be read"
        }
        _ => return None,
    })
}

impl fmt::Display for Refused {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "refused to signal {} {}",
            self.target, self.number
        )?;
        match tail(self.target, self.reason) {
            Some(tail) => write!(formatter, ": {tail}"),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pair that a check produces: the eight of the group door and the eleven of the process
    /// door, with the sentence each displays for the number 4001.
    const PRODUCED: [(Target, Reason, &str); 19] = [
        (
            Target::Group,
            Reason::TooLow,
            "refused to signal process group 4001: this door does not accept a number of 1 or less",
        ),
        (
            Target::Group,
            Reason::OwnGroup,
            "refused to signal process group 4001: it is the group this process runs in",
        ),
        (
            Target::Group,
            Reason::OwnGroupUnreadable,
            "refused to signal process group 4001: this process's own group could not be read",
        ),
        (
            Target::Group,
            Reason::OwnSession,
            "refused to signal process group 4001: its number is the number of the session this \
             process runs in",
        ),
        (
            Target::Group,
            Reason::OwnSessionUnreadable,
            "refused to signal process group 4001: this process's own session could not be read",
        ),
        (
            Target::Group,
            Reason::Parent,
            "refused to signal process group 4001: its number is the number of the parent of \
             this process",
        ),
        (
            Target::Group,
            Reason::ParentGroup,
            "refused to signal process group 4001: it is the group of the parent of this process",
        ),
        (
            Target::Group,
            Reason::ParentGroupUnreadable,
            "refused to signal process group 4001: the group of the parent of this process could \
             not be read",
        ),
        (
            Target::Process,
            Reason::TooLow,
            "refused to signal process 4001: this door does not accept a number of 1 or less",
        ),
        (
            Target::Process,
            Reason::ItSelf,
            "refused to signal process 4001: it is this process itself",
        ),
        (
            Target::Process,
            Reason::SessionLeader,
            "refused to signal process 4001: its number is the number of the session this \
             process runs in",
        ),
        (
            Target::Process,
            Reason::Parent,
            "refused to signal process 4001: it is the parent of this process",
        ),
        (
            Target::Process,
            Reason::OwnGroupLeader,
            "refused to signal process 4001: its number is the number of the group this process \
             runs in",
        ),
        (
            Target::Process,
            Reason::ParentGroupLeader,
            "refused to signal process 4001: its number is the number of the group of the parent \
             of this process",
        ),
        (
            Target::Process,
            Reason::OwnSessionUnreadable,
            "refused to signal process 4001: this process's own session could not be read",
        ),
        (
            Target::Process,
            Reason::OwnGroupUnreadable,
            "refused to signal process 4001: this process's own group could not be read",
        ),
        (
            Target::Process,
            Reason::ParentGroupUnreadable,
            "refused to signal process 4001: the group of the parent of this process could not \
             be read",
        ),
        (
            Target::Process,
            Reason::NotGroupLeader,
            "refused to signal process 4001: its number names a thread that does not lead its \
             thread group",
        ),
        (
            Target::Process,
            Reason::GroupLeaderUnreadable,
            "refused to signal process 4001: whether its number leads its thread group could not \
             be read",
        ),
    ];

    const REASONS: [Reason; 14] = [
        Reason::TooLow,
        Reason::OwnGroupUnreadable,
        Reason::OwnGroup,
        Reason::OwnSessionUnreadable,
        Reason::OwnSession,
        Reason::SessionLeader,
        Reason::ItSelf,
        Reason::Parent,
        Reason::ParentGroupUnreadable,
        Reason::ParentGroup,
        Reason::OwnGroupLeader,
        Reason::ParentGroupLeader,
        Reason::NotGroupLeader,
        Reason::GroupLeaderUnreadable,
    ];

    #[test]
    fn every_produced_pair_shows_its_sentence() {
        for (target, reason, sentence) in PRODUCED {
            let refused = Refused::new(target, 4001, reason);
            assert_eq!(refused.to_string(), sentence, "{target:?} {reason:?}");
            assert_eq!(refused.target(), target);
            assert_eq!(refused.number(), 4001);
            assert_eq!(refused.reason(), reason);
        }
    }

    #[test]
    fn a_pair_that_no_check_produces_shows_no_reason_words() {
        let mut without = 0;
        for target in [Target::Group, Target::Process] {
            for reason in REASONS {
                if PRODUCED
                    .iter()
                    .any(|(known, said, _)| *known == target && *said == reason)
                {
                    continue;
                }
                without += 1;
                assert_eq!(
                    Refused::new(target, -7, reason).to_string(),
                    format!("refused to signal {target} -7"),
                    "{target:?} {reason:?}"
                );
            }
        }
        assert_eq!(without, 2 * REASONS.len() - PRODUCED.len());
    }
}
