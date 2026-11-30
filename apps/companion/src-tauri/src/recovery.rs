//! Recovery: the owner's seed and the recovery bundle, kept from this computer.
//!
//! Section 20 has the owner's native client keep the recovery seed in its secure store, and keep an
//! encrypted bundle at a stable locator on the sync service. The bundle holds the writers a restore
//! may trust, and it is committed before a writer is declared recovery-enabled. This module is
//! that client on a companion: it makes the seed, puts the first bundle at the service, writes the
//! kit the person keeps, and covers the host on this computer with it. The rules about the bundle
//! itself, the compare-and-swap and the record of a write whose answer never came back, are
//! `kr_client::recovery::BundleStore`'s; the rules about setting the host up under this
//! computer's recovery are `kr_client::recovery::cover_host_archive`'s.
//!
//! # What lives where
//!
//! * **The seed** is in the device's secure store, under [`SEED_SCOPE`]. It is made here, written
//!   to the store before anything is sent, and read from it for each step; nothing holds it
//!   between steps, and the page never sees it.
//! * **The record** is `recovery/recovery.json` in the application's data directory: the service
//!   named for the bundle, its locator, and whether the first write is known to have landed. It is
//!   made, flushed to disk and renamed into place before the first write leaves, because a write
//!   that landed under a locator this device had not kept would be a bundle nobody could find. It
//!   holds nothing secret. Turning recovery on makes the record, then makes or reads the seed, then
//!   puts the first bundle at the service, then marks the record kept.
//! * **The store's own record** of the last write it sent is beside it, kept by `BundleStore`.
//! * **The lock** is `recovery/recovery.lock`. Each step holds it, so a second companion process on
//!   this machine waits for the step in hand instead of drawing a locator of its own.
//!
//! # The service, and the account's token
//!
//! The bundle is reached with the device's signature and the account's token, and the token goes
//! only to the service the account is signed in to. The sync service is a setting of its own
//! ([`crate::sync_service`]), and it decides where a record that does not exist yet is made: where
//! it names another service than the account's, no request is made, and the refusal names the
//! setting. A record names the service for its bundle from before the first write leaves, and every
//! later step is made there, whatever the setting names; where the account is signed in at another
//! service than the record's, no request is made, and the refusal names the record's service,
//! which the setting cannot move. A sign-in that does not carry the right to write the account's
//! backup storage sends nothing either, and the page is told which of the two to mend.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use kr_client::Shown;
use kr_client::pairing::checkpoint::{Held, PairedCheckpoints, SnapshotCause};
use kr_client::recovery::{
    AccountSource, BundleStore, Candidate, CandidateState, FilesRestore, HostBackups, HostCover,
    Left, LocalSettings, LostWrite, PairingStanding, RecoveryError, RestoreError, RestoreSource,
    cover_host_archive, fresh_locator, qr_payload, render_kit,
};
use kr_client::services::account::{
    AccountMark, AccountToken, AccountTokenSource, BACKUP_WRITE_SCOPE, SignedInAccount,
};
use kr_client::services::{
    HttpDeadlines, HttpService, ServiceFuture, ServiceSigner, managed_response_limits,
};
use kr_crypto::backup::CheckpointSource;
use kr_crypto::kdf::RecoverySeed;
use kr_crypto::keys::AuthorisationKeyPair;
use kr_crypto::sign::{SigningTranscript, sign};
use kr_crypto::store::{SecretStore, load_recovery_seed, store_recovery_seed};
use kr_ipc::paths::{
    create_private_directory, flush_path_names, read_owner_only_file, write_owner_only_file,
};
use kr_protocol::archive::{RecoveryContext, RecoveryKit};
use kr_protocol::backup_read::BackupSignIn;
use kr_protocol::backup_setup::{BackupEnableCause, BackupUnusable};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::ArchiveId;
use kr_protocol::scalars::{AuthorisationKey, EndpointKey, Signature64, TimestampMs};
use kr_protocol::service::{GatewayOrigin, ServiceRequestSigner};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::account::Account;
use crate::device::hosts::mark_of;
use crate::error::{CommandError, Result};
use crate::services::SyncServices;
use crate::sync_service::{SyncService, SyncServiceView, host_of};

mod restoring;
mod saving;

/// The event the page is told on when where recovery stands may have changed with no action of the
/// person's: a step that saves the settings ended. The page reads recovery again.
pub const RECOVERY_EVENT: &str = "kr://recovery";

pub use restoring::{
    EXPORT_PANEL, KIT_PANEL, NativePanels, OpenPanels, SettingsRestored, kit_service_unreachable,
    not_a_path, panel_unanswered, restore_settings, settings_restored,
};
pub use saving::{
    NotSavedWhy, SETTINGS_READ_FROM, SettingsLine, SettingsRemoved, SettingsSource, SettingsStep,
    SettingsTiming, oldest_retained_level,
};

/// The scope in the device's secure store that the recovery seed is kept under.
pub const SEED_SCOPE: &str = "owner";

/// The directory under the application's data directory that recovery keeps its records in.
pub const DIRECTORY: &str = "recovery";

/// The record of the service named for this computer's bundle and its locator, in [`DIRECTORY`].
const RECORD: &str = "recovery.json";

/// Whose bundle the record is: written beside the record once the answer to this device's own
/// first write has come back, so that deleting an account clears only a record that is that
/// account's. A record with no such file (not yet kept, kept by settling a write whose answer was
/// lost, or adopted from an earlier write), or with one that names another bundle, has an owner no
/// one knows.
const OWNER: &str = "recovery-owner.json";

/// The file a step holds a lock on for as long as it runs, in [`DIRECTORY`].
const LOCK: &str = "recovery.lock";

/// The most a record may be, in bytes. It is a few lines of text.
const RECORD_LIMIT: u64 = 16 * 1024;

/// Where recovery stands on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryState {
    /// No recovery material has been made.
    Off,
    /// Making it did not finish: the bundle is not known to be at the service.
    Unfinished,
    /// The bundle is at the service and the seed is in this computer's secure store.
    On,
    /// A write to the bundle was not answered, and nothing more is written until it is settled.
    Unsettled,
}

/// What stops the next step, and what the person can do about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Blocker {
    /// No account is signed in.
    SignedOut,
    /// The sign-in does not carry the right to write the account's backup storage.
    NeedsSignIn,
    /// The service recovery would use is not the service the account is signed in to.
    WrongService {
        /// The service recovery would use: the one the sync service setting names while this
        /// computer has no record of a bundle, and the one the record names after.
        sync_service: String,
        /// The service the account is signed in to.
        account: String,
    },
}

/// What the page is shown of recovery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecoveryView {
    /// The sync service this computer is set to use.
    pub sync_service: SyncServiceView,
    /// Where recovery stands.
    pub state: RecoveryState,
    /// The host of the service the record names, once material has been made.
    pub kept_at: Option<String>,
    /// What stops the next step now.
    pub blocker: Option<Blocker>,
    /// Where the device's settings stand in the bundle, once recovery is on and a step has ended
    /// in this run or the person turned saving them off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<SettingsLine>,
}

/// What the page is told once a kit has been written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct KitSaved {
    /// Where it was written.
    pub path: String,
}

/// One archive the recovery bundle names, as the page lists it for export.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ArchiveView {
    /// The archive's identifier, which the page gives back to name the one to export.
    pub archive_id: String,
    /// The newest generation the service holds of it, once verified as a restore verifies one, as
    /// decimal text: the page's numbers lose the low digits above 2^53.
    pub generation: Option<String>,
    /// When the writer signed that generation, in UTC milliseconds.
    pub published_at_ms: Option<u64>,
    /// Why the service's newest generation is not offered, when it is not.
    pub withheld: Option<WithheldView>,
    /// The generation the service holds, when it holds only one older than a checkpoint, as decimal
    /// text.
    pub held_generation: Option<String>,
    /// The generation of the checkpoint that holds the archive back, or the one that two
    /// checkpoints name differently, as decimal text.
    pub checkpoint_generation: Option<String>,
    /// The host whose report holds the archive back, or that the recovery bundle disagrees with, or
    /// that names another backup than the service holds. None when the recovery bundle's own
    /// checkpoint decides, and when no host is involved.
    pub host: Option<HostView>,
    /// What the checkpoints that paired hosts gave this computer say of the archive, read when the
    /// list was made.
    pub pairing: PairingView,
}

impl ArchiveView {
    /// An archive none of whose generations is offered, for the reason given.
    fn withheld(archive: ArchiveId, why: WithheldView) -> Self {
        Self {
            archive_id: archive.to_string(),
            generation: None,
            published_at_ms: None,
            withheld: Some(why),
            held_generation: None,
            checkpoint_generation: None,
            host: None,
            pairing: PairingView::None,
        }
    }
}

/// What the checkpoints that paired hosts gave this computer say of an archive, as the page is told:
/// a word of three, never the generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingView {
    /// A host this computer paired with gave a checkpoint for the archive.
    Held,
    /// A host this computer owns has not given one yet: it has not answered, its answer did not
    /// prove itself, or its answer could not be kept.
    Owed,
    /// No paired host is owed an answer for the archive, or this computer holds none.
    None,
}

impl From<PairingStanding> for PairingView {
    fn from(standing: PairingStanding) -> Self {
        match standing {
            PairingStanding::Held { .. } => Self::Held,
            PairingStanding::Owed => Self::Owed,
            PairingStanding::None => Self::None,
        }
    }
}

/// A host as an archive's line names it, as data: the page puts the name into its sentence as text,
/// and no sentence of this program's holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HostView {
    /// The mark of the host's endpoint, which tells it from another host of the same name.
    pub mark: String,
    /// The name the host gives people. None when it gave none, and when this computer no longer
    /// lists it.
    pub name: Option<String>,
    /// False when this computer's list of hosts no longer holds the host. Its entry still holds
    /// its archive back.
    pub listed: bool,
}

impl HostView {
    /// The host that `endpoint` names, as `listed` (the hosts this computer lists, by endpoint and
    /// name) shows it. The endpoint finds the host, never the name or the declared device
    /// identifier, so two hosts of one name are two.
    fn of(endpoint: &EndpointKey, listed: &[(EndpointKey, Option<String>)]) -> Self {
        let found = listed.iter().find(|(each, _)| each == endpoint);
        Self {
            mark: mark_of(endpoint),
            name: found
                .and_then(|(_, name)| name.clone())
                .filter(|name| !name.trim().is_empty()),
            listed: found.is_some(),
        }
    }
}

/// Why no generation of an archive is offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WithheldView {
    /// The service holds no generation of it.
    Nothing,
    /// The service holds a publication that a restore would refuse.
    Refused,
    /// The service holds only a generation older than a checkpoint, which is an older backup held
    /// back.
    HeldBack,
    /// The checkpoint kept from a paired host and the recovery bundle's name different manifests
    /// for the generation the service holds.
    Disagree,
    /// The recovery bundle holds two checkpoints that name different manifests for the generation
    /// the service holds.
    BundleDisagree,
    /// A host this computer paired with named a different manifest for the generation the service
    /// holds.
    HostContradicts,
}

/// What the page is told once an export has been written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExportSaved {
    /// Where it was written.
    pub path: String,
    /// The archive exported, or nothing for the bundle alone.
    pub archive_id: Option<String>,
    /// The generation exported, as decimal text.
    pub generation: Option<String>,
    /// How many bytes were written.
    pub bytes: u64,
    /// What the checkpoints that paired hosts gave this computer say of the archive exported, read
    /// when the export was made. Nothing for the bundle alone, for which nothing is read: `none`
    /// is a reading that found no standing, and nothing is no reading.
    pub pairing: Option<PairingView>,
}

/// What covering the host on this computer with this computer's recovery came to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HostCoverView {
    /// The host's backups are set up under this computer's recovery, and its kit opens the archives
    /// the host makes from now on.
    Covered {
        /// The fingerprint of this computer's kit.
        kit_fingerprint: String,
        /// The fingerprint of the kit the host was set up under before, when it was replaced.
        replaced: Option<String>,
        /// Whether the host was set up under this computer's recovery already.
        already: bool,
    },
    /// Nothing was declared, and the host is as it was.
    Left {
        /// Why.
        why: LeftView,
    },
}

/// Why the host was left as it was.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum LeftView {
    /// The host selects no storage service.
    NoService,
    /// The host selects another service than the one the bundle is kept at.
    OtherService {
        /// The host of the service the host selects.
        host: String,
    },
    /// The host holds no account token a request may carry.
    SignIn {
        /// Why.
        sign_in: BackupSignIn,
    },
    /// A setup of the host's backups has not ended.
    SetupUnderWay {
        /// The fingerprints of the kits the setups that have not ended carry.
        kit_fingerprints: Vec<String>,
    },
    /// The host was set up under another kit; this computer's kit does not open its backups.
    OtherKit {
        /// The fingerprint of the kit the host was set up under.
        host_fingerprint: String,
    },
    /// The host was set up under this computer's kit and cannot make backups now.
    Unusable {
        /// Why.
        why: BackupUnusable,
    },
    /// The host declined, after the bundle was written.
    Declined {
        /// Why.
        cause: BackupEnableCause,
    },
}

impl From<HostCover> for HostCoverView {
    fn from(cover: HostCover) -> Self {
        match cover {
            HostCover::Covered(covered) => Self::Covered {
                kit_fingerprint: covered.kit_fingerprint,
                replaced: covered.replaced,
                already: covered.already,
            },
            HostCover::Left(left) => Self::Left {
                why: match left {
                    Left::NoService => LeftView::NoService,
                    Left::OtherService { host } => LeftView::OtherService {
                        host: GatewayOrigin::new(&host).map_or(host, |origin| host_of(&origin)),
                    },
                    Left::SignIn(sign_in) => LeftView::SignIn { sign_in },
                    Left::SetupUnderWay { kit_fingerprints } => {
                        LeftView::SetupUnderWay { kit_fingerprints }
                    }
                    Left::OtherKit { host_fingerprint } => LeftView::OtherKit { host_fingerprint },
                    Left::Unusable { why } => LeftView::Unusable { why },
                    Left::Declined(cause) => LeftView::Declined { cause },
                },
            },
        }
    }
}

/// The service named for this computer's bundle and its locator, and whether the first write is
/// known to have landed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    /// The format of this record.
    version: u32,
    /// The service named for the bundle, as the kit names it.
    service_origin: String,
    /// The stable locator of the bundle.
    bundle_locator: String,
    /// True once the first write is known to have landed.
    kept: bool,
    /// True while the person has saving their settings with the bundle turned off. It is kept
    /// before anything is sent, so that a step that had already begun finds it under the lock.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    settings_stopped: bool,
}

impl Record {
    const VERSION: u32 = 1;

    fn context(&self) -> RecoveryContext {
        RecoveryContext {
            service_origin: self.service_origin.clone(),
            bundle_locator: self.bundle_locator.clone(),
        }
    }

    fn origin(&self) -> Result<GatewayOrigin> {
        GatewayOrigin::new(self.service_origin.as_str()).map_err(|error| {
            CommandError::local_failure(format!(
                "the service named for this computer's recovery bundle is not one it can reach: \
                 {error}"
            ))
        })
    }
}

/// The account a record belongs to, in [`OWNER`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Owner {
    /// The format of this file.
    version: u32,
    /// The bundle the account owns.
    bundle_locator: String,
    /// The account's mark, as hexadecimal text.
    account: String,
}

impl Owner {
    const VERSION: u32 = 1;
}

/// A device's key, signing a service request as an installation.
pub(crate) struct DeviceSigner(AuthorisationKeyPair);

impl DeviceSigner {
    /// A signer for the service that signs with `key` as an installation.
    pub(crate) const fn new(key: AuthorisationKeyPair) -> Self {
        Self(key)
    }
}

impl std::fmt::Debug for DeviceSigner {
    /// The public key, which is what names this device to a service. Never the private half.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DeviceSigner")
            .field("public_key", self.0.public())
            .finish_non_exhaustive()
    }
}

impl ServiceSigner for DeviceSigner {
    fn signer(&self) -> ServiceRequestSigner {
        ServiceRequestSigner::Installation
    }

    fn public_key(&self) -> AuthorisationKey {
        *self.0.public()
    }

    fn sign(&self, message: &[u8]) -> kr_client::Result<Signature64> {
        let unsigned = || {
            kr_client::ClientError::refusal(
                ErrorCode::ResourceUnavailable,
                Shown::said("a request to the sync service could not be signed"),
            )
        };
        let transcript =
            SigningTranscript::from_canonical_bytes(self.signer().domain(), message.to_vec())
                .map_err(|_| unsigned())?;
        sign(&self.0, &transcript).map_err(|_| unsigned())
    }
}

/// The owner's recovery seed and bundle on this computer.
pub struct Recovery {
    directory: PathBuf,
    secrets: Arc<dyn SecretStore>,
    signer: Arc<dyn ServiceSigner>,
    service: Arc<SyncService>,
    clients: Arc<dyn SyncServices>,
    /// This process's turn, taken for the length of each step beside the lock on [`LOCK`]. A store
    /// writes one bundle from this device at a time, and it is opened for a step and closed at its
    /// end, so two steps at once would be two writers.
    steps: tokio::sync::Mutex<()>,
    /// What saving the device's settings with the bundle keeps between steps.
    saving: saving::Saving,
    /// The backup checkpoints the hosts this computer paired with gave it. A restore of the
    /// archives is held to them as well as to the recovery bundle's. This only reads them: the
    /// records of the paired hosts are not written here.
    checkpoints: PairedCheckpoints,
}

impl std::fmt::Debug for Recovery {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Recovery").finish_non_exhaustive()
    }
}

impl Recovery {
    /// Recovery kept under `data`, with the seed in `secrets` and the device's `key` signing for
    /// the services it reaches. `service` is the sync service setting, which names the service a
    /// record not yet made is made at; a record that exists names its own.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the directory cannot be made, or the directory the paired
    /// hosts' checkpoints are kept in cannot be opened.
    pub fn open(
        data: &Path,
        secrets: Arc<dyn SecretStore>,
        key: AuthorisationKeyPair,
        service: Arc<SyncService>,
        clients: Arc<dyn SyncServices>,
    ) -> Result<Self> {
        let directory = data.join(DIRECTORY);
        // The directory is on disk before anything is written in it: a record is made before the
        // first write leaves, and a record in a directory a crash took is a bundle nobody finds.
        create_private_directory(&directory)
            .map_err(|error| error.to_string())
            .and_then(|()| flush_path_names(&directory).map_err(|error| error.to_string()))
            .map_err(|error| {
                CommandError::local_failure(format!(
                    "the directory recovery keeps its records in could not be made: {error}"
                ))
            })?;
        let checkpoints = PairedCheckpoints::open(data.join(crate::device::HOSTS_DIRECTORY))
            .map_err(|failure| CommandError::local_failure(failure.to_string()))?;
        Ok(Self {
            directory,
            secrets,
            signer: Arc::new(DeviceSigner(key)),
            service,
            clients,
            steps: tokio::sync::Mutex::new(()),
            saving: saving::Saving::new(),
            checkpoints,
        })
    }

    /// The checkpoints the paired hosts gave this computer, read once for the operation that asks.
    ///
    /// The file work waits for a lock, so it runs off the runtime's threads. A file that cannot be
    /// read is [`Held::Unreadable`], which a restore refuses on and never reads as no checkpoints.
    async fn held_checkpoints(&self) -> Result<Held> {
        let checkpoints = self.checkpoints.clone();
        tauri::async_runtime::spawn_blocking(move || checkpoints.held_checkpoints())
            .await
            .map_err(|error| {
                CommandError::local_failure(format!(
                    "the backup checkpoints this device kept were not read: {error}"
                ))
            })
    }

    /// Takes this process's turn and then the lock a second companion on this machine would wait
    /// for, and holds both until the step is dropped.
    ///
    /// Two companions that each found no record would each draw a locator and commit a bundle of
    /// their own, and the kit one of them handed over would name a bundle the other had left
    /// behind. So the record is read, made and updated inside one step of one process at a time.
    async fn step(&self) -> Result<Step<'_>> {
        let turn = self.steps.lock().await;
        let path = self.directory.join(LOCK);
        let file =
            tauri::async_runtime::spawn_blocking(move || -> std::io::Result<std::fs::File> {
                let mut options = std::fs::OpenOptions::new();
                options.create(true).truncate(false).write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt as _;
                    options.mode(0o600);
                }
                let file = options.open(path)?;
                kr_flush::lock::exclusive(&file)?;
                Ok(file)
            })
            .await
            .map_err(|error| {
                CommandError::local_failure(format!("recovery was not started: {error}"))
            })?
            .map_err(|error| {
                CommandError::local_failure(format!(
                    "this computer's recovery lock could not be taken: {error}"
                ))
            })?;
        Ok(Step {
            _turn: turn,
            _lock: file,
        })
    }

    /* ---------------------------------------------------------------------- */
    /* What the page is shown                                                  */
    /* ---------------------------------------------------------------------- */

    /// What the page is shown: where recovery stands and what stops the next step. Nothing is sent.
    ///
    /// # Errors
    ///
    /// Returns a local failure when this computer's records cannot be read.
    pub async fn view(&self, account: &Account) -> Result<RecoveryView> {
        let _step = self.step().await?;
        self.view_of(account)
    }

    fn view_of(&self, account: &Account) -> Result<RecoveryView> {
        let record = self.record()?;
        let (state, used, kept_at) = match &record {
            None => (RecoveryState::Off, self.service.origin(), None),
            Some(record) => {
                let origin = record.origin()?;
                let state = if matches!(
                    self.store(record, account)?.lost_write(),
                    Some(LostWrite::Unsettled { .. })
                ) {
                    RecoveryState::Unsettled
                } else if record.kept {
                    RecoveryState::On
                } else {
                    RecoveryState::Unfinished
                };
                let host = host_of(&origin);
                (state, origin, Some(host))
            }
        };
        let settings = match (&record, state) {
            _ if !self.saving.is_open() => None,
            (Some(record), RecoveryState::On) if record.settings_stopped => {
                Some(SettingsLine::Stopped)
            }
            (Some(_), RecoveryState::On) => {
                Some(self.saving.line()).filter(|line| *line != SettingsLine::Waiting)
            }
            _ => None,
        };
        Ok(RecoveryView {
            sync_service: self.service.view(),
            state,
            kept_at,
            blocker: blocker(account, &used),
            settings,
        })
    }

    /* ---------------------------------------------------------------------- */
    /* Turning it on                                                           */
    /* ---------------------------------------------------------------------- */

    /// Makes the recovery seed, keeps it in the secure store, and puts the first bundle at the
    /// sync service. Run again after a start that did not finish, it goes on from where that
    /// stopped, with the locator and the service it began with.
    ///
    /// # Errors
    ///
    /// Returns a refusal when a record not yet kept cannot be used by the account, at the service
    /// the record names (the one the setting names, when there is no record yet), nothing having
    /// been made or sent; `OUTCOME_UNKNOWN` when the write was not answered, which has to be
    /// settled before anything else is written; and a local failure otherwise.
    pub async fn turn_on(&self, account: &Account) -> Result<RecoveryView> {
        let step = self.step().await?;
        let mut record = match self.record()? {
            Some(record) if record.kept => return self.view_of(account),
            Some(record) => record,
            None => {
                let selected = self.service.origin();
                refuse_if_blocked(account, &selected, Named::BySetting)?;
                let record = Record {
                    version: Record::VERSION,
                    service_origin: selected.as_str().to_owned(),
                    bundle_locator: fresh_locator().map_err(said)?,
                    kept: false,
                    settings_stopped: false,
                };
                self.keep(&record)?;
                record
            }
        };
        refuse_if_blocked(account, &record.origin()?, Named::ByRecord)?;
        let seed = self.seed(true)?;
        let now = now();
        let tokens = Arc::new(MarkedTokens::new(account));
        // The first bundle carries the settings the person has chosen, in the one write: a device
        // turned on after choosing a colour mode needs no second write for it.
        let seen = self.saving.changes();
        let chosen = match self.saving.chosen_now() {
            Some(LocalSettings::Values(values)) if !values.is_empty() => Some(values),
            _ => None,
        };
        let mut with_settings = false;
        let mut settings_sent = false;
        let written_here = {
            let mut store = self.store_over(&record, Arc::clone(&tokens) as _)?;
            let mut first = BundleStore::empty(now);
            let written = match &chosen {
                Some(values) => {
                    match store
                        .set_settings(&seed, &mut first, Some(values), now)
                        .await
                    {
                        // No room beside the trust entries: the bundle goes without them, and a
                        // step says why they are not saved.
                        Err(RecoveryError::SettingsDoNotFit { .. }) => {
                            store.commit(&seed, &mut first, now).await
                        }
                        other => {
                            with_settings = other.is_ok();
                            settings_sent = left_this_device(&other);
                            other
                        }
                    }
                }
                None => store.commit(&seed, &mut first, now).await,
            };
            // A write that carries the settings uses the window once it has left this device,
            // whatever came back, so the step that follows does not write them again at once. One
            // whose answer was lost, or whose applied answer the store refuses, may also have
            // landed.
            if settings_sent {
                self.saving.window_from_now(&step);
            }
            match written {
                Ok(_) => true,
                // Something is at the locator already: this device's own first write, whose
                // landing was never recorded. Reading it with the seed adopts it if the seed
                // opens it, and refuses it if it does not, so another's bundle is never written
                // over.
                Err(RecoveryError::BundleConflict { .. }) => {
                    store.fetch(&seed).await.map_err(said)?;
                    false
                }
                Err(error) => {
                    // A write still outstanding is a step's to end, as a cover's is: the person
                    // settles only what the service cannot be asked about.
                    if matches!(store.lost_write(), Some(LostWrite::Unsettled { .. })) {
                        self.saving.want_now();
                    }
                    return Err(said(error));
                }
            }
        };
        record.kept = true;
        self.keep(&record)?;
        // Whose the bundle is: the account whose token wrote it, which another account signing in
        // meanwhile does not change. A bundle adopted from an earlier write has no owner anyone
        // knows, and is left so.
        if written_here && let Some(mark) = tokens.last() {
            self.keep_owner(&record, mark);
        }
        if with_settings {
            self.saving.wrote_settings(&step, seen);
        }
        self.saving.want_now();
        self.view_of(account)
    }

    /// Ends a write to the bundle whose answer never came back, and says what became of it.
    ///
    /// # Errors
    ///
    /// Returns a refusal when there is nothing to settle or the account cannot be used, and the
    /// service's own failure when it cannot be asked.
    pub async fn settle(&self, account: &Account) -> Result<RecoveryView> {
        let _step = self.step().await?;
        let Some(mut record) = self.record()? else {
            return Err(CommandError::refused("recovery has not been turned on"));
        };
        refuse_if_blocked(account, &record.origin()?, Named::ByRecord)?;
        let seed = self.seed(false)?;
        let ended = {
            let mut store = self.store(&record, account)?;
            if store.lost_write().is_none() {
                None
            } else {
                Some(store.end_lost_write(&seed).await.map_err(said)?)
            }
        };
        // A step may have ended the write between the page's view and the person's press: a write
        // that is not outstanding is settled, and the view says so. The store is closed first, as
        // the view opens one of its own.
        let Some(settled) = ended else {
            return self.view_of(account);
        };
        if matches!(settled, Some(LostWrite::Applied)) && !record.kept {
            record.kept = true;
            self.keep(&record)?;
        }
        self.saving.want_now();
        self.view_of(account)
    }

    /* ---------------------------------------------------------------------- */
    /* The kit                                                                 */
    /* ---------------------------------------------------------------------- */

    /// Writes the recovery kit to `destination`, flushed to disk, with the owner-only mode (0600)
    /// on Unix; on macOS the file's access list is removed first, and the save fails, leaving the
    /// file's contents as they were, when it cannot be. On Windows a new file has the permissions of the folder
    /// the destination is in, and a file that already existed keeps its own.
    ///
    /// # Errors
    ///
    /// Returns a refusal when recovery is not on, and a local failure when the file cannot be
    /// written.
    pub async fn save_kit(&self, destination: &Path) -> Result<()> {
        let kit = {
            let _step = self.step().await?;
            let record = self
                .record()?
                .filter(|record| record.kept)
                .ok_or_else(|| CommandError::refused("recovery is not on, so there is no kit"))?;
            let seed = self.seed(false)?;
            render_kit(&seed.to_kit(vec![record.service_origin], record.bundle_locator))
                .map_err(said)?
        };
        let destination = destination.to_path_buf();
        tauri::async_runtime::spawn_blocking(move || write_private(&destination, kit.as_bytes()))
            .await
            .map_err(|error| {
                CommandError::local_failure(format!("the kit was not written: {error}"))
            })?
            .map_err(|error| {
                CommandError::local_failure(format!("the kit could not be written: {error}"))
            })
    }

    /* ---------------------------------------------------------------------- */
    /* The kit as a QR code, and the offline export                            */
    /* ---------------------------------------------------------------------- */

    /// Writes the recovery kit to `destination` as a QR code, an SVG, with the owner-only mode as
    /// the text kit has. The code carries the kit's own text at error correction Q, so that a
    /// scanner reads the document a person could have typed and a printed copy survives a scuff.
    ///
    /// # Errors
    ///
    /// Returns a refusal when recovery is not on, and a local failure when the kit does not fit a
    /// QR code or the file cannot be written.
    pub async fn save_kit_qr(&self, destination: &Path) -> Result<()> {
        let svg = {
            let _step = self.step().await?;
            let kit = self.kit()?;
            let payload = qr_payload(&kit).map_err(said)?;
            let code = qrcodegen::QrCode::encode_binary(&payload, qrcodegen::QrCodeEcc::Quartile)
                .map_err(|_| {
                CommandError::local_failure("the recovery kit is too large to print as a QR code")
            })?;
            qr_svg(&code)
        };
        let destination = destination.to_path_buf();
        tauri::async_runtime::spawn_blocking(move || write_private(&destination, svg.as_bytes()))
            .await
            .map_err(|error| {
                CommandError::local_failure(format!("the QR code was not written: {error}"))
            })?
            .map_err(|error| {
                CommandError::local_failure(format!("the QR code could not be written: {error}"))
            })
    }

    /// The archives the recovery bundle names at the service, each with the newest generation the
    /// service holds, verified as a restore verifies it.
    ///
    /// # Errors
    ///
    /// Returns a refusal when recovery is not on or the account cannot be used, and the service's
    /// own failure when it cannot be read.
    pub async fn archives(&self, account: &Account) -> Result<Vec<ArchiveView>> {
        let _step = self.step().await?;
        let (record, source) = self.reading(account)?;
        let held = self.held_checkpoints().await?;
        let listed = FilesRestore::archives(self.kit_of(&record)?, source, &held)
            .await
            .map_err(said_by_restore)?;
        let hosts: &[(EndpointKey, Option<String>)] = match &held {
            Held::Read { listed: kept, .. } => kept,
            Held::Absent | Held::Unreadable { .. } => &[],
        };
        Ok(listed
            .into_iter()
            .map(|candidate| archive_view(candidate, hosts))
            .collect())
    }

    /// Writes an offline export to `destination`: the recovery bundle as the service holds it and,
    /// when `archive` is named, that archive's newest generation as ciphertext. The bundle is
    /// authenticated and the archive's manifest opened here to find what it names; nothing
    /// decrypted is written or sent. The export is read with the kit alone, by
    /// `kr backup restore --from-export`.
    ///
    /// # Errors
    ///
    /// Returns a refusal when recovery is not on or the account cannot be used, a failure of the
    /// service when it cannot be read, a refusal by name for an archive the bundle does not list or
    /// one too large to be a file, and a local failure when the file cannot be written.
    pub async fn export_offline(
        &self,
        account: &Account,
        destination: &Path,
        archive: Option<ArchiveId>,
    ) -> Result<ExportSaved> {
        let (bytes, archive_id, generation, pairing) = {
            let _step = self.step().await?;
            let (record, source) = self.reading(account)?;
            let kit = self.kit_of(&record)?;
            // The bundle alone names no archive and reads no checkpoint, so it has no standing.
            let (export, generation, pairing) = match archive {
                None => (
                    FilesRestore::export_bundle(kit, source)
                        .await
                        .map_err(said_by_restore)?,
                    None,
                    None,
                ),
                Some(archive) => {
                    let held = self.held_checkpoints().await?;
                    let prepared = FilesRestore::prepare(kit, source, Some(archive), None, &held)
                        .await
                        .map_err(said_by_restore)?;
                    let generation = prepared.plan().generation.get().to_string();
                    let pairing = PairingView::from(prepared.plan().pairing);
                    (
                        prepared.export().await.map_err(said_by_restore)?,
                        Some(generation),
                        Some(pairing),
                    )
                }
            };
            let bytes = export.to_canonical_bytes().map_err(said)?;
            (
                bytes,
                archive.map(|archive| archive.to_string()),
                generation,
                pairing,
            )
        };
        let written = bytes.len() as u64;
        let destination = destination.to_path_buf();
        let path = destination.to_string_lossy().into_owned();
        tauri::async_runtime::spawn_blocking(move || write_private(&destination, &bytes))
            .await
            .map_err(|error| {
                CommandError::local_failure(format!("the export was not written: {error}"))
            })?
            .map_err(|error| {
                CommandError::local_failure(format!("the export could not be written: {error}"))
            })?;
        Ok(ExportSaved {
            path,
            archive_id,
            generation,
            bytes: written,
            pairing,
        })
    }

    /// The kit of this computer's recovery, made from the seed and the record.
    fn kit(&self) -> Result<RecoveryKit> {
        let record = self
            .record()?
            .filter(|record| record.kept)
            .ok_or_else(|| CommandError::refused("recovery is not on, so there is no kit"))?;
        self.kit_of(&record)
    }

    fn kit_of(&self, record: &Record) -> Result<RecoveryKit> {
        Ok(self.seed(false)?.to_kit(
            vec![record.service_origin.clone()],
            record.bundle_locator.clone(),
        ))
    }

    /// The record and a source that reads the service with the account, for a step that reads.
    fn reading(&self, account: &Account) -> Result<(Record, Arc<dyn RestoreSource>)> {
        let record = self
            .record()?
            .filter(|record| record.kept)
            .ok_or_else(|| CommandError::refused("recovery has not been turned on"))?;
        let origin = record.origin()?;
        refuse_if_blocked(account, &origin, Named::ByRecord)?;
        let http = HttpService::with(
            origin.clone(),
            HttpDeadlines::default(),
            managed_response_limits(),
        )
        .map_err(|error| {
            CommandError::local_failure(format!(
                "this computer cannot reach the service the bundle is kept at: {error}"
            ))
        })?;
        let tokens: Arc<dyn AccountTokenSource> = account.tokens();
        let source = AccountSource::new(origin, Arc::new(http), Arc::clone(&self.signer), tokens);
        Ok((record, Arc::new(source)))
    }

    /* ---------------------------------------------------------------------- */
    /* Covering the host                                                       */
    /* ---------------------------------------------------------------------- */

    /// Covers the host on this computer with this computer's recovery, where that can be done, and
    /// says so only when it has been.
    ///
    /// The bundle is committed first, naming the host's archive, producer and writer, and the host
    /// is then set up under this computer's recovery with the very bytes that landed, so that the
    /// kit opens the archives the host makes. A host set up under another kit keeps its archive
    /// and its recipient, and is left as it is unless `replace` asks for a new archive under this
    /// computer's recovery. Nothing is sent to the service until the host has been asked, and
    /// nothing is declared until the host has answered.
    ///
    /// # Errors
    ///
    /// Returns a refusal when recovery is not on, the account cannot be used or an earlier write
    /// is waiting to be settled; `OUTCOME_UNKNOWN` when the host did not say how it ended, which
    /// asking again settles; and the service's own failure otherwise.
    pub async fn cover_host(
        &self,
        account: &Account,
        host: &dyn HostBackups,
        replace: bool,
    ) -> Result<HostCoverView> {
        let _step = self.step().await?;
        let record = self
            .record()?
            .filter(|record| record.kept)
            .ok_or_else(|| CommandError::refused("recovery has not been turned on"))?;
        refuse_if_blocked(account, &record.origin()?, Named::ByRecord)?;
        let seed = self.seed(false)?;
        let mut store = self.store(&record, account)?;
        let covered = cover_host_archive(host, &mut store, &seed, replace, now())
            .await
            .map(HostCoverView::from)
            .map_err(said);
        // The cover reached the service, whatever came of it: the settings are compared afresh.
        self.saving.want_now();
        covered
    }

    /* ---------------------------------------------------------------------- */
    /* What is kept                                                            */
    /* ---------------------------------------------------------------------- */

    /// The seed in the secure store; made and kept there first when `may_make` and none is held.
    fn seed(&self, may_make: bool) -> Result<RecoverySeed> {
        let unreadable = |error: kr_crypto::CryptoError| {
            CommandError::local_failure(format!(
                "the recovery seed could not be read from this device's secure storage: {error}"
            ))
        };
        if let Some(seed) = load_recovery_seed(&*self.secrets, SEED_SCOPE).map_err(unreadable)? {
            return Ok(seed);
        }
        if !may_make {
            return Err(CommandError::local_failure(
                "the recovery seed is not in this device's secure storage",
            ));
        }
        let seed = RecoverySeed::generate().map_err(unreadable)?;
        store_recovery_seed(&*self.secrets, SEED_SCOPE, &seed).map_err(|error| {
            CommandError::local_failure(format!(
                "the recovery seed could not be kept in this device's secure storage: {error}"
            ))
        })?;
        Ok(seed)
    }

    /// The account `deleted` was deleted, and the service deleted its bundle with it. If this
    /// computer's record is that account's, the record that says a bundle is kept is removed, so the
    /// card reads off and turning recovery on again starts a bundle under a locator of its own; the
    /// seed stays in the secure store, since the kit is the person's file and a kit with no bundle
    /// behind it restores nothing. A record whose owner is not known to be that account, which is
    /// every record made before owners were noted, is left as it is: it may be another account's
    /// bundle, which is still there.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the record cannot be read or removed.
    pub async fn account_deleted(&self, deleted: AccountMark) -> Result<()> {
        let _step = self.step().await?;
        let Some(record) = self.record()? else {
            return Ok(());
        };
        match self.owner() {
            Some(owner)
                if owner.bundle_locator == record.bundle_locator
                    && owner.account == deleted.to_hex() => {}
            _ => return Ok(()),
        }
        let path = self.directory.join(RECORD);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(CommandError::local_failure(format!(
                    "this computer's recovery record could not be removed: {error}"
                )));
            }
        }
        // The note of whose it was goes with it; one left behind names a bundle no record has.
        let _ = std::fs::remove_file(self.directory.join(OWNER));
        flush_path_names(&self.directory).map_err(|error| {
            CommandError::local_failure(format!(
                "this computer's recovery record could not be removed: {error}"
            ))
        })
    }

    /// Notes whose `record` is: the account `mark` names, whose token wrote its bundle. Nothing
    /// depends on the note being kept, so a failure to keep it is told to the log and not to the
    /// person: the record then has an owner no one knows.
    fn keep_owner(&self, record: &Record, mark: AccountMark) {
        let owner = Owner {
            version: Owner::VERSION,
            bundle_locator: record.bundle_locator.clone(),
            account: mark.to_hex(),
        };
        let kept = serde_json::to_vec_pretty(&owner)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                write_owner_only_file(&self.directory.join(OWNER), &text)
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = kept {
            tracing::warn!(%error, "whose recovery bundle this is could not be noted");
        }
    }

    /// Whose the record is, when the note of it can be read and is one this version reads.
    fn owner(&self) -> Option<Owner> {
        let bytes = read_owner_only_file(&self.directory.join(OWNER), RECORD_LIMIT)
            .ok()
            .flatten()?;
        serde_json::from_slice::<Owner>(&bytes)
            .ok()
            .filter(|owner| owner.version == Owner::VERSION)
    }

    fn record(&self) -> Result<Option<Record>> {
        let path = self.directory.join(RECORD);
        let Some(bytes) = read_owner_only_file(&path, RECORD_LIMIT).map_err(|error| {
            CommandError::local_failure(format!(
                "this computer's recovery record could not be read: {error}"
            ))
        })?
        else {
            return Ok(None);
        };
        let record: Record = serde_json::from_slice(&bytes).map_err(|error| {
            CommandError::local_failure(format!(
                "this computer's recovery record is not one this version reads: {error}"
            ))
        })?;
        if record.version != Record::VERSION {
            return Err(CommandError::local_failure(
                "this computer's recovery record is of a version this version does not read",
            ));
        }
        Ok(Some(record))
    }

    /// Writes the record whole and makes it durable: to a file beside it, flushed, then renamed
    /// into place, and the directory flushed.
    fn keep(&self, record: &Record) -> Result<()> {
        let text = serde_json::to_vec_pretty(record).map_err(|error| {
            CommandError::local_failure(format!(
                "the recovery record could not be written: {error}"
            ))
        })?;
        write_owner_only_file(&self.directory.join(RECORD), &text).map_err(|error| {
            CommandError::local_failure(format!(
                "this computer's recovery record could not be kept: {error}"
            ))
        })
    }

    /// The bundle store for `record`, opened for one step. It holds the lock on its record until
    /// it is dropped, and it opens over the record of the last write it sent, so a write whose
    /// answer never came back is still outstanding in the next step, and after a restart.
    fn store(&self, record: &Record, account: &Account) -> Result<BundleStore> {
        self.store_over(record, account.tokens())
    }

    /// [`Self::store`], presenting the tokens of `tokens`.
    fn store_over(
        &self,
        record: &Record,
        tokens: Arc<dyn AccountTokenSource>,
    ) -> Result<BundleStore> {
        let service = self
            .clients
            .presenting(&record.origin()?, tokens, BACKUP_WRITE_SCOPE)?;
        BundleStore::open(service, record.context(), &self.directory).map_err(said)
    }
}

/// The account's tokens, remembering whose the last one handed out was. The token and the account it
/// belongs to come from one read of the grant, so a note of whose bundle a write made is never of an
/// account that signed in between the token and the answer.
struct MarkedTokens {
    account: Arc<SignedInAccount>,
    origin: String,
    last: Mutex<Option<AccountMark>>,
}

impl MarkedTokens {
    fn new(account: &Account) -> Self {
        Self {
            account: account.tokens(),
            origin: account.origin().as_str().to_owned(),
            last: Mutex::new(None),
        }
    }

    /// The account the last token handed out belonged to.
    fn last(&self) -> Option<AccountMark> {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl std::fmt::Debug for MarkedTokens {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MarkedTokens")
            .finish_non_exhaustive()
    }
}

impl AccountTokenSource for MarkedTokens {
    fn token<'a>(&'a self, scope: &'a str) -> ServiceFuture<'a, AccountToken> {
        Box::pin(async move {
            let (token, mark) = self
                .account
                .token_marked(scope, &self.origin, false)
                .await?;
            *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(mark);
            Ok(token)
        })
    }
}

/// One step's hold on recovery: this process's turn, and the lock on the lock file.
struct Step<'a> {
    _turn: tokio::sync::MutexGuard<'a, ()>,
    _lock: std::fs::File,
}

/// What stops the account being used at `used`, in the order the person mends it.
fn blocker(account: &Account, used: &GatewayOrigin) -> Option<Blocker> {
    let standing = account.standing();
    if !standing.signed_in {
        return Some(Blocker::SignedOut);
    }
    if used != account.origin() {
        return Some(Blocker::WrongService {
            sync_service: host_of(used),
            account: host_of(account.origin()),
        });
    }
    if !standing.backup_write {
        return Some(Blocker::NeedsSignIn);
    }
    None
}

/// What names the service an account is checked against.
#[derive(Clone, Copy)]
#[allow(clippy::enum_variant_names)] // Each variant says what names the service: by the setting, by the record, by the kit.
enum Named {
    /// The sync service setting, for a record that is not made yet. Choosing another service
    /// changes where the record is made.
    BySetting,
    /// The record, which names the service for the bundle from before the first write leaves.
    /// Choosing another sync service does not move the bundle. The person has turned recovery on,
    /// or a first write of it is waiting to be settled, so the refusal does not tell them to.
    ByRecord,
    /// The recovery kit the person chose, which names the service its bundle is at. Nothing the
    /// person can change on this device moves the bundle, so the refusal says to sign in there.
    ByKit,
    /// The record, to read what the bundle holds. The person has turned recovery on, so the
    /// refusal does not tell them to.
    ByListing,
    /// The record, to take the saved settings out of the bundle. The person has turned recovery on,
    /// so the refusal does not tell them to.
    ByRemoval,
}

/// Refuses, before anything is made or sent, when the account cannot be used at `used`.
///
/// A token goes only to the service its account is signed in to, so a service that is not that one
/// is refused here. The refusal says what named `used`: the setting, which the person can change
/// while no record is made, or the record, which the person cannot move.
fn refuse_if_blocked(account: &Account, used: &GatewayOrigin, named: Named) -> Result<()> {
    match blocker(account, used) {
        None => Ok(()),
        Some(Blocker::SignedOut) => Err(CommandError::refused(match named {
            Named::ByListing => format!(
                "this device is signed out, so the settings saved with your recovery bundle \
                 cannot be read. Sign in to {}, then try again",
                host_of(used)
            ),
            Named::ByKit => format!("sign in to {}, then restore again", host_of(used)),
            Named::ByRemoval => format!(
                "this device is signed out, so the settings saved with your recovery bundle \
                 cannot be removed. Sign in to {}, then try again",
                host_of(used)
            ),
            Named::ByRecord => format!(
                "this device is signed out, so recovery cannot reach the bundle it keeps with \
                 your account. Sign in to {}, then try again",
                host_of(used)
            ),
            Named::BySetting => {
                "sign in before turning recovery on: it keeps its bundle with the account"
                    .to_owned()
            }
        })),
        Some(Blocker::NeedsSignIn) => Err(CommandError::refused(match named {
            Named::ByKit => {
                "this sign-in does not let KalaReach read your recovery bundle. Sign in again to \
                 allow it, then restore again"
            }
            Named::BySetting | Named::ByRecord | Named::ByListing | Named::ByRemoval => {
                "this sign-in does not let KalaReach keep recovery data. Sign in again to allow it"
            }
        })),
        Some(Blocker::WrongService {
            sync_service,
            account,
        }) => Err(CommandError::refused(match named {
            Named::BySetting => format!(
                "the sync service setting names {sync_service}, which is not the service this \
                 device is signed in to ({account}), so the account's sign-in is not sent there. \
                 Choose {account} as the sync service to keep recovery data"
            ),
            Named::ByRecord | Named::ByListing | Named::ByRemoval => format!(
                "this computer's recovery record names {sync_service} as the service for its \
                 bundle, but this device is signed in to {account}, and the account's sign-in is \
                 not sent to another service. Recovery waits until this device is signed in to \
                 {sync_service}; choosing another sync service does not move the bundle"
            ),
            Named::ByKit => format!(
                "the kit's bundle is at {sync_service}, but this device is signed in to \
                 {account}, and a sign-in is never sent to another service. Sign in to \
                 {sync_service}, then restore again"
            ),
        })),
    }
}

/// Whether a write of the bundle left this device, whatever came back: an answer, an applied
/// answer the store refuses for the place it names (which leaves the write outstanding), or none
/// at all. A conflict counts because the one caller makes the first write of all: the store holds
/// no baseline then, so a conflict can only be the service's answer. A write stopped before
/// anything was sent, or by a bundle that does not fit, did not.
fn left_this_device<T>(written: &std::result::Result<T, RecoveryError>) -> bool {
    matches!(
        written,
        Ok(_)
            | Err(RecoveryError::BundleOutcomeUnknown { .. }
                | RecoveryError::BundleConflict { .. }
                | RecoveryError::BundleNotAWrite { .. }
                | RecoveryError::BundlePutBack { .. }
                | RecoveryError::BundleWentBack { .. }
                | RecoveryError::BundleHistoryForked { .. }
                | RecoveryError::BundleDidNotMoveOn { .. })
    )
}

/// What a recovery failure is to the person.
fn said(error: RecoveryError) -> CommandError {
    match error {
        RecoveryError::BundleOutcomeUnknown { .. } => CommandError::new(
            ErrorCode::OutcomeUnknown,
            "the service named for the recovery bundle did not answer the write to it, so it is not \
             known whether it landed. Settle it before anything else is written",
        ),
        RecoveryError::HostOutcomeUnknown { .. } => CommandError::new(
            ErrorCode::OutcomeUnknown,
            "the host did not say how setting its backups up under this recovery ended. Ask again: \
             the host's status shows whether it landed",
        ),
        RecoveryError::BundleWriteUnsettled { .. } => CommandError::refused(
            "a write to the recovery bundle was not answered. Settle it before anything else is \
             written",
        ),
        RecoveryError::Service(error) => CommandError::from(error),
        other => CommandError::local_failure(other.to_string()),
    }
}

/// One archive of the list, as the page is told of it. `listed` is the hosts this computer lists, by
/// endpoint and name: a host that holds an archive back is found there by its endpoint, and a host
/// that is not there is still named by its mark.
fn archive_view(candidate: Candidate, listed: &[(EndpointKey, Option<String>)]) -> ArchiveView {
    let pairing = PairingView::from(candidate.pairing);
    let view = match candidate.newest {
        CandidateState::Newest(newest) => ArchiveView {
            archive_id: candidate.archive_id.to_string(),
            generation: Some(newest.generation.get().to_string()),
            published_at_ms: Some(newest.published_at_ms.get()),
            withheld: None,
            held_generation: None,
            checkpoint_generation: None,
            host: None,
            pairing: PairingView::None,
        },
        CandidateState::Nothing => {
            ArchiveView::withheld(candidate.archive_id, WithheldView::Nothing)
        }
        CandidateState::HostNamesAnother { generation, host } => ArchiveView {
            checkpoint_generation: Some(generation.get().to_string()),
            host: Some(HostView::of(&host, listed)),
            ..ArchiveView::withheld(candidate.archive_id, WithheldView::HostContradicts)
        },
        CandidateState::Refused(_) => {
            ArchiveView::withheld(candidate.archive_id, WithheldView::Refused)
        }
        CandidateState::HeldBack {
            held,
            checkpoint,
            source,
        } => ArchiveView {
            held_generation: Some(held.get().to_string()),
            checkpoint_generation: Some(checkpoint.get().to_string()),
            host: match source {
                CheckpointSource::Pairing(host) => Some(HostView::of(&host, listed)),
                CheckpointSource::RecoveryBundle => None,
            },
            ..ArchiveView::withheld(candidate.archive_id, WithheldView::HeldBack)
        },
        CandidateState::CheckpointsDisagree { generation, host } => ArchiveView {
            checkpoint_generation: Some(generation.get().to_string()),
            host: Some(HostView::of(&host, listed)),
            ..ArchiveView::withheld(candidate.archive_id, WithheldView::Disagree)
        },
        CandidateState::BundleCheckpointsDisagree { generation } => ArchiveView {
            checkpoint_generation: Some(generation.get().to_string()),
            ..ArchiveView::withheld(candidate.archive_id, WithheldView::BundleDisagree)
        },
    };
    ArchiveView { pairing, ..view }
}

/// What a restore's failure is to the person: the service's own when it was the service, and words
/// of this program's otherwise.
fn said_by_restore(error: RestoreError) -> CommandError {
    match error {
        RestoreError::Read(error) => CommandError::from(error),
        RestoreError::Recovery(cause) => said(*cause),
        too_large @ RestoreError::TooLargeToExport { .. } => {
            CommandError::too_large(too_large.to_string())
        }
        unreadable @ RestoreError::PairingCheckpointsUnreadable { cause, .. } => {
            CommandError::refused(format!("{unreadable}. {}", unreadable_recourse(cause)))
        }
        disagrees @ RestoreError::PairingCheckpointDisagrees { generation, .. } => {
            CommandError::refused(format!(
                "{disagrees}. Generation {generation} of this archive stays refused while the two \
                 disagree; a newer generation is not affected."
            ))
        }
        two @ RestoreError::BundleCheckpointsDisagree { generation, .. } => {
            CommandError::refused(format!(
                "{two}. Both checkpoints are in the recovery bundle that this kit opens. Generation \
                 {generation} of this archive stays refused while they differ; a newer generation \
                 is not affected."
            ))
        }
        other => CommandError::refused(other.to_string()),
    }
}

/// What a person does when the checkpoints the paired hosts gave this computer cannot be read, by
/// the cause.
const fn unreadable_recourse(cause: SnapshotCause) -> &'static str {
    match cause {
        SnapshotCause::Unreadable => {
            "Without this file, a service could give this device an older backup that only the \
             recovery bundle's own checkpoint, where the bundle has one, would catch, so this \
             device lists and exports no archive until the file can be read. Make the file \
             readable. Removing it removes what this device recorded of each host's answer and \
             the checkpoints it held; the recovery bundle's own checkpoints stay."
        }
        SnapshotCause::NewerVersion => {
            "A newer version of this app wrote the file. Update the app."
        }
        SnapshotCause::Lock => {
            "Close every KalaReach program on this device first, then remove the lock file. It \
             holds no checkpoint. This device lists and exports no archive until the file can be \
             used."
        }
        SnapshotCause::Busy => {
            "Close any other KalaReach program on this device, or try again in a moment."
        }
        SnapshotCause::HostsFile => {
            "Without that list this device cannot tell which hosts owe it a checkpoint. Make \
             hosts.json readable."
        }
    }
}

/// How wide one module of the printed code is, in tenths of a millimetre. A code of about a hundred
/// modules is then a little over six centimetres across: a size a phone reads from a page.
const MODULE_TENTHS_OF_A_MILLIMETRE: i32 = 6;

/// The QR code as an SVG: one path of unit squares, dark on white, with the four-module quiet zone
/// a scanner needs and a physical size to print at.
///
/// The file holds the kit's seed, so it is built once in a buffer sized beforehand, which never
/// moves while it is written, and the buffer is cleared when it is dropped. The copies the encoder
/// makes (the bit buffer and codewords it builds from the kit's text, and the `qrcodegen::QrCode`
/// it returns) are ones this program cannot clear, and they are freed without being cleared.
fn qr_svg(code: &qrcodegen::QrCode) -> Zeroizing<String> {
    use std::fmt::Write as _;

    const BORDER: i32 = 4;
    // The longest square is `M185,185h1v1h-1z ` and the rest of the file is well under 400 bytes.
    const SQUARE: usize = 20;
    const WRAPPER: usize = 400;

    let size = code.size() + BORDER * 2;
    let dark = (0..code.size())
        .flat_map(|y| (0..code.size()).map(move |x| (x, y)))
        .filter(|(x, y)| code.get_module(*x, *y))
        .count();
    let side = size * MODULE_TENTHS_OF_A_MILLIMETRE;
    let mut svg = Zeroizing::new(String::with_capacity(WRAPPER + dark * SQUARE));
    let _ = write!(
        svg,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <svg xmlns=\"http://www.w3.org/2000/svg\" version=\"1.1\" viewBox=\"0 0 {size} {size}\" \
         width=\"{}.{}mm\" height=\"{}.{}mm\" shape-rendering=\"crispEdges\">\
         <rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/><path d=\"",
        side / 10,
        side % 10,
        side / 10,
        side % 10
    );
    let mut first = true;
    for y in 0..code.size() {
        for x in 0..code.size() {
            if code.get_module(x, y) {
                if !first {
                    svg.push(' ');
                }
                first = false;
                let _ = write!(svg, "M{},{}h1v1h-1z", x + BORDER, y + BORDER);
            }
        }
    }
    svg.push_str("\" fill=\"#000000\"/></svg>\n");
    svg
}

/// Writes `body` as the whole of the file the person chose for the kit, readable by this user alone
/// where the platform has such a thing.
///
/// It writes the file in place, and does not go through a temporary file beside it as the record
/// and the setting do: the person's save dialog grants this program that one file and not the
/// folder it is in, so a second file made beside it would ask for the folder on a system that
/// guards its personal folders, and a crash between the write and the rename would leave a hidden
/// copy of the seed that nothing removes. A kit that a crash tears is a visible file that the
/// page never said it saved.
///
/// An existing file is not emptied until it has been made private to this user: its mode is set,
/// and on macOS its access list is cleared through the descriptor that goes on to receive the kit.
/// A file whose mode this user cannot change, or whose list cannot be cleared, keeps its contents
/// and the save fails. Two limits remain. A process that opened the file before it was made private
/// (an earlier file that was wider, or a new file made in a folder whose inherited list names
/// another account) keeps what that open gave it, and only a new file in a folder this program may
/// write in would take that back. On Windows a file that already exists keeps its own access list.
fn write_private(path: &Path, body: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        // A file that already existed keeps the mode it had, so it is set again.
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(target_os = "macos")]
    crate::access_list::clear(&file)?;
    file.set_len(0)?;
    file.write_all(body)?;
    file.sync_all()
}

/// The time on this machine's clock, in UTC milliseconds.
pub(crate) fn now() -> TimestampMs {
    TimestampMs::new(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            }),
    )
}

#[cfg(test)]
mod tests {
    use kr_client::recovery::{PairingStanding, PublicationRefusal};
    use kr_crypto::backup::{GenerationStanding, RestoreGeneration};
    use kr_protocol::ids::BackupGeneration;
    use kr_protocol::scalars::{Digest256, EndpointKey, Uuid};

    use super::*;

    fn listed(newest: CandidateState) -> ArchiveView {
        listed_among(newest, &[])
    }

    fn listed_among(
        newest: CandidateState,
        hosts: &[(EndpointKey, Option<String>)],
    ) -> ArchiveView {
        archive_view(
            Candidate {
                archive_id: ArchiveId::new(Uuid::from_bytes([7; 16])),
                newest,
                pairing: PairingStanding::None,
            },
            hosts,
        )
    }

    /// KR-REQ-20.12: two checkpoints in the bundle that name one generation differently are told to
    /// the page as a state of their own, apart from a host's checkpoint and the bundle disagreeing.
    #[test]
    fn two_checkpoints_in_the_bundle_are_a_withheld_state_of_their_own() {
        let in_bundle = listed(CandidateState::BundleCheckpointsDisagree {
            generation: BackupGeneration::new(8),
        });
        assert_eq!(in_bundle.withheld, Some(WithheldView::BundleDisagree));
        assert_eq!(in_bundle.checkpoint_generation.as_deref(), Some("8"));
        assert_eq!(in_bundle.generation, None);
        assert_eq!(in_bundle.host, None);

        let with_a_host = listed(CandidateState::CheckpointsDisagree {
            generation: BackupGeneration::new(8),
            host: EndpointKey::from_bytes([0x42; 32]),
        });
        assert_eq!(with_a_host.withheld, Some(WithheldView::Disagree));
        assert_eq!(with_a_host.checkpoint_generation.as_deref(), Some("8"));
        assert_eq!(
            with_a_host.host,
            Some(HostView {
                mark: "4885-5ba2-e7cf-e3f2".to_owned(),
                name: None,
                listed: false,
            })
        );
    }

    /// KR-REQ-20.12: each state that a host causes names that host to the page as data, found by
    /// its endpoint among the hosts the list holds: by name, with no name, or not listed, and the
    /// bundle's own hold names none. A name that is hostile text, or blank, is data and nothing
    /// more.
    #[test]
    fn each_state_a_host_causes_names_that_host_by_its_endpoint_and_the_bundles_hold_names_none() {
        let key = |seed: u8| EndpointKey::from_bytes([seed; 32]);
        let hostile = "<script>alert(1)</script> \u{202e}[mark 0000-0000-0000-0000]";
        let hosts = [
            (key(0x41), Some("kitchen-pc".to_owned())),
            (key(0x42), Some("kitchen-pc".to_owned())),
            (key(0x43), None),
            (key(0x44), Some(hostile.to_owned())),
            (key(0x45), Some("  \t".to_owned())),
        ];
        let generation = BackupGeneration::new(9);
        let held_back = |host| CandidateState::HeldBack {
            held: BackupGeneration::new(3),
            checkpoint: generation,
            source: CheckpointSource::Pairing(host),
        };
        let named = |view: ArchiveView| view.host.expect("a host is named");

        // Two hosts of one name: each is found by its own endpoint, never the first of that name.
        let first = named(listed_among(held_back(key(0x41)), &hosts));
        let second = named(listed_among(held_back(key(0x42)), &hosts));
        assert_eq!(first.mark, mark_of(&key(0x41)));
        assert_eq!(second.mark, "4885-5ba2-e7cf-e3f2");
        assert_ne!(first.mark, second.mark);
        assert_eq!(
            (first.name.as_deref(), first.listed),
            (Some("kitchen-pc"), true)
        );
        assert_eq!(
            (second.name.as_deref(), second.listed),
            (Some("kitchen-pc"), true)
        );

        // Listed with no name, with a hostile name, with a blank name, and not listed.
        let unnamed = named(listed_among(held_back(key(0x43)), &hosts));
        assert_eq!((unnamed.name, unnamed.listed), (None, true));
        let odd = named(listed_among(held_back(key(0x44)), &hosts));
        assert_eq!((odd.name.as_deref(), odd.listed), (Some(hostile), true));
        let blank = named(listed_among(held_back(key(0x45)), &hosts));
        assert_eq!((blank.name, blank.listed), (None, true));
        let gone = named(listed_among(held_back(key(0x46)), &hosts));
        assert_eq!((gone.name, gone.listed), (None, false));
        assert_eq!(gone.mark, mark_of(&key(0x46)));

        // The same host through each of the three states that a host causes.
        let by_state = [
            held_back(key(0x42)),
            CandidateState::CheckpointsDisagree {
                generation,
                host: key(0x42),
            },
            CandidateState::HostNamesAnother {
                generation,
                host: key(0x42),
            },
        ];
        for state in by_state {
            assert_eq!(named(listed_among(state, &hosts)), second);
        }

        // The bundle's own hold, and the states no host causes, name none.
        for state in [
            CandidateState::HeldBack {
                held: BackupGeneration::new(3),
                checkpoint: generation,
                source: CheckpointSource::RecoveryBundle,
            },
            CandidateState::BundleCheckpointsDisagree { generation },
            CandidateState::Nothing,
            CandidateState::Refused(PublicationRefusal::BadSignature),
        ] {
            assert_eq!(listed_among(state, &hosts).host, None);
        }
    }

    /// KR-REQ-20.12: generations reach the page as exact decimal text, so two that differ only above
    /// 2^53 stay two, as a number in the page's language would round them into one.
    #[test]
    fn generations_go_to_the_page_as_exact_decimal_text() {
        let above = 9_007_199_254_740_993_u64;
        let held_back = serde_json::to_value(listed(CandidateState::HeldBack {
            held: BackupGeneration::new(above - 1),
            checkpoint: BackupGeneration::new(above),
            source: CheckpointSource::Pairing(EndpointKey::from_bytes([0x42; 32])),
        }))
        .expect("the view as the page receives it");
        assert_eq!(held_back["held_generation"], "9007199254740992");
        assert_eq!(held_back["checkpoint_generation"], "9007199254740993");
        let disagreeing = serde_json::to_value(listed(CandidateState::CheckpointsDisagree {
            generation: BackupGeneration::new(above),
            host: EndpointKey::from_bytes([0x42; 32]),
        }))
        .expect("the view as the page receives it");
        assert_eq!(disagreeing["checkpoint_generation"], "9007199254740993");
    }

    /// KR-REQ-20.12: the refusal for two checkpoints in the bundle says where both are, and that only
    /// that generation stays refused.
    #[test]
    fn the_refusal_for_two_checkpoints_in_the_bundle_says_where_they_are() {
        let said = said_by_restore(RestoreError::BundleCheckpointsDisagree {
            generation: 8,
            first: Shown::manifest_digits(&Digest256::from_bytes([0x11; 32])),
            second: Shown::manifest_digits(&Digest256::from_bytes([0x22; 32])),
        });
        assert_eq!(
            said.message,
            "the recovery bundle holds two checkpoints for generation 8 that name different \
             manifests (11111111 and 22222222); the restore cannot tell which is the archive \
             that was published. Both checkpoints are in the recovery bundle that this kit opens. \
             Generation 8 of this archive stays refused while they differ; a newer generation is \
             not affected."
        );
    }

    /// KR-REQ-20.12: a checkpoint a paired host gave and the recovery bundle's name different
    /// manifests for one generation: the refusal says which two and that only that generation stays
    /// refused. It advises no removal: removing the file would lower every host's floor.
    #[test]
    fn the_refusal_for_a_host_checkpoint_the_bundle_contradicts_advises_no_removal() {
        let said = said_by_restore(RestoreError::PairingCheckpointDisagrees {
            generation: 8,
            paired: Shown::manifest_digits(&Digest256::from_bytes([0x11; 32])),
            bundle: Shown::manifest_digits(&Digest256::from_bytes([0x22; 32])),
            host: EndpointKey::from_bytes([0x42; 32]),
        });
        assert_eq!(
            said.message,
            "the checkpoint this device kept when it paired and the recovery bundle name \
             different manifests for generation 8 (11111111 and 22222222); the restore cannot \
             tell which is the archive that was published. Generation 8 of this archive stays \
             refused while the two disagree; a newer generation is not affected."
        );
        assert!(!said.message.contains("checkpoints.json"));
    }

    /// The words a sentence about a host's report must not hold, found in `sentence` once each name in
    /// `names` is taken out: a host's name is the host's own text.
    fn banned_in(sentence: &str, names: &[&str]) -> Vec<&'static str> {
        let mut rest = sentence.to_lowercase();
        for name in names {
            rest = rest.replace(&name.to_lowercase(), " ");
        }
        [
            "two claimants",
            "second host",
            "same backup",
            "forget",
            "forgot",
            "has lost",
        ]
        .into_iter()
        .filter(|word| rest.contains(word))
        .collect()
    }

    /// KR-REQ-20.12: no sentence this program says of a host's report or of the checkpoints holds a
    /// word these sentences must not say: two claimants, a second host that reports the same backup,
    /// advice to forget a host, a loss by a host. The scan finds each word in a sentence that plants
    /// it and skips a host's name.
    #[test]
    fn no_sentence_about_a_hosts_report_holds_a_word_it_must_not() {
        // Control.
        assert!(!banned_in("Forget kitchen-pc and pair it again.", &["kitchen-pc"]).is_empty());
        assert!(!banned_in("kitchen-pc has lost the backup.", &["kitchen-pc"]).is_empty());
        assert!(!banned_in("Two claimants name that backup.", &[]).is_empty());
        assert!(!banned_in("A second host reports the same backup.", &[]).is_empty());
        assert!(banned_in("Look at forget-pc first.", &["forget-pc"]).is_empty());
        assert!(!banned_in("Look at forget-pc first.", &[]).is_empty());

        let host = EndpointKey::from_bytes([0x42; 32]);
        let mut sentences = vec![
            said_by_restore(RestoreError::PairingCheckpointDisagrees {
                generation: 8,
                paired: Shown::manifest_digits(&Digest256::from_bytes([0x11; 32])),
                bundle: Shown::manifest_digits(&Digest256::from_bytes([0x22; 32])),
                host,
            })
            .message,
            said_by_restore(RestoreError::BundleCheckpointsDisagree {
                generation: 8,
                first: Shown::manifest_digits(&Digest256::from_bytes([0x11; 32])),
                second: Shown::manifest_digits(&Digest256::from_bytes([0x22; 32])),
            })
            .message,
            RestoreError::named_generation_not_held(3, 5, CheckpointSource::Pairing(host))
                .to_string(),
            RestoreError::named_generation_not_held(3, 5, CheckpointSource::RecoveryBundle)
                .to_string(),
            RestoreError::no_checkpoint_to_accept_past(true).to_string(),
            RestoreError::no_checkpoint_to_accept_past(false).to_string(),
            RestoreError::nothing_as_new(5).to_string(),
            RestoreError::older_than_the_checkpoint(1, 2).to_string(),
        ];
        let checkpoint = BackupGeneration::new(5);
        for source in [
            CheckpointSource::Pairing(host),
            CheckpointSource::RecoveryBundle,
        ] {
            for standing in [
                GenerationStanding::AtCheckpoint,
                GenerationStanding::Ahead { checkpoint },
                GenerationStanding::Replayed { checkpoint },
                GenerationStanding::Substituted { checkpoint },
                GenerationStanding::OlderAccepted { checkpoint },
                GenerationStanding::NoCheckpoint,
            ] {
                let restoring = RestoreGeneration {
                    archive_id: ArchiveId::new(Uuid::from_bytes([7; 16])),
                    backup_generation: BackupGeneration::new(3),
                    standing,
                    source: Some(source),
                };
                sentences.push(Shown::restore_refusal(&restoring).into_string());
                sentences.push(Shown::restore_standing(&restoring).into_string());
            }
        }
        for cause in [
            SnapshotCause::Unreadable,
            SnapshotCause::NewerVersion,
            SnapshotCause::Lock,
            SnapshotCause::Busy,
            SnapshotCause::HostsFile,
        ] {
            sentences.push(unreadable_recourse(cause).to_owned());
        }
        for sentence in sentences {
            assert!(
                banned_in(&sentence, &[]).is_empty(),
                "{sentence}: {:?}",
                banned_in(&sentence, &[])
            );
        }
    }

    /// KR-REQ-20.12: an archive whose publication a paired host's checkpoint contradicts is told to
    /// the page as a state of its own, with the generation, apart from a publication that the
    /// recovery bundle's checkpoint contradicts and from one that does not verify.
    #[test]
    fn an_archive_a_paired_hosts_checkpoint_contradicts_is_a_withheld_state_of_its_own() {
        let refusal = |source| {
            let restoring = RestoreGeneration {
                archive_id: ArchiveId::new(Uuid::from_bytes([7; 16])),
                backup_generation: BackupGeneration::new(9),
                standing: GenerationStanding::Substituted {
                    checkpoint: BackupGeneration::new(9),
                },
                source: Some(source),
            };
            serde_json::to_value(listed(CandidateState::Refused(
                PublicationRefusal::Generation(restoring, Shown::said("a refusal")),
            )))
            .expect("the view as the page receives it")
        };
        let by_a_host = serde_json::to_value(listed_among(
            CandidateState::HostNamesAnother {
                generation: BackupGeneration::new(9),
                host: EndpointKey::from_bytes([0x42; 32]),
            },
            &[(
                EndpointKey::from_bytes([0x42; 32]),
                Some("kitchen-pc".to_owned()),
            )],
        ))
        .expect("the view as the page receives it");
        assert_eq!(by_a_host["withheld"], "host_contradicts");
        assert_eq!(by_a_host["checkpoint_generation"], "9");
        assert_eq!(by_a_host["generation"], serde_json::Value::Null);
        assert_eq!(
            by_a_host["host"],
            serde_json::json!({
                "mark": "4885-5ba2-e7cf-e3f2",
                "name": "kitchen-pc",
                "listed": true
            })
        );

        let by_the_bundle = refusal(CheckpointSource::RecoveryBundle);
        assert_eq!(by_the_bundle["withheld"], "refused");
        let unsigned = serde_json::to_value(listed(CandidateState::Refused(
            PublicationRefusal::BadSignature,
        )))
        .expect("the view as the page receives it");
        assert_eq!(unsigned["withheld"], "refused");
    }
}
