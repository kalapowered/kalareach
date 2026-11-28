//! Voice sessions, which are not shell sessions.
//!
//! Section 15 ¶1 states it twice over: "a voice session is not a shell session; voice can stop
//! while the agent continues." This module is where that is true rather than said. A voice session
//! has its own identity, its own grant and its own end, and the terminal sessions it reached are
//! named in the answer to a stop so nobody has to take it on trust that they are still running.
//!
//! The other rule is section 15 ¶8's: ending the native voice session revokes its voice grant
//! immediately, independently of provider billing finalisation. [`VoiceSessions::stop`] therefore
//! takes the revocation from the authority store first and tells the broker afterwards, and a
//! broker that cannot be reached does not hold the revocation open.

use std::collections::BTreeMap;

use kr_protocol::ids::{DeviceId, GrantId, SessionId, VoiceSessionId};
use kr_protocol::scalars::CanonicalSet;
use kr_protocol::voice::VoiceRefusal;

use crate::draft::{Confirming, Draft, NotTaken, Slot};
use crate::error::{Result, VoiceError};

/// One voice session, as the coordinator holds it.
#[derive(Clone, Debug)]
pub struct VoiceSessionRecord {
    /// Its own identity.
    pub voice_session_id: VoiceSessionId,
    /// The paired device holding the call.
    pub device_id: DeviceId,
    /// The session-bound voice grant it runs under. Stopping revokes it.
    pub grant_id: GrantId,
    /// The standing voice grant that one was delegated from.
    pub parent_grant_id: GrantId,
    /// The terminal sessions it may reach. They outlive it.
    pub session_ids: CanonicalSet<SessionId>,
    /// The provider's identifier for the call.
    ///
    /// Every call a provider created has one: the managed service's own for a managed call, and a
    /// name this host minted for a call on the owner's own account. It means something only to the
    /// provider that issued it, which is why the record also holds that provider.
    pub call_id: Option<String>,
    /// The provider that created the call, so the same one is told when it ends.
    ///
    /// Held rather than looked up: the coordinator's provider can be replaced while a call runs,
    /// and telling a different service to close a call it never created would leave the real one
    /// metering.
    pub provider: Option<std::sync::Arc<dyn kr_client::services::voice::VoiceProviderService>>,
    /// When it started, in UTC milliseconds.
    pub started_at_ms: u64,
    /// When the call's own deadline falls, in UTC milliseconds.
    pub closes_at_ms: u64,
    /// What the provider and the managed service can see, in the words the service gave this call
    /// when it started.
    ///
    /// Kept so the context this host selects for the call is sent under the same statement the
    /// person was given, rather than under a second wording this host keeps.
    pub disclosure: Vec<String>,
}

impl VoiceSessionRecord {
    /// Returns true when this voice session may reach `session_id`.
    #[must_use]
    pub fn reaches(&self, session_id: SessionId) -> bool {
        self.session_ids.contains(&session_id)
    }
}

/// What stopping one voice session did.
#[derive(Clone, Debug)]
pub struct Stopped {
    /// The voice session that ended.
    pub voice_session_id: VoiceSessionId,
    /// The grant revoked with it.
    pub revoked_grant_id: GrantId,
    /// When the grant was revoked, in UTC milliseconds.
    pub revoked_at_ms: u64,
    /// The broker's call identifier, for the caller to finalise afterwards.
    pub call_id: Option<String>,
    /// The provider that created it.
    pub provider: Option<std::sync::Arc<dyn kr_client::services::voice::VoiceProviderService>>,
    /// The terminal sessions it reached, which keep running.
    pub sessions_left_running: CanonicalSet<SessionId>,
}

/// A voice session that is about to start.
#[derive(Clone, Debug)]
pub struct NewVoiceSession {
    /// Its own identity.
    pub voice_session_id: VoiceSessionId,
    /// The paired device holding the call.
    pub device_id: DeviceId,
    /// The session-bound voice grant it runs under.
    pub grant_id: GrantId,
    /// The standing voice grant that one was delegated from.
    pub parent_grant_id: GrantId,
    /// The terminal sessions it may reach.
    pub session_ids: CanonicalSet<SessionId>,
    /// The broker's identifier for the call, when a managed call is behind it.
    pub call_id: Option<String>,
    /// The provider that created it, so the same one is told when it ends.
    pub provider: Option<std::sync::Arc<dyn kr_client::services::voice::VoiceProviderService>>,
    /// When it started, in UTC milliseconds.
    pub started_at_ms: u64,
    /// When the call's own deadline falls, in UTC milliseconds.
    pub closes_at_ms: u64,
    /// What the provider and the managed service can see, in the service's words for this call.
    pub disclosure: Vec<String>,
}

/// The voice sessions this host holds.
#[derive(Debug, Default)]
pub struct VoiceSessions {
    live: BTreeMap<[u8; 16], VoiceSessionRecord>,
    /// The place each live voice session holds its one draft in, which leaves with the session.
    slots: BTreeMap<[u8; 16], Slot>,
}

impl VoiceSessions {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a voice session that has just started.
    pub fn start(&mut self, started: NewVoiceSession) -> VoiceSessionRecord {
        let NewVoiceSession {
            voice_session_id,
            device_id,
            grant_id,
            parent_grant_id,
            session_ids,
            call_id,
            provider,
            started_at_ms,
            closes_at_ms,
            disclosure,
        } = started;
        let record = VoiceSessionRecord {
            voice_session_id,
            device_id,
            grant_id,
            parent_grant_id,
            session_ids,
            call_id,
            provider,
            started_at_ms,
            closes_at_ms,
            disclosure,
        };
        self.live
            .insert(*voice_session_id.get().as_bytes(), record.clone());
        self.slots.remove(voice_session_id.get().as_bytes());
        record
    }

    /// The voice session with this identity, when this device holds it.
    ///
    /// The device is part of the question rather than checked afterwards: a lookup that answered
    /// about somebody else's call and left the caller to compare would be a lookup somebody
    /// forgets to compare.
    ///
    /// # Errors
    ///
    /// Returns a refusal when there is no such voice session, or it belongs to another device.
    pub fn of_device(
        &self,
        voice_session_id: VoiceSessionId,
        device_id: DeviceId,
    ) -> Result<&VoiceSessionRecord> {
        match self.live.get(voice_session_id.get().as_bytes()) {
            Some(record) if record.device_id == device_id => Ok(record),
            // One answer for a call that is not this device's and one that does not exist, so the
            // identifier cannot be used to ask whether a call exists.
            _ => Err(VoiceError::refused(
                VoiceRefusal::UnknownVoiceSession,
                "there is no such voice session on this host",
            )),
        }
    }

    /// Ends one voice session and reports what to revoke.
    ///
    /// The record leaves the registry here; revoking the grant is the caller's next step, because
    /// the store is the caller's. What this guarantees is that nothing can use the voice session
    /// after this returns, whatever the broker does afterwards.
    ///
    /// # Errors
    ///
    /// Returns a refusal when there is no such voice session, or it belongs to another device.
    pub fn stop(
        &mut self,
        voice_session_id: VoiceSessionId,
        device_id: DeviceId,
    ) -> Result<VoiceSessionRecord> {
        let record = self.of_device(voice_session_id, device_id)?.clone();
        self.live.remove(voice_session_id.get().as_bytes());
        self.slots.remove(voice_session_id.get().as_bytes());
        Ok(record)
    }

    /// Ends every voice session running under one grant, and returns them.
    ///
    /// Revoking a standing voice grant revokes its descendants, so the calls running under it stop
    /// being authorised at the same moment. This is the registry's half of that.
    pub fn stop_under(&mut self, grant_id: GrantId) -> Vec<VoiceSessionRecord> {
        let ending: Vec<VoiceSessionRecord> = self
            .live
            .values()
            .filter(|record| record.grant_id == grant_id || record.parent_grant_id == grant_id)
            .cloned()
            .collect();
        for record in &ending {
            self.live.remove(record.voice_session_id.get().as_bytes());
            self.slots.remove(record.voice_session_id.get().as_bytes());
        }
        ending
    }

    /// Starts a composition in this voice session's slot at `offset_ms`, dropping what the slot
    /// held, and returns its generation. Returns nothing when a composition at or after that offset
    /// has already started: a late one never replaces a later one.
    ///
    /// # Errors
    ///
    /// Returns a refusal when there is no such voice session, or it belongs to another device.
    pub fn begin_composition(
        &mut self,
        voice_session_id: VoiceSessionId,
        device_id: DeviceId,
        offset_ms: u64,
    ) -> Result<Option<u64>> {
        self.of_device(voice_session_id, device_id)?;
        Ok(self
            .slots
            .entry(*voice_session_id.get().as_bytes())
            .or_default()
            .begin(offset_ms))
    }

    /// Ends a composition that came to nothing, unless a newer one has started.
    pub fn abandon_composition(&mut self, voice_session_id: VoiceSessionId, generation: u64) {
        if let Some(slot) = self.slots.get_mut(voice_session_id.get().as_bytes()) {
            slot.abandon(generation);
        }
    }

    /// Holds `draft` for the composition of `generation`. False when the voice session has ended,
    /// or a newer composition has started since: the late answer holds nothing.
    pub fn hold_draft(
        &mut self,
        voice_session_id: VoiceSessionId,
        generation: u64,
        draft: Draft,
    ) -> bool {
        self.slots
            .get_mut(voice_session_id.get().as_bytes())
            .is_some_and(|slot| slot.hold(generation, draft))
    }

    /// Drops the draft that the delegation `delegation_id` composed, when it is the one held.
    pub fn forget_draft_of(
        &mut self,
        voice_session_id: VoiceSessionId,
        delegation_id: &kr_protocol::voice::VoiceDelegationId,
    ) {
        if let Some(slot) = self.slots.get_mut(voice_session_id.get().as_bytes()) {
            slot.forget(delegation_id);
        }
    }

    /// Checks a confirmation against this voice session's draft and, when it names that draft,
    /// takes it, in one step.
    ///
    /// # Errors
    ///
    /// Returns a refusal when there is no such voice session or it belongs to another device, and
    /// the reason when the confirmation takes no draft.
    pub fn take_draft(
        &mut self,
        voice_session_id: VoiceSessionId,
        device_id: DeviceId,
        confirming: &Confirming,
    ) -> Result<std::result::Result<Draft, NotTaken>> {
        self.of_device(voice_session_id, device_id)?;
        Ok(self
            .slots
            .get_mut(voice_session_id.get().as_bytes())
            .map_or(Err(NotTaken::NoDraft), |slot| slot.take(confirming)))
    }

    /// How many voice sessions are live.
    #[must_use]
    pub fn len(&self) -> usize {
        self.live.len()
    }

    /// Returns true when none is live.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }

    /// Every live voice session, oldest identity first.
    pub fn iter(&self) -> impl Iterator<Item = &VoiceSessionRecord> {
        self.live.values()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpret::PromptBody;
    use kr_protocol::agent::{AgentMutationTarget, AgentSubject};
    use kr_protocol::ids::{AgentBindingRevision, ApplicationInstanceId};
    use kr_protocol::scalars::Uuid;
    use kr_protocol::voice::VoiceDelegationId;

    fn voice_session(byte: u8) -> VoiceSessionId {
        VoiceSessionId::new(Uuid::from_bytes([byte; 16]))
    }

    fn device(byte: u8) -> DeviceId {
        DeviceId::new(Uuid::from_bytes([byte; 16]))
    }

    fn grant(byte: u8) -> GrantId {
        GrantId::new(Uuid::from_bytes([byte; 16]))
    }

    fn session(byte: u8) -> SessionId {
        SessionId::new(Uuid::from_bytes([byte; 16]))
    }

    fn started(sessions: &mut VoiceSessions) -> VoiceSessionRecord {
        sessions.start(NewVoiceSession {
            voice_session_id: voice_session(1),
            device_id: device(2),
            grant_id: grant(3),
            parent_grant_id: grant(4),
            session_ids: [session(5), session(6)].into_iter().collect(),
            call_id: Some("call-1".to_owned()),
            provider: None,
            started_at_ms: 1_000,
            closes_at_ms: 2_000,
            disclosure: vec!["The service can read this call.".to_owned()],
        })
    }

    #[test]
    fn a_voice_session_belongs_to_the_device_that_started_it() {
        let mut sessions = VoiceSessions::new();
        started(&mut sessions);
        assert!(sessions.of_device(voice_session(1), device(2)).is_ok());
        let error = sessions
            .of_device(voice_session(1), device(9))
            .expect_err("another device gets nothing");
        assert_eq!(error.reason(), Some(VoiceRefusal::UnknownVoiceSession));
        assert!(
            !error.to_string().contains("another device"),
            "a refusal does not say whose call it is"
        );
    }

    #[test]
    fn stopping_a_voice_session_leaves_its_terminal_sessions_alone() {
        let mut sessions = VoiceSessions::new();
        started(&mut sessions);
        let stopped = sessions.stop(voice_session(1), device(2)).expect("stopped");
        assert_eq!(stopped.session_ids.len(), 2);
        assert!(sessions.is_empty());
        // Nothing in this registry closes a terminal session, and nothing here can.
        assert!(sessions.of_device(voice_session(1), device(2)).is_err());
    }

    /// A draft for session 5, as a composition's host answer would hold it.
    fn a_draft() -> Draft {
        Draft {
            text: PromptBody::new("fix the tests").expect("a prompt body"),
            destination: session(5),
            number: 1,
            delegation_id: VoiceDelegationId::new("item_one").expect("an opaque identifier"),
            offset_ms: 3_000,
            stored_at_ms: 3_500,
            readback_bytes: 40,
            target: AgentMutationTarget {
                subject: AgentSubject {
                    session_id: session(5),
                    application_instance_id: ApplicationInstanceId::new(Uuid::from_bytes([7; 16])),
                },
                binding_revision: AgentBindingRevision::new(3),
            },
        }
    }

    #[test]
    fn a_composition_in_flight_holds_no_draft_once_its_voice_session_stops() {
        let mut sessions = VoiceSessions::new();
        started(&mut sessions);
        let live = sessions
            .begin_composition(voice_session(1), device(2), 3_000)
            .expect("the voice session is live")
            .expect("the first composition begins");
        assert!(
            sessions.hold_draft(voice_session(1), live, a_draft()),
            "a live voice session holds the draft of its newest composition"
        );
        let generation = sessions
            .begin_composition(voice_session(1), device(2), 6_000)
            .expect("the voice session is live")
            .expect("a later composition begins");
        sessions.stop(voice_session(1), device(2)).expect("stopped");
        assert!(
            !sessions.hold_draft(voice_session(1), generation, a_draft()),
            "the host's answer after the call ended holds nothing"
        );
    }

    #[test]
    fn a_composition_in_flight_holds_no_draft_once_its_grant_is_revoked() {
        let mut sessions = VoiceSessions::new();
        started(&mut sessions);
        let generation = sessions
            .begin_composition(voice_session(1), device(2), 3_000)
            .expect("the voice session is live")
            .expect("the composition begins");
        assert_eq!(sessions.stop_under(grant(4)).len(), 1);
        assert!(
            !sessions.hold_draft(voice_session(1), generation, a_draft()),
            "the host's answer after the grant was revoked holds nothing"
        );
    }

    #[test]
    fn revoking_the_standing_grant_ends_the_calls_under_it() {
        let mut sessions = VoiceSessions::new();
        started(&mut sessions);
        sessions.start(NewVoiceSession {
            voice_session_id: voice_session(7),
            device_id: device(2),
            grant_id: grant(8),
            parent_grant_id: grant(4),
            session_ids: [session(5)].into_iter().collect(),
            call_id: None,
            provider: None,
            started_at_ms: 1_000,
            closes_at_ms: 2_000,
            disclosure: Vec::new(),
        });
        let ended = sessions.stop_under(grant(4));
        assert_eq!(ended.len(), 2);
        assert!(sessions.is_empty());
    }
}
