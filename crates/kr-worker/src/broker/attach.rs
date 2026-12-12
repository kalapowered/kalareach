//! The endpoint one launch publishes, and the steps a connection takes from it.
//!
//! [`NativeGateway`] binds the endpoint in the launch's private directory and holds what its
//! connections are admitted against: the launch's own facts and the native bridge the application
//! was installed with. It does not join the steps of a connection. Each route that uses it does,
//! in the order section 11 and section 12 require, so that nothing is read past a first frame
//! before the connection is authenticated.
//!
//! A hook, a channel or a launch connects to the backend that owns the endpoint, which takes these
//! steps in its own accept loop:
//!
//! 1. **Accept.** [`NativeGateway::accept_next`]: the kernel names the peer, or the platform has no
//!    private socket and says so.
//! 2. **Hello.** [`NativeGateway::open`] reads one frame, in the connection's own framing, under
//!    [`HELLO_DEADLINE`], so a process that connects and says nothing holds the endpoint for a
//!    bounded time rather than for ever. The frame is a bridge's hello or a launch presenting
//!    itself, and nothing past it is read until the connection is authenticated.
//! 3. **Authenticate.** A launch presenting itself goes to the backend's own launch admission. A
//!    bridge waits, within the same deadline, for the launch it belongs to to commit; then
//!    [`NativeGateway::authenticate_bridge`] refuses anything a browser would have added and checks
//!    the owner, the process the kernel names, its parent chain to the process the launch
//!    registered, the installation this host recorded and the launch's private exchange.
//! 4. **Check the program.** The backend checks that the registered process executes what it
//!    hashed.
//! 5. **Admit.** [`AuthenticatedBridge::admit`] answers the bridge. A hook is then read by
//!    [`NativeGateway::observe_hook`], and a channel is served by
//!    [`channels::serve`](crate::broker::channels::serve), which opens its own connection with
//!    [`Broker::open_bridge_channel`].
//!
//! The program's own gateway socket is bound by the gateway run, beside the program's server, and
//! its one connection takes these steps in the run's own accept loop. The kernel names the peer.
//! The owner, the process the launch registered and the one connection the socket serves are
//! checked before anything is read from it, and then the executable is checked. The upgrade has to
//! be a plain one from a native terminal. The connection is claimed, and
//! `Broker::open_launched_connection` admits it against the private exchange the backend holds.
//!
//! [`NativeGateway::serve`] then carries that connection. It registers the connection's own dispatch
//! as the one the broker hands admissions to, subscribes the connection to the resolutions of the
//! instance it speaks for, and reads both ends until one closes. The connection is then closed and
//! its subscription withdrawn.
//!
//! A failure at a step leaves nothing behind: a connection that fails a check is closed, and an
//! admitted connection whose owner could not start is closed again, so no gateway connection is
//! left that nothing drives.

use std::collections::BTreeMap;
use std::sync::Arc;

use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::{ApplicationInstanceId, GatewayConnectionId, PluginId};

use crate::broker::duplex::{Closure, Duplex, Observations, Observatory};
use crate::broker::endpoint::{Accepted, BoundEndpoint, PeerIdentity, Stream};
use crate::broker::error::{BrokerError, Result};
use crate::broker::framing::Framing;
use crate::broker::listener::{BridgeHello, ListenerAddress, Registration, reject_browser_origin};
use crate::broker::{Broker, ResourceTransition};

/// How long a connecting bridge has to say who it is.
///
/// A process that connects and then says nothing is not a bridge this host is waiting for, and an
/// endpoint that waits for it indefinitely is an endpoint one stalled process closes.
pub const HELLO_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// The file a launch's registration is published as, inside its owner-only directory.
pub const REGISTRATION_FILE: &str = "registration";

/// The owner-only file beside the registration that holds a launch's private exchange.
pub const CREDENTIAL_FILE: &str = "credential";

/// The owner-only file beside the registration that holds the hook events a launch's package
/// declares, written before the registration is published and named by its `events` line.
pub const EVENTS_FILE: &str = "hook-events.json";

/// How long a connection's own writes are given to finish once both ends have stopped reading.
pub const TEARDOWN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// What one launched agent's bridge must satisfy, and what its connection is read with.
#[derive(Clone, Debug)]
pub struct NativeLaunch {
    /// The launch profile this registration belongs to.
    pub profile_id: kr_protocol::ids::LaunchProfileId,
    /// The bridge process this host expects on the connection.
    ///
    /// It is absent until the gateway is bound for a process the invocation presented: the
    /// registration names the process, so the process has to exist before the registration does.
    pub expected_process: Option<ProcessStartIdentity>,
    /// The instance the connection speaks for.
    pub application_instance_id: ApplicationInstanceId,
    /// The connector package whose pinned tables read this connection's frames.
    pub plugin_id: PluginId,
    /// The installed upstream protocol version those tables are qualified against.
    pub installed_protocol_version: String,
    /// How this connector frames.
    pub framing: Framing,
    /// Where reverse work would run, derived from the connection rather than from a request.
    pub site: kr_protocol::ids::EnvironmentId,
    /// The operating-system user the agent runs as.
    pub os_user: String,
}

/// What a connecting bridge writes before anything else.
///
/// Nothing in it is authority on its own. The credential is compared with the one this host
/// generated for the launch; on a private socket the process it names is compared with the one the
/// kernel named, and the kernel wins. The session identifier is carried for diagnostics and
/// section 11 is explicit that it authenticates nothing.
#[derive(serde::Deserialize)]
struct Hello {
    /// The credential the bridge read from its own owner-only file, as hexadecimal.
    credential: String,
    /// The process the bridge is.
    pid: u64,
    /// That process's start value.
    start: u64,
    /// Whatever the application thought its session was.
    #[serde(default)]
    session: Option<String>,
    /// Anything the connecting side attached to the connection.
    #[serde(default)]
    headers: BTreeMap<String, String>,
    /// Which native bridge the connecting side says it is, when it is one.
    ///
    /// A claim like everything else here: [`NativeGateway::authenticate_bridge`] validates it
    /// against the installation this host recorded for the launch.
    #[serde(default)]
    bridge: Option<crate::broker::bridge::BridgeDeclaration>,
}

/// What one connection's ending meant, as the closure itself established it.
///
/// It says what the socket closing was, and nothing about what the terminal does afterwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ended {
    /// Why the connection ended.
    pub closure: Closure,
}

fn map_content_class(
    class: crate::persistence::stores::ContentClass,
) -> kr_protocol::projection::AgentResourceContentClass {
    match class {
        crate::persistence::stores::ContentClass::Metadata => {
            kr_protocol::projection::AgentResourceContentClass::Metadata
        }
        crate::persistence::stores::ContentClass::TerminalContent => {
            kr_protocol::projection::AgentResourceContentClass::TerminalContent
        }
        crate::persistence::stores::ContentClass::AuthoredContent => {
            kr_protocol::projection::AgentResourceContentClass::AuthoredContent
        }
        crate::persistence::stores::ContentClass::ApplicationNotice => {
            kr_protocol::projection::AgentResourceContentClass::ApplicationNotice
        }
        crate::persistence::stores::ContentClass::Secret => {
            kr_protocol::projection::AgentResourceContentClass::Secret
        }
    }
}

fn map_cause(
    cause: crate::broker::ledger::TransitionCause,
) -> kr_protocol::projection::AgentResourceCause {
    match cause {
        crate::broker::ledger::TransitionCause::Recorded => {
            kr_protocol::projection::AgentResourceCause::Recorded
        }
        crate::broker::ledger::TransitionCause::Interpreted => {
            kr_protocol::projection::AgentResourceCause::Interpreted
        }
        crate::broker::ledger::TransitionCause::RichClaim => {
            kr_protocol::projection::AgentResourceCause::RichClaim
        }
        crate::broker::ledger::TransitionCause::Dispatched => {
            kr_protocol::projection::AgentResourceCause::Dispatched
        }
        crate::broker::ledger::TransitionCause::RichAnswer => {
            kr_protocol::projection::AgentResourceCause::RichAnswer
        }
        crate::broker::ledger::TransitionCause::NativeAnswer => {
            kr_protocol::projection::AgentResourceCause::NativeAnswer
        }
        crate::broker::ledger::TransitionCause::HostAnswer => {
            kr_protocol::projection::AgentResourceCause::HostAnswer
        }
        crate::broker::ledger::TransitionCause::Upstream => {
            kr_protocol::projection::AgentResourceCause::Upstream
        }
        crate::broker::ledger::TransitionCause::Reconciliation => {
            kr_protocol::projection::AgentResourceCause::Reconciliation
        }
    }
}

fn to_agent_resource_event(
    session_id: kr_protocol::ids::SessionId,
    stream_generation: u64,
    transition: ResourceTransition,
) -> kr_protocol::projection::AgentResourceEvent {
    kr_protocol::projection::AgentResourceEvent {
        session_id,
        application_instance_id: transition.application_instance_id,
        resource_id: transition.resource_id,
        state: transition.state,
        content: map_content_class(transition.content),
        durability: transition.durability,
        cause: map_cause(transition.cause),
        actor_id: kr_protocol::scalars::Nullable(transition.actor_id),
        causal_root: transition.causal_root,
        binding_revision: transition.binding_revision,
        stream_generation: kr_protocol::scalars::U64::new(stream_generation),
        sequence: kr_protocol::scalars::U64::new(transition.sequence),
        event_id: transition.event_id,
        parent_sequence: kr_protocol::scalars::Nullable(
            transition
                .parent_sequence
                .map(kr_protocol::scalars::U64::new),
        ),
    }
}

fn from_transition_event(
    session_id: kr_protocol::ids::SessionId,
    stream_generation: u64,
    transition: crate::broker::ledger::TransitionEvent,
) -> kr_protocol::projection::AgentResourceEvent {
    kr_protocol::projection::AgentResourceEvent {
        session_id,
        application_instance_id: transition.application_instance_id,
        resource_id: transition.resource_id,
        state: transition.state,
        content: map_content_class(transition.content),
        durability: transition.durability,
        cause: map_cause(transition.cause),
        actor_id: kr_protocol::scalars::Nullable(transition.actor_id),
        causal_root: transition.causal_root,
        binding_revision: transition.binding_revision,
        stream_generation: kr_protocol::scalars::U64::new(stream_generation),
        sequence: kr_protocol::scalars::U64::new(transition.sequence),
        event_id: transition.event_id,
        parent_sequence: kr_protocol::scalars::Nullable(
            transition
                .parent_sequence
                .map(kr_protocol::scalars::U64::new),
        ),
    }
}

/// Reads what the broker holds about the resource one transition is about.
///
/// The live arbitration first, then the ledger's record of it. A session's views are shown a
/// transition by what the resource is now and when it was recorded: a request becomes an approval
/// when a decoder interprets it, and the moment it was recorded never changes. It is read once for
/// each transition, before the session is locked, and no lock of the broker's is held once it
/// returns, since the subscription path holds the session's lock while it reads the broker.
fn resource_of(
    broker: &Broker,
    resource_id: kr_protocol::ids::PendingResourceId,
) -> Option<kr_protocol::gateway::PendingResource> {
    broker
        .pending(resource_id)
        .or_else(|| broker.recorded(resource_id).ok().flatten())
}

/// Carries every transition this connection observes to the views attached to a session.
///
/// It is the production consumer of the broker's own published transitions: the broker commits
/// them in order and publishes them in that order, and this reads that one stream and hands each
/// one to the session pipeline, which delivers it to every attached view.
///
/// The interesting half is what happens when the queue ends, because it ends for two reasons and
/// this must not confuse them. An observer that fell behind lost its queue and the resolutions in
/// it; a connection that was torn down has no further resolutions to lose. Either way what this
/// has not delivered is recovered before delivery stops: a fresh queue is taken first, so nothing
/// committed during the recovery is missed, and the outbox is then replayed from the last position
/// the views were told about. What the outbox cannot return — a transition announced while the
/// journal was faulted — is reported to the views as a gap, so a view is never left believing a
/// history with a hole in it is complete.
pub async fn deliver_to_views(
    mut observations: Observations,
    broker: Arc<Broker>,
    session_id: kr_protocol::ids::SessionId,
    runtime: Arc<crate::runtime::SessionRuntime>,
) {
    let mut cursor = broker.stream_start();
    // The highest lost position the views have been told about. A loss is news once: a view that
    // has started again since installed a state that already accounts for it.
    let mut reported = 0_u64;
    loop {
        match observations.next().await {
            Some(transition) => {
                if transition.sequence <= cursor.sequence {
                    continue;
                }
                cursor.sequence = transition.sequence;
                let event = to_agent_resource_event(session_id, cursor.generation, transition);
                let resource = resource_of(&broker, event.resource_id);
                runtime
                    .session()
                    .publish_agent_resource(&event, resource.as_ref());
            }
            None => {
                // The fresh queue is taken before the outbox is read, so a transition committed
                // during the recovery is queued rather than falling between the two. Taking it is
                // also what says whether this connection goes on: the registry decides that with
                // the withdrawal, under one lock.
                let continuing = observations.resubscribe();
                recover_views(&broker, &runtime, session_id, &mut cursor, &mut reported).await;
                if !continuing {
                    break;
                }
            }
        }
    }
}

/// Says whether one page of a replay is news the views have not been told, and remembers it.
///
/// A reset is news: it starts the stream again, and positions from another generation mean
/// nothing here, so what was reported is forgotten. A loss is news when it reaches past the
/// highest loss already told, whichever page or recovery told it: the same loss found again is
/// not, and a later one is, because a view that started again after the first has not been told
/// about the second.
fn news_in(replay: &crate::broker::TransitionReplay, reported: &mut u64) -> bool {
    if replay.reset {
        *reported = 0;
    }
    let lost = replay.lost_through.is_some_and(|lost| lost > *reported);
    if let Some(lost) = replay.lost_through {
        *reported = (*reported).max(lost);
    }
    replay.reset || lost
}

/// Replays what the views have not been told about, in bounded pages.
///
/// The broker's lock is taken for one page at a time, so a connection that is far behind recovers
/// without holding every other caller behind its read. Each page is checked for news: a loss the
/// views were already told about, by an earlier page or an earlier recovery, is not told again,
/// and one that grew since, while the lock was given back between pages, is.
async fn recover_views(
    broker: &Arc<Broker>,
    runtime: &Arc<crate::runtime::SessionRuntime>,
    session_id: kr_protocol::ids::SessionId,
    cursor: &mut crate::broker::ReplayCursor,
    reported: &mut u64,
) {
    // Whether this recovery has told the views anything, for a read that fails part way.
    let mut told = false;
    loop {
        let replay = match broker.replay_after(*cursor) {
            Ok(replay) => replay,
            Err(_) => {
                // The outbox cannot be read at all, so nothing here can establish what the views
                // missed. They are told to install a fresh state rather than left with a partial
                // one that looks whole.
                if !told {
                    runtime
                        .session()
                        .resync_all_views(kr_protocol::recovery::ResyncReason::AgentStreamGap);
                }
                return;
            }
        };
        if news_in(&replay, reported) {
            told = true;
            runtime
                .session()
                .resync_all_views(kr_protocol::recovery::ResyncReason::AgentStreamGap);
        }
        for transition in replay.events {
            if transition.sequence <= cursor.sequence && !replay.reset {
                continue;
            }
            let event = from_transition_event(session_id, replay.cursor.generation, transition);
            let resource = resource_of(broker, event.resource_id);
            runtime
                .session()
                .publish_agent_resource(&event, resource.as_ref());
        }
        *cursor = replay.cursor;
        if !replay.more {
            return;
        }
        // The lock has been given back between pages; yielding lets whatever was waiting for it
        // run before the next one is read.
        tokio::task::yield_now().await;
    }
}

/// One connection this host admitted, served by its own supervised owner.
#[derive(Debug)]
pub struct Attached {
    /// The connection the broker minted for it.
    pub connection: GatewayConnectionId,
    /// The owner that reads both ends.
    pub owner: Arc<Duplex>,
    /// Where this connection's authorised observer reads resolutions.
    pub observations: Option<Observations>,
    /// The task driving the owner's own writes and reads.
    served: tokio::task::JoinHandle<Ended>,
    /// The broker that minted this attachment and holds its state.
    pub broker: Arc<Broker>,
}

impl Attached {
    /// Starts the delivery of this connection's observed transitions to a session's attached views.
    ///
    /// The subscription is taken out of the attachment, so it is consumed once: either a caller
    /// delivers it to views or it reads it itself, never both.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::PreconditionFailed`] when this attachment's subscription has already
    /// been taken.
    pub fn deliver_to_views(
        &mut self,
        session_id: kr_protocol::ids::SessionId,
        runtime: Arc<crate::runtime::SessionRuntime>,
    ) -> Result<tokio::task::JoinHandle<()>> {
        let observations =
            self.observations
                .take()
                .ok_or_else(|| BrokerError::PreconditionFailed {
                    detail: "this attachment's transitions are already being read".to_owned(),
                })?;
        let broker = Arc::clone(&self.broker);
        Ok(tokio::spawn(deliver_to_views(
            observations,
            broker,
            session_id,
            runtime,
        )))
    }

    /// Waits for the connection to end and says why it did.
    ///
    /// What it says is about the socket. The terminal is watched separately and goes on being
    /// watched after this returns, so a terminal that exits later still stops its backend.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UpstreamUnavailable`] when the task that served the connection could
    /// not be joined, which leaves why it ended unestablished.
    pub async fn served(&mut self) -> Result<Ended> {
        (&mut self.served)
            .await
            .map_err(|error| BrokerError::UpstreamUnavailable {
                detail: format!("the connection's own task could not be joined: {error}"),
            })
    }

    /// Asks the owner to stop and waits for it.
    ///
    /// # Errors
    ///
    /// Returns what [`Attached::served`] does.
    pub async fn shutdown(&mut self) -> Result<Ended> {
        self.owner.shutdown();
        self.served().await
    }
}

/// The endpoint one launch's bridge connects to.
#[derive(Debug)]
pub struct NativeGateway {
    broker: Arc<Broker>,
    endpoint: BoundEndpoint,
    observatory: Observatory,
    launch: NativeLaunch,
    /// The registration this endpoint admits against.
    ///
    /// Set once, when the gateway is bound for the process the invocation presented. Admissions
    /// read it concurrently, so it is never replaced.
    registration: std::sync::OnceLock<Registration>,
    /// The native bridge the launched application was installed with, where it has one.
    bridge: Option<crate::broker::bridge::InstalledBridge>,
    /// How long this gateway gives a connection's writers once its reading has ended.
    ///
    /// It is [`TEARDOWN_DEADLINE`] for every gateway this product binds. It is a field rather than
    /// the constant at the one place that waits on it so that a test can set it far below the
    /// deadline a single write gets, and so tell a writer this supervision ended from a writer
    /// that ran out of its own time: with both at one value, either could be what happened.
    teardown: std::time::Duration,
}

impl NativeGateway {
    /// Sets how long this gateway gives a connection's writers once its reading has ended.
    ///
    /// It exists so that this host's own tests can put that bound far below the deadline one write
    /// gets, and prove that what ended a stuck connection was this supervision rather than the
    /// write giving up on its own. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn with_teardown_deadline(mut self, teardown: std::time::Duration) -> Self {
        self.teardown = teardown;
        self
    }

    /// Names the file of hook events the launch wrote beside its registration, which the
    /// registration this gateway renders then names.
    ///
    /// It exists so that this host's own tests can launch a stand-in application whose package
    /// declares hook events through this gateway's registration. It is compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn with_events(mut self, events: std::path::PathBuf) -> Self {
        if let Some(registration) = self.registration.take() {
            let _ = self
                .registration
                .set(registration.with_events(Some(events)));
        }
        self
    }

    /// Binds the endpoint this launch publishes.
    ///
    /// # Errors
    ///
    /// Returns whatever [`BoundEndpoint::bind`] refuses.
    pub fn bind(
        broker: Arc<Broker>,
        runtime_directory: &std::path::Path,
        launch: NativeLaunch,
    ) -> Result<Self> {
        let endpoint = BoundEndpoint::bind(runtime_directory)?;
        // The broker's own registry, not one of this gateway's. Every settled resource of this
        // broker reaches the observers watching its instance, and a second gateway's connections
        // join them rather than replacing them.
        let observatory = broker.observatory();
        // The registration is built from the address this host bound, never from one a caller
        // supplied. A launched process is told where to connect, and telling it anywhere but the
        // socket that exists is telling it nothing. Which process it will be is not known yet.
        let registration = std::sync::OnceLock::new();
        if let Some(expected) = launch.expected_process.clone() {
            let _ = registration.set(Registration::new(
                endpoint.address().clone(),
                launch.profile_id.clone(),
                launch.application_instance_id,
                expected,
                runtime_directory.join(CREDENTIAL_FILE),
            ));
        }
        Ok(Self {
            teardown: TEARDOWN_DEADLINE,
            broker,
            endpoint,
            observatory,
            launch,
            registration,
            bridge: None,
        })
    }

    /// Declares the native bridge the launched application was installed with.
    ///
    /// Section 11's bridges are installed per application, and a bridge that connects is validated
    /// against this record: the application its registration invokes the forwarder for, the
    /// surfaces the recipe registered, and the forwarder executable it points the application at.
    /// A launch with no installed bridge admits none.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the bridge was installed from a package other
    /// than the connector this launch was made for.
    pub fn with_bridge(
        mut self,
        installed: crate::broker::bridge::InstalledBridge,
    ) -> Result<Self> {
        if installed.plugin_id != self.launch.plugin_id {
            return Err(BrokerError::invalid(format!(
                "the bridge installed from {} is not the connector {} this launch was made for",
                installed.plugin_id, self.launch.plugin_id
            )));
        }
        self.bridge = Some(installed);
        Ok(self)
    }

    /// Returns the address a launched process is told to connect to.
    #[must_use]
    pub const fn address(&self) -> &ListenerAddress {
        self.endpoint.address()
    }

    /// Removes the socket file this gateway's endpoint made, if it still stands where it was bound:
    /// what a retirement takes down of the endpoint.
    #[cfg(unix)]
    pub(crate) fn remove_its_socket(&self) {
        self.endpoint.remove_its_socket();
    }

    /// Returns the registration file a launched process reads.
    #[must_use]
    pub fn registration(&self) -> Option<String> {
        self.registration.get().map(|registration| {
            format!(
                "{}framing={}\n",
                registration.to_file(),
                self.launch.framing.name()
            )
        })
    }

    /// Accepts one connection from a native bridge the launched application started, and admits it.
    ///
    /// The product does not call it. Its backend joins these steps in its own accept loop, where a
    /// bridge also waits for the launch it belongs to to commit, the backend checks that the
    /// registered process executes what it hashed, and a bound limits the admissions in flight.
    /// This leaves all three out. It is visible to this crate's own tests, and to the integration
    /// suites through the `testing` feature, so that they can put a bridge's hello through the
    /// authentication. No shipped build compiles it.
    ///
    /// The steps, in order:
    ///
    /// 1. **Accept.** The kernel names the peer, or the platform has no private socket and says so.
    /// 2. **Hello.** One frame under [`HELLO_DEADLINE`], and nothing past it is read until the
    ///    connection is admitted. It must declare which bridge it is.
    /// 3. **Refuse a browser.** Anything a browser would have added disqualifies the connection.
    /// 4. **Authenticate and validate.** The owner, the process the hello presents against the one
    ///    the kernel named, the parent chain to the process this host launched, the installation
    ///    this host recorded, and then the launch's private exchange. The process that started the
    ///    bridge and the kernel's forward-only record of its start are kept with it, to place what
    ///    it reports.
    /// 5. **Admit.** One admission frame, so the bridge knows it may speak.
    ///
    /// What the admitted bridge then says is its surface's business; see
    /// [`crate::broker::bridge`].
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::PermissionDenied`] when any check fails, which closes the connection
    /// without a word, and [`BrokerError::UpstreamUnavailable`] when the admission cannot be
    /// written.
    #[cfg(any(test, feature = "testing"))]
    pub async fn accept_bridge(&self) -> Result<crate::broker::bridge::AdmittedBridge> {
        match self.open(self.accept_next().await?).await? {
            Opening::Bridge(pending) => {
                let registration = self.registration.get().ok_or_else(|| {
                    BrokerError::denied(
                        "this endpoint has not launched anything to authenticate against",
                    )
                })?;
                self.authenticate_bridge(pending, registration)?
                    .admit()
                    .await
            }
            Opening::Launch(_) => Err(BrokerError::denied(
                "this connection presents a launch, and this endpoint admits bridges here",
            )),
            #[cfg(unix)]
            Opening::Acp(_) => Err(BrokerError::denied(
                "this connection presents a launcher, and this endpoint admits bridges here",
            )),
        }
    }

    /// Accepts the next connection, naming its peer as the kernel does, and reads nothing yet.
    ///
    /// An accept loop takes each connection here and reads its first frame in a task of the
    /// connection's own, so one that connects and says nothing holds only its own task.
    ///
    /// # Errors
    ///
    /// Returns whatever [`BoundEndpoint`]'s accept refuses.
    pub async fn accept_next(&self) -> Result<Accepted> {
        self.endpoint.accept().await
    }

    /// Reads one accepted connection's first frame, under [`HELLO_DEADLINE`], and says what it is.
    ///
    /// Nothing past that frame is read. A bridge's hello goes on to
    /// [`NativeGateway::authenticate_bridge`];
    /// an invocation presenting itself goes to the command backend that owns this endpoint. A
    /// launcher's frame is read before the connection is split, and the connection stays whole.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::PermissionDenied`] for a connection that says nothing in time, closes
    /// first, or opens with anything else, and for a launcher whose frame has any byte after it.
    pub async fn open(&self, accepted: Accepted) -> Result<Opening> {
        let Accepted { peer, stream } = accepted;
        // A launcher's connection stays whole, since the descriptors it sends next arrive on the
        // connection itself: the frame is read before the connection is split, and only a hello or
        // an invocation splits it.
        #[cfg(unix)]
        {
            let Stream::Socket(mut socket) = stream;
            let (frame, held) = self.first_frame(&mut socket).await?;
            match frame {
                FirstFrame::Hello(hello, credential) => Ok(opened_bridge(
                    peer,
                    split_stream(Stream::Socket(socket)),
                    hello,
                    credential,
                    held,
                )),
                FirstFrame::Launch(launch, credential) => Ok(self.opened_launch(
                    peer,
                    split_stream(Stream::Socket(socket)),
                    launch,
                    credential,
                    held,
                )),
                FirstFrame::Acp(frame) => {
                    if !held.is_empty() {
                        return Err(BrokerError::denied(
                            "this launcher sent more after its first frame, and nothing is read \
                             that it has not been asked for",
                        ));
                    }
                    Ok(Opening::Acp(PresentedAcp {
                        peer,
                        socket,
                        wire: frame.wire,
                        release: frame.release,
                        hello: frame.hello,
                    }))
                }
            }
        }
        #[cfg(windows)]
        {
            let (mut reader, writer) = split_stream(stream);
            let (frame, held) = self.first_frame(&mut reader).await?;
            match frame {
                FirstFrame::Hello(hello, credential) => Ok(opened_bridge(
                    peer,
                    (reader, writer),
                    hello,
                    credential,
                    held,
                )),
                FirstFrame::Launch(launch, credential) => {
                    Ok(self.opened_launch(peer, (reader, writer), launch, credential, held))
                }
            }
        }
    }

    /// An invocation that presented itself, with the connection it came on.
    fn opened_launch(
        &self,
        peer: PeerIdentity,
        (reader, writer): Halves,
        launch: LaunchHello,
        credential: Vec<u8>,
        held: Vec<u8>,
    ) -> Opening {
        Opening::Launch(PresentedLaunch {
            peer,
            credential,
            launch,
            stream: crate::broker::bridge::BridgeStream::new(
                reader,
                writer,
                held,
                self.launch.framing,
            ),
        })
    }

    /// Authenticates one bridge whose hello [`NativeGateway::open`] has read, against the
    /// registration of the launch it claims to belong to, and writes nothing yet.
    ///
    /// The bridge is the session owner's, the process the kernel names, started by the registered
    /// process, the installed forwarder, and it presents the launch's private exchange. What the
    /// caller checks next it checks for the program's own bridge; [`AuthenticatedBridge::admit`]
    /// then answers it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::PermissionDenied`] when any check fails, which closes the connection
    /// without a word.
    pub fn authenticate_bridge(
        &self,
        pending: PendingBridge,
        registration: &Registration,
    ) -> Result<AuthenticatedBridge> {
        let PendingBridge {
            peer,
            reader,
            writer,
            hello,
            credential,
            held,
        } = pending;
        let credential = kr_crypto::secret::SecretVec::new(credential);
        reject_browser_origin(
            hello
                .headers
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        )?;
        let declared = hello.bridge.clone().ok_or_else(|| {
            BrokerError::denied("this connection does not say which native bridge it is")
        })?;
        let installed = self.bridge.as_ref().ok_or_else(|| {
            BrokerError::denied("no native bridge is installed for the application this launch is")
        })?;
        let presented = BridgeHello {
            credential,
            process: presented_process(&hello)?,
            environment_session_id: hello.session.clone(),
        };
        let starter = registration.authenticate_bridge(&presented, &peer, installed, &declared)?;
        self.broker.admit_bridge_exchange(
            self.launch.application_instance_id,
            presented.credential.expose(),
        )?;
        let identity = peer.process().clone();
        // Read while the bridge is known to be running, so the record is its own. Where the
        // platform keeps the record and it cannot be read, the bridge is not admitted: what it
        // reports could not be placed.
        #[cfg(windows)]
        let started = crate::windows::lineage::monotonic_start(&identity).map(Some);
        #[cfg(not(windows))]
        let started = crate::questions::binding::monotonic_start(&identity);
        let started = started.map_err(|why| {
            BrokerError::denied(format!(
                "the kernel's record of when this bridge started cannot be read: {why}"
            ))
        })?;
        Ok(AuthenticatedBridge {
            // Marked here, the first moment this host knows of the connection as a bridge's: what
            // the hook sends over it is read after this, and was made before it.
            privacy: self.broker.observation().privacy_mark(),
            surface: declared.surface,
            process: crate::broker::bridge::BridgeProcess {
                identity,
                starter,
                started,
            },
            stream: crate::broker::bridge::BridgeStream::new(
                reader,
                writer,
                held,
                self.launch.framing,
            ),
        })
    }

    /// Reads the one observation an admitted hook sends, applies it, and closes the connection.
    ///
    /// What the hook reports is kept as history only if privacy mode was off when its connection
    /// was admitted and has not changed since, whatever it was when the frame was read: the read
    /// can wait for the hook for [`BRIDGE_FRAME_DEADLINE`](crate::broker::bridge::BRIDGE_FRAME_DEADLINE),
    /// and what the hook sends was made before that. A hook that started in privacy mode and
    /// connected after it ended is not told from one that started after: the platform's record of
    /// when a hook started is on a clock of its own, which has no reading of now to compare it with.
    ///
    /// The hook sends its observation straight behind its hello, and it waits for this host to
    /// close the connection before it answers its application, so an observation that selects a
    /// thread is applied before the application goes on: Claude Code holds a session's first
    /// response until its `SessionStart` hooks have finished.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the bridge is not a hook, sends nothing in
    /// time, or sends something that is not an observation, and whatever the broker refuses when it
    /// applies one.
    pub async fn observe_hook(
        &self,
        mut admitted: crate::broker::bridge::AdmittedBridge,
    ) -> Result<crate::broker::bridge::HookReport> {
        if admitted.surface != crate::broker::bridge::BridgeSurface::Hook {
            return Err(BrokerError::invalid(
                "only a hook reports an observation; a channel is served, not observed",
            ));
        }
        let body = tokio::time::timeout(
            crate::broker::bridge::BRIDGE_FRAME_DEADLINE,
            admitted.stream.read_frame(),
        )
        .await
        .map_err(|_| {
            BrokerError::invalid(format!(
                "the hook sent no observation within {} seconds",
                crate::broker::bridge::BRIDGE_FRAME_DEADLINE.as_secs()
            ))
        })??
        .ok_or_else(|| {
            BrokerError::invalid("the hook closed its connection without an observation")
        })?;
        let observation = crate::broker::bridge::Observation::from_frame(&body)?;
        let (thread, cursor) = self.broker.observe_bridge(
            self.launch.application_instance_id,
            &admitted.process,
            &observation,
            kr_ipc::now_ms(),
            admitted.privacy,
        )?;
        admitted.stream.close().await;
        Ok(crate::broker::bridge::HookReport {
            observation,
            thread,
            cursor,
        })
    }

    /// Starts one admitted connection's owner and the task that supervises it, framing the
    /// upstream's and the client's messages as `framing` says.
    ///
    /// The connection is one the broker has admitted: the program's own gateway socket admits with
    /// `Broker::open_launched_connection`, and this host's own tests with
    /// `Broker::open_native_connection`. This registers the connection's dispatch and its
    /// subscription, reads both ends until one closes, and then closes the connection and withdraws
    /// the subscription.
    ///
    /// # Errors
    ///
    /// Returns what refuses the connection's dispatch, or the instance's transport, when it is
    /// registered, after closing the connection again.
    #[allow(clippy::too_many_arguments)]
    pub fn serve<UR, UW, CR, CW>(
        &self,
        connection: GatewayConnectionId,
        framing: Framing,
        upstream_reader: UR,
        upstream_writer: UW,
        client_reader: CR,
        client_writer: CW,
        held: Vec<u8>,
    ) -> Result<Attached>
    where
        UR: tokio::io::AsyncRead + Unpin + Send + 'static,
        UW: tokio::io::AsyncWrite + Unpin + Send + 'static,
        CR: tokio::io::AsyncRead + Unpin + Send + 'static,
        CW: tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (owner, writes) = Duplex::new(
            Arc::clone(&self.broker),
            connection,
            framing,
            upstream_writer,
            client_writer,
            self.launch.site,
            self.launch.os_user.clone(),
        );
        // The dispatch is registered before either end is read. A frame that arrived first and
        // produced an admission would otherwise find no transport for the connection it came in
        // on.
        let dispatch = match owner.dispatch() {
            Ok(dispatch) => dispatch,
            Err(error) => {
                self.broker.close_connection(connection);
                return Err(error);
            }
        };
        let carrying: Arc<dyn crate::broker::methods::UpstreamDispatch> = dispatch;
        self.broker
            .bind_connection_dispatch(connection, Arc::clone(&carrying));
        // And the instance's own transport, which is what an ordinary rich mutation goes out
        // over. A connection admitted without it would take prompts, steers and cancellations and
        // have nowhere to carry them.
        if let Err(error) = self
            .broker
            .bind_dispatch(self.launch.application_instance_id, Arc::clone(&carrying))
        {
            self.broker.close_connection(connection);
            return Err(error);
        }
        let observations = self.observatory.subscribe(connection);
        let served = {
            let owner = Arc::clone(&owner);
            let broker = Arc::clone(&self.broker);
            let observatory = self.observatory.clone();
            let application_instance_id = self.launch.application_instance_id;
            let teardown = self.teardown;
            tokio::spawn(async move {
                let reading = {
                    let upstream = Arc::clone(&owner);
                    let client = Arc::clone(&owner);
                    async move {
                        tokio::select! {
                            () = upstream.serve_after(upstream_reader, true, held) => (),
                            () = client.serve(client_reader, false) => (),
                        }
                    }
                };
                // The writes run beside the reads and outlive them by exactly as long as it
                // takes to finish what was already queued: an answer this host admitted must
                // reach the socket even though the end that would have sent the next frame has
                // closed. The writer is then joined rather than abandoned, so teardown does not
                // race a frame that is still going out.
                let mut writing = tokio::spawn(writes);
                reading.await;
                let asked_to_stop = owner.stopping();
                owner.shutdown();
                if tokio::time::timeout(teardown, &mut writing).await.is_err() {
                    // A writer that has not finished by now is writing to an end that has stopped
                    // reading. It is ended rather than left detached, because a task nobody holds
                    // is a task nothing can stop.
                    writing.abort();
                    let _ = (&mut writing).await;
                }
                broker.unbind_dispatch(application_instance_id, &carrying);
                broker.close_connection(connection);
                observatory.withdraw(connection);
                let closure = if asked_to_stop {
                    Closure::Shutdown
                } else {
                    Closure::Detached
                };
                Ended { closure }
            })
        };
        Ok(Attached {
            connection,
            owner,
            observations: Some(observations),
            served,
            broker: Arc::clone(&self.broker),
        })
    }

    /// Reads the one frame a connection writes before it is authenticated.
    async fn first_frame<R>(&self, reader: &mut R) -> Result<(FirstFrame, Vec<u8>)>
    where
        R: tokio::io::AsyncRead + Unpin + Send,
    {
        use tokio::io::AsyncReadExt as _;

        let mut buffer = Vec::new();
        let mut chunk = [0_u8; 1024];
        // One deadline for the whole frame. A deadline per read would let a peer that dribbles a
        // byte at a time hold the endpoint for as long as it liked.
        let deadline = tokio::time::Instant::now() + HELLO_DEADLINE;
        let body = loop {
            if let Some(body) = self.launch.framing.decode(&mut buffer)? {
                break body;
            }
            let read = tokio::time::timeout_at(deadline, reader.read(&mut chunk))
                .await
                .map_err(|_| {
                    BrokerError::denied(format!(
                        "this connection did not say who it is within {} seconds, so there is \
                         nothing to authenticate it by",
                        HELLO_DEADLINE.as_secs()
                    ))
                })?
                .map_err(|error| {
                    BrokerError::denied(format!("this connection could not be read: {error}"))
                })?;
            if read == 0 {
                return Err(BrokerError::denied(
                    "this connection closed before it said who it was",
                ));
            }
            buffer.extend_from_slice(&chunk[..read]);
        };
        let frame: FirstFrameWire = serde_json::from_slice(&body).map_err(|error| {
            BrokerError::denied(format!(
                "this connection's first frame is neither a bridge nor a launch saying who it is: \
                 {error}"
            ))
        })?;
        let frame = match frame {
            FirstFrameWire::Hello { kr_hello } => {
                let credential = decode_credential(&kr_hello.credential)?;
                FirstFrame::Hello(kr_hello, credential)
            }
            FirstFrameWire::Launch { kr_launch } => {
                let credential = decode_credential(&kr_launch.credential)?;
                FirstFrame::Launch(kr_launch, credential)
            }
            #[cfg(unix)]
            FirstFrameWire::Acp { kr_acp } => FirstFrame::Acp(kr_acp),
        };
        Ok((frame, buffer))
    }
}

/// One connection's first frame on the wire: a bridge's hello, a launch presenting itself or a
/// launcher.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum FirstFrameWire {
    Hello {
        kr_hello: Hello,
    },
    Launch {
        kr_launch: LaunchHello,
    },
    #[cfg(unix)]
    Acp {
        kr_acp: AcpFrame,
    },
}

/// What a launcher says first: the wire and the release it was built as, then the hello it
/// presents.
///
/// Only `wire` and `release` are read before the build match. The members of `hello` are not
/// interpreted until the worker has decided that the launcher and the worker are one build.
#[cfg(unix)]
#[derive(serde::Deserialize)]
struct AcpFrame {
    wire: u32,
    release: Option<String>,
    hello: serde_json::Value,
}

/// One connection's first frame, read, with its credential decoded.
enum FirstFrame {
    Hello(Hello, Vec<u8>),
    Launch(LaunchHello, Vec<u8>),
    #[cfg(unix)]
    Acp(AcpFrame),
}

/// What an invocation presents to the backend before it becomes the program it runs.
///
/// Nothing in it is authority. The command backend compares the process with what the kernel
/// names, the credential with the one it generated, and the executable and arguments with the
/// invocation it was established for.
#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchHello {
    /// The credential the launcher read from the backend's owner-only file, as hexadecimal.
    credential: String,
    /// The process the launcher is, which the program it runs will be.
    pub pid: u64,
    /// That process's start value.
    pub start: u64,
    /// The executable the launcher will run.
    pub executable: String,
    /// The argument vector it will run it with, command name first.
    pub arguments: Vec<String>,
    /// The environment the launcher runs in, which a backend that starts an application server
    /// for the program starts it with. Presented only to a backend whose launch record names a
    /// gateway.
    #[serde(default)]
    pub environment: Option<PresentedEnvironment>,
}

impl std::fmt::Debug for LaunchHello {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The credential is the launch's secret and is never shown.
        formatter
            .debug_struct("LaunchHello")
            .field("pid", &self.pid)
            .field("start", &self.start)
            .field("executable", &self.executable)
            .field("arguments", &self.arguments)
            .field("environment", &self.environment)
            .finish_non_exhaustive()
    }
}

/// The environment a launcher presented.
///
/// It can hold what the person keeps in their environment, so it is shown to nothing: its debug
/// form says how many variables it has and no more.
#[derive(Clone, Default, serde::Deserialize)]
#[serde(transparent)]
pub struct PresentedEnvironment(BTreeMap<String, String>);

impl PresentedEnvironment {
    /// The bytes of its names and values together.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.0
            .iter()
            .map(|(name, value)| name.len() + value.len())
            .sum()
    }

    /// The variables, as a process is started with them.
    #[must_use]
    pub fn pairs(&self) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        self.0
            .iter()
            .map(|(name, value)| (name.into(), value.into()))
            .collect()
    }
}

impl std::fmt::Debug for PresentedEnvironment {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "PresentedEnvironment({} variables)",
            self.0.len()
        )
    }
}

/// One connection whose first frame said it is what it opened as.
pub enum Opening {
    /// A native bridge's hello, not yet authenticated.
    Bridge(PendingBridge),
    /// An invocation presenting itself to the backend, not yet authenticated.
    Launch(PresentedLaunch),
    /// A launcher that said which build it is and presented its hello, not yet authenticated.
    #[cfg(unix)]
    Acp(PresentedAcp),
}

/// A launcher's connection after its first frame, which nothing has checked yet.
///
/// The whole connection is kept, because the launcher's next message carries descriptors and is
/// read from the connection itself, not from a split half.
#[cfg(unix)]
pub struct PresentedAcp {
    peer: PeerIdentity,
    #[expect(
        dead_code,
        reason = "the admission of a launcher reads the connection for its descriptors"
    )]
    socket: tokio::net::UnixStream,
    wire: u32,
    release: Option<String>,
    hello: serde_json::Value,
}

#[cfg(unix)]
impl PresentedAcp {
    /// The build the launcher said it is: its wire version and its release, when it sent one.
    pub(crate) fn build(&self) -> (u32, Option<&str>) {
        (self.wire, self.release.as_deref())
    }

    /// What the launcher presented. Its members are not interpreted before the build is matched.
    pub(crate) const fn hello(&self) -> &serde_json::Value {
        &self.hello
    }
}

#[cfg(unix)]
impl std::fmt::Debug for PresentedAcp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PresentedAcp")
            .field("peer", &self.peer)
            .field("wire", &self.wire)
            .field("release", &self.release)
            .finish_non_exhaustive()
    }
}

/// A bridge that has said who it is and is waiting to be admitted.
pub struct PendingBridge {
    peer: PeerIdentity,
    reader: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
    writer: Box<dyn tokio::io::AsyncWrite + Unpin + Send>,
    hello: Hello,
    credential: Vec<u8>,
    held: Vec<u8>,
}

/// A bridge that passed every check against the launch it belongs to and has not been answered.
pub struct AuthenticatedBridge {
    surface: crate::broker::bridge::BridgeSurface,
    process: crate::broker::bridge::BridgeProcess,
    stream: crate::broker::bridge::BridgeStream,
    privacy: crate::broker::observation::PrivacyMark,
}

impl std::fmt::Debug for AuthenticatedBridge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AuthenticatedBridge")
            .field("surface", &self.surface)
            .finish_non_exhaustive()
    }
}

impl AuthenticatedBridge {
    /// Answers the bridge that it is admitted, and hands it over.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UpstreamUnavailable`] when the admission cannot be written.
    pub async fn admit(mut self) -> Result<crate::broker::bridge::AdmittedBridge> {
        self.stream
            .write_frame(&crate::broker::bridge::admission_frame(self.surface))
            .await?;
        Ok(crate::broker::bridge::AdmittedBridge {
            surface: self.surface,
            process: self.process,
            stream: self.stream,
            privacy: self.privacy,
        })
    }
}

impl std::fmt::Debug for PendingBridge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingBridge")
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

/// An invocation that has presented itself and is waiting for the backend's answer.
pub struct PresentedLaunch {
    /// Who the kernel says is on the other end.
    pub peer: PeerIdentity,
    /// The credential it presented, decoded.
    pub credential: Vec<u8>,
    /// What it presented.
    pub launch: LaunchHello,
    /// The connection, for the answer and what follows it.
    pub stream: crate::broker::bridge::BridgeStream,
}

impl std::fmt::Debug for PresentedLaunch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PresentedLaunch")
            .field("peer", &self.peer)
            .field("pid", &self.launch.pid)
            .field("executable", &self.launch.executable)
            .finish_non_exhaustive()
    }
}

/// The two halves of an accepted connection, whichever kind this platform bound.
type Halves = (
    Box<dyn tokio::io::AsyncRead + Unpin + Send>,
    Box<dyn tokio::io::AsyncWrite + Unpin + Send>,
);

/// Separates an accepted connection into the halves its owner reads and writes.
fn split_stream(stream: Stream) -> Halves {
    match stream {
        #[cfg(unix)]
        Stream::Socket(socket) => {
            let (reader, writer) = tokio::io::split(socket);
            (Box::new(reader), Box::new(writer))
        }
        #[cfg(windows)]
        Stream::Pipe(pipe) => {
            let (reader, writer) = tokio::io::split(pipe);
            (Box::new(reader), Box::new(writer))
        }
        #[cfg(windows)]
        Stream::Uds(socket) => {
            let (reader, writer) = tokio::io::split(socket);
            (Box::new(reader), Box::new(writer))
        }
    }
}

/// A bridge that said who it is, with the connection it came on.
fn opened_bridge(
    peer: PeerIdentity,
    (reader, writer): Halves,
    hello: Hello,
    credential: Vec<u8>,
    held: Vec<u8>,
) -> Opening {
    Opening::Bridge(PendingBridge {
        peer,
        reader,
        writer,
        hello,
        credential,
        held,
    })
}

/// Reads back from the operating system the process a hello presents.
///
/// The identity a bridge presents is read back rather than believed: a start value the operating
/// system does not report for that identifier is a process the bridge is not.
fn presented_process(hello: &Hello) -> Result<ProcessStartIdentity> {
    let presented_pid = u32::try_from(hello.pid).map_err(|_| {
        BrokerError::denied("this connection named no process this host could read")
    })?;
    let read = kr_ipc::identity::process_start_identity(presented_pid).map_err(|error| {
        BrokerError::denied(format!(
            "this connection named process {presented_pid}, which this host cannot read: {error}"
        ))
    })?;
    if read.start_value.get() != hello.start {
        return Err(BrokerError::denied(format!(
            "this connection says process {presented_pid} started at {} and the operating system \
             says {}",
            hello.start,
            read.start_value.get()
        )));
    }
    Ok(read)
}

/// Reads the hexadecimal credential a bridge presents.
fn decode_credential(text: &str) -> Result<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return Err(BrokerError::denied("a launch credential is hexadecimal"));
    }
    let mut bytes = Vec::with_capacity(text.len() / 2);
    for index in (0..text.len()).step_by(2) {
        let pair = text
            .get(index..index + 2)
            .ok_or_else(|| BrokerError::denied("a launch credential is hexadecimal"))?;
        bytes.push(
            u8::from_str_radix(pair, 16)
                .map_err(|_| BrokerError::denied("a launch credential is hexadecimal"))?,
        );
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first frame the forwarder of the release before this one writes, as it wrote it: that
    /// forwarder still reaches workers of this release, and a forwarder of this release reaches a
    /// worker of that one directly when it cannot hand over to that release's own forwarder, so the
    /// exchange has to read the same in both directions. This is the recorded frame, and a change
    /// to what the worker reads of a hello has to meet it. Its process, start value and credential
    /// are the recording's own, so the case holds what each has to be and not its value.
    #[test]
    fn the_hello_a_forwarder_of_the_release_before_wrote_is_read_as_it_always_was() {
        const RECORDED: &[u8] = include_bytes!("../../tests/fixtures/bridge-hello-0.78.json");

        let frame: FirstFrameWire = serde_json::from_slice(RECORDED.trim_ascii_end())
            .expect("the recorded hello is a first frame");
        let FirstFrameWire::Hello { kr_hello } = frame else {
            panic!("the recorded frame is a bridge's hello");
        };
        assert_eq!(kr_hello.session, None);
        assert!(kr_hello.headers.is_empty());
        assert_eq!(
            decode_credential(&kr_hello.credential)
                .expect("a credential")
                .len(),
            crate::broker::process::CREDENTIAL_BYTES
        );
        let bridge = kr_hello.bridge.expect("it declares its bridge");
        assert_eq!(bridge.application, "claude-code");
        assert_eq!(bridge.surface, crate::broker::bridge::BridgeSurface::Hook);
    }

    #[cfg(unix)]
    mod hook_privacy {
        use super::*;
        use crate::broker::bridge::{BridgeSurface, InstalledBridge};
        use crate::broker::process::{
            BrokerTransport, CREDENTIAL_BYTES, Credential, ManagedProcess, TransportHandle,
        };
        use kr_protocol::gateway::NativeFraming;
        use kr_protocol::ids::{EnvironmentId, LaunchProfileId, SessionId, StreamCursor};
        use kr_protocol::scalars::{Digest256, TimestampMs, Uuid};
        use tokio::io::AsyncWriteExt as _;

        // The parent process stands for the application. The gateway checks the real socket
        // peer, process ancestry, executable and launch credential before admitting this hook.
        fn gateway(directory: &std::path::Path) -> NativeGateway {
            let broker = Arc::new(
                Broker::open(
                    None,
                    SessionId::new(Uuid::from_bytes([1; 16])),
                    crate::persistence::JournalHealth::shared(),
                )
                .expect("broker"),
            );
            let parent =
                kr_ipc::identity::process_start_identity(std::os::unix::process::parent_id())
                    .expect("the application");
            let id = ApplicationInstanceId::new(Uuid::from_bytes([2; 16]));
            let process = ManagedProcess::new(
                id,
                parent.clone(),
                TransportHandle {
                    transport: BrokerTransport::PrivateSocket,
                    application_instance_id: id,
                    executable_digest: Digest256::from_bytes([3; 32]),
                    process: parent.clone(),
                },
                Credential::from_bytes([9; CREDENTIAL_BYTES]),
                TimestampMs::new(1),
            );
            broker
                .register_instance(
                    id,
                    kr_protocol::broker::IntegrationMode::NativeBridge,
                    None,
                    Some(process),
                )
                .expect("registered launch");
            let installed = InstalledBridge {
                plugin_id: PluginId::new("kalareach/claude-code").expect("plugin"),
                application: "claude-code".to_owned(),
                surfaces: [BridgeSurface::Hook].into_iter().collect(),
                forwarder: std::env::current_exe().expect("this hook"),
            };
            let launch = NativeLaunch {
                profile_id: LaunchProfileId::new("lp-1").expect("profile"),
                expected_process: Some(parent),
                application_instance_id: id,
                plugin_id: installed.plugin_id.clone(),
                installed_protocol_version: "1".to_owned(),
                framing: Framing::new(NativeFraming::JsonLines),
                site: EnvironmentId::new(Uuid::from_bytes([4; 16])),
                os_user: "agent-user".to_owned(),
            };
            NativeGateway::bind(broker, directory, launch)
                .expect("gateway")
                .with_bridge(installed)
                .expect("installed bridge")
        }

        #[derive(Clone, Copy)]
        enum Release {
            AcrossCycle,
            DuringRead,
            BeforeAuthentication,
            BeforeAdmission,
            BeforeObservation,
            BeforeRead,
        }

        async fn replay_after(release: Release) -> Vec<String> {
            use std::os::unix::fs::PermissionsExt as _;

            let directory = tempfile::tempdir().expect("launch directory");
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .expect("private directory");
            let gateway = gateway(directory.path());
            let lane = gateway.broker.observation();
            let me = kr_ipc::identity::current_process_start_identity().expect("hook identity");
            let hello = serde_json::json!({"kr_hello":{
                "credential": "09".repeat(CREDENTIAL_BYTES),
                "pid": me.pid.get(), "start": me.start_value.get(),
                "bridge": {"application":"claude-code", "surface":"hook"}
            }});
            let report =
                r#"{"kr_observation":{"event":"notification","thread":"a","text":"notice"}}"#;
            let frames = format!("{hello}\n{report}\n");
            let mut hook = tokio::net::UnixStream::connect(gateway.address().for_diagnostics())
                .await
                .expect("connected hook");
            let accepted = gateway.accept_next().await.expect("accepted hook");
            lane.set_private(!matches!(release, Release::AcrossCycle));
            let opening = gateway.open(accepted);
            tokio::pin!(opening);
            if matches!(release, Release::DuringRead) {
                assert!(futures_util::poll!(&mut opening).is_pending());
            }
            if matches!(release, Release::BeforeRead | Release::DuringRead) {
                lane.set_private(false);
            }
            hook.write_all(frames.as_bytes())
                .await
                .expect("both frames");
            let Opening::Bridge(pending) = opening.await.expect("hello") else {
                panic!("expected a bridge");
            };
            assert_eq!(
                pending.held,
                format!("{report}\n").as_bytes(),
                "buffered observation"
            );
            if matches!(release, Release::AcrossCycle) {
                lane.set_private(true);
            }
            if matches!(
                release,
                Release::BeforeAuthentication | Release::AcrossCycle
            ) {
                lane.set_private(false);
            }
            let authenticated = gateway
                .authenticate_bridge(
                    pending,
                    gateway.registration.get().expect("launch registration"),
                )
                .expect("authenticated hook");
            if matches!(release, Release::BeforeAdmission) {
                lane.set_private(false);
            }
            let admitted = authenticated.admit().await.expect("admitted hook");
            if matches!(release, Release::BeforeObservation) {
                lane.set_private(false);
            }
            let live = gateway.observe_hook(admitted).await.expect("applied hook");
            assert_eq!(live.observation.text.as_deref(), Some("notice"));
            assert_eq!(live.cursor, StreamCursor::new(1));
            gateway
                .broker
                .replay(
                    gateway.launch.application_instance_id,
                    None,
                    &crate::broker::semantic::GrantLowerBound {
                        from: StreamCursor::new(1),
                    },
                    kr_protocol::semantic::MAX_SEMANTIC_SNAPSHOT_BYTES,
                )
                .expect("history")
                .entries
                .into_iter()
                .map(|entry| entry.text)
                .collect()
        }

        async fn history(release: Release) -> Vec<String> {
            tokio::time::timeout(std::time::Duration::from_secs(10), replay_after(release))
                .await
                .expect("hook exchange completed")
        }

        #[tokio::test]
        async fn a_buffered_notification_keeps_the_mark_from_before_authentication() {
            assert!(
                history(Release::BeforeAuthentication).await.is_empty(),
                "buffered private notification entered history"
            );
        }

        #[tokio::test]
        async fn a_buffered_notification_cannot_cross_a_privacy_cycle() {
            assert!(
                history(Release::AcrossCycle).await.is_empty(),
                "stale notification entered history"
            );
        }

        #[tokio::test]
        async fn a_hook_keeps_the_mark_from_before_the_first_read() {
            assert!(
                history(Release::DuringRead).await.is_empty(),
                "notification marked after the first read"
            );
        }

        #[tokio::test]
        async fn admission_and_observation_preserve_the_mark_and_new_hooks_can_record() {
            assert!(
                history(Release::BeforeAdmission).await.is_empty(),
                "admission replaced the mark"
            );
            assert!(
                history(Release::BeforeObservation).await.is_empty(),
                "observation replaced the mark"
            );
            assert_eq!(history(Release::BeforeRead).await, ["notice"]);
        }
    }

    fn page(reset: bool, lost_through: Option<u64>) -> crate::broker::TransitionReplay {
        crate::broker::TransitionReplay {
            events: Vec::new(),
            cursor: crate::broker::ReplayCursor {
                generation: 1,
                sequence: 0,
            },
            reset,
            lost_through,
            more: false,
        }
    }

    #[test]
    fn a_loss_is_news_once_and_a_later_loss_is_news_again() {
        let mut reported = 0;
        assert!(!news_in(&page(false, None), &mut reported), "nothing lost");
        assert!(
            news_in(&page(false, Some(5)), &mut reported),
            "a first loss"
        );
        assert!(
            !news_in(&page(false, Some(5)), &mut reported),
            "the same loss on a later page or in a later recovery"
        );
        assert!(
            news_in(&page(false, Some(9)), &mut reported),
            "a loss that grew while the lock was given back, even inside one recovery"
        );
        assert!(!news_in(&page(false, Some(9)), &mut reported));
        assert!(
            news_in(&page(true, None), &mut reported),
            "a reset starts the stream again"
        );
        assert!(
            news_in(&page(false, Some(3)), &mut reported),
            "and a loss after it is measured in the new generation's positions"
        );
    }
}
