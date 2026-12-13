//! The plugin catalogue and plugin method groups, hosted by the control daemon.
//!
//! The daemon owns the admission and the environment; `kr-plugin-catalogue` owns the trust roots,
//! the budgets, the signed snapshot, the packages, what an installed package may do and the
//! receipts of the actions performed on them. What this module adds is the part that has to be
//! the daemon's.
//!
//! * Every method arrives through the daemon's ordinary path. A read is checked against current
//!   authority, a mutation carries an action window and is checked against the method registry,
//!   and neither has an admission path of its own.
//! * The admission travels into the catalogue as an [`Authority`], and the catalogue asks it again
//!   where the change becomes durable. [`DaemonAdmission`] answers by holding the change's
//!   registration standing for the length of the commit, so a withdrawal lands wholly before the
//!   change or wholly after it, and nothing that only reads the daemon's connection table waits.
//! * Adopting a trust root, granting a capability and an installation that widens what a package
//!   may do are the owner's decisions, and section 10 says outright that an operating-system
//!   identity is not that decision. Those methods carry the owner's confirmation of one exact
//!   action: the challenge this host issued and is still holding, answered under the enrolled
//!   signer, bound to the root, the grant or the installation in front of the owner, and consumed
//!   here so one ceremony authorises one action. The accepted confirmation is checked again inside
//!   the same commit.
//! * An action is claimed before it is performed, and its effect and the answer it gave commit in
//!   one transaction, so a resubmission is answered from that record rather than performed again,
//!   and an action a stopped daemon left mid-way reads as unknown rather than as refused.
//! * Enlarging trust is never a side effect of another method. A sync verifies inside the ceiling
//!   the enrolment already has and refuses a generation that would need more; an install that may
//!   do more than the installation it replaces, or, with nothing to replace, more than its
//!   repository's ceiling permits by itself, and every release that installs a native bridge, is
//!   refused unless it carries the owner's confirmation of that exact installation.

pub mod admissions;
pub mod agent_programs;
pub mod bridge;
pub mod evidence;
pub(crate) mod files;
pub mod integrations;
pub mod launch_probes;
pub mod native_bridge;

use std::sync::Arc;

use kr_plugin_catalogue::transport::{DirectEgress, Egress, EgressError, RepositoryTransport};
use kr_plugin_catalogue::{
    Authority, CapabilityCeiling, Catalogue, CatalogueError, CatalogueResult, Change, Claimed,
    Effect, Enrolment, Installation, InstallationGrant, InstallationView, Owner, ReceiptClaim,
    ReceiptKey, ReceiptRecord, Recording, RepositoryId, RepositoryKind, RepositoryView, Transition,
    capability_from_str,
};
use kr_plugin_sdk::capability::PluginCapability;
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::version::PackageVersion;
use kr_protocol::actor::ActorIngress;
use kr_protocol::capability::{
    Digest, Identity, Reason, Record, Source, State, Subject, Trigger, Version,
};
use kr_protocol::catalogue as wire;
use kr_protocol::envelope::{
    ControlFrame, MutationRequest, Outcome, ParamsValue, Request, Response,
};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{
    ActionId, ActorId, EnvironmentId, PluginId, RepositoryGeneration, RequestId,
};
use kr_protocol::method::{Method, MethodGroup};
use kr_protocol::receipt::ReceiptState;
use kr_protocol::scalars::{Digest256, Nullable, U64};
use tokio::sync::Mutex;

use crate::given::{Given, Recorded};
use crate::sharing::{ConfirmedAction, OwnerConfirmations};

/// What a catalogue call answers with: the method's result, or the refusal the service decided.
pub type Answer<T> = std::result::Result<T, ProtocolError>;

/// What a catalogue mutation is admitted under, as the catalogue and its receipt see it.
///
/// It is the catalogue's [`Authority`], asked again where each change becomes durable, and it
/// says which wall-clock deadline the mutation was accepted under, which its receipt records.
pub trait Admission: Authority {
    /// Stop at a selected point in the real setup transaction.
    #[cfg(feature = "testing")]
    fn setup_point(&self, _point: TestingPoint) {}

    /// Wait for earlier registration changes before checking files.
    ///
    /// # Errors
    ///
    /// Refuses a missing or expired registration.
    fn wait_for_setup(
        &self,
        _check: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        Err(missing_setup())
    }

    /// The revision at which a paired caller's agent won its command.
    fn setup_selection(&self) -> Option<(u64, &agent_programs::Selection)> {
        None
    }

    /// The deadline this mutation was accepted under, on the wall clock, where it has one.
    fn accepted_deadline_ms(&self) -> Option<u64>;

    /// Asks what a receipt this catalogue found is owed before it goes back: whether the authority
    /// the mutation was admitted under still stands, without the deadline a receipt outlives.
    ///
    /// # Errors
    ///
    /// Returns the refusal that ended the authority.
    fn check_retained(&self) -> CatalogueResult<()>;
}

impl Admission for Owner {
    fn accepted_deadline_ms(&self) -> Option<u64> {
        None
    }

    fn check_retained(&self) -> CatalogueResult<()> {
        Ok(())
    }
}

/// A catalogue mutation's admission, as this daemon carries it.
///
/// It is asked twice. [`Authority::check`] before the slow work, so a lapsed admission stops
/// without downloading anything, and [`Authority::commit`] where the change becomes durable,
/// holding the change's registration standing for the length of the commit. Revoking authority and
/// withdrawing a connection wait for the commit, so neither can be ordered between the check and
/// the change.
pub struct DaemonAdmission {
    pub(crate) setup: Option<(u64, agent_programs::Selection)>,
    pub(crate) setup_bounds: Vec<crate::grants::policy::HeldBound>,
    controller: Arc<crate::service::Controller>,
    admitted: crate::authority::AdmittedMutation,
}

impl DaemonAdmission {
    /// The admission one connection's mutation was accepted under.
    #[must_use]
    pub fn new(
        controller: Arc<crate::service::Controller>,
        admitted: crate::authority::AdmittedMutation,
    ) -> Self {
        Self {
            controller,
            admitted,
            setup: None,
            setup_bounds: Vec::new(),
        }
    }
}

impl Authority for DaemonAdmission {
    fn check(&self) -> CatalogueResult<()> {
        // Copy every cell before checking registration or reading any deadline.
        let bounds: Vec<_> = self
            .setup_bounds
            .iter()
            .map(|bound| bound.published())
            .collect();
        if self.setup.is_some() {
            self.controller.check_setup_registration(&self.admitted)
        } else {
            self.controller.check_registration(&self.admitted)
        }
        .map_err(|error| CatalogueError::Refused(error.to_protocol_error()))?;
        if bounds.is_empty() {
            return Ok(());
        }
        let now = self.controller.continuous_now();
        let utc = self.controller.settled_utc_now();
        if self
            .setup_bounds
            .iter()
            .zip(&bounds)
            .any(|(bound, snapshot)| {
                bound.stands_in(snapshot, now, utc) != crate::grants::policy::Stands::Holds
            })
        {
            return Err(CatalogueError::Refused(setup_refused()));
        }
        Ok(())
    }

    fn commit(
        &self,
        _effect: &Effect,
        commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        if self.setup.is_some() {
            self.controller
                .try_setup_registration(&self.admitted, commit)
        } else {
            self.controller.under_registration(&self.admitted, commit)
        }
        .map_err(|error| CatalogueError::Refused(error.to_protocol_error()))?
    }

    fn owner_confirmed(&self) -> bool {
        false
    }
}

impl Admission for DaemonAdmission {
    fn wait_for_setup(
        &self,
        check: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        self.controller
            .under_registration(&self.admitted, check)
            .map_err(|error| CatalogueError::Refused(error.to_protocol_error()))?
    }

    fn setup_selection(&self) -> Option<(u64, &agent_programs::Selection)> {
        self.setup
            .as_ref()
            .map(|(revision, selection)| (*revision, selection))
    }
    fn accepted_deadline_ms(&self) -> Option<u64> {
        self.controller.receipt_deadline_ms(&self.admitted)
    }

    fn check_retained(&self) -> CatalogueResult<()> {
        self.controller
            .check_retained_under(&self.admitted)
            .map_err(|error| CatalogueError::Refused(error.to_protocol_error()))
    }
}

/// An admission that also carries the owner's accepted confirmation of one exact action.
///
/// The confirmation was accepted, and its challenge consumed, once. What is asked again at the
/// commit is whether that accepted confirmation still covers this action on this host within its
/// lifetime, inside the same held order as the admission itself.
struct Confirmed<'a> {
    admission: &'a dyn Authority,
    confirmed: ConfirmedAction,
    action_digest: Digest256,
    confirmations: &'a dyn OwnerConfirmations,
    subject: &'static str,
}

impl Confirmed<'_> {
    fn covers(&self) -> CatalogueResult<()> {
        self.confirmed
            .covers(
                self.action_digest,
                self.confirmations.host_device_id(),
                self.confirmations.clock(),
                self.subject,
            )
            .map_err(|error| CatalogueError::Refused(error.to_protocol_error()))
    }
}

impl Authority for Confirmed<'_> {
    fn check(&self) -> CatalogueResult<()> {
        self.admission.check()?;
        self.covers()
    }

    fn commit(
        &self,
        effect: &Effect,
        commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        self.admission.commit(effect, &mut || {
            self.covers()?;
            commit()
        })
    }

    fn owner_confirmed(&self) -> bool {
        true
    }
}

fn setup_refused() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::PermissionDenied,
        "setup requires a current offer and the initiating owner's confirmation",
    )
}

pub(crate) fn require_setup_revision(
    plan: &kr_protocol::confirmation::PluginSetupPlan,
    revision: u64,
) -> Answer<()> {
    if revision != plan.admission_revision.get() {
        return Err(setup_refused());
    }
    Ok(())
}

struct SetupAuthority<'a> {
    registration: &'a dyn Admission,
    admission: &'a dyn Authority,
    owner: &'a crate::service::net::owner::OwnerAuthority,
    plan: &'a kr_protocol::confirmation::PluginSetupPlan,
    selection: &'a agent_programs::Selection,
    confirmed: std::sync::OnceLock<(ConfirmedAction, Digest256)>,
    files: std::sync::OnceLock<kr_plugin_catalogue::setup::SetupFiles>,
}

fn missing_setup() -> CatalogueError {
    CatalogueError::Refused(setup_refused())
}

impl SetupAuthority<'_> {
    // After the device read, check the signed files, resolve the same command
    // in the held path and repeat the trust walk through its ancestors. Owner,
    // registration and proof checks follow. Files can still change after their
    // last check, including during SQLite commit.
    fn verify_files(&self, effect: &Effect) -> crate::Result<()> {
        if matches!(effect, Effect::Records) {
            #[cfg(feature = "testing")]
            self.registration.setup_point(TestingPoint::DeviceRead);
            self.files
                .get()
                .ok_or_else(missing_setup)
                .and_then(kr_plugin_catalogue::setup::SetupFiles::check)
                .map_err(|error| crate::ControllerError::refused(&ProtocolError::from(error)))?;
        }
        if !self.selection.same_program() {
            return Err(crate::ControllerError::refused(&setup_refused()));
        }
        Ok(())
    }
}

impl Authority for SetupAuthority<'_> {
    fn prepare_setup(
        &self,
        files: Option<kr_plugin_catalogue::setup::SetupFiles>,
    ) -> CatalogueResult<()> {
        if let Some(files) = files {
            self.files.set(files).map_err(|_| missing_setup())?;
        }
        let (proof, _) = self.confirmed.get().ok_or_else(missing_setup)?;
        self.registration.wait_for_setup(&mut || {
            self.owner
                .under_setup_owner(self.plan, proof, || Ok(()), || ())
                .map_err(|error| CatalogueError::Refused(error.to_protocol_error()))
        })
    }

    fn confirm_setup(&self, digest: Digest256) -> CatalogueResult<()> {
        if self.plan.selection_digest != self.selection.identity() || self.confirmed.get().is_some()
        {
            return Err(missing_setup());
        }
        self.selection
            .while_current(|| {
                self.admission.check()?;
                let answer = self
                    .owner
                    .spend_setup(self.plan, digest)
                    .map_err(|error| CatalogueError::Refused(error.to_protocol_error()))?;
                self.confirmed
                    .set((answer, digest))
                    .map_err(|_| missing_setup())
            })
            .map_err(CatalogueError::Refused)?
    }

    fn check(&self) -> CatalogueResult<()> {
        self.admission.check()?;
        let (proof, digest) = self.confirmed.get().ok_or_else(missing_setup)?;
        self.owner
            .covers(proof, *digest, "plugin setup")
            .map_err(|error| CatalogueError::Refused(error.to_protocol_error()))
    }

    fn commit(
        &self,
        effect: &Effect,
        commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        let (proof, _) = self.confirmed.get().ok_or_else(missing_setup)?;
        #[cfg(feature = "testing")]
        if matches!(effect, Effect::Records) {
            self.registration.setup_point(TestingPoint::Verified);
        }
        // Resolve the integration before registration. Hold the path across the final search.
        self.selection
            .while_current(|| {
                self.admission.commit(effect, &mut || {
                    self.owner
                        .under_setup_owner(
                            self.plan,
                            proof,
                            || self.verify_files(effect),
                            || {
                                self.check()?;
                                commit()
                            },
                        )
                        .map_err(|error| CatalogueError::Refused(error.to_protocol_error()))?
                })
            })
            .map_err(CatalogueError::Refused)?
    }

    fn owner_confirmed(&self) -> bool {
        self.confirmed.get().is_some()
    }
}

/// How this host's catalogue reaches its repositories.
///
/// A directory on this host is read where it is, and an address is fetched with this product's
/// trust and through the proxy `outbound` names, directly when it names none, and not at all when
/// the route is closed. A host whose certificate verification cannot be set up, or whose route is
/// closed, still reads the repositories on its own disk, and says why whenever it is asked to
/// fetch one.
#[must_use]
pub fn repository_transport(outbound: &crate::config::Outbound) -> RepositoryTransport {
    let proxy = match outbound.proxy() {
        Ok(proxy) => proxy,
        // Nothing may leave: repositories on this host are still read where they are.
        Err(refusal) => return RepositoryTransport::local_only(refusal.to_string()),
    };
    match kr_client::services::http::client_builder(proxy) {
        Ok(builder) => {
            let egress: Arc<dyn Egress> = match proxy {
                Some(proxy) if proxy.login().is_some() => Arc::new(LoginEgress {
                    proxy: proxy.clone(),
                }),
                _ => Arc::new(DirectEgress),
            };
            RepositoryTransport::over(builder, egress)
        }
        Err(error) => {
            RepositoryTransport::local_only(format!("this host fetches no repository: {error}"))
        }
    }
}

/// How many redirects a repository fetch follows when its proxy holds a login: the library's own
/// limit, which a fetch through no login keeps.
const REDIRECT_LIMIT: usize = 10;

/// Sends the catalogue's requests when the proxy holds a login: the client follows no redirect
/// itself, so each hop is gated here, a refusal of the login ends the fetch without another try,
/// and a hop that fails is named by its own address.
#[derive(Debug)]
struct LoginEgress {
    proxy: kr_transport::config::ProxyUrl,
}

impl Egress for LoginEgress {
    fn execute<'a>(
        &'a self,
        client: &'a reqwest::Client,
        request: reqwest::Request,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<reqwest::Response, EgressError>> + Send + 'a>,
    > {
        use kr_transport::proxy::{self, FollowFailure, Following};

        Box::pin(async move {
            let following = Following {
                limit: REDIRECT_LIMIT,
                deadline: Some(kr_plugin_catalogue::transport::FETCH_DEADLINE),
            };
            proxy::follow(client, request, following, |url| {
                proxy::admit(Some(&self.proxy), url)
            })
            .await
            .map_err(|error| {
                proxy::note_failure(&self.proxy, &error.url, &error);
                if let Some(kind) = proxy::proxy_login_kind(&error) {
                    return EgressError::Refused(kind.clause().to_owned());
                }
                match error.failure {
                    FollowFailure::Send(error) => EgressError::Send(error),
                    other => EgressError::Refused(other.to_string()),
                }
            })
        })
    }
}

/// The catalogue, as the daemon holds it.
#[derive(Debug)]
pub struct CatalogueModule {
    catalogue: Arc<Mutex<Catalogue>>,
    environment_id: EnvironmentId,
    /// The native bridges installed packages put in their applications' own directories.
    bridges: Arc<native_bridge::NativeBridges>,
    /// The transport its repositories are fetched through: what the daemon started with, for as
    /// long as it runs. For this host's own tests, which fetch through it.
    #[cfg(feature = "testing")]
    transport: Arc<RepositoryTransport>,
    /// The last whole snapshot of admissions computed, with the revision and the live releases it
    /// was computed for: rounds at an unchanged revision reuse it. Nothing a snapshot carries
    /// moves without the revision moving, the bridges included (see [`Self::write`]). A partial
    /// snapshot is never kept, and removes the one that is.
    snapshots: Arc<std::sync::Mutex<SnapshotCache>>,
    /// Why this host is not on the network when its route to its services is closed, which a
    /// confirmed method says in place of "select a network", or none.
    off_the_network_clause: Option<String>,
    /// The adapters the catalogue admits under now, or none stated for every adapter the host
    /// qualifies: what the catalogue holds, kept beside its lock and written under it, so a caller
    /// can tell that nothing has to change without waiting for a synchronisation that holds the
    /// catalogue.
    adapters_in_force: std::sync::Mutex<Option<std::collections::BTreeSet<PluginId>>>,
    /// Whether a change of the adapters in force holds the catalogue to set them: while one does,
    /// the list in force can still change, so no other change is answered from it.
    setting_adapters: std::sync::atomic::AtomicBool,
    /// The enrolment budgets this host's configuration puts in force: set at the daemon's start
    /// and at every acceptance of the configuration after it, by the rule every value in force
    /// follows (`config::catalogue::budgets_in_force`), and read by each enrolment and each
    /// synchronisation, never cached at open.
    budgets: std::sync::Mutex<kr_protocol::hostinfo::configuration::EnrolmentBudgets>,
    /// The limits those budgets set, which the catalogue reads at every use: every package's, and
    /// what one synchronisation may transfer.
    limits: kr_plugin_catalogue::LimitsInForce,
    #[cfg(all(unix, any(test, all(feature = "testing", debug_assertions))))]
    pub(crate) program_walk: std::sync::OnceLock<agent_programs::Walk>,
    /// Run at each [`TestingPoint`], for tests that hold a computation there.
    #[cfg(feature = "testing")]
    testing_hook: Arc<std::sync::Mutex<Option<TestingHook>>>,
    /// Set by this host's own tests to make the next raise of the admission revision for moved
    /// package limits fail as a store that does not answer would. Compiled away in every shipped
    /// build.
    #[cfg(feature = "testing")]
    raise_fault: std::sync::atomic::AtomicBool,
    /// The disable policy each snapshot this module computed carried, in the order they were
    /// computed, for this host's own tests. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    policies_carried: Arc<std::sync::Mutex<Vec<kr_protocol::admission::RevocationPolicy>>>,
}

/// Marks that a change of the adapters in force holds the catalogue to set them, until it is let
/// go.
struct SettingAdapters<'a>(&'a std::sync::atomic::AtomicBool);

impl<'a> SettingAdapters<'a> {
    fn begin(flag: &'a std::sync::atomic::AtomicBool) -> Self {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        Self(flag)
    }
}

impl Drop for SettingAdapters<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Why the adapters the organisations allow were not confirmed in force: the catalogue was held for
/// longer than a request waits, by another change or by a package that is slow to read.
pub(crate) const BUSY_FOR_ADAPTERS: &str = "the catalogue was busy for longer than a request waits: \
     another change is under way, or a package is slow to read";

/// Where a test may hold a computation of this module.
#[cfg(feature = "testing")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestingPoint {
    /// A read of the records for a round, a refresh or the cadence, once the catalogue is held.
    Records,
    /// A snapshot's package checks, once the catalogue is let go.
    PackageChecks,
    /// A snapshot that the cache has recorded, before the caller that asked for it takes a frame
    /// from it.
    Recorded,
    /// A round reserved a frame and has not acquired its link yet.
    Reserved,
    /// The final read found that the revision had changed.
    RoundSuperseded,
    /// The final read could not verify the revision.
    RoundUnavailable,
    /// A worker answered the round, but the bridge has not yet accepted its report.
    Reply,
    /// Launch has selected admissions and has not sent its specification yet.
    LaunchReserved,
    /// The start of a change, a read or a seed that holds the catalogue, once it holds a thread
    /// of its own and the executor's other tasks have been handed on.
    Held,
    /// A commit inside its registration hold. Setup releases this first hold to verify files.
    Commit,
    /// The look for agent programs, on the blocking thread that holds its permit, before it reads
    /// anything.
    Look,
    /// The initial look is complete and the final checks have not started.
    Resolved,
    /// Setup has checked all package hashes.
    Verified,
    /// Setup holds the pairing transaction and has read the device.
    DeviceRead,
    /// The first plan is ready and the catalogue is free.
    BeforeIssue,
    /// The request owns its route but has not issued a challenge.
    AfterSetupClaim,
}

/// A hook a test runs at each [`TestingPoint`].
#[cfg(feature = "testing")]
#[derive(Clone)]
struct TestingHook(Arc<dyn Fn(TestingPoint) + Send + Sync>);

/// A change's admission with the module's hook run inside each of its commits, so that a test can
/// hold a change in the middle of its durable work, with the admission's hold on the change's
/// registration in place.
#[cfg(feature = "testing")]
struct Committing {
    inner: Arc<dyn Admission>,
    hook: TestingHook,
}

#[cfg(feature = "testing")]
impl Authority for Committing {
    fn check(&self) -> CatalogueResult<()> {
        self.inner.check()
    }

    fn commit(
        &self,
        effect: &Effect,
        commit: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        if self.inner.setup_selection().is_some() {
            return self.inner.commit(effect, commit);
        }
        let hook = &self.hook;
        self.inner.commit(effect, &mut || {
            (hook.0)(TestingPoint::Commit);
            commit()
        })
    }

    fn owner_confirmed(&self) -> bool {
        self.inner.owner_confirmed()
    }
}

#[cfg(feature = "testing")]
impl Admission for Committing {
    fn setup_point(&self, point: TestingPoint) {
        (self.hook.0)(point);
    }

    fn wait_for_setup(
        &self,
        check: &mut dyn FnMut() -> CatalogueResult<()>,
    ) -> CatalogueResult<()> {
        self.inner.wait_for_setup(&mut || {
            (self.hook.0)(TestingPoint::Commit);
            check()
        })
    }

    fn setup_selection(&self) -> Option<(u64, &agent_programs::Selection)> {
        self.inner.setup_selection()
    }
    fn accepted_deadline_ms(&self) -> Option<u64> {
        self.inner.accepted_deadline_ms()
    }

    fn check_retained(&self) -> CatalogueResult<()> {
        self.inner.check_retained()
    }
}

#[cfg(feature = "testing")]
impl std::fmt::Debug for TestingHook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TestingHook")
    }
}

/// What the cache of snapshots holds.
#[derive(Debug, Default)]
struct SnapshotCache {
    /// Frames from different partial results, or from opposite sides of a repair, must
    /// never supersede one another out of order.
    epoch: u64,
    /// Plans read the indexes under the catalogue lock. Their package checks finish out
    /// of order, even when two successive whole snapshots have the same epoch.
    planned: u64,
    newest_whole: u64,
    /// Even an unchanged fault invalidates a repair that started before this observation.
    observed: u64,
    /// Compare fresh partial results without keeping any candidate for reuse.
    partial: Option<[u8; 32]>,
    held: Option<CachedSnapshot>,
}

/// How many computations one call makes, the first included, while the result it made is out of
/// date, before it gives no result. The documentation of `snapshot_within` states this number.
pub(crate) const SNAPSHOT_ATTEMPTS: usize = 3;

/// One computed snapshot and what it was computed for.
#[derive(Debug)]
struct CachedSnapshot {
    revision: u64,
    live: Vec<kr_protocol::admission::LiveRelease>,
    snapshot: admissions::Snapshot,
}

impl CatalogueModule {
    /// Opens the environment's catalogue.
    ///
    /// Every action an earlier daemon left mid-dispatch is settled as unknown here, before this
    /// one serves anything: its change may have been made, so it is never performed again and
    /// never reported as refused.
    ///
    /// Its repositories are fetched with this product's trust and by `outbound`: through the proxy
    /// this host's configuration document selected when the daemon started, directly when it
    /// selected none, and not at all when the document could not be used; a directory on this host
    /// is read where it is.
    ///
    /// `budgets` and `policy` are what this host's configuration puts in force when the daemon
    /// starts: the limits the budgets set hold every package from the first check on, and the
    /// disable policy is recorded, with the admission revision it moves, before any snapshot is
    /// computed, so the first round a worker that outlived the last daemon receives carries it.
    /// `None` leaves the policy this catalogue already records. `allowed` is the adapters the
    /// organisation's policy allows, or `None` for every adapter: it is in force before any native
    /// bridge is brought to what its installation wants, so a restart puts back no registration
    /// the list excludes.
    ///
    /// # Errors
    ///
    /// Returns [`crate::ControllerError::RegistryUnavailable`] when the catalogue's directory or
    /// its records cannot be opened, or when the policy cannot be recorded: a host that cannot
    /// put its administrator's policy in force does not start without saying so.
    pub fn open(
        paths: &kr_ipc::paths::EnvironmentPaths,
        outbound: &crate::config::Outbound,
        broker: Arc<dyn kr_plugin_catalogue::BrokerBridge>,
        budgets: kr_protocol::hostinfo::configuration::EnrolmentBudgets,
        policy: Option<kr_protocol::admission::RevocationPolicy>,
        allowed: Option<std::collections::BTreeSet<PluginId>>,
    ) -> crate::Result<Self> {
        Self::open_with(
            paths,
            outbound,
            native_bridge::BridgeHost::discover(paths.state_dir()),
            broker,
            budgets,
            policy,
            allowed,
        )
    }

    /// Has a confirmed method say `clause` where this host is not on the network because its route
    /// to its services is closed, in place of telling the person to select a network.
    #[must_use]
    pub fn with_off_the_network_clause(mut self, clause: Option<String>) -> Self {
        self.off_the_network_clause = clause;
        self
    }

    /// Opens the environment's catalogue, applying native bridges where `bridges` says, and asking
    /// `broker` what the workers hold live whenever a reclaim needs room.
    ///
    /// `budgets` and `policy` are what [`Self::open`] describes. Before this daemon serves
    /// anything, every package's bridge is brought to what its installation wants: a recipe an
    /// earlier daemon left part way is finished or undone, and one whose package is no longer
    /// installed is taken out.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::open`] returns.
    pub fn open_with(
        paths: &kr_ipc::paths::EnvironmentPaths,
        outbound: &crate::config::Outbound,
        bridges: native_bridge::BridgeHost,
        broker: Arc<dyn kr_plugin_catalogue::BrokerBridge>,
        budgets: kr_protocol::hostinfo::configuration::EnrolmentBudgets,
        policy: Option<kr_protocol::admission::RevocationPolicy>,
        allowed: Option<std::collections::BTreeSet<PluginId>>,
    ) -> crate::Result<Self> {
        let root = paths.state_dir().join("catalogue");
        let unavailable = |error: CatalogueError| crate::ControllerError::RegistryUnavailable {
            detail: error.to_string(),
        };
        let transport = Arc::new(repository_transport(outbound));
        let environment_id = paths.environment_id();
        let mut catalogue = Catalogue::open_environment(
            &root,
            broker,
            transport.clone() as Arc<_>,
            environment_id,
            paths.state_root(),
        )
        .map_err(unavailable)?;
        catalogue
            .recover_interrupted(kr_ipc::now_ms().get())
            .map_err(unavailable)?;
        if let Some(policy) = policy {
            record_disable_policy(&mut catalogue, admissions::disable_policy_of(policy))
                .map_err(unavailable)?;
        }
        catalogue
            .set_allowed_adapters(allowed.clone(), &Owner::acting())
            .map_err(unavailable)?;
        // What this build honours of the tester catalogue is settled before the first admission
        // and before any seed: a worker that outlived the last daemon holds bindings made under
        // the old standing, and the revision has to move for it to be sent the new one. A build
        // with no tester set over a store with no tester mark leaves nothing of it out, so there
        // the start goes on where the settle fails, as it did before the mark.
        if let Err(error) = catalogue.settle_tester_standing(&Owner::acting()) {
            if !catalogue.holds_no_tester_standing().unwrap_or(false) {
                return Err(unavailable(error));
            }
            eprintln!("kr-controller: the tester standing was not settled: {error}");
        }
        let limits = kr_plugin_catalogue::LimitsInForce::default();
        limits.put(limits_of(&budgets));
        catalogue.read_limits_from(limits.clone());
        let bridges = Arc::new(native_bridge::NativeBridges::new(bridges));
        for plugin_id in bridge_subjects(&catalogue, &bridges, environment_id) {
            follow_bridge(&catalogue, &bridges, environment_id, &plugin_id);
        }
        Ok(Self {
            catalogue: Arc::new(Mutex::new(catalogue)),
            environment_id,
            bridges,
            off_the_network_clause: None,
            adapters_in_force: std::sync::Mutex::new(allowed),
            setting_adapters: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            transport,
            snapshots: Arc::new(std::sync::Mutex::new(SnapshotCache::default())),
            budgets: std::sync::Mutex::new(budgets),
            limits,
            #[cfg(feature = "testing")]
            testing_hook: Arc::new(std::sync::Mutex::new(None)),
            #[cfg(all(unix, any(test, all(feature = "testing", debug_assertions))))]
            program_walk: std::sync::OnceLock::new(),
            #[cfg(feature = "testing")]
            raise_fault: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            policies_carried: Arc::default(),
        })
    }

    /// The transport this catalogue fetches its repositories through: over the proxy the daemon
    /// started with, directly, or not at all when it started over a configuration document it
    /// could not use. For this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn transport(&self) -> &Arc<RepositoryTransport> {
        &self.transport
    }

    /// Returns the native bridges installed packages put in place, which say what each applied
    /// release yields.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn native_bridges(&self) -> &native_bridge::NativeBridges {
        &self.bridges
    }

    /// The doctor's check of the native bridges this host has put in place, read on a thread that
    /// may block, no later than `deadline`. Records that cannot be read in time are a warning of
    /// their own, which says so.
    pub async fn native_bridges_check(
        &self,
        deadline: tokio::time::Instant,
    ) -> kr_protocol::hostinfo::DoctorCheck {
        let bridges = Arc::clone(&self.bridges);
        let read = tokio::task::spawn_blocking(move || bridges.reports());
        match tokio::time::timeout_at(deadline, read).await {
            Ok(Ok(Ok(reports))) => native_bridge::check(&reports),
            _ => native_bridge::unread_check(),
        }
    }

    /// Order frame reservations and report acceptance against partial snapshot publication.
    /// Acquire the cache before the worker bridge. Never wait for a link under either lock.
    pub(crate) fn with_snapshot_epoch<T>(&self, use_epoch: impl FnOnce(u64) -> T) -> T {
        let cache = self
            .snapshots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use_epoch(cache.epoch)
    }

    /// Returns the admissions in force now, as records on the wire, for this host: what new
    /// bindings may use and the state of every admitted release and of every release in `live`.
    ///
    /// Everything here ends at `deadline`: the wait for the catalogue, which a synchronisation
    /// holds across its network work, the reading of its records, and the package checks. The
    /// records and the bridges are read while the catalogue is held; the package checks read only
    /// copies their hashes name, and run after it is let go, so a slow package holds this snapshot
    /// and no other catalogue work. A snapshot computed for this revision, these bridges and these
    /// live releases is reused.
    ///
    /// # Errors
    ///
    /// Returns `RESOURCE_UNAVAILABLE` when the catalogue stays busy or the computation runs past
    /// `deadline`, and the refusal the catalogue decided when its records cannot be read. A
    /// result whose computation began before a snapshot that holds a release back was recorded is
    /// not given: the admissions are computed again, up to three computations in all in one call,
    /// the first included, and the caller then gets `RESOURCE_UNAVAILABLE` and no result; its round
    /// comes again on the cadence.
    #[cfg(any(test, feature = "testing"))]
    pub async fn snapshot_within(
        &self,
        live: &[kr_protocol::admission::LiveRelease],
        deadline: tokio::time::Instant,
    ) -> Answer<admissions::Snapshot> {
        for _ in 0..SNAPSHOT_ATTEMPTS {
            if let Some(snapshot) = self.snapshot_once(live.to_vec(), deadline, None).await? {
                return Ok(snapshot);
            }
        }
        Err(ProtocolError::new(
            ErrorCode::ResourceUnavailable,
            "the admissions were out of date each time they were computed, because an index could \
             not be read meanwhile; the workers are asked again on the cadence",
        ))
    }

    /// One computation of the admissions, or `None` where its result is out of date.
    pub(crate) async fn snapshot_once(
        &self,
        live: Vec<kr_protocol::admission::LiveRelease>,
        deadline: tokio::time::Instant,
        workers: Option<Arc<bridge::WorkerBridge>>,
    ) -> Answer<Option<admissions::Snapshot>> {
        enum First {
            Cached(admissions::Snapshot),
            /// A plan and the last index observation when its computation began.
            Planned(Box<admissions::Planned>, u64, u64),
        }
        let catalogue = tokio::time::timeout_at(deadline, Arc::clone(&self.catalogue).lock_owned())
            .await
            .map_err(|_| busy())?;
        let bridges = Arc::clone(&self.bridges);
        let snapshots = Arc::clone(&self.snapshots);
        let environment_id = self.environment_id;
        let key = live.clone();
        let first = tokio::task::spawn_blocking(move || -> Answer<First> {
            let revision = catalogue
                .admission_revision()
                .map_err(ProtocolError::from)?;
            let (began, order) = {
                let mut cache = snapshots
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(held) = cache.held.as_ref()
                    && held.revision == revision
                    && held.live == live
                {
                    return Ok(First::Cached(held.snapshot.clone()));
                }
                cache.planned = cache.planned.saturating_add(1);
                (cache.observed, cache.planned)
            };
            let planned = admissions::plan(
                &catalogue,
                &bridges,
                environment_id,
                &live,
                &kr_plugin_catalogue::this_host(),
            )
            .map_err(ProtocolError::from)?;
            Ok(First::Planned(Box::new(planned), began, order))
        });
        let (planned, began, order) = match tokio::time::timeout_at(deadline, first)
            .await
            .map_err(|_| busy())?
            .map_err(|error| {
                ProtocolError::new(ErrorCode::StorageUnavailable, error.to_string())
            })?? {
            First::Cached(snapshot) => return Ok(Some(snapshot)),
            First::Planned(planned, began, order) => (*planned, began, order),
        };
        let revision = planned.revision();
        let snapshots = Arc::clone(&self.snapshots);
        #[cfg(feature = "testing")]
        let hook = self.testing_hook();
        #[cfg(feature = "testing")]
        let carried = Arc::clone(&self.policies_carried);
        let second =
            tokio::task::spawn_blocking(move || -> Answer<Option<admissions::Snapshot>> {
                #[cfg(feature = "testing")]
                if let Some(hook) = &hook {
                    (hook.0)(TestingPoint::PackageChecks);
                }
                let mut snapshot = planned.complete().map_err(ProtocolError::from)?;
                #[cfg(feature = "testing")]
                carried
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(snapshot.policy);
                // Include every field that affects either projection, plus the exact inputs.
                // The digest only orders fresh checks. A partial result is never a cache hit.
                let partial = if snapshot.is_partial() {
                    let bytes = kr_cbor::to_canonical_vec(&(
                        revision,
                        &key,
                        snapshot.policy,
                        &snapshot.packages,
                        &snapshot.releases,
                        &snapshot.withheld,
                    ))
                    .map_err(|error| {
                        ProtocolError::new(ErrorCode::StorageUnavailable, error.to_string())
                    })?;
                    Some(kr_cbor::sha256(&bytes))
                } else {
                    None
                };
                let covered = snapshot.covered();
                let mut cache = snapshots
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // An older fault must not displace a later verified whole snapshot.
                // A cache hit is not a new read and cannot establish a repair.
                if partial.is_some() && order < cache.newest_whole {
                    return Ok(None);
                }
                let same_fault = partial.is_some() && partial == cache.partial;
                if cache.observed != began && !same_fault {
                    return Ok(None);
                }
                if let Some(workers) = &workers
                    && !workers.covers_live(&covered)
                {
                    return Ok(None);
                }
                if partial.is_some() || cache.partial.is_some() {
                    cache.observed = cache.observed.saturating_add(1);
                    if !same_fault {
                        cache.epoch = cache.epoch.saturating_add(1);
                    }
                    if let Some(workers) = workers {
                        workers.require_all(cache.epoch);
                    }
                }
                if partial.is_none() {
                    cache.newest_whole = cache.newest_whole.max(order);
                }
                cache.partial = partial;
                snapshot.epoch = cache.epoch;
                cache.held = partial.is_none().then(|| CachedSnapshot {
                    revision,
                    live: key,
                    snapshot: snapshot.clone(),
                });
                drop(cache);
                #[cfg(feature = "testing")]
                if let Some(hook) = &hook {
                    (hook.0)(TestingPoint::Recorded);
                }
                Ok(Some(snapshot))
            });
        tokio::time::timeout_at(deadline, second)
            .await
            .map_err(|_| busy())?
            .map_err(|error| ProtocolError::new(ErrorCode::StorageUnavailable, error.to_string()))?
    }

    /// Makes the next raise of the admission revision for moved package limits fail, as a store
    /// that does not answer would, for this host's own tests.
    #[cfg(feature = "testing")]
    pub fn fail_next_revision_raise(&self) {
        self.raise_fault
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Returns the disable policy each snapshot this module computed carried, oldest first, for
    /// this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn policies_carried(&self) -> Vec<kr_protocol::admission::RevocationPolicy> {
        self.policies_carried
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Runs `hook` at each [`TestingPoint`] a computation of this module reaches.
    #[cfg(feature = "testing")]
    pub fn at_testing_point(&self, hook: impl Fn(TestingPoint) + Send + Sync + 'static) {
        *self
            .testing_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(TestingHook(Arc::new(hook)));
    }

    /// Runs the hook of a test, where one is set, at `point`.
    #[cfg(feature = "testing")]
    pub(crate) fn reached(&self, point: TestingPoint) {
        if let Some(hook) = self.testing_hook() {
            (hook.0)(point);
        }
    }

    #[cfg(feature = "testing")]
    fn testing_hook(&self) -> Option<TestingHook> {
        self.testing_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Runs `work`, which reads or changes the catalogue the caller holds, without holding a
    /// thread the daemon's other tasks run on.
    ///
    /// The catalogue's work between its awaits is blocking: a wait for the repository's file lock,
    /// a flush, a transaction, the parse of an index that lists ten thousand entries. On the
    /// worker that polls the task it keeps every task queued on that worker waiting, a terminal's
    /// input among them. On a multi-thread runtime the worker hands what it was running to another
    /// thread before it blocks; on any other runtime, which no daemon here is, there is no thread
    /// to hand it to and the work runs where it is. The lock is waited for before this, never
    /// inside it, so no thread is held for a wait.
    fn off_the_executor<R>(&self, work: impl FnOnce() -> R) -> R {
        #[cfg(feature = "testing")]
        let hook = self.testing_hook();
        let held = move || {
            #[cfg(feature = "testing")]
            if let Some(hook) = hook {
                (hook.0)(TestingPoint::Held);
            }
            work()
        };
        if on_a_multi_thread_runtime() {
            tokio::task::block_in_place(held)
        } else {
            held()
        }
    }

    /// Runs `work`, which awaits what a change of the catalogue awaits, without holding a thread
    /// the daemon's other tasks run on: as [`Self::off_the_executor`], on the thread the worker
    /// leaves to the future.
    ///
    /// The future is driven to its end on that one thread, a synchronisation's waits for the
    /// network included, so a change holds one thread for as long as it runs. It cannot be
    /// abandoned part way: a task that holds it is stopped only by the runtime ending, which waits
    /// for it. The network route runs a change in a task of its own and waits for that task with a
    /// bound, and the local route runs it in a task of its own and waits for it without one; either
    /// way nothing aborts a change that has begun. The plan of an installation a person confirms
    /// is no change and is not run so: it is reached in the handler of the connection that asked,
    /// and the connection's end is not seen until the plan's fetch of the manifest is over.
    async fn off_the_executor_async<W: std::future::Future>(&self, work: W) -> W::Output {
        // Only a build with the testing hooks has anything to say before the work is awaited.
        #[cfg(feature = "testing")]
        let work = {
            let hook = self.testing_hook();
            async move {
                if let Some(hook) = hook {
                    (hook.0)(TestingPoint::Held);
                }
                work.await
            }
        };
        if on_a_multi_thread_runtime() {
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(work))
        } else {
            work.await
        }
    }

    /// Returns the admission revision now, waiting for the catalogue no later than `deadline`.
    ///
    /// # Errors
    ///
    /// Returns `RESOURCE_UNAVAILABLE` when the catalogue stays busy past `deadline`, and the refusal
    /// the catalogue decided when the record cannot be read.
    pub async fn admission_revision_within(&self, deadline: tokio::time::Instant) -> Answer<u64> {
        self.hold_revision_within(deadline)
            .await
            .map(|(revision, _)| revision)
    }

    /// Keep the revision stable until the caller checks the snapshot against the reports.
    /// Drop the guard before waiting for anything else.
    pub(crate) async fn hold_revision_within(
        &self,
        deadline: tokio::time::Instant,
    ) -> Answer<(u64, tokio::sync::OwnedMutexGuard<Catalogue>)> {
        self.read_holding(deadline, |catalogue| {
            catalogue.admission_revision().map_err(ProtocolError::from)
        })
        .await
    }

    /// Puts the enrolment budgets this host's configuration holds in force for the changes that
    /// follow, and the limits they set in force for every check the catalogue makes from now on.
    ///
    /// Package limits that move move what the admissions carry with no record changing, so the
    /// admission revision rises with them, in one step under the catalogue's own lock: the
    /// revision is raised first and the budgets are put in force once it is written. No read of
    /// the catalogue sees the old revision with the new limits or the new revision with the old
    /// ones, and every snapshot under the new limits is above every one under the old. Returns true
    /// when the package limits moved, so the caller sends every worker a round.
    ///
    /// # Errors
    ///
    /// Returns the refusal the catalogue gave when the revision could not be raised, and then
    /// nothing is put in force: the budgets and limits in force still differ from `budgets`, so
    /// the next acceptance of the same configuration tries again.
    pub async fn put_budgets_in_force(
        &self,
        budgets: kr_protocol::hostinfo::configuration::EnrolmentBudgets,
    ) -> Answer<bool> {
        let mut catalogue = self.catalogue.lock().await;
        let limits = limits_of(&budgets);
        let moved = self.limits.get().package != limits.package;
        if moved {
            #[cfg(feature = "testing")]
            if self
                .raise_fault
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(ProtocolError::new(
                    ErrorCode::StorageUnavailable,
                    "the admission revision could not be written",
                ));
            }
            catalogue
                .raise_admission_revision(&Owner::acting())
                .map_err(ProtocolError::from)?;
        }
        *self
            .budgets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = budgets;
        self.limits.put(limits);
        Ok(moved)
    }

    /// Puts the disable policy this host's configuration decides in force for the admissions that
    /// follow, and returns true when that changed what was in force, so the caller sends every
    /// worker a round.
    ///
    /// The policy is part of what the admissions carry, so the admission revision rises with it,
    /// in the same commit that records the policy, under the catalogue's own lock: no read of the
    /// catalogue sees the new policy at the old revision. A policy equal to the one in force
    /// changes nothing and raises nothing, and a record that cannot be read is replaced by the
    /// policy the configuration decides.
    ///
    /// # Errors
    ///
    /// Returns the refusal the catalogue gave when the policy could not be recorded, and then the
    /// policy in force is the one before: the next acceptance of the same configuration tries
    /// again.
    pub async fn put_disable_policy_in_force(
        &self,
        policy: kr_protocol::admission::RevocationPolicy,
    ) -> Answer<bool> {
        let mut catalogue = self.catalogue.lock().await;
        let wanted = admissions::disable_policy_of(policy);
        if matches!(catalogue.disable_policy(), Ok(held) if held == wanted) {
            return Ok(false);
        }
        #[cfg(feature = "testing")]
        if self
            .raise_fault
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ProtocolError::new(
                ErrorCode::StorageUnavailable,
                "the admission revision could not be written",
            ));
        }
        record_disable_policy(&mut catalogue, wanted).map_err(ProtocolError::from)
    }

    /// The adapters the catalogue admits under now, or none stated for every adapter the host
    /// qualifies.
    #[must_use]
    pub fn adapters_in_force(&self) -> Option<std::collections::BTreeSet<PluginId>> {
        self.adapters_in_force
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether `wanted` is in force and no change holds the catalogue to set another list, so
    /// nothing has to change and nothing can replace it.
    #[must_use]
    pub fn adapters_settled_at(
        &self,
        wanted: &Option<std::collections::BTreeSet<PluginId>>,
    ) -> bool {
        self.adapters_in_force() == *wanted
            && !self
                .setting_adapters
                .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Puts the adapters the organisations' policies allow in force for the admissions that
    /// follow, or every adapter with `None`, and returns true when that changed what was in force,
    /// so the caller sends every worker a round.
    ///
    /// `allowed` is read once before anything is waited for: a list that is already in force
    /// changes nothing and waits for nothing, unless another change holds the catalogue to set a
    /// list, which may still replace it. Otherwise it is read again once this call holds the
    /// catalogue, which is what the host's policy says at that moment, so two changes cannot leave
    /// the list of the older one in force. The wait for the catalogue, which a synchronisation
    /// holds across its network work, ends at `deadline`.
    ///
    /// # Errors
    ///
    /// Returns `RESOURCE_UNAVAILABLE` when the catalogue is still busy at `deadline`, and the
    /// refusal the catalogue gave when the revision could not be raised. A list that was put in
    /// force before the refusal stays in force, and the bridges follow it; the list in force is
    /// otherwise the one before. The same call again tries again.
    pub async fn put_allowed_adapters(
        &self,
        allowed: impl Fn() -> Option<std::collections::BTreeSet<PluginId>>,
        deadline: tokio::time::Instant,
    ) -> Answer<bool> {
        if self.adapters_settled_at(&allowed()) {
            return Ok(false);
        }
        let mut catalogue = tokio::time::timeout_at(deadline, self.catalogue.lock())
            .await
            .map_err(|_| ProtocolError::new(ErrorCode::ResourceUnavailable, BUSY_FOR_ADAPTERS))?;
        let _setting = SettingAdapters::begin(&self.setting_adapters);
        let (moved, refused, followed) = self.off_the_executor(|| {
            // The list is read again once it is in force: a change that was made while this one
            // held the catalogue is not answered from the list in force (see above), and one that
            // is made after this read is found by this check, so the loop ends only on a list
            // that the policy still states.
            let mut moved = false;
            let mut refused = None;
            loop {
                let wanted = allowed();
                #[cfg(feature = "testing")]
                if self
                    .raise_fault
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    refused = Some(ProtocolError::new(
                        ErrorCode::StorageUnavailable,
                        "the admission revision could not be written",
                    ));
                    break;
                }
                match catalogue.set_allowed_adapters(wanted.clone(), &Owner::acting()) {
                    Ok(changed) => moved |= changed,
                    Err(error) => {
                        refused = Some(ProtocolError::from(error));
                        break;
                    }
                }
                *self
                    .adapters_in_force
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = wanted.clone();
                if allowed() == wanted {
                    break;
                }
            }
            // The list changed which packages may run in an application's name, so each bridge
            // follows what its installation now wants, under the same lock and after the
            // change's commit, as a plugin change's bridge does. A list put in force before a
            // refusal is followed too: the packages it leaves out do not keep a registration.
            let followed = moved.then(|| {
                let subjects = bridge_subjects(&catalogue, &self.bridges, self.environment_id);
                self.wanted_bridges(&catalogue, subjects)
            });
            (moved, refused, followed)
        });
        if let Some(wanted) = followed {
            self.follow_bridges(wanted).await;
        }
        match refused {
            Some(error) => Err(error),
            None => Ok(moved),
        }
    }

    /// What each of `subjects`' installations wants of its native bridge, read from the catalogue
    /// the caller holds.
    fn wanted_bridges(
        &self,
        catalogue: &Catalogue,
        subjects: Vec<PluginId>,
    ) -> Vec<(PluginId, CatalogueResult<WantedBridge>)> {
        subjects
            .into_iter()
            .map(|plugin_id| {
                let wanted = wanted_bridge(catalogue, self.environment_id, &plugin_id);
                (plugin_id, wanted)
            })
            .collect()
    }

    /// Brings each native bridge to what its installation wants. What a bridge does is its own
    /// journal's and never changes the answer of the change that moved it.
    async fn follow_bridges(&self, wanted: Vec<(PluginId, CatalogueResult<WantedBridge>)>) {
        for (plugin_id, wanted) in wanted {
            let bridges = Arc::clone(&self.bridges);
            let followed = tokio::task::spawn_blocking(move || {
                reconcile_bridge(&bridges, &plugin_id, wanted);
            })
            .await;
            if let Err(error) = followed {
                eprintln!("kr-controller: a native bridge was not reconciled: {error}");
            }
        }
    }

    /// Resolves a confirmation subject the catalogue describes into what its challenge names and
    /// what an owner device is shown, from the exact `catalogue.add` or `plugin.install` request
    /// and from what this host holds, never from anything the caller says about the request.
    ///
    /// The digest is the one the effect builds from the same request, so the challenge issued for
    /// a subject is spent by that request and by no other. For an installation that asks for a
    /// native bridge the statement is read from the verified manifest of the exact package hash,
    /// which may have to be fetched, so this runs before the challenge exists and nothing is
    /// issued for a release whose manifest cannot be read.
    ///
    /// # Errors
    ///
    /// Returns `INVALID_ARGUMENT` for a request that already carries a proof or for a subject the
    /// catalogue does not describe, and the refusal the same request would meet: another
    /// environment, a budget this host does not allow, a root that cannot be read, a repository
    /// that is not enrolled, or a release the index does not carry.
    pub async fn resolve_confirmation(
        &self,
        subject: &kr_protocol::confirmation::ConfirmationSubject,
    ) -> Answer<crate::service::net::owner::Resolved> {
        use kr_protocol::confirmation::ConfirmationSubject;
        let carries_a_proof = || {
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                "a confirmation is asked for a request without its proof: the request that \
                 carries one is not waiting for an answer",
            )
        };
        match subject {
            ConfirmationSubject::CatalogueAdd(params) => {
                if params.owner_confirmation.is_present() {
                    return Err(carries_a_proof());
                }
                self.check_environment(params.environment_id)?;
                within_budgets(&params.budgets, &self.budgets_in_force())?;
                let enrolment = enrolment_from(params)?;
                let plan = trust_plan(params, &enrolment)?;
                let digest = plan.action_digest().map_err(plan_error)?;
                Ok(crate::service::net::owner::Resolved {
                    action: kr_protocol::confirmation::CatalogueTrustPlan::sensitive_action(),
                    digest,
                    destination: None,
                    rights: kr_protocol::scalars::CanonicalSet::new(),
                    display: plan.display(),
                    bootstrap: false,
                })
            }
            ConfirmationSubject::PluginInstall(params) => {
                if params.owner_confirmation.is_present() {
                    return Err(carries_a_proof());
                }
                self.check_environment(params.environment_id)?;
                let mut catalogue = self.catalogue.lock().await;
                let planned = self
                    .off_the_executor_async(install_plan(&mut catalogue, params))
                    .await;
                drop(catalogue);
                let (plan, _) = planned?;
                let digest = plan.action_digest().map_err(plan_error)?;
                Ok(crate::service::net::owner::Resolved {
                    action: kr_protocol::confirmation::PluginInstallPlan::sensitive_action(),
                    digest,
                    destination: None,
                    rights: kr_protocol::scalars::CanonicalSet::new(),
                    display: plan.display(),
                    bootstrap: false,
                })
            }
            _ => Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                "the catalogue describes a repository's root and an installation, and nothing \
                 else",
            )),
        }
    }

    pub(crate) async fn resolve_setup(
        &self,
        params: wire::PluginSetupParams,
        actor: ActorId,
        host: kr_protocol::ids::DeviceId,
        pairing: Digest256,
        winner: (u64, agent_programs::Selection),
        deadline: tokio::time::Instant,
    ) -> Answer<(
        kr_protocol::confirmation::PluginSetupPlan,
        agent_programs::Selection,
    )> {
        self.check_environment(params.environment_id)?;
        self.read_within(deadline, move |catalogue| {
            let plan = catalogue
                .setup_plan(&params, host, &actor, pairing, winner.1.identity())
                .map_err(ProtocolError::from)?;
            require_setup_revision(&plan, winner.0)?;
            winner.1.while_current(|| ())?;
            Ok((plan, winner.1))
        })
        .await
    }

    // Hold this guard across the route claim and issuance. No route exists for
    // a request that timed out before the final check.
    pub(crate) async fn lock_setup(
        &self,
        deadline: tokio::time::Instant,
        (plan, selection): (
            kr_protocol::confirmation::PluginSetupPlan,
            agent_programs::Selection,
        ),
    ) -> Answer<(
        tokio::sync::OwnedMutexGuard<Catalogue>,
        agent_programs::Selection,
        crate::service::net::owner::Resolved,
    )> {
        #[cfg(feature = "testing")]
        self.reached(TestingPoint::BeforeIssue);
        let catalogue = tokio::time::timeout_at(deadline, Arc::clone(&self.catalogue).lock_owned())
            .await
            .map_err(|_| busy())?;
        let checked = tokio::task::spawn_blocking(move || {
            let current = catalogue
                .setup_plan(
                    &plan.params,
                    plan.host_device_id,
                    &plan.actor_id,
                    plan.pairing_digest,
                    selection.identity(),
                )
                .map_err(ProtocolError::from)?;
            if current != plan {
                return Err(setup_refused());
            }
            selection.while_current(|| ())?;
            Ok((
                catalogue,
                selection,
                crate::service::net::owner::Resolved {
                    action: kr_protocol::pairing::SensitiveAction::GrantExecutableCapability,
                    digest: plan.action_digest().map_err(plan_error)?,
                    destination: None,
                    rights: kr_protocol::scalars::CanonicalSet::new(),
                    display: kr_protocol::confirmation::ConfirmationDisplay::PluginSetup(Box::new(
                        plan,
                    )),
                    bootstrap: false,
                },
            ))
        });
        tokio::time::timeout_at(deadline, checked)
            .await
            .map_err(|_| busy())?
            .map_err(|error| ProtocolError::new(ErrorCode::StorageUnavailable, error.to_string()))?
    }

    /// Returns the disable policy in force.
    ///
    /// # Errors
    ///
    /// Returns the refusal the catalogue gave when the setting cannot be read.
    pub async fn disable_policy_in_force(
        &self,
    ) -> Answer<kr_protocol::admission::RevocationPolicy> {
        let catalogue = self.catalogue.lock().await;
        catalogue
            .disable_policy()
            .map(admissions::revocation_policy_of)
            .map_err(ProtocolError::from)
    }

    /// Returns the enrolment budgets in force.
    #[must_use]
    pub fn budgets_in_force(&self) -> kr_protocol::hostinfo::configuration::EnrolmentBudgets {
        *self
            .budgets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns one evidence record per enrolled repository, for the doctor, waiting no later than
    /// `deadline`.
    ///
    /// # Errors
    ///
    /// Returns `RESOURCE_UNAVAILABLE` when the catalogue stays busy or the read runs past
    /// `deadline`, and the refusal the catalogue decided when its records cannot be read.
    pub async fn evidence_within(
        &self,
        deadline: tokio::time::Instant,
    ) -> Answer<Vec<crate::config::catalogue::RepositoryEvidence>> {
        self.read_within(deadline, |catalogue| {
            evidence::repositories(catalogue).map_err(ProtocolError::from)
        })
        .await
    }

    /// Runs `read` on the catalogue on a thread that may block, waiting for the catalogue and for
    /// the read no later than `deadline`. A read still running then finishes on its own, holding
    /// the catalogue until it does, and its answer is dropped.
    async fn read_within<T: Send + 'static>(
        &self,
        deadline: tokio::time::Instant,
        read: impl FnOnce(&Catalogue) -> Answer<T> + Send + 'static,
    ) -> Answer<T> {
        self.read_holding(deadline, read)
            .await
            .map(|(result, _)| result)
    }

    async fn read_holding<T: Send + 'static>(
        &self,
        deadline: tokio::time::Instant,
        read: impl FnOnce(&Catalogue) -> Answer<T> + Send + 'static,
    ) -> Answer<(T, tokio::sync::OwnedMutexGuard<Catalogue>)> {
        let catalogue = tokio::time::timeout_at(deadline, Arc::clone(&self.catalogue).lock_owned())
            .await
            .map_err(|_| busy())?;
        #[cfg(feature = "testing")]
        let hook = self.testing_hook();
        let task = tokio::task::spawn_blocking(move || {
            #[cfg(feature = "testing")]
            if let Some(hook) = hook {
                (hook.0)(TestingPoint::Records);
            }
            read(&catalogue).map(|result| (result, catalogue))
        });
        tokio::time::timeout_at(deadline, task)
            .await
            .map_err(|_| busy())?
            .map_err(|error| ProtocolError::new(ErrorCode::StorageUnavailable, error.to_string()))?
    }

    /// Returns the admission revision now.
    ///
    /// # Errors
    ///
    /// Returns the refusal the catalogue decided when the record cannot be read.
    pub async fn admission_revision(&self) -> Answer<u64> {
        self.catalogue
            .lock()
            .await
            .admission_revision()
            .map_err(ProtocolError::from)
    }

    /// Returns the admission revision and the release every installation in this environment
    /// holds, by the key a live release is found by, read together and waiting for the catalogue
    /// no later than `deadline`.
    ///
    /// # Errors
    ///
    /// Returns `RESOURCE_UNAVAILABLE` when the catalogue stays busy past `deadline`, and the refusal
    /// the catalogue decided when a record cannot be read.
    pub async fn installed_within(
        &self,
        deadline: tokio::time::Instant,
    ) -> Answer<(u64, std::collections::BTreeSet<bridge::ReleaseKey>)> {
        let environment_id = self.environment_id;
        self.read_within(deadline, move |catalogue| {
            let revision = catalogue
                .admission_revision()
                .map_err(ProtocolError::from)?;
            let installed = catalogue
                .installations()
                .map_err(ProtocolError::from)?
                .into_iter()
                .filter(|installation| installation.environment_id == environment_id)
                .map(|installation| installed_key(&installation))
                .collect();
            Ok((revision, installed))
        })
        .await
    }

    /// Returns what each installation in this environment holds that the list of agent programs
    /// tells, waiting for the catalogue no later than `deadline`.
    ///
    /// # Errors
    ///
    /// Returns `RESOURCE_UNAVAILABLE` when the catalogue stays busy past `deadline`, and the refusal
    /// the catalogue decided when a record cannot be read.
    pub async fn standings_within(
        &self,
        deadline: tokio::time::Instant,
        revision: Option<u64>,
    ) -> Answer<(
        Vec<agent_programs::Standing>,
        Vec<kr_plugin_catalogue::setup::Candidate>,
        kr_plugin_catalogue::setup::Evidence,
    )> {
        let environment_id = self.environment_id;
        self.read_within(deadline, move |catalogue| {
            let discovery = catalogue
                .discovery(environment_id, revision)
                .map_err(ProtocolError::from)?;
            let standings = discovery
                .installations
                .into_iter()
                .map(|installation| {
                    // The copy of the package this installation holds, by the hash it was installed
                    // under; a copy that is gone, altered or unreadable is none.
                    let manifest = catalogue
                        .store_of(&installation)
                        .installed_manifest(installation.package_digest)
                        .ok()
                        .flatten()
                        .and_then(|bytes| {
                            serde_json::from_slice::<kr_plugin_sdk::plugin::PluginManifest>(&bytes)
                                .ok()
                        });
                    agent_programs::Standing {
                        grant_held: installation
                            .grant
                            .holds(PluginCapability::CommandIntegrationLaunch),
                        package_digest: installation.package_digest,
                        plugin_id: installation.plugin_id,
                        enabled: installation.enabled,
                        manifest,
                    }
                })
                .collect();
            Ok((standings, discovery.candidates, discovery.evidence))
        })
        .await
    }

    pub(crate) async fn discovery_current(
        &self,
        deadline: tokio::time::Instant,
        evidence: kr_plugin_catalogue::setup::Evidence,
    ) -> Answer<bool> {
        let environment = self.environment_id;
        self.read_within(deadline, move |catalogue| {
            catalogue
                .discovery_current(environment, &evidence)
                .map_err(ProtocolError::from)
        })
        .await
    }

    /// The search path this daemon looks for programs on, as the native bridges hold it. A clone
    /// shares its record.
    #[must_use]
    pub fn search_path(&self) -> crate::search_path::SearchPath {
        self.bridges.search_path()
    }

    /// Returns true when this daemon serves the method.
    #[must_use]
    pub fn serves(method: Method) -> bool {
        matches!(
            method.group(),
            MethodGroup::PluginCatalogues | MethodGroup::Plugins
        )
    }

    /// Checks that a catalogue mutation's envelope and its parameters name the same subject.
    ///
    /// A catalogue and a package belong to an environment, not to a session or a foreground
    /// application, so a target that names one is refused rather than producing a receipt against
    /// something the effect never touched.
    ///
    /// # Errors
    ///
    /// Returns [`crate::ControllerError::InvalidArgument`] when the two disagree.
    pub fn check_subject(method: Method, mutation: &MutationRequest) -> crate::Result<()> {
        if mutation.target.session_id.is_present()
            || mutation.target.application_instance_id.is_present()
        {
            return Err(crate::ControllerError::InvalidArgument(format!(
                "{} acts on a catalogue or a package, not on a session or an application",
                method.as_str()
            )));
        }
        let named = match method {
            Method::CatalogueAdd => subject::<wire::CatalogueAddParams>(&mutation.params)?,
            Method::CatalogueSync => subject::<wire::CatalogueSyncParams>(&mutation.params)?,
            Method::CataloguePin => subject::<wire::CataloguePinParams>(&mutation.params)?,
            Method::CatalogueRemove => subject::<wire::CatalogueRemoveParams>(&mutation.params)?,
            Method::PluginSetup => subject::<wire::PluginSetupParams>(&mutation.params)?,
            Method::PluginInstall => subject::<wire::PluginInstallParams>(&mutation.params)?,
            Method::PluginRemove => subject::<wire::PluginRemoveParams>(&mutation.params)?,
            Method::PluginPin => subject::<wire::PluginPinParams>(&mutation.params)?,
            Method::PluginEnable | Method::PluginDisable => {
                subject::<wire::PluginEnableParams>(&mutation.params)?
            }
            Method::PluginGrant => subject::<wire::PluginGrantParams>(&mutation.params)?,
            _ => {
                return Err(crate::ControllerError::InvalidArgument(format!(
                    "{} is not a catalogue mutation this daemon serves",
                    method.as_str()
                )));
            }
        };
        if named != mutation.target.environment_id {
            return Err(crate::ControllerError::InvalidArgument(
                "the request's target and its parameters name different environments".to_owned(),
            ));
        }
        Ok(())
    }

    /// Returns the catalogue itself, for a caller that already holds the daemon.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn catalogue(&self) -> &Arc<Mutex<Catalogue>> {
        &self.catalogue
    }

    /// Serves one catalogue or plugin read and returns the frame it answers with.
    ///
    /// `view` is what the workers reported, which `plugin.list` counts from; every other read
    /// takes none.
    #[must_use]
    pub async fn read_frame(
        &self,
        ingress: ActorIngress,
        request: &Request,
        view: Option<&bridge::LiveView>,
    ) -> ControlFrame {
        frame(request.request_id, self.read(ingress, request, view).await)
    }

    /// Serves one catalogue or plugin read.
    ///
    /// `ingress` is where the request arrived. The registry lists each of these reads at more than
    /// one ingress, so the answer is decided at the caller's own: a method kept to private IPC
    /// stays unreachable from a paired device even though this module serves both.
    ///
    /// # Errors
    ///
    /// Returns the refusal the catalogue decided, under the catalogue's own code.
    pub async fn read(
        &self,
        ingress: ActorIngress,
        request: &Request,
        view: Option<&bridge::LiveView>,
    ) -> Answer<ParamsValue> {
        let Some(method) = request.method.method() else {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "the method is not in the registry",
            ));
        };
        match kr_protocol::method::decide(request.method.as_str(), request.method_version, ingress)
        {
            kr_protocol::authority::AuthorityDecision::Listed(_) => {}
            kr_protocol::authority::AuthorityDecision::Denied(reason) => {
                return Err(match reason.error_code() {
                    ErrorCode::UnsupportedSchema => ProtocolError::new(
                        ErrorCode::UnsupportedSchema,
                        format!(
                            "{} is not implemented at version {}",
                            request.method.as_str(),
                            request.method_version
                        ),
                    ),
                    _ => ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        format!(
                            "{} is not a read this daemon serves",
                            request.method.as_str()
                        ),
                    ),
                });
            }
        }
        let catalogue = self.catalogue.lock().await;
        self.off_the_executor(|| self.read_locked(method, request, view, &catalogue))
    }

    /// Serves one catalogue or plugin read from the catalogue the caller holds, which reads
    /// records, indexes and packages and does not await.
    fn read_locked(
        &self,
        method: Method,
        request: &Request,
        view: Option<&bridge::LiveView>,
        catalogue: &Catalogue,
    ) -> Answer<ParamsValue> {
        match method {
            Method::CatalogueList => {
                let params: wire::CatalogueListParams = typed(&request.params)?;
                self.check_environment(params.environment_id)?;
                let views = catalogue.repository_views().map_err(ProtocolError::from)?;
                encode(&wire::CatalogueListResult {
                    catalogues: views.iter().map(summary).collect(),
                    enrolment_budgets: wire_budgets(&self.budgets_in_force()),
                })
            }
            Method::PluginList => {
                let params: wire::PluginListParams = typed(&request.params)?;
                self.check_environment(params.environment_id)?;
                let views = catalogue
                    .installation_views(params.environment_id)
                    .map_err(ProtocolError::from)?;
                let empty = bridge::LiveView::default();
                let view = view.unwrap_or(&empty);
                // Counts read at another revision than the one this answer renders are not given:
                // a change committed since the workers answered makes them unknown.
                let current = catalogue
                    .admission_revision()
                    .map_err(ProtocolError::from)?;
                let counts = view.counts.as_ref().filter(|_| view.revision == current);
                let admissions = view
                    .admissions
                    .as_ref()
                    .filter(|admissions| admissions.revision == current);
                let mut plugins = Vec::with_capacity(views.len());
                for installation in &views {
                    let mut summary = plugin_summary(installation)?;
                    let key = installed_key(&installation.installation);
                    summary.live_bindings = Nullable::from(counts.map(|counts| {
                        U64::new(counts.get(&key).map_or(0, |(_, count, _)| *count))
                    }));
                    let said = admissions.and_then(|admissions| {
                        admissions.admission_of(
                            &installation.installation.plugin_id,
                            installation.installation.package_digest,
                        )
                    });
                    summary.admission =
                        Nullable::from(match (&installation.index_unreadable, said) {
                            // What the host's own records decide stands whatever the index is in.
                            (
                                Some(_),
                                Some(
                                    left @ wire::PluginAdmission::LeftOut {
                                        reason:
                                            wire::PluginLeftOutReason::Disabled
                                            | wire::PluginLeftOutReason::NotAllowed,
                                        ..
                                    },
                                ),
                            ) => Some(left),
                            // The rest of what the admissions say of it would need the index.
                            (Some(detail), _) => Some(wire::PluginAdmission::LeftOut {
                                reason: wire::PluginLeftOutReason::Incomplete,
                                detail: detail.clone(),
                            }),
                            (None, said) => said,
                        });
                    plugins.push(summary);
                }
                let installed: std::collections::BTreeSet<bridge::ReleaseKey> = views
                    .iter()
                    .map(|installation| installed_key(&installation.installation))
                    .collect();
                // Every release a worker reports that no installation describes stays listed,
                // ending where it ends, until its bindings close; its revocation is its own
                // origin's.
                let left: Vec<kr_protocol::admission::LiveRelease> = view
                    .live
                    .iter()
                    .filter(|(key, _)| !installed.contains(*key))
                    .map(|(_, (release, _))| release.clone())
                    .collect();
                let (states, withheld) = admissions::release_states(
                    catalogue,
                    self.environment_id,
                    &left,
                    &kr_plugin_catalogue::this_host(),
                )
                .map_err(ProtocolError::from)?;
                let live_releases = left
                    .iter()
                    .map(|release| {
                        let key = bridge::key_of(release);
                        let state = states.iter().find(|state| {
                            (
                                state.plugin_id.clone(),
                                state.package_digest,
                                state.origin.clone(),
                            ) == key
                        });
                        kr_protocol::admission::LiveReleaseSummary {
                            plugin_id: release.plugin_id.clone(),
                            version: release.version.clone(),
                            package_digest: kr_plugin_sdk::digest::PayloadDigest::from_bytes(
                                *release.package_digest.as_bytes(),
                            )
                            .to_string(),
                            catalogue_id: release.origin.repository_id.clone(),
                            live_bindings: Nullable::from(counts.map(|counts| {
                                U64::new(counts.get(&key).map_or(0, |(_, count, _)| *count))
                            })),
                            // A release held back shows what its state says, which is the end only
                            // where the host's own records decide it, and not what a worker
                            // reported of it: that would say what the index would have said.
                            ending: (!withheld.contains(&key)
                                && view.live.get(&key).is_some_and(|(_, ending)| *ending))
                                || state.is_some_and(|state| state.ends_at_next_boundary),
                            revoked: state.is_some_and(|state| state.revocation.is_present()),
                        }
                    })
                    .collect();
                encode(&wire::PluginListResult {
                    plugins,
                    live_releases,
                })
            }
            Method::PluginCapabilities => {
                let params: wire::PluginCapabilitiesParams = typed(&request.params)?;
                self.check_environment(params.environment_id)?;
                let view = catalogue
                    .installation_view(params.environment_id, &params.plugin_id)
                    .map_err(ProtocolError::from)?;
                let installation = &view.installation;
                // The repository may have been removed since this package was installed. An
                // installed package stays usable, so an answer about it never depends on an
                // enrolment: no enrolment and no index are answers, and the evidence is then built
                // from what the installation itself recorded. A record or an index this host
                // cannot read is not such an answer and is returned as the failure it is.
                let generation = match catalogue
                    .repository(&installation.repository)
                    .map_err(ProtocolError::from)?
                {
                    Some(_) => catalogue
                        .active(&installation.repository)
                        .map_err(ProtocolError::from)?
                        .map_or(1, |active| active.generation),
                    None => 1,
                };
                let current = catalogue
                    .current_index(&installation.repository)
                    .map_err(ProtocolError::from)?;
                let evidence_records = if let Some(index) = current.as_ref()
                    && let Some(entry) = index.find(&installation.plugin_id, &installation.version)
                {
                    evidence(entry, installation, generation)?
                } else {
                    fallback_evidence(installation, generation)?
                };
                encode(&wire::PluginCapabilitiesResult {
                    plugin: plugin_summary(&view)?,
                    capabilities: grants(&installation.requested, &view.decisions)?,
                    evidence: evidence_records,
                })
            }
            _ => Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                format!("{} is not a read this daemon serves", method.as_str()),
            )),
        }
    }

    /// Returns the answer a retained catalogue or plugin mutation is owed.
    #[must_use]
    pub async fn retained(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        _method: Method,
    ) -> Option<Recorded<ControlFrame>> {
        self.retained_frame(actor_id, mutation, _method)
            .await
            .map(Recorded::read)
    }

    /// The frame the record gives, before it is marked as read from a record.
    async fn retained_frame(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        _method: Method,
    ) -> Option<ControlFrame> {
        // A mutation whose digest cannot be computed is refused for that when it is performed;
        // there is no receipt to find for it here.
        let digest = kr_protocol::digest::mutation_digest(mutation, actor_id).ok()?;
        let catalogue = self.catalogue.lock().await;
        match catalogue.receipt(&receipt_key(actor_id, mutation.action_id)) {
            Ok(Some(record)) => Some(frame(
                mutation.request_id,
                answered(&record, &digest, mutation.action_id),
            )),
            Ok(None) => None,
            Err(error) => Some(frame(mutation.request_id, Err(error.into()))),
        }
    }

    /// Returns one catalogue action's receipt, for `action.read` in the host's own scope.
    ///
    /// The receipt belongs to the actor that submitted the action, and nobody else reads it here.
    /// `None` means this catalogue holds no receipt for that actor's action.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorCode::StorageUnavailable`] when the record cannot be read.
    pub async fn action_read(
        &self,
        actor_id: &ActorId,
        action_id: ActionId,
    ) -> Answer<Option<kr_protocol::receipt::ActionReadResult>> {
        let catalogue = self.catalogue.lock().await;
        let Some(record) = catalogue
            .receipt(&receipt_key(actor_id, action_id))
            .map_err(ProtocolError::from)?
        else {
            return Ok(None);
        };
        Ok(Some(action_read_result(actor_id, action_id, &record)?))
    }

    /// Serves one catalogue or plugin mutation and returns the frame it answers with, for a case
    /// that asks what the catalogue answered.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub async fn write_frame(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        confirmations: Option<&dyn OwnerConfirmations>,
        admission: Arc<dyn Admission>,
        removal: Option<(u64, u64)>,
    ) -> ControlFrame {
        frame(
            mutation.request_id,
            self.write(
                actor_id,
                mutation,
                method,
                confirmations,
                admission,
                removal,
            )
            .await
            .into_answer_for_test(),
        )
    }

    /// Serves one catalogue or plugin mutation as the owner acting directly, with no admission
    /// window to lapse, for a case that asks what the catalogue answered.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub async fn write_frame_admitted(
        &self,
        mutation: &MutationRequest,
        method: Method,
        confirmations: Option<&dyn OwnerConfirmations>,
    ) -> ControlFrame {
        let actor = ActorId::new("kr:local").expect("a default actor");
        self.write_frame(
            &actor,
            mutation,
            method,
            confirmations,
            Arc::new(Owner::acting()),
            None,
        )
        .await
    }

    /// Serves one catalogue or plugin mutation.
    ///
    /// `confirmations` is where the methods that need the owner's confirmation (adopting a root, a
    /// grant, an installation that widens what a package may do) check the owner's decision.
    /// `None` is a host with no enrolled owner signer, which refuses them rather than performing
    /// them under the identity of whoever called.
    ///
    /// `removal` is, for `plugin.remove`, how many live bindings the workers reported holding the
    /// package and the admission revision their reports were at; the removal answers with that
    /// count only when it commits right after that revision.
    ///
    /// An answer read from the record of an earlier submission of the action is given as a copy.
    /// An identifier another request spent on other parameters is refused as reused, which is this
    /// host's word about the identifier and no copy of what that action's record holds.
    ///
    /// # Errors
    ///
    /// Returns the refusal the catalogue decided, under the catalogue's own code.
    pub async fn write(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        confirmations: Option<&dyn OwnerConfirmations>,
        admission: Arc<dyn Admission>,
        removal: Option<(u64, u64)>,
    ) -> Given<Answer<ParamsValue>> {
        let mut catalogue = self.catalogue.lock().await;
        let mut basis = Basis::Effect;
        let standing = Arc::clone(&admission);
        let answer = self
            .off_the_executor_async(self.write_locked(
                &mut catalogue,
                actor_id,
                mutation,
                method,
                confirmations,
                admission,
                removal,
                &mut basis,
            ))
            .await;
        // A receipt another attempt left goes back only under the authority this attempt arrived
        // under, asked with the answer in hand, and its refusal is a copy that was withheld. A
        // reused identifier is no copy: the check's refusal replaces it and answers for this
        // request alone.
        Given::checked(
            answer,
            basis == Basis::Receipt,
            basis == Basis::ReusedIdentifier,
            || standing.check_retained().map_err(ProtocolError::from),
        )
    }

    /// Serves one catalogue or plugin mutation under the catalogue's lock: the claim, the change,
    /// what its failure settles and the bridges that follow it, all of which block.
    // Each argument is one part of the change: who asked, what, by which method, under whose
    // confirmation and admission, and what the workers reported about a package a removal ends.
    #[allow(clippy::too_many_arguments)]
    async fn write_locked(
        &self,
        catalogue: &mut Catalogue,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        confirmations: Option<&dyn OwnerConfirmations>,
        admission: Arc<dyn Admission>,
        removal: Option<(u64, u64)>,
        basis: &mut Basis,
    ) -> Answer<ParamsValue> {
        #[cfg(feature = "testing")]
        let admission: Arc<dyn Admission> = match self.testing_hook() {
            Some(hook) => Arc::new(Committing {
                inner: admission,
                hook,
            }),
            None => admission,
        };
        let digest = kr_protocol::digest::mutation_digest(mutation, actor_id)
            .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))?;
        let key = receipt_key(actor_id, mutation.action_id);
        // A receipt outlives the window that admitted its action (section 9), so it is read before
        // the admission's deadline is asked: a copy whose window passed while it waited for the
        // catalogue's lock is given the receipt, under the authority half of the check that `write`
        // asks of it. Only an action that has no receipt is held to the whole admission.
        match catalogue.receipt(&key) {
            Ok(Some(record)) => {
                *basis = Basis::of(&record, &digest);
                return answered(&record, &digest, mutation.action_id);
            }
            Ok(None) => {}
            Err(error) => {
                // A receipt that cannot be read says that one exists. What it refuses with goes
                // back only under the authority this attempt arrived under, as a receipt does.
                *basis = Basis::Receipt;
                return Err(error.into());
            }
        }
        admission.check().map_err(ProtocolError::from)?;
        let claim = ReceiptClaim {
            key: key.clone(),
            digest: digest.as_bytes().to_vec(),
            method: method.as_str().to_owned(),
            method_version: mutation.method_version.0,
            deadline_ms: admission.accepted_deadline_ms(),
        };
        // Claimed before anything is performed, and durably: a claim this host cannot record is a
        // refusal, because an action performed without one could be performed twice. The receipt
        // was read above under this lock, so the claim finds none.
        if let Claimed::Retained(record) = catalogue
            .claim(&claim, kr_ipc::now_ms().get())
            .map_err(ProtocolError::from)?
        {
            // Another attempt's receipt, found by the claim: `write` gives it back only under the
            // authority this attempt arrived under.
            *basis = Basis::of(&record, &digest);
            return answered(&record, &digest, mutation.action_id);
        }
        // Every change the action makes commits through this recording, so what it left behind
        // when it stops is known rather than guessed.
        let recording = Recording::new(&*admission);
        let outcome = self
            .perform_write(
                catalogue,
                mutation,
                method,
                confirmations,
                &recording,
                actor_id,
                &*admission,
                &claim,
                removal,
            )
            .await;
        let answer = match outcome {
            Ok(result) => Ok(result),
            Err(error) => {
                // Refused only when nothing of the action committed; anything else is unknown, and
                // the answer names what the action left behind. The caller is told the same thing
                // every later resubmission is told.
                let failure = recording.failure(&error);
                // A settlement this host cannot record leaves the claim dispatching, and every
                // later reader is told that is unknown: the action is never performed again, and
                // nobody is told it had no effect on the strength of a record that was never
                // written.
                let _ = catalogue.settle_failure(&claim, &failure, kr_ipc::now_ms().get());
                Err(failure.into_answer())
            }
        };
        // Each native bridge the change can move follows what its installation now wants, under
        // the same lock and after the change's commit: the package a plugin mutation names, and
        // every installed package after a change to a repository's generation, which can add or
        // withdraw the signed build records a recipe's version is read from. What a bridge does is
        // its own journal's and never changes the answer the change recorded.
        let subjects = match plugin_named(method, &mutation.params) {
            Some(plugin_id) => vec![plugin_id],
            None if matches!(
                method,
                Method::CatalogueSync | Method::CataloguePin | Method::CatalogueRemove
            ) =>
            {
                bridge_subjects(catalogue, &self.bridges, self.environment_id)
            }
            None => Vec::new(),
        };
        self.follow_after_commit(catalogue, subjects, &*admission)
            .await;
        answer
    }

    /// Brings each native bridge `subjects` names to what its installation now wants, after a
    /// change committed or stopped: the subjects first, then the admission revision rising where
    /// there are any, then each bridge read and followed.
    ///
    /// A bridge the admissions carry may move here, whether or not the change committed, so the
    /// admission revision rises first, under the change's own authority, every time: every
    /// snapshot computed before this is below every one after it, and every worker is sent the
    /// bridges as they are now. A change that raised it already raises it once more, which costs
    /// nothing a round does not. Where the revision cannot rise, no bridge moves; the daemon's next
    /// start or the next change follows them.
    async fn follow_after_commit(
        &self,
        catalogue: &mut Catalogue,
        subjects: Vec<PluginId>,
        authority: &dyn Authority,
    ) {
        let raised = subjects.is_empty()
            || match catalogue.raise_admission_revision(authority) {
                Ok(_) => true,
                Err(error) => {
                    eprintln!(
                        "kr-controller: the native bridges this change names were not followed, \
                         because the admission revision could not rise: {error}"
                    );
                    false
                }
            };
        let subjects = if raised { subjects } else { Vec::new() };
        let wanted = self.wanted_bridges(catalogue, subjects);
        self.follow_bridges(wanted).await;
    }

    /// Seeds the catalogue from the generation compiled into this host, under the catalogue's own
    /// lock: a request that reaches the catalogue meanwhile waits for it.
    ///
    /// The seed enrols with the budgets this host's configuration allows (the SDK's defaults, each
    /// capped by the configured maximum, and no mirror). A seed that activated a generation,
    /// installed a package or failed part way is followed as a synchronisation is: the revision
    /// rises, and every native bridge an installation holds is brought to what that installation
    /// now wants, because a bundled generation that is newer than the one in use can revoke a
    /// release whose bridge an owner confirmed. A seed that did nothing, or only recorded its own
    /// decision, moves no revision and no bridge.
    pub async fn seed(
        &self,
        bundle: &kr_plugin_catalogue::SeedBundle,
    ) -> kr_plugin_catalogue::SeedOutcome {
        let mut catalogue = self.catalogue.lock().await;
        self.off_the_executor_async(async {
            let budgets = seed_budgets(&self.budgets_in_force());
            let outcome = catalogue.seed(bundle, self.environment_id, budgets).await;
            if outcome.activated.is_some()
                || !outcome.installed.is_empty()
                || outcome.failure.is_some()
            {
                let subjects = bridge_subjects(&catalogue, &self.bridges, self.environment_id);
                self.follow_after_commit(&mut catalogue, subjects, &Owner::acting())
                    .await;
            }
            outcome
        })
        .await
    }

    // Each argument is one part of the change: what was asked, by whom, under which admission,
    // and what the workers reported about the package a removal ends.
    #[allow(clippy::too_many_arguments)]
    async fn perform_write(
        &self,
        catalogue: &mut Catalogue,
        mutation: &MutationRequest,
        method: Method,
        confirmations: Option<&dyn OwnerConfirmations>,
        admission: &dyn Authority,
        actor: &ActorId,
        registration: &dyn Admission,
        claim: &ReceiptClaim,
        removal: Option<(u64, u64)>,
    ) -> Answer<ParamsValue> {
        let now = kr_ipc::now_ms().get();
        let key = claim.key.clone();
        let mut answer: Option<ParamsValue> = None;
        match method {
            Method::CatalogueAdd => {
                let params: wire::CatalogueAddParams = typed(&mutation.params)?;
                self.check_environment(params.environment_id)?;
                within_budgets(&params.budgets, &self.budgets_in_force())?;
                let enrolment = enrolment_from(&params)?;
                // Adopting a root is the owner's act. The confirmation names this repository, this
                // root and this ceiling, so one obtained for a narrower enrolment does not adopt a
                // wider one. Re-anchoring an existing repository is two deliberate acts,
                // `catalogue.remove` and `catalogue.add`, so that a root never changes underneath
                // a repository somebody is already using.
                let plan = trust_plan(&params, &enrolment)?;
                let action_digest = plan.action_digest().map_err(plan_error)?;
                let (confirmations, confirmed) = confirm(
                    confirmations,
                    kr_protocol::confirmation::CatalogueTrustPlan::sensitive_action(),
                    action_digest,
                    params.owner_confirmation.as_ref(),
                    "enrolment",
                    self.off_the_network_clause.as_deref(),
                )?;
                let confirmed = Confirmed {
                    admission,
                    confirmed,
                    action_digest,
                    confirmations,
                    subject: "enrolment",
                };
                let mut render = settle(&mut answer, |transition| match transition {
                    Transition::Enrolled(view) => Ok(wire::CatalogueAddResult {
                        catalogue: summary(view),
                    }),
                    _ => Err(unexpected(transition)),
                });
                catalogue
                    .enrol_with(
                        enrolment,
                        &mut Change::settling(&confirmed, key, now, &mut render),
                    )
                    .map_err(ProtocolError::from)?;
            }
            Method::CatalogueSync => {
                let params: wire::CatalogueSyncParams = typed(&mutation.params)?;
                self.check_environment(params.environment_id)?;
                let id = repository_id(&params.catalogue_id)?;
                let mut render = settle(&mut answer, |transition| match transition {
                    Transition::Synced { outcome, .. } => Ok(wire::CatalogueSyncResult {
                        generation: outcome.generation,
                        entries: U64::new(outcome.entries as u64),
                        index_bytes: U64::new(outcome.index_bytes),
                        mirrored_payloads: U64::new(outcome.mirrored_payloads as u64),
                        delegations: outcome
                            .delegations
                            .iter()
                            .map(|(role, publisher_id)| wire::CatalogueDelegation {
                                role: role.clone(),
                                publisher_id: publisher_id.clone(),
                            })
                            .collect(),
                    }),
                    _ => Err(unexpected(transition)),
                });
                catalogue
                    .sync_with(&id, &mut Change::settling(admission, key, now, &mut render))
                    .await
                    .map_err(ProtocolError::from)?;
            }
            Method::CataloguePin => {
                let params: wire::CataloguePinParams = typed(&mutation.params)?;
                self.check_environment(params.environment_id)?;
                let id = repository_id(&params.catalogue_id)?;
                let mut render = settle(&mut answer, |transition| match transition {
                    Transition::Pinned(view) => Ok(wire::CataloguePinResult {
                        catalogue: summary(view),
                    }),
                    _ => Err(unexpected(transition)),
                });
                catalogue
                    .pin_with(
                        &id,
                        params.generation.0,
                        &mut Change::settling(admission, key, now, &mut render),
                    )
                    .map_err(ProtocolError::from)?;
            }
            Method::CatalogueRemove => {
                let params: wire::CatalogueRemoveParams = typed(&mutation.params)?;
                self.check_environment(params.environment_id)?;
                let id = repository_id(&params.catalogue_id)?;
                // A package installed from this repository stays installed, on the hash it was
                // installed at. Removing a repository is not a way to uninstall things somebody
                // is using, and the answer names what is still there.
                let mut render = settle(&mut answer, |transition| match transition {
                    Transition::Removed {
                        enrolment,
                        installed,
                    } => Ok(wire::CatalogueRemoveResult {
                        catalogue_id: enrolment.id.to_string(),
                        installed_packages: installed.clone(),
                    }),
                    _ => Err(unexpected(transition)),
                });
                catalogue
                    .remove_repository_with(
                        &id,
                        &mut Change::settling(admission, key, now, &mut render),
                    )
                    .map_err(ProtocolError::from)?;
            }
            Method::PluginSetup => {
                let params: wire::PluginSetupParams = typed(&mutation.params)?;
                self.check_environment(params.environment_id)?;
                if params.action_id != mutation.action_id
                    || mutation.grant_id.0 != Some(params.grant_id)
                    || actor != &kr_transport::listener::device_principal(&params.device_id)
                {
                    return Err(setup_refused());
                }
                let confirmations = confirmations.ok_or_else(setup_refused)?;
                let owner = confirmations.setup_owner().ok_or_else(setup_refused)?;
                let (revision, selection) =
                    registration.setup_selection().ok_or_else(setup_refused)?;
                let pairing = owner
                    .setup_pairing(&params, actor)
                    .map_err(|e| e.to_protocol_error())?;
                let plan = catalogue
                    .setup_plan(
                        &params,
                        confirmations.host_device_id(),
                        actor,
                        pairing,
                        selection.identity(),
                    )
                    .map_err(ProtocolError::from)?;
                require_setup_revision(&plan, revision)?;
                let authority = SetupAuthority {
                    registration,
                    plan: &plan,
                    owner,
                    admission,
                    selection,
                    confirmed: std::sync::OnceLock::new(),
                    files: std::sync::OnceLock::new(),
                };
                let mut render = settle(&mut answer, |transition| match transition {
                    Transition::Installed(view) => Ok(wire::PluginInstallResult {
                        plugin: plugin_summary(view)?,
                        capabilities: grants(&view.installation.requested, &view.decisions)?,
                    }),
                    _ => Err(unexpected(transition)),
                });
                catalogue
                    .setup_with(
                        &plan,
                        claim,
                        &mut Change::settling(&authority, key, now, &mut render),
                    )
                    .map_err(ProtocolError::from)?;
            }
            Method::PluginInstall => {
                let params: wire::PluginInstallParams = typed(&mutation.params)?;
                self.check_environment(params.environment_id)?;
                let id = repository_id(&params.catalogue_id)?;
                let version = version(&params.version)?;
                let digest = digest(&params.package_digest)?;
                let grant = grant_from(&params.grant)?;
                // An installation that may do more than the one it replaces, or than its
                // repository's ceiling permits by itself, and every release that installs a native
                // bridge, is the owner's decision, and the catalogue decides whether this one is.
                // The confirmation names the repository and its ceiling with the release, the hash,
                // the grant and what the release's manifest says a native bridge does, and is spent
                // the way `plugin.grant` spends one: accepted and consumed here, and asked again
                // inside the commit. It is the proof the request presents or, with none, the answer
                // an owner device recorded to the challenge this host issued for this request; an
                // installation that needs none asks for neither.
                let (confirmed, decided_under) =
                    match (params.owner_confirmation.as_ref(), confirmations) {
                        (None, None) => (None, None),
                        (proof, Some(_)) => match install_plan(catalogue, &params).await {
                            Ok((plan, ceiling)) => {
                                let action_digest = plan.action_digest().map_err(plan_error)?;
                                match confirm(
                                    confirmations,
                                    kr_protocol::confirmation::PluginInstallPlan::sensitive_action(
                                    ),
                                    action_digest,
                                    proof,
                                    "installation",
                                    self.off_the_network_clause.as_deref(),
                                ) {
                                    Ok((confirmations, confirmed)) => (
                                        Some(Confirmed {
                                            admission,
                                            confirmed,
                                            action_digest,
                                            confirmations,
                                            subject: "installation",
                                        }),
                                        // The ceiling the owner was shown, which the catalogue holds
                                        // the installation to once the repository is held and inside
                                        // the commit.
                                        Some(ceiling),
                                    ),
                                    // No answer recorded for this request: the catalogue decides
                                    // whether the installation needed one.
                                    Err(error)
                                        if proof.is_none()
                                            && error.code
                                                == ErrorCode::OwnerConfirmationRequired =>
                                    {
                                        (None, None)
                                    }
                                    Err(error) => return Err(error),
                                }
                            }
                            // An installation that presents no proof and cannot even be described
                            // (an unknown repository, a release the index does not carry) is refused
                            // by the catalogue in its own words.
                            Err(_) if proof.is_none() => (None, None),
                            Err(error) => return Err(error),
                        },
                        (Some(_), None) => {
                            return Err(off_the_network(
                                "installation",
                                self.off_the_network_clause.as_deref(),
                            ));
                        }
                    };
                let authority: &dyn Authority = match &confirmed {
                    Some(confirmed) => confirmed,
                    None => admission,
                };
                let mut render = settle(&mut answer, |transition| match transition {
                    Transition::Installed(view) => Ok(wire::PluginInstallResult {
                        plugin: plugin_summary(view)?,
                        capabilities: grants(&view.installation.requested, &view.decisions)?,
                    }),
                    _ => Err(unexpected(transition)),
                });
                catalogue
                    .install_with(
                        &id,
                        params.environment_id,
                        &params.plugin_id,
                        &version,
                        digest,
                        grant,
                        decided_under.as_ref(),
                        &mut Change::settling(authority, key, now, &mut render),
                    )
                    .await
                    .map_err(ProtocolError::from)
                    .map_err(|error| {
                        // Where the installation needed an owner's confirmation and this host is
                        // off the network, nothing could give it one.
                        if confirmations.is_none()
                            && error.code == ErrorCode::OwnerConfirmationRequired
                        {
                            off_the_network("installation", self.off_the_network_clause.as_deref())
                        } else {
                            error
                        }
                    })?;
            }
            Method::PluginRemove => {
                let params: wire::PluginRemoveParams = typed(&mutation.params)?;
                self.check_environment(params.environment_id)?;
                let mut render = settle(&mut answer, |transition| match transition {
                    Transition::Uninstalled {
                        plugin_id,
                        affected_bindings,
                    } => Ok(wire::PluginRemoveResult {
                        plugin_id: plugin_id.clone(),
                        affected_bindings: Nullable::from(affected_bindings.map(U64::new)),
                    }),
                    _ => Err(unexpected(transition)),
                });
                catalogue
                    .uninstall_with(
                        params.environment_id,
                        &params.plugin_id,
                        removal,
                        &mut Change::settling(admission, key, now, &mut render),
                    )
                    .map_err(ProtocolError::from)?;
            }
            Method::PluginPin => {
                let params: wire::PluginPinParams = typed(&mutation.params)?;
                self.check_environment(params.environment_id)?;
                let pin = params.package_digest.0.as_deref().map(digest).transpose()?;
                let mut render = settle(&mut answer, |transition| match transition {
                    Transition::Changed(view) => Ok(wire::PluginPinResult {
                        plugin: plugin_summary(view)?,
                    }),
                    _ => Err(unexpected(transition)),
                });
                catalogue
                    .pin_package_with(
                        params.environment_id,
                        &params.plugin_id,
                        pin,
                        &mut Change::settling(admission, key, now, &mut render),
                    )
                    .map_err(ProtocolError::from)?;
            }
            Method::PluginEnable | Method::PluginDisable => {
                let params: wire::PluginEnableParams = typed(&mutation.params)?;
                self.check_environment(params.environment_id)?;
                let mut render = settle(&mut answer, |transition| match transition {
                    Transition::Changed(view) => Ok(wire::PluginEnableResult {
                        plugin: plugin_summary(view)?,
                    }),
                    _ => Err(unexpected(transition)),
                });
                catalogue
                    .set_enabled_with(
                        params.environment_id,
                        &params.plugin_id,
                        method == Method::PluginEnable,
                        &mut Change::settling(admission, key, now, &mut render),
                    )
                    .await
                    .map_err(ProtocolError::from)?;
            }
            Method::PluginGrant => {
                let params: wire::PluginGrantParams = typed(&mutation.params)?;
                self.check_environment(params.environment_id)?;
                let grant = grant_from(&params.grant)?;
                // The grant is about the release the owner was shown. An installation that moved
                // on is a different decision, so the digest is checked before the confirmation is
                // even read rather than the change being applied to whatever is installed now.
                let installed = catalogue
                    .installation(params.environment_id, &params.plugin_id)
                    .map_err(ProtocolError::from)?
                    .ok_or_else(|| {
                        ProtocolError::new(
                            ErrorCode::ResourceUnavailable,
                            format!("{} is not installed in this environment", params.plugin_id),
                        )
                    })?;
                let named = digest(&params.package_digest)?;
                if installed.package_digest != named {
                    return Err(ProtocolError::new(
                        ErrorCode::IdConflict,
                        format!(
                            "{} is installed at {} and this grant is for {}",
                            params.plugin_id, installed.package_digest, named
                        ),
                    ));
                }
                // A release that asks for a native bridge is granted to only by installing it, and
                // so is the command integration of one that asks for that: the owner is shown the
                // publisher's statement of the bridge, or the publisher's statement and the host's
                // reading of the integration, and the host's notice of it. This refuses before the
                // owner's proof is spent, so a refused widening consumes no confirmation; the
                // catalogue refuses it again inside the commit.
                if let Some(added) = installed.widening_for_a_statement(&grant) {
                    return Err(ProtocolError::from(CatalogueError::GrantRequired {
                        capability: added,
                        requirement: installed.install_requirement(added),
                    }));
                }
                let plan = kr_protocol::confirmation::PluginGrantPlan {
                    environment_id: params.environment_id,
                    plugin_id: params.plugin_id.clone(),
                    version: installed.version.to_string(),
                    package_digest: named.to_string(),
                    grant: params.grant.iter().cloned().collect(),
                };
                let action_digest = plan.action_digest().map_err(plan_error)?;
                let (confirmations, confirmed) = confirm(
                    confirmations,
                    kr_protocol::confirmation::PluginGrantPlan::sensitive_action(),
                    action_digest,
                    Some(&params.owner_confirmation),
                    "grant",
                    self.off_the_network_clause.as_deref(),
                )?;
                let confirmed = Confirmed {
                    admission,
                    confirmed,
                    action_digest,
                    confirmations,
                    subject: "grant",
                };
                let mut render = settle(&mut answer, |transition| match transition {
                    Transition::Changed(view) => Ok(wire::PluginGrantResult {
                        plugin: plugin_summary(view)?,
                        capabilities: grants(&view.installation.requested, &view.decisions)?,
                    }),
                    _ => Err(unexpected(transition)),
                });
                // The grant is bound to the release the owner was shown, and the catalogue refuses
                // it inside the commit if the installation moved to another one meanwhile.
                catalogue
                    .set_grant_with(
                        params.environment_id,
                        &params.plugin_id,
                        named,
                        grant,
                        &mut Change::settling(&confirmed, key, now, &mut render),
                    )
                    .map_err(ProtocolError::from)?;
            }
            _ => {
                return Err(ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    format!("{} is not a mutation this daemon serves", method.as_str()),
                ));
            }
        }
        answer.ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::OutcomeUnknown,
                format!(
                    "{} was performed and its answer was not recorded",
                    method.as_str()
                ),
            )
        })
    }

    /// Refuses a request for an environment this daemon does not own.
    fn check_environment(&self, environment_id: EnvironmentId) -> Answer<()> {
        if environment_id == self.environment_id {
            return Ok(());
        }
        Err(ProtocolError::new(
            ErrorCode::InvalidArgument,
            format!("this daemon owns environment {}", self.environment_id),
        ))
    }
}

/// True when the task runs on a multi-thread runtime, where a worker that is about to block can
/// hand its queue to another thread. `block_in_place` panics on any other runtime.
fn on_a_multi_thread_runtime() -> bool {
    tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
}

/// The refusal of a read that ran past its bound, waiting for a busy catalogue or reading a slow
/// package.
fn busy() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::ResourceUnavailable,
        "the admissions could not be read in time: the catalogue is busy with another change or a \
         package is slow to read; the workers are asked again on the cadence",
    )
}

/// The key an installation's release is found by among the releases the workers report.
fn installed_key(installation: &Installation) -> bridge::ReleaseKey {
    (
        installation.plugin_id.clone(),
        Digest256::from_bytes(*installation.package_digest.as_bytes()),
        kr_protocol::admission::ReleaseOrigin {
            repository_id: installation.repository.to_string(),
            enrolment_key: installation.enrolment.as_str().to_owned(),
        },
    )
}

/// The package a plugin mutation names, where it names one.
pub(crate) fn plugin_named(method: Method, params: &ParamsValue) -> Option<PluginId> {
    match method {
        Method::PluginInstall => typed::<wire::PluginInstallParams>(params)
            .ok()
            .map(|params| params.plugin_id),
        Method::PluginRemove => typed::<wire::PluginRemoveParams>(params)
            .ok()
            .map(|params| params.plugin_id),
        Method::PluginPin => typed::<wire::PluginPinParams>(params)
            .ok()
            .map(|params| params.plugin_id),
        Method::PluginEnable | Method::PluginDisable => typed::<wire::PluginEnableParams>(params)
            .ok()
            .map(|params| params.plugin_id),
        Method::PluginGrant => typed::<wire::PluginGrantParams>(params)
            .ok()
            .map(|params| params.plugin_id),
        _ => None,
    }
}

/// Every package whose bridge may need bringing to what its installation wants: each installed
/// one whose manifest carries a recipe, and each with a journal.
fn bridge_subjects(
    catalogue: &Catalogue,
    bridges: &native_bridge::NativeBridges,
    environment_id: EnvironmentId,
) -> Vec<PluginId> {
    let mut subjects = std::collections::BTreeSet::new();
    match catalogue.installations() {
        Ok(installations) => subjects.extend(
            installations
                .into_iter()
                .filter(|installation| installation.environment_id == environment_id)
                .map(|installation| installation.plugin_id),
        ),
        Err(error) => eprintln!("kr-controller: the installations could not be read: {error}"),
    }
    match bridges.journaled() {
        Ok(journaled) => subjects.extend(journaled),
        Err(error) => {
            eprintln!("kr-controller: the native bridge journals could not be read: {error}")
        }
    }
    subjects.into_iter().collect()
}

/// Brings one package's bridge to what its installation wants, where that can be read.
fn follow_bridge(
    catalogue: &Catalogue,
    bridges: &native_bridge::NativeBridges,
    environment_id: EnvironmentId,
    plugin_id: &PluginId,
) {
    reconcile_bridge(
        bridges,
        plugin_id,
        wanted_bridge(catalogue, environment_id, plugin_id),
    );
}

/// What one package's installation wants of its native bridge.
enum WantedBridge {
    /// Nothing: the package is not installed, the grant does not hold, or the release carries no
    /// recipe.
    Nothing,
    /// One release's recipe.
    Release(Box<native_bridge::BridgeTarget>),
    /// The installed package is not whole here, or is past a package limit in force and so not
    /// used, so what it wants is not read, and its bridge is left as it is.
    Unknown,
}

/// Records `policy` as the disable policy, in the commit that raises the admission revision with
/// it, and returns true when that changed what was recorded. A record that cannot be read is
/// replaced, since the policy in force is the one this records.
fn record_disable_policy(
    catalogue: &mut Catalogue,
    policy: kr_plugin_catalogue::DisablePolicy,
) -> CatalogueResult<bool> {
    if matches!(catalogue.disable_policy(), Ok(held) if held == policy) {
        return Ok(false);
    }
    catalogue.set_disable_policy(policy)?;
    Ok(true)
}

/// The limits a set of enrolment budgets puts in force: each package limit no larger than the
/// package format's own maximum, and what one synchronisation may transfer.
fn limits_of(
    budgets: &kr_protocol::hostinfo::configuration::EnrolmentBudgets,
) -> kr_plugin_catalogue::Limits {
    kr_plugin_catalogue::Limits {
        package: kr_plugin_catalogue::PackageLimits::configured(
            budgets.package_bytes,
            budgets.object_count,
            budgets.expanded_pack_bytes,
        ),
        transfer_bytes: budgets.transfer_bytes,
    }
}

/// What one package's installation wants of its bridge.
///
/// A registration in an application's directory is the package running in that application's
/// name, so it follows the standing the admissions decide: a package the owner disabled, a release
/// its repository revoked and one the organisation's allowlist does not name want none, and the
/// installation stays. What needs no index is decided first, so a package left out by the owner or
/// by the list loses its registration whatever state the index is in; what does need it, the
/// revocation and the signed builds, is read once, and where the index cannot be read nothing is
/// known to stand, so the registration is not kept on its account. The package is judged last: one
/// that is not whole here is not read, and its registration is left as it is only while nothing
/// above says it must go.
fn wanted_bridge(
    catalogue: &Catalogue,
    environment_id: EnvironmentId,
    plugin_id: &PluginId,
) -> CatalogueResult<WantedBridge> {
    let Some(installation) = catalogue.installation(environment_id, plugin_id)? else {
        return Ok(WantedBridge::Nothing);
    };
    if catalogue.standing(&installation, None).is_some() {
        return Ok(WantedBridge::Nothing);
    }
    // The grant is what permits the bridge: a release installed without it, or an installation
    // that withdrew it, wants none.
    if !catalogue
        .effective_capabilities(environment_id, plugin_id)?
        .contains(&PluginCapability::NativeBridgeInstall)
    {
        return Ok(WantedBridge::Nothing);
    }
    // The current generation of the installation's origin: whether it revoked this release, and
    // which version an executable is from the signed builds it names for this host's platform. With
    // none, the recipe's version requirement refuses the recipe rather than guessing. It is read
    // before the package is, so a package that is not whole here never decides what a revocation,
    // or an index that cannot be read, has already decided.
    let entry = match catalogue.release_entry(&installation) {
        Ok(entry) => entry,
        Err(error) => {
            eprintln!(
                "kr-controller: the index that says whether {plugin_id} is revoked could not be \
                 read, so its native bridge is not kept: {error}"
            );
            return Ok(WantedBridge::Nothing);
        }
    };
    if catalogue.standing(&installation, entry.as_ref()).is_some() {
        return Ok(WantedBridge::Nothing);
    }
    let store = catalogue.store_of(&installation);
    let package = match store.check_package(
        installation.package_digest,
        catalogue.limits_in_force().get().package,
    )? {
        kr_plugin_catalogue::PackageCheck::Complete(package) => package,
        kr_plugin_catalogue::PackageCheck::PastALimit(_)
        | kr_plugin_catalogue::PackageCheck::Missing { .. }
        | kr_plugin_catalogue::PackageCheck::Corrupt { .. } => return Ok(WantedBridge::Unknown),
    };
    let manifest = package.manifest();
    let Some(recipe) = manifest.native_bridge.as_ref().cloned() else {
        return Ok(WantedBridge::Nothing);
    };
    let host = kr_plugin_catalogue::this_host();
    let qualified = match (host.os, host.architecture, entry.as_ref()) {
        (Some(os), Some(architecture), Some(entry)) => entry
            .builds_for(os, architecture)
            .map(|build| native_bridge::QualifiedExecutable {
                digest: Digest256::from_bytes(*build.executable_digest.as_bytes()),
                version: build.version.to_string(),
            })
            .collect(),
        _ => Vec::new(),
    };
    let package_dir = store.package_dir(installation.package_digest);
    let placement = declared_placement(manifest, &package_dir, recipe.application.as_str());
    let target = native_bridge::BridgeTarget {
        plugin_id: plugin_id.clone(),
        package_digest: installation.package_digest,
        package_dir,
        recipe,
        match_rules: manifest.match_rules.clone(),
        qualified,
        placement,
    };
    Ok(WantedBridge::Release(Box::new(target)))
}

/// Reads where a package says its bridge is placed: from the connector payload at the digest and
/// size the verified manifest pins, and only after the manifest's `sdk_range` admits this host's
/// SDK, so a table written for another SDK is never read for a member this host does not know. A
/// package with no connector payload, or a table that declares none, has the layout this host
/// holds for the application's label. A table that cannot be read or that holds a refused placement
/// is a refusal, never the label's layout.
fn declared_placement(
    manifest: &kr_plugin_sdk::plugin::PluginManifest,
    package_dir: &std::path::Path,
    application: &str,
) -> native_bridge::Declared {
    use kr_plugin_sdk::plugin::PayloadRole;
    if let Some(finding) = kr_plugin_sdk::validate::sdk_range_refusal(&manifest.sdk_range) {
        return native_bridge::Declared::Refused(format!(
            "the package's sdk_range does not admit this host's SDK, so the placement its table \
             declares is not read: {finding}"
        ));
    }
    let Some(payload) = manifest
        .payloads
        .iter()
        .find(|payload| payload.role == PayloadRole::Connector)
    else {
        return native_bridge::Declared::Nothing;
    };
    let refused = |why: String| {
        native_bridge::Declared::Refused(format!(
            "the package's connector table cannot be used to place its bridge: {why}"
        ))
    };
    let bytes = match std::fs::read(package_dir.join(payload.path.as_str())) {
        Ok(bytes) => bytes,
        Err(error) => return refused(format!("{} cannot be read: {error}", payload.path)),
    };
    if bytes.len() as u64 != payload.size_bytes.get()
        || kr_plugin_sdk::digest::PayloadDigest::of(&bytes) != payload.digest
    {
        return refused(format!(
            "{} is not the bytes the manifest names",
            payload.path
        ));
    }
    match kr_plugin_sdk::placement::declared_in(&bytes, application) {
        Ok(None) => native_bridge::Declared::Nothing,
        Ok(Some(placement)) => native_bridge::Declared::Placement(Box::new(placement)),
        Err(why) => refused(why),
    }
}

/// Runs one reconciliation and says what went wrong, where something did.
fn reconcile_bridge(
    bridges: &native_bridge::NativeBridges,
    plugin_id: &PluginId,
    wanted: CatalogueResult<WantedBridge>,
) {
    let wanted = match wanted {
        Ok(WantedBridge::Nothing) => None,
        Ok(WantedBridge::Release(target)) => Some(target),
        Ok(WantedBridge::Unknown) => return,
        Err(error) => {
            eprintln!(
                "kr-controller: what the installation of {plugin_id} wants of its native bridge \
                 could not be read: {error}"
            );
            return;
        }
    };
    if let Err(error) = bridges.reconcile(plugin_id, wanted.as_deref()) {
        eprintln!(
            "kr-controller: the native bridge of {plugin_id} was not reconciled, and is reconciled \
             again when this daemon next starts: {error}"
        );
    }
}

/// The receipt key one actor's action is recorded under.
fn receipt_key(actor_id: &ActorId, action_id: ActionId) -> ReceiptKey {
    ReceiptKey::new(actor_id.as_str(), action_id.to_string())
}

/// What an answer of the catalogue's write rests on, which is what the authority check at its end
/// is asked about.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Basis {
    /// This attempt's own effect.
    Effect,
    /// The receipt another attempt of the same action left, or the fact that one exists.
    Receipt,
    /// The receipt of an action another request spent this identifier on, whose parameters differ.
    ReusedIdentifier,
}

impl Basis {
    /// What answering from `record` rests on, for a request with `digest`.
    fn of(record: &ReceiptRecord, digest: &Digest256) -> Self {
        if spent_on_other_parameters(record, digest) {
            Self::ReusedIdentifier
        } else {
            Self::Receipt
        }
    }
}

/// Whether `record` is the receipt of an action another request spent this identifier on.
fn spent_on_other_parameters(record: &ReceiptRecord, digest: &Digest256) -> bool {
    record.claim.digest != digest.as_bytes()
}

/// Returns the answer a retained receipt gives a resubmission of the same action.
fn answered(
    record: &ReceiptRecord,
    digest: &Digest256,
    action_id: ActionId,
) -> Answer<ParamsValue> {
    if spent_on_other_parameters(record, digest) {
        return Err(ProtocolError::new(
            ErrorCode::IdConflict,
            format!("action {action_id} was already used with different parameters"),
        ));
    }
    match record.state {
        ReceiptState::Applied => match &record.result {
            Some(bytes) => decode_result(bytes),
            None => Err(ProtocolError::new(
                ErrorCode::StorageUnavailable,
                format!("action {action_id} applied and its answer is not retained"),
            )),
        },
        ReceiptState::Refused | ReceiptState::Unknown | ReceiptState::Rejected => {
            Err(record.error.clone().unwrap_or_else(|| {
                ProtocolError::new(
                    ErrorCode::OutcomeUnknown,
                    format!("action {action_id} has no retained answer"),
                )
            }))
        }
        ReceiptState::Received | ReceiptState::Accepted | ReceiptState::Dispatching => {
            Err(ProtocolError::new(
                ErrorCode::OutcomeUnknown,
                format!(
                    "action {action_id} is being performed or was interrupted; it is not \
                     performed again, and action.read reports where it stands"
                ),
            ))
        }
    }
}

/// Builds the `action.read` answer for one retained catalogue receipt.
fn action_read_result(
    actor_id: &ActorId,
    action_id: ActionId,
    record: &ReceiptRecord,
) -> Answer<kr_protocol::receipt::ActionReadResult> {
    let digest: [u8; 32] = record.claim.digest.as_slice().try_into().map_err(|_| {
        ProtocolError::new(
            ErrorCode::StorageUnavailable,
            format!("action {action_id}'s receipt holds a digest this build cannot read"),
        )
    })?;
    let result = match (record.state, &record.result) {
        (ReceiptState::Applied, Some(bytes)) => Nullable(Some(decode_result(bytes)?)),
        _ => Nullable(None),
    };
    Ok(kr_protocol::receipt::ActionReadResult {
        receipt: kr_protocol::receipt::Receipt {
            action_id,
            actor_id: actor_id.clone(),
            method: kr_protocol::method::MethodName::new(&record.claim.method).map_err(
                |error| ProtocolError::new(ErrorCode::StorageUnavailable, error.to_string()),
            )?,
            method_version: kr_protocol::method::MethodVersion(record.claim.method_version),
            revision: U64::new(record.revision),
            state: record.state,
            reason: Nullable(None),
            payload_digest: Digest256::from_bytes(digest),
            accepted_deadline_ms: Nullable(
                record
                    .claim
                    .deadline_ms
                    .map(kr_protocol::scalars::TimestampMs::new),
            ),
            error: Nullable(record.error.clone()),
            error_withheld: false,
            updated_at_ms: kr_protocol::scalars::TimestampMs::new(record.updated_at_ms),
        },
        result,
    })
}

fn decode_result(bytes: &[u8]) -> Answer<ParamsValue> {
    kr_cbor::decode(bytes, &kr_cbor::Limits::DEFAULT)
        .map(ParamsValue::new)
        .map_err(|error| ProtocolError::new(ErrorCode::StorageUnavailable, error.to_string()))
}

/// Makes the settlement that renders a method's answer from what its change did.
///
/// The answer is rendered inside the change's own transaction and recorded there, and the same
/// value is what the caller is answered with, so the first answer and every retained one are the
/// same bytes.
fn settle<'a, T, F>(
    answer: &'a mut Option<ParamsValue>,
    render: F,
) -> impl FnMut(&Transition) -> CatalogueResult<Vec<u8>> + Send + 'a
where
    T: serde::Serialize,
    F: Fn(&Transition) -> Answer<T> + Send + 'a,
{
    move |transition| {
        let value = render(transition)
            .and_then(|result| encode(&result))
            .map_err(CatalogueError::Refused)?;
        let bytes = kr_cbor::encode(value.as_value());
        *answer = Some(value);
        Ok(bytes)
    }
}

fn unexpected(transition: &Transition) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::StorageUnavailable,
        format!("the catalogue reported a change this method does not make: {transition:?}"),
    )
}

/// What a caller is told about one repository.
fn summary(view: &RepositoryView) -> wire::CatalogueSummary {
    let enrolment = &view.enrolment;
    wire::CatalogueSummary {
        catalogue_id: enrolment.id.to_string(),
        kind: kind_of(enrolment.kind),
        metadata_url: enrolment.metadata_url.to_string(),
        targets_url: enrolment.targets_url.to_string(),
        root_digest: enrolment.root_digest().to_string(),
        generation: Nullable(
            view.active
                .map(|active| RepositoryGeneration::new(active.generation)),
        ),
        pinned_generation: Nullable(enrolment.pinned_generation),
        budgets: wire::CatalogueBudgets {
            metadata_bytes: enrolment.budgets.metadata_bytes,
            metadata_entries: enrolment.budgets.metadata_entries,
            retained_generations: enrolment.budgets.retained_generations,
            retained_metadata_bytes: enrolment.budgets.retained_metadata_bytes,
            payload_cache_bytes: enrolment.budgets.payload_cache_bytes,
            full_offline_mirror: enrolment.budgets.full_offline_mirror,
        },
        ceiling: enrolment
            .ceiling
            .capabilities()
            .into_iter()
            .map(|capability| capability.as_str().to_owned())
            .collect(),
        entries: U64::new(view.active.map_or(0, |active| active.entries)),
        synced_at_ms: Nullable(None),
    }
}

/// What a caller is told about one installed package.
fn plugin_summary(view: &InstallationView) -> Answer<wire::PluginSummary> {
    let installation = &view.installation;
    Ok(wire::PluginSummary {
        plugin_id: plugin_id_of(installation)?,
        catalogue_id: installation.repository.to_string(),
        version: installation.version.to_string(),
        package_digest: installation.package_digest.to_string(),
        environment_id: installation.environment_id,
        enabled: installation.enabled,
        pinned: installation.pinned,
        revoked: view.revoked,
        // The workers' own records are what counts bindings, and this answer asks none of them.
        live_bindings: Nullable::null(),
        // The admissions are computed for `plugin.list` alone, beside its refresh.
        admission: Nullable::null(),
    })
}

/// The evidence an installed package is described with when its repository publishes nothing
/// about it now: what the installation itself declared, untested.
fn fallback_evidence(
    installation: &Installation,
    generation: u64,
) -> Answer<Vec<wire::PluginCapabilityEvidence>> {
    let now = kr_ipc::now_ms();
    let revision = kr_protocol::ids::CapabilityRevision::new(generation.max(1));
    installation
        .requested
        .iter()
        .map(|request| {
            wire_record(&Record {
                capability_id: capability_id(request.capability)?,
                capability_version: Version::Text(installation.version.to_string()),
                subject: Subject {
                    environment_id: Some(installation.environment_id),
                    ..Subject::default()
                },
                revision,
                state: State::NotTested,
                source: Source::PackageDeclaration,
                identity: Identity {
                    package_digest: Some(record_digest(&installation.package_digest)),
                    ..Identity::default()
                },
                invalidated_by: Vec::new(),
                disabled_reason: Some(Reason::Plain(
                    "the package is installed offline and the catalogue has no qualification \
                     data for it"
                        .to_owned(),
                )),
                observed_at: now,
            })
        })
        .collect()
}

/// Renders a capability record as the evidence `plugin.capabilities` answers with.
fn wire_record(record: &Record) -> Answer<wire::PluginCapabilityEvidence> {
    wire::PluginCapabilityEvidence::try_from(record)
        .map_err(|refusal| ProtocolError::new(ErrorCode::InvalidArgument, refusal.to_string()))
}

/// A package or profile digest as the record holds it.
fn record_digest(digest: &kr_plugin_sdk::digest::PayloadDigest) -> Digest {
    Digest::Bytes(Digest256::from_bytes(*digest.as_bytes()))
}

fn grants(
    requested: &[kr_plugin_sdk::capability::CapabilityRequest],
    decisions: &[kr_plugin_catalogue::CapabilityDecision],
) -> Answer<Vec<wire::PluginCapabilityGrant>> {
    decisions
        .iter()
        .map(|decision| {
            let reason = requested
                .iter()
                .find(|request| request.capability == decision.capability)
                .map(|request| request.reason.as_str().to_owned())
                .unwrap_or_default();
            Ok(wire::PluginCapabilityGrant {
                capability: capability_id(decision.capability)?,
                requirement: requirement_of(decision.requirement),
                permitted: decision.permitted,
                reason,
            })
        })
        .collect()
}

fn evidence(
    entry: &kr_plugin_sdk::catalogue::IndexEntry,
    installation: &Installation,
    generation: u64,
) -> Answer<Vec<wire::PluginCapabilityEvidence>> {
    let now = kr_protocol::scalars::TimestampMs::new(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis().min(u128::from(u64::MAX)) as u64)
            .unwrap_or(0),
    );
    let revision = kr_protocol::ids::CapabilityRevision::new(generation.max(1));
    let mut records = Vec::new();
    for qualification in &entry.qualification {
        match kr_plugin_catalogue::evidence::from_qualification(
            entry,
            installation,
            qualification,
            revision,
            now,
        ) {
            Ok(record) => records.push(wire_evidence(&record)?),
            // A qualification this host will not read is reported as refused rather than left
            // out. Dropping it would make a publisher's rejected claim look the same as no claim
            // at all, and the person deciding whether to trust this package would not be told.
            Err(refusal) => records.push(wire_record(&Record {
                capability_id: qualification.capability_id.clone(),
                capability_version: Version::Text(qualification.capability_version.to_string()),
                subject: Subject {
                    environment_id: Some(installation.environment_id),
                    application: Some(qualification.subject.to_string()),
                    ..Subject::default()
                },
                revision,
                state: State::NotTested,
                source: Source::SignedRecord,
                identity: Identity {
                    package_digest: Some(record_digest(&installation.package_digest)),
                    profile_digest: Some(record_digest(&qualification.profile_digest)),
                    ..Identity::default()
                },
                invalidated_by: vec![Trigger::ProfileChanged],
                disabled_reason: Some(Reason::Plain(format!(
                    "this host refused the publisher's qualification: {refusal}"
                ))),
                observed_at: now,
            })?),
        }
    }
    // What the installed package asks for is what its own manifest declared. The current entry is
    // a later statement about the same hash, and it does not add capabilities to answer for.
    for request in &installation.requested {
        let id = capability_id(request.capability)?;
        if records.iter().any(|record| record.capability == id) {
            continue;
        }
        let record = kr_plugin_catalogue::evidence::untested(
            installation,
            request.capability,
            revision,
            now,
        )
        .map_err(ProtocolError::from)?;
        records.push(wire_evidence(&record)?);
    }
    Ok(records)
}

fn wire_evidence(
    record: &kr_plugin_sdk::capability::CapabilityEvidence,
) -> Answer<wire::PluginCapabilityEvidence> {
    wire_record(&Record::from(record))
}

fn capability_id(capability: PluginCapability) -> Answer<kr_protocol::ids::CapabilityId> {
    kr_plugin_catalogue::evidence::capability_id(capability).map_err(ProtocolError::from)
}

const fn requirement_of(
    requirement: kr_plugin_catalogue::GrantRequirement,
) -> wire::PluginGrantRequirement {
    use kr_plugin_catalogue::GrantRequirement as Source;
    match requirement {
        Source::WithinCeiling => wire::PluginGrantRequirement::WithinCeiling,
        Source::RepositoryGrant => wire::PluginGrantRequirement::RepositoryGrant,
        Source::InstallationGrant => wire::PluginGrantRequirement::InstallationGrant,
        Source::ConfirmedInstallationGrant => {
            wire::PluginGrantRequirement::ConfirmedInstallationGrant
        }
    }
}

const fn kind_of(kind: RepositoryKind) -> wire::CatalogueKind {
    match kind {
        RepositoryKind::Official => wire::CatalogueKind::Official,
        RepositoryKind::Vendor => wire::CatalogueKind::Vendor,
        RepositoryKind::Community => wire::CatalogueKind::Community,
        RepositoryKind::Local => wire::CatalogueKind::Local,
        RepositoryKind::Mirror => wire::CatalogueKind::Mirror,
    }
}

/// The plan an enrolment's confirmation covers, from the exact request and the root it carries.
fn trust_plan(
    params: &wire::CatalogueAddParams,
    enrolment: &Enrolment,
) -> Answer<kr_protocol::confirmation::CatalogueTrustPlan> {
    Ok(kr_protocol::confirmation::CatalogueTrustPlan::of_request(
        params,
        enrolment.root_digest().to_string(),
        enrolment
            .root_key_ids()
            .map_err(ProtocolError::from)?
            .into_iter()
            .collect(),
    ))
}

/// The budgets a repository may ask for, as the protocol carries them.
fn wire_budgets(
    budgets: &kr_protocol::hostinfo::configuration::EnrolmentBudgets,
) -> wire::CatalogueBudgets {
    wire::CatalogueBudgets {
        metadata_bytes: kr_protocol::scalars::U64::new(budgets.metadata_bytes),
        metadata_entries: kr_protocol::scalars::U64::new(budgets.metadata_entries),
        retained_generations: kr_protocol::scalars::U64::new(budgets.retained_generations),
        retained_metadata_bytes: kr_protocol::scalars::U64::new(budgets.retained_metadata_bytes),
        payload_cache_bytes: kr_protocol::scalars::U64::new(budgets.cached_payload_bytes),
        full_offline_mirror: budgets.full_offline_mirror,
    }
}

/// A plan that cannot be encoded is a request this host cannot describe.
fn plan_error(error: kr_cbor::CborError) -> ProtocolError {
    ProtocolError::new(ErrorCode::InvalidArgument, error.to_string())
}

/// The plan an installation's confirmation covers, from the exact request and what this host
/// holds: the repository's ceiling as `catalogue.list` reports it and, where the grant asks for a
/// native bridge or a command integration, the statement the signed index's own manifest for this
/// release makes of it.
///
/// Returns the repository's ceiling beside the plan, which the catalogue holds the installation to.
async fn install_plan(
    catalogue: &mut Catalogue,
    params: &wire::PluginInstallParams,
) -> Answer<(
    kr_protocol::confirmation::PluginInstallPlan,
    CapabilityCeiling,
)> {
    let repository = repository_id(&params.catalogue_id)?;
    let release = version(&params.version)?;
    let package_hash = digest(&params.package_digest)?;
    let enrolment = catalogue
        .repository(&repository)
        .map_err(ProtocolError::from)?
        .ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::ResourceUnavailable,
                format!("{repository} is not enrolled"),
            )
        })?;
    let grant = grant_from(&params.grant)?;
    let grant_statement = if grant.holds(PluginCapability::NativeBridgeInstall)
        || grant.holds(PluginCapability::CommandIntegrationLaunch)
    {
        catalogue
            .grant_statement(
                &repository,
                &params.plugin_id,
                &release,
                package_hash,
                &grant,
            )
            .await
            .map_err(ProtocolError::from)?
    } else {
        None
    };
    let plan = kr_protocol::confirmation::PluginInstallPlan {
        environment_id: params.environment_id,
        catalogue_id: repository.to_string(),
        ceiling: enrolment
            .ceiling
            .capabilities()
            .into_iter()
            .map(|capability| capability.as_str().to_owned())
            .collect(),
        plugin_id: params.plugin_id.clone(),
        version: release.to_string(),
        package_digest: package_hash.to_string(),
        grant: params.grant.iter().cloned().collect(),
        grant_statement,
    };
    Ok((plan, enrolment.ceiling))
}

/// Accepts the owner's confirmation of one exact action, or refuses the method.
///
/// The challenge is consumed here, once. What the change asks again at its commit is whether the
/// accepted confirmation still covers it, which reads without consuming anything.
///
/// A host with no enrolled owner signer has no way to obtain a confirmation, and section 10 does
/// not let it fall back to the identity of whoever called. It refuses, and says why.
fn confirm<'a>(
    confirmations: Option<&'a dyn OwnerConfirmations>,
    action: kr_protocol::pairing::SensitiveAction,
    action_digest: Digest256,
    proof: Option<&kr_protocol::pairing::OwnerConfirmationProof>,
    subject: &str,
    closed: Option<&str>,
) -> Answer<(&'a dyn OwnerConfirmations, ConfirmedAction)> {
    let confirmations = confirmations.ok_or_else(|| off_the_network(subject, closed))?;
    // A catalogue action sends authority to no device and grants no session right. What it
    // changes is what this host will trust or run.
    let rights = kr_protocol::scalars::CanonicalSet::new();
    let what = crate::sharing::ExactAction {
        action,
        digest: action_digest,
        destination: None,
        rights: &rights,
    };
    let confirmed = match proof {
        // The owner's own proof, presented with the request.
        Some(proof) => confirmations.accept(&what, proof),
        // None presented: the answer an owner device recorded to the challenge this host issued
        // for exactly this request, spent once.
        None => confirmations.accept_recorded(&what),
    }
    .map_err(|error| error.to_protocol_error())?;
    Ok((confirmations, confirmed))
}

/// What a confirmed method answers on a host that is not on the network: it has no owner device to
/// ask, whether or not the request carries a proof. `closed` says why the host is not on the
/// network when its route to its services is closed.
fn off_the_network(subject: &str, closed: Option<&str>) -> ProtocolError {
    let reason = match closed {
        Some(clause) => format!(": {clause}"),
        None => "; select a network and restart it".to_owned(),
    };
    ProtocolError::new(
        ErrorCode::HostNotConfigured,
        format!(
            "this {subject} needs an owner device's confirmation, and this host is not on the \
             network, so it has none to ask{reason}"
        ),
    )
}

/// The budgets the seeded repository is enrolled with: the SDK's defaults, each capped by what
/// this host's configuration allows, and never a full offline mirror, which the bundle could not
/// supply.
fn seed_budgets(
    allowed: &kr_protocol::hostinfo::configuration::EnrolmentBudgets,
) -> kr_plugin_sdk::limits::RepositoryBudgets {
    let defaults = kr_plugin_sdk::limits::RepositoryBudgets::defaults();
    let capped = |default: kr_protocol::scalars::U64, allowed: u64| {
        kr_protocol::scalars::U64::new(default.get().min(allowed))
    };
    kr_plugin_sdk::limits::RepositoryBudgets {
        metadata_bytes: capped(defaults.metadata_bytes, allowed.metadata_bytes),
        metadata_entries: capped(defaults.metadata_entries, allowed.metadata_entries),
        retained_generations: capped(defaults.retained_generations, allowed.retained_generations),
        retained_metadata_bytes: capped(
            defaults.retained_metadata_bytes,
            allowed.retained_metadata_bytes,
        ),
        payload_cache_bytes: capped(defaults.payload_cache_bytes, allowed.cached_payload_bytes),
        full_offline_mirror: false,
    }
}

/// Refuses, by name, an enrolment that asks for more than this host's configuration allows.
///
/// The configured budgets bound what a repository may cost here, whatever the SDK's defaults are:
/// an allowance configured above a default admits a request within it, and one configured below
/// refuses a request above it.
fn within_budgets(
    requested: &wire::CatalogueBudgets,
    in_force: &kr_protocol::hostinfo::configuration::EnrolmentBudgets,
) -> Answer<()> {
    for (name, asked, allowed) in [
        (
            "metadata_bytes",
            requested.metadata_bytes.get(),
            in_force.metadata_bytes,
        ),
        (
            "metadata_entries",
            requested.metadata_entries.get(),
            in_force.metadata_entries,
        ),
        (
            "retained_generations",
            requested.retained_generations.get(),
            in_force.retained_generations,
        ),
        (
            "retained_metadata_bytes",
            requested.retained_metadata_bytes.get(),
            in_force.retained_metadata_bytes,
        ),
        (
            "cached_payload_bytes",
            requested.payload_cache_bytes.get(),
            in_force.cached_payload_bytes,
        ),
    ] {
        if asked > allowed {
            return Err(ProtocolError::new(
                ErrorCode::QuotaExceeded,
                format!(
                    "the enrolment asks for {asked} of {name}, and this host's configuration \
                     allows {allowed}; ask for less, or raise {name} in the configuration's \
                     enrolment budgets"
                ),
            ));
        }
    }
    if requested.full_offline_mirror && !in_force.full_offline_mirror {
        return Err(ProtocolError::new(
            ErrorCode::QuotaExceeded,
            "the enrolment asks for a full offline mirror, and this host's configuration does \
             not allow one; ask for none, or set full_offline_mirror in the configuration's \
             enrolment budgets",
        ));
    }
    Ok(())
}

fn enrolment_from(params: &wire::CatalogueAddParams) -> Answer<Enrolment> {
    let id = repository_id(&params.catalogue_id)?;
    let kind = match params.kind {
        wire::CatalogueKind::Official => RepositoryKind::Official,
        wire::CatalogueKind::Vendor => RepositoryKind::Vendor,
        wire::CatalogueKind::Community => RepositoryKind::Community,
        wire::CatalogueKind::Local => RepositoryKind::Local,
        wire::CatalogueKind::Mirror => RepositoryKind::Mirror,
    };
    let metadata_url = location(&params.metadata_url)?;
    let targets_url = location(&params.targets_url)?;
    let root = decode_root(&params.root)?;
    let mut ceiling = Vec::new();
    for name in &params.ceiling {
        ceiling.push(capability_from_str(name).map_err(ProtocolError::from)?);
    }
    let budgets = kr_plugin_sdk::limits::RepositoryBudgets {
        metadata_bytes: params.budgets.metadata_bytes,
        metadata_entries: params.budgets.metadata_entries,
        retained_generations: params.budgets.retained_generations,
        retained_metadata_bytes: params.budgets.retained_metadata_bytes,
        payload_cache_bytes: params.budgets.payload_cache_bytes,
        full_offline_mirror: params.budgets.full_offline_mirror,
    };
    Enrolment::new(
        id,
        kind,
        metadata_url,
        targets_url,
        root,
        budgets,
        CapabilityCeiling::with(ceiling),
    )
    .map_err(ProtocolError::from)
}

fn grant_from(names: &[String]) -> Answer<InstallationGrant> {
    let mut grant = InstallationGrant::none();
    for name in names {
        grant.add(capability_from_str(name).map_err(ProtocolError::from)?);
    }
    Ok(grant)
}

fn repository_id(text: &str) -> Answer<RepositoryId> {
    RepositoryId::new(text).map_err(ProtocolError::from)
}

fn location(text: &str) -> Answer<url::Url> {
    url::Url::parse(text).map_err(|source| {
        ProtocolError::new(
            ErrorCode::InvalidArgument,
            format!(
                "{} is not a repository location: {source}",
                shown_location(text)
            ),
        )
    })
}

/// Names a location a caller sent by its scheme and host alone.
///
/// A location can carry a user name and a token before its host, and a refusal is read by whoever
/// the answer reaches, so nothing else of the text is repeated. Where the text holds a user name,
/// the host cannot be told from it safely: a location that does not parse can have a `/`, `?` or
/// `#` inside its user name or token, so the refusal names its scheme alone. Where no scheme can be
/// read, it is named as "the location".
fn shown_location(text: &str) -> String {
    let Some((scheme, rest)) = text.split_once("://") else {
        return "the location".to_owned();
    };
    let is_scheme = scheme
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "+-.".contains(character));
    if !is_scheme {
        return "the location".to_owned();
    }
    if rest.contains('@') {
        return format!("the {scheme} location");
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    format!("{scheme}://{host}")
}

fn decode_root(text: &str) -> Answer<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|source| {
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "the trust root is not base64: {}",
                    kr_protocol::scalars::decode_fault(
                        &source,
                        kr_protocol::scalars::Base64Alphabet::Standard
                    )
                ),
            )
        })
}

fn version(text: &str) -> Answer<PackageVersion> {
    PackageVersion::parse(text).map_err(|source| {
        ProtocolError::new(
            ErrorCode::InvalidArgument,
            format!("{text} is not a package version: {source}"),
        )
    })
}

fn digest(text: &str) -> Answer<PayloadDigest> {
    PayloadDigest::parse(text).map_err(|source| {
        ProtocolError::new(
            ErrorCode::InvalidArgument,
            format!("{text} is not a package hash: {source}"),
        )
    })
}

fn plugin_id_of(installation: &Installation) -> Answer<PluginId> {
    PluginId::new(installation.plugin_id.to_string()).map_err(|source| {
        ProtocolError::new(
            ErrorCode::StorageUnavailable,
            format!("an installed package has an unreadable identifier: {source}"),
        )
    })
}

pub(crate) fn frame(request_id: RequestId, outcome: Answer<ParamsValue>) -> ControlFrame {
    ControlFrame::Response(Response {
        request_id,
        outcome: match outcome {
            Ok(value) => Outcome::Ok(value),
            Err(error) => Outcome::Error(error),
        },
    })
}

/// Returns the environment a mutation's parameters name.
fn subject<T>(params: &ParamsValue) -> crate::Result<EnvironmentId>
where
    T: kr_protocol::wire::WireMessage + HasEnvironment,
{
    let params: T = params
        .to_typed()
        .map_err(|error| crate::ControllerError::InvalidArgument(error.to_string()))?;
    Ok(params.environment_id())
}

/// What every catalogue and plugin mutation names.
trait HasEnvironment {
    /// Returns the environment the request acts in.
    fn environment_id(&self) -> EnvironmentId;
}

macro_rules! has_environment {
    ($($type:ty),+ $(,)?) => {
        $(
            impl HasEnvironment for $type {
                fn environment_id(&self) -> EnvironmentId {
                    self.environment_id
                }
            }
        )+
    };
}

has_environment!(
    wire::CatalogueAddParams,
    wire::CatalogueSyncParams,
    wire::CataloguePinParams,
    wire::CatalogueRemoveParams,
    wire::PluginInstallParams,
    wire::PluginSetupParams,
    wire::PluginRemoveParams,
    wire::PluginPinParams,
    wire::PluginEnableParams,
    wire::PluginGrantParams,
);

fn typed<T: kr_protocol::wire::WireMessage>(params: &ParamsValue) -> Answer<T> {
    params
        .to_typed()
        .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))
}

fn encode<T: serde::Serialize>(value: &T) -> Answer<ParamsValue> {
    ParamsValue::from_typed(value)
        .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The seeded repository is enrolled with the SDK's defaults, each capped by what this host's
    /// configuration allows, and never with a full offline mirror.
    #[test]
    fn the_seeded_budgets_are_the_defaults_capped_by_the_configuration() {
        use kr_protocol::hostinfo::configuration::EnrolmentBudgets;
        let defaults = kr_plugin_sdk::limits::RepositoryBudgets::defaults();

        let generous = EnrolmentBudgets {
            full_offline_mirror: true,
            ..EnrolmentBudgets::default()
        };
        let seeded = seed_budgets(&generous);
        assert_eq!(seeded.metadata_bytes, defaults.metadata_bytes);
        assert!(
            !seeded.full_offline_mirror,
            "the bundle has no mirror to keep"
        );

        let tight = EnrolmentBudgets {
            metadata_bytes: 1_000,
            metadata_entries: 7,
            retained_generations: 1,
            retained_metadata_bytes: 2_000,
            cached_payload_bytes: 3_000,
            ..EnrolmentBudgets::default()
        };
        let seeded = seed_budgets(&tight);
        assert_eq!(seeded.metadata_bytes.get(), 1_000);
        assert_eq!(seeded.metadata_entries.get(), 7);
        assert_eq!(seeded.retained_generations.get(), 1);
        assert_eq!(seeded.retained_metadata_bytes.get(), 2_000);
        assert_eq!(seeded.payload_cache_bytes.get(), 3_000);
    }

    /// A trust root that is not base64 is refused by the rule it broke and the offset where, never
    /// by the symbol there or that symbol's byte, which base64's own message quotes; one that is
    /// base64 decodes as before.
    #[test]
    fn a_refused_trust_root_names_the_offset_and_never_the_symbol() {
        for planted in ['~', '\u{a7}', '#'] {
            let text = format!("AAAA{planted}AAA");
            let Err(refused) = decode_root(&text) else {
                panic!("a root with {planted:?} in it is refused");
            };
            let said = refused.message;
            assert!(said.contains("offset 4"), "{said}");
            assert!(!said.contains(planted), "{said}");
            let mut first = [0; 4];
            let byte = planted.encode_utf8(&mut first).as_bytes()[0];
            assert!(!said.contains(&byte.to_string()), "{said}");
        }
        assert_eq!(
            decode_root("AAECAw==").ok(),
            Some(vec![0, 1, 2, 3]),
            "a root that is base64 decodes"
        );
    }

    /// KR-REQ-26.13: a host that could not use its configuration document fetches no repository
    /// address, directly or through a proxy: the route is closed, and an address that is listened
    /// on hears nothing.
    #[tokio::test]
    async fn a_closed_route_fetches_no_repository_address() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        listener.set_nonblocking(true).expect("a listener to ask");
        let address = listener.local_addr().expect("an address");
        let transport = repository_transport(&crate::config::Outbound::Closed(
            "the document cannot be used".to_owned(),
        ));
        let Ok(stream) = tough::Transport::fetch(
            &transport,
            format!("https://{address}/1.root.json")
                .parse()
                .expect("an address"),
        )
        .await
        else {
            panic!("the fetch answered without a stream");
        };
        let fetched = futures_util::TryStreamExt::try_collect::<Vec<tough::Bytes>>(stream).await;
        assert!(fetched.is_err(), "nothing is fetched");
        match listener.accept() {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            heard => panic!("a closed route reached its destination: {heard:?}"),
        }
    }

    /// KR-REQ-26.14: a repository address is fetched through the proxy this host selected. The
    /// proxy is asked for a tunnel to the repository, and when it refuses, the fetch fails rather
    /// than going around it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_repository_is_fetched_through_the_proxy_this_host_selected() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind(std::net::SocketAddr::from((
            std::net::Ipv4Addr::LOCALHOST,
            0,
        )))
        .await
        .expect("a loopback port");
        let proxy_port = listener.local_addr().expect("an address").port();
        let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let recorded = Arc::clone(&asked);
        let proxy = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read_u8().await {
                        Ok(byte) => head.push(byte),
                        Err(_) => break,
                    }
                }
                let line = String::from_utf8_lossy(&head)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                recorded
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(line);
                let _ = stream
                    .write_all(b"HTTP/1.1 403 Refused\r\ncontent-length: 0\r\n\r\n")
                    .await;
            }
        });
        // Nothing listens at the repository's address: a fetch that went around the proxy would
        // fail too, so what the proxy was asked is the whole of the evidence.
        let unused = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let repository = unused.local_addr().expect("an address");
        drop(unused);

        let transport = repository_transport(&crate::config::Outbound::Through(
            format!("http://127.0.0.1:{proxy_port}")
                .parse()
                .expect("a proxy address"),
        ));
        let Ok(stream) = tough::Transport::fetch(
            &transport,
            format!("https://{repository}/1.root.json")
                .parse()
                .expect("an address"),
        )
        .await
        else {
            panic!("the fetch answered without a stream");
        };
        let fetched = futures_util::TryStreamExt::try_collect::<Vec<tough::Bytes>>(stream).await;
        proxy.abort();
        assert!(fetched.is_err(), "the proxy refused every tunnel");
        let asked = asked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let tunnel = format!("CONNECT {repository} HTTP/1.1");
        assert!(
            !asked.is_empty() && asked.iter().all(|line| *line == tunnel),
            "{asked:?}"
        );
    }

    /// A loopback server that answers every request with `status` and `body`, and counts them.
    async fn answering(
        status: u16,
        body: &'static [u8],
    ) -> (
        String,
        Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind(std::net::SocketAddr::from((
            std::net::Ipv4Addr::LOCALHOST,
            0,
        )))
        .await
        .expect("a loopback port");
        let origin = format!(
            "http://127.0.0.1:{}",
            listener.local_addr().expect("an address").port()
        );
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&asked);
        let serving = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read_u8().await {
                        Ok(byte) => head.push(byte),
                        Err(_) => break,
                    }
                }
                let answer = format!(
                    "HTTP/1.1 {status} Answer\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.write_all(body).await;
            }
        });
        (origin, asked, serving)
    }

    /// Fetches `address` through the transport a host with no proxy selected builds, and reads
    /// what arrives.
    ///
    /// The fetch itself always answers with a stream, and what the request came to arrives
    /// through it: the update client reads an error from the fetch as the file not being there.
    async fn fetched(address: &str) -> Result<Vec<u8>, tough::TransportError> {
        use futures_util::TryStreamExt as _;

        let Ok(stream) = tough::Transport::fetch(
            &repository_transport(&crate::config::Outbound::Direct),
            address.parse().expect("an address"),
        )
        .await
        else {
            panic!("the fetch of {address} answered without a stream");
        };
        let chunks: Vec<tough::Bytes> = stream.try_collect().await?;
        Ok(chunks.concat())
    }

    /// A file a repository's server answers 403, 404 or 410 for is not there, which is how the
    /// update client finds the newest signed root. It is asked for once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_its_server_answers_403_404_or_410_for_is_not_there() {
        for status in [403, 404, 410] {
            let (origin, asked, serving) = answering(status, b"").await;
            let error = fetched(&format!("{origin}/2.root.json"))
                .await
                .expect_err("no such file");
            assert_eq!(
                error.kind(),
                tough::TransportErrorKind::FileNotFound,
                "{status}: {error}"
            );
            assert_eq!(
                asked.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "{status}"
            );
            serving.abort();
        }
    }

    /// A server that fails is asked again, four times in all, and then the fetch fails.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_server_that_fails_is_asked_again_and_then_the_fetch_fails() {
        let (origin, asked, serving) = answering(503, b"").await;
        let error = fetched(&format!("{origin}/timestamp.json"))
            .await
            .expect_err("the server keeps failing");
        assert_eq!(error.kind(), tough::TransportErrorKind::Other, "{error}");
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 4);
        serving.abort();
    }

    /// A file the server has is read whole, as it arrives.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_the_server_has_is_read_whole() {
        let (origin, asked, serving) = answering(200, b"{\"signed\": {}}").await;
        let body = fetched(&format!("{origin}/timestamp.json"))
            .await
            .expect("the file");
        assert_eq!(body, b"{\"signed\": {}}");
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
        serving.abort();
    }

    /// A host whose certificate verification cannot be set up still reads a repository on its
    /// own disk, and says why whenever it is asked to fetch one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_host_that_cannot_verify_reads_its_disk_and_says_why_it_fetches_nothing() {
        use futures_util::TryStreamExt as _;

        let transport = RepositoryTransport::local_only("no certificate store");
        let directory = tempfile::tempdir().expect("a directory");
        let file = directory.path().join("1.root.json");
        std::fs::write(&file, b"{}").expect("a file");
        let read: Vec<tough::Bytes> = tough::Transport::fetch(
            &transport,
            url::Url::from_file_path(&file).expect("a file address"),
        )
        .await
        .expect("the file")
        .try_collect()
        .await
        .expect("its bytes");
        assert_eq!(read.concat(), b"{}");
        let Ok(stream) = tough::Transport::fetch(
            &transport,
            "https://plugins.example/1.root.json"
                .parse()
                .expect("an address"),
        )
        .await
        else {
            panic!("the fetch answered without a stream");
        };
        let refused = stream
            .try_collect::<Vec<tough::Bytes>>()
            .await
            .expect_err("nothing is fetched");
        assert!(
            std::error::Error::source(&refused)
                .is_some_and(|cause| cause.to_string() == "no certificate store"),
            "{refused:?}"
        );
    }

    #[test]
    fn the_daemon_serves_the_two_plugin_groups() {
        for method in [
            Method::CatalogueList,
            Method::CatalogueAdd,
            Method::CatalogueSync,
            Method::CataloguePin,
            Method::CatalogueRemove,
            Method::PluginList,
            Method::PluginInstall,
            Method::PluginSetup,
            Method::PluginRemove,
            Method::PluginPin,
            Method::PluginEnable,
            Method::PluginDisable,
            Method::PluginGrant,
            Method::PluginCapabilities,
        ] {
            assert!(CatalogueModule::serves(method), "{}", method.as_str());
        }
        // A plugin action is the worker's, not this daemon's.
        assert!(!CatalogueModule::serves(Method::PluginActionInvoke));
        assert!(!CatalogueModule::serves(Method::SessionCreate));
    }

    #[test]
    fn every_method_in_the_two_groups_has_one_exhaustive_authority_entry() {
        use kr_protocol::actor::ActorIngress;
        use kr_protocol::authority::AuthorityDecision;
        use kr_protocol::method::{MethodVersion, decide};

        for entry in kr_protocol::method::REGISTRY {
            if !matches!(
                entry.group,
                MethodGroup::PluginCatalogues | MethodGroup::Plugins
            ) {
                continue;
            }
            let local = decide(entry.name, MethodVersion::V1, ActorIngress::LocalIpc);
            let listed = if entry.method == Method::PluginSetup {
                assert!(matches!(
                    local,
                    AuthorityDecision::Denied(
                        kr_protocol::authority::DenialReason::ForbiddenIngress {
                            ingress: ActorIngress::LocalIpc
                        }
                    )
                ));
                decide(entry.name, MethodVersion::V1, ActorIngress::PairedDevice)
            } else {
                local
            };
            let AuthorityDecision::Listed(listed) = listed else {
                panic!("{} is not listed", entry.name);
            };
            assert_eq!(listed.name, entry.name);
            // Every mutating member of both groups requires host management.
            if listed.effect == kr_protocol::authority::EffectClass::Write {
                assert!(
                    listed.required_rights.iter().any(|required| matches!(
                        required.authority,
                        kr_protocol::authority::RequiredAuthority::Right {
                            right: kr_protocol::rights::ActionRight::HostManage
                        }
                    )),
                    "{} does not require host.manage",
                    entry.name
                );
            }
        }
    }

    #[test]
    fn a_new_root_always_needs_the_owners_confirmation() {
        use kr_protocol::authority::ConfirmationRequirement;
        let entry = kr_protocol::method::REGISTRY
            .iter()
            .find(|entry| entry.name == "catalogue.add")
            .expect("catalogue.add is registered");
        assert_eq!(entry.confirmation, ConfirmationRequirement::Always);
        let sync = kr_protocol::method::REGISTRY
            .iter()
            .find(|entry| entry.name == "catalogue.sync")
            .expect("catalogue.sync is registered");
        assert_eq!(
            sync.confirmation,
            ConfirmationRequirement::WhenEnlargingAuthority
        );
    }

    /// A location a caller sent can carry a user name and a token before its host, so a refusal of
    /// one names its scheme and host and nothing else of what was sent; where a user name is there,
    /// the host cannot be told from it, since one that does not parse can hold a separator, and the
    /// refusal names the scheme alone.
    #[test]
    fn a_refused_location_names_only_its_scheme_and_host() {
        for (sent, shown) in [
            (
                "https://someone:s3cret-token@plugins.exa mple/metadata/",
                "the https location",
            ),
            (
                "https://s3cret-token@plugins.example:99999/",
                "the https location",
            ),
            (
                "https://someone:s3cret/token@plugins.example",
                "the https location",
            ),
            (
                "https://someone:s3c?ret@plugins.example",
                "the https location",
            ),
            (
                "https://someone:s3c#ret@plugins.example",
                "the https location",
            ),
            (
                "https://plugins.exa mple/metadata/?token=s3cret",
                "https://plugins.exa mple",
            ),
            ("s3cret-token plugins.example", "the location"),
        ] {
            let refusal = location(sent).expect_err("not a location");
            assert_eq!(refusal.code, ErrorCode::InvalidArgument);
            assert!(
                !refusal.message.contains("s3cret") && !refusal.message.contains("someone"),
                "{}",
                refusal.message
            );
            assert!(refusal.message.starts_with(shown), "{}", refusal.message);
        }
    }

    #[test]
    fn a_catalogue_refusal_keeps_its_own_code() {
        use kr_plugin_catalogue::CatalogueError;
        assert_eq!(
            ProtocolError::from(CatalogueError::UnavailableOffline {
                detail: "component.wasm is not cached here".to_owned(),
            })
            .code,
            ErrorCode::PackageUnavailableOffline
        );
        assert_eq!(
            ProtocolError::from(CatalogueError::Untrusted {
                detail: "the root is not trusted".to_owned(),
            })
            .code,
            ErrorCode::RepositoryUntrusted
        );
    }
}

#[cfg(test)]
mod capability_record_tests;
#[cfg(test)]
mod declared_placement_tests;

// The stand-in proxy of the suites that run it from `tests/`; the model files' tests use it too.
#[cfg(test)]
#[path = "../../../kr-client/src/services/http/connect_proxy.rs"]
pub(crate) mod connect_proxy;

// A certificate authority and a TLS origin that keeps its connections open, for the case of a
// request on a tunnel that is already open.
#[cfg(test)]
#[path = "../../../kr-transport/tests/support/tls.rs"]
#[allow(
    dead_code,
    reason = "each suite that includes this module uses the part of it that it needs"
)]
pub(crate) mod tls;

#[cfg(test)]
#[path = "../../tests/net_support/pooled_origin.rs"]
pub(crate) mod pooled_origin;

#[cfg(test)]
mod proxy_login_gate {
    use kr_crypto::secret::SecretVec;
    use kr_transport::proxy::{ProxyCredential, ProxyLoginKind, StopKind};

    use super::connect_proxy::ConnectProxy;
    use super::*;

    /// KR-REQ-10.02: the catalogue's requests, when the proxy holds a login, are gated by the
    /// egress: a plain `http` address is refused, and every address after the verdict, with the
    /// kind's words and with nothing sent to the proxy.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_catalogues_egress_refuses_a_plain_http_address_and_every_address_after_the_verdict()
     {
        let proxy = ConnectProxy::authenticating("user", "password", "Basic").await;
        let login = ProxyCredential::new(
            SecretVec::new(b"user".to_vec()),
            SecretVec::new(b"password".to_vec()),
        )
        .expect("a login");
        let url = proxy
            .url
            .parse::<kr_transport::config::ProxyUrl>()
            .expect("a proxy address")
            .with_login(login.clone());
        let client = kr_client::services::http::client_builder(Some(&url))
            .expect("a client builder")
            .build()
            .expect("a client");
        let egress = LoginEgress { proxy: url };
        let get = |address: &str| client.get(address).build().expect("a request");

        let Err(EgressError::Refused(said)) = egress
            .execute(&client, get("http://repo.example/index"))
            .await
        else {
            panic!("a plain http address is refused");
        };
        assert_eq!(said, ProxyLoginKind::ClearTextTarget.clause());
        login.refuse(StopKind::Refused);
        let Err(EgressError::Refused(said)) = egress
            .execute(&client, get("https://repo.example/index"))
            .await
        else {
            panic!("an address after the verdict is refused");
        };
        assert_eq!(said, ProxyLoginKind::Refused.clause());
        assert_eq!(proxy.accepted(), 0, "nothing reached the proxy");
    }

    /// KR-REQ-10.02: a request of the catalogue on a tunnel that is already open, and kept in the
    /// pool, is stopped once another client has set the verdict: the origin reads no request after
    /// it and the proxy sees no further connection. The case runs on one thread and reads each
    /// answer whole, so the first connection is back in the pool before the next request asks
    /// for one.
    #[tokio::test]
    async fn the_catalogues_egress_stops_a_request_on_a_tunnel_that_is_already_open() {
        use super::connect_proxy::Login;

        let authority = super::tls::Authority::new("a repository authority");
        let origin = super::pooled_origin::PooledOrigin::start(tokio_rustls::TlsAcceptor::from(
            authority.server_config("127.0.0.1"),
        ))
        .await;
        let proxy = ConnectProxy::authenticating("user", "password", "Basic").await;
        let login = ProxyCredential::new(
            SecretVec::new(b"user".to_vec()),
            SecretVec::new(b"password".to_vec()),
        )
        .expect("a login");
        let url = proxy
            .url
            .parse::<kr_transport::config::ProxyUrl>()
            .expect("a proxy address")
            .with_login(login.clone());
        let client = kr_transport::proxy::proxied(
            reqwest::Client::builder().tls_backend_preconfigured(
                (*super::tls::client_config(std::slice::from_ref(&authority.der))).clone(),
            ),
            &url,
        )
        .expect("a proxy the library takes")
        .build()
        .expect("a client");
        let egress = LoginEgress { proxy: url };
        let address = format!("https://127.0.0.1:{}/index", origin.port);
        let get = || client.get(&address).build().expect("a request");

        for _ in 0..2 {
            let Ok(answered) = egress.execute(&client, get()).await else {
                panic!("the origin answers");
            };
            assert_eq!(answered.status().as_u16(), 200);
            answered.bytes().await.expect("the complete answer");
        }
        assert_eq!(origin.requests(), 2);
        assert_eq!(
            proxy.logins(),
            vec![Login::Right],
            "one tunnel carried both requests"
        );

        // Another client's refusal sets the verdict; the tunnel is still open.
        login.refuse(StopKind::Refused);
        let Err(EgressError::Refused(said)) = egress.execute(&client, get()).await else {
            panic!("a request on the open tunnel is refused after the verdict");
        };
        assert_eq!(said, ProxyLoginKind::Refused.clause());
        assert_eq!(
            origin.requests(),
            2,
            "the open tunnel carried no request after the verdict"
        );
        assert_eq!(proxy.logins(), vec![Login::Right], "no further connection");
    }

    /// A client of the catalogue's kind that trusts `authority`, through the proxy that holds the
    /// login, and the egress over the same proxy.
    fn standing(
        proxy: &ConnectProxy,
        authority: &super::tls::Authority,
    ) -> (ProxyCredential, reqwest::Client, LoginEgress) {
        let login = ProxyCredential::new(
            SecretVec::new(b"user".to_vec()),
            SecretVec::new(b"password".to_vec()),
        )
        .expect("a login");
        let url = proxy
            .url
            .parse::<kr_transport::config::ProxyUrl>()
            .expect("a proxy address")
            .with_login(login.clone());
        let client = kr_transport::proxy::proxied(
            reqwest::Client::builder().tls_backend_preconfigured(
                (*super::tls::client_config(std::slice::from_ref(&authority.der))).clone(),
            ),
            &url,
        )
        .expect("a proxy the library takes")
        .build()
        .expect("a client");
        (login, client, LoginEgress { proxy: url })
    }

    /// KR-REQ-10.02: the catalogue follows a redirect through the proxy for ten hops and no more,
    /// and a hop to a plain `http` address is refused at the hop with the sentence, so the origin
    /// reads one request.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_catalogues_egress_follows_ten_hops_and_refuses_a_hop_to_plain_http() {
        let authority = super::tls::Authority::new("a repository authority");
        let acceptor = tokio_rustls::TlsAcceptor::from(authority.server_config("127.0.0.1"));
        let proxy = ConnectProxy::authenticating("user", "password", "Basic").await;
        let (_login, client, egress) = standing(&proxy, &authority);

        let to_http = super::pooled_origin::PooledOrigin::answering(
            acceptor.clone(),
            b"HTTP/1.1 302 Found\r\nLocation: http://repo.example/index\r\nContent-Length: 0\r\n\r\n"
                .to_vec(),
        )
        .await;
        let request = client
            .get(format!("https://127.0.0.1:{}/index", to_http.port))
            .build()
            .expect("a request");
        let Err(EgressError::Refused(said)) = egress.execute(&client, request).await else {
            panic!("a hop to plain http is refused");
        };
        assert_eq!(said, ProxyLoginKind::ClearTextTarget.clause());
        assert_eq!(to_http.requests(), 1, "the first hop was answered, no more");

        let endless = super::pooled_origin::PooledOrigin::answering(
            acceptor,
            b"HTTP/1.1 302 Found\r\nLocation: /again\r\nContent-Length: 0\r\n\r\n".to_vec(),
        )
        .await;
        let request = client
            .get(format!("https://127.0.0.1:{}/index", endless.port))
            .build()
            .expect("a request");
        assert!(
            egress.execute(&client, request).await.is_err(),
            "a redirect with no end is refused"
        );
        assert_eq!(
            endless.requests(),
            11,
            "the first request and ten followed hops, and no eleventh"
        );
    }

    /// KR-REQ-10.02: a redirect from an address the proxy tunnels to an address it refuses in
    /// words no library reads is rechecked at the address that failed, the second, and not at the
    /// first.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_redirect_to_a_failing_target_is_rechecked_at_that_target() {
        let authority = super::tls::Authority::new("a repository authority");
        let proxy = ConnectProxy::authenticating_in_http10("user", "password", "Basic").await;
        let (login, client, egress) = standing(&proxy, &authority);
        let second = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let second_port = second.local_addr().expect("an address").port();
        drop(second);
        proxy.refuse_target(&format!("127.0.0.1:{second_port}"));
        let first = super::pooled_origin::PooledOrigin::answering(
            tokio_rustls::TlsAcceptor::from(authority.server_config("127.0.0.1")),
            format!(
                "HTTP/1.1 302 Found\r\nLocation: https://127.0.0.1:{second_port}/index\r\nContent-Length: 0\r\n\r\n"
            )
            .into_bytes(),
        )
        .await;
        let request = client
            .get(format!("https://127.0.0.1:{}/index", first.port))
            .build()
            .expect("a request");

        assert!(
            egress.execute(&client, request).await.is_err(),
            "the second address is refused"
        );
        assert_eq!(first.requests(), 1, "the first address answered once");
        let suspected = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            login.suspicion().wait_take(),
        )
        .await
        .expect("the failed request queued an address to check");
        assert_eq!(
            suspected.port, second_port,
            "the address to check is the one that failed, not the one that answered"
        );
    }
}
