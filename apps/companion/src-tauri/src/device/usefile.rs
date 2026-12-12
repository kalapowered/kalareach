//! The file `command-host`: the pairing this application's commands go to, and the pairings that the
//! last decision of the application saw.
//!
//! Each pairing is named by one SHA-256 digest over a label of this file and the three identities
//! of the pairing, at fixed widths in a fixed order (the host's identity, 16 bytes; the host's
//! endpoint, 32; the identity the host gave this device, 16). The digest is not keyed and all its
//! 32 bytes are kept. No endpoint key stands in the file in the clear: the file is in the phone's
//! backup, which the folder of the paired hosts is kept out of. Digests exist only here, where the
//! file is read and written; every reader goes from the listed records to a digest, never back.
//!
//! The file is one JSON object with exactly three members, each required: `version` (1), `in_use`
//! (a digest or null) and `seen` (a list of digests, sorted, each once). The reader is strict: an
//! unknown member, a missing one, a member of the wrong type, a digest that is not 64 lower-case
//! hexadecimal characters or a version that this build does not know reads as INVALID.
//!
//! Every read answers one of five things, never read as one another:
//!
//! - ABSENT: there is no file. It is the file's own rule for ever, not a migration: no host in use
//!   and nothing seen where no host is listed (the first pairing is then owed), and no host in use
//!   and every listed pairing seen where hosts are listed.
//! - A STATE: the shape above.
//! - UNREADABLE: the file is there and could not be read. An error with words.
//! - INVALID: it was read and is not the shape above, or it is larger than the one limit of this
//!   file, which its reader and its writer share with the records' own. An error with words; a
//!   choice by hand writes a new file and mends it.
//! - OLD: a bare host identity, which an earlier build wrote. Only the migration reads it.
//!
//! The settle step reads this file and the list of paired hosts together, under the choice gate,
//! once after every decision, choice by hand and forget, and after a stop's step that sees the
//! pairings (a stop whose owner ends before that step makes none). A file that is unreadable,
//! invalid or old, or a list that cannot be read, makes the choice not known there, and never
//! none. The step writes no file.
//!
//! Two desktop instances on one data folder are not covered: the lock and the gate that order the
//! writes are the ones of one process.

use std::collections::BTreeSet;
use std::path::Path;

use kr_client::pairing::checkpoint::PairingId;
use kr_client::pairing::paired::MAX_FILE_BYTES;
use kr_protocol::ids::DeviceId;
use sha2::{Digest, Sha256};

/// The label that the digest of a pairing is made under.
const LABEL: &[u8] = b"kalareach companion command-host pairing v1";

/// The version of the shape this build writes and reads.
const VERSION: u64 = 1;

/// The length of a digest in bytes.
const DIGEST_LEN: usize = 32;

/// One pairing as the file names it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mark([u8; DIGEST_LEN]);

impl std::fmt::Debug for Mark {
    /// Never the digest: it stands for an endpoint key that a host sent.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Mark(..)")
    }
}

impl Mark {
    /// The digest of the pairing `id`.
    #[must_use]
    pub fn of(id: &PairingId) -> Self {
        let mut hash = Sha256::new();
        hash.update(LABEL);
        hash.update(id.host_device_id.get().as_bytes());
        hash.update(id.host_endpoint_id.as_bytes());
        hash.update(id.device_id.get().as_bytes());
        Self(hash.finalize().into())
    }

    fn to_hex(self) -> String {
        use std::fmt::Write as _;

        self.0.iter().fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
    }

    fn from_hex(text: &str) -> Option<Self> {
        let digits = text.as_bytes();
        if digits.len() != DIGEST_LEN * 2 {
            return None;
        }
        let value = |digit: u8| match digit {
            b'0'..=b'9' => Some(digit - b'0'),
            b'a'..=b'f' => Some(digit - b'a' + 10),
            _ => None,
        };
        let mut bytes = [0_u8; DIGEST_LEN];
        for (byte, pair) in bytes.iter_mut().zip(digits.chunks_exact(2)) {
            *byte = value(pair[0])? << 4 | value(pair[1])?;
        }
        Some(Self(bytes))
    }
}

/// What the file holds when it is a state: the pairing in use, if any, and the pairings that the
/// last decision saw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UseState {
    /// The pairing this application's commands go to.
    pub in_use: Option<Mark>,
    /// The pairings that the last decision saw.
    pub seen: BTreeSet<Mark>,
}

impl UseState {
    /// The bytes of the file for this state.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let in_use = self.in_use.map_or_else(
            || "null".to_owned(),
            |mark| format!("\"{}\"", mark.to_hex()),
        );
        let seen = self
            .seen
            .iter()
            .map(|mark| format!("\"{}\"", mark.to_hex()))
            .collect::<Vec<_>>()
            .join(",");
        format!("{{\"version\":{VERSION},\"in_use\":{in_use},\"seen\":[{seen}]}}").into_bytes()
    }

    /// The state in `bytes`, or why they are not one.
    fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|_| "the file is not a JSON value")?;
        let members = value.as_object().ok_or("the file is not an object")?;
        if members.len() != 3 {
            return Err("the file holds a member that is not known, or lacks one");
        }
        let version = members.get("version").ok_or("the file has no version")?;
        if version.as_u64() != Some(VERSION) {
            return Err("the file's version is not one that this build knows");
        }
        let in_use = match members.get("in_use").ok_or("the file has no choice")? {
            serde_json::Value::Null => None,
            serde_json::Value::String(text) => {
                Some(Mark::from_hex(text).ok_or("a digest is not 64 hexadecimal characters")?)
            }
            _ => return Err("the choice is neither a digest nor null"),
        };
        let listed = members
            .get("seen")
            .and_then(serde_json::Value::as_array)
            .ok_or("the seen pairings are not a list")?;
        let mut seen = BTreeSet::new();
        for member in listed {
            let text = member.as_str().ok_or("a seen pairing is not a string")?;
            let mark = Mark::from_hex(text).ok_or("a digest is not 64 hexadecimal characters")?;
            if !seen.insert(mark) {
                return Err("a seen pairing stands twice");
            }
        }
        Ok(Self { in_use, seen })
    }
}

/// What the file holds, as one read finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UseRead {
    /// There is no file.
    Absent,
    /// The file is a state.
    State(UseState),
    /// A bare host identity, which an earlier build wrote.
    Old(DeviceId),
    /// The file is there and could not be read; the words say why.
    Unreadable(String),
    /// The file was read and is not a state; the words say why.
    Invalid(String),
}

/// The bytes of the file at `path`, at most one more than the file's one limit.
fn read_bounded(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;

    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Whether `length` bytes are more than the file may hold.
fn over_the_limit(length: usize) -> bool {
    u64::try_from(length).map_or(true, |length| length > MAX_FILE_BYTES)
}

/// Reads the file at `path`. A file over the limit that its reader and its writer share reads as
/// invalid.
#[must_use]
pub fn read(path: &Path) -> UseRead {
    match read_bounded(path) {
        Ok(bytes) if over_the_limit(bytes.len()) => {
            UseRead::Invalid("the file is larger than the limit of the file".to_owned())
        }
        Ok(bytes) => {
            if let Some(old) = std::str::from_utf8(&bytes)
                .ok()
                .and_then(|text| text.trim().parse::<DeviceId>().ok())
            {
                return UseRead::Old(old);
            }
            match UseState::from_bytes(&bytes) {
                Ok(state) => UseRead::State(state),
                Err(words) => UseRead::Invalid(words.to_owned()),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => UseRead::Absent,
        Err(error) => UseRead::Unreadable(error.to_string()),
    }
}

/// Writes `state` to the file at `path` whole: staged beside it and renamed into place, so a
/// reader finds the old file or the new one and never a torn one. A staged file that an earlier
/// write left is written over.
///
/// The staged file is flushed to the disk before the rename, so a power loss leaves the old file or
/// the new one whole and never an empty one, which would read as damaged and stop every take-up. The
/// folder is flushed after the rename, so the new name survives too.
///
/// LIMIT: no case makes the flush of the staged file (`sync_all`) fail, because no seam of the test
/// support reaches a file's own flush; the flush of the folder has a case.
///
/// # Errors
///
/// Returns the failure of the write, of the flush of the staged file or of the rename, and then the
/// file at `path` is as it was. A state whose bytes are over the file's limit is such a failure:
/// nothing is written. Returns the failure of the flush of the folder after the rename too,
/// and then the file at `path` is the new one, which a power loss may take back: the failure says
/// which of the two it is.
pub fn write(path: &Path, state: &UseState) -> Result<(), WriteFailure> {
    use std::io::Write as _;

    let before = |error| WriteFailure {
        error,
        in_place: false,
    };
    let bytes = state.to_bytes();
    if over_the_limit(bytes.len()) {
        return Err(before(std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            "the file would be larger than the limit of the file",
        )));
    }
    let staging = path.with_extension("new");
    let mut staged = std::fs::File::create(&staging).map_err(before)?;
    staged.write_all(&bytes).map_err(before)?;
    staged.sync_all().map_err(before)?;
    drop(staged);
    std::fs::rename(&staging, path).map_err(before)?;
    flush_folder(path).map_err(|error| WriteFailure {
        error,
        in_place: true,
    })
}

/// A write of the file that failed.
#[derive(Debug)]
pub struct WriteFailure {
    /// What the system said.
    pub error: std::io::Error,
    /// Whether the new file was renamed into place before the failure: the file at the path is the
    /// new one then, and the failure is only that its name could not be made durable.
    pub in_place: bool,
}

impl std::fmt::Display for WriteFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

/// Flushes the folder that holds the file at `path`, so the file's name survives a power loss.
///
/// # Errors
///
/// Returns the failure of the flush.
pub fn flush_folder(path: &Path) -> std::io::Result<()> {
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    kr_flush::flush_directory(folder, kr_flush::NameKind::File)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST_A: &str = "0000000000000000000000000000000000000000000000000000000000000001";
    const DIGEST_B: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffee";

    fn parse(text: &str) -> Result<UseState, &'static str> {
        UseState::from_bytes(text.as_bytes())
    }

    /// A write leaves the whole new file and no staged file. A flush of the folder that is refused is
    /// reported, and the file is then the new one, as the write says.
    #[test]
    fn a_write_reports_a_refused_flush_of_its_folder_and_leaves_the_new_file() {
        let folder = tempfile::tempdir().expect("a folder");
        let path = folder.path().join("command-host");
        let first = UseState::default();
        write(&path, &first).expect("the file is written");
        assert_eq!(std::fs::read(&path).expect("the file"), first.to_bytes());
        assert!(
            !path.with_extension("new").exists(),
            "no staged file is left"
        );

        let mark = Mark::from_hex(DIGEST_A);
        let second = UseState {
            in_use: mark,
            seen: mark.into_iter().collect(),
        };
        let refused = kr_flush::testing::refuse_flushes_of(folder.path());
        let error = write(&path, &second).expect_err("the flush of the folder is refused");
        drop(refused);
        assert!(
            error.to_string().contains("a test made this flush fail"),
            "the failure is the flush's: {error}"
        );
        assert!(error.in_place, "the failure says the new file is in place");
        assert_eq!(
            std::fs::read(&path).expect("the file"),
            second.to_bytes(),
            "the rename was made before the folder was flushed"
        );
        write(&path, &first).expect("a write goes through once the flush can be made");
        assert_eq!(std::fs::read(&path).expect("the file"), first.to_bytes());
    }

    /// The bytes of each state that a write can make, held as literal values written by hand: a
    /// change of the label, the order or the encoding makes each digest name another pairing, and
    /// this case does not follow it.
    #[test]
    fn each_state_a_write_can_make_has_these_bytes() {
        let none = UseState::default();
        assert_eq!(
            none.to_bytes(),
            br#"{"version":1,"in_use":null,"seen":[]}"#.to_vec()
        );
        let (a, b) = (Mark::from_hex(DIGEST_A), Mark::from_hex(DIGEST_B));
        let state = UseState {
            in_use: a,
            seen: [b, a].into_iter().flatten().collect(),
        };
        assert_eq!(
            String::from_utf8(state.to_bytes()).expect("text"),
            format!(
                "{{\"version\":1,\"in_use\":\"{DIGEST_A}\",\"seen\":[\"{DIGEST_A}\",\"{DIGEST_B}\"]}}"
            )
        );
        assert_eq!(
            parse(&String::from_utf8(state.to_bytes()).expect("text")),
            Ok(state)
        );
    }

    /// The digest of a pairing is this value for these identities: a known answer, written by hand.
    #[test]
    fn the_digest_of_a_pairing_is_a_known_answer() {
        let id = PairingId {
            host_device_id: DeviceId::new(kr_protocol::scalars::Uuid::from_bytes([1; 16])),
            host_endpoint_id: kr_protocol::scalars::EndpointKey::from_bytes([2; 32]),
            device_id: DeviceId::new(kr_protocol::scalars::Uuid::from_bytes([3; 16])),
        };
        assert_eq!(Mark::of(&id).to_hex(), KNOWN_DIGEST);
    }

    /// SHA-256 of the label, 16 bytes of 0x01, 32 of 0x02 and 16 of 0x03, made by a tool outside
    /// this code.
    const KNOWN_DIGEST: &str = "ebe3d065886168f6369587ecfd0fde8c1c7eecfbe4cec57023e75d1877bcbd8c";

    /// A reader that is strict: each of these reads as invalid.
    #[test]
    fn a_file_that_is_not_exactly_a_state_reads_as_invalid() {
        for text in [
            "",
            "[]",
            r#"{"version":1,"in_use":null}"#,
            r#"{"in_use":null,"seen":[]}"#,
            r#"{"version":2,"in_use":null,"seen":[]}"#,
            r#"{"version":"1","in_use":null,"seen":[]}"#,
            r#"{"version":1,"in_use":null,"seen":[],"extra":1}"#,
            r#"{"version":1,"in_use":1,"seen":[]}"#,
            r#"{"version":1,"in_use":null,"seen":"none"}"#,
            r#"{"version":1,"in_use":null,"seen":[1]}"#,
            r#"{"version":1,"in_use":"abcd","seen":[]}"#,
            r#"{"version":1,"in_use":"00000000000000000000000000000000000000000000000000000000000000AB","seen":[]}"#,
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
        let twice = format!(r#"{{"version":1,"in_use":null,"seen":["{DIGEST_A}","{DIGEST_A}"]}}"#);
        assert!(parse(&twice).is_err());
    }

    /// The reader and the writer share one limit, the records' own: a file over it reads as
    /// invalid, one at it reads, and a state over it is not written.
    #[test]
    fn a_file_over_the_limit_reads_as_invalid_and_a_state_over_it_is_not_written() {
        let folder = tempfile::tempdir().expect("a folder");
        let path = folder.path().join("command-host");
        let limit = usize::try_from(MAX_FILE_BYTES).expect("the limit is a size");

        let mut at_the_limit = UseState::default().to_bytes();
        at_the_limit.resize(limit, b' ');
        std::fs::write(&path, &at_the_limit).expect("the file is written");
        assert!(
            matches!(read(&path), UseRead::State(_)),
            "a file at the limit reads"
        );

        at_the_limit.push(b' ');
        std::fs::write(&path, &at_the_limit).expect("the file is written");
        assert!(
            matches!(read(&path), UseRead::Invalid(_)),
            "a file over the limit reads as invalid"
        );

        std::fs::remove_file(&path).expect("the file goes");
        let many = UseState {
            in_use: None,
            seen: (0..70_000_u32)
                .map(|number| {
                    let mut digest = [0_u8; DIGEST_LEN];
                    digest[..4].copy_from_slice(&number.to_be_bytes());
                    Mark(digest)
                })
                .collect(),
        };
        assert!(many.to_bytes().len() > limit, "the state is over the limit");
        let failure = write(&path, &many).expect_err("a state over the limit is not written");
        assert!(!failure.in_place, "nothing was renamed");
        assert!(!path.exists(), "no file was made");
        assert!(
            !path.with_extension("new").exists(),
            "no staged file was made"
        );
    }
}
