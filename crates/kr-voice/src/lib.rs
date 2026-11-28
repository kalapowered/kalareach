//! The KalaReach voice coordinator.
//!
//! Section 2 ¶6 puts the voice coordinator on the host and gives voice processing an explicit
//! data-access boundary, separate from the encryption of terminal transport. This crate is that
//! coordinator, and the boundary is stated here and enforced by its types.
//!
//! # The data-access boundary
//!
//! **What the coordinator may read.** Two things. The first is content a host has already passed
//! through the shared host-side history filter at `Surface::VoiceContext`, under a viewer scope
//! built from the requesting device's own grant. The seam that delivers it ([`ContextSource`])
//! takes that grant and nothing else, so there is no shape of call that asks for the host owner's
//! broader history. The coordinator then applies the grant's history lower bound a second time to
//! every item it was handed, except that it does not ask how old a decision waiting on a person
//! is: a caller that filtered incorrectly does not get its mistake past this crate. The second is
//! the bounded fragments of what the person said, which the paired device hands over with each
//! delegation and the coordinator reads once, with a grammar of its own ([`interpret`]). It keeps
//! the digest of a delegation, and the action and session it read, and nothing that says what was
//! said, with one exception: a prompt a person composed by voice. The coordinator holds it as one
//! bounded [`Draft`] per voice session, in memory only, until it is confirmed, replaced, expired
//! or dropped, and it leaves with the voice session. It is never stored, never logged, and never in
//! a retained answer.
//!
//! **What the coordinator may send.** The bounded selection of section 15 ¶12 — session
//! description, working directory, active application, pending decision summaries and the last
//! twenty semantic messages, capped at eight thousand text tokens — plus whatever content classes
//! the person explicitly selected. Environment variables and raw terminal scrollback are excluded
//! until selected, and the exclusion is a closed vocabulary
//! ([`kr_protocol::voice::VoiceContextClass`]) rather than a rule to remember. File contents and
//! attachment bytes are excluded from every call and cannot be selected: nothing on a host reads
//! them for one. Configured secret patterns are replaced on the way out; that is a **secondary**
//! measure and this crate says so beside every selection it produces, because filtering does not
//! prove the remainder holds no secrets.
//!
//! **Where it sends it.** To the paired client that asked, and nowhere else. The host does not
//! reach the managed broker with context: section 15 ¶9 routes selected context and host results
//! from the paired client to the broker as bounded context requests, and the only broker calls this
//! crate makes are reading the terms it publishes, creating the call and ending it.
//!
//! **What the managed operator can see.** The trusted sideband receives transcripts and reflected
//! audio, so the operator has technical access to the conversation even though media travels
//! directly between the device and the provider, and it can see whatever this host selected. The
//! service states that in its own words, and this crate carries them unchanged to where the choice
//! is made rather than to a policy page: before a call, with the call, and beside every selection.
//!
//! **What is never authority.** A transcript, a provider delegation identifier and a model
//! statement that the user agreed to something are all content, and section 19 says content is
//! never authority. Every effect this crate proposes is decided against a grant in the host's one
//! authority store, and the actions that need a confirmation on an unlocked screen need a
//! signature from the paired device's identity key, which no provider text can produce.
//!
//! # A voice session is not a shell session
//!
//! [`VoiceSessions`] holds voice sessions with their own identities and their own lives. Stopping
//! one revokes the voice grant it runs under, immediately and independently of the broker's
//! billing finalisation, and leaves every terminal session it reached running.
//!
//! # What this crate does not do
//!
//! It opens no store, holds no connection but the broker client, and performs no host effect. It
//! reads through [`ContextSource`], decides against the grants [`VoiceAuthority`] gives it, and
//! proposes through [`ActionSubmitter`]. The host implements those three, and the host's own
//! checks run afterwards exactly as they do for a typed request: the coordinator proposes and the
//! worker validates normally.

#![forbid(unsafe_code)]

/// The managed voice broker contract, re-exported.
///
/// A host that hosts this coordinator needs the broker's types to configure one, and re-exporting
/// them here is what keeps the dependency edge pointing one way: `kr-controller` depends on
/// `kr-voice`, and `kr-voice` depends on `kr-client`.
pub use kr_client::services::voice as broker;

pub mod confirm;
pub mod context;
pub mod delegate;
pub mod draft;
pub mod error;
pub mod grant;
pub mod interpret;
pub mod seams;
pub mod session;

pub use crate::confirm::{ConfirmationLedger, issue_confirmation, verify_confirmation};
pub use crate::context::{
    ITEM_FRAMING_BYTES, OPENING_FRAMING_BYTES, SecretPatterns, Selection, select_context,
    token_bound,
};
pub use crate::delegate::{
    CallEndObserver, Coordinator, HostCallTarget, Proposal, UnclosedCall, narrower_history,
};
pub use crate::draft::{
    Confirming, DRAFT_LIFE_MS, Draft, NotTaken, PHONE_LEAD_BYTES, PromptSubmission, READBACK_BYTES,
    READBACK_FLOOR_MS, READBACK_FLOOR_PER_BYTE_MS, floor_ms, readback,
};
pub use crate::error::{Result, VoiceError};
pub use crate::grant::{
    GrantBinding, VoiceGrantPlan, permits, permitted_actions, plan_voice_grant,
};
pub use crate::interpret::{
    DelegationInterpreter, GrammarInterpreter, Interpretation, Misread, PromptBody,
    SpokenDestination, VerifiedApprovalAnswer,
};
pub use crate::seams::{
    ActionSubmitter, Admission, AfterDeferred, BrokerEffect, ContextItem, ContextRequest,
    ContextSource, Fence, GatheredContext, HostReceipt, Replaced, Revoked, SelectedItem, Unbounded,
    VoiceAuthority, VoiceFuture, WithheldRun,
};
pub use crate::session::{NewVoiceSession, VoiceSessionRecord, VoiceSessions};
