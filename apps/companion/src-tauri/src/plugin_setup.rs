//! A visit can request one challenge and spend its own local answer once.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use kr_client::attempt::{AttemptStore, Reply};
use kr_client::pairing::checkpoint::PairingId;
use kr_client::pairing::owner::{
    Listed, ReviewOutcome, Subject, check, is_plain_text, setup_decisions,
};
use kr_client::pairing::paired::PairedHost;
use kr_client::session::{ComposedMutation, Session};
use kr_client::{ClientError, Settled};
use kr_pairing::platform::PairingClock;
use kr_protocol::agent_programs::{
    AgentAdmission, AgentProgram, HostAgentProgramsListParams, HostAgentProgramsListResult,
    ProgramLookup, SetupPrior,
};
use kr_protocol::catalogue::{PluginInstallResult, PluginSetupParams};
use kr_protocol::confirmation::{
    ConfirmationDisplay, ConfirmationSubject, OwnerConfirmationPendingParams,
    OwnerConfirmationPendingResult, OwnerConfirmationRequestParams, OwnerConfirmationRequestResult,
};
use kr_protocol::error::RetryCategory;
use kr_protocol::grant::GrantExpiry;
use kr_protocol::ids::{ActionId, DeviceId, EnvironmentId, PluginId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::pairing::OwnerConfirmationRequest;
use kr_protocol::receipt::{ActionReadParams, ActionReadResult, ReceiptState};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::Digest256;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::commands::{MUTATION_TTL, NoPreconditions};
use crate::connection::Standing;
use crate::error::{CommandError, Result};
use crate::owner::OwnerView;
use crate::state::AppState;

const LIFE: Duration = Duration::from_secs(120);
const LIMIT: usize = 128;
const JOURNAL_LIMIT: usize = 2 * LIMIT;
const RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
type Clock = dyn PairingClock + Send + Sync;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Stamp {
    boot: [u8; 32],
    elapsed: u64,
    wall: u64,
}
impl Stamp {
    fn retained_for_month(self, at: Self) -> bool {
        self.boot == at.boot
            && at.wall.saturating_sub(self.wall) >= RETENTION_MS
            && at.elapsed.saturating_sub(self.elapsed) >= RETENTION_MS
    }
    fn read(clock: &Clock) -> Self {
        Self {
            boot: clock.boot_identity().0,
            elapsed: clock.monotonic_ms(),
            wall: clock.wall_clock_ms(),
        }
    }
    fn live(self, at: Self) -> bool {
        self.boot == at.boot
            && at
                .elapsed
                .checked_sub(self.elapsed)
                .is_some_and(|ms| ms < 120_000)
            && at.wall < self.wall.saturating_add(120_000)
    }
}

fn refused() -> CommandError {
    CommandError::refused("Set up is unavailable for this visit.")
}
fn require(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(refused()) }
}
fn now() -> u64 {
    kr_ipc::now_ms().get()
}
fn token() -> String {
    kr_ipc::new_uuid().to_string()
}
fn action() -> ActionId {
    ActionId::new(kr_ipc::new_uuid())
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    session_id: SessionId,
    opening: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cancel {
    visit: String,
}
#[derive(Serialize)]
pub(crate) struct Page {
    visit: String,
    host_device_id: DeviceId,
    environment_id: EnvironmentId,
    rows: Vec<Row>,
    /// The agents whose program the host looked for and did not find: the palette draws no start
    /// for them.
    not_found: Vec<PluginId>,
}
#[derive(Serialize)]
struct Row {
    attempt: Option<String>,
    previous_attempt: Option<String>,
    plugin_id: PluginId,
    label: String,
    status: Status,
    previous: Option<Previous>,
    earlier_unknown: bool,
    reference: Option<String>,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Available,
    Pending,
    Unknown,
    Refused,
    Completed,
    Excluded,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Previous {
    Completed,
    Refused,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Finish {
    Completed,
    Refused,
    Unknown,
    NotSent,
}

#[derive(Default)]
pub(crate) struct Desk {
    cursor: Mutex<Option<ActionId>>,
    #[cfg(mobile)]
    watching: OnceLock<bool>,
    root: OnceLock<PathBuf>,
    visit: Arc<Mutex<Option<Visit>>>,
}

struct Visit {
    id: String,
    expiry: tokio::task::AbortHandle,
    born: Stamp,
    clock: Arc<Clock>,
    deadline: tokio::time::Instant,
    scope: Scope,
    available: Vec<(String, Offer)>,
    waiting: Option<Waiting>,
}
impl Drop for Visit {
    fn drop(&mut self) {
        self.expiry.abort();
    }
}
#[derive(Clone)]
struct Scope {
    request: Request,
    generation: u64,
    worker: std::sync::Weak<crate::agent::Link>,
    host: PairedHost,
    environment: EnvironmentId,
    link: u64,
}
#[derive(Clone, PartialEq, Eq)]
struct Offer {
    params: PluginSetupParams,
    label: String,
    command: String,
}
struct Waiting {
    offer: Offer,
    row: String,
    review: String,
    listed: Listed,
    confirmed: bool,
    _reservation: Reservation,
}
impl Desk {
    #[cfg(mobile)]
    pub(crate) fn watch(&self, enabled: bool) {
        let _ = self.watching.set(enabled);
    }
    pub(crate) fn keep_under(&self, data: &Path) {
        let _ = self.root.set(crate::sharing::kept_in(data));
    }
    fn lock(&self) -> MutexGuard<'_, Option<Visit>> {
        self.visit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub(crate) fn clear(&self) {
        let old = self.lock().take();
        drop(old);
    }
    #[cfg(any(mobile, feature = "testing"))]
    pub(crate) fn suspend(&self) {
        let old = self.lock().take();
        if let Some(visit) = old {
            // Dropping a waiting reservation can flush the journal.
            tauri::async_runtime::spawn_blocking(move || drop(visit));
        }
    }
    pub(crate) fn cancel(&self, request: Cancel) {
        let old = self.lock().take_if(|v| v.id == request.visit);
        drop(old);
    }
    fn with<T>(&self, work: impl FnOnce(&mut Visit) -> Result<T>) -> Result<T> {
        let mut held = self.lock();
        let expired = held.take_if(|v| !v.born.live(Stamp::read(&*v.clock)));
        if expired.is_some() {
            drop(held);
            return Err(refused());
        }
        work(held.as_mut().ok_or_else(refused)?)
    }
    fn current(&self, id: &str) -> Result<()> {
        self.with(|v| require(v.id == id))
    }
    async fn reconcile<F: Future<Output = Option<ActionReadResult>>>(
        &self,
        mut records: Vec<&mut Attempt>,
        mut read: impl FnMut(ActionId) -> Result<F>,
    ) -> Result<bool> {
        let after = *self
            .cursor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = records.iter().position(|r| Some(r.spend) == after) {
            records.rotate_left(index + 1);
        }
        let mut changed = false;
        for record in records.into_iter().take(4) {
            *self
                .cursor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(record.spend);
            let pending = read(record.spend)?;
            if let Ok(Some(result)) = tokio::time::timeout(Duration::from_secs(1), pending).await {
                record.apply(&result);
            }
            changed |= record.status != Phase::Unknown;
        }
        Ok(changed)
    }
    fn permits(&self, id: &str, expires: Option<u64>) -> bool {
        let Ok(held) = self.visit.try_lock() else {
            return false;
        };
        held.as_ref().is_some_and(|v| {
            let at = Stamp::read(&*v.clock);
            let elapsed = at.elapsed.saturating_sub(v.born.elapsed);
            let effective = at.wall.max(v.born.wall.saturating_add(elapsed));
            v.id == id
                && v.born.live(at)
                && tokio::time::Instant::now() < v.deadline
                && expires.is_none_or(|end| end > effective)
                && !matches!(v.scope.host.proposed_grant.expiry,
                    GrantExpiry::At { expires_at_ms } if expires_at_ms.get() <= effective)
        })
    }
}

pub(crate) fn same_authority(first: &PairedHost, second: &PairedHost) -> bool {
    PairingId::of(first) == PairingId::of(second)
        && first.grant_id == second.grant_id
        && first.proposed_grant == second.proposed_grant
}

fn authorised(
    host: &PairedHost,
    device: DeviceId,
    rights: &[ActionRight],
    supported: bool,
    connected: bool,
    current: &[PairedHost],
) -> bool {
    device == host.device_id
        && rights.contains(&ActionRight::HostManage)
        && supported
        && connected
        && !matches!(host.proposed_grant.expiry, GrantExpiry::At { expires_at_ms } if expires_at_ms.get() <= now())
        && current.iter().any(|other| same_authority(host, other))
}

fn owner(state: &AppState) -> Result<(PairedHost, EnvironmentId, Arc<Session>, u64)> {
    let (actor_device, environment, session, link) = state.paired_snapshot()?;
    let connection = state.connection()?;
    let Standing::Paired {
        host,
        rights,
        device_id,
    } = connection.standing()
    else {
        return Err(refused());
    };
    require(
        Arc::ptr_eq(&connection.session(), &session)
            && *device_id == actor_device
            && authorised(
                host,
                *device_id,
                rights,
                session.transport().supports_plugin_setup(),
                session.can_write(),
                &state
                    .device()?
                    .read_owner_hosts()
                    .map_err(|failure| CommandError::local_failure(failure.to_string()))?,
            ),
    )?;
    Ok(((**host).clone(), environment, session, link))
}
impl Scope {
    // Read the file before joining the writer queue. The writer sees only the
    // store revision, live opening and visit. A concurrent write fails closed.
    fn guard<'a>(&'a self, state: &'a AppState) -> Result<impl Fn() -> bool + Send + Sync + 'a> {
        let hosts = state.device()?.pairing().hosts.clone();
        let revision = hosts.revision().ok_or_else(refused)?;
        let session = self.live(state)?;
        #[cfg(feature = "testing")]
        state.after_setup_read();
        let links = state.paired_links();
        Ok(move || {
            session.can_write()
                && links
                    .setup_opening(
                        self.environment,
                        self.request.session_id,
                        &self.request.opening,
                        self.host.grant_id,
                        &PairingId::of(&self.host),
                    )
                    .is_some_and(|worker| worker.ptr_eq(&self.worker))
                && links.generation() == self.generation
                && state
                    .paired_snapshot()
                    .is_ok_and(|(_, _, installed, link)| {
                        link == self.link && Arc::ptr_eq(&installed, &session)
                    })
                && hosts.revision() == Some(revision)
        })
    }
    fn matches(
        &self,
        host: &PairedHost,
        environment: EnvironmentId,
        link: u64,
        generation: u64,
        worker: &std::sync::Weak<crate::agent::Link>,
    ) -> bool {
        same_authority(host, &self.host)
            && environment == self.environment
            && link == self.link
            && generation == self.generation
            && worker.ptr_eq(&self.worker)
    }
    fn live(&self, state: &AppState) -> Result<Arc<Session>> {
        let (host, environment, session, link) = owner(state)?;
        let worker = state
            .paired_links()
            .setup_opening(
                self.environment,
                self.request.session_id,
                &self.request.opening,
                self.host.grant_id,
                &PairingId::of(&self.host),
            )
            .ok_or_else(refused)?;
        require(self.matches(
            &host,
            environment,
            link,
            state.paired_links().generation(),
            &worker,
        ))?;
        Ok(session)
    }

    async fn read(&self, state: &AppState) -> Result<HostAgentProgramsListResult> {
        let session = self.live(state)?;
        let result: HostAgentProgramsListResult = session
            .read(
                Method::HostAgentProgramsList,
                &HostAgentProgramsListParams {},
            )
            .await
            .map_err(|_| refused())?;
        self.live(state)?;
        require(result.trusts_a_signing_root)?;
        Ok(result)
    }

    async fn verify(&self, state: &AppState, offer: &Offer) -> Result<Arc<Session>> {
        let facts = self.read(state).await?;
        require(
            offers(&facts, &self.host, self.environment)
                .iter()
                .any(|new| {
                    let mut expected = offer.clone();
                    expected.params.action_id = new.params.action_id;
                    *new == expected
                }),
        )?;
        self.live(state)
    }
}

fn unique<'a>(facts: &'a HostAgentProgramsListResult, id: &PluginId) -> Option<&'a AgentProgram> {
    let mut matches = facts.packages.iter().filter(|p| p.plugin_id == *id);
    let package = matches.next()?;
    matches.next().is_none().then_some(package)
}

/// The installed, enabled agents whose program the host looked for and did not find. A program the
/// host cannot vouch for reads as unknown and is not named here, and a package that the answer
/// lists twice is not named either.
fn not_found(facts: &HostAgentProgramsListResult) -> Vec<PluginId> {
    facts
        .packages
        .iter()
        .filter(|package| {
            package.installed
                && package.enabled
                && package.program == ProgramLookup::NotFound
                && unique(facts, &package.plugin_id).is_some()
        })
        .map(|package| package.plugin_id.clone())
        .take(LIMIT)
        .collect()
}

fn offers(
    facts: &HostAgentProgramsListResult,
    host: &PairedHost,
    environment_id: EnvironmentId,
) -> Vec<Offer> {
    if !facts.trusts_a_signing_root || facts.setup.len() > LIMIT {
        return vec![];
    }
    facts
        .setup
        .iter()
        .filter_map(|suggestion| {
            let package = unique(facts, &suggestion.plugin_id)?;
            let command = package.command.as_ref()?;
            let catalogue_id = package.build_catalogue_id.as_ref()?;
            let version = package.build_version.as_ref()?;
            let package_digest = package.build_package_digest.as_ref()?;
            let prior_ok = match suggestion.prior {
                SetupPrior::UntouchedSeed => {
                    package.installed
                        && package.enabled
                        && package.admission.as_ref() == Some(&AgentAdmission::Admitted)
                        && !suggestion.grant.is_empty()
                }
                SetupPrior::NeverInstalled => !package.installed && !package.enabled,
            };
            if !prior_ok
                || !package.in_this_build
                || package.program != ProgramLookup::Found
                || [
                    &package.label,
                    command,
                    catalogue_id,
                    version,
                    package_digest,
                ]
                .iter()
                .any(|value| value.trim().is_empty() || !is_plain_text(value))
                || suggestion
                    .grant
                    .iter()
                    .any(|cap| cap == "native_bridge.install")
                || suggestion
                    .grant
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    != suggestion.grant.len()
                || facts
                    .setup
                    .iter()
                    .filter(|other| {
                        unique(facts, &other.plugin_id).and_then(|p| p.command.as_ref())
                            == Some(command)
                    })
                    .count()
                    != 1
            {
                return None;
            }
            Some(Offer {
                label: package.label.clone(),
                command: command.clone(),
                params: PluginSetupParams {
                    action_id: action(),
                    device_id: host.device_id,
                    grant_id: host.grant_id,
                    environment_id,
                    catalogue_id: catalogue_id.clone(),
                    plugin_id: package.plugin_id.clone(),
                    version: version.clone(),
                    package_digest: package_digest.clone(),
                    prior: suggestion.prior,
                    grant: suggestion.grant.clone(),
                },
            })
        })
        .collect()
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Pending,
    Unknown,
    Refused,
    Completed,
}
impl From<Phase> for Status {
    fn from(phase: Phase) -> Self {
        match phase {
            Phase::Pending => Self::Pending,
            Phase::Unknown => Self::Unknown,
            Phase::Completed => Self::Completed,
            Phase::Refused => Self::Refused,
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Attempt {
    host: DeviceId,
    endpoint: kr_protocol::scalars::EndpointKey,
    decisions: Option<[u8; 32]>,
    environment: EnvironmentId,
    device: DeviceId,
    plugin: PluginId,
    release: [u8; 32],
    offer: [u8; 32],
    ask: ActionId,
    spend: ActionId,
    digest: Digest256,
    born: Stamp,
    status: Phase,
}
fn hash(value: &impl Serialize) -> Result<[u8; 32]> {
    let bytes = kr_cbor::to_canonical_vec(value).map_err(|_| refused())?;
    Ok(Sha256::digest(bytes).into())
}
fn release(catalogue: &str, version: &str, digest: &str) -> Result<[u8; 32]> {
    hash(&(catalogue, version, digest))
}
impl Attempt {
    fn handle(&self) -> Result<String> {
        use base64::Engine as _;
        let bytes = hash(&("setup result", self.spend))?;
        Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
    }
    fn new(host: &PairedHost, offer: &Offer, born: Stamp) -> Result<Self> {
        let p = &offer.params;
        Ok(Self {
            host: host.host_device_id,
            endpoint: host.host_endpoint_id,
            decisions: None,
            environment: p.environment_id,
            device: p.device_id,
            plugin: p.plugin_id.clone(),
            release: release(&p.catalogue_id, &p.version, &p.package_digest)?,
            offer: hash(&(&p.grant, p.prior, &p.grant_id, &offer.command))?,
            ask: action(),
            spend: p.action_id,
            digest: Digest256::from_bytes([0; 32]),
            born,
            status: Phase::Pending,
        })
    }
    fn here(&self, scope: &Scope) -> bool {
        self.host == scope.host.host_device_id
            && self.endpoint == scope.host.host_endpoint_id
            && self.device == scope.host.device_id
            && self.environment == scope.environment
    }
    fn same_key(&self, next: &Self) -> bool {
        self.plugin == next.plugin
            && self.host == next.host
            && self.environment == next.environment
            && self.endpoint == next.endpoint
            && self.device == next.device
    }
    fn previous(&self) -> Option<Previous> {
        match self.status {
            Phase::Refused => Some(Previous::Refused),
            Phase::Completed => Some(Previous::Completed),
            _ => None,
        }
    }
    fn blocks(&self, next: &Self) -> bool {
        self.same_key(next)
            && match self.status {
                Phase::Pending => self.born.live(next.born),
                Phase::Refused | Phase::Unknown => false,
                Phase::Completed => self.release == next.release && self.offer == next.offer,
            }
    }
    fn result(&self, result: &PluginInstallResult) -> Result<Phase> {
        let p = &result.plugin;
        require(
            p.environment_id == self.environment
                && p.plugin_id == self.plugin
                && p.enabled
                && !p.revoked
                && release(&p.catalogue_id, &p.version, &p.package_digest)? == self.release,
        )?;
        let mut decisions = Vec::new();
        for decision in &result.capabilities {
            require(decision.permitted)?;
            // The confirmation uses SDK names. The host returns versioned capability IDs.
            let name = decision
                .capability
                .as_str()
                .strip_prefix("plugin.")
                .and_then(|id| id.strip_suffix("/1"))
                .ok_or_else(refused)?;
            decisions.push((name, decision.requirement));
        }
        decisions.sort_unstable_by_key(|(name, _)| *name);
        require(self.decisions == Some(hash(&decisions)?))?;
        Ok(Phase::Completed)
    }
    async fn receipt(session: &Session, action_id: ActionId) -> Option<ActionReadResult> {
        session
            .read::<_, ActionReadResult>(
                Method::ActionRead,
                &ActionReadParams {
                    action_id,
                    session_id: None,
                },
            )
            .await
            .ok()
    }
    fn apply(&mut self, answer: &ActionReadResult) {
        let receipt = &answer.receipt;
        if self.status != Phase::Unknown
            || receipt.action_id != self.spend
            || receipt.method != Method::PluginSetup.into()
            || receipt.method_version != Method::PluginSetup.entry().version
            || receipt.payload_digest != self.digest
            || receipt.actor_id != kr_transport::listener::device_principal(&self.device)
        {
            return;
        }
        match receipt.state {
            ReceiptState::Rejected | ReceiptState::Refused => self.status = Phase::Refused,
            ReceiptState::Applied => {
                if let Some(value) = answer.result.as_ref()
                    && let Ok(result) = value.to_typed::<PluginInstallResult>()
                    && let Ok(status) = self.result(&result)
                {
                    self.status = status;
                }
            }
            _ => {}
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u8,
    records: Vec<Attempt>,
    checksum: [u8; 32],
}
impl Journal {
    fn validate(&self, environment: EnvironmentId) -> Result<()> {
        let mut actions = std::collections::BTreeSet::new();
        let mut keys = std::collections::BTreeSet::new();
        require(
            self.version == 1
                && self.records.len() <= JOURNAL_LIMIT
                && self.checksum == hash(&(self.version, &self.records))?
                && self.records.iter().all(|r| {
                    r.environment == environment
                        && actions.insert(r.ask)
                        && actions.insert(r.spend)
                        && (r.status != Phase::Pending
                            || keys.insert((r.host, r.endpoint, r.device, &r.plugin)))
                        && (!matches!(r.status, Phase::Unknown | Phase::Completed)
                            || r.decisions.is_some_and(|digest| digest != [0; 32]))
                        && r.digest != Digest256::from_bytes([0; 32])
                        && r.release != [0; 32]
                        && r.offer != [0; 32]
                })
                && keys.len() <= LIMIT,
        )
    }
}
struct Reservation {
    path: PathBuf,
    environment: EnvironmentId,
    spend: ActionId,
    #[cfg(feature = "testing")]
    released: Option<tokio::sync::oneshot::Sender<std::thread::ThreadId>>,
}
#[cfg(feature = "testing")]
impl AppState {
    /// Reports which thread released the waiting reservation.
    #[must_use]
    pub fn setup_release(&self) -> Option<tokio::sync::oneshot::Receiver<std::thread::ThreadId>> {
        let (send, receive) = tokio::sync::oneshot::channel();
        self.plugin_setup
            .lock()
            .as_mut()?
            .waiting
            .as_mut()?
            ._reservation
            .released = Some(send);
        Some(receive)
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        // A lost ask has no reservation guard and stays pending.
        if let Ok(store) = AttemptStore::open(&self.path)
            && let Ok(mut book) = Book::load(store, self.environment)
            && book
                .journal
                .records
                .iter()
                .any(|r| r.spend == self.spend && r.status == Phase::Pending)
        {
            book.journal.records.retain(|r| r.spend != self.spend);
            let _ = book.save();
        }
        #[cfg(feature = "testing")]
        if let Some(sender) = self.released.take() {
            let _ = sender.send(std::thread::current().id());
        }
    }
}
struct Book {
    environment: EnvironmentId,
    store: AttemptStore,
    bytes: Vec<u8>,
    journal: Journal,
}
impl Book {
    fn open(state: &AppState, scope: &Scope) -> Result<Self> {
        let root = state.plugin_setup.root.get().ok_or_else(refused)?;
        let store =
            AttemptStore::open(root.join(scope.environment.to_string())).map_err(|_| refused())?;
        let mut book = Self::load(store, scope.environment)?;
        book.resume_retention(Stamp::read(&*state.device()?.pairing().clock))?;
        Ok(book)
    }
    fn resume_retention(&mut self, now: Stamp) -> Result<()> {
        // A phone can assign a new boot identity after a wall clock change.
        // Count from this observation even if the phone has weeks of uptime.
        let mut changed = false;
        for record in &mut self.journal.records {
            if record.status == Phase::Unknown && record.born.boot != now.boot {
                record.born = now;
                changed = true;
            }
        }
        if changed {
            self.save()?;
        }
        Ok(())
    }
    fn load(store: AttemptStore, environment: EnvironmentId) -> Result<Self> {
        let bytes = store.setup_journal(None).map_err(|_| refused())?;
        let journal: Journal = if bytes.is_empty() {
            Journal {
                version: 1,
                records: Vec::new(),
                checksum: hash(&(1u8, Vec::<Attempt>::new()))?,
            }
        } else {
            kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
                .map_err(|_| refused())?
        };
        journal.validate(environment)?;
        Ok(Self {
            environment,
            store,
            bytes,
            journal,
        })
    }
    fn save(&mut self) -> Result<()> {
        self.journal.checksum = hash(&(self.journal.version, &self.journal.records))?;
        self.journal.validate(self.environment)?;
        let bytes = kr_cbor::to_canonical_vec(&self.journal).map_err(|_| refused())?;
        let back: Journal = kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
            .map_err(|_| refused())?;
        back.validate(self.environment)?;
        require(back.records == self.journal.records)?;
        self.store
            .setup_journal(Some((&self.bytes, &bytes)))
            .map_err(|_| refused())?;
        self.bytes = bytes;
        Ok(())
    }
    fn begin(&mut self, attempt: &Attempt) -> Result<()> {
        require(!self.journal.records.iter().any(|old| old.blocks(attempt)))?;
        let records = &mut self.journal.records;
        require(!records.iter().any(|old| {
            [old.ask, old.spend]
                .iter()
                .any(|id| *id == attempt.ask || *id == attempt.spend)
        }))?;
        records.retain(|old| old.status != Phase::Pending || old.born.live(attempt.born));
        if records.len() >= JOURNAL_LIMIT {
            let removable = records
                .iter()
                .position(|r| matches!(r.status, Phase::Completed | Phase::Refused))
                .or_else(|| {
                    records.iter().position(|r| {
                        r.status == Phase::Unknown && r.born.retained_for_month(attempt.born)
                    })
                })
                .ok_or_else(refused)?;
            records.remove(removable);
        }
        self.journal.records.push(attempt.clone());
        self.save()
    }
    fn discard(mut self, expected: &Attempt) -> Result<()> {
        for _ in 0..3 {
            let at = self
                .journal
                .records
                .iter()
                .position(|r| r == expected)
                .ok_or_else(refused)?;
            self.journal.records.remove(at);
            if self.save().is_ok() {
                return Ok(());
            }
            self = Self::load(self.store, self.environment)?;
        }
        Err(refused())
    }
    fn close(mut self, expected: &Attempt, to: Phase) -> Result<()> {
        // Another visit can settle an unrelated record while the writer waits.
        for _ in 0..3 {
            if !self.journal.records.contains(expected) {
                return Err(refused());
            }
            if self
                .change(expected.spend, expected.status, to, expected.digest)
                .is_ok()
            {
                return Ok(());
            }
            self = Self::load(self.store, self.environment)?;
        }
        Err(refused())
    }
    fn change(
        &mut self,
        id: ActionId,
        from: Phase,
        to: Phase,
        digest: Digest256,
    ) -> Result<Attempt> {
        let record = self
            .journal
            .records
            .iter_mut()
            .find(|r| r.spend == id && r.status == from)
            .ok_or_else(refused)?;
        require(matches!(
            (from, to),
            (Phase::Pending, Phase::Unknown | Phase::Refused)
                | (Phase::Unknown, Phase::Completed | Phase::Refused)
        ))?;
        record.status = to;
        record.digest = digest;
        let updated = record.clone();
        self.save()?;
        Ok(updated)
    }
}

pub(crate) async fn list(state: &AppState, request: Request) -> Result<Page> {
    let desk = &state.plugin_setup;
    #[cfg(mobile)]
    require(desk.watching.get() == Some(&true))?;
    let (host, environment, session, link) = owner(state)?;
    let generation = state.paired_links().generation();
    let id = token();
    let worker = state
        .paired_links()
        .setup_opening(
            environment,
            request.session_id,
            &request.opening,
            host.grant_id,
            &PairingId::of(&host),
        )
        .ok_or_else(refused)?;
    let scope = Scope {
        worker,
        host,
        environment,
        link,
        generation,
        request,
    };
    let clock = state.device()?.pairing().clock.clone();
    let weak = Arc::downgrade(&desk.visit);
    let expiry = id.clone();
    let timer = tokio::spawn(async move {
        tokio::time::sleep(LIFE).await;
        if let Some(visit) = weak.upgrade() {
            let old = visit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take_if(|v| v.id == expiry);
            drop(old);
        }
    });
    let old = desk.lock().replace(Visit {
        id: id.clone(),
        expiry: timer.abort_handle(),
        born: Stamp::read(&*clock),
        clock: clock.clone(),
        deadline: tokio::time::Instant::now() + LIFE,
        scope: scope.clone(),
        available: Vec::new(),
        waiting: None,
    });
    drop(old);
    let mut book = Book::open(state, &scope)?;
    let unresolved = book
        .journal
        .records
        .iter_mut()
        .rev()
        .filter(|r| r.here(&scope) && r.status == Phase::Unknown)
        .collect::<Vec<_>>();
    let changed = desk
        .reconcile(unresolved, |spend| {
            desk.current(&id)?;
            scope.live(state)?;
            Ok(Attempt::receipt(&session, spend))
        })
        .await?;
    if changed {
        book.save()?;
    }
    // A visible challenge delays the offer. Only the host can exclude hidden challenges.
    scope.live(state)?;
    let outstanding: OwnerConfirmationPendingResult = session
        .read(
            Method::OwnerConfirmationPending,
            &OwnerConfirmationPendingParams { setup: true },
        )
        .await
        .map_err(|_| refused())?;
    let facts = scope.read(state).await?;
    let mut rows = Vec::new();
    let mut available = Vec::new();
    for offer in offers(&facts, &scope.host, environment) {
        let next = Attempt::new(&scope.host, &offer, Stamp::read(&*clock))?;
        if !book.journal.records.iter().any(|old| old.blocks(&next)) {
            let challenge = outstanding
                .pending
                .iter()
                .find_map(|entry| match &entry.display {
                    ConfirmationDisplay::PluginSetup(plan)
                        if plan.params.environment_id == environment
                            && plan.params.plugin_id == next.plugin =>
                    {
                        Some(plan.params.action_id)
                    }
                    _ => None,
                });
            let live = challenge.is_some();
            let mut history = book
                .journal
                .records
                .iter()
                .rev()
                .filter(|r| r.same_key(&next) && r.status != Phase::Pending);
            let latest = history.next();
            let unresolved =
                latest.is_some_and(|r| r.status == Phase::Unknown && Some(r.spend) == challenge);
            let reference = (!live).then(token);
            rows.push(Row {
                attempt: if live { None } else { Some(next.handle()?) },
                previous_attempt: latest.map(Attempt::handle).transpose()?,
                previous: latest.and_then(Attempt::previous),
                earlier_unknown: history.any(|r| r.status == Phase::Unknown)
                    || (!unresolved && latest.is_some_and(|r| r.status == Phase::Unknown)),
                plugin_id: next.plugin,
                label: offer.label.clone(),
                status: if unresolved {
                    Status::Unknown
                } else if live {
                    Status::Pending
                } else {
                    Status::Available
                },
                reference: reference.clone(),
            });
            if let Some(reference) = reference {
                available.push((reference, offer));
            }
        }
    }
    for record in book.journal.records.iter().rev().filter(|r| r.here(&scope)) {
        if rows.iter().any(|row| row.plugin_id == record.plugin)
            || (record.status == Phase::Pending && !record.born.live(Stamp::read(&*clock)))
        {
            continue;
        }
        let Some(package) = unique(&facts, &record.plugin) else {
            continue;
        };
        if !is_plain_text(&package.label) {
            continue;
        }
        let mut status = Status::from(record.status);
        if status == Status::Completed
            && matches!(
                package.admission.as_ref(),
                Some(AgentAdmission::LeftOut { .. })
            )
        {
            status = Status::Excluded;
        }
        rows.push(Row {
            attempt: None,
            previous_attempt: Some(record.handle()?),
            previous: record.previous(),
            earlier_unknown: book.journal.records.iter().any(|other| {
                other.same_key(record)
                    && other.spend != record.spend
                    && other.status == Phase::Unknown
            }),
            plugin_id: record.plugin.clone(),
            label: package.label.clone(),
            status,
            reference: None,
        });
    }
    desk.with(|visit| {
        require(visit.id == id)?;
        visit.available = available;
        Ok(())
    })?;
    Ok(Page {
        visit: id,
        host_device_id: scope.host.host_device_id,
        environment_id: environment,
        rows,
        not_found: not_found(&facts),
    })
}

async fn pending(
    session: &Session,
    host: &PairedHost,
    offer: &Offer,
    request: &OwnerConfirmationRequest,
    answered: bool,
) -> Result<Listed> {
    let all: OwnerConfirmationPendingResult = session
        .read(
            Method::OwnerConfirmationPending,
            &OwnerConfirmationPendingParams { setup: true },
        )
        .await
        .map_err(|_| refused())?;
    exact_pending(
        &all,
        host,
        offer,
        request,
        answered,
        session.transport().host_states_placement_reading(),
    )
}

fn exact_pending(
    all: &OwnerConfirmationPendingResult,
    host: &PairedHost,
    offer: &Offer,
    request: &OwnerConfirmationRequest,
    answered: bool,
    placement: bool,
) -> Result<Listed> {
    let mut matching = all
        .pending
        .iter()
        .filter(|p| p.request.confirmation_id == request.confirmation_id);
    let current = matching.next().ok_or_else(refused)?;
    require(
        matching.next().is_none()
            && current.request == *request
            && current.answered == answered
            && request.expires_at_ms.get() > now(),
    )?;
    let subject = check(current, host).map_err(|_| refused())?;
    require(matches!(&subject, Subject::PluginSetup(plan) if plan.params == offer.params))?;
    Ok(Listed {
        request: request.clone(),
        subject: Ok(subject),
        answered,
        host_states_placement_reading: placement,
    })
}

enum Dispatch {
    Answer(Settled),
    NotSent,
    Refused,
    Unknown,
}

async fn dispatch(
    state: &AppState,
    scope: &Scope,
    visit: &str,
    session: &Session,
    composed: &ComposedMutation,
    expires: Option<u64>,
) -> Dispatch {
    let desk = &state.plugin_setup;
    let Ok(deadline) = desk.with(|v| {
        require(v.id == visit)?;
        Ok(v.deadline)
    }) else {
        return Dispatch::NotSent;
    };
    let Ok(current) = scope.guard(state) else {
        return Dispatch::NotSent;
    };
    let wanted = || current() && desk.permits(visit, expires);
    let answer = match session.send_whole_before(composed, deadline, &wanted).await {
        Ok(wait) => wait.await,
        Err(ClientError::SubmissionUncertain { .. }) => {
            session.settle(composed.request().action_id).await;
            return Dispatch::Unknown;
        }
        Err(_) => return Dispatch::NotSent,
    };
    session.settle(composed.request().action_id).await;
    match Reply::of(&answer) {
        Reply::Refused(RetryCategory::NoRetry | RetryCategory::ConfigurationChange) => {
            Dispatch::Refused
        }
        Reply::Result => answer.map_or(Dispatch::Unknown, Dispatch::Answer),
        _ => Dispatch::Unknown,
    }
}

pub(crate) async fn ask(state: &AppState, reference: &str) -> Result<OwnerView> {
    let desk = &state.plugin_setup;
    let (id, scope, offer) = desk.with(|visit| {
        let selected = visit
            .available
            .iter()
            .find(|(row, _)| row == reference)
            .ok_or_else(refused)?
            .1
            .clone();
        visit.available.clear();
        Ok((visit.id.clone(), visit.scope.clone(), selected))
    })?;
    let owner = state.owner()?;
    let session = scope.verify(state, &offer).await?;
    let mut record = Attempt::new(
        &scope.host,
        &offer,
        Stamp::read(&*state.device()?.pairing().clock),
    )?;
    require(record.ask != record.spend)?;
    let request = OwnerConfirmationRequestParams {
        subject: ConfirmationSubject::PluginSetup(Box::new(offer.params.clone())),
    };
    let composed = session
        .compose(
            Method::OwnerConfirmationRequest,
            record.ask,
            crate::target::Subject::default().target(scope.environment)?,
            Some(scope.host.grant_id),
            &NoPreconditions {},
            &request,
            MUTATION_TTL,
        )
        .await
        .map_err(|_| refused())?;
    desk.current(&id)?;
    let mut book = Book::open(state, &scope)?;
    record.digest = kr_protocol::digest::mutation_digest(
        composed.request(),
        &kr_transport::listener::device_principal(&scope.host.device_id),
    )
    .map_err(|_| refused())?;
    scope.live(state)?;
    book.begin(&record)?;
    let challenge: OwnerConfirmationRequestResult =
        match dispatch(state, &scope, &id, &session, &composed, None).await {
            Dispatch::NotSent | Dispatch::Refused => {
                book.discard(&record)?;
                return Err(refused());
            }
            Dispatch::Answer(answer) => answer.to_typed().map_err(|_| refused())?,
            Dispatch::Unknown => return Err(refused()),
        };
    require(!challenge.initial_bootstrap)?;
    let reservation = Reservation {
        path: desk
            .root
            .get()
            .ok_or_else(refused)?
            .join(scope.environment.to_string()),
        environment: scope.environment,
        spend: record.spend,
        #[cfg(feature = "testing")]
        released: None,
    };
    let listed = pending(&session, &scope.host, &offer, &challenge.request, false).await?;
    let review = format!("setup:{}", token());
    let view = owner.setup_view(&scope.host, &review, &listed);
    require(view.requests.first().is_some_and(|r| r.checkable))?;
    scope.live(state)?;
    desk.with(|visit| {
        require(visit.id == id)?;
        visit.waiting = Some(Waiting {
            offer,
            row: reference.to_owned(),
            review,
            listed,
            confirmed: false,
            _reservation: reservation,
        });
        Ok(view)
    })
}

pub(crate) async fn review(state: &AppState, reference: &str) -> Result<ReviewOutcome> {
    let desk = &state.plugin_setup;
    let (id, scope, mut waiting) = desk.with(|visit| {
        let waiting = visit
            .waiting
            .take_if(|w| w.review == reference && !w.confirmed)
            .ok_or_else(refused)?;
        Ok((visit.id.clone(), visit.scope.clone(), waiting))
    })?;
    let current = scope.guard(state)?;
    let outcome = state
        .owner()?
        .review_listed(
            scope.host.host_device_id,
            &waiting.listed,
            Some(&scope.host),
            || current() && desk.permits(&id, Some(waiting.listed.request.expires_at_ms.get())),
        )
        .await?;
    if outcome == ReviewOutcome::Confirmed {
        scope.live(state)?;
        require(waiting.listed.request.expires_at_ms.get() > now())?;
        waiting.confirmed = true;
        desk.with(|visit| {
            require(visit.id == id)?;
            visit.waiting = Some(waiting);
            Ok(())
        })?;
    }
    Ok(outcome)
}

fn same_review(current: &Listed, shown: &Listed) -> bool {
    current.subject == shown.subject
        && current.host_states_placement_reading == shown.host_states_placement_reading
}

pub(crate) async fn finish(state: &AppState, reference: &str) -> Result<Finish> {
    let desk = &state.plugin_setup;
    let (id, scope, waiting) = desk.with(|visit| {
        let waiting = visit
            .waiting
            .take_if(|w| w.row == reference && w.confirmed)
            .ok_or_else(refused)?;
        Ok((visit.id.clone(), visit.scope.clone(), waiting))
    })?;
    let prepare = async {
        let session = scope.verify(state, &waiting.offer).await?;
        let challenge = &waiting.listed.request;
        let current = pending(&session, &scope.host, &waiting.offer, challenge, true).await?;
        require(same_review(&current, &waiting.listed))?;
        let params = &waiting.offer.params;
        let composed = session
            .compose(
                Method::PluginSetup,
                params.action_id,
                crate::target::Subject::default().target(scope.environment)?,
                Some(scope.host.grant_id),
                &NoPreconditions {},
                params,
                MUTATION_TTL,
            )
            .await
            .map_err(|_| refused())?;
        let mut book = Book::open(state, &scope)?;
        scope.live(state)?;
        desk.current(&id)?;
        let digest = kr_protocol::digest::mutation_digest(
            composed.request(),
            &kr_transport::listener::device_principal(&scope.host.device_id),
        )
        .map_err(|_| refused())?;
        require(challenge.expires_at_ms.get() > now())?;
        let Ok(Subject::PluginSetup(plan)) = &current.subject else {
            return Err(refused());
        };
        let decisions = setup_decisions(plan).ok_or_else(refused)?;
        let pending = book
            .journal
            .records
            .iter_mut()
            .find(|r| r.spend == params.action_id && r.here(&scope))
            .ok_or_else(refused)?;
        pending.decisions = Some(hash(&decisions)?);
        pending.born = Stamp::read(&*state.device()?.pairing().clock);
        let record = book.change(params.action_id, Phase::Pending, Phase::Unknown, digest)?;
        Ok((
            session,
            composed,
            book,
            record,
            challenge.expires_at_ms.get(),
        ))
    };
    let Ok((session, composed, book, record, expires)) = prepare.await else {
        return Ok(Finish::NotSent);
    };
    let status = match dispatch(state, &scope, &id, &session, &composed, Some(expires)).await {
        Dispatch::Answer(Settled::Result(value)) => value
            .to_typed::<PluginInstallResult>()
            .ok()
            .and_then(|result| record.result(&result).ok())
            .unwrap_or(Phase::Unknown),
        Dispatch::NotSent => {
            book.discard(&record)?;
            return Ok(Finish::NotSent);
        }
        Dispatch::Refused => Phase::Refused,
        _ => Phase::Unknown,
    };
    if status != Phase::Unknown {
        book.close(&record, status)?;
    }
    Ok(match status {
        Phase::Completed => Finish::Completed,
        Phase::Refused => Finish::Refused,
        _ => Finish::Unknown,
    })
}

impl std::fmt::Debug for Desk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Setup")
    }
}

#[cfg(test)]
mod tests;
