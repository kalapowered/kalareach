//! What a device keeps about the hosts it paired with, and about an attempt still waiting.
//!
//! A paired-host record is everything the device needs to reach a host as what it became: the
//! host's device identity, key revision, keys, endpoint and network configuration; the identity
//! and grant the host gave this device; the rights it proposed; and the name the host gives
//! people. None of it is secret, so it lives in files in the application's own directory rather
//! than in the secret store, each written whole to a temporary file, flushed and renamed.
//!
//! A waiting attempt's state is kept beside it from the moment before the device proves itself to
//! the host, so a device that restarts while the owner decides can ask again rather than lose the
//! pairing: the host identifies a candidate by its endpoint, and nothing in that state is a secret
//! either.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use kr_crypto::connect::PairedPeer;
use kr_protocol::grant::OrganisationRequirement;
use kr_protocol::ids::{DeviceId, DeviceKeyRevision, GrantId, InvitationId};
use kr_protocol::pairing::{DevicePublicKeys, NetworkConfig, ProposedGrant};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{EndpointKey, Nullable};
use serde::{Deserialize, Serialize};

use super::checkpoint::{PairedCheckpoints, PairingId};
use super::failure::{FailureKind, PairingFailure};
use crate::shown::Shown;

/// The version of the records this store writes and reads.
const FORMAT_VERSION: u32 = 1;

/// The largest file this store reads, and the largest that a file kept beside it is read or
/// written at. A record is a few kilobytes.
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// The file the paired hosts are kept in.
const HOSTS_FILE: &str = "hosts.json";

/// The file a waiting attempt is kept in.
const ATTEMPT_FILE: &str = "attempt.json";

/// A host this device is paired with.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairedHost {
    /// The host's device identity.
    pub host_device_id: DeviceId,
    /// The revision of the host's keys.
    pub host_key_revision: DeviceKeyRevision,
    /// The host's purpose-separated public keys.
    pub host_keys: DevicePublicKeys,
    /// The host's iroh endpoint identity.
    pub host_endpoint_id: EndpointKey,
    /// The host's selected discovery and relay configuration, with its address hints.
    pub network_config: NetworkConfig,
    /// The identity the host gave this device.
    pub device_id: DeviceId,
    /// The grant the host issued this device.
    pub grant_id: GrantId,
    /// The rights the invitation proposed, which the host committed.
    pub proposed_grant: ProposedGrant,
    /// The name the host gives people, once it could be read.
    pub name: Option<String>,
    /// When the pairing committed, in UTC milliseconds.
    pub paired_at_ms: u64,
    /// The revision of this device's own keys that the host holds, which a connection offers: the
    /// host refuses a device that offers another. It is 1 from the pairing and moves forward only,
    /// when the host takes a higher revision of this device's preview key. A record at 1 leaves it
    /// out, so the file is what a device wrote before the revision was kept.
    #[serde(default = "first_revision", skip_serializing_if = "is_first_revision")]
    pub device_key_revision: DeviceKeyRevision,
}

fn first_revision() -> DeviceKeyRevision {
    DeviceKeyRevision::new(1)
}

fn is_first_revision(revision: &DeviceKeyRevision) -> bool {
    *revision == first_revision()
}

crate::debug_fields!(PairedHost {
    host_device_id,
    host_key_revision,
    device_id,
    grant_id,
    paired_at_ms,
    device_key_revision
});

/// What a device needs to reach a host as the device it became: who the host is, where it is, and
/// the organisation its grant answers to.
///
/// It is read from a paired-host record or from an attempt that has not yet written one, so a
/// device that was committed while it was not listening reaches the host through the same connect;
/// `pairing` says which of the two it was read from. It is owned, never stored and never
/// serialised.
#[derive(Clone, PartialEq, Eq)]
pub struct HostCredentials {
    /// The host's device identity.
    pub host_device_id: DeviceId,
    /// The revision of the host's keys.
    pub host_key_revision: DeviceKeyRevision,
    /// The host's purpose-separated public keys.
    pub host_keys: DevicePublicKeys,
    /// The host's iroh endpoint identity.
    pub host_endpoint_id: EndpointKey,
    /// The host's selected discovery and relay configuration, with its address hints.
    pub network_config: NetworkConfig,
    /// The organisation membership the host's grant to this device requires, if it does.
    pub organisation: Nullable<OrganisationRequirement>,
    /// The identity the host gave this device in the pairing that a record holds. None for an
    /// attempt that has written no record, which dials as the identity derived for it.
    pub pairing: Option<DeviceId>,
}

crate::debug_fields!(HostCredentials {
    host_device_id,
    host_key_revision
});

impl HostCredentials {
    /// The host as this device's connection proof is checked against it.
    #[must_use]
    pub const fn peer(&self) -> PairedPeer {
        PairedPeer {
            device_id: self.host_device_id,
            device_key_revision: self.host_key_revision,
            authorisation: self.host_keys.authorisation,
            endpoint_id: self.host_endpoint_id,
        }
    }
}

impl PairedHost {
    /// What this device needs to reach the host as the device it became.
    #[must_use]
    pub fn credentials(&self) -> HostCredentials {
        HostCredentials {
            host_device_id: self.host_device_id,
            host_key_revision: self.host_key_revision,
            host_keys: self.host_keys,
            host_endpoint_id: self.host_endpoint_id,
            network_config: self.network_config.clone(),
            organisation: self.proposed_grant.organisation,
            pairing: Some(self.device_id),
        }
    }

    /// The host as this device's connection proof is checked against it.
    #[must_use]
    pub const fn peer(&self) -> PairedPeer {
        PairedPeer {
            device_id: self.host_device_id,
            device_key_revision: self.host_key_revision,
            authorisation: self.host_keys.authorisation,
            endpoint_id: self.host_endpoint_id,
        }
    }

    /// True when this device holds owner authority on the host: its grant manages the host.
    #[must_use]
    pub fn is_owner(&self) -> bool {
        self.proposed_grant
            .actions
            .contains(&ActionRight::HostManage)
    }
}

/// How a waiting attempt was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptMode {
    /// A short code.
    Code,
    /// A direct invitation.
    Direct,
}

/// An attempt that has proved itself to the host and waits for the owner.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingAttempt {
    /// How it was made.
    pub mode: AttemptMode,
    /// The invitation it answers.
    pub invitation_id: InvitationId,
    /// The host's device identity.
    pub host_device_id: DeviceId,
    /// The revision of the host's keys.
    pub host_key_revision: DeviceKeyRevision,
    /// The host's keys.
    pub host_keys: DevicePublicKeys,
    /// The host's endpoint.
    pub host_endpoint_id: EndpointKey,
    /// The host's network configuration.
    pub network_config: NetworkConfig,
    /// The rights the invitation proposes.
    pub proposed_grant: ProposedGrant,
    /// The value both devices display, as this device computed it.
    pub verification_value: String,
    /// True once the host has answered with the value this device computed. Until then the value
    /// is not shown: a device shows it only when the host's value is the one it computed.
    pub value_confirmed: bool,
    /// When the invitation expires, in UTC milliseconds, once the host has said.
    pub expires_at_ms: Option<u64>,
    /// When this device stops asking, in UTC milliseconds on its own clock.
    ///
    /// It is set when the attempt starts, from what this device knows without the service's word:
    /// an invitation lives five minutes, so a code entered now cannot be open much past five
    /// minutes from now, and a direct invitation's expiry is in the payload the device read. The
    /// host's own expiry, once it names one, can only bring it forward.
    pub recover_until_ms: u64,
    /// How many tries this device has left with the code, for a code attempt.
    pub tries_left: Option<u32>,
}

/// Which attempt a stored attempt is: the host it is with and the invitation it answers.
///
/// A new invitation for the same host is another attempt, so a task of an earlier one never
/// writes over, or removes, the later one's file.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AttemptKey {
    /// The host's device identity.
    pub host_device_id: DeviceId,
    /// The invitation the attempt answers.
    pub invitation_id: InvitationId,
}

crate::debug_fields!(AttemptKey {
    host_device_id,
    invitation_id
});

impl PendingAttempt {
    /// The key of this attempt.
    #[must_use]
    pub const fn key(&self) -> AttemptKey {
        AttemptKey {
            host_device_id: self.host_device_id,
            invitation_id: self.invitation_id,
        }
    }

    /// What this device needs to reach the host as the device it will become, read from what the
    /// attempt already holds of the host.
    #[must_use]
    pub fn credentials(&self) -> HostCredentials {
        HostCredentials {
            host_device_id: self.host_device_id,
            host_key_revision: self.host_key_revision,
            host_keys: self.host_keys,
            host_endpoint_id: self.host_endpoint_id,
            network_config: self.network_config.clone(),
            organisation: self.proposed_grant.organisation,
            pairing: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostsFile {
    version: u32,
    hosts: Vec<PairedHost>,
    /// The computers whose forget could not read the attempt that waited for them, or could not
    /// prove its removal durable: the attempt file may still stand, and a pairing made from it must
    /// not record the computer again. Where the host is listed, the write that removes its record
    /// also writes the mark, so the removal and the mark are one rename; for a host that is not
    /// listed, a write of its own carries the mark. A mark ends when the next attempt is created or
    /// when a removal of the attempt file is proved. Where the write that ends it fails before its
    /// rename the mark stays; where it fails after the rename it has ended without proof. Where
    /// other hands remove the file, the mark stays until the next attempt or clear. It is left out
    /// while empty, so a file with no mark is byte for byte what it was before the member existed.
    ///
    /// Two limits. A build without this member reads a file that holds a mark as an error (some
    /// views show that as no computers) for as long as a mark stands, until the next attempt that
    /// is created, or the next removal of the attempt file that is proved, ends every mark. And one
    /// instance of the application works on one data folder: nothing here claims that an older
    /// writer beside a newer one keeps a mark.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    forgotten: Vec<DeviceId>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttemptFile {
    version: u32,
    attempt: PendingAttempt,
    /// Set when the person stopped the attempt: the file then stands only for the stop, and a
    /// launch ends it instead of taking the attempt up. It is written only by the mark, so every
    /// other file is the one written before the member existed, byte for byte; a build that does
    /// not know the member reads a marked file as unreadable and does not take it up either.
    #[serde(default, skip_serializing_if = "is_false")]
    stopped: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference
const fn is_false(flag: &bool) -> bool {
    !*flag
}

/// What the first write of a completion did, and why it wrote nothing when it did not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstWrite {
    /// The waiting attempt is the completion's own, and the host is recorded.
    Recorded,
    /// No waiting attempt is kept: nothing of this attempt stands.
    AttemptGone,
    /// The waiting attempt is another attempt, which a newer pairing started with another
    /// invitation or another host: that pairing's record and attempt file were left as they were.
    NewerAttempt,
    /// The waiting attempt is the completion's own, and the host was forgotten while that attempt
    /// could not be read or its removal was not proved: nothing was written, and the caller ends the
    /// attempt as a removed pairing.
    Forgotten,
}

/// What the name update of a completion found of its pairing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Naming {
    /// The pairing's record is kept, and carries the name when one was given.
    Named,
    /// The pairing's record is not kept, and a record of the same host is: a newer pairing of the
    /// host replaced it.
    Replaced,
    /// Neither the pairing's record nor any record of the same host is kept: the person removed it.
    Gone,
}

/// How the waiting attempt that is kept stands toward one attempt key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttemptStanding {
    Names,
    NamesAnother,
    Absent,
    /// The attempt is this one and the person stopped it.
    Stopped,
}

/// What a forget found of the stored attempt of the host, and did to it.
enum AttemptEnd {
    /// No attempt of the host stands: none is kept, or the one kept names another host.
    None,
    /// The attempt of the host was removed, and the removal is durable.
    Removed(AttemptKey),
    /// The attempt of the host was removed, and the flush of its folder failed: the removal is not
    /// proved, and the file may come back.
    RemovedNotProved(AttemptKey),
    /// The attempt file cannot be read, so no key says whether it names the host, and it stays.
    Unreadable,
}

impl AttemptEnd {
    /// The attempt that was removed, when one was.
    const fn key(&self) -> Option<AttemptKey> {
        match self {
            Self::Removed(key) | Self::RemovedNotProved(key) => Some(*key),
            Self::None | Self::Unreadable => None,
        }
    }

    /// Whether a file of the host's attempt may still stand or come back, so the forget writes a
    /// mark with the removal of the record.
    const fn needs_mark(&self) -> bool {
        matches!(self, Self::RemovedNotProved(_) | Self::Unreadable)
    }
}

/// What a launch finds of the attempt that an earlier run left.
pub enum Resumable {
    /// No attempt is kept, or the one kept cannot be read.
    Nothing,
    /// An attempt that was waiting for its owner: this run takes it up.
    Attempt(Box<PendingAttempt>),
    /// An attempt whose stop was marked, or whose computer the person forgot: it is ended, never
    /// taken up.
    Stopped,
}

crate::debug_as_name!(Resumable);

/// What the stop of the waiting attempt found of the attempt file and made durable, from one read
/// and one mark under the records' writer lock.
pub enum StopOutcome {
    /// A readable attempt stood, and its file is marked as stopped: the rename of the marked file
    /// and the flush of its folder both succeeded.
    Marked(AttemptKey),
    /// No attempt file stands, and the flush of the folder after that was found succeeded: the
    /// absence is durable.
    Absent,
    /// An attempt file stands and cannot be read. Nothing was written: no key names the file, so it
    /// is not marked, and it is not absent either.
    Unreadable(PairingFailure),
    /// The mark or a flush failed. The attempt file may be marked or absent all the same, and
    /// neither is proved durable.
    NotProved {
        /// The attempt the read found, if it found a readable one: none where no file stood.
        attempt: Option<AttemptKey>,
        /// What failed.
        error: PairingFailure,
    },
}

crate::debug_as_name!(StopOutcome);

/// How a clear of the attempt file failed, and whether the removal ran before it did.
pub struct ClearFailure {
    /// What failed.
    pub failure: PairingFailure,
    /// Whether the file is gone or was already absent, so that only the proof is missing: the flush
    /// of the folder failed, or the write that ended the marks did. It is false where the removal
    /// itself did not run: the file stands as it did.
    pub removed: bool,
}

crate::debug_as_name!(ClearFailure);

impl ClearFailure {
    /// The failure alone, for a caller that does not tell the two apart.
    #[must_use]
    pub fn into_failure(self) -> PairingFailure {
        self.failure
    }
}

/// What the paired-host file holds, as one read finds it.
pub enum Records {
    /// There is no file: this device has recorded no host.
    Absent,
    /// The file reads, and these are its hosts, which may be none.
    Present(Vec<PairedHost>),
    /// The file is there and cannot be read: damaged, not a regular file, or of a later version.
    Unreadable(PairingFailure),
}

crate::debug_as_name!(Records);

/// How a forget of a paired host and of the attempt that waits for it ended.
///
/// An error is returned in place of this only when nothing changed. Once a file was removed, the
/// answer says what stands, so the caller never reads a partial forget as an untouched one.
pub enum ForgetOutcome {
    /// The host's record is of another pairing than the one named: nothing changed.
    Changed,
    /// The host is no longer paired, and the file on disk says so: where the attempt could not be
    /// ended, the mark of the host stands in it. `attempt_ended` is the attempt this call removed,
    /// and `write_error` what kept the end from being proved durable: a failure of the hosts write
    /// after its rename, a failed flush, or, for a host that was not listed, a failed write that
    /// would only have ended the marks. With a `write_error` the forget is written and not
    /// proved: the file on disk shows it, and nothing shows that it survives a power loss.
    Gone {
        /// The attempt this call removed, if it removed one.
        attempt_ended: Option<AttemptKey>,
        /// What kept the end from being proved durable, if anything did.
        write_error: Option<PairingFailure>,
    },
    /// The host is listed, as a read of the file after the failure showed: the write did not
    /// rename. This is the answer only where such a read shows the host listed. `attempt_ended`
    /// says whether the attempt went before the failure.
    Kept {
        /// The attempt this call removed, if it removed one.
        attempt_ended: Option<AttemptKey>,
        /// Why the host could not be removed.
        error: PairingFailure,
    },
    /// The host is absent from the file, and the mark that holds an attempt back is absent too:
    /// the attempt of the host could not be read, or its removal was not proved, and the write
    /// that would have carried the mark failed before its rename. A pairing made from that
    /// attempt is not refused by a mark. `attempt_ended` says whether the attempt went before the
    /// failure.
    Unprotected {
        /// The attempt this call removed, if it removed one.
        attempt_ended: Option<AttemptKey>,
        /// Why the mark could not be written.
        error: PairingFailure,
    },
    /// The write failed and the file could not be read again: the file on disk may hold the
    /// removal or not.
    Unproved {
        /// The attempt this call removed, if it removed one.
        attempt_ended: Option<AttemptKey>,
        /// Why the host could not be removed.
        error: PairingFailure,
    },
}

crate::debug_as_name!(ForgetOutcome);

/// The paired-host records and the waiting attempt, in one directory of the application's own.
pub struct PairedHosts {
    directory: PathBuf,
    revision: AtomicU64,
    /// Serialises this process's read-modify-write of the records.
    writing: Mutex<()>,
    /// What a case of this crate holds or fails.
    #[cfg(any(test, feature = "testing"))]
    seams: seams::Seams,
}

crate::debug_as_name!(PairedHosts);

impl PairedHosts {
    /// Opens the records in `directory`, creating it owner-only when it does not exist.
    ///
    /// # Errors
    ///
    /// Returns [`FailureKind::StoreFailed`] when the directory cannot be created or is not one this
    /// user owns alone.
    pub fn open(directory: impl Into<PathBuf>) -> Result<Self, PairingFailure> {
        let directory = directory.into();
        kr_ipc::paths::create_private_directory(&directory).map_err(|error| {
            store_failed(crate::shown!(
                "{}: {}",
                Shown::root(&directory),
                Shown::ipc(&error)
            ))
        })?;
        Ok(Self {
            directory,
            writing: Mutex::new(()),
            revision: AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            seams: seams::Seams::default(),
        })
    }

    /// The directory the records live in.
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The checkpoints the hosts gave this device, kept in the same directory.
    #[must_use]
    pub fn checkpoints(&self) -> PairedCheckpoints {
        PairedCheckpoints::at(self.directory.clone())
    }

    /// Every host this device is paired with, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`FailureKind::StoreFailed`] when the records cannot be read. Records that cannot be
    /// read are an error, never an empty list: forgetting a pairing silently would leave a host
    /// holding a grant this device no longer knows it has.
    pub fn list(&self) -> Result<Vec<PairedHost>, PairingFailure> {
        read_hosts(&self.directory)
    }

    /// Identifies a stable interval between writes by this store. Sample before a
    /// read and compare again at dispatch. A write in progress returns no revision.
    #[must_use]
    pub fn revision(&self) -> Option<u64> {
        let revision = self.revision.load(Ordering::Acquire);
        (revision & 1 == 0).then_some(revision)
    }

    /// The paired host whose endpoint is `endpoint_id`, if there is one.
    ///
    /// # Errors
    ///
    /// As [`Self::list`].
    pub fn by_endpoint(
        &self,
        endpoint_id: &EndpointKey,
    ) -> Result<Option<PairedHost>, PairingFailure> {
        Ok(self
            .list()?
            .into_iter()
            .find(|host| &host.host_endpoint_id == endpoint_id))
    }

    /// The paired host whose device identity is `host_device_id`, if there is one.
    ///
    /// # Errors
    ///
    /// As [`Self::list`].
    pub fn by_device(
        &self,
        host_device_id: DeviceId,
    ) -> Result<Option<PairedHost>, PairingFailure> {
        Ok(self
            .list()?
            .into_iter()
            .find(|host| host.host_device_id == host_device_id))
    }

    /// Records a paired host, replacing an earlier record of the same host.
    ///
    /// # Errors
    ///
    /// Returns [`FailureKind::StoreFailed`] when the records cannot be read or written.
    #[cfg(any(test, feature = "testing"))]
    pub fn record(&self, host: PairedHost) -> Result<(), PairingFailure> {
        let _writing = self.lock();
        self.record_locked(host)
    }

    /// Records the paired host that the attempt `key` made, replacing an earlier record of the same
    /// host, only while the waiting attempt that is kept still is that attempt.
    ///
    /// Another window's attempt that finished first records its own pairing and takes the attempt
    /// file, and this one must not replace that record. Says whether the host was recorded, and why
    /// not when it was not: nothing was written then.
    ///
    /// # Errors
    ///
    /// Returns [`FailureKind::StoreFailed`] when the kept attempt cannot be read and when the
    /// records cannot be read or written: nothing is recorded then. Returns
    /// [`FailureKind::DidNotFinish`] when the person stopped the attempt, as an update of it does:
    /// nothing is recorded, and the file stays marked for the stop's own clear. A host that the file
    /// holds a mark for is not recorded either, and the answer is [`FirstWrite::Forgotten`]: the
    /// person forgot the computer, and this attempt, which the forget could not end, must not bring
    /// it back.
    pub fn record_first(
        &self,
        host: PairedHost,
        key: AttemptKey,
    ) -> Result<FirstWrite, PairingFailure> {
        #[cfg(any(test, feature = "testing"))]
        seams::pass(&self.seams.before_attempt_write);
        let _writing = self.lock();
        match self.attempt_standing(&key)? {
            AttemptStanding::Names if self.marks()?.contains(&host.host_device_id) => {
                Ok(FirstWrite::Forgotten)
            }
            AttemptStanding::Names => {
                self.record_locked(host)?;
                Ok(FirstWrite::Recorded)
            }
            AttemptStanding::Absent => Ok(FirstWrite::AttemptGone),
            AttemptStanding::NamesAnother => Ok(FirstWrite::NewerAttempt),
            AttemptStanding::Stopped => Err(stopped_refusal()),
        }
    }

    /// Sets the name of the recorded pairing `id`, and nothing else of the record.
    ///
    /// The pairing is found by all three parts of its identity, the host's endpoint among them, so
    /// the record of a pairing that was removed, or replaced by another one of the host, is not
    /// written again. Says whether the pairing is recorded, and when it is not, whether a record of
    /// the same host stands in its place: nothing was written then. A name that is `None` or
    /// already the record's changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`FailureKind::StoreFailed`] when the records cannot be read or written.
    pub fn name_pairing(
        &self,
        id: PairingId,
        name: Option<String>,
    ) -> Result<Naming, PairingFailure> {
        let _writing = self.lock();
        let mut hosts = self.list()?;
        let Some(host) = hosts.iter_mut().find(|host| PairingId::of(host) == id) else {
            // A record replaces another when it has the same host device or the same endpoint,
            // which is what `record` removes by.
            let replaced = hosts.iter().any(|host| {
                host.host_device_id == id.host_device_id
                    || host.host_endpoint_id == id.host_endpoint_id
            });
            return Ok(if replaced {
                Naming::Replaced
            } else {
                Naming::Gone
            });
        };
        let Some(name) = name.filter(|name| host.name.as_ref() != Some(name)) else {
            return Ok(Naming::Named);
        };
        host.name = Some(name);
        self.write_hosts(hosts)?;
        Ok(Naming::Named)
    }

    /// The write of a record that replaces an earlier one of the same host, with the lock held.
    fn record_locked(&self, host: PairedHost) -> Result<(), PairingFailure> {
        let mut hosts = self.list()?;
        hosts.retain(|existing| {
            existing.host_device_id != host.host_device_id
                && existing.host_endpoint_id != host.host_endpoint_id
        });
        hosts.push(host);
        self.write_hosts(hosts)
    }

    /// How the waiting attempt that is kept stands toward the attempt `key`: the one test that the
    /// attempt's own task makes before it updates the attempt, writes the first record of its
    /// pairing or clears the attempt. It compares the host as well as the invitation, so an attempt
    /// with another host is another attempt. The creation of an attempt and the forget of a host do
    /// not use it.
    ///
    /// # Errors
    ///
    /// Returns [`FailureKind::StoreFailed`] when the kept attempt cannot be read.
    fn attempt_standing(&self, key: &AttemptKey) -> Result<AttemptStanding, PairingFailure> {
        Ok(match self.stored_attempt()? {
            None => AttemptStanding::Absent,
            Some(stored) if stored.attempt.key() != *key => AttemptStanding::NamesAnother,
            Some(stored) if stored.stopped => AttemptStanding::Stopped,
            Some(_) => AttemptStanding::Names,
        })
    }

    /// Records that the host holds `revision` of this device's keys, for the pairing that gave this
    /// device `device_id` on `host_device_id`. The revision moves forward only: one that is not
    /// higher than the record's changes nothing, and a pairing that is another's is left alone.
    ///
    /// # Errors
    ///
    /// Returns [`FailureKind::StoreFailed`] when the records cannot be read or written.
    pub fn raise_revision(
        &self,
        host_device_id: DeviceId,
        device_id: DeviceId,
        revision: DeviceKeyRevision,
    ) -> Result<(), PairingFailure> {
        let _writing = self.lock();
        let mut hosts = self.list()?;
        let Some(host) = hosts
            .iter_mut()
            .find(|host| host.host_device_id == host_device_id && host.device_id == device_id)
        else {
            return Ok(());
        };
        if revision <= host.device_key_revision {
            return Ok(());
        }
        host.device_key_revision = revision;
        self.write_hosts(hosts)
    }

    /// Removes the record of a paired host and nothing else: the attempt that waits for the host
    /// stays, and no mark is made. For a case that needs a store as a forget leaves it; the forget
    /// of a pairing is [`Self::forget_if`].
    ///
    /// # Errors
    ///
    /// Returns [`FailureKind::StoreFailed`] when the records cannot be read or written.
    #[cfg(any(test, feature = "testing"))]
    pub fn forget(&self, host_device_id: DeviceId) -> Result<(), PairingFailure> {
        let _writing = self.lock();
        let mut hosts = self.list()?;
        hosts.retain(|existing| existing.host_device_id != host_device_id);
        self.write_hosts(hosts)
    }

    /// Keeps a waiting attempt, replacing any earlier one, a stopped attempt's marked file too: the
    /// creation of an attempt, which carries no mark. A task that goes on with an attempt writes it
    /// through [`Self::update_attempt`] instead.
    ///
    /// # Errors
    ///
    /// Returns [`FailureKind::StoreFailed`] when the paired-host file cannot be read, and then
    /// nothing is written: at this step no proof and no finish of the pairing has gone to the host,
    /// and a pairing that began with a file that no later write could use would fail at its record.
    /// Returns it too when the attempt cannot be written, and when the marks of forgotten computers
    /// cannot be ended after it was: the attempt is then written, and the marks stand or have ended
    /// without proof. Where the write that ends the marks fails, the new attempt file stands and its
    /// run fails. A launch resumes it, except where the marks stand and one of them names its host:
    /// the launch then ends it.
    pub fn keep_attempt(&self, attempt: &PendingAttempt) -> Result<(), PairingFailure> {
        let _writing = self.lock();
        // Before anything is written, so a file that cannot be read stops the keep with the earlier
        // attempt's file untouched. An absent file is no failure: no computer is paired yet.
        read_hosts_file(&self.directory)?;
        self.write_attempt(attempt)?;
        // That rename replaced the file that the marks guarded, and the write flushed the folder,
        // so every mark ends here, for every computer: this attempt began after them. A write that
        // fails before its rename leaves them, and one that fails after it has ended them without
        // proof; the keep says the failure either way.
        self.drop_marks()
    }

    /// Ends every mark in one write of the paired-host file, with the writer lock held. A file that
    /// holds no mark, or cannot be read, is left as it is.
    fn drop_marks(&self) -> Result<(), PairingFailure> {
        let Ok(Some(file)) = read_hosts_file(&self.directory) else {
            return Ok(());
        };
        if file.forgotten.is_empty() {
            return Ok(());
        }
        self.write_hosts_with(file.hosts, Vec::new())
    }

    /// With the writer lock held, once the attempt file is removed or found absent: the folder is
    /// flushed whether or not a mark stands, so that a removal, one of a file that was already
    /// absent too, is durable before the call says it is done. The marks guarded that file, so
    /// they end once the removal is durable, in one write; a file with no mark costs no write. A
    /// failed flush leaves the marks, and so does a write that fails before its rename; a write
    /// that fails after it has ended them without proof; the removal says the failure either way.
    fn end_marks_after_removal(&self) -> Result<(), PairingFailure> {
        self.flush_folder_or_fail()?;
        self.drop_marks()
    }

    fn write_attempt(&self, attempt: &PendingAttempt) -> Result<(), PairingFailure> {
        self.write_attempt_file(attempt, false)
    }

    fn write_attempt_file(
        &self,
        attempt: &PendingAttempt,
        stopped: bool,
    ) -> Result<(), PairingFailure> {
        let bytes = serde_json::to_vec(&AttemptFile {
            version: FORMAT_VERSION,
            attempt: attempt.clone(),
            stopped,
        })
        .map_err(|error| {
            store_failed(crate::shown!(
                "the attempt cannot be written: {}",
                Shown::json(&error)
            ))
        })?;
        self.write(ATTEMPT_FILE, &bytes)
    }

    /// Writes the waiting attempt `pending` only while the stored attempt is the one it names.
    ///
    /// # Errors
    ///
    /// Returns [`FailureKind::DidNotFinish`] when no attempt, another attempt or an attempt that
    /// cannot be read is stored, and [`FailureKind::StoreFailed`] when the write fails.
    pub fn update_attempt(&self, pending: &PendingAttempt) -> Result<(), PairingFailure> {
        #[cfg(any(test, feature = "testing"))]
        seams::pass(&self.seams.before_attempt_write);
        let _writing = self.lock();
        self.require_stored(pending.key())?;
        self.write_attempt(pending)
    }

    /// Removes the stored attempt unless it reads as another attempt's: one that names another host
    /// or another invitation is left as it is. An attempt that is absent is not an error, and a
    /// file that cannot be read is removed: this is the one write of an attempt that does not need
    /// proof that the file is the caller's own. Every clear that names an attempt does this, the
    /// final clear and the clears after a removed pairing and a repeated pairing among them.
    ///
    /// A file that the person's stop marked is left as it is, whatever attempt asks: only the owner
    /// of the stop clears it, through [`Self::clear_stopped_attempt_of`], once what the stop has
    /// to record is durable.
    ///
    /// # Errors
    ///
    /// Returns a [`ClearFailure`] of kind [`FailureKind::StoreFailed`]. Its `removed` is false when
    /// the file could not be removed, and true when the flush of the folder after the removal
    /// failed: the file is then gone, and its removal is not proved durable.
    pub fn clear_attempt_of(&self, key: &AttemptKey) -> Result<(), ClearFailure> {
        self.clear_of(key, false)
    }

    /// Removes the stored attempt of `key` as [`Self::clear_attempt_of`] does, and a file that the
    /// person's stop marked as well. It is the stop owner's clear, and only that.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::clear_attempt_of`] returns.
    pub fn clear_stopped_attempt_of(&self, key: &AttemptKey) -> Result<(), ClearFailure> {
        self.clear_of(key, true)
    }

    /// The clear of the attempt `key`: another attempt's file stays, and a marked file of `key`
    /// stays unless `owner_of_the_stop` clears it.
    fn clear_of(&self, key: &AttemptKey, owner_of_the_stop: bool) -> Result<(), ClearFailure> {
        #[cfg(any(test, feature = "testing"))]
        seams::pass(&self.seams.before_attempt_write);
        let _writing = self.lock();
        match self.attempt_standing(key) {
            Ok(AttemptStanding::NamesAnother) => return Ok(()),
            Ok(AttemptStanding::Stopped) if !owner_of_the_stop => return Ok(()),
            _ => {}
        }
        self.remove_attempt_file()
    }

    /// Says why a write of attempt `key` is refused, unless that attempt is the stored one.
    fn require_stored(&self, key: AttemptKey) -> Result<(), PairingFailure> {
        let detail = match self.attempt_standing(&key) {
            Ok(AttemptStanding::Names) => return Ok(()),
            Ok(AttemptStanding::NamesAnother) => {
                crate::shown!("another waiting attempt is stored in place of this one")
            }
            Ok(AttemptStanding::Absent) => {
                crate::shown!("no waiting attempt is stored for this one")
            }
            Ok(AttemptStanding::Stopped) => return Err(stopped_refusal()),
            Err(failure) => crate::shown!(
                "the stored waiting attempt cannot be read: {}",
                failure.detail
            ),
        };
        Err(PairingFailure::new(FailureKind::DidNotFinish, detail))
    }

    /// The waiting attempt, if one is kept, whether or not the person stopped it: the mark is not
    /// part of what this returns.
    ///
    /// # Errors
    ///
    /// Returns [`FailureKind::StoreFailed`] when it cannot be read.
    pub fn waiting_attempt(&self) -> Result<Option<PendingAttempt>, PairingFailure> {
        Ok(self.stored_attempt()?.map(|stored| stored.attempt))
    }

    /// The kept attempt as its file holds it, the mark included.
    fn stored_attempt(&self) -> Result<Option<AttemptFile>, PairingFailure> {
        let Some(bytes) = self.read(ATTEMPT_FILE)? else {
            return Ok(None);
        };
        let file: AttemptFile = serde_json::from_slice(&bytes).map_err(|error| {
            let reason = Shown::json(&error);
            store_failed(match unreadable_attempt(&bytes) {
                Some(invitation) => crate::shown!(
                    "the waiting attempt for invitation {} in {} cannot be read: {}",
                    invitation,
                    ATTEMPT_FILE,
                    reason
                ),
                None => crate::shown!(
                    "the waiting attempt in {} cannot be read: {}",
                    ATTEMPT_FILE,
                    reason
                ),
            })
        })?;
        if file.version != FORMAT_VERSION {
            return Err(store_failed(crate::shown!(
                "the waiting attempt is version {}, and this release reads {}",
                file.version,
                FORMAT_VERSION
            )));
        }
        Ok(Some(file))
    }

    /// What a launch finds of the attempt an earlier run left, from one read of the file. A file
    /// that cannot be read is no attempt to take up, as before, and an attempt whose computer the
    /// person forgot (the paired-host file holds a mark for it) is ended and never taken up, as a
    /// stopped one is: taking it up would dial a computer that is no longer paired. Where the
    /// paired-host file cannot be read, the attempt is taken up as before, and its record fails on
    /// that file.
    #[must_use]
    pub fn resumable_attempt(&self) -> Resumable {
        match self.stored_attempt() {
            Ok(Some(stored)) if stored.stopped => Resumable::Stopped,
            Ok(Some(stored))
                if self
                    .marks()
                    .is_ok_and(|marks| marks.contains(&stored.attempt.host_device_id)) =>
            {
                Resumable::Stopped
            }
            Ok(Some(stored)) => Resumable::Attempt(Box::new(stored.attempt)),
            Ok(None) | Err(_) => Resumable::Nothing,
        }
    }

    /// Reads the kept attempt and marks it as stopped, in one hold of the writer lock, so that no
    /// launch takes it up again and the attempt's first write of its pairing and its update are
    /// refused. The answer tells four things apart, as [`StopOutcome`] says: a readable attempt
    /// with a durable mark, an attempt file that is durably absent, an attempt file that cannot be
    /// read, and a mark or a flush that failed. The attempt's own clear leaves the file and only
    /// the stop's owner clears it, a pairing recorded before the mark stays, and the naming of a
    /// pairing and the settling of a checkpoint keep their own rules.
    ///
    /// The mark rewrites the file whole, and it is durable once that write, the flush of the folder
    /// included, has succeeded: a removal that is lost afterwards brings back a marked file. A
    /// file that is already marked has its folder flushed again before the mark is confirmed,
    /// since the rename that made it may have been followed by a flush that failed. A file that is
    /// absent has the folder flushed before it is said absent, since the removal that made it so
    /// may not be durable. A file that cannot be read is not marked and is not said absent.
    pub fn mark_stopped(&self) -> StopOutcome {
        #[cfg(any(test, feature = "testing"))]
        seams::pass(&self.seams.before_stop_mark);
        let outcome = {
            let _writing = self.lock();
            self.read_and_mark()
        };
        #[cfg(any(test, feature = "testing"))]
        seams::pass(&self.seams.after_stop_mark);
        outcome
    }

    /// The read and the mark of the stop, with the writer lock held.
    fn read_and_mark(&self) -> StopOutcome {
        let stored = match self.stored_attempt() {
            Ok(Some(stored)) => stored,
            Ok(None) => {
                return match self.flush_folder_or_fail() {
                    Ok(()) => StopOutcome::Absent,
                    Err(error) => StopOutcome::NotProved {
                        attempt: None,
                        error,
                    },
                };
            }
            Err(error) => return StopOutcome::Unreadable(error),
        };
        let key = stored.attempt.key();
        let not_proved = |error| StopOutcome::NotProved {
            attempt: Some(key),
            error,
        };
        #[cfg(any(test, feature = "testing"))]
        if seams::is_on(&self.seams.attempt_mark_fault)
            || seams::take(&self.seams.attempt_mark_fault_once)
        {
            return not_proved(store_failed(crate::shown!(
                "{}: a test made this mark fail",
                Shown::within(&self.directory, ATTEMPT_FILE)
            )));
        }
        let marked = if stored.stopped {
            self.flush_folder_or_fail()
        } else {
            self.write_attempt_file(&stored.attempt, true)
        };
        match marked {
            Ok(()) => StopOutcome::Marked(key),
            Err(error) => not_proved(error),
        }
    }

    /// Forgets the waiting attempt.
    ///
    /// # Errors
    ///
    /// Returns a [`ClearFailure`] of kind [`FailureKind::StoreFailed`]. Its `removed` is false when
    /// the file could not be removed, and true when the flush of the folder after the removal
    /// failed, also where no file stood: the file is then gone, and its removal is not proved
    /// durable.
    pub fn clear_attempt(&self) -> Result<(), ClearFailure> {
        let _writing = self.lock();
        self.remove_attempt_file()
    }

    /// The removal of the attempt file, whose name is fixed, with the lock held. A file that was
    /// already absent is a removal too: both end with the flush of the folder.
    fn remove_attempt_file(&self) -> Result<(), ClearFailure> {
        #[cfg(any(test, feature = "testing"))]
        if seams::is_on(&self.seams.attempt_removal_fault) {
            return Err(ClearFailure {
                failure: store_failed(crate::shown!(
                    "{}: a test made this removal fail",
                    Shown::within(&self.directory, ATTEMPT_FILE)
                )),
                removed: false,
            });
        }
        #[cfg(any(test, feature = "testing"))]
        if seams::is_on(&self.seams.attempt_removal_panic) {
            panic!("a test made this removal panic");
        }
        let path = self.directory.join(ATTEMPT_FILE);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(ClearFailure {
                    failure: store_failed(crate::shown!(
                        "{}: {}",
                        Shown::within(&self.directory, ATTEMPT_FILE),
                        Shown::io(&error)
                    )),
                    removed: false,
                });
            }
        }
        self.end_marks_after_removal()
            .map_err(|failure| ClearFailure {
                failure,
                removed: true,
            })
    }

    /// What the paired-host file holds. It takes no lock: a reader that acts on what it reads asks
    /// [`Self::act_if`] or [`Self::forget_if`] instead.
    #[must_use]
    pub fn records(&self) -> Records {
        read_records(&self.directory)
    }

    /// Runs `act` only if `check` holds for the records, with the records' writer lock held across
    /// the check and the act, so no record can be written between them in this process.
    ///
    /// The check sees all three states of the records. It answers `None` when the check fails, and
    /// otherwise the result of `act`.
    ///
    /// `act` must not await, wait on the network or on a turn, take a lock that a holder of this
    /// lock may be waiting for, or call a member of this type: the lock does not re-enter. A
    /// closure's type cannot bar that, so every caller's case runs under a deadline.
    pub fn act_if<T>(
        &self,
        check: impl FnOnce(&Records) -> bool,
        act: impl FnOnce() -> std::io::Result<T>,
    ) -> Option<std::io::Result<T>> {
        let guard = self.lock();
        if !check(&self.records_held(&guard)) {
            return None;
        }
        #[cfg(any(test, feature = "testing"))]
        seams::pass(&self.seams.act_held);
        Some(act())
    }

    /// Forgets the host `host_device_id` of the pairing that gave this device `pairing`, and ends
    /// the waiting attempt that names the host, in one hold of the writer lock.
    ///
    /// The attempt goes first, then the host's record. The answer is [`ForgetOutcome::Gone`] without
    /// an error only after the folder that held the attempt was flushed: by the write of the hosts
    /// file where one is made (the host was listed, or a mark was written), and by a flush of its
    /// own where none is, and also when the attempt's name was already absent, so a retry after a
    /// failed flush proves it. A failure after the attempt was removed is part of the answer, never
    /// an error that says nothing changed.
    ///
    /// Where the attempt file cannot be read, or its removal could not be flushed, the host's
    /// device identity is written as a mark in the same write that removes the record, listed or
    /// not: the file may still stand or come back, and a pairing made from it records nothing.
    ///
    /// # Errors
    ///
    /// Returns the failure when nothing changed: the records cannot be read, or a readable attempt
    /// of the host could not be removed.
    pub fn forget_if(
        &self,
        host_device_id: DeviceId,
        pairing: DeviceId,
    ) -> Result<ForgetOutcome, PairingFailure> {
        let guard = self.lock();
        let hosts = match self.records_held(&guard) {
            Records::Unreadable(failure) => return Err(failure),
            Records::Absent => Vec::new(),
            Records::Present(hosts) => hosts,
        };
        if hosts
            .iter()
            .any(|held| held.host_device_id == host_device_id && held.device_id != pairing)
        {
            return Ok(ForgetOutcome::Changed);
        }
        let listed = hosts
            .iter()
            .any(|held| held.host_device_id == host_device_id);
        // Read before anything changes, so that a failure here leaves everything as it was.
        let carried = self.marks()?;
        let ended = self.end_attempt_naming(host_device_id)?;
        let attempt_ended = ended.key();
        let marks = if ended.needs_mark() {
            let mut marks = carried.clone();
            if !marks.contains(&host_device_id) {
                marks.push(host_device_id);
            }
            marks
        } else if matches!(ended, AttemptEnd::Removed(_)) {
            // The file that the marks guarded is removed and its removal is durable: they end in
            // this write.
            Vec::new()
        } else {
            carried.clone()
        };
        if !listed && marks == carried {
            let write_error = self.flush_folder_or_fail().err();
            return Ok(ForgetOutcome::Gone {
                attempt_ended,
                write_error,
            });
        }
        let rest = hosts
            .into_iter()
            .filter(|held| held.host_device_id != host_device_id)
            .collect();
        Ok(match self.write_hosts_with(rest, marks) {
            Ok(()) => ForgetOutcome::Gone {
                attempt_ended,
                write_error: None,
            },
            // A write that failed before the rename left the old file, and one that failed after it
            // left the new file, which is durable only once its folder is flushed. The file that
            // stands says which. A file that cannot be read says neither: the answer is
            // `Unproved`. A file that lists the host is the old file: `Kept`. A file that does not
            // list the host answers by its mark: where the attempt was ended durably, or none
            // stood, the list says it all, and where it was not, the mark of the host in the file
            // makes the forget `Gone` with the write's failure beside it. Without that mark no read
            // shows the host listed, and nothing holds the attempt back: `Unprotected`. A read of
            // the marks that fails is `Unproved`.
            Err(error) => match self.records_after_failure(&guard) {
                Records::Unreadable(_) => ForgetOutcome::Unproved {
                    attempt_ended,
                    error,
                },
                Records::Present(left)
                    if left
                        .iter()
                        .any(|held| held.host_device_id == host_device_id) =>
                {
                    ForgetOutcome::Kept {
                        attempt_ended,
                        error,
                    }
                }
                Records::Absent | Records::Present(_) => {
                    match self.forget_is_proved(&ended, host_device_id) {
                        Ok(true) => ForgetOutcome::Gone {
                            attempt_ended,
                            write_error: Some(error),
                        },
                        Ok(false) => ForgetOutcome::Unprotected {
                            attempt_ended,
                            error,
                        },
                        Err(_) => ForgetOutcome::Unproved {
                            attempt_ended,
                            error,
                        },
                    }
                }
            },
        })
    }

    /// Whether the file on disk proves a forget: where the attempt could not be read or its removal
    /// was not proved, the host's mark stands in the file, which no pairing made from that attempt
    /// can get past. Where the attempt was ended durably or none stood, the list says it all.
    fn forget_is_proved(
        &self,
        ended: &AttemptEnd,
        host_device_id: DeviceId,
    ) -> Result<bool, PairingFailure> {
        Ok(!ended.needs_mark() || self.marks()?.contains(&host_device_id))
    }

    /// Removes the stored attempt when it reads and names `host_device_id`, flushes its folder, and
    /// says what it found and did. An attempt that names another host is left where it is, and so
    /// is one that cannot be read, which the answer says: no key tells whether it names the host.
    fn end_attempt_naming(&self, host_device_id: DeviceId) -> Result<AttemptEnd, PairingFailure> {
        let stored = match self.waiting_attempt() {
            Ok(Some(stored)) => stored,
            Ok(None) => return Ok(AttemptEnd::None),
            Err(_) => return Ok(AttemptEnd::Unreadable),
        };
        if stored.host_device_id != host_device_id {
            return Ok(AttemptEnd::None);
        }
        let failed = |detail: Shown| {
            store_failed(crate::shown!(
                "{}: {}",
                Shown::within(&self.directory, ATTEMPT_FILE),
                detail
            ))
        };
        #[cfg(any(test, feature = "testing"))]
        if seams::is_on(&self.seams.attempt_removal_fault) {
            return Err(failed(Shown::said("a test made this removal fail")));
        }
        match std::fs::remove_file(self.directory.join(ATTEMPT_FILE)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(failed(Shown::io(&error))),
        }
        // The removal is durable once the folder is flushed; until then the file may come back.
        Ok(match self.flush_folder() {
            Ok(()) => AttemptEnd::Removed(stored.key()),
            Err(_) => AttemptEnd::RemovedNotProved(stored.key()),
        })
    }

    /// Makes durable what was written, renamed or removed in the records' folder.
    fn flush_folder(&self) -> std::io::Result<()> {
        #[cfg(any(test, feature = "testing"))]
        if seams::is_on(&self.seams.folder_flush_fault) {
            return Err(std::io::Error::other("a test made this flush fail"));
        }
        kr_flush::flush_directory(&self.directory, kr_flush::NameKind::File)
    }

    /// The flush of the records' folder, with its failure said as a store failure.
    fn flush_folder_or_fail(&self) -> Result<(), PairingFailure> {
        self.flush_folder().map_err(|error| {
            store_failed(crate::shown!(
                "{}: {}",
                Shown::root(&self.directory),
                Shown::io(&error)
            ))
        })
    }

    /// What the paired-host file holds, read while the caller holds the writer lock.
    fn records_held(&self, _writing: &MutexGuard<'_, ()>) -> Records {
        read_records(&self.directory)
    }

    /// What the paired-host file holds, read after a write of it failed.
    fn records_after_failure(&self, writing: &MutexGuard<'_, ()>) -> Records {
        #[cfg(any(test, feature = "testing"))]
        if seams::take(&self.seams.hosts_reread_fault) {
            return Records::Unreadable(store_failed(crate::shown!(
                "{}: a test made this read fail",
                Shown::within(&self.directory, HOSTS_FILE)
            )));
        }
        self.records_held(writing)
    }

    /// The computers that the file holds a mark for, none when there is no file.
    ///
    /// # Errors
    ///
    /// Returns [`FailureKind::StoreFailed`] when the file cannot be read.
    fn marks(&self) -> Result<Vec<DeviceId>, PairingFailure> {
        Ok(read_hosts_file(&self.directory)?
            .map(|file| file.forgotten)
            .unwrap_or_default())
    }

    /// Writes `hosts` with the marks that the file holds now, so no writer drops a mark by
    /// accident: a mark goes only where a case of its own says it does.
    fn write_hosts(&self, hosts: Vec<PairedHost>) -> Result<(), PairingFailure> {
        let marks = self.marks()?;
        self.write_hosts_with(hosts, marks)
    }

    /// Writes `hosts` and `forgotten` as the whole file, in one rename.
    fn write_hosts_with(
        &self,
        hosts: Vec<PairedHost>,
        forgotten: Vec<DeviceId>,
    ) -> Result<(), PairingFailure> {
        #[cfg(any(test, feature = "testing"))]
        if seams::is_on(&self.seams.hosts_write_fault) {
            return Err(store_failed(crate::shown!(
                "{}: a test made this write fail",
                Shown::within(&self.directory, HOSTS_FILE)
            )));
        }
        let bytes = serde_json::to_vec(&HostsFile {
            version: FORMAT_VERSION,
            hosts,
            forgotten,
        })
        .map_err(|error| {
            store_failed(crate::shown!(
                "the paired hosts cannot be written: {}",
                Shown::json(&error)
            ))
        })?;
        // The writer keeps the reader's limit: a file that a read refuses as too large is not
        // published, so the records that stand stay readable.
        if u64::try_from(bytes.len()).map_or(true, |len| len > MAX_FILE_BYTES) {
            return Err(store_failed(crate::shown!(
                "{}: the paired hosts would be larger than the {} bytes that a read accepts",
                Shown::within(&self.directory, HOSTS_FILE),
                MAX_FILE_BYTES
            )));
        }
        self.revision.fetch_add(1, Ordering::AcqRel);
        let result = self.write(HOSTS_FILE, &bytes);
        self.revision.fetch_add(1, Ordering::Release);
        result?;
        // The new file stands. Its folder is flushed inside the write, and a case makes that flush
        // fail here, after the rename, where the file cannot be proved durable.
        #[cfg(any(test, feature = "testing"))]
        if seams::is_on(&self.seams.hosts_flush_fault) {
            return Err(store_failed(crate::shown!(
                "{}: a test made this flush fail",
                Shown::within(&self.directory, HOSTS_FILE)
            )));
        }
        Ok(())
    }

    fn read(&self, name: &'static str) -> Result<Option<Vec<u8>>, PairingFailure> {
        read_in(&self.directory, name)
    }

    fn write(&self, name: &'static str, bytes: &[u8]) -> Result<(), PairingFailure> {
        let path = self.directory.join(name);
        kr_ipc::paths::write_owner_only_file(&path, bytes)
            .map_err(|error| self.file_failed(name, &error))
    }

    /// Says which of the records' files could not be used, and why.
    fn file_failed(&self, name: &'static str, error: &kr_ipc::IpcError) -> PairingFailure {
        file_failed_in(&self.directory, name, error)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.writing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Every host recorded in `directory`, oldest first, read as [`PairedHosts::list`] reads them.
///
/// It takes no store: a holder that never writes the records, and so opens none, reads them
/// through this.
///
/// # Errors
///
/// As [`PairedHosts::list`].
pub(super) fn read_hosts(directory: &Path) -> Result<Vec<PairedHost>, PairingFailure> {
    match read_records(directory) {
        Records::Absent => Ok(Vec::new()),
        Records::Present(hosts) => Ok(hosts),
        Records::Unreadable(failure) => Err(failure),
    }
}

/// What the paired-host file in `directory` holds.
fn read_records(directory: &Path) -> Records {
    match read_hosts_file(directory) {
        Ok(None) => Records::Absent,
        Ok(Some(file)) => Records::Present(file.hosts),
        Err(failure) => Records::Unreadable(failure),
    }
}

fn read_hosts_file(directory: &Path) -> Result<Option<HostsFile>, PairingFailure> {
    let Some(bytes) = read_in(directory, HOSTS_FILE)? else {
        return Ok(None);
    };
    let file: HostsFile = serde_json::from_slice(&bytes).map_err(|error| {
        store_failed(unreadable_host(&bytes).map_or_else(
            || crate::shown!("the paired hosts cannot be read: {}", Shown::json(&error)),
            |host| {
                crate::shown!(
                    "the paired host {} in hosts.json cannot be read: {}",
                    host,
                    Shown::json(&error)
                )
            },
        ))
    })?;
    if file.version != FORMAT_VERSION {
        return Err(store_failed(crate::shown!(
            "the paired hosts are version {}, and this release reads {}",
            file.version,
            FORMAT_VERSION
        )));
    }
    Ok(Some(file))
}

fn read_in(directory: &Path, name: &'static str) -> Result<Option<Vec<u8>>, PairingFailure> {
    let path = directory.join(name);
    kr_ipc::paths::read_owner_only_file(&path, MAX_FILE_BYTES)
        .map_err(|error| file_failed_in(directory, name, &error))
}

fn file_failed_in(
    directory: &Path,
    name: &'static str,
    error: &kr_ipc::IpcError,
) -> PairingFailure {
    store_failed(crate::shown!(
        "{}: {}",
        Shown::within(directory, name),
        Shown::ipc(error)
    ))
}

fn store_failed(detail: Shown) -> PairingFailure {
    PairingFailure::new(FailureKind::StoreFailed, detail)
}

/// Names the paired host a file this build cannot read fails on: the host's device identity, or
/// where the host stands in the file when that identity cannot be read either. A record is named so
/// it can be found and removed; nothing else of it is said.
fn unreadable_host(bytes: &[u8]) -> Option<Shown> {
    let file: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    file.get("hosts")?
        .as_array()?
        .iter()
        .enumerate()
        .find(|(_, host)| serde_json::from_value::<PairedHost>((*host).clone()).is_err())
        .map(|(position, host)| {
            host.get("host_device_id")
                .and_then(|id| serde_json::from_value::<DeviceId>(id.clone()).ok())
                .map_or_else(
                    || crate::shown!("at position {}", position),
                    |id| crate::shown!("{}", id),
                )
        })
}

/// Why a write of an attempt that the person stopped is refused.
fn stopped_refusal() -> PairingFailure {
    PairingFailure::new(
        FailureKind::DidNotFinish,
        crate::shown!("the attempt was stopped"),
    )
}

/// Names the invitation a waiting attempt this build cannot read was made for, when that
/// identity can be read.
fn unreadable_attempt(bytes: &[u8]) -> Option<Shown> {
    let file: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let invitation = file.get("attempt")?.get("invitation_id")?;
    serde_json::from_value::<InvitationId>(invitation.clone())
        .ok()
        .map(|invitation| crate::shown!("{}", invitation.get()))
}

/// The holds and faults a case of this crate puts in the way of the records' writes, compiled in
/// for the cases and in no shipped build.
#[cfg(any(test, feature = "testing"))]
mod seams {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, PoisonError, mpsc};
    use std::time::Duration;

    /// The longest the code waits at a hold that nothing lets go: a case that failed does not leave
    /// a thread waiting for good.
    const HOLD_LIMIT: Duration = Duration::from_secs(60);

    /// The code's side of a hold: it says it arrived, and waits to be let go.
    pub(super) struct Gate {
        reached: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
    }

    /// A case's side of a hold.
    pub struct Held {
        reached: mpsc::Receiver<()>,
        release: mpsc::Sender<()>,
    }

    impl Held {
        /// Whether the code reached the hold within `limit`.
        #[must_use]
        pub fn wait_reached(&self, limit: Duration) -> bool {
            self.reached.recv_timeout(limit).is_ok()
        }

        /// Lets the code go on. Dropping the hold does the same.
        pub fn release(self) {
            let _ = self.release.send(());
        }
    }

    /// A failure a case switched on, which stays on until this is dropped.
    pub struct Fault<'a>(&'a AtomicBool);

    impl Drop for Fault<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    pub(super) struct Seams {
        /// In `act_if`, after the check held and before the act, with the writer lock held.
        pub(super) act_held: Mutex<Option<Gate>>,
        /// In `update_attempt`, `record_first` and `clear_attempt_of`, before the lock.
        pub(super) before_attempt_write: Mutex<Option<Gate>>,
        /// In `forget_if`, where it removes a readable attempt, and in the removal that the
        /// attempt's own clears make.
        pub(super) attempt_removal_fault: AtomicBool,
        /// In `remove_attempt_file`, which the attempt's own clears use, where it panics.
        pub(super) attempt_removal_panic: AtomicBool,
        /// In `mark_stopped`, before the writer lock is taken.
        pub(super) before_stop_mark: Mutex<Option<Gate>>,
        /// In `mark_stopped`, once the mark is made and the writer lock is let go.
        pub(super) after_stop_mark: Mutex<Option<Gate>>,
        /// In the mark, where it fails before it writes anything.
        pub(super) attempt_mark_fault: AtomicBool,
        /// In the mark, where the next one fails before it writes anything and the ones after it
        /// do not.
        pub(super) attempt_mark_fault_once: AtomicBool,
        /// In `write_hosts_with`, before the file is written.
        pub(super) hosts_write_fault: AtomicBool,
        /// In `write_hosts_with`, after the file is written: the new file stands and its flush
        /// failed.
        pub(super) hosts_flush_fault: AtomicBool,
        /// In the flush of the records' folder that a removal of the attempt file is followed by.
        pub(super) folder_flush_fault: AtomicBool,
        /// In the read of the paired-host file that a forget makes after its write failed, which
        /// fails once.
        pub(super) hosts_reread_fault: AtomicBool,
    }

    pub(super) fn arm(slot: &Mutex<Option<Gate>>) -> Held {
        let (reached, arrived) = mpsc::channel();
        let (release, released) = mpsc::channel();
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(Gate {
            reached,
            release: released,
        });
        Held {
            reached: arrived,
            release,
        }
    }

    /// Stops at the hold armed in `slot`, if one is, until the case lets it go. A hold is used once.
    pub(super) fn pass(slot: &Mutex<Option<Gate>>) {
        let gate = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(gate) = gate {
            let _ = gate.reached.send(());
            let _ = gate.release.recv_timeout(HOLD_LIMIT);
        }
    }

    pub(super) fn fault(flag: &AtomicBool) -> Fault<'_> {
        flag.store(true, Ordering::SeqCst);
        Fault(flag)
    }

    pub(super) fn is_on(flag: &AtomicBool) -> bool {
        flag.load(Ordering::SeqCst)
    }

    /// Whether the flag was on, and turns it off: a failure that happens once.
    pub(super) fn take(flag: &AtomicBool) -> bool {
        flag.swap(false, Ordering::SeqCst)
    }
}

#[cfg(any(test, feature = "testing"))]
pub use seams::{Fault, Held};

/// What a case puts in the way of the records' writes.
#[cfg(any(test, feature = "testing"))]
impl PairedHosts {
    /// Holds the next [`Self::act_if`] whose check held, with the writer lock taken, until the
    /// hold is released.
    #[must_use]
    pub fn hold_act_if(&self) -> Held {
        seams::arm(&self.seams.act_held)
    }

    /// Holds the next [`Self::update_attempt`], [`Self::record_first`] or
    /// [`Self::clear_attempt_of`], before it takes the lock, until the hold is released.
    #[must_use]
    pub fn hold_before_attempt_write(&self) -> Held {
        seams::arm(&self.seams.before_attempt_write)
    }

    /// Makes the removal of an attempt fail, by [`Self::forget_if`] and by the clears of the
    /// attempt's own task, until the fault is dropped.
    #[must_use]
    pub fn fail_attempt_removal(&self) -> Fault<'_> {
        seams::fault(&self.seams.attempt_removal_fault)
    }

    /// Makes the removal that the attempt's own clears make panic, until the fault is dropped. The
    /// records' writer lock is held in that removal, as it is when the removal fails.
    #[must_use]
    pub fn panic_attempt_removal(&self) -> Fault<'_> {
        seams::fault(&self.seams.attempt_removal_panic)
    }

    /// Holds the next [`Self::mark_stopped`] before it takes the writer lock, until the hold is
    /// released.
    #[must_use]
    pub fn hold_before_stop_mark(&self) -> Held {
        seams::arm(&self.seams.before_stop_mark)
    }

    /// Holds the next [`Self::mark_stopped`] once its mark is made and the writer lock is let go,
    /// until the hold is released.
    #[must_use]
    pub fn hold_after_stop_mark(&self) -> Held {
        seams::arm(&self.seams.after_stop_mark)
    }

    /// Makes the mark of a stop fail before it writes anything, until the fault is dropped.
    #[must_use]
    pub fn fail_attempt_mark(&self) -> Fault<'_> {
        seams::fault(&self.seams.attempt_mark_fault)
    }

    /// Makes the next mark of a stop fail before it writes anything. The mark after it is not
    /// affected.
    pub fn fail_next_attempt_mark(&self) {
        self.seams
            .attempt_mark_fault_once
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Makes a write of the paired-host file fail before it writes anything, until the fault is
    /// dropped.
    #[must_use]
    pub fn fail_hosts_write(&self) -> Fault<'_> {
        seams::fault(&self.seams.hosts_write_fault)
    }

    /// Makes a write of the paired-host file report a failure after it has written the file, as a
    /// write does whose folder flush fails once the rename is done: the new file stands, and it is
    /// not proved durable. It holds until the fault is dropped.
    #[must_use]
    pub fn fail_hosts_flush(&self) -> Fault<'_> {
        seams::fault(&self.seams.hosts_flush_fault)
    }

    /// Makes the flush of the records' folder that follows the removal of an attempt file fail,
    /// until the fault is dropped.
    #[must_use]
    pub fn fail_folder_flush(&self) -> Fault<'_> {
        seams::fault(&self.seams.folder_flush_fault)
    }

    /// Makes the read of the paired-host file that a forget makes after its write failed fail once,
    /// until the fault is dropped.
    #[must_use]
    pub fn fail_the_read_after_a_failed_write(&self) -> Fault<'_> {
        seams::fault(&self.seams.hosts_reread_fault)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_crypto::keys::DeviceKeys;
    use kr_protocol::grant::{EnvironmentSelector, GrantExpiry, HistoryScope, SessionSelector};
    use kr_protocol::scalars::{CanonicalSet, Nullable, Uuid};

    fn grant(actions: &[ActionRight]) -> ProposedGrant {
        ProposedGrant {
            parent_grant_id: Nullable::null(),
            environment_selector: EnvironmentSelector::Any,
            session_selector: SessionSelector::Any,
            actions: actions.iter().copied().collect::<CanonicalSet<_>>(),
            history: HistoryScope {
                lower_bound_ms: Nullable::null(),
                include_live_screen: true,
                named_questions: CanonicalSet::new(),
                named_approvals: CanonicalSet::new(),
            },
            expiry: GrantExpiry::Never,
            organisation: Nullable::null(),
        }
    }

    fn host(byte: u8, actions: &[ActionRight]) -> PairedHost {
        let keys = DeviceKeys::generate().expect("keys").public_keys();
        PairedHost {
            host_device_id: DeviceId::new(Uuid::from_bytes([byte; 16])),
            host_key_revision: DeviceKeyRevision::new(1),
            host_endpoint_id: keys.transport,
            host_keys: keys,
            network_config: NetworkConfig::empty(),
            device_id: DeviceId::new(Uuid::from_bytes([byte + 1; 16])),
            grant_id: GrantId::new(Uuid::from_bytes([byte + 2; 16])),
            proposed_grant: grant(actions),
            name: Some("r on macos".to_owned()),
            paired_at_ms: 1_764_000_000_000,
            device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
        }
    }

    /// A record written is the record read back, from a second store over the same directory, and
    /// a host paired again replaces its earlier record rather than standing beside it.
    #[test]
    fn a_paired_host_is_kept_and_read_back() {
        let directory = tempfile::tempdir().expect("a directory on the internal disk");
        let store = PairedHosts::open(directory.path().join("pairing")).expect("a store");
        assert!(store.list().expect("readable").is_empty());
        let owner = host(1, &[ActionRight::HostManage, ActionRight::SessionView]);
        let viewer = host(7, &[ActionRight::SessionView]);
        store.record(owner.clone()).expect("recorded");
        store.record(viewer.clone()).expect("recorded");

        let reopened = PairedHosts::open(directory.path().join("pairing")).expect("a store");
        assert_eq!(
            reopened.list().expect("readable"),
            vec![owner.clone(), viewer.clone()]
        );
        assert!(owner.is_owner());
        assert!(!viewer.is_owner());
        assert_eq!(
            reopened
                .by_endpoint(&viewer.host_endpoint_id)
                .expect("readable"),
            Some(viewer.clone())
        );

        let mut renamed = owner.clone();
        renamed.name = Some("studio".to_owned());
        reopened.record(renamed.clone()).expect("recorded");
        assert_eq!(reopened.list().expect("readable"), vec![viewer, renamed]);
    }

    /// The revision of this device's keys the host holds moves forward only, for the pairing it
    /// names, and a record at the first revision is the file an earlier build wrote.
    #[test]
    fn the_revision_the_host_holds_moves_forward_only_for_its_own_pairing() {
        let directory = tempfile::tempdir().expect("a directory on the internal disk");
        let store = PairedHosts::open(directory.path().join("pairing")).expect("a store");
        let paired = host(1, &[ActionRight::SessionView]);
        store.record(paired.clone()).expect("recorded");
        let first = std::fs::read(store.directory().join(HOSTS_FILE)).expect("the file");
        assert!(
            !String::from_utf8_lossy(&first).contains("device_key_revision"),
            "a record at the first revision leaves it out"
        );
        let held = |store: &PairedHosts| {
            store
                .by_device(paired.host_device_id)
                .expect("readable")
                .expect("the host")
                .device_key_revision
                .get()
        };
        let revision = DeviceKeyRevision::new;

        store
            .raise_revision(paired.host_device_id, paired.device_id, revision(3))
            .expect("raised");
        assert_eq!(held(&store), 3);
        store
            .raise_revision(paired.host_device_id, paired.device_id, revision(2))
            .expect("a lower revision changes nothing");
        assert_eq!(held(&store), 3);
        let another = DeviceId::new(Uuid::from_bytes([9; 16]));
        store
            .raise_revision(paired.host_device_id, another, revision(5))
            .expect("another pairing is left alone");
        assert_eq!(held(&store), 3);
        let reopened = PairedHosts::open(directory.path().join("pairing")).expect("a store");
        assert_eq!(held(&reopened), 3, "it is kept");
    }

    /// The attempt that made `paired`, under the invitation numbered `invitation`.
    fn attempt_of(paired: &PairedHost, invitation: u8) -> PendingAttempt {
        PendingAttempt {
            mode: AttemptMode::Direct,
            invitation_id: InvitationId::new(Uuid::from_bytes([invitation; 16])),
            host_device_id: paired.host_device_id,
            host_key_revision: paired.host_key_revision,
            host_keys: paired.host_keys,
            host_endpoint_id: paired.host_endpoint_id,
            network_config: NetworkConfig::empty(),
            proposed_grant: grant(&[ActionRight::SessionView]),
            verification_value: "f3c146fd".to_owned(),
            value_confirmed: true,
            expires_at_ms: None,
            recover_until_ms: 1,
            tries_left: None,
        }
    }

    /// A store in a folder of its own, and the folder that holds it.
    fn store_in_a_folder() -> (tempfile::TempDir, PairedHosts) {
        let directory = tempfile::tempdir().expect("a directory on the internal disk");
        let store = PairedHosts::open(directory.path().join("pairing")).expect("a store");
        (directory, store)
    }

    /// The bytes of a file of the store, when it stands.
    fn file_of(store: &PairedHosts, name: &str) -> Option<Vec<u8>> {
        std::fs::read(store.directory().join(name)).ok()
    }

    /// A name is written on the record of the pairing it is made for, and nothing else of the
    /// record changes.
    #[test]
    fn a_name_is_set_on_the_record_and_nothing_else_of_it_changes() {
        let (_directory, store) = store_in_a_folder();
        let paired = host(1, &[ActionRight::SessionView]);
        store.record(paired.clone()).expect("recorded");
        store
            .raise_revision(
                paired.host_device_id,
                paired.device_id,
                DeviceKeyRevision::new(3),
            )
            .expect("raised");
        assert_eq!(
            store.name_pairing(PairingId::of(&paired), Some("kitchen-pc".to_owned())),
            Ok(Naming::Named)
        );
        assert_eq!(
            store.list().expect("readable"),
            vec![PairedHost {
                name: Some("kitchen-pc".to_owned()),
                device_key_revision: DeviceKeyRevision::new(3),
                ..paired
            }]
        );
    }

    /// A name for a pairing that was removed writes nothing, and says so.
    #[test]
    fn a_name_for_a_pairing_that_is_not_recorded_writes_nothing() {
        let (_directory, store) = store_in_a_folder();
        let paired = host(1, &[ActionRight::SessionView]);
        store.record(paired.clone()).expect("recorded");
        store.forget(paired.host_device_id).expect("forgotten");
        let before = file_of(&store, HOSTS_FILE);
        assert_eq!(
            store.name_pairing(PairingId::of(&paired), Some("kitchen-pc".to_owned())),
            Ok(Naming::Gone)
        );
        assert_eq!(file_of(&store, HOSTS_FILE), before);
    }

    /// A name for the pairing at another endpoint of the same declared identities writes nothing:
    /// the record that stands is another pairing.
    #[test]
    fn a_name_for_the_pairing_at_another_endpoint_writes_nothing() {
        let (_directory, store) = store_in_a_folder();
        let paired = host(1, &[ActionRight::SessionView]);
        store.record(paired.clone()).expect("recorded");
        let other = PairedHost {
            host_endpoint_id: host(2, &[ActionRight::SessionView]).host_endpoint_id,
            ..paired.clone()
        };
        let before = file_of(&store, HOSTS_FILE);
        assert_eq!(
            store.name_pairing(PairingId::of(&other), Some("kitchen-pc".to_owned())),
            Ok(Naming::Replaced)
        );
        assert_eq!(file_of(&store, HOSTS_FILE), before);
    }

    /// A name for a pairing that a newer pairing of the same host replaced writes nothing, and says
    /// that the host's record is another pairing's.
    #[test]
    fn a_name_for_a_pairing_that_a_newer_pairing_of_the_host_replaced_says_so() {
        let (_directory, store) = store_in_a_folder();
        let paired = host(1, &[ActionRight::SessionView]);
        store.record(paired.clone()).expect("recorded");
        let newer = PairedHost {
            device_id: DeviceId::new(Uuid::from_bytes([9; 16])),
            ..paired.clone()
        };
        store.record(newer).expect("replaced");
        let before = file_of(&store, HOSTS_FILE);
        assert_eq!(
            store.name_pairing(PairingId::of(&paired), Some("kitchen-pc".to_owned())),
            Ok(Naming::Replaced)
        );
        assert_eq!(file_of(&store, HOSTS_FILE), before);
    }

    /// A record at the endpoint of a pairing, which another host identity took, replaced that
    /// pairing as a record of the same host does: `record` removes by either.
    #[test]
    fn a_name_for_a_pairing_whose_endpoint_another_host_identity_took_says_replaced() {
        let (_directory, store) = store_in_a_folder();
        let paired = host(1, &[ActionRight::SessionView]);
        store.record(paired.clone()).expect("recorded");
        let taken = PairedHost {
            host_device_id: DeviceId::new(Uuid::from_bytes([7; 16])),
            ..paired.clone()
        };
        store.record(taken).expect("replaced");
        let before = file_of(&store, HOSTS_FILE);
        assert_eq!(
            store.name_pairing(PairingId::of(&paired), Some("kitchen-pc".to_owned())),
            Ok(Naming::Replaced)
        );
        assert_eq!(file_of(&store, HOSTS_FILE), before);
    }

    /// A record of another host is no replacement of a pairing that was removed.
    #[test]
    fn a_record_of_another_host_does_not_stand_for_a_removed_pairing() {
        let (_directory, store) = store_in_a_folder();
        let paired = host(1, &[ActionRight::SessionView]);
        store.record(paired.clone()).expect("recorded");
        store
            .record(host(5, &[ActionRight::SessionView]))
            .expect("another host");
        store.forget(paired.host_device_id).expect("forgotten");
        let before = file_of(&store, HOSTS_FILE);
        assert_eq!(
            store.name_pairing(PairingId::of(&paired), Some("kitchen-pc".to_owned())),
            Ok(Naming::Gone)
        );
        assert_eq!(file_of(&store, HOSTS_FILE), before);
    }

    /// A name that is absent, or is the record's own, writes nothing and still finds the pairing.
    #[test]
    fn an_absent_name_and_the_records_own_name_write_nothing() {
        let (_directory, store) = store_in_a_folder();
        let paired = host(1, &[ActionRight::SessionView]);
        store.record(paired.clone()).expect("recorded");
        let before = file_of(&store, HOSTS_FILE);
        assert_eq!(
            store.name_pairing(PairingId::of(&paired), None),
            Ok(Naming::Named)
        );
        assert_eq!(
            store.name_pairing(PairingId::of(&paired), paired.name.clone()),
            Ok(Naming::Named)
        );
        assert_eq!(file_of(&store, HOSTS_FILE), before);
    }

    /// The first write of an attempt records the host while the attempt file names its invitation.
    #[test]
    fn the_first_write_records_the_host_while_the_attempt_names_its_invitation() {
        let (_directory, store) = store_in_a_folder();
        let paired = host(1, &[ActionRight::SessionView]);
        store.keep_attempt(&attempt_of(&paired, 4)).expect("kept");
        assert_eq!(
            store.record_first(paired.clone(), attempt_of(&paired, 4).key()),
            Ok(FirstWrite::Recorded)
        );
        assert_eq!(store.list().expect("readable"), vec![paired]);
    }

    /// The first write of an attempt whose file another attempt took the place of writes nothing.
    #[test]
    fn the_first_write_writes_nothing_when_the_attempt_file_names_another_invitation() {
        let (_directory, store) = store_in_a_folder();
        let newer = host(1, &[ActionRight::SessionView]);
        store.record(newer.clone()).expect("recorded");
        store.keep_attempt(&attempt_of(&newer, 9)).expect("kept");
        let before = file_of(&store, HOSTS_FILE);
        let ours = host(1, &[ActionRight::SessionView]);
        assert_eq!(
            store.record_first(ours, attempt_of(&newer, 4).key()),
            Ok(FirstWrite::NewerAttempt)
        );
        assert_eq!(file_of(&store, HOSTS_FILE), before);
    }

    /// The first write of an attempt whose file was cleared writes nothing.
    #[test]
    fn the_first_write_writes_nothing_when_no_attempt_is_kept() {
        let (_directory, store) = store_in_a_folder();
        let ours = host(1, &[ActionRight::SessionView]);
        let key = attempt_of(&ours, 4).key();
        assert_eq!(store.record_first(ours, key), Ok(FirstWrite::AttemptGone));
        assert_eq!(file_of(&store, HOSTS_FILE), None);
    }

    /// The attempt file is removed while it names the invitation the clearing was started for.
    #[test]
    fn an_attempt_is_cleared_while_it_names_the_invitation() {
        let (_directory, store) = store_in_a_folder();
        let paired = host(1, &[ActionRight::SessionView]);
        store.keep_attempt(&attempt_of(&paired, 4)).expect("kept");
        store
            .clear_attempt_of(&attempt_of(&paired, 4).key())
            .expect("cleared");
        assert_eq!(file_of(&store, ATTEMPT_FILE), None);
    }

    /// The attempt file of another invitation is left as it is, byte for byte.
    #[test]
    fn an_attempt_that_names_another_invitation_is_left_as_it_is() {
        let (_directory, store) = store_in_a_folder();
        let paired = host(1, &[ActionRight::SessionView]);
        store.keep_attempt(&attempt_of(&paired, 9)).expect("kept");
        let before = file_of(&store, ATTEMPT_FILE);
        assert!(before.is_some());
        store
            .clear_attempt_of(&attempt_of(&paired, 4).key())
            .expect("nothing to clear");
        assert_eq!(file_of(&store, ATTEMPT_FILE), before);
    }

    /// A record's credentials name the pairing the record holds, and an attempt's, which has
    /// written no record, name none.
    #[test]
    fn credentials_name_a_pairing_only_where_a_record_holds_it() {
        let paired = host(1, &[ActionRight::SessionView]);
        assert_eq!(paired.credentials().pairing, Some(paired.device_id));

        let pending = PendingAttempt {
            mode: AttemptMode::Direct,
            invitation_id: InvitationId::new(Uuid::from_bytes([4; 16])),
            host_device_id: paired.host_device_id,
            host_key_revision: paired.host_key_revision,
            host_keys: paired.host_keys,
            host_endpoint_id: paired.host_endpoint_id,
            network_config: NetworkConfig::empty(),
            proposed_grant: grant(&[ActionRight::SessionView]),
            verification_value: "f3c146fd".to_owned(),
            value_confirmed: true,
            expires_at_ms: None,
            recover_until_ms: 1,
            tries_left: None,
        };
        let credentials = pending.credentials();
        assert_eq!(credentials.pairing, None);
        assert_eq!(credentials.host_device_id, paired.host_device_id);
        assert_eq!(credentials.host_endpoint_id, paired.host_endpoint_id);
    }

    /// Records that cannot be read are an error, never an empty list.
    #[test]
    fn records_that_cannot_be_read_are_an_error() {
        let directory = tempfile::tempdir().expect("a directory on the internal disk");
        let store = PairedHosts::open(directory.path().join("pairing")).expect("a store");
        store
            .record(host(1, &[ActionRight::HostManage]))
            .expect("recorded");
        kr_ipc::paths::write_owner_only_file(
            &directory.path().join("pairing").join(HOSTS_FILE),
            b"{\"version\":1,\"hosts\":[{}]}",
        )
        .expect("overwritten");
        assert_eq!(
            store.list().expect_err("unreadable").kind,
            FailureKind::StoreFailed
        );
    }
}
