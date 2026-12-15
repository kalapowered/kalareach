//! The sessions a phone opens on a host it is paired with.
//!
//! A phone has no worker of its own to reach. A session of the host it is paired with is reached
//! over a connection to that host, opened for the one session under the one grant the screen runs
//! under: the device's pairing, or a share it holds. The host decides what that connection may do
//! and says when its grant has ended, and this module keeps the connections and tells the page.
//!
//! * The **main connection** ([`crate::connection`]) is opened for the host alone. It serves the
//!   host's own reads and no session's worker, and a share's end never reaches it.
//! * An **opened link** belongs to one session screen. The page chooses a single-use *opening*
//!   token when the screen mounts, opens the session with it, passes it with every command, and
//!   leaves with it. A command that names another token executes nowhere, so a command prepared
//!   under one share cannot run under the next. One link is held for each session, and a new
//!   opening replaces the one before it.
//! * An **ambient link** serves a command that comes from outside a session screen: the inbox, a
//!   kept answer, a draft's rebind. It is opened under the pairing and never under a share, shared
//!   by the calls for one session, and let go when idle.
//!
//! An opened link is watched. When the connection is lost without the grant having ended, the
//! watch reaches the host again as the same opening and tells the page. When the host says the
//! share has ended, the watch stops, and the link is not replaced by a connection under another
//! grant. Nothing here chooses a share: only the page, from a row the person opened, names one.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use kr_client::pairing::checkpoint::PairingId;
use kr_client::pairing::link::LinkError;
use kr_client::pairing::paired::PairedHost;
use kr_client::{ClientError, Session};
use kr_protocol::error::{ErrorCode, RetryCategory};
use kr_protocol::ids::{ActionId, EnvironmentId, GrantId, SessionEpoch, SessionId};
use kr_protocol::method::Method;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::Nullable;
use kr_protocol::session::{
    OpenedVia, SessionOpenParams, SessionOpenResult, SessionState, ShareEnd,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter as _};
use tokio::sync::Notify;

use crate::agent::Link;
use crate::connection::{Asked, HeldAs, NotReached, Unanswered, Unopened};
use crate::device::Device;
use crate::error::{CommandError, Result};

/// The event the backend publishes a change of an opened session's standing on.
pub const STANDING_EVENT: &str = "kr://standing";

/// The most opened links held at once, one for each session.
pub const OPENED_LIMIT: usize = 8;

/// The most ambient links held at once.
pub const AMBIENT_LIMIT: usize = 4;

/// How long an ambient link may sit idle before it is let go.
const AMBIENT_IDLE: Duration = Duration::from_secs(60);

/// The longest an opening token is.
const TOKEN_LIMIT: usize = 64;

/// How many tokens are remembered for each session, the oldest forgotten first. A token is a
/// correlation key and the page never reuses one, so a forgotten token grants nothing.
const SEEN_LIMIT: usize = 256;

/// How long reaching a host and having it open a session may take.
const OPEN_WITHIN: Duration = Duration::from_secs(20);

/// The longest wait after `failures` attempts in a row: the ceiling of the client library's
/// reconnect ladder (section 23) before its jitter. The recheck of a view that lost its connection
/// waits this long, because the views of one opening are counted by this code and not by a loop.
/// The ladder is built plainly: it is read for its ceiling, which a spread first wait leaves as it is.
fn pause(failures: u32) -> Duration {
    let mut ladder = kr_client::reconnect::ReconnectLoop::new();
    for _ in 0..failures.min(16) {
        ladder.disconnected();
    }
    ladder.ceiling()
}

/// What the page is told of an opened session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionStanding {
    /// The host opened the session under a grant, and these are the rights it decided the open
    /// with.
    Open {
        /// Whether the grant is the pairing or a share.
        via: &'static str,
        /// The grant the session runs under.
        grant_id: String,
        /// What the host lets this screen do, in the protocol's names.
        actions: Vec<ActionRight>,
        /// Whether the grant includes the session's live screen.
        includes_live_screen: bool,
        /// How far back the grant's history reaches, in UTC milliseconds, when it reaches back.
        history_from_ms: Option<u64>,
        /// When the grant is scheduled to end, in UTC milliseconds, when it ends.
        ends_at_ms: Option<u64>,
    },
    /// The share this screen runs under has ended.
    Ended {
        /// Why: `revoked` or `expired`.
        reason: &'static str,
    },
    /// The session has closed. What was read stays readable; nothing more can be sent.
    Closed,
    /// The host refused to open the session or to keep it open, in its own words.
    Refused {
        /// The host's code.
        code: ErrorCode,
        /// The host's sentence.
        message: String,
    },
    /// Contact with the session was lost without its grant having ended, and is being taken up
    /// again.
    Reconnecting {
        /// Why, in words a person reads.
        reason: String,
        /// Whether the reason is that no connection to the host was made for want of room: the
        /// host cannot take another from this computer for now, or this computer holds as many to
        /// it as it keeps. The screen says that reason, which names the cause and promises no time;
        /// for every other reason it says contact is lost.
        capacity: bool,
    },
    /// Another opening of the same session took this one's place, or this one was left before it
    /// finished opening.
    Superseded,
}

impl SessionStanding {
    fn accepts_shortcuts(&self) -> bool {
        matches!(self, Self::Open { includes_live_screen: true, actions, .. }
            if actions.contains(&ActionRight::TerminalInput))
    }

    /// The standing of an opening that waits because the try to open it did not give a link: the
    /// cause of the try, from where it was made. A refusal for want of room carries its words and
    /// says so; any other cause is contact lost.
    fn reconnecting(failure: &Unopened) -> Self {
        let (reason, capacity) = match failure {
            Unopened::Unreached(error) | Unopened::Refused(_, error) | Unopened::Unread(error) => {
                (error.message.clone(), false)
            }
            Unopened::NotAdmitted(words) => (words.to_string(), false),
            Unopened::HostFull => (crate::places::HOST_FULL.to_owned(), true),
            Unopened::BudgetFull => (crate::places::BUDGET_FULL.to_owned(), true),
        };
        Self::Reconnecting { reason, capacity }
    }
}

/// One change of an opened session's standing, as the page receives it.
#[derive(Clone, Debug, Serialize)]
pub struct StandingEvent {
    /// The order of this publication within this opening, starting at one.
    pub session_revision: u64,
    /// The session.
    pub session_id: String,
    /// The opening it belongs to. The page applies it only when this is the opening it holds.
    pub opening: String,
    /// The new standing.
    pub standing: SessionStanding,
}

/// Tells the page about a change of standing.
pub(crate) type Emitter = Arc<dyn Fn(StandingEvent) + Send + Sync>;

/// A count of the mutations in flight on a link, so a leave can wait for them to answer before it
/// closes the link under them.
#[derive(Debug, Default)]
pub(crate) struct Flight {
    count: AtomicUsize,
    idle: Notify,
}

/// A mutation in flight. It ends when it is dropped.
pub(crate) struct InFlight(Arc<Link>);

impl Flight {
    /// Counts one mutation as in flight on `link` until the guard is dropped.
    pub(crate) fn enter(link: &Arc<Link>) -> InFlight {
        link.flight.count.fetch_add(1, Ordering::SeqCst);
        InFlight(Arc::clone(link))
    }

    /// Resolves once nothing is in flight.
    async fn idle(&self) {
        loop {
            let waiting = self.idle.notified();
            tokio::pin!(waiting);
            waiting.as_mut().enable();
            if self.count.load(Ordering::SeqCst) == 0 {
                return;
            }
            waiting.await;
        }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if self.0.flight.count.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.flight.idle.notify_waiters();
        }
    }
}

/// What a host did with a request to open a session.
enum Opening {
    /// The session is open under the grant it names.
    Open(Arc<Link>, SessionStanding),
    /// The share has ended.
    Ended(ShareEnd),
}

/// How the watch of an opening starts.
enum Begin {
    /// The opening has a link, and the watch waits for its connection to end.
    Held(Arc<Link>),
    /// The opening has no link yet and the watch reaches the host.
    Reaching,
}

/// The host a phone opens sessions on, and what it opens them as.
#[derive(Clone)]
pub struct Dial {
    device: Arc<Device>,
    host: PairedHost,
}

impl Dial {
    /// A dial to `host` as `device`.
    #[must_use]
    pub fn new(device: Arc<Device>, host: PairedHost) -> Self {
        Self { device, host }
    }

    /// The host this dial reaches.
    pub(crate) fn host_device_id(&self) -> kr_protocol::ids::DeviceId {
        self.host.host_device_id
    }

    /// The pairing this dial is for.
    pub(crate) fn pairing(&self) -> PairingId {
        PairingId::of(&self.host)
    }

    /// Reaches the host on a connection of its own, as the device it paired as, and returns the
    /// connection's transport with nothing yet said on it.
    pub(crate) async fn transport(
        &self,
    ) -> std::result::Result<Arc<dyn kr_client::transport::ControlTransport>, Unopened> {
        let pairing = self.device.pairing();
        let identity = pairing.paired_identity_for(&self.host);
        tokio::time::timeout(
            OPEN_WITHIN,
            pairing
                .link
                .connect_paired_transport(&self.host.credentials(), &identity),
        )
        .await
        .map_err(|_| Unopened::unreached(NotReached::NoAnswerInTime))?
        .map_err(|error| match error {
            // A connection that could not be given the lease the host needs, or whose account left,
            // is waited out: the opening stands and its watch dials again, as for a host that did
            // not answer.
            LinkError::Membership(error, action) => {
                Unopened::of_stop(error, action, HeldAs::Waited)
            }
            other => Unopened::of_link(other),
        })
    }

    /// Reaches the host on a connection of its own and has it open `session_id` under `grant_id`.
    async fn open(
        &self,
        session_id: SessionId,
        grant_id: Option<GrantId>,
    ) -> std::result::Result<Opening, Unopened> {
        let transport = self.transport().await?;
        let session = Session::start(transport).map_err(|error| match Unanswered::of(error) {
            Ok(silence) => Unopened::unreached_by(silence),
            // A host's answer is the host's, wherever it comes.
            Err(answer) => Unopened::of_read(Asked::SessionOpen, ClientError::Host(answer)),
        })?;
        let opened = tokio::time::timeout(
            OPEN_WITHIN,
            session.read::<_, SessionOpenResult>(
                Method::SessionOpen,
                &SessionOpenParams {
                    session_id: Nullable::some(session_id),
                    grant_id: Nullable(grant_id),
                },
            ),
        )
        .await;
        let opened = match opened {
            Ok(Ok(opened)) => opened,
            Ok(Err(error)) => {
                let unopened = match Unanswered::of(error) {
                    // The host refused the connection, which the session tells from a refusal of
                    // this request, or it refused the request.
                    Err(refusal) => {
                        Unopened::of_connection(&session, &ClientError::Host(refusal.clone()))
                            .unwrap_or_else(|| {
                                Unopened::Refused(Asked::SessionOpen, CommandError::from(refusal))
                            })
                    }
                    // This device ended the connection, because the account left or the keeper
                    // holds no lease the host took, and says so.
                    Ok(silence) => match session.transport().ended_by_this_device() {
                        Some(end) => Unopened::of_stop(end.error, end.action, HeldAs::Waited),
                        None => Unopened::unreached_by(silence),
                    },
                };
                session.close();
                return Err(unopened);
            }
            Err(_) => {
                session.close();
                return Err(Unopened::unreached(NotReached::SessionNotOpenedInTime));
            }
        };
        match opened {
            SessionOpenResult::Ended { reason } => {
                session.close();
                Ok(Opening::Ended(reason))
            }
            SessionOpenResult::InForce {
                session: ref summary,
                environment_id,
                grant_id,
                via,
                ..
            } => {
                let standing = standing_of(&opened);
                let Some(summary) = summary.0.clone() else {
                    session.close();
                    return Err(Unopened::unreached(NotReached::NoSessionOpened));
                };
                let link = Arc::new(Link::paired(
                    session,
                    environment_id,
                    summary.session_id,
                    summary.session_epoch,
                    (via == OpenedVia::Share).then_some(grant_id),
                ));
                Ok(Opening::Open(link, standing))
            }
        }
    }
}

/// What the host's answer to `session.open` says of the opening: the rights it decided the open
/// with, that the share has ended, or that the session has closed. The one reading of the answer,
/// for the open that makes a link and the question asked again on one that stands.
fn standing_of(opened: &SessionOpenResult) -> SessionStanding {
    match opened {
        SessionOpenResult::Ended { reason } => SessionStanding::Ended {
            reason: end_reason(*reason),
        },
        SessionOpenResult::InForce {
            session,
            via,
            grant_id,
            actions,
            includes_live_screen,
            history_from_ms,
            ends_at_ms,
            ..
        } => {
            if session
                .0
                .as_ref()
                .is_some_and(|summary| summary.state == SessionState::Closed)
            {
                return SessionStanding::Closed;
            }
            SessionStanding::Open {
                via: match via {
                    OpenedVia::Pairing => "pairing",
                    OpenedVia::Share => "share",
                },
                grant_id: grant_id.to_string(),
                actions: actions.iter().copied().collect(),
                includes_live_screen: *includes_live_screen,
                history_from_ms: history_from_ms.0.map(|at| at.get()),
                ends_at_ms: ends_at_ms.0.map(|at| at.get()),
            }
        }
    }
}

/// Whether a link's connection is still up.
async fn live(link: &Link) -> bool {
    tokio::time::timeout(Duration::ZERO, link.session.closed())
        .await
        .is_err()
}

/// A link for one call, and the claim that keeps an ambient link from being let go under it.
pub(crate) struct Leased {
    link: Arc<Link>,
    _busy: Option<Busy>,
    /// Counts the call as in flight on an opened link from the moment the link is taken, so a
    /// leave that follows waits for it and a leave that came first has already refused the call.
    _flight: Option<InFlight>,
}

impl Leased {
    /// A lease on a link nothing else can let go: a local link, or an opened one.
    #[must_use]
    pub(crate) fn of(link: Arc<Link>) -> Self {
        Self {
            link,
            _busy: None,
            _flight: None,
        }
    }

    /// The link.
    #[must_use]
    pub(crate) fn link(&self) -> &Arc<Link> {
        &self.link
    }
}

impl std::ops::Deref for Leased {
    type Target = Link;

    fn deref(&self) -> &Link {
        &self.link
    }
}

/// An ambient link's claim: it is busy while any call holds one.
struct Busy {
    busy: Arc<AtomicUsize>,
    freed: Arc<Notify>,
}

impl Drop for Busy {
    fn drop(&mut self) {
        if self.busy.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.freed.notify_waiters();
        }
    }
}

type Slot = Arc<tokio::sync::Mutex<Option<Arc<Link>>>>;

/// The link an ambient entry holds, readable without waiting for the slot a call may hold across
/// its open: a host change closes it through this.
type Held = Arc<Mutex<Option<Arc<Link>>>>;

struct AmbientEntry {
    session_id: SessionId,
    slot: Slot,
    held: Held,
    busy: Arc<AtomicUsize>,
    last_used: Instant,
}

impl AmbientEntry {
    /// Lets the entry's link go, whether or not a call holds the slot.
    fn close(&self) {
        if let Some(link) = self
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            link.session.close();
        }
        close_slot(&self.slot);
    }
}

/// The opening a session's screen holds now, and the number of the call that chose it.
#[derive(Clone, Debug)]
struct Current {
    opening: String,
    attempt: u64,
    /// Told when another opening takes this one's place or the screen is left, so that a dial that
    /// is still under way stops, and gives its place on the host back, rather than finishing for
    /// nothing.
    superseded: Arc<Notify>,
}

/// One session's opened link.
struct Opened {
    shortcuts: crate::launch::contact::Opening,
    opening: String,
    /// The pairing the opening was made for: a command is admitted to the link only under this
    /// pairing, whatever the host in use is by then.
    pairing: PairingId,
    /// The link, or nothing while the host could not be reached for the first time and the watch
    /// is probing.
    link: Option<Arc<Link>>,
    standing: SessionStanding,
    watch: Option<tauri::async_runtime::JoinHandle<()>>,
    /// What closes the raw terminal views opened under this opening, each on a connection of its
    /// own, when the opening ends.
    views: Vec<Box<dyn FnOnce() + Send>>,
    /// How many views of this opening lost their connection since one last drew a screen, so that a
    /// view that cannot hold a connection is not opened again at the speed of the network.
    losses: u32,
}

/// An opening that was admitted and not yet dialled.
pub struct Admitted {
    attempt: u64,
    superseded: Arc<Notify>,
}

#[derive(Default)]
struct Inner {
    attempts: u64,
    current: BTreeMap<SessionId, Current>,
    opened: BTreeMap<SessionId, Opened>,
    seen: BTreeMap<SessionId, VecDeque<String>>,
    ambient: Vec<AmbientEntry>,
}

/// The links this application holds to a paired host's sessions.
#[derive(Default)]
pub struct PairedLinks {
    inner: Mutex<Inner>,
    freed: Arc<Notify>,
    /// How many times the host has changed. An ambient open that began under an earlier host
    /// serves nothing.
    generation: std::sync::atomic::AtomicU64,
    /// How many times a view that lost its connection has had the host asked again.
    rechecks: AtomicUsize,
}

impl std::fmt::Debug for PairedLinks {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PairedLinks")
            .finish_non_exhaustive()
    }
}

/// Whether a token is one the page may choose: letters, digits and dashes, and not long.
fn well_formed(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= TOKEN_LIMIT
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Whether a refusal says the host is only unable to answer now, so that asking again may be
/// answered differently: the protocol's own transient category, and a clock the host does not
/// trust yet, which it trusts again later.
pub(crate) fn transient(code: ErrorCode) -> bool {
    code.retry_category() == RetryCategory::Transient || code == ErrorCode::ClockUntrusted
}

impl PairedLinks {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many times the host in use has changed. A call reads it before it reads the host, and
    /// hands its link over only while it has not moved.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Leaves every opening: the page that made them is gone, and it will make its own again with
    /// tokens of its own. What is in flight on each link answers first.
    pub fn leave_all(&self) {
        let (current, opened) = {
            let mut inner = self.lock();
            (std::mem::take(&mut inner.current), {
                for held in inner.opened.values() {
                    held.shortcuts.set(false, false);
                }
                std::mem::take(&mut inner.opened)
            })
        };
        // A dial still under way for an opening that was left stops, as it does when one opening
        // replaces another, and what it held of the host's places goes back.
        for (_, current) in current {
            current.superseded.notify_one();
        }
        for (_, opened) in opened {
            opened.end();
        }
    }

    /// How many sessions have an opened link.
    #[must_use]
    pub fn opened(&self) -> usize {
        self.lock().opened.len()
    }

    /// How many ambient links are held.
    #[must_use]
    pub fn ambient(&self) -> usize {
        self.lock().ambient.len()
    }

    /// Lets every link go and forgets every token: the host has changed.
    pub fn close_all(&self) {
        let (current, opened, ambient) = {
            let mut inner = self.lock();
            // Moved on under the lock an ambient call hands its link over under, so a link is
            // either handed over before this and closed below, or sees the change and closes itself.
            self.generation.fetch_add(1, Ordering::SeqCst);
            let current = std::mem::take(&mut inner.current);
            inner.seen.clear();
            (
                current,
                {
                    for held in inner.opened.values() {
                        held.shortcuts.set(false, false);
                    }
                    std::mem::take(&mut inner.opened)
                },
                std::mem::take(&mut inner.ambient),
            )
        };
        // A dial still under way for an opening is stopped, and gives its places back.
        for (_, current) in current {
            current.superseded.notify_one();
        }
        for (_, opened) in opened {
            opened.end_now();
        }
        for entry in ambient {
            entry.close();
        }
        self.freed.notify_waiters();
    }

    /// Admits an opening of `session_id`: the opening is the session's current one from the moment
    /// this returns, the session's earlier opening, if any, is over then, whatever becomes of this
    /// one, and a place among the eight is held for it until it is left. The dial follows, in
    /// [`Self::open`].
    ///
    /// # Errors
    ///
    /// Returns a token the page may not use, and a ninth opened session.
    pub fn admit(&self, session_id: SessionId, opening: &str) -> Result<Admitted> {
        if !well_formed(opening) {
            return Err(CommandError::invalid(
                "an opening is up to 64 letters, digits and dashes",
            ));
        }
        let mut inner = self.lock();
        let seen = inner.seen.entry(session_id).or_default();
        if seen.iter().any(|seen| seen == opening) {
            return Err(CommandError::invalid(
                "that opening has been used; open the session again with a new one",
            ));
        }
        if seen.len() >= SEEN_LIMIT {
            seen.pop_front();
        }
        seen.push_back(opening.to_owned());
        // A place is held from the call, not from the link: nine opens made together are
        // refused at the ninth whichever has answered.
        if !inner.current.contains_key(&session_id) && inner.current.len() >= OPENED_LIMIT {
            return Err(CommandError::unavailable(
                "too many sessions are open; leave one first",
            ));
        }
        inner.attempts += 1;
        let attempt = inner.attempts;
        let superseded = Arc::new(Notify::new());
        // The dial of the opening this one replaces is stopped, not left to finish.
        if let Some(earlier) = inner.current.insert(
            session_id,
            Current {
                opening: opening.to_owned(),
                attempt,
                superseded: Arc::clone(&superseded),
            },
        ) {
            earlier.superseded.notify_one();
        }
        let replaced = inner.opened.remove(&session_id);
        if let Some(old) = &replaced {
            old.shortcuts.set(false, false);
        }
        drop(inner);
        // The earlier opening is over now: its commands are refused, its watch stops and its link
        // and views close, before the caller lets go of the choice gate.
        if let Some(old) = replaced {
            old.end_now();
        }
        Ok(Admitted {
            attempt,
            superseded,
        })
    }

    /// Opens `session_id` under `grant_id` (the pairing when none), as the opening `admitted` made
    /// the session's current one.
    ///
    /// A host that cannot be reached, or cannot answer now, does not fail the open: the opening
    /// stands as `reconnecting` and its watch reaches the host as soon as it can.
    ///
    /// # Errors
    ///
    /// Returns the host's refusal.
    pub async fn open(
        self: &Arc<Self>,
        dial: &Dial,
        emit: Emitter,
        session_id: SessionId,
        grant_id: Option<GrantId>,
        opening: &str,
        admitted: Admitted,
    ) -> Result<SessionStanding> {
        let Admitted {
            attempt,
            superseded,
        } = admitted;
        // A dial that another opening or a leave has made no longer wanted stops here, and what it
        // held of the host's places goes back with it.
        // The branches are polled in the order written: an opening that was let go before its dial
        // is first polled answers `Superseded` and asks for no connection.
        let reached = tokio::select! {
            biased;
            () = superseded.notified() => return Ok(SessionStanding::Superseded),
            reached = dial.open(session_id, grant_id) => reached,
        };
        let mut inner = self.lock();
        let still_mine = inner
            .current
            .get(&session_id)
            .is_some_and(|current| current.opening == opening && current.attempt == attempt);
        let opening_made = match reached {
            Ok(made) => made,
            Err(failure) => {
                if !still_mine {
                    return Ok(SessionStanding::Superseded);
                }
                // A cause that is not for now is the host's decision about this opening, and ends
                // it with its words: a refusal at the handshake, or of the request that opens the
                // session. A connection that the host refused at its admission is as good as lost
                // (a revocation that lands between this device's handshake and its admission, or a
                // daemon that has stopped while its listener still accepts), as is a host that was
                // not reached or has no room for this computer's connection: the opening stands.
                if !failure.for_now() {
                    inner.current.remove(&session_id);
                    return Err(failure.into_error());
                }
                // The opening stands, and its watch reaches the host again as the same opening.
                let standing = SessionStanding::reconnecting(&failure);
                let watch = tauri::async_runtime::spawn(Arc::clone(self).keep(
                    dial.clone(),
                    emit,
                    session_id,
                    grant_id,
                    opening.to_owned(),
                    Begin::Reaching,
                ));
                inner.opened.insert(
                    session_id,
                    Opened {
                        shortcuts: crate::launch::contact::Opening::new(
                            standing.accepts_shortcuts(),
                        ),
                        opening: opening.to_owned(),
                        pairing: dial.pairing(),
                        link: None,
                        standing: standing.clone(),
                        watch: Some(watch),
                        views: Vec::new(),
                        losses: 0,
                    },
                );
                return Ok(standing);
            }
        };
        if !still_mine {
            // Another opening took this one's place, or the screen was left before the host
            // answered. What was made is closed and installs nothing.
            if let Opening::Open(link, _) = opening_made {
                link.session.close();
            }
            return Ok(SessionStanding::Superseded);
        }
        match opening_made {
            Opening::Ended(reason) => {
                inner.current.remove(&session_id);
                Ok(SessionStanding::Ended {
                    reason: end_reason(reason),
                })
            }
            Opening::Open(link, standing) => {
                let watch = matches!(standing, SessionStanding::Open { .. }).then(|| {
                    tauri::async_runtime::spawn(Arc::clone(self).keep(
                        dial.clone(),
                        emit,
                        session_id,
                        grant_id,
                        opening.to_owned(),
                        Begin::Held(Arc::clone(&link)),
                    ))
                });
                inner.opened.insert(
                    session_id,
                    Opened {
                        shortcuts: crate::launch::contact::Opening::new(
                            standing.accepts_shortcuts(),
                        ),
                        opening: opening.to_owned(),
                        pairing: dial.pairing(),
                        link: Some(link),
                        standing: standing.clone(),
                        watch,
                        views: Vec::new(),
                        losses: 0,
                    },
                );
                Ok(standing)
            }
        }
    }

    /// Leaves an opening: stops its watch, refuses its commands from now on, and closes its link
    /// once the mutations in flight on it have answered.
    ///
    /// A leave that arrives before its open marks the token used, so the open that follows
    /// installs no link nobody closes: two calls from the page are not delivered in order.
    pub fn leave(&self, session_id: SessionId, opening: &str) {
        let mut inner = self.lock();
        let current = inner
            .current
            .get(&session_id)
            .is_some_and(|current| current.opening == opening);
        if current && let Some(earlier) = inner.current.remove(&session_id) {
            earlier.superseded.notify_one();
        }
        let held = inner
            .opened
            .get(&session_id)
            .is_some_and(|held| held.opening == opening);
        if held && let Some(old) = inner.opened.remove(&session_id) {
            old.shortcuts.set(false, false);
            drop(inner);
            old.end();
            return;
        }
        if !current && well_formed(opening) {
            let seen = inner.seen.entry(session_id).or_default();
            if !seen.iter().any(|seen| seen == opening) {
                if seen.len() >= SEEN_LIMIT {
                    seen.pop_front();
                }
                seen.push_back(opening.to_owned());
            }
        }
    }

    /// Identifies one live opening without retaining the session after the person leaves.
    pub(crate) fn setup_opening(
        &self,
        environment: EnvironmentId,
        session: SessionId,
        opening: &str,
        grant: GrantId,
        pairing: &PairingId,
    ) -> Option<std::sync::Weak<Link>> {
        let inner = self.lock();
        let held = inner.opened.get(&session)?;
        let SessionStanding::Open {
            via: "pairing",
            grant_id,
            ends_at_ms,
            actions,
            ..
        } = &held.standing
        else {
            return None;
        };
        let link = held.link.as_ref()?;
        (held.opening == opening
            && link.ids.environment_id == environment
            && link.ids.session_id == session
            && held.pairing == *pairing
            && grant_id == &grant.to_string()
            && actions.contains(&ActionRight::HostManage)
            && ends_at_ms.is_none_or(|end| end > kr_ipc::now_ms().get())
            && link.grant_id.is_none()
            && link.session.can_write())
        .then(|| Arc::downgrade(link))
    }

    /// The link of the opening a command names, for a command that goes to the pairing `pairing`,
    /// or the words for why there is none. A link is admitted and reused only for the pairing that
    /// it was opened for.
    ///
    /// # Errors
    ///
    /// Refuses a token that is not the session's current opening, an opening that was made for
    /// another pairing, and says why a current one has no link to use now.
    pub(crate) fn opened_link(
        &self,
        session_id: SessionId,
        opening: &str,
        pairing: &PairingId,
    ) -> Result<Leased> {
        self.link_of(session_id, opening, Some(pairing))
    }

    /// The link of the opening a call names, as the opening holds it, with no check of the pairing:
    /// for a read of the opening itself and not for a command that goes to a host.
    ///
    /// # Errors
    ///
    /// As [`Self::opened_link`], but for the pairing.
    fn held_link(&self, session_id: SessionId, opening: &str) -> Result<Leased> {
        self.link_of(session_id, opening, None)
    }

    /// The link of an opening, under one hold of the lock that a host change closes the links
    /// under: the opening is the session's current one, and, where `pairing` names one, it was made
    /// for that pairing.
    fn link_of(
        &self,
        session_id: SessionId,
        opening: &str,
        pairing: Option<&PairingId>,
    ) -> Result<Leased> {
        let inner = self.lock();
        let Some(held) = inner
            .opened
            .get(&session_id)
            .filter(|held| held.opening == opening)
        else {
            return Err(CommandError::stated(
                ErrorCode::StaleSession,
                "This screen was replaced by another opening of the session. Go back and open it \
                 again.",
            ));
        };
        if pairing.is_some_and(|pairing| held.pairing != *pairing) {
            return Err(CommandError::unavailable(
                "The host in use changed while this was being asked.",
            ));
        }
        let reaching = || {
            CommandError::unavailable(
                "Contact with this session was lost. It is being reached again.",
            )
        };
        match &held.standing {
            SessionStanding::Open { .. } | SessionStanding::Closed => held
                .link
                .as_ref()
                .map(|link| Leased {
                    link: Arc::clone(link),
                    _busy: None,
                    // Taken under the same lock the leave takes the link out under.
                    _flight: Some(Flight::enter(link)),
                })
                .ok_or_else(reaching),
            SessionStanding::Reconnecting { .. } => Err(reaching()),
            SessionStanding::Ended { .. } => Err(CommandError::stated(
                ErrorCode::PermissionDenied,
                "This share has ended.",
            )),
            SessionStanding::Refused { code, message } => {
                Err(CommandError::stated(*code, message.clone()))
            }
            SessionStanding::Superseded => Err(CommandError::stated(
                ErrorCode::StaleSession,
                "This screen was replaced by another opening of the session.",
            )),
        }
    }

    /// The link a command that comes from outside a session screen uses: the opened link when it
    /// runs under the pairing, else an ambient link, opened under the pairing on demand.
    ///
    /// Only an idle ambient link is let go to make room, and a call waits for a place when all
    /// are busy.
    ///
    /// # Errors
    ///
    /// Returns the host's refusal, `UNKNOWN_SESSION` among it, or why it could not be reached.
    pub(crate) async fn ambient_link(
        &self,
        dial: &Dial,
        session_id: SessionId,
        generation: u64,
    ) -> Result<Leased> {
        {
            let inner = self.lock();
            if let Some(held) = inner.opened.get(&session_id)
                && held.pairing == dial.pairing()
                && matches!(&held.standing, SessionStanding::Open { via: "pairing", .. })
                && let Some(link) = &held.link
                && link.grant_id.is_none()
            {
                return Ok(Leased::of(Arc::clone(link)));
            }
        }
        let host_changed =
            || CommandError::unavailable("The host in use changed while this was being asked.");
        loop {
            let freed = self.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            if self.generation.load(Ordering::SeqCst) != generation {
                return Err(host_changed());
            }
            let pick = {
                let mut inner = self.lock();
                let now = Instant::now();
                if let Some(entry) = inner
                    .ambient
                    .iter_mut()
                    .find(|entry| entry.session_id == session_id)
                {
                    entry.busy.fetch_add(1, Ordering::SeqCst);
                    entry.last_used = now;
                    Some((
                        Arc::clone(&entry.slot),
                        Arc::clone(&entry.held),
                        Arc::clone(&entry.busy),
                    ))
                } else {
                    // Links idle past their time go first, then the longest idle when a place is
                    // wanted. A busy link is never let go.
                    let (idle, held): (Vec<_>, Vec<_>) = std::mem::take(&mut inner.ambient)
                        .into_iter()
                        .partition(|entry| {
                            entry.busy.load(Ordering::SeqCst) == 0
                                && now.duration_since(entry.last_used) >= AMBIENT_IDLE
                        });
                    inner.ambient = held;
                    for entry in idle {
                        entry.close();
                    }
                    if inner.ambient.len() >= AMBIENT_LIMIT {
                        let oldest = inner
                            .ambient
                            .iter()
                            .enumerate()
                            .filter(|(_, entry)| entry.busy.load(Ordering::SeqCst) == 0)
                            .min_by_key(|(_, entry)| entry.last_used)
                            .map(|(index, _)| index);
                        if let Some(index) = oldest {
                            let gone = inner.ambient.remove(index);
                            gone.close();
                        }
                    }
                    if inner.ambient.len() < AMBIENT_LIMIT {
                        let entry = AmbientEntry {
                            session_id,
                            slot: Slot::default(),
                            held: Held::default(),
                            busy: Arc::new(AtomicUsize::new(1)),
                            last_used: now,
                        };
                        let picked = (
                            Arc::clone(&entry.slot),
                            Arc::clone(&entry.held),
                            Arc::clone(&entry.busy),
                        );
                        inner.ambient.push(entry);
                        Some(picked)
                    } else {
                        None
                    }
                }
            };
            let Some((slot, mirror, busy)) = pick else {
                freed.await;
                continue;
            };
            let claim = Busy {
                busy,
                freed: Arc::clone(&self.freed),
            };
            let mut held = slot.lock().await;
            if self.generation.load(Ordering::SeqCst) != generation {
                return Err(host_changed());
            }
            if let Some(link) = held.as_ref()
                && live(link).await
            {
                self.hand_over(generation, &mirror, link)?;
                return Ok(Leased {
                    link: Arc::clone(link),
                    _busy: Some(claim),
                    _flight: None,
                });
            }
            let opened = dial.open(session_id, None).await;
            let link = match opened {
                Ok(Opening::Open(link, _)) => link,
                Ok(Opening::Ended(_)) => {
                    return Err(CommandError::stated(
                        ErrorCode::PermissionDenied,
                        "This session is not open to this device.",
                    ));
                }
                Err(failure) => return Err(failure.into_error()),
            };
            // A host that changed while this was asked is not the host this was asked of: the
            // link is handed over, or closed, under the lock a host change moves the generation
            // under.
            self.hand_over(generation, &mirror, &link)?;
            *held = Some(Arc::clone(&link));
            return Ok(Leased {
                link,
                _busy: Some(claim),
                _flight: None,
            });
        }
    }

    /// The live link of `session_id` that holds `action_id` in its book of actions not yet settled:
    /// the link the action was answered on, for as long as that link lives.
    ///
    /// A screen that opens after an action was sent gets a link of its own and leaves the link the
    /// action went on where it was, so the call that reads the action's receipt or lets it go finds
    /// the link by the action. None when no live link of the session holds it, because the link it
    /// went on has ended or the action is not on any book, and the call then takes the link every
    /// call that names no opening takes.
    pub(crate) async fn answering_link(
        &self,
        session_id: SessionId,
        action_id: ActionId,
    ) -> Option<Leased> {
        let candidates: Vec<Leased> = {
            let inner = self.lock();
            let opened = inner
                .opened
                .get(&session_id)
                .filter(|held| {
                    matches!(
                        held.standing,
                        SessionStanding::Open { .. } | SessionStanding::Closed
                    )
                })
                .and_then(|held| held.link.as_ref())
                .map(|link| Leased {
                    link: Arc::clone(link),
                    _busy: None,
                    // Taken under the same lock the leave takes the link out under.
                    _flight: Some(Flight::enter(link)),
                });
            let ambient = inner
                .ambient
                .iter()
                .filter(|entry| entry.session_id == session_id)
                .filter_map(|entry| {
                    let link = entry
                        .held
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone()?;
                    entry.busy.fetch_add(1, Ordering::SeqCst);
                    Some(Leased {
                        link,
                        _busy: Some(Busy {
                            busy: Arc::clone(&entry.busy),
                            freed: Arc::clone(&self.freed),
                        }),
                        _flight: None,
                    })
                });
            opened.into_iter().chain(ambient).collect()
        };
        for candidate in candidates {
            if live(&candidate).await
                && candidate
                    .session
                    .submitted_actions()
                    .await
                    .iter()
                    .any(|held| held.action_id == action_id)
            {
                return Some(candidate);
            }
        }
        None
    }

    /// The actions the ambient link of a session keeps on its book, or none when the session holds
    /// no ambient link. For a test of what the link's book keeps.
    #[doc(hidden)]
    pub async fn ambient_book(&self, session_id: SessionId) -> Option<Vec<ActionId>> {
        let link = self
            .lock()
            .ambient
            .iter()
            .find(|entry| entry.session_id == session_id)
            .and_then(|entry| {
                entry
                    .held
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            })?;
        let book = link.session.submitted_actions().await;
        Some(book.into_iter().map(|held| held.action_id).collect())
    }

    /// Capture the exact opening and link used by this read or terminal.
    pub(crate) fn shortcut_contact(
        &self,
        session: SessionId,
        opening: &str,
        link: &Arc<Link>,
        host: tokio::sync::watch::Receiver<crate::launch::contact::Host>,
    ) -> Option<crate::launch::contact::Contact> {
        let inner = self.lock();
        let held = inner.opened.get(&session)?;
        (held.opening == opening && Arc::ptr_eq(held.link.as_ref()?, link)).then(|| {
            held.shortcuts
                .observe(host, held.pairing, link.grant_id.is_some())
        })
    }

    pub(crate) fn terminal_opening(
        &self,
        session: SessionId,
        opening: &str,
        owner: &crate::contact::ContactOwner,
    ) -> Result<(Option<GrantId>, crate::launch::contact::Contact)> {
        let link = self.held_link(session, opening)?;
        let contact = self
            .shortcut_contact(session, opening, link.link(), owner.shortcuts())
            .ok_or_else(|| CommandError::unavailable("The session connection changed."))?;
        Ok((link.grant_id, contact))
    }

    /// Ties a raw terminal view to an opening: `close` runs when the opening is left, replaced or
    /// ends. Returns `close` back when the opening is no longer the session's, so the caller ends
    /// the view itself.
    pub(crate) fn attach_view(
        &self,
        session_id: SessionId,
        opening: &str,
        close: Box<dyn FnOnce() + Send>,
    ) -> std::result::Result<(), Box<dyn FnOnce() + Send>> {
        let mut inner = self.lock();
        match inner
            .opened
            .get_mut(&session_id)
            .filter(|held| held.opening == opening)
        {
            Some(held) => {
                held.views.push(close);
                Ok(())
            }
            None => Err(close),
        }
    }

    /// Asks the host again, on the opening's live link, what it allows, and tells the page: a view
    /// on a connection of its own ended while the link did not, so the host's answer says whether
    /// the share still stands. An answer that it does is `open`, which the page opens a view again
    /// on; the host ending the share is `ended`.
    ///
    /// A host that cannot answer now, or an answer that is late, is asked again after a pause while
    /// the link lives and the opening stands: a prompt in flight on the link is answered first, and
    /// the host answers one request at a time. When the link goes, its watch takes over.
    pub async fn recheck(self: &Arc<Self>, emit: &Emitter, session_id: SessionId, opening: &str) {
        // Paced by the views of this opening that lost their connections without drawing: the
        // first is asked about after the shortest pause, and each one after waits longer, so a view
        // that cannot hold a connection is not opened again as fast as the network goes.
        let losses = self.note_loss(session_id, opening);
        tokio::time::sleep(pause(losses.saturating_sub(1))).await;
        let mut failures: u32 = 0;
        let mut refused: Option<ErrorCode> = None;
        loop {
            let held = {
                let inner = self.lock();
                inner
                    .opened
                    .get(&session_id)
                    .filter(|held| held.opening == opening)
                    .and_then(|held| held.link.clone())
            };
            let Some(link) = held else {
                return;
            };
            if !live(&link).await {
                // The link is gone too, and its watch is already reaching the host again.
                return;
            }
            let asked = tokio::time::timeout(
                OPEN_WITHIN,
                link.session.read::<_, SessionOpenResult>(
                    Method::SessionOpen,
                    &SessionOpenParams {
                        session_id: Nullable::some(session_id),
                        grant_id: Nullable(link.grant_id),
                    },
                ),
            )
            .await;
            let standing = match asked {
                Ok(Ok(opened)) => standing_of(&opened),
                Ok(Err(ClientError::Host(refusal))) if !transient(refusal.code) => {
                    // A refusal is told only once a second ask agrees: a revocation or an expiry
                    // landing between the host's two reads reads as a refusal once, and the typed
                    // answer is what the watch learns when the link closes.
                    if refused != Some(refusal.code) {
                        refused = Some(refusal.code);
                        tokio::time::sleep(pause(0)).await;
                        continue;
                    }
                    SessionStanding::Refused {
                        code: refusal.code,
                        message: refusal.message,
                    }
                }
                // The host could not answer now, or the answer was late.
                _ => {
                    tokio::time::sleep(pause(failures)).await;
                    failures = failures.saturating_add(1);
                    continue;
                }
            };
            self.tell_standing_on(emit, session_id, opening, &link, standing);
            return;
        }
    }

    /// Notes that a view of the opening lost its connection, and answers how many have since one
    /// last drew a screen.
    fn note_loss(&self, session_id: SessionId, opening: &str) -> u32 {
        let mut inner = self.lock();
        match inner
            .opened
            .get_mut(&session_id)
            .filter(|held| held.opening == opening)
        {
            Some(held) => {
                held.losses = held.losses.saturating_add(1);
                held.losses
            }
            None => 0,
        }
    }

    /// Notes that a view of the opening drew a screen: its connection held.
    pub fn drew(&self, session_id: SessionId, opening: &str) {
        if let Some(held) = self
            .lock()
            .opened
            .get_mut(&session_id)
            .filter(|held| held.opening == opening)
        {
            held.losses = 0;
        }
    }

    /// Notes, at once and where the view's end is known, that the host is to be asked again for a
    /// view that lost its connection. A test reads how many.
    pub fn note_recheck(&self) {
        self.rechecks.fetch_add(1, Ordering::SeqCst);
    }

    /// How many views that lost their connection have had the host asked again.
    #[must_use]
    pub fn rechecks(&self) -> usize {
        self.rechecks.load(Ordering::SeqCst)
    }

    /// How many actions the opened link of a session keeps on its book, or none when the opening
    /// holds no link: the sends not yet settled, and the sends the host refused for now, which the
    /// book marks and a reconnect does not ask about. For a test of what the link's book keeps.
    #[doc(hidden)]
    pub async fn unresolved(&self, session_id: SessionId, opening: &str) -> Option<usize> {
        let link = self.held_link(session_id, opening).ok()?;
        Some(link.session.submitted_actions().await.len())
    }

    /// Ends the connection of a session's opened link as a lost network would, leaving the opening
    /// in place, so that its watch reaches the host again. For a test of that recovery.
    #[doc(hidden)]
    pub fn lose_connection(&self, session_id: SessionId) {
        let link = self
            .lock()
            .opened
            .get(&session_id)
            .and_then(|held| held.link.clone());
        if let Some(link) = link {
            link.session.close();
        }
    }

    /// Hands `link` to a call that began under `generation`, and records it where a host change
    /// finds it, or closes it when the host has changed since.
    fn hand_over(&self, generation: u64, mirror: &Held, link: &Arc<Link>) -> Result<()> {
        let _inner = self.lock();
        if self.generation.load(Ordering::SeqCst) != generation {
            link.session.close();
            return Err(CommandError::unavailable(
                "The host in use changed while this was being asked.",
            ));
        }
        *mirror.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(link));
        Ok(())
    }

    /// Every link held for `session_id` now: the one its current opening holds, which acts under a
    /// share or under the pairing, and its ambient link. None is opened for the asking.
    ///
    /// Sends of one answer are made on whichever of these the call that made them used, so the
    /// books that hold them are all of these.
    pub(crate) fn held_for(&self, session_id: SessionId) -> Vec<Arc<Link>> {
        let inner = self.lock();
        let opened = inner
            .opened
            .get(&session_id)
            .and_then(|held| held.link.clone());
        let ambient = inner
            .ambient
            .iter()
            .filter(|entry| entry.session_id == session_id)
            .filter_map(|entry| {
                entry
                    .held
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            });
        opened.into_iter().chain(ambient).collect()
    }

    /// Lets an ambient link go, if it is still the one held for `session_id`: a call that failed
    /// on an old link does not take a new one away.
    ///
    /// Whether it is held is read from the entry's mirror, which no call holds across an open, and
    /// not from the slot, which a call opening a link does: a slot that cannot be read is no
    /// answer that the link is not held. A call that holds the slot reads the link in it as ended
    /// once it is closed, and opens another.
    pub(crate) fn forget_ambient(&self, session_id: SessionId, link: &Arc<Link>) {
        let entry = {
            let inner = self.lock();
            inner
                .ambient
                .iter()
                .find(|entry| entry.session_id == session_id)
                .map(|entry| (Arc::clone(&entry.slot), Arc::clone(&entry.held)))
        };
        let Some((slot, mirror)) = entry else {
            return;
        };
        let was_held = {
            let mut held = mirror.lock().unwrap_or_else(PoisonError::into_inner);
            let is_held = held
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, link));
            if is_held {
                *held = None;
            }
            is_held
        };
        if !was_held {
            return;
        }
        if let Ok(mut held) = slot.try_lock()
            && held.as_ref().is_some_and(|held| Arc::ptr_eq(held, link))
        {
            *held = None;
        }
        link.session.close();
    }

    /// Keeps an opening: waits for its link's connection to end, and reaches the host again as the
    /// same opening, telling the page where that stands, until the opening is left, replaced or the
    /// host says it is over. An opening that has no link yet, because the host could not be reached
    /// when it was made, starts by reaching the host.
    ///
    /// `begin` says how the watch starts ([`Begin`]).
    async fn keep(
        self: Arc<Self>,
        dial: Dial,
        emit: Emitter,
        session_id: SessionId,
        grant_id: Option<GrantId>,
        opening: String,
        begin: Begin,
    ) {
        let mut link = match begin {
            Begin::Held(link) => Some(link),
            Begin::Reaching => None,
        };
        let mut refused: Option<ErrorCode> = None;
        let mut backoff = kr_client::reconnect::ReconnectLoop::spreading_first_wait();
        loop {
            if let Some(held) = link.take() {
                // A link that was made and has ended starts the asks over: a refusal from before
                // it is not one that the next agrees with.
                refused = None;
                backoff.connected();
                held.session.closed().await;
                // An opening that is over, or was left or replaced, is not reached again.
                let lost = SessionStanding::Reconnecting {
                    reason: held.session.transport().ended_by_this_device().map_or_else(
                        || "contact with this session was lost".to_owned(),
                        |end| end.error.message,
                    ),
                    capacity: false,
                };
                if !self.tell_standing(&emit, session_id, &opening, lost) {
                    return;
                }
            }
            loop {
                // Jittered, growing while the host does not answer, and starting over only once a
                // link has lasted: a link that opens and closes at once is not reached again at
                // network speed. The first wait is drawn between 250 ms and one second and each later
                // one between 250 ms and a ceiling that doubles, so a host's openings that lose one
                // network do not all return at one instant.
                tokio::time::sleep(backoff.disconnected()).await;
                if !self.is_current(session_id, &opening) {
                    return;
                }
                // A host whose places are all held is waited for on the budget of places, which
                // says when one is free, and not on the ladder above. The opening may have been
                // left or replaced while it waited, and then it dials nothing.
                let Some(opened) = crate::places::budget()
                    .dial_when_free(
                        dial.host_device_id(),
                        crate::places::Kind::Other,
                        || self.is_current(session_id, &opening),
                        // The wait is for this computer's own budget, and the screen says so while
                        // it lasts, and not that contact was lost.
                        || {
                            self.tell_standing(
                                &emit,
                                session_id,
                                &opening,
                                SessionStanding::reconnecting(&Unopened::BudgetFull),
                            );
                        },
                        dial.open(session_id, grant_id),
                    )
                    .await
                else {
                    return;
                };
                match opened {
                    Ok(Opening::Open(fresh, standing)) => {
                        if !self.tell_reinstall(&emit, session_id, &opening, &fresh, standing) {
                            fresh.session.close();
                            return;
                        }
                        link = Some(fresh);
                        break;
                    }
                    Ok(Opening::Ended(reason)) => {
                        let standing = SessionStanding::Ended {
                            reason: end_reason(reason),
                        };
                        self.tell_standing(&emit, session_id, &opening, standing);
                        return;
                    }
                    Err(Unopened::Refused(_, refusal)) if !transient(refusal.code) => {
                        // A refusal is told only once a second probe agrees: a revocation or an
                        // expiry landing between the host's two reads reads as a refusal once.
                        if refused == Some(refusal.code) {
                            let standing = SessionStanding::Refused {
                                code: refusal.code,
                                message: refusal.message,
                            };
                            self.tell_standing(&emit, session_id, &opening, standing);
                            return;
                        }
                        refused = Some(refusal.code);
                    }
                    // What the last try came to is told, and nothing is kept from the tries before
                    // it: the screen says what the host last answered, or that it was not reached.
                    Err(failure) => {
                        let standing = SessionStanding::reconnecting(&failure);
                        self.tell_standing(&emit, session_id, &opening, standing);
                    }
                }
            }
        }
    }

    fn is_current(&self, session_id: SessionId, opening: &str) -> bool {
        self.lock()
            .current
            .get(&session_id)
            .is_some_and(|current| current.opening == opening)
    }

    /// Changes the standing of the opening and tells the page, if the opening is still the session's
    /// and nothing has ended it: an opening that has ended, been refused, closed or replaced stays
    /// so. The change and its telling are one step under the lock, so a standing is never told
    /// after one that came later.
    ///
    /// Telling posts the event to the window and waits for nothing. No listener on this side hears
    /// it, and nothing a listener could do here takes this lock again.
    fn tell_standing(
        &self,
        emit: &Emitter,
        session_id: SessionId,
        opening: &str,
        standing: SessionStanding,
    ) -> bool {
        let mut inner = self.lock();
        match inner
            .opened
            .get_mut(&session_id)
            .filter(|held| held.opening == opening && !is_over(&held.standing))
        {
            Some(held) => {
                let session_revision = held.shortcuts.set(standing.accepts_shortcuts(), false);
                held.standing = standing.clone();
                emit(StandingEvent {
                    session_revision,
                    session_id: session_id.to_string(),
                    opening: opening.to_owned(),
                    standing,
                });
                true
            }
            None => false,
        }
    }

    /// Changes the standing of the opening from what the host answered on `link`, and tells the
    /// page: only while that link is still the opening's and the opening is open, so that a late
    /// answer neither reverses what the watch learned since nor speaks for a link that has been
    /// replaced.
    fn tell_standing_on(
        &self,
        emit: &Emitter,
        session_id: SessionId,
        opening: &str,
        link: &Arc<Link>,
        standing: SessionStanding,
    ) -> bool {
        let mut inner = self.lock();
        match inner.opened.get_mut(&session_id).filter(|held| {
            held.opening == opening
                && matches!(held.standing, SessionStanding::Open { .. })
                && held
                    .link
                    .as_ref()
                    .is_some_and(|held| Arc::ptr_eq(held, link))
        }) {
            Some(held) => {
                let session_revision = held.shortcuts.set(standing.accepts_shortcuts(), false);
                held.standing = standing.clone();
                emit(StandingEvent {
                    session_revision,
                    session_id: session_id.to_string(),
                    opening: opening.to_owned(),
                    standing,
                });
                true
            }
            None => false,
        }
    }

    /// Makes `fresh` the opening's link, with the new epoch and the rights the host just decided,
    /// and tells the page, if the opening is still the session's and not over. The old link is
    /// closed.
    fn tell_reinstall(
        &self,
        emit: &Emitter,
        session_id: SessionId,
        opening: &str,
        fresh: &Arc<Link>,
        standing: SessionStanding,
    ) -> bool {
        let mut inner = self.lock();
        match inner
            .opened
            .get_mut(&session_id)
            .filter(|held| held.opening == opening && !is_over(&held.standing))
        {
            Some(held) => {
                let old = held.link.replace(Arc::clone(fresh));
                let session_revision = held.shortcuts.set(standing.accepts_shortcuts(), true);
                held.standing = standing.clone();
                if let Some(old) = old {
                    old.session.close();
                }
                emit(StandingEvent {
                    session_revision,
                    session_id: session_id.to_string(),
                    opening: opening.to_owned(),
                    standing,
                });
                true
            }
            None => false,
        }
    }
}

/// Whether a standing is one the host (or the page) ended, or that the session closed: nothing
/// changes it afterwards.
fn is_over(standing: &SessionStanding) -> bool {
    matches!(
        standing,
        SessionStanding::Ended { .. }
            | SessionStanding::Refused { .. }
            | SessionStanding::Closed
            | SessionStanding::Superseded
    )
}

fn close_slot(slot: &Slot) {
    if let Ok(mut held) = slot.try_lock()
        && let Some(link) = held.take()
    {
        link.session.close();
    }
}

fn end_reason(reason: ShareEnd) -> &'static str {
    match reason {
        ShareEnd::Revoked => "revoked",
        ShareEnd::Expired => "expired",
    }
}

impl Opened {
    /// Ends the opening: its watch stops, the views opened under it close, and its link closes
    /// once the mutations in flight on it have answered, within a mutation's lifetime. For a
    /// screen that is left.
    fn end(mut self) {
        self.stop();
        let Some(link) = self.link else {
            return;
        };
        tauri::async_runtime::spawn(async move {
            let _ = tokio::time::timeout(
                Duration::from_millis(crate::commands::MUTATION_TTL.get()),
                link.flight.idle(),
            )
            .await;
            link.session.close();
        });
    }

    /// Ends the opening at once, under a mutation in flight if there is one, which then ends as a
    /// connection that ended does. For an opening that another has replaced, and for a host that
    /// changed.
    fn end_now(mut self) {
        self.stop();
        if let Some(link) = self.link {
            link.session.close();
        }
    }

    fn stop(&mut self) {
        if let Some(watch) = self.watch.take() {
            watch.abort();
        }
        // The views hold the terminal's input lease for as long as they live.
        for close in std::mem::take(&mut self.views) {
            close();
        }
    }
}

/// A retained link for identity and closure checks after its lease ends.
#[cfg(feature = "testing")]
pub struct ObservedLink(Arc<Link>);

#[cfg(feature = "testing")]
impl ObservedLink {
    /// Whether both observations name the same connection.
    #[must_use]
    pub fn same_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Waits for the connection itself to close.
    pub async fn closed(&self) {
        self.0.session.closed().await;
    }
}

#[cfg(feature = "testing")]
impl PairedLinks {
    /// Takes an ambient lease and keeps the link for observation.
    ///
    /// # Errors
    ///
    /// Returns the failure of the ambient call.
    pub async fn observe_ambient(&self, dial: &Dial, session: SessionId) -> Result<ObservedLink> {
        let leased = self.ambient_link(dial, session, self.generation()).await?;
        Ok(ObservedLink(Arc::clone(leased.link())))
    }
}

/// The environment, session and epoch a link reaches.
#[derive(Clone, Copy, Debug)]
pub struct LinkIds {
    /// The host's environment.
    pub environment_id: EnvironmentId,
    /// The session.
    pub session_id: SessionId,
    /// Its epoch.
    pub session_epoch: SessionEpoch,
}

/// Opens a session for the page's `opening` and tells it where that stands.
///
/// On the host on this machine (this application is its owner) every right is held and nothing is
/// opened: the descriptor path stays. On a host this device is paired with, the host opens the
/// session on a connection of its own and says what the grant allows.
///
/// # Errors
///
/// Returns an opening the page may not use, why the host could not be reached, or the host's
/// refusal.
pub async fn open_session<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &crate::AppState,
    session_id: &str,
    grant_id: Option<&str>,
    opening: &str,
) -> Result<SessionStanding> {
    let session_id: SessionId = session_id
        .parse()
        .map_err(|_| CommandError::invalid("that is not a session identifier"))?;
    let grant_id: Option<GrantId> = match grant_id {
        Some(text) => Some(
            text.parse()
                .map_err(|_| CommandError::invalid("that is not a grant identifier"))?,
        ),
        None => None,
    };
    // The host in use and the admission of the opening are done under the lock a choice of host is
    // made under: a choice that is under way has let go of the sessions of the host before it lets
    // go of the lock, and an opening admitted after it is for the host it chose. The dial follows
    // outside the lock.
    let admitted = state.under_the_choice_gate(|| {
        state.paired_context().map(|context| {
            context.map(|context| {
                state
                    .paired_links()
                    .admit(session_id, opening)
                    .map(|admitted| (context, admitted))
            })
        })
    })?;
    let Some(admitted) = admitted else {
        if !well_formed(opening) {
            return Err(CommandError::invalid(
                "an opening is up to 64 letters, digits and dashes",
            ));
        }
        return Ok(SessionStanding::Open {
            via: "owner",
            grant_id: String::new(),
            actions: ActionRight::ALL.to_vec(),
            includes_live_screen: true,
            history_from_ms: None,
            ends_at_ms: None,
        });
    };
    let (context, admitted) = admitted?;
    let emitter = app.clone();
    let emit: Emitter = Arc::new(move |event| {
        #[cfg(feature = "testing")]
        crate::told::tap(&emitter, STANDING_EVENT, &event);
        let _ = emitter.emit(STANDING_EVENT, event);
    });
    state
        .paired_links()
        .open(
            &Dial::new(context.device, context.host),
            emit,
            session_id,
            grant_id,
            opening,
            admitted,
        )
        .await
}

/// Leaves the opening of a session. A token that is not the session's current opening is ignored.
///
/// # Errors
///
/// Returns a refusal for a session identifier that is not one.
pub fn leave_session(state: &crate::AppState, session_id: &str, opening: &str) -> Result<()> {
    let session_id: SessionId = session_id
        .parse()
        .map_err(|_| CommandError::invalid("that is not a session identifier"))?;
    state.paired_links().leave(session_id, opening);
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use kr_client::error::Result as ClientResult;
    use kr_client::transport::{ControlTransport, TransportFuture};
    use kr_protocol::envelope::{ActionTarget, ControlFrame};
    use kr_protocol::hello::{ActionWindow, ReceiveLimits};
    use kr_protocol::ids::{ActionId, ActionWindowId, BootEpoch, ConnectionId};
    use kr_protocol::scalars::{DurationMs, TimestampMs, Uuid};

    /// A connection that takes every frame and never answers one.
    #[derive(Debug)]
    struct Silent(ConnectionId);

    impl ControlTransport for Silent {
        fn host_states_placement_reading(&self) -> bool {
            false
        }

        fn connection_id(&self) -> ConnectionId {
            self.0
        }

        fn limits(&self) -> ReceiveLimits {
            ReceiveLimits::default()
        }

        fn initial_action_window(&self) -> ActionWindow {
            ActionWindow {
                action_window_id: ActionWindowId::new("window-1").expect("a window"),
                connection_id: self.0,
                boot_epoch: BootEpoch::new(1),
                issued_at_ms: TimestampMs::new(1),
                valid_for_ms: DurationMs::new(60_000),
            }
        }

        fn ended_by_this_device(&self) -> Option<kr_client::transport::DeviceEnd> {
            None
        }

        fn send<'a>(&'a self, _: &'a ControlFrame) -> TransportFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn claim_receiver(&self) -> ClientResult<()> {
            Ok(())
        }

        fn stream_opener(&self) -> Option<Arc<dyn kr_client::transport::StreamOpener>> {
            None
        }

        fn recv(&self) -> TransportFuture<'_, Option<ControlFrame>> {
            Box::pin(std::future::pending())
        }

        fn revoke_streams(&self) {}

        fn close(&self) {}

        fn is_closed(&self) -> bool {
            false
        }
    }

    /// A link whose book holds one send that nothing has answered, and the send's identifier.
    pub(crate) async fn link_holding_a_send(
        environment_id: EnvironmentId,
        session_id: SessionId,
        grant_id: Option<GrantId>,
        byte: u8,
    ) -> (Arc<Link>, ActionId) {
        let transport = Silent(ConnectionId::new(Uuid::from_bytes([byte; 16])));
        let session = Session::start(Arc::new(transport)).expect("a session");
        let link = Arc::new(Link::paired(
            session,
            environment_id,
            session_id,
            SessionEpoch::V1,
            grant_id,
        ));
        let sending = Arc::clone(&link);
        tokio::spawn(async move {
            let _ = sending
                .session
                .mutate(
                    Method::QuestionAnswer,
                    ActionTarget::environment(environment_id),
                    grant_id,
                    &serde_json::json!({}),
                    &serde_json::json!({}),
                    crate::commands::MUTATION_TTL,
                )
                .await;
        });
        // The send is recorded before it goes, so the book holds it as soon as it can be read.
        let action_id = loop {
            if let Some(held) = link.session.submitted_actions().await.first() {
                break held.action_id;
            }
            tokio::task::yield_now().await;
        };
        (link, action_id)
    }

    /// The pairing that the opened link of [`paired_links_holding`] was opened for, and another.
    fn pairing_of(number: u8) -> PairingId {
        PairingId {
            host_device_id: kr_protocol::ids::DeviceId::new(Uuid::from_bytes([number; 16])),
            host_endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes([number; 32]),
            device_id: kr_protocol::ids::DeviceId::new(Uuid::from_bytes([number + 100; 16])),
        }
    }

    /// The links of a paired host holding `opened` as the session's opened link and `ambient` as its
    /// ambient link. The opened link was opened for `pairing_of(1)`.
    pub(crate) fn paired_links_holding(
        session_id: SessionId,
        opened: &Arc<Link>,
        ambient: &Arc<Link>,
    ) -> PairedLinks {
        let links = PairedLinks::default();
        {
            let mut inner = links.lock();
            inner.opened.insert(
                session_id,
                Opened {
                    shortcuts: crate::launch::contact::Opening::new(false),
                    opening: "screen".to_owned(),
                    pairing: pairing_of(1),
                    link: Some(Arc::clone(opened)),
                    standing: SessionStanding::Closed,
                    watch: None,
                    views: Vec::new(),
                    losses: 0,
                },
            );
            inner.ambient.push(AmbientEntry {
                session_id,
                slot: Arc::new(tokio::sync::Mutex::new(Some(Arc::clone(ambient)))),
                held: Arc::new(Mutex::new(Some(Arc::clone(ambient)))),
                busy: Arc::new(AtomicUsize::new(0)),
                last_used: Instant::now(),
            });
        }
        links
    }

    pub(crate) fn setup_worker(
        environment: EnvironmentId,
        session: SessionId,
        share: Option<GrantId>,
    ) -> Arc<Link> {
        Arc::new(Link::paired(
            Session::start(Arc::new(Silent(ConnectionId::new(kr_ipc::new_uuid()))))
                .expect("worker"),
            environment,
            session,
            SessionEpoch::V1,
            share,
        ))
    }

    #[cfg(feature = "testing")]
    fn live_screen() -> SessionStanding {
        SessionStanding::Open {
            via: "pairing",
            actions: vec![ActionRight::TerminalInput],
            grant_id: GrantId::new(kr_ipc::new_uuid()).to_string(),
            history_from_ms: None,
            ends_at_ms: None,
            includes_live_screen: true,
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn live_links(env: EnvironmentId, session: SessionId) -> PairedLinks {
        let worker = setup_worker(env, session, None);
        let links = paired_links_holding(session, &worker, &worker);
        {
            let mut inner = links.lock();
            let held = inner.opened.get_mut(&session).unwrap();
            held.standing = live_screen();
            held.shortcuts.set(true, true);
        }
        links
    }

    #[cfg(feature = "testing")]
    pub(crate) fn test_contact(
        links: &PairedLinks,
        session: SessionId,
    ) -> (
        crate::launch::contact::Contact,
        tokio::sync::watch::Sender<crate::launch::contact::Host>,
    ) {
        let mut host = crate::launch::contact::Host::default();
        host.update(Some(pairing_of(1)), 1, true, 1);
        let (sender, receiver) = tokio::sync::watch::channel(host);
        let link = links.held_link(session, "screen").unwrap();
        (
            links
                .shortcut_contact(session, "screen", link.link(), receiver)
                .unwrap(),
            sender,
        )
    }

    #[cfg(feature = "testing")]
    pub(crate) fn reconnect(links: &PairedLinks, env: EnvironmentId, session: SessionId) {
        let original = links
            .lock()
            .opened
            .get(&session)
            .unwrap()
            .shortcuts
            .revision();
        let (tx, rx) = std::sync::mpsc::channel();
        let emit: Emitter = Arc::new(move |event| tx.send(event.session_revision).unwrap());
        assert!(links.tell_standing(
            &emit,
            session,
            "screen",
            SessionStanding::Reconnecting {
                reason: "lost contact".into(),
                capacity: false,
            },
        ));
        assert!(links.tell_reinstall(
            &emit,
            session,
            "screen",
            &setup_worker(env, session, None),
            live_screen(),
        ));
        assert_eq!(rx.try_recv().unwrap(), original + 1);
        assert_eq!(rx.try_recv().unwrap(), original + 2);
    }

    #[tokio::test]
    async fn setup_requires_the_actual_paired_worker_and_current_right() {
        let env = EnvironmentId::new(kr_ipc::new_uuid());
        let id = SessionId::new(kr_ipc::new_uuid());
        let grant = GrantId::new(kr_ipc::new_uuid());
        let link = setup_worker(env, id, None);
        let links = paired_links_holding(id, &link, &link);
        let set = |via, actions, ends_at_ms, worker| {
            let mut inner = links.lock();
            let current = inner.opened.get_mut(&id).expect("opening");
            current.link = Some(worker);
            current.standing = SessionStanding::Open {
                via,
                actions,
                ends_at_ms,
                grant_id: grant.to_string(),
                history_from_ms: None,
                includes_live_screen: true,
            };
        };
        let valid = || {
            links
                .setup_opening(env, id, "screen", grant, &pairing_of(1))
                .is_some()
        };
        let rights = vec![ActionRight::HostManage];
        set("pairing", rights.clone(), None, link.clone());
        assert!(valid());
        assert!(
            links
                .setup_opening(env, id, "screen", grant, &pairing_of(2))
                .is_none()
        );
        assert!(
            links
                .setup_opening(env, id, "old", grant, &pairing_of(1))
                .is_none()
        );
        assert!(
            links
                .setup_opening(
                    env,
                    id,
                    "screen",
                    GrantId::new(kr_ipc::new_uuid()),
                    &pairing_of(1)
                )
                .is_none()
        );
        for wrong in [
            setup_worker(EnvironmentId::new(kr_ipc::new_uuid()), id, None),
            setup_worker(env, SessionId::new(kr_ipc::new_uuid()), None),
            setup_worker(env, id, Some(grant)),
        ] {
            set("pairing", rights.clone(), None, wrong);
            assert!(!valid());
        }
        set("share", rights.clone(), None, link.clone());
        assert!(!valid());
        set("pairing", rights.clone(), Some(0), link.clone());
        assert!(!valid());
        set("pairing", vec![ActionRight::SessionView], None, link);
        assert!(!valid());
    }

    /// KR-REQ-11.63: on a paired host a session is held on the link its opening holds, which can
    /// act under a share, and on its ambient link, which acts under the pairing. Sends of one
    /// answer are on whichever the calls that made them used, so both are found, and an answer the
    /// host took lets go of its earlier sends on both books. Another session's links are not found.
    #[tokio::test]
    async fn every_link_held_for_a_session_is_found_and_lets_go_of_the_earlier_sends() {
        let environment_id = EnvironmentId::new(Uuid::from_bytes([1; 16]));
        let session_id = SessionId::new(Uuid::from_bytes([2; 16]));
        let other = SessionId::new(Uuid::from_bytes([3; 16]));
        let (shared, on_the_share) = link_holding_a_send(
            environment_id,
            session_id,
            Some(GrantId::new(Uuid::from_bytes([4; 16]))),
            5,
        )
        .await;
        let (ambient, on_the_pairing) =
            link_holding_a_send(environment_id, session_id, None, 6).await;

        let links = paired_links_holding(session_id, &shared, &ambient);
        assert!(
            links.held_for(other).is_empty(),
            "another session's links are not found"
        );
        let held = links.held_for(session_id);
        assert_eq!(held.len(), 2);
        assert!(held.iter().any(|link| Arc::ptr_eq(link, &shared)));
        assert!(held.iter().any(|link| Arc::ptr_eq(link, &ambient)));

        crate::questions::let_go_of(&held, session_id, &[on_the_share, on_the_pairing]).await;
        for link in [&shared, &ambient] {
            assert!(
                link.session.submitted_actions().await.is_empty(),
                "the book no longer holds the earlier sends"
            );
        }
    }

    /// A link is admitted and reused only for the pairing that it was opened for: the lookup of an
    /// opened link under another pairing of the same host is refused, and the same pairing finds it.
    #[tokio::test]
    async fn an_opened_link_is_found_only_under_the_pairing_it_was_opened_for() {
        let environment_id = EnvironmentId::new(Uuid::from_bytes([1; 16]));
        let session_id = SessionId::new(Uuid::from_bytes([2; 16]));
        let (shared, _) = link_holding_a_send(environment_id, session_id, None, 5).await;
        let (ambient, _) = link_holding_a_send(environment_id, session_id, None, 6).await;
        let links = paired_links_holding(session_id, &shared, &ambient);

        assert!(
            links
                .opened_link(session_id, "screen", &pairing_of(1))
                .is_ok(),
            "the pairing that the link was opened for finds it"
        );
        let mut newer = pairing_of(1);
        newer.device_id = kr_protocol::ids::DeviceId::new(Uuid::from_bytes([9; 16]));
        let Err(refused) = links.opened_link(session_id, "screen", &newer) else {
            panic!("another pairing of the same host is refused");
        };
        // The opening is the current one, which the first look found: the refusal is for the
        // pairing, and no other refusal of a link is this one.
        let Err(replaced) = links.opened_link(session_id, "an-earlier-screen", &pairing_of(1))
        else {
            panic!("an opening that is not the current one is refused");
        };
        assert_eq!(
            refused,
            CommandError::unavailable("The host in use changed while this was being asked."),
            "a pairing that the link was not opened for is refused for its own cause"
        );
        assert_ne!(
            replaced, refused,
            "the refusal of another opening is not the refusal of another pairing"
        );
        assert!(
            links
                .opened_link(session_id, "screen", &pairing_of(2))
                .is_err(),
            "another host's pairing is refused"
        );
    }

    /// A call that is opening a link holds the ambient slot, and an ambient link a failed call lets
    /// go of is no longer held while it does: it is not found for the session, whether or not the
    /// slot can be read. The control is a link that is not the one held, which stays.
    #[tokio::test]
    async fn an_ambient_link_let_go_of_while_a_call_holds_its_slot_is_no_longer_held() {
        let environment_id = EnvironmentId::new(Uuid::from_bytes([1; 16]));
        let session_id = SessionId::new(Uuid::from_bytes([2; 16]));
        let (shared, _) = link_holding_a_send(
            environment_id,
            session_id,
            Some(GrantId::new(Uuid::from_bytes([4; 16]))),
            5,
        )
        .await;
        let (ambient, _) = link_holding_a_send(environment_id, session_id, None, 6).await;
        let (older, _) = link_holding_a_send(environment_id, session_id, None, 7).await;

        let links = paired_links_holding(session_id, &shared, &ambient);
        let slot = Arc::clone(&links.lock().ambient[0].slot);
        let _opening = slot.lock().await;
        links.forget_ambient(session_id, &older);
        assert!(
            links
                .held_for(session_id)
                .iter()
                .any(|link| Arc::ptr_eq(link, &ambient)),
            "a link that is not the one held is not let go of"
        );
        links.forget_ambient(session_id, &ambient);
        let held = links.held_for(session_id);
        assert!(
            held.iter().all(|link| !Arc::ptr_eq(link, &ambient)),
            "the link was let go of while a call held the slot"
        );
        assert!(held.iter().any(|link| Arc::ptr_eq(link, &shared)));
        assert!(!live(&ambient).await, "and it was closed");
    }
}
