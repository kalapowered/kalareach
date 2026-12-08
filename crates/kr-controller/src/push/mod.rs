//! The host's side of notification delivery.
//!
//! `kr-delivery` is the producer and the store. This module is where it meets the rest of the
//! daemon: the environment's delivery journal lives in the daemon's own state directory, the
//! outbox is driven on the daemon's cadence, and the one seam that opens a socket is here rather
//! than in a crate that otherwise touches nothing outside its own file.
//!
//! | Part | What it owns |
//! | --- | --- |
//! | [`DeliveryModule`] | The journal, the producer, and the pass that drives the outbox |
//! | [`runtime`] | The loop that runs recovery at start and a pass on every tick |
//! | [`transport`] | The one managed transport per origin every exchange goes through |
//! | [`client`] | Presenting a notification to the gateway its credential names |
//! | [`status`] | Asking that gateway what became of one, by its identifier |
//! | [`forget`] | Asking that gateway to delete what it still holds for one, on a person's request |
//! | [`credentials`] | The bearer this host delivers under |
//! | [`gateways`] | The gateways a credential may name, and the transports that reach only those |
//! | [`sender`] | Renewing and revoking it through the gateway's two-step signed exchanges |
//! | [`external`] | The sender every external destination is handed to, and delivering to a webhook |
//! | [`chat`] | Delivering to Slack, Discord and Telegram, and the shape of their credentials |
//! | [`mail`] | Submitting mail over TLS under the owner's account, and the shape of an address |
//! | [`mailbox`] | Putting the encrypted object a preview refers to in its device's mailbox |
//! | [`secrets`] | Keeping an external destination's credential in the host's secret store |
//! | [`authority`] | What an external destination's grant lets its recipient read |
//!
//! # What this daemon serves, and what it calls
//!
//! The four `push.*` methods are `ServiceClient` methods: a caller makes them **to** a gateway.
//! Two of them are the installation's - registering a token and issuing a sender authorisation -
//! and reach the gateway from the phone. Two are this host's, `push.sender.renew` and
//! `push.sender.revoke`, signed with the host key under the one managed-service signature,
//! `ServiceRequestSignature`; both are in [`sender`].
//!
//! Two methods are *served* to a paired device over its authenticated channel:
//! `device.preview_key.update` registers or rotates the notification-preview key section 16 gives
//! it ([`DeliveryModule::update_preview_key`]), and `device.push.register` hands the host the
//! delivery credential the device's installation was issued, which makes the device a destination
//! (`Controller::device_push_register`).

use std::path::Path;
use std::sync::Mutex;

use kr_delivery::destination::{
    CredentialStamp, DeliveryRule, Destination, DestinationId, DestinationKind, DestinationRecord,
    PreviewKeys, PushDestination,
};
use kr_delivery::external::ExternalSender;
use kr_delivery::journal::{
    Claim, ClaimedDelivery, DeliveryJournal, DeliveryState, DestinationRemoval, DueDelivery,
    Transition,
};
#[cfg(any(test, feature = "testing"))]
use kr_delivery::preview;
use kr_delivery::producer::{Producer, RecipientAuthority};
use kr_delivery::push::{DeliveryStatus, NextAction, PushSender, SenderCredentials, StatusAnswer};
use kr_delivery::signal_limits::{SignalCause, SignalPush};
use kr_ipc::paths::EnvironmentPaths;
use kr_protocol::delivery::DestinationSecret;
use kr_protocol::ids::PushSenderRecordId;
#[cfg(any(test, feature = "testing"))]
use kr_protocol::method::Method;
use kr_protocol::push::{PushDeliveryCredential, PushDeliveryRequest};
use kr_protocol::scalars::{NotificationPreviewKey, TimestampMs};

use crate::error::{ControllerError, Result};

/// What the tests before a claimed delivery leaves found.
enum Leave {
    /// The delivery was settled as cancelled, and nothing leaves.
    No,
    /// The delivery may leave: the signal that caused it, when one did, so that the wait it is for
    /// is asked about once more directly before the send.
    Yes(Option<SignalPush>),
}

pub mod authority;
pub mod chat;
pub mod client;
pub mod credentials;
pub mod external;
pub mod forget;
pub mod gateways;
pub mod mail;
pub mod mailbox;
pub mod runtime;
pub mod secrets;
pub mod sender;
pub mod status;
pub mod transport;

/// Takes back from the host's secret store the delivery credential of every push destination that
/// has a rule, so a restarted daemon delivers under the bearer it had and can still ask its
/// gateway about what it sent.
///
/// A destination whose credential is not kept holds none: it is delivered to once its device
/// registers again, and until then its notifications settle as revoked, which is what a host that
/// holds no credential for an authorisation says. A destination put out of service by a rejected
/// token keeps its rule and the authorisation behind it, and so its credential, as it does while
/// the daemon runs: it is delivered nothing, and the host can still ask the gateway what became of
/// what it sent and to delete what it holds. A destination an unpairing or a removal ended (it
/// has no rule), and an authorisation the host owes the gateway a revocation of, take nothing
/// back, and the item either has in the store is removed: a host that stopped between ending a
/// destination and deleting its item would otherwise renew a credential for a device that is no
/// longer paired. A store that will not delete one is reported and the start goes on, because
/// nothing loads that item; a store that cannot be read stops the start, as one that cannot say
/// whether privacy mode is on does.
///
/// # Errors
///
/// Returns [`ControllerError::Storage`] when the journal or the secret store cannot be read.
pub fn load_held_credentials(
    delivery: &DeliveryModule,
    credentials: &credentials::HeldCredentials,
) -> Result<usize> {
    let storage = |detail| ControllerError::Storage {
        operation: "read a delivery credential",
        detail,
    };
    let (destinations, owed) = delivery.with(|producer| {
        Ok((
            producer.journal().destinations().map_err(unavailable)?,
            producer.journal().owed_revocations().map_err(unavailable)?,
        ))
    })?;
    // The items of authorisations being revoked go first. A store that will not delete one is
    // reported and the start goes on: nothing loads or renews it, and the sweep that pays the debt
    // deletes it when the store will.
    for sender_record_id in &owed {
        forget_at_start(credentials, *sender_record_id);
    }
    let mut loaded = 0;
    for destination in destinations {
        let Some(push) = destination.as_push() else {
            continue;
        };
        if destination.rule.is_none() || owed.contains(&push.sender_record_id) {
            forget_at_start(credentials, push.sender_record_id);
            continue;
        }
        if credentials.load(push.sender_record_id).map_err(storage)? {
            loaded += 1;
        }
    }
    Ok(loaded)
}

/// Lets go of an authorisation's credential at a start, and reports a secret store that will not
/// give its item up instead of stopping the start for it.
fn forget_at_start(
    credentials: &credentials::HeldCredentials,
    sender_record_id: PushSenderRecordId,
) {
    if let Err(detail) = credentials.forget(sender_record_id) {
        eprintln!(
            "kr-controller: a delivery credential could not be removed from the secret store: \
             {detail}"
        );
    }
}

/// The origin of the push gateway KalaReach runs, section 16's "Workers push gateway".
///
/// A paired device may always name it in a credential it hands this host. It may name no other
/// unless the host's configuration document lists it ([`gateways::AllowedGateways`]). The origin a
/// credential carries is where this host sends every notification, status question and renewal
/// under it, so a device that could name any origin could make the host post to an address of its
/// choosing: its own server, or a service on this host's network. A gateway of an installation's
/// own is one a host delivers through when its owner lists it.
pub const OFFICIAL_GATEWAY_ORIGIN: &str = kr_protocol::service::OFFICIAL_GATEWAY_ORIGIN;

/// The gateway this daemon delivers through, read once when it starts.
///
/// [`OFFICIAL_GATEWAY_ORIGIN`] in every shipped build. A suite that stands the managed service up
/// on this machine gives the daemon that service's origin for the length of one start, as it does
/// for the account service (`testing::with_account_origin`), so a credential issued by a gateway
/// under test is one the host accepts and every request the host makes under it goes there.
#[cfg(not(any(test, feature = "testing")))]
#[must_use]
pub fn gateway_origin_for_start() -> String {
    OFFICIAL_GATEWAY_ORIGIN.to_owned()
}

/// The gateway this daemon delivers through, or the one a suite stood the managed service at.
#[cfg(any(test, feature = "testing"))]
#[must_use]
pub fn gateway_origin_for_start() -> String {
    crate::testing::account_origin().unwrap_or_else(|| OFFICIAL_GATEWAY_ORIGIN.to_owned())
}

/// What asking the gateway about a credential a device handed over came to, when it did not
/// confirm it.
///
/// The difference is the device's: a refusal is the gateway's own answer about this credential,
/// and asking again with it is asking again for the same refusal; a question that was not asked,
/// or not answered as the gateway answers, says nothing about the credential and may be asked
/// again, and one this host held back to keep the gateway's allowances for what is owed is asked
/// again later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirmation {
    /// The gateway refused: it holds no authorisation for this host's key under that identifier,
    /// or the bearer is not an active authorisation's.
    Refused(String),
    /// No answer that says either way: nobody answered, or the answer was not the gateway's.
    NotAsked(String),
    /// The gateway was not asked because this host allows itself no more such questions for now,
    /// from this device or from all of them. Asking again later is answered.
    Limited(String),
}

/// How far ahead of this host's clock a credential's issue time may be: the clocks of a phone and
/// a host differ, and a credential issued a moment from now is not a stale one.
const CREDENTIAL_ISSUE_SKEW_MS: u64 = 5 * 60 * 1000;

/// Checks the credential a paired device hands this host before the gateway is asked about it.
///
/// This is the part of the check that needs no one's word: the gateway is the official one or one
/// the host's configuration lists, the credential lasts no longer than section 16 allows, it is
/// not past its expiry and it was not issued in the future, and the installation it names is the
/// one the device's own authorisation key names. That key is the one the host recorded when it
/// paired the device, and an installation is the hash of the key it authenticates with, so a
/// device cannot hand over another device's installation. What the gateway holds, the
/// authorisation, this host's key and whether the bearer still works, only the gateway can say
/// ([`runtime::DeliveryRuntime::confirm`]).
///
/// # Errors
///
/// Returns [`ControllerError::InvalidArgument`] naming the rule the credential broke, and never
/// the credential.
pub fn check_offered_credential(
    credential: &PushDeliveryCredential,
    device_authorisation: &kr_protocol::scalars::AuthorisationKey,
    now_ms: u64,
    gateways: &gateways::AllowedGateways,
) -> Result<()> {
    if !gateways.allows(credential.gateway_origin.as_str()) {
        return Err(ControllerError::InvalidArgument(
            "this host delivers notifications through the KalaReach push gateway and the ones \
             its configuration lists, and the credential names another"
                .to_owned(),
        ));
    }
    if credential.installation_id != kr_protocol::service::installation_id(device_authorisation) {
        return Err(ControllerError::InvalidArgument(
            "the credential is for an installation that is not this device's own".to_owned(),
        ));
    }
    if !credential.lifetime_within_maximum() {
        return Err(ControllerError::InvalidArgument(
            "a delivery credential lasts at most 30 days".to_owned(),
        ));
    }
    if now_ms >= credential.expires_at_ms.get() {
        return Err(ControllerError::InvalidArgument(
            "the credential has expired; its installation requests a new authorisation".to_owned(),
        ));
    }
    if credential.issued_at_ms.get() > now_ms.saturating_add(CREDENTIAL_ISSUE_SKEW_MS) {
        return Err(ControllerError::InvalidArgument(
            "the credential was issued in the future".to_owned(),
        ));
    }
    Ok(())
}

/// The file the environment's delivery journal lives in.
pub const DELIVERY_JOURNAL: &str = "delivery.sqlite3";

/// How many deliveries of each kind one pass takes out of the outbox: sends, and status questions
/// about notifications the gateway is holding.
pub const MAX_PASS: usize = 32;

/// How many owed revocations one sweep asks about.
const REVOCATIONS_PER_SWEEP: usize = 16;

/// How long a revocation the gateway does not take is asked for: the life of a delivery credential.
const REVOCATION_PATIENCE_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// How many times a revocation is asked for at least before it is given up.
const REVOCATION_MIN_ATTEMPTS: u32 = 3;

/// The soonest a delivery waiting out a renewal's wait is looked at again, in milliseconds.
const RENEWAL_LOOK_AT_LEAST_MS: u64 = 1_000;

/// The latest a delivery waiting out a renewal's wait is looked at again, in milliseconds: a
/// device can end the wait at any moment by handing over a bearer, and the delivery then goes out
/// at the next look.
const RENEWAL_LOOK_AT_MOST_MS: u64 = 10_000;

/// How long after an unsettled attempt a revocation is asked for again: five minutes, doubling
/// each time, to at most six hours.
fn revocation_backoff_ms(attempts: u32) -> u64 {
    const FIRST_MS: u64 = 5 * 60 * 1000;
    const LONGEST_MS: u64 = 6 * 60 * 60 * 1000;
    FIRST_MS
        .saturating_mul(1_u64 << attempts.min(16))
        .min(LONGEST_MS)
}

/// Where one pass reads the time.
///
/// A pass blocks: it opens a connection, waits for a gateway and waits for a destination, and the
/// clock it started with says nothing about the moment it comes back. Section 16 stops at expiry,
/// so the time is read again immediately before each dispatch and again as soon as each answer
/// arrives, and both readings come from here. A fixed instant is a closure over one, which is what
/// makes a schedule reproducible in a test without the pass ever holding a stale figure.
pub trait Clock {
    /// The current time, in UTC milliseconds.
    fn now_ms(&self) -> u64;

    /// Milliseconds on a clock that only moves forward, from an origin of its own.
    ///
    /// Rates are counted on this reading and never on [`Clock::now_ms`]. A host's clock can be set
    /// back or forward: an allowance counted on it would stop for as long as it read behind, and
    /// fill again each time it was set forward.
    fn steady_ms(&self) -> u64;
}

/// A closure is a test's clock. Its one reading is both the time and the steady reading, as on a
/// clock nobody corrects; a test that sets the time apart from the steady reading gives a clock of
/// its own.
impl<F: Fn() -> u64> Clock for F {
    fn now_ms(&self) -> u64 {
        self()
    }

    fn steady_ms(&self) -> u64 {
        self()
    }
}

/// The host's own clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| {
                u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
            })
    }

    /// The time since this process first asked, on the monotonic clock. Every reading is measured
    /// from that one origin, so however often it is read, no reading loses the time before it.
    fn steady_ms(&self) -> u64 {
        static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        u64::try_from(
            ORIGIN
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_millis(),
        )
        .unwrap_or(u64::MAX)
    }
}

/// The delivery service for one environment.
#[derive(Debug)]
pub struct DeliveryModule {
    producer: Mutex<Producer>,
    secrets: secrets::DestinationSecrets,
    /// The privacy state every exchange with a destination is admitted under: a send, and a
    /// question about one. The environment's privacy record publishes into it
    /// ([`crate::privacy::EnvironmentPrivacy::open`]); until something does, it is generation 0 with
    /// privacy mode off, which is what an environment that never turned privacy mode on is.
    privacy: crate::privacy::PrivacyState,
    /// What puts the encrypted object a preview refers to in its device's mailbox, once the
    /// composition root has one. Until it does, a preview's object is not placed anywhere and the
    /// push is presented as it always was.
    placer: std::sync::OnceLock<std::sync::Arc<dyn mailbox::ObjectPlacer>>,
    /// What says, where a push that an agent's signal caused is to leave, whether its item still
    /// stands. Until the composition root has one, no such push leaves: nothing says that the wait
    /// is still there.
    standing: std::sync::OnceLock<std::sync::Arc<dyn kr_delivery::signal_limits::SignalStanding>>,
    /// The gateways a credential may name, once the composition root has them. A revocation owed
    /// at an origin outside them is a gateway that was taken out of the list, and is asked for
    /// until it is made; one owed at an allowed origin is given up as it always was.
    gateways: std::sync::OnceLock<std::sync::Arc<gateways::AllowedGateways>>,
    /// Where this host's own tests stop a key registration before it asks its admission, and
    /// again once the journal has taken it. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    key_write: [crate::attention::Pause; 3],
    /// Where this host's own tests stop the sweep of owed revocations once it has an answer for a
    /// debt and before it settles the debt. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    before_a_debt_is_settled: crate::attention::Pause,
    /// Where this host's own tests stop the move of the gateway list once the journal's lock is
    /// held and before the list moves. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    while_the_gateways_move: crate::attention::Pause,
}

/// What storing one destination's credential did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredSecret {
    /// Whether a destination of the credential's kind is configured and enabled under the
    /// identifier, and so sends with it from now on.
    pub in_force: bool,
}

impl DeliveryModule {
    /// Opens the environment's delivery journal beside the daemon's other state, keeping external
    /// destinations' credentials in `secrets`.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError`] when the journal cannot be opened.
    pub fn open(
        paths: &EnvironmentPaths,
        preview_key: kr_crypto::keys::NotificationPreviewKeyPair,
        mailbox_key: kr_crypto::keys::StoredEnvelopeKeyPair,
        secrets: secrets::DestinationSecrets,
    ) -> Result<Self> {
        Self::open_at(
            &paths.state_dir().join(DELIVERY_JOURNAL),
            preview_key,
            mailbox_key,
            secrets,
        )
    }

    /// Opens the delivery journal at one path.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError`] when the journal cannot be opened.
    pub fn open_at(
        path: &Path,
        preview_key: kr_crypto::keys::NotificationPreviewKeyPair,
        mailbox_key: kr_crypto::keys::StoredEnvelopeKeyPair,
        secrets: secrets::DestinationSecrets,
    ) -> Result<Self> {
        let journal = DeliveryJournal::open(path).map_err(unavailable)?;
        let producer = Producer::new(journal, preview_key, mailbox_key).map_err(unavailable)?;
        Ok(Self {
            producer: Mutex::new(producer),
            secrets,
            privacy: crate::privacy::PrivacyState::default(),
            placer: std::sync::OnceLock::new(),
            standing: std::sync::OnceLock::new(),
            gateways: std::sync::OnceLock::new(),
            #[cfg(feature = "testing")]
            key_write: Default::default(),
            #[cfg(feature = "testing")]
            before_a_debt_is_settled: Default::default(),
            #[cfg(feature = "testing")]
            while_the_gateways_move: Default::default(),
        })
    }

    /// Attaches the gateways a credential may name, which decide whether an owed revocation is
    /// ever given up.
    ///
    /// Once. Returns false when they were already attached.
    pub fn attach_gateways(&self, gateways: std::sync::Arc<gateways::AllowedGateways>) -> bool {
        self.gateways.set(gateways).is_ok()
    }

    /// Makes `listed` the gateways in force, in the journal's lock. This is the one way the set
    /// moves.
    ///
    /// The sweep of owed revocations decides in that lock whether a debt may be given up, and it
    /// never gives one up for a gateway that is not in force. The list moves under the same lock,
    /// so a change of the list is never between the sweep's reading of it and its settling of a
    /// debt. It moves the set attached here, which is the one the sweep reads, so a set the sweep
    /// does not read cannot be moved by mistake.
    ///
    /// # Panics
    ///
    /// Panics when no gateways are attached: the composition root attaches them when it builds the
    /// service, and a move before that would leave the sweep reading a list nobody moved.
    pub fn replace_gateways(&self, listed: &[String]) {
        let gateways = self
            .gateways
            .get()
            .expect("the gateways are attached when the delivery service is built");
        let _journal = self
            .producer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        #[cfg(feature = "testing")]
        self.while_the_gateways_move.wait();
        gateways.replace(listed);
    }

    /// Attaches what places the encrypted objects previews refer to.
    ///
    /// Once: the mailbox service is the composition root's decision, made at startup from the
    /// configuration document. Returns false when one was already attached.
    pub fn attach_placer(&self, placer: std::sync::Arc<dyn mailbox::ObjectPlacer>) -> bool {
        self.placer.set(placer).is_ok()
    }

    /// Attaches what says whether the item of an agent's signal still stands when its push is to
    /// leave.
    ///
    /// Once: the attention store is the composition root's decision. Returns false when one was
    /// already attached.
    pub fn attach_standing(
        &self,
        standing: std::sync::Arc<dyn kr_delivery::signal_limits::SignalStanding>,
    ) -> bool {
        self.standing.set(standing).is_ok()
    }

    /// Stops the next key registration before it asks its admission. Returns the end that says it
    /// has arrived and the end that lets it go.
    #[cfg(feature = "testing")]
    pub fn pause_before_key_write(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.key_write[0].arm()
    }

    /// Stops the next key registration once the journal has taken it, before the device directory
    /// is completed.
    #[cfg(feature = "testing")]
    pub fn pause_after_key_write(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.key_write[1].arm()
    }

    /// Stops the sweep of owed revocations once it has an answer for the next debt and before it
    /// settles that debt. Returns the end that says it has arrived and the end that lets it go.
    #[cfg(feature = "testing")]
    pub fn pause_before_a_debt_is_settled(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.before_a_debt_is_settled.arm()
    }

    /// Stops the next move of the gateway list once the journal's lock is held and before the list
    /// moves. Returns the end that says it has arrived and the end that lets it go.
    #[cfg(feature = "testing")]
    pub fn pause_while_the_gateways_move(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.while_the_gateways_move.arm()
    }

    /// Whether another thread holds the journal's lock now.
    #[cfg(feature = "testing")]
    pub fn journal_is_held(&self) -> bool {
        matches!(
            self.producer.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    }

    /// Stops the next destination write after everything it reads has been read and before its
    /// admission is asked inside the journal's write. Returns the end that says it has arrived
    /// and the end that lets it go.
    #[cfg(feature = "testing")]
    pub fn pause_before_destination_write(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.key_write[2].arm()
    }

    /// Returns the privacy state this module's exchanges are admitted under, for the environment's
    /// privacy record to publish into.
    #[must_use]
    pub const fn privacy_state(&self) -> &crate::privacy::PrivacyState {
        &self.privacy
    }

    /// Returns true when this module serves `method`.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn serves(method: Method) -> bool {
        matches!(
            method,
            Method::DevicePreviewKeyUpdate
                | Method::DeliveryDestinationConfigure
                | Method::DeliveryDestinationRemove
                | Method::DeliveryDestinationSecretSet
        )
    }

    /// Keeps the credential one external destination sends with in the host's secret store.
    ///
    /// The credential goes to the secret store and nowhere else: not to the journal, whose record
    /// gets a random stamp in its place, and not to anything this returns. A destination of the
    /// credential's kind already configured under the identifier sends with the new credential
    /// from now on, and its stamp changes with it, which is a new binding: a notification admitted
    /// while it sent with the credential being replaced is not sent with this one. Under an
    /// identifier nothing is configured under, or one configured as another kind, the credential
    /// waits for a destination of its kind to be configured there; configuring a kind that sends
    /// with no credential deletes it.
    ///
    /// The store is written first and the journal second. A host that stops between the two has a
    /// credential whose stamp the record does not carry yet, and a pass refuses to send with a
    /// credential whose stamp is not the record's, so nothing reaches the new destination under the
    /// old binding.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when the secret store or the journal cannot be
    /// written.
    pub fn store_secret(
        &self,
        destination_id: &DestinationId,
        secret: &DestinationSecret,
    ) -> Result<StoredSecret> {
        let kind = DestinationKind::for_credential(secret.kind());
        self.with(|producer| {
            let stamp = self.secrets.put(destination_id, secret)?;
            let record = producer
                .journal_mut()
                .set_destination_credential(destination_id, kind, &stamp)
                .map_err(unavailable)?;
            Ok(StoredSecret {
                in_force: record.is_some_and(|record| record.enabled),
            })
        })
    }

    /// Removes one destination, and the credential kept for it with it.
    ///
    /// The credential goes first. A destination whose credential cannot be deleted stays
    /// configured and the removal says why; one whose record cannot then be written has no
    /// credential left to send with, so nothing more reaches it, and the removal can be asked for
    /// again. Everything queued for it is taken back in the journal's own transaction
    /// ([`DeliveryJournal::remove_destination`]).
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when the secret store or the journal cannot be written.
    pub fn remove(
        &self,
        destination_id: &DestinationId,
        now_ms: u64,
    ) -> Result<DestinationRemoval> {
        self.with(|producer| {
            self.secrets.remove(destination_id)?;
            producer
                .journal_mut()
                .remove_destination(destination_id, now_ms)
                .map_err(unavailable)
        })
    }

    /// Runs one caller against the producer.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when another task left the lock poisoned.
    pub fn with<T>(&self, run: impl FnOnce(&mut Producer) -> Result<T>) -> Result<T> {
        let mut producer = self.producer.lock().map_err(|_| ControllerError::Storage {
            operation: "use the delivery journal",
            detail: "another task left its lock poisoned".to_owned(),
        })?;
        run(&mut producer)
    }

    /// Records or rotates one paired device's notification-preview key.
    ///
    /// Section 16, paragraph 5: the key is registered through the paired device's authenticated
    /// channel, carries a purpose and a revision, and is used for preview envelopes only. The
    /// caller has already authenticated the device; what this does is record the key against the
    /// destination and bound what rotation leaves behind.
    ///
    /// A revision that is not ahead of the one recorded is refused: a replay of an older
    /// registration would otherwise put a retired key back into service.
    ///
    /// `admitted` is the admission the registration carries, asked once the journal's lock is held
    /// and everything the registration is checked against has been read, immediately before the
    /// write. A registration that writes nothing, because the one recorded is the same, is not
    /// asked about. Returns whether the journal was written, which is what tells the caller whether
    /// the registration has begun.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] when the revision does not move forward, what
    /// `admitted` refuses with, and [`ControllerError::Storage`] when the journal cannot be
    /// written.
    pub fn update_preview_key(
        &self,
        destination_id: &DestinationId,
        key: NotificationPreviewKey,
        revision: u64,
        now_ms: u64,
        admitted: &dyn Fn() -> Result<()>,
    ) -> Result<bool> {
        self.with(|producer| {
            let journal = producer.journal_mut();
            journal
                .forget_expired_preview_keys(now_ms)
                .map_err(unavailable)?;
            let mut record = journal
                .destination(destination_id)
                .map_err(unavailable)?
                .ok_or_else(|| {
                    ControllerError::InvalidArgument(format!(
                        "{destination_id} is not a destination this host has configured"
                    ))
                })?;
            let Destination::Push(push) = &mut record.destination else {
                return Err(ControllerError::InvalidArgument(
                    "a notification-preview key belongs to a paired device".to_owned(),
                ));
            };
            if push.preview_keys.revision == revision && push.preview_keys.current == key {
                // The registration already recorded. A device whose answer was lost sends the
                // same one again, and the same registration twice is one registration.
                return Ok(false);
            }
            if revision <= push.preview_keys.revision {
                return Err(ControllerError::InvalidArgument(format!(
                    "revision {revision} does not follow the recorded revision {}",
                    push.preview_keys.revision
                )));
            }
            push.preview_keys.forget_expired(now_ms);
            if let Some(previous) = push.preview_keys.retained_previous(now_ms) {
                return Err(ControllerError::InvalidArgument(format!(
                    "earlier preview key revision {} is still retired with unexpired notifications until {}; overlapping rotation is refused until earlier notifications expire",
                    previous.revision,
                    previous.retired_until_ms.get()
                )));
            }
            // What the previous key has to outlive: the furthest expiry among the notifications
            // already sealed to it. Provider-queued and unknown outcomes can still arrive, so
            // they count as outstanding alongside unsettled outbox rows.
            let outstanding = journal
                .deliveries()
                .map_err(unavailable)?
                .into_iter()
                .filter(|delivery| {
                    delivery.destination_id == *destination_id
                        && delivery.state.may_still_arrive()
                        && delivery.expires_at_ms.get() > now_ms
                })
                .map(|delivery| delivery.expires_at_ms.get())
                .max()
                .map(TimestampMs::new);
            push.preview_keys = push.preview_keys.rotated(key, revision, outstanding);
            #[cfg(feature = "testing")]
            self.key_write[0].wait();
            // Asked once the journal's write lock is held and everything the write reads has been
            // read, so a wait for another writer counts against the admission too.
            let mut refused = None;
            journal
                .configure_destination_if(&record, || match admitted() {
                    Ok(()) => true,
                    Err(refusal) => {
                        refused = Some(refusal);
                        false
                    }
                })
                .map_err(unavailable)?;
            if let Some(refusal) = refused {
                return Err(refusal);
            }
            #[cfg(feature = "testing")]
            self.key_write[1].wait();
            Ok(true)
        })
    }

    /// Takes one destination out of service after the provider rejected its token.
    ///
    /// The record is the binding the rejection was about. An identifier can name another
    /// installation by the time a rejection arrives, and disabling that one would take a
    /// destination out of service over an answer that was never about it.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when the journal cannot be written.
    pub fn disable(&self, record: &DestinationRecord) -> Result<()> {
        let digest = record.binding_digest();
        self.with(|producer| {
            producer
                .journal_mut()
                .disable_destination(&record.id, &digest)
                .map_err(unavailable)?;
            Ok(())
        })
    }

    /// Records a destination: a paired device, a webhook, or a Slack, Discord, Telegram or email
    /// destination.
    ///
    /// Section 25 documents all five external kinds. A webhook's address is where it sends and
    /// nothing more, and it is checked here the way the managed transport checks it. Each of the
    /// other four sends with a credential kept in this host's secret store - a Slack or Discord
    /// webhook address is itself a bearer secret, Telegram sends through a bot token and email
    /// through a mail submission account - and a destination's endpoint is never a credential. So
    /// one of those kinds is configured only once its credential is kept under the identifier, and
    /// the record is given the stamp that credential was stored with, whatever the caller put
    /// there: the record names the credential it actually sends with. Its endpoint and its retry
    /// claim are checked for its kind ([`external::check_destination`]).
    ///
    /// A destination that sends with no credential replaces whatever was configured under its
    /// identifier, and a credential kept for what it replaced goes with it.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] for a webhook address this host will not send
    /// to, an endpoint or a retry claim its kind does not take, or a credentialed kind with no
    /// credential of its kind kept under the identifier, and [`ControllerError::Storage`] when the
    /// secret store or the journal cannot be read or written.
    #[cfg(any(test, feature = "testing"))]
    pub fn configure(&self, record: &DestinationRecord) -> Result<()> {
        self.configure_if(record, &|| Ok(())).map(|_| ())
    }

    /// Records a destination as `Self::configure` does, asking `admitted` once the journal's
    /// write lock is held and everything the write reads has been read, immediately before the
    /// row is written. Returns whether it wrote.
    ///
    /// # Errors
    ///
    /// Returns what `Self::configure` returns, and what `admitted` refuses with.
    pub fn configure_if(
        &self,
        record: &DestinationRecord,
        admitted: &dyn Fn() -> Result<()>,
    ) -> Result<bool> {
        self.configure_owing(record, admitted, None)
    }

    /// Records a destination as [`Self::configure_if`] does and, in the same write, that this host
    /// owes the gateway a revocation of `owing`'s authorisation at its origin, as of its time.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::configure_if`] returns.
    pub fn configure_owing(
        &self,
        record: &DestinationRecord,
        admitted: &dyn Fn() -> Result<()>,
        owing: Option<(PushSenderRecordId, &str, u64)>,
    ) -> Result<bool> {
        self.write_destination(record, None, admitted, owing)
    }

    /// Records a destination of a credentialed kind as [`Self::configure_if`] does, with the
    /// credential it sends with: the record names a stamp, and the credential is kept under that
    /// stamp once the record is written.
    ///
    /// The record goes first, so a write the admission or the journal refuses has touched nothing:
    /// a destination being replaced goes on sending with the credential it had, to where it was
    /// configured to send, and a refused first configuration leaves no credential kept. The two
    /// writes are not one, though. A host that stops between the record and the credential, or a
    /// store that then refuses the credential, leaves a destination whose record names a stamp the
    /// store does not hold, and a pass refuses to send with a credential whose stamp is not the
    /// record's, so such a destination sends nothing until its credential is handed over again.
    /// A store that refuses the credential after it has written it (a failure of its last
    /// step) leaves one that sends, though the caller is told it may not.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] when the credential is not one this
    /// destination's kind sends with, what [`Self::configure_if`] returns, and
    /// [`ControllerError::Storage`] when the record was written and the credential could not be.
    pub fn configure_with_secret_if(
        &self,
        record: &DestinationRecord,
        secret: &DestinationSecret,
        admitted: &dyn Fn() -> Result<()>,
    ) -> Result<bool> {
        self.write_destination(record, Some(secret), admitted, None)
    }

    fn write_destination(
        &self,
        record: &DestinationRecord,
        new_secret: Option<&DestinationSecret>,
        admitted: &dyn Fn() -> Result<()>,
        owing: Option<(PushSenderRecordId, &str, u64)>,
    ) -> Result<bool> {
        let mut record = record.clone();
        if let Destination::External(external) = &mut record.destination {
            if external.kind.credential().is_none() {
                external::webhook_origin(&external.endpoint)
                    .map_err(ControllerError::InvalidArgument)?;
            }
            external::check_destination(external).map_err(ControllerError::InvalidArgument)?;
        }
        self.with(|producer| {
            // A credential kept for what this replaces goes after the write, not before: a write
            // the admission then refuses leaves the old destination with the credential it sends
            // with, and one that stops between the two leaves a credential nothing reads.
            let mut forget_old_secret = false;
            // The credential this configuration brings, kept under the stamp the record names
            // once the record is written, and not before.
            let mut bringing: Option<(&DestinationSecret, CredentialStamp)> = None;
            match &mut record.destination {
                Destination::External(external) => match external.kind.credential() {
                    Some(kind) => {
                        if let Some(secret) = new_secret {
                            if secret.kind() != kind {
                                return Err(ControllerError::InvalidArgument(format!(
                                    "a {kind} destination sends with a {kind} credential"
                                )));
                            }
                            let stamp = CredentialStamp::fresh();
                            external.credential = Some(stamp.clone());
                            bringing = Some((secret, stamp));
                        } else {
                            let held = self.secrets.get(&record.id)?.ok_or_else(|| {
                                ControllerError::InvalidArgument(format!(
                                    "a {kind} destination sends with a credential this host \
                                     keeps in its secret store, and none is kept under {}: hand \
                                     it over with the configuration, or with \
                                     delivery.destination.secret.set first",
                                    record.id
                                ))
                            })?;
                            if held.secret.kind() != kind {
                                return Err(ControllerError::InvalidArgument(format!(
                                    "the credential kept under {} is for a {} destination, not a \
                                     {kind} one",
                                    record.id,
                                    held.secret.kind()
                                )));
                            }
                            external.credential = Some(held.stamp);
                        }
                    }
                    None => {
                        if new_secret.is_some() {
                            return Err(ControllerError::InvalidArgument(
                                "a webhook sends with no credential".to_owned(),
                            ));
                        }
                        external.credential = None;
                        forget_old_secret = true;
                    }
                },
                // A paired device replaces whatever was configured under its identifier, and a
                // credential kept for what it replaced goes with it.
                Destination::Push(_) => forget_old_secret = true,
            }
            let mut refused = None;
            #[cfg(feature = "testing")]
            self.key_write[2].wait();
            let wrote = producer
                .journal_mut()
                .configure_destination_owing(
                    &record,
                    || match admitted() {
                        Ok(()) => true,
                        Err(refusal) => {
                            refused = Some(refusal);
                            false
                        }
                    },
                    owing,
                )
                .map_err(unavailable);
            let wrote = match wrote {
                Ok(true) => true,
                other => {
                    if let Some(refusal) = refused {
                        return Err(refusal);
                    }
                    other?
                }
            };
            if wrote {
                if let Some((secret, stamp)) = &bringing
                    && let Err(error) = self.secrets.put_stamped(&record.id, secret, stamp)
                {
                    return Err(ControllerError::Storage {
                        operation: "keep a destination's credential",
                        detail: format!(
                            "the destination was configured and may send nothing until its \
                             credential is kept: hand it over again ({error})"
                        ),
                    });
                }
                if forget_old_secret && let Err(error) = self.secrets.remove(&record.id) {
                    eprintln!(
                        "kr-controller: a credential kept for a destination it replaced could \
                         not be removed: {error}"
                    );
                }
            }
            Ok(wrote)
        })
    }

    /// Builds a push destination record from what a pairing produced.
    #[must_use]
    pub fn push_destination(
        id: DestinationId,
        push: PushDestination,
        rule: DeliveryRule,
        now_ms: u64,
    ) -> DestinationRecord {
        DestinationRecord {
            id,
            destination: Destination::Push(Box::new(push)),
            rule: Some(rule),
            enabled: true,
            configured_at_ms: TimestampMs::new(now_ms),
        }
    }

    /// Gives the producer the reading of the process's steady clock that the pass about to be made
    /// tests the session limits of an agent's signals at: the clock the dispatch counts them on.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when the producer cannot be reached.
    pub fn observe_steady(&self, steady_ms: u64) -> Result<()> {
        self.with(|producer| {
            producer.observe_steady(steady_ms);
            Ok(())
        })
    }

    /// Produces from every event this journal took and has not produced from, which is how a
    /// notification is built from an announcement the producer took: the take commits the event
    /// with its notice, and this builds from the notice, so a pass that stopped between the two
    /// finishes it on the next without a restart.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when the journal cannot be read or written.
    pub fn finish_pending(&self, authority: &dyn RecipientAuthority, now_ms: u64) -> Result<usize> {
        self.with(|producer| {
            let destinations = producer.journal().destinations().map_err(unavailable)?;
            let produced = producer
                .finish_pending(&destinations, authority, now_ms)
                .map_err(unavailable)?;
            Ok(produced.admitted + produced.collapsed)
        })
    }

    /// Finishes what a restart found unfinished.
    ///
    /// Two things, in order: events this journal took and produced nothing from, which the cursor
    /// has already passed; and attempts that were on the wire when this host stopped, whose
    /// outcome nobody knows. Section 24 resumes only what is still authorised, so the caller says
    /// which destinations still are.
    ///
    /// The events are finished a page at a time, in the order they were taken, until every one
    /// has been visited: a notice this build cannot read stays pending, where a person can see it,
    /// and the events after it are still reached.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when the journal cannot be written.
    pub fn reconcile(
        &self,
        destinations: &[DestinationRecord],
        authority: &dyn RecipientAuthority,
        still_authorised: &dyn Fn(&DestinationId) -> bool,
        now_ms: u64,
    ) -> Result<usize> {
        self.with(|producer| {
            let journal = producer.journal_mut();
            journal.expire_overdue(now_ms).map_err(unavailable)?;
            journal
                .forget_expired_preview_keys(now_ms)
                .map_err(unavailable)?;
            producer
                .finish_pending(destinations, authority, now_ms)
                .map_err(unavailable)?;
            let reconciled = producer
                .reconcile(still_authorised, now_ms)
                .map_err(unavailable)?;
            Ok(reconciled.len())
        })
    }

    /// Asks the gateway what became of the deliveries whose outcome nobody knows and whose next
    /// question is due, at most `limit` of them and for no longer than `budget`.
    ///
    /// Section 23 keeps `OUTCOME_UNKNOWN` out of the automatic loop, so nothing here ever sends.
    /// The question carries the notification identifier and no request, on a route that answers
    /// from what the gateway recorded: asking cannot deliver the notification, which is what makes
    /// it safe to ask at all. An answer the gateway does not have, and a question nobody answered,
    /// both leave the record exactly where it was - outstanding, uncertain, and listed among the
    /// copies this host cannot account for.
    ///
    /// The gateway counts these questions against an hourly allowance, so they are rationed: the
    /// journal offers the records whose turn it is, each record considered and left unresolved has
    /// its next turn pushed back ([`kr_delivery::journal::DeliveryJournal::note_question`]), and
    /// the batch is bounded by count and by time. A backlog of old records the gateway holds
    /// nothing for therefore cannot keep a newer one from being asked. Each question is taken from
    /// the share of the gateway's allowance that `status` holds for this sweep
    /// ([`DeliveryStatus::reserve`]), and the sweep stops where its share does: the records it did
    /// not reach keep their turn.
    ///
    /// A record for a destination with no such question - an external service - never reaches
    /// here: its uncertainty is marked at the attempt instead, which is section 25's own rule.
    ///
    /// Returns how many outcomes it resolved.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when the journal cannot be read or written.
    pub fn resolve_unknown(
        &self,
        status: &dyn DeliveryStatus,
        credentials: &dyn SenderCredentials,
        clock: &dyn Clock,
        limit: usize,
        budget: std::time::Duration,
    ) -> Result<usize> {
        let started = std::time::Instant::now();
        let unknown = self.with(|producer| {
            producer
                .journal()
                .unknown_due(clock.now_ms(), limit)
                .map_err(unavailable)
        })?;
        let mut resolved = 0;
        for record in unknown {
            if started.elapsed() >= budget {
                break;
            }
            // A record admitted under a generation privacy mode has ended is not asked about.
            // Nothing from a generation that has been walked past reaches the gateway again, and
            // an identifier is something: it says this host had work for that installation. While
            // privacy mode is on that leaves the alerts it let through, which carry no content,
            // and nothing of an earlier generation. The generation is read again for every
            // record, because a person can turn privacy mode on while this pass is waiting for an
            // answer about the record before this one.
            let generation =
                self.with(|producer| producer.journal().generation().map_err(unavailable))?;
            let settled = match self.ask_about(&record, generation, status, credentials, clock)? {
                // Nothing more can be asked until the allowance comes back, and this record was
                // not asked about, so its turn stays where it is.
                Considered::KeepsItsTurn => break,
                Considered::HadItsTurn(settled) => settled,
            };
            // What the journal wrote, not what this host proposed. An answer that leaves the
            // outcome where it was, and an answer that asks for another question later, have both
            // resolved nothing; counting either would report a question as answered while the
            // destination still holds the notification.
            if settled.is_some_and(|state| state.is_settled() && !state.is_outstanding()) {
                resolved += 1;
            } else {
                // Considered and not resolved, whatever the reason: its next turn waits, so the
                // records behind it get theirs.
                self.with(|producer| {
                    producer
                        .journal_mut()
                        .note_question(record.notification_id, clock.now_ms())
                        .map_err(unavailable)
                })?;
            }
        }
        Ok(resolved)
    }

    /// Asks about one unknown outcome, when it may and the allowance covers the question.
    fn ask_about(
        &self,
        record: &kr_delivery::journal::DeliveryRecord,
        generation: u64,
        status: &dyn DeliveryStatus,
        credentials: &dyn SenderCredentials,
        clock: &dyn Clock,
    ) -> Result<Considered> {
        if record.privacy_generation != generation {
            return Ok(Considered::HadItsTurn(None));
        }
        let Some(destination) = self.with(|producer| {
            producer
                .journal()
                .destination(&record.destination_id)
                .map_err(unavailable)
        })?
        else {
            return Ok(Considered::HadItsTurn(None));
        };
        // The same authorisation this was admitted under, or no question: a destination that
        // is disabled, or one whose configuration is no longer the one this was admitted for,
        // is not one this host may name its own work to.
        if !destination.enabled || destination.binding_digest() != record.destination_digest {
            return Ok(Considered::HadItsTurn(None));
        }
        let Some(push) = destination.as_push() else {
            return Ok(Considered::HadItsTurn(None));
        };
        let Some(credential) = credentials.current(push.sender_record_id) else {
            return Ok(Considered::HadItsTurn(None));
        };
        // Asked only under the generation the record was admitted under, read from the published
        // state and held to the end of the exchange: a change of privacy mode waits for it. The
        // published generation is the row's in either mode, as it is for a send: while privacy
        // mode is on it is the alerts' own, and the journal's fence goes up after the change is
        // published, so a row of the generation before it is not asked about in between.
        let Some(_admission) = self.admitted_generation(record.privacy_generation) else {
            return Ok(Considered::KeepsItsTurn);
        };
        if !status.reserve(clock.steady_ms()) {
            return Ok(Considered::KeepsItsTurn);
        }
        let answer = status.status(&credential, record.notification_id);
        let now_ms = clock.now_ms();
        let StatusAnswer::Recorded(ack) = answer else {
            // Nobody answered, or the gateway holds nothing under that identifier. Neither
            // says what became of the notification, so neither settles it.
            return Ok(Considered::HadItsTurn(None));
        };
        let decision = kr_delivery::push::decide(
            &kr_delivery::push::SendOutcome::Decided(ack),
            record.notification_id,
            record.attempts,
            now_ms,
            record.expires_at_ms,
        );
        // The answer carries the same consequences a send's answer does: a token the provider
        // rejected goes out of service here as well, or the destination would keep its token
        // until something happened to ask again.
        if decision.disable_destination {
            self.disable(&destination)?;
        }
        self.with(|producer| {
            producer
                .journal_mut()
                .settle_receipt(record.notification_id, &decision, now_ms)
                .map_err(unavailable)
        })
        .map(Considered::HadItsTurn)
    }

    /// Asks the gateways to revoke the authorisations this host owes a revocation for, those whose
    /// turn has come, and records what each came to.
    ///
    /// A revocation is owed from the moment a device is unpaired
    /// ([`DeliveryJournal::owe_revocation`]) and stays owed across a restart until the gateway has
    /// taken it or has said it never will, and until the host has let go of what it kept of the
    /// authorisation. One that does not complete is asked for again later, further apart each
    /// time, and given up when the credential it would have ended could no longer be in use:
    /// thirty days, and some attempts. A debt is never given up while the host still keeps what it
    /// kept of the authorisation: it is the only record that an item left in the secret store is
    /// not to be kept. Nor is one owed to a gateway the host's configuration no longer lists: it
    /// ends when the gateway has revoked the authorisation, or says it holds none.
    ///
    /// Returns how many were settled.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when the journal cannot be read or written.
    pub fn settle_revocations(
        &self,
        revoker: &dyn sender::SenderRevocation,
        forget: &dyn Fn(PushSenderRecordId) -> bool,
        clock: &dyn Clock,
    ) -> Result<usize> {
        let due = self.with(|producer| {
            producer
                .journal()
                .revocations_due(clock.now_ms(), REVOCATIONS_PER_SWEEP)
                .map_err(unavailable)
        })?;
        let mut settled = 0;
        for owed in due {
            // Whatever the host still keeps of an authorisation it is revoking goes first: the
            // revocation needs this host's key and nothing of the bearer, and a bearer left in the
            // secret store by a stop between ending a destination and deleting its item would be
            // renewed for a device that is no longer paired.
            let forgotten = forget(owed.sender_record_id);
            let answer = match kr_protocol::service::GatewayOrigin::new(owed.gateway_origin.clone())
            {
                Ok(origin) => revoker.revoke(&origin, owed.sender_record_id),
                // An origin this build would not send to is a debt it cannot pay.
                Err(_) => sender::RevocationAnswer::Gone(
                    "the gateway's origin is not one this host can reach".to_owned(),
                ),
            };
            // A debt is paid when the gateway has taken it and the host has nothing left of the
            // authorisation: an item the secret store refused to give up is asked for again.
            let answer = match answer {
                sender::RevocationAnswer::Revoked | sender::RevocationAnswer::Gone(_)
                    if !forgotten =>
                {
                    sender::RevocationAnswer::Later(
                        "the secret store has not given up the authorisation's credential"
                            .to_owned(),
                    )
                }
                other => other,
            };
            let now_ms = clock.now_ms();
            #[cfg(feature = "testing")]
            self.before_a_debt_is_settled.wait();
            // Patience runs out after thirty days and some attempts: a host that was off for the
            // whole time has not been refused by anyone, and is asked a few times first. It runs
            // out only for a host that has let go of the authorisation: a debt given up with the
            // item still in the secret store leaves an item nothing names and no start finds.
            //
            // Never for a gateway that was taken out of the list: its credentials were let go of
            // when it was, and the debt is all that is left of what the host owes it. The list is
            // read here, in the journal's lock, which is also where the host moves it
            // ([`Self::replace_gateways`]): a gateway taken out is either seen to be out, or the
            // debt was settled before it was.
            let given_up = self.with(|producer| {
                let journal = producer.journal_mut();
                let retired = self
                    .gateways
                    .get()
                    .is_some_and(|allowed| !allowed.allows(&owed.gateway_origin));
                let given_up = forgotten
                    && !retired
                    && matches!(answer, sender::RevocationAnswer::Later(_))
                    && owed.attempts >= REVOCATION_MIN_ATTEMPTS
                    && now_ms.saturating_sub(owed.queued_at_ms) >= REVOCATION_PATIENCE_MS;
                match answer {
                    sender::RevocationAnswer::Later(_) if !given_up => journal
                        .note_revocation_attempt(
                            owed.sender_record_id,
                            now_ms.saturating_add(revocation_backoff_ms(owed.attempts)),
                        )
                        .map_err(unavailable),
                    _ => journal
                        .settle_revocation(owed.sender_record_id)
                        .map_err(unavailable),
                }?;
                Ok(given_up)
            })?;
            if given_up {
                eprintln!(
                    "kr-controller: a revocation owed to a gateway was not accepted in thirty \
                     days and is no longer asked for"
                );
            }
            if !matches!(answer, sender::RevocationAnswer::Later(_)) || given_up {
                settled += 1;
            }
        }
        Ok(settled)
    }

    /// Drives one pass of the outbox.
    ///
    /// Each due delivery is **claimed** first - one transaction that checks the fence, the
    /// generation, the record's own state, the due time and the expiry, and moves the row to
    /// in flight - and only a claimed row is sent. A selection followed by a send would be a send
    /// decided by a read: a privacy pass could cancel the row in between, and two passes could
    /// present one external message twice.
    ///
    /// What the seam answers then decides the record's next state, its next attempt and whether
    /// the credential needs renewing. Nothing here retries an unknown outcome:
    /// [`kr_delivery::push::decide`] settles it as unknown and the outbox row goes.
    ///
    /// Returns how many deliveries were attempted.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::Storage`] when the journal cannot be read or written.
    pub fn run_due(
        &self,
        sender: &dyn PushSender,
        status: &dyn DeliveryStatus,
        credentials: &dyn SenderCredentials,
        external: &dyn ExternalSender,
        authority: &dyn RecipientAuthority,
        clock: &dyn Clock,
    ) -> Result<usize> {
        let now_ms = clock.now_ms();
        self.with(|producer| {
            let journal = producer.journal_mut();
            // An expiry that passed while this host was stopped leaves a queued row nothing will
            // ever select, so the pass settles those first and then selects what is still worth
            // sending.
            journal.expire_overdue(now_ms).map_err(unavailable)?;
            journal
                .forget_expired_preview_keys(now_ms)
                .map_err(unavailable)
        })?;
        let selected: Vec<DueDelivery> = self.with(|producer| {
            producer
                .journal()
                .due(now_ms, MAX_PASS)
                .map_err(unavailable)
        })?;
        let mut attempted = 0;
        for selection in selected {
            // The clock is read again here, immediately before the claim, rather than once for
            // the pass: a pass that blocked on the previous destination for a minute would
            // otherwise claim this one against a time that has gone.
            let now_ms = clock.now_ms();
            // A status question comes out of the share of the gateway's allowance that `status`
            // holds for passes. One the share cannot cover yet is left as it is, due, for a later
            // pass: nothing is claimed, so no attempt is spent. Sends have places of their own in
            // the selection, so a question left here holds no send back.
            let reserved = selection.next == NextAction::Receipt;
            if reserved && !status.reserve(clock.steady_ms()) {
                continue;
            }
            // The reservation goes back unless the question is put: a delivery that ends without
            // asking, or that waits for a renewal and is looked at again, has not used the
            // gateway's allowance.
            let status = &Reservation::new(status, reserved);
            let claim = self.with(|producer| {
                producer
                    .journal_mut()
                    .claim(selection.notification_id, now_ms)
                    .map_err(unavailable)
            })?;
            let claimed = match claim {
                Claim::Taken(claimed) => *claimed,
                // A record the claim settled - expired, or admitted for a destination that is not
                // the one configured now - and a refusal are both records this pass has finished
                // with. Neither is sent.
                Claim::Settled(_) | Claim::Refused(_) => continue,
            };
            // The destination is the one the claim validated inside its own transaction, not one
            // read again afterwards: what is sent has to go where the claim said it may go.
            let record = claimed.destination.clone();
            if !record.enabled {
                self.settle(
                    &claimed,
                    DeliveryState::Revoked,
                    "the destination is no longer configured or enabled",
                    now_ms,
                )?;
                continue;
            }
            // Section 19 intersects the content policy with the recipient's own authority, and
            // that authority is asked again here rather than trusted from admission. A grant
            // revoked after the message was built stops it now.
            if !self.authority_still_holds(&record, &claimed, authority) {
                self.settle(
                    &claimed,
                    DeliveryState::Revoked,
                    "the recipient's authority is not the one this was admitted under",
                    clock.now_ms().max(now_ms),
                )?;
                continue;
            }
            // Deciding whether to send waits - on this host's own locks, and on whatever the
            // recipient's authority has to be asked - and section 16 stops at expiry, so the
            // deadline is read against the clock as it stands immediately before the dispatch
            // rather than against the reading the claim was made with.
            let now_ms = clock.now_ms().max(now_ms);
            if now_ms >= claimed.expires_at_ms.get() {
                self.settle(
                    &claimed,
                    DeliveryState::Expired,
                    "the notification expired while this pass was deciding whether to send it",
                    now_ms,
                )?;
                continue;
            }
            // An agent's signal decided this push when its announcement was taken, and the push
            // may have waited in the outbox for a transport since. Where it leaves, the wait is
            // asked about again, and the session's limits are counted.
            let signal = if claimed.next == NextAction::Receipt {
                None
            } else {
                match self.signal_push_may_leave(&claimed, now_ms, clock)? {
                    Leave::No => continue,
                    Leave::Yes(signal) => signal,
                }
            };
            attempted += 1;
            if record.as_push().is_some() {
                self.attempt_push(
                    &claimed,
                    &record,
                    signal.as_ref(),
                    sender,
                    status,
                    credentials,
                    authority,
                    now_ms,
                    clock,
                )?;
            } else {
                self.attempt_external(&claimed, &record, external, authority, now_ms, clock)?;
            }
        }
        Ok(attempted)
    }

    /// Puts the encrypted object a claimed notification's preview refers to in its device's
    /// mailbox, when the notification owes one and this host selects a mailbox service.
    ///
    /// A row of the journal's objects is an object still owed: it is forgotten once the service
    /// has it, when the service will not take it, when the device has no key to seal it to, when
    /// the object this host kept for it could not be read, and when the notification has too
    /// little life left to ask.
    ///
    /// The exchange is made under an admission of the generation the notification was admitted
    /// under, as the push is, and the admission is let go as soon as the exchange ends. The
    /// deadline is read under it, immediately before the exchange, and the service is asked only
    /// of a notification with more life left than the limit of its own schedule's waits, so
    /// nothing is placed for one that has expired or that the exchange could cost its push. The caller
    /// asks its questions again before it takes a new admission for the send, and a change of
    /// privacy mode that came in between takes the notification back.
    fn place_detail(
        &self,
        delivery: &ClaimedDelivery,
        push: &PushDestination,
        clock: &dyn Clock,
        now_ms: u64,
    ) -> Result<Placing> {
        let nothing = |detail| Placing {
            detail,
            asked: false,
            at_ms: now_ms,
        };
        let Some(placer) = self.placer.get() else {
            return Ok(nothing(Detail::Ready));
        };
        let (object, sealed) = self.with(|producer| {
            let object = producer.detail_object_of(delivery.notification_id);
            let sealed = producer.journal().object(object).map_err(unavailable)?;
            Ok((object, sealed))
        })?;
        let Some(sealed) = sealed else {
            return Ok(nothing(Detail::Ready));
        };
        let forget = || {
            self.with(|producer| {
                producer
                    .journal_mut()
                    .forget_object(object)
                    .map_err(unavailable)
            })
        };
        let Some(recipient) = push.mailbox_key else {
            forget()?;
            return Ok(nothing(Detail::Missing(
                "the device has registered no stored-envelope key to seal it to".to_owned(),
            )));
        };
        let Ok(envelope) = kr_cbor::from_canonical_slice::<kr_protocol::mailbox::SealedEnvelope>(
            &sealed,
            &kr_cbor::Limits::DEFAULT,
        ) else {
            forget()?;
            return Ok(nothing(Detail::Missing(
                "the object this host kept for it could not be read".to_owned(),
            )));
        };
        let placement = {
            let Some(_admission) = self.admitted(delivery) else {
                return Ok(nothing(Detail::TakenBack));
            };
            let before = clock.now_ms().max(now_ms);
            // A notification that has expired has less than the room left, and the deadline read
            // before the send settles it; one that has the room or less is not asked about.
            if before.saturating_add(MAILBOX_ROOM_MS) >= delivery.expires_at_ms.get() {
                forget()?;
                return Ok(Placing {
                    detail: Detail::Missing(
                        "it has too little life left to ask the mailbox service about its detail"
                            .to_owned(),
                    ),
                    asked: false,
                    at_ms: before,
                });
            }
            let placement = placer.place(&recipient, &envelope);
            // Written while the admission is held, so that a change of privacy mode that waited
            // for the exchange finds the copy that may have left.
            if matches!(
                placement,
                mailbox::Placement::Placed
                    | mailbox::Placement::Later {
                        may_have_left: true,
                        ..
                    }
            ) {
                self.with(|producer| {
                    producer
                        .journal_mut()
                        .note_detail_left(delivery.notification_id)
                        .map_err(unavailable)
                })?;
            }
            placement
        };
        let detail = match placement {
            mailbox::Placement::Placed => {
                forget()?;
                Detail::Ready
            }
            mailbox::Placement::Refused { detail } => {
                forget()?;
                Detail::Missing(detail)
            }
            mailbox::Placement::Later { detail, after, .. } => Detail::Later { detail, after },
            // The pending detail stays: nothing was sent, and nothing schedules another attempt
            // for it before the host restarts. A later attempt of the push asks the placer
            // again, and the stop refuses that request before it is sent.
            mailbox::Placement::Held { detail } => Detail::Held(detail),
        };
        Ok(Placing {
            detail,
            asked: true,
            at_ms: clock.now_ms().max(now_ms),
        })
    }

    /// Forgets the encrypted object a claimed notification's preview refers to, because the push
    /// goes without it.
    fn forget_detail(&self, delivery: &ClaimedDelivery) -> Result<()> {
        self.with(|producer| {
            let object = producer.detail_object_of(delivery.notification_id);
            producer
                .journal_mut()
                .forget_object(object)
                .map_err(unavailable)
        })
    }

    /// Whether the authority a claimed delivery was admitted under is still the authority now.
    ///
    /// The recipient's grant decides what a notification may tell it, for a paired device as for an
    /// external destination, so it is asked again and the answer compared with what the delivery
    /// was admitted under: its rights, its sessions, its history, the grant itself.
    fn authority_still_holds(
        &self,
        record: &DestinationRecord,
        claimed: &ClaimedDelivery,
        authority: &dyn RecipientAuthority,
    ) -> bool {
        let Ok(rule) = record.require_rule() else {
            return false;
        };
        let scope = if record.as_push().is_some() {
            authority.device_scope(record)
        } else {
            authority.scope_for(rule)
        };
        let Some(scope) = scope else {
            return false;
        };
        kr_delivery::producer::authority_digest(rule, Some(&scope)) == claimed.authority_digest
    }

    /// Puts a claimed delivery back, waiting for a renewal that has not happened.
    ///
    /// Nothing was presented on this attempt, so nothing left this host on it. The delivery is
    /// scheduled again with what it was owed still owed: a send stays a send that renews first,
    /// and a status question stays a status question. Turning a question into a send would present
    /// a notification the gateway is already holding, and it would also strand the record, which
    /// holds no request once its next step is a question.
    ///
    /// Two things can have kept the renewal from happening. The gateway was asked and refused, or
    /// did not answer: this attempt used the ask, so it is spent and the next is due after the
    /// usual backoff. Or the gateway was not asked at all, because it refused the last ask and the
    /// wait that follows a refusal has not ended ([`DeliveryError::RenewalWaits`]): the attempt
    /// asked nothing of anybody, so it is given back, and the delivery stays as able to be sent as
    /// it was, looked at again shortly rather than after a backoff that grows with each look. A
    /// notification that has to wait out an hour for a renewal would otherwise use up its attempts
    /// in the first few minutes of it and be given up on while the host was still waiting.
    fn wait_for_renewal(
        &self,
        delivery: &ClaimedDelivery,
        error: &kr_delivery::DeliveryError,
        now_ms: u64,
    ) -> Result<()> {
        let owed = if delivery.next == NextAction::Receipt {
            NextAction::Receipt
        } else {
            NextAction::RenewThenSend
        };
        let (next_attempt_at_ms, spends_the_attempt) = match error {
            kr_delivery::DeliveryError::RenewalWaits { remaining_ms, .. } => {
                // The wait can end sooner than it was said to: a device that hands over a new
                // bearer ends it, and the renewal of that bearer is asked at the next look. So the
                // next look is never further off than the most, and a wait that ends sooner than
                // the least is looked at when it does. The last look
                // before the notification's own deadline is the one just before it.
                let look = now_ms.saturating_add(
                    (*remaining_ms).clamp(RENEWAL_LOOK_AT_LEAST_MS, RENEWAL_LOOK_AT_MOST_MS),
                );
                let look = look.min(delivery.expires_at_ms.get().saturating_sub(1));
                ((look > now_ms).then(|| TimestampMs::new(look)), false)
            }
            _ => (
                kr_delivery::push::next_attempt(
                    delivery.notification_id,
                    delivery.attempt,
                    now_ms,
                    delivery.expires_at_ms,
                ),
                true,
            ),
        };
        let (state, next) = match next_attempt_at_ms {
            Some(_) => (DeliveryState::Retrying, owed),
            None => (DeliveryState::Expired, NextAction::None),
        };
        let transition = Transition {
            notification_id: delivery.notification_id,
            attempt: delivery.attempt,
            state,
            started_at_ms: TimestampMs::new(now_ms),
            settled_at_ms: Some(TimestampMs::new(now_ms)),
            next_attempt_at_ms,
            next,
            detail: Some(if owed == NextAction::Receipt {
                format!(
                    "the credential has to be renewed before this host asks what became of it: \
                     {error}"
                )
            } else {
                format!("the credential has to be renewed before this is presented again: {error}")
            }),
            suppression: None,
            left_this_host: false,
            reported_by_destination: false,
        };
        self.with(|producer| {
            let journal = producer.journal_mut();
            if spends_the_attempt {
                journal.record_attempt(&transition).map_err(unavailable)?;
            } else {
                journal
                    .record_unattempted(&transition)
                    .map_err(unavailable)?;
            }
            Ok(())
        })
    }

    fn settle(
        &self,
        delivery: &ClaimedDelivery,
        state: DeliveryState,
        detail: &str,
        now_ms: u64,
    ) -> Result<()> {
        self.with(|producer| {
            producer
                .journal_mut()
                .record_attempt(&Transition {
                    notification_id: delivery.notification_id,
                    attempt: delivery.attempt,
                    state,
                    started_at_ms: TimestampMs::new(now_ms),
                    settled_at_ms: Some(TimestampMs::new(now_ms)),
                    next_attempt_at_ms: None,
                    next: NextAction::None,
                    detail: Some(detail.to_owned()),
                    suppression: None,
                    // Nothing was presented, so nothing left this host by this attempt. A detail
                    // placed in a mailbox is recorded when it is, on the notification.
                    left_this_host: false,
                    reported_by_destination: false,
                })
                .map_err(unavailable)?;
            Ok(())
        })
    }

    /// Admits one claimed delivery to be presented: only while the generation it was admitted
    /// under is the one in force ([`crate::privacy::PrivacyState`]).
    ///
    /// Privacy mode ends the generation every notification carrying content was admitted under, so
    /// this refuses all of them while it is on, and the rows of the generation it begins are the
    /// alerts a pending question or approval still owes, which carry none. The reading is held
    /// until the answer is recorded, as an admission is: a change of privacy mode waits for it.
    fn admitted(&self, delivery: &ClaimedDelivery) -> Option<crate::privacy::Reading<'_>> {
        self.admitted_generation(delivery.privacy_generation)
    }

    /// The published privacy state, held, when its generation is `generation`.
    fn admitted_generation(&self, generation: u64) -> Option<crate::privacy::Reading<'_>> {
        let reading = self.privacy.reading();
        (reading.published().generation == kr_worker::privacy::PrivacyGeneration::new(generation))
            .then_some(reading)
    }

    /// Whether a claimed delivery that an agent's signal caused may leave now, and settles it as
    /// cancelled when it may not. An ordinary delivery may.
    ///
    /// Three short steps, none inside another: the delivery's own row says what it is for, the
    /// attention store says whether that wait still stands as the same occurrence and is still
    /// routed to the owner's phones, and the limits of the session and this phone count the push.
    /// The store is asked outside the producer's lock, so no lock is held across the two. A row that
    /// says a signal caused the delivery and cannot be read is a push that does not leave. The
    /// claim is made for every push that has not left yet, whatever its attempt's number, against
    /// the slots of the other notifications of the pair alone, and a claim that is allowed moves the
    /// push's own slot: a push that comes back after a failed attempt, or after a settlement that
    /// was not written, meets the other pushes' count again and never its own, and a push that
    /// comes back after its slot's window is a new push in all but name. A push whose gateway holds
    /// it already is read, never counted, and does not come here.
    ///
    /// The wait is asked about once more, directly before the send, by [`Self::signal_still_stands`]:
    /// the renewal of the credential and the placement of the detail wait in between. What is left
    /// is the send itself: a wait that ends in it is not recalled, as a push already on the wire is
    /// not.
    fn signal_push_may_leave(
        &self,
        delivery: &ClaimedDelivery,
        now_ms: u64,
        clock: &dyn Clock,
    ) -> Result<Leave> {
        let push = match self.with(|producer| {
            producer
                .signal_cause_of(delivery.notification_id)
                .map_err(unavailable)
        })? {
            SignalCause::None => return Ok(Leave::Yes(None)),
            SignalCause::Unreadable => {
                self.settle(
                    delivery,
                    DeliveryState::Cancelled,
                    "the record of the signal that caused this push cannot be read",
                    now_ms,
                )?;
                return Ok(Leave::No);
            }
            SignalCause::Signal(push) => push,
        };
        if !self.signal_still_stands(&push) {
            self.settle(
                delivery,
                DeliveryState::Cancelled,
                "the wait this push was for no longer stands",
                now_ms,
            )?;
            return Ok(Leave::No);
        }
        let counted = self.with(|producer| {
            Ok(producer.count_signal_push(
                push.session,
                &delivery.destination_id,
                delivery.notification_id,
                push.class,
                clock.steady_ms(),
            ))
        })?;
        if !counted {
            self.settle(
                delivery,
                DeliveryState::Cancelled,
                "the session has pushed as often as the limits for an agent's signals allow it \
                 to push this phone",
                now_ms,
            )?;
            return Ok(Leave::No);
        }
        Ok(Leave::Yes(Some(push)))
    }

    /// Whether the wait that a signal's push is for still stands as the same occurrence and is still
    /// routed to the owner's phones.
    fn signal_still_stands(&self, push: &SignalPush) -> bool {
        self.standing
            .get()
            .is_some_and(|standing| standing.still_waits(&push.item, push.first_seen_ms))
    }

    /// Settles a claimed delivery privacy mode took back before it was presented. Nothing was
    /// presented, so nothing left this host, and its content goes with the settlement.
    fn taken_back(&self, delivery: &ClaimedDelivery, now_ms: u64) -> Result<()> {
        self.settle(
            delivery,
            DeliveryState::Cancelled,
            "privacy mode took it back before it was presented",
            now_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn attempt_push(
        &self,
        delivery: &ClaimedDelivery,
        record: &DestinationRecord,
        signal: Option<&SignalPush>,
        sender: &dyn PushSender,
        status: &dyn DeliveryStatus,
        credentials: &dyn SenderCredentials,
        authority: &dyn RecipientAuthority,
        now_ms: u64,
        clock: &dyn Clock,
    ) -> Result<()> {
        let push = record.as_push().expect("a push destination");
        // The claim already recorded this attempt as on the wire, in the transaction that took the
        // row: a host that stops in the middle finds a record that says an attempt was in flight
        // rather than one that says nothing happened.
        let attempt = delivery.attempt;

        let Some(held) = credentials.current(push.sender_record_id) else {
            return self.settle(
                delivery,
                DeliveryState::Revoked,
                "this host holds no delivery credential for that authorisation",
                now_ms,
            );
        };
        // Section 16 renews rather than presenting a credential the gateway has refused, and a
        // renewal that has not happened is not a renewal. So a credential inside its renewal
        // window, or one the last answer refused, is renewed **before** anything is presented.
        // For one the last answer refused, or one past its expiry, and for a question about what
        // became of a notification, a renewal that did not produce a credential stops this
        // attempt: presenting the old one again would get the same answer and count as another
        // attempt at the notification.
        let credential = if delivery.next == NextAction::RenewThenSend
            || kr_delivery::push::needs_renewal(&held, now_ms)
        {
            match credentials.renew(&held) {
                Ok(renewed) => renewed,
                Err(error) => {
                    // A renewal ahead of need that did not happen leaves the bearer working until
                    // its expiry: the gateway has not refused it, and holding the notification
                    // back would lose it for a credential the host will get to renewing again.
                    // What is presented is what is held now, read again, and only while it has
                    // not expired by the clock now: the renewal waited on the gateway, and the
                    // authorisation can have been let go of or given a new bearer meanwhile. A
                    // bearer the gateway refused, and one past its expiry, are another matter.
                    if delivery.next != NextAction::Send {
                        return self.wait_for_renewal(delivery, &error, now_ms);
                    }
                    match credentials.current(push.sender_record_id) {
                        None => {
                            return self.settle(
                                delivery,
                                DeliveryState::Revoked,
                                "this host holds no delivery credential for that authorisation",
                                clock.now_ms().max(now_ms),
                            );
                        }
                        Some(current)
                            if clock.now_ms().max(now_ms) < current.expires_at_ms.get() =>
                        {
                            current
                        }
                        Some(_) => {
                            return self.wait_for_renewal(delivery, &error, now_ms);
                        }
                    }
                }
            }
        } else {
            held
        };
        // A renewal is a call to the gateway, so it waits, and a notification whose expiry passed
        // during that wait is not presented: section 16 stops at expiry rather than at the moment
        // the pass last looked at a clock.
        let now_ms = clock.now_ms().max(now_ms);
        if now_ms >= delivery.expires_at_ms.get() {
            return self.settle(
                delivery,
                DeliveryState::Expired,
                "the notification expired while the credential was being renewed",
                now_ms,
            );
        }
        // The recipient's authority is asked once more, after the renewal, which waits on the
        // gateway: a grant that ended, a device that was unpaired or a limit that moved while this
        // waited stops the notification here, and it is the last time anything is asked before it
        // is presented.
        if !self.authority_still_holds(record, delivery, authority) {
            return self.settle(
                delivery,
                DeliveryState::Revoked,
                "the recipient's authority is not the one this was admitted under",
                clock.now_ms().max(now_ms),
            );
        }
        // The detail the preview refers to is in the device's mailbox before the push that refers
        // to it is presented. A status question presents nothing and places nothing.
        let placing = if delivery.next == NextAction::Receipt {
            Placing {
                detail: Detail::Ready,
                asked: false,
                at_ms: now_ms,
            }
        } else {
            self.place_detail(delivery, push, clock, now_ms)?
        };
        if matches!(placing.detail, Detail::TakenBack) {
            return self.taken_back(delivery, now_ms);
        }
        if placing.asked && !self.authority_still_holds(record, delivery, authority) {
            // The exchange waited, on a service this host does not control, and the recipient's
            // authority is asked about again. The deadline is read again below, as late as it can
            // be before the send.
            return self.settle(
                delivery,
                DeliveryState::Revoked,
                "the recipient's authority is not the one this was admitted under",
                clock.now_ms().max(placing.at_ms),
            );
        }
        // Presented only under an admission of the generation this was admitted under, taken
        // after the renewal and the placement, which wait, and held until the answer is recorded.
        let Some(_admission) = self.admitted(delivery) else {
            return self.taken_back(delivery, clock.now_ms().max(placing.at_ms));
        };
        // The authority question and the admission both wait, on this host's own locks, and the
        // notification's own deadline is read once more, as late as it can be before the send: an
        // authority that did not change is no reason to present a notification that has expired.
        // The reading is never earlier than the one the placement made, so a clock set back since
        // does not undo an expiry already seen.
        let now_ms = clock.now_ms().max(placing.at_ms);
        if now_ms >= delivery.expires_at_ms.get() {
            return self.settle(
                delivery,
                DeliveryState::Expired,
                "the notification expired while its detail was being placed or its recipient's \
                 authority was being asked",
                now_ms,
            );
        }
        // The wait that a signal's push is for is asked about once more, directly before the send:
        // the renewal, the placement and the admission above wait, and the wait may have ended in
        // them.
        if let Some(push) = signal
            && !self.signal_still_stands(push)
        {
            return self.settle(
                delivery,
                DeliveryState::Cancelled,
                "the wait this push was for no longer stands",
                now_ms,
            );
        }
        let mut detail_missing: Option<String> = None;
        let mut wait_for_mailbox: Option<u64> = None;
        let outcome = if delivery.next == NextAction::Receipt {
            // The gateway is holding this notification and retrying the provider itself. What is
            // asked is the identifier's recorded outcome, on the route that carries no request;
            // presenting the delivery again would be a second notification.
            match status.status(&credential, delivery.notification_id) {
                StatusAnswer::Recorded(ack) => kr_delivery::push::SendOutcome::Decided(ack),
                // The gateway holds nothing under the identifier, and nobody answering is the
                // same for this host: neither says what became of the notification, and neither
                // is a reason to present it again.
                StatusAnswer::NoRecord { detail } | StatusAnswer::Unanswered { detail } => {
                    kr_delivery::push::SendOutcome::Unknown { detail }
                }
            }
        } else {
            let request: PushDeliveryRequest =
                serde_json::from_slice(&delivery.content).map_err(|error| {
                    ControllerError::Storage {
                        operation: "read a queued notification",
                        detail: error.to_string(),
                    }
                })?;
            match placing.detail {
                Detail::Ready => sender.send(&credential, &request),
                Detail::Missing(why) | Detail::Held(why) => {
                    detail_missing = Some(why);
                    sender.send(&credential, &request)
                }
                // Judged now, at the reading the decision below is made on, so that the
                // next attempt it schedules is the one this look found room for.
                Detail::Later { detail, after } => match mailbox_look(delivery, now_ms, after) {
                    Some(due_ms) => {
                        wait_for_mailbox = Some(due_ms);
                        kr_delivery::push::SendOutcome::NotDispatched { detail }
                    }
                    None => {
                        // The detail is given up for good: a later attempt at the push does not
                        // ask the mailbox again.
                        self.forget_detail(delivery)?;
                        detail_missing = Some(detail);
                        sender.send(&credential, &request)
                    }
                },
                Detail::TakenBack => {
                    unreachable!("a notification that could not go on returned above")
                }
            }
        };
        // The answer arrived now, not when the pass started. Everything that follows - whether
        // there is time for another attempt, when it is due, what the attempt row is stamped
        // with - is decided from this reading.
        let answered_at_ms = if wait_for_mailbox.is_some() {
            // Nothing was presented, so there is no answer to wait for: the look at the mailbox was
            // judged at this reading, and the next attempt is scheduled from the same one.
            now_ms
        } else {
            clock.now_ms().max(now_ms)
        };
        let mut decision = kr_delivery::push::decide(
            &outcome,
            delivery.notification_id,
            attempt,
            answered_at_ms,
            delivery.expires_at_ms,
        );
        // A refused credential is renewed now rather than at the next attempt, so the renewal is
        // done before that attempt is due. One that happened replaces the refused bearer, and the
        // next attempt presents the new one without renewing it a second time. One that did not
        // leaves the renewal owed with the record: the next attempt renews first and presents
        // nothing until a renewal has succeeded.
        if decision.next == NextAction::RenewThenSend && credentials.renew(&credential).is_ok() {
            decision.next = NextAction::Send;
        }
        // The mailbox service asked to be left alone for a while: the next attempt is not due
        // before it says it will take requests again.
        if let Some(due_ms) = wait_for_mailbox {
            decision.next_attempt_at_ms = Some(TimestampMs::new(due_ms));
        }
        if let Some(why) = &detail_missing {
            decision.detail = format!(
                "{}; its detail may not be in the device's mailbox: {why}",
                decision.detail
            );
        }
        if decision.disable_destination {
            self.disable(record)?;
        }
        self.with(|producer| {
            producer
                .journal_mut()
                .record_attempt(&Transition {
                    notification_id: delivery.notification_id,
                    attempt,
                    state: decision.state,
                    started_at_ms: TimestampMs::new(now_ms),
                    settled_at_ms: Some(TimestampMs::new(answered_at_ms)),
                    next_attempt_at_ms: decision.next_attempt_at_ms,
                    next: decision.next,
                    detail: Some(decision.detail.clone()),
                    suppression: decision.suppression.clone(),
                    left_this_host: decision.left_this_host,
                    reported_by_destination: decision.reported_by_destination,
                })
                .map_err(unavailable)?;
            Ok(())
        })
    }

    fn attempt_external(
        &self,
        delivery: &ClaimedDelivery,
        record: &DestinationRecord,
        external: &dyn ExternalSender,
        authority: &dyn RecipientAuthority,
        now_ms: u64,
        clock: &dyn Clock,
    ) -> Result<()> {
        let destination = record.as_external().expect("an external destination");
        // The credential this attempt sends with: the one kept for the destination now, and only
        // when it is the one the destination was configured with. A credential replaced since, or
        // one that has gone, is not used to send what was admitted under another: nothing is
        // sent, and the record says why.
        let held = match destination.kind.credential() {
            None => None,
            Some(kind) => match self.secrets.get(&record.id) {
                Ok(Some(held))
                    if held.secret.kind() == kind
                        && destination.credential.as_ref() == Some(&held.stamp) =>
                {
                    Some(held)
                }
                Ok(Some(_)) => {
                    return self.settle(
                        delivery,
                        DeliveryState::Revoked,
                        "the credential kept for this destination is not the one it was \
                         configured with, so nothing admitted under the earlier one is sent with \
                         it",
                        now_ms,
                    );
                }
                Ok(None) => {
                    return self.settle(
                        delivery,
                        DeliveryState::Revoked,
                        "this host keeps no credential for this destination",
                        now_ms,
                    );
                }
                // The store's own account of a failure is not written down: the record says what
                // this host knows, in its own words.
                Err(_) => {
                    return self.settle(
                        delivery,
                        DeliveryState::Abandoned,
                        "this host's secret store could not be read, so nothing was sent",
                        now_ms,
                    );
                }
            },
        };
        let message = client::message_from(&delivery.content)?;
        let attempt = delivery.attempt;
        // The recipient's authority is asked once more, after the credential is read: the secret
        // store can take as long as it takes, and a grant that ended or a device that was unpaired
        // meanwhile stops the message here, the last time anything is asked before it is sent.
        if !self.authority_still_holds(record, delivery, authority) {
            return self.settle(
                delivery,
                DeliveryState::Revoked,
                "the recipient's authority is not the one this was admitted under",
                clock.now_ms().max(now_ms),
            );
        }
        // Presented only under an admission of the generation this was admitted under, held until
        // the answer is recorded.
        let Some(_admission) = self.admitted(delivery) else {
            return self.taken_back(delivery, now_ms);
        };
        // The notification's own deadline, read as late as it can be before the send: the secret
        // store and the admission both wait, and section 16 stops at expiry.
        let now_ms = clock.now_ms().max(now_ms);
        if now_ms >= delivery.expires_at_ms.get() {
            return self.settle(
                delivery,
                DeliveryState::Expired,
                "the notification expired while its credential was being read",
                now_ms,
            );
        }
        let outcome = external.send(
            destination,
            held.as_ref().map(|held| &held.secret),
            &message,
        );
        let answered_at_ms = clock.now_ms().max(now_ms);
        let decision = kr_delivery::external::decide_external(
            &outcome,
            &destination.idempotency,
            delivery.notification_id,
            attempt,
            answered_at_ms,
            delivery.expires_at_ms,
        );
        self.with(|producer| {
            producer
                .journal_mut()
                .record_attempt(&Transition {
                    notification_id: delivery.notification_id,
                    attempt,
                    state: decision.state,
                    started_at_ms: TimestampMs::new(now_ms),
                    settled_at_ms: Some(TimestampMs::new(answered_at_ms)),
                    next_attempt_at_ms: decision.next_attempt_at_ms,
                    next: decision.next,
                    detail: Some(decision.detail.clone()),
                    suppression: None,
                    left_this_host: decision.left_this_host,
                    reported_by_destination: decision.reported_by_destination,
                })
                .map_err(unavailable)?;
            Ok(())
        })
    }
}

/// What came of putting a notification's detail where its device reads it.
enum Detail {
    /// Nothing is owed, or what was owed is in the mailbox.
    Ready,
    /// The detail is not confirmed placed and is not asked for again: the service will not take
    /// it, the device has no key to seal it to, the object this host kept for it could not be
    /// read, or the notification has too little life left to ask. The push is presented without
    /// it, and its record says why.
    Missing(String),
    /// Nothing was sent, because the proxy's login stops the mailbox's requests until the host
    /// restarts. The push is presented without the detail, and the pending detail is kept.
    Held(String),
    /// Nothing is known to be placed. Whether the push waits for the mailbox is judged by the
    /// caller, at the reading it decides on, with the time the service asked for; when it does
    /// not wait, the detail is given up and the push goes without it.
    Later {
        detail: String,
        after: Option<std::time::Duration>,
    },
    /// Privacy mode was turned on before anything was asked of the service.
    TakenBack,
}

/// What placing a notification's detail did, and what it asks of the attempt after it.
struct Placing {
    detail: Detail,
    /// Whether the service was asked. The exchange waits, so the recipient's authority is asked
    /// about again before anything is presented.
    asked: bool,
    /// The latest reading of the clock this step took: when the exchange ended, or when it was
    /// decided not to ask. It is the floor of the deadline read before the send.
    at_ms: u64,
}

/// How many attempts at a notification may wait for the mailbox, counting the one that gives up on
/// it: the push waits in all of them but the last, which sends without the detail if the mailbox
/// still cannot take it, so the gateway keeps at least the last three attempts. An attempt spent
/// on something else, such as a renewal that did not happen, counts.
const MAILBOX_ATTEMPTS: u64 = kr_delivery::push::MAX_ATTEMPTS - 3;

/// The longest wait a mailbox service's request for time is honoured for: the limit of the waits
/// of the notification's own backoff. A service that asks for more is not waited for.
const MAILBOX_LONGEST_WAIT_MS: u64 = kr_delivery::push::MAX_BACKOFF_MS;

/// What a notification needs left before this host asks a mailbox about it, or waits for one: the
/// limit of its own schedule's waits. A pass can be held up by other deliveries and by a slow
/// renewal, so a shorter room would be spent before the next attempt came. A notification with no
/// more than this left is presented without its detail at once. One with more is asked about: the
/// exchange cannot cost it its push, because an exchange ends within a request's deadline, but a
/// wait can, because it is bounded by a pass that comes on time, which a pass held up by many slow
/// deliveries is not.
const MAILBOX_ROOM_MS: u64 = kr_delivery::push::MAX_BACKOFF_MS;

/// When the next attempt at a notification whose detail the mailbox could not take is due, or none
/// when the push should go now without the detail.
///
/// The caller asks the mailbox in each attempt that still owes the object, and the look waits for
/// it only before the fifth attempt: the fifth and the later attempts are the gateway's. It waits
/// only if the notification has a next attempt of its own, the service asks for no more than the
/// longest wait, and more than the room is left before the notification expires after the later
/// of the two dues. A person's alert is worth more than its detail.
fn mailbox_look(
    delivery: &ClaimedDelivery,
    at_ms: u64,
    after: Option<std::time::Duration>,
) -> Option<u64> {
    // The fifth attempt and the later ones are the gateway's: the push goes now without the
    // detail.
    if delivery.attempt >= MAILBOX_ATTEMPTS {
        return None;
    }
    let own = kr_delivery::push::next_attempt(
        delivery.notification_id,
        delivery.attempt,
        at_ms,
        delivery.expires_at_ms,
    )?
    .get();
    let asked = match after {
        None => 0,
        Some(wait) => {
            let wait = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
            if wait > MAILBOX_LONGEST_WAIT_MS {
                return None;
            }
            at_ms.saturating_add(wait)
        }
    };
    let due = own.max(asked);
    (due.saturating_add(MAILBOX_ROOM_MS) < delivery.expires_at_ms.get()).then_some(due)
}

/// A status question's place in the pass's share of the gateway's allowance, taken before the
/// delivery it is for is claimed.
///
/// Dropped, it gives the place back unless a question was put through it.
#[derive(Debug)]
struct Reservation<'a> {
    status: &'a dyn DeliveryStatus,
    held: bool,
    put: std::sync::atomic::AtomicBool,
}

impl<'a> Reservation<'a> {
    const fn new(status: &'a dyn DeliveryStatus, held: bool) -> Self {
        Self {
            status,
            held,
            put: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl DeliveryStatus for Reservation<'_> {
    fn status(
        &self,
        credential: &PushDeliveryCredential,
        notification_id: kr_protocol::ids::NotificationId,
    ) -> StatusAnswer {
        self.put.store(true, std::sync::atomic::Ordering::SeqCst);
        self.status.status(credential, notification_id)
    }

    fn reserve(&self, steady_ms: u64) -> bool {
        self.status.reserve(steady_ms)
    }

    fn release(&self) {
        self.status.release();
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if self.held && !self.put.load(std::sync::atomic::Ordering::SeqCst) {
            self.status.release();
        }
    }
}

/// What the sweep of unknown outcomes did with one record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Considered {
    /// The record had its turn, and the journal wrote this state for it, if any: a question was
    /// put, or none was because this host may no longer ask about the record.
    HadItsTurn(Option<DeliveryState>),
    /// The allowance had no question left, so nothing was asked and the record keeps its turn.
    KeepsItsTurn,
}

/// The preview key a device registered, as its request carries it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewKeyUpdate {
    /// The key.
    pub key: NotificationPreviewKey,
    /// Its revision.
    pub revision: u64,
}

/// Builds a key ring for a device registering its first preview key.
#[must_use]
pub const fn first_preview_keys(update: PreviewKeyUpdate) -> PreviewKeys {
    PreviewKeys::only(update.key, update.revision)
}

/// Returns the length of the built provider payload for one request, for a caller that reports it.
///
/// # Errors
///
/// Returns [`ControllerError::Storage`] when the request cannot be measured.
#[cfg(any(test, feature = "testing"))]
pub fn provider_payload_bytes(request: &PushDeliveryRequest) -> Result<u64> {
    preview::provider_payload_bytes(request).map_err(unavailable)
}

fn unavailable(error: kr_delivery::DeliveryError) -> ControllerError {
    ControllerError::Storage {
        operation: "read a queued notification",
        detail: error.to_string(),
    }
}
