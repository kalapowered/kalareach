//! A visit can request one challenge and spend its own local answer once.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use kr_client::attempt::AttemptStore;
use kr_client::pairing::owner::{Listed, ReviewOutcome, Subject, check, is_plain_text};
use kr_client::pairing::paired::PairedHost;
use kr_client::session::Session;
use kr_client::{ClientError, Settled};
use kr_protocol::agent_programs::{
    AgentAdmission, AgentProgram, HostAgentProgramsListParams, HostAgentProgramsListResult,
    ProgramLookup, SetupPrior,
};
use kr_protocol::catalogue::{PluginInstallResult, PluginSetupParams};
use kr_protocol::confirmation::{
    ConfirmationSubject, OwnerConfirmationPendingParams, OwnerConfirmationPendingResult,
    OwnerConfirmationRequestParams, OwnerConfirmationRequestResult,
};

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
}
#[derive(Serialize)]
struct Row {
    plugin_id: PluginId,
    label: String,
    status: Status,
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

#[derive(Default)]
pub(crate) struct Desk {
    root: OnceLock<PathBuf>,
    visit: Arc<Mutex<Option<Visit>>>,
}

struct Visit {
    id: String,
    expiry: tokio::task::AbortHandle,
    born: Instant,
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
}
impl Desk {
    pub(crate) fn keep_under(&self, data: &Path) {
        let _ = self.root.set(crate::sharing::kept_in(data));
    }
    fn lock(&self) -> MutexGuard<'_, Option<Visit>> {
        self.visit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub(crate) fn clear(&self) {
        *self.lock() = None;
    }
    pub(crate) fn cancel(&self, request: Cancel) {
        self.lock().take_if(|v| v.id == request.visit);
    }
    fn with<T>(&self, work: impl FnOnce(&mut Visit) -> Result<T>) -> Result<T> {
        let mut held = self.lock();
        held.take_if(|v| v.born.elapsed() >= LIFE);
        work(held.as_mut().ok_or_else(refused)?)
    }
    fn current(&self, id: &str) -> Result<()> {
        self.with(|v| require(v.id == id))
    }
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
        && current.contains(host)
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
                &state.device()?.owner_hosts(),
            ),
    )?;
    Ok(((**host).clone(), environment, session, link))
}
impl Scope {
    fn live(&self, state: &AppState) -> Result<Arc<Session>> {
        let (host, environment, session, link) = owner(state)?;
        require(
            host == self.host
                && environment == self.environment
                && link == self.link
                && state.paired_links().generation() == self.generation,
        )?;
        let worker = state
            .paired_links()
            .setup_opening(
                self.request.session_id,
                &self.request.opening,
                self.host.grant_id,
            )
            .ok_or_else(refused)?;
        require(worker.ptr_eq(&self.worker))?;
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

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Attempt {
    host: DeviceId,
    environment: EnvironmentId,
    device: DeviceId,
    plugin: PluginId,
    release: [u8; 32],
    offer: [u8; 32],
    ask: ActionId,
    spend: ActionId,
    digest: Digest256,
    until: u64,
    status: Status,
}
fn hash(value: &impl Serialize) -> Result<[u8; 32]> {
    let bytes = kr_cbor::to_canonical_vec(value).map_err(|_| refused())?;
    Ok(Sha256::digest(bytes).into())
}
fn release(catalogue: &str, version: &str, digest: &str) -> Result<[u8; 32]> {
    hash(&(catalogue, version, digest))
}
impl Attempt {
    fn new(host: &PairedHost, offer: &Offer) -> Result<Self> {
        let p = &offer.params;
        Ok(Self {
            host: host.host_device_id,
            environment: p.environment_id,
            device: p.device_id,
            plugin: p.plugin_id.clone(),
            release: release(&p.catalogue_id, &p.version, &p.package_digest)?,
            offer: hash(&(&p.grant, p.prior, &p.grant_id, &offer.command))?,
            ask: action(),
            spend: p.action_id,
            digest: Digest256::from_bytes([0; 32]),
            until: now().saturating_add(120_000),
            status: Status::Pending,
        })
    }
    fn here(&self, scope: &Scope) -> bool {
        self.host == scope.host.host_device_id && self.environment == scope.environment
    }
    fn blocks(&self, next: &Self) -> bool {
        self.plugin == next.plugin
            && self.host == next.host
            && self.environment == next.environment
            && match self.status {
                Status::Pending => self.until > now(),
                Status::Unknown => true,
                _ => self.release == next.release && self.offer == next.offer,
            }
    }
    fn result(&self, result: &PluginInstallResult) -> Result<Status> {
        let p = &result.plugin;
        require(
            p.environment_id == self.environment
                && p.plugin_id == self.plugin
                && p.enabled
                && !p.revoked
                && release(&p.catalogue_id, &p.version, &p.package_digest)? == self.release,
        )?;
        Ok(Status::Completed)
    }
    async fn reconcile(&mut self, session: &Session) {
        let asking = self.status == Status::Pending;
        if asking && self.until <= now() {
            return;
        }
        if !asking && self.status != Status::Unknown {
            return;
        }
        let (action_id, method) = if asking {
            (self.ask, Method::OwnerConfirmationRequest)
        } else {
            (self.spend, Method::PluginSetup)
        };
        let Ok(answer) = session
            .read::<_, ActionReadResult>(
                Method::ActionRead,
                &ActionReadParams {
                    action_id,
                    session_id: None,
                },
            )
            .await
        else {
            return;
        };
        self.apply(&answer, action_id, method);
    }
    fn apply(&mut self, answer: &ActionReadResult, action_id: ActionId, method: Method) {
        let receipt = &answer.receipt;
        if receipt.action_id != action_id
            || receipt.method.method() != Some(method)
            || receipt.method_version != method.entry().version
            || receipt.payload_digest != self.digest
            || receipt.actor_id != kr_transport::listener::device_principal(&self.device)
        {
            return;
        }
        match receipt.state {
            ReceiptState::Rejected | ReceiptState::Refused => self.status = Status::Refused,
            ReceiptState::Applied if self.status == Status::Unknown => {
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
}
struct Book {
    store: AttemptStore,
    bytes: Vec<u8>,
    journal: Journal,
}
impl Book {
    fn open(state: &AppState, scope: &Scope) -> Result<Self> {
        let root = state.plugin_setup.root.get().ok_or_else(refused)?;
        let store =
            AttemptStore::open(root.join(scope.environment.to_string())).map_err(|_| refused())?;
        Self::load(store)
    }
    fn load(store: AttemptStore) -> Result<Self> {
        let bytes = store.setup_journal(None).map_err(|_| refused())?;
        let journal: Journal = if bytes.is_empty() {
            Journal {
                version: 1,
                records: Vec::new(),
            }
        } else {
            kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
                .map_err(|_| refused())?
        };
        require(journal.version == 1 && journal.records.len() <= LIMIT)?;
        Ok(Self {
            store,
            bytes,
            journal,
        })
    }
    fn save(&mut self) -> Result<()> {
        require(self.journal.records.len() <= LIMIT)?;
        let bytes = kr_cbor::to_canonical_vec(&self.journal).map_err(|_| refused())?;
        let back: Journal = kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT)
            .map_err(|_| refused())?;
        require(back.records == self.journal.records && back.version == 1)?;
        self.store
            .setup_journal(Some((&self.bytes, &bytes)))
            .map_err(|_| refused())?;
        self.bytes = bytes;
        Ok(())
    }
    fn begin(&mut self, attempt: &Attempt) -> Result<()> {
        require(!self.journal.records.iter().any(|old| old.blocks(attempt)))?;
        self.journal
            .records
            .retain(|old| old.host != attempt.host || old.plugin != attempt.plugin);
        self.journal.records.push(attempt.clone());
        self.save()
    }
    fn change(
        &mut self,
        id: ActionId,
        from: Status,
        to: Status,
        digest: Digest256,
    ) -> Result<Attempt> {
        let record = self
            .journal
            .records
            .iter_mut()
            .find(|r| r.spend == id && r.status == from)
            .ok_or_else(refused)?;
        require(from != Status::Pending || record.until > now())?;
        record.status = to;
        record.digest = digest;
        let updated = record.clone();
        self.save()?;
        Ok(updated)
    }
}

pub(crate) async fn list(state: &AppState, request: Request) -> Result<Page> {
    let desk = &state.plugin_setup;
    let (host, environment, session, link) = owner(state)?;
    let generation = state.paired_links().generation();
    let id = token();
    let worker = state
        .paired_links()
        .setup_opening(request.session_id, &request.opening, host.grant_id)
        .ok_or_else(refused)?;
    let scope = Scope {
        worker,
        host,
        environment,
        link,
        generation,
        request,
    };
    let weak = Arc::downgrade(&desk.visit);
    let expiry = id.clone();
    let timer = tokio::spawn(async move {
        tokio::time::sleep(LIFE).await;
        if let Some(visit) = weak.upgrade() {
            visit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take_if(|v| v.id == expiry);
        }
    });
    *desk.lock() = Some(Visit {
        id: id.clone(),
        expiry: timer.abort_handle(),
        born: Instant::now(),
        scope: scope.clone(),
        available: Vec::new(),
        waiting: None,
    });
    let mut book = Book::open(state, &scope)?;
    let mut changed = false;
    for record in &mut book.journal.records {
        if record.here(&scope) && record.device == scope.host.device_id {
            let was = record.status;
            desk.current(&id)?;
            scope.live(state)?;
            record.reconcile(&session).await;
            changed |= was != record.status;
        }
    }
    if changed {
        book.save()?;
    }
    let facts = scope.read(state).await?;
    let mut rows = Vec::new();
    let mut available = Vec::new();
    for offer in offers(&facts, &scope.host, environment) {
        let next = Attempt::new(&scope.host, &offer)?;
        if !book.journal.records.iter().any(|old| old.blocks(&next)) {
            let reference = token();
            rows.push(Row {
                plugin_id: next.plugin,
                label: offer.label.clone(),
                status: Status::Available,
                reference: Some(reference.clone()),
            });
            available.push((reference, offer));
        }
    }
    for record in book.journal.records.iter().filter(|r| r.here(&scope)) {
        if rows.iter().any(|row| row.plugin_id == record.plugin)
            || (record.status == Status::Pending && record.until <= now())
        {
            continue;
        }
        let Some(package) = unique(&facts, &record.plugin) else {
            continue;
        };
        if !is_plain_text(&package.label) {
            continue;
        }
        let mut status = record.status;
        if status == Status::Completed {
            if !package.installed
                || !package.enabled
                || package
                    .build_catalogue_id
                    .as_ref()
                    .zip(package.build_version.as_ref())
                    .zip(package.build_package_digest.as_ref())
                    .and_then(|((catalogue, version), digest)| {
                        release(catalogue, version, digest).ok()
                    })
                    != Some(record.release)
            {
                continue;
            }
            if matches!(
                package.admission.as_ref(),
                Some(AgentAdmission::LeftOut { .. })
            ) {
                status = Status::Excluded;
            }
        }
        rows.push(Row {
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
    let mut record = Attempt::new(&scope.host, &offer)?;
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
    book.begin(&record)?;
    scope.live(state)?;
    desk.current(&id)?;
    let answer = session.send(&composed).await;
    session.settle(record.ask).await;
    if matches!(&answer,Err(ClientError::Host(error) | ClientError::Refused { error, .. }) if kr_client::error::is_definite(error.code))
    {
        book.change(
            record.spend,
            Status::Pending,
            Status::Refused,
            record.digest,
        )?;
        return Err(refused());
    }
    let challenge: OwnerConfirmationRequestResult = answer
        .map_err(|_| refused())?
        .to_typed()
        .map_err(|_| refused())?;
    require(!challenge.initial_bootstrap)?;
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
    scope.live(state)?;
    let outcome = state
        .owner()?
        .review_listed(
            scope.host.host_device_id,
            &waiting.listed,
            Some(&scope.host),
            || desk.current(&id).is_ok() && scope.live(state).is_ok(),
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

pub(crate) async fn finish(state: &AppState, reference: &str) -> Result<Status> {
    let desk = &state.plugin_setup;
    let (id, scope, waiting) = desk.with(|visit| {
        let waiting = visit
            .waiting
            .take_if(|w| w.row == reference && w.confirmed)
            .ok_or_else(refused)?;
        Ok((visit.id.clone(), visit.scope.clone(), waiting))
    })?;
    let session = scope.verify(state, &waiting.offer).await?;
    let challenge = &waiting.listed.request;
    let current = pending(&session, &scope.host, &waiting.offer, challenge, true).await?;
    require(
        current.subject == waiting.listed.subject
            && current.host_states_placement_reading
                == waiting.listed.host_states_placement_reading,
    )?;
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
    let record = book.change(params.action_id, Status::Pending, Status::Unknown, digest)?;
    scope.live(state)?;
    desk.current(&id)?;
    require(challenge.expires_at_ms.get() > now())?;
    let answer = session.send(&composed).await;
    session.settle(params.action_id).await;
    let status = match answer {
        Ok(Settled::Result(value)) => value
            .to_typed::<PluginInstallResult>()
            .ok()
            .and_then(|result| record.result(&result).ok())
            .unwrap_or(Status::Unknown),
        Err(ClientError::Host(error) | ClientError::Refused { error, .. })
            if kr_client::error::is_definite(error.code) =>
        {
            Status::Refused
        }
        _ => Status::Unknown,
    };
    if status != Status::Unknown {
        book.change(params.action_id, Status::Unknown, status, digest)?;
    }
    Ok(status)
}

impl std::fmt::Debug for Desk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Setup")
    }
}

#[cfg(test)]
mod tests;
