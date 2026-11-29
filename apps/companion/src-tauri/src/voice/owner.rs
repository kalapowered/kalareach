//! The task that owns one call from the moment it is asked for to the moment it is over.
//!
//! One task, so that nothing about a call is decided in two places: it reads the news native code
//! tells, the control's news, the person's commands and the clock, and it ends the call by one
//! procedure whatever the cause. The steps of a start run in it too, so a page that is loaded
//! again, a command that is dropped or a news item that arrives in the middle of a step changes
//! nothing about who ends the call.
//!
//! # What a start does, in order
//!
//! The account's token for the voice scope is checked before anything is created or asked. Native
//! code opens the call (the microphone question), makes the offer, and the host is asked to start
//! the call with it. **From the moment the host answers that a call exists, every way out goes
//! through the end procedure**, which stops the media, revokes the grant at the host and finalises
//! the call at the voice service. Then the answer is applied, the call is permitted, and the
//! control is opened at the service the account is signed in at.
//!
//! # What an end does, whatever the cause
//!
//! The media stops and the host is asked to revoke the call's grant, both at once and each with
//! its own bound: a native stop that does not return never holds a revocation, and a revocation
//! that is not answered never holds the media. The host's answer, a refusal and a silence are
//! kept apart in what the screen reads: only an answer says the grant is revoked, and a silence
//! leaves the revocation owed until the moment the call would have closed. The control is asked to
//! close the call at the voice service as the end begins, and its news is read meanwhile; the
//! service's own HTTP route is the fallback once the host has answered. The screen does not wait
//! for the service.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use companion_platform::call::{
    CallEvent, CallEvents, CallFailure, CallId, CallPlatform, CaptureProof, CaptureState,
    ConnectionState, FailureKind, Heard, Held, Mute,
};
use kr_client::ClientError;
use kr_client::Session;
use kr_client::Settled;
use kr_client::pairing::owner::CeremonyOutcome;
use kr_client::services::AccountTokenSource;
use kr_client::services::account::{AccountStatus, SignedInAccount};
use kr_client::services::voice::{VOICE_SCOPE, VoiceControlEvent, same_origin};
use kr_client::services::voice_control::{
    AttemptFailure, ControlEnd, ControlNews, ControlTarget, OpeningContextSent, SendError,
    VoiceControl,
};
use kr_client::session::ComposedMutation;
use kr_protocol::ids::{ActionId, VoiceSessionId};
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, U64};
use kr_protocol::voice::{
    FragmentText, TranscriptFragment, VoiceContextParams, VoiceDelegateParams, VoiceDelegateResult,
    VoiceDelegationId, VoiceDelegationOutcome, VoiceSessionControl, VoiceSessionDescriptor,
    VoiceStartOutcome, VoiceStartParams, VoiceStartResult,
};
use kr_protocol::voice_host::{VoiceContextState, VoiceNote};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

mod ceremony;
mod context;
pub(super) mod control;
#[cfg(test)]
mod note_tests;

use self::context::{ContextProgress, ContextSend};
use self::control::{CallControl, CallNews, ControlFeed, Said};
use super::advice::MuteAdvice;
use super::cause::{Cause, HOST_FOUND_CLOSED, HOST_SILENT_SETTLED, unsettled_words};
use super::delegation::{Cause as Why, Frozen, Gate, Record, Told};
use super::host::{
    CallHost, Delivered, Exchange, Handover, HostReach, Pairing, ask_again, hand_over, has_ended,
    revoke_over,
};
use super::host_control::{
    CloseEvidence, CloseWord, ContextQueued, HostControl, HostEnding, HostLimits, HostNews,
    HostSendError, PollLimits, SessionLink, final_close_word,
};
use super::provider;
use super::view::{DelegationRow, EndedView, HostEnd, OwedView, ProblemKind, VoiceCallState};
use super::{
    CallProvider, Closed, Cmd, NoteKey, ServiceCall, Shared, StartRequest, Started, Timings, now_ms,
};
use crate::commands::{MUTATION_TTL, NoPreconditions};
use crate::connection::Unopened;
use crate::error::{CommandError, Result};

/// What a person is told, once, of the same.
const SPEECH_TAINTED_PERSON: &str = "This call can no longer act on spoken requests: part of what \
    was said may not have been heard or read. Nothing more is asked of the computer by voice in \
    this call.";

/// What an end says when the host's news of the call overflowed: what the call did, or how it ended,
/// is then not all known.
const NEWS_LOST: &str = "This phone did not receive all of the host's news about the call, so some of \
    what the call did may not be shown.";

/// What an end says of requests that may have been written and not answered.
pub(super) const REQUESTS_UNSETTLED: &str = "A request you spoke may or may not have been carried out: look \
    at the session list.";

/// What a person is told while the check of a host path that was lost does not reach the host, in the
/// place of what an earlier check said.
const HOST_NOT_REACHED: &str =
    "The host could not be reached. So it is not known whether the host still has the call.";

/// What a person is told of a revocation a process left owed while a call ran: it ended, and may
/// not have told the host.
const STANDING_WORDS: &str = "This device was in this call when it last ran, and may not have told \
    the host the call was over.";

/// The most delegation identifiers a call remembers having answered.
const ANSWERED: usize = 256;

/// What a task that the owner started tells it.
enum Internal {
    /// The answer to a sign of life.
    Alive(std::result::Result<Held, CallFailure>),
    /// What the host path came to: back on this connection, or what the host said.
    Probed(Probe),
    /// What native code's capture proof said, when the delegation `id` asked for it with a marker.
    Proof {
        id: String,
        result: std::result::Result<CaptureProof, CallFailure>,
    },
    /// What came of handing the delegation `id` to the host.
    Delivered { id: String, exchange: Box<Exchange> },
    /// What the person's ceremony came to, for the confirmation `generation` of the delegation `id`.
    Ceremony {
        id: String,
        generation: u64,
        outcome: CeremonyOutcome,
    },
    /// The number of the session the confirmation `generation` of the delegation `id` is for could
    /// not be read from the host (no answer in time, a refusal, or an answer for another session),
    /// so the ceremony was not started.
    Unnamed { id: String, generation: u64 },
    /// What native code's capture proof said, when the confirmation `generation` of the delegation
    /// `id` asked for it with a marker after the ceremony.
    SealProof {
        id: String,
        generation: u64,
        result: std::result::Result<CaptureProof, CallFailure>,
    },
    /// What the host answered when asked again about the delegation `id`, if it did.
    Asked {
        id: String,
        result: Option<Box<VoiceDelegateResult>>,
    },
    /// Whether the model was told a delegation was not acted on.
    Told { delegation_id: String, told: bool },
    /// What came of giving the call the host's default context.
    Opened(Opened),
    /// What the host answered when asked whether its own side channel heard the delegation `id`: the
    /// offset it heard it at, and none when it had not.
    HostHeard { id: String, offset_ms: Option<u64> },
}

/// How giving a call the host's default context came out.
enum Opened {
    /// The call was given all of it.
    Given,
    /// The host did not give the selection.
    NotRead,
    /// The voice service confirmed `accepted` of the `total` parts of it, and the next was
    /// refused or not sent, or, when `uncertain`, was sent and never answered: the service may or
    /// may not have taken it.
    Sent {
        accepted: usize,
        total: usize,
        uncertain: bool,
    },
    /// The call ended before it was all given.
    Cut,
    /// The host's sender took the selection and will write `appends` appends; how it goes arrives
    /// as the host's news.
    Queued(ContextQueued),
    /// The host's sender did not take the selection.
    HostRefused,
    /// The host did not say whether its sender took the selection.
    HostUnanswered,
    /// The host's sender stopped after `appended` of its `of` appends, and when `unconfirmed` the
    /// provider did not say whether it took the next.
    HostStopped {
        appended: u32,
        of: u32,
        unconfirmed: bool,
    },
}

impl Opened {
    /// Whether this tells of the opening anything that the host's news of its send, when the news
    /// has finished or stopped the send, did not. A reply that failed and a call that ended before
    /// the reply came say only that the reply is missing: the progress the news gave governs them as
    /// it governs a reply that came late.
    fn applies_after(&self, send: Option<&ContextSend>) -> bool {
        let reply_missing = matches!(self, Self::Cut | Self::HostRefused | Self::HostUnanswered);
        !(reply_missing && send.is_some_and(ContextSend::is_over))
    }

    /// What giving the context came to, from what the control sent of it.
    fn of(sent: &OpeningContextSent) -> Self {
        let Some(stopped_by) = &sent.stopped_by else {
            return Self::Given;
        };
        Self::Sent {
            accepted: sent.accepted,
            total: sent.total,
            // An answer that never came is not a refusal: the part may have reached the model.
            uncertain: matches!(stopped_by, SendError::Lost | SendError::Unanswered),
        }
    }

    /// What is logged and what a person is told when the call was not given all of the context,
    /// and nothing when it was.
    fn problem(&self) -> Option<(&'static str, String)> {
        match self {
            Self::Given => None,
            Self::NotRead => Some((
                "the host did not give it",
                "This call was not given all of the host's context for its session: the host did \
                 not give it."
                    .to_owned(),
            )),
            Self::Sent {
                accepted,
                total,
                uncertain: true,
            } => Some((
                "the voice service did not say whether it took the next part",
                format!(
                    "This call may not have been given all of the host's context for its session: \
                     the voice service confirmed {accepted} of its {total} parts, and did not say \
                     whether it took the next."
                ),
            )),
            Self::Sent { accepted: 0, .. } => Some((
                "the voice service did not take any of it",
                "This call was not given all of the host's context for its session: the voice \
                 service did not take any of it."
                    .to_owned(),
            )),
            Self::Sent {
                accepted, total, ..
            } => Some((
                "the voice service took part of it",
                format!(
                    "This call was given part of the host's context for its session: the voice \
                     service took {accepted} of its {total} parts and not the next."
                ),
            )),
            Self::Queued(_) => None,
            Self::HostRefused => Some((
                "the host did not take the selection",
                "This call was not given the host's context for its session: the host did not \
                 accept the request to send it."
                    .to_owned(),
            )),
            Self::HostUnanswered => Some((
                "the host did not say whether it took the selection",
                "This call may not have been given the host's context for its session: the host \
                 did not say whether it accepted the request to send it."
                    .to_owned(),
            )),
            Self::HostStopped {
                appended: 0,
                unconfirmed: false,
                ..
            } => Some((
                "the host stopped before it sent any of it",
                "This call was not given the host's context for its session: the host stopped \
                 before it sent any of it."
                    .to_owned(),
            )),
            Self::HostStopped {
                appended,
                of,
                unconfirmed: true,
            } => Some((
                "the provider did not say whether it took the next part",
                format!(
                    "This call may not have been given all of the host's context for its \
                     session: the host sent {appended} of its {of} parts and did not learn \
                     whether OpenAI took the next."
                ),
            )),
            Self::HostStopped { appended, of, .. } => Some((
                "the host stopped sending it",
                format!(
                    "This call was given part of the host's context for its session: the host \
                     sent {appended} of its {of} parts and then stopped."
                ),
            )),
            Self::Cut => Some((
                "the call ended while it was being given",
                "This call ended while it was being given the host's context for its session, so \
                 it was not given all of it."
                    .to_owned(),
            )),
        }
    }
}

/// What the check of a host path that was lost came to.
enum Probe {
    /// The host answered on this connection.
    Back(Arc<Session>),
    /// The host answered with a refusal.
    Refused(String),
    /// The connection was not opened for a reason that is no loss of contact: the host has no room
    /// for another connection from this computer, this computer holds as many as it keeps, or the
    /// host or this device refused the connection or a request on it. The reason, in words. It is
    /// not out of contact, and not back.
    NotOpened(String),
    /// The host could not be reached yet.
    Unreached,
}

/// What a call is started with.
pub(super) struct Launch {
    pub(super) id: u64,
    pub(super) request: StartRequest,
    pub(super) reach: Arc<dyn HostReach>,
    pub(super) tokens: Arc<SignedInAccount>,
    pub(super) inbox: mpsc::Receiver<Cmd>,
    pub(super) reply: oneshot::Sender<Result<Started>>,
}

/// Owns one call from its start to its end.
pub(super) async fn drive(shared: Arc<Shared>, launch: Launch) {
    let Launch {
        id,
        request,
        reach,
        tokens,
        inbox,
        reply,
    } = launch;
    let mut owner = Owner::new(id, shared, reach, tokens, inbox);
    // The record of this call begins when the start is taken, so that whatever the start comes to,
    // from the first step on, is this call's and not the one before it.
    owner.view(|state| state.begin(id));
    match owner.start(request).await {
        Ok(Outcome::Live(started)) => {
            // A start whose asker is gone is a call nobody will hang up: it is ended.
            if reply.send(Ok(started)).is_err() {
                owner
                    .end(Cause::Step(
                        "the page that asked for the call went away before it began".to_owned(),
                    ))
                    .await;
            } else {
                owner.running().await;
            }
        }
        Ok(Outcome::Over(started)) => {
            owner.finish_without_call(declined_words(&started));
            let _ = reply.send(Ok(started));
        }
        Err(error) => {
            owner.finish_without_call(Some(plain_words(&error)));
            let _ = reply.send(Err(error));
        }
    }
    // However the owner came to be done, nobody is left waiting on it: what is queued is answered,
    // and a command sent from now on is turned away at once.
    owner.close_inbox(&Closed {
        local: true,
        host: HostEnd::NotNeeded,
    });
    owner.shared.release(owner.id);
    owner.shared.forget_emergency(owner.id);
}

/// How long a start stays acceptable to the host. A call on the host's own key is created at the
/// provider after the host admits the start (the creation may take 30 seconds and a hang-up 15
/// more), so its start is asked for no less than 45 seconds: an admission that lapses before the
/// provider answers would leave a call nobody asked for.
const OWN_KEY_START_TTL: kr_protocol::scalars::DurationMs =
    kr_protocol::scalars::DurationMs::new(60_000);

/// The time to live a start of this provider asks for.
fn start_ttl(provider: CallProvider) -> kr_protocol::scalars::DurationMs {
    match provider {
        CallProvider::Managed => MUTATION_TTL,
        CallProvider::OwnKey => OWN_KEY_START_TTL,
    }
}

/// A failure's words without the protocol code that a host's message begins with: a person reads
/// the words, and the code is for the page's own branching.
fn plain_words(error: &CommandError) -> String {
    let prefix = format!("{}: ", error.code.as_str());
    error
        .message
        .strip_prefix(&prefix)
        .unwrap_or(&error.message)
        .to_owned()
}

/// What a person is told of a start that ended with no call, when the answer was not one the owner
/// wrote an end for: the service's or the host's own words.
fn declined_words(started: &Started) -> Option<String> {
    match started {
        Started::Result(result) => match &result.outcome {
            VoiceStartOutcome::Started { .. } => None,
            VoiceStartOutcome::Unavailable { message, .. }
            | VoiceStartOutcome::CreationUnknown { message, .. }
            | VoiceStartOutcome::PreparationChanged { message }
            | VoiceStartOutcome::RateChanged { message, .. } => Some(message.clone()),
        },
        // A receipt does not show whether the host made a call, so no more is said than that this
        // device holds none.
        Started::Receipt(_) => Some(
            "This device holds no call: the host answered with a receipt and not with a call."
                .to_owned(),
        ),
        Started::Unconfirmed { result, .. } => match &result.outcome {
            VoiceStartOutcome::CreationUnknown { message, .. } => Some(message.clone()),
            _ => None,
        },
        // The owner wrote what an unknown start left.
        Started::Unknown { .. } => None,
    }
}

/// What `start` came to.
pub(super) enum Outcome {
    /// A call runs.
    Live(Started),
    /// Nothing runs: the host declined, or could not say.
    Over(Started),
}

/// The task's whole state.
pub(super) struct Owner {
    id: u64,
    shared: Arc<Shared>,
    reach: Arc<dyn HostReach>,
    tokens: Arc<SignedInAccount>,
    inbox: mpsc::Receiver<Cmd>,
    account: watch::Receiver<AccountStatus>,
    internal_tx: mpsc::UnboundedSender<Internal>,
    internal: mpsc::UnboundedReceiver<Internal>,
    /// The grant generation the call started under.
    generation: Option<String>,
    host: Option<CallHost>,
    call: Option<CallId>,
    events: Option<CallEvents>,
    descriptor: Option<VoiceSessionDescriptor>,
    /// The provider the page started the call for.
    provider: CallProvider,
    control: Option<CallControl>,
    control_events: Option<ControlFeed>,
    /// The context the host's sender is writing to the model, from the moment the host took it
    /// until its news says it is done or stopped: one still here when the call ends was cut short.
    context: Option<ContextSend>,
    /// The host's connection a control on the host's methods writes over, which follows the call
    /// when the connection is replaced.
    link: Option<Arc<SessionLink>>,
    /// Set when the host said its news queue overflowed: what the call did is not all known.
    outcomes_uncertain: bool,
    /// Tells the voice service the person's mute, whichever control changed it.
    advice: Option<MuteAdvice>,
    attached_before: bool,
    answered: VecDeque<String>,
    deadline: Pin<Box<tokio::time::Sleep>>,
    host_closed: Pin<Box<dyn Future<Output = ()> + Send + Sync>>,
    host_lost: bool,
    silent_signs: u32,
    stops: Vec<oneshot::Sender<Closed>>,
    /// Seconds of call the start asked for.
    requested: u32,
    /// When the start was taken: the figure for the first audio runs from it.
    started: Instant,
    /// When the owner gives native code a sign while a step runs.
    signs: tokio::time::Interval,
    /// What would have ended the call while the host was still being asked what became of its
    /// start: the first of them, acted on when the host's answer is known.
    cancelled: Option<Cause>,
    /// Whether native code stopped the call's media before the end procedure ran.
    media_stopped: Option<bool>,
    /// Whether the inbox is closed: nothing more can be read from it.
    inbox_gone: bool,
    /// Whether a look at the host path is under way.
    probing: bool,
    /// Not before when the host path is looked at again, after the host refused to vouch.
    probe_after: Option<Instant>,
    /// The task that gives the call the host's context, from the moment it starts until its
    /// outcome is taken: one that is still here when the call ends was cut short by the end.
    opening: Option<tokio::task::JoinHandle<()>>,
    /// Whether this call hands spoken delegations to the host: fixed as the call begins.
    accepting: bool,
    /// What the provider's data channel said, and whether it lets a request through.
    gate: Gate,
    /// The delegations the provider announced, in order, that are waiting for their time or for
    /// native code's news to be read up to a marker.
    collections: VecDeque<Collection>,
    /// When the first of them is next due.
    collection_due: Pin<Box<tokio::time::Sleep>>,
    /// The markers read in the news, newest last.
    barriers: VecDeque<u64>,
    /// What the voice service announced of each delegation: the offset when it said, with the moment
    /// this device read it, and none when it only listed the identifier.
    announced: VecDeque<(String, Option<(u64, Instant)>)>,
    /// What was written to the host and not answered, by delegation, which a later look at the
    /// host asks about again.
    attempts: HashMap<String, Attempt>,
    /// The delegations whose request was, or may have been, written to the host and has no answer
    /// that says it was done or not done. Kept apart from the rows the screen shows, which a long
    /// call lets go of.
    unsettled: HashSet<String>,
    /// The delegations whose answer was a challenge the host awaits a confirmation for, and where
    /// each confirmation is: the person is being asked, or the news is being read before the
    /// signature is made.
    confirming: HashMap<String, ceremony::Confirming>,
    /// The confirmations whose ceremony is done and that wait for the news to be read up to the
    /// marker of their capture proof.
    sealing: Vec<ceremony::Sealing>,
    /// The delegations whose confirmation was signed and sent, which a second challenge for the
    /// same delegation is not answered by asking the person again.
    signed: HashSet<String>,
    /// The number the next confirmation is given, so that what a ceremony or a proof says of one
    /// that was dropped is not taken for what it says of the one that followed.
    next_confirmation: u64,
    /// Set when nothing not yet written may be written over this connection: the path to the host
    /// was lost, or the call can no longer hand a request over. A fresh one is made when the host
    /// is back, and a request keeps the one it was made under, which stays set once it is.
    unsent: Arc<AtomicBool>,
    /// Set when what was said can no longer be acted on: the gate says the call is tainted, or a
    /// capture proof shows a break. The task that reads the proof taken after a ceremony and the one
    /// that reads the proof taken just before a write set it before they tell the owner, so that no
    /// request waiting for the connection's turn leaves in between. It outlives every connection: a
    /// host that comes back does not clear it.
    tainted: Arc<AtomicBool>,
    /// The connection's flag each delegation was handed over under, which a challenge answered
    /// later is read against: one answered after the path to the host was lost is not put to the
    /// person, whatever the path is by then.
    sent_under: HashMap<String, Arc<AtomicBool>>,
    /// Whether the person and the model were told the call is tainted.
    taint_told: bool,
}

/// A delegation waiting for what was said before it to be read.
struct Collection {
    id: String,
    offset_ms: u64,
    /// When it is due, while it waits.
    due: Instant,
    stage: Stage,
}

/// Where a collection is.
enum Stage {
    /// It waits for the fragments said before it to arrive.
    Waiting,
    /// A capture proof with a marker was asked, and the news is read up to the marker.
    Draining {
        /// The marker the proof answered, when it has.
        token: Option<u64>,
        /// What the proof's record showed, when it has.
        record: Option<Record>,
        /// When the set is refused as not drained.
        until: Instant,
    },
}

impl Stage {
    /// Whether the set can be frozen at `now`: the proof's record and its marker are in hand, the
    /// news was read up to the marker, and the time the news may be read until has not come. A
    /// completion that is handled at or after that time is none, whichever of it and the deadline
    /// the owner handles first: the set is then refused as not drained.
    fn may_freeze(&self, barriers: &VecDeque<u64>, now: Instant) -> bool {
        matches!(
            self,
            Self::Draining {
                token: Some(token),
                record: Some(_),
                until,
            } if barriers.contains(token) && now < *until
        )
    }
}

/// A request written to the host whose answer did not come.
struct Attempt {
    /// The connection that wrote it.
    session: Arc<Session>,
    /// The request as it was composed.
    composed: ComposedMutation,
    /// Whether the host is being asked about it now.
    asking: bool,
}

/// Waits for the next news of the call, or for ever when there is no call.
async fn next_heard(events: &mut Option<CallEvents>) -> Option<Heard> {
    match events {
        Some(events) => events.recv().await,
        None => std::future::pending().await,
    }
}

/// Writes down one failed attempt to attach the control: its kind, and nothing else.
fn write_failed_attempt(why: AttemptFailure) {
    tracing::warn!(kind = why.words(), "a voice control attempt failed");
}

/// What the end of a call makes of one piece of the control's news while the control closes: the
/// end is kept, a failed attempt is written down as it is while the call runs, the host's word of
/// the provider's close is offered to the evidence, and the rest is let go.
fn note_while_closing(news: CallNews, last: &mut Option<ControlEnd>, evidence: &CloseEvidence) {
    match news {
        CallNews::Service(ControlNews::Ended(end)) => *last = Some(end),
        CallNews::Service(ControlNews::AttemptFailed(why)) => write_failed_attempt(why),
        CallNews::Host(HostNews::Ended(HostEnding::Reason { provider_close, .. })) => {
            evidence.offer(provider_close);
        }
        CallNews::Service(_) | CallNews::Host(_) => {}
    }
}

/// Reads to its end what a stopped host control had told, so that the word of the provider's close
/// that it held is in the evidence before the end is recorded. A drain that does not end within
/// `within` is aborted and then awaited, so that nothing of it runs on after the final read.
async fn collect_close_evidence(
    draining: Option<tokio::task::JoinHandle<Option<ControlEnd>>>,
    within: Duration,
) {
    let Some(mut draining) = draining else {
        return;
    };
    if tokio::time::timeout(within, &mut draining).await.is_err() {
        draining.abort();
        let _ = draining.await;
    }
}

/// Starts to read what a control tells while its call closes, until the control is over: the end
/// is kept, and the host's word of the provider's close is offered to `evidence`.
fn drain_control_news(
    mut feed: ControlFeed,
    evidence: &CloseEvidence,
) -> tokio::task::JoinHandle<Option<ControlEnd>> {
    let evidence = evidence.clone();
    tokio::spawn(async move {
        let mut last = None;
        while let Some(news) = feed.next().await {
            note_while_closing(news, &mut last, &evidence);
        }
        last
    })
}

/// The host's word of the provider's close, read once the host's control is stopped and everything
/// it had told is read: its feed ends with the stop, and the drain is given `within`, the time a
/// host is given to answer.
async fn read_the_word_of_a_stopped_control(
    control: Option<&HostControl>,
    draining: Option<tokio::task::JoinHandle<Option<ControlEnd>>>,
    evidence: &CloseEvidence,
    within: Duration,
) -> CloseWord {
    if let Some(control) = control {
        control.stop();
    }
    collect_close_evidence(draining, within).await;
    CloseWord::of(evidence.get())
}

/// Waits for the control's next news, or for ever when there is no control.
async fn next_news(events: &mut Option<ControlFeed>) -> Option<CallNews> {
    match events {
        Some(events) => events.next().await,
        None => std::future::pending().await,
    }
}

fn far_future() -> Pin<Box<tokio::time::Sleep>> {
    Box::pin(tokio::time::sleep_until(
        Instant::now() + Duration::from_secs(60 * 60 * 24 * 365),
    ))
}

/// The word the screen draws a capture state by.
fn capture_word(state: CaptureState) -> String {
    serde_json::to_value(state)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unavailable".to_owned())
}

impl Drop for Owner {
    /// An owner that is gone, however it went, hands nothing more to the host: a request still
    /// waiting for the connection's turn to be written is not written for a call nobody holds.
    fn drop(&mut self) {
        self.unsent.store(true, Ordering::SeqCst);
        self.tainted.store(true, Ordering::SeqCst);
    }
}

impl Owner {
    pub(super) fn new(
        id: u64,
        shared: Arc<Shared>,
        reach: Arc<dyn HostReach>,
        tokens: Arc<SignedInAccount>,
        inbox: mpsc::Receiver<Cmd>,
    ) -> Self {
        let (internal_tx, internal) = mpsc::unbounded_channel();
        let account = tokens.subscribe();
        let timings = shared.timings;
        let accepting = shared.accepts_host_delegations();
        Self {
            id,
            shared,
            reach,
            tokens,
            inbox,
            account,
            internal_tx,
            internal,
            generation: None,
            host: None,
            call: None,
            events: None,
            descriptor: None,
            provider: CallProvider::Managed,
            control: None,
            control_events: None,
            context: None,
            link: None,
            outcomes_uncertain: false,
            advice: None,
            attached_before: false,
            answered: VecDeque::new(),
            deadline: far_future(),
            host_closed: Box::pin(std::future::pending()),
            host_lost: false,
            silent_signs: 0,
            stops: Vec::new(),
            requested: 0,
            started: Instant::now(),
            signs: {
                let mut signs = tokio::time::interval(timings.tick);
                signs.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                signs
            },
            cancelled: None,
            media_stopped: None,
            inbox_gone: false,
            probing: false,
            probe_after: None,
            opening: None,
            accepting,
            gate: Gate::new(),
            collections: VecDeque::new(),
            collection_due: far_future(),
            barriers: VecDeque::new(),
            announced: VecDeque::new(),
            attempts: HashMap::new(),
            unsettled: HashSet::new(),
            confirming: HashMap::new(),
            sealing: Vec::new(),
            signed: HashSet::new(),
            next_confirmation: 0,
            unsent: Arc::new(AtomicBool::new(false)),
            tainted: Arc::new(AtomicBool::new(false)),
            sent_under: HashMap::new(),
            taint_told: false,
        }
    }

    fn platform(&self) -> Arc<dyn CallPlatform> {
        Arc::clone(&self.shared.platform)
    }

    /// Finishes a start that ended with no call: how it ended is written, what is queued is
    /// answered, and the slot is freed, in that order, so that nothing reads a free device with no
    /// end for the start that held it.
    fn finish_without_call(&mut self, words: Option<String>) {
        self.note_not_started(words);
        let closed = Closed {
            local: self.media_stopped.unwrap_or(true),
            host: HostEnd::NotNeeded,
        };
        self.close_inbox(&closed);
        self.shared.record_end(self.id, |_| {}, Vec::new());
        self.shared.release(self.id);
    }

    /// Writes how a start that ended with no call ended, unless the owner already wrote an end for
    /// it: a screen that was loaded again while the start ran finds that answer, in the words the
    /// start's own asker was given, and not the end of the call before.
    fn note_not_started(&self, words: Option<String>) {
        let Some(words) = words else {
            return;
        };
        let (id, local) = (self.id, self.media_stopped.unwrap_or(true));
        self.view(|state| {
            if state.owner != id || state.ended.as_ref().is_some_and(|ended| ended.owner == id) {
                return;
            }
            state.ended = Some(EndedView {
                owner: id,
                cause: "not_started".to_owned(),
                words,
                closed_locally: local,
                host: HostEnd::NotNeeded,
                broker: "not_needed".to_owned(),
            });
        });
    }

    fn view(&self, change: impl FnOnce(&mut VoiceCallState)) {
        change(
            &mut self
                .shared
                .view
                .lock()
                .expect("the view lock is not poisoned"),
        );
    }

    /* ------------------------------------------------------------------------------------- */
    /* Waiting for a step while the call is watched                                          */
    /* ------------------------------------------------------------------------------------- */

    /// Runs `step`, and keeps hearing the person, native code and the account while it runs.
    /// Returns what the step came to, or why the call has to end instead.
    async fn wait<T>(&mut self, step: impl Future<Output = T>) -> std::result::Result<T, Cause> {
        tokio::pin!(step);
        loop {
            tokio::select! {
                out = &mut step => return Ok(out),
                cmd = self.inbox.recv() => {
                    if let Some(cause) = self.before_running(cmd) {
                        return Err(cause);
                    }
                }
                heard = next_heard(&mut self.events) => {
                    if let Some(cause) = self.on_heard(heard).await {
                        return Err(cause);
                    }
                }
                changed = self.account.changed() => {
                    if let Some(cause) = self.on_account(changed.is_ok()) {
                        return Err(cause);
                    }
                }
                // Native code ends a call whose owner gives no sign, and a setup can take long.
                _ = self.signs.tick() => self.give_a_sign(),
            }
        }
    }

    /// Runs `step` to its end while the person, native code and the account are still heard.
    ///
    /// What would end the call is acted on at once for what only this device can do, and the step
    /// goes on: the media stops and a stop is answered, and the first cause is kept for when the
    /// step is over. For a step that must be seen through whatever the person does, such as asking
    /// the host what became of a start.
    async fn wait_through<T>(&mut self, step: impl Future<Output = T>) -> T {
        tokio::pin!(step);
        loop {
            let cause = tokio::select! {
                out = &mut step => return out,
                cmd = self.inbox.recv(), if !self.inbox_gone => {
                    if cmd.is_none() {
                        self.inbox_gone = true;
                    }
                    self.before_running(cmd)
                }
                heard = next_heard(&mut self.events) => self.on_heard(heard).await,
                changed = self.account.changed() => self.on_account(changed.is_ok()),
                _ = self.signs.tick() => {
                    self.give_a_sign();
                    None
                }
            };
            if let Some(cause) = cause {
                self.give_up(cause).await;
            }
        }
    }

    /// Stops the media for a cause that arrived while the host was still being asked, answers the
    /// stops waiting for it, and keeps the cause.
    async fn give_up(&mut self, cause: Cause) {
        if self.cancelled.is_none() {
            self.cancelled = Some(cause);
        }
        self.stop_native(HostEnd::NotTold {
            words: "The host has not said whether it made the call. This device is still asking \
                    it, and ends the call if it did."
                .to_owned(),
        })
        .await;
    }

    /// Tells native code the owner is there, on a task of its own; what it answers is read when the
    /// call runs.
    fn give_a_sign(&self) {
        if let Some(call) = self.call.clone() {
            let platform = self.platform();
            tokio::spawn(async move {
                let _ = platform.alive(&call).await;
            });
        }
    }

    /// What a command means while the call is being set up: a stop gives it up, and nothing else
    /// can be done yet.
    fn before_running(&mut self, cmd: Option<Cmd>) -> Option<Cause> {
        match cmd {
            Some(Cmd::Stop(reply)) => {
                self.stops.push(reply);
                Some(Cause::Requested)
            }
            Some(Cmd::Mute { reply, .. }) => {
                let _ = reply.send(Err(CommandError::refused(
                    "this device is not holding a running voice call yet",
                )));
                None
            }
            None => Some(Cause::Requested),
        }
    }

    /// Looks at what the inbox holds without waiting for it.
    fn pending_cause(&mut self) -> Option<Cause> {
        while let Ok(cmd) = self.inbox.try_recv() {
            if let Some(cause) = self.before_running(Some(cmd)) {
                return Some(cause);
            }
        }
        None
    }

    /* ------------------------------------------------------------------------------------- */
    /* The start                                                                             */
    /* ------------------------------------------------------------------------------------- */

    pub(super) async fn start(&mut self, request: StartRequest) -> Result<Outcome> {
        self.started = Instant::now();
        self.requested = request.duration_seconds;
        self.provider = request.provider;
        let host = self.reach.in_use()?;
        self.host = Some(host.clone());
        self.generation = self.pre_check().await?;
        // A stop that came while the token was checked gives the call up before anything is made.
        if self.pending_cause().is_some() {
            self.stop_native(HostEnd::NotNeeded).await;
            return Err(CommandError::unavailable(
                "The call was given up before it began.",
            ));
        }

        // The call is opened, which asks the person for the microphone.
        // Not interrupted: native code makes the call it is asked for, and a call made after the
        // caller gave up would have no owner. A stop that comes meanwhile waits in the inbox.
        let opened = match self.platform().open().await {
            Ok(opened) => opened,
            Err(failure) => return Err(self.open_failed(failure).await),
        };
        let call = opened.call.clone();
        self.call = Some(call.clone());
        self.events = Some(opened.events);
        self.shared.keep_for_emergency(
            self.id,
            Some(call.clone()),
            Some(&host),
            None,
            self.provider,
            &self.reach,
            &self.tokens,
        );
        if let Some(cause) = self.pending_cause() {
            return self.abandon(cause).await;
        }

        let platform = self.platform();
        let offered = {
            let call = call.clone();
            self.wait(async move { platform.offer(&call).await }).await
        };
        let offer = match offered {
            Ok(Ok(offer)) => offer,
            Ok(Err(failure)) => {
                return self
                    .abandon(Cause::Step(format!(
                        "the offer could not be made ({failure})"
                    )))
                    .await;
            }
            Err(cause) => return self.abandon(cause).await,
        };
        if let Some(cause) = self.pending_cause() {
            return self.abandon(cause).await;
        }

        let params = VoiceStartParams {
            session_ids: request.session_ids.iter().copied().collect(),
            offer_sdp: offer,
            duration_seconds: request.duration_seconds,
            reasoning_budget_minor: Nullable::from(request.reasoning_budget_minor.map(U64::new)),
            prepared: request.prepared,
            expected_rate_version: Nullable::from(request.expected_rate_version.clone()),
        };
        let target = match request.subject.target(host.environment_id) {
            Ok(target) => target,
            Err(error) => {
                return self
                    .abandon_with(Cause::Step(error.message.clone()), error)
                    .await;
            }
        };
        let action_id = ActionId::new(kr_ipc::new_uuid());
        let host_ids = (host.paired.host_device_id, host.environment_id);
        // A start that names an earlier one carries that action in its one precondition. It names
        // only a start this device keeps for this host.
        let earlier = match request.after {
            Some(earlier) => match self.shared.earlier_start(&earlier.to_string(), host_ids) {
                Ok(()) => Some(earlier),
                Err(words) => {
                    return self
                        .abandon_with(
                            Cause::Step("the start named an earlier start".to_owned()),
                            CommandError::invalid(words),
                        )
                        .await;
                }
            },
            None => None,
        };
        let composing = match earlier {
            Some(earlier) => {
                host.session
                    .compose(
                        Method::VoiceStart,
                        action_id,
                        target,
                        None,
                        &Supersedes {
                            supersedes_action_id: earlier,
                        },
                        &params,
                        start_ttl(self.provider),
                    )
                    .await
            }
            None => {
                host.session
                    .compose(
                        Method::VoiceStart,
                        action_id,
                        target,
                        None,
                        &NoPreconditions {},
                        &params,
                        start_ttl(self.provider),
                    )
                    .await
            }
        };
        let composed = match composing {
            Ok(composed) => composed,
            Err(error) => {
                return self
                    .abandon_with(
                        Cause::Step("the start could not be composed".to_owned()),
                        CommandError::from(error),
                    )
                    .await;
            }
        };

        // The send waits for the host for a bound of its own, after which its answer is taken as
        // lost and the host is asked what became of it. A stop that comes meanwhile waits in the
        // inbox and is read as soon as the answer is.
        #[cfg(any(test, feature = "testing"))]
        self.shared
            .handled
            .start_ttl(composed.request().requested_ttl_ms.get());
        // From here the host may make a call, and a process that ends before the host answers
        // leaves it owed: the start, under the action it was sent under. The record is on disk
        // before the host is asked, or the host is not asked: a start that left no record cannot
        // be named later.
        self.shared.keep_start_pending(self.id, action_id);
        if !self.shared.stand_open_durably(
            self.id,
            OwedView::start_unknown(action_id, &host, self.provider),
        ) {
            self.shared.start_was_answered(self.id);
            return self
                .abandon_with(
                    Cause::Step("the start could not be recorded".to_owned()),
                    CommandError::refused(
                        "Nothing was sent. This device could not save a record of this start, \
                         so it did not ask the host.",
                    ),
                )
                .await;
        }
        let start_within = self.shared.timings.start_within;
        let sent = match self
            .wait_through(tokio::time::timeout(
                start_within,
                host.session.send(&composed),
            ))
            .await
        {
            Ok(sent) => sent,
            Err(_) => Err(ClientError::SubmissionUncertain { action_id }),
        };
        let created = match sent {
            Ok(Settled::Result(value)) => {
                host.session.settle(action_id).await;
                match value.to_typed::<VoiceStartResult>() {
                    Ok(result) => Reached::Result(result),
                    Err(_) => Reached::Unknown,
                }
            }
            Ok(Settled::Receipt(receipt)) => {
                host.session.settle(action_id).await;
                Reached::Receipt(receipt)
            }
            Err(ClientError::SubmissionUncertain { .. } | ClientError::OutcomeUnknown { .. }) => {
                self.reconcile(&composed, &host, action_id).await
            }
            Err(error) => {
                host.session.settle(action_id).await;
                let conflict = record_failed_start(
                    &self.shared,
                    self.id,
                    &error,
                    OwedView::start_kept(action_id, &host),
                );
                self.stop_native(HostEnd::NotNeeded).await;
                return Err(self.refused_start(&host, error, earlier, conflict));
            }
        };

        let result = match created {
            Reached::Receipt(receipt) => {
                self.shared.settle_start(
                    self.id,
                    None,
                    Some(OwedView::start_kept(action_id, &host)),
                    None,
                );
                self.stop_native(HostEnd::NotNeeded).await;
                return Ok(Outcome::Over(Started::Receipt(receipt)));
            }
            Reached::Refused(refusal) => {
                // The host's record of the start is its own refusal: it never reached the hold.
                self.shared.answered(self.id);
                self.stop_native(HostEnd::NotNeeded).await;
                return Err(self.refused_start(&host, refusal, earlier, true));
            }
            Reached::Unknown => {
                let local = self
                    .stop_native(HostEnd::NotTold {
                        words: "The host never said whether it created the call, so a grant it \
                                made may still be open until the moment the call was to close."
                            .to_owned(),
                    })
                    .await;
                let owner = self.id;
                self.shared.record_end(
                    self.id,
                    |state| {
                        state.running = false;
                        state.ended = Some(EndedView {
                            owner,
                            cause: "start_unknown".to_owned(),
                            words: if local {
                                "The host never said whether it created the call. Nothing is \
                                 running on this device."
                                    .to_owned()
                            } else {
                                "The host never said whether it created the call, and this device \
                                 could not confirm that the call's media stopped."
                                    .to_owned()
                            },
                            closed_locally: local,
                            host: HostEnd::NotTold {
                                words: "The host never said whether it created the call."
                                    .to_owned(),
                            },
                            // The service may hold a call this device cannot name.
                            broker: if self.provider == CallProvider::OwnKey {
                                "host_unknown"
                            } else {
                                "unknown"
                            }
                            .to_owned(),
                        });
                    },
                    vec![OwedView::start_unknown(action_id, &host, self.provider)],
                );
                self.shared.start_was_answered(self.id);
                return Ok(Outcome::Over(Started::Unknown { action_id }));
            }
            Reached::Result(result) => result,
        };
        let VoiceStartOutcome::Started { session } = &result.outcome else {
            // What each answer proves about the host's hold: a typed `creation_unknown` and a
            // changed rate come only after the start passed it; a refusal about the preparation
            // came before it; the rest says nothing.
            let (passed, entry) = match &result.outcome {
                VoiceStartOutcome::CreationUnknown { .. } => (
                    Some(host_ids),
                    Some(OwedView::start_unconfirmed(action_id, &host)),
                ),
                VoiceStartOutcome::RateChanged { .. } => {
                    (Some(host_ids), Some(OwedView::start_kept(action_id, &host)))
                }
                VoiceStartOutcome::Unavailable { .. } => {
                    (None, Some(OwedView::start_kept(action_id, &host)))
                }
                VoiceStartOutcome::PreparationChanged { .. }
                | VoiceStartOutcome::Started { .. } => (None, None),
            };
            let unconfirmed = matches!(&result.outcome, VoiceStartOutcome::CreationUnknown { .. });
            self.shared.settle_start(self.id, passed, entry, None);
            self.stop_native(HostEnd::NotNeeded).await;
            return Ok(Outcome::Over(if unconfirmed {
                Started::Unconfirmed { result, action_id }
            } else {
                Started::Result(result)
            }));
        };
        let descriptor = (**session).clone();
        self.descriptor = Some(descriptor.clone());
        // The host makes a call on its own key only when it holds none other, so a start it
        // accepts shows the calls this device left to it closed.
        if let (VoiceSessionControl::Host { .. }, Some(host)) =
            (&descriptor.control, self.host.as_ref())
        {
            self.shared.left_calls_are_closed(host);
        }
        self.shared.keep_for_emergency(
            self.id,
            Some(call.clone()),
            self.host.as_ref(),
            Some(&descriptor),
            provider_of(&descriptor),
            &self.reach,
            &self.tokens,
        );
        // The host has made the call and named it: what the process owes the host is now the
        // revocation of its grant, for as long as the call runs.
        self.shared.settle_start(
            self.id,
            Some(host_ids),
            Some(OwedView::start_kept(action_id, &host)),
            Some(OwedView::revocation(
                // A process that stops while a call that may act runs cannot know whether a request
                // was written, so what it left says so.
                if self.accepting {
                    format!("{STANDING_WORDS} {REQUESTS_UNSETTLED}")
                } else {
                    STANDING_WORDS.to_owned()
                },
                descriptor.voice_session_id,
                owed_until(descriptor.closes_at_ms.get()),
                &host,
            )),
        );
        // The call can be named from here on: a stop that names it reaches this owner.
        let mut shown = descriptor.clone();
        shown.answer_sdp = String::new();
        self.view(|state| state.session = Some(shown));
        if let Some(cause) = self.cancelled.take().or_else(|| self.pending_cause()) {
            return self.abandon(cause).await;
        }
        self.go_live(descriptor, result).await
    }

    /// The setup after the host created the call: every way out of here ends the call.
    async fn go_live(
        &mut self,
        descriptor: VoiceSessionDescriptor,
        result: VoiceStartResult,
    ) -> Result<Outcome> {
        let call = self.call.clone().expect("a call is held");
        let service = self.shared.service.clone();

        // The call must run on the provider the person was shown: a person who was shown a managed
        // call has not read what an own-key call discloses, and the other way round.
        let (target, heartbeat_seconds) = match (&descriptor.control, self.provider) {
            (
                VoiceSessionControl::Broker {
                    origin: broker_origin,
                    control_path,
                    ..
                },
                CallProvider::Managed,
            ) => {
                // The service the control is opened at is the one the account is signed in at,
                // whatever the host said.
                let target = match ControlTarget::at(
                    &service.origin,
                    broker_origin,
                    control_path,
                    &descriptor.call_id,
                ) {
                    Ok(target) => target,
                    Err(_) if !same_origin(&service.origin, broker_origin) => {
                        return self.abandon(Cause::ForeignService).await;
                    }
                    Err(_) => {
                        return self
                            .abandon(Cause::Step(
                                "the host named a control address that is not the voice \
                                 service's for this call"
                                    .to_owned(),
                            ))
                            .await;
                    }
                };
                (Some(target), 0)
            }
            (VoiceSessionControl::Host { heartbeat_seconds }, CallProvider::OwnKey) => {
                (None, *heartbeat_seconds)
            }
            _ => {
                return self
                    .abandon(Cause::Step(
                        "the host started the call on another provider than the one this device \
                         showed, so the call was ended"
                            .to_owned(),
                    ))
                    .await;
            }
        };
        // The device holds the call to the time it asked for, with room for a clock that is not
        // its own: a later closing time than that is held to, and one that is long past is not a
        // call to carry.
        let Some(closes) = hold_until(descriptor.closes_at_ms.get(), self.requested, now_ms())
        else {
            return self
                .abandon(Cause::Step(
                    "the host gave the call a closing time that has already passed".to_owned(),
                ))
                .await;
        };

        let platform = self.platform();
        let accepted = {
            let (call, sdp) = (call.clone(), descriptor.answer_sdp.clone());
            self.wait(async move { platform.accept(&call, &sdp).await })
                .await
        };
        match accepted {
            Ok(Ok(answered)) => {
                // The provider's encoder can hold back quiet speech while capture is on: a call
                // whose answer says so cannot vouch for what it did not hear.
                if self.accepting && answered.uses_dtx {
                    self.gate.dtx();
                    self.note_taint();
                }
            }
            Ok(Err(failure)) => {
                return self
                    .abandon(Cause::Step(format!(
                        "the answer could not be applied ({failure})"
                    )))
                    .await;
            }
            Err(cause) => return self.abandon(cause).await,
        }

        // What came meanwhile is heard before native code is allowed to carry the person's voice.
        if let Some(cause) = self.pending_cause() {
            return self.abandon(cause).await;
        }
        let platform = self.platform();
        let permitted = {
            let (call, id) = (call.clone(), descriptor.voice_session_id.to_string());
            self.wait(async move { platform.permit(&call, &id, closes).await })
                .await
        };
        match permitted {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                return self
                    .abandon(Cause::Step("the call could not be permitted".to_owned()))
                    .await;
            }
            Ok(Err(failure)) => {
                return self
                    .abandon(Cause::Step(format!(
                        "the call could not be permitted ({failure})"
                    )))
                    .await;
            }
            Err(cause) => return self.abandon(cause).await,
        }

        let (control, control_events) = if let Some(target) = target {
            let (control, events) = VoiceControl::open(
                &service.connector,
                target,
                Arc::clone(&self.tokens) as Arc<dyn AccountTokenSource>,
            );
            (CallControl::Managed(control), ControlFeed::Managed(events))
        } else {
            let timings = self.shared.timings;
            let host = self.host.clone().expect("a host is held");
            let link = Arc::new(SessionLink::new(
                Arc::clone(&host.session),
                host.environment_id,
            ));
            self.link = Some(Arc::clone(&link));
            let (control, events) = HostControl::open(
                link,
                descriptor.voice_session_id,
                HostLimits {
                    beat: timings.host_beat.unwrap_or_else(|| {
                        Duration::from_secs(u64::from(heartbeat_seconds.max(1)))
                    }),
                    miss_after: timings.host_miss,
                    silent_after: timings.host_silent,
                    within: timings.host_within,
                },
            );
            (CallControl::Host(control), ControlFeed::Host(events))
        };
        self.advice = Some(MuteAdvice::start(self.platform(), control.clone()));
        self.control = Some(control);
        self.control_events = Some(control_events);
        let remaining = Duration::from_millis(closes.saturating_sub(now_ms()));
        self.deadline = Box::pin(tokio::time::sleep_until(Instant::now() + remaining));
        if let Some(host) = &self.host {
            let session = Arc::clone(&host.session);
            self.host_closed = Box::pin(async move { session.closed().await });
        }
        let mut shown = descriptor.clone();
        shown.answer_sdp = String::new();
        self.view(|state| {
            state.running = true;
            state.session = Some(shown);
            // The control is opening its first socket: `unreachable` follows the first attempt that
            // fails, and `connected` the attachment.
            state.control = "connecting".to_owned();
            state.host = "reachable".to_owned();
            state.capture = "idle".to_owned();
        });
        // Whatever the page asked while the call was set up has been heard by now.
        if let Some(cause) = self.pending_cause() {
            return self.abandon(cause).await;
        }
        let mut answer = result;
        if let VoiceStartOutcome::Started { session } = &mut answer.outcome {
            session.answer_sdp = String::new();
        }
        Ok(Outcome::Live(Started::Result(answer)))
    }

    /// Checks that the account can give the voice token the control will present, before anything
    /// is created or asked, and returns which grant that is. A call on the host owner's own key is
    /// controlled through the host, so no account is asked for before the provider is known to be
    /// the managed one, and such a call holds no account grant.
    async fn pre_check(&self) -> Result<Option<String>> {
        if self.provider == CallProvider::OwnKey {
            return Ok(None);
        }
        let tokens = Arc::clone(&self.tokens);
        // On a task of its own: a refresh that the caller going away interrupted could lose the
        // token it rotated.
        let asked = tokio::spawn(async move { tokens.token(VOICE_SCOPE).await.map(|_| ()) });
        match tokio::time::timeout(self.shared.timings.token_within, asked).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => {
                return Err(
                    if error.code() == kr_protocol::error::ErrorCode::UpstreamUnavailable {
                        CommandError::unavailable(
                            "This device could not reach the account service, so it cannot tell \
                         whether it could control a call. No call was started.",
                        )
                    } else {
                        CommandError::refused(format!(
                            "This device has no account token for voice, so it could not control a \
                         call. No call was started. {error}"
                        ))
                    },
                );
            }
            Ok(Err(_)) | Err(_) => {
                return Err(CommandError::unavailable(
                    "This device could not get its account's voice token in time. No call was \
                     started.",
                ));
            }
        }
        match self.tokens.status() {
            Ok(AccountStatus::SignedIn { generation, .. }) => Ok(Some(generation)),
            _ => Err(CommandError::refused(
                "No account is signed in on this device, so no call was started.",
            )),
        }
    }

    /// What a call that native code would not open is told as, and whatever native code may have
    /// made after all is stopped.
    async fn open_failed(&mut self, failure: CallFailure) -> CommandError {
        // Cleaning up has begun, and the screen is told so before native code is asked anything.
        let id = self.id;
        self.view(|state| state.begin_ending(id));
        let error = match failure.kind {
            FailureKind::MicrophoneRefused => CommandError::refused(
                "Kala Reach has no permission to use the microphone, so no call was started. \
                 Allow it in this device's settings.",
            ),
            FailureKind::AlreadyRunning => CommandError::refused(
                "This device already holds a voice call, so no other was started.",
            ),
            _ => CommandError::unavailable(format!(
                "The call could not be opened on this device ({failure})"
            )),
        };
        let mut local = true;
        if matches!(failure.kind, FailureKind::Unavailable | FailureKind::Engine) {
            // Native code may yet make the call it was asked for: whatever it holds is stopped.
            // What it holds that cannot be read is not known to be nothing.
            match self.platform().held().await {
                Ok(held) => {
                    if let Some(call) = held.call {
                        local = self.stop_media(&call).await;
                    }
                }
                Err(_) => local = false,
            }
        }
        self.media_stopped = Some(local);
        error
    }

    /// Ends the call for `cause` and says why to whoever started it.
    async fn abandon(&mut self, cause: Cause) -> Result<Outcome> {
        let error = match &cause {
            Cause::Requested => CommandError::unavailable("The call was given up before it began."),
            other => CommandError::unavailable(other.words()),
        };
        self.abandon_with(cause, error).await
    }

    async fn abandon_with(&mut self, cause: Cause, error: CommandError) -> Result<Outcome> {
        self.end(cause).await;
        Err(error)
    }

    /// What a refused start tells the page. A refusal at the host's hold names the earlier start
    /// that holds it, in the host's words: when this device keeps that start, the page can offer
    /// to start again naming it, and when it does not, the person is told so.
    fn refused_start(
        &self,
        host: &CallHost,
        error: ClientError,
        named: Option<ActionId>,
        conflict: bool,
    ) -> CommandError {
        let mut failure = CommandError::from(error);
        if conflict {
            let host_ids = (host.paired.host_device_id, host.environment_id);
            failure.start_again_for = self.shared.start_named_in(
                host_ids,
                &failure.message,
                named.map(|id| id.to_string()),
            );
            if failure.start_again_for.is_none() {
                failure.message.push_str(
                    " This device cannot find the earlier start that the host names, so it \
                     cannot offer \"Start again\".",
                );
            }
        }
        failure
    }

    /// Stops the call's media before the end procedure has anything to revoke, and answers the
    /// stops waiting with `host` as what the host did. Says whether native code stopped the media:
    /// a stop it does not return from, or refuses, is not a stop. A call native code has already
    /// ended is stopped.
    async fn stop_native(&mut self, host: HostEnd) -> bool {
        self.view(|state| state.begin_ending(self.id));
        let local = match self.call.take() {
            Some(call) => self.stop_media(&call).await,
            None => self.media_stopped.unwrap_or(true),
        };
        self.media_stopped = Some(local);
        self.events = None;
        let closed = Closed { local, host };
        for reply in self.stops.drain(..) {
            let _ = reply.send(closed.clone());
        }
        self.close_inbox(&closed);
        local
    }

    /// Closes the inbox, so that a command sent from now on is turned away at once and a sender
    /// waiting for room is let go, and answers what it holds: a stop gets what the end came to, and
    /// a mute is told there is no call.
    fn close_inbox(&mut self, closed: &Closed) {
        self.inbox_gone = true;
        answer_and_close(&mut self.inbox, closed);
    }

    /// Learns what became of a start whose answer was lost, under the action it was sent under.
    ///
    /// A repeat is a question and not a second request: the host answers it from the record it
    /// kept of the action, on a connection other than the one that sent it, or does not answer
    /// it. What an answer other than a result says proves nothing about the original, which the
    /// host can still read until its window ends, so only a result settles a start; anything else
    /// leaves it unknown, and the person is told so.
    ///
    /// The questions are asked through to the end whatever the person does meanwhile: a stop
    /// stops the media at once and is answered, and the question goes on, because the host may
    /// have made a call that only its answer can name.
    async fn reconcile(
        &mut self,
        composed: &ComposedMutation,
        host: &CallHost,
        action_id: ActionId,
    ) -> Reached {
        let delays = self.shared.timings.repeat_delays;
        let within = self.shared.timings.host_within;
        let mut reached = Reached::Unknown;
        'asking: for delay in delays {
            self.wait_through(tokio::time::sleep(delay)).await;
            let reach = Arc::clone(&self.reach);
            let paired = host.paired.clone();
            let original = Arc::clone(&host.session);
            let session = match self
                .wait_through(async move { reach.session_to(&paired, Some(&original)).await })
                .await
            {
                Ok(session) => session,
                Err(_) => continue,
            };
            let asking = session.repeat(composed);
            let answered = self
                .wait_through(async move { tokio::time::timeout(within, asking).await })
                .await;
            match answered {
                Ok(Ok(Settled::Result(value))) => {
                    if let Ok(result) = value.to_typed::<VoiceStartResult>() {
                        // The call the host made goes on under the connection that heard of it.
                        if let Some(held) = self.host.as_mut() {
                            held.session = Arc::clone(&session);
                        }
                        session.settle(action_id).await;
                        reached = Reached::Result(result);
                        break 'asking;
                    }
                }
                // The hold's refusal is the host's own record of this action: a repeat is only
                // ever answered from it, so it is the answer to the start itself.
                Ok(Err(ClientError::Host(refusal)))
                    if refusal.code == kr_protocol::error::ErrorCode::DraftConflict =>
                {
                    session.settle(action_id).await;
                    reached = Reached::Refused(ClientError::Host(refusal));
                    break 'asking;
                }
                // A receipt is a lost answer again, and any other refusal says nothing of the
                // original, which the host can still read until its window ends.
                Ok(Ok(Settled::Receipt(_)) | Err(_)) | Err(_) => {}
            }
            session.settle(action_id).await;
        }
        host.session.settle(action_id).await;
        reached
    }

    /* ------------------------------------------------------------------------------------- */
    /* The running call                                                                      */
    /* ------------------------------------------------------------------------------------- */

    pub(super) async fn running(&mut self) {
        let mut tick = tokio::time::interval(self.shared.timings.tick);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await;
        loop {
            let cause = tokio::select! {
                cmd = self.inbox.recv() => self.on_command(cmd),
                heard = next_heard(&mut self.events) => self.on_heard(heard).await,
                news = next_news(&mut self.control_events) => self.on_news(news),
                internal = self.internal.recv() => self.on_internal(internal),
                _ = tick.tick() => self.on_tick(),
                () = &mut self.collection_due, if !self.collections.is_empty() || !self.sealing.is_empty() => {
                    self.on_collection_due();
                    None
                }
                () = &mut self.deadline => Some(Cause::Deadline),
                changed = self.account.changed() => self.on_account(changed.is_ok()),
                () = &mut self.host_closed => self.on_host_closed(),
            };
            if let Some(cause) = cause {
                self.end(cause).await;
                return;
            }
        }
    }

    fn on_command(&mut self, cmd: Option<Cmd>) -> Option<Cause> {
        match cmd {
            Some(Cmd::Stop(reply)) => {
                self.stops.push(reply);
                Some(Cause::Requested)
            }
            Some(Cmd::Mute { what, muted, reply }) => {
                self.mute(what, muted, reply);
                None
            }
            None => Some(Cause::Requested),
        }
    }

    /// Silences the microphone or the model's voice on this device; the voice service is told of a
    /// microphone's mute as well, which is advice to the provider and not the mute itself, and which
    /// follows the mute whichever control made it ([`MuteAdvice`]).
    fn mute(&self, what: Mute, muted: bool, reply: oneshot::Sender<Result<VoiceCallState>>) {
        let Some(call) = self.call.clone() else {
            let _ = reply.send(Err(CommandError::refused(
                "this device is not holding a voice call",
            )));
            return;
        };
        let platform = self.platform();
        let shared = Arc::clone(&self.shared);
        let advice = self.advice.as_ref().map(MuteAdvice::waker);
        tokio::spawn(async move {
            match platform.mute(&call, what, muted).await {
                Err(failure) => {
                    let _ = reply.send(Err(CommandError::unavailable(format!(
                        "that could not be done to the call ({failure})"
                    ))));
                }
                Ok(()) => {
                    if let Ok(held) = platform.held().await {
                        let mut view = shared.view.lock().expect("the view lock is not poisoned");
                        view.capture = capture_word(held.capture);
                        view.playing = held.playing;
                    }
                    let state = shared
                        .view
                        .lock()
                        .expect("the view lock is not poisoned")
                        .clone();
                    let _ = reply.send(Ok(shared.shown(state)));
                    // The service is told after the person has their answer: it is advice to the
                    // provider, and the mute does not wait for it.
                    if what == Mute::Microphone
                        && let Some(advice) = advice
                    {
                        advice.notify_one();
                    }
                }
            }
        });
    }

    /// What native code's news says of the call, and whether it ends it.
    async fn on_heard(&mut self, heard: Option<Heard>) -> Option<Cause> {
        match heard {
            None | Some(Heard::Event(CallEvent::Ended)) => Some(Cause::NativeEnded),
            Some(Heard::Event(CallEvent::Connection { state })) => {
                if state == ConnectionState::Failed {
                    return Some(Cause::NativeFailed);
                }
                None
            }
            Some(Heard::Event(CallEvent::Capture { state })) => {
                if self.accepting {
                    if state == CaptureState::Capturing {
                        self.gate.capture_is_on();
                    } else {
                        let told = self.gate.capture_is_off();
                        self.after_gate(told);
                    }
                }
                self.view(|view| view.capture = capture_word(state));
                // The change may be the person's own mute from a control of the phone.
                if let Some(advice) = &self.advice {
                    advice.changed();
                }
                None
            }
            Some(Heard::Event(CallEvent::Playout)) => {
                // The first audio played out, from the start of the call to this receipt.
                let elapsed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
                self.view(|state| {
                    state.first_audio_ms.get_or_insert(elapsed);
                });
                None
            }
            // What the provider's data channel said reaches the gate when spoken requests may reach
            // the host, and is not read at all otherwise.
            Some(Heard::Event(CallEvent::ProviderEvent { bytes })) => {
                if self.accepting {
                    let read = provider::read(&bytes);
                    if let provider::Provider::Other { kind } = &read {
                        tracing::debug!(%kind, "the provider sent an event the gate does not read");
                    }
                    let told = self.gate.provider(read);
                    self.after_gate(told);
                }
                None
            }
            // A barrier marks a place in the news for whoever asked for a capture proof. It says
            // nothing of the call.
            Some(Heard::Event(CallEvent::Barrier { token })) => {
                if self.accepting {
                    self.barrier_read(token);
                }
                None
            }
            Some(Heard::Event(CallEvent::Lost)) => None,
            // News was lost, and what was lost can be the end of the call: ask native code what
            // it holds rather than carry on as if nothing had been missed.
            Some(Heard::Lost) => {
                if self.accepting {
                    let told = self.gate.lost();
                    self.after_gate(told);
                }
                self.verify_native().await
            }
        }
    }

    async fn verify_native(&self) -> Option<Cause> {
        let call = self.call.clone()?;
        match self.platform().held().await {
            Ok(held) if held.call.as_ref() == Some(&call) => None,
            Ok(_) => Some(Cause::NativeGone),
            Err(failure)
                if matches!(failure.kind, FailureKind::Ended | FailureKind::NoSuchCall) =>
            {
                Some(Cause::NativeGone)
            }
            Err(_) => None,
        }
    }

    fn on_account(&mut self, open: bool) -> Option<Cause> {
        // A call on the host's own key holds nothing of the account: no token pays for it or
        // controls it, so a change of account changes nothing about it.
        if !open || self.provider == CallProvider::OwnKey {
            return None;
        }
        match self.tokens.status() {
            Ok(AccountStatus::SignedIn { generation, .. })
                if Some(&generation) == self.generation.as_ref() =>
            {
                None
            }
            // A store that cannot be read says nothing of the account.
            Err(_) => None,
            Ok(_) => Some(Cause::AccountChanged),
        }
    }

    fn on_news(&mut self, news: Option<CallNews>) -> Option<Cause> {
        match news {
            None => Some(match self.control {
                // A host control that is gone without an end is a host nothing more is heard from.
                Some(CallControl::Host(_)) => Cause::Host(HostEnding::Silent),
                _ => Cause::Control(ControlEnd::Unreachable),
            }),
            Some(CallNews::Service(news)) => self.on_service_news(news),
            Some(CallNews::Host(news)) => self.on_host_news(news),
        }
    }

    /// What the voice service's socket told.
    fn on_service_news(&mut self, news: ControlNews) -> Option<Cause> {
        match news {
            ControlNews::Ended(end) => Some(Cause::Control(end)),
            ControlNews::Detached => {
                self.view(|state| state.control = "unreachable".to_owned());
                None
            }
            // One line for each failed attempt, by its kind alone: a recorded call can then say
            // which of them stood between the phone and the voice service.
            ControlNews::AttemptFailed(why) => {
                write_failed_attempt(why);
                None
            }
            ControlNews::Attached { delegations, .. } => {
                self.attached(delegations);
                None
            }
            ControlNews::Event(event) => match event {
                VoiceControlEvent::Delegation {
                    delegation_id,
                    offset_ms,
                } => {
                    self.answer_delegation(delegation_id, Some(offset_ms));
                    None
                }
                VoiceControlEvent::Ready { .. }
                | VoiceControlEvent::HeartbeatAcknowledged { .. }
                | VoiceControlEvent::ContextAccepted { .. }
                | VoiceControlEvent::ContextAdmitted { .. }
                | VoiceControlEvent::ContextRefused { .. }
                | VoiceControlEvent::Usage { .. }
                | VoiceControlEvent::Closed { .. }
                | VoiceControlEvent::Notice { .. }
                | VoiceControlEvent::Unknown { .. } => None,
            },
        }
    }

    /// What the host's heartbeat told.
    fn on_host_news(&mut self, news: HostNews) -> Option<Cause> {
        match news {
            HostNews::Attached { .. } => {
                // The notice of two beats unanswered is over with any answer: the first answer
                // after the misses may not say the call was attached before.
                self.view(|state| state.pass(ProblemKind::HostPath));
                self.attached(Vec::new());
                None
            }
            // The host is the thing that does not answer, and the voice service has no part in the
            // call: the notice says so, and nothing says the service is not answering.
            HostNews::Detached => {
                self.view(|state| state.meet(ProblemKind::HostPath, HOST_NOT_REACHED.to_owned()));
                None
            }
            HostNews::Delegation {
                delegation_id,
                offset_ms,
            } => {
                self.answer_delegation(delegation_id, Some(offset_ms));
                None
            }
            // By its reason alone: the host's words and the provider's are not this device's to
            // repeat.
            HostNews::LateRefusal { reason, .. } => {
                tracing::warn!(
                    reason = reason.as_str(),
                    "the provider refused a write the host had admitted"
                );
                None
            }
            HostNews::Context {
                action_id,
                appended,
                of,
                unconfirmed,
                state,
            } => {
                self.on_context_progress(action_id, appended, of, unconfirmed, state);
                None
            }
            // What the call did is not all known: the end says so, and a request spoken is not
            // taken for one that was not carried out.
            HostNews::Dropped => {
                self.outcomes_uncertain = true;
                None
            }
            HostNews::Ended(end) => Some(Cause::Host(end)),
        }
    }

    /// The control is attached: the service said `ready`, or the host answered a heartbeat.
    fn attached(&mut self, delegations: Vec<String>) {
        self.view(|state| state.control = "connected".to_owned());
        // A mute told while no socket was open was lost, and the service starts unmuted.
        if let Some(advice) = &self.advice {
            advice.changed();
        }
        self.shared.clear_note();
        if !self.attached_before {
            self.attached_before = true;
            self.tell_model(
                if self.accepting {
                    VoiceNote::HostActionsAvailable
                } else {
                    VoiceNote::HostActionsUnavailable
                },
                None,
            );
            self.give_the_host_context();
            // A call that was tainted before its control attached tells the model now.
            if self.taint_told {
                self.tell_model(VoiceNote::SpeechTainted, None);
            }
        }
        for delegation_id in delegations {
            self.answer_delegation(delegation_id, None);
        }
    }

    /// How the host's sender is getting on with the context it was asked to write, as its news
    /// tells it. News about another send is not about this one.
    fn on_context_progress(
        &mut self,
        action_id: kr_protocol::ids::ActionId,
        appended: u32,
        of: u32,
        unconfirmed: u32,
        state: VoiceContextState,
    ) {
        let Some(send) = self.context.as_mut() else {
            return;
        };
        let changed = send.news(action_id, appended, of, unconfirmed, state);
        if let Some(progress) = changed {
            let shown = progress.view();
            self.view(|state| state.context = Some(shown));
        }
        match changed {
            None | Some(ContextProgress::Sending { .. }) => {}
            // The host took the request whatever its reply said.
            Some(ContextProgress::Done) => {
                self.view(|state| state.pass(ProblemKind::OpeningContext));
            }
            Some(ContextProgress::Stopped {
                stopped_by,
                appended,
                of,
                unconfirmed,
            }) => {
                tracing::warn!(
                    stopped_by = ?stopped_by,
                    "the host stopped sending the call's opening context"
                );
                self.note_the_opening(&Opened::HostStopped {
                    appended,
                    of,
                    unconfirmed: unconfirmed > 0,
                });
            }
        }
    }

    /// Says to the model, once for each delegation, that nothing was done about it, and keeps a
    /// row the screen shows.
    fn answer_delegation(&mut self, delegation_id: String, offset_ms: Option<u64>) {
        // The voice service's announcement only says which delegations it knows, and where: the
        // answer to the person and to the model is what the data channel's delegation comes to.
        if self.accepting {
            #[cfg(any(test, feature = "testing"))]
            let read = delegation_id.clone();
            self.announce(delegation_id, offset_ms);
            #[cfg(any(test, feature = "testing"))]
            self.shared.handled.announcement(read, offset_ms);
            return;
        }
        if self.answered.contains(&delegation_id) {
            return;
        }
        self.answered.push_back(delegation_id.clone());
        if self.answered.len() > ANSWERED {
            self.answered.pop_front();
        }
        self.view(|state| {
            state.delegations.push(DelegationRow {
                delegation_id: delegation_id.clone(),
                offset_ms,
                state: "not_done".to_owned(),
                told: false,
                cause: None,
            });
            if state.delegations.len() > ANSWERED {
                state.delegations.remove(0);
            }
        });
        let Some(control) = self.control.clone() else {
            return;
        };
        let internal = self.internal_tx.clone();
        tokio::spawn(async move {
            let told = control
                .tell(&Said::from(VoiceNote::NothingWasDone), Some(&delegation_id))
                .await;
            let _ = internal.send(Internal::Told {
                delegation_id,
                told,
            });
        });
    }

    /// Gives the call the host's default context, once, as the control first attaches.
    ///
    /// The host selects it (capped, with what is excluded left out, secrets replaced) and the
    /// control sends exactly that selection as the call's opening context, as project text and not
    /// as instructions. A call over several sessions is given the first session's. On a task of
    /// its own so that nothing waits for the host or the service.
    fn give_the_host_context(&mut self) {
        let (Some(control), Some(host), Some(descriptor)) = (
            self.control.clone(),
            self.host.clone(),
            self.descriptor.clone(),
        ) else {
            return;
        };
        let Some(session_id) = descriptor.session_ids.iter().next().copied() else {
            return;
        };
        let (internal, within) = (self.internal_tx.clone(), self.shared.timings.host_within);
        // The send's identity is made here, before anything is written, so that the host's news
        // about it applies whether or not its reply comes, and whichever of the two comes first.
        let action_id = ActionId::new(kr_ipc::new_uuid());
        if matches!(control, CallControl::Host(_)) {
            let send = ContextSend::begun(action_id);
            let shown = send.progress().view();
            self.context = Some(send);
            self.view(|state| state.context = Some(shown));
        }
        self.opening = Some(match control {
            CallControl::Managed(control) => tokio::spawn(async move {
                let params = VoiceContextParams {
                    voice_session_id: descriptor.voice_session_id,
                    session_id,
                    selected: kr_protocol::scalars::CanonicalSet::new(),
                    delegation_id: Nullable::null(),
                };
                let opened = match tokio::time::timeout(
                    within,
                    host.session
                        .read::<_, kr_protocol::voice::VoiceContextResult>(
                            Method::VoiceContext,
                            &params,
                        ),
                )
                .await
                {
                    Ok(Ok(read)) => {
                        Opened::of(&control.send_call_start_context(&read.selection).await)
                    }
                    _ => Opened::NotRead,
                };
                let _ = internal.send(Internal::Opened(opened));
            }),
            // The host selects the context and writes it to the provider at its own pace: this
            // device asks, and the host's news says how far it got.
            CallControl::Host(control) => tokio::spawn(async move {
                let opened = match control.send_context(action_id, session_id, None).await {
                    Ok(queued) => Opened::Queued(queued),
                    Err(HostSendError::Unanswered) => Opened::HostUnanswered,
                    Err(HostSendError::NotSent | HostSendError::Refused(_)) => Opened::HostRefused,
                };
                let _ = internal.send(Internal::Opened(opened));
            }),
        });
    }

    /// Takes what giving the call the host's context came to: it goes on without what it was not
    /// given, and the call's record says so, for the person who reads it while the call runs and
    /// after it.
    fn note_the_opening(&mut self, opened: &Opened) {
        self.opening = None;
        // A send the host's news has finished or stopped stands as the news left it.
        if !opened.applies_after(self.context.as_ref()) {
            return;
        }
        match opened {
            Opened::Queued(queued) => {
                if let Some(send) = self
                    .context
                    .as_mut()
                    .filter(|send| send.action_id() == queued.action_id)
                    && send.queued(queued.appends)
                {
                    let shown = send.progress().view();
                    self.view(|state| state.context = Some(shown));
                }
            }
            // A host that took none of it has nothing to tell of it.
            Opened::HostRefused => {
                self.context = None;
                self.view(|state| state.context = None);
            }
            _ => {}
        }
        if let Some((why, words)) = opened.problem() {
            tracing::warn!("the call was not given its opening context: {why}");
            self.view(|state| state.meet(ProblemKind::OpeningContext, words));
        }
    }

    /// Settles the opening context as the call ends. A task that is still running is stopped and
    /// awaited first, so that what it reported is in the channel and nothing follows it; then what
    /// was reported is taken, and a task that had not reported was cut short by the end.
    async fn settle_the_opening(&mut self) {
        for opened in what_the_opening_came_to(&mut self.opening, &mut self.internal).await {
            self.note_the_opening(&opened);
        }
    }

    /// Tells the model a fixed sentence, on a task of its own so that nothing waits for it.
    fn tell_model(&self, note: VoiceNote, delegation: Option<String>) {
        let Some(control) = self.control.clone() else {
            return;
        };
        tokio::spawn(async move {
            let _ = control.tell(&Said::from(note), delegation.as_deref()).await;
        });
    }

    fn on_internal(&mut self, message: Option<Internal>) -> Option<Cause> {
        match message? {
            Internal::Alive(Ok(held)) => {
                self.silent_signs = 0;
                if held.call.as_ref() != self.call.as_ref() {
                    return Some(Cause::NativeGone);
                }
                self.view(|state| {
                    state.capture = capture_word(held.capture);
                    state.playing = held.playing;
                });
                None
            }
            Internal::Alive(Err(failure)) => {
                if matches!(failure.kind, FailureKind::Ended | FailureKind::NoSuchCall) {
                    return Some(Cause::NativeGone);
                }
                self.silent_signs += 1;
                (self.silent_signs >= self.shared.timings.silent_signs)
                    .then_some(Cause::NativeSilent)
            }
            Internal::Told {
                delegation_id,
                told,
            } => {
                self.view(|state| {
                    if let Some(row) = state
                        .delegations
                        .iter_mut()
                        .find(|row| row.delegation_id == delegation_id)
                    {
                        row.told = told;
                    }
                });
                None
            }
            // The host's own side channel heard the delegation, and where: that is what the voice
            // service's announcement is for a call it controls.
            Internal::HostHeard { id, offset_ms } => {
                if let Some(offset_ms) = offset_ms {
                    self.announce(id, Some(offset_ms));
                }
                None
            }
            Internal::Opened(opened) => {
                // The call goes on without what it was not given.
                self.note_the_opening(&opened);
                None
            }
            Internal::Proof { id, result } => {
                self.on_proof(&id, result);
                #[cfg(any(test, feature = "testing"))]
                self.shared.handled.proof(&id);
                None
            }
            Internal::Delivered { id, exchange } => {
                self.on_delivered(&id, *exchange);
                None
            }
            Internal::Ceremony {
                id,
                generation,
                outcome,
            } => {
                self.on_ceremony(&id, generation, outcome);
                #[cfg(any(test, feature = "testing"))]
                self.shared.handled.ceremony(&id);
                None
            }
            Internal::Unnamed { id, generation } => {
                self.on_unnamed(&id, generation);
                #[cfg(any(test, feature = "testing"))]
                self.shared.handled.ceremony(&id);
                None
            }
            Internal::SealProof {
                id,
                generation,
                result,
            } => {
                self.on_seal_proof(&id, generation, result);
                #[cfg(any(test, feature = "testing"))]
                self.shared.handled.seal(&id);
                None
            }
            Internal::Asked { id, result } => {
                self.on_asked(&id, result.map(|boxed| *boxed));
                None
            }
            Internal::Probed(probe) => {
                match probe {
                    Probe::Back(session) => {
                        self.host_back(&session);
                    }
                    // The host answered a refusal: it may not know the call, or may not let this
                    // device read what the probe reads. It is reached, and not known to be back.
                    Probe::Refused(words) => {
                        let problem = format!(
                            "The host answered but would not say the call is still its own: {words}"
                        );
                        self.probe_after =
                            Some(Instant::now() + self.shared.timings.tick * PROBE_PAUSE_TICKS);
                        self.view(|state| state.meet(ProblemKind::HostPath, problem));
                    }
                    // The connection was not opened, and the host is not known to be out of contact:
                    // the probe asks again after a pause.
                    Probe::NotOpened(words) => {
                        let problem = format!(
                            "{words} So it is not known whether the host still has the call."
                        );
                        self.probe_after =
                            Some(Instant::now() + self.shared.timings.tick * PROBE_PAUSE_TICKS);
                        self.view(|state| state.meet(ProblemKind::HostPath, problem));
                    }
                    // The last check did not reach the host: a problem that an earlier check
                    // raised does not stand for what this one found.
                    Probe::Unreached => {
                        self.view(|state| {
                            state.restate(ProblemKind::HostPath, HOST_NOT_REACHED.to_owned());
                        });
                    }
                }
                self.probing = false;
                None
            }
        }
    }

    /// The host is reached again, on `session`.
    fn host_back(&mut self, session: &Arc<Session>) {
        if let Some(host) = self.host.as_mut() {
            host.session = Arc::clone(session);
        }
        // A control on the host's methods writes on the connection that reaches the host now.
        if let Some(link) = &self.link {
            link.use_session(Arc::clone(session));
        }
        let watched = Arc::clone(session);
        self.host_closed = Box::pin(async move { watched.closed().await });
        self.host_lost = false;
        self.probe_after = None;
        // The refusal that stood while the host was out of reach is over with it.
        self.view(|state| {
            state.host = "reachable".to_owned();
            state.pass(ProblemKind::HostPath);
        });
        if self.accepting {
            // What was not written before the loss stays unwritten; what may have been is asked
            // about again, now that there is a connection to ask on.
            self.unsent = Arc::new(AtomicBool::new(false));
            self.tell_model(VoiceNote::HostBackAccepting, None);
            self.ask_after_attempts();
        } else {
            self.tell_model(VoiceNote::HostBack, None);
        }
    }

    fn on_host_closed(&mut self) -> Option<Cause> {
        self.host_closed = Box::pin(std::future::pending());
        if !self.host_lost {
            self.host_lost = true;
            self.view(|state| state.host = "lost".to_owned());
            self.tell_model(VoiceNote::HostLost, None);
            if self.accepting {
                self.host_path_lost();
            }
        }
        None
    }

    fn on_tick(&mut self) -> Option<Cause> {
        if let Some(host) = &self.host {
            // A call belongs to the host that made it: it ends when this device forgets that host
            // and when the person chooses another.
            if self.reach.pairing(&host.paired) == Pairing::Gone {
                return Some(Cause::HostForgotten);
            }
            if self.reach.another_host_in_use(&host.paired) {
                return Some(Cause::HostChanged);
            }
        }
        if let Some(call) = self.call.clone() {
            let (platform, internal) = (self.platform(), self.internal_tx.clone());
            tokio::spawn(async move {
                let _ = internal.send(Internal::Alive(platform.alive(&call).await));
            });
        }
        let paused = self.probe_after.is_some_and(|after| Instant::now() < after);
        if self.host_lost
            && !self.probing
            && !paused
            && let (Some(host), Some(descriptor)) = (self.host.clone(), self.descriptor.clone())
        {
            self.probing = true;
            let (reach, internal) = (Arc::clone(&self.reach), self.internal_tx.clone());
            let within = self.shared.timings.host_within;
            tokio::spawn(async move {
                let probe = probe_host(reach, host, descriptor, within).await;
                let _ = internal.send(Internal::Probed(probe));
            });
        }
        None
    }

    /* ------------------------------------------------------------------------------------- */
    /* Spoken delegations                                                                    */
    /* ------------------------------------------------------------------------------------- */

    /// Acts on what the gate made of one message of the provider's data channel.
    fn after_gate(&mut self, told: Told) {
        self.note_taint();
        match told {
            Told::Delegation { id, offset_ms } => self.begin_collection(id, offset_ms),
            Told::Late => self.cancel_challenges(),
            Told::Nothing | Told::Tainted(_) => {}
        }
    }

    /// Ends what the call can still hand to the host, once the gate says it is tainted: each
    /// delegation still waiting is refused for the cause, nothing not yet written is written, and
    /// the person and the model are told once.
    fn note_taint(&mut self) {
        let Some(why) = self.gate.taint() else {
            return;
        };
        self.tainted.store(true, Ordering::SeqCst);
        let waiting: Vec<Collection> = self.collections.drain(..).collect();
        for collection in waiting {
            self.refuse(&collection.id, why);
        }
        self.cancel_confirmations(why);
        self.arm_collection();
        if self.taint_told {
            return;
        }
        self.taint_told = true;
        self.view(|state| {
            state.meet(
                ProblemKind::SpokenRequests,
                SPEECH_TAINTED_PERSON.to_owned(),
            )
        });
        self.tell_model(VoiceNote::SpeechTainted, None);
    }

    /// Changes the row of the delegation `id`: what became of it, and why.
    fn set_row(&self, id: &str, what: &str, cause: Option<&str>) {
        let (id, what, cause) = (id.to_owned(), what.to_owned(), cause.map(str::to_owned));
        self.view(|state| {
            if let Some(row) = state
                .delegations
                .iter_mut()
                .find(|row| row.delegation_id == id)
            {
                row.state = what;
                row.cause = cause;
                row.told = false;
            }
        });
    }

    /// Tells the model what became of the delegation `id`, by a request of its own.
    fn tell_delegation(&self, id: &str, said: impl Into<Said>) {
        let said = said.into();
        let Some(control) = self.control.clone() else {
            return;
        };
        let (id, internal) = (id.to_owned(), self.internal_tx.clone());
        tokio::spawn(async move {
            let told = control.tell(&said, Some(&id)).await;
            let _ = internal.send(Internal::Told {
                delegation_id: id,
                told,
            });
        });
    }

    /// Whether the host controls this call.
    fn host_controls(&self) -> bool {
        matches!(self.control, Some(CallControl::Host(_)))
    }

    /// This device would not hand the delegation `id` to the host, for `why`.
    fn refuse(&self, id: &str, why: Why) {
        self.set_row(id, "refused", Some(cause_word(&why, self.host_controls())));
        self.tell_delegation(
            id,
            if why.taints() {
                VoiceNote::SpeechTainted
            } else {
                VoiceNote::DelegationRefused
            },
        );
    }

    /// Nothing of the delegation `id` was written to the host, for `why`.
    fn not_sent(&self, id: &str, why: Why) {
        self.set_row(id, "not_sent", Some(cause_word(&why, self.host_controls())));
        self.tell_delegation(
            id,
            if why.taints() {
                VoiceNote::SpeechTainted
            } else {
                VoiceNote::DelegationNotSent
            },
        );
    }

    /// The voice service says it announced the delegation `id`, at `offset_ms` when it said where.
    fn announce(&mut self, id: String, offset_ms: Option<u64>) {
        let now = Instant::now();
        if let Some(known) = self.announced.iter_mut().find(|(known, _)| *known == id) {
            // A list that names no offset never takes one away, and the same offset said again is
            // the one read first: it is not later for being said twice.
            if let Some(offset) = offset_ms
                && known.1.is_none_or(|(held, _)| held != offset)
            {
                known.1 = Some((offset, now));
            }
            return;
        }
        self.announced
            .push_back((id, offset_ms.map(|offset| (offset, now))));
        if self.announced.len() > ANSWERED {
            self.announced.pop_front();
        }
    }

    /// The offset the voice service announced the delegation `id` at, when it did so by `due`: an
    /// announcement read after the wait ended is not one the set was vouched for within.
    fn announced_offset(&self, id: &str, due: Instant) -> Option<u64> {
        self.announced
            .iter()
            .find(|(known, _)| known == id)
            .and_then(|(_, said)| *said)
            .and_then(|(offset, read)| (read <= due).then_some(offset))
    }

    /// The provider announced a delegation on its data channel: a row for it, and the wait for what
    /// was said before it to arrive.
    fn begin_collection(&mut self, id: String, offset_ms: u64) {
        let shown = id.clone();
        self.view(|state| {
            state.delegations.push(DelegationRow {
                delegation_id: shown,
                offset_ms: Some(offset_ms),
                state: "collecting".to_owned(),
                told: false,
                cause: None,
            });
            if state.delegations.len() > ANSWERED {
                state.delegations.remove(0);
            }
        });
        if let Some(why) = self.gate.taint() {
            self.refuse(&id, why);
            return;
        }
        if self.host_lost {
            self.gate.abandon(offset_ms);
            self.not_sent(&id, Why::HostLost);
            return;
        }
        let due = Instant::now() + self.shared.timings.delegation_wait;
        // On a call the host controls there is no voice service to announce the delegation: the host
        // is asked whether its own side channel heard it, and where. The data channel can deliver the
        // delegation before the host's side channel has it, so a host that has not heard it is asked
        // again, as a new question, until the delegation's wait has run out.
        if let Some(CallControl::Host(control)) = self.control.clone() {
            let (internal, asked) = (self.internal_tx.clone(), id.clone());
            tokio::spawn(async move {
                let offset_ms = ask_until_heard(&control, &asked, due).await;
                let _ = internal.send(Internal::HostHeard {
                    id: asked,
                    offset_ms,
                });
            });
        }
        self.collections.push_back(Collection {
            id,
            offset_ms,
            due,
            stage: Stage::Waiting,
        });
        self.arm_collection();
    }

    /// Sets the timer to the moment the first collection needs the owner next.
    fn arm_collection(&mut self) {
        let next = self
            .collections
            .front()
            .map(|collection| match collection.stage {
                Stage::Waiting => collection.due,
                Stage::Draining { until, .. } => until,
            })
            .into_iter()
            .chain(self.sealing.iter().map(|sealing| sealing.until))
            .min();
        self.collection_due.as_mut().reset(
            next.unwrap_or_else(|| Instant::now() + Duration::from_secs(60 * 60 * 24 * 365)),
        );
    }

    /// The first collection's time has come: it asks native code for a capture proof with a marker,
    /// or, when it has been waiting for the marker too long, is refused as not drained.
    fn on_collection_due(&mut self) {
        let (platform, internal, drain) = (
            self.platform(),
            self.internal_tx.clone(),
            self.shared.timings.drain_within,
        );
        let call = self.call.clone();
        self.expire_sealing();
        let Some(head) = self.collections.front_mut() else {
            self.arm_collection();
            return;
        };
        let now = Instant::now();
        match head.stage {
            Stage::Waiting if now >= head.due => {
                head.stage = Stage::Draining {
                    token: None,
                    record: None,
                    until: now + drain,
                };
                if let Some(call) = call {
                    let id = head.id.clone();
                    tokio::spawn(async move {
                        let result = platform.capture_proof(&call, true).await;
                        let _ = internal.send(Internal::Proof { id, result });
                    });
                }
            }
            Stage::Draining { until, .. } if now >= until => {
                if let Some(late) = self.collections.pop_front() {
                    self.gate.abandon(late.offset_ms);
                    self.refuse(&late.id, Why::NotDrained);
                }
            }
            _ => {}
        }
        self.arm_collection();
    }

    /// Native code answered the proof the first collection asked for.
    fn on_proof(&mut self, id: &str, result: std::result::Result<CaptureProof, CallFailure>) {
        // What a proof of this call shows of capture taints the call at once, whether or not the
        // delegation that asked for it still waits, and before the news is read up to its marker:
        // a request waiting for the connection's turn under an earlier, clean proof is then never
        // written. The marker is what a set is accepted by, not what a break is refused by.
        if let Ok(proof) = &result
            && Some(&proof.call) == self.call.as_ref()
        {
            let told = self.gate.note_record(Record::of(proof));
            self.after_gate(told);
        }
        let Some(position) = self.collections.iter().position(|collection| {
            collection.id == id && matches!(collection.stage, Stage::Draining { .. })
        }) else {
            return;
        };
        match result {
            Ok(proof) if Some(&proof.call) == self.call.as_ref() && proof.barrier.is_some() => {
                if let Stage::Draining { token, record, .. } = &mut self.collections[position].stage
                {
                    *token = proof.barrier;
                    *record = Some(Record::of(&proof));
                }
                self.try_finish();
            }
            _ => {
                if let Some(collection) = self.collections.remove(position) {
                    self.gate.abandon(collection.offset_ms);
                    self.refuse(&collection.id, Why::NoProof);
                }
                self.arm_collection();
            }
        }
    }

    /// The news was read up to the marker `token`.
    fn barrier_read(&mut self, token: u64) {
        self.barriers.push_back(token);
        if self.barriers.len() > 16 {
            self.barriers.pop_front();
        }
        self.try_finish();
        self.try_seal();
    }

    /// Freezes the first collection's set once its proof's record and the news up to its marker are
    /// both in hand: everything native code had told before the proof was read has been read.
    fn try_finish(&mut self) {
        let now = Instant::now();
        let ready = self
            .collections
            .front()
            .is_some_and(|collection| collection.stage.may_freeze(&self.barriers, now));
        if !ready {
            return;
        }
        if let Some(Collection {
            id,
            offset_ms,
            due,
            stage:
                Stage::Draining {
                    record: Some(record),
                    ..
                },
        }) = self.collections.pop_front()
        {
            self.finish(&id, offset_ms, due, record);
        }
        self.arm_collection();
    }

    /// Freezes the set of the delegation `id`, and hands it to the host or refuses it.
    fn finish(&mut self, id: &str, offset_ms: u64, due: Instant, record: Record) {
        let announced = self.announced_offset(id, due);
        let frozen = self.gate.freeze(offset_ms, record, announced);
        self.note_taint();
        match frozen {
            Frozen::Refused(why) => self.refuse(id, why),
            Frozen::Set(fragments) => self.hand_over(id, offset_ms, &fragments),
        }
    }

    /// Hands a frozen set to the host on a task of its own, so that nothing waits for it.
    fn hand_over(&mut self, id: &str, offset_ms: u64, fragments: &[provider::Fragment]) {
        let (Some(host), Some(descriptor), Some(call)) = (
            self.host.clone(),
            self.descriptor.clone(),
            self.call.clone(),
        ) else {
            self.not_sent(id, Why::NotComposed);
            return;
        };
        let built: Option<VoiceDelegateParams> = (|| {
            let fragments = fragments
                .iter()
                .map(|fragment| {
                    Some(TranscriptFragment {
                        start_ms: U64::new(fragment.start_ms),
                        end_ms: U64::new(fragment.end_ms),
                        text: FragmentText::new(fragment.text.clone()).ok()?,
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            Some(VoiceDelegateParams {
                voice_session_id: descriptor.voice_session_id,
                delegation_id: VoiceDelegationId::new(id).ok()?,
                offset_ms: U64::new(offset_ms),
                fragments,
                confirmation: Nullable::null(),
            })
        })();
        let Some(params) = built.filter(|params| params.check_fragments().is_ok()) else {
            self.refuse(id, Why::TooLarge);
            return;
        };
        self.set_row(id, "asking", None);
        self.unsettled.insert(id.to_owned());
        let handover = Handover {
            host,
            platform: self.platform(),
            call,
            action_id: None,
            params,
            age_bound: self.shared.timings.proof_age,
            within: self.shared.timings.host_within,
            lost: Arc::clone(&self.unsent),
            tainted: Arc::clone(&self.tainted),
        };
        self.sent_under
            .insert(id.to_owned(), Arc::clone(&self.unsent));
        let (internal, id) = (self.internal_tx.clone(), id.to_owned());
        #[cfg(any(test, feature = "testing"))]
        let shared = Arc::clone(&self.shared);
        tokio::spawn(async move {
            let exchange = hand_over(handover).await;
            #[cfg(any(test, feature = "testing"))]
            shared.delivery.pass().await;
            let _ = internal.send(Internal::Delivered {
                id,
                exchange: Box::new(exchange),
            });
        });
    }

    /// What came of handing the delegation `id` to the host.
    fn on_delivered(&mut self, id: &str, exchange: Exchange) {
        let Exchange {
            session,
            composed,
            delivered,
            ..
        } = exchange;
        match delivered {
            Delivered::Result(result) => self.host_answered(id, *result, composed),
            Delivered::Refused => {
                self.unsettled.remove(id);
                self.set_row(id, "host_refused", Some("host_answer"));
                self.tell_delegation(id, VoiceNote::DelegationHostRefused);
            }
            // A receipt shows that the host holds the action and never what became of it, so it is
            // no decision: the person and the model are told it is not known.
            Delivered::Receipt => {
                self.set_row(id, "unknown", Some("receipt"));
                self.tell_delegation(id, VoiceNote::DelegationUnknown);
            }
            Delivered::Withheld(why) => {
                self.unsettled.remove(id);
                let why = self.gate.taint().unwrap_or(why);
                self.not_sent(id, why);
            }
            Delivered::Tainted(why) => {
                self.unsettled.remove(id);
                self.gate.taint_with(why);
                self.note_taint();
                self.not_sent(id, why);
            }
            Delivered::Unknown => {
                self.set_row(id, "unknown", None);
                self.tell_delegation(id, VoiceNote::DelegationUnknown);
                if let Some(composed) = composed {
                    self.attempts.insert(
                        id.to_owned(),
                        Attempt {
                            session,
                            composed,
                            asking: false,
                        },
                    );
                    self.ask_about(id);
                }
            }
        }
    }

    /// The host answered, once, with a result. `composed` is the request the answer is to, as it
    /// was composed, when there is one.
    fn host_answered(
        &mut self,
        id: &str,
        result: VoiceDelegateResult,
        composed: Option<ComposedMutation>,
    ) {
        if let VoiceDelegationOutcome::ConfirmationRequired { request, .. } = &result.outcome {
            let request = request.as_ref().clone();
            self.on_challenge(id, result, request, composed);
            return;
        }
        let (what, cause, told) = answered_as(&result.outcome);
        if may_have_been_carried_out(what) {
            self.unsettled.insert(id.to_owned());
        } else {
            self.unsettled.remove(id);
        }
        self.set_row(id, what, cause);
        self.tell_delegation(id, told);
    }

    /// Asks the host what became of the delegation `id`, on a task of its own, with the request
    /// as it was composed and on a connection other than the one that wrote it.
    fn ask_about(&mut self, id: &str) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let Some(attempt) = self.attempts.get_mut(id) else {
            return;
        };
        if attempt.asking {
            return;
        }
        attempt.asking = true;
        let mut host = host;
        host.session = Arc::clone(&attempt.session);
        let composed = attempt.composed.clone();
        let (reach, internal, id) = (
            Arc::clone(&self.reach),
            self.internal_tx.clone(),
            id.to_owned(),
        );
        let (delays, within) = (
            self.shared.timings.repeat_delays,
            self.shared.timings.host_within,
        );
        tokio::spawn(async move {
            let result = ask_again(reach, host, composed, delays, within).await;
            let _ = internal.send(Internal::Asked {
                id,
                result: result.map(Box::new),
            });
        });
    }

    /// What the host said when asked again, if it said anything: a result settles the delegation,
    /// and anything less leaves it unknown.
    fn on_asked(&mut self, id: &str, result: Option<VoiceDelegateResult>) {
        match result {
            Some(result) => {
                let composed = self.attempts.remove(id).map(|attempt| attempt.composed);
                self.host_answered(id, result, composed);
            }
            None => {
                if let Some(attempt) = self.attempts.get_mut(id) {
                    attempt.asking = false;
                }
            }
        }
    }

    /// The host is reached again: what was written and not answered is asked about once more.
    fn ask_after_attempts(&mut self) {
        let waiting: Vec<String> = self
            .attempts
            .iter()
            .filter(|(_, attempt)| !attempt.asking)
            .map(|(id, _)| id.clone())
            .collect();
        for id in waiting {
            self.ask_about(&id);
        }
    }

    /// The path to the host is lost: what was not written is not written, and what was stays
    /// unknown, since the host goes on with a request after its connection ends.
    fn host_path_lost(&mut self) {
        self.unsent.store(true, Ordering::SeqCst);
        let waiting: Vec<Collection> = self.collections.drain(..).collect();
        for collection in waiting {
            self.gate.abandon(collection.offset_ms);
            self.not_sent(&collection.id, Why::HostLost);
        }
        self.cancel_confirmations(Why::HostLost);
        self.arm_collection();
    }

    /// A fragment that belongs to a request arrived after it was read: a challenge the host awaits
    /// a confirmation for is not one to answer.
    fn cancel_challenges(&mut self) {
        self.cancel_confirmations(Why::LateFragment);
    }

    /* ------------------------------------------------------------------------------------- */
    /* The end                                                                               */
    /* ------------------------------------------------------------------------------------- */

    /// Stops a call's media, and says whether the media is stopped: native code returned from the
    /// stop in time, or answered that the call has ended already, as it does for a call it ended
    /// itself.
    async fn stop_media(&self, call: &CallId) -> bool {
        self.shared.stop_media(call).await
    }

    /// Frees the slot, so another call can be started.
    fn release(&self) {
        self.shared.release(self.id);
    }

    /// Ends the call, whatever the cause.
    pub(super) async fn end(&mut self, cause: Cause) -> Closed {
        let timings = self.shared.timings;
        let id = self.id;
        // Nothing not yet written to the host is written from here on, and nobody is asked to
        // confirm what can no longer be sent.
        self.unsent.store(true, Ordering::SeqCst);
        self.tainted.store(true, Ordering::SeqCst);
        // What was asked of the person is over with the call: the record does not say it still
        // waits for them.
        self.sealing.clear();
        let open: Vec<String> = self.confirming.drain().map(|(id, _)| id).collect();
        for id in open {
            self.set_row(&id, "cancelled", Some(Why::CallEnded.word()));
        }
        // What the opening context came to is in the record before the call is said to have ended,
        // so that a person who reads the end reads it too.
        self.settle_the_opening().await;
        // A context send the host had not finished when the call ended was cut short by the end.
        if self.context.take().is_some_and(|send| !send.is_over()) {
            // The call is over, and the send does not go on.
            self.view(|state| state.context = None);
            self.note_the_opening(&Opened::Cut);
        }
        self.view(|state| {
            state.running = false;
            state.begin_ending(id);
        });
        // The mute is no longer advice to anyone once the call is ending.
        self.advice = None;
        // The control closes the call at the service while the media and the host are dealt with,
        // and its news is read meanwhile: a control that nobody reads stops reading its socket.
        let closing = match (&self.control, cause.service_closed()) {
            (Some(CallControl::Managed(control)), false) => {
                let control = control.clone();
                Some(tokio::spawn(async move { control.close().await }))
            }
            // A call the host controls is closed by the host when the grant is revoked.
            _ => None,
        };
        // What the host says of the provider's close, from wherever it comes before the end is
        // recorded: the cause, the news read while the call closes, and the look for the final
        // status. The first word stands.
        let evidence = CloseEvidence::default();
        if let Cause::Host(HostEnding::Reason { provider_close, .. }) = &cause {
            evidence.offer(*provider_close);
        }
        let own_key_call = self.descriptor.as_ref().is_some_and(is_host_controlled);
        let mut draining = self
            .control_events
            .take()
            .map(|events| drain_control_news(events, &evidence));

        let call = self.call.take();
        let already = self.media_stopped.unwrap_or(false);
        let this = &*self;
        let local = async {
            match call {
                // Native code that does not return from a stop never holds the revocation.
                Some(call) => this.stop_media(&call).await,
                None => already,
            }
        };
        let host = self.host.clone();
        let descriptor = self.descriptor.clone();
        let reach = Arc::clone(&self.reach);
        let toward_host = async {
            match (host, descriptor) {
                (Some(host), Some(descriptor)) => Some(
                    stop_and_read(
                        &reach,
                        &host,
                        descriptor.voice_session_id,
                        timings,
                        own_key_call,
                        &evidence,
                    )
                    .await,
                ),
                _ => None,
            }
        };
        let (closed_locally, stopped) = tokio::join!(local, toward_host);
        self.events = None;
        self.media_stopped = Some(closed_locally);
        let stopped = stopped.unwrap_or(Stopped {
            end: HostEnd::NotNeeded,
            may_have_reached: false,
        });
        let host_end = stopped.end;
        // Everything the host's control had told is read before the word is.
        let word = if own_key_call {
            let control = match &self.control {
                Some(CallControl::Host(control)) => Some(control),
                _ => None,
            };
            read_the_word_of_a_stopped_control(
                control,
                draining.take(),
                &evidence,
                timings.host_within,
            )
            .await
        } else {
            CloseWord::of(evidence.get())
        };
        let closed = Closed {
            local: closed_locally,
            host: host_end.clone(),
        };

        // The voice service finalises only a call it controls. A call the host controls is closed
        // by the host when the grant is revoked, and a host that did not confirm it is left to.
        // By the control the host's descriptor names, not the provider the person was shown: a
        // call the host controls is closed through the host whichever was asked for.
        let needs_broker = self.descriptor.is_some() && !own_key_call;
        // A call that the host did not say it closed is left to it, whatever ended the call.
        let left = own_key_call
            .then(|| unsettled_words(word, &host_end, stopped.may_have_reached))
            .flatten();
        let left_to_host = left.is_some();
        // A request written to the host and not answered may have been carried out, and the aftermath
        // never says nothing was done.
        let unsettled = shows_requests_unsettled(
            self.accepting,
            !self.unsettled.is_empty(),
            self.outcomes_uncertain,
        );
        let news_lost = self.outcomes_uncertain;
        // What the end owes is recorded with the end and with the host being told, in one step.
        // The grant may be live at the host until the moment the call was to close, by the host's
        // reading of the clock.
        let mut owed = match (host_end.owed_reason(), &self.descriptor, &self.host) {
            (Some(words), Some(descriptor), Some(host)) => vec![OwedView::revocation(
                words,
                descriptor.voice_session_id,
                owed_until(descriptor.closes_at_ms.get()),
                host,
            )],
            _ => Vec::new(),
        };
        if let (Some(words), Some(descriptor), Some(host)) = (left, &self.descriptor, &self.host) {
            owed.push(OwedView::left_to_host(
                descriptor.voice_session_id,
                owed_until(descriptor.closes_at_ms.get()),
                words,
                host,
            ));
        }
        // A call that the service has no record of is noted in the end's own update, so that the
        // end is never shown without the warning that stands before the next start.
        let no_such_call =
            matches!(cause, Cause::Control(ControlEnd::NoSuchCall)).then(|| self.note_key());
        let shared = &self.shared;
        self.shared.record_end(
            self.id,
            |state| {
                if let Some(key) = no_such_call {
                    shared.note_no_such_call(key);
                }
                state.running = false;
                state.session = None;
                state.control = "none".to_owned();
                state.host = "none".to_owned();
                state.ended = Some(EndedView {
                    owner: id,
                    cause: cause.word().to_owned(),
                    words: ended_words(&cause, left, unsettled, news_lost),
                    closed_locally,
                    host: host_end.clone(),
                    broker: if needs_broker {
                        "pending"
                    } else if left_to_host {
                        "left_to_host"
                    } else if own_key_call {
                        "closed_by_host"
                    } else {
                        "not_needed"
                    }
                    .to_owned(),
                });
                // What the voice service did about the call arrives after this record may be
                // another call's, and the screen is told so until it has.
                if needs_broker {
                    state.finalising_owners.insert(id);
                }
            },
            owed,
        );
        if matches!(cause, Cause::Control(ControlEnd::NoSuchCall)) {
            self.shared.keep();
        }
        // Another call can be started from here; this one is only finalising at the service.
        self.release();
        for reply in self.stops.drain(..) {
            let _ = reply.send(closed.clone());
        }
        self.close_inbox(&closed);

        if needs_broker {
            let broker = self.finalise(&cause, closing, &host_end).await;
            let service =
                self.descriptor
                    .as_ref()
                    .zip(self.host.as_ref())
                    .map(|(descriptor, host)| ServiceCall {
                        call_id: descriptor.call_id.clone(),
                        voice_session_id: descriptor.voice_session_id,
                        until_ms: owed_until(descriptor.closes_at_ms.get()),
                        host: host.clone(),
                    });
            self.shared.record_service(id, broker, service.as_ref());
        }
        if let Some(control) = self.control.take() {
            control.stop();
        }
        self.link = None;
        if let Some(draining) = draining {
            draining.abort();
        }
        self.shared.forget_emergency(self.id);
        closed
    }

    fn note_key(&self) -> NoteKey {
        NoteKey {
            environment: self
                .host
                .as_ref()
                .map(|host| host.environment_id.to_string()),
            generation: self.generation.clone(),
            origin: self.shared.service.origin.clone(),
        }
    }

    /// Finalises the call at the voice service, and says how that went.
    async fn finalise(
        &mut self,
        cause: &Cause,
        closing: Option<
            tokio::task::JoinHandle<
                std::result::Result<
                    kr_client::services::voice_control::Closure,
                    kr_client::services::voice_control::SendError,
                >,
            >,
        >,
        host: &HostEnd,
    ) -> &'static str {
        if cause.service_closed() {
            return "closed_by_service";
        }
        if let Some(closing) = closing
            && matches!(closing.await, Ok(Ok(_)))
        {
            return "closed";
        }
        // The control could not close it. The host tells the service when it revokes, and when it
        // says it did there is nothing to add; otherwise the service's own route can close it.
        if matches!(
            host,
            HostEnd::Revoked {
                broker_notified: true,
                ..
            }
        ) {
            return "closed_by_host";
        }
        let Some(descriptor) = self.descriptor.as_ref() else {
            return "not_confirmed";
        };
        if self
            .shared
            .close_over_http(&self.tokens, &descriptor.call_id)
            .await
        {
            return "closed_over_http";
        }
        "not_confirmed"
    }
}

/// Whether a row in this state is a request that was, or may have been, written to the host and has
/// no answer that says it was done or not done: the host took it and said no more, or what became of
/// it is not known.
fn may_have_been_carried_out(state: &str) -> bool {
    matches!(state, "asking" | "admitted" | "unknown")
}

/// What the host's result says of a delegation: the state its row takes, the cause when the host
/// gave one, and what the model is told. A request the host only accepted is told as accepted and
/// never as done: an acknowledgement proves admission, not execution.
fn answered_as(outcome: &VoiceDelegationOutcome) -> (&'static str, Option<&'static str>, Said) {
    match outcome {
        VoiceDelegationOutcome::Performed { summary, .. } => (
            "performed",
            None,
            Said {
                note: VoiceNote::DelegationPerformed,
                summary: Some(summary.to_string()),
            },
        ),
        VoiceDelegationOutcome::Admitted { .. } => {
            ("admitted", None, VoiceNote::DelegationAdmitted.into())
        }
        VoiceDelegationOutcome::ConfirmationRequired { .. } => (
            "confirmation_required",
            None,
            VoiceNote::DelegationConfirmation.into(),
        ),
        VoiceDelegationOutcome::Refused { reason, .. } => (
            "host_refused",
            Some(reason.as_str()),
            VoiceNote::DelegationHostRefused.into(),
        ),
    }
}

/// The word the screen branches on for `why`: on a call the host controls, the announcement that was
/// not confirmed is the host's to confirm, not the voice service's.
fn cause_word(why: &Why, host_controls: bool) -> &'static str {
    match why {
        Why::BrokerDisagrees if host_controls => "host_disagrees",
        _ => why.word(),
    }
}

/// Whether the host controls the call the descriptor describes: a call on its owner's own key, which
/// no voice service holds.
fn is_host_controlled(descriptor: &VoiceSessionDescriptor) -> bool {
    provider_for(&descriptor.control) == CallProvider::OwnKey
}

/// How long a phone waits before it asks the host again whether its side channel heard a delegation.
const HEARD_RETRY: Duration = Duration::from_millis(250);

/// Asks the host whether its own side channel heard the delegation `id`, and where, and asks again
/// while it has not and `due` has not come. Each ask is a new request under a new identity: an
/// answer that the host has not heard it is not repeated.
async fn ask_until_heard(
    control: &super::host_control::HostControl,
    id: &str,
    due: Instant,
) -> Option<u64> {
    loop {
        // No request starts at or after the moment the wait is over, and one that is under way is
        // given up at that moment.
        if Instant::now() >= due {
            return None;
        }
        match tokio::time::timeout_at(due, control.heard(id)).await {
            Ok(Ok(Some(offset_ms))) => return Some(offset_ms),
            Ok(Ok(None)) => {
                let now = Instant::now();
                if now >= due {
                    return None;
                }
                tokio::time::sleep(HEARD_RETRY.min(due - now)).await;
            }
            Ok(Err(_)) | Err(_) => return None,
        }
    }
}

/// The provider a call runs on, by the control its descriptor names.
fn provider_of(descriptor: &VoiceSessionDescriptor) -> CallProvider {
    provider_for(&descriptor.control)
}

/// The provider a control belongs to.
fn provider_for(control: &VoiceSessionControl) -> CallProvider {
    match control {
        VoiceSessionControl::Host { .. } => CallProvider::OwnKey,
        VoiceSessionControl::Broker { .. } => CallProvider::Managed,
    }
}

/// Whether the end says that a request that was spoken may or may not have been carried out: on a
/// call that acts on speech, a request written to the host that has no answer, or news of the host
/// that overflowed, because what the call did is then not all known. A call that does not act on
/// speech has no request that was spoken.
fn shows_requests_unsettled(accepting: bool, unanswered: bool, news_lost: bool) -> bool {
    accepting && (unanswered || news_lost)
}

/// What an end says: the cause's words, then what it leaves to the host when the call is left to
/// it (`left` is the words of that), then what it leaves unsettled when a request may have been
/// carried out, then that the host's news overflowed when it did, on any call. A cause whose words
/// another sentence follows is given as a sentence, so that a setup clause is ended by a full stop
/// there and nowhere else. A host that was not heard from, or could not find the call, says its own
/// closing sentence, whether the host has since said it closed the call or not.
fn ended_words(cause: &Cause, left: Option<&str>, unsettled: bool, news_lost: bool) -> String {
    let more = unsettled || news_lost;
    let mut said = match (cause, left) {
        // These causes are already the closing sentence.
        (Cause::Host(HostEnding::NotKnown(_)), None) => HOST_FOUND_CLOSED.to_owned(),
        (Cause::Host(HostEnding::Silent), None) => HOST_SILENT_SETTLED.to_owned(),
        (Cause::Host(HostEnding::NotKnown(_) | HostEnding::Silent), Some(words)) => {
            words.to_owned()
        }
        (_, Some(words)) => format!("{} {words}", cause.sentence()),
        (_, None) if more => cause.sentence(),
        (_, None) => cause.words(),
    };
    if unsettled {
        said = format!("{said} {REQUESTS_UNSETTLED}");
    }
    if news_lost {
        said = format!("{said} {NEWS_LOST}");
    }
    said
}

/// The moment this device holds a call to, in milliseconds since the epoch, or none when the call
/// is not one to carry.
///
/// The host says when the call closes. This device holds the call to that, and to no more than it
/// asked for, with room for a clock that is not its own: a closing time later than that is held
/// down to what was asked for, and one that is long past (further than the clock may differ) is
/// not a call to carry. A host whose clock is a little behind gives a time that is a little past,
/// which native code ends the call at.
fn hold_until(host_closes_ms: u64, requested_seconds: u32, now_ms: u64) -> Option<u64> {
    if host_closes_ms.saturating_add(MAX_CLOCK_SKEW_MS) <= now_ms {
        return None;
    }
    let latest = now_ms
        .saturating_add(u64::from(requested_seconds) * 1000)
        .saturating_add(MAX_CLOCK_SKEW_MS);
    Some(host_closes_ms.min(latest))
}

/// What the opening task came to as the call ends, in the order to note it: what it reported, or,
/// when it was still running and reported nothing, that the end cut it short.
///
/// A running task is stopped and awaited before the channel is read, so that a report it makes in
/// the poll the stop cannot cut is in the channel and is the one that stands; read first, that
/// report would be missed and the call said to have been cut short that was given all of it.
async fn what_the_opening_came_to(
    opening: &mut Option<tokio::task::JoinHandle<()>>,
    internal: &mut mpsc::UnboundedReceiver<Internal>,
) -> Vec<Opened> {
    let running = match opening.take() {
        Some(task) => {
            task.abort();
            // Cancelled or finished: either way it is over when this returns.
            let _ = task.await;
            true
        }
        None => false,
    };
    let mut came = Vec::new();
    while let Ok(message) = internal.try_recv() {
        if let Internal::Opened(opened) = message {
            came.push(opened);
        }
    }
    if running && came.is_empty() {
        came.push(Opened::Cut);
    }
    came
}

/// How many ticks the host path is left alone after the host refused to vouch for the call.
const PROBE_PAUSE_TICKS: u32 = 6;

/// Closes `inbox` and answers what it holds: a stop gets `closed`, and a mute is told there is no
/// call. A command sent afterwards fails at once, and a sender waiting for room is let go, so
/// nobody is left waiting on a task that is done.
fn answer_and_close(inbox: &mut mpsc::Receiver<Cmd>, closed: &Closed) {
    inbox.close();
    while let Ok(cmd) = inbox.try_recv() {
        match cmd {
            Cmd::Stop(reply) => {
                let _ = reply.send(closed.clone());
            }
            Cmd::Mute { reply, .. } => {
                let _ = reply.send(Err(CommandError::refused(
                    "this device is not holding a voice call",
                )));
            }
        }
    }
}

/// What a start learned.
enum Reached {
    /// The host's answer.
    Result(VoiceStartResult),
    /// The host answered with a receipt.
    Receipt(Box<kr_protocol::receipt::Receipt>),
    /// The host never said.
    Unknown,
    /// The host's refusal of the start at its hold, read from the record of the action.
    Refused(ClientError),
}

/// The one precondition of a start that names an earlier one.
#[derive(serde::Serialize)]
struct Supersedes {
    supersedes_action_id: ActionId,
}

/// Records a start whose send ended in `error` before the host answered it, and says whether the
/// host refused it at its hold.
///
/// A refusal at the hold and an error that says no byte left this device both mean that the start
/// never reached the hold: it leaves no entry, and the earlier starts stay as they were. Any other
/// answer proves nothing about the hold, so the start stays, hidden, as `kept`.
pub(super) fn record_failed_start(
    shared: &Shared,
    owner: u64,
    error: &ClientError,
    kept: OwedView,
) -> bool {
    let conflict = is_hold_refusal(error);
    if conflict || sent_nothing(error) {
        shared.answered(owner);
    } else {
        shared.settle_start(owner, None, Some(kept), None);
    }
    conflict
}

/// Whether the host refused the start at its hold on this device's earlier start.
fn is_hold_refusal(error: &ClientError) -> bool {
    matches!(error, ClientError::Host(refusal)
        if refusal.code == kr_protocol::error::ErrorCode::DraftConflict)
}

/// Whether the client says that no byte of the start left this device. Any other failure leaves
/// open that the host read it.
const fn sent_nothing(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Withheld
            | ClientError::Misdirected { .. }
            | ClientError::OtherHost
            | ClientError::StillAccounting
            | ClientError::NoActionWindow
            | ClientError::TooManyOutstandingMutations { .. }
            | ClientError::TooManyUnresolvedActions { .. }
    )
}

/// How far from the clock this device's idea of the moment a call closes may be, in milliseconds.
const MAX_CLOCK_SKEW_MS: u64 = 120_000;

/// The moment a grant the host made for a call that closes at `closes_at_ms` is certain to have
/// ended by itself: the host's closing time is the host's reading of its own clock, so it is held
/// back by what the two clocks may differ by.
pub(super) fn owed_until(closes_at_ms: u64) -> u64 {
    closes_at_ms.saturating_add(MAX_CLOCK_SKEW_MS)
}

/// What a stop at the host came to.
pub(super) struct Stopped {
    /// The host's answer, or why there was none.
    pub end: HostEnd,
    /// Whether the stop may have reached the host: it was written, or may have been. A stop whose
    /// connection was not opened or whose request was not composed never did.
    pub may_have_reached: bool,
}

/// Asks `host` to revoke the call's grant, over a connection to that host, and, for a call the host
/// controls whose close the stop did not confirm, looks for the host's final status of the call on
/// the same connection, offering the provider's close it holds to `evidence`. A host that held no
/// such call after the call ended, or revoked the grant without the provider's confirmation, may
/// have the word. A stop that was refused, not sent, or whose answer was lost asks no more, so the
/// close can stay unknown, and a call the voice service controls is never asked about: the host has
/// no final status for it.
///
/// The longest this takes is the connection's reconnection, the stop, and the look, each within its
/// own bound: about 80 seconds with the bounds the device keeps. The collection of the host's news
/// that follows, within `host_within` again, makes the longest end about 100 seconds.
pub(super) async fn stop_and_read(
    reach: &Arc<dyn HostReach>,
    host: &CallHost,
    voice_session_id: VoiceSessionId,
    timings: Timings,
    host_controlled: bool,
    evidence: &CloseEvidence,
) -> Stopped {
    let not_sent = |words| Stopped {
        end: HostEnd::NotTold { words },
        may_have_reached: false,
    };
    let session = if has_ended(&host.session).await {
        match tokio::time::timeout(
            timings.host_within,
            reach.session_to(&host.paired, Some(&host.session)),
        )
        .await
        {
            Ok(Ok(session)) => session,
            Ok(Err(unopened)) => return not_sent(not_reached_words(&unopened)),
            Err(_) => return not_sent("The host could not be reached in time.".to_owned()),
        }
    } else {
        Arc::clone(&host.session)
    };
    let asked = revoke_over(
        &session,
        host.environment_id,
        voice_session_id,
        timings.host_within,
    )
    .await;
    let may_hold_the_word = matches!(
        asked.end,
        HostEnd::NotHeld { .. }
            | HostEnd::Revoked {
                broker_notified: false,
                ..
            }
    );
    if host_controlled && may_hold_the_word && evidence.get().is_none() {
        let link = SessionLink::new(session, host.environment_id);
        final_close_word(
            &link,
            voice_session_id,
            evidence,
            PollLimits {
                beat: timings.final_status_beat,
                within: timings.final_status_within,
                request_within: timings.host_within,
            },
        )
        .await;
    }
    Stopped {
        end: asked.end,
        may_have_reached: asked.may_have_reached,
    }
}

/// What a person is told when a connection to the host was not opened to stop the call, by the
/// cause: a host that did not answer is not reached, a host that has no room for this computer's
/// connection, or a computer that holds as many as it keeps, says so, and a refusal is the host's
/// own word, naming the request it refused. A refusal of the connection itself asked the host
/// nothing: this device may have been unable to give it the lease it needs, so the words say that
/// the connection was not opened and not that the host refused it. The words are a sentence, ending
/// in a full stop, since a problem adds its own sentence after them.
fn not_reached_words(unopened: &Unopened) -> String {
    let mut words = told_by_cause(unopened);
    if !words.ends_with('.') {
        words.push('.');
    }
    words
}

fn told_by_cause(unopened: &Unopened) -> String {
    match unopened {
        Unopened::Unreached(error) => format!("The host could not be reached: {}", error.message),
        Unopened::HostFull => "The host cannot take another connection from this computer just \
                               now."
            .to_owned(),
        Unopened::BudgetFull => "This computer already holds as many connections to this host as \
                                 it keeps at once."
            .to_owned(),
        Unopened::Refused(asked, error) => match asked.request() {
            Some(request) => format!("The host refused to {request}: {}", error.message),
            None => format!(
                "The connection to the host was not opened: {}",
                error.message
            ),
        },
        Unopened::NotAdmitted(words) => {
            format!("The connection to the host was not opened: {words}")
        }
    }
}

/// What a probe whose connection was not opened came to: a host that was not reached is not told,
/// and any other cause says why, since the host answered or was not asked.
fn probe_when_not_opened(unopened: &Unopened) -> Probe {
    match unopened {
        Unopened::Unreached(_) => Probe::Unreached,
        other => Probe::NotOpened(not_reached_words(other)),
    }
}

/// Reaches a host that was lost, and asks whether it still knows the call.
///
/// The read is the context of the call's first session, which the host answers only for a voice
/// session it holds: an answer is "the host is back", and a refusal is reported and ends nothing.
async fn probe_host(
    reach: Arc<dyn HostReach>,
    host: CallHost,
    descriptor: VoiceSessionDescriptor,
    within: Duration,
) -> Probe {
    let session = match tokio::time::timeout(within, reach.session_to(&host.paired, None)).await {
        Ok(Ok(session)) => session,
        Ok(Err(unopened)) => return probe_when_not_opened(&unopened),
        Err(_) => return Probe::Unreached,
    };
    let Some(session_id) = descriptor.session_ids.iter().next().copied() else {
        return Probe::Back(session);
    };
    let params = VoiceContextParams {
        voice_session_id: descriptor.voice_session_id,
        session_id,
        selected: kr_protocol::scalars::CanonicalSet::new(),
        delegation_id: Nullable::null(),
    };
    match tokio::time::timeout(
        within,
        session.read::<_, kr_protocol::voice::VoiceContextResult>(Method::VoiceContext, &params),
    )
    .await
    {
        Ok(Ok(_)) => Probe::Back(session),
        Ok(Err(error)) => match Unopened::of_connection(&session, &error) {
            // The host refused the connection itself, for its bound or at its admission: the
            // connection was not opened, and the cause says why.
            Some(unopened) => probe_when_not_opened(&unopened),
            None => match error {
                ClientError::Host(error) => Probe::Refused(error.message),
                _ => Probe::Unreached,
            },
        },
        Err(_) => Probe::Unreached,
    }
}

#[cfg(test)]
mod tests {

    /// KR-REQ-19.08: a connection that was not opened for want of room is told as that, and not as a
    /// host that could not be reached; a host that did not answer is told as not reached.
    #[test]
    fn a_connection_refused_for_want_of_room_is_not_told_as_unreached() {
        let unreached = not_reached_words(&Unopened::Unreached(CommandError::unavailable("gone")));
        assert!(
            unreached.starts_with("The host could not be reached"),
            "{unreached}"
        );
        for full in [Unopened::HostFull, Unopened::BudgetFull] {
            let words = not_reached_words(&full);
            assert!(!words.contains("could not be reached"), "{words}");
            assert!(words.contains("connection"), "{words}");
        }
    }

    /// KR-REQ-19.08: a refusal names the request the host refused, and a refusal of the connection
    /// itself, which asked the host nothing and may be this device's own failure to give it the
    /// lease it needs, is not told as the host refusing.
    #[test]
    fn a_refusal_names_the_request_and_a_connection_not_opened_is_not_called_a_refusal() {
        use crate::connection::Asked;

        let refused = |asked| {
            not_reached_words(&Unopened::Refused(
                asked,
                CommandError::unavailable("its words"),
            ))
        };
        let connection = refused(Asked::Connection);
        assert!(connection.contains("its words"), "{connection}");
        assert!(!connection.contains("refused"), "{connection}");
        let request = refused(Asked::HostInfo);
        assert!(request.contains("its words"), "{request}");
        assert!(request.contains("refused to say who it is"), "{request}");
    }

    /// KR-REQ-19.08: the words a problem starts with end in a full stop whatever the host's own words
    /// end in, since the problem adds a sentence after them.
    #[test]
    fn the_words_of_every_cause_end_in_a_full_stop() {
        use crate::connection::Asked;

        for unopened in [
            Unopened::Unreached(CommandError::unavailable("gone")),
            Unopened::NotAdmitted(crate::connection::HostWords::said("open a new connection")),
            Unopened::Refused(Asked::HostInfo, CommandError::unavailable("no")),
            Unopened::Refused(Asked::Connection, CommandError::unavailable("no.")),
            Unopened::HostFull,
            Unopened::BudgetFull,
        ] {
            let words = not_reached_words(&unopened);
            assert!(words.ends_with('.'), "{words}");
            assert!(!words.ends_with(".."), "{words}");
        }
    }

    /// KR-REQ-19.08: a probe whose connection was not opened tells why for every cause but a host
    /// that was not reached: a refusal is not told as unreached.
    #[test]
    fn a_probe_that_was_refused_is_not_unreached() {
        use crate::connection::Asked;

        assert!(matches!(
            probe_when_not_opened(&Unopened::Unreached(CommandError::unavailable("gone"))),
            Probe::Unreached
        ));
        for unopened in [
            Unopened::HostFull,
            Unopened::BudgetFull,
            Unopened::NotAdmitted(crate::connection::HostWords::said("no")),
            Unopened::Refused(Asked::HostInfo, CommandError::unavailable("no")),
            Unopened::Refused(Asked::Connection, CommandError::unavailable("no")),
        ] {
            assert!(
                matches!(probe_when_not_opened(&unopened), Probe::NotOpened(_)),
                "{unopened:?}"
            );
        }
    }
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    /// The fields of each record written through `tracing` while it is in place.
    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

    struct Fields<'a>(&'a mut BTreeMap<String, String>);

    impl tracing::field::Visit for Fields<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    impl tracing::Subscriber for Written {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = BTreeMap::new();
            event.record(&mut Fields(&mut fields));
            self.0.lock().expect("the record").push(fields);
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    /// The host's news that ends the control, read while the call closes, offers the host's word of
    /// the provider's close to the evidence, and the first word stands; the rest of the host's news
    /// offers nothing.
    #[test]
    fn the_hosts_end_read_while_the_call_closes_offers_its_word_and_the_first_word_stands() {
        let evidence = CloseEvidence::default();
        let mut last = None;
        super::note_while_closing(CallNews::Host(HostNews::Dropped), &mut last, &evidence);
        assert_eq!(evidence.get(), None);
        let ended = |provider_close| {
            CallNews::Host(HostNews::Ended(HostEnding::Reason {
                reason: VoiceEndReason::Deadline,
                provider_close,
            }))
        };
        super::note_while_closing(ended(VoiceProviderClose::Unconfirmed), &mut last, &evidence);
        super::note_while_closing(ended(VoiceProviderClose::Confirmed), &mut last, &evidence);
        assert_eq!(evidence.get(), Some(VoiceProviderClose::Unconfirmed));
        assert_eq!(last, None);
    }

    /// Each failed attempt to attach the control is written down once, as its kind and a fixed
    /// sentence, whatever the kind: the line has two fields, so it can hold nothing of the exchange.
    /// An attempt that fails while the call is being ended is written down too, and the end the
    /// control tells is still kept.
    #[test]
    fn a_failed_attempt_is_written_down_by_its_kind_and_nothing_else() {
        let written = Written::default();
        let mut last = None;
        let evidence = CloseEvidence::default();
        tracing::subscriber::with_default(written.clone(), || {
            super::write_failed_attempt(AttemptFailure::TokenService);
            super::note_while_closing(
                CallNews::Service(ControlNews::AttemptFailed(AttemptFailure::ServerError)),
                &mut last,
                &evidence,
            );
            super::note_while_closing(
                CallNews::Service(ControlNews::Detached),
                &mut last,
                &evidence,
            );
            super::note_while_closing(
                CallNews::Service(ControlNews::Ended(ControlEnd::Unreachable)),
                &mut last,
                &evidence,
            );
        });
        assert_eq!(last, Some(ControlEnd::Unreachable));
        assert_eq!(
            evidence.get(),
            None,
            "the service's news is no word of the provider's close"
        );
        let lines = written.0.lock().expect("the record").clone();
        let said = |kind: &str| {
            BTreeMap::from([
                ("kind".to_owned(), format!("{kind:?}")),
                (
                    "message".to_owned(),
                    "a voice control attempt failed".to_owned(),
                ),
            ])
        };
        assert_eq!(
            lines,
            [said("token service unavailable"), said("status 5xx")],
            "one line for each attempt, two fields in each"
        );
    }

    /// A request the host took and did not say it carried out is one the end cannot say nothing was
    /// done for, as one it asked about and was not answered, or has not yet written.
    #[test]
    fn a_request_the_host_took_and_did_not_carry_out_is_not_one_nothing_was_done_for() {
        for state in ["asking", "admitted", "unknown"] {
            assert!(may_have_been_carried_out(state), "{state}");
        }
        for state in [
            "collecting",
            "refused",
            "not_sent",
            "cancelled",
            "performed",
            "host_refused",
            "confirmation_required",
        ] {
            assert!(!may_have_been_carried_out(state), "{state}");
        }
    }

    /// A set whose proof and marker are in hand is frozen only before the time the news may be read
    /// until: handled at that time or after it, with the owner's deadline due as well, the
    /// completion is none and the set is refused as not drained.
    #[test]
    fn a_completion_handled_at_or_after_the_deadline_freezes_nothing() {
        let record = Record {
            openings: 1,
            breaks: 0,
            capturing: true,
        };
        let stage = |until: Instant| Stage::Draining {
            token: Some(7),
            record: Some(record),
            until,
        };
        let read = VecDeque::from([7_u64]);
        let now = Instant::now();
        let later = now + Duration::from_millis(1);
        assert!(stage(later).may_freeze(&read, now), "before the deadline");
        assert!(!stage(now).may_freeze(&read, now), "at the deadline");
        assert!(!stage(now).may_freeze(&read, later), "after the deadline");
        assert!(
            !stage(later).may_freeze(&VecDeque::new(), now),
            "no marker read"
        );
        assert!(
            !Stage::Draining {
                token: Some(7),
                record: None,
                until: later,
            }
            .may_freeze(&read, now),
            "no proof"
        );
        assert!(!Stage::Waiting.may_freeze(&read, now), "still waiting");
    }

    /// What the host says of a delegation is what the row and the model are told: a request the host
    /// only accepted is never told as done, a refusal carries the host's reason, and what the host
    /// performed is told with its own summary.
    #[test]
    fn what_the_host_answers_is_told_as_it_answered() {
        let action_id = ActionId::new(kr_ipc::new_uuid());
        let (state, cause, told) = answered_as(&VoiceDelegationOutcome::Admitted {
            action_id,
            note: "accepted".to_owned(),
        });
        let told = told.managed_words();
        assert_eq!((state, cause), ("admitted", None));
        assert!(told.contains("not known"), "{told}");
        assert!(
            !told.starts_with(VoiceNote::DelegationPerformed.words()),
            "{told}"
        );

        let (state, _, told) = answered_as(&VoiceDelegationOutcome::Performed {
            action_id,
            summary: "session one is running".to_owned(),
        });
        let told = told.managed_words();
        assert_eq!(state, "performed");
        assert!(
            told.starts_with(VoiceNote::DelegationPerformed.words()),
            "{told}"
        );
        assert!(told.ends_with("session one is running"), "{told}");

        let (state, cause, _) = answered_as(&VoiceDelegationOutcome::Refused {
            reason: kr_protocol::voice::VoiceRefusal::NotUnderstood,
            message: "not read".to_owned(),
        });
        assert_eq!((state, cause), ("host_refused", Some("not_understood")));
    }

    use super::*;
    use crate::voice::cause::{HOST_UNCONFIRMED, HOST_UNHEARD, LEFT_TO_HOST, host_closed_the_call};
    use kr_protocol::voice_host::{VoiceEndReason, VoiceProviderClose};

    /// A delegation the host did not confirm is worded as the host's on a call the host controls,
    /// and as the voice service's on a call it holds; every other cause is worded the same on both.
    #[test]
    fn an_announcement_that_was_not_confirmed_is_the_hosts_on_a_call_the_host_controls() {
        assert_eq!(cause_word(&Why::BrokerDisagrees, true), "host_disagrees");
        assert_eq!(cause_word(&Why::BrokerDisagrees, false), "broker_disagrees");
        for host_controls in [true, false] {
            assert_eq!(
                cause_word(&Why::CallEnded, host_controls),
                Why::CallEnded.word()
            );
        }
    }

    /// A call is closed as the control its descriptor names, whichever provider was asked for.
    #[test]
    fn a_call_is_cleaned_up_as_the_control_its_descriptor_names_whichever_provider_was_asked_for() {
        assert_eq!(
            provider_for(&VoiceSessionControl::Host {
                heartbeat_seconds: 20
            }),
            CallProvider::OwnKey
        );
        assert_eq!(
            provider_for(&VoiceSessionControl::Broker {
                origin: "https://voice.example".to_owned(),
                control_path: "/control".to_owned(),
                heartbeat_seconds: 20,
            }),
            CallProvider::Managed
        );
    }

    /// A request that was spoken is unsettled only on a call that acts on speech, and news of the host
    /// that overflowed is told on every call, in a sentence of its own.
    #[test]
    fn overflowed_news_is_told_on_a_call_that_does_not_act_on_speech_in_a_sentence_of_its_own() {
        assert!(
            !shows_requests_unsettled(false, false, true),
            "no request can be spoken on a call that does not act on speech"
        );
        assert!(shows_requests_unsettled(true, false, true));
        assert!(
            shows_requests_unsettled(true, true, false),
            "a request with no answer"
        );
        assert!(
            !shows_requests_unsettled(false, true, false),
            "no request can be spoken"
        );
        assert!(!shows_requests_unsettled(true, false, false));
        let news = "This phone did not receive all of the host's news about the call, so some of what the call did may not be shown.";
        // A call that does not act on speech: the sentence of its own, and none about a request.
        assert_eq!(
            ended_words(&Cause::Requested, None, false, true),
            format!("You ended the call. {news}")
        );
        // A call that acts on speech: the sentence about a request, then the sentence of its own.
        assert_eq!(
            ended_words(&Cause::Requested, None, true, true),
            format!("You ended the call. {REQUESTS_UNSETTLED} {news}")
        );
        assert_eq!(
            ended_words(&Cause::Requested, None, false, false),
            "You ended the call."
        );
    }

    /// The closing time this device holds a call to is the host's, held down to what was asked
    /// for with room for a clock that is not its own, and a call that closed long ago is not
    /// carried.
    #[test]
    fn a_call_is_held_to_the_host_s_closing_time_within_what_was_asked_for() {
        const NOW: u64 = 1_000_000_000;
        // As asked: ten minutes.
        assert_eq!(hold_until(NOW + 600_000, 600, NOW), Some(NOW + 600_000));
        // A host whose clock is ahead gives a later time than was asked for: the call is held to
        // what was asked for, with the room for clocks, and not ended for it.
        assert_eq!(
            hold_until(NOW + 100_000_000, 600, NOW),
            Some(NOW + 600_000 + MAX_CLOCK_SKEW_MS)
        );
        // A host whose clock is a little behind gives a time a little past, and the call is
        // carried: native code ends it at that moment.
        assert_eq!(hold_until(NOW - 5_000, 600, NOW), Some(NOW - 5_000));
        // One that closed longer ago than clocks differ is not a call to carry.
        assert_eq!(hold_until(NOW - MAX_CLOCK_SKEW_MS, 600, NOW), None);
    }

    /// The call ends while the opening task is inside a poll, before it publishes what it came to:
    /// the poll cannot be cut, so the task publishes as the end waits for it, and the report is not
    /// lost to a call that says it was cut short. The task is held where it stands by a channel the
    /// test lets it go through after the end has been polled once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_report_the_opening_task_publishes_as_the_call_ends_is_not_recorded_as_cut_short() {
        let (internal_tx, mut internal) = mpsc::unbounded_channel();
        let (entered_tx, entered) = oneshot::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let mut opening = Some(tokio::spawn(async move {
            entered_tx.send(()).expect("the test waits");
            // Inside this poll until the test lets it go: abort takes effect at the next await.
            released.recv().expect("the test lets it go");
            let _ = internal_tx.send(Internal::Opened(Opened::Given));
        }));
        entered.await.expect("the task is inside its poll");

        let mut settling = std::pin::pin!(what_the_opening_came_to(&mut opening, &mut internal));
        let early = tokio::select! {
            biased;
            came = &mut settling => Some(came),
            () = async {} => None,
        };
        release.send(()).expect("the task waits");
        let came = match early {
            Some(came) => came,
            None => settling.await,
        };

        assert!(
            matches!(came.as_slice(), [Opened::Given]),
            "the report the task made as the call ended is the one that stands: {}",
            came.len()
        );
    }

    /// An opening task that never reports was cut short by the end, and says so once.
    #[tokio::test]
    async fn an_opening_task_that_never_reports_is_recorded_as_cut_short() {
        let (_internal_tx, mut internal) = mpsc::unbounded_channel();
        let mut opening = Some(tokio::spawn(std::future::pending::<()>()));

        let came = what_the_opening_came_to(&mut opening, &mut internal).await;

        assert!(matches!(came.as_slice(), [Opened::Cut]));
    }

    /// A service that confirmed some parts of the opening context and never said whether it took
    /// the next has not refused it: what the person reads says how many it confirmed and that it did
    /// not say, and says nothing of a refusal. A refusal is still one.
    #[test]
    fn a_part_the_service_never_answered_is_not_said_to_have_been_refused() {
        let stopped = |stopped_by| OpeningContextSent {
            accepted: 1,
            total: 3,
            stopped_by: Some(stopped_by),
        };
        for lost in [SendError::Lost, SendError::Unanswered] {
            let Opened::Sent { uncertain, .. } = Opened::of(&stopped(lost)) else {
                panic!("a part stopped it");
            };
            assert!(uncertain);
        }
        let Opened::Sent {
            uncertain: refused, ..
        } = Opened::of(&stopped(SendError::Busy))
        else {
            panic!("a part stopped it");
        };
        assert!(!refused, "control: a request turned away is not uncertain");

        let (_, words) = Opened::of(&stopped(SendError::Lost))
            .problem()
            .expect("a problem");
        assert!(words.contains("confirmed 1 of its 3 parts"), "{words}");
        assert!(words.contains("did not say whether it took"), "{words}");
        assert!(!words.contains("and not the next"), "{words}");
        let (_, refused_words) = Opened::of(&stopped(SendError::Busy))
            .problem()
            .expect("a problem");
        assert!(
            refused_words.contains("and not the next"),
            "{refused_words}"
        );
    }

    /// Nobody is left waiting on an owner that is done: what its inbox holds is answered, and a
    /// command sent afterwards is turned away at once instead of waiting for an answer that no one
    /// will give.
    #[tokio::test]
    async fn a_closed_inbox_answers_what_it_holds_and_turns_later_senders_away() {
        let (commands, mut inbox) = mpsc::channel(8);
        let (stop, stopped) = oneshot::channel();
        let (mute, muted) = oneshot::channel();
        commands.send(Cmd::Stop(stop)).await.expect("room");
        commands
            .send(Cmd::Mute {
                what: Mute::Microphone,
                muted: true,
                reply: mute,
            })
            .await
            .expect("room");

        answer_and_close(
            &mut inbox,
            &Closed {
                local: true,
                host: HostEnd::NotNeeded,
            },
        );

        assert!(stopped.await.expect("the stop is answered").local);
        muted
            .await
            .expect("the mute is answered")
            .expect_err("there is no call to mute");
        let (late, _) = oneshot::channel();
        assert!(
            commands.send(Cmd::Stop(late)).await.is_err(),
            "a command sent after the end is turned away"
        );
    }

    /// The host's news of its send governs a reply that failed and a call that ended before the
    /// reply came, as it governs a reply that came late: a send that is done or stopped is not
    /// restored to a problem, and its stopped notice is not replaced.
    #[test]
    fn a_failed_reply_or_an_end_before_the_reply_does_not_undo_the_news_of_a_finished_send() {
        let id = ActionId::new(kr_ipc::new_uuid());
        let missing = [Opened::HostUnanswered, Opened::HostRefused, Opened::Cut];
        let mut send = ContextSend::begun(id);
        // Nothing of the send is known yet: what is missing from the reply is a problem.
        for (at, opened) in missing.iter().enumerate() {
            assert!(opened.applies_after(Some(&send)), "missing {at}");
        }
        assert!(Opened::HostUnanswered.applies_after(None));
        send.news(id, 2, 5, 0, VoiceContextState::Sending);
        for (at, opened) in missing.iter().enumerate() {
            assert!(
                opened.applies_after(Some(&send)),
                "missing {at} while sending"
            );
        }
        // Done, then a time-out of the reply, a refusal of it, or the call's end before it.
        send.news(id, 5, 5, 0, VoiceContextState::Done);
        for (at, opened) in missing.iter().enumerate() {
            assert!(
                !opened.applies_after(Some(&send)),
                "missing {at} after done"
            );
        }
        // Stopped, then the same.
        let mut stopped = ContextSend::begun(id);
        stopped.news(
            id,
            1,
            5,
            1,
            VoiceContextState::Stopped {
                stopped_by: kr_protocol::voice_host::VoiceContextStop::SidebandLost,
            },
        );
        for (at, opened) in missing.iter().enumerate() {
            assert!(
                !opened.applies_after(Some(&stopped)),
                "missing {at} after stopped"
            );
        }
        // What the news itself brings still applies.
        assert!(
            Opened::HostStopped {
                appended: 1,
                of: 5,
                unconfirmed: true
            }
            .applies_after(Some(&stopped))
        );
        assert!(Opened::Given.applies_after(Some(&send)));
    }

    fn stop_revoked(broker_notified: bool) -> HostEnd {
        HostEnd::Revoked {
            fence: crate::commands::VoiceFence::NotOwed,
            broker_notified,
        }
    }

    fn empty_words() -> String {
        String::new()
    }

    /// A call is closed when the host said OpenAI confirmed the close, or the host's answer to the
    /// stop did; nothing else says so, whatever answer came to the stop and whatever ended the call.
    #[test]
    fn a_call_is_closed_only_when_the_host_said_that_openai_confirmed_it() {
        let stops = [
            (stop_revoked(true), true),
            (stop_revoked(false), false),
            (
                HostEnd::NotHeld {
                    words: empty_words(),
                },
                false,
            ),
            (
                HostEnd::Refused {
                    words: empty_words(),
                },
                false,
            ),
            (
                HostEnd::NotTold {
                    words: empty_words(),
                },
                false,
            ),
            (HostEnd::NotNeeded, false),
        ];
        for (stop, confirms) in &stops {
            assert!(
                host_closed_the_call(CloseWord::Confirmed, stop),
                "a confirmed word settles the call under {stop:?}"
            );
            for word in [CloseWord::Unconfirmed, CloseWord::Unheard] {
                assert_eq!(
                    host_closed_the_call(word, stop),
                    *confirms,
                    "{word:?} settles the call only when the stop confirms it: {stop:?}"
                );
            }
        }
    }

    /// What a call is left to is worded by what was heard and what the stop came to: a settled call
    /// is left to nobody; a word of not confirmed, or a revoked grant with nothing heard, is the
    /// host's own failure to confirm; a host that was asked and said nothing of the close is not
    /// heard from; and only a stop that was not sent leaves the host's own rule.
    #[test]
    fn what_a_call_is_left_to_is_worded_by_the_word_and_by_the_stop() {
        let not_told = HostEnd::NotTold {
            words: empty_words(),
        };
        let not_held = HostEnd::NotHeld {
            words: empty_words(),
        };
        let refused = HostEnd::Refused {
            words: empty_words(),
        };
        for may in [false, true] {
            assert_eq!(unsettled_words(CloseWord::Confirmed, &not_held, may), None);
            assert_eq!(
                unsettled_words(CloseWord::Unheard, &stop_revoked(true), may),
                None
            );
            for stop in [
                &not_held,
                &refused,
                &not_told,
                &stop_revoked(false),
                &HostEnd::NotNeeded,
            ] {
                assert_eq!(
                    unsettled_words(CloseWord::Unconfirmed, stop, may),
                    Some(HOST_UNCONFIRMED),
                    "{stop:?}"
                );
            }
            assert_eq!(
                unsettled_words(CloseWord::Unheard, &stop_revoked(false), may),
                Some(HOST_UNCONFIRMED)
            );
            assert_eq!(
                unsettled_words(CloseWord::Unheard, &not_held, may),
                Some(HOST_UNHEARD)
            );
            assert_eq!(
                unsettled_words(CloseWord::Unheard, &refused, may),
                Some(HOST_UNHEARD)
            );
            assert_eq!(
                unsettled_words(CloseWord::Unheard, &HostEnd::NotNeeded, may),
                Some(LEFT_TO_HOST)
            );
        }
        assert_eq!(
            unsettled_words(CloseWord::Unheard, &not_told, false),
            Some(LEFT_TO_HOST),
            "a stop that was not sent leaves the host's own rule"
        );
        assert_eq!(
            unsettled_words(CloseWord::Unheard, &not_told, true),
            Some(HOST_UNHEARD),
            "a stop that may have reached the host does not"
        );
    }

    /// A close the host tells as the provider's, with no confirmation, is not "OpenAI closed the
    /// call": the host's connection to it ended.
    #[test]
    fn a_provider_closed_end_the_host_could_not_confirm_is_not_said_to_be_openais_close() {
        let ended = |provider_close| {
            Cause::Host(HostEnding::Reason {
                reason: VoiceEndReason::ProviderClosed,
                provider_close,
            })
        };
        assert_eq!(
            ended(VoiceProviderClose::Confirmed).words(),
            "OpenAI closed the call."
        );
        assert_eq!(
            ended(VoiceProviderClose::Unconfirmed).words(),
            "The host's connection to the call at OpenAI ended."
        );
    }

    /// A host that could not find the call, or was not heard from, says its own closing sentence:
    /// the one that leaves the call to it when nothing says it is closed, and the one that says it
    /// was closed when the host has since said so.
    #[test]
    fn a_host_that_was_lost_or_not_heard_says_its_own_closing_sentence() {
        let lost = Cause::Host(HostEnding::NotKnown(
            kr_protocol::voice_host::VoiceHostRefusal::UnknownCall,
        ));
        let silent = Cause::Host(HostEnding::Silent);
        assert_eq!(
            ended_words(&lost, None, false, false),
            crate::voice::cause::HOST_FOUND_CLOSED
        );
        assert_eq!(
            ended_words(&silent, None, false, false),
            crate::voice::cause::HOST_SILENT_SETTLED
        );
        for cause in [&lost, &silent] {
            assert_eq!(
                cause.words(),
                crate::voice::cause::HOST_UNHEARD,
                "the cause's own words are the host's that this phone did not hear from"
            );
            assert_eq!(
                ended_words(cause, Some(crate::voice::cause::HOST_UNHEARD), false, false),
                crate::voice::cause::HOST_UNHEARD,
                "the sentence that leaves the call to the host stands alone"
            );
            assert_eq!(
                ended_words(cause, Some(crate::voice::cause::LEFT_TO_HOST), false, true),
                format!("{} {NEWS_LOST}", crate::voice::cause::LEFT_TO_HOST)
            );
        }
    }

    /// A setup clause is ended by a full stop where another sentence follows it, and only there:
    /// alone it has none, a clause that already ends in one gets no second, and the causes that are
    /// sentences are joined as they stand.
    #[test]
    fn a_step_clause_is_ended_by_a_full_stop_where_another_sentence_follows_it() {
        let mismatch = "the host started the call on another provider than the one this device showed, so the call was ended";
        let clause = format!("The call could not be set up on this device: {mismatch}");
        let step = Cause::Step(mismatch.to_owned());
        let left = crate::voice::cause::LEFT_TO_HOST;
        // Alone: nothing is added.
        assert_eq!(ended_words(&step, None, false, false), clause);
        // Before the sentence that leaves the call to the host.
        assert_eq!(
            ended_words(&step, Some(left), false, false),
            "The call could not be set up on this device: the host started the call on another provider than the one this device showed, so the call was ended. The call has ended on this phone. This host starts closing the call at OpenAI two minutes after it last heard from this phone; if it cannot confirm that, the call may keep running on your OpenAI account until OpenAI ends it."
        );
        // Before the sentence for a request that may have been carried out.
        assert_eq!(
            ended_words(&step, None, true, false),
            format!("{clause}. {REQUESTS_UNSETTLED}")
        );
        // Before both.
        assert_eq!(
            ended_words(&step, Some(left), true, false),
            format!("{clause}. {left} {REQUESTS_UNSETTLED}")
        );
        // A clause that ends in a full stop already gets no second one.
        let stopped = Cause::Step("the service said no.".to_owned());
        assert_eq!(
            ended_words(&stopped, Some(left), false, false),
            format!("The call could not be set up on this device: the service said no. {left}")
        );
        // A host that lost its connection to OpenAI has tried to close the call and does not try
        // again: its end says only that it could not confirm the closure.
        let lost = Cause::Host(HostEnding::Reason {
            reason: VoiceEndReason::SidebandLost,
            provider_close: VoiceProviderClose::Unconfirmed,
        });
        assert_eq!(
            ended_words(
                &lost,
                Some(crate::voice::cause::HOST_UNCONFIRMED),
                false,
                false
            ),
            "The host lost its connection to OpenAI and could not restore it, so the call was ended. The call has ended on this phone. The host could not confirm that OpenAI closed the call, so the call may keep running on your OpenAI account until OpenAI ends it."
        );
        assert_eq!(
            ended_words(&lost, None, false, false),
            "The host lost its connection to OpenAI and could not restore it, so the call was ended."
        );
        // A cause that is a sentence is joined as it stands.
        assert_eq!(
            ended_words(&Cause::NativeFailed, Some(left), true, false),
            format!("The connection to the voice provider failed. {left} {REQUESTS_UNSETTLED}")
        );
        assert_eq!(
            ended_words(&Cause::NativeFailed, None, false, false),
            "The connection to the voice provider failed."
        );
    }

    /// An end is told in whole sentences by what the cause was, what the host said of the provider's
    /// close, and what the stop came to: the cause's own sentence, then the sentence that says what
    /// the call is left to, and nothing of the host's own rule unless the stop was not sent.
    #[test]
    fn an_end_is_told_in_whole_sentences_by_the_cause_the_word_and_the_stop() {
        let told = |cause: &Cause, word, stop: &HostEnd, may| {
            ended_words(cause, unsettled_words(word, stop, may), false, false)
        };
        let not_told = HostEnd::NotTold {
            words: empty_words(),
        };
        let not_held = HostEnd::NotHeld {
            words: empty_words(),
        };
        // The person's stop: the cause, then what the host did not say.
        let requested = Cause::Requested;
        assert_eq!(
            told(&requested, CloseWord::Confirmed, &not_held, true),
            "You ended the call."
        );
        for (word, stop, may, left) in [
            (
                CloseWord::Unconfirmed,
                &stop_revoked(false),
                true,
                HOST_UNCONFIRMED,
            ),
            (
                CloseWord::Unheard,
                &stop_revoked(false),
                true,
                HOST_UNCONFIRMED,
            ),
            (CloseWord::Unheard, &not_held, true, HOST_UNHEARD),
            (CloseWord::Unheard, &not_told, true, HOST_UNHEARD),
            (CloseWord::Unheard, &not_told, false, LEFT_TO_HOST),
        ] {
            assert_eq!(
                told(&requested, word, stop, may),
                format!("You ended the call. {left}"),
                "{word:?} {stop:?} {may}"
            );
        }
        // A provider's close the host could not confirm: the host's connection ended, and the call is
        // left to the host's own failure to confirm.
        let unconfirmed_close = Cause::Host(HostEnding::Reason {
            reason: VoiceEndReason::ProviderClosed,
            provider_close: VoiceProviderClose::Unconfirmed,
        });
        assert_eq!(
            told(
                &unconfirmed_close,
                CloseWord::Unconfirmed,
                &stop_revoked(false),
                true
            ),
            format!("The host's connection to the call at OpenAI ended. {HOST_UNCONFIRMED}")
        );
        // A host that was not heard from, or could not find the call: the closing sentence of its
        // own, whatever the host says later.
        let silent = Cause::Host(HostEnding::Silent);
        let lost = Cause::Host(HostEnding::NotKnown(
            kr_protocol::voice_host::VoiceHostRefusal::UnknownCall,
        ));
        for (word, stop, may, expected) in [
            (
                CloseWord::Confirmed,
                &not_held,
                true,
                crate::voice::cause::HOST_SILENT_SETTLED,
            ),
            (
                CloseWord::Unconfirmed,
                &stop_revoked(false),
                true,
                HOST_UNCONFIRMED,
            ),
            (CloseWord::Unheard, &not_held, true, HOST_UNHEARD),
            (CloseWord::Unheard, &not_told, false, LEFT_TO_HOST),
        ] {
            assert_eq!(
                told(&silent, word, stop, may),
                expected,
                "silent: {word:?} {stop:?}"
            );
        }
        assert_eq!(
            told(&lost, CloseWord::Confirmed, &not_held, true),
            crate::voice::cause::HOST_FOUND_CLOSED
        );
        assert_eq!(
            told(&lost, CloseWord::Unheard, &not_held, true),
            HOST_UNHEARD
        );
    }

    use crate::voice::host_control::{HostLink, LinkFuture, WriteError};
    use kr_protocol::voice_host::{
        VoiceContextSendParams, VoiceContextSendResult, VoiceControlAnswer, VoiceControlParams,
        VoiceHostCallState,
    };

    /// A host that answers every heartbeat the same way: a call it closed, with this word of the
    /// provider's close, or, with no word, a call that is still open.
    struct HeartbeatAnswers(Option<VoiceProviderClose>);

    impl HostLink for HeartbeatAnswers {
        fn control<'a>(
            &'a self,
            _action_id: ActionId,
            _params: &'a VoiceControlParams,
        ) -> LinkFuture<'a, VoiceControlAnswer> {
            let answer = match self.0 {
                Some(word) => VoiceControlAnswer::Heartbeat {
                    state: VoiceHostCallState::Closed {
                        reason: VoiceEndReason::Stop,
                    },
                    remaining_seconds: 0,
                    news: Vec::new(),
                    dropped: false,
                    provider_close: Nullable::some(word),
                },
                None => VoiceControlAnswer::Heartbeat {
                    state: VoiceHostCallState::Open,
                    remaining_seconds: 100,
                    news: Vec::new(),
                    dropped: false,
                    provider_close: Nullable::null(),
                },
            };
            Box::pin(async move { Ok(answer) })
        }

        fn send_context<'a>(
            &'a self,
            _action_id: ActionId,
            _params: &'a VoiceContextSendParams,
        ) -> LinkFuture<'a, VoiceContextSendResult> {
            Box::pin(async { Err(WriteError::NotSent) })
        }
    }

    /// A host control on a stand-in host, whose first heartbeat has been answered and told, and
    /// whose feed nobody has read.
    async fn a_control_whose_news_is_unread(
        host: Arc<HeartbeatAnswers>,
    ) -> (HostControl, ControlFeed) {
        let (control, events) = HostControl::open(
            host,
            VoiceSessionId::new(kr_ipc::new_uuid()),
            HostLimits {
                beat: Duration::from_secs(3_600),
                miss_after: Duration::from_secs(10),
                silent_after: Duration::from_secs(7_200),
                within: Duration::from_secs(20),
            },
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
        (control, ControlFeed::Host(events))
    }

    /// The word is read after the news a stopped control still held: the closed call's end sits in
    /// the feed when the word is asked for, and the word it told is the one read.
    #[tokio::test(start_paused = true)]
    async fn the_word_is_read_after_the_news_a_stopped_control_still_held() {
        let evidence = CloseEvidence::default();
        let (control, feed) = a_control_whose_news_is_unread(Arc::new(HeartbeatAnswers(Some(
            VoiceProviderClose::Confirmed,
        ))))
        .await;
        let draining = super::drain_control_news(feed, &evidence);
        let word = super::read_the_word_of_a_stopped_control(
            Some(&control),
            Some(draining),
            &evidence,
            Duration::from_secs(20),
        )
        .await;
        assert_eq!(
            word,
            CloseWord::Confirmed,
            "the word the stopped control had told is read before it is asked for"
        );
        assert_eq!(evidence.get(), Some(VoiceProviderClose::Confirmed));
    }

    /// A control that would tell for ever is stopped before its news is collected: its heartbeat task
    /// is over, and so no longer holds the host, once the collection returns, and an open call told
    /// no word.
    #[tokio::test(start_paused = true)]
    async fn a_control_that_would_tell_for_ever_is_stopped_before_its_news_is_collected() {
        let evidence = CloseEvidence::default();
        let host = Arc::new(HeartbeatAnswers(None));
        let (control, feed) = a_control_whose_news_is_unread(Arc::clone(&host)).await;
        // This case, the control and the control's heartbeat task hold the host.
        let holders_while_it_runs = Arc::strong_count(&host);
        let draining = super::drain_control_news(feed, &evidence);
        let word = super::read_the_word_of_a_stopped_control(
            Some(&control),
            Some(draining),
            &evidence,
            Duration::from_secs(20),
        )
        .await;
        assert_eq!(
            Arc::strong_count(&host),
            holders_while_it_runs - 1,
            "the stopped control's heartbeat task is over when the collection returns"
        );
        assert_eq!(word, CloseWord::Unheard, "an open call told no word");
    }

    /// The news the host's control told while the call closed is read to its end before the word of
    /// the provider's close is: a word told by news that was still on its way is in the evidence
    /// once the collection returns.
    #[tokio::test(start_paused = true)]
    async fn collecting_the_close_evidence_reads_the_news_a_stopped_control_still_held() {
        let evidence = CloseEvidence::default();
        let (news, mut feed) = mpsc::channel::<CallNews>(4);
        let offered = evidence.clone();
        let draining = tokio::spawn(async move {
            let mut last = None;
            while let Some(news) = feed.recv().await {
                super::note_while_closing(news, &mut last, &offered);
            }
            last
        });
        news.send(CallNews::Host(HostNews::Ended(HostEnding::Reason {
            reason: VoiceEndReason::Deadline,
            provider_close: VoiceProviderClose::Confirmed,
        })))
        .await
        .expect("the drain is reading");
        // The control stops: its feed ends once what it told has been read.
        drop(news);
        super::collect_close_evidence(Some(draining), Duration::from_secs(20)).await;
        assert_eq!(
            evidence.get(),
            Some(VoiceProviderClose::Confirmed),
            "the word the control told is read before the end is recorded"
        );
        // No drain, no wait.
        super::collect_close_evidence(None, Duration::from_secs(20)).await;
    }

    /// A drain that does not end within the bound is aborted and awaited, so nothing of it runs on
    /// after the final read, and the collection ends at the bound and not when the drain would.
    #[tokio::test(start_paused = true)]
    async fn collecting_the_close_evidence_ends_at_its_bound_and_leaves_no_drain_running() {
        let within = Duration::from_secs(20);
        let (news, mut feed) = mpsc::channel::<CallNews>(4);
        let draining = tokio::spawn(async move {
            let mut last = None;
            let evidence = CloseEvidence::default();
            while let Some(news) = feed.recv().await {
                super::note_while_closing(news, &mut last, &evidence);
            }
            last
        });
        let watch = draining.abort_handle();
        // The feed would end after ten times the bound.
        tokio::spawn(async move {
            tokio::time::sleep(within * 10).await;
            drop(news);
        });
        let began = Instant::now();
        super::collect_close_evidence(Some(draining), within).await;
        let spent = began.elapsed();
        assert_eq!(spent, within, "the collection ends at its bound");
        assert!(
            watch.is_finished(),
            "the drain that did not end in time was aborted and awaited"
        );
    }
}
