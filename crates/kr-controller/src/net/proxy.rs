//! One remote connection's own link to the worker that owns its session.
//!
//! A worker's attachments, subscriptions and input lane all belong to the connection that created
//! them, and that is the right design: it is what makes withdrawing a registration end everything
//! the caller had. It also means a paired device's attachment cannot share a connection with the
//! daemon's own housekeeping, so the daemon opens one link per remote connection and tells the
//! worker what it is for before it presents a generation token.
//!
//! The link is demultiplexed here rather than call by call. A subscription delivers notifications
//! whenever the session produces output, including while a request is outstanding and while
//! nothing is outstanding at all, so one task reads the socket and routes what arrives: a response
//! to whoever is waiting on that request, a notification to the relay, a renewed window to
//! nobody. A reader that only ran inside a call would drop the output it was not waiting for.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kr_ipc::client::BoundLink;
use kr_ipc::framed::FrameWhile;
use kr_protocol::actor::ActorEnvelope;
use kr_protocol::envelope::{ControlEvent, ControlFrame, MutationRequest, Request, Response};
use kr_protocol::grant::HistoryScope;
use kr_protocol::hello::ReceiveLimits;
use kr_protocol::ids::{RequestId, SessionId};
use kr_protocol::local::{
    ControllerConnectionRole, ForwardedLease, ForwardedMutation, ForwardedRequest, ScreenBasis,
    needs_a_dispatch_lease,
};
use kr_protocol::method::Method;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable, U64};
use tokio::sync::{Mutex, oneshot};

use crate::directory::KnownWorker;
use crate::error::{ControllerError, Result};

/// What the host vouches for about one forwarded mutation.
///
/// The worker can establish neither half for itself: it did not authenticate the caller, and it
/// holds no grants. The two travel together because they are one statement — this is the actor,
/// and these are the rights of the grant this request was checked against — and a caller acting
/// under no grant carries an empty set rather than a missing one.
#[derive(Clone, Copy, Debug)]
pub struct Vouched<'a> {
    /// The actor the host verified, with the ingress it arrived on.
    pub actor: &'a ActorEnvelope,
    /// The rights of the grant the host checked this request against.
    pub grant_rights: &'a CanonicalSet<ActionRight>,
    /// The history scope of that grant, for a caller that acts under one.
    ///
    /// The worker holds what it retains to it: the first answer to a question and the retained
    /// answer to a duplicate are shown as far as it reaches.
    pub history: Option<&'a HistoryScope>,
    /// The kind of grant the host decided this request under, for a `session.attach`: a share,
    /// whose issuer was shown the session's screen as text and is drawn that and no more, or the
    /// device's pairing grant.
    pub screen_basis: Option<ScreenBasis>,
    /// The remote dispatch lease the daemon took for this mutation, for a paired device's.
    ///
    /// It is sent only with a method that needs one
    /// ([`kr_protocol::local::needs_a_dispatch_lease`]).
    pub lease: Option<ForwardedLease>,
    /// The forms of quiet item the caller may be shown: an owner device whose connection selected
    /// the capability of the form ([`kr_protocol::question::QUESTION_ITEMS_CAPABILITY`] for a link,
    /// [`kr_protocol::question::QUESTION_ITEMS_FILE_CAPABILITY`] for a file).
    ///
    /// The link member travels only to a worker that states
    /// [`kr_protocol::local::FORWARDED_ITEM_REACH`] and the file member only to one that states
    /// [`kr_protocol::local::FORWARDED_OFFER`], and each only when it is true: a frame to any other
    /// worker is the frame it always was.
    pub items: kr_protocol::question::ItemReach,
}
use crate::service::Controller;

/// How long a proxied call waits for the worker before the caller is told the outcome is unknown.
///
/// A worker holds the dispatch barrier for the length of one effect, so a call can legitimately
/// wait; what it must not do is wait for ever, because the remote caller is holding a request
/// slot while it does.
pub const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long opening a proxy link to a worker may take, handshake and all.
///
/// Verifying the worker, declaring what this connection is for and presenting a generation are
/// three round trips on a socket a busy worker may not be reading yet. A device waits for this
/// once, when it attaches.
pub const OPEN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// How many notifications the relay holds for a remote connection that is not reading them.
///
/// Section 9's rule for a slow client is that it is told rather than waited for. A relay this far
/// behind ends its connection; the alternative is holding the worker's own delivery task.
pub const RELAY_DEPTH: usize = 256;

/// How many queued *bytes* the relay holds for one remote connection by default.
///
/// A count of notifications is not a bound on memory: one output notification can carry a large
/// batch, so 256 of them would be far more than section 9's 8 MiB send queue per peer. This is
/// that bound, charged before a frame is queued and released once it has been written or
/// discarded. A connection that negotiated a smaller send queue is held to what it negotiated.
pub const RELAY_QUEUED_BYTES: usize = kr_protocol::limits::MAX_SEND_QUEUE_BYTES;

/// One frame on its way to a remote connection, holding its charge until it is delivered.
///
/// The charge is released by the destructor and by nothing else, so it is released exactly once
/// and it covers the frame's whole life: from the moment the proxy reads it to the moment it has
/// been written or dropped. A charge released before the write would let the producer refill the
/// budget while the write was still waiting, which is the memory the bound exists to cap.
///
/// What is carried is the frame the connection will send, measured here against the connection's
/// queue so that what is charged is what the connection will hold. The transport encodes it again
/// when it writes it, which is one encoding of one frame at a time rather than a second copy held
/// alongside this one.
#[derive(Debug)]
pub struct Relayed {
    frame: ControlFrame,
    charged: usize,
    budget: Arc<RelayBudget>,
}

impl Relayed {
    /// Returns the frame this carries.
    #[must_use]
    pub const fn frame(&self) -> &ControlFrame {
        &self.frame
    }
}

impl Drop for Relayed {
    fn drop(&mut self) {
        self.budget.release(self.charged);
    }
}

/// What one remote connection has queued and not yet had written.
#[derive(Debug)]
pub struct RelayBudget {
    queued: std::sync::atomic::AtomicUsize,
    ceiling: usize,
}

impl RelayBudget {
    /// Creates a budget with the connection's ceiling.
    #[must_use]
    pub const fn new(ceiling: usize) -> Self {
        Self {
            queued: std::sync::atomic::AtomicUsize::new(0),
            ceiling,
        }
    }

    /// Charges `bytes`, or refuses when the connection is already holding its ceiling.
    fn charge(&self, bytes: usize) -> bool {
        let mut held = self.queued.load(Ordering::Acquire);
        loop {
            let next = held.saturating_add(bytes);
            if next > self.ceiling {
                return false;
            }
            match self
                .queued
                .compare_exchange_weak(held, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(current) => held = current,
            }
        }
    }

    fn release(&self, bytes: usize) {
        self.queued.fetch_sub(bytes, Ordering::AcqRel);
    }
}

/// What a worker answered one forwarded request with.
#[derive(Debug)]
pub struct Forwarded {
    /// The response itself.
    pub response: Response,
    /// Whether the worker answered from an action it had already performed.
    ///
    /// Passing one of those on is a read of somebody's receipt, and section 23 has the host check
    /// present view authority over the subject before it returns either half of a retained
    /// result. Keeping the two apart here is what lets the dispatcher make that check.
    pub retained: bool,
    /// Whether the answer carried the refusal of the link itself
    /// ([`kr_protocol::error::ProtocolError::link_fenced`]), which is taken off the response and
    /// ends the link. An error with the mark can follow a worker having accepted what it was sent,
    /// so it does not show that the request was refused.
    pub link_fenced: bool,
}

/// What a link to a worker is opened for, which decides whether its session's closure ends it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Purpose {
    /// A connection's attachment to the session: its subscription, its reads and its input. The
    /// session's closure ends it, and the connection is told, so the device reconnects.
    Attachment,
    /// One close, held until the answer it carries has been delivered, which is when the worker may
    /// go on to stop what the session ran. A closure that this close's own answer records does not
    /// end it, since ending it would tell the worker the answer had been delivered.
    Close,
}

/// One remote connection's link to one worker.
#[derive(Debug)]
pub struct WorkerProxy {
    session_id: SessionId,
    /// The connection identity the worker assigned to this link.
    connection_id: kr_protocol::ids::ConnectionId,
    /// Notified once this link has ended, whichever way it ended.
    ///
    /// A connection whose link has gone has no subscription and no attachment at the worker, so it
    /// is not a connection that can go on being served: section 8 has the device reconnect and
    /// restore its state from the cursor it holds.
    lost: Arc<tokio::sync::Notify>,
    /// The write half, released as soon as nothing is using it.
    ///
    /// A link that has ended closes its socket, which is what the worker reads as the connection
    /// going: that is how the attachment this link held is detached. A closed link that kept its
    /// writer would keep the attachment as well.
    writer: Mutex<Option<kr_ipc::client::LinkWriter>>,
    /// Shared with the reader task, because a response and the request that is waiting for it are
    /// one fact. Two maps would let a response arrive for a request that was never recorded.
    waiters: Arc<std::sync::Mutex<Waiters>>,
    reader: tokio::task::JoinHandle<()>,
    next_request: AtomicU64,
    /// The level the worker stated, which every frame on this link is read and written under.
    level: kr_protocol::retained::Level,
    /// What the worker stated about itself in its answer to the hello: the reads and frames it
    /// serves.
    capabilities: kr_protocol::scalars::CanonicalSet<kr_protocol::ids::CapabilityId>,
    /// How many calls have begun to wait for the write half.
    #[cfg(test)]
    calls_at_the_writer: AtomicU64,
}

/// Why a call did not send its frame: the check it is admitted under refused it, with the frame
/// taken back (the link is whole) or cut (the link ends).
enum NotSent {
    Withdrawn(ControllerError),
    Cut(ControllerError),
}

/// Whom this link owes an answer, and whether it can still give one.
#[derive(Debug, Default)]
struct Waiters {
    pending: HashMap<RequestId, oneshot::Sender<Forwarded>>,
    ended: bool,
}

impl WorkerProxy {
    /// Opens a proxy link to one worker and proves what it is and what it is for.
    ///
    /// Four steps, in this order: the worker proves it is the session the descriptor names; this
    /// connection declares that it is a proxy rather than the authority; it presents the generation
    /// it speaks for; and only then does it carry anything. Declaring before presenting is what
    /// keeps a proxy from displacing the daemon's own authority connection.
    ///
    /// `receive` is what the device this link serves said it can receive. The worker cuts what it
    /// answers to fit it, so no frame the device must discard is ever relayed to it.
    ///
    /// # Errors
    ///
    /// Returns an error when the worker cannot be reached, does not prove itself, or refuses the
    /// generation.
    pub async fn open(
        controller: &Arc<Controller>,
        worker: &KnownWorker,
        notifications: tokio::sync::mpsc::Sender<Relayed>,
        budget: Arc<RelayBudget>,
        lost: Arc<tokio::sync::Notify>,
        receive: ReceiveLimits,
    ) -> Result<Arc<Self>> {
        // Bounded, because every step of it waits for a worker: a session that has stopped reading
        // its socket must not be able to hold a device's attachment open indefinitely.
        tokio::time::timeout(
            OPEN_TIMEOUT,
            Self::handshake(controller, worker, notifications, budget, lost, receive),
        )
        .await
        .map_err(|_| {
            ControllerError::supervision("the worker did not accept a proxy connection in time")
        })?
    }

    async fn handshake(
        controller: &Arc<Controller>,
        worker: &KnownWorker,
        notifications: tokio::sync::mpsc::Sender<Relayed>,
        budget: Arc<RelayBudget>,
        lost: Arc<tokio::sync::Notify>,
        receive: ReceiveLimits,
    ) -> Result<Arc<Self>> {
        let client =
            Self::connect_as(controller, worker, receive, ControllerConnectionRole::Proxy).await?;
        let level = client.level();
        let (reader, writer, acknowledgement) = client.into_halves();
        let waiters: Arc<std::sync::Mutex<Waiters>> =
            Arc::new(std::sync::Mutex::new(Waiters::default()));
        let reader = tokio::spawn(read_loop(
            reader,
            Arc::clone(&waiters),
            notifications,
            budget,
            Arc::clone(&lost),
        ));
        Ok(Arc::new(Self {
            session_id: worker.descriptor.session_id,
            connection_id: acknowledgement.connection_id,
            lost,
            writer: Mutex::new(Some(writer)),
            waiters,
            reader,
            next_request: AtomicU64::new(1),
            level,
            capabilities: acknowledgement.capabilities,
            #[cfg(test)]
            calls_at_the_writer: AtomicU64::new(0),
        }))
    }

    /// Connects to a worker, proves it is the session its descriptor names, declares what this
    /// connection is for and presents the generation it speaks for, in that order.
    ///
    /// Declaring before presenting is what keeps a link that is not the authority from displacing
    /// the daemon's own authority connection.
    async fn connect_as(
        controller: &Arc<Controller>,
        worker: &KnownWorker,
        receive: ReceiveLimits,
        role: ControllerConnectionRole,
    ) -> Result<BoundLink> {
        let mut client =
            BoundLink::connect_receiving(&worker.endpoint, controller.build_id.clone(), receive)
                .await?;
        client.verify_worker(&worker.descriptor).await?;
        client.send(&ControlFrame::ControllerRole(role)).await?;
        match client.recv().await? {
            ControlFrame::ControllerRole(echoed) if echoed == role => {}
            other => {
                return Err(ControllerError::supervision(format!(
                    "the worker did not accept this connection as a {}: {}",
                    role.as_str(),
                    frame_name(&other)
                )));
            }
        }
        let generation = controller.generation;
        let boot = controller.boot_identity.clone();
        let identity = &controller.identity;
        client
            .present_generation(|nonce| {
                identity
                    .generation_token(generation, &boot, nonce)
                    .map_err(kr_ipc::IpcError::from)
            })
            .await?;
        Ok(client)
    }

    /// Opens the link this daemon reads a worker over: a connection of its own that declares the
    /// proxy role and presents the generation, and is told nothing about what the host's local
    /// owner may do.
    ///
    /// A proxy takes no authority binding, so this link fences no exchange of the daemon's
    /// authority link, and a read over it waits for none. It is the daemon's own and serves no
    /// device: no relay budget, no notifications.
    ///
    /// # Errors
    ///
    /// Returns an error when the worker cannot be reached, does not prove itself, or refuses the
    /// role or the generation.
    pub(crate) async fn open_read_link(
        controller: &Arc<Controller>,
        worker: &KnownWorker,
    ) -> Result<BoundLink> {
        Self::connect_as(
            controller,
            worker,
            ReceiveLimits::default(),
            ControllerConnectionRole::Proxy,
        )
        .await
    }

    /// Opens the link that carries one attachment's typing to its worker: a second connection that
    /// declares the input-lane role and borrows the binding of the `Proxy` link whose connection
    /// identity `lane` names.
    ///
    /// The halves are returned as the link has them after the generation was presented; binding the
    /// lane is the caller's, and it is the same step for a worker's own endpoint and for a scripted
    /// one.
    ///
    /// # Errors
    ///
    /// Returns an error when the worker cannot be reached, does not prove itself, or refuses the
    /// role or the generation.
    pub async fn open_input_lane(
        controller: &Arc<Controller>,
        worker: &KnownWorker,
        receive: ReceiveLimits,
    ) -> Result<(
        kr_ipc::client::LinkReader,
        kr_ipc::client::LinkWriter,
        kr_protocol::retained::Level,
    )> {
        let client = Self::connect_as(
            controller,
            worker,
            receive,
            ControllerConnectionRole::ProxyInput,
        )
        .await?;
        let level = client.level();
        let (reader, writer, _acknowledgement) = client.into_halves();
        Ok((reader, writer, level))
    }

    /// The identity the worker gave this link: what an input lane names to borrow its binding.
    #[must_use]
    pub const fn connection_id(&self) -> kr_protocol::ids::ConnectionId {
        self.connection_id
    }

    /// Returns true while this link can still carry a call.
    ///
    /// A link whose reader has stopped is not a link a caller may reuse: its subscription is gone
    /// and its attachment at the worker went with the socket.
    #[must_use]
    pub fn is_open(&self) -> bool {
        !self.waiters().ended
    }

    /// Returns the session this link serves.
    #[must_use]
    pub const fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Forwards one admitted mutation and returns what the worker answered.
    ///
    /// The rights it carries never include `voice.use`
    /// ([`kr_protocol::local::may_travel_to_a_worker`]): a mutation vouched for with it is refused
    /// before anything is sent.
    ///
    /// `still_admitted` is asked again once this call has the write half of the link, which it can
    /// wait for, and before every transport write of the frame, a wait for room in the socket
    /// included. An error from it is returned and the rest of the frame is not written: if the worker
    /// had none of the frame the link stays whole, and if it had part of it the link ends, so that
    /// the worker reads a frame that stops short and acts on nothing of it.
    ///
    /// # Errors
    ///
    /// Returns an error when the rights hold a voice right, when the link fails, when the worker
    /// does not answer in time, or when `still_admitted` refuses.
    pub async fn forward_mutation(
        &self,
        mutation: &MutationRequest,
        vouched: Vouched<'_>,
        accepted_deadline_boot_ms: U64,
        still_admitted: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<Forwarded> {
        if !kr_protocol::local::may_travel_to_a_worker(vouched.grant_rights) {
            return Err(ControllerError::PermissionDenied {
                detail: "voice.use never travels to a worker".to_owned(),
            });
        }
        // The kind of grant travels only with an attach: under a share it is drawn the screen the
        // share's issuer was shown, and under a pairing grant the live one.
        let screen_basis = vouched
            .screen_basis
            .filter(|_| mutation.method.method() == Some(Method::SessionAttach));
        let request_id = self.next_request_id();
        let mut forwarded = mutation.clone();
        // The request identity is this link's; the durable identity is the action's, and that
        // travels unchanged because it is what the payload digest covers.
        forwarded.request_id = request_id;
        let frame = ControlFrame::Forwarded(Box::new(ForwardedMutation {
            mutation: forwarded,
            actor: vouched.actor.clone(),
            grant_rights: vouched.grant_rights.clone(),
            accepted_deadline_boot_ms,
            history: vouched.history.cloned(),
            screen_basis,
            workflow_run_id: None,
            lease: vouched
                .lease
                .filter(|_| mutation.method.method().is_none_or(needs_a_dispatch_lease)),
            items_readable: item_member(&self.capabilities, vouched.items.link),
            file_items_readable: file_item_member(&self.capabilities, vouched.items.file),
        }));
        self.call(request_id, &frame, still_admitted).await
    }

    /// The level of the worker this link is to, which the answers it carries are read under.
    #[must_use]
    pub const fn level(&self) -> kr_protocol::retained::Level {
        self.level
    }

    /// Whether the worker this link is to stated `capability` in its answer to the hello.
    #[must_use]
    pub fn states(&self, capability: &str) -> bool {
        states_capability(&self.capabilities, capability)
    }

    /// Forwards one admitted read and returns what the worker answered.
    ///
    /// `history` is the history scope of the grant the read was decided under, which the worker
    /// holds what it retains to: the worker is the one place its answer is narrowed.
    ///
    /// # Errors
    ///
    /// As [`Self::forward_mutation`].
    pub async fn forward_read(
        &self,
        request: &Request,
        actor: &ActorEnvelope,
        authority_deadline_boot_ms: Nullable<U64>,
        history: Option<&HistoryScope>,
        items: kr_protocol::question::ItemReach,
        still_admitted: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<Response> {
        // A read is a read whichever way the worker answered it, so the marker means nothing here.
        Ok(self
            .forward_read_whole(
                request,
                actor,
                authority_deadline_boot_ms,
                history,
                items,
                still_admitted,
            )
            .await?
            .response)
    }

    /// Forwards one admitted read as [`Self::forward_read`] does and returns the answer whole, with
    /// whether it carried the refusal of the link itself.
    ///
    /// # Errors
    ///
    /// As [`Self::forward_mutation`].
    pub async fn forward_read_whole(
        &self,
        request: &Request,
        actor: &ActorEnvelope,
        authority_deadline_boot_ms: Nullable<U64>,
        history: Option<&HistoryScope>,
        items: kr_protocol::question::ItemReach,
        still_admitted: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<Forwarded> {
        let request_id = self.next_request_id();
        let mut forwarded = request.clone();
        forwarded.request_id = request_id;
        let frame = ControlFrame::ForwardedRead(Box::new(ForwardedRequest {
            request: forwarded,
            actor: actor.clone(),
            authority_deadline_boot_ms,
            history: history.cloned(),
            // Only a worker that states the capability is sent the member, and only when it is
            // true: the frame to any other worker is the frame it always was.
            items_readable: item_member(&self.capabilities, items.link),
            file_items_readable: file_item_member(&self.capabilities, items.file),
        }));
        self.call(request_id, &frame, still_admitted).await
    }

    /// Calls one read on this link as the daemon itself, for its own housekeeping.
    ///
    /// # Errors
    ///
    /// As [`Self::forward_mutation`].
    #[cfg(any(test, feature = "testing"))]
    pub async fn read<T: serde::Serialize + ?Sized>(
        &self,
        method: Method,
        params: &T,
    ) -> Result<Response> {
        let request_id = self.next_request_id();
        let params = self
            .level
            .encode_params(method, params)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        let frame = ControlFrame::Request(Request {
            request_id,
            method: method.into(),
            method_version: method.entry().version,
            params,
        });
        Ok(self.call(request_id, &frame, &|| Ok(())).await?.response)
    }

    /// Ends the link.
    pub fn close(&self) {
        {
            let mut waiters = self.waiters();
            waiters.ended = true;
            waiters.pending.clear();
        }
        self.reader.abort();
        // The write half goes with it. A call that is in flight holds it and releases it when it
        // finds the link ended; the reader's abort drops its own half. Once both are gone the
        // socket closes, which is what detaches whatever this link held at the worker.
        if let Ok(mut held) = self.writer.try_lock() {
            held.take();
        }
        self.lost.notify_waiters();
    }

    async fn call(
        &self,
        request_id: RequestId,
        frame: &ControlFrame,
        still_admitted: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<Forwarded> {
        let receiver = {
            let mut waiters = self.waiters();
            if waiters.ended {
                return Err(ControllerError::supervision(
                    "this session's proxy link has ended",
                ));
            }
            let (sender, receiver) = oneshot::channel();
            waiters.pending.insert(request_id, sender);
            receiver
        };
        // The whole exchange is bounded, not only the wait for the answer. A worker that is not
        // reading its socket can block the write itself, and a timeout that started afterwards
        // would never start at all.
        //
        // A frame that was interrupted part way through leaves the stream in pieces, and the frame
        // writer refuses to continue one: the link ends rather than staying open with a suffix the
        // worker is still waiting for. Whether the frame reached the worker is then unknown, which
        // is what the caller is told.
        //
        // The write half is shared by every call on the link, so a call can wait for it behind a
        // frame the worker is slow to read, and the socket can be full when it has the half. What
        // this call was admitted for is asked again before every transport write: a refusal that
        // rose while it waited, and that moves nothing the worker would find, stops it. While the
        // worker has none of the frame the link stays whole. Once it has part of it the rest is not
        // written and the link ends, so that the worker reads a frame that stops short and acts on
        // nothing of it: the call is refused, and nothing was done.
        let exchange = async {
            #[cfg(test)]
            self.calls_at_the_writer.fetch_add(1, Ordering::SeqCst);
            let mut held = self.writer.lock().await;
            let Some(writer) = held.as_mut() else {
                return Ok((
                    Err(kr_ipc::IpcError::UnexpectedMessage("this link has ended")),
                    false,
                    false,
                ));
            };
            let mut refusal = None;
            let written = writer
                .write_while(frame, || match still_admitted() {
                    Ok(()) => true,
                    Err(error) => {
                        refusal = Some(error);
                        false
                    }
                })
                .await;
            let mut refused = || {
                refusal.take().unwrap_or_else(|| {
                    ControllerError::supervision("this call was not admitted to write")
                })
            };
            let written = match written {
                Ok(FrameWhile::Sent) => Ok(()),
                Ok(FrameWhile::Withdrawn) => return Err(NotSent::Withdrawn(refused())),
                Ok(FrameWhile::Cut) => {
                    held.take();
                    return Err(NotSent::Cut(refused()));
                }
                Err(error) => Err(error),
            };
            let interrupted = writer.is_mid_frame();
            // A frame that stopped part way through leaves the stream in pieces, and the writer
            // refuses to continue one. A frame that could not be encoded at all left the stream
            // untouched, so the writer is still usable and the failure is this call's alone.
            let unusable = interrupted || (written.is_err() && writer.is_mid_frame());
            if unusable {
                held.take();
            }
            Ok((written, interrupted, unusable))
        };
        let sent = match tokio::time::timeout(CALL_TIMEOUT, exchange).await {
            Ok(Err(NotSent::Withdrawn(refusal))) => {
                self.waiters().pending.remove(&request_id);
                return Err(refusal);
            }
            Ok(Err(NotSent::Cut(refusal))) => {
                // The worker has part of a frame it will never get the rest of: the link ends, and
                // it reads a frame that stops short.
                self.close();
                return Err(refusal);
            }
            Ok(Ok((written, interrupted, unusable))) => {
                if unusable && !interrupted {
                    // The half is gone, so this link cannot carry anything else. Ending it is what
                    // the worker reads as the connection going, which detaches what it held.
                    self.close();
                }
                if interrupted {
                    self.close();
                    return Err(ControllerError::Uncertain {
                        detail: "this session's link was interrupted part way through the action, \
                                 so what became of it is unknown"
                            .to_owned(),
                    });
                }
                written
            }
            Err(_) => {
                self.close();
                return Err(ControllerError::Uncertain {
                    detail: "this session did not take the action in time, so what became of it \
                             is unknown"
                        .to_owned(),
                });
            }
        };
        if let Err(error) = sent {
            self.waiters().pending.remove(&request_id);
            return Err(error.into());
        }
        match tokio::time::timeout(CALL_TIMEOUT, receiver).await {
            Ok(Ok(answered)) => Ok(answered),
            Ok(Err(_)) => Err(ControllerError::Uncertain {
                detail: "this session's link ended before it answered, so what became of the \
                         action is unknown"
                    .to_owned(),
            }),
            Err(_) => {
                self.waiters().pending.remove(&request_id);
                Err(ControllerError::Uncertain {
                    detail: "this session did not answer in time, so what became of the action is \
                             unknown"
                        .to_owned(),
                })
            }
        }
    }

    /// How many calls have begun to wait for the write half of this link.
    #[cfg(test)]
    pub(crate) fn calls_at_the_writer(&self) -> u64 {
        self.calls_at_the_writer.load(Ordering::SeqCst)
    }

    /// Takes the write half, as a call writing a frame does, and holds it until it is dropped.
    #[cfg(test)]
    pub(crate) async fn hold_the_writer(
        &self,
    ) -> tokio::sync::MutexGuard<'_, Option<kr_ipc::client::LinkWriter>> {
        self.writer.lock().await
    }

    /// Resolves once this link has ended.
    pub async fn lost(&self) {
        // Checked before and after parking: a link that ended before anybody waited would
        // otherwise fire into an empty room.
        if !self.is_open() {
            return;
        }
        let waiting = self.lost.notified();
        if !self.is_open() {
            return;
        }
        waiting.await;
    }

    fn waiters(&self) -> std::sync::MutexGuard<'_, Waiters> {
        self.waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn next_request_id(&self) -> RequestId {
        RequestId::new(self.next_request.fetch_add(1, Ordering::AcqRel))
    }
}

impl Drop for WorkerProxy {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// Reads one proxy link and routes what arrives.
async fn read_loop(
    mut reader: kr_ipc::client::LinkReader,
    waiters: Arc<std::sync::Mutex<Waiters>>,
    notifications: tokio::sync::mpsc::Sender<Relayed>,
    budget: Arc<RelayBudget>,
    lost: Arc<tokio::sync::Notify>,
) {
    loop {
        let frame: ControlFrame = match reader.read().await {
            Ok(frame) => frame,
            Err(_) => break,
        };
        match frame {
            ControlFrame::Response(mut response) => {
                // A refusal of the link itself is the worker saying this connection no longer
                // speaks for the generation that holds it. The caller is given the refusal as any
                // other refusal of authority, without the marker, which is not for a device; and
                // then the link ends, since nothing more can be asked over it.
                let spent = take_the_link_fence(&mut response);
                answer(
                    &waiters,
                    Forwarded {
                        response,
                        retained: false,
                        link_fenced: spent,
                    },
                    spent,
                );
                if spent {
                    break;
                }
            }
            // The worker answered from a receipt it already held rather than by performing the
            // action. Whether that may be passed on is the caller's authority to read it, which
            // the dispatcher decides; this only has to keep the two apart.
            ControlFrame::RetainedResponse(response) => answer(
                &waiters,
                Forwarded {
                    response: *response,
                    retained: true,
                    link_fenced: false,
                },
                false,
            ),
            // A subscription this link started. It goes to the relay, which is what decides
            // whether the remote connection may still be served it. A connection that is not
            // keeping up is told rather than waited for: the link ends, which takes its
            // subscription and its attachment with it, and the device reconnects and resubscribes
            // from the cursor it holds. Holding the worker's delivery task instead would make one
            // slow device everybody's problem.
            ControlFrame::Notification(notification) => {
                let frame = ControlFrame::Notification(notification);
                // The complete frame, its length prefix included, because that is what the
                // connection holds while the write is waiting.
                let charged = kr_cbor::to_canonical_value(&frame)
                    .map(|value| {
                        kr_cbor::encoded_len(&value)
                            .saturating_add(kr_protocol::frame::FRAME_LENGTH_PREFIX_LEN)
                    })
                    .unwrap_or(usize::MAX);
                if !budget.charge(charged) {
                    break;
                }
                let relayed = Relayed {
                    frame,
                    charged,
                    budget: Arc::clone(&budget),
                };
                // A refused item releases its own charge when the returned value is dropped.
                if notifications.try_send(relayed).is_err() {
                    break;
                }
            }
            // The worker's own freshness resource for this link. A forwarded mutation carries the
            // deadline the daemon accepted rather than this window, so nothing here uses it.
            ControlFrame::Event(ControlEvent::ActionWindowRenewed(_) | ControlEvent::Keepalive) => {
            }
            // The daemon's questions about an offered file, and a worker's answers to them, travel
            // on an offer connection and never on a proxy link. This loop only reads and holds no
            // writer, so a question that arrives here, from a worker that asks nothing, cannot be
            // refused on the link: the link ends, as it does for each of the answers. This is a
            // named fail-closed end, not a refusal: the sender here is a worker, never a device.
            ControlFrame::OfferSource(_)
            | ControlFrame::OfferConfirm(_)
            | ControlFrame::OfferClose(_)
            | ControlFrame::OfferSourceAnswer(_)
            | ControlFrame::OfferConfirmAnswer(_)
            | ControlFrame::OfferCloseAnswer(_) => break,
            // A worker does not send a proxy anything else. Carrying on would mean deciding, frame
            // by frame, which of its messages to believe.
            _ => break,
        }
    }
    {
        let mut held = waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        held.ended = true;
        held.pending.clear();
    }
    // The connection is told, rather than left to discover it when it next asks for something: its
    // subscription has stopped and its attachment at the worker has gone with the socket.
    lost.notify_waiters();
}

/// Takes the mark off a response that refuses the link itself
/// ([`kr_protocol::error::ProtocolError::link_fenced`]),
/// and says whether it carried it.
fn take_the_link_fence(response: &mut Response) -> bool {
    match &mut response.outcome {
        kr_protocol::envelope::Outcome::Error(error) => std::mem::take(&mut error.link_fenced),
        kr_protocol::envelope::Outcome::Ok(_) => false,
    }
}

/// Hands one answer to whatever is waiting for that request.
///
/// An answer that ends the link ends it in the same step that takes its waiter, before the answer
/// is handed over: whoever reacts to the answer at once finds the link ended, and not open for one
/// more call that the worker would refuse.
fn answer(waiters: &Arc<std::sync::Mutex<Waiters>>, answered: Forwarded, ends_the_link: bool) {
    let waiter = {
        let mut held = waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let waiter = held.pending.remove(&answered.response.request_id);
        if ends_the_link {
            held.ended = true;
            held.pending.clear();
        }
        waiter
    };
    if let Some(sender) = waiter {
        let _ = sender.send(answered);
    }
}

fn frame_name(frame: &ControlFrame) -> &'static str {
    match frame {
        ControlFrame::Response(_) | ControlFrame::RetainedResponse(_) => "a response",
        ControlFrame::Notification(_) => "a notification",
        ControlFrame::Event(_) => "a connection event",
        _ => "another message",
    }
}

/// Whether a worker that stated `capabilities` stated `capability`.
fn states_capability(
    capabilities: &kr_protocol::scalars::CanonicalSet<kr_protocol::ids::CapabilityId>,
    capability: &str,
) -> bool {
    kr_protocol::ids::CapabilityId::new(capability)
        .is_ok_and(|capability| capabilities.contains(&capability))
}

/// The item member of a forwarded frame: true only when the caller may be shown an item and the
/// worker stated that it reads the member. A worker that did not state it is sent false, which a
/// frame does not write, so its frame is the frame an earlier controller sent.
fn item_member(
    capabilities: &kr_protocol::scalars::CanonicalSet<kr_protocol::ids::CapabilityId>,
    readable: bool,
) -> bool {
    readable && states_capability(capabilities, kr_protocol::local::FORWARDED_ITEM_REACH)
}

/// The file member of a forwarded frame: true only when the caller may be shown a file item and the
/// worker stated that it serves offers. A worker that did not state it is sent false, which a frame
/// does not write, so its frame is the frame it was sent before files were offered.
fn file_item_member(
    capabilities: &kr_protocol::scalars::CanonicalSet<kr_protocol::ids::CapabilityId>,
    readable: bool,
) -> bool {
    readable && states_capability(capabilities, kr_protocol::local::FORWARDED_OFFER)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kr_protocol::envelope::Outcome;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::SessionId;
    use kr_protocol::method::Method;
    use kr_protocol::session::SessionReadParams;

    use super::{
        RELAY_DEPTH, RELAY_QUEUED_BYTES, RelayBudget, WorkerProxy, file_item_member, item_member,
    };
    use crate::service::a_link_that_is_not_given_back::Served;

    /// The item member of a forwarded frame goes only to a worker that stated it, and only when it
    /// is true. A worker that stated none is sent false whatever the caller may see, and a frame
    /// that carries false writes no member, so its bytes are the bytes an earlier controller sent:
    /// the protocol's own case reads that of the frame.
    #[test]
    fn the_item_member_goes_only_to_a_worker_that_states_it_and_only_when_true() {
        let stating = |names: &[&str]| -> kr_protocol::scalars::CanonicalSet<_> {
            names
                .iter()
                .map(|name| kr_protocol::ids::CapabilityId::new(*name).expect("a capability"))
                .collect()
        };
        let reads_items = stating(&[
            kr_protocol::local::FORWARDED_QUESTION_SCOPE,
            kr_protocol::local::FORWARDED_ITEM_REACH,
        ]);
        let older = stating(&[
            kr_protocol::local::FORWARDED_HISTORY_SCOPE,
            kr_protocol::local::FORWARDED_QUESTION_SCOPE,
        ]);
        assert!(item_member(&reads_items, true));
        assert!(!item_member(&reads_items, false));
        assert!(!item_member(&older, true), "a worker that states none");
        assert!(!item_member(&older, false));
        assert!(!item_member(&stating(&[]), true));
    }

    /// The file member of a forwarded frame goes only to a worker that states the offer capability,
    /// and only when it is true: the capability of the link form does not carry it, and the
    /// capability of the file form does not carry the link member.
    #[test]
    fn the_file_member_goes_only_to_a_worker_that_states_the_offer_capability_and_only_when_true() {
        let stating = |names: &[&str]| -> kr_protocol::scalars::CanonicalSet<_> {
            names
                .iter()
                .map(|name| kr_protocol::ids::CapabilityId::new(*name).expect("a capability"))
                .collect()
        };
        let serves_offers = stating(&[kr_protocol::local::FORWARDED_OFFER]);
        let reads_links = stating(&[
            kr_protocol::local::FORWARDED_QUESTION_SCOPE,
            kr_protocol::local::FORWARDED_ITEM_REACH,
        ]);
        assert!(file_item_member(&serves_offers, true));
        assert!(!file_item_member(&serves_offers, false));
        assert!(
            !file_item_member(&reads_links, true),
            "a worker that reads the link member alone"
        );
        assert!(!file_item_member(&stating(&[]), true));
        assert!(
            !item_member(&serves_offers, true),
            "the offer capability does not carry the link member"
        );
    }

    /// KR-REQ-09.12: a worker's refusal of the link itself, because a newer control daemon has
    /// taken it over, is delivered to the caller as the ordinary refusal of authority it is, without
    /// the marker that only the worker and this daemon read, and the link ends once it has been
    /// delivered, so that nothing more is asked over it. The control: an ordinary refusal leaves the
    /// link open, and the next call over it is answered.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refusal_of_the_link_itself_is_delivered_and_ends_the_link() {
        let served = Served::start().await;
        let (notifications, _relayed) = tokio::sync::mpsc::channel(RELAY_DEPTH);
        let lost = Arc::new(tokio::sync::Notify::new());
        let proxy = WorkerProxy::open(
            &served.controller,
            &served.worker,
            notifications,
            Arc::new(RelayBudget::new(RELAY_QUEUED_BYTES)),
            lost,
            kr_protocol::hello::ReceiveLimits::default(),
        )
        .await
        .expect("the worker accepts the link");
        let own = SessionReadParams {
            session_id: served.session_id,
        };

        // A read that names another session is refused for that, and the link is still good.
        let other = SessionReadParams {
            session_id: SessionId::new(kr_ipc::new_uuid()),
        };
        let ordinary = proxy
            .read(Method::SessionRead, &other)
            .await
            .expect("the worker answers")
            .outcome;
        let Outcome::Error(ordinary) = ordinary else {
            panic!("a read that names another session is refused");
        };
        assert!(!ordinary.link_fenced, "{ordinary:?}");
        assert!(proxy.is_open(), "an ordinary refusal leaves the link open");
        assert!(
            matches!(
                proxy
                    .read(Method::SessionRead, &own)
                    .await
                    .expect("the worker answers")
                    .outcome,
                Outcome::Ok(_)
            ),
            "and the next call over it is answered"
        );

        let _newer = served.a_newer_generation_takes_over().await;
        let fenced = proxy
            .read(Method::SessionRead, &own)
            .await
            .expect("the refusal is delivered")
            .outcome;
        let Outcome::Error(fenced) = fenced else {
            panic!("the worker refuses the link of a daemon it has been taken from");
        };
        assert_eq!(fenced.code, ErrorCode::PermissionDenied, "{fenced:?}");
        assert!(
            !fenced.link_fenced,
            "the marker is between the worker and this daemon, and a device is not given it"
        );
        // The link ended in the step that handed the refusal over, so a caller that reacts to it at
        // once finds the link ended.
        assert!(!proxy.is_open());
        proxy
            .read(Method::SessionRead, &own)
            .await
            .expect_err("nothing more is asked over a link the worker refused");
    }
}
