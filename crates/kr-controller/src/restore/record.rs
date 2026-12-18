//! The restore list as it is kept on disk.
//!
//! One small file in the environment's state directory. It is read with the owner-checked reader,
//! decoded with every field named and none unknown, and checked against the limits below before
//! anything of it is believed. A file that fails any step is not used: the daemon starts with an
//! empty list and keeps the reason.

use kr_protocol::identity::BootIdentity;
use kr_protocol::ids::SessionId;
use serde::{Deserialize, Serialize};

/// The version of the file's layout. Version 2 adds the last folder of each entry.
pub const VERSION: u32 = 2;

/// The oldest version this release reads. A file of this version has no last folders: the member
/// reads as none, and the start writes the list again as the current version.
pub const OLDEST_VERSION: u32 = 1;

// The limits below belong to the list's layout: a release that raises one of them raises the list's
// version, so that an older release keeps the newer file instead of replacing it. The file's limit
// is the one of version 1 and stays: an older release replaces a file over it as too large, so
// version 2 leaves last folders out of the file where the list would not fit (see `List::encode`).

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

/// The most one entry takes in the file at version 1: a path in which every byte is escaped, and
/// the other members with their longest values.
const ENTRY_BYTES: usize = 2 * MAX_PATH_BYTES + 512;

/// The largest file this host reads or writes here: 4,457,472 bytes, as at version 1.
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
    /// The request or worker report supplies the path. Older entries may assume root.
    /// A successful check records the real path and available volume and file IDs.
    /// A missing folder or invalid path leaves this field empty.
    pub folder: Option<Folder>,
    /// The folder the session's root shell was last read in, beside `folder` and never in its
    /// place. It is made only by a look that agrees with the system's own record of the shell's
    /// folder, so it holds a real path with its volume and number, or the volume and the number
    /// that could be read. It is none until a read finds the shell in a folder other than the
    /// start folder, and it is not in the file where it is none. A mark clears it. Privacy mode
    /// clears it for every entry and stops the reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_folder: Option<Folder>,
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
    /// Whether the file's version is higher than this release's, or one of its members is unknown
    /// at this release's version, so that a newer release may have written it. Such a file is left
    /// as it is and nothing is written while it stands. A lower version that this release does not
    /// read, a damaged file of version 1, and a file that is no list at all are replaced.
    pub newer: bool,
    /// What is wrong with it, in fixed words: the class of the refusal, never the text of the
    /// decoder, which quotes the value that it found.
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
    /// The list keeps the version the file had: a list of version 1 has no last folders, and the
    /// caller that opens it writes it again as the current version.
    ///
    /// # Errors
    ///
    /// Returns what is wrong when the bytes are not a list this host wrote: a member of the wrong
    /// kind or an unknown one, a version it does not read, too many entries, a session twice, or a
    /// path it does not keep. A version higher than this release's, or a member that this release
    /// does not know at its own version, is marked: a newer release may have written it, and the
    /// file is then left as it is.
    pub fn parse(bytes: &[u8]) -> Result<Self, Refused> {
        let unusable = |reason: &str| Refused {
            newer: false,
            reason: reason.to_owned(),
        };
        if bytes.len() as u64 > FILE_LIMIT {
            return Err(unusable("the file is larger than a list this host writes"));
        }
        let mut list: Self = match serde_json::from_slice(bytes) {
            Ok(list) => list,
            Err(error) => return Err(refusal(bytes, &error)),
        };
        match list.version {
            VERSION => {}
            // The migration of version 1: a version 1 list has no last folders, and the absent
            // member reads as none, so the list is read as it is. A member that version 1 never
            // had is damage. Remove this arm, with `OLDEST_VERSION` and the write that `open` makes
            // after it, after the first `host/` tag that holds this version 2: no release then
            // writes version 1.
            OLDEST_VERSION => {
                if list.entries.iter().any(|entry| entry.last_folder.is_some()) {
                    return Err(unusable("a list of version 1 holds a last folder"));
                }
            }
            version if version > VERSION => {
                return Err(Refused {
                    newer: true,
                    reason: format!("the file has version {version}"),
                });
            }
            _ => {
                return Err(unusable(
                    "the file has a version that this release does not read",
                ));
            }
        }
        if list.entries.len() > MAX_ENTRIES {
            return Err(unusable("the file has more entries than a list holds"));
        }
        if list
            .boot
            .as_ref()
            .is_some_and(|boot| boot.value.len() > MAX_BOOT_VALUE_BYTES)
        {
            return Err(unusable(
                "the boot's identity is longer than this host makes one",
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for entry in &mut list.entries {
            if !seen.insert(entry.session_id) {
                return Err(unusable("a session is on the list twice"));
            }
            if entry.folder.as_mut().is_some_and(|folder| !folder.check()) {
                return Err(unusable(
                    "an entry has a folder that this host would not keep",
                ));
            }
            if entry
                .last_folder
                .as_mut()
                .is_some_and(|folder| !folder.check())
            {
                return Err(unusable(
                    "an entry has a last folder that this host would not keep",
                ));
            }
            if entry.order >= list.next_order {
                return Err(unusable("an entry is past the order the list has reached"));
            }
        }
        Ok(list)
    }

    /// The list as the bytes of its file.
    ///
    /// The file may not be larger than [`FILE_LIMIT`], the limit of version 1: an older release
    /// replaces a file over it as too large, where it keeps a file of a higher version. A list
    /// that would not fit leaves last folders out of the bytes, the longest path first, and only
    /// as many as it takes; the list in memory keeps them.
    ///
    /// # Errors
    ///
    /// Returns an error when the list cannot be encoded or is larger than the file may be with no
    /// last folder in it.
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let bytes = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        if bytes.len() as u64 <= FILE_LIMIT {
            return Ok(bytes);
        }
        // The entries that hold a last folder, the longest path first and the earlier entry first
        // among equal lengths, so that the same list leaves out the same folders.
        let mut holders: Vec<usize> = (0..self.entries.len())
            .filter(|position| self.entries[*position].last_folder.is_some())
            .collect();
        holders.sort_by_key(|position| {
            let length = self.entries[*position]
                .last_folder
                .as_ref()
                .map_or(0, |folder| folder.path.len());
            (std::cmp::Reverse(length), *position)
        });
        let without_first = |count: usize| -> Result<Vec<u8>, String> {
            let mut trimmed = self.clone();
            for position in &holders[..count] {
                trimmed.entries[*position].last_folder = None;
            }
            serde_json::to_vec(&trimmed).map_err(|error| error.to_string())
        };
        // Leaving out more never makes the file longer, so the fewest that fits is found by halving.
        let (mut fewest, mut most) = (0, holders.len());
        if without_first(most)?.len() as u64 > FILE_LIMIT {
            return Err("the list is larger than its file may be".to_owned());
        }
        while fewest < most {
            let middle = fewest + (most - fewest) / 2;
            if without_first(middle)?.len() as u64 <= FILE_LIMIT {
                most = middle;
            } else {
                fewest = middle + 1;
            }
        }
        without_first(most)
    }
}

/// What a decoder's refusal of the bytes says, in fixed words, and whether a newer release may have
/// written them. The decoder's own text is read to tell an unknown member from a wrong one and is
/// kept nowhere: it quotes the value that it found, which a damaged file can fill with anything.
fn refusal(bytes: &[u8], error: &serde_json::Error) -> Refused {
    // The words serde gives a member that no field of the layout names.
    let message = error.to_string();
    let unknown_member =
        message.starts_with("unknown field") || message.starts_with("unknown variant");
    // Only bytes that carry a version are a list of some release.
    let version = serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .and_then(|value| value.get("version")?.as_u64());
    let newer = version.is_some_and(|version| {
        version > u64::from(VERSION) || (version == u64::from(VERSION) && unknown_member)
    });
    let reason = match (error.classify(), unknown_member) {
        (serde_json::error::Category::Data, true) => {
            "the file has a member this release does not know"
        }
        (serde_json::error::Category::Data, false) => {
            "the file has a member of the wrong kind, or lacks a member"
        }
        _ => "the bytes are no list",
    };
    Refused {
        newer,
        reason: reason.to_owned(),
    }
}
