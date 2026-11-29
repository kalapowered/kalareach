//! The one prompt a voice session holds between composing it and sending it.
//!
//! A person composes a prompt by speaking it, hears it read back whole, and sends it with a
//! confirmation that names the session it goes to. Between the two the host holds the text in this
//! module's [`Draft`], in memory and nowhere else: one per voice session, never stored, never
//! logged (its `Debug` prints nothing of it), gone when the voice session ends, when another prompt
//! is composed, when a confirmation takes it, and when a confirmation finds it older than
//! [`DRAFT_LIFE_MS`]. No timer removes it: an old draft stays in memory until one of these.
//!
//! **What a draft is bound to.** The text, the session it is for, the agent instance and revision
//! the host read when it was composed, and the delegation that composed it travel as one value. A
//! confirmation is checked against that value and takes it in the same step, under the coordinator's
//! lock, so a draft that was replaced, expired or taken is never read again by a late answer, and
//! two confirmations of one draft send it once.
//!
//! **Order.** Composing a prompt asks the host, and the host's answer can come after a later
//! composition has started. Each composition takes a generation from the voice session's slot when
//! it starts, and only an answer that still carries the slot's generation holds a draft; a
//! composition with an offset at or before the newest one is refused, so a late composition never
//! replaces a later one.
//!
//! **What this does not know.** The host cannot prove the model spoke the read-back or that the
//! person heard it: an acknowledgement proves a message reached the model, not playback. The floor a
//! confirmation has to clear after a composition's offset is a timing heuristic. It refuses a
//! confirmation said before a read-back could have ended, and a read-back that the model delays can
//! pass it.

use std::fmt;

use kr_protocol::agent::AgentMutationTarget;
use kr_protocol::ids::SessionId;
use kr_protocol::scalars::Digest256;
use kr_protocol::voice::{VOICE_APPEND_BYTES, VoiceDelegationId};

use crate::interpret::PromptBody;

/// The age, in milliseconds on the host's clock, past which a confirmation refuses a draft and
/// drops it. It is checked only when a confirmation arrives: no timer removes an old draft.
pub const DRAFT_LIFE_MS: u64 = 2 * 60 * 1_000;

/// The least time after a composition's offset before a confirmation is taken, in milliseconds: a
/// heuristic for when a read-back could have ended, not proof that it was spoken or heard. A test
/// parameter, not a safety bound.
pub const READBACK_FLOOR_MS: u64 = 1_500;

/// What each byte of the read-back adds to that time, in milliseconds. A test parameter.
pub const READBACK_FLOOR_PER_BYTE_MS: u64 = 60;

/// Bytes the phone puts in front of a host's answer when it tells the model, kept free here.
///
/// The client refuses an append over [`VOICE_APPEND_BYTES`] and does not cut it, so a read-back
/// that took the whole of it would never reach the model while the draft stood held.
pub const PHONE_LEAD_BYTES: usize = 96;

/// The most a read-back, with its own words, may take: the append, less the phone's lead.
pub const READBACK_BYTES: usize = VOICE_APPEND_BYTES - PHONE_LEAD_BYTES;

/// What the host tells the model to read aloud for a draft: the session and the text, framed.
///
/// The frame holds no word that a person says to send the prompt, so that a model reading it aloud
/// and a speaker that lets it be heard again do not say a confirmation.
#[must_use]
pub fn readback(number: u64, text: &str) -> String {
    format!("Draft for session {number}: {text} End of draft.")
}

/// The least a confirmation's first word may start after the composition's offset, for a read-back
/// of `bytes` bytes, in milliseconds.
#[must_use]
pub const fn floor_ms(bytes: usize) -> u64 {
    READBACK_FLOOR_MS.saturating_add((bytes as u64).saturating_mul(READBACK_FLOOR_PER_BYTE_MS))
}

/// A composed prompt, held until it is confirmed, replaced, expired or dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct Draft {
    /// What the person said.
    pub(crate) text: PromptBody,
    /// The session it is for.
    pub(crate) destination: SessionId,
    /// That session's display number, as the read-back named it.
    pub(crate) number: u64,
    /// The delegation that composed it.
    pub(crate) delegation_id: VoiceDelegationId,
    /// Where on the call's timeline that delegation happened, in milliseconds.
    pub(crate) offset_ms: u64,
    /// When the host held it, on the host's clock, in milliseconds.
    pub(crate) stored_at_ms: u64,
    /// The bytes of the read-back, which size the floor.
    pub(crate) readback_bytes: usize,
    /// The agent instance and the revision the host read when it was composed.
    pub(crate) target: AgentMutationTarget,
}

impl fmt::Debug for Draft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Draft(..)")
    }
}

/// What a confirmation asks of the draft it names.
#[derive(Clone, Copy, Debug)]
pub struct Confirming {
    /// The session the confirmation named.
    pub destination: SessionId,
    /// Where the first word of the confirmation starts on the call's timeline, in milliseconds.
    pub first_start_ms: u64,
    /// The host's clock, in milliseconds.
    pub now_ms: u64,
}

/// Why a confirmation took no draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotTaken {
    /// This voice session holds no draft: none was composed, it was replaced and not read back,
    /// or it was taken.
    NoDraft,
    /// It was held, and its life ran out.
    Expired,
    /// It is for a different session from the one the confirmation named.
    OtherDestination,
    /// The confirmation was said before a read-back of the draft could have ended.
    BeforeTheReadBack,
}

/// What a draft is forwarded as: the text, what it is bound to, and the instance it is sent to.
#[derive(Clone, PartialEq, Eq)]
pub struct PromptSubmission {
    /// The text to send.
    pub text: PromptBody,
    /// The digest of everything the draft is bound to.
    pub digest: Digest256,
    /// The agent instance and the revision the host read when the prompt was composed.
    pub target: AgentMutationTarget,
}

impl fmt::Debug for PromptSubmission {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PromptSubmission")
            .field("text", &"..")
            .field("digest", &self.digest)
            .field("target", &self.target)
            .finish()
    }
}

/// One voice session's place for its draft.
#[derive(Debug, Default)]
pub(crate) struct Slot {
    /// How many compositions this voice session has started. A draft is held only by the
    /// composition that holds the newest.
    generation: u64,
    /// Where the newest composition's delegation happened, in milliseconds.
    newest_offset_ms: Option<u64>,
    state: State,
}

#[derive(Debug, Default)]
enum State {
    /// Nothing is held and nothing is being composed.
    #[default]
    Empty,
    /// A composition is waiting for the host's answer.
    Composing,
    /// A draft is held.
    Held(Box<Draft>),
}

impl Slot {
    /// Starts a composition at `offset_ms`, dropping what the slot held, and returns its
    /// generation; nothing when a composition at or after that offset has already started.
    pub(crate) fn begin(&mut self, offset_ms: u64) -> Option<u64> {
        if self
            .newest_offset_ms
            .is_some_and(|newest| offset_ms <= newest)
        {
            return None;
        }
        self.generation += 1;
        self.newest_offset_ms = Some(offset_ms);
        self.state = State::Composing;
        Some(self.generation)
    }

    /// Ends a composition that came to nothing, unless a newer one has started.
    pub(crate) fn abandon(&mut self, generation: u64) {
        if self.generation == generation {
            self.state = State::Empty;
        }
    }

    /// Holds `draft` for the composition of `generation`, and says whether it still could.
    pub(crate) fn hold(&mut self, generation: u64, draft: Draft) -> bool {
        if self.generation != generation || !matches!(self.state, State::Composing) {
            return false;
        }
        self.state = State::Held(Box::new(draft));
        true
    }

    /// Drops the draft that `delegation_id` composed, when it is the one held.
    pub(crate) fn forget(&mut self, delegation_id: &VoiceDelegationId) {
        if matches!(&self.state, State::Held(draft) if &draft.delegation_id == delegation_id) {
            self.state = State::Empty;
        }
    }

    /// Checks `confirming` against the held draft and, when it names that draft, takes it: one
    /// step, so a draft is checked and consumed together and cannot be taken twice.
    pub(crate) fn take(&mut self, confirming: &Confirming) -> Result<Draft, NotTaken> {
        let State::Held(held) = &self.state else {
            return Err(NotTaken::NoDraft);
        };
        if confirming.now_ms >= held.stored_at_ms.saturating_add(DRAFT_LIFE_MS) {
            self.state = State::Empty;
            return Err(NotTaken::Expired);
        }
        if held.destination != confirming.destination {
            return Err(NotTaken::OtherDestination);
        }
        // The floor is never zero, so a confirmation that starts at or before the composition's own
        // offset is before the read-back too.
        if confirming.first_start_ms < held.offset_ms.saturating_add(floor_ms(held.readback_bytes))
        {
            return Err(NotTaken::BeforeTheReadBack);
        }
        match std::mem::take(&mut self.state) {
            State::Held(draft) => Ok(*draft),
            State::Empty | State::Composing => Err(NotTaken::NoDraft),
        }
    }
}
