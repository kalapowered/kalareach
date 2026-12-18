//! Reaching the host on this machine, and publishing what it says.
//!
//! The desktop application connects to the controller on its own machine over local IPC. That is
//! the only connection it makes on its own: pairing another host is an explicit act with its own
//! screen, and a client that dialled out at startup would be making a decision the person has not
//! made.
//!
//! When the connection cannot be made the application is unconnected and says so, and it tries
//! again, after a pause that grows while the host does not answer. That is a state the interface
//! has to have anyway, because a host that stops answering produces it, and it is the state
//! section 13 is most specific about: a host that cannot be contacted is disconnected, and nothing
//! about elapsed time makes its processes failed.

use std::sync::Arc;

use kr_client::organisation::LeaseStop;
use kr_client::pairing::link::LinkError;
use kr_client::pairing::paired::PairedHost;
use kr_client::{Said as _, Session};
use kr_ipc::paths::Endpoint;
use kr_protocol::ids::{BuildId, DeviceId, EnvironmentId};
use kr_protocol::rights::ActionRight;
use serde::Serialize;
use tauri::{AppHandle, Emitter as _, Manager as _, Runtime};

use crate::contact::{Adopt, Cause, ContactOwner, Outcome, Reach, Target, Wrote};
use crate::device::Device;
use crate::error::{CommandError, Result};
use crate::fit::Fit;
use crate::state::{AppState, Started};

/// How long each of the three steps of opening a connection to a paired host may take: the dial, the
/// host's answer to who it is, and the opening of the session. One try can take three times this. A
/// test reads it to bound a wait that passes a reconnect try.
pub const CONNECT_WITHIN: std::time::Duration = std::time::Duration::from_secs(20);

/// How long a try to reach a host may run before the page is told that it is still running.
pub(crate) const SLOW_TRY: std::time::Duration = std::time::Duration::from_secs(3);

/// The event the backend publishes each host notification on.
pub const HOST_EVENT: &str = "kr://event";

/// The event the backend publishes a change of connection state on.
pub const CONNECTION_EVENT: &str = "kr://connection";

/// The build this client declares in its handshake.
///
/// The host records it, and refuses a connection whose protocol major it does not share.
///
/// # Errors
///
/// Returns the failure when the compiled version is not a valid build identity, which is a
/// packaging mistake rather than a runtime condition.
pub fn build_id() -> Result<BuildId> {
    BuildId::new(concat!("kalareach-companion/", env!("CARGO_PKG_VERSION")))
        .map_err(|error| CommandError::local_failure(error.to_string()))
}

/// Who this application is on the host it reached, and what the host lets it do there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// The owner at this machine, over its own socket: every right.
    Owner,
    /// A device the host paired with: the rights its grant carries, as this device recorded them
    /// when it paired, under the identity the host gave it.
    Paired {
        /// The device identity the host gave this application.
        device_id: DeviceId,
        /// What the host decided this connection may do, when it opened it for the host. The host
        /// checks each action against its own record again.
        rights: Vec<ActionRight>,
        /// The host, which the connections opened for one session are made to.
        host: Box<PairedHost>,
    },
}

/// How another connection to the same host is opened: for a client that asks the host again with
/// a request it sent on this one, or reads its state, and must not do either on the connection
/// that may still carry the original.
pub type Reopen = Arc<
    dyn Fn() -> std::pin::Pin<
            Box<dyn std::future::Future<Output = std::result::Result<Connection, Unopened>> + Send>,
        > + Send
        + Sync,
>;

/// What puts a connection in the place of the withdrawn connection `session` was, when that is
/// still the connection held to the host on this machine.
pub type Replacer = Arc<dyn Fn(&Arc<Session>, Connection) + Send + Sync>;

/// A live connection to a host: the one on this machine, or one this device is paired with.
///
/// Cloning it shares the session; it does not open another connection.
#[derive(Clone)]
pub struct Connection {
    session: Arc<Session>,
    environment_id: EnvironmentId,
    standing: Standing,
    /// The operating-system user the host authenticated on a local connection: the host makes the
    /// actor its actions are claimed under from it.
    local_user: Option<u64>,
    reopen: Option<Reopen>,
    /// How the host's release compared with this application's when the connection was opened:
    /// unknown for a host that did not say which release it is, and for the host on this machine,
    /// whose release the open of that connection does not read. The desktop application does not
    /// hold that host's program, so the two releases can differ.
    fit: Fit,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Connection")
            .field("environment_id", &self.environment_id)
            .field("standing", &self.standing)
            .finish_non_exhaustive()
    }
}

impl Connection {
    /// A connection over a local transport, belonging to the environment the host stamped on the
    /// handshake.
    ///
    /// # Errors
    ///
    /// Returns the client library's refusal to start a session on the transport.
    pub fn over(transport: kr_client::ipc::IpcTransport) -> Result<Self> {
        let environment_id = transport.context().environment_id;
        let local_user = transport.context().peer.uid.get();
        let session = Session::start(transport.shared())?;
        Ok(Self {
            session: Arc::new(session),
            environment_id,
            standing: Standing::Owner,
            local_user: Some(local_user),
            reopen: None,
            fit: Fit::Unknown,
        })
    }

    /// A connection assembled from a session the caller started on a transport of its own, and
    /// what is true of it. The application builds its connections with [`Self::over`],
    /// [`Self::paired`] and [`connect_local`]; a suite that puts something between a session and
    /// the host, to lose an answer, builds this.
    #[must_use]
    pub fn assembled(
        session: Session,
        environment_id: EnvironmentId,
        standing: Standing,
        local_user: Option<u64>,
        reopen: Option<Reopen>,
    ) -> Self {
        Self {
            session: Arc::new(session),
            environment_id,
            standing,
            local_user,
            reopen,
            fit: Fit::Unknown,
        }
    }

    /// Why this device ended the connection, when it did: the account it was opened under signed
    /// out or was replaced (see [`crate::bound`]), in the words of why. Asking also finds out
    /// whether it should have ended already, so a caller that publishes what it read over the
    /// connection asks last, and publishes nothing of an account that has left.
    #[must_use]
    pub fn ended_by_this_device(&self) -> Option<CommandError> {
        self.session
            .transport()
            .ended_by_this_device()
            .map(|end| Unopened::of_stop(end.error, end.action, HeldAs::Refused).into_error())
    }

    /// This connection, with the way another to the same host is opened.
    #[must_use]
    pub fn reopening(mut self, reopen: Reopen) -> Self {
        self.reopen = Some(reopen);
        self
    }

    /// Opens another connection to the same host, as the same device or user.
    ///
    /// # Errors
    ///
    /// Returns why no other connection was opened: what the first one's dial says, or that this
    /// connection cannot be opened again.
    pub async fn another(&self) -> std::result::Result<Self, Unopened> {
        match &self.reopen {
            // The one opened can be opened from again: it may take the place of this one.
            Some(reopen) => Ok(reopen().await?.reopening(Arc::clone(reopen))),
            None => Err(Unopened::unreached(NotReached::NoSecondConnection)),
        }
    }

    /// The actor the host claims this connection's actions under, when this build can say: a local
    /// caller's, which the host makes from the user it authenticated.
    #[must_use]
    pub fn actor(&self) -> Option<kr_protocol::ids::ActorId> {
        self.local_user.map(kr_protocol::sharing::local_actor)
    }

    /// A connection to a host this device is paired with, as the device the host made it, opened
    /// for the host.
    ///
    /// The environment is the one the host says it is, read over the connection: a paired
    /// connection carries no environment on its handshake. The connection is opened for the host
    /// alone: it serves the host's own reads under the pairing, and the host refuses it every
    /// decision under a share and every route to a session's worker, so no share's end reaches it.
    /// A session is opened on a connection of its own ([`crate::standing`]). The rights it reports
    /// are the ones the host decided the open with, not the ones the pairing proposed.
    ///
    /// # Errors
    ///
    /// Returns why the connection was not opened ([`Unopened`]): the host cannot be reached, cannot
    /// say which environment it is, or refuses to open the connection, or this application holds
    /// as many connections to the host as it keeps.
    pub async fn paired(
        device: &Arc<Device>,
        host: &PairedHost,
    ) -> std::result::Result<Self, Unopened> {
        let connection = Self::open(device, host).await?;
        let (device, host) = (Arc::clone(device), host.clone());
        Ok(connection.reopening(Arc::new(move || {
            let (device, host) = (Arc::clone(&device), host.clone());
            Box::pin(async move { Self::open(&device, &host).await })
        })))
    }

    /// A connection to a paired host for a visit: a look at a host that is not the one this device
    /// is using, as [`Self::paired`] opens one, except that it says whether the host refused it.
    /// It is not opened again when it ends: whoever visits opens another.
    ///
    /// # Errors
    ///
    /// Returns [`Unopened::Refused`] with the request the host refused and its refusal when the
    /// host answered and refused at any step, and [`Unopened::Unreached`] with why when it could
    /// not be reached or did not answer.
    pub async fn visited(
        device: &Arc<Device>,
        host: &PairedHost,
    ) -> std::result::Result<Self, Unopened> {
        Self::open(device, host).await
    }

    /// Opens the connection.
    async fn open(device: &Arc<Device>, host: &PairedHost) -> std::result::Result<Self, Unopened> {
        let pairing = device.pairing();
        let identity = pairing.paired_identity_for(host);
        let credentials = host.credentials();
        let connecting = pairing.link.connect_paired(&credentials, &identity);
        let session = tokio::time::timeout(CONNECT_WITHIN, connecting)
            .await
            .map_err(|_| Unopened::unreached(NotReached::NoAnswerInTime))?
            .map_err(Unopened::of_link)?;
        // The connection is bound to the account signed in when it was dialled (`crate::bound`): if
        // that account left while the host was asked who it is, or at any time before this
        // returns, nothing is opened, and the words say why.
        let asked = async {
            // The host is asked once who it is. Its release is read from that answer by itself,
            // before the whole answer, so that an answer that this application cannot read, and a
            // refusal of the opening for a method that a release does not have, say how the
            // releases fit. No other end of the open does.
            let answer = tokio::time::timeout(
                CONNECT_WITHIN,
                session.read_value(
                    kr_protocol::method::Method::HostInfo,
                    &crate::commands::NoParams {},
                ),
            )
            .await
            .map_err(|_| Unopened::unreached(NotReached::EnvironmentNotSaid))?
            .map_err(|error| Unopened::of_call(&session, Asked::HostInfo, error))?;
            let fit = crate::fit::of_answer(&answer);
            let info: kr_protocol::hostinfo::HostInfoResult = answer
                .to_typed()
                .map_err(|error| Unopened::of_unreadable_answer(fit, error))?;
            let rights = open_for_the_host(&session, fit).await?;
            Ok::<_, Unopened>((info, rights, fit))
        }
        .await;
        let left = session.transport().ended_by_this_device();
        let (info, rights, fit) = match (asked, left) {
            (Ok(asked), None) => asked,
            (_, Some(end)) => {
                session.close();
                return Err(Unopened::of_stop(end.error, end.action, HeldAs::Refused));
            }
            (Err(failed), None) => {
                session.close();
                return Err(failed);
            }
        };
        Ok(Self {
            session: Arc::new(session),
            environment_id: info.environment_id,
            standing: Standing::Paired {
                device_id: host.device_id,
                rights,
                host: Box::new(host.clone()),
            },
            local_user: None,
            reopen: None,
            fit,
        })
    }

    /// How the host's release compared with this application's when this connection was opened:
    /// unknown for a host that did not say which release it is, and for the host on this machine,
    /// whose release the open of that connection does not read. The desktop application and that
    /// host program are two programs, so their releases can differ.
    #[must_use]
    pub const fn fit(&self) -> Fit {
        self.fit
    }

    /// Who this application is on the host, and what that lets it do.
    #[must_use]
    pub const fn standing(&self) -> &Standing {
        &self.standing
    }

    /// The session every command goes through.
    #[must_use]
    pub fn session(&self) -> Arc<Session> {
        Arc::clone(&self.session)
    }

    /// The environment this connection belongs to, as the host stamped it.
    ///
    /// It comes from the handshake rather than from the page: an environment the WebView named
    /// would be a value the WebView chose.
    #[must_use]
    pub const fn environment_id(&self) -> EnvironmentId {
        self.environment_id
    }
}

/// Whether `error` is the host's refusal of a method that it does not offer this caller: the host
/// gives that refusal, and no other, in these words ([`kr_transport::actor::METHOD_NOT_AVAILABLE`]),
/// which are a fixed constant of the protocol and its datum here. The refusal has more than one
/// cause, so it proves a host of an earlier release only where the host's release is known to be
/// earlier.
fn refused_as_a_missing_method(error: &kr_client::ClientError) -> bool {
    matches!(
        error,
        kr_client::ClientError::Host(refusal)
            if refusal.code == kr_protocol::error::ErrorCode::PermissionDenied
                && refusal.message == kr_transport::actor::METHOD_NOT_AVAILABLE
    )
}

/// Opens a paired connection for the host alone, and returns the rights the host decided the open
/// with.
///
/// A refusal is the host's own, said in its words alone: no advice is read from the words of a
/// refusal, which several causes share.
///
/// How the host's release fits this application's (`fit`) is said of two failures only: an answer
/// that this application cannot read for its shape, and a refusal of the method itself from a host
/// of an earlier release.
async fn open_for_the_host(
    session: &Session,
    fit: Fit,
) -> std::result::Result<Vec<ActionRight>, Unopened> {
    use kr_protocol::scalars::Nullable;
    use kr_protocol::session::{SessionOpenParams, SessionOpenResult};

    let answer = tokio::time::timeout(
        CONNECT_WITHIN,
        session.read_value(
            kr_protocol::method::Method::SessionOpen,
            &SessionOpenParams {
                session_id: Nullable::null(),
                grant_id: Nullable::null(),
            },
        ),
    )
    .await
    .map_err(|_| Unopened::unreached(NotReached::ConnectionNotOpenedInTime))?
    .map_err(|error| {
        Unopened::of_connection(session, &error).unwrap_or_else(|| Unopened::of_opening(fit, error))
    })?;
    let opened: SessionOpenResult = answer
        .to_typed()
        .map_err(|error| Unopened::of_unreadable_answer(fit, error))?;
    match opened {
        SessionOpenResult::InForce { actions, .. } => Ok(actions.iter().copied().collect()),
        SessionOpenResult::Ended { .. } => Err(Unopened::Refused(
            Asked::SessionOpen,
            CommandError::stated(
                kr_protocol::error::ErrorCode::PermissionDenied,
                "the host answered that this connection has ended",
            ),
        )),
    }
}

/// What a visit asked of a host when the host refused it, which is what the page says it refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Asked {
    /// Nothing yet: the host refused the connection itself, or this device could not give the host
    /// the lease its organisation signs for it, or the account the connection was opened under left.
    Connection,
    /// `host.info`: who the host is.
    HostInfo,
    /// `session.open`: the opening of the connection for the host alone.
    SessionOpen,
    /// `attention.read`: the host's inbox.
    AttentionRead,
}

impl Asked {
    /// What the host was asked to do, as the words that follow "the host refused to", for a
    /// refusal of a request; none for a refusal of the connection itself, which asked the host
    /// nothing yet.
    #[must_use]
    pub const fn request(self) -> Option<&'static str> {
        match self {
            Self::Connection => None,
            Self::HostInfo => Some("say who it is"),
            Self::SessionOpen => Some("open the session"),
            Self::AttentionRead => Some("read its inbox"),
        }
    }
}

/// The words of a host's refusal of a connection that it did not admit, and nothing else of the
/// refusal. Its code is the host's decision about one connection, which says nothing about a
/// request that needs a connection, so it is not kept: only [`Unopened::of_refused_connection`]
/// makes these words, and no one reads a code from them.
#[derive(Debug)]
pub struct HostWords {
    words: String,
}

impl HostWords {
    fn of(refusal: kr_protocol::error::ProtocolError) -> Self {
        Self {
            words: refusal.message,
        }
    }

    /// The words of a host's refusal, for a case that needs a cause that was not made by a dial.
    #[cfg(test)]
    pub(crate) fn said(words: impl Into<String>) -> Self {
        Self {
            words: words.into(),
        }
    }
}

impl std::fmt::Display for HostWords {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.words)
    }
}

/// How a route holds the failure of a stop of the lease ([`Unopened::of_stop`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum HeldAs {
    /// The host was reached and asked nothing: the stop's words say why.
    Refused,
    /// The stop is waited out: the opening stands and its watch dials again, as for a host that did
    /// not answer.
    Waited,
}

/// The causes of a host not being reached that this application says in words of its own: a closed
/// set, each with the one sentence that tells it. The helper for a host that was not reached
/// ([`Unopened::unreached`]) takes one of these and no text, so no sentence of a stop of the lease,
/// or any other cause's, can be given to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotReached {
    /// The host did not answer a dial or a read in time.
    NoAnswerInTime,
    /// The host did not say which environment it is.
    EnvironmentNotSaid,
    /// The host did not open the connection in time.
    ConnectionNotOpenedInTime,
    /// The host did not open the session in time.
    SessionNotOpenedInTime,
    /// The host opened a connection that holds no session.
    NoSessionOpened,
    /// This connection cannot be opened a second time.
    NoSecondConnection,
}

impl NotReached {
    /// The sentence that tells this cause.
    pub(crate) const fn words(self) -> &'static str {
        match self {
            Self::NoAnswerInTime => "the host did not answer in time",
            Self::EnvironmentNotSaid => "the host did not say which environment it is",
            Self::ConnectionNotOpenedInTime => "the host did not open the connection in time",
            Self::SessionNotOpenedInTime => "the host did not open the session in time",
            Self::NoSessionOpened => "the host opened a connection for no session",
            Self::NoSecondConnection => {
                "this application cannot open a second connection to this host"
            }
        }
    }
}

/// A client error that is no answer of a host's, which is the only kind the helpers for a host that
/// was not reached take ([`Unopened::unreached_by`], [`Unopened::lost`]). A stop of the lease
/// reaches a client as the host's own answer ([`kr_client::ClientError::Host`]), so a stop's
/// sentence cannot be held here: [`Self::of`] gives a host's answer back and holds nothing else of
/// it.
#[derive(Debug)]
pub(crate) struct Unanswered(kr_client::ClientError);

impl Unanswered {
    /// The error as one that is no answer of a host's, or the host's answer when it is one.
    pub(crate) fn of(
        error: kr_client::ClientError,
    ) -> std::result::Result<Self, kr_protocol::error::ProtocolError> {
        match error {
            kr_client::ClientError::Host(answer) => Err(answer),
            other => Ok(Self(other)),
        }
    }
}

/// Why a dial or a call did not get its connection to a paired host.
///
/// The cause is made where it is known and carried on unchanged: no text for a person is chosen
/// from an error's code or words after that place, because one code stands for several causes.
/// The host refuses a connection it cannot take with the code it also uses for a supervision, work
/// in another session and a resource that is short, and a host that did not answer is told with it
/// too.
#[derive(Debug)]
pub enum Unopened {
    /// The host answered, and refused the request named: it is in contact, and the refusal is its
    /// own. Or the host refused the connection itself at the handshake (named
    /// [`Asked::Connection`]), a version or a pairing, which is its decision about this device. Or
    /// this device could not give the host the lease its organisation signs for it, which a host
    /// that holds none refuses everything for, and the words are the reason.
    Refused(Asked, CommandError),
    /// The host refused the connection itself because this computer holds as many connections to
    /// it as it allows and the host has heard from every one of them lately: the host cannot take
    /// another for now. It is in contact. The refusal comes from the host's id-0 error that the
    /// session kept ([`Self::of_connection`]), and no other refusal is this one.
    HostFull,
    /// This application's own budget of connections to the host is used ([`crate::places`]): no
    /// connection was made and the host was asked nothing.
    BudgetFull,
    /// The host refused the connection itself at its admission, for a reason that is not its
    /// bound: an authority that was withdrawn since the handshake, or a daemon that has stopped
    /// while its listener still accepts. The connection is as good as lost, so every dialer does
    /// what it does when a connection is lost, and the host's words are the reason that a person
    /// reads while that stays so. It is made in [`Self::of_refused_connection`] and nowhere else,
    /// and it carries the host's words and not its code: a command that needed the connection is
    /// answered as it is when a connection is lost ([`Self::into_error`]).
    NotAdmitted(HostWords),
    /// The host could not be reached, did not answer in time, or failed in a way that is no
    /// refusal of the host's.
    Unreached(CommandError),
    /// The host answered, and this application could not read the answer: a member or a value that
    /// this application's types do not know, or any other failure to read what arrived. The host is
    /// unread and not lost: no time or other connection mends it, and it is no refusal of the
    /// host's. It carries how the releases fit only where the difference of releases explains the
    /// failure (an answer unread for its shape, from a host that said it is of another level);
    /// unknown and the same level give no advice. It is made in `Unopened::of_unreadable_answer` and
    /// nowhere else.
    Unread(CommandError),
}

impl Unopened {
    /// A host that was not reached, for one of this application's own causes ([`NotReached`]). It
    /// takes no text, so a route that holds a stop of the lease cannot be given the failure of a host
    /// that did not answer, whose action is a wait: a stop goes through [`Self::of_stop`], and
    /// another cause of a failure through the constructor of its own ([`Self::unreached_by`],
    /// [`Self::lost`]), which take a client error that is no answer of a host's ([`Unanswered`]).
    pub(crate) fn unreached(cause: NotReached) -> Self {
        Self::Unreached(CommandError::unavailable(cause.words()))
    }

    /// A host that was not reached for the reason a client error says, which is no host's answer.
    pub(crate) fn unreached_by(error: Unanswered) -> Self {
        Self::Unreached(CommandError::unavailable(error.0.said().into_string()))
    }

    /// The ONE conversion of a stop of the lease into what a route shows: its words and the action
    /// the stop says, which no other value stands in for. How the route holds it is `held`.
    pub(crate) fn of_stop(
        error: kr_protocol::error::ProtocolError,
        action: kr_client::retry::UserAction,
        held: HeldAs,
    ) -> Self {
        let mut failure = match held {
            HeldAs::Refused => CommandError::from(error),
            HeldAs::Waited => CommandError::unavailable(error.message),
        };
        failure.user_action = action.as_str().into();
        match held {
            HeldAs::Refused => Self::Refused(Asked::Connection, failure),
            HeldAs::Waited => Self::Unreached(failure),
        }
    }

    /// What a failed read of an answer that the host gave in the open says, once the host has said
    /// which release it is (`fit`): the host answered and this application could not read the
    /// answer, so it is [`Self::Unread`] whatever the failure was, and never a host that was not
    /// reached. How the releases fit rides with it only where the release is why: an answer that
    /// cannot be read for its shape from a host of another level ([`crate::fit::unread`]). The
    /// class of the decode failure is read from the decoder's own error, never from words.
    #[must_use]
    pub(crate) fn of_unreadable_answer(fit: Fit, error: kr_cbor::CborError) -> Self {
        Self::Unread(crate::fit::unread(fit, error))
    }

    /// What a failed read of the opening of the connection says, when it is no refusal of the
    /// connection itself ([`Self::of_connection`]): what [`Self::of_read`] says, and, where the
    /// host is of an earlier release (`fit`) and refuses the opening as a method that it does not
    /// offer ([`refused_as_a_missing_method`]), the fit too. No other refusal and no other failure
    /// carries it.
    #[must_use]
    pub(crate) fn of_opening(fit: Fit, error: kr_client::ClientError) -> Self {
        let method_missing = fit == Fit::Older && refused_as_a_missing_method(&error);
        match Self::of_read(Asked::SessionOpen, error) {
            Self::Refused(asked, refusal) if method_missing => {
                Self::Refused(asked, refusal.with_version_fit(fit))
            }
            other => other,
        }
    }

    /// How the host's release compared with this application's, when the data proves that the
    /// difference explains this failure: an answer that this application could not read for its
    /// shape ([`Self::Unread`]), or the host's refusal of the opening as a method that a host of an
    /// earlier release does not have. Every other failure says unknown, because a difference of
    /// releases does not explain it: a time-out, a lost transport, a refusal of the connection
    /// at its admission (the host's bound, the host's words, this application's own budget), a stop
    /// of the lease, an answer that the host ended, and any other refusal.
    #[must_use]
    pub fn fit(&self) -> Fit {
        match self {
            Self::Refused(_, error) | Self::Unreached(error) | Self::Unread(error) => {
                error.version_fit
            }
            Self::NotAdmitted(_) | Self::HostFull | Self::BudgetFull => Fit::Unknown,
        }
    }

    /// This failure, as one that carries `fit`, for a case that needs a failure that says how the
    /// releases fit without the open that makes one. A failure that no difference of releases
    /// explains carries none, so the refusals at admission are left as they are.
    #[cfg(test)]
    pub(crate) fn with_fit(self, fit: Fit) -> Self {
        match self {
            Self::Refused(asked, error) => Self::Refused(asked, error.with_version_fit(fit)),
            Self::Unreached(error) => Self::Unreached(error.with_version_fit(fit)),
            Self::Unread(error) => Self::Unread(error.with_version_fit(fit)),
            kept @ (Self::NotAdmitted(_) | Self::HostFull | Self::BudgetFull) => kept,
        }
    }

    /// What a failed dial of the link says.
    #[must_use]
    pub fn of_link(error: LinkError) -> Self {
        match error {
            LinkError::Refused(refusal) => {
                Self::Refused(Asked::Connection, CommandError::from(refusal))
            }
            // The host was reachable and was not asked for anything: the device could not give it
            // the lease it needs, or the account it was to be opened under left, and the words say
            // why.
            LinkError::Membership(refusal, action) => {
                Self::of_stop(refusal, action, HeldAs::Refused)
            }
            // The host refused the connection itself while the lease it needs was being
            // presented, and its refusal is what the session kept: the same cause as one that
            // the first call on the connection reads.
            LinkError::ConnectionRefused(refusal) => Self::of_refused_connection(refusal),
            // This application's own budget refused the dial, so no host was asked.
            LinkError::Declined(_) => Self::BudgetFull,
            other
            @ (LinkError::Lost(_) | LinkError::Configuration(_) | LinkError::Selection(_)) => {
                Self::Unreached(CommandError::unavailable(other.said().into_string()))
            }
        }
    }

    /// What a failed read of `asked` says: a refusal of that request when the host sent an error,
    /// and otherwise that the host was not reached.
    #[must_use]
    pub fn of_read(asked: Asked, error: kr_client::ClientError) -> Self {
        match Unanswered::of(error) {
            Err(answer) => Self::Refused(
                asked,
                CommandError::from(kr_client::ClientError::Host(answer)),
            ),
            Ok(silence) => Self::lost(silence),
        }
    }

    /// What a failed read of `asked` over `session` says: the host's refusal of the connection
    /// when `error` is it ([`Self::of_connection`]), and otherwise what [`Self::of_read`] says.
    #[must_use]
    pub fn of_call(session: &Session, asked: Asked, error: kr_client::ClientError) -> Self {
        Self::of_connection(session, &error).unwrap_or_else(|| Self::of_read(asked, error))
    }

    /// The host's refusal of the connection `session` runs on, when `error` is it. The session
    /// keeps the first error the host answered with request identifier zero, which no request of
    /// this application carries, and answers every call with it, so only the session can tell that
    /// refusal from a refusal of a request.
    #[must_use]
    pub fn of_connection(session: &Session, error: &kr_client::ClientError) -> Option<Self> {
        let kr_client::ClientError::Host(refusal) = error else {
            return None;
        };
        Self::of_kept_refusal(session.connection_refusal(), refusal)
    }

    /// The link error that carries the host's refusal of the connection `session` runs on, when the
    /// session kept one: the form in which a dial that a lease's keeper stopped holds it, which
    /// [`Self::of_link`] gives its meaning. The session's kept refusal is asked for here and
    /// nowhere else.
    #[must_use]
    pub(crate) fn refusal_kept_by(session: &Session) -> Option<LinkError> {
        session
            .connection_refusal()
            .map(LinkError::ConnectionRefused)
    }

    /// The host's refusal of a connection, when `refusal` is the one that the connection's owner
    /// kept as the host's answer to the connection itself (`kept`, as a session or a wire keeps
    /// it), and not a refusal of a request.
    #[must_use]
    pub fn of_kept_refusal(
        kept: Option<kr_protocol::error::ProtocolError>,
        refusal: &kr_protocol::error::ProtocolError,
    ) -> Option<Self> {
        (kept.as_ref() == Some(refusal)).then(|| Self::of_refused_connection(refusal.clone()))
    }

    /// What the host's refusal of a connection at its admission means, for every dialer: the one
    /// function that reads such a refusal, as a session or a wire kept it
    /// ([`Self::of_kept_refusal`]).
    ///
    /// - The host's bound is [`Self::HostFull`]: the host cannot take another connection for now,
    ///   and the dialer asks again as it does for any cause that time may mend.
    /// - Any other refusal is [`Self::NotAdmitted`]: the connection is lost, as it was when the
    ///   host's refusal was not read, and the host's words are why.
    ///
    /// A refusal at the handshake (a version, a pairing) is no refusal at admission: it is the
    /// host's decision about this device, and [`Self::of_link`] gives it as such. A refusal of a
    /// request on an open connection stays that request's own refusal.
    ///
    /// The code of the refusal is read here and nowhere else.
    #[must_use]
    pub fn of_refused_connection(refusal: kr_protocol::error::ProtocolError) -> Self {
        if refusal.code == kr_protocol::error::ErrorCode::ResourceUnavailable {
            Self::HostFull
        } else {
            Self::NotAdmitted(HostWords::of(refusal))
        }
    }

    /// Whether the cause is one that time or another connection may mend, so that a caller that
    /// waits asks again: a host that was not reached, that has no room for this computer's
    /// connection or that refused the connection at its admission, this computer's own budget used,
    /// or a refusal of a request whose code is for now. Any other refusal is the host's decision.
    #[must_use]
    pub fn for_now(&self) -> bool {
        match self {
            Self::Unreached(_) | Self::NotAdmitted(_) | Self::HostFull | Self::BudgetFull => true,
            Self::Refused(_, refusal) => crate::standing::transient(refusal.code),
            // A host of a later level answers the same again: nothing but an update mends it.
            Self::Unread(_) => false,
        }
    }

    /// A read that failed for a reason that is no answer of the host's: the host was not reached.
    #[must_use]
    pub(crate) fn lost(error: Unanswered) -> Self {
        Self::Unreached(CommandError::from(error.0))
    }

    /// The failure, as a command that needed the connection answers with it. A connection that the
    /// host did not admit is a connection lost, with the host's words: the code that the host
    /// refused it with is for that connection and not for the command.
    #[must_use]
    pub fn into_error(self) -> CommandError {
        match self {
            Self::Refused(_, error) | Self::Unreached(error) | Self::Unread(error) => error,
            Self::NotAdmitted(words) => CommandError::unavailable(words.words),
            Self::HostFull => crate::places::host_full_error(),
            Self::BudgetFull => crate::places::full_error(),
        }
    }
}

impl From<Unopened> for CommandError {
    fn from(unopened: Unopened) -> Self {
        unopened.into_error()
    }
}

/// What the interface is told about the connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConnectionState {
    /// True while a session is live.
    pub connected: bool,
    /// The environment the connection belongs to, when there is one.
    pub environment_id: Option<String>,
    /// Why there is no connection, in plain words, when there is none.
    pub reason: Option<String>,
    /// What this connection may do, when it is live.
    ///
    /// The connection is to the host on this machine, over its own socket, which authenticated the
    /// operating-system user this application runs as: the host's owner, whose authority is every
    /// action. A control whose visibility turns on a right is shown from this, and the host checks
    /// the right again when the action arrives.
    pub rights: Option<Vec<kr_protocol::rights::ActionRight>>,
    /// True while the live connection is to a host this device is paired with, and false for the
    /// host on this machine and when there is no connection.
    ///
    /// A file this application uploads goes to the host on this machine. A host this device is
    /// paired with takes no file from it, so the page offers no attachment over one.
    pub paired: bool,
    /// True while the live connection is to a host this device is paired with under a grant that
    /// answers to an organisation, and false for every other host, the one on this machine included,
    /// and when there is no connection.
    ///
    /// The account signed in decides who a device's uploads and drafts belong to on such a host and
    /// on no other, so the page that follows the account's changes reads this.
    pub organisation: bool,
    /// How many times, since this application started, a connection the host withdrew has been
    /// replaced by one it admits. A request refused on the withdrawn connection was answered with a
    /// failure just before the replacement, so the page says so whenever this grows.
    pub replaced: u64,
    /// While no connection is held and a try to reach the host in use has run past `SLOW_TRY`
    /// without ending, which kind of host that try is for; null otherwise. The field describes one
    /// published revision of the state: a revision that shows a mark can still be delivered after
    /// the owner has cleared its own state, so a mark read here can be one the owner has dropped.
    ///
    /// Null proves nothing: a try can be running with no mark. A mark is taken only when the
    /// standing words are those of a host that was not reached (a try that failed, or a connection
    /// that ended with nothing refused: an unreached attempt), so a choice's first try and a try
    /// that follows other words (the host's own answer, or words this application wrote) never
    /// show one, and a try shorter than `SLOW_TRY` shows none. The mark comes off in the commit
    /// that writes the try's result or finds nothing to reach, when the task that runs the try
    /// unwinds from a panic, and in any other write of the reason; between the end of the try and
    /// that commit it still shows. The reason is not changed while the mark shows. A try for the
    /// host on this machine has no bound of its own, so an eligible mark can remain indefinitely
    /// while that host holds its socket open and sends nothing; another state change (a new
    /// choice, a forget or another write of the reason) can still clear it. A try for a paired
    /// host runs under three timeouts of 20 seconds, one after another (the dial, the host's
    /// information and the open of the connection); that is no promise that the try ends within
    /// 60 seconds by the wall clock.
    pub still_reaching: Option<Reaching>,
    /// How the release of the host that this state describes compares with this application's,
    /// while no connection is held and only where the last try failed in a way that the difference
    /// explains ([`Unopened::fit`]). A connection that is held says none: a difference of releases
    /// alone says nothing. It belongs to that host and that try alone: another choice, a forget
    /// and a try that follows start from unknown. It is left out when it is the same or unknown,
    /// because then it says nothing.
    #[serde(skip_serializing_if = "Fit::says_nothing")]
    pub version_fit: Fit,
}

/// Which kind of host a try that is still running is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reaching {
    /// A host this device is paired with.
    Paired,
    /// The host on this machine.
    Local,
}

impl ConnectionState {
    /// The state of an application that has not reached a host.
    #[must_use]
    pub fn unreachable(reason: impl Into<String>) -> Self {
        Self {
            connected: false,
            environment_id: None,
            reason: Some(reason.into()),
            rights: None,
            paired: false,
            organisation: false,
            replaced: 0,
            still_reaching: None,
            version_fit: Fit::Unknown,
        }
    }

    /// The state of a live connection to the host on this machine, in `environment_id`.
    #[must_use]
    pub fn owner(environment_id: EnvironmentId) -> Self {
        Self {
            connected: true,
            environment_id: Some(environment_id.to_string()),
            reason: None,
            rights: Some(kr_protocol::rights::ActionRight::ALL.to_vec()),
            paired: false,
            organisation: false,
            replaced: 0,
            still_reaching: None,
            version_fit: Fit::Unknown,
        }
    }

    /// The state of a live connection to a host this device is paired with, in `environment_id`,
    /// with the rights its grant carries, and whether the grant answers to an organisation.
    #[must_use]
    pub fn paired(
        environment_id: EnvironmentId,
        rights: Vec<kr_protocol::rights::ActionRight>,
        organisation: bool,
    ) -> Self {
        Self {
            connected: true,
            environment_id: Some(environment_id.to_string()),
            reason: None,
            rights: Some(rights),
            paired: true,
            organisation,
            replaced: 0,
            still_reaching: None,
            version_fit: Fit::Unknown,
        }
    }

    /// The state of a live connection, with the rights its standing gives.
    #[must_use]
    pub fn of(connection: &Connection) -> Self {
        match &connection.standing {
            Standing::Owner => Self::owner(connection.environment_id),
            Standing::Paired { rights, host, .. } => Self::paired(
                connection.environment_id,
                rights.clone(),
                host.proposed_grant.organisation.as_ref().is_some(),
            ),
        }
    }
}

/// Connects to the controller on this machine.
///
/// # Errors
///
/// Returns why there was no connection: no controller to reach or its endpoint belonging to
/// another user ([`Unopened::Unreached`]), or the controller refusing the connection, as when the
/// two builds share no protocol major ([`Unopened::Refused`]).
pub async fn connect_local() -> std::result::Result<Connection, Unopened> {
    Ok(connect_local_once()
        .await?
        .reopening(Arc::new(|| Box::pin(connect_local_once()))))
}

/// Connects to the controller that listens at `endpoint`, in place of the one this machine's paths
/// name.
///
/// The connection is opened again at the same endpoint, where [`connect_local`] finds the paths
/// again. A caller whose host is not at the user's own endpoint, such as a suite that runs one on
/// a tree of its own, reaches the same connection and the same refusals through it.
///
/// # Errors
///
/// As [`connect_local`], bar the paths.
#[cfg(feature = "testing")]
pub async fn connect_local_at(endpoint: &Endpoint) -> std::result::Result<Connection, Unopened> {
    let endpoint = endpoint.clone();
    Ok(dial_local(&endpoint).await?.reopening(Arc::new(move || {
        let endpoint = endpoint.clone();
        Box::pin(async move { dial_local(&endpoint).await })
    })))
}

/// One connection to the controller on this machine, that cannot be opened again from.
async fn connect_local_once() -> std::result::Result<Connection, Unopened> {
    let absent = |error: &dyn std::fmt::Display| {
        Unopened::Unreached(CommandError::unavailable(format!(
            "no host on this machine: {error}"
        )))
    };
    let paths = kr_ipc::paths::HostPaths::discover().map_err(|error| absent(&error))?;
    let environment_id = paths
        .open_environment_id()
        .map_err(|error| absent(&error))?;
    let endpoint = paths
        .environment(environment_id)
        .controller_endpoint()
        .map_err(|error| absent(&error))?;
    dial_local(&endpoint).await
}

/// One connection to the controller at `endpoint`, that cannot be opened again from.
async fn dial_local(endpoint: &Endpoint) -> std::result::Result<Connection, Unopened> {
    let build = build_id().map_err(Unopened::Unreached)?;
    let transport = kr_client::ipc::IpcTransport::connect_app(endpoint, build)
        .await
        .map_err(of_local_dial)?;
    Connection::over(transport).map_err(Unopened::Unreached)
}

/// What a failed dial of the controller on this machine says. A reply of the controller's (it
/// refused the connection, or answered with something this build cannot take) is a refusal of the
/// connection; an end, a path that is not there and a fault of this side's own are a host that was
/// not reached.
fn of_local_dial(error: kr_client::error::ClientError) -> Unopened {
    use kr_ipc::error::ErrorSource;

    match error {
        kr_client::error::ClientError::Ipc(ipc) if ipc.comes_from() == ErrorSource::Reply => {
            Unopened::Refused(
                Asked::Connection,
                CommandError::from(kr_client::error::ClientError::Ipc(ipc)),
            )
        }
        other => Unopened::Unreached(absent_host(other)),
    }
}

/// Names the ordinary case of no host running before it reaches the window.
///
/// A socket that is not there, or that nothing is listening on, is not a fault in either build: it
/// is what this machine looks like before the host is started. The window has to say something,
/// and "no such file or directory" is the operating system talking about a path the person never
/// chose. Every other failure keeps its own words, because they describe something that did go
/// wrong.
fn absent_host(error: kr_client::error::ClientError) -> CommandError {
    if let kr_client::error::ClientError::Ipc(kr_ipc::IpcError::Socket { source, .. }) = &error
        && matches!(
            source.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
        )
    {
        return CommandError::unavailable("no host on this machine");
    }
    CommandError::from(error)
}

/// What one attempt to reach a host came to.
#[derive(Debug)]
pub enum Attempt {
    /// The host answered, and this is the connection to it.
    Reached(Connection),
    /// The host did not answer, and why.
    Failed(Unopened),
    /// There is nothing to keep a connection to, so the task that keeps it ends.
    Nothing,
}

/// A connection the keeper supervises: the one the owner holds, the receiver of its events that
/// was taken before it was installed, the revision its installation was published as, and the
/// number it was installed as.
struct Supervised {
    connection: Connection,
    events: tokio::sync::broadcast::Receiver<kr_protocol::envelope::Notification>,
    revision: u64,
    link: u64,
}

/// Keeps a connection to a host for `choice`: reaches it with `attempt`, forwards what it
/// publishes, and when it ends, or the host does not answer, reaches it again.
///
/// The pause between attempts is the client library's reconnect backoff (section 23): jittered
/// exponential from 250 ms to 30 seconds, starting over once a connection has been stable. `first`
/// is told once the first attempt has ended either way. The task ends as soon as another host is
/// chosen: the owner takes a connection, or a record that there is none, only while this choice is
/// the one in force.
///
/// When the connection it supervised has ended and the owner holds another, a replacement the
/// host on this machine admitted, the keeper supervises that one and does not dial.
pub async fn keep<R, A, F>(
    app: AppHandle<R>,
    choice: u64,
    mut first: Option<tokio::sync::oneshot::Sender<()>>,
    mut attempt: A,
) where
    R: Runtime,
    A: FnMut() -> F + Send,
    F: std::future::Future<Output = Attempt> + Send,
{
    // The first wait is spread, so that the devices of a host that lost its network do not all dial
    // at one instant.
    let mut backoff = kr_client::reconnect::ReconnectLoop::spreading_first_wait();
    // The connection supervised last, which the owner may still hold.
    let mut last: Option<Arc<Session>> = None;
    loop {
        let owner = Arc::clone(app.state::<AppState>().contact_owner());
        let mut next = None;
        match tried(&owner, choice, attempt()).await {
            Attempt::Nothing => return,
            Attempt::Reached(connection) => {
                let kept = connection.clone();
                // Before the connection is announced to anything, so that nothing the host sends
                // on it can come before the subscription: an event sent to a connection nobody
                // listens on yet is lost to the page.
                let events = connection.session().events();
                let reached = owner.reached(choice, last.as_ref(), connection);
                match reached.value {
                    Reach::Reached(link) => {
                        next = Some(Supervised {
                            connection: kept,
                            events,
                            revision: reached.revision,
                            link,
                        });
                    }
                    Reach::StaleChoice(_) => return,
                    Reach::SlotBusy(_) => {}
                }
            }
            Attempt::Failed(unopened) => {
                if failed_try(&owner, choice, last.as_ref(), unopened) == Wrote::StaleChoice {
                    return;
                }
                if let Some(first) = first.take() {
                    let _ = first.send(());
                }
            }
        }
        if let Some(supervised) = next {
            last = Some(supervise(&app, choice, supervised, &mut first, &mut backoff).await);
        }
        // A replacement admitted while this connection was supervised is supervised as it is, and
        // the owner is asked again when that one ends.
        loop {
            #[cfg(feature = "testing")]
            owner.before_adopting().await;
            match owner.adopt(choice, last.as_ref()) {
                Adopt::Stale => return,
                Adopt::None => break,
                Adopt::Candidate {
                    connection,
                    events,
                    revision,
                    link,
                } => {
                    let supervised = Supervised {
                        connection,
                        events,
                        revision,
                        link,
                    };
                    last =
                        Some(supervise(&app, choice, supervised, &mut first, &mut backoff).await);
                }
            }
        }
        tokio::time::sleep(backoff.disconnected()).await;
    }
}

/// Writes what a failed attempt for `choice` came to: how contact with the host stands, the words a
/// person reads, and what those words are the words of, all read from the one failure.
pub(crate) fn failed_try(
    owner: &ContactOwner,
    choice: u64,
    last: Option<&Arc<Session>>,
    unopened: Unopened,
) -> Wrote {
    let outcome = Outcome::of(&unopened);
    let cause = Cause::of(&unopened);
    let fit = unopened.fit();
    let reason = unopened.into_error().message;
    owner
        .failed(choice, last, outcome, cause, fit, &reason)
        .value
}

/// Runs `attempt` for `choice`, and tells the owner when it has run past [`SLOW_TRY`] without an
/// answer, so that the page can say that the try is still running. The mark comes off when the try
/// ends with nothing to keep a connection to, and the words and the state a result writes take it
/// off with them. Nothing here ends the try or waits for it longer than it takes.
pub(crate) async fn tried<F: std::future::Future<Output = Attempt>>(
    owner: &ContactOwner,
    choice: u64,
    attempt: F,
) -> Attempt {
    // Declared before the attempt's future is pinned, so that it is dropped after that future.
    let _gave_up = GaveUpOnPanic { owner, choice };
    tokio::pin!(attempt);
    let done = tokio::select! {
        biased;
        done = &mut attempt => done,
        () = tokio::time::sleep(SLOW_TRY) => {
            drop(owner.try_is_slow(choice));
            attempt.await
        }
    };
    if matches!(done, Attempt::Nothing) {
        drop(owner.try_gave_up(choice));
    }
    done
}

/// Takes the mark of a slow try off the line when the task that runs the try unwinds from a
/// panic. It acts only in a drop that runs while a panic unwinds: a try that returns and a task that
/// is aborted drop it with no panic in flight, and an abort comes with the end or the replacement of
/// the choice, which writes the line itself. Its write goes through the owner's commit, whose lock
/// recovers a poisoned lock.
struct GaveUpOnPanic<'a> {
    owner: &'a ContactOwner,
    choice: u64,
}

impl Drop for GaveUpOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            drop(self.owner.try_gave_up(self.choice));
        }
    }
}

/// Supervises one connection the owner holds until it ends, and returns its session.
async fn supervise<R: Runtime>(
    app: &AppHandle<R>,
    choice: u64,
    supervised: Supervised,
    first: &mut Option<tokio::sync::oneshot::Sender<()>>,
    backoff: &mut kr_client::reconnect::ReconnectLoop,
) -> Arc<Session> {
    let state = app.state::<AppState>();
    let owner = Arc::clone(state.contact_owner());
    let Supervised {
        connection,
        events,
        revision,
        link,
    } = supervised;
    let session = connection.session();
    let environment_id = connection.environment_id();
    let paired_host = match connection.standing() {
        Standing::Paired { host, .. } => Some(host.host_device_id),
        Standing::Owner => None,
    };
    let paired_device = match connection.standing() {
        Standing::Paired { device_id, .. } => Some(*device_id),
        Standing::Owner => None,
    };
    // A host whose grant answers to an organisation holds this device's lease only while the
    // device keeps it fresh.
    let leased = match connection.standing() {
        Standing::Paired { host, .. } if host.proposed_grant.organisation.as_ref().is_some() => {
            Some((**host).clone())
        }
        _ => None,
    };
    drop(connection);
    // The state that announces the connection comes before what the host sends on it. The wait is a
    // bound on a delay, not an authority: every event carries the revision it follows, and the
    // page holds an event until it has applied that revision.
    let _ = owner
        .emitted_through(revision, owner.state_first_within())
        .await;
    // A host that is reached again is asked once more for what a call left owed it.
    if let (Some(host), Some(calls)) = (paired_host, app.try_state::<crate::voice::Calls>()) {
        calls.host_reached(host, environment_id, Arc::clone(&session));
    }
    // The uploads that waited for a connection resume on it, and what a restart left is read
    // against the host's own record.
    if let Some(device_id) = paired_device {
        // On a host that answers to an organisation what is kept belongs to the account signed in;
        // while none is, the connection is ending and nothing kept is acted on.
        // A delayed supervisor cannot authorise its own saved connection.
        let captured = state.capture_sweep(device_id, environment_id, link, &session);
        if let Ok(account) = state.account_of(leased.is_some()).await {
            let paired = crate::open_transfers::Paired {
                device_id,
                environment_id,
                account,
                session: Arc::clone(&session),
                link,
            };
            state.transfers().host_reached(paired.clone());
            // The drafts kept for sessions the host no longer lists are ended.
            if captured {
                let drafts = state.paired_drafts();
                // A draft of another device goes only while this is still the pairing the device holds
                // with the host; a read that fails is no authority to remove.
                let held = state.device().ok();
                tauri::async_runtime::spawn(async move {
                    let in_force = move || {
                        paired_host
                            .zip(held.as_ref())
                            .is_some_and(|(host, device)| {
                                device.paired_as(host).ok().flatten() == Some(device_id)
                            })
                    };
                    drafts.sweep_after_reach(paired, &in_force).await;
                });
            }
        }
    }
    if let Some(first) = first.take() {
        let _ = first.send(());
    }
    // The lease is kept for as long as the connection lasts, in this task: when the person chooses
    // another host or forgets this one, the task ends and the lease is no longer kept. When
    // something only a person can mend stops it, the connection says so and ends, and the next
    // attempt presents the lease first and says the same until it is mended.
    let leased = leased.and_then(|host| {
        let device = state.device().ok()?;
        let desk = device.leases()?.clone();
        let key = *device
            .pairing()
            .paired_identity_for(&host)
            .authorisation
            .public();
        Some((desk, host, key))
    });
    // A connection that did not last is not a recovery: a host that accepts and then closes is
    // waited for as one that does not answer.
    backoff.connected();
    let ended = forward_events(
        app.clone(),
        Arc::clone(&session),
        environment_id,
        events,
        revision,
    );
    tokio::pin!(ended);
    if let Some((desk, host, key)) = leased {
        let kept = desk.keep(&session, &host, key);
        tokio::select! {
            () = &mut ended => {}
            stopped = kept => {
                if let Some(stopped) = stopped {
                    // A stop is typed where it happens, in the words of why: an account that left
                    // or a lease that could not be given is a refusal, and a host that did not
                    // admit the connection is a loss. One the host ended needs no word to the
                    // person.
                    if stopped != LeaseStop::ConnectionEnded {
                        let (outcome, cause) = lease_stop_outcome(&session, &stopped);
                        drop(owner.lease_stopped(
                            choice,
                            &session,
                            outcome,
                            cause,
                            &stopped.to_string(),
                        ));
                    }
                    // A connection whose lease is not kept is let go, so the next one presents it
                    // first, after every stop that is reported.
                    session.close();
                }
                #[cfg(feature = "testing")]
                owner.at_the_stop(&session).await;
                // The connection is closed or closing, and ends the way any does.
                ended.await;
            }
        }
    } else {
        ended.await;
    }
    session
}

/// What a stop of the lease reads as for the owner, and what its words are the words of: the
/// refusal the session kept from the host, when it kept one, and otherwise the reason the lease
/// stopped.
pub(crate) fn lease_stop_outcome(session: &Session, stopped: &LeaseStop) -> (Outcome, Cause) {
    let unopened = Unopened::of_link(crate::lease::failed_on(session, stopped));
    (Outcome::of(&unopened), Cause::of(&unopened))
}

/// What the end of the connection `session` runs on reads as for the owner, and what its words are
/// the words of: an end this device made, or a refusal the session kept, is the answer of someone
/// and any other end is a loss.
pub(crate) fn end_outcome(session: &Session) -> (Outcome, Cause) {
    lease_stop_outcome(session, &LeaseStop::ConnectionEnded)
}

/// Keeps the connection to the host on this machine, as the application's host: it is reached, and
/// reached again when it ends, until another host is chosen.
///
/// # Errors
///
/// Returns why the choice could not be made.
pub fn reach_host_on_this_machine<R, A, F>(app: &AppHandle<R>, attempt: A) -> Result<()>
where
    R: Runtime,
    A: FnMut() -> F + Send + 'static,
    F: std::future::Future<Output = Attempt> + Send + 'static,
{
    let handle = app.clone();
    app.state::<AppState>().choose_host(
        "this application is reaching the host on this machine",
        move || {
            Ok(Started {
                target: Target::Local,
                spawn: Box::new(move |choice| {
                    tauri::async_runtime::spawn(keep(handle, choice, None, attempt))
                }),
            })
        },
    )
}

/// One attempt to reach the controller on this machine.
pub async fn this_machines_host() -> Attempt {
    match connect_local().await {
        Ok(connection) => Attempt::Reached(connection),
        Err(error) => Attempt::Failed(error),
    }
}

/// One host notification, in the shape the interface reads.
#[derive(Clone, Debug, Serialize)]
pub struct PublishedEvent {
    /// The environment of the host it came from. The page drops an event of a host it no longer
    /// uses, so one still on its way when the host changed is not taken for the new host's.
    pub host: String,
    /// The stream it belongs to.
    pub stream_id: String,
    /// Its position in that stream.
    pub sequence: String,
    /// What happened.
    pub event_type: String,
    /// The payload, as JSON.
    pub payload: serde_json::Value,
    /// The revision of the connection state this event follows: the page holds the event until it
    /// has applied that revision, so it never sees a host's first events before the state that
    /// announces the host.
    pub revision: u64,
}

/// Reads an event payload into the shape the page reads.
///
/// The payload of an event is the canonical value the host sent, and its shape depends on the
/// event type. What crosses to the page is its JSON representation, which is the same form every
/// other answer arrives in. A payload that has no JSON representation is published as null beside
/// its event type, so the view still learns that the event happened and asks for a snapshot rather
/// than being handed something it cannot read.
fn read_payload(payload: &kr_protocol::envelope::ParamsValue) -> serde_json::Value {
    payload
        .to_typed::<serde_json::Value>()
        .unwrap_or(serde_json::Value::Null)
}

/// Waits for the question of whether the host withdrew a connection to end, if one is out.
async fn question_ended(asking: &mut Option<tauri::async_runtime::JoinHandle<()>>) {
    if let Some(asking) = asking.as_mut() {
        let _ = asking.await;
    }
}

/// Publishes the session's events to the window until the connection ends, and then says so.
///
/// `events` is the session's subscription, taken by the caller before anything could be sent on the
/// connection: a subscription made here, when this task first runs, would miss whatever the host
/// sent in between.
///
/// Every event carries the stream it came from, so a view that is showing one session can ignore
/// another's. A client that published events without their stream would leave each view guessing
/// whether an event was its own. When the connection ends the application is told it is not
/// connected, and its state says so, so a command made afterwards is refused as unconnected rather
/// than sent down a connection that is gone.
pub async fn forward_events<R: Runtime>(
    app: AppHandle<R>,
    session: Arc<Session>,
    host: EnvironmentId,
    mut events: tokio::sync::broadcast::Receiver<kr_protocol::envelope::Notification>,
    revision: u64,
) {
    let host = host.to_string();
    // The question of whether the host withdrew this connection, while one is out: one at a time.
    let mut asking: Option<tauri::async_runtime::JoinHandle<()>> = None;
    loop {
        let heard = tokio::select! {
            heard = events.recv() => heard,
            // The host refused a request on this connection as not permitted, or answered one with
            // an outcome it does not know. A host that withdrew what the connection was admitted
            // under refuses everything on it, tells a request it carried out meanwhile that what
            // became of it is not shown, and does not close it, so whether this is that is asked
            // of the host, over another connection, and nothing waits on the answer: events go on
            // being forwarded meanwhile. The question is asked one at a time. Its own refusal
            // raises no signal, and what other requests are answered so while it is out is the
            // same answer to it, not a new question.
            () = session.standing_in_doubt(), if asking.is_none() => {
                let app = app.clone();
                let session = Arc::clone(&session);
                asking = Some(tauri::async_runtime::spawn(async move {
                    app.state::<AppState>().replace_if_withdrawn(&session).await;
                }));
                continue;
            }
            () = question_ended(&mut asking), if asking.is_some() => {
                asking = None;
                let _ = tokio::time::timeout(
                    std::time::Duration::ZERO,
                    session.standing_in_doubt(),
                )
                .await;
                continue;
            }
            () = session.closed() => {
                // An account that left ended it, and says so: not that the connection was lost.
                // The end is typed where it is seen: an end this device made, or a refusal the
                // session kept, is a refusal in its words, and any other end is a loss from this
                // moment.
                let why = session
                    .transport()
                    .ended_by_this_device()
                    .map_or_else(
                        || "the connection to this host ended".to_owned(),
                        |end| end.error.message,
                    );
                let (outcome, cause) = end_outcome(&session);
                drop(
                    app.state::<AppState>()
                        .contact_owner()
                        .ended(&session, outcome, cause, &why),
                );
                return;
            }
        };
        match heard {
            Ok(notification) => {
                let published = PublishedEvent {
                    host: host.clone(),
                    payload: read_payload(&notification.payload),
                    stream_id: notification.stream_id.to_string(),
                    sequence: notification.sequence.to_string(),
                    event_type: notification.event_type.to_string(),
                    revision,
                };
                if app.emit(HOST_EVENT, published).is_err() {
                    return;
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                // The interface fell behind the host. Section 8 makes that a resynchronisation
                // rather than a gap to paper over, so the view is told to take a snapshot again
                // instead of receiving a stream with a hole in it.
                if app
                    .emit(
                        HOST_EVENT,
                        PublishedEvent {
                            host: host.clone(),
                            stream_id: String::new(),
                            sequence: String::new(),
                            event_type: "resync_required".to_owned(),
                            payload: serde_json::Value::Null,
                            revision,
                        },
                    )
                    .is_err()
                {
                    return;
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_declared_build_identity_is_valid() {
        let build = build_id().expect("a valid build identity");
        assert!(build.as_str().starts_with("kalareach-companion/"));
    }

    /// KR-REQ-11.48: a live connection to the host on this machine says what it may do, in the
    /// protocol's own names, so a control whose visibility turns on a right is decided from a fact
    /// rather than a guess; a lost connection says nothing about rights at all.
    #[test]
    fn a_live_local_connection_carries_every_right_and_a_lost_one_none() {
        let environment: EnvironmentId = "3f1a2c40-11aa-4b2c-9d3e-000000000001"
            .parse()
            .expect("an environment identity");
        let live = serde_json::to_value(ConnectionState::owner(environment)).expect("encodes");
        let rights: Vec<String> = serde_json::from_value(live["rights"].clone()).expect("a list");
        let every: Vec<String> = kr_protocol::rights::ActionRight::ALL
            .iter()
            .map(|right| {
                serde_json::to_value(right)
                    .expect("encodes")
                    .as_str()
                    .expect("a name")
                    .to_owned()
            })
            .collect();
        assert_eq!(rights, every);
        assert!(rights.contains(&"agent.prompt".to_owned()));
        assert_eq!(live["connected"], serde_json::Value::Bool(true));
        assert_eq!(
            live["environment_id"],
            serde_json::json!(environment.to_string())
        );

        let lost = serde_json::to_value(ConnectionState::unreachable("no host")).expect("encodes");
        assert_eq!(lost["rights"], serde_json::Value::Null);
    }

    /// A read that failed is the host's refusal when the host sent an error, and the host not
    /// reached otherwise: a visit draws the first as an answer and the second as lost contact.
    #[test]
    fn a_failed_read_is_a_refusal_only_when_the_host_sent_the_error() {
        use kr_protocol::error::{ErrorCode, ProtocolError};

        let sent = kr_client::ClientError::Host(ProtocolError::new(
            ErrorCode::StorageUnavailable,
            "the host cannot read its store",
        ));
        let Unopened::Refused(asked, refusal) = Unopened::of_read(Asked::AttentionRead, sent)
        else {
            panic!("an error the host sent is its refusal");
        };
        assert_eq!(asked, Asked::AttentionRead);
        assert_eq!(refusal.code, ErrorCode::StorageUnavailable);
        assert!(matches!(
            Unopened::of_read(
                Asked::AttentionRead,
                kr_client::ClientError::ConnectionEnded
            ),
            Unopened::Unreached(_)
        ));
    }

    /// A host that refuses the opening of a paired connection is read in the words it gave and
    /// no others, through the function that the open calls, for each way the releases fit: the
    /// refusal of an unlisted method carries no advice that was read from its words.
    #[test]
    fn a_refusal_of_the_opening_says_the_hosts_words_alone() {
        use kr_protocol::error::{ErrorCode, ProtocolError};

        let said = |fit: Fit, refusal: ProtocolError| match Unopened::of_opening(
            fit,
            kr_client::ClientError::Host(refusal),
        ) {
            Unopened::Refused(Asked::SessionOpen, error) => error.message,
            Unopened::Refused(asked, _) => panic!("the opening was refused, not {asked:?}"),
            Unopened::Unreached(_)
            | Unopened::Unread(_)
            | Unopened::NotAdmitted(_)
            | Unopened::HostFull
            | Unopened::BudgetFull => {
                panic!("a refusal the host sent")
            }
        };

        for fit in [Fit::Older, Fit::Newer, Fit::Same, Fit::Unknown] {
            let unlisted = ProtocolError::new(
                ErrorCode::PermissionDenied,
                kr_transport::actor::METHOD_NOT_AVAILABLE,
            );
            let told = said(fit, unlisted);
            assert!(
                told.ends_with(kr_transport::actor::METHOD_NOT_AVAILABLE),
                "{fit:?}: {told}"
            );
            assert!(!told.to_lowercase().contains("update"), "{fit:?}: {told}");
        }
    }

    /// An answer that this application cannot read is the host's answer and never a loss, whatever
    /// the fit says and whatever the failure is: a shape that its types do not know (a member, a
    /// variant, a text that an enumeration does not have, an extension), the bytes' own rules, a
    /// value of the wrong kind. The failure carries how the releases fit only for a shape that it
    /// does not know, from a host of another level; the same level and an unknown one give no
    /// advice, and neither does any failure that is not of the shape's class. The host answered, so
    /// it is answered and not read, for the host in use as for another host: neither lost nor in
    /// contact.
    #[test]
    fn an_answer_that_cannot_be_read_is_answered_not_read_and_says_the_fit_only_where_it_explains()
    {
        use crate::contact::{Cause, Outcome};
        use kr_cbor::CborError;

        let shapes = || {
            [
                CborError::UnknownField {
                    at: "an object".to_owned(),
                    field: "a_member_of_a_later_release".to_owned(),
                },
                CborError::UnknownVariant {
                    at: "an object".to_owned(),
                    tag: "kind".to_owned(),
                    variant: "a_variant_of_a_later_release".to_owned(),
                },
                CborError::UnnegotiatedExtension {
                    at: "an object".to_owned(),
                    extension: "an_extension_of_a_later_release".to_owned(),
                },
                CborError::UnknownValue,
            ]
        };
        let not_shapes = || {
            [
                CborError::EmptyInput,
                CborError::NonCanonical,
                CborError::Deserialize {
                    message: "a value of the wrong kind".to_owned(),
                },
            ]
        };

        for fit in [Fit::Older, Fit::Newer, Fit::Same, Fit::Unknown] {
            for (failure, of_a_shape) in shapes()
                .into_iter()
                .map(|failure| (failure, true))
                .chain(not_shapes().into_iter().map(|failure| (failure, false)))
            {
                let unread = Unopened::of_unreadable_answer(fit, failure.clone());
                assert!(
                    matches!(unread, Unopened::Unread(_)),
                    "{fit:?}: {failure:?}: {unread:?}"
                );
                assert_eq!(Cause::of(&unread), Cause::Answered);
                assert!(!unread.for_now(), "waiting does not mend it");
                let explained = if of_a_shape && fit.differs() {
                    fit
                } else {
                    Fit::Unknown
                };
                assert_eq!(
                    Outcome::of(&unread),
                    Outcome::Unread {
                        version_fit: explained
                    },
                    "answered, not read, whichever the host in use or another: {fit:?}: {failure:?}"
                );
                assert_eq!(unread.fit(), explained, "{fit:?}: {failure:?}");
                assert_eq!(
                    unread.into_error().version_fit,
                    explained,
                    "{fit:?}: {failure:?}"
                );
            }
        }
    }

    /// The refusal of the opening carries how the releases fit only where it is the refusal of a
    /// method, in the words that the host gives for a method it does not offer, and the host is
    /// known to be of an earlier release. A host of a later release, or of no known one, refuses
    /// the same, and says nothing of the releases. No other refusal does, and no other end of the
    /// opening does: a refusal for the host's own reason, a refusal that the code makes another
    /// cause, a connection that ended.
    #[test]
    fn the_opening_carries_the_fit_only_for_a_method_that_an_earlier_host_lacks() {
        use kr_protocol::error::{ErrorCode, ProtocolError};

        let refused =
            |code, words: &str| kr_client::ClientError::Host(ProtocolError::new(code, words));
        let missing = || {
            refused(
                ErrorCode::PermissionDenied,
                kr_transport::actor::METHOD_NOT_AVAILABLE,
            )
        };

        let older = Unopened::of_opening(Fit::Older, missing());
        assert!(
            matches!(older, Unopened::Refused(Asked::SessionOpen, _)),
            "{older:?}"
        );
        assert_eq!(older.fit(), Fit::Older);
        assert_eq!(older.into_error().version_fit, Fit::Older);

        for fit in [Fit::Newer, Fit::Same, Fit::Unknown] {
            let other = Unopened::of_opening(fit, missing());
            assert!(
                matches!(other, Unopened::Refused(Asked::SessionOpen, _)),
                "{fit:?}: {other:?}"
            );
            assert_eq!(other.fit(), Fit::Unknown, "{fit:?}");
        }
        for fit in [Fit::Older, Fit::Newer] {
            let others = [
                // The host's own reason: a grant that ended is not mended by an update.
                refused(ErrorCode::PermissionDenied, "this grant has ended"),
                refused(
                    ErrorCode::ResourceUnavailable,
                    kr_transport::actor::METHOD_NOT_AVAILABLE,
                ),
                refused(ErrorCode::InvalidArgument, "the request is not valid"),
                kr_client::ClientError::ConnectionEnded,
            ];
            for error in others {
                let other = Unopened::of_opening(fit, error);
                assert_eq!(other.fit(), Fit::Unknown, "{fit:?}: {other:?}");
            }
        }
    }

    /// A refusal of the connection at its admission, a stop of the lease, this application's own
    /// budget and a host that was not reached say nothing of how the releases fit, whatever the
    /// releases are: an update does not mend them.
    #[test]
    fn an_end_that_a_difference_of_releases_does_not_explain_carries_no_fit() {
        use kr_protocol::error::{ErrorCode, ProtocolError};

        let refusal = |code| ProtocolError::new(code, "the host's words");
        let ends = [
            Unopened::of_refused_connection(refusal(ErrorCode::ResourceUnavailable)),
            Unopened::of_refused_connection(refusal(ErrorCode::PermissionDenied)),
            Unopened::of_stop(
                refusal(ErrorCode::PermissionDenied),
                kr_client::retry::UserAction::Nothing,
                HeldAs::Refused,
            ),
            Unopened::of_stop(
                refusal(ErrorCode::PermissionDenied),
                kr_client::retry::UserAction::Nothing,
                HeldAs::Waited,
            ),
            Unopened::of_read(Asked::HostInfo, kr_client::ClientError::ConnectionEnded),
            Unopened::of_read(
                Asked::HostInfo,
                kr_client::ClientError::Host(refusal(ErrorCode::PermissionDenied)),
            ),
            Unopened::unreached(NotReached::NoAnswerInTime),
            Unopened::BudgetFull,
        ];
        for end in ends {
            let said = format!("{end:?}");
            assert_eq!(end.fit(), Fit::Unknown, "{said}");
            assert_eq!(end.into_error().version_fit, Fit::Unknown, "{said}");
        }

        // The same ends of the opening, once the host has said that its release differs: what was
        // learned is not attached to a failure that the difference does not explain.
        for fit in [Fit::Older, Fit::Newer] {
            for error in [
                kr_client::ClientError::ConnectionEnded,
                kr_client::ClientError::Host(refusal(ErrorCode::PermissionDenied)),
                kr_client::ClientError::Host(refusal(ErrorCode::ResourceUnavailable)),
                kr_client::ClientError::Host(refusal(ErrorCode::InvalidArgument)),
            ] {
                let end = Unopened::of_opening(fit, error);
                let said = format!("{fit:?}: {end:?}");
                assert_eq!(end.fit(), Fit::Unknown, "{said}");
                assert_eq!(end.into_error().version_fit, Fit::Unknown, "{said}");
            }
        }
    }

    /// The state's fit is told to the interface when it is older or newer and left out when it is
    /// the same or unknown. The case sets the member by hand; the state holds one only while no
    /// connection is held.
    #[test]
    fn the_state_says_the_fit_only_when_it_differs() {
        let environment: EnvironmentId = "3f1a2c40-11aa-4b2c-9d3e-000000000001"
            .parse()
            .expect("an environment identity");
        let says = |state: ConnectionState| {
            serde_json::to_value(state).expect("encodes")["version_fit"].clone()
        };
        let state = ConnectionState::paired(environment, Vec::new(), false);
        assert_eq!(says(state.clone()), serde_json::Value::Null);
        for (fit, said) in [(Fit::Older, "older"), (Fit::Newer, "newer")] {
            let told = ConnectionState {
                version_fit: fit,
                ..state.clone()
            };
            assert_eq!(says(told), serde_json::json!(said));
        }
        for fit in [Fit::Same, Fit::Unknown] {
            let told = ConnectionState {
                version_fit: fit,
                ..state.clone()
            };
            assert_eq!(says(told), serde_json::Value::Null);
        }
    }

    /// A connection says whether its host is one this device is paired with, because an
    /// attachment is offered only for the host on this machine: the path it is given is a path
    /// there.
    #[test]
    fn a_connection_says_whether_its_host_is_one_this_device_is_paired_with() {
        let environment: EnvironmentId = "3f1a2c40-11aa-4b2c-9d3e-000000000001"
            .parse()
            .expect("an environment identity");
        let here = serde_json::to_value(ConnectionState::owner(environment)).expect("encodes");
        assert_eq!(here["paired"], serde_json::Value::Bool(false));

        let there = serde_json::to_value(ConnectionState::paired(
            environment,
            vec![kr_protocol::rights::ActionRight::AgentPrompt],
            false,
        ))
        .expect("encodes");
        assert_eq!(there["paired"], serde_json::Value::Bool(true));
        assert_eq!(there["rights"], serde_json::json!(["agent.prompt"]));
        assert_eq!(there["organisation"], serde_json::Value::Bool(false));

        let lost = serde_json::to_value(ConnectionState::unreachable("no host")).expect("encodes");
        assert_eq!(lost["paired"], serde_json::Value::Bool(false));
        assert_eq!(lost["organisation"], serde_json::Value::Bool(false));
        assert_eq!(here["organisation"], serde_json::Value::Bool(false));
    }

    /// KR-REQ-10.01: what crosses to the WebView is a host event's payload as the native client
    /// validated and decoded it: a payload with a JSON form arrives as that JSON, and one without
    /// arrives as null beside its event type rather than as something the page cannot read.
    #[test]
    fn an_event_payload_reaches_the_page_as_json_or_as_null() {
        let published = serde_json::json!({
            "session_id": "0f1e2d3c",
            "state": "live",
            "cursor": 42,
            "changed": [true, null],
        });
        let payload = kr_protocol::envelope::ParamsValue::from_typed(&published)
            .expect("a canonical payload");
        assert_eq!(read_payload(&payload), published);

        let opaque =
            kr_protocol::envelope::ParamsValue::new(kr_cbor::CanonicalValue::Bytes(vec![1, 2, 3]));
        assert_eq!(read_payload(&opaque), serde_json::Value::Null);
    }

    /// KR-REQ-19.08: a command that needed a connection which the host did not admit is answered
    /// as it is when a connection is lost: with the code and the retry category of a host that
    /// cannot be reached for now, and with the host's words. The host's code is for the
    /// connection and not for the command, so it does not reach the page.
    #[test]
    fn a_command_that_needed_a_connection_the_host_did_not_admit_is_answered_as_a_lost_one() {
        use kr_protocol::error::{ErrorCode, ProtocolError, RetryCategory};

        for code in [
            ErrorCode::PermissionDenied,
            ErrorCode::HostNotConfigured,
            ErrorCode::ClockUntrusted,
        ] {
            let cause = Unopened::of_refused_connection(ProtocolError::new(
                code,
                "the authority of this device was withdrawn",
            ));
            assert!(matches!(cause, Unopened::NotAdmitted(_)), "{code:?}");
            let answer = cause.into_error();
            assert_eq!(answer.code, ErrorCode::ResourceUnavailable, "{code:?}");
            assert_eq!(answer.retry, RetryCategory::Transient, "{code:?}");
            assert_eq!(
                answer.message, "the authority of this device was withdrawn",
                "{code:?}: the host's words"
            );
        }
    }

    #[test]
    fn an_unreachable_host_carries_a_reason_and_no_environment() {
        let state = ConnectionState::unreachable("no host on this machine");
        assert!(!state.connected);
        assert_eq!(state.environment_id, None);
        assert_eq!(state.reason.as_deref(), Some("no host on this machine"));
    }

    /// The helper for a host that was not reached takes one of this application's own causes, and
    /// each tells the sentence that the call it replaced told before the set was closed. A host
    /// that was not reached is a wait.
    #[test]
    fn the_causes_of_a_host_not_reached_keep_their_sentences() {
        for (cause, words) in [
            (
                NotReached::NoAnswerInTime,
                "the host did not answer in time",
            ),
            (
                NotReached::EnvironmentNotSaid,
                "the host did not say which environment it is",
            ),
            (
                NotReached::ConnectionNotOpenedInTime,
                "the host did not open the connection in time",
            ),
            (
                NotReached::SessionNotOpenedInTime,
                "the host did not open the session in time",
            ),
            (
                NotReached::NoSessionOpened,
                "the host opened a connection for no session",
            ),
            (
                NotReached::NoSecondConnection,
                "this application cannot open a second connection to this host",
            ),
        ] {
            assert_eq!(cause.words(), words, "{cause:?}");
            let failure = Unopened::unreached(cause).into_error();
            assert_eq!(failure.message, words, "{cause:?}");
            assert_eq!(failure.user_action, "wait", "{cause:?}");
        }
    }

    /// A host's answer is not held as an error that is no answer of a host's, so a stop of the
    /// lease, which reaches a client as one, cannot be given to the helpers for a host that was not
    /// reached.
    #[test]
    fn a_hosts_answer_is_never_held_as_no_answer_of_a_host() {
        use kr_protocol::error::{ErrorCode, ProtocolError};

        let answer =
            ProtocolError::new(ErrorCode::PermissionDenied, "sign in to your account again");
        let given = Unanswered::of(kr_client::ClientError::Host(answer.clone()))
            .expect_err("a host's answer is given back");
        assert_eq!(given, answer);
        assert!(Unanswered::of(kr_client::ClientError::NoActionWindow).is_ok());
    }
}
