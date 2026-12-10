//! What the backend holds between commands.
//!
//! One connection, this computer as a device that pairs, its owner confirmations, one draft store,
//! and one record of where the last export was allowed to be written. Nothing here is reachable
//! from the WebView except through the commands, and a command returns protocol values rather than
//! handles: there is nothing the page can keep and use later.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, TryLockError};

use kr_client::Session;
use kr_client::pairing::checkpoint::PairingId;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::EnvironmentId;

use crate::connection::{Connection, Standing};
use crate::contact::{ContactOwner, Publication, Target};
use crate::device::{Device, ForgetFailure, Removal, Settle};
use crate::error::{CommandError, Result};
use crate::owner::Owner;
use crate::pairing::IntakePlatform;
use crate::recovery::Recovery;
use crate::sync_service::SyncService;

/// Why the pairing records are not open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordsNotOpen {
    /// The device is locked. iOS keeps what the records are kept in out of reach until the person
    /// unlocks the device, and the records are opened then.
    Locked,
    /// The records could not be opened, for the cause given.
    Failed(String),
}

/// The backend's long-lived state.
#[derive(Debug)]
pub struct AppState {
    /// Which host the commands go to, the connection to it and how contact with each host stands.
    contact: Arc<ContactOwner>,
    /// Held across the device step of a choice or a forget, so that two are made one after the
    /// other and what the device records is never at odds with the choice the owner holds. It holds
    /// no fact.
    choice_gate: Mutex<()>,
    #[cfg(test)]
    gate_waits: std::sync::atomic::AtomicUsize,
    /// What asks for the decision that takes a paired phone's connection up.
    takeup: Arc<crate::takeup::Slot>,
    device: OnceLock<Arc<Device>>,
    /// Why the pairing records are not open, when they are not.
    records_failure: RwLock<Option<RecordsNotOpen>>,
    /// Held for the length of one try at opening the pairing records, so that two tries (the
    /// application's start and an unlock) are made one after the other.
    opening_records: Mutex<()>,
    owner: OnceLock<Arc<Owner>>,
    revocations: OnceLock<Arc<crate::revocation::Revocations>>,
    intake: OnceLock<Arc<dyn IntakePlatform>>,
    sync_service: OnceLock<Arc<SyncService>>,
    sync_clients: OnceLock<Arc<dyn crate::services::SyncServices>>,
    recovery: OnceLock<Arc<Recovery>>,
    push: OnceLock<Arc<crate::push::PushDesk>>,
    inbox: Arc<crate::inbox::InboxDesk>,
    mailbox: OnceLock<Arc<crate::mailbox::MailboxDesk>>,
    settings: OnceLock<Arc<crate::settings::Settings>>,
    drafts: Arc<crate::drafts::DraftDesk>,
    /// The files this device sends to a host it is paired with, and what is kept of them.
    transfers: Arc<crate::open_transfers::Desk>,
    /// The drafts this device keeps on the hosts it is paired with.
    paired_drafts: Arc<crate::paired_drafts::Drafts>,
    channels: Arc<crate::channel_messages::ChannelDesk>,
    questions: crate::questions::QuestionDesk,
    pub(crate) plugin_setup: crate::plugin_setup::Desk,
    link_items: crate::link_item::LinkDesk,
    shares: Arc<crate::sharing::ShareDesk>,
    retained: crate::retained::Deletions,
    paired_links: Arc<crate::standing::PairedLinks>,
    export_destinations: Mutex<Vec<std::path::PathBuf>>,
    /// The one file the person chose in the platform's file dialog for the next run of the
    /// disclosed checks, and whether that dialog is open.
    authorised_file: Mutex<AuthorisedFile>,
    dropped_files: Mutex<Vec<std::path::PathBuf>>,
    /// Where a suite has paused the state's own steps.
    #[cfg(feature = "testing")]
    pauses: Arc<testing::Pauses>,
}

/// A choice of host that has been made ready: the host it is for, and what starts the task that
/// keeps its connection once the choice has its number.
pub struct Started {
    /// The host the choice is for.
    pub target: Target,
    /// Starts the task for the choice number it is given.
    pub spawn: Box<dyn FnOnce(u64) -> tauri::async_runtime::JoinHandle<()> + Send>,
}

/// What an act that can change which computer the commands reach came to, and what the settle step
/// that ended it read. The two stay apart: the act's own answer, and what the step read after it,
/// the choice and the list of pairings in one view. A sentence for the person says the act's
/// result and, of what stands, only what the step read.
pub struct Settled<T, E = CommandError> {
    /// What the act answered, whether it failed or not.
    pub act: std::result::Result<T, E>,
    /// What the step read after the act, as the file that keeps the choice and the records say
    /// together; none where no device is open.
    pub read: Option<Settle>,
}

/// The result of a local Forget and the list read during that same attempt.
pub struct SettledForget {
    /// A folder flush can fail even when the host record is gone.
    pub act: std::result::Result<Option<CommandError>, ForgetFailure>,
    /// The same read the choice and the command's answer use.
    pub read: Option<Settle>,
    /// Whether the removal or the subsequent list confirmed absence.
    pub absent: bool,
}

/// The file chosen for the next run of the disclosed checks, and whether the dialog that may
/// replace it is open.
#[derive(Debug, Default)]
struct AuthorisedFile {
    held: Option<std::path::PathBuf>,
    dialog_open: bool,
}

/// What the application holds for the read check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldAuthorisedFile {
    /// The platform's file dialog is open, so the file held may be replaced and no run takes it.
    pub dialog_open: bool,
    /// The chosen file that no run has taken.
    pub path: Option<std::path::PathBuf>,
}

/// The platform's file dialog for the read check is open, until the answer is settled or this is
/// dropped.
#[derive(Debug)]
pub struct FileDialogOpen<'a> {
    state: &'a AppState,
    settled: bool,
}

impl FileDialogOpen<'_> {
    /// Ends the dialog with its answer: the file chosen, which replaces any held, or none, which
    /// leaves what was held as it was. The file and the end of the dialog change together.
    pub fn settle(mut self, chosen: Option<std::path::PathBuf>) {
        let mut file = self.state.authorised_file();
        if let Some(path) = chosen {
            file.held = Some(path);
        }
        file.dialog_open = false;
        self.settled = true;
    }
}

impl Drop for FileDialogOpen<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.state.authorised_file().dialog_open = false;
        }
    }
}

/// A run asked to take the chosen file while the platform's file dialog was open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileDialogIsOpen;

impl AppState {
    /// Withdraws the visit even when the WebView cannot send a cancellation.
    #[cfg(any(mobile, feature = "testing"))]
    pub fn background(&self) {
        self.plugin_setup.suspend();
    }

    /// Builds the state of an application that has not connected to anything yet.
    #[must_use]
    pub fn new() -> Self {
        let contact = Arc::new(ContactOwner::new());
        Self {
            inbox: Arc::new(crate::inbox::InboxDesk::with_owner(Arc::clone(&contact))),
            contact,
            #[cfg(test)]
            gate_waits: std::sync::atomic::AtomicUsize::new(0),
            choice_gate: Mutex::new(()),
            takeup: Arc::new(crate::takeup::Slot::new()),
            device: OnceLock::new(),
            records_failure: RwLock::new(None),
            opening_records: Mutex::new(()),
            owner: OnceLock::new(),
            revocations: OnceLock::new(),
            intake: OnceLock::new(),
            sync_service: OnceLock::new(),
            sync_clients: OnceLock::new(),
            recovery: OnceLock::new(),
            push: OnceLock::new(),
            mailbox: OnceLock::new(),
            settings: OnceLock::new(),
            drafts: Arc::new(crate::drafts::DraftDesk::default()),
            transfers: Arc::new(crate::open_transfers::Desk::default()),
            paired_drafts: Arc::new(crate::paired_drafts::Drafts::default()),
            channels: Arc::new(crate::channel_messages::ChannelDesk::default()),
            questions: crate::questions::QuestionDesk::default(),
            plugin_setup: crate::plugin_setup::Desk::default(),
            link_items: crate::link_item::LinkDesk::default(),
            shares: Arc::new(crate::sharing::ShareDesk::default()),
            retained: crate::retained::Deletions::default(),
            paired_links: Arc::new(crate::standing::PairedLinks::default()),
            export_destinations: Mutex::new(Vec::new()),
            authorised_file: Mutex::new(AuthorisedFile::default()),
            dropped_files: Mutex::new(Vec::new()),
            #[cfg(feature = "testing")]
            pauses: Arc::default(),
        }
    }

    /// The owner of every host's contact.
    #[must_use]
    pub const fn contact_owner(&self) -> &Arc<ContactOwner> {
        &self.contact
    }

    /// What asks for the decision that takes a paired phone's connection up.
    #[must_use]
    pub const fn takeup(&self) -> &Arc<crate::takeup::Slot> {
        &self.takeup
    }

    /// Makes a new choice of host: `start` makes the choice ready (it may write the device's
    /// records), the host chosen before is let go, and the task `start` made ready is begun for the
    /// new choice's number and kept.
    ///
    /// The choice gate is held for all of it, so two choices made at once are made one after the
    /// other, and the one that takes the gate last stands. The task begins after the owner has
    /// accepted the choice, so its first write finds its choice current.
    ///
    /// # Errors
    ///
    /// Returns what `start` returns. The settle step runs after a failed `start` as after a good
    /// one, and ends the choice and the links that the file it reads does not name.
    pub fn choose_host(&self, reason: &str, start: impl FnOnce() -> Result<Started>) -> Result<()> {
        self.choose_host_with(|| start().map(|started| (started, reason.to_owned())))
    }

    /// Makes a new choice of host as [`Self::choose_host`] does, for a step that finds the words of
    /// its choice inside the gate, from what it reads there: `start` returns them with what it
    /// makes ready.
    ///
    /// # Errors
    ///
    /// Returns what `start` returns. The settle step runs after a failed `start` as after a good
    /// one, and ends the choice and the links that the file it reads does not name.
    pub fn choose_host_with(
        &self,
        start: impl FnOnce() -> Result<(Started, String)>,
    ) -> Result<()> {
        self.choosing(|| start().map(Some), |_| ()).act.map(|_| ())
    }

    /// Takes the decision of which computer to use, as [`Self::choose_host_with`] makes a choice:
    /// `start` answers what it makes ready, or none when the decision starts no keeper. The answer
    /// is whether a choice was made.
    ///
    /// `tell` runs in the same hold of the choice gate, after the settle step, and is the only place
    /// that writes the words of a decision: no act that takes them away can come between the step
    /// and the words, and the words say only what the step read.
    pub fn decide_host(
        &self,
        start: impl FnOnce() -> Option<(Started, String)>,
        tell: impl FnOnce(&Settled<bool>),
    ) -> Settled<bool> {
        self.choosing(|| Ok(start()), tell)
    }

    /// The choice gate held, `start` makes a choice ready, or none, and the choice is made; the
    /// settle step then ends the act, on the error arm as on the good one, and `after` runs in the
    /// same hold.
    fn choosing(
        &self,
        start: impl FnOnce() -> Result<Option<(Started, String)>>,
        after: impl FnOnce(&Settled<bool>),
    ) -> Settled<bool> {
        #[cfg(feature = "testing")]
        self.pauses.before_gate.wait();
        let _gate = self.lock_choice_gate();
        #[cfg(feature = "testing")]
        self.pauses.before_start.wait();
        let act = start().map(|ready| {
            let Some((started, reason)) = ready else {
                return false;
            };
            let chosen = self.contact.choose(&started.target, &reason);
            let choice = chosen.value;
            let task = (started.spawn)(choice);
            let stale = self.contact.set_task(choice, task);
            #[cfg(feature = "testing")]
            self.pauses.before_cleanup.wait();
            // The sessions opened on the host before are let go with it, and the tokens that
            // opened them are forgotten, after the owner tells the host changed: a call that read
            // the host before the change then finds the generation moved when it hands its link
            // over.
            self.plugin_setup.clear();
            self.paired_links.close_all();
            #[cfg(feature = "testing")]
            self.pauses.after_cleanup.wait();
            drop((chosen.disposal, stale));
            true
        });
        let settled = self.settled(act);
        after(&settled);
        settled
    }

    /// The settle step, the one thing that ends every act that can change which computer the
    /// commands reach. The caller holds the choice gate. It reads the file that keeps the choice
    /// and the records in one view, sets the device's memory of the host in use from them, and ends
    /// the choice and the session links that the file does not name: the choice through the owner,
    /// so its number advances and a keeper that connects late is refused as stale, then the
    /// links. It writes no file. A computer's own host is left as it is.
    ///
    /// The session links follow the pairing: they are let go when a choice ends here, and also
    /// when the memory no longer names the pairing that it named before the step, whether or not
    /// a choice stood for it.
    ///
    /// Where what the step read differs from what the device remembered before it, the words that
    /// the take-up stored are taken away: they said what an earlier read made of the choice. A
    /// decision writes its own words after its step.
    ///
    /// The answer is what the step read, or none where no device is open.
    pub fn settle_under_the_gate(&self) -> Option<Settle> {
        let device = self.device.get()?;
        let settled = device.settle(self.contact.holding());
        if settled.seen != settled.before {
            self.contact.say_takeup(None);
        }
        // The selection changes before the links' generation advances, and nothing awaits.
        let ended = settled.ends.then(|| {
            self.contact
                .end_choice_unless(settled.seen.pairing().as_ref())
        });
        let choice_ended = ended.as_ref().is_some_and(|ended| ended.value);
        if choice_ended || settled.left_a_pairing() {
            self.plugin_setup.clear();
            self.paired_links.close_all();
        }
        drop(ended);
        Some(settled)
    }

    /// Ends an act: the settle step runs whatever the act answered, and what it read stays apart
    /// from what the act answered.
    fn settled<T, E>(&self, act: std::result::Result<T, E>) -> Settled<T, E> {
        Settled {
            act,
            read: self.settle_under_the_gate(),
        }
    }

    /// The settle step under the choice gate, for the first settle after the gate is set and for
    /// any act that holds the gate through the device.
    pub fn settle(&self) {
        drop(self.under_the_choice_gate(|| self.settle_under_the_gate()));
    }

    /// Takes the lock a choice of host is made under. A free lock is taken at once. One that is held
    /// is waited for through [`blocking`], so the task that waits does not keep its worker from the
    /// tasks of the same runtime, nor the runtime's timers and I/O, which go with a worker that
    /// waits in a plain lock.
    fn lock_choice_gate(&self) -> MutexGuard<'_, ()> {
        match self.choice_gate.try_lock() {
            Ok(gate) => gate,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => blocking(|| {
                #[cfg(test)]
                self.gate_waits
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.choice_gate
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
            }),
        }
    }

    /// Runs `work` under the lock a choice of host is made under, so that it is done before a
    /// choice or a forget that is under way, or after it, and never in the middle of one.
    pub fn under_the_choice_gate<T>(&self, work: impl FnOnce() -> T) -> T {
        let _gate = self.lock_choice_gate();
        work()
    }

    /// Forgets `pairing` under the lock a choice of host is made under, and ends the
    /// connection to it when it was the one in use.
    ///
    /// `forget` removes this computer's record of the host. It runs inside the lock, so a choice
    /// made at the same time is made before it or after it. The owner drops what it holds of the
    /// host, and when the host was in use its task ends and no host is: the task of the choice may
    /// have been in the middle of reaching the host, and its result is dropped because its choice
    /// is no longer the current one.
    ///
    /// An uncertain removal still ends contact and withdraws draft writes. Only a confirmed
    /// absence permits deletion. The reason is set only for a durable removal.
    ///
    /// The settle step ends the act whatever `forget` answered: where `forget` failed, what the
    /// file and the records then say decides which choice stands, and the answer says that the act
    /// failed.
    pub fn forget_host(
        &self,
        pairing: PairingId,
        reason: &str,
        forget: impl FnOnce(PairingId) -> std::result::Result<Removal, ForgetFailure>,
    ) -> SettledForget {
        let gate = self.lock_choice_gate();
        let act = forget(pairing).map(|removal| {
            let forgotten = self.contact.forget(
                pairing.host_device_id,
                matches!(removal, Removal::Gone(None)).then_some(reason),
            );
            let withdrawal = self.paired_drafts.withdraw(pairing.device_id);
            if forgotten.value {
                self.plugin_setup.clear();
                self.paired_links.close_all();
            }
            (removal, withdrawal)
        });
        let Settled { act, read } = self.settled(act);
        drop(gate);
        let mut absent = false;
        let act = act.map(|(removal, withdrawal)| {
            // A failed read after the write can leave the result unknown until this settle.
            absent = matches!(removal, Removal::Gone(_))
                || read
                    .as_ref()
                    .and_then(|step| step.lists(pairing.host_device_id))
                    == Some(false);
            if absent {
                withdrawal.clean();
            }
            match removal {
                Removal::Gone(error) => error,
                Removal::Unknown(error) => Some(error),
            }
        });
        SettledForget { act, read, absent }
    }

    /// Installs a live connection with no host in use, for a suite that holds a connection of its
    /// own making.
    #[cfg(feature = "testing")]
    pub fn connected(&self, connection: Connection) {
        drop(self.contact.install(connection));
    }

    /// The session every command goes through.
    ///
    /// # Errors
    ///
    /// Returns `HOST_NOT_CONFIGURED` when there is no connection, which is the same answer the
    /// interface gets for a host that went away.
    pub fn session(&self) -> Result<Arc<Session>> {
        self.contact
            .held()
            .as_ref()
            .map(Connection::session)
            .ok_or_else(CommandError::not_connected)
    }

    /// The live connection itself, for what has to open another to the same host.
    ///
    /// # Errors
    ///
    /// Returns `HOST_NOT_CONFIGURED` when there is no connection.
    pub fn connection(&self) -> Result<Connection> {
        self.contact.held().ok_or_else(CommandError::not_connected)
    }

    /// Replaces the connection `session` is with one the host admits, when it is the one held to
    /// the host on this machine and that host has withdrawn it.
    ///
    /// A revision of the whole host withdraws the connections the host admitted before it, and a
    /// revocation of one device is not one. The host refuses every request on a withdrawn connection
    /// and keeps it open, so a connection that is held and not asked for what it is refused goes on
    /// being refused, and nothing ends it. The connection's supervision calls this when the host
    /// refuses a request on it as not permitted or answers one with an outcome it does not know,
    /// whichever path of the application made the request, except a read sent with
    /// `read_unsignalled`: that one asks whether the connection was withdrawn, and its refusal is
    /// its answer. The host is asked for its devices, which it lists to any connection of this
    /// computer's that it admits and to no other: a refusal of that over this connection, and an
    /// answer over another, say it was withdrawn, where one request's refusal for its own reasons
    /// does not. The other takes its place, and the withdrawn one is ended, which the supervision
    /// takes up in turn.
    pub async fn replace_if_withdrawn(&self, session: &Arc<Session>) {
        let Some(connection) = self.contact.held() else {
            return;
        };
        // Only the connection to the host on this machine is replaced. A host this device is paired
        // with closes each network connection whose registration it withdrew, so the supervision
        // already sees that end and connects again; nothing here replaces one.
        if Arc::ptr_eq(&connection.session(), session)
            && matches!(connection.standing(), Standing::Owner)
        {
            #[cfg(feature = "testing")]
            self.pauses.before_replacement.wait();
            crate::settings::connected::listed_replacing(&connection, &self.replacer()).await;
        }
    }

    /// What replaces a withdrawn connection held to the host on this machine.
    #[must_use]
    pub fn replacer(&self) -> crate::connection::Replacer {
        let owner = Arc::clone(&self.contact);
        #[cfg(feature = "testing")]
        let pauses = Arc::clone(&self.pauses);
        Arc::new(move |withdrawn, fresh| {
            // The receiver is taken before the connection is installed, so that nothing the host
            // sends on it before the keeper takes it up is lost. The withdrawn session is closed
            // when the owner's answer is dropped, after the swap and outside the owner.
            let events = fresh.session().events();
            drop(owner.replaced(withdrawn, fresh, events));
            #[cfg(feature = "testing")]
            pauses.after_replacement.wait();
        })
    }

    /// The identity the host gave this device, the environment and the session of one connection,
    /// read together so they cannot belong to two hosts.
    ///
    /// # Errors
    ///
    /// Returns `HOST_NOT_CONFIGURED` when there is no connection, and a refusal when the
    /// connection is to the host on this machine, where this application is the owner and not a
    /// paired device.
    pub fn paired_snapshot(
        &self,
    ) -> Result<(kr_protocol::ids::DeviceId, EnvironmentId, Arc<Session>, u64)> {
        let (device_id, environment_id, session, _, link) = self.paired_parts()?;
        Ok((device_id, environment_id, session, link))
    }

    pub(crate) fn capture_sweep(
        &self,
        device: kr_protocol::ids::DeviceId,
        environment: EnvironmentId,
        link: u64,
        session: &Arc<Session>,
    ) -> bool {
        self.paired_snapshot().is_ok_and(|(id, env, held, number)| {
            id == device && env == environment && number == link && Arc::ptr_eq(&held, session)
        })
    }

    /// The device, the environment and the session of the connection to a paired host, read
    /// together, whether the host's grant answers to an organisation, and the number the contact
    /// owner installed the connection as.
    fn paired_parts(
        &self,
    ) -> Result<(
        kr_protocol::ids::DeviceId,
        EnvironmentId,
        Arc<Session>,
        bool,
        u64,
    )> {
        let (link, connection) = self.paired_drafts.capture(&self.contact)?;
        match connection.standing() {
            Standing::Paired {
                device_id, host, ..
            } => Ok((
                *device_id,
                connection.environment_id(),
                connection.session(),
                host.proposed_grant.organisation.as_ref().is_some(),
                link,
            )),
            Standing::Owner => Err(CommandError::refused(
                "this application is the owner of the host it is connected to, not a paired device",
            )),
        }
    }

    /// The host this application is connected to as a paired device, as an upload or a draft is kept
    /// for it: the connection, this device's principal on it and, when the host's grant answers to
    /// an organisation, the account signed in.
    ///
    /// # Errors
    ///
    /// As [`Self::paired_snapshot`], and a refusal when the host answers to an organisation and no
    /// account is signed in.
    pub async fn paired(&self) -> Result<crate::open_transfers::Paired> {
        let (device_id, environment_id, session, organisation, link) = self.paired_parts()?;
        let account = self.account_of(organisation).await?;
        Ok(crate::open_transfers::Paired {
            device_id,
            environment_id,
            account,
            session,
            link,
        })
    }

    /// Whose uploads and drafts are read on the paired host this application is connected to or was
    /// told to use. It needs no connection: while the host is out of reach the application still
    /// says what it holds. An organisation host's account is the one signed in, and when none is
    /// the answer names no account, which no kept entry has.
    ///
    /// # Errors
    ///
    /// As [`Self::paired_snapshot`] when there is no paired host to read.
    pub async fn paired_who(&self) -> Result<crate::open_transfers::Who> {
        match self.paired_parts() {
            Ok((device_id, environment_id, _, organisation, _)) => Ok(crate::open_transfers::Who {
                device_id,
                environment_id: Some(environment_id),
                account: self.account_of(organisation).await?,
            }),
            Err(error) => {
                let context = self.paired_context()?.ok_or(error)?;
                let organisation = context.host.proposed_grant.organisation.as_ref().is_some();
                Ok(crate::open_transfers::Who {
                    device_id: context.host.device_id,
                    environment_id: None,
                    account: self.account_of(organisation).await.unwrap_or(None),
                })
            }
        }
    }

    /// Whether the host this application is paired with answers to an organisation: read from the
    /// connection when there is one and from the record of the host when there is none, so the
    /// answer holds while the connection is down.
    fn organisation_host(&self) -> bool {
        match self.paired_parts() {
            Ok((_, _, _, organisation, _)) => organisation,
            // A choice that is not known has no record to read: this answers for no host, and the
            // command that asks is refused where it reads the host in use.
            Err(_) => self.paired_context().is_ok_and(|context| {
                context.is_some_and(|context| {
                    context.host.proposed_grant.organisation.as_ref().is_some()
                })
            }),
        }
    }

    /// As [`Self::paired`], for a command the page made under the account that `mark` names. On a host
    /// whose grant answers to an organisation a mark that is not the account signed in now, and a
    /// missing mark, are refused with the sign-in words, at the command's entry; on another host
    /// nothing is compared. The account is read once, so the command goes on under the account it
    /// was checked against. The mark is checked before the connection is asked for: a change of the
    /// account ends the connection to a host that answers to an organisation at once, so a command
    /// made under the earlier account finds none and is told to sign in, not that the host is out
    /// of reach.
    ///
    /// # Errors
    ///
    /// As [`Self::paired`], and the refusal above.
    pub async fn paired_for(&self, mark: Option<&str>) -> Result<crate::open_transfers::Paired> {
        let parts = self.paired_parts();
        let organisation = match &parts {
            Ok((_, _, _, organisation, _)) => *organisation,
            Err(_) => self.organisation_host(),
        };
        let account = self.account_of(organisation).await?;
        stamp_matches(organisation, account, mark)?;
        let (device_id, environment_id, session, _, link) = parts?;
        Ok(crate::open_transfers::Paired {
            device_id,
            environment_id,
            account,
            session,
            link,
        })
    }

    /// As [`Self::paired_who`], for a command the page made under the account that `mark` names,
    /// checked as [`Self::paired_for`] checks it.
    ///
    /// # Errors
    ///
    /// As [`Self::paired_who`], and the refusal of [`Self::paired_for`].
    pub async fn paired_who_for(&self, mark: Option<&str>) -> Result<crate::open_transfers::Who> {
        let who = self.paired_who().await?;
        stamp_matches(self.organisation_host(), who.account, mark)?;
        Ok(who)
    }

    /// Whether the transfer `transfer_id` is `who`'s to read or to bind. On a host whose grant
    /// answers to an organisation the host knows the device and not the account, so the transfer
    /// must be named by a record of the signed-in account: an upload this device holds, an entry
    /// kept for it, or an attachment of a draft it keeps. On a host with no organisation nothing is
    /// compared.
    #[must_use]
    pub fn holds_transfer(
        &self,
        who: &crate::open_transfers::Who,
        transfer_id: kr_protocol::ids::TransferId,
    ) -> bool {
        who.account.is_none()
            || self.transfers().holds(who, transfer_id)
            || self.paired_drafts().holds(who, transfer_id)
    }

    /// The account the records of a paired host are kept for: the account signed in on a host whose
    /// grant answers to an organisation, none on another.
    ///
    /// # Errors
    ///
    /// Returns a refusal when the host answers to an organisation and no account is signed in.
    pub async fn account_of(
        &self,
        organisation: bool,
    ) -> Result<Option<kr_client::services::AccountMark>> {
        #[cfg(all(test, feature = "testing", target_os = "linux"))]
        if let Some(hold) = self.paired_drafts.before_account.get() {
            hold.arrive(true);
        }
        if !organisation {
            return Ok(None);
        }
        let desk = self.device()?.leases().cloned();
        let mark = match desk {
            Some(desk) => desk.account().await,
            None => None,
        };
        mark.map(Some).ok_or_else(|| {
            CommandError::refused(kr_client::organisation::LeaseStop::SignIn.to_string())
        })
    }

    /// The sessions this application has opened on a host it is paired with.
    #[must_use]
    pub fn paired_links(&self) -> &Arc<crate::standing::PairedLinks> {
        &self.paired_links
    }

    /// The device and the host a session of a paired host is opened on, when this application is
    /// not the owner of the host it is connected to: the host it is connected to, or, while that
    /// connection is being taken up again, the one it was told to use.
    ///
    /// Opened sessions have connections of their own, so they do not wait for the main one. With
    /// no connection and no host in use the application is on its own machine, where a session's
    /// worker is reached by its descriptor. The device is asked after the owner has answered, so
    /// the owner is never held while the device's records are read.
    ///
    /// # Errors
    ///
    /// Returns a local failure when no connection is held and the host in use is not known: its
    /// saved choice or the list of pairings could not be read. That says nothing about which host
    /// is in use, so a command is refused and no route is opened as if none were.
    pub fn paired_context(&self) -> Result<Option<PairedContext>> {
        let Some(device) = self.device.get() else {
            return Ok(None);
        };
        loop {
            // The choice and the connection are read together, and read again once the device has
            // answered: a choice that completed meanwhile, or a connection that arrived, makes the
            // device's answer one about a host that is no longer the one in use.
            let stand = self.contact.stand();
            match stand.held.as_ref().map(Connection::standing) {
                Some(Standing::Owner) => return Ok(None),
                Some(Standing::Paired { host, .. }) => {
                    return Ok(Some(PairedContext {
                        device: Arc::clone(device),
                        host: (**host).clone(),
                    }));
                }
                None => {
                    // Records that cannot be read say nothing about the host in use: the error
                    // goes to the command, which is refused with it.
                    let host = device.host_in_use()?;
                    #[cfg(feature = "testing")]
                    self.pauses.device_read.wait();
                    if self.contact.stands_as(&stand) {
                        return Ok(host.map(|host| PairedContext {
                            device: Arc::clone(device),
                            host,
                        }));
                    }
                }
            }
        }
    }

    /// The environment the connection belongs to, as the host stamped it on the handshake.
    ///
    /// # Errors
    ///
    /// Returns `HOST_NOT_CONFIGURED` when there is no connection.
    pub fn environment_id(&self) -> Result<EnvironmentId> {
        self.contact
            .held()
            .as_ref()
            .map(Connection::environment_id)
            .ok_or_else(CommandError::not_connected)
    }

    /// What the interface is told about the connection, as the revision it stands at.
    #[must_use]
    pub fn connection_state(&self) -> Publication {
        self.contact.snapshot()
    }

    /// Records this computer as a device that pairs, once it has been opened, and the platform it
    /// takes invitations in from.
    pub fn opened(
        &self,
        device: Arc<Device>,
        owner: Arc<Owner>,
        intake: Arc<dyn IntakePlatform>,
        revocations: Arc<crate::revocation::Revocations>,
    ) {
        let _ = self.device.set(device);
        let _ = self.owner.set(owner);
        let _ = self.intake.set(intake);
        let _ = self.revocations.set(revocations);
        // Once they are open, so that nothing that asks in between hears of a failure that is over.
        *self
            .records_failure
            .write()
            .expect("the state lock is not poisoned") = None;
    }

    /// Takes the turn to try opening this computer's pairing records, which is held until the try
    /// ends.
    pub fn opening_records(&self) -> MutexGuard<'_, ()> {
        self.opening_records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether this computer's pairing records are open.
    pub fn records_are_open(&self) -> bool {
        self.device.get().is_some()
    }

    /// Records why this computer's pairing records are not open, for the commands that need them to
    /// say. A later try that fails records its own reason in its place.
    pub fn records_not_opened(&self, why: RecordsNotOpen) {
        *self
            .records_failure
            .write()
            .expect("the state lock is not poisoned") = Some(why);
    }

    /// The failure of a command that needs the pairing records when they are not open.
    ///
    /// The words say what does not work and why, and what to do. They are stated: a locked device
    /// is told to be unlocked, which opens the records without another start, and any other cause
    /// is told to start the application again.
    fn records_unavailable(&self) -> CommandError {
        let lacks = "This device cannot pair with a host or use the hosts it is paired with";
        let words = match self
            .records_failure
            .read()
            .expect("the state lock is not poisoned")
            .as_ref()
        {
            Some(RecordsNotOpen::Locked) => format!(
                "{lacks} yet, because it is locked. KalaReach opens its pairing records when you \
                 unlock it."
            ),
            Some(RecordsNotOpen::Failed(cause)) => format!(
                "{lacks}, because its pairing records could not be opened. The cause: {}. Close \
                 KalaReach and open it again to try once more.",
                cause.trim_end_matches('.')
            ),
            None => format!(
                "{lacks}, because its pairing records are not open. Close KalaReach and open it \
                 again to try once more."
            ),
        };
        CommandError::stated(ErrorCode::ResourceUnavailable, words)
    }

    /// This computer as a device that pairs.
    ///
    /// # Errors
    ///
    /// Returns a stated local failure, with its cause, when its keys or records could not be
    /// opened.
    pub fn device(&self) -> Result<Arc<Device>> {
        self.device
            .get()
            .cloned()
            .ok_or_else(|| self.records_unavailable())
    }

    /// This computer's owner confirmations.
    ///
    /// # Errors
    ///
    /// Returns a stated local failure, with its cause, when its keys or records could not be
    /// opened.
    pub fn owner(&self) -> Result<Arc<Owner>> {
        self.owner
            .get()
            .cloned()
            .ok_or_else(|| self.records_unavailable())
    }

    /// This computer's revocations of devices on the hosts it owns.
    ///
    /// # Errors
    ///
    /// Returns a stated local failure, with its cause, when its keys or records could not be
    /// opened.
    pub fn revocations(&self) -> Result<Arc<crate::revocation::Revocations>> {
        self.revocations
            .get()
            .cloned()
            .ok_or_else(|| self.records_unavailable())
    }

    /// What a revocation is told of this application beyond this computer's records: the host on
    /// this computer, when the application is connected to it, the sync service, and settings.
    #[must_use]
    pub fn revocation_context(&self) -> crate::revocation::Context {
        crate::revocation::Context {
            local: self.connection().ok(),
            replace: self.replacer(),
            origin: self.sync_service().ok().map(|service| service.origin()),
            settings: self.settings().ok(),
            mailbox: self.mailbox.get().cloned(),
        }
    }

    /// Records the sync service this computer is set to use.
    pub fn sync_service_opened(&self, service: Arc<SyncService>) {
        let _ = self.sync_service.set(service);
    }

    /// Replaces the clients of the sync service this computer reaches. The first call is the one
    /// that stands, and it stands only if it comes before [`Self::sync_clients`] first runs: after
    /// that the clients are set, and this call changes nothing.
    pub fn sync_clients_replaced(&self, clients: Arc<dyn crate::services::SyncServices>) {
        let _ = self.sync_clients.set(clients);
    }

    /// The clients of the sync service that were installed with [`Self::sync_clients_replaced`] or
    /// made by [`Self::sync_clients`], when either has happened.
    #[must_use]
    pub fn installed_sync_clients(&self) -> Option<Arc<dyn crate::services::SyncServices>> {
        self.sync_clients.get().cloned()
    }

    /// The clients of the sync service this computer reaches: the ones installed with
    /// [`Self::sync_clients_replaced`], or the managed ones signing with `identity`'s key.
    #[must_use]
    pub fn sync_clients(
        &self,
        identity: &crate::device::DeviceIdentity,
    ) -> Arc<dyn crate::services::SyncServices> {
        Arc::clone(self.sync_clients.get_or_init(|| {
            Arc::new(crate::services::ManagedSyncServices::new(
                identity.keys.authorisation.clone(),
            ))
        }))
    }

    /// Records this computer's reader of its own mailbox, once it has been opened.
    pub fn mailbox_opened(&self, desk: Arc<crate::mailbox::MailboxDesk>) {
        let _ = self.mailbox.set(desk);
    }

    /// The inboxes of the hosts this device is paired with and is not using.
    #[must_use]
    pub fn inbox(&self) -> Arc<crate::inbox::InboxDesk> {
        Arc::clone(&self.inbox)
    }

    /// Records this phone's notifications, once they have been opened.
    pub fn push_opened(&self, desk: Arc<crate::push::PushDesk>) {
        let _ = self.push.set(desk);
    }

    /// This phone's notifications, when it has any: a computer has none.
    #[must_use]
    pub fn push(&self) -> Option<Arc<crate::push::PushDesk>> {
        self.push.get().cloned()
    }

    /// Records this computer's recovery seed and bundle, once they have been opened.
    pub fn recovery_opened(&self, recovery: Arc<Recovery>) {
        let _ = self.recovery.set(recovery);
    }

    /// This computer's reader of its own mailbox.
    ///
    /// # Errors
    ///
    /// Returns a local failure when this computer's records could not be opened.
    pub fn mailbox(&self) -> Result<Arc<crate::mailbox::MailboxDesk>> {
        self.mailbox.get().cloned().ok_or_else(|| {
            CommandError::local_failure("this computer's reader of its mailbox is not open")
        })
    }

    /// The sync service this computer is set to use.
    ///
    /// # Errors
    ///
    /// Returns a local failure when this computer's data directory could not be found.
    pub fn sync_service(&self) -> Result<Arc<SyncService>> {
        self.sync_service.get().cloned().ok_or_else(|| {
            CommandError::local_failure("this computer's sync service setting could not be opened")
        })
    }

    /// This computer's recovery seed and bundle.
    ///
    /// # Errors
    ///
    /// Returns a local failure when this computer's keys or records could not be opened.
    pub fn recovery(&self) -> Result<Arc<Recovery>> {
        self.recovery.get().cloned().ok_or_else(|| {
            CommandError::local_failure("this computer's recovery records could not be opened")
        })
    }

    /// The person's settings.
    ///
    /// # Errors
    ///
    /// Returns a local failure when this computer's data directory could not be found.
    pub fn settings(&self) -> Result<Arc<crate::settings::Settings>> {
        self.settings.get().cloned().ok_or_else(|| {
            CommandError::local_failure("this computer's settings could not be opened")
        })
    }

    /// Where this computer takes invitations in from.
    ///
    /// # Errors
    ///
    /// Returns a stated local failure, with its cause, when its keys or records could not be
    /// opened.
    pub fn intake(&self) -> Result<Arc<dyn IntakePlatform>> {
        self.intake
            .get()
            .cloned()
            .ok_or_else(|| self.records_unavailable())
    }

    /// Remembers that the person chose this destination in a save dialog.
    ///
    /// An export writes only where a dialog put it. The WebView never names a path: it asks for a
    /// destination, the platform's own dialog answers, and the answer is kept here until the one
    /// write that uses it. Without this the export commands would be a general file write with a
    /// path the page chose.
    pub fn allow_export_to(&self, path: std::path::PathBuf) {
        let mut allowed = self
            .export_destinations
            .lock()
            .expect("the export lock is not poisoned");
        // A handful at most: a person can have several dialogs open, and an abandoned one should
        // not keep its destination writable for the life of the application.
        if allowed.len() >= MAX_PENDING_EXPORTS {
            allowed.remove(0);
        }
        allowed.push(path);
    }

    /// Takes back a destination the person chose, once, for one write.
    ///
    /// # Errors
    ///
    /// Returns `PERMISSION_DENIED` for any path that is not one a save dialog returned.
    pub fn take_export_destination(&self, path: &std::path::Path) -> Result<std::path::PathBuf> {
        let mut allowed = self
            .export_destinations
            .lock()
            .expect("the export lock is not poisoned");
        match allowed.iter().position(|each| each == path) {
            Some(index) => Ok(allowed.remove(index)),
            None => Err(CommandError::refused(
                "an export is written only to a destination the save dialog returned",
            )),
        }
    }

    /// Marks the platform's file dialog for the disclosed checks as open until the answer is
    /// settled, or `None` where one is open already.
    ///
    /// The window does not wait for the dialog on every platform: the Linux back end opens it with
    /// no parent, so a person can leave the screen that asked and open it again. While it is open
    /// the file held is not what the next run reads, since the dialog may replace it, so
    /// [`held_authorised_file`](Self::held_authorised_file) says that it is open and
    /// [`take_authorised_file`](Self::take_authorised_file) refuses.
    pub fn open_file_dialog(&self) -> Option<FileDialogOpen<'_>> {
        let mut file = self.authorised_file();
        if file.dialog_open {
            return None;
        }
        file.dialog_open = true;
        Some(FileDialogOpen {
            state: self,
            settled: false,
        })
    }

    /// Remembers the file the person chose in the platform's file dialog for the disclosed checks,
    /// in place of any file chosen before.
    ///
    /// The read check reads only a file the person chose. The WebView never names a path: it asks
    /// for a choice, the platform's own dialog answers, and the answer is kept here, out of the
    /// page's reach, until the run that reads it.
    pub fn hold_authorised_file(&self, path: std::path::PathBuf) {
        self.authorised_file().held = Some(path);
    }

    /// The chosen file that no run has taken, which the next run would read, and whether the
    /// dialog that may replace it is open. It changes nothing.
    pub fn held_authorised_file(&self) -> HeldAuthorisedFile {
        let file = self.authorised_file();
        HeldAuthorisedFile {
            dialog_open: file.dialog_open,
            path: file.held.clone(),
        }
    }

    /// Takes the chosen file for one run, so that a choice serves one run and no more. No run
    /// takes it while the dialog is open.
    ///
    /// # Errors
    ///
    /// Returns [`FileDialogIsOpen`] where the dialog is open, and leaves the file held.
    pub fn take_authorised_file(
        &self,
    ) -> std::result::Result<Option<std::path::PathBuf>, FileDialogIsOpen> {
        let mut file = self.authorised_file();
        if file.dialog_open {
            return Err(FileDialogIsOpen);
        }
        Ok(file.held.take())
    }

    fn authorised_file(&self) -> MutexGuard<'_, AuthorisedFile> {
        self.authorised_file
            .lock()
            .expect("the authorised file's lock is not poisoned")
    }

    /// Remembers a file the platform said was dropped on this window.
    ///
    /// The page is told what was dropped so it can show it, and the page passes the path back when
    /// the person attaches it. Remembering it here is what makes that safe: a path the page names
    /// on its own was never dropped, and the upload refuses it.
    pub fn dropped(&self, paths: impl IntoIterator<Item = std::path::PathBuf>) {
        let mut held = self
            .dropped_files
            .lock()
            .expect("the drop lock is not poisoned");
        for path in paths {
            if held.len() >= MAX_PENDING_DROPS {
                held.remove(0);
            }
            held.push(path);
        }
    }

    /// Takes back a dropped file, once, for one upload.
    ///
    /// # Errors
    ///
    /// Returns `PERMISSION_DENIED` for any path this window was not given.
    pub fn take_dropped_file(&self, path: &std::path::Path) -> Result<std::path::PathBuf> {
        let mut held = self
            .dropped_files
            .lock()
            .expect("the drop lock is not poisoned");
        match held.iter().position(|each| each == path) {
            Some(index) => Ok(held.remove(index)),
            None => Err(CommandError::refused(
                "a file is attached by dropping it on this window",
            )),
        }
    }

    /// The attempts to share, accept, take back and hand over that this application keeps.
    #[must_use]
    pub fn shares(&self) -> Arc<crate::sharing::ShareDesk> {
        Arc::clone(&self.shares)
    }

    /// The confirmations of deleting a copy that left the host, which wait for their deletion.
    #[must_use]
    pub const fn retained(&self) -> &crate::retained::Deletions {
        &self.retained
    }

    /// The questions this application has read, and the answers it keeps.
    #[must_use]
    pub const fn questions(&self) -> &crate::questions::QuestionDesk {
        &self.questions
    }

    /// The quiet items that ask this phone to open a web address, as parsed for the person to review.
    #[must_use]
    pub const fn link_items(&self) -> &crate::link_item::LinkDesk {
        &self.link_items
    }

    /// Gives what this application keeps on this device its place under the data directory: the
    /// answers a host did not confirm, the drafts a person has not sent and the person's
    /// settings. The application does this once, at start, before any command can run.
    pub fn keep_under(&self, data: &std::path::Path) {
        let _ = self
            .settings
            .set(Arc::new(crate::settings::Settings::open(data)));
        self.questions.keep_at(crate::questions::kept_in(data));
        self.drafts.keep_at(data.to_path_buf());
        self.transfers.keep_at(crate::open_transfers::kept_in(data));
        self.paired_drafts
            .keep_at(crate::open_transfers::kept_in(data));
        self.channels.keep_at(data.to_path_buf());
        self.plugin_setup.keep_under(data);
        self.shares.keep_at(crate::sharing::kept_in(data));
    }

    /// The drafts this device keeps.
    #[must_use]
    pub fn drafts(&self) -> Arc<crate::drafts::DraftDesk> {
        Arc::clone(&self.drafts)
    }

    /// The files this device sends to a host it is paired with.
    #[must_use]
    pub fn transfers(&self) -> Arc<crate::open_transfers::Desk> {
        Arc::clone(&self.transfers)
    }

    /// The drafts this device keeps on the hosts it is paired with.
    #[must_use]
    pub fn paired_drafts(&self) -> Arc<crate::paired_drafts::Drafts> {
        Arc::clone(&self.paired_drafts)
    }

    /// The messages this device keeps that were sent over a channel that confirms nothing.
    #[must_use]
    pub fn channels(&self) -> Arc<crate::channel_messages::ChannelDesk> {
        Arc::clone(&self.channels)
    }
}

/// The device and the host a session is opened on.
#[derive(Clone)]
pub struct PairedContext {
    /// This computer as a device that pairs.
    pub device: Arc<Device>,
    /// The host it is paired with and uses.
    pub host: kr_client::pairing::paired::PairedHost,
}

/// How many save destinations may be waiting for their write at once.
const MAX_PENDING_EXPORTS: usize = 8;

/// How many dropped files may be waiting to be attached at once.
const MAX_PENDING_DROPS: usize = 64;

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

/// Runs `wait`, which blocks the thread, so that it keeps no worker of the runtime from the
/// runtime's other tasks: on a multi-threaded runtime `block_in_place` moves them to another worker.
/// On a runtime with one thread, where `block_in_place` panics, and with no runtime at all, the
/// thread blocks.
fn blocking<T>(wait: impl FnOnce() -> T) -> T {
    let multi_threaded = tokio::runtime::Handle::try_current().is_ok_and(|runtime| {
        runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
    });
    if multi_threaded {
        tokio::task::block_in_place(wait)
    } else {
        wait()
    }
}

/// Seams the application's own suites act through.
#[cfg(feature = "testing")]
pub mod testing {
    use std::sync::{Mutex, PoisonError, mpsc};

    use tokio::sync::oneshot;

    /// A pause a suite set at one place of the state's own steps. The step that reaches the place
    /// waits until the hold is released or dropped.
    #[derive(Debug)]
    pub struct Hold {
        reached: oneshot::Receiver<()>,
        release: mpsc::Sender<Release>,
    }

    /// What a hold tells the step that waits at it.
    #[derive(Clone, Copy, Debug)]
    enum Release {
        /// Go on.
        Go,
        /// Stop, as a panic in the step would stop it.
        Stop,
    }

    impl Hold {
        /// Resolves once a step has reached the place and waits there.
        pub async fn reached(&mut self) {
            let _ = (&mut self.reached).await;
        }

        /// Lets the waiting step go on.
        pub fn release(self) {
            let _ = self.release.send(Release::Go);
        }

        /// Stops the waiting step: it leaves the wait through `std::panic::resume_unwind`, as a
        /// panic in that step would leave it, with no panic message of its own.
        pub fn stop(self) {
            let _ = self.release.send(Release::Stop);
        }
    }

    /// One place a step can be paused at.
    #[derive(Debug, Default)]
    pub(super) struct Place(Mutex<Option<(oneshot::Sender<()>, mpsc::Receiver<Release>)>>);

    impl Place {
        fn set(&self) -> Hold {
            let (reached, reached_by) = oneshot::channel();
            let (release, released) = mpsc::channel();
            *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((reached, released));
            Hold {
                reached: reached_by,
                release,
            }
        }

        /// Waits here when a suite paused this place, once. The step that waits is a plain
        /// function (the choice of a host, the read of the device's records, the replacer), which
        /// cannot await, or an `async fn` on a task of Tauri's multi-threaded runtime (the
        /// supervision's question of whether a connection was withdrawn). Neither awaits the wait:
        /// each blocks its thread as the choice gate does ([`super::blocking`]), which moves the
        /// runtime's other tasks to another worker.
        pub(super) fn wait(&self) {
            let held = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some((reached, released)) = held {
                let _ = reached.send(());
                if let Ok(Release::Stop) = super::blocking(|| released.recv()) {
                    std::panic::resume_unwind(Box::new("the held step was stopped"));
                }
            }
        }
    }

    /// Every place a step can be paused at.
    #[derive(Debug, Default)]
    pub(super) struct Pauses {
        pub(super) setup_read: Place,
        pub(super) device_read: Place,
        pub(super) before_gate: Place,
        pub(super) before_start: Place,
        pub(super) before_cleanup: Place,
        pub(super) after_cleanup: Place,
        pub(super) before_replacement: Place,
        pub(super) after_replacement: Place,
    }

    /// Where in the making of a choice of host a step is paused.
    #[derive(Clone, Copy, Debug)]
    pub enum ChoicePoint {
        /// Before the choice gate is taken: the choice is resolved and holds nothing.
        BeforeGate,
        /// Inside the choice gate, before the choice is made ready.
        BeforeStart,
        /// Inside the choice gate, after the owner has accepted the choice and before the sessions
        /// the host before held are let go.
        BeforeCleanup,
        /// After the first close and before the settle step.
        AfterCleanup,
    }

    impl super::AppState {
        /// Pauses the next read of the device's records that `paired_context` makes, after the
        /// device has answered and before the owner is read again.
        #[must_use]
        pub fn hold_the_device_read(&self) -> Hold {
            self.pauses.device_read.set()
        }

        /// Holds a setup request after its final pairing read, outside the writer.
        #[must_use]
        pub fn hold_setup_read(&self) -> Hold {
            self.pauses.setup_read.set()
        }

        pub(crate) fn after_setup_read(&self) {
            self.pauses.setup_read.wait();
        }

        /// Pauses the next question of whether a connection was withdrawn that the connection's
        /// supervision asks ([`Self::replace_if_withdrawn`]) before the host is asked over it, and
        /// so before another connection is opened. The question and the opening are each given a
        /// time to answer in, and neither has begun at this pause, so a suite can hold the
        /// replacement here for as long as what it waits for takes.
        ///
        /// Only the supervision's question is paused. Settings sync's host lists and the Devices
        /// view ask the same question through `listed_replacing` without the pause, so a suite that
        /// holds the replacement here and also starts either of them can still see a replacement
        /// that the pause does not hold.
        #[must_use]
        pub fn hold_before_replacement(&self) -> Hold {
            self.pauses.before_replacement.set()
        }

        /// Pauses the next replacement of a withdrawn connection once the replacer has put the new
        /// connection in its place and dropped what the owner removed, which is where the withdrawn
        /// session has been closed. The pause is reached whether or not it was.
        #[must_use]
        pub fn hold_after_replacement(&self) -> Hold {
            self.pauses.after_replacement.set()
        }

        /// Pauses the next choice of a host at `point`; the choice gate is held at every point but
        /// the first.
        #[must_use]
        pub fn hold_the_choice_at(&self, point: ChoicePoint) -> Hold {
            match point {
                ChoicePoint::BeforeGate => self.pauses.before_gate.set(),
                ChoicePoint::BeforeStart => self.pauses.before_start.set(),
                ChoicePoint::BeforeCleanup => self.pauses.before_cleanup.set(),
                ChoicePoint::AfterCleanup => self.pauses.after_cleanup.set(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairing_for_test() -> PairingId {
        let host = kr_protocol::ids::DeviceId::new(kr_protocol::scalars::Uuid::from_bytes([7; 16]));
        PairingId {
            host_device_id: host,
            host_endpoint_id: kr_crypto::keys::DeviceKeys::generate()
                .unwrap()
                .public_keys()
                .transport,
            device_id: host,
        }
    }

    /// How long a thread or a task of a case is given to reach its place or to end once what held
    /// it is let go.
    const ENDS_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

    /// Joins `thread` once it has ended, within [`ENDS_WITHIN`]. A thread that stays held fails the
    /// case at the bound and never hangs it.
    fn joined_within<T>(thread: std::thread::JoinHandle<T>, name: &str) -> T {
        let until = std::time::Instant::now() + ENDS_WITHIN;
        while !thread.is_finished() {
            assert!(
                std::time::Instant::now() < until,
                "{name} ended within its bound"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        thread.join().unwrap_or_else(|_| panic!("{name} ended"))
    }

    #[test]
    fn a_new_application_is_unconnected_and_says_why() {
        let state = AppState::new();
        let connection = state.connection_state();
        assert!(!connection.connected);
        assert!(connection.reason.is_some());
        assert!(state.session().is_err());
        assert!(
            state.device().is_err(),
            "nothing pairs before the device is opened"
        );
    }

    /// When the pairing records could not be opened, every command that needs them says why in the
    /// person's words, and asks for nothing to wait for.
    #[test]
    fn commands_that_need_the_pairing_records_say_why_they_did_not_open() {
        let state = AppState::new();
        state.records_not_opened(RecordsNotOpen::Failed(
            "this device's boot could not be recorded: the disk is full".to_owned(),
        ));
        for error in [
            state.device().expect_err("not open"),
            state.owner().expect_err("not open"),
            state.intake().expect_err("not open"),
        ] {
            assert_eq!(error.code, ErrorCode::ResourceUnavailable);
            assert_eq!(error.user_action, "nothing", "waiting does not open them");
            assert!(
                error.message.contains("the disk is full"),
                "the cause is in the words: {}",
                error.message
            );
            assert!(
                error.message.contains("Close KalaReach and open it again"),
                "and so is what to do: {}",
                error.message
            );
        }
    }

    /// A locked device is told to be unlocked, and not to start the application again: closing
    /// it would leave the records as far out of reach as they were.
    #[test]
    fn a_locked_device_is_told_to_unlock_and_not_to_start_again() {
        let state = AppState::new();
        state.records_not_opened(RecordsNotOpen::Locked);
        let error = state.device().expect_err("not open");
        assert_eq!(error.code, ErrorCode::ResourceUnavailable);
        assert_eq!(error.user_action, "nothing", "the words say what to do");
        assert!(error.message.contains("locked"), "{}", error.message);
        assert!(error.message.contains("unlock"), "{}", error.message);
        assert!(
            !error.message.contains("open it again"),
            "closing the application does not unlock the device: {}",
            error.message
        );
    }

    /// KR-REQ-13.21: an export is written only where a save dialog put it; a path the page names
    /// is refused.
    #[test]
    fn an_export_destination_the_dialog_never_returned_is_refused() {
        let state = AppState::new();
        let error = state
            .take_export_destination(std::path::Path::new("/etc/passwd"))
            .expect_err("that path came from the page");
        assert_eq!(error.code, kr_protocol::error::ErrorCode::PermissionDenied);
    }

    /// KR-REQ-13.21: a destination the dialog returned serves one write and no more.
    #[test]
    fn a_chosen_destination_is_usable_once_and_not_twice() {
        let state = AppState::new();
        let chosen = std::path::PathBuf::from("/tmp/session.json");
        state.allow_export_to(chosen.clone());
        assert!(state.take_export_destination(&chosen).is_ok());
        assert!(
            state.take_export_destination(&chosen).is_err(),
            "one dialog is one write"
        );
    }

    /// KR-REQ-13.21: a file is uploaded only when it was dropped on this window; a path the page
    /// names is refused.
    #[test]
    fn a_path_this_window_was_never_given_is_not_uploadable() {
        let state = AppState::new();
        let error = state
            .take_dropped_file(std::path::Path::new("/Users/someone/.ssh/id_ed25519"))
            .expect_err("that file was not dropped on this window");
        assert_eq!(error.code, kr_protocol::error::ErrorCode::PermissionDenied);
    }

    /// KR-REQ-13.21: a dropped file serves one upload and no more.
    #[test]
    fn a_dropped_file_is_uploadable_once_and_not_twice() {
        let state = AppState::new();
        let dropped = std::path::PathBuf::from("/tmp/diagram.png");
        state.dropped([dropped.clone()]);
        assert!(state.take_dropped_file(&dropped).is_ok());
        assert!(
            state.take_dropped_file(&dropped).is_err(),
            "one drop is one upload"
        );
    }

    #[test]
    fn abandoned_destinations_do_not_accumulate_without_bound() {
        let state = AppState::new();
        for index in 0..MAX_PENDING_EXPORTS + 4 {
            state.allow_export_to(std::path::PathBuf::from(format!("/tmp/export-{index}")));
        }
        assert!(
            state
                .take_export_destination(std::path::Path::new("/tmp/export-0"))
                .is_err(),
            "the oldest abandoned destination is forgotten"
        );
        assert!(
            state
                .take_export_destination(std::path::Path::new(&format!(
                    "/tmp/export-{}",
                    MAX_PENDING_EXPORTS + 3
                )))
                .is_ok()
        );
    }

    /// A task that takes the choice gate while a choice holds it leaves its worker to the runtime's
    /// other tasks, whichever way it takes it: to run its work under the gate, to forget a host
    /// under it, or to make a choice under it. The runtime has one worker: a task that blocked it
    /// would stop every other task of the runtime, and its timers and I/O with them.
    #[cfg(feature = "testing")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_task_that_waits_for_the_choice_gate_leaves_its_worker_to_the_runtime() {
        use std::time::Duration;

        let state = Arc::new(AppState::new());
        for leg in 0..3 {
            let mut hold = state.hold_the_choice_at(testing::ChoicePoint::BeforeStart);
            // A choice that holds the gate, on a thread of its own, as the application runs one.
            let choosing = std::thread::spawn({
                let state = Arc::clone(&state);
                move || {
                    state.choose_host("reaching", || {
                        Err(CommandError::local_failure("the choice is not made"))
                    })
                }
            });
            tokio::time::timeout(ENDS_WITHIN, hold.reached())
                .await
                .unwrap_or_else(|_| {
                    panic!("leg {leg}: the choice reached its hold within its bound")
                });
            let waiting = tokio::spawn({
                let state = Arc::clone(&state);
                async move {
                    match leg {
                        0 => state.under_the_choice_gate(|| ()),
                        1 => drop(state.forget_host(pairing_for_test(), "forgetting", |_| {
                            Ok(Removal::Gone(None))
                        })),
                        _ => drop(state.choose_host("reaching", || {
                            Err(CommandError::local_failure("the choice is not made"))
                        })),
                    }
                }
            });
            // This thread is not a worker: it lets the task reach the gate and wait there, and
            // then looks for a task that only a free worker can run.
            let until = std::time::Instant::now() + ENDS_WITHIN;
            while state.gate_waits.load(std::sync::atomic::Ordering::SeqCst) < leg + 1
                && std::time::Instant::now() < until
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(
                state.gate_waits.load(std::sync::atomic::Ordering::SeqCst),
                leg + 1,
                "every contender found the gate held"
            );
            assert!(
                !waiting.is_finished(),
                "leg {leg}: the task waits for the gate while the choice holds it"
            );
            let other = tokio::spawn(async {});
            let ran = (0..200).any(|_| {
                std::thread::sleep(Duration::from_millis(25));
                other.is_finished()
            });
            assert!(
                ran,
                "leg {leg}: a task that waits for the choice gate keeps the runtime's only worker from its other tasks"
            );
            hold.release();
            assert!(joined_within(choosing, "the choice").is_err());
            tokio::time::timeout(ENDS_WITHIN, waiting)
                .await
                .unwrap_or_else(|_| panic!("leg {leg}: the task took the gate within its bound"))
                .expect("the task took the gate");
        }
    }

    /// A decision tells its words inside the hold of the choice gate that holds its step, and no
    /// other writer of the words comes between the step and the words: a forget, a choice and the
    /// settle step that are asked meanwhile wait for the gate, so the words stand while they wait,
    /// and the forget, which comes after, takes them away.
    #[test]
    fn the_words_of_a_decision_are_told_in_its_hold_and_the_writers_that_wait_come_after_them() {
        use std::time::Duration;

        const SAID: &str = "this phone could not choose a computer and will try again by itself.";
        let state = Arc::new(AppState::new());
        let standing = state.contact_owner().snapshot().reason.clone();
        let host = pairing_for_test();
        let mut waiting = Vec::new();
        let decided = state.decide_host(
            || None,
            |_| {
                assert!(
                    state.choice_gate.try_lock().is_err(),
                    "the words are told while the gate is held"
                );
                state.contact_owner().say_takeup(Some(SAID));
                waiting.push(std::thread::spawn({
                    let state = Arc::clone(&state);
                    move || drop(state.forget_host(host, "forgotten", |_| Ok(Removal::Gone(None))))
                }));
                waiting.push(std::thread::spawn({
                    let state = Arc::clone(&state);
                    move || state.settle()
                }));
                waiting.push(std::thread::spawn({
                    let state = Arc::clone(&state);
                    move || {
                        drop(state.choose_host("reaching", || {
                            Err(CommandError::local_failure("the choice is not made"))
                        }));
                    }
                }));
                let until = std::time::Instant::now() + ENDS_WITHIN;
                while state.gate_waits.load(std::sync::atomic::Ordering::SeqCst) < 3 {
                    assert!(!waiting[0].is_finished(), "forget bypassed the held choice gate");
                    assert!(!waiting[1].is_finished(), "settle bypassed the held choice gate");
                    assert!(!waiting[2].is_finished(), "choose bypassed the held choice gate");
                    assert!(std::time::Instant::now() < until, "every contender found the gate held");
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert_eq!(state.gate_waits.load(std::sync::atomic::Ordering::SeqCst), 3);
                assert_eq!(
                    state.contact_owner().snapshot().reason.as_deref(),
                    Some(SAID),
                    "no writer that waits for the gate took the words before the decision's hold ended"
                );
                assert!(
                    waiting.iter().all(|writer| !writer.is_finished()),
                    "a forget, a settle and a choice asked in the hold wait for it"
                );
            },
        );
        assert!(
            decided.act.is_ok_and(|made| !made),
            "the decision chose nothing"
        );
        for writer in waiting {
            joined_within(writer, "the writer that waited");
        }
        assert_eq!(
            state.contact_owner().snapshot().reason,
            standing,
            "the forget came after the words and took them away"
        );
    }
}

/// Refuses a command whose mark is not the account's, on a host whose grant answers to an
/// organisation: a mark of another account, and none at all, are the sign-in refusal. On a host with
/// no organisation nothing is compared.
pub(crate) fn stamp_matches(
    organisation: bool,
    account: Option<kr_client::services::AccountMark>,
    mark: Option<&str>,
) -> Result<()> {
    if !organisation {
        return Ok(());
    }
    match (account, mark) {
        (Some(account), Some(mark)) if account.to_hex() == mark => Ok(()),
        _ => Err(CommandError::refused(
            kr_client::organisation::LeaseStop::SignIn.to_string(),
        )),
    }
}

#[cfg(test)]
mod stamp_tests {
    use super::*;
    use kr_client::services::AccountMark;

    /// KR-REQ-13.12: on a host that answers to an organisation a command carries the mark of the
    /// account signed in, and one made under another account's mark or with none is refused in the
    /// sign-in words; on another host any stamp is accepted.
    #[test]
    fn a_stamp_is_checked_on_an_organisation_host_only() {
        let (a, b) = (
            AccountMark::from_bytes([1; 32]),
            AccountMark::from_bytes([2; 32]),
        );
        let signed_in = kr_client::organisation::LeaseStop::SignIn.to_string();
        assert!(stamp_matches(true, Some(b), Some(&b.to_hex())).is_ok());
        for refused in [
            stamp_matches(true, Some(b), Some(&a.to_hex())),
            stamp_matches(true, Some(b), None),
            stamp_matches(true, None, Some(&a.to_hex())),
            stamp_matches(true, None, None),
        ] {
            assert_eq!(refused.expect_err("refused").message, signed_in);
        }
        assert!(stamp_matches(false, None, Some(&a.to_hex())).is_ok());
        assert!(stamp_matches(false, None, None).is_ok());
    }
}
