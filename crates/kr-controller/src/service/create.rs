//! Creating a session: its admission, its launch, its presentation and a replayed create.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kr_protocol::envelope::{ControlFrame, MutationRequest, ParamsValue};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::grant::{Grant, SessionSelector};
use kr_protocol::identity::WorkerProfile;
use kr_protocol::ids::{ActorId, SessionId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable};
use kr_protocol::session::{
    EnvironmentVariable, Presentation, SessionCreateParams, SessionCreateResult, SessionState,
};
use kr_protocol::worker::{EnvironmentOrigin, ReservationId, WorkerReady};
use tokio::sync::oneshot;

use crate::error::{ControllerError, Result};
use crate::given::{Given, Recorded};
use crate::registry::LaunchPhase;
use crate::supervision::{LaunchOutcome, WorkerLaunch};

use super::admission::Door;
use super::{Controller, encode, parse};

/// What a caller is told when it asks for a desktop this host does not have.
const NO_DESKTOP_TO_BIND: &str = "this host has no graphical login session to bind a session to; create it in the headless \
     user profile instead";

/// How long a create waits for its worker to report itself.
pub const RENDEZVOUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a caller of another door waits for a create's answer before it is told the outcome is
/// unknown.
///
/// The longest the daemon waits for a session's worker is a managed create's rendezvous, then its
/// shell's qualification, then the time the worker gives a shell it gave up on to end before it
/// says why (`worker_wait`), and a margin covers what comes before them: the reservation and the
/// start of the worker. A door that gave up sooner would answer that the outcome is unknown before
/// the reason the worker gives for a shell that never qualified could reach the caller.
pub const CREATE_WAIT: std::time::Duration = std::time::Duration::from_secs(
    worker_wait(kr_protocol::session::ShellMode::Managed).as_secs() + 15,
);

/// How long a create waits for its worker to report itself, or to say why it cannot.
///
/// A worker that launches a managed shell reports itself only once the shell has qualified, which
/// it gives a bound of its own. A worker that gives up on the shell closes the session and reports
/// why once the shell has ended, which it gives a bound as well. The create waits for all three, so
/// that when the worker gives up it is its reason the caller gets and not that the worker was late.
pub(super) const fn worker_wait(
    shell_mode: kr_protocol::session::ShellMode,
) -> std::time::Duration {
    match shell_mode {
        kr_protocol::session::ShellMode::Managed => std::time::Duration::from_secs(
            RENDEZVOUS_TIMEOUT.as_secs()
                + kr_worker::runtime::QUALIFICATION_DEADLINE.as_secs()
                + kr_worker::runtime::SHELL_END_BOUND.as_secs(),
        ),
        kr_protocol::session::ShellMode::NativeCompat => RENDEZVOUS_TIMEOUT,
    }
}

/// How long a create gives its worker to describe the session it has made, the wait for this
/// daemon's one link to the worker included.
///
/// Two exchanges, as a listing of sessions gives each worker: the link can be held by an exchange
/// of the daemon's own, which takes up to one, and the read then waits for its turn and for the
/// answer. A worker that has reported itself and then does not answer is not a reason to hold the
/// create for ever.
const CREATE_READ_PATIENCE: std::time::Duration =
    std::time::Duration::from_secs(super::workers::WORKER_EXCHANGE.as_secs() * 2);

/// Decides whose environment a session is started with, for a create that came through `door`.
///
/// Decided by where the create came through, what the client says it is and what the session is
/// for, and never by whether the request carries variables: a client that sends none is not
/// asking for the host's.
///
/// # Errors
///
/// A connection that declared itself the control daemon or a worker is not a source of sessions,
/// and is refused.
pub(super) fn decide_origin(door: Door, create: &SessionCreateParams) -> Result<EnvironmentOrigin> {
    match door {
        Door::Local(LocalClientKind::Controller | LocalClientKind::Worker) => {
            Err(ControllerError::PermissionDenied {
                detail: "a connection that declared itself the control daemon or a worker \
                         creates no session"
                    .to_owned(),
            })
        }
        // A session nobody sees takes the host's environment even from the command line: the
        // command line's own is the person's, for the sessions the person is shown.
        Door::Local(LocalClientKind::Cli) if create.presentation != Presentation::Invisible => {
            Ok(EnvironmentOrigin::CreatorSnapshot)
        }
        Door::Local(LocalClientKind::Cli | LocalClientKind::App) | Door::Network => {
            Ok(EnvironmentOrigin::HostContext)
        }
    }
}

/// What a paired device is told when its create names a shell and it may not type in terminals in
/// every session.
const NAMED_SHELL_NEEDS_TYPING: &str = "naming the shell of a new session needs the right to type \
     in terminals in every session; a request with no shell starts this host's own";

/// Refuses a create from a paired device that names a shell, unless `rights` hold the right to
/// type in terminals and the acting `grant` selects every session.
///
/// A create names no session, so the grant's session selector is never asked of it by the decision:
/// a device that may type in one named session only must not choose the program of a new one, as a
/// workflow node that names a shell may not.
///
/// What the request names is the program its session runs. In the stock-shell mode the worker
/// starts it as it stands; in the managed mode it selects an installed package by its file name and
/// the worker starts that package's program. The host refuses in both modes, so one rule holds for
/// both, and a device that may create sessions and may not type cannot make the host start a
/// program that it names.
///
/// A create that names no shell is unchanged: the host starts its own shell in the folder that the
/// request names, and that shell reads the person's own start-up files. Where a start-up file of
/// the person's runs a file of the current folder, a device that can put a file there through
/// another right decides what runs: that is the person's own configuration, and this rule does not
/// reach it. Every create at a local door is unchanged too: a local create that names a shell still
/// starts that program.
///
/// The network door asks this before it claims the request's action identifier, so a fresh, valid
/// create that is refused here leaves nothing behind: no claim, no reservation, no recorded
/// request, and the same identifier is free for a request that names no shell. Other refusals can
/// spend an identifier, and a retained reply comes before this check. A request whose parameters do
/// not parse is not refused here: the create reports it as it does at every door.
pub(crate) fn named_shell_refusal(
    params: &ParamsValue,
    rights: &CanonicalSet<ActionRight>,
    grant: &Grant,
) -> Option<ProtocolError> {
    let create: SessionCreateParams = params.to_typed().ok()?;
    let may_choose = rights.contains(&ActionRight::TerminalInput)
        && matches!(grant.session_selector, SessionSelector::Any);
    (create.shell.0.is_some() && !may_choose)
        .then(|| ProtocolError::new(ErrorCode::PermissionDenied, NAMED_SHELL_NEEDS_TYPING))
}

/// The names of a daemon's own environment that a session started with the host's environment
/// takes, besides the locale's.
const HOST_CONTEXT_NAMES: &[&str] = if cfg!(windows) {
    &[
        "PATH",
        "PATHEXT",
        "SYSTEMROOT",
        "WINDIR",
        "COMSPEC",
        "USERNAME",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "LANG",
        "TZ",
    ]
} else {
    &["PATH", "HOME", "USER", "LOGNAME", "LANG", "TZ", "TMPDIR"]
};

/// The prefix of the locale's variables, all of which are taken.
const LOCALE_PREFIX: &str = "LC_";

/// What of a daemon's own environment a session started with the host's environment takes.
///
/// An allowlist and not a filter: a daemon started from a terminal holds that terminal's exports,
/// a credential among them, a login's agent socket and the terminal's identity, and none of those
/// are the session's. What it takes is the person's path, their locale and who they are, which is
/// what a shell cannot start without. A name is compared as the platform compares it, and a
/// Windows name is kept in capitals, which is how the worker reads `PATH`. `HOME` is the person's
/// home when the daemon has one that is an absolute path.
pub(super) fn host_context_variables(
    environment: impl IntoIterator<Item = (String, String)>,
) -> Vec<EnvironmentVariable> {
    let mut taken: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    for (name, value) in environment {
        let name = kr_protocol::hostinfo::configuration::platform_variable_name(&name);
        if HOST_CONTEXT_NAMES.contains(&name.as_str()) || name.starts_with(LOCALE_PREFIX) {
            taken.insert(name, value);
        }
    }
    // `HOME` decides which startup files a shell reads and what `~` means in it, so a daemon whose
    // login gave it none, or one that is not an absolute path, gives its sessions the account's own
    // home instead, and a root where the account has none, as a helper does for the sessions it
    // creates. The shell's directory is the create's own and not this. A Windows session has no
    // `HOME`.
    #[cfg(unix)]
    {
        let home = kr_ipc::paths::session_home(taken.get("HOME").map(String::as_str));
        taken.insert("HOME".to_owned(), home);
    }
    taken
        .into_iter()
        .map(|(name, value)| EnvironmentVariable { name, value })
        .collect()
}

/// The environment a session is started with, from the reservation to the worker's claim: its
/// variables, whose they are, and the names of those the host's owner configured.
///
/// It is in this memory and nowhere else: the record of the request leaves the variables out, so a
/// credential among them is not on disk after the launch, or at all. It has no `Debug` for the same
/// reason.
pub(super) struct SessionEnvironment {
    /// The variables the shell is started with, before the worker filters and completes them.
    pub(super) variables: Vec<EnvironmentVariable>,
    /// Whose environment they are.
    pub(super) origin: EnvironmentOrigin,
    /// The names, never the values, of the configured variables among them. None for a creator's.
    pub(super) additions: Vec<String>,
    /// What a workflow's node holds true until its session's worker has been admitted: the
    /// admission, and the command the session's root runs when the node runs one. It is held with
    /// the variables for the same reason: it is for the worker's launch and nothing else, so it
    /// is in no registry row and in no recorded request.
    pub(super) launch: Option<HeldLaunch>,
}

/// Who asks for a create, and the identity the create is kept under.
pub(super) struct CreateFor<'a> {
    /// The principal the create is attributed to.
    pub(super) actor_id: &'a ActorId,
    /// The create token: one token, one session.
    pub(super) token: kr_protocol::scalars::Uuid,
    /// The digest of what the token was first used for.
    pub(super) digest: kr_protocol::scalars::Digest256,
    /// Whose environment the session is started with.
    pub(super) origin: EnvironmentOrigin,
    /// The admission a connection's create arrived under, which a repeat of the create is asked
    /// again before it is given the session its first attempt made. A workflow node has none: its
    /// own admission is asked for a repeat, under the registry guard.
    pub(super) carried: Option<crate::authority::AdmittedMutation>,
}

/// What keeps a workflow node's right to start its session true until the worker is admitted, and
/// the command the session's root runs when the node runs one.
pub(crate) struct HeldLaunch {
    /// Asked again at the worker's claim, under the registry guard and before the claim commits,
    /// because the program starts only after the claim and the launch transition's answer can have
    /// gone stale in between. A session that runs a command and one that starts a shell the
    /// definition named are both held to it.
    pub(crate) admit: super::workflow_sessions::WorkflowAdmission,
    /// The command the session's root runs and the workflow run and node it is for, when the node
    /// runs a command.
    pub(crate) command: Option<(
        kr_protocol::worker::RootCommand,
        kr_protocol::worker::WorkflowSession,
    )>,
}

impl SessionEnvironment {
    /// A creator's own variables, which no configured variable is among.
    pub(super) const fn of_creator(variables: Vec<EnvironmentVariable>) -> Self {
        Self {
            variables,
            origin: EnvironmentOrigin::CreatorSnapshot,
            additions: Vec::new(),
            launch: None,
        }
    }
}

/// Where a create's [`SessionEnvironment`] waits for its worker's claim.
///
/// The worker's claim takes it once, to put it into its launch specification, and the create
/// withdraws it when it stops waiting for the worker; whichever takes it first decides which of the
/// two has it.
pub(super) type HeldEnvironment = Arc<std::sync::Mutex<Option<SessionEnvironment>>>;

/// A create that is waiting for its worker.
pub(super) struct PendingCreate {
    pub(super) ready: oneshot::Sender<std::result::Result<WorkerReady, ProtocolError>>,
    /// The session's environment, until the claim of this create's worker takes it.
    pub(super) environment: HeldEnvironment,
}

/// Takes what is in `slot`, and says whether the other party had already taken it.
///
/// It never waits for anything but the slot's own lock, which nobody holds across an await.
fn withdraw(slot: &HeldEnvironment) -> bool {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .is_none()
}

/// A create's wait for its worker, held from the moment the wait is registered until the create
/// ends, however it ends.
///
/// Where the create ends its wait it says so with [`Self::end_wait`]. Anywhere else, a return, a
/// panic or a future that is dropped, the drop does the same without waiting for anything.
pub(super) struct CreateHold {
    controller: Arc<Controller>,
    reservation_id: ReservationId,
    environment: HeldEnvironment,
    /// Whether the wait has been ended and its entry removed.
    ended: bool,
}

impl CreateHold {
    /// Registers the wait for `reservation_id`'s worker and the environment its claim may take.
    pub(super) async fn open(
        controller: &Arc<Controller>,
        reservation_id: ReservationId,
        environment: SessionEnvironment,
        ready: oneshot::Sender<std::result::Result<WorkerReady, ProtocolError>>,
    ) -> Self {
        let environment: HeldEnvironment = Arc::new(std::sync::Mutex::new(Some(environment)));
        controller.pending.lock().await.insert(
            reservation_id,
            PendingCreate {
                ready,
                environment: Arc::clone(&environment),
            },
        );
        Self {
            controller: Arc::clone(controller),
            reservation_id,
            environment,
            ended: false,
        }
    }

    /// Ends this create's wait, and says whether a worker's claim had already taken the environment.
    ///
    /// The environment is withdrawn first, before anything is awaited, so no claim can take it
    /// once the create has stopped waiting; only then is the entry removed. A claim that took it
    /// means a launch that may still complete, which the create's caller is told is not known.
    pub(super) async fn end_wait(&mut self) -> bool {
        let taken = withdraw(&self.environment);
        self.controller
            .pending
            .lock()
            .await
            .remove(&self.reservation_id);
        // Only once the entry is gone: a future dropped while it waits for the lock is a create
        // that has not removed it, and the drop does.
        self.ended = true;
        taken
    }
}

impl Drop for CreateHold {
    fn drop(&mut self) {
        withdraw(&self.environment);
        if self.ended {
            return;
        }
        // The entry goes now when its lock is free, and otherwise from a task that does not keep
        // this daemon alive. With no runtime to run one the entry goes with the daemon.
        match self.controller.pending.try_lock() {
            Ok(mut pending) => {
                pending.remove(&self.reservation_id);
            }
            Err(_) => {
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    let controller = Arc::downgrade(&self.controller);
                    let reservation_id = self.reservation_id;
                    runtime.spawn(async move {
                        if let Some(controller) = controller.upgrade() {
                            controller.pending.lock().await.remove(&reservation_id);
                        }
                    });
                }
            }
        }
    }
}

/// How a create ended inside the reservation, apart from a refusal.
enum Created {
    /// The session this create made, described.
    Made(ParamsValue),
    /// What a reservation of the token already holds, or the refusal that record meets.
    Held(Given<Result<ParamsValue>>),
}

impl Controller {
    /// Accepts the configuration document again when this host holds one it cannot use, as every
    /// `kr doctor` does, so one put right since the last acceptance lifts the refusal of a new
    /// session on the next create without anything else asking.
    ///
    /// That acceptance is a whole one: a document that moves the rights ceiling, or owes a fence,
    /// withdraws the authority this connection was admitted under, and the create that triggered it
    /// is then refused as one made under withdrawn authority, to be made again on a new connection;
    /// `kr new` asks the host what it is configured as first, which takes the acceptance before it
    /// creates. The refusal itself is decided later, against what is in force then.
    async fn accept_when_unusable(&self) {
        if self.in_force().unusable.is_some() {
            drop(self.accept_configuration().await);
        }
    }

    /// The refusal of a new session while the document in force is one this host cannot use.
    fn refusal_for_unusable_document(&self) -> Option<ControllerError> {
        self.in_force()
            .unusable
            .map(|unusable| ControllerError::NotConfigured(unusable.refusal()))
    }

    /// The environment a session started with the host's is given: the daemon's own, as it was
    /// allowed when the daemon started, with the variables the host's owner has configured over
    /// it by name.
    ///
    /// The additions are read now, from the configuration in force. A document the owner edited
    /// by hand is in force once the daemon accepts it, which it does when anything asks for the
    /// configuration (the doctor, a setting change) and at each start, so a session created before
    /// that is given the additions the daemon last accepted. Their values are the owner's own and
    /// go to the worker beside the rest and nowhere else.
    pub(super) fn host_context_environment(&self) -> SessionEnvironment {
        let mut variables: std::collections::BTreeMap<String, String> = self
            .host_environment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|variable| (variable.name.clone(), variable.value.clone()))
            .collect();
        // One reading of the configuration supplies the values and the names the worker is told.
        let mut additions = Vec::new();
        for (name, value) in self.in_force().environment_additions {
            // Named as the platform names them, as the daemon's own are.
            let name = kr_protocol::hostinfo::configuration::platform_variable_name(&name);
            additions.push(name.clone());
            variables.insert(name, value);
        }
        SessionEnvironment {
            variables: variables
                .into_iter()
                .map(|(name, value)| EnvironmentVariable { name, value })
                .collect(),
            origin: EnvironmentOrigin::HostContext,
            additions,
            launch: None,
        }
    }

    /// Refuses a managed create whose shell no installed package qualifies.
    ///
    /// Reserves a session and starts its worker.
    ///
    /// `connection_id` is the connection that asked, on whichever ingress. A create is the one
    /// mutation this daemon performs itself and the slowest thing it does: it writes the
    /// reservation, waits for a lock, starts a process and waits for that process to report
    /// itself. The connection identity travels with it so the registration behind it can be
    /// checked again at the moment the launch becomes possible, rather than only when the request
    /// arrived.
    ///
    /// The answer says whether it was read from the reservation an earlier submission of the
    /// create made ([`Self::create_under`]), the refusals that come before the reservation being
    /// the answer to this submission.
    pub(super) async fn session_create(
        self: &Arc<Self>,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        carried: crate::authority::AdmittedMutation,
    ) -> Given<Result<ParamsValue>> {
        // Through the gate first, and counted until this create has settled: a daemon making way
        // for an update of the host starts nothing new, and waits for what it has started.
        let under_way = match self.handover.admit() {
            Ok(under_way) => under_way,
            Err(refusal) => return Given::fresh(Err(refusal)),
        };
        let create: SessionCreateParams = match parse(&mutation.params) {
            Ok(create) => create,
            Err(refusal) => return Given::fresh(Err(refusal)),
        };
        // Before anything reads what is in force, the environment a host-context session is given
        // among it: a document put right since the last acceptance is accepted first, so this
        // create is made under what it now says. Before the registry is locked, because accepting
        // the document takes that lock.
        self.accept_when_unusable().await;
        // Whose environment the session is started with, from where the create came through. A
        // connection that is no longer registered has no door and no create.
        let Some(door) = self.door_of(carried.connection_id) else {
            return Given::fresh(Err(ControllerError::PermissionDenied {
                detail: "the authority this connection was admitted under has been withdrawn; \
                         open a new connection"
                    .to_owned(),
            }));
        };
        let origin = match decide_origin(door, &create) {
            Ok(origin) => origin,
            Err(refusal) => return Given::fresh(Err(refusal)),
        };
        let digest = match kr_protocol::digest::mutation_digest(mutation, actor_id) {
            Ok(digest) => digest,
            Err(error) => {
                return Given::fresh(Err(ControllerError::InvalidArgument(error.to_string())));
            }
        };
        // The admission this create carries is asked at the launch transition, against the
        // registry guard that transition holds: the authority revision it was admitted under, the
        // registration behind it, and the deadline.
        self.create_under(
            &under_way,
            CreateFor {
                actor_id,
                token: mutation.action_id.get(),
                digest,
                origin,
                carried: Some(carried),
            },
            create,
            None,
            &|registry| self.check_admission(registry, &carried),
        )
        .await
    }

    /// Creates a session for a caller that has been admitted, however it was admitted.
    ///
    /// Everything a create does that does not depend on who asks is here: the checks a request
    /// can fail on its own, the reservation under the create token, the launch transition, the
    /// worker's rendezvous and the answer. What differs between a connection's create and a
    /// workflow node's is who is asking and how the ask is kept true until the launch, and those
    /// come in as `who`, `launch` and `admit`.
    ///
    /// `admit` is asked at the launch transition, under the registry guard, immediately before the
    /// reservation moves to launched; a refusal there starts nothing. `launch`, when there is one,
    /// is held in memory with the session's environment until the worker's claim takes both: the
    /// claim asks its admission again, and hands the worker the command the session's root runs in
    /// place of a shell, when it carries one.
    ///
    /// `under_way` is the handover guard the caller took first; it is kept until the create has
    /// settled.
    ///
    /// The answer is what the request or the host refuses (an invalid request, an unusable
    /// document, a full environment, a refused admission, a launch that failed or that cannot be
    /// told) or the session made. It is a copy when the create token already held a reservation,
    /// and then it is what that reservation leaves, whether its first attempt launched a session or
    /// failed to.
    pub(super) async fn create_under(
        self: &Arc<Self>,
        under_way: &super::host::UnderWay<'_>,
        who: CreateFor<'_>,
        create: SessionCreateParams,
        launch: Option<HeldLaunch>,
        admit: &(dyn Fn(&crate::registry::Registry) -> Result<()> + Sync),
    ) -> Given<Result<ParamsValue>> {
        match self
            .create_reserving(under_way, who, create, launch, admit)
            .await
        {
            Ok(Created::Made(answer)) => Given::fresh(Ok(answer)),
            Ok(Created::Held(given)) => given,
            Err(refusal) => Given::fresh(Err(refusal)),
        }
    }

    /// What a create is told when its token's reservation cannot be read, or another request holds
    /// the token, found after the wait for the registry.
    ///
    /// A create that carries an admission is told it only under the authority it arrived under:
    /// both say something of another attempt's reservation. A workflow node's create carries none.
    async fn found_by_a_create(
        &self,
        carried: Option<crate::authority::AdmittedMutation>,
        found: ControllerError,
    ) -> Given<Result<ParamsValue>> {
        match carried {
            Some(carried) => self.conflict_given(&carried, found).await.map(Err),
            None => Given::fresh(Err(found)),
        }
    }

    /// [`Self::create_under`], with the answer a reservation of the token holds kept apart from
    /// the one this create made.
    ///
    /// # Errors
    ///
    /// Returns what the request or the host refuses.
    async fn create_reserving(
        self: &Arc<Self>,
        _under_way: &super::host::UnderWay<'_>,
        who: CreateFor<'_>,
        mut create: SessionCreateParams,
        launch: Option<HeldLaunch>,
        admit: &(dyn Fn(&crate::registry::Registry) -> Result<()> + Sync),
    ) -> Result<Created> {
        let CreateFor {
            actor_id,
            token,
            digest,
            origin,
            carried,
        } = who;
        // Before the reservation, because this is a request that can never be served rather than
        // one this environment happens to have no room for. The palette travels to the worker in
        // the launch specification and is recorded there; what cannot travel is a provenance
        // nothing measured.
        if let Some(refusal) = create.palette_refusal() {
            return Err(ControllerError::InvalidArgument(refusal));
        }
        // A session's command integrations are its environment's: the configuration turns them on
        // and the host fills them in when the session is launched. A request that could name one
        // could turn on an integration the owner did not.
        if !create.launch_profile.command_integrations.is_empty() {
            return Err(ControllerError::InvalidArgument(
                "a create request names no command integration: a session applies the ones its \
                 environment's configuration turns on"
                    .to_owned(),
            ));
        }
        if origin == EnvironmentOrigin::HostContext && !create.environment_snapshot.is_empty() {
            // Said, and not ignored: a client that sends variables to a session that takes none of
            // them would think they had been used. Nothing of them is repeated here.
            return Err(ControllerError::InvalidArgument(
                "this session is started with this host's environment, so its request carries no \
                 environment variables"
                    .to_owned(),
            ));
        }
        // The environment the session is started with is for the worker's launch and for nothing
        // else: held in memory until the worker claims it, and never written down. A create that
        // sends its own has it taken out of the request here, and the digest above covers it, as a
        // hash; any other takes the host's.
        let mut environment = match origin {
            EnvironmentOrigin::CreatorSnapshot => {
                SessionEnvironment::of_creator(std::mem::take(&mut create.environment_snapshot))
            }
            EnvironmentOrigin::HostContext => self.host_context_environment(),
        };
        // A workflow node's create asks the node's admission even when its token has been used
        // before, so the node it belongs to is committed to the session its first attempt made.
        let for_a_node = launch.is_some();
        environment.launch = launch;
        // The create request itself is recorded with the reservation, before anything is spawned.
        // A daemon that dies between the reservation and the launch then finds a request it can
        // resolve rather than an identifier with nothing behind it.
        let intent = kr_cbor::to_canonical_vec(&create)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        // The action identifier is the create token. One identifier, one session; a retry with the
        // same payload resolves to the same reservation rather than launching a second shell.
        // A managed session needs a KalaReach-qualified shell package, and this is the one place
        // every ingress passes through: the local endpoint reaches it through its own dispatch and
        // a caller on the network reaches it directly. The answer is worked out here, before the
        // registry is locked, because finding a package reads directories and opens files and a
        // filesystem that answers slowly must not hold up every other request in this environment.
        // Finding a package reads directories and opens files, which is work for a thread that may
        // block: a package root on a filesystem that has stopped answering would otherwise occupy
        // one of the runtime's own threads until the platform gave up on it.
        let qualified = match create.shell_mode {
            kr_protocol::session::ShellMode::Managed => {
                let root = self.shell_packages.clone();
                let requested = create.shell.0.clone();
                Some(
                    tokio::task::spawn_blocking(move || {
                        qualified_package(root.as_deref(), requested.as_deref())
                    })
                    .await
                    .map_err(|error| ControllerError::supervision(error.to_string()))?,
                )
            }
            kr_protocol::session::ShellMode::NativeCompat => None,
        };
        // What a session cannot start without is measured before the registry is locked, because
        // it reads the file system and the process table, and a host that answers slowly must not
        // hold up every other request in this environment. It is applied below to a token this
        // registry has never seen, as the refusals around it are.
        let shortfall = {
            let resources = *self
                .host_resources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let state_directory = self.paths.state_dir().to_path_buf();
            // A measurement that did not finish says nothing about the host, as one that cannot be
            // made does, and the create goes on.
            tokio::task::spawn_blocking(move || resources.shortfall(&state_directory))
                .await
                .ok()
                .flatten()
        };
        let admission = {
            let mut registry = self.registry.lock().await;
            // The token is looked at under the same lock the reservation is taken under, and the
            // refusals below are applied only to a token this registry has never seen. A create
            // this actor already made is a retry, and section 9 says a retry is answered from what
            // its first attempt produced; refusing one because the package went away, or the
            // document broke, in between would be refusing an action that already has an outcome.
            // A token whose reservation cannot be read is not a token that has none: an earlier
            // attempt may have made the session, so the caller is not told a transient word that
            // says nothing took effect.
            let known = match registry.reservation_for_token(actor_id, token) {
                Ok(held) => held.is_some(),
                Err(error) => {
                    drop(registry);
                    let found = error.found_unreadable("sessions");
                    return Ok(Created::Held(self.found_by_a_create(carried, found).await));
                }
            };
            // A host that cannot use its configuration document creates no new session: the
            // owner's choice between the two execution contexts is in it, and neither is inside
            // the other. The request cannot say it chose: a client fills in the host's default.
            // What is in force is read here, under the lock the reservation is taken under, and
            // not before the lock was waited for: a document accepted while this create queued
            // refuses it.
            if !known && let Some(refusal) = self.refusal_for_unusable_document() {
                return Err(refusal);
            }
            if !known && let Some(qualified) = qualified {
                // Nothing is reserved and nothing is spawned before this, so an unsupported shell
                // costs the caller a named error rather than a session that closes itself a moment
                // later.
                let _resolved = qualified?;
            }
            // Nor is anything reserved or spawned for a create this host has no room for: a
            // session accepted without storage, a terminal or a process to start with would be
            // refused by its own worker a moment later.
            if !known && let Some(short) = shortfall {
                return Err(ControllerError::ResourceShort {
                    resource: short.resource,
                    detail: short.detail,
                });
            }
            match registry.reserve(actor_id, token, digest, &intent, kr_ipc::now_ms()) {
                Ok(admission) => admission,
                Err(error) => {
                    drop(registry);
                    // The token was read a moment ago under this lock: one that has a reservation
                    // is a repeat, and a repeat is told the same of a record it cannot read.
                    let found = if known {
                        error.found_unreadable("sessions")
                    } else {
                        error
                    };
                    return Ok(Created::Held(self.found_by_a_create(carried, found).await));
                }
            }
        };
        let reservation = admission.reservation;
        if admission.deduplicated {
            // A repeated token resolves to the session it already created, whatever this host's
            // conditions are now. A desktop that has gone since is a reason not to start a new
            // session rather than a reason to withhold the answer about one that already exists.
            //
            // A workflow node is the exception to the answer being given unasked: its admission
            // is asked here as well, under the registry guard, because a node that is handed a
            // session its first attempt made is a node whose session exists, and a request to
            // stop it must find it committed and say it cannot be stopped. A node whose authority
            // has gone since is not handed the session; the sweep that closes what it owned
            // closes this one.
            if for_a_node {
                let registry = self.registry.lock().await;
                admit(&registry)?;
            }
            // A connection's repeat is told what the first attempt made only under the authority
            // it arrived under, asked once the answer is in hand: the reservation was found after
            // the door's own look, and waiting for the registry and for the session's worker can
            // outlast a fence this host owes or the registration the repeat arrived on.
            return Ok(Created::Held(match carried {
                Some(carried) => {
                    self.retained_given(&carried, self.replay_create(&reservation).await)
                        .await
                }
                None => self.replay_create(&reservation).await.copied(),
            }));
        }

        // A shell's create is in flight from here: a closure of its session that comes before the
        // worker's report has made the session's entry is held for the entry. A workflow node's
        // session is never listed, so none is held for it.
        if !for_a_node {
            self.restore.expecting(reservation.session_id);
        }

        // A desktop-bound session needs a desktop, and this host does not manufacture one: an SSH
        // connection is a transport rather than a graphical login, and a request bound to a
        // desktop that is not there would be given a session bound to nothing. The desktop's own
        // environment is collected in the same breath, because both are conversations with the
        // platform and neither may happen after the deadline below is checked.
        let desktop_environment = if create.worker_profile == WorkerProfile::DesktopBound {
            let (desktop, _) = self.desktop().await;
            if !desktop.is_desktop() || !desktop.graphic_access {
                let mut registry = self.registry.lock().await;
                self.record_failed(&mut registry, reservation.reservation_id);
                drop(registry);
                return Err(ControllerError::NotConfigured(
                    NO_DESKTOP_TO_BIND.to_owned(),
                ));
            }
            // The session this host just read its desktop from, so the worker is started on the
            // desktop this host describes rather than on another login of the same user.
            crate::desktop::agent::environment(
                create.worker_profile,
                desktop.platform_session.as_ref().map(String::as_str),
            )
        } else {
            Vec::new()
        };

        let (sender, receiver) = oneshot::channel();
        let mut hold =
            CreateHold::open(self, reservation.reservation_id, environment, sender).await;

        // The address the worker meets this daemon at. It comes from this environment's paths
        // alone, so it is known before anything is spent on the launch, and a host whose runtime
        // directory cannot hold one fails here with nothing started.
        let rendezvous = match self.paths.rendezvous_endpoint() {
            Ok(endpoint) => endpoint.as_path().to_path_buf(),
            Err(error) => {
                hold.end_wait().await;
                self.resolve_failed(&reservation).await;
                return Err(error.into());
            }
        };

        // The address the worker binds for its own clients is longer than the rendezvous address,
        // by its display number and a letter, so a runtime directory can hold the one and not the
        // other. A worker that cannot make its address would start only to report that it cannot
        // listen. The address is known from the reservation, so it is checked here, with nothing
        // started.
        if let Err(error) = self.paths.worker_endpoint(reservation.display_number) {
            hold.end_wait().await;
            self.resolve_failed(&reservation).await;
            return Err(error.into());
        }

        // Everything the launch needs is prepared before the checks that admit it, so nothing
        // between the last check and the launch can wait: a directory tree is several filesystem
        // operations, and a slow disk would otherwise spend the rest of an accepted deadline here.
        // The directory is inside this environment's state directory, which this daemon owns and
        // which holds nothing a person keeps.
        let working_directory = self.paths.worker_dir(reservation.session_id);
        if let Err(error) =
            kr_ipc::paths::create_private_tree(self.paths.state_root(), &working_directory)
        {
            // Nothing was started, so the reservation is resolved as a confirmed failure and stops
            // occupying the environment.
            hold.end_wait().await;
            self.resolve_failed(&reservation).await;
            return Err(ControllerError::SessionDirectory(error));
        }

        // The session owes its cleanup from the moment its worker is asked for, if privacy mode is
        // on, and the worker is told the privacy state in its launch specification: the obligation
        // is on the disk before anything is started, so turning privacy mode off waits for the
        // session from here. This waits for everything that holds the privacy record, a change of
        // privacy mode among it, which can be for as long as that change waits for the deliveries
        // on the wire. So it comes before the critical section below, whose deadline and
        // registration are read as the last thing before the launch and must not be read before a
        // wait; and it holds neither the registry nor the pending map. A launch refused here
        // started nothing and has recorded nothing owed.
        let privacy = Arc::clone(&self.privacy);
        let session_id = reservation.session_id;
        let noted = tokio::task::spawn_blocking(move || {
            privacy.note_session_launching(session_id, kr_ipc::now_ms())
        })
        .await;
        if let Err(error) = noted
            .map_err(|error| ControllerError::supervision(error.to_string()))
            .and_then(|noted| noted)
        {
            hold.end_wait().await;
            self.resolve_failed(&reservation).await;
            return Err(error);
        }

        // Where the session starts, as the identities of that directory and of every directory
        // above it, so that a capture asking for a repository to be held still can tell whether
        // this session's shell writes there. It opens directories, so it is not done under the
        // registry's lock.
        let place = {
            let project = Arc::clone(self.project().service());
            let directory = create.cwd.as_ref().cloned();
            #[cfg(test)]
            let panics = self
                .place_lookup_panics
                .swap(false, std::sync::atomic::Ordering::SeqCst);
            let looked = tokio::task::spawn_blocking(move || {
                #[cfg(test)]
                assert!(!panics, "the look at where the session starts was lost");
                project.session_place(directory.as_deref())
            })
            .await;
            match looked {
                Ok(place) => place,
                Err(error) => {
                    // The thread that looked is lost, and nothing was started, so the reservation
                    // is resolved as a confirmed failure and stops occupying the environment. No
                    // other attempt holds it: a repeat would otherwise be told, until the next
                    // start, that this one is still under way.
                    hold.end_wait().await;
                    self.resolve_failed(&reservation).await;
                    return Err(ControllerError::supervision(error.to_string()));
                }
            }
        };

        // The reservation moves to `spawned` before anything is started. A worker can reach the
        // rendezvous socket the instant the service manager starts it, which is sooner than the
        // launcher returns, and a reservation still recorded as merely reserved would fence its own
        // worker. The deadline the host accepted and the registration behind the request are both
        // checked in the same critical section, and after the durable write rather than before it:
        // everything from there to the launch runs without waiting for anything, so neither an
        // action whose life ran out queueing for this lock nor one whose authority was withdrawn
        // while it queued goes on to start a shell.
        //
        // The registration is read with the registry lock already held, which is the order a
        // revocation takes: a revocation that has installed its revision has already withdrawn the
        // registrations that revision replaced, so what this reads is never a registration the
        // revocation is part way through removing.
        let mut registration;
        {
            let mut registry = self.registry.lock().await;
            if let Err(error) = registry.set_phase(reservation.reservation_id, LaunchPhase::Spawned)
            {
                // Nothing was started, so the reservation is resolved as a confirmed failure and
                // stops occupying the environment, whatever the registry refused.
                self.record_failed(&mut registry, reservation.reservation_id);
                drop(registry);
                hold.end_wait().await;
                self.discard_worker_dir(reservation.session_id);
                return Err(error);
            }
            // The session is a writer where it starts from here to its end, and a capture that is
            // holding the repository it starts in still refuses it now, before the admission, so
            // the clock is still read last. The registration ends with this scope unless a
            // process may be running.
            registration = match self
                .project()
                .service()
                .holds()
                .begin_session(reservation.session_id, place)
            {
                Ok(registration) => Some(registration),
                Err(held) => {
                    self.record_failed(&mut registry, reservation.reservation_id);
                    drop(registry);
                    hold.end_wait().await;
                    self.discard_worker_dir(reservation.session_id);
                    return Err(ControllerError::Refused {
                        code: ErrorCode::ResourceUnavailable,
                        detail: held.to_string(),
                    });
                }
            };
            // The admission this create carries, against the registry this guard holds: the
            // authority revision it was admitted under, the registration behind it, and the
            // deadline, in that order. The registration is read with the registry lock already
            // held, which is the order a revocation takes, and the clock is read last, so the last
            // thing between this create and its launch is a reading with nothing left to wait for.
            //
            // The document in force is read in the same section, and decided before the
            // admission asks anything, so that the clock is still read last and a create the
            // document refuses commits nothing of the node it is for: one accepted as unusable
            // while this create prepared its launch refuses it here. An acceptance takes the
            // registry lock before it returns (`fence_owed`), so one that overlaps this section
            // ends after it, and the create came first; a document accepted after this section
            // has no create left to refuse.
            let unusable = self.refusal_for_unusable_document();
            if let Err(refusal) = unusable.map_or(Ok(()), Err).and_then(|()| admit(&registry)) {
                // Nothing was started, so the reservation is resolved as a confirmed failure and
                // stops occupying the environment. The caller is told which of the two it was.
                self.record_failed(&mut registry, reservation.reservation_id);
                drop(registry);
                hold.end_wait().await;
                self.discard_worker_dir(reservation.session_id);
                return Err(refusal);
            }
        }
        let launch = WorkerLaunch {
            reservation_id: reservation.reservation_id,
            session_id: reservation.session_id,
            environment_id: self.paths.environment_id(),
            display_number: reservation.display_number,
            program: self.worker_program.clone(),
            rendezvous,
            // The roots, not this environment's directories: the worker derives its own paths
            // from the environment identity, and giving it the derived directory would make it
            // apply the prefix twice.
            runtime_directory: self.paths.runtime_root().to_path_buf(),
            state_directory: self.paths.state_root().to_path_buf(),
            jobs_directory: self.paths.jobs_dir(),
            working_directory,
            // The desktop the worker is started in. macOS places a per-user job in the domain its
            // profile names (the graphical login for a desktop-bound worker, the background domain
            // for a headless one) and Windows in the logon session of the user the task logs on
            // as, so neither needs anything here; Linux publishes the session's display,
            // compositor and message bus into the user manager, and that is what was collected
            // above.
            desktop_environment,
            // Which login context the worker is started in at all, which its environment alone
            // does not decide.
            profile: create.worker_profile,
        };
        // The platform's service manager is asked from here, and answers in its own time. The
        // thread is given up meanwhile, so a create waiting on it does not hold back the requests
        // and the rendezvous of the workers around it.
        let identity = match crate::supervision::blocking_start(|| self.supervisor.start(&launch)) {
            LaunchOutcome::Started(identity) => {
                // A process is running from here, so the session stays a writer until its
                // closure says otherwise, whatever becomes of this create.
                if let Some(registration) = registration.take() {
                    registration.keep();
                }
                identity
            }
            // Nothing started, so the reservation is resolved as a confirmed failure and stops
            // occupying the environment. It is never resumed.
            LaunchOutcome::NotStarted { detail } => {
                hold.end_wait().await;
                let mut registry = self.registry.lock().await;
                self.record_failed(&mut registry, reservation.reservation_id);
                drop(registry);
                self.discard_worker_dir(reservation.session_id);
                // A definition may have been written, and even loaded, before the platform
                // refused; it goes with the launch.
                self.retire_job_when_ended(reservation.reservation_id, None);
                return Err(ControllerError::Supervision { detail });
            }
            // A process may be running. The create fails for the caller, and the reservation stays
            // spawned: it keeps its slot until something settles what happened to that process.
            LaunchOutcome::Uncertain { detail, pid } => {
                // A process may be running, so the session stays a writer until something
                // settles what happened to it.
                if let Some(registration) = registration.take() {
                    registration.keep();
                }
                // Before the launcher's identity is recorded: a claim waits for that identity, so
                // none can take the variables of a create that has stopped waiting. A reservation
                // that is spawned, with no create waiting for it, is refused every claim, which
                // privacy mode's tick relies on to forget its session.
                hold.end_wait().await;
                let launched =
                    pid.and_then(|pid| kr_ipc::identity::process_start_identity(pid).ok());
                if let Some(identity) = &launched {
                    let mut registry = self.registry.lock().await;
                    registry.record_launch(reservation.reservation_id, identity)?;
                    // No claim took the launch's variables, and none can now, so the worker
                    // started no session: the session stops being a writer when the kernel says
                    // the worker's process has ended. Without an identity there is nothing to
                    // ask, and the registration stays until the daemon restarts.
                    self.end_session_when_ended(reservation.session_id, identity.clone(), true);
                }
                self.retire_job_when_ended(reservation.reservation_id, launched);
                return Err(ControllerError::Supervision { detail });
            }
        };
        {
            let mut registry = self.registry.lock().await;
            registry.record_launch(reservation.reservation_id, &identity)?;
        }

        let ready = match tokio::time::timeout(worker_wait(create.shell_mode), receiver).await {
            Ok(Ok(Ok(ready))) => ready,
            // A worker that failed its rendezvous, or never reported, has no session to close, so
            // no closure removes its job. It goes once the worker has ended.
            Ok(Ok(Err(error))) => {
                // The worker was refused its claim or reported that it could not start. A worker
                // that reports a failure has ended the shell it started, but its own process may
                // still be ending, so the session stops being a writer when the kernel says the
                // worker's process has ended and its own journal shows it left nothing running,
                // and not before.
                // A claim the host refused sent the worker no launch specification, so it started
                // no session; one that was admitted recorded its key, and then the worker did. A
                // reservation that cannot be read counts as claimed, and the failure reported
                // below is still the one the worker or the host gave.
                let never_claimed = matches!(
                    self.registry
                        .lock()
                        .await
                        .reservation(reservation.reservation_id),
                    Ok(Some(recorded)) if recorded.claimed_key.is_none()
                );
                self.end_session_when_ended(
                    reservation.session_id,
                    identity.clone(),
                    never_claimed,
                );
                self.retire_job_when_ended(reservation.reservation_id, Some(identity));
                // A refusal of the authority the create stood on is that, and not a launch that
                // failed: the caller pauses on the one and fails on the other. A shell that cannot
                // be managed is not a launch that failed either: the caller is told to mend the
                // shell or to choose another, not to wait and ask again.
                return Err(match error.code {
                    ErrorCode::PermissionDenied => ControllerError::PermissionDenied {
                        detail: error.message,
                    },
                    ErrorCode::ShellIntegrationUnsupported => {
                        ControllerError::ShellIntegrationUnsupported(error.message)
                    }
                    _ => ControllerError::Supervision {
                        detail: error.to_string(),
                    },
                });
            }
            Ok(Err(_)) | Err(_) => {
                let claimed = hold.end_wait().await;
                // A launch that was claimed may yet report itself and run, and then its closure
                // decides; one that reports a failure after this create has stopped waiting ends
                // when the kernel says its worker's process has and its own journal shows it left
                // nothing running; one that no claim took started no session and ends when its
                // process has. A worker that never ends, or that left something running, keeps
                // the registration until the daemon restarts.
                self.end_session_when_ended(reservation.session_id, identity.clone(), !claimed);
                self.retire_job_when_ended(reservation.reservation_id, Some(identity));
                // A claim that took the variables has a launch that may still complete, and its
                // worker may yet report itself: what became of this create is not known, and its
                // caller asks again under the same token rather than making another session.
                return Err(if claimed {
                    ControllerError::Uncertain {
                        detail: "the worker did not report itself in time, and its launch may \
                                 still be under way"
                            .to_owned(),
                    }
                } else {
                    ControllerError::supervision("the worker did not report itself in time")
                });
            }
        };

        self.answer_a_created_session(&create, &reservation, ready.endpoint)
            .await
            .map(Created::Made)
    }

    /// The answer to a create whose worker has reported itself: the session as the worker describes
    /// it, and where to attach to it.
    ///
    /// The worker is read from the directory, and its session can close before it is described. The
    /// closure is the answer then, as it is to a create that is asked again afterwards: the session
    /// as it closed, with no endpoint, and with no window to report on. A worker that has ended
    /// without its closure being recorded yet, as one does whose command ends at once, is
    /// reconciled for it. A create through the protocol and a create for a workflow's node both
    /// answer here.
    ///
    /// # Errors
    ///
    /// Returns an error when the worker cannot be described and no closure is recorded, nor
    /// established for a worker that has ended.
    pub(super) async fn answer_a_created_session(
        self: &Arc<Self>,
        create: &SessionCreateParams,
        reservation: &crate::registry::Reservation,
        endpoint: String,
    ) -> Result<ParamsValue> {
        let worker = self
            .directory
            .lock()
            .await
            .get(reservation.session_id)
            .cloned();
        #[cfg(test)]
        self.before_a_created_session_is_read.wait().await;
        let described = match worker {
            Some(worker) => self.describe_a_created_session(&worker).await?,
            None => None,
        };
        let Some(summary) = described else {
            return self
                .closed_create(reservation, false)
                .await?
                .ok_or_else(|| ControllerError::supervision("the worker is not in the directory"));
        };
        // A new session can be the work that justifies keeping this host awake, and the setting
        // decides whether it does. That is looked at beside this answer rather than before it:
        // what the host does about its own sleep policy is no reason to hold a caller's receipt.
        self.review_power_soon();
        // Last, and never before the session exists: opening a window is a separate step, so a
        // host that cannot open one answers with the session it made and the reason. Nothing here
        // creates a second session, and a repeated create token never reaches this line, so a
        // retry cannot open a second window either.
        let presentation_error = self.present(create, reservation.session_id).await;
        encode(&SessionCreateResult {
            endpoint: endpoint_of_a_session(&summary, endpoint),
            session: summary,
            deduplicated: false,
            presentation_error: Nullable(presentation_error),
        })
    }

    /// The session as its worker describes it, for a create's answer, or `None` where the session's
    /// closure is the answer.
    ///
    /// The one place a create reads its worker, whether it is the create itself or the same create
    /// asked again. The read is bounded ([`CREATE_READ_PATIENCE`]). A worker that left the directory
    /// since the create looked for it has closed its session. A worker that cannot be reached is
    /// not necessarily gone, and one that is on its way out has not necessarily had its closure
    /// recorded: a command that ends at once takes its worker with it first. As a read of the
    /// session does, this asks for the closure of a worker that has ended, and answers from it.
    /// Where none is established the failure stands, with its cause. A failure of the supervision of
    /// the exchange (the wait for the link or for the answer ran out, or the worker acknowledged,
    /// on a new link, an older statement of what the local owner may do than the one it was sent)
    /// is [`ControllerError::Uncertain`], since the worker has reported itself, its session exists,
    /// and the same create asked again is answered with it.
    ///
    /// # Errors
    ///
    /// Returns the failure of the read where no closure is recorded, nor established for a worker
    /// that has ended; and a failure of the registry, or of the closure's own write, in its place.
    async fn describe_a_created_session(
        self: &Arc<Self>,
        worker: &crate::directory::KnownWorker,
    ) -> Result<Option<kr_protocol::session::SessionSummary>> {
        match self
            .read_from_worker_within(worker, Some(CREATE_READ_PATIENCE))
            .await
        {
            Ok(mut read) => {
                // A create result can wait for presentation or be replayed
                // across privacy changes. Only a fresh read can name the program.
                read.session.application = None;
                Ok(Some(read.session))
            }
            Err(ControllerError::UnknownSession { .. }) => Ok(None),
            Err(error) => {
                if self
                    .closure_after_a_worker_could_not_be_reached(
                        worker.descriptor.session_id,
                        &error,
                    )
                    .await?
                    .is_none()
                {
                    return Err(match error {
                        // A worker that has reported itself and does not describe its session has
                        // made the session: the caller's create is neither done nor failed, and
                        // asking again under the same token is answered with the session.
                        ControllerError::Supervision { detail } => {
                            ControllerError::Uncertain { detail }
                        }
                        other => other,
                    });
                }
                Ok(None)
            }
        }
    }

    /// Opens the local terminal a `terminal` presentation asks for.
    ///
    /// Section 7: a session created anywhere, including on a paired device, can ask for a local
    /// tab, and failing to open it leaves the session available and returns a separate
    /// presentation error rather than creating a duplicate session. The window runs `kr attach` on
    /// the session's own identifier and environment, never on a display number: two environments
    /// can each have a session one, and a window opened on the number would attach to whichever
    /// the command happened to resolve.
    async fn present(
        &self,
        create: &SessionCreateParams,
        session_id: SessionId,
    ) -> Option<ProtocolError> {
        if create.presentation != kr_protocol::session::Presentation::Terminal {
            return None;
        }
        let command = vec![
            self.attach_program().display().to_string(),
            "attach".to_owned(),
            session_id.to_string(),
            "--environment".to_owned(),
            create.environment_id.to_string(),
        ];
        let terminal = Arc::clone(&self.terminal);
        let requested = create.terminal.0.clone();
        // Opening a window starts a process and waits a bounded moment on it, which is work for a
        // thread that may block rather than for the runtime this daemon serves every other client
        // on.
        let outcome = tokio::task::spawn_blocking(move || {
            terminal.present(requested.as_deref(), &command).err()
        })
        .await
        .unwrap_or_else(|error| {
            Some(
                kr_shell_integration::host::terminal::TerminalUnavailable::CouldNotOpen {
                    application: "the selected terminal".to_owned(),
                    detail: error.to_string(),
                },
            )
        })
        .map(|unavailable| unavailable.to_protocol_error());
        // Retained so a create token asked twice is answered with what happened rather than with
        // a second window or a claim that the first one opened.
        self.presentations
            .lock()
            .await
            .insert(session_id, outcome.clone());
        outcome
    }

    /// Returns what a replayed create says about its session's presentation.
    ///
    /// The outcome this host retained, where it has one. Where it has none the create was admitted
    /// by a daemon that has since been replaced, and whether a window opened is not something this
    /// one can establish: it says so rather than opening a second one or claiming the first.
    async fn replayed_presentation(
        &self,
        create: Option<&SessionCreateParams>,
        session_id: SessionId,
    ) -> Option<ProtocolError> {
        if create.is_none_or(|create| {
            create.presentation != kr_protocol::session::Presentation::Terminal
        }) {
            return None;
        }
        match self.presentations.lock().await.get(&session_id) {
            Some(outcome) => outcome.clone(),
            None => Some(ProtocolError::new(
                ErrorCode::OutcomeUnknown,
                "this host did not admit the create this token replays, so whether its terminal \
                 window opened is not something it can say",
            )),
        }
    }

    /// Returns the client executable a terminal window runs.
    ///
    /// This daemon's own release's `kr`, because they are installed together and a host with two
    /// installations, or two releases side by side, must open the one it is running: the window
    /// attaches to a worker this daemon launched, and that worker is of this daemon's release.
    fn attach_program(&self) -> PathBuf {
        kr_ipc::install::this_process().map_or_else(
            |_| PathBuf::from("kr"),
            |running| running.own(kr_ipc::install::Program::Kr),
        )
    }

    /// Resolves a reservation that never reached a launch, and releases what it was holding.
    ///
    /// The phase is the durable half: a reservation recorded as failed stops occupying the
    /// environment and is never resumed. The directory prepared for the worker goes with it,
    /// because nothing is going to use it. What the registry refuses to write is held by
    /// [`Self::record_failed`], and the create goes on to tell why its launch failed.
    async fn resolve_failed(&self, reservation: &crate::registry::Reservation) {
        let mut registry = self.registry.lock().await;
        self.record_failed(&mut registry, reservation.reservation_id);
        drop(registry);
        self.discard_worker_dir(reservation.session_id);
    }

    /// Records that nothing was launched for a reservation and that its launch has failed.
    ///
    /// A registry that refuses the write leaves the row as it was, `reserved` or `spawned`, which a
    /// repeat would read as an attempt still under way, or one that may have started a worker, until
    /// the next start settles the row. The host knows better: this attempt has ended and started
    /// nothing. So the failure is held in memory until the row can be written, and a repeat of the
    /// create is told it ([`Self::reservation_as_it_stands`]).
    fn record_failed(
        &self,
        registry: &mut crate::registry::Registry,
        reservation_id: ReservationId,
    ) {
        if registry
            .set_phase(reservation_id, LaunchPhase::Failed)
            .is_err()
        {
            self.unwritten_failures
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(reservation_id);
        }
    }

    /// The reservation as it stands now, for a repeat that read it earlier.
    ///
    /// A reservation that was `reserved` or `spawned` when it was read may have been settled since
    /// by the attempt that made it, and the repeat is owed what is so when it is answered. The
    /// registry's row and what this daemon holds for a failure the registry refused to write are
    /// read in one look under the registry's lock, which is the lock a failure is recorded under,
    /// so a failure is either in the row or in what the daemon holds and never in neither. A
    /// failure the daemon holds is written again here, and the repeat is told it whether or not
    /// the registry takes it: nothing was launched, and a worker's claim is admitted only against a
    /// reservation that is `spawned` with a launcher recorded. A row that cannot be read leaves the
    /// reservation as it was read.
    async fn reservation_as_it_stands(
        &self,
        read: &crate::registry::Reservation,
    ) -> crate::registry::Reservation {
        if !matches!(read.phase, LaunchPhase::Reserved | LaunchPhase::Spawned) {
            return read.clone();
        }
        let mut registry = self.registry.lock().await;
        let mut now = match registry.reservation(read.reservation_id) {
            Ok(Some(row)) => row,
            _ => read.clone(),
        };
        let held = self
            .unwritten_failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&read.reservation_id);
        if held {
            if registry
                .set_phase(read.reservation_id, LaunchPhase::Failed)
                .is_ok()
            {
                self.unwritten_failures
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&read.reservation_id);
            }
            now.phase = LaunchPhase::Failed;
        }
        now
    }

    /// Gives back the directory a worker was to run in.
    ///
    /// Best effort by design. A worker on its way out may still be holding it, which on Windows
    /// refuses the removal; what that leaves is an empty directory, and the sweep this daemon runs
    /// at startup takes it then.
    pub(super) fn discard_worker_dir(&self, session_id: SessionId) {
        let _ = std::fs::remove_dir_all(self.paths.worker_dir(session_id));
    }

    /// The answer to a create asked again under a token this host holds a reservation for.
    ///
    /// The reservation says a first attempt was made, so a record that cannot be read here, the
    /// session's closure among them, is not one that is absent: the session may have been made.
    /// The repeat is told that what became of it is not known, and not a transient word, which says
    /// nothing took effect and has the create sent again as though nothing had.
    pub(super) async fn replay_create(
        self: &Arc<Self>,
        reservation: &crate::registry::Reservation,
    ) -> Recorded<Result<ParamsValue>> {
        Recorded::read(
            self.replayed_create(reservation)
                .await
                .map_err(|error| error.found_unreadable("sessions")),
        )
    }

    /// Answers a create whose token already holds a reservation of this actor's, if it does.
    ///
    /// Only `session.create` has a retained record here; a close is retained by the worker that
    /// owns the session, which answers its own duplicates.
    pub(super) async fn retained_create(
        self: &Arc<Self>,
        actor_id: &ActorId,
        mutation: &MutationRequest,
    ) -> Option<Recorded<ControlFrame>> {
        let digest = kr_protocol::digest::mutation_digest(mutation, actor_id).ok()?;
        // A reservation that cannot be read is not one that is not there: an earlier copy of this
        // create may have reserved a session and started it, and this copy is then neither fresh nor
        // refused for something it did not do.
        let existing = {
            let registry = self.registry.lock().await;
            match registry.reservation_for_token(actor_id, mutation.action_id.get()) {
                Ok(Some(existing)) => existing,
                Ok(None) => return None,
                Err(error) => {
                    eprintln!("kr-controller: a create's reservation cannot be looked up: {error}");
                    return Some(
                        Recorded::read(Err(ControllerError::record_unreadable("sessions")))
                            .respond(mutation.request_id),
                    );
                }
            }
        };
        if existing.payload_digest != digest {
            return Some(
                Recorded::read(Err(ControllerError::IdConflict {
                    token: mutation.action_id.to_string(),
                }))
                .respond(mutation.request_id),
            );
        }
        Some(
            self.replay_create(&existing)
                .await
                .respond(mutation.request_id),
        )
    }

    async fn replayed_create(
        self: &Arc<Self>,
        reservation: &crate::registry::Reservation,
    ) -> Result<ParamsValue> {
        // What the caller read may be older than this repeat, and the answer is owed for the
        // reservation as it stands when it is given.
        let current = self.reservation_as_it_stands(reservation).await;
        let reservation = &current;
        // A launch recorded as failed, or fenced, that no worker ever claimed made no session, and
        // the reservation the caller read says so: a worker is given its launch specification only
        // by claiming, and a claim is admitted only against a reservation still waiting for it. It
        // is decided before the records that may fail to be read, a closure or a second read of the
        // reservation: none of them can say otherwise.
        if matches!(reservation.phase, LaunchPhase::Failed | LaunchPhase::Fenced)
            && reservation.claimed_key.is_none()
        {
            return Err(launch_failed(reservation));
        }
        // A retry can arrive before this daemon has adopted the worker its first attempt started,
        // which is what happens when a restart landed while the session was still qualifying.
        if self
            .directory
            .lock()
            .await
            .get(reservation.session_id)
            .is_none()
        {
            self.recover_claim_for(reservation.session_id)
                .await
                .map_err(session_not_known)?;
        }
        let worker = self
            .directory
            .lock()
            .await
            .get(reservation.session_id)
            .cloned();
        // What the first attempt asked for, which is what says whether a window was ever part of
        // this create. A record this build cannot read says nothing about a presentation.
        let requested = reservation
            .create_intent
            .as_deref()
            .and_then(|recorded| recorded_create(recorded).ok());
        if let Some(worker) = worker {
            // A worker in the directory means the first attempt made the session. When that worker
            // cannot be asked about it now, the repeat is not told a transient word, which says
            // nothing took effect: it is told that the session is not known, and asking again under
            // the same token answers once the worker can be reached.
            let described = self
                .describe_a_created_session(&worker)
                .await
                .map_err(session_not_known)?;
            if let Some(session) = described {
                return encode(&SessionCreateResult {
                    endpoint: endpoint_of_a_session(&session, worker.endpoint.as_text()),
                    session,
                    deduplicated: true,
                    presentation_error: Nullable(
                        self.replayed_presentation(requested.as_ref(), reservation.session_id)
                            .await,
                    ),
                });
            }
        }
        self.closed_create(reservation, true).await?.ok_or_else(|| {
            let phase = reservation.phase.as_str();
            match reservation.phase {
                // The worker claimed and then reported that it could not start, and no closure
                // is recorded for it: the host says what the reservation shows.
                LaunchPhase::Failed => launch_failed(reservation),
                // The first attempt has reserved the session and not yet asked for a worker: it may
                // still make the session. A row its attempt left behind when it panicked between
                // the reservation and its first write reads the same until the next start moves it
                // to failed, and nothing ran for it. A create that ended and could not write its
                // failure is answered above, from what the daemon holds.
                LaunchPhase::Reserved => ControllerError::attempt_still_running(),
                // A worker was asked for, or ran: with it gone and no closure recorded, whether the
                // session was made and what it came to is not known.
                _ => ControllerError::Uncertain {
                    detail: format!(
                        "this create token is already recorded as {phase}, its worker is not \
                         available and no closure of its session is recorded, so what became of \
                         the session is not known"
                    ),
                },
            }
        })
    }

    /// The answer to a create whose session has closed, from the session's closure record, or
    /// `None` where none is recorded.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read.
    async fn closed_create(
        &self,
        reservation: &crate::registry::Reservation,
        deduplicated: bool,
    ) -> Result<Option<ParamsValue>> {
        let registry = self.registry.lock().await;
        let closure = registry.closure(reservation.session_id)?;
        drop(registry);
        let Some(closure) = closure else {
            return Ok(None);
        };
        encode(&SessionCreateResult {
            session: self
                .closed_session(&closure, reservation.display_number)
                .await,
            // A closed session has no endpoint to attach to, which the reply says rather than
            // handing back a path that leads nowhere.
            endpoint: Nullable::null(),
            // A closed session has no window either way, so there is no presentation to report on:
            // what the caller is owed here is the closure record.
            presentation_error: Nullable::null(),
            deduplicated,
        })
        .map(Some)
    }
}

/// Where a create's answer says to attach to the session: the worker's endpoint, unless the worker
/// reports the session closed. A worker that has finished its closure stays in the directory until
/// the closure's tail takes it out, and it still describes its session then, so the endpoint is
/// withheld by the state the worker reports and not by whether it is listed: a closed session has
/// no endpoint to attach to, as the answer from a closure record says.
fn endpoint_of_a_session(
    session: &kr_protocol::session::SessionSummary,
    endpoint: String,
) -> Nullable<String> {
    if session.state == SessionState::Closed {
        Nullable::null()
    } else {
        Nullable::some(endpoint)
    }
}

/// What a create asked again is told when its reservation shows that its launch failed: the
/// refusal the create was given when the launch failed.
fn launch_failed(reservation: &crate::registry::Reservation) -> ControllerError {
    ControllerError::supervision(format!(
        "this create token is already recorded as {} and its worker is not available",
        reservation.phase.as_str()
    ))
}

/// What a repeat of a create is told when the worker its first attempt started, or the claim that
/// worker made, cannot be asked about the session.
///
/// The first attempt got as far as a worker, so the session may exist. Whatever stops the answer,
/// the repeat is told that what became of the session is not known, and asking again under the
/// same token answers once it can be: not a transient word, which says nothing took effect, and not
/// a refusal, which a client takes for the host's word that nothing was done. A storage failure
/// is left for the wording of the record that cannot be read, and a failure that already says the
/// outcome is not known is left as it is.
pub(super) fn session_not_known(error: ControllerError) -> ControllerError {
    if error.code() == ErrorCode::StorageUnavailable
        || matches!(error, ControllerError::Uncertain { .. })
    {
        return error;
    }
    ControllerError::Uncertain {
        detail: format!(
            "the worker of the session this create token made cannot be asked about it now, so \
             what became of the session is not known: {error}"
        ),
    }
}

pub(super) fn qualified_package(root: Option<&Path>, requested: Option<&str>) -> Result<PathBuf> {
    use kr_shell_integration::host::package::{PackageSet, default_package_root};

    let installed = match root {
        Some(root) => PackageSet::discover_release(root),
        None => PackageSet::installed(&default_package_root()),
    }
    .map_err(|fault| ControllerError::ShellIntegrationUnsupported(fault.to_string()))?;
    installed
        .select(requested)
        .map(|package| package.directory.clone())
        .map_err(|fault| ControllerError::ShellIntegrationUnsupported(fault.to_string()))
}

/// Reads the create request a reservation recorded.
///
/// What a reservation records is what the session was asked to be, without the environment its
/// creator sent: that is held in memory for the launch and written nowhere, so the list of
/// variables in a recorded request is always empty and says nothing about the creator.
///
/// # Errors
///
/// Returns the decoding failure when the record is not a create request.
pub(super) fn recorded_create(recorded: &[u8]) -> std::result::Result<SessionCreateParams, String> {
    kr_cbor::from_canonical_slice::<SessionCreateParams>(recorded, &kr_cbor::Limits::DEFAULT)
        .map_err(|error| error.to_string())
}

/// Whether a session was made for a workflow's node, which asks under the principal that
/// `kr_automation::resources::session_principal` names. A node's session runs what the definition
/// names and is never listed for a restore.
pub(super) fn made_for_a_node(actor: &ActorId) -> bool {
    actor.as_str().starts_with("workflow:")
}

impl Controller {
    /// Lists the session of a worker that has just reported itself, when its root is a shell.
    ///
    /// This is the one place that lists a session, so every create that makes a session lists it
    /// whether its worker reported before the create stopped waiting, after it gave up, or while the
    /// same create was asked again. The folder is the one the recorded create asked for. The list
    /// changes memory only: it writes nothing here.
    pub(super) fn list_a_reported_session(&self, reservation: &crate::registry::Reservation) {
        if made_for_a_node(&reservation.actor_id) {
            return;
        }
        let create = reservation
            .create_intent
            .as_deref()
            .and_then(|recorded| recorded_create(recorded).ok());
        let requested = create
            .as_ref()
            .and_then(|create| create.cwd.as_ref().map(String::as_str));
        self.restore.created(reservation.session_id, requested);
    }
}
