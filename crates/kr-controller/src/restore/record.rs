//! The restore list as it is kept on disk.
//!
//! One small file in the environment's state directory. It is read with the owner-checked reader,
//! decoded with every field named and none unknown, and checked against the limits below before
//! anything of it is believed. A file that fails any step is not used: the daemon starts with an
//! empty list and keeps the reason.

use kr_protocol::identity::BootIdentity;
use kr_protocol::ids::SessionId;
use serde::{Deserialize, Serialize};

/// The version of the file's layout.
pub const VERSION: u32 = 1;

// The limits below belong to the list's layout: a release that raises one of them raises the list's
// version, so that an older release keeps the newer file instead of replacing it.

/// How many entries the list holds: four times the sessions an environment may have at once, so
/// that the sessions of earlier boots still waiting to be restored have room beside the live ones.
pub const MAX_ENTRIES: usize = 4 * kr_protocol::limits::DEFAULT_MAX_SESSIONS_PER_ENVIRONMENT;

/// The longest folder path an entry keeps, in bytes. A path that is longer, is not UTF-8, is not
/// absolute or holds a control character is not kept, and its entry says the folder is unknown.
pub const MAX_PATH_BYTES: usize = 4096;

/// The longest value of a boot's identity that the list keeps, in bytes. The hosts' own values are
/// a sixteen-byte count and the text of a boot identifier (thirty-six bytes); a list that holds a
/// longer one was not written by this host.
pub const MAX_BOOT_VALUE_BYTES: usize = 64;

/// The most one entry takes in the file: a path in which every byte is escaped, and the other
/// members with their longest values.
const ENTRY_BYTES: usize = 2 * MAX_PATH_BYTES + 512;

/// The largest file this host reads or writes here.
pub const FILE_LIMIT: u64 = (MAX_ENTRIES * ENTRY_BYTES + 1024) as u64;

/// Where an entry stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The session was created in this boot or is still waiting for the boot to end. It is on the
    /// list of live sessions and is not offered.
    Listed,
    /// The first start of a later boot froze the list, and this session was on it.
    Offered,
    /// A restore of this entry made a session.
    Restored,
    /// The person chose not to restore this entry.
    Dismissed,
}

/// Where a session started, as it was when the session was created.
///
/// There is no device number here: a device number is only good until the machine restarts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Folder {
    /// The folder's real path: no link in it, and no `.` or `..`.
    pub path: String,
    /// The identity of the volume the folder was on, or nothing where it could not be read.
    pub volume: Option<String>,
    /// The folder's number on that volume, or nothing where it could not be read.
    pub file_id: Option<u64>,
}

impl Folder {
    /// Whether every part of the identity is known, so that a later look can be compared.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.volume.is_some() && self.file_id.is_some()
    }

    /// Checks the folder as a list keeps it, and puts the volume's identity in the form that was
    /// checked (trimmed, in lower case), so that the text kept is the text that passed. A volume
    /// text of all zeros is no identity: the folder keeps no volume, and the entry stays. Says
    /// whether the folder is one this list keeps.
    fn check(&mut self) -> bool {
        if !path_is_kept(&self.path) {
            return false;
        }
        let Some(volume) = self.volume.as_deref() else {
            return true;
        };
        if is_zero_identity(volume) {
            self.volume = None;
            return true;
        }
        let Some(checked) = kr_ipc::volume::VolumeId::new(volume) else {
            return false;
        };
        self.volume = Some(checked.as_str().to_owned());
        true
    }
}

/// Whether a saved volume text is the all-zero text that a volume with no identity of its own reads
/// as on some platforms. The host never writes one (it drops an identity of zeros before it keeps
/// a folder), so only a file made by hand holds it; it is no identity and no damage.
fn is_zero_identity(text: &str) -> bool {
    let text = text.trim();
    text.contains('0') && text.bytes().all(|byte| byte == b'0' || byte == b'-')
}

/// Whether a path is one this list keeps.
#[must_use]
pub fn path_is_kept(path: &str) -> bool {
    path.starts_with('/') && path.len() <= MAX_PATH_BYTES && !path.chars().any(char::is_control)
}

/// One session of the list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// The session's identity.
    pub session_id: SessionId,
    /// The place in the order the sessions were made in: a lower number was made first.
    pub order: u64,
    /// The folder the session was started in. A look that answered in time gives the folder's real
    /// path with its volume and its number. Where no look answered in time (it was late, could
    /// not read the path, or could not be started), the entry holds the path that the create
    /// asked for with no volume and no number: that form means the folder that the session was
    /// asked to start in, which this host could not check. Nothing where the look found that the
    /// path is no folder, because the session then started somewhere else, or where the path
    /// cannot be kept.
    pub folder: Option<Folder>,
    /// When the session closed, by the wall clock, for a close that did not remove it at once. The
    /// ten minutes that follow are counted on the boot's clock, from this time at a start.
    pub closed_at_ms: Option<u64>,
    /// Where the entry stands.
    pub state: State,
    /// When the first start of a boot offered it.
    pub offered_at_ms: Option<u64>,
}

/// Why a file was not used as a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    /// Whether the file's version or one of its members is unknown to this release, so that a
    /// newer release may have written it. Such a file is left as it is and nothing is written
    /// while it stands; a file that is no list at all is replaced.
    pub newer: bool,
    /// What is wrong with it.
    pub reason: String,
}

/// The whole file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct List {
    /// The version of the layout.
    pub version: u32,
    /// The boot that last started a daemon on this list, or nothing for a list no boot has used.
    pub boot: Option<BootIdentity>,
    /// The order the next entry takes.
    pub next_order: u64,
    /// The entries, by order.
    pub entries: Vec<Entry>,
}

impl List {
    /// A list with nothing on it.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            version: VERSION,
            boot: None,
            next_order: 0,
            entries: Vec::new(),
        }
    }

    /// Reads a list from the file's bytes.
    ///
    /// # Errors
    ///
    /// Returns what is wrong when the bytes are not a list this host wrote: an unknown field, a
    /// version it does not know, too many entries, a session twice, or a path it does not keep.
    /// A version or a member that this release does not know is marked: a newer release may have
    /// written it, and the file is then left as it is.
    pub fn parse(bytes: &[u8]) -> Result<Self, Refused> {
        let unusable = |reason: String| Refused {
            newer: false,
            reason,
        };
        if bytes.len() as u64 > FILE_LIMIT {
            return Err(unusable(
                "the file is larger than a list this host writes".to_owned(),
            ));
        }
        let mut list: Self = match serde_json::from_slice(bytes) {
            Ok(list) => list,
            Err(error) => {
                let message = error.to_string();
                // The message of a member that no field of the layout names (serde's own wording).
                let unknown_member =
                    message.starts_with("unknown field") || message.starts_with("unknown variant");
                // Only bytes that carry a version are a list of some release.
                let version = serde_json::from_slice::<serde_json::Value>(bytes)
                    .ok()
                    .and_then(|value| value.get("version")?.as_u64());
                return Err(Refused {
                    newer: version
                        .is_some_and(|version| unknown_member || version != u64::from(VERSION)),
                    reason: message,
                });
            }
        };
        if list.version != VERSION {
            return Err(Refused {
                newer: true,
                reason: format!("the file has version {}", list.version),
            });
        }
        if list.entries.len() > MAX_ENTRIES {
            return Err(unusable(
                "the file has more entries than a list holds".to_owned(),
            ));
        }
        if list
            .boot
            .as_ref()
            .is_some_and(|boot| boot.value.len() > MAX_BOOT_VALUE_BYTES)
        {
            return Err(unusable(
                "the boot's identity is longer than this host makes one".to_owned(),
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for entry in &mut list.entries {
            if !seen.insert(entry.session_id) {
                return Err(unusable("a session is on the list twice".to_owned()));
            }
            if entry.folder.as_mut().is_some_and(|folder| !folder.check()) {
                return Err(unusable(
                    "an entry has a folder that this host would not keep".to_owned(),
                ));
            }
            if entry.order >= list.next_order {
                return Err(unusable(
                    "an entry is past the order the list has reached".to_owned(),
                ));
            }
        }
        Ok(list)
    }

    /// The list as the bytes of its file.
    ///
    /// # Errors
    ///
    /// Returns an error when the list cannot be encoded or is larger than the file may be.
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let bytes = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        if bytes.len() as u64 > FILE_LIMIT {
            return Err("the list is larger than its file may be".to_owned());
        }
        Ok(bytes)
    }
}
