//! The computers the account lists, as this application reads them.
//!
//! The account service is not trusted to say which computers a person may reach. A listed row is
//! information for the person and never a way to a computer: it adds no invitation, code, key,
//! address or approval, and no row reaches pairing, a grant, a connection or an owner action. This
//! module is the native side's guard over a list that the client library has read: what it keeps,
//! what it drops, and which kept rows are the ones this device is already paired with. What the
//! page is told of a row holds no key and nothing it could build a request from.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use kr_client::pairing::paired::PairedHost;
use kr_client::services::account::{
    AccountStatus, MachineRemoval, ManagedAccountService, SignedInAccount,
};
use kr_client::services::machines::{
    ListingId, MAX_MACHINES, MachineList, MachineService, MachinesRead, ManagedMachineService,
    OfferedScopes,
};
use kr_client::services::{ManagedRelayLeaseService, ServiceFuture, ServiceHttp};
use kr_crypto::kdf::hmac_sha256;
use kr_crypto::keys::AuthorisationKeyPair;
use kr_crypto::secret::SymmetricKey;
use kr_protocol::scalars::{AuthorisationKey, EndpointKey};
use kr_protocol::service::GatewayOrigin;
use serde::Serialize;

use crate::device::hosts::mark_of;
use crate::error::CommandError;

/// The longest word a listed row may give for its platform.
const MAX_PLATFORM_WORD: usize = 16;

/// What the page is told of a platform no word of the closed map names.
pub const UNKNOWN_PLATFORM: &str = "Computer";

/// The latest time, in UTC milliseconds, that a JavaScript date can hold. The library's reader
/// takes a listed time up to 2^53 - 1, which is more than that, and the page draws a day from the
/// time: a row listed later than this has no day to draw, so the guard drops it.
const MAX_LISTED_AT_MS: u64 = 8_640_000_000_000_000;

/// What a pairing this device holds is compared with a listed row by: the host's authorisation key
/// and the host's endpoint. Nothing else of a pairing is read here.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Pairing {
    host_key: AuthorisationKey,
    endpoint: EndpointKey,
}

impl Pairing {
    /// The pairing whose host has the key `host_key` and the endpoint `endpoint`.
    #[must_use]
    pub const fn new(host_key: AuthorisationKey, endpoint: EndpointKey) -> Self {
        Self { host_key, endpoint }
    }

    /// The two names of the pairing `host`.
    #[must_use]
    pub const fn of(host: &PairedHost) -> Self {
        Self::new(host.host_keys.authorisation, host.host_endpoint_id)
    }
}

impl fmt::Debug for Pairing {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Pairing").finish_non_exhaustive()
    }
}

/// A row of a list that passed the guard. The key and the listing identifier stay on the native
/// side: the page is never given them.
#[derive(Clone, PartialEq, Eq)]
pub struct Kept {
    /// What a remove names at the service.
    pub listing: ListingId,
    /// The computer's authorisation key, as the service lists it.
    pub host_key: AuthorisationKey,
    /// The platform, in the application's own word for it.
    pub platform: &'static str,
    /// What tells this computer from another, from its endpoint; a display aid and nothing else.
    pub mark: String,
    /// True only when one pairing of this device has both the row's key and the row's endpoint.
    pub here: bool,
    /// When the service made the entry, in UTC milliseconds by its clock.
    pub listed_at_ms: u64,
}

impl fmt::Debug for Kept {
    /// What the service did not write: whether the row is paired here, and its time.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Kept")
            .field("here", &self.here)
            .field("listed_at_ms", &self.listed_at_ms)
            .finish_non_exhaustive()
    }
}

/// The word the page is told for a platform word of a listed row: a closed map, never the
/// service's own text. A word that is not one of the three is a computer.
#[must_use]
pub fn platform_of(word: &str) -> &'static str {
    match word {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        _ => UNKNOWN_PLATFORM,
    }
}

/// Whether `word` is a platform word the guard reads: 1 to 16 characters of `a-z`, `0-9`, `_`, `-`.
#[must_use]
pub fn is_platform_word(word: &str) -> bool {
    !word.is_empty()
        && word.len() <= MAX_PLATFORM_WORD
        && word
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

/// Whether `text` is a listing identifier in its one form: a lower-case UUID of 36 characters.
#[must_use]
pub fn is_listing_text(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(place, byte)| {
            if matches!(place, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                matches!(byte, b'0'..=b'9' | b'a'..=b'f')
            }
        })
}

/// What a list comes to once the guard has read it, or none where the list is refused whole.
///
/// Two rules are at work here, and each has its owner.
///
/// The client library's reader owns the rule for an answer that is not what it reads: the answer is
/// refused whole, because a directory of a service that is not trusted is read whole or not at all.
/// The guard says the same where it holds a list that the reader would have refused, so both layers
/// give one result (no list is shown). A list is refused whole for:
///
/// - more than [`MAX_MACHINES`] rows;
/// - a row whose listing identifier or platform word is not in its form;
/// - a row that repeats the host key or the listing identifier of an earlier row of the list, a row
///   that the guard itself drops included.
///
/// The guard owns its own rules, which go row by row. Of the rows of a list that is read:
///
/// - a row listed at a time that a JavaScript date cannot hold (later than `MAX_LISTED_AT_MS`) is
///   dropped;
/// - a row is "paired here" only when one pairing has BOTH the row's host key and its endpoint;
/// - a row with the endpoint of a pairing and another key is dropped: it claims a computer this
///   device is paired with, under a key that is not that computer's;
/// - a row with the key of a pairing and another endpoint stays, and is not paired here: pairing
///   happens at the computer, by its own ceremony, so such a row gives nothing, and where a
///   computer's endpoint has changed the row tells the person what the service now lists.
///
/// The rows keep the order the service gave them. The keys of a row are canonical by their type.
#[must_use]
pub fn guard(list: &MachineList, pairings: &[Pairing]) -> Option<Vec<Kept>> {
    if list.machines.len() > MAX_MACHINES {
        return None;
    }
    let mut keys = HashSet::new();
    let mut listings = HashSet::new();
    let mut kept = Vec::with_capacity(list.machines.len());
    for machine in &list.machines {
        // The reader's rule: a repeat, or a row not in its form, refuses the list whole.
        if !keys.insert(machine.host_key)
            || !listings.insert(machine.listing_id.clone())
            || !is_listing_text(machine.listing_id.as_str())
            || !is_platform_word(&machine.os)
        {
            return None;
        }
        // The guard's own rules, row by row.
        if machine.listed_at_ms > MAX_LISTED_AT_MS {
            continue;
        }
        let here = pairings.contains(&Pairing::new(machine.host_key, machine.endpoint_id));
        if !here
            && pairings
                .iter()
                .any(|pairing| pairing.endpoint == machine.endpoint_id)
        {
            continue;
        }
        kept.push(Kept {
            listing: machine.listing_id.clone(),
            host_key: machine.host_key,
            platform: platform_of(&machine.os),
            mark: mark_of(&machine.endpoint_id),
            here,
            listed_at_ms: machine.listed_at_ms,
        });
    }
    Some(kept)
}

/// The domain of the keyed digest a listed row is named by.
const REFERENCE_DOMAIN: &str = "kalareach listed row reference";

/// How many bytes of the digest a reference keeps: 12, shown as 24 hexadecimal characters.
const REFERENCE_BYTES: usize = 12;

/// A listed row as the page is told of it. It holds no key, no listing identifier and nothing the
/// page could build a request from: the reference names the row to this application, and to no one
/// else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ListedRow {
    /// What the page names the row by when it asks to remove it. It is a keyed digest of the
    /// service, the sign-in that read the list, the computer's key and the listing's identifier, so
    /// a fresh read that still names the same listing gives the same reference and a changed listing
    /// gives another.
    pub reference: String,
    /// The platform, in the application's own word for it.
    pub platform: &'static str,
    /// What tells this computer from another: a display aid, not an identity.
    pub mark: String,
    /// True only when this device is paired with this computer: both its key and its endpoint.
    pub here: bool,
    /// When the service made the entry, in UTC milliseconds by its clock.
    pub listed_at_ms: u64,
}

/// The rows of the latest read, under their references.
struct Latest {
    /// The sign-in that read them, as the account view names it.
    generation: String,
    rows: HashMap<String, ListingId>,
}

/// What [`Listed`] holds: how many reads have started, and the rows that the read which started
/// last has kept. One lock holds both, so a read finds out whether it started last and replaces the
/// rows in one step.
struct Store {
    started: u64,
    latest: Option<Latest>,
}

/// The rows of the latest read of the account's computers, kept under their references.
///
/// The key that makes a reference is made when this is, so a reference means nothing in another run
/// and the page cannot make one. A read takes a number when it starts, and only the read that
/// started last may replace or clear the rows: it replaces the rows of the one before it, and a
/// reference of an earlier read that it does not name again is not found. A read that started
/// earlier and ends later, a failure too, changes nothing that is kept.
pub struct Listed {
    key: SymmetricKey,
    store: Mutex<Store>,
}

impl Listed {
    /// An empty store with a key of its own.
    ///
    /// # Errors
    ///
    /// Returns a local failure when no random key can be made.
    pub fn new() -> Result<Self, CommandError> {
        Ok(Self {
            key: SymmetricKey::random()
                .map_err(|error| CommandError::local_failure(error.to_string()))?,
            store: Mutex::new(Store {
                started: 0,
                latest: None,
            }),
        })
    }

    /// Starts a read and gives its number. The read that has the highest number is the only one
    /// that may [`Self::keep`] or [`Self::clear`] rows.
    pub fn begin(&self) -> u64 {
        let mut store = self.store.lock().expect("the rows lock is not poisoned");
        store.started = store.started.saturating_add(1);
        store.started
    }

    /// The reference of the row of the computer `host_key`, listed as `listing`, read by the
    /// sign-in `generation` from the service at `origin`.
    fn reference(
        &self,
        origin: &str,
        generation: &str,
        host_key: &AuthorisationKey,
        listing: &ListingId,
    ) -> String {
        let mut message = Vec::new();
        for part in [
            REFERENCE_DOMAIN.as_bytes(),
            origin.as_bytes(),
            generation.as_bytes(),
            host_key.as_bytes(),
            listing.as_str().as_bytes(),
        ] {
            let length = u32::try_from(part.len()).expect("a part of a reference is short");
            message.extend_from_slice(&length.to_be_bytes());
            message.extend_from_slice(part);
        }
        hmac_sha256(&self.key, &message).as_bytes()[..REFERENCE_BYTES]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Keeps `kept`, read by the sign-in `generation` from the service at `origin` by the read
    /// numbered `read`, as the latest rows, and gives the page its view of them. A read that did
    /// not start last gives the same view and keeps nothing.
    pub fn keep(
        &self,
        read: u64,
        origin: &str,
        generation: &str,
        kept: Vec<Kept>,
    ) -> Vec<ListedRow> {
        let mut rows = HashMap::with_capacity(kept.len());
        let page = kept
            .into_iter()
            .map(|row| {
                let reference = self.reference(origin, generation, &row.host_key, &row.listing);
                rows.insert(reference.clone(), row.listing);
                ListedRow {
                    reference,
                    platform: row.platform,
                    mark: row.mark,
                    here: row.here,
                    listed_at_ms: row.listed_at_ms,
                }
            })
            .collect();
        let mut store = self.store.lock().expect("the rows lock is not poisoned");
        if store.started == read {
            store.latest = Some(Latest {
                generation: generation.to_owned(),
                rows,
            });
        }
        page
    }

    /// Forgets every row, when the read numbered `read` started last: that read showed none.
    pub fn clear(&self, read: u64) {
        let mut store = self.store.lock().expect("the rows lock is not poisoned");
        if store.started == read {
            store.latest = None;
        }
    }

    /// The listing and the sign-in's generation of the row `reference` names, when the latest read
    /// has such a row.
    #[must_use]
    pub fn find(&self, reference: &str) -> Option<(ListingId, String)> {
        let store = self.store.lock().expect("the rows lock is not poisoned");
        let latest = store.latest.as_ref()?;
        let listing = latest.rows.get(reference)?;
        Some((listing.clone(), latest.generation.clone()))
    }

    /// Forgets the row `reference` names: it was removed.
    pub fn forget(&self, reference: &str) {
        if let Some(latest) = self
            .store
            .lock()
            .expect("the rows lock is not poisoned")
            .latest
            .as_mut()
        {
            latest.rows.remove(reference);
        }
    }
}

/// What a read of the account's computers gave the page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MachinesView {
    /// The service's list, after the guard.
    Listed {
        /// The sign-in that read it, as the signed-in account view names it, so a result for
        /// another sign-in is never shown for this one.
        generation: String,
        /// The rows that stayed, with no key.
        rows: Vec<ListedRow>,
    },
    /// This sign-in was not granted the right to read the list.
    NoScope,
    /// The service does not list computers.
    NotOffered,
    /// The list could not be read, or was not one this application reads.
    CouldNotRead,
    /// No account is signed in.
    SignedOut,
}

/// What a remove of a listed row came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RemovalView {
    /// The service took the remove. The next read of the list shows what stands.
    Removed,
    /// No row of the latest read has that reference: nothing was sent.
    NotListed,
    /// The sign-in is not the one whose read showed the row: nothing was sent.
    AccountChanged,
    /// The remove did not go through, or its outcome is not known.
    Failed,
    /// No account is signed in.
    SignedOut,
}

/// What this application asks of the service's own description of itself: which scopes it offers.
pub trait Offering: Send + Sync {
    /// The scopes the service offers, or why they could not be read.
    fn offered(&self) -> ServiceFuture<'_, OfferedScopes>;
}

impl Offering for ManagedAccountService {
    fn offered(&self) -> ServiceFuture<'_, OfferedScopes> {
        Box::pin(self.offered_scopes())
    }
}

/// A service whose description of itself cannot be read: the read always fails.
///
/// A sign-in then asks for no scope that joins a request only where the service offers it, and a
/// read of the account's computers says that it could not be done.
#[derive(Clone, Copy, Debug, Default)]
pub struct Undescribed;

impl Offering for Undescribed {
    fn offered(&self) -> ServiceFuture<'_, OfferedScopes> {
        Box::pin(async { OfferedScopes::from_metadata(b"") })
    }
}

/// The account's computers: reading the list, guarding it, and removing a row by its reference.
///
/// This is the one way the application reaches the service that keeps the list, and it has two
/// ways in: [`Self::read`] and [`Self::remove`]. The service stays private to it. Nothing here
/// publishes a listing and nothing hands the service or a signer out, so no command and no later
/// caller can publish: only a computer lists itself.
pub struct Machines {
    service: Arc<dyn MachineService>,
    offering: Arc<dyn Offering>,
    origin: String,
    listed: Listed,
}

impl Machines {
    /// The computers of the account at the service at `origin`, read and removed through
    /// `service`, which is told by `offering` what the service offers.
    fn new(
        service: Arc<dyn MachineService>,
        offering: Arc<dyn Offering>,
        origin: &str,
    ) -> Result<Self, CommandError> {
        Ok(Self {
            service,
            offering,
            origin: origin.to_owned(),
            listed: Listed::new()?,
        })
    }

    /// The computers of the account at the managed service at `origin`, reached over `http`, with
    /// the key this computer holds as the one that would sign a request of its own. A read and a
    /// remove carry only the account's token and never ask the key to sign.
    ///
    /// # Errors
    ///
    /// Returns a local failure when no random key can be made.
    pub fn over(
        origin: &GatewayOrigin,
        http: Arc<dyn ServiceHttp>,
        key: AuthorisationKeyPair,
        offering: Arc<dyn Offering>,
    ) -> Result<Self, CommandError> {
        let relay = ManagedRelayLeaseService::new(
            origin.clone(),
            http,
            Arc::new(crate::recovery::DeviceSigner::new(key)),
        );
        Self::new(
            Arc::new(ManagedMachineService::new(Arc::new(relay))),
            offering,
            origin.as_str(),
        )
    }

    /// Reads the account's computers with the sign-in `account` holds, applies the guard against
    /// `pairings`, and keeps the rows that stayed for a remove.
    ///
    /// A read takes a number when it starts. Only the read that started last replaces or clears the
    /// kept rows: where two reads overlap, the one that ends later changes nothing that is kept if
    /// it started earlier, whether it ends with a list or with a failure.
    pub async fn read(&self, account: &SignedInAccount, pairings: &[Pairing]) -> MachinesView {
        let read = self.listed.begin();
        let offered = self.offering.offered().await;
        match account.machines(&*self.service, offered).await {
            Ok(MachinesRead::Listed(listed)) => match guard(&listed.list, pairings) {
                Some(kept) => MachinesView::Listed {
                    rows: self
                        .listed
                        .keep(read, &self.origin, &listed.generation, kept),
                    generation: listed.generation,
                },
                None => {
                    self.listed.clear(read);
                    MachinesView::CouldNotRead
                }
            },
            Ok(MachinesRead::NoScope) => {
                self.listed.clear(read);
                MachinesView::NoScope
            }
            Ok(MachinesRead::NotOffered) => {
                self.listed.clear(read);
                MachinesView::NotOffered
            }
            Err(_) => {
                self.listed.clear(read);
                if no_sign_in_stands(account) {
                    MachinesView::SignedOut
                } else {
                    MachinesView::CouldNotRead
                }
            }
        }
    }

    /// Removes the row `reference` names from the account's list.
    ///
    /// Three steps, and no request goes before the third. A reference that is not among the rows of
    /// the latest read is refused. The sign-in's generation is read again under the account's hold,
    /// in the client library, and a generation other than the one that read the row is refused. Only
    /// then does the request go, with the row's listing identifier.
    pub async fn remove(&self, account: &SignedInAccount, reference: &str) -> RemovalView {
        let Some((listing, generation)) = self.listed.find(reference) else {
            return RemovalView::NotListed;
        };
        match account
            .remove_machine(&*self.service, &listing, &generation)
            .await
        {
            Ok(MachineRemoval::Removed) => {
                self.listed.forget(reference);
                RemovalView::Removed
            }
            Ok(MachineRemoval::AccountChanged) => RemovalView::AccountChanged,
            Err(_) if no_sign_in_stands(account) => RemovalView::SignedOut,
            Err(_) => RemovalView::Failed,
        }
    }
}

/// Whether the account's own state says that no sign-in stands.
///
/// An error's code never says it. The library gives the code `HostNotConfigured` for an account that
/// is signed out, and also for an answer of the service itself (its refusal `NOT_CONFIGURED`), which
/// leaves a standing sign-in standing. A state that cannot be read says nothing either.
fn no_sign_in_stands(account: &SignedInAccount) -> bool {
    matches!(
        account.status(),
        Ok(AccountStatus::SignedOut | AccountStatus::Ended)
    )
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use kr_client::error::Result;
    use kr_client::services::NullService;
    use kr_client::services::account::{
        AccountService, AccountToken, Client, IssuedGrant, MACHINE_LIST_SCOPE, RefreshToken,
    };
    use kr_client::services::machines::{MachineService, ManagedMachineService};
    use kr_client::services::{
        ManagedRelayLeaseService, ServiceFuture, ServiceHeader, ServiceHttp, ServiceHttpAnswer,
        ServiceSigner,
    };
    use kr_crypto::keys::AuthorisationKeyPair;
    use kr_crypto::sign::{SigningTranscript, sign};
    use kr_crypto::store::{MemoryStore, SecretStore};
    use kr_protocol::scalars::{Signature64, to_base64url};
    use kr_protocol::service::{GatewayOrigin, ServiceRequestSigner};

    use super::*;

    /// A service that answers each request with the next body it was given, and keeps what it was
    /// sent: the method and the address of each request, and the body.
    #[derive(Debug, Default)]
    struct Standin {
        /// The status and the body of each answer still to give.
        answers: Mutex<VecDeque<(u16, String)>>,
        sent: Mutex<Vec<(&'static str, String, String)>>,
        /// The names of the headers of each request, in the order the requests came.
        headers: Mutex<Vec<Vec<String>>>,
    }

    impl Standin {
        fn answering(bodies: &[String]) -> Arc<Self> {
            let standin = Arc::new(Self::default());
            for body in bodies {
                standin.push(body);
            }
            standin
        }

        fn push(&self, body: &str) {
            self.push_status(200, body);
        }

        /// An answer with the status `status`.
        fn push_status(&self, status: u16, body: &str) {
            self.answers
                .lock()
                .expect("the answers")
                .push_back((status, body.to_owned()));
        }

        fn answer(
            &self,
            method: &'static str,
            url: &str,
            body: &[u8],
            headers: &[ServiceHeader<'_>],
        ) -> ServiceHttpAnswer {
            self.sent.lock().expect("the record").push((
                method,
                url.to_owned(),
                String::from_utf8_lossy(body).into_owned(),
            ));
            self.headers.lock().expect("the record").push(
                headers
                    .iter()
                    .map(|header| header.name.to_owned())
                    .collect(),
            );
            let (status, body) = self
                .answers
                .lock()
                .expect("the answers")
                .pop_front()
                .expect("the stand-in has an answer for every request");
            ServiceHttpAnswer {
                status,
                body: body.into_bytes(),
            }
        }

        /// How many requests the service was sent.
        fn requests(&self) -> usize {
            self.sent.lock().expect("the record").len()
        }

        /// The addresses of the requests the service was sent, with their methods.
        fn sent(&self) -> Vec<(&'static str, String, String)> {
            self.sent.lock().expect("the record").clone()
        }

        /// The names of the headers of each request the service was sent.
        fn header_names(&self) -> Vec<Vec<String>> {
            self.headers.lock().expect("the record").clone()
        }
    }

    impl ServiceHttp for Standin {
        fn post_json<'a>(
            &'a self,
            url: &'a str,
            body: &'a [u8],
            headers: &'a [ServiceHeader<'a>],
        ) -> ServiceFuture<'a, ServiceHttpAnswer> {
            let answer = self.answer("POST", url, body, headers);
            Box::pin(async move { Ok(answer) })
        }

        fn get_json<'a>(
            &'a self,
            url: &'a str,
            headers: &'a [ServiceHeader<'a>],
        ) -> ServiceFuture<'a, ServiceHttpAnswer> {
            let answer = self.answer("GET", url, &[], headers);
            Box::pin(async move { Ok(answer) })
        }
    }

    /// A host's key, held the way a host holds it: no list request is signed with it. It counts
    /// each call it is given.
    #[derive(Debug)]
    struct Signer {
        pair: AuthorisationKeyPair,
        calls: AtomicUsize,
    }

    impl Signer {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                pair: AuthorisationKeyPair::generate().expect("a key pair"),
                calls: AtomicUsize::new(0),
            })
        }

        /// How many calls the signer was given.
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl ServiceSigner for Signer {
        fn signer(&self) -> ServiceRequestSigner {
            self.calls.fetch_add(1, Ordering::SeqCst);
            ServiceRequestSigner::Host
        }

        fn public_key(&self) -> AuthorisationKey {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.pair.public()
        }

        fn sign(&self, message: &[u8]) -> Result<Signature64> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let transcript = SigningTranscript::from_canonical_bytes(
                ServiceRequestSigner::Host.domain(),
                message.to_vec(),
            )
            .expect("a domain-tagged transcript");
            Ok(sign(&self.pair, &transcript).expect("a signature"))
        }
    }

    fn key(byte: u8) -> AuthorisationKey {
        AuthorisationKey::from_bytes([byte; 32])
    }

    fn endpoint(byte: u8) -> EndpointKey {
        EndpointKey::from_bytes([byte; 32])
    }

    /// One row of the service's answer: the host key and the endpoint are `[n; 32]` and
    /// `[m; 32]`, and the listing identifier is made from `n`.
    fn row(n: u8, m: u8, os: &str) -> String {
        row_at(n, m, os, 1_790_000_000_000_u64 + u64::from(n))
    }

    /// The same row, listed at `listed_at_ms`.
    fn row_at(n: u8, m: u8, os: &str, listed_at_ms: u64) -> String {
        format!(
            r#"{{"listing_id":"{n:08x}-0000-4000-8000-{n:012x}","host_key":"{}","endpoint_id":"{}","os":"{os}","listed_at_ms":{listed_at_ms}}}"#,
            to_base64url(&[n; 32]),
            to_base64url(&[m; 32]),
        )
    }

    /// The service's whole answer to a read of the list made of `rows`.
    fn list_answer(rows: &[String]) -> String {
        format!(
            r#"{{"ok":true,"data":{{"machines":[{}],"read_at_ms":1790251200000}}}}"#,
            rows.join(",")
        )
    }

    /// The service's answer to a remove: an empty object.
    fn removed_answer() -> String {
        r#"{"ok":true,"data":{}}"#.to_owned()
    }

    /// The client library's routes over `standin`, with `signer` as the key that signs.
    fn service_signing(standin: &Arc<Standin>, signer: &Arc<Signer>) -> Arc<ManagedMachineService> {
        let relay = ManagedRelayLeaseService::new(
            GatewayOrigin::new("https://reach.kala.to").expect("an origin"),
            Arc::clone(standin) as Arc<dyn ServiceHttp>,
            Arc::clone(signer) as Arc<dyn ServiceSigner>,
        );
        Arc::new(ManagedMachineService::new(Arc::new(relay)))
    }

    /// The client library's routes over `standin`.
    fn service_over(standin: &Arc<Standin>) -> Arc<ManagedMachineService> {
        service_signing(standin, &Signer::new())
    }

    /// The list that the client library reads from an answer made of `rows`: the guard is given
    /// what the reader gives, as it is in the application.
    async fn read(rows: &[String]) -> MachineList {
        let standin = Standin::answering(&[list_answer(rows)]);
        let token = AccountToken::new("the-access-token").expect("a token");
        service_over(&standin)
            .list(&token)
            .await
            .expect("the list is one the reader reads")
    }

    /// The host keys of the rows that stayed, as the first byte of each.
    fn first_bytes(kept: &[Kept]) -> Vec<u8> {
        kept.iter().map(|row| row.host_key.as_bytes()[0]).collect()
    }

    #[tokio::test]
    async fn a_row_is_paired_here_only_when_both_its_key_and_its_endpoint_are_a_pairings() {
        let list = read(&[
            row(1, 11, "macos"),
            row(2, 12, "linux"),
            row(3, 13, "linux"),
        ])
        .await;
        let pairings = [
            Pairing::new(key(1), endpoint(11)),
            Pairing::new(key(3), endpoint(99)),
        ];
        let kept = guard(&list, &pairings).expect("a list within the bound");
        assert_eq!(first_bytes(&kept), [1, 2, 3]);
        // Both of the first row are a pairing's; the second is a computer this device does not
        // hold; the third has a pairing's key at another endpoint, which is no pairing.
        assert_eq!(
            kept.iter().map(|row| row.here).collect::<Vec<_>>(),
            [true, false, false]
        );
    }

    #[tokio::test]
    async fn a_row_with_a_pairings_endpoint_and_another_key_is_dropped() {
        let list = read(&[
            row(1, 11, "macos"),
            row(2, 11, "macos"),
            row(3, 13, "linux"),
        ])
        .await;
        let pairings = [Pairing::new(key(1), endpoint(11))];
        let kept = guard(&list, &pairings).expect("a list within the bound");
        assert_eq!(first_bytes(&kept), [1, 3]);
        assert!(kept[0].here);
        assert!(!kept[1].here);
        // With no pairing the same list is whole: the drop is the pairing's endpoint named under
        // another key and nothing else.
        let whole = guard(&list, &[]).expect("a list within the bound");
        assert_eq!(first_bytes(&whole), [1, 2, 3]);
        assert!(whole.iter().all(|row| !row.here));
    }

    #[tokio::test]
    async fn a_row_with_a_pairings_key_at_another_endpoint_stays_and_is_not_paired_here() {
        let list = read(&[row(1, 21, "macos"), row(2, 12, "linux")]).await;
        // The pairing holds the first row's key at the endpoint 11; the service lists that key at
        // the endpoint 21, and no pairing has the endpoint 21.
        let pairings = [Pairing::new(key(1), endpoint(11))];
        let kept = guard(&list, &pairings).expect("a list within the bound");
        assert_eq!(first_bytes(&kept), [1, 2]);
        assert_eq!(
            kept.iter().map(|row| row.here).collect::<Vec<_>>(),
            [false, false]
        );
        assert_eq!(kept[0].mark, mark_of(&endpoint(21)));
    }

    #[tokio::test]
    async fn a_list_of_the_most_rows_is_kept_and_one_more_is_refused_whole() {
        let rows: Vec<String> = (1..=32).map(|n| row(n, n + 100, "linux")).collect();
        let mut list = read(&rows).await;
        assert_eq!(guard(&list, &[]).expect("32 rows").len(), 32);
        let mut extra = list.machines[0].clone();
        extra.host_key = key(200);
        list.machines.push(extra);
        assert_eq!(list.machines.len(), MAX_MACHINES + 1);
        assert!(guard(&list, &[]).is_none());
    }

    #[tokio::test]
    async fn a_repeated_host_key_or_listing_refuses_the_list_whole() {
        let list = read(&[row(1, 11, "macos"), row(2, 12, "linux")]).await;
        assert_eq!(
            first_bytes(&guard(&list, &[]).expect("a list with no repeat")),
            [1, 2]
        );
        // A row with the first row's key and the second's listing, one with a new key and the
        // first's listing, and one with the second row's key and a new listing: the reader refuses
        // each of them, and so does the guard.
        let mut same_key = list.machines[0].clone();
        same_key.listing_id = list.machines[1].listing_id.clone();
        let mut same_listing = list.machines[0].clone();
        same_listing.host_key = key(7);
        let mut same_key_again = list.machines[1].clone();
        same_key_again.endpoint_id = endpoint(55);
        for (name, repeat) in [
            ("a key", same_key),
            ("a listing", same_listing),
            ("a key at another endpoint", same_key_again),
        ] {
            let mut repeated = list.clone();
            repeated.machines.push(repeat);
            assert!(guard(&repeated, &[]).is_none(), "{name}");
        }
    }

    #[tokio::test]
    async fn a_repeat_of_a_row_the_guard_drops_refuses_the_list_whole() {
        const LATEST: u64 = 8_640_000_000_000_000;
        let mut list = read(&[row_at(1, 11, "macos", LATEST + 1), row(2, 12, "linux")]).await;
        assert_eq!(
            first_bytes(&guard(&list, &[]).expect("a list with no repeat")),
            [2]
        );
        let mut again = list.machines[0].clone();
        again.listed_at_ms = 0;
        list.machines.push(again);
        assert!(guard(&list, &[]).is_none());
    }

    #[tokio::test]
    async fn a_row_with_a_platform_word_out_of_its_form_refuses_the_list_whole() {
        for word in ["", "Linux", "mac os", "abcdefghijklmnopq", "a.b", "é"] {
            assert!(!is_platform_word(word), "{word:?}");
            // The reader refuses such a word, so the row is made as the reader would give a good
            // one and the word is put in after: the guard says what the reader says.
            let mut one = read(&[row(5, 15, "linux"), row(6, 16, "macos")]).await;
            one.machines[0].os = word.to_owned();
            assert!(guard(&one, &[]).is_none(), "{word:?}");
        }
        for word in ["a", "a-z_0-9-abcdefgh", "freebsd"] {
            assert!(is_platform_word(word), "{word:?}");
            let mut one = read(&[row(5, 15, "linux")]).await;
            one.machines[0].os = word.to_owned();
            assert_eq!(
                guard(&one, &[]).expect("a list within the bound").len(),
                1,
                "{word:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_row_listed_after_the_latest_time_a_date_holds_is_dropped() {
        // A JavaScript date holds 8,640,000,000,000,000 milliseconds at most; the reader takes
        // a time up to 2^53 - 1, so the guard is the check that stands between the two.
        const FIGURE: u64 = 8_640_000_000_000_000;
        let list = read(&[
            row_at(1, 11, "macos", FIGURE),
            row_at(2, 12, "linux", FIGURE + 1),
            row_at(3, 13, "linux", (1 << 53) - 1),
            row_at(4, 14, "windows", 0),
        ])
        .await;
        let kept = guard(&list, &[]).expect("a list within the bound");
        assert_eq!(first_bytes(&kept), [1, 4]);
        assert_eq!(kept[0].listed_at_ms, FIGURE);
    }

    #[test]
    fn a_listing_identifier_is_a_lower_case_uuid_and_nothing_else() {
        assert!(is_listing_text("0a1b2c3d-0000-4000-8000-0123456789ab"));
        for text in [
            "",
            "0A1B2C3D-0000-4000-8000-0123456789AB",
            "0a1b2c3d00004000800001234567890abcde",
            "0a1b2c3-d000-4000-8000-0123456789ab",
            "0a1b2c3d-0000-4000-8000-0123456789a",
            "0a1b2c3d-0000-4000-8000-0123456789abc",
            "0a1b2c3d_0000_4000_8000_0123456789ab",
            "0a1b2c3d-0000-4000-8000-0123456789ag",
        ] {
            assert!(!is_listing_text(text), "{text:?}");
        }
    }

    #[tokio::test]
    async fn the_platform_is_told_by_a_closed_map_and_never_by_the_services_word() {
        let list = read(&[
            row(1, 11, "macos"),
            row(2, 12, "linux"),
            row(3, 13, "windows"),
            row(4, 14, "freebsd"),
            row(5, 15, "ios"),
            row(6, 16, "a-z_0-9-abcdefgh"),
        ])
        .await;
        let kept = guard(&list, &[]).expect("a list within the bound");
        assert_eq!(
            kept.iter().map(|row| row.platform).collect::<Vec<_>>(),
            [
                "macOS",
                "Linux",
                "Windows",
                UNKNOWN_PLATFORM,
                UNKNOWN_PLATFORM,
                UNKNOWN_PLATFORM
            ]
        );
        assert_eq!(platform_of("MACOS"), UNKNOWN_PLATFORM);
        assert_eq!(platform_of(""), UNKNOWN_PLATFORM);
    }

    /// The account of a device that signed in with `scopes`.
    async fn signed_in(scopes: &[&str], refresh: &str) -> Arc<SignedInAccount> {
        let account = Arc::new(SignedInAccount::new(
            Arc::new(NullService) as Arc<dyn AccountService>,
            Arc::new(MemoryStore::new()) as Arc<dyn SecretStore>,
            Client::Desktop,
        ));
        keep(&account, scopes, refresh).await;
        account
    }

    /// A sign-in that replaces the one the account holds.
    async fn keep(account: &SignedInAccount, scopes: &[&str], refresh: &str) {
        let issued = IssuedGrant {
            access_token: AccountToken::new(format!("{refresh}-access")).expect("a token"),
            expires_in_seconds: 600,
            refresh_token: RefreshToken::new(refresh).expect("a token"),
            scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            subject: "account-1".to_owned(),
            client: Client::Desktop,
        };
        account
            .commit(issued, "a-nonce", || Some(()))
            .await
            .expect("a sign-in");
    }

    /// The scopes the stand-in service says it offers.
    struct Offers(Vec<&'static str>);

    impl Offering for Offers {
        fn offered(&self) -> ServiceFuture<'_, OfferedScopes> {
            let document = serde_json::json!({ "scopes_supported": self.0 }).to_string();
            Box::pin(async move { OfferedScopes::from_metadata(document.as_bytes()) })
        }
    }

    /// The computers of an account at a service that `offering` describes, over `standin`.
    fn machines_with(standin: &Arc<Standin>, offering: Arc<dyn Offering>) -> Machines {
        Machines::new(service_over(standin), offering, "https://reach.kala.to").expect("a key")
    }

    /// The same, at a service that offers the list.
    fn machines_over(standin: &Arc<Standin>) -> Machines {
        machines_with(standin, Arc::new(Offers(vec![MACHINE_LIST_SCOPE])))
    }

    /// The rows a read gave, whatever else it said.
    async fn rows_of(machines: &Machines, account: &SignedInAccount) -> Vec<ListedRow> {
        match machines.read(account, &[]).await {
            MachinesView::Listed { rows, .. } => rows,
            other => panic!("a list: {other:?}"),
        }
    }

    /// What the page is told of `kept`, read by a read that starts now and is the last.
    fn told(listed: &Listed, origin: &str, generation: &str, kept: Vec<Kept>) -> Vec<ListedRow> {
        listed.keep(listed.begin(), origin, generation, kept)
    }

    #[tokio::test]
    async fn a_reference_is_the_same_for_one_listing_and_changes_with_each_part_of_it() {
        let list = read(&[row(1, 11, "macos"), row(2, 12, "linux")]).await;
        let kept = guard(&list, &[]).expect("a list within the bound");
        let listed = Listed::new().expect("a key");
        let first = told(&listed, "https://a.example", "gen-1", kept.clone());
        assert_eq!(
            first,
            told(&listed, "https://a.example", "gen-1", kept.clone())
        );
        assert_ne!(first[0].reference, first[1].reference);
        assert_eq!(first[0].reference.len(), 2 * REFERENCE_BYTES);
        assert!(
            first[0]
                .reference
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        );

        let mut another_listing = kept.clone();
        another_listing[0].listing = kept[1].listing.clone();
        let mut another_key = kept.clone();
        another_key[0].host_key = key(9);
        for (name, changed) in [
            (
                "sign-in",
                told(&listed, "https://a.example", "gen-2", kept.clone()),
            ),
            (
                "service",
                told(&listed, "https://b.example", "gen-1", kept.clone()),
            ),
            (
                "listing",
                told(&listed, "https://a.example", "gen-1", another_listing),
            ),
            (
                "key",
                told(&listed, "https://a.example", "gen-1", another_key),
            ),
            (
                "process",
                told(
                    &Listed::new().expect("a key"),
                    "https://a.example",
                    "gen-1",
                    kept.clone(),
                ),
            ),
        ] {
            assert_ne!(changed[0].reference, first[0].reference, "{name}");
        }
    }

    #[tokio::test]
    async fn the_page_is_told_of_a_row_with_no_key_and_no_identifier() {
        let list = read(&[row(1, 11, "macos")]).await;
        let kept = guard(&list, &[Pairing::new(key(1), endpoint(11))]).expect("a list");
        let rows = told(
            &Listed::new().expect("a key"),
            "https://a.example",
            "gen-1",
            kept,
        );
        let told = serde_json::to_value(&rows).expect("json");
        let members: Vec<&str> = told[0]
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            members,
            ["here", "listed_at_ms", "mark", "platform", "reference"]
        );
        let text = told.to_string();
        assert!(!text.contains(&to_base64url(&[1; 32])), "{text}");
        assert!(!text.contains(&to_base64url(&[11; 32])), "{text}");
        assert!(!text.contains("00000001-0000"), "{text}");
    }

    #[tokio::test]
    async fn a_remove_of_a_reference_not_among_the_latest_rows_sends_nothing() {
        let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let standin = Standin::answering(&[
            list_answer(&[row(1, 11, "macos")]),
            list_answer(&[row(2, 12, "linux")]),
        ]);
        let machines = machines_over(&standin);
        assert_eq!(
            machines.remove(&account, "0123456789abcdef01234567").await,
            RemovalView::NotListed,
            "before any read"
        );
        let earlier = rows_of(&machines, &account).await;
        assert_eq!(standin.requests(), 1, "the read alone");
        let mut near = earlier[0].reference.clone();
        near.replace_range(0..1, if near.starts_with('0') { "1" } else { "0" });
        for reference in [near.as_str(), "nonsense", ""] {
            assert_eq!(
                machines.remove(&account, reference).await,
                RemovalView::NotListed,
                "{reference:?}"
            );
        }
        // A later read that names another listing replaces the rows: the reference of the
        // earlier read is no longer one.
        let later = rows_of(&machines, &account).await;
        assert_ne!(earlier[0].reference, later[0].reference);
        assert_eq!(
            machines.remove(&account, &earlier[0].reference).await,
            RemovalView::NotListed
        );
        assert_eq!(standin.requests(), 2, "the two reads alone: no remove left");
    }

    #[tokio::test]
    async fn a_remove_after_the_account_changed_sends_nothing() {
        let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let standin = Standin::answering(&[list_answer(&[row(1, 11, "macos")])]);
        let machines = machines_over(&standin);
        let rows = rows_of(&machines, &account).await;
        keep(&account, &["openid", MACHINE_LIST_SCOPE], "grant-b").await;
        assert_eq!(
            machines.remove(&account, &rows[0].reference).await,
            RemovalView::AccountChanged
        );
        assert_eq!(standin.requests(), 1, "the read alone: no remove left");
    }

    #[tokio::test]
    async fn a_remove_of_a_listed_row_sends_one_request_naming_its_listing_and_forgets_it() {
        let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let standin = Standin::answering(&[list_answer(&[row(1, 11, "macos")]), removed_answer()]);
        let machines = machines_over(&standin);
        let rows = rows_of(&machines, &account).await;
        assert_eq!(
            machines.remove(&account, &rows[0].reference).await,
            RemovalView::Removed
        );
        let sent = standin.sent();
        assert_eq!(sent.len(), 2, "the read and the one remove");
        assert_eq!(sent[1].0, "POST");
        assert!(sent[1].1.ends_with("/api/machines/remove"), "{}", sent[1].1);
        assert!(sent[1].2.contains("00000001-0000-4000-8000-000000000001"));
        assert_eq!(
            machines.remove(&account, &rows[0].reference).await,
            RemovalView::NotListed,
            "a row that was removed is not listed"
        );
        assert_eq!(standin.requests(), 2);
    }

    #[tokio::test]
    async fn a_read_that_cannot_go_sends_no_request_and_says_why() {
        let with = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let without = signed_in(&["openid"], "grant-b").await;
        let nobody = SignedInAccount::new(
            Arc::new(NullService) as Arc<dyn AccountService>,
            Arc::new(MemoryStore::new()) as Arc<dyn SecretStore>,
            Client::Desktop,
        );
        let offers = || Arc::new(Offers(vec![MACHINE_LIST_SCOPE])) as Arc<dyn Offering>;
        let offers_no_list = || Arc::new(Offers(vec!["openid"])) as Arc<dyn Offering>;
        let standin = Standin::answering(&[]);
        let cases = [
            (
                "the sign-in lacks the scope",
                offers(),
                &*without,
                MachinesView::NoScope,
            ),
            (
                "the service does not offer it",
                offers_no_list(),
                &*with,
                MachinesView::NotOffered,
            ),
            (
                "the service does not offer it and the sign-in lacks it",
                offers_no_list(),
                &*without,
                MachinesView::NotOffered,
            ),
            (
                "the service's description cannot be read",
                Arc::new(Undescribed) as Arc<dyn Offering>,
                &*with,
                MachinesView::CouldNotRead,
            ),
            (
                "no account is signed in",
                offers(),
                &nobody,
                MachinesView::SignedOut,
            ),
        ];
        for (name, offering, account, expected) in cases {
            let machines = machines_with(&standin, offering);
            assert_eq!(machines.read(account, &[]).await, expected, "{name}");
        }
        assert_eq!(standin.requests(), 0, "no request went for any of them");
    }

    /// A description of the service that cannot be read, with the error code `code`.
    struct Refuses(kr_protocol::error::ErrorCode);

    impl Offering for Refuses {
        fn offered(&self) -> ServiceFuture<'_, OfferedScopes> {
            let code = self.0;
            Box::pin(async move {
                Err(kr_client::error::ClientError::refusal(
                    code,
                    kr_client::shown::Shown::said("the service's description was not found"),
                ))
            })
        }
    }

    #[tokio::test]
    async fn a_read_is_signed_out_only_where_the_account_says_no_sign_in_stands() {
        let with = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let nobody = SignedInAccount::new(
            Arc::new(NullService) as Arc<dyn AccountService>,
            Arc::new(MemoryStore::new()) as Arc<dyn SecretStore>,
            Client::Desktop,
        );
        // The library gives this code for an account that is signed out, and also for a service
        // whose description cannot be found: the first is signed out, the second is not.
        let standin = Standin::answering(&[]);
        let machines = machines_with(
            &standin,
            Arc::new(Refuses(kr_protocol::error::ErrorCode::HostNotConfigured)),
        );
        assert_eq!(machines.read(&with, &[]).await, MachinesView::CouldNotRead);
        assert_eq!(machines.read(&nobody, &[]).await, MachinesView::SignedOut);
        assert_eq!(standin.requests(), 0, "no request went for either");
    }

    #[tokio::test]
    async fn a_remove_the_service_refuses_is_failed_and_only_a_signed_out_account_says_otherwise() {
        let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let standin = Standin::answering(&[list_answer(&[row(1, 11, "macos")])]);
        // The service's own refusal: the library gives the code of a host that is not configured
        // for it, and a standing sign-in stays standing.
        standin.push_status(
            503,
            r#"{"ok":false,"error":{"code":"NOT_CONFIGURED","message":"It is not configured."}}"#,
        );
        let machines = machines_over(&standin);
        let rows = rows_of(&machines, &account).await;
        assert_eq!(
            machines.remove(&account, &rows[0].reference).await,
            RemovalView::Failed
        );
        assert_eq!(standin.requests(), 2, "the read and the one remove");
        account
            .sign_out(|| Ok::<(), ()>(()))
            .await
            .expect("the store is changed")
            .expect("the sign-out stands");
        assert_eq!(
            machines.remove(&account, &rows[0].reference).await,
            RemovalView::SignedOut
        );
    }

    #[tokio::test]
    async fn a_read_that_shows_no_list_forgets_the_rows_of_the_read_before() {
        let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let one = || list_answer(&[row(1, 11, "macos")]);
        let too_many: Vec<String> = (1..=33).map(|n| row(n, n + 100, "linux")).collect();
        let standin = Standin::answering(&[
            one(),
            "not a list".to_owned(),
            one(),
            list_answer(&too_many),
            one(),
        ]);
        let machines = machines_over(&standin);
        let reference = rows_of(&machines, &account).await[0].reference.clone();

        // An answer that is no list.
        assert_eq!(
            machines.read(&account, &[]).await,
            MachinesView::CouldNotRead
        );
        assert_eq!(
            machines.remove(&account, &reference).await,
            RemovalView::NotListed
        );
        assert_eq!(standin.requests(), 2, "the two reads alone");

        // The same listing read again has the same reference, so the row is found again.
        assert_eq!(rows_of(&machines, &account).await[0].reference, reference);

        // One row more than the application shows.
        assert_eq!(
            machines.read(&account, &[]).await,
            MachinesView::CouldNotRead
        );
        assert_eq!(
            machines.remove(&account, &reference).await,
            RemovalView::NotListed
        );
        assert_eq!(standin.requests(), 4, "the four reads alone");

        // A sign-in that no longer holds the scope.
        assert_eq!(rows_of(&machines, &account).await[0].reference, reference);
        keep(&account, &["openid"], "grant-b").await;
        assert_eq!(machines.read(&account, &[]).await, MachinesView::NoScope);
        assert_eq!(
            machines.remove(&account, &reference).await,
            RemovalView::NotListed
        );
        assert_eq!(standin.requests(), 5, "the five reads alone");
    }

    /// A description of the service whose first call waits until it is let go, so a read that
    /// starts first is held where a read that starts later passes.
    struct HoldsFirst {
        calls: AtomicUsize,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    impl HoldsFirst {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                entered: tokio::sync::Notify::new(),
                release: tokio::sync::Notify::new(),
            })
        }
    }

    impl Offering for HoldsFirst {
        fn offered(&self) -> ServiceFuture<'_, OfferedScopes> {
            let first = self.calls.fetch_add(1, Ordering::SeqCst) == 0;
            let document =
                serde_json::json!({ "scopes_supported": [MACHINE_LIST_SCOPE] }).to_string();
            Box::pin(async move {
                if first {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                OfferedScopes::from_metadata(document.as_bytes())
            })
        }
    }

    /// Two reads of one holder that overlap: the first starts and is held, the second starts and
    /// runs to its end, and then the first is let go. The service gets the second read's request
    /// first. Gives the holder, then what the first and the second read told.
    async fn two_overlapping_reads(
        first_answer: String,
        second_answer: String,
    ) -> (Machines, MachinesView, MachinesView) {
        let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let standin = Standin::answering(&[second_answer, first_answer]);
        let hold = HoldsFirst::new();
        let machines = machines_with(&standin, Arc::clone(&hold) as Arc<dyn Offering>);
        let first = machines.read(&account, &[]);
        let second = async {
            hold.entered.notified().await;
            let told = machines.read(&account, &[]).await;
            hold.release.notify_one();
            told
        };
        let (first, second) = tokio::time::timeout(Duration::from_secs(20), async {
            tokio::join!(first, second)
        })
        .await
        .expect("both reads end");
        (machines, first, second)
    }

    /// The rows a read told, whatever else it said.
    fn rows_told(view: MachinesView) -> Vec<ListedRow> {
        match view {
            MachinesView::Listed { rows, .. } => rows,
            other => panic!("a list: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_read_that_started_earlier_and_fails_later_clears_nothing() {
        let (machines, first, second) =
            two_overlapping_reads("not a list".to_owned(), list_answer(&[row(2, 12, "linux")]))
                .await;
        assert_eq!(first, MachinesView::CouldNotRead);
        let rows = rows_told(second);
        assert!(
            machines.listed.find(&rows[0].reference).is_some(),
            "the rows of the read that started last stay"
        );
    }

    #[tokio::test]
    async fn a_read_that_started_earlier_and_ends_later_keeps_nothing_of_its_list() {
        let (machines, first, second) = two_overlapping_reads(
            list_answer(&[row(1, 11, "macos")]),
            list_answer(&[row(2, 12, "linux")]),
        )
        .await;
        let earlier = rows_told(first);
        let later = rows_told(second);
        assert_ne!(earlier[0].reference, later[0].reference);
        assert!(machines.listed.find(&later[0].reference).is_some());
        assert!(
            machines.listed.find(&earlier[0].reference).is_none(),
            "the list of the read that started first does not replace the later one"
        );
    }

    #[tokio::test]
    async fn the_read_that_started_last_replaces_and_clears_the_kept_rows() {
        let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let standin = Standin::answering(&[
            list_answer(&[row(1, 11, "macos")]),
            list_answer(&[row(2, 12, "linux")]),
            "not a list".to_owned(),
        ]);
        let machines = machines_over(&standin);
        let one = rows_of(&machines, &account).await;
        let two = rows_of(&machines, &account).await;
        assert!(machines.listed.find(&one[0].reference).is_none());
        assert!(machines.listed.find(&two[0].reference).is_some());
        assert_eq!(
            machines.read(&account, &[]).await,
            MachinesView::CouldNotRead
        );
        assert!(machines.listed.find(&two[0].reference).is_none());
    }

    #[tokio::test]
    async fn the_list_and_the_remove_make_their_requests_and_never_call_the_signer() {
        let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let standin = Standin::answering(&[list_answer(&[row(1, 11, "macos")]), removed_answer()]);
        let signer = Signer::new();
        let machines = Machines::new(
            service_signing(&standin, &signer),
            Arc::new(Offers(vec![MACHINE_LIST_SCOPE])),
            "https://reach.kala.to",
        )
        .expect("a key");
        let rows = rows_of(&machines, &account).await;
        assert_eq!(
            machines.remove(&account, &rows[0].reference).await,
            RemovalView::Removed
        );
        let sent = standin.sent();
        assert_eq!(sent.len(), 2, "the read and the one remove");
        assert!(sent[0].1.ends_with("/api/machines"), "{}", sent[0].1);
        assert!(sent[1].1.ends_with("/api/machines/remove"), "{}", sent[1].1);
        assert_eq!(signer.calls(), 0, "no call reached the signer");
        // The count is not blind: a call that is made is counted.
        let _ = ServiceSigner::public_key(&*signer);
        assert_eq!(signer.calls(), 1);
    }

    #[tokio::test]
    async fn the_holder_over_a_device_key_sends_the_accounts_token_and_no_signature() {
        let account = signed_in(&["openid", MACHINE_LIST_SCOPE], "grant-a").await;
        let standin = Standin::answering(&[list_answer(&[row(1, 11, "macos")]), removed_answer()]);
        let machines = Machines::over(
            &GatewayOrigin::new("https://reach.kala.to").expect("an origin"),
            Arc::clone(&standin) as Arc<dyn ServiceHttp>,
            AuthorisationKeyPair::generate().expect("a key pair"),
            Arc::new(Offers(vec![MACHINE_LIST_SCOPE])),
        )
        .expect("a holder");
        let rows = rows_of(&machines, &account).await;
        assert_eq!(
            machines.remove(&account, &rows[0].reference).await,
            RemovalView::Removed
        );
        let sent = standin.sent();
        assert_eq!(sent.len(), 2, "the read and the one remove");
        assert_eq!(sent[0].0, "GET");
        assert!(
            sent[0].1.starts_with("https://reach.kala.to/"),
            "{}",
            sent[0].1
        );
        assert!(sent[0].1.ends_with("/api/machines"), "{}", sent[0].1);
        assert_eq!(sent[1].0, "POST");
        assert!(sent[1].1.ends_with("/api/machines/remove"), "{}", sent[1].1);
        assert_eq!(
            standin.header_names(),
            vec![vec!["authorization".to_owned()]; 2],
            "each request carries the account's token and nothing that the device's key signed"
        );
    }

    #[tokio::test]
    async fn a_kept_row_prints_neither_a_key_nor_an_identifier() {
        let list = read(&[row(1, 11, "macos")]).await;
        let kept = guard(&list, &[]).expect("a list within the bound");
        let printed = format!("{:?} {:?}", kept[0], Pairing::new(key(1), endpoint(11)));
        assert!(!printed.contains(&to_base64url(&[1; 32])), "{printed}");
        assert!(!printed.contains("00000001-0000"), "{printed}");
    }
}
