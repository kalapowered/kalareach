//! This device's half of a call the host controls.
//!
//! A call on the host owner's own OpenAI key has no socket for this device to open: the host holds
//! the provider's side of the call, and this device reaches it through the host's own methods,
//! `voice.control` and `voice.context.send`. The device keeps the same state machine it keeps for a
//! managed call; what changes is how its words reach the model and how the host's news reaches it.
//!
//! # The heartbeat
//!
//! A heartbeat goes to the host every `beat`, the first at once, each under an action identifier of
//! its own: a repeat of an old one would be answered from nothing and prove nothing. The answer
//! carries the call's state and the news since the last item this device acknowledged, and the next
//! heartbeat acknowledges what arrived. A beat that is not answered within `miss_after`, or that
//! comes back as an error, is a miss. Two misses in a row are told to the person; an answer after
//! them takes the notice back. With no answer for `silent_after` the device ends its media, because
//! the host began to close the call when it stopped hearing from this device.
//!
//! A miss does not cut the write of the beat. The write goes on, on a task of the link's own, until
//! its frame is whole, the link's deadline passes or the control ends, and while it does no second
//! beat is written: that one is a miss at once. The answer to a beat that was missed is read by
//! nobody; news that the host still retains comes again in the answer to a later beat.
//!
//! # What the device sends
//!
//! The device decides which sentence goes to the model and when; the host writes the words. A
//! `note` names a [`VoiceNote`] and the delegation it is about, and `mute` carries the person's
//! microphone state. `heard` asks whether the host's own side channel heard a delegation that this
//! device's data channel delivered, and what offset it heard it at.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use kr_client::session::ComposedMutation;
use kr_client::{Answering, ClientError, Session, Settled};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::ids::{ActionId, EnvironmentId, SessionId, VoiceSessionId};
use kr_protocol::method::Method;
use kr_protocol::scalars::{CanonicalSet, Nullable, U64};
use kr_protocol::voice::VoiceDelegationId;
use kr_protocol::voice_host::{
    VoiceContextSendParams, VoiceContextSendResult, VoiceContextState, VoiceControlAnswer,
    VoiceControlArm, VoiceControlParams, VoiceEndReason, VoiceHostCallState, VoiceHostRefusal,
    VoiceNewsItem, VoiceNote, VoiceProviderClose,
};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::commands::{MUTATION_TTL, NoPreconditions};
use crate::connection::Unopened;

/// How many news items wait for the owner to read them.
const NEWS_QUEUE: usize = 128;

/// The bounds a host control keeps.
#[derive(Clone, Copy, Debug)]
pub(super) struct HostLimits {
    /// Between heartbeats.
    pub beat: Duration,
    /// How long a heartbeat is given before it counts as a miss.
    pub miss_after: Duration,
    /// How long without an answer before the device ends its media.
    pub silent_after: Duration,
    /// How long a note, a mute, a question about a delegation or a context send is given.
    pub within: Duration,
}

/// Why a write to the host did not go through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WriteError {
    /// Nothing was written: the request was not composed, or no window admitted it.
    NotSent,
    /// The request may have been written, and no answer of the method's shape came back.
    Unknown,
    /// The host answered with an error, in these words.
    Refused(String),
}

/// The pending answer of a write to the host.
pub(super) type LinkFuture<'a, T> =
    Pin<Box<dyn Future<Output = std::result::Result<T, WriteError>> + Send + 'a>>;

/// How the two host methods are written to the host: over the call's connection, or, for a case,
/// by a stand-in.
pub(super) trait HostLink: Send + Sync + 'static {
    /// Writes a `voice.control` under `action_id` and returns the host's answer.
    fn control<'a>(
        &'a self,
        action_id: ActionId,
        params: &'a VoiceControlParams,
    ) -> LinkFuture<'a, VoiceControlAnswer>;

    /// Writes a `voice.context.send` under `action_id` and returns the host's answer.
    fn send_context<'a>(
        &'a self,
        action_id: ActionId,
        params: &'a VoiceContextSendParams,
    ) -> LinkFuture<'a, VoiceContextSendResult>;

    /// Ends the writes the link still carries and awaits their ends. A link that carries writes
    /// takes none after it; the default carries none, so it ends nothing and refuses nothing.
    fn shutdown(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(std::future::ready(()))
    }
}

/// An action this device holds the book of until it settles it: dropped before it was settled, it
/// is settled on a task of its own, so that a write that was cut short leaves nothing unresolved
/// on the connection.
pub(super) struct Settling {
    session: Arc<Session>,
    action_id: ActionId,
    settled: bool,
}

impl Settling {
    pub(super) const fn new(session: Arc<Session>, action_id: ActionId) -> Self {
        Self {
            session,
            action_id,
            settled: false,
        }
    }

    pub(super) async fn settle(&mut self) {
        self.session.settle(self.action_id).await;
        self.settled = true;
    }
}

impl Drop for Settling {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let (session, action_id) = (Arc::clone(&self.session), self.action_id);
            runtime.spawn(async move { session.settle(action_id).await });
        }
    }
}

/// The host's connection, written to as a paired device writes any action. The connection can be
/// replaced while the call runs, and the next write goes over the one that reaches the host.
///
/// A frame is written on a task of the link's own, so that a caller that gives up on its write does
/// not cut a frame that stands half written, which would close the connection. The caller has one
/// bound for its wait for the frame and its wait for the host's answer together; the task's own
/// deadline bounds the frame alone. The tasks end with the link ([`HostLink::shutdown`]).
///
/// A write whose caller gave up is not taken back: a note, a mute, a question about a delegation
/// or a context send keeps its place among the connection's outstanding mutations and its entry on
/// the connection's book until its frame goes or the link's deadline comes, not until its caller's
/// own bound. Its frame can therefore reach the host after its caller was told that no answer
/// came, which is what that word says: the request may have reached the host.
pub(super) struct SessionLink {
    session: std::sync::Mutex<Arc<Session>>,
    environment_id: EnvironmentId,
    /// How long the frame of a write is given, counted from the start of its task and asked before
    /// the frame at every wake. A frame that is not whole by then is dropped: when none of it was
    /// written the connection stands, and when a part was written the connection closes.
    deadline: Duration,
    /// The one place of the heartbeat gate: a heartbeat's frame is written while its task holds it.
    beat: Arc<Semaphore>,
    carrying: std::sync::Mutex<Carrying>,
}

/// The tasks that write for a link.
#[derive(Default)]
struct Carrying {
    tasks: JoinSet<()>,
    /// Set when the link is shut down: no write is taken after it.
    closed: bool,
}

/// What a task that wrote a frame hands to the caller that waits: the host's answer, which is still
/// to come, and the guard that settles the action once the answer is read.
type Written = std::result::Result<(Answering, Settling), WriteError>;

impl SessionLink {
    pub(super) fn new(
        session: Arc<Session>,
        environment_id: EnvironmentId,
        deadline: Duration,
    ) -> Self {
        Self {
            session: std::sync::Mutex::new(session),
            environment_id,
            deadline,
            beat: Arc::new(Semaphore::new(1)),
            carrying: std::sync::Mutex::new(Carrying::default()),
        }
    }

    /// Writes over `session` from now on.
    pub(super) fn use_session(&self, session: Arc<Session>) {
        *self
            .session
            .lock()
            .expect("the session lock is not poisoned") = session;
    }

    /// Whether the link was shut down.
    fn is_shut_down(&self) -> bool {
        self.carrying
            .lock()
            .expect("the carrying lock is not poisoned")
            .closed
    }

    /// Writes a request and returns the host's answer. A heartbeat is written only while no other
    /// heartbeat's frame is being written: one that finds the gate taken is not sent.
    async fn write<P, T>(
        &self,
        method: Method,
        action_id: ActionId,
        params: &P,
        is_beat: bool,
    ) -> std::result::Result<T, WriteError>
    where
        P: serde::Serialize + Sync,
        T: kr_protocol::wire::WireMessage,
    {
        if self.is_shut_down() {
            return Err(WriteError::NotSent);
        }
        let place = if is_beat {
            Some(
                Arc::clone(&self.beat)
                    .try_acquire_owned()
                    .map_err(|_| WriteError::NotSent)?,
            )
        } else {
            None
        };
        let session = Arc::clone(
            &self
                .session
                .lock()
                .expect("the session lock is not poisoned"),
        );
        let composed = session
            .compose(
                method,
                action_id,
                ActionTarget::environment(self.environment_id),
                None,
                &NoPreconditions {},
                params,
                MUTATION_TTL,
            )
            .await
            .map_err(|_| WriteError::NotSent)?;
        let (handed, hears) = oneshot::channel();
        {
            // The check and the spawn are made under one hold of the lock, so that a shutdown
            // either takes this task with the others or is seen here.
            let mut carrying = self
                .carrying
                .lock()
                .expect("the carrying lock is not poisoned");
            if carrying.closed {
                return Err(WriteError::NotSent);
            }
            while carrying.tasks.try_join_next().is_some() {}
            carrying.tasks.spawn(carry(
                Arc::clone(&session),
                composed,
                action_id,
                self.deadline,
                place,
                handed,
            ));
        }
        // Dropping this wait, as a caller's time-out does, leaves the task writing. A task that
        // ended without handing anything over was ended with the link, with the request written
        // or not.
        let (answering, mut settling) = hears.await.map_err(|_| WriteError::Unknown)??;
        let answered = answering.await;
        // The device never repeats one of these under the same action, and an action it keeps
        // unsettled is counted against it: it is settled whatever the host answered, and also
        // when a time-out drops this write before the host answers.
        settling.settle().await;
        match answered {
            Ok(Settled::Result(value)) => value.to_typed::<T>().map_err(|_| WriteError::Unknown),
            // A receipt shows that the host holds the action, never what became of it.
            Ok(Settled::Receipt(_)) => Err(WriteError::Unknown),
            Err(error) => Err(failure(&session, error)),
        }
    }
}

/// Writes the frame of a composed request on a task of the link's own, and hands the host's answer
/// to the caller that still waits for it. The heartbeat's place, when the write holds it, is given
/// back when the task ends: the frame is whole, the write failed, or `deadline` passed.
///
/// A caller that has gone by the time the frame is whole reads nothing, and the action is not
/// settled by the guard it would have settled it with, so the task drops the answer, which gives
/// back its place among the connection's outstanding mutations, and settles the action itself.
async fn carry(
    session: Arc<Session>,
    composed: ComposedMutation,
    action_id: ActionId,
    deadline: Duration,
    place: Option<OwnedSemaphorePermit>,
    handed: oneshot::Sender<Written>,
) {
    let _place = place;
    // A task that is ended before it settles the action leaves the settling to the guard.
    let mut settling = Settling::new(Arc::clone(&session), action_id);
    match before(deadline, session.send_whole(&composed)).await {
        Some(Ok(answering)) => {
            if let Err(Ok((answering, mut settling))) = handed.send(Ok((answering, settling))) {
                drop(answering);
                settling.settle().await;
            }
        }
        Some(Err(error)) => {
            settling.settle().await;
            let _ = handed.send(Err(failure(&session, error)));
        }
        // The frame was not whole at the deadline and was dropped: it may have been written, and
        // no answer will come.
        None => {
            settling.settle().await;
            let _ = handed.send(Err(WriteError::Unknown));
        }
    }
}

/// Awaits `future` for at most `deadline`, and none when the deadline came first. The deadline is
/// asked before the future at every wake, so a future that is ready at the very instant the
/// deadline comes gets no turn, and a frame cannot be finished after its time.
async fn before<T>(deadline: Duration, future: impl Future<Output = T>) -> Option<T> {
    let deadline = tokio::time::sleep(deadline);
    tokio::pin!(deadline);
    tokio::select! {
        biased;
        () = &mut deadline => None,
        value = future => Some(value),
    }
}

/// What a write that failed is to its caller.
fn failure(session: &Session, error: ClientError) -> WriteError {
    match Unopened::of_connection(session, &error) {
        // The host refused the connection itself, for its bound or at its admission: the
        // connection is lost, as it is for every dialer, and the host answered none of this write.
        // Only a refusal of the request itself is the host's answer to it.
        Some(_) => WriteError::Unknown,
        None => match error {
            ClientError::Host(error) => WriteError::Refused(error.message),
            ClientError::Cbor(_)
            | ClientError::NoActionWindow
            | ClientError::Misdirected { .. }
            | ClientError::StillAccounting
            | ClientError::TooManyOutstandingMutations { .. }
            | ClientError::TooManyUnresolvedActions { .. } => WriteError::NotSent,
            _ => WriteError::Unknown,
        },
    }
}

impl HostLink for SessionLink {
    fn control<'a>(
        &'a self,
        action_id: ActionId,
        params: &'a VoiceControlParams,
    ) -> LinkFuture<'a, VoiceControlAnswer> {
        // Only a heartbeat is gated: another write is bound by the connection's own limit on
        // outstanding mutations and by the link's deadline.
        let is_beat = matches!(params.arm, VoiceControlArm::Heartbeat { .. });
        Box::pin(self.write(Method::VoiceControl, action_id, params, is_beat))
    }

    fn send_context<'a>(
        &'a self,
        action_id: ActionId,
        params: &'a VoiceContextSendParams,
    ) -> LinkFuture<'a, VoiceContextSendResult> {
        Box::pin(self.write(Method::VoiceContextSend, action_id, params, false))
    }

    fn shutdown(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let mut tasks = {
                let mut carrying = self
                    .carrying
                    .lock()
                    .expect("the carrying lock is not poisoned");
                carrying.closed = true;
                std::mem::take(&mut carrying.tasks)
            };
            // Every task is aborted and its end is awaited: a frame that stands half written is
            // dropped, which closes the connection. The gate's place and the write's place among
            // the connection's mutations are back when this returns; the book entry of an aborted
            // task is settled on a task of its own, after it.
            tasks.shutdown().await;
        })
    }
}

/// What a host control tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HostNews {
    /// The host answered a heartbeat. The first time, and after every outage.
    Attached {
        /// True when an earlier answer was followed by a silence.
        reattached: bool,
    },
    /// Two heartbeats in a row were not answered.
    Detached,
    /// The host's own side channel heard a delegation.
    Delegation {
        delegation_id: String,
        offset_ms: u64,
    },
    /// The provider refused a write the host had admitted.
    LateRefusal {
        action_id: ActionId,
        reason: VoiceHostRefusal,
    },
    /// Where a context send stands.
    Context {
        action_id: ActionId,
        appended: u32,
        of: u32,
        unconfirmed: u32,
        state: VoiceContextState,
    },
    /// The host's news queue overflowed: what the call did is not all known.
    Dropped,
    /// The control is over. Nothing follows.
    Ended(HostEnding),
}

/// How a host control ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostEnding {
    /// The host said the call is over, why, and whether OpenAI confirmed that it closed the
    /// call. The word is the host's own, from the heartbeat that told the end.
    Reason {
        /// Why the call ended.
        reason: VoiceEndReason,
        /// Whether OpenAI confirmed that the call closed.
        provider_close: VoiceProviderClose,
    },
    /// The host does not know the call for this device: it was restarted, or the call is another
    /// device's.
    NotKnown(VoiceHostRefusal),
    /// No heartbeat was answered for as long as the host waits before it begins to close the call.
    Silent,
}

/// What this phone heard of the provider's close of a call on the host's own key, from the first
/// word that held one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CloseWord {
    /// The host said OpenAI confirmed that the call is closed.
    Confirmed,
    /// The host said it did not learn that OpenAI closed the call.
    Unconfirmed,
    /// The host said nothing of it to this phone.
    Unheard,
}

impl CloseWord {
    /// The word of what was heard, if anything was.
    pub(super) const fn of(heard: Option<VoiceProviderClose>) -> Self {
        match heard {
            Some(VoiceProviderClose::Confirmed) => Self::Confirmed,
            Some(VoiceProviderClose::Unconfirmed) => Self::Unconfirmed,
            None => Self::Unheard,
        }
    }
}

/// The host's word of the provider's close of one call, shared by everything that can hear it
/// while the call ends. The first word stands: the host's final status is one word, so every
/// offer agrees. No word offered is no evidence, and `Unheard` is read from that at the end.
#[derive(Clone, Debug, Default)]
pub(super) struct CloseEvidence {
    word: Arc<std::sync::Mutex<Option<VoiceProviderClose>>>,
}

impl CloseEvidence {
    /// Records `word` unless the evidence already holds one.
    pub(super) fn offer(&self, word: VoiceProviderClose) {
        self.word
            .lock()
            .expect("the evidence lock is not poisoned")
            .get_or_insert(word);
    }

    /// The word heard so far, if any.
    pub(super) fn get(&self) -> Option<VoiceProviderClose> {
        *self.word.lock().expect("the evidence lock is not poisoned")
    }
}

/// The bounds of the look for a final status.
#[derive(Clone, Copy, Debug)]
pub(super) struct PollLimits {
    /// Between two looks while the host still closes the call.
    pub beat: Duration,
    /// How long the whole look may take, counted from its start, whatever each request does.
    pub within: Duration,
    /// How long one request is given to answer.
    pub request_within: Duration,
}

/// Asks the host for the final status of a call it ended, and offers the provider's close that the
/// status holds to `evidence`. The request acknowledges nothing, so the status stays for later
/// reads. A host that is still closing the call, or a request that was not sent or whose answer
/// was lost, is asked again after `beat`; a host that holds no such call, refuses, answers in
/// another shape, or does not answer a request in time, is not. The look as a whole is cut at
/// `limits.within`, whatever a request is doing then. What was offered meanwhile, by news that
/// reached the owner, ends it too.
pub(super) async fn final_close_word(
    link: &dyn HostLink,
    voice_session_id: VoiceSessionId,
    evidence: &CloseEvidence,
    limits: PollLimits,
) {
    let look = async {
        loop {
            if evidence.get().is_some() {
                return;
            }
            let params = VoiceControlParams {
                voice_session_id,
                arm: VoiceControlArm::Heartbeat {
                    after_seq: U64::new(0),
                },
            };
            let action_id = ActionId::new(kr_ipc::new_uuid());
            match tokio::time::timeout(limits.request_within, link.control(action_id, &params))
                .await
            {
                Ok(Ok(VoiceControlAnswer::Heartbeat {
                    state: VoiceHostCallState::Closed { .. },
                    provider_close,
                    ..
                })) => {
                    evidence.offer(provider_close.0.unwrap_or(VoiceProviderClose::Unconfirmed));
                    return;
                }
                // Still closing: asked again below. A call that is not closing yet is no better.
                Ok(
                    Ok(VoiceControlAnswer::Heartbeat { .. })
                    | Err(WriteError::NotSent | WriteError::Unknown),
                ) => {}
                // The host holds no such call, refused, answered another shape, or did not answer.
                Ok(Ok(_) | Err(WriteError::Refused(_))) | Err(_) => return,
            }
            tokio::time::sleep(limits.beat).await;
        }
    };
    let _ = tokio::time::timeout(limits.within, look).await;
}

/// What a host control tells, read by its owner.
pub(super) struct HostEvents {
    news: mpsc::Receiver<HostNews>,
}

impl HostEvents {
    /// The next piece of news, or nothing once the control is over and everything it told has been
    /// read.
    pub(super) async fn next(&mut self) -> Option<HostNews> {
        self.news.recv().await
    }
}

/// Why a write the owner asked of the host did not go through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostSendError {
    /// Nothing reached the host.
    NotSent,
    /// The write may have reached the host, and no answer came.
    Unanswered,
    /// The host took no part of it, for this reason when it gave one.
    Refused(Option<VoiceHostRefusal>),
}

/// What the host's sender took of a context send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ContextQueued {
    /// The send's identity, which the news about it names.
    pub action_id: ActionId,
    /// How many appends the host's sender will write.
    pub appends: u32,
}

/// A call's control at the host, from the side that uses it. Cheap to clone.
#[derive(Clone)]
pub(super) struct HostControl {
    link: Arc<dyn HostLink>,
    voice_session_id: VoiceSessionId,
    within: Duration,
    stop: Arc<Notify>,
}

impl std::fmt::Debug for HostControl {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HostControl")
            .finish_non_exhaustive()
    }
}

impl HostControl {
    /// Opens a call's control at the host: the first heartbeat goes at once. Must be called inside
    /// a Tokio runtime.
    pub(super) fn open(
        link: Arc<dyn HostLink>,
        voice_session_id: VoiceSessionId,
        limits: HostLimits,
    ) -> (Self, HostEvents) {
        let (told, news) = mpsc::channel(NEWS_QUEUE);
        let stop = Arc::new(Notify::new());
        tokio::spawn(heartbeats(
            Arc::clone(&link),
            voice_session_id,
            limits,
            told,
            Arc::clone(&stop),
        ));
        (
            Self {
                link,
                voice_session_id,
                within: limits.within,
                stop,
            },
            HostEvents { news },
        )
    }

    /// Ends the control. Nothing more is told and no heartbeat is sent; the call is ended by the
    /// stop the owner sends the host. Every write the link still carries is ended with it, though
    /// other clones of the control hold the link, and its end is awaited: a frame that stands half
    /// written is cut, and the connection closes.
    pub(super) async fn stop(&self) {
        self.stop.notify_one();
        self.link.shutdown().await;
    }

    async fn ask(
        &self,
        arm: VoiceControlArm,
    ) -> std::result::Result<VoiceControlAnswer, HostSendError> {
        let params = VoiceControlParams {
            voice_session_id: self.voice_session_id,
            arm,
        };
        let action_id = ActionId::new(kr_ipc::new_uuid());
        match tokio::time::timeout(self.within, self.link.control(action_id, &params)).await {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(WriteError::NotSent)) => Err(HostSendError::NotSent),
            Ok(Err(WriteError::Refused(_))) => Err(HostSendError::Refused(None)),
            Ok(Err(WriteError::Unknown)) | Err(_) => Err(HostSendError::Unanswered),
        }
    }

    /// Tells the model the fixed sentence `note` names, about `delegation` for a note that is about
    /// one. The host writes the words.
    pub(super) async fn note(
        &self,
        note: VoiceNote,
        delegation: Option<&str>,
    ) -> std::result::Result<(), HostSendError> {
        let delegation_id = match delegation {
            Some(id) => {
                Nullable::some(VoiceDelegationId::new(id).map_err(|_| HostSendError::NotSent)?)
            }
            None => Nullable::null(),
        };
        match self
            .ask(VoiceControlArm::Note {
                note,
                delegation_id,
            })
            .await?
        {
            VoiceControlAnswer::Admitted { .. } => Ok(()),
            VoiceControlAnswer::Refused { reason } => Err(HostSendError::Refused(Some(reason))),
            _ => Err(HostSendError::Unanswered),
        }
    }

    /// Tells the host the person's microphone state, which it writes to the provider as advice.
    pub(super) async fn mute(&self, muted: bool) -> std::result::Result<(), HostSendError> {
        match self.ask(VoiceControlArm::Mute { muted }).await? {
            VoiceControlAnswer::Admitted { .. } => Ok(()),
            VoiceControlAnswer::Refused { reason } => Err(HostSendError::Refused(Some(reason))),
            _ => Err(HostSendError::Unanswered),
        }
    }

    /// Asks whether the host's own side channel heard the delegation, and where: `Some(offset)` when
    /// it did and none when it did not (asking again is a new question).
    pub(super) async fn heard(
        &self,
        delegation: &str,
    ) -> std::result::Result<Option<u64>, HostSendError> {
        let delegation_id =
            VoiceDelegationId::new(delegation).map_err(|_| HostSendError::NotSent)?;
        match self.ask(VoiceControlArm::Heard { delegation_id }).await? {
            VoiceControlAnswer::Heard { offset_ms } => Ok(Some(offset_ms.get())),
            VoiceControlAnswer::NotHeard => Ok(None),
            VoiceControlAnswer::Refused { reason } => Err(HostSendError::Refused(Some(reason))),
            _ => Err(HostSendError::Unanswered),
        }
    }

    /// Asks the host to send the call the context of `session_id`, which it selects, caps and
    /// writes at its own pace, under `action_id`, which the caller made. The answer is given at
    /// once; progress arrives as news naming the action, and applies whether or not the answer
    /// does.
    pub(super) async fn send_context(
        &self,
        action_id: ActionId,
        session_id: SessionId,
        delegation: Option<&str>,
    ) -> std::result::Result<ContextQueued, HostSendError> {
        let delegation_id = match delegation {
            Some(id) => {
                Nullable::some(VoiceDelegationId::new(id).map_err(|_| HostSendError::NotSent)?)
            }
            None => Nullable::null(),
        };
        let params = VoiceContextSendParams {
            voice_session_id: self.voice_session_id,
            session_id,
            selected: CanonicalSet::new(),
            delegation_id,
        };
        match tokio::time::timeout(self.within, self.link.send_context(action_id, &params)).await {
            Ok(Ok(VoiceContextSendResult::Queued { appends })) => {
                Ok(ContextQueued { action_id, appends })
            }
            Ok(Ok(VoiceContextSendResult::Refused { reason })) => {
                Err(HostSendError::Refused(Some(reason)))
            }
            Ok(Err(WriteError::NotSent)) => Err(HostSendError::NotSent),
            Ok(Err(WriteError::Refused(_))) => Err(HostSendError::Refused(None)),
            Ok(Err(WriteError::Unknown)) | Err(_) => Err(HostSendError::Unanswered),
        }
    }
}

/// Sends the heartbeats of one call, and tells what the host answered, until the call is over.
async fn heartbeats(
    link: Arc<dyn HostLink>,
    voice_session_id: VoiceSessionId,
    limits: HostLimits,
    told: mpsc::Sender<HostNews>,
    stop: Arc<Notify>,
) {
    // The last news item this device received, which each heartbeat acknowledges.
    let mut after_seq = 0_u64;
    let mut missed = 0_u32;
    let mut answered_before = false;
    let mut detached = false;
    let mut last_heard = Instant::now();
    loop {
        let began = Instant::now();
        let params = VoiceControlParams {
            voice_session_id,
            arm: VoiceControlArm::Heartbeat {
                after_seq: U64::new(after_seq),
            },
        };
        let action_id = ActionId::new(kr_ipc::new_uuid());
        let answer = tokio::select! {
            () = stop.notified() => return,
            () = tokio::time::sleep_until(last_heard + limits.silent_after) => {
                let _ = told.send(HostNews::Ended(HostEnding::Silent)).await;
                return;
            }
            answer = tokio::time::timeout(limits.miss_after, link.control(action_id, &params)) => answer,
        };
        match answer {
            Ok(Ok(VoiceControlAnswer::Heartbeat {
                state,
                news,
                dropped,
                provider_close,
                ..
            })) => {
                // A closed call's heartbeat says whether the provider confirmed the close. A word
                // that is missing is no confirmation.
                let provider_close = provider_close.0.unwrap_or(VoiceProviderClose::Unconfirmed);
                missed = 0;
                last_heard = Instant::now();
                if !answered_before || detached {
                    let reattached = answered_before;
                    answered_before = true;
                    detached = false;
                    if told.send(HostNews::Attached { reattached }).await.is_err() {
                        return;
                    }
                }
                if dropped && told.send(HostNews::Dropped).await.is_err() {
                    return;
                }
                let mut ended = false;
                for item in news {
                    let seq = item.seq.get();
                    // News the device already has is not told twice.
                    if seq <= after_seq {
                        continue;
                    }
                    after_seq = seq;
                    let item = match item.item {
                        VoiceNewsItem::Delegation {
                            delegation_id,
                            offset_ms,
                        } => HostNews::Delegation {
                            delegation_id: delegation_id.as_str().to_owned(),
                            offset_ms: offset_ms.get(),
                        },
                        VoiceNewsItem::LateRefusal { action_id, reason } => {
                            HostNews::LateRefusal { action_id, reason }
                        }
                        VoiceNewsItem::Context {
                            action_id,
                            appended,
                            of,
                            unconfirmed,
                            state,
                        } => HostNews::Context {
                            action_id,
                            appended,
                            of,
                            unconfirmed,
                            state,
                        },
                        VoiceNewsItem::Ended { reason } => {
                            ended = true;
                            HostNews::Ended(HostEnding::Reason {
                                reason,
                                provider_close,
                            })
                        }
                    };
                    if told.send(item).await.is_err() {
                        return;
                    }
                }
                if let VoiceHostCallState::Closed { reason } = state
                    && !ended
                {
                    let ending = HostEnding::Reason {
                        reason,
                        provider_close,
                    };
                    let _ = told.send(HostNews::Ended(ending)).await;
                    return;
                }
                if ended {
                    return;
                }
            }
            // The host does not know the call for this device: nothing more will be answered.
            Ok(Ok(VoiceControlAnswer::Refused { reason })) => {
                let _ = told
                    .send(HostNews::Ended(HostEnding::NotKnown(reason)))
                    .await;
                return;
            }
            // An error, an answer of another shape and no answer in time are all a miss.
            Ok(Ok(_) | Err(_)) | Err(_) => {
                missed += 1;
                if missed >= 2 && !detached {
                    detached = true;
                    if told.send(HostNews::Detached).await.is_err() {
                        return;
                    }
                }
            }
        }
        tokio::select! {
            () = stop.notified() => return,
            () = tokio::time::sleep_until(last_heard + limits.silent_after) => {
                let _ = told.send(HostNews::Ended(HostEnding::Silent)).await;
                return;
            }
            () = tokio::time::sleep_until(began + limits.beat) => {}
        }
    }
}

#[cfg(test)]
mod tests;
