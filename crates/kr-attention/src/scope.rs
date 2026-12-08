//! What one caller may see of the environment's attention.
//!
//! The store is one across every session the environment runs, so every answer it gives is cut to
//! the caller that asked. Section 23 makes the review and attention group a read of the caller's
//! current scoped view, and section 10 intersects a paired device's grant with current policy on
//! every request; this module is the part of that decision the store makes, from what the host
//! has already worked out about the grant.
//!
//! | What an item is about | The owner at this machine | A paired device |
//! | --- | --- | --- |
//! | a session, or raised from a session's records | sees it | when its grant admits the session and carries `session.view` |
//! | a workflow or a causal chain | sees it | when its grant carries `automation.manage` and the workflow or chain acts under that same grant |
//! | the environment itself | sees it | when its grant carries `host.manage` |
//! | a quiet item of a session | never | when its connection selected the item capability, it is a paired owner device, and its grant admits the session |
//!
//! The automation rule is the workflow journal's own rule for `workflow.read`: a device is shown the
//! workflows that act under its own grant and the chains whose root run does, and nothing of
//! another grant's.
//!
//! Earlier history is opt-in. Beside what its grant admits, a device is shown an item only when the
//! condition it stands for was first seen at or after the moment its grant's history reaches back
//! to ([`Viewer::reaches`]): its history cursor, or its own start when it has none. A range the
//! host could not read has no date, so a device whose history does not reach every moment is told
//! of none ([`Viewer::sees_gap`]).

use kr_protocol::attention::{AttentionGap, AttentionRule, AttentionSource};
use kr_protocol::ids::{ChangeSetId, GrantId, SessionId};
use kr_protocol::scalars::TimestampMs;

use crate::engine::Item;

/// What a paired device's grant lets it see, as the host worked it out for this request.
pub struct DeviceScope<'a> {
    /// The grant the device holds.
    pub grant_id: GrantId,
    /// Whether the grant carries `session.view`.
    pub session_view: bool,
    /// Whether the grant carries `automation.manage`.
    pub automation_manage: bool,
    /// Whether the grant carries `host.manage`.
    pub host_manage: bool,
    /// Whether the request came through a paired owner device's own door and its connection
    /// selected the capability of the quiet item kind. Without it, the entry of an item is not
    /// counted, listed or found: the answer is the one for an identifier nobody holds.
    pub items_readable: bool,
    /// Whether the grant's environment and session selectors admit one session.
    pub admits_session: &'a dyn Fn(SessionId) -> bool,
    /// The earliest moment, in UTC milliseconds, of what the grant's history reaches: a condition
    /// first seen before it is not the device's to be told of. A grant whose history reaches back
    /// to no moment at all sets the latest one there is.
    pub history_from_ms: u64,
    /// The first version of a change set that the grant's history reaches, as the host read it
    /// before it took the store, or none for a change set it read no such version of or did not
    /// read at all: nothing of a version of that change set is shown to the device then. It is not
    /// asked for a grant whose history reaches back to every moment.
    pub change_set_floor: &'a dyn Fn(ChangeSetId) -> Option<u64>,
    /// Whether the host read, before it took the store, that one exact version of a change set
    /// exists and lies inside what the grant reaches: its record is there, for a session and an
    /// environment the grant admits, and dated at or after the moment its history reaches back to.
    /// It is asked for a version a device sends back, and for no other: a version above the floor
    /// can still be one that never was, or one that the grant does not reach, and the numbers in
    /// between are shown to the device as gaps. It is not asked for a grant whose history reaches
    /// back to every moment.
    pub change_set_holds: &'a dyn Fn(ChangeSetId, u64) -> bool,
}

impl core::fmt::Debug for DeviceScope<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("DeviceScope")
            .field("grant_id", &self.grant_id)
            .field("session_view", &self.session_view)
            .field("automation_manage", &self.automation_manage)
            .field("host_manage", &self.host_manage)
            .field("items_readable", &self.items_readable)
            .field("history_from_ms", &self.history_from_ms)
            .finish_non_exhaustive()
    }
}

/// Who is asking.
#[derive(Debug)]
pub enum Viewer<'a> {
    /// The host's owner at this machine, who sees everything the store holds.
    Owner,
    /// A paired device, which sees what its grant admits.
    Device(DeviceScope<'a>),
}

impl Viewer<'_> {
    /// Whether this caller may see one session's items and review state.
    #[must_use]
    pub fn sees_session(&self, session_id: SessionId) -> bool {
        match self {
            Self::Owner => true,
            Self::Device(scope) => scope.session_view && (scope.admits_session)(session_id),
        }
    }

    /// Whether this caller may see one item.
    #[must_use]
    pub fn sees(&self, item: &Item) -> bool {
        // The entry of a quiet item is for a paired owner device that can draw it, and for no one
        // else: not the owner at this machine, who is a local caller, and not a device whose
        // connection did not select the item capability. The check is made before any other, so
        // nothing about the entry reaches a caller it excludes.
        if item.rule == AttentionRule::QuietItem
            && !matches!(self, Self::Device(scope) if scope.items_readable)
        {
            return false;
        }
        match self {
            Self::Owner => true,
            Self::Device(scope) => {
                // An item raised from a session's records has its text read from that session, so
                // a caller sees it only when it may see that session as well as any the item names.
                let sessions = [item.origin.session(), item.session_id];
                if sessions.iter().any(Option::is_some) {
                    return sessions
                        .into_iter()
                        .flatten()
                        .all(|session_id| self.sees_session(session_id));
                }
                if item.automation.is_some() {
                    // An automation item whose grant the journal could not name is the owner's
                    // alone: there is no grant a device could be holding that it belongs to.
                    return scope.automation_manage && item.grant == Some(scope.grant_id);
                }
                scope.host_manage
            }
        }
    }

    /// Whether this caller's history reaches back to the moment a condition was first seen.
    ///
    /// The owner's reaches back to every moment. A device's reaches back to the moment its grant's
    /// cursor, or its own start, names, and an item that has no date to check is not one it can be
    /// shown.
    #[must_use]
    pub fn reaches(&self, first_seen: Option<TimestampMs>) -> bool {
        match self {
            Self::Owner => true,
            Self::Device(scope) => {
                first_seen.is_some_and(|first_seen| first_seen.get() >= scope.history_from_ms)
            }
        }
    }

    /// Whether this caller's history reaches one version of a change set: every version of it for
    /// a caller whose history reaches every moment, and for any other the versions from the first
    /// one its history reaches, which is read from the store of change sets and not from the date
    /// the host recorded a version of a review subject.
    #[must_use]
    pub fn reaches_version(&self, change_set_id: ChangeSetId, version: u64) -> bool {
        match self {
            Self::Owner => true,
            Self::Device(scope) => {
                self.reaches_every_moment()
                    || (scope.change_set_floor)(change_set_id).is_some_and(|floor| version >= floor)
            }
        }
    }

    /// The first version of a change set that this caller's history reaches, as the host read it
    /// from the store of change sets, or none when the host read none: for the owner and for a
    /// caller whose history reaches every moment that is no version in particular, and the host
    /// shows such a caller its own numbers.
    #[must_use]
    pub fn change_set_floor(&self, change_set_id: ChangeSetId) -> Option<u64> {
        match self {
            Self::Owner => None,
            Self::Device(scope) => (scope.change_set_floor)(change_set_id),
        }
    }

    /// Whether the host read that one exact version of a change set exists and lies inside what this
    /// caller's grant reaches. The owner and a caller whose history reaches every moment are not
    /// asked: the host cannot know which versions its store holds, and they send the host's numbers.
    #[must_use]
    pub fn holds_version(&self, change_set_id: ChangeSetId, version: u64) -> bool {
        match self {
            Self::Owner => true,
            Self::Device(scope) => {
                self.reaches_every_moment() || (scope.change_set_holds)(change_set_id, version)
            }
        }
    }

    /// The earliest moment, in UTC milliseconds, this caller's history reaches back to: none for the
    /// owner, whose reaches back to every moment, and the grant's own for a device.
    #[must_use]
    pub const fn history_from_ms(&self) -> u64 {
        match self {
            Self::Owner => 0,
            Self::Device(scope) => scope.history_from_ms,
        }
    }

    /// The moment, in UTC milliseconds, that the numbers this caller is shown are drawn for, or none
    /// when it is shown the host's own: the owner and a device whose grant starts at the beginning
    /// of time are, and any other device's history has a bound that its numbers depend on.
    #[must_use]
    pub fn numbering_bound(&self) -> Option<u64> {
        (!self.reaches_every_moment()).then(|| self.history_from_ms())
    }

    /// Whether this caller's history reaches back to every moment, so that nothing the host
    /// recorded lies outside what it may be shown.
    ///
    /// The owner's does, and so does a device's whose grant starts at the beginning of time.
    #[must_use]
    pub fn reaches_every_moment(&self) -> bool {
        match self {
            Self::Owner => true,
            Self::Device(scope) => scope.history_from_ms == 0,
        }
    }

    /// Whether this caller may be told about one gap.
    ///
    /// A gap names a session and a range of its records, which is itself something about that
    /// session, so it is shown to whoever may see the session. A gap in the environment's own
    /// workflow journal is shown to whoever may manage automation here; any other environment gap
    /// is the host's own, and needs `host.manage`.
    ///
    /// A gap has no date, so nothing says it lies within a history that starts at a moment: a
    /// caller whose history does not reach every moment is told of none, as it is shown no range
    /// that went missing from a session's change log.
    #[must_use]
    pub fn sees_gap(&self, gap: &AttentionGap) -> bool {
        match self {
            Self::Owner => true,
            Self::Device(scope) => {
                self.reaches_every_moment()
                    && match gap.session_id.0 {
                        Some(session_id) => self.sees_session(session_id),
                        None if gap.source == AttentionSource::Automation => {
                            scope.automation_manage
                        }
                        None => scope.host_manage,
                    }
            }
        }
    }
}
