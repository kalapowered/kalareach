//! The two ways a client reaches a host.
//!
//! Section 23: local Unix sockets and Windows named pipes carry the same typed frames as a network
//! connection, with local peer authentication instead of a device proof. [`ControlTransport`] is
//! that shared shape, and it is a complete one: send a control frame, read the next control frame,
//! and end the connection. [`crate::session::Session`] is written against the trait and nothing
//! else, so the client's request bookkeeping, cursors and reconnect behaviour are the same whichever
//! way it connected, and an implementation over a local socket needs no change above it.
//!
//! [`NetworkTransport`] is the iroh half: it dials a paired host, performs `hello` and the
//! `kr-connect/1` proofs, and hands back the control stream. The local half is implemented by the
//! IPC crate, which owns the socket, the peer credentials and the runtime directory.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use iroh::endpoint::{Connection, ConnectionError};
use iroh::{Endpoint, EndpointAddr};
use kr_crypto::connect::PairedPeer;
use kr_protocol::envelope::ControlFrame;
use kr_protocol::error::ProtocolError;
use kr_protocol::frame::StreamHeader;
use kr_protocol::hello::{ALPN, ActionWindow, ReceiveLimits};
use kr_protocol::ids::ConnectionId;
use kr_transport::codec::{FrameReader, FrameWhile, FrameWriter};
use kr_transport::handshake::{self, LocalIdentity};
use kr_transport::scheduler::{SendLimits, StreamBudget};
use kr_transport::streams::{DataStream, StreamRegistry};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::error::{ClientError, Result};

/// A boxed future, so the transport stays usable behind a trait object.
pub type TransportFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// The host a connection reaches and the user or device it acts as, as the transport authenticated
/// them.
///
/// The host keeps its record of an action under the actor that sent it, so an action can be asked
/// about again only to the same host and as the same actor. Whoever composed a request keeps this
/// with it, and a connection with another one refuses to send it. Neither member is a secret.
#[derive(Clone, PartialEq, Eq)]
pub struct Reach {
    /// The host: an environment identifier for a local host, the host's device identity for a
    /// paired one.
    pub host: String,
    /// The actor: the operating-system user a local host authenticated, or this device's
    /// identity on a paired host.
    pub actor: String,
}

crate::debug_as_name!(Reach);

/// Opens the data streams of one connection, each with its bounded header written first.
///
/// Only a transport that multiplexes streams has one ([`ControlTransport::stream_opener`]): a local
/// socket carries the same control frames and has no streams to open.
pub trait StreamOpener: Send + Sync + std::fmt::Debug {
    /// Opens a data stream under `header`.
    ///
    /// The open waits for the host's stream credit and holds one of the connection's bulk slots
    /// while it waits, and the write of the header waits for the host to take it. Neither has a
    /// bound of its own, so a caller that must not wait for ever bounds the whole open itself; a
    /// dropped open gives its slot back.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::ConnectionEnded`] when the sign-in the connection was opened under
    /// has ended, and otherwise the bulk-limit refusal, a failure of the connection that says its
    /// control stream is lost, or a stream failure.
    fn open(&self, header: StreamHeader) -> TransportFuture<'_, DataStream>;

    /// Resolves once the connection's streams have been revoked, which is when its control stream
    /// has ended or the sign-in it was opened under has: at once when that is already so. A caller
    /// that holds no stream of its own, and so cannot see its stream revoked, waits on this to
    /// learn that the connection is gone.
    fn revoked(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;

    /// The connection's send budget, which a writer whose write the budget refused for room waits on
    /// ([`StreamBudget::released`]) and then tries again. An opener that cannot say has none, and a
    /// writer that meets the refusal then ends its stream.
    fn budget(&self) -> Option<Arc<StreamBudget>> {
        None
    }
}

/// A connection this device ended itself, and why: the error the connection's calls are answered
/// with, and what a person is asked to do after its words. A stop whose words say their own next
/// step asks nothing more; one that states only a fact asks what the code of the error gives.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceEnd {
    /// The error the connection's calls are answered with.
    pub error: ProtocolError,
    /// What a person is asked to do after the error's words.
    pub action: crate::retry::UserAction,
}

crate::debug_fields!(DeviceEnd { action });

/// What became of one control frame offered under a bound
/// ([`ControlTransport::send_before`]): how much of it the peer can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    /// Every byte of the frame went to the connection. That says the connection took the frame,
    /// not that the peer is there to read it: a Windows named pipe can still take a frame for a
    /// reader that has only just gone, and the peer's end then shows at a later write, which sends
    /// nothing and says so ([`SendOutcome::NoneWent`]).
    Whole,
    /// None of the frame went, so the peer has nothing of it. The time ran out or the caller no
    /// longer wanted it, or the connection could take no frame (it had ended, its writer was
    /// left in the middle of another frame, or its write failed before the stream took a byte).
    /// The one case in which the same frame may be offered again, on this connection when it
    /// stands and on another otherwise.
    NoneWent,
    /// Part of the frame went and the rest never will: the connection was ended, so that the peer
    /// reads a frame that stops short and acts on none of it ([`ControlTransport::is_closed`] is
    /// then true). What became of the request on another connection is for the caller to ask.
    PartWent,
}

/// What a client needs from whichever transport it connected over.
///
/// The trait is narrow on purpose: everything above it works in control frames and data streams,
/// which is all the two transports have in common and all the protocol asks of them.
pub trait ControlTransport: Send + Sync + std::fmt::Debug {
    /// Returns the connection identity the host allocated.
    fn connection_id(&self) -> ConnectionId;

    /// Returns the limits in force on this connection.
    fn limits(&self) -> ReceiveLimits;

    /// Returns the action window the connection started with.
    fn initial_action_window(&self) -> ActionWindow;

    /// Returns the host this connection reaches and the actor it acts as, or none for a transport
    /// that cannot say, whose requests are never asked about again.
    fn reach(&self) -> Option<Reach> {
        None
    }

    /// Why this device ended the connection itself, in the words a person is told and with what the
    /// person is asked to do after them, when it did: the account the connection was opened under
    /// signed out or was replaced, or the connection presents no lease of its own and the keeper of
    /// that account's lease holds none the host took, in which case the words and the action are
    /// the keeper's stop's. A transport that ends only as the host or the network ends it, or has
    /// not ended, says none. Asking also settles whether the account has changed since the
    /// connection was opened, so that answer is the latest one; a connection that presents no
    /// lease of its own is ended for want of a lease only when a request is sent on it. A transport
    /// that wraps another forwards the question or loses the words.
    fn ended_by_this_device(&self) -> Option<DeviceEnd>;

    /// Sends one control frame.
    fn send<'a>(&'a self, frame: &'a ControlFrame) -> TransportFuture<'a, ()>;

    /// Sends one control frame unless `not_after` has passed, or `wanted` has come to say no, and
    /// says how much of it went ([`SendOutcome`]).
    ///
    /// A caller whose request is only good for a bounded time, and only while something it read
    /// before sending still holds, sends this way, so that the time spent waiting for the writer
    /// or for the connection to take the frame counts against it, and what changed meanwhile stops
    /// it. A transport looks before the frame is started and again before every write that hands
    /// bytes to the connection.
    ///
    /// The answer separates the three things a caller must tell apart. The frame went whole
    /// ([`SendOutcome::Whole`]). None of it went ([`SendOutcome::NoneWent`]): the connection is as
    /// it was, or it had ended or its writer had been left in the middle of another frame, for a
    /// writer in that state takes no frame. Or part of it went ([`SendOutcome::PartWent`]): the
    /// answer changed once the transport had begun to write it, and the connection was ended so
    /// that the peer reads a frame that never completes. A transport that cannot say whether a
    /// byte went when it stops a write it has begun ends the connection all the same, and says
    /// that part went. A failure of a write that took part of the frame, or whose first byte is not
    /// known to have been refused, is the caller's to read as an outcome that is not known.
    ///
    /// The provided method looks once, before it asks the transport to send, which is all a
    /// transport can do whose writer it cannot see into.
    fn send_before<'a>(
        &'a self,
        frame: &'a ControlFrame,
        not_after: Instant,
        wanted: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> TransportFuture<'a, SendOutcome> {
        Box::pin(async move {
            if Instant::now() > not_after || !wanted() {
                return Ok(SendOutcome::NoneWent);
            }
            self.send(frame).await?;
            Ok(SendOutcome::Whole)
        })
    }

    /// Claims the right to read this connection, which exactly one session may hold.
    ///
    /// Two readers on one stream would divide the frames between them, so a session claims the
    /// receive side when it starts and a second claim is refused.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::ConnectionEnded`] when the receive side is already claimed.
    fn claim_receiver(&self) -> Result<()>;

    /// Reads the next control frame, or `None` when the stream ended without a failure: this
    /// transport's own close ended the read, or the peer finished the stream at a frame's boundary
    /// on a network connection.
    ///
    /// An error that a read returned is never replaced: it carries what the read returned (on the
    /// network the connection's cause, typed as [`kr_transport::TransportError::StreamLost`]), and
    /// it stays that error when a close follows it. A frame that arrived before this side's close
    /// may still be returned on the network, and a read that starts after the close, or that the
    /// close ends, returns `None`. On the network a read whose own cause says that this side
    /// closed the connection ends cleanly only when the transport's own close was made while the
    /// connection stood: the close stores that mark before it touches the connection, after it has
    /// asked whether the connection had already ended. A close that another part of the program
    /// made (the endpoint's), and a close of this transport that came after the connection's end,
    /// leave an error. The local link reports the peer's end at a frame's boundary as an error, and
    /// also closes itself, and then returns `None`, after a write that was cut or failed part way;
    /// a frame that completes while this side closes may be dropped there, and the read returns
    /// `None`.
    ///
    /// Only the holder of the claim calls this.
    fn recv(&self) -> TransportFuture<'_, Option<ControlFrame>>;

    /// Returns the opener of this connection's data streams, or none for a transport that has no
    /// data streams, which a route for an attachment stream refuses before it asks the host
    /// anything. A transport that wraps another forwards the question, adding what it checks when
    /// a stream opens.
    fn stream_opener(&self) -> Option<Arc<dyn StreamOpener>>;

    /// Revokes every data stream, which is what the end of the control stream means.
    fn revoke_streams(&self);

    /// Whether the host's hello says it writes the placement reading under its own label and
    /// refuses that label in a publisher's words. Every transport states it: one that has no hello
    /// of a host says no, so a statement it carries is read whole as the publisher's, and one that
    /// wraps another says what the transport it wraps says.
    fn host_states_placement_reading(&self) -> bool;

    /// Both peers selected the setup contract on this connection.
    fn supports_plugin_setup(&self) -> bool {
        false
    }

    /// Whether this connection reaches a controller that checks the draft revision.
    /// Check the link that will carry the prompt before submitting a draft.
    fn supports_draft_revision(&self) -> bool {
        false
    }

    /// Whether this connection supports a draft read and a checked discard.
    fn supports_draft_clear(&self) -> bool {
        false
    }

    /// True only when this connection selected checked paste settlement.
    fn supports_paste_settlement(&self) -> bool {
        false
    }

    /// Ends the connection.
    fn close(&self);

    /// Whether this side has ended the connection, which a send that cut a frame short does. It is
    /// read at once and never waits, so a caller that has just seen a send stop learns from it,
    /// before the control stream's own end is read, whether the connection went with it. Every
    /// transport answers; a transport that wraps another forwards the question.
    fn is_closed(&self) -> bool;

    /// Whether a frame can still be written on this connection. It is false once this side has
    /// ended the connection, and for a transport that can lose its writing half while the
    /// connection stands, from the moment that it has: a write that failed because the peer has
    /// gone leaves the connection open, so that what the peer sent before it went is still read,
    /// and leaves nothing to write with.
    ///
    /// It is read at once and never waits. A call is admitted only while it is true, so that a
    /// call made after the writing side was lost is refused as not sent, and not registered and
    /// answered with an outcome that is not known. A transport that wraps another forwards the
    /// question.
    fn can_send(&self) -> bool {
        !self.is_closed()
    }
}

/// A connection to a paired host over iroh.
pub struct NetworkTransport {
    connection: Connection,
    connection_id: ConnectionId,
    limits: ReceiveLimits,
    initial_action_window: ActionWindow,
    writer: Arc<Mutex<FrameWriter>>,
    reader: Mutex<Option<FrameReader>>,
    /// Set once a session has claimed the receive side.
    claimed: std::sync::atomic::AtomicBool,
    /// Stored by this wrapper's own [`ControlTransport::close`], before it touches the connection:
    /// whether the connection had already ended when the close was made. A read's end is the clean
    /// end for this side's close only when the read's own cause says that this side closed the
    /// connection and this mark says that the close was made while the connection stood.
    own_close: OwnCloseMark,
    /// The place where a case holds a read between its return and its classification.
    #[cfg(feature = "testing")]
    seam: ReadSeam,
    streams: Arc<StreamRegistry>,
    opener: Arc<NetworkStreams>,
    reach: Reach,
    /// Whether the host selected the capability that says it writes the placement reading.
    host_states_placement_reading: bool,
    supports_plugin_setup: bool,
    supports_draft_revision: bool,
    supports_draft_clear: bool,
    supports_paste_settlement: bool,
}

crate::debug_fields!(NetworkTransport { connection_id });

impl NetworkTransport {
    /// Dials a paired host and completes the handshake.
    ///
    /// The host record is the client's own paired record of the host, not something the host sends:
    /// the proof is checked against what this device already knows.
    ///
    /// # Errors
    ///
    /// Returns a transport failure, including the host's refusal when the handshake fails. When the
    /// attempt ran out without a connection while the relay status still showed a relay on the
    /// route refusing this device, the failure is [`kr_transport::TransportError::RelayRefused`]:
    /// it names that relay, what it said and what may still work, rather than a host that did not
    /// answer. A device with nothing but relays to try ends the attempt as soon as the status shows
    /// every relay on its route refusing it or its upgrade.
    pub async fn connect(
        endpoint: &Endpoint,
        host_addr: impl Into<EndpointAddr>,
        identity: &LocalIdentity,
        host_record: &PairedPeer,
        send_limits: SendLimits,
    ) -> Result<Self> {
        send_limits.check()?;
        let connection = kr_transport::endpoint::connect(endpoint, host_addr, ALPN).await?;
        let authorised = handshake::connect(&connection, identity, host_record).await?;
        let streams = Arc::new(StreamRegistry::with_limits(
            authorised.connection_id,
            Arc::new(StreamBudget::new(
                send_limits.negotiated(authorised.selection.limits),
            )),
            None,
            authorised.selection.limits,
        ));
        let opener = Arc::new(NetworkStreams {
            connection: connection.clone(),
            streams: Arc::clone(&streams),
        });
        Ok(Self {
            connection,
            connection_id: authorised.connection_id,
            limits: authorised.selection.limits,
            initial_action_window: authorised.action_window,
            writer: Arc::new(Mutex::new(authorised.control_writer)),
            reader: Mutex::new(Some(authorised.control_reader)),
            claimed: std::sync::atomic::AtomicBool::new(false),
            own_close: OwnCloseMark::new(),
            #[cfg(feature = "testing")]
            seam: ReadSeam::default(),
            streams,
            opener,
            reach: Reach {
                host: format!("host:{}", host_record.device_id),
                actor: format!("device:{}", identity.device_id),
            },
            supports_draft_revision: kr_protocol::action::supports_draft_revision(
                &authorised.selection.capabilities,
            ),
            supports_draft_clear: kr_protocol::action::supports_draft_clear(
                &authorised.selection.capabilities,
            ),
            supports_plugin_setup: authorised
                .selection
                .capabilities
                .iter()
                .any(|name| name.as_str() == kr_protocol::confirmation::SETUP_CAPABILITY),
            supports_paste_settlement: kr_protocol::paste::supports_paste_settlement(
                &authorised.selection.capabilities,
            ),
            host_states_placement_reading: kr_protocol::confirmation::states_placement_reading(
                &authorised.selection.capabilities,
            ),
        })
    }

    /// Finishes the control stream's sending half while the connection stands, as a client that
    /// ends its control stream and keeps its data streams does.
    ///
    /// # Errors
    ///
    /// Returns a stream error when the stream was closed already.
    #[cfg(feature = "testing")]
    pub async fn finish_control(&self) -> Result<()> {
        self.writer.lock().await.finish()?;
        Ok(())
    }

    /// Why the host ended the connection, once it has: the close's code and words.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn close_reason(&self) -> Option<iroh::endpoint::ConnectionError> {
        self.connection.close_reason()
    }

    /// Waits until the connection has ended, whichever side ended it, and returns the cause that
    /// the library recorded when it did.
    #[cfg(feature = "testing")]
    pub async fn closed(&self) -> iroh::endpoint::ConnectionError {
        self.connection.closed().await
    }

    /// The place between a read's return from the connection and its classification, where a case
    /// holds a read to put another step between the two.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn read_seam(&self) -> &ReadSeam {
        &self.seam
    }

    /// Resets the control stream's sending half while the connection stands.
    #[cfg(feature = "testing")]
    pub async fn reset_control(&self) {
        self.writer.lock().await.reset();
    }

    /// Takes the control stream's writer for one frame.
    async fn writing(&self) -> Writing<'_> {
        Writing::of(self, self.writer.lock().await)
    }
}

/// The control stream's writer while one frame is put on it, and what becomes of the connection
/// when the write does not run to its end.
///
/// A write that is dropped part way, by a caller that stops waiting for it, or that its admission
/// stops after a byte went, leaves the peer the start of a frame that will never be finished, and
/// the writer refuses to continue such a stream. So the connection ends with it, as the local link's
/// does, and the connection's own answers say so at once ([`ControlTransport::is_closed`] is true
/// and [`ControlTransport::can_send`] false) before the control stream's end is read. A write that
/// is dropped before the stream took a byte leaves the stream whole, and the connection stands. A
/// write that failed on the stream's own account leaves the connection as the stream's failure
/// leaves it: the peer has gone, and what it sent before it went is still to be read.
struct Writing<'a> {
    transport: &'a NetworkTransport,
    writer: tokio::sync::MutexGuard<'a, FrameWriter>,
    /// Whether a frame the stream holds the start of ends the connection when this goes. It is
    /// disarmed once the write has run to its end, whole or failed.
    armed: bool,
}

impl<'a> Writing<'a> {
    fn of(
        transport: &'a NetworkTransport,
        writer: tokio::sync::MutexGuard<'a, FrameWriter>,
    ) -> Self {
        Self {
            transport,
            writer,
            armed: true,
        }
    }

    /// Whether the writer can take no frame at all: it holds the start of a frame that a cut or a
    /// failed write left, or the connection has ended. None of a frame offered now would go, and
    /// this guard has nothing to close for it.
    fn takes_nothing(&mut self) -> bool {
        let takes_nothing = self.writer.is_mid_frame() || !self.transport.can_send();
        if takes_nothing {
            self.armed = false;
        }
        takes_nothing
    }

    /// Writes one frame to its end.
    async fn write(&mut self, frame: &ControlFrame) -> Result<()> {
        let outcome = self.writer.write_message(frame).await;
        self.armed = false;
        Ok(outcome?)
    }

    /// Whether the stream holds the start of a frame: after a send whose time ran out while it
    /// wrote, part of its frame went.
    fn is_mid_frame(&self) -> bool {
        self.writer.is_mid_frame()
    }

    /// Writes one frame while `admits` holds, and says how much of it went. A frame that the
    /// admission stopped after the stream took part of it stays armed, and ends the connection
    /// with this. A write that failed on the stream's own account before the stream took a byte
    /// sent nothing, and says so.
    async fn offer(
        &mut self,
        frame: &ControlFrame,
        admits: kr_transport::codec::Admission<'_>,
    ) -> Result<SendOutcome> {
        let outcome = self.writer.offer_message_while(frame, admits).await;
        if !matches!(outcome, Ok(FrameWhile::Cut)) {
            self.armed = false;
        }
        match outcome {
            Ok(FrameWhile::Sent) => Ok(SendOutcome::Whole),
            Ok(FrameWhile::Withdrawn) => Ok(SendOutcome::NoneWent),
            Ok(FrameWhile::Cut) => Ok(SendOutcome::PartWent),
            Err(kr_transport::TransportError::Stream(_)) if !self.writer.is_mid_frame() => {
                Ok(SendOutcome::NoneWent)
            }
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        if self.armed && self.writer.is_mid_frame() {
            self.transport.close();
        }
    }
}

/// The data streams of a connection to a paired host.
struct NetworkStreams {
    connection: Connection,
    streams: Arc<StreamRegistry>,
}

crate::debug_as_name!(NetworkStreams);

impl StreamOpener for NetworkStreams {
    fn open(&self, header: StreamHeader) -> TransportFuture<'_, DataStream> {
        Box::pin(async move { Ok(self.streams.open(&self.connection, header).await?) })
    }

    fn revoked(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.streams.revoked())
    }

    fn budget(&self) -> Option<Arc<StreamBudget>> {
        Some(Arc::clone(self.streams.budget()))
    }
}

/// The QUIC application error code a client closes with.
pub const CLIENT_CLOSED: u32 = 0;

impl ControlTransport for NetworkTransport {
    fn connection_id(&self) -> ConnectionId {
        self.connection_id
    }

    fn limits(&self) -> ReceiveLimits {
        self.limits
    }

    fn supports_plugin_setup(&self) -> bool {
        self.supports_plugin_setup
    }

    fn supports_draft_revision(&self) -> bool {
        self.supports_draft_revision
    }

    fn supports_draft_clear(&self) -> bool {
        self.supports_draft_clear
    }

    fn supports_paste_settlement(&self) -> bool {
        self.supports_paste_settlement
    }

    fn host_states_placement_reading(&self) -> bool {
        self.host_states_placement_reading
    }

    fn initial_action_window(&self) -> ActionWindow {
        self.initial_action_window.clone()
    }

    fn reach(&self) -> Option<Reach> {
        Some(self.reach.clone())
    }

    fn ended_by_this_device(&self) -> Option<DeviceEnd> {
        None
    }

    fn send<'a>(&'a self, frame: &'a ControlFrame) -> TransportFuture<'a, ()> {
        Box::pin(async move { self.writing().await.write(frame).await })
    }

    fn send_before<'a>(
        &'a self,
        frame: &'a ControlFrame,
        not_after: Instant,
        wanted: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> TransportFuture<'a, SendOutcome> {
        Box::pin(async move {
            // The writer is shared with every other sender on this connection: the time and what
            // the caller wants are looked at once the lock is held, and then before every byte
            // the stream takes, so that a stream with no room until after the time never carries
            // the frame.
            let Ok(writer) = tokio::time::timeout_at(not_after, self.writer.lock()).await else {
                return Ok(SendOutcome::NoneWent);
            };
            let mut writing = Writing::of(self, writer);
            // A writer that a cut or a failed write left in the middle of a frame, and a connection
            // that has ended, take no frame: none of this one went, so the caller is told so and
            // not that what became of it is not known.
            if writing.takes_nothing() {
                return Ok(SendOutcome::NoneWent);
            }
            let admits = |attempt: &mut dyn FnMut()| {
                if !wanted() || Instant::now() >= not_after {
                    return false;
                }
                attempt();
                true
            };
            // Asked before anything is written, so that a frame refused at once leaves the stream
            // whole.
            if !admits(&mut || {}) {
                return Ok(SendOutcome::NoneWent);
            }
            // The wait for room ends with the time. A frame abandoned before the stream took a
            // byte is taken back, and the connection stands as it was. A frame abandoned after it
            // took part of it leaves the peer the start of a frame, and `writing` ends the
            // connection, so that the peer reads a frame that never completes. The time is polled
            // before the offer at every wake, so a wait that the time ends ends here on every
            // runtime, with the offer dropped, and what went is read from the writer's mark.
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(not_after) => {
                    if writing.is_mid_frame() {
                        Ok(SendOutcome::PartWent)
                    } else {
                        Ok(SendOutcome::NoneWent)
                    }
                }
                outcome = writing.offer(frame, &admits) => outcome,
            }
        })
    }

    fn claim_receiver(&self) -> Result<()> {
        if self.claimed.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return Err(ClientError::ConnectionEnded);
        }
        Ok(())
    }

    fn recv(&self) -> TransportFuture<'_, Option<ControlFrame>> {
        Box::pin(async move {
            // A read that starts after the owner's close is the clean end, as on the local link,
            // and it does not touch the connection: the owner ended it on purpose, and there is
            // nothing left for a read to find out.
            if self.own_close.get() != OwnClose::NotMade {
                return Ok(None);
            }
            let mut held = self.reader.lock().await;
            let reader = held.as_mut().ok_or(ClientError::ConnectionEnded)?;
            // A read's end is classified by what the read itself returned and by this wrapper's
            // own mark. The mark was stored by the owner's close before it touched the connection
            // and says whether the connection had already ended at that close, so a close that
            // follows the read's return cannot change what it says about an end that came first.
            // The connection's record is read nowhere here.
            let read = reader.read_message::<ControlFrame>().await;
            #[cfg(feature = "testing")]
            self.seam.after_a_read(read.is_err()).await;
            let frame = match read {
                Ok(frame) => frame,
                Err(error) => end_of_a_failed_read(error, self.own_close.get())?,
            };
            if frame.is_none() {
                held.take();
            }
            Ok(frame)
        })
    }

    fn stream_opener(&self) -> Option<Arc<dyn StreamOpener>> {
        Some(Arc::clone(&self.opener) as Arc<dyn StreamOpener>)
    }

    fn revoke_streams(&self) {
        self.streams.revoke_all();
    }

    fn close(&self) {
        // The connection's record is read here, once and for its existence alone, before the close
        // changes it, and the mark is stored before the connection is closed, so that a read that
        // the close ends finds it set.
        self.own_close.close_with(
            || self.connection.close_reason().is_some(),
            || {
                self.streams.revoke_all();
                self.connection
                    .close(CLIENT_CLOSED.into(), b"the client closed the connection");
            },
        );
    }

    /// Whether the connection's record says that a local close ended it: the library records
    /// `LocallyClosed` when the application calls `close`. That record is the LAST cause written to
    /// the connection and not the first: this side's close writes it over a close by the peer, and
    /// the endpoint's own close (the pool's, under a live connection) writes it too and leaves it
    /// there: the library's endpoint driver stops only when no connection is left, so no later
    /// cause replaces it. A send that is cut short after the stream took a byte of its frame closes
    /// the connection, as the local link does, so this is true from that moment. It answers whether
    /// a write may be tried, and no read's end depends on it: a read is classified by the cause it
    /// returned and by this wrapper's own mark, which the owner's close stored from the existence
    /// of the connection's record and from nothing else in it.
    fn is_closed(&self) -> bool {
        matches!(
            self.connection.close_reason(),
            Some(ConnectionError::LocallyClosed)
        )
    }

    /// Whether a frame can still be written: true only while the library records no close of
    /// either side. After the host's close, a reset, an idle timeout or a protocol error the
    /// library refuses every write before a byte goes, and the session's read loop may not have
    /// read to the end yet, so a call admitted in that time would be registered and answered as not
    /// known. This is a different question from [`ControlTransport::is_closed`], which is true for
    /// this side's close alone. A send that is cut short after the stream took a byte of its frame
    /// closes this side's connection, so this is false from that moment too.
    fn can_send(&self) -> bool {
        self.connection.close_reason().is_none()
    }
}

/// Where a case holds a network read between the return of the connection's read and the
/// classification of its end, and how many reads have touched the connection.
#[cfg(feature = "testing")]
#[derive(Default)]
pub struct ReadSeam {
    returned: std::sync::atomic::AtomicUsize,
    hold_next_failure: std::sync::atomic::AtomicBool,
    held: tokio::sync::Notify,
    resumed: tokio::sync::Notify,
}

#[cfg(feature = "testing")]
crate::debug_as_name!(ReadSeam);

#[cfg(feature = "testing")]
impl ReadSeam {
    /// Holds the next read that fails, after the connection's read returned its error and before
    /// the error is classified, until [`ReadSeam::resume`].
    pub fn hold_next_failure(&self) {
        self.hold_next_failure
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Waits until a read is held.
    pub async fn held(&self) {
        self.held.notified().await;
    }

    /// Lets the held read go on to its classification.
    pub fn resume(&self) {
        self.resumed.notify_one();
    }

    /// How many reads have returned from the connection: a read that ended before it touched the
    /// connection is not one of them.
    #[must_use]
    pub fn returned(&self) -> usize {
        self.returned.load(std::sync::atomic::Ordering::Acquire)
    }

    async fn after_a_read(&self, failed: bool) {
        self.returned
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if failed
            && self
                .hold_next_failure
                .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.held.notify_one();
            self.resumed.notified().await;
        }
    }
}

/// What this wrapper's own close found when it was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnClose {
    /// The close was not made.
    NotMade,
    /// The connection had not ended: this wrapper's close ended it.
    WhileOpen,
    /// The connection had already ended by another cause (the peer's close, a reset, a timeout or
    /// the endpoint's close): this wrapper's close came after that end.
    AfterEnd,
}

/// The owner's close, recorded: stored once, by the first close, before the connection is closed.
struct OwnCloseMark(std::sync::atomic::AtomicU8);

impl OwnCloseMark {
    const NOT_MADE: u8 = 0;
    const WHILE_OPEN: u8 = 1;
    const AFTER_END: u8 = 2;

    const fn new() -> Self {
        Self(std::sync::atomic::AtomicU8::new(Self::NOT_MADE))
    }

    fn get(&self) -> OwnClose {
        match self.0.load(std::sync::atomic::Ordering::Acquire) {
            Self::WHILE_OPEN => OwnClose::WhileOpen,
            Self::AFTER_END => OwnClose::AfterEnd,
            _ => OwnClose::NotMade,
        }
    }

    /// Makes the owner's close in this order: asks `ended` whether the connection had already
    /// ended, stores the mark that the answer gives, and only then runs `close`, which closes the
    /// connection. A later close keeps the first mark, since it sees the end that the first close
    /// made and would otherwise take the clean end from a read that the first close ended.
    fn close_with(&self, ended: impl FnOnce() -> bool, close: impl FnOnce()) {
        if self.0.load(std::sync::atomic::Ordering::Acquire) == Self::NOT_MADE {
            let mark = if ended() {
                Self::AFTER_END
            } else {
                Self::WHILE_OPEN
            };
            // Another close that came first keeps its mark.
            let _ = self.0.compare_exchange(
                Self::NOT_MADE,
                mark,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            );
        }
        close();
    }
}

/// What the end of a failed read of the control stream is: the one place that gives each cause its
/// end.
///
/// The cause that the read itself returned decides, with this wrapper's own mark. A cause of
/// "closed by this side" ends the read as the clean end only when this wrapper's own close was
/// made while the connection stood: with the mark that the close came after the connection's end
/// (the endpoint's close or the peer's came first), or with no mark (the endpoint's close under a
/// live connection, which this wrapper did not make), it is a failure. A connection closed by the
/// peer, lost for another reason or failed in its stream keeps its cause as a failure whatever the
/// mark says, and keeps it when a close follows, since the cause was returned before. The inner
/// match names every cause of the transport's type, with no catch-all.
fn end_of_a_failed_read(
    error: kr_transport::TransportError,
    own_close: OwnClose,
) -> Result<Option<ControlFrame>> {
    use kr_transport::{ConnectionEnd, TransportError};
    match error {
        TransportError::StreamLost(cause) => match cause {
            ConnectionEnd::ClosedBySelf if own_close == OwnClose::WhileOpen => Ok(None),
            ConnectionEnd::ClosedBySelf
            | ConnectionEnd::ClosedByPeer(_)
            | ConnectionEnd::Lost(_) => Err(TransportError::StreamLost(cause).into()),
        },
        // Every other failure of the stream or the frame, and any variant that the transport adds
        // later: a failure.
        other => Err(other.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_transport::{ConnectionEnd, TransportError};

    fn lost(cause: ConnectionEnd) -> TransportError {
        TransportError::StreamLost(cause)
    }

    /// Each cause that a failed read returned has its end, and the end reads nothing but the cause
    /// and this wrapper's own mark: the clean end needs the cause "closed by this side" and a close
    /// that this wrapper made while the connection stood. Every other cause is a failure that
    /// keeps its cause, whatever the mark says when the end is classified.
    #[test]
    fn each_cause_of_a_failed_read_has_its_end() {
        // A close by this side, made by this wrapper while the connection stood: the clean end.
        assert!(matches!(
            end_of_a_failed_read(lost(ConnectionEnd::ClosedBySelf), OwnClose::WhileOpen),
            Ok(None)
        ));
        // A close by this side that this wrapper did not make (the endpoint's), or that this
        // wrapper made after the connection had ended (the endpoint's or the peer's came first):
        // a failure.
        for mark in [OwnClose::NotMade, OwnClose::AfterEnd] {
            assert!(matches!(
                end_of_a_failed_read(lost(ConnectionEnd::ClosedBySelf), mark),
                Err(ClientError::Transport(TransportError::StreamLost(
                    ConnectionEnd::ClosedBySelf
                )))
            ));
        }
        // The host closed and the read returned that, whatever this side's close did or did not do
        // before or after: the host's cause is kept.
        for mark in [OwnClose::NotMade, OwnClose::WhileOpen, OwnClose::AfterEnd] {
            assert!(matches!(
                end_of_a_failed_read(lost(ConnectionEnd::ClosedByPeer("closed".into())), mark),
                Err(ClientError::Transport(TransportError::StreamLost(
                    ConnectionEnd::ClosedByPeer(_)
                )))
            ));
            assert!(matches!(
                end_of_a_failed_read(lost(ConnectionEnd::Lost("timed out".into())), mark),
                Err(ClientError::Transport(TransportError::StreamLost(
                    ConnectionEnd::Lost(_)
                )))
            ));
            // Any other failure of the stream: a failure, a close that follows or not.
            assert!(matches!(
                end_of_a_failed_read(TransportError::Stream("reset".into()), mark),
                Err(ClientError::Transport(TransportError::Stream(_)))
            ));
        }
    }

    /// The owner's close is made in one order: it asks whether the connection had already ended,
    /// stores the mark that the answer gives, and only then closes the connection. A close that
    /// follows keeps the first mark. The connection here is a flag that the close sets.
    #[test]
    fn the_owners_close_stores_what_the_connection_was_before_it_closes_it() {
        // The connection stands: the close is made while it is open, and the mark is already
        // stored when the connection is closed.
        let ended = std::cell::Cell::new(false);
        let mark = OwnCloseMark::new();
        assert_eq!(mark.get(), OwnClose::NotMade);
        let mut stored_at_the_close = None;
        mark.close_with(
            || ended.get(),
            || {
                ended.set(true);
                stored_at_the_close = Some(mark.get());
            },
        );
        assert_eq!(
            stored_at_the_close,
            Some(OwnClose::WhileOpen),
            "the mark was not stored, from the connection as it stood, before the connection was closed"
        );
        assert_eq!(mark.get(), OwnClose::WhileOpen);
        // A second close finds the end that the first one made, and keeps the first mark.
        mark.close_with(|| ended.get(), || {});
        assert_eq!(
            mark.get(),
            OwnClose::WhileOpen,
            "a later close took the mark of the first"
        );

        // The connection had ended already: the close is made after its end.
        let ended = std::cell::Cell::new(true);
        let mark = OwnCloseMark::new();
        let mut stored_at_the_close = None;
        mark.close_with(|| ended.get(), || stored_at_the_close = Some(mark.get()));
        assert_eq!(stored_at_the_close, Some(OwnClose::AfterEnd));
        assert_eq!(mark.get(), OwnClose::AfterEnd);
    }
}
