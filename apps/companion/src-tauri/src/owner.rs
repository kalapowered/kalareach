//! This computer as an owner device: the confirmations its hosts ask for, found and answered.
//!
//! A host this computer owns asks its owner devices to confirm sensitive actions: issuing an
//! invitation, adding a device, and the others section 10 lists. No event announces a challenge,
//! so the watcher keeps an authorised session to each owned host, through the host's own network
//! configuration, and reads `owner.confirmation.pending` at each visit, [`Rates::visit_every`]
//! apart. The page is sent descriptions ([`OwnerView`]) with an opaque reference each; it never
//! receives a challenge, a proof or a key. A review runs in native code: kr-client checks what the
//! challenge shows against what it would authorise, the platform's ceremony asks the person, and
//! only then does native code sign and complete it.
//!
//! No host holds up another. Each visit, from connecting to the answer, ends within
//! [`VISIT_WITHIN`], so a host that takes the connection and answers nothing is out of contact for
//! that cycle and nothing more; and the record of open sessions is never locked across a wait on
//! the network. Every host is reached through the device's one endpoint, so a review, a visit and
//! the host in use's own connection do not wait for one another or close one another's
//! connections, whatever relays their hosts share.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use kr_client::pairing::checkpoint::{
    Acquisition, Answer, PairingId, Settled, SnapshotCause, Unsettled, read_checkpoint,
};
use kr_client::pairing::link::LinkError;
use kr_client::pairing::owner::{
    CannotCheck, Ceremony, CeremonyKind, FIELD_CHARS, Listed, OwnerConfirmations, ReviewOutcome,
    STATEMENT_CHARS, SessionChannel, Subject, describe_rights, is_plain_text,
    policy_key_identifier, reason, shown, shown_host, shows_value, utc_second,
};
use kr_client::pairing::paired::PairedHost;
use kr_client::session::Session;
use kr_protocol::confirmation::{
    CatalogueTrustPlan, PluginInstallPlan, install_notices, split_install_statement,
};
use kr_protocol::grant::SessionSelector;
use kr_protocol::ids::{ConfirmationId, DeviceId};
use kr_protocol::pairing::{OwnerConfirmationRequest, SensitiveAction, group_verification_value};
use serde::{Deserialize, Serialize};

use crate::acquisition::{Rates, ReadFailure, Schedule, Steps, attempt};
use crate::connection::Unopened;
use crate::device::hosts::UNNAMED_HOST;
use crate::device::{Contact, Device};
use crate::error::{CommandError, Result};

/// The most characters of a host's name the page shows, as the dialog's line shows it first.
const HOST_NAME_CHARS: usize = 40;

/// How long one visit to an owned host may take, from connecting to its answer. A host that has
/// not answered by then is out of contact until the next cycle.
pub const VISIT_WITHIN: Duration = Duration::from_secs(10);

/// What the page is shown of the confirmations this computer's hosts ask for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OwnerView {
    /// The ceremony this computer offers, which names the confirm button.
    pub ceremony: CeremonyKind,
    /// The requests, oldest first.
    pub requests: Vec<RequestView>,
    /// False until the watcher finishes a cycle for the latest set of owner pairings,
    /// or when it cannot read the list. Keep showing any requests already known.
    pub hosts_known: bool,
}

/// One request, as the page lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RequestView {
    /// The opaque reference a review names it by. It is not the challenge's identifier.
    pub reference: String,
    /// The name of the host that asks.
    pub host_name: String,
    /// What it would do, in a few words.
    pub title: String,
    /// Everything it would authorise, in one line, as the platform's dialog shows it, less the
    /// value, which has a place of its own.
    pub detail: Option<String>,
    /// The value both devices show, grouped, for a device being added.
    pub value: Option<String>,
    /// What the request names beyond the sentence, one fact to a line, exactly as the host
    /// described it and as the confirmation covers it.
    pub facts: Vec<Fact>,
    /// What this host says in its own words about what the request would grant: the notice for
    /// each capability it describes (code outside the plugin sandbox, a command that starts
    /// differently).
    pub notice: Option<String>,
    /// What the publisher says in its own words about what the release does. The page quotes it
    /// apart from the host's own words, so it is never read as the host's.
    pub statement: Option<String>,
    /// What this host reads of where the release's bridge is placed, exactly, where the release
    /// declares a placement and the host says that it writes that reading. The page captions it as
    /// the host's. Where the host does not say so, the text stays in the publisher's statement.
    pub placement: Option<String>,
    /// What this host reads of the release's command integration, exactly, where the request
    /// would grant one. The page captions it as the host's, apart from the publisher's words.
    pub reading: Option<String>,
    /// When the host stops accepting an answer.
    pub expires_at_ms: u64,
    /// False when it cannot be checked, so it cannot be confirmed here.
    pub checkable: bool,
}

/// One fact a request names: what it is, and its exact value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Fact {
    /// What the value is, in a few words.
    pub label: String,
    /// The value, as the confirmation covers it.
    pub value: String,
    /// True for a value read character by character, an address, a hash or a list of identifiers,
    /// which the page sets in a monospace face and breaks anywhere; false for words.
    pub code: bool,
}

/// What the page sends to review one request: its reference, and nothing else.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRequest {
    /// The reference the request was listed with.
    pub reference: String,
}

/// One request this computer is showing.
struct Entry {
    reference: String,
    host: DeviceId,
    view: RequestView,
    listed: Listed,
}

/// This computer's owner confirmations.
pub struct Owner {
    device: Arc<Device>,
    ceremony: Arc<dyn Ceremony>,
    rates: Rates,
    /// The open session to each owned host. It is looked up and changed under its lock, which is
    /// never held across a wait on the network.
    sessions: Sessions<OwnerConfirmations>,
    /// What asks an owned host for its backup checkpoint.
    acquirer: Acquirer,
    entries: Mutex<Vec<Entry>>,
    /// The reference each challenge is shown by, with when it expires, kept for the challenge's
    /// whole life: a request that leaves the list while its host is out of contact comes back
    /// under the same reference, so what the page did with it, such as setting it aside, holds.
    references: Mutex<BTreeMap<ConfirmationId, Shown>>,
    /// The ceremony the page was last told of, so a ceremony the phone starts to offer (or stops
    /// offering) reaches the page at the next visit, not only when a request comes or goes.
    told: Mutex<CeremonyKind>,
    /// Whether the watcher finished the visits and prune for the current membership.
    hosts_read: AtomicBool,
    /// Whether a review is under way. The person answers one request at a time: what they do at
    /// the platform's prompt belongs to the request that prompt names, and a second review that
    /// asked while the first is open could be given the first one's answer.
    reviewing: AtomicBool,
    changed: Box<dyn Fn() + Send + Sync>,
}

/// The review under way, ended when it is dropped, however the review ends.
struct Reviewing<'a>(&'a AtomicBool);

impl Drop for Reviewing<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl std::fmt::Debug for Owner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Owner")
            .field("ceremony", &self.ceremony.kind())
            .field("requests", &lock(&self.entries).len())
            .finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Owner {
    /// The confirmations of `device`'s owned hosts, answered through `ceremony`, with the visits
    /// and the asks for a checkpoint paced by `rates`. `changed` is called whenever the list the
    /// page shows changes.
    #[must_use]
    pub fn with_rates(
        device: Arc<Device>,
        ceremony: Arc<dyn Ceremony>,
        rates: Rates,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Self> {
        let told = Mutex::new(ceremony.kind());
        let acquirer = Acquirer {
            device: Arc::clone(&device),
            schedule: Schedule::new(rates),
        };
        Arc::new(Self {
            device,
            ceremony,
            rates,
            sessions: Sessions::new(),
            acquirer,
            entries: Mutex::new(Vec::new()),
            references: Mutex::new(BTreeMap::new()),
            told,
            hosts_read: AtomicBool::new(false),
            reviewing: AtomicBool::new(false),
            changed: Box::new(changed),
        })
    }

    /// Starts watching the owned hosts.
    pub fn start(self: &Arc<Self>) {
        let owner = Arc::downgrade(self);
        let every = self.rates.visit_every;
        tauri::async_runtime::spawn(async move {
            let mut visited = BTreeSet::new();
            loop {
                match owner.upgrade() {
                    Some(owner) => owner.cycle(&mut visited).await,
                    None => return,
                }
                tokio::time::sleep(every).await;
            }
        });
    }

    /// What the page is shown.
    #[must_use]
    pub fn view(&self) -> OwnerView {
        OwnerView {
            ceremony: self.ceremony.kind(),
            requests: lock(&self.entries)
                .iter()
                .map(|entry| entry.view.clone())
                .collect(),
            hosts_known: self.hosts_read.load(Ordering::Acquire),
        }
    }

    /// Reviews the request `reference` names: checks it, asks the person through the platform's
    /// ceremony, and signs and completes it only when they confirm in time.
    ///
    /// # Errors
    ///
    /// Returns a refusal for a reference this computer is not showing and for a review that starts
    /// while another is under way (the person is asked nothing), and an unavailable answer when its
    /// host cannot be reached in time.
    pub async fn review(self: &Arc<Self>, reference: &str) -> Result<ReviewOutcome> {
        let (host_id, listed) = {
            let entries = lock(&self.entries);
            let entry = entries
                .iter()
                .find(|entry| entry.reference == reference)
                .ok_or_else(|| CommandError::refused("that request is not waiting here"))?;
            (entry.host, entry.listed.clone())
        };
        self.review_listed(host_id, &listed, None, || true).await
    }

    pub(crate) fn setup_view(
        &self,
        host: &PairedHost,
        reference: &str,
        listed: &Listed,
    ) -> OwnerView {
        let name = host.name.as_deref().unwrap_or(UNNAMED_HOST);
        OwnerView {
            ceremony: self.ceremony.kind(),
            hosts_known: self.hosts_read.load(Ordering::Acquire),
            requests: vec![describe(
                reference,
                name,
                listed,
                self.device.pairing().clock.wall_clock_ms(),
            )],
        }
    }

    pub(crate) async fn review_listed(
        &self,
        host_id: DeviceId,
        listed: &Listed,
        expected: Option<&PairedHost>,
        active: impl Fn() -> bool + Send + Sync,
    ) -> Result<ReviewOutcome> {
        if self
            .reviewing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(CommandError::refused(
                "another request is being confirmed; finish that one first",
            ));
        }
        let _reviewing = Reviewing(&self.reviewing);
        // A list that cannot be read is not a list without this host: the review is refused with the
        // read's failure, and says nothing of whether the request is waiting.
        let host = self
            .device
            .paired_hosts()?
            .into_iter()
            .filter(PairedHost::is_owner)
            .find(|owned| {
                owned.host_device_id == host_id
                    && expected
                        .is_none_or(|paired| crate::plugin_setup::same_authority(paired, owned))
            })
            .ok_or_else(|| CommandError::refused("that request is not waiting here"))?;
        // A session that answers now, and the challenge as the host holds it now: one the host
        // no longer holds open cannot be confirmed any more.
        let (confirmations, holding) = self.reach(&host).await.map_err(Missed::into_error)?;
        let outcome = match held_now(&holding, listed) {
            Held::Unchanged(current) => {
                confirmations
                    .review_while(current, &*self.ceremony, active)
                    .await
            }
            Held::Changed => ReviewOutcome::CannotCheck,
            Held::Gone => ReviewOutcome::Expired,
        };
        // The ceremony can last until its challenge expires, and the person may have forgotten the
        // host and paired it again meanwhile: the closing visit is made for the record as it stands
        // now, and not at all for a host that is no longer an owner host, nor when the list cannot
        // be read: the next cycle makes the visit.
        if let Ok(listed) = self.device.paired_hosts()
            && let Some(host) = listed
                .into_iter()
                .filter(PairedHost::is_owner)
                .find(|owned| owned.host_device_id == host_id)
        {
            self.refresh(&host).await;
        }
        Ok(outcome)
    }

    /// Asks every owned host once what it wants confirmed, one after another.
    async fn cycle(&self, visited: &mut BTreeSet<PairingId>) {
        // The mark comes before the list: a review that refreshes a host while this cycle visits can
        // make the schedule of a pairing that this list does not hold, and the prune below must
        // leave that schedule alone. A mark taken after the list, or after the visits, would not.
        let mark = self.acquirer.mark();
        let read = self.device.read_owner_hosts();
        let owned = read.as_deref().unwrap_or_default();
        let current: BTreeSet<PairingId> = owned.iter().map(PairingId::of).collect();
        // An empty inbox for the previous pairings says nothing about a new pairing.
        let incomplete = read.is_err() || current != *visited;
        if incomplete && self.hosts_read.swap(false, Ordering::AcqRel) {
            (self.changed)();
        }
        for host in owned {
            self.refresh(host).await;
        }
        let owns = |host: &DeviceId| owned.iter().any(|owned| owned.host_device_id == *host);
        if read.is_ok() {
            self.acquirer.prune(&current, mark);
            self.sessions.retain_current(&current);
        }
        // A challenge's reference outlives its host's visits until the challenge expires, and no
        // longer, whether or not any host is left to visit.
        let now = self.device.pairing().clock.wall_clock_ms();
        lock(&self.references).retain(|_, shown| shown.expires_at_ms > now);
        let before = lock(&self.entries).len();
        if read.is_ok() {
            lock(&self.entries).retain(|entry| owns(&entry.host));
            *visited = current;
        }
        let kind = self.ceremony.kind();
        let ceremony_changed = std::mem::replace(&mut *lock(&self.told), kind) != kind;
        let list_read_again = read.is_ok() && !self.hosts_read.swap(true, Ordering::AcqRel);
        if lock(&self.entries).len() != before || ceremony_changed || list_read_again {
            (self.changed)();
        }
    }

    /// Asks `host` what it wants confirmed, and shows its answer, or that it is out of contact.
    async fn refresh(&self, host: &PairedHost) {
        let (found, listed) = match self.visit(host).await {
            Ok(listed) => (Contact::In, listed),
            Err(Missed::OutOfContact) => (Contact::Out, Vec::new()),
            Err(Missed::Refused(words)) => (Contact::Refused(words), Vec::new()),
        };
        let in_contact = matches!(found, Contact::In);
        self.device.set_contact(host.host_device_id, found);
        self.show(host, listed);
        if in_contact {
            self.acquirer.ask(host);
        }
    }

    /// One visit to `host`: what it holds open, or why nothing was found.
    async fn visit(&self, host: &PairedHost) -> std::result::Result<Vec<Listed>, Missed> {
        self.reach(host).await.map(|(_, listed)| listed)
    }

    /// A session to `host` that answers now, and what the host holds open, found within
    /// [`VISIT_WITHIN`]: the open session is asked first, and one that no longer answers is let go
    /// for a fresh one.
    async fn reach(
        &self,
        host: &PairedHost,
    ) -> std::result::Result<(Arc<OwnerConfirmations>, Vec<Listed>), Missed> {
        let deadline = tokio::time::Instant::now() + VISIT_WITHIN;
        let pairing = PairingId::of(host);
        if let Some(open) = self.sessions.session(pairing) {
            match tokio::time::timeout_at(deadline, open.pending()).await {
                Ok(Ok(listed)) => return Ok((open, listed)),
                _ => self.sessions.forget(host.host_device_id, &open),
            }
        }
        let opened = tokio::time::timeout_at(deadline, self.open(host))
            .await
            .map_err(|_| Missed::OutOfContact)??;
        let listed = tokio::time::timeout_at(deadline, opened.pending())
            .await
            .map_err(|_| Missed::OutOfContact)?
            .map_err(|_| Missed::OutOfContact)?;
        self.sessions.keep(pairing, &opened);
        Ok((opened, listed))
    }

    /// A session to `host`, opened now: connected as the device this computer is there, through
    /// the host's own network configuration, and aimed at the host's environment.
    async fn open(
        &self,
        host: &PairedHost,
    ) -> std::result::Result<Arc<OwnerConfirmations>, Missed> {
        let pairing = self.device.pairing();
        let session = Arc::new(dial(&self.device, host).await?);
        let channel = SessionChannel::open(Arc::clone(&session))
            .await
            .map_err(|error| {
                // The host refused the connection because it cannot take another from this
                // computer for now: it is not out of contact, and the next visit asks again. Any
                // other refusal, of the connection or of the request, is out of contact as before.
                match Unopened::of_connection(&session, &error) {
                    Some(unopened @ Unopened::HostFull) => no_room(&unopened),
                    _ => Missed::OutOfContact,
                }
            })?;
        Ok(Arc::new(OwnerConfirmations::new(
            host.clone(),
            self.device.identity().keys.authorisation.clone(),
            Arc::new(channel),
            Arc::clone(&pairing.clock),
        )))
    }

    /// Replaces what is shown for `host` with `listed`, each request under its own reference.
    fn show(&self, host: &PairedHost, listed: Vec<Listed>) {
        let host_name = host.name.clone().unwrap_or_else(|| UNNAMED_HOST.to_owned());
        let now = self.device.pairing().clock.wall_clock_ms();
        let mut references = lock(&self.references);
        references.retain(|_, shown| shown.expires_at_ms > now);
        let mut entries = lock(&self.entries);
        let before: Vec<(String, RequestView)> = entries
            .iter()
            .filter(|entry| entry.host == host.host_device_id)
            .map(|entry| (entry.reference.clone(), entry.view.clone()))
            .collect();
        let mut kept: Vec<Entry> = Vec::new();
        for listed in listed.into_iter().filter(|listed| {
            !listed.answered && !matches!(listed.subject, Ok(Subject::PluginSetup(_)))
        }) {
            let reference =
                reference_for(&mut references, &listed, || kr_ipc::new_uuid().to_string());
            let view = describe(&reference, &host_name, &listed, now);
            kept.push(Entry {
                reference,
                host: host.host_device_id,
                view,
                listed,
            });
        }
        let after: Vec<(String, RequestView)> = kept
            .iter()
            .map(|entry| (entry.reference.clone(), entry.view.clone()))
            .collect();
        entries.retain(|entry| entry.host != host.host_device_id);
        entries.extend(kept);
        drop(entries);
        drop(references);
        if before != after {
            (self.changed)();
        }
    }
}

/// What [`Sessions`] keeps for a host: the session, and the pairing it was opened for. The session
/// was built from that pairing's record and its connection was authenticated as the identity the
/// host gave this device then, so it answers for that pairing and for no other.
struct Kept<S> {
    pairing: PairingId,
    confirmations: Arc<S>,
}

/// The open session to each owned host, one for each host.
///
/// The map is keyed by the host's `device_id` alone, as the list of paired hosts, the page's
/// contact state, the forgetting of a host and the sessions' own bookkeeping key a host. The
/// pairing a session was opened for is compared whole: a record that a new pairing replaced can
/// keep the host's id and this device's id and change the host's endpoint, and a session of the
/// earlier pairing never serves the later one. The session type is a parameter so that a case can
/// keep a plain value, with no device and no channel.
struct Sessions<S>(Mutex<BTreeMap<DeviceId, Kept<S>>>);

impl<S> Sessions<S> {
    fn new() -> Self {
        Self(Mutex::new(BTreeMap::new()))
    }

    /// The open session to the host of `pairing`, if there is one. A session that was opened for
    /// another pairing of the host is not returned, and it is not removed here: [`Self::keep`]
    /// replaces it and [`Self::retain_current`] drops it. A review that started under the earlier
    /// pairing can still be under way, and must not lose the current pairing's session.
    fn session(&self, pairing: PairingId) -> Option<Arc<S>> {
        lock(&self.0)
            .get(&pairing.host_device_id)
            .filter(|kept| kept.pairing == pairing)
            .map(|kept| Arc::clone(&kept.confirmations))
    }

    /// Keeps `opened` as the open session to the host of `pairing`, in place of whatever the host
    /// had.
    fn keep(&self, pairing: PairingId, opened: &Arc<S>) {
        lock(&self.0).insert(
            pairing.host_device_id,
            Kept {
                pairing,
                confirmations: Arc::clone(opened),
            },
        );
    }

    /// Lets go of `stale`, the session to `host` that stopped answering, unless another has
    /// replaced it meanwhile.
    fn forget(&self, host: DeviceId, stale: &Arc<S>) {
        let mut sessions = lock(&self.0);
        if sessions
            .get(&host)
            .is_some_and(|kept| Arc::ptr_eq(&kept.confirmations, stale))
        {
            sessions.remove(&host);
        }
    }

    /// Drops every session that was not opened for a pairing in `current`.
    fn retain_current(&self, current: &BTreeSet<PairingId>) {
        lock(&self.0).retain(|_, kept| current.contains(&kept.pairing));
    }
}

/// Asks the hosts this computer owns for their backup checkpoints, until each pairing holds one.
/// `Owner` holds one. A task it starts never holds the `Owner`: the loop that visits the hosts keeps
/// only a `Weak` one so that it ends with the owner, and a task must not keep an old owner alive
/// beside a new one.
struct Acquirer {
    device: Arc<Device>,
    schedule: Schedule,
}

impl Acquirer {
    /// Starts an attempt to get the checkpoint of `host`, if it is an owner host and its pairing is
    /// due and no other attempt to the host runs. The attempt runs in a task of its own that no
    /// visit waits for: it dials a connection of its own and touches neither the contact the page
    /// shows, nor the confirmations it lists, nor the open sessions, so a slow or hung attempt holds
    /// back no confirmation and makes no host look out of contact.
    fn ask(&self, host: &PairedHost) {
        if !host.is_owner() {
            return;
        }
        let Some(turn) = self.schedule.start(PairingId::of(host), Instant::now()) else {
            return;
        };
        let steps = Arc::new(OwnSteps {
            device: Arc::clone(&self.device),
            host: host.clone(),
        });
        tauri::async_runtime::spawn(attempt(turn, steps));
    }

    /// A mark for a list of hosts that is about to be read.
    fn mark(&self) -> u64 {
        self.schedule.mark()
    }

    /// Drops the schedule of every pairing that is not in `current`, except one that was made after
    /// `mark`. Called only with a list of hosts that was read after the mark was taken.
    fn prune(&self, current: &BTreeSet<PairingId>, mark: u64) {
        self.schedule.prune(current, mark);
    }
}

/// The steps of one attempt, over the device. The record is the one the attempt was started with: it
/// serves the dial, the proof of the answer and the settle.
struct OwnSteps {
    device: Arc<Device>,
    host: PairedHost,
}

impl Steps for OwnSteps {
    fn look(&self) -> std::result::Result<Acquisition, SnapshotCause> {
        self.device
            .pairing()
            .hosts
            .checkpoints()
            .acquisition(&self.host)
    }

    async fn read(&self) -> std::result::Result<Answer, ReadFailure> {
        let session = dial(&self.device, &self.host).await.map_err(|missed| {
            let words = match missed {
                Missed::OutOfContact => "the host was not reached".to_owned(),
                Missed::Refused(words) => words,
            };
            // The attempt writes a sentence of its own for a dial that failed; these words say why.
            tracing::debug!(pairing = ?PairingId::of(&self.host), reason = %words, "the dial gave these words");
            ReadFailure::Dial(words)
        })?;
        let answer = read_checkpoint(&session, &self.host).await;
        session.close();
        answer.map_err(ReadFailure::Read)
    }

    fn settle(&self, answer: Answer) -> std::result::Result<Settled, Unsettled> {
        let now_ms = self.device.pairing().clock.wall_clock_ms();
        self.device
            .pairing()
            .hosts
            .checkpoints()
            .settle_checkpoint(&self.host, &answer, now_ms)
    }
}

/// A connection to `host`, made as the device this computer is there, through the host's own
/// network configuration.
async fn dial(device: &Device, host: &PairedHost) -> std::result::Result<Session, Missed> {
    let pairing = device.pairing();
    let identity = pairing.paired_identity_for(host);
    pairing
        .link
        .connect_paired(&host.credentials(), &identity)
        .await
        .map_err(|error| match error {
            // The host was reached and was asked nothing: this computer could not give it the
            // lease it needs, and the words say why.
            LinkError::Membership(refusal, _) => Missed::Refused(refusal.message),
            // The host is not out of contact when this computer's own budget of connections to it
            // is used, or when it has no room for this computer's connection: the next visit asks
            // again. Any other cause is out of contact, a connection that the host refused at its
            // admission among them.
            other => match Unopened::of_link(other) {
                unopened @ (Unopened::BudgetFull | Unopened::HostFull) => no_room(&unopened),
                _ => Missed::OutOfContact,
            },
        })
}

/// What a person reads when a connection for a confirmation was not opened for want of room (the
/// host's or this computer's own): the cause, and that the next visit asks again.
fn no_room(unopened: &Unopened) -> Missed {
    let cause = match unopened {
        Unopened::HostFull => crate::places::HOST_FULL,
        _ => crate::places::BUDGET_FULL,
    };
    Missed::Refused(format!(
        "{cause}; this computer asks again at its next visit"
    ))
}

/// Why a visit to an owned host found nothing.
enum Missed {
    /// The host could not be reached, or did not answer in time.
    OutOfContact,
    /// The host was reached, and this computer could not give it the lease it needs: the words say
    /// why.
    Refused(String),
}

impl Missed {
    /// What a person who asked for a review is told.
    fn into_error(self) -> CommandError {
        match self {
            Self::OutOfContact => CommandError::unavailable("the host is not in contact"),
            Self::Refused(words) => CommandError::unavailable(words),
        }
    }
}

/// The reference a challenge was listed under, and what it showed when it was.
struct Shown {
    reference: String,
    expires_at_ms: u64,
    request: OwnerConfirmationRequest,
    subject: std::result::Result<Subject, CannotCheck>,
}

/// The reference `listed` is shown by. It is the one its challenge already has while the host lists
/// the very same challenge, so what the page did with it holds. A challenge the host changed under
/// the same identifier, in its request or in what it approves, is a new request: it is listed under
/// a reference made by `fresh`, and a review of the old reference reaches nothing.
fn reference_for(
    references: &mut BTreeMap<ConfirmationId, Shown>,
    listed: &Listed,
    fresh: impl FnOnce() -> String,
) -> String {
    if let Some(known) = references.get(&listed.request.confirmation_id)
        && known.request == listed.request
        && known.subject == listed.subject
    {
        return known.reference.clone();
    }
    let reference = fresh();
    references.insert(
        listed.request.confirmation_id,
        Shown {
            reference: reference.clone(),
            expires_at_ms: listed.request.expires_at_ms.get(),
            request: listed.request.clone(),
            subject: listed.subject.clone(),
        },
    );
    reference
}

/// What a host holds now of a request this computer showed.
enum Held<'a> {
    /// The same challenge, as shown: the person is asked about exactly what the page listed.
    Unchanged(&'a Listed),
    /// A challenge under the same identifier that is not the one shown, in its request or in what
    /// it approves. It is not offered to the ceremony, because the person would confirm words the
    /// page never listed.
    Changed,
    /// No challenge the host still holds open.
    Gone,
}

/// What `holding`, the challenges the host holds now, says of `shown`, the request the page listed.
///
/// The identifier finds the challenge; the whole request and what it approves decide whether it is
/// the one shown. Whether the host lists it as answered is not part of what was shown.
fn held_now<'a>(holding: &'a [Listed], shown: &Listed) -> Held<'a> {
    match holding
        .iter()
        .find(|held| held.request.confirmation_id == shown.request.confirmation_id)
    {
        Some(current)
            if current.request == shown.request
                && current.subject == shown.subject
                && current.host_states_placement_reading == shown.host_states_placement_reading =>
        {
            Held::Unchanged(current)
        }
        Some(_) => Held::Changed,
        None => Held::Gone,
    }
}

/// What the page is shown of one listed request. `host_name` is the name the host goes by as the
/// host or a person wrote it: the page is shown it as the dialog's line shows it.
fn describe(reference: &str, host_name: &str, listed: &Listed, now_ms: u64) -> RequestView {
    let expires_at_ms = listed.request.expires_at_ms.get();
    let name = shown_host(host_name, HOST_NAME_CHARS);
    let unchecked = |title: &str| RequestView {
        reference: reference.to_owned(),
        host_name: name.clone(),
        title: title.to_owned(),
        detail: None,
        value: None,
        facts: Vec::new(),
        notice: None,
        statement: None,
        placement: None,
        reading: None,
        expires_at_ms,
        checkable: false,
    };
    let Ok(subject) = &listed.subject else {
        return unchecked(title_of_unchecked(listed.subject.as_ref().err()));
    };
    let title = match subject {
        Subject::IssueInvitation { .. } => "Issue an invitation",
        Subject::ConfirmDevice { .. } => "Add a device",
        Subject::EstablishClock => "Trust this host's clock again",
        Subject::CatalogueAdd(_) => "Trust a plugin repository",
        Subject::PluginInstall(_) => "Install a plugin",
        Subject::PluginSetup(_) => "Set up a plugin",
        Subject::TransferControl(_) => "Hand control of a session to another device",
        Subject::EnrolOrganisation(_) => "Enrol this host in an organisation",
        Subject::SetExclusiveManagement(plan) => {
            if plan.exclusive {
                "Make this host answer to its organisations for your own access too"
            } else {
                "End its organisations' exclusive management of this host"
            }
        }
        Subject::Described(described) => match described.action {
            SensitiveAction::EnlargeGrant => "Widen what devices may do",
            SensitiveAction::TrustRepositoryRoot => "Trust a plugin repository",
            SensitiveAction::GrantExecutableCapability => "Let a plugin use new capabilities",
            SensitiveAction::IssueInvitation => "Issue an invitation",
            SensitiveAction::ConfirmDevice => "Add a device",
            SensitiveAction::ChangeHostAuthority => "Change who manages the host",
        },
    };
    let Ok(line) = reason(subject, host_name, now_ms) else {
        return unchecked(title);
    };
    // What a request names beyond its sentence is shown as the host wrote it or not at all: text
    // this page could not show exactly makes the request one that is not confirmed here.
    let Some(particulars) = particulars(subject, listed.host_states_placement_reading) else {
        return unchecked(title);
    };
    let value = match subject {
        Subject::ConfirmDevice { candidate, .. } => {
            Some(group_verification_value(&candidate.verification_value))
        }
        _ => None,
    };
    // The value has a place of its own, where a screen reader spells it out, so the line beside it
    // leaves it out rather than say it a second time, unspelled.
    let line = value
        .as_deref()
        .and_then(|value| line.strip_suffix(&format!(" {}", shows_value(value))))
        .unwrap_or(&line);
    RequestView {
        reference: reference.to_owned(),
        host_name: name,
        title: title.to_owned(),
        detail: Some(sentence(line)),
        value,
        facts: particulars.facts,
        notice: particulars.notice,
        statement: particulars.statement,
        placement: particulars.placement,
        reading: particulars.reading,
        expires_at_ms,
        checkable: true,
    }
}

/// What a request names beyond the sentence the platform's dialog says.
struct Particulars {
    facts: Vec<Fact>,
    notice: Option<String>,
    statement: Option<String>,
    placement: Option<String>,
    reading: Option<String>,
}

/// The facts, the host's notice, the publisher's statement and the host's readings for an
/// enrolment or an installation, the organisation a grant answers to for an invitation or a
/// device, and nothing for any other request. `None` when a word the host or the publisher wrote
/// could not be shown exactly as it was written.
fn particulars(subject: &Subject, host_states_placement_reading: bool) -> Option<Particulars> {
    match subject {
        Subject::CatalogueAdd(plan) => Some(Particulars {
            facts: enrolment_facts(plan)?,
            notice: None,
            statement: None,
            placement: None,
            reading: None,
        }),
        Subject::PluginSetup(plan) => {
            let params = &plan.params;
            let installation = Subject::PluginInstall(PluginInstallPlan {
                environment_id: params.environment_id,
                catalogue_id: params.catalogue_id.clone(),
                ceiling: plan.ceiling.iter().cloned().collect(),
                plugin_id: params.plugin_id.clone(),
                version: params.version.clone(),
                package_digest: params.package_digest.clone(),
                grant: params.grant.iter().cloned().collect(),
                grant_statement: plan.grant_statement.0.clone(),
            });
            let mut details = particulars(&installation, host_states_placement_reading)?;
            let effect = match params.prior {
                kr_protocol::agent_programs::SetupPrior::NeverInstalled => {
                    "Install and enable this plugin."
                }
                kr_protocol::agent_programs::SetupPrior::UntouchedSeed => {
                    "Grant permissions to the enabled bundled plugin."
                }
            };
            details.facts.insert(0, words("Change", effect.to_owned()));
            details.facts.extend([
                words(
                    "Settings",
                    "Existing settings can take effect. Setup starts no program.".to_owned(),
                ),
                exact("Publisher", plain(&plan.publisher_id, FIELD_CHARS)?),
                exact("Requested", names(plan.requested.iter())?),
                exact("Environment", params.environment_id.to_string()),
                exact("Repository", plain(&plan.enrolment, FIELD_CHARS)?),
                exact("Root hash", grouped(&plan.root_digest)?),
                exact("Index generation", plan.generation.get().to_string()),
                exact("Index hash", grouped(&plan.index_digest)?),
                exact(
                    "Catalogue revision",
                    plan.admission_revision.get().to_string(),
                ),
                exact(
                    "Command selection",
                    kr_protocol::scalars::to_base64url(plan.selection_digest.as_bytes()),
                ),
                exact("Action", params.action_id.to_string()),
                exact("Host", plan.host_device_id.to_string()),
                exact("Device", params.device_id.to_string()),
                exact("Actor", plain(plan.actor_id.as_str(), FIELD_CHARS)?),
                exact("Grant", params.grant_id.to_string()),
                exact(
                    "Grant hash",
                    kr_protocol::scalars::to_base64url(plan.pairing_digest.as_bytes()),
                ),
            ]);
            Some(details)
        }
        Subject::PluginInstall(plan) => {
            // The host's own notice for each capability in the grant that it describes, apart from
            // the statement the release makes.
            let grant: Vec<String> = plan.grant.iter().cloned().collect();
            let notices = install_notices(&grant);
            // The statement is shown whole or not at all, then told apart at the host's label: the
            // publisher's words before it, the host's reading after.
            let parts = match &plan.grant_statement {
                Some(words) => Some(plain(words, STATEMENT_CHARS)?),
                None => None,
            };
            let split = parts.as_deref().map(|statement| {
                split_install_statement(&grant, statement, host_states_placement_reading)
            });
            Some(Particulars {
                facts: installation_facts(plan)?,
                notice: (!notices.is_empty()).then(|| notices.join(" ")),
                statement: split.and_then(|split| split.publisher).map(str::to_owned),
                placement: split.and_then(|split| split.placement).map(str::to_owned),
                reading: split.and_then(|split| split.reading).map(str::to_owned),
            })
        }
        Subject::TransferControl(plan) => Some(Particulars {
            facts: vec![
                exact("Session", plan.session_id.to_string()),
                words(
                    "From",
                    shown(plan.from_device_name.as_str(), HOST_NAME_CHARS),
                ),
                words("To", shown(plan.to_device_name.as_str(), HOST_NAME_CHARS)),
                words(
                    "Allows",
                    describe_rights(&plan.actions, &SessionSelector::Any),
                ),
            ],
            notice: None,
            statement: None,
            placement: None,
            reading: None,
        }),
        Subject::EnrolOrganisation(plan) => Some(Particulars {
            facts: vec![
                exact("Organisation", plan.organisation_id.to_string()),
                exact("First key", organisation_key(&plan.root)?),
                exact("Key signing now", organisation_key(&plan.anchor)?),
            ],
            notice: None,
            statement: None,
            placement: None,
            reading: None,
        }),
        Subject::IssueInvitation { proposed_grant, .. }
        | Subject::ConfirmDevice { proposed_grant, .. } => Some(Particulars {
            facts: rights_facts(proposed_grant)
                .into_iter()
                .chain(membership_facts(proposed_grant))
                .collect(),
            notice: None,
            statement: None,
            placement: None,
            reading: None,
        }),
        _ => Some(Particulars {
            facts: Vec::new(),
            notice: None,
            statement: None,
            placement: None,
            reading: None,
        }),
    }
}

/// What a grant lets a device do, kind by kind. The sentence beside it may say a role's name for a
/// set of rights that is exactly the role's, and the role stands for every kind listed here.
fn rights_facts(grant: &kr_protocol::pairing::ProposedGrant) -> Vec<Fact> {
    vec![words(
        "Allows",
        describe_rights(&grant.actions, &grant.session_selector),
    )]
}

/// The organisation a grant answers to, for an invitation or a device that would hold one, and
/// nothing for a personal grant.
fn membership_facts(grant: &kr_protocol::pairing::ProposedGrant) -> Vec<Fact> {
    grant
        .organisation
        .as_ref()
        .map_or_else(Vec::new, |requirement| {
            vec![
                exact(
                    "Needs membership of",
                    requirement.organisation_id.to_string(),
                ),
                words(
                    "Enrolment of this host",
                    requirement.policy_revision.get().to_string(),
                ),
            ]
        })
}

/// A policy-signing key as an owner reads it out: the identifier an administrator reads out, whole,
/// its revision, and the moment it took over signing. The confirmation covers all three.
fn organisation_key(key: &kr_protocol::confirmation::PolicyKeyShown) -> Option<String> {
    Some(format!(
        "{}, revision {}, from {}",
        grouped_hex(&policy_key_identifier(&key.public_key)),
        key.revision,
        utc_second(key.not_before_ms.get())?
    ))
}

/// Hexadecimal digits as groups of eight, which a person reads and compares by group.
fn grouped_hex(hex: &str) -> String {
    hex.as_bytes()
        .chunks(8)
        .map(|group| String::from_utf8_lossy(group).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `text` as written when it is one plain line of at most `limit` characters, and `None` otherwise.
fn plain(text: &str, limit: usize) -> Option<String> {
    (!text.is_empty() && text.chars().count() <= limit && is_plain_text(text))
        .then(|| text.to_owned())
}

/// A list of names, in the order the host sent them, as one line.
fn names(list: impl IntoIterator<Item = impl AsRef<str>>) -> Option<String> {
    let mut words = Vec::new();
    for word in list {
        words.push(plain(word.as_ref(), FIELD_CHARS)?);
    }
    Some(words.join(", "))
}

/// A hash as eight groups of eight characters, which a person reads and compares by group.
fn grouped(hash: &str) -> Option<String> {
    let hash = plain(hash, FIELD_CHARS)?;
    Some(
        hash.as_bytes()
            .chunks(8)
            .map(|group| String::from_utf8_lossy(group).into_owned())
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// A fact whose value is words.
fn words(label: &str, value: String) -> Fact {
    Fact {
        label: label.to_owned(),
        value,
        code: false,
    }
}

/// A fact whose value is read character by character.
fn exact(label: &str, value: String) -> Fact {
    Fact {
        label: label.to_owned(),
        value,
        code: true,
    }
}

/// A count with its thousands separated.
fn count(number: u64) -> String {
    let digits = number.to_string();
    let mut grouped = String::new();
    for (position, digit) in digits.chars().enumerate() {
        if position > 0 && (digits.len() - position).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// A size in the largest binary unit that holds it exactly, and in bytes where none does.
fn size(bytes: u64) -> String {
    for (unit, name) in [(1u64 << 30, "GiB"), (1 << 20, "MiB"), (1 << 10, "KiB")] {
        if bytes >= unit && bytes.is_multiple_of(unit) {
            return format!("{} {name}", bytes / unit);
        }
    }
    format!("{} bytes", count(bytes))
}

fn enrolment_facts(plan: &CatalogueTrustPlan) -> Option<Vec<Fact>> {
    use kr_protocol::catalogue::CatalogueKind;
    let kind = match plan.kind {
        CatalogueKind::Official => "The official repository",
        CatalogueKind::Vendor => "A vendor's repository",
        CatalogueKind::Community => "A community repository",
        CatalogueKind::Local => "A folder on the host",
        CatalogueKind::Mirror => "A mirror of another repository",
    };
    let budgets = &plan.budgets;
    let beyond = if plan.ceiling.is_empty() {
        "Nothing".to_owned()
    } else {
        names(plan.ceiling.iter())?
    };
    Some(vec![
        words("Name", plain(&plan.catalogue_id, FIELD_CHARS)?),
        words("Kind", kind.to_owned()),
        exact("Metadata at", plain(&plan.metadata_url, FIELD_CHARS)?),
        exact("Targets at", plain(&plan.targets_url, FIELD_CHARS)?),
        exact("Root", grouped(&plan.root_digest)?),
        exact("Root keys", names(plan.root_key_ids.iter())?),
        Fact {
            label: "Beyond the default".to_owned(),
            value: beyond,
            code: !plan.ceiling.is_empty(),
        },
        words(
            "Metadata",
            format!(
                "Up to {} and {} entries",
                size(budgets.metadata_bytes.get()),
                count(budgets.metadata_entries.get())
            ),
        ),
        words(
            "Metadata kept",
            format!(
                "{} generation{}, up to {}",
                count(budgets.retained_generations.get()),
                if budgets.retained_generations.get() == 1 {
                    ""
                } else {
                    "s"
                },
                size(budgets.retained_metadata_bytes.get())
            ),
        ),
        words(
            "Package cache",
            format!("Up to {}", size(budgets.payload_cache_bytes.get())),
        ),
        words(
            "Offline copy",
            if budgets.full_offline_mirror {
                "The whole generation is kept".to_owned()
            } else {
                "Not kept".to_owned()
            },
        ),
    ])
}

fn installation_facts(plan: &PluginInstallPlan) -> Option<Vec<Fact>> {
    let granted = if plan.grant.is_empty() {
        "Nothing beyond what the repository allows".to_owned()
    } else {
        names(plan.grant.iter())?
    };
    Some(vec![
        exact(
            "Plugin",
            format!(
                "{} {}",
                plain(plan.plugin_id.as_str(), FIELD_CHARS)?,
                plain(&plan.version, FIELD_CHARS)?
            ),
        ),
        words("From", plain(&plan.catalogue_id, FIELD_CHARS)?),
        exact("Package hash", grouped(&plan.package_digest)?),
        Fact {
            label: "Granted".to_owned(),
            value: granted,
            code: !plan.grant.is_empty(),
        },
        if plan.ceiling.is_empty() {
            words("Allowed by the repository", "Nothing".to_owned())
        } else {
            exact("Allowed by the repository", names(plan.ceiling.iter())?)
        },
    ])
}

/// The title of a request that could not be checked.
const fn title_of_unchecked(_why: Option<&CannotCheck>) -> &'static str {
    "A request that could not be checked"
}

/// `line` as a sentence: its first letter capital, ending with a full stop.
fn sentence(line: &str) -> String {
    let mut characters = line.chars();
    let mut sentence: String = characters
        .next()
        .map(|first| first.to_uppercase().chain(characters).collect())
        .unwrap_or_default();
    if !sentence.ends_with('.') {
        sentence.push('.');
    }
    sentence
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_crypto::keys::DeviceKeys;
    use kr_protocol::confirmation::{CatalogueTrustPlan, PluginInstallPlan};
    use kr_protocol::invitation::PairCandidateView;
    use kr_protocol::pairing::{DeviceName, DevicePlatform};
    use kr_protocol::scalars::{
        CanonicalSet, Digest256, EndpointKey, Nonce256, Nullable, TimestampMs, Uuid,
    };

    const NOW: u64 = 1_790_000_000_000;

    /// A device being added, as a host this computer owns lists it.
    fn a_device_being_added() -> Listed {
        let keys = DeviceKeys::generate().expect("keys").public_keys();
        let proposed_grant = kr_pairing::grants::personal_owner_grant();
        Listed {
            request: OwnerConfirmationRequest {
                confirmation_id: ConfirmationId::new(Uuid::from_bytes([1; 16])),
                action: SensitiveAction::ConfirmDevice,
                action_digest: Digest256::from_bytes([2; 32]),
                destination_keys: Nullable::some(keys),
                destination_rights: proposed_grant.actions.clone(),
                host_device_id: DeviceId::new(Uuid::from_bytes([3; 16])),
                host_endpoint_id: keys.transport,
                nonce: Nonce256::from_bytes([4; 32]),
                expires_at_ms: TimestampMs::new(NOW + 110_000),
            },
            subject: Ok(Subject::ConfirmDevice {
                candidate: PairCandidateView {
                    device_name: DeviceName::new("Pixel 8").expect("a name"),
                    platform: DevicePlatform::Android,
                    keys,
                    verification_value: "f3c146fd".to_owned(),
                },
                proposed_grant,
            }),
            answered: false,
            host_states_placement_reading: false,
        }
    }

    /// KR-REQ-10.06: a device being added is shown with its value in a place of its own, where the
    /// page spells it out, and the line beside it leaves the value out rather than say it a second
    /// time, unspelled. The platform's dialog is given the whole line, value included.
    #[test]
    fn a_device_being_added_shows_its_value_once() {
        let listed = a_device_being_added();
        let view = describe("a reference", "studio", &listed, NOW);
        assert_eq!(view.value.as_deref(), Some("f3c1 46fd"));
        let detail = view.detail.expect("a request this computer checked");
        assert!(!detail.contains("f3c1"), "{detail}");
        assert!(
            detail.starts_with("Confirm adding Pixel 8 (Android) to studio, which may"),
            "{detail}"
        );
        assert!(detail.ends_with('.'), "{detail}");
        let Ok(subject) = &listed.subject else {
            panic!("checked");
        };
        assert!(
            reason(subject, "studio", NOW)
                .expect("a line")
                .ends_with("It shows f3c1 46fd."),
            "the dialog's line keeps the value"
        );
    }

    /// A request for `subject` as a host this computer owns lists it.
    fn listed_subject(subject: Subject, action: SensitiveAction) -> Listed {
        let mut listed = a_device_being_added();
        listed.request.action = action;
        listed.request.destination_keys = Nullable::null();
        listed.request.destination_rights = CanonicalSet::new();
        listed.subject = Ok(subject);
        listed
    }

    #[test]
    fn a_setup_shows_the_signed_effect_and_all_release_and_pairing_facts() {
        use kr_protocol::agent_programs::SetupPrior;
        use kr_protocol::catalogue::PluginSetupParams;
        use kr_protocol::confirmation::PluginSetupPlan;
        use kr_protocol::ids::{ActionId, ActorId, GrantId};
        use kr_protocol::scalars::{U64, to_base64url};
        let installation = installation();
        for prior in [SetupPrior::UntouchedSeed, SetupPrior::NeverInstalled] {
            let params = PluginSetupParams {
                action_id: ActionId::new(Uuid::from_bytes([2; 16])),
                device_id: DeviceId::new(Uuid::from_bytes([3; 16])),
                grant_id: GrantId::new(Uuid::from_bytes([4; 16])),
                environment_id: installation.environment_id,
                catalogue_id: "official".to_owned(),
                plugin_id: kr_protocol::ids::PluginId::new("kalareach/codex").expect("id"),
                version: "0.4.0".to_owned(),
                package_digest: installation.package_digest.clone(),
                prior,
                grant: vec!["command_integration.launch".to_owned()],
            };
            let plan = PluginSetupPlan {
                notices: install_notices(&params.grant)
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                params: params.clone(),
                host_device_id: DeviceId::new(Uuid::from_bytes([5; 16])),
                actor_id: ActorId::new("device:phone").expect("actor"),
                pairing_digest: Digest256::from_bytes([6; 32]),
                selection_digest: Digest256::from_bytes([7; 32]),
                enrolment: "8".repeat(32),
                root_digest: "9".repeat(64),
                generation: U64::new(10),
                index_digest: "a".repeat(64),
                admission_revision: U64::new(11),
                publisher_id: "kalareach".to_owned(),
                ceiling: vec!["metadata.match".to_owned()],
                requested: vec![
                    "command_integration.launch".to_owned(),
                    "metadata.match".to_owned(),
                ],
                grant_statement: Nullable::some("Launches the command.".to_owned()),
                enabled: true,
            };
            let listed = listed_subject(
                Subject::PluginSetup(Box::new(plan.clone())),
                SensitiveAction::GrantExecutableCapability,
            );
            let view = describe("setup", "studio", &listed, NOW);
            assert!(view.checkable);
            assert_eq!(view.expires_at_ms, listed.request.expires_at_ms.get());
            assert_eq!(view.title, "Set up a plugin");
            assert_eq!(view.statement, plan.grant_statement.0);
            assert_eq!(view.notice, Some(plan.notices.join(" ")));
            let change = match prior {
                SetupPrior::UntouchedSeed => "Grant permissions to the enabled bundled plugin.",
                SetupPrior::NeverInstalled => "Install and enable this plugin.",
            };
            assert_eq!(
                view.facts,
                vec![
                    fact("Change", change, false),
                    fact("Plugin", "kalareach/codex 0.4.0", true),
                    fact("From", "official", false),
                    fact("Package hash", &grouped_hex(&params.package_digest), true),
                    fact("Granted", "command_integration.launch", true),
                    fact("Allowed by the repository", "metadata.match", true),
                    fact(
                        "Settings",
                        "Existing settings can take effect. Setup starts no program.",
                        false
                    ),
                    fact("Publisher", "kalareach", true),
                    fact(
                        "Requested",
                        "command_integration.launch, metadata.match",
                        true
                    ),
                    fact("Environment", &params.environment_id.to_string(), true),
                    fact("Repository", &plan.enrolment, true),
                    fact("Root hash", &grouped_hex(&plan.root_digest), true),
                    fact("Index generation", "10", true),
                    fact("Index hash", &grouped_hex(&plan.index_digest), true),
                    fact("Catalogue revision", "11", true),
                    fact(
                        "Command selection",
                        &to_base64url(plan.selection_digest.as_bytes()),
                        true
                    ),
                    fact("Action", &params.action_id.to_string(), true),
                    fact("Host", &plan.host_device_id.to_string(), true),
                    fact("Device", &params.device_id.to_string(), true),
                    fact("Actor", "device:phone", true),
                    fact("Grant", &params.grant_id.to_string(), true),
                    fact(
                        "Grant hash",
                        &to_base64url(plan.pairing_digest.as_bytes()),
                        true
                    )
                ]
            );
        }
    }

    fn enrolment() -> CatalogueTrustPlan {
        use kr_protocol::catalogue::{CatalogueAddParams, CatalogueBudgets, CatalogueKind};
        use kr_protocol::scalars::U64;
        CatalogueTrustPlan::of_request(
            &CatalogueAddParams {
                environment_id: kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([8; 16])),
                catalogue_id: "community".to_owned(),
                kind: CatalogueKind::Community,
                metadata_url: "https://repo.example/metadata/".to_owned(),
                targets_url: "https://repo.example/targets/".to_owned(),
                root: "cm9vdA==".to_owned(),
                budgets: CatalogueBudgets {
                    metadata_bytes: U64::new(67_108_864),
                    metadata_entries: U64::new(100_000),
                    retained_generations: U64::new(2),
                    retained_metadata_bytes: U64::new(268_435_456),
                    payload_cache_bytes: U64::new(2_147_483_648),
                    full_offline_mirror: false,
                },
                ceiling: vec!["terminal.stream".to_owned()],
                owner_confirmation: Nullable::null(),
            },
            "1a2b3c4d".repeat(8),
            ["key-one".to_owned(), "key-two".to_owned()]
                .into_iter()
                .collect(),
        )
    }

    const PUBLISHER: &str =
        "Adds one registration file in Claude Code's directory, which Claude Code starts.";

    fn installation() -> PluginInstallPlan {
        PluginInstallPlan {
            environment_id: kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([8; 16])),
            catalogue_id: "community".to_owned(),
            ceiling: ["metadata.match".to_owned()].into_iter().collect(),
            plugin_id: kr_protocol::ids::PluginId::new("kalareach/claude-code")
                .expect("a plugin identifier"),
            version: "0.3.0".to_owned(),
            package_digest: "e5f60718".repeat(8),
            grant: [
                "approval.respond".to_owned(),
                "native_bridge.install".to_owned(),
            ]
            .into_iter()
            .collect(),
            grant_statement: Some(PUBLISHER.to_owned()),
        }
    }

    fn fact(label: &str, value: &str, code: bool) -> Fact {
        Fact {
            label: label.to_owned(),
            value: value.to_owned(),
            code,
        }
    }

    /// KR-REQ-11.42: a repository whose root an owner is asked to trust is listed with the sentence
    /// the platform's dialog will say and, one fact to a line, everything the confirmation covers:
    /// where its metadata and targets are, its whole root and the keys it names, its limits and
    /// what its packages may hold. Nothing else is placed beside it.
    #[test]
    fn an_enrolment_is_listed_with_everything_its_confirmation_covers() {
        let listed = listed_subject(
            Subject::CatalogueAdd(enrolment()),
            SensitiveAction::TrustRepositoryRoot,
        );
        let view = describe("a reference", "studio", &listed, NOW);
        assert!(view.checkable);
        assert_eq!(view.title, "Trust a plugin repository");
        assert_eq!(
            view.detail.as_deref(),
            Some(
                "Trust the plugin repository community on studio, served from repo.example: its \
                 root starts 1a2b 3c4d, and its packages may hold 1 capability beyond the \
                 default."
            )
        );
        let group = "1a2b3c4d";
        let root = [group; 8].join(" ");
        assert_eq!(
            view.facts,
            vec![
                fact("Name", "community", false),
                fact("Kind", "A community repository", false),
                fact("Metadata at", "https://repo.example/metadata/", true),
                fact("Targets at", "https://repo.example/targets/", true),
                fact("Root", &root, true),
                fact("Root keys", "key-one, key-two", true),
                fact("Beyond the default", "terminal.stream", true),
                fact("Metadata", "Up to 64 MiB and 100,000 entries", false),
                fact("Metadata kept", "2 generations, up to 256 MiB", false),
                fact("Package cache", "Up to 2 GiB", false),
                fact("Offline copy", "Not kept", false),
            ]
        );
        assert_eq!(view.notice, None);
        assert_eq!(view.statement, None);
        assert_eq!(view.value, None);
    }

    /// KR-REQ-18.03: a transfer of control is listed with the sentence the platform's dialog will
    /// say and, one fact to a line, the session and the two devices, so the person who confirms it
    /// sees which session goes from which device to which.
    #[test]
    fn a_transfer_of_control_is_listed_with_its_session_and_both_devices() {
        use kr_protocol::confirmation::TransferControlPlan;
        use kr_protocol::grant::{EnvironmentSelector, GrantExpiry, HistoryScope};
        use kr_protocol::ids::{GrantId, SessionId};
        use kr_protocol::rights::ActionRight;

        let keys = DeviceKeys::generate().expect("keys").public_keys();
        let plan = TransferControlPlan {
            environment_id: kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([8; 16])),
            session_id: SessionId::new(Uuid::from_bytes([0xab; 16])),
            source_grant_id: GrantId::new(Uuid::from_bytes([11; 16])),
            parent_grant_id: Nullable::null(),
            issuer_device_id: DeviceId::new(Uuid::from_bytes([3; 16])),
            from_device_id: DeviceId::new(Uuid::from_bytes([12; 16])),
            from_device_name: DeviceName::new("Laptop").expect("a name"),
            to_device_id: DeviceId::new(Uuid::from_bytes([13; 16])),
            to_device_name: DeviceName::new("Pixel 8").expect("a name"),
            to_keys: keys,
            to_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
            new_grant_id: GrantId::new(Uuid::from_bytes([14; 16])),
            environment_selector: EnvironmentSelector::Any,
            actions: [ActionRight::SessionView, ActionRight::SessionShare]
                .into_iter()
                .collect(),
            history: HistoryScope {
                lower_bound_ms: Nullable::null(),
                include_live_screen: false,
                named_questions: CanonicalSet::new(),
                named_approvals: CanonicalSet::new(),
            },
            expiry: GrantExpiry::At {
                expires_at_ms: TimestampMs::new(NOW + 3_600_000),
            },
            organisation: Nullable::null(),
        };
        let listed = listed_subject(
            Subject::TransferControl(Box::new(plan)),
            SensitiveAction::ChangeHostAuthority,
        );
        let view = describe("a reference", "studio", &listed, NOW);
        assert!(view.checkable);
        assert_eq!(view.title, "Hand control of a session to another device");
        let detail = view.detail.expect("the transfer is described");
        for named in [
            "abababab",
            "studio",
            "Laptop",
            "Pixel 8",
            "share",
            "view",
            "60 minutes",
        ] {
            assert!(
                detail.contains(named),
                "the owner is told {named}: {detail}"
            );
        }
        assert_eq!(
            view.facts,
            vec![
                fact("Session", &Uuid::from_bytes([0xab; 16]).to_string(), true),
                fact("From", "Laptop", false),
                fact("To", "Pixel 8", false),
                fact(
                    "Allows",
                    "share sessions with others and view sessions",
                    false
                ),
            ]
        );
    }

    /// KR-REQ-17.53: an organisation's enrolment is listed with everything its confirmation covers,
    /// each key by the whole identifier an administrator reads out, its revision and the moment it
    /// took over signing, and two plans that differ only in an activation time are listed apart.
    #[test]
    fn an_organisations_enrolment_is_listed_with_its_keys_and_when_they_took_over() {
        use kr_protocol::confirmation::{OrganisationEnrolPlan, PolicyKeyShown};
        use kr_protocol::ids::{OrganisationId, PolicyKeyRevision};
        use kr_protocol::scalars::AuthorisationKey;

        let key = |seed: u8, revision: u64, not_before_ms: u64| PolicyKeyShown {
            revision: PolicyKeyRevision::new(revision),
            public_key: AuthorisationKey::from_bytes([seed; 32]),
            not_before_ms: TimestampMs::new(not_before_ms),
        };
        let plan = OrganisationEnrolPlan {
            organisation_id: OrganisationId::new(Uuid::from_bytes([0x21; 16])),
            root: key(0x31, 1, NOW - 172_800_000),
            anchor: key(0x32, 2, NOW - 3_600_000),
        };
        let listed = listed_subject(
            Subject::EnrolOrganisation(plan),
            SensitiveAction::ChangeHostAuthority,
        );
        let view = describe("a reference", "studio", &listed, NOW);
        assert!(view.checkable);
        assert_eq!(view.title, "Enrol this host in an organisation");
        let line = view.detail.expect("a request this computer checked");
        assert!(line.contains("revision 2"), "{line}");
        let [organisation, first, signing] = &view.facts[..] else {
            panic!("three facts: {:?}", view.facts);
        };
        assert_eq!(organisation.label, "Organisation");
        for (fact, key) in [(first, &plan.root), (signing, &plan.anchor)] {
            let identifier = policy_key_identifier(&key.public_key);
            assert!(
                fact.value.starts_with(&grouped_hex(&identifier)),
                "the whole identifier, grouped: {}",
                fact.value
            );
            assert!(
                fact.value
                    .ends_with(&utc_second(key.not_before_ms.get()).expect("a date")),
                "the moment it took over signing: {}",
                fact.value
            );
            assert!(fact.code, "read character by character");
        }
        let mut later = plan;
        later.anchor.not_before_ms = TimestampMs::new(plan.anchor.not_before_ms.get() + 1_000);
        let other = describe(
            "a reference",
            "studio",
            &listed_subject(
                Subject::EnrolOrganisation(later),
                SensitiveAction::ChangeHostAuthority,
            ),
            NOW,
        );
        assert_ne!(view.facts, other.facts, "activation times are listed");
    }

    /// KR-REQ-17.53: an invitation or a device whose grant answers to an organisation lists the
    /// organisation and the enrolment of the host it names, and a personal grant lists nothing.
    #[test]
    fn a_grant_that_requires_an_organisation_is_listed_with_it() {
        let organisation = kr_protocol::ids::OrganisationId::new(Uuid::from_bytes([0x21; 16]));
        let mut member = kr_pairing::grants::personal_owner_grant();
        member.actions = [kr_protocol::rights::ActionRight::SessionView]
            .into_iter()
            .collect();
        member.organisation = Nullable::some(kr_protocol::grant::OrganisationRequirement {
            organisation_id: organisation,
            policy_revision: kr_protocol::ids::AuthorityRevision::new(7),
        });
        let personal = kr_pairing::grants::personal_owner_grant();
        let keys = DeviceKeys::generate().expect("keys").public_keys();
        type Make = Box<dyn Fn(kr_protocol::pairing::ProposedGrant) -> Subject>;
        let device: Make = Box::new(move |proposed_grant| Subject::ConfirmDevice {
            candidate: PairCandidateView {
                device_name: DeviceName::new("Pixel 8").expect("a name"),
                platform: DevicePlatform::Android,
                keys,
                verification_value: "f3c146fd".to_owned(),
            },
            proposed_grant,
        });
        let invitation: Make = Box::new(|proposed_grant| Subject::IssueInvitation {
            mode: kr_protocol::invitation::InviteModeKind::Direct,
            origin: None,
            grant_kind: kr_protocol::invitation::InviteGrantKind::SessionInvitation,
            proposed_grant,
        });
        for (name, subject, action) in [
            (
                "an invitation",
                invitation,
                SensitiveAction::IssueInvitation,
            ),
            ("a device", device, SensitiveAction::ConfirmDevice),
        ] {
            let listed = listed_subject(subject(member.clone()), action);
            let view = describe("a reference", "studio", &listed, NOW);
            assert_eq!(
                view.facts,
                vec![
                    fact("Allows", "view sessions", false),
                    fact("Needs membership of", &organisation.to_string(), true),
                    fact("Enrolment of this host", "7", false),
                ],
                "{name}"
            );
            let listed = listed_subject(subject(personal.clone()), action);
            assert_eq!(
                describe("a reference", "studio", &listed, NOW).facts,
                vec![fact("Allows", "manage the host as an owner", false)],
                "{name}: a personal grant answers to no organisation"
            );
        }
    }

    /// KR-REQ-11.42: an installation of a release with a native bridge carries the host's own
    /// notice, that the bridge runs in the application's directory with its permissions outside
    /// the plugin sandbox, and the publisher's statement apart from it: the two are never one
    /// text. The controls are an installation with no bridge, which has neither, and a repository
    /// that names no capability beyond the default.
    #[test]
    fn an_installation_with_a_native_bridge_shows_the_hosts_notice_apart_from_the_publishers_words()
    {
        let listed = listed_subject(
            Subject::PluginInstall(installation()),
            SensitiveAction::GrantExecutableCapability,
        );
        let view = describe("a reference", "studio", &listed, NOW);
        assert!(view.checkable);
        assert_eq!(view.title, "Install a plugin");
        assert_eq!(
            view.facts,
            vec![
                fact("Plugin", "kalareach/claude-code 0.3.0", true),
                fact("From", "community", false),
                fact("Package hash", &["e5f60718"; 8].join(" "), true),
                fact("Granted", "approval.respond, native_bridge.install", true),
                fact("Allowed by the repository", "metadata.match", true),
            ]
        );
        assert_eq!(
            view.notice.as_deref(),
            Some(kr_protocol::confirmation::NATIVE_BRIDGE_NOTICE)
        );
        assert_eq!(view.statement.as_deref(), Some(PUBLISHER));
        assert!(
            !view
                .notice
                .as_deref()
                .unwrap_or_default()
                .contains(PUBLISHER),
            "the host's words never carry the publisher's"
        );
        assert!(
            view.detail.as_deref().is_some_and(
                |line| line.contains("a native bridge that runs outside the plugin sandbox")
            ),
            "{:?}",
            view.detail
        );

        let plain = PluginInstallPlan {
            grant: CanonicalSet::new(),
            grant_statement: None,
            ..installation()
        };
        let view = describe(
            "a reference",
            "studio",
            &listed_subject(
                Subject::PluginInstall(plain),
                SensitiveAction::GrantExecutableCapability,
            ),
            NOW,
        );
        assert_eq!(view.notice, None);
        assert_eq!(view.statement, None);
        assert_eq!(view.reading, None);
        assert!(
            view.facts.contains(&fact(
                "Granted",
                "Nothing beyond what the repository allows",
                false
            )),
            "{:?}",
            view.facts
        );
    }

    /// KR-REQ-12.07: an installation whose grant holds a command integration carries the host's own
    /// notice of it and the host's reading of the declaration as a part of its own, apart from the
    /// publisher's words that come before it, so the page can caption each by who wrote it. The
    /// publisher's words are a bridge's, and the integration's own where the host writes them; a
    /// host that writes none (an older one) sends no words of the integration's own before the
    /// reading. A grant that holds a native bridge too carries both notices, and a grant with only
    /// the integration claims no bridge.
    #[test]
    fn an_installation_with_a_command_integration_shows_the_hosts_notice_for_it_alone() {
        use kr_protocol::confirmation::{
            COMMAND_INTEGRATION_NOTICE, NATIVE_BRIDGE_NOTICE, install_statement, publisher_words,
        };
        let reading = "Runs \"codex\" in KalaReach sessions with no arguments added. It sets no \
                       environment variables.";
        let own_words = "Starts codex in KalaReach sessions with the flags its bridge needs.";
        let view_of = |grant: &[&str], statement: Option<String>| {
            let plan = PluginInstallPlan {
                grant: grant.iter().map(|name| (*name).to_owned()).collect(),
                grant_statement: statement,
                ..installation()
            };
            describe(
                "a reference",
                "studio",
                &listed_subject(
                    Subject::PluginInstall(plan),
                    SensitiveAction::GrantExecutableCapability,
                ),
                NOW,
            )
        };

        let only = view_of(
            &["command_integration.launch"],
            install_statement(None, None, Some(reading)),
        );
        assert!(only.checkable);
        assert_eq!(
            only.notice.as_deref(),
            Some(
                "This package changes how a command you run in a KalaReach session starts, with \
                 the arguments and environment variables it declares. The publisher's own words, \
                 if it gives any, come before the host's exact reading."
            ),
            "an older host's statement, which carries no integration words"
        );
        assert_eq!(only.notice.as_deref(), Some(COMMAND_INTEGRATION_NOTICE));
        assert_eq!(
            only.statement, None,
            "a host that writes no integration words sends none"
        );
        assert_eq!(only.reading.as_deref(), Some(reading));
        assert!(
            only.detail.as_deref().is_some_and(|line| {
                line.contains("a command integration that changes how a command starts")
                    && !line.contains("native bridge")
            }),
            "{:?}",
            only.detail
        );

        // The current host writes the integration's own words as the publisher's, before the
        // host's reading.
        let current = view_of(
            &["command_integration.launch"],
            install_statement(Some(own_words), None, Some(reading)),
        );
        assert!(current.checkable);
        assert_eq!(current.notice.as_deref(), Some(COMMAND_INTEGRATION_NOTICE));
        assert_eq!(
            current.statement.as_deref(),
            Some(own_words),
            "the integration's own words are the publisher's"
        );
        assert_eq!(current.reading.as_deref(), Some(reading));
        let words = publisher_words(Some(PUBLISHER), Some(own_words)).expect("words");
        let current_both = view_of(
            &["command_integration.launch", "native_bridge.install"],
            install_statement(Some(&words), None, Some(reading)),
        );
        assert!(current_both.checkable);
        assert_eq!(
            current_both.statement.as_deref(),
            Some(words.as_str()),
            "the bridge's words and the integration's own are the publisher's, in one part"
        );
        assert_eq!(current_both.reading.as_deref(), Some(reading));

        let both = view_of(
            &["command_integration.launch", "native_bridge.install"],
            install_statement(Some(PUBLISHER), None, Some(reading)),
        );
        assert!(both.checkable);
        assert_eq!(
            both.notice,
            Some(format!(
                "{NATIVE_BRIDGE_NOTICE} {COMMAND_INTEGRATION_NOTICE}"
            ))
        );
        assert_eq!(both.statement.as_deref(), Some(PUBLISHER));
        assert_eq!(
            both.reading.as_deref(),
            Some(reading),
            "the publisher's words and the host's reading are two parts, told apart at the label"
        );
    }

    /// KR-REQ-11.44: the host's reading of a placement is the host's part of the statement, captioned
    /// as the host's, only where the link's hello says the host writes it. Where it does not (a host
    /// built before the label), the same text stays whole in the publisher's statement, with no host
    /// caption, because a publisher's words can hold the label there.
    #[test]
    fn the_placement_reading_is_the_hosts_part_only_where_the_host_states_it_writes_it() {
        use kr_protocol::confirmation::{PLACEMENT_STATEMENT_LABEL, install_statement};
        let placement = "This package places files for \"Quill CLI\" in a folder it chose.";
        let statement = install_statement(Some(PUBLISHER), Some(placement), None);
        let view_of = |states: bool| {
            let plan = PluginInstallPlan {
                grant: ["native_bridge.install".to_owned()].into_iter().collect(),
                grant_statement: statement.clone(),
                ..installation()
            };
            let mut listed = listed_subject(
                Subject::PluginInstall(plan),
                SensitiveAction::GrantExecutableCapability,
            );
            listed.host_states_placement_reading = states;
            describe("a reference", "studio", &listed, NOW)
        };

        let with = view_of(true);
        assert!(with.checkable);
        assert_eq!(with.statement.as_deref(), Some(PUBLISHER));
        assert_eq!(with.placement.as_deref(), Some(placement));

        let without = view_of(false);
        assert!(without.checkable);
        assert_eq!(
            without.placement, None,
            "no host caption without the host's word"
        );
        let whole = without.statement.expect("the publisher's statement");
        assert!(
            whole.contains(PLACEMENT_STATEMENT_LABEL) && whole.contains(placement),
            "the text stays in the publisher's part: {whole}"
        );
    }

    /// KR-REQ-11.42: what a host or a publisher wrote is shown as it was written or not at all. A
    /// statement, a name or an address with a line break, a control character or a character that
    /// reorders text makes the request one this computer cannot check, so it cannot be confirmed
    /// here, and no part of it is placed on the page. The control is the same request without it.
    #[test]
    fn text_that_cannot_be_shown_as_written_makes_a_request_one_that_cannot_be_checked() {
        for bad in [
            "two\nlines",
            "reordered \u{202E}text",
            "tab\there",
            "bell\u{7}",
            "zero\u{200B}width",
            "soft\u{00AD}hyphen",
            "mark\u{061C}ed",
        ] {
            let hostile_statement = PluginInstallPlan {
                grant_statement: Some(bad.to_owned()),
                ..installation()
            };
            let view = describe(
                "a reference",
                "studio",
                &listed_subject(
                    Subject::PluginInstall(hostile_statement),
                    SensitiveAction::GrantExecutableCapability,
                ),
                NOW,
            );
            assert!(!view.checkable, "{bad:?}");
            assert!(
                view.facts.is_empty()
                    && view.statement.is_none()
                    && view.reading.is_none()
                    && view.notice.is_none()
            );
            let hostile_name = CatalogueTrustPlan {
                catalogue_id: bad.to_owned(),
                ..enrolment()
            };
            let view = describe(
                "a reference",
                "studio",
                &listed_subject(
                    Subject::CatalogueAdd(hostile_name),
                    SensitiveAction::TrustRepositoryRoot,
                ),
                NOW,
            );
            assert!(!view.checkable, "{bad:?}");
            assert!(view.facts.is_empty());
        }
        let ordinary = describe(
            "a reference",
            "studio",
            &listed_subject(
                Subject::PluginInstall(installation()),
                SensitiveAction::GrantExecutableCapability,
            ),
            NOW,
        );
        assert!(ordinary.checkable);
    }

    /// A count of one is worded as one, and a repository that allows nothing by itself says so
    /// rather than leaving a line empty.
    #[test]
    fn a_single_generation_and_an_empty_allowance_are_worded_as_they_are() {
        let mut one = enrolment();
        one.budgets.retained_generations = kr_protocol::scalars::U64::new(1);
        one.budgets.retained_metadata_bytes = kr_protocol::scalars::U64::new(1_500_000);
        let view = describe(
            "a reference",
            "studio",
            &listed_subject(
                Subject::CatalogueAdd(one),
                SensitiveAction::TrustRepositoryRoot,
            ),
            NOW,
        );
        assert!(
            view.facts.contains(&fact(
                "Metadata kept",
                "1 generation, up to 1,500,000 bytes",
                false
            )),
            "{:?}",
            view.facts
        );
        let nothing = PluginInstallPlan {
            ceiling: CanonicalSet::new(),
            ..installation()
        };
        let view = describe(
            "a reference",
            "studio",
            &listed_subject(
                Subject::PluginInstall(nothing),
                SensitiveAction::GrantExecutableCapability,
            ),
            NOW,
        );
        assert!(
            view.facts
                .contains(&fact("Allowed by the repository", "Nothing", false)),
            "{:?}",
            view.facts
        );
    }

    /// A device being added is listed with what it would be allowed, kind by kind, and nothing
    /// else: no notice and no statement. The sentence may say a role for a set of rights that is
    /// exactly the role's; the fact beside it still lists each kind the role stands for.
    #[test]
    fn a_device_being_added_carries_what_it_allows_and_no_notice_or_statement() {
        let view = describe("a reference", "studio", &a_device_being_added(), NOW);
        assert_eq!(
            view.facts,
            vec![fact("Allows", "manage the host as an owner", false)]
        );
        assert_eq!((view.notice, view.statement), (None, None));
    }

    /// KR-REQ-07.47: a request keeps its reference for as long as the host lists the very same
    /// challenge, so what the page did with it holds, and a challenge the host changed under the
    /// same identifier is a new request under a new reference: a click on what the person read
    /// before the change reaches nothing, and the page lists the changed request as new.
    #[test]
    fn a_challenge_the_host_changed_under_one_identifier_is_listed_under_a_new_reference() {
        let mut references = BTreeMap::new();
        let shown = an_enrolment();
        let first = reference_for(&mut references, &shown, || "first".to_owned());
        let again = reference_for(&mut references, &shown, || "another".to_owned());
        assert_eq!((first.as_str(), again.as_str()), ("first", "first"));
        // Answered is not part of what was shown.
        let mut answered = shown.clone();
        answered.answered = true;
        assert_eq!(
            reference_for(&mut references, &answered, || "another".to_owned()),
            "first"
        );
        let mut moved = shown.clone();
        if let Ok(Subject::CatalogueAdd(plan)) = &mut moved.subject {
            plan.targets_url = "https://elsewhere.example/targets/".to_owned();
        }
        let changed = reference_for(&mut references, &moved, || "second".to_owned());
        assert_eq!(changed, "second");
        // The change is the one now kept, and the earlier text is not listed again under it.
        assert_eq!(
            reference_for(&mut references, &moved, || "third".to_owned()),
            "second"
        );
        let mut digest = moved.clone();
        digest.request.action_digest = Digest256::from_bytes([9; 32]);
        assert_eq!(
            reference_for(&mut references, &digest, || "third".to_owned()),
            "third"
        );
        // Another challenge has a reference of its own.
        let mut other = shown;
        other.request.confirmation_id = ConfirmationId::new(Uuid::from_bytes([77; 16]));
        assert_eq!(
            reference_for(&mut references, &other, || "fourth".to_owned()),
            "fourth"
        );
    }

    /// KR-REQ-10.06: the name a host goes by is text the host or a person chose. The page puts it in
    /// its title and its lines, so it reaches the page as the platform's dialog shows it: on one
    /// line, without a character that hides or reorders text, and shortened, for a request that was
    /// checked and for one that was not. A name left with nothing to show is the unnamed host's.
    #[test]
    fn a_host_name_reaches_the_page_as_the_dialog_shows_it() {
        let checked = a_device_being_added();
        let mut unchecked = a_device_being_added();
        unchecked.subject = Err(CannotCheck::DigestMismatch);
        let long = "n".repeat(60);
        let cases = [
            ("studio", "studio".to_owned()),
            ("stu\u{202e}dio\n\u{ad}box\u{200b}", "studio box".to_owned()),
            ("  build   box  ", "build box".to_owned()),
            (long.as_str(), format!("{}\u{2026}", "n".repeat(39))),
            ("\u{202e}\u{200b}\n", UNNAMED_HOST.to_owned()),
            ("", UNNAMED_HOST.to_owned()),
        ];
        for (raw, shown) in cases {
            for listed in [&checked, &unchecked] {
                assert_eq!(
                    describe("a reference", raw, listed, NOW).host_name,
                    shown,
                    "{raw:?}"
                );
            }
            // The name on the page is the name in the dialog's line.
            let view = describe("a reference", raw, &checked, NOW);
            let detail = view.detail.expect("a request this computer checked");
            assert!(
                detail.contains(&format!(" to {}, which may", view.host_name)),
                "{raw:?}: {detail}"
            );
        }
    }

    /// An enrolment as a host lists it.
    fn an_enrolment() -> Listed {
        listed_subject(
            Subject::CatalogueAdd(enrolment()),
            SensitiveAction::TrustRepositoryRoot,
        )
    }

    /// What the host holds under `shown`'s identifier, once `change` has been applied to it.
    fn held_after(shown: &Listed, change: impl FnOnce(&mut Listed)) -> Vec<Listed> {
        let mut held = shown.clone();
        change(&mut held);
        vec![held]
    }

    fn is_unchanged(held: &Held<'_>) -> bool {
        matches!(held, Held::Unchanged(_))
    }

    /// KR-REQ-07.47: a request the page listed is reviewed only while the host still holds that
    /// very challenge. One that was refreshed unchanged, or that the host now lists as answered, is
    /// the request shown.
    #[test]
    fn a_challenge_the_host_still_holds_as_shown_is_the_one_reviewed() {
        let shown = an_enrolment();
        assert!(is_unchanged(&held_now(
            std::slice::from_ref(&shown),
            &shown
        )));
        let answered = held_after(&shown, |held| held.answered = true);
        assert!(is_unchanged(&held_now(&answered, &shown)));
    }

    /// KR-REQ-07.47: a host that changed a fact between the page's listing and the review keeps
    /// the confirmation's identifier, and its changed enrolment can say the same line in a dialog,
    /// so the review compares the whole request and what it approves: a challenge that differs in
    /// either is not offered to the ceremony.
    #[test]
    fn a_challenge_that_changed_under_the_same_identifier_is_not_the_one_shown() {
        let shown = an_enrolment();
        let digest_of_another_address = Digest256::from_bytes([9; 32]);
        // The address the repository serves from changed, and the digest was recomputed to cover it.
        let moved = held_after(&shown, |held| {
            if let Ok(Subject::CatalogueAdd(plan)) = &mut held.subject {
                plan.targets_url = "https://elsewhere.example/targets/".to_owned();
            }
            held.request.action_digest = digest_of_another_address;
        });
        assert!(matches!(held_now(&moved, &shown), Held::Changed));
        // Only what it approves changed.
        let subject_only = held_after(&shown, |held| {
            if let Ok(Subject::CatalogueAdd(plan)) = &mut held.subject {
                plan.ceiling.insert("terminal.input".to_owned());
            }
        });
        assert!(matches!(held_now(&subject_only, &shown), Held::Changed));
        // Only the request changed: its digest, or the time it stops being accepted.
        let digest_only = held_after(&shown, |held| {
            held.request.action_digest = digest_of_another_address;
        });
        assert!(matches!(held_now(&digest_only, &shown), Held::Changed));
        let later = held_after(&shown, |held| {
            held.request.expires_at_ms = TimestampMs::new(NOW + 3_600_000);
        });
        assert!(matches!(held_now(&later, &shown), Held::Changed));
        // What the host holds can no longer be checked.
        let unreadable = held_after(&shown, |held| {
            held.subject = Err(CannotCheck::DigestMismatch);
        });
        assert!(matches!(held_now(&unreadable, &shown), Held::Changed));
    }

    /// A request the host no longer holds, or holds under another identifier, is gone.
    #[test]
    fn a_challenge_the_host_no_longer_holds_is_gone() {
        let shown = an_enrolment();
        assert!(matches!(held_now(&[], &shown), Held::Gone));
        let other = held_after(&shown, |held| {
            held.request.confirmation_id = ConfirmationId::new(Uuid::from_bytes([77; 16]));
        });
        assert!(matches!(held_now(&other, &shown), Held::Gone));
    }

    /// An endpoint no other call of this function returns.
    fn an_endpoint() -> EndpointKey {
        DeviceKeys::generate()
            .expect("keys")
            .public_keys()
            .transport
    }

    /// The pairing of the host `host` that this device is `device` in, through `endpoint`.
    fn a_pairing(host: u8, device: u8, endpoint: EndpointKey) -> PairingId {
        PairingId {
            host_device_id: DeviceId::new(Uuid::from_bytes([host; 16])),
            host_endpoint_id: endpoint,
            device_id: DeviceId::new(Uuid::from_bytes([device; 16])),
        }
    }

    /// The sessions that were kept, counted.
    fn kept_sessions(sessions: &Sessions<()>) -> usize {
        lock(&sessions.0).len()
    }

    /// A kept session comes back for the pairing it was opened for and for no other: not for this
    /// device's new identity at the host, and not for the same host and device identities reached
    /// through another endpoint.
    #[test]
    fn k1_a_kept_session_comes_back_only_for_its_own_pairing() {
        let endpoint = an_endpoint();
        let pairing = a_pairing(1, 10, endpoint);
        let sessions = Sessions::<()>::new();
        let kept = Arc::new(());
        sessions.keep(pairing, &kept);
        let back = sessions.session(pairing).expect("its own pairing");
        assert!(Arc::ptr_eq(&back, &kept), "the session that was kept");
        assert!(
            sessions.session(a_pairing(1, 11, endpoint)).is_none(),
            "a session of the earlier pairing serves the pairing that replaced it"
        );
        assert!(
            sessions.session(a_pairing(1, 10, an_endpoint())).is_none(),
            "a session of one endpoint serves the same identities at another"
        );
        assert!(
            sessions.session(a_pairing(2, 10, endpoint)).is_none(),
            "a session of one host serves another"
        );
    }

    /// A lookup for another pairing of the host removes nothing: a review that began under the
    /// earlier pairing can still be under way when a lookup of the later one is made, and the other
    /// way round.
    #[test]
    fn k1_a_lookup_for_another_pairing_removes_nothing() {
        let endpoint = an_endpoint();
        let pairing = a_pairing(1, 10, endpoint);
        let sessions = Sessions::<()>::new();
        let kept = Arc::new(());
        sessions.keep(pairing, &kept);
        let _ = sessions.session(a_pairing(1, 11, endpoint));
        let _ = sessions.session(a_pairing(1, 10, an_endpoint()));
        let back = sessions.session(pairing);
        assert!(
            back.is_some_and(|back| Arc::ptr_eq(&back, &kept)),
            "the session is still kept for its own pairing"
        );
    }

    /// Keeping a session replaces the one the host had for an earlier pairing.
    #[test]
    fn k1_keeping_a_session_replaces_the_one_of_an_earlier_pairing() {
        let endpoint = an_endpoint();
        let (earlier, later) = (a_pairing(1, 10, endpoint), a_pairing(1, 11, endpoint));
        let sessions = Sessions::<()>::new();
        let (first, second) = (Arc::new(()), Arc::new(()));
        sessions.keep(earlier, &first);
        sessions.keep(later, &second);
        assert!(
            sessions.session(earlier).is_none(),
            "the earlier pairing's session was replaced"
        );
        let back = sessions
            .session(later)
            .expect("the later pairing's session");
        assert!(Arc::ptr_eq(&back, &second));
        assert_eq!(kept_sessions(&sessions), 1, "one session for the host");
    }

    /// A session that failed is let go only if it is still the one kept: a later failure report of
    /// an old session never removes its replacement.
    #[test]
    fn k1_an_old_failure_never_removes_a_replacement() {
        let endpoint = an_endpoint();
        let (earlier, later) = (a_pairing(1, 10, endpoint), a_pairing(1, 11, endpoint));
        let sessions = Sessions::<()>::new();
        let (first, second) = (Arc::new(()), Arc::new(()));
        sessions.keep(earlier, &first);
        sessions.keep(later, &second);
        sessions.forget(earlier.host_device_id, &first);
        assert!(
            sessions.session(later).is_some(),
            "the replacement stays after the old session's failure"
        );
        sessions.forget(later.host_device_id, &second);
        assert!(sessions.session(later).is_none(), "the failed session goes");
    }

    /// The clean-up keeps a session only for a pairing that is current: the host's id, its endpoint
    /// and this device's id, all three. A record with the same host and device identities and
    /// another endpoint is another pairing.
    #[test]
    fn k1_the_clean_up_keeps_a_session_only_for_a_current_pairing() {
        let endpoint = an_endpoint();
        let pairing = a_pairing(1, 10, endpoint);
        let kept_for = |pairing: PairingId| {
            let sessions = Sessions::<()>::new();
            sessions.keep(pairing, &Arc::new(()));
            sessions
        };

        let sessions = kept_for(pairing);
        sessions.retain_current(&BTreeSet::from([pairing, a_pairing(2, 20, endpoint)]));
        assert_eq!(kept_sessions(&sessions), 1, "a current pairing keeps it");

        let sessions = kept_for(pairing);
        sessions.retain_current(&BTreeSet::from([a_pairing(1, 10, an_endpoint())]));
        assert_eq!(
            kept_sessions(&sessions),
            0,
            "the same identities through another endpoint are another pairing"
        );

        let sessions = kept_for(pairing);
        sessions.retain_current(&BTreeSet::from([a_pairing(1, 11, endpoint)]));
        assert_eq!(kept_sessions(&sessions), 0, "a new identity at the host");

        let sessions = kept_for(pairing);
        sessions.retain_current(&BTreeSet::from([a_pairing(2, 20, endpoint)]));
        assert_eq!(
            kept_sessions(&sessions),
            0,
            "a host that is no longer owned"
        );

        let sessions = kept_for(pairing);
        sessions.retain_current(&BTreeSet::new());
        assert_eq!(kept_sessions(&sessions), 0, "no host is owned");
    }
}
