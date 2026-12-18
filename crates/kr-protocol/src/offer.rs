//! Protocol for offering one file to the owner's phone.
//!
//! This release of `kr-open-link` sends links only. The worker refuses file items and
//! the controller refuses `offer.begin` and `offer.acknowledge`.
//!
//! The protocol defines a [`crate::question::QuietItem::File`] and a download stream.
//! The three local calls share one [`crate::local::ControllerConnectionRole::Offer`]
//! connection. [`OfferSourceRequest`] asks for the source, [`OfferConfirmRequest`] checks
//! that the offer remains open and [`OfferCloseRequest`] ends it. The worker's local
//! [`OfferSourceAnswer`] includes the parent path and file name. Device replies, retained
//! results, logs and errors must omit the path.

use core::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use unicode_general_category::{GeneralCategory, get_general_category};

use crate::ids::{EnvironmentId, OfferId, QuestionId, RequestId, SessionId, TransferId};
use crate::scalars::{DurationMs, Nullable, TimestampMs, U64};

/// The largest file an offer carries, in bytes.
pub const OFFER_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// How long a copy staged for an offer waits for its next begin or chunk before its life ends.
pub const OFFER_COPY_IDLE_LIFE: DurationMs = DurationMs::new(15 * 60 * 1000);

/// The longest a copy staged for an offer lives, from its begin, whatever is asked of it.
pub const OFFER_COPY_CEILING: DurationMs = DurationMs::new(2 * 60 * 60 * 1000);

/// How long an offer stays open after its first confirmed begin: the copy's whole life and the
/// idle wait that follows it.
pub const OFFER_ITEM_BEGUN_LIFE: DurationMs = DurationMs::new(2 * 60 * 60 * 1000 + 15 * 60 * 1000);

/// How long the daemon waits for a worker's answer to one of the three offer calls, counted from
/// the wait for the link to the answer.
pub const OFFER_CALL_DEADLINE: DurationMs = DurationMs::new(3 * 1000);

/// How long the daemon waits for the host's open of an offered file before it is told `too slow`.
pub const OFFER_OPEN_DEADLINE: DurationMs = DurationMs::new(2 * 1000);

/// How long the door waits for the task that stages one offer's copy before it answers that the
/// begin took too long.
pub const OFFER_BEGIN_DEADLINE: DurationMs = DurationMs::new(60 * 1000);

/// Time allowed for a file offer command to wait for the worker.
pub const OFFER_COMMAND_WAIT: DurationMs = DurationMs::new(5 * 1000);

/// How many times a phone sends an acknowledgement, and the window all its tries fall inside.
pub const OFFER_ACKNOWLEDGE_TRIES: u32 = 3;

/// The window in which a phone's tries to acknowledge fall.
pub const OFFER_ACKNOWLEDGE_WINDOW: DurationMs = DurationMs::new(15 * 1000);

/// What a person is told by a host whose worker cannot offer files.
pub const HOST_CANNOT_OFFER_FILES: &str = "This host cannot offer files yet; update it.";

/// The longest name a phone is shown for an offered file, in bytes.
pub const OFFER_NAME_MAX_BYTES: usize = 120;

/// The longest extension the cleaned name keeps through its cut, in bytes, the dot included.
pub const OFFER_EXTENSION_MAX_BYTES: usize = 16;

/// What a name is shown as when nothing of it can be.
pub const OFFER_NAME_FALLBACK: &str = "file";

/// The longest absolute path a program names for an offered file or its directory, in bytes.
pub const OFFER_PATH_MAX_BYTES: usize = 4096;

/// The longest single name a directory holds, in bytes.
pub const OFFER_COMPONENT_MAX_BYTES: usize = 255;

/// Checks the path of an offered file, or of the directory that holds it: absolute, at most
/// [`OFFER_PATH_MAX_BYTES`] bytes, and no NUL. It reads the text only and opens nothing.
///
/// # Errors
///
/// Returns the fixed sentence of the first rule the path breaks. A sentence never repeats the path.
pub fn check_offer_path(path: &str) -> Result<(), &'static str> {
    if path.len() > OFFER_PATH_MAX_BYTES {
        return Err("an offered path is too long");
    }
    if path.contains('\0') {
        return Err("an offered path holds no NUL");
    }
    if !is_absolute_path(path) {
        return Err("an offered path is absolute");
    }
    Ok(())
}

/// Whether the text is absolute on either family of systems: a leading slash, a drive and a
/// separator, or two backslashes.
fn is_absolute_path(path: &str) -> bool {
    path.starts_with('/')
        || path.starts_with("\\\\")
        || matches!(path.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
}

/// Checks the name a worker reports for an offered file: one component of its directory, at most
/// [`OFFER_COMPONENT_MAX_BYTES`] bytes, with no separator and no NUL, and neither `.` nor `..`.
///
/// # Errors
///
/// Returns the fixed sentence of the first rule the name breaks. A sentence never repeats the name.
pub fn check_offer_component(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("an offered file's name is not empty");
    }
    if name.len() > OFFER_COMPONENT_MAX_BYTES {
        return Err("an offered file's name is too long");
    }
    if name.contains(['/', '\\', '\0']) {
        return Err("an offered file's name is one component");
    }
    if name == "." || name == ".." {
        return Err("an offered file's name is one file");
    }
    Ok(())
}

/// Checks the name a phone is shown for an offered file: at most [`OFFER_NAME_MAX_BYTES`] bytes and
/// exactly what [`cleaned_name`] makes of it, so that a name the cleaner would change is refused.
///
/// # Errors
///
/// Returns the fixed sentence of the rule the name breaks. A sentence never repeats the name.
pub fn check_offered_name(name: &str) -> Result<(), &'static str> {
    if name.len() > OFFER_NAME_MAX_BYTES {
        return Err("a shown name is too long");
    }
    if cleaned_name(name.as_bytes()) != name {
        return Err("a shown name is the cleaned name");
    }
    Ok(())
}

/// Checks the size of an offered file against [`OFFER_MAX_BYTES`].
///
/// # Errors
///
/// Returns the fixed sentence when the size is above the cap.
pub fn check_offer_byte_len(byte_len: U64) -> Result<(), &'static str> {
    if byte_len.get() > OFFER_MAX_BYTES {
        return Err("an offered file is larger than an offer carries");
    }
    Ok(())
}

/// Parameters of `offer.begin`: the owner's phone asks for the copy of one offered file.
///
/// It names the offer and the session whose program raised it, and nothing else: a path, a folder,
/// a scope or a nested member is refused when the parameters are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferBeginParams {
    /// The environment that owns the session.
    pub environment_id: EnvironmentId,
    /// The session whose program offered the file.
    pub session_id: SessionId,
    /// The offer.
    pub offer_id: OfferId,
}

/// Parameters of `offer.acknowledge`: the phone has the whole file.
///
/// It has no offer member. The host reads the offer and the session from the copy the caller's own
/// transfer names, and refuses a session that differs from the copy's before anything changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferAcknowledgeParams {
    /// The environment that owns the session.
    pub environment_id: EnvironmentId,
    /// The session whose program offered the file.
    pub session_id: SessionId,
    /// The transfer `offer.begin` answered with.
    pub transfer_id: TransferId,
}

/// The result of `offer.acknowledge`. It says nothing: a repeat of an acknowledgement answers as
/// the first did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferAcknowledgeResult {}

/// The daemon's question to a worker: where is this offer's file?
///
/// Served only on the offer connection of a worker that states
/// [`crate::local::FORWARDED_OFFER`], and only while the offer's item is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferSourceRequest {
    /// Correlates the answer with this request.
    pub request_id: RequestId,
    /// The offer.
    pub offer_id: OfferId,
    /// The session the daemon was asked about.
    pub session_id: SessionId,
}

/// A worker's answer to an [`OfferSourceRequest`]: the file as the program offered it.
///
/// The paths and the name are the program's own words and are never logged, journalled or kept in
/// a retained result; `Debug` prints none of it. The directory is absolute and the name is one
/// component of it, and the size is within [`OFFER_MAX_BYTES`]: an answer that breaks a bound is
/// refused when it is read.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, try_from = "OfferSourceAnswerWire")]
pub struct OfferSourceAnswer {
    /// The request this answers.
    pub request_id: RequestId,
    /// The question the offer's item is.
    pub question_id: QuestionId,
    /// Absolute directory path. The decoder allows up to 4096 UTF-8 bytes.
    pub parent_path: String,
    /// One file name in that directory. The decoder allows up to 255 UTF-8 bytes.
    pub name: String,
    /// The device the file lived on when it was offered.
    pub device: U64,
    /// The file's identity on that device.
    pub file_id: U64,
    /// The file's size when it was offered.
    pub byte_len: U64,
    /// The file's modification time when it was offered, or null where it has none.
    pub modified_ms: Nullable<TimestampMs>,
}

impl fmt::Debug for OfferSourceAnswer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OfferSourceAnswer")
            .finish_non_exhaustive()
    }
}

/// The schema counts characters in the directory path and file name. The decoder checks
/// their UTF-8 byte lengths and enforces the file size limit, even for a nine-digit size.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OfferSourceAnswerWire {
    /// The request this answers.
    request_id: RequestId,
    /// The question the offer's item is.
    question_id: QuestionId,
    /// Absolute directory path. The decoder allows up to 4096 UTF-8 bytes.
    #[schemars(extend("maxLength" = 4096))]
    parent_path: String,
    /// One file name in that directory. The decoder allows up to 255 UTF-8 bytes.
    #[schemars(extend("minLength" = 1))]
    #[schemars(extend("maxLength" = 255))]
    name: String,
    /// The device the file lived on when it was offered.
    device: U64,
    /// The file's identity on that device.
    file_id: U64,
    /// The file's size when it was offered.
    #[schemars(extend("maxLength" = 9))]
    byte_len: U64,
    /// The file's modification time when it was offered, or null where it has none.
    modified_ms: Nullable<TimestampMs>,
}

impl TryFrom<OfferSourceAnswerWire> for OfferSourceAnswer {
    type Error = &'static str;

    fn try_from(wire: OfferSourceAnswerWire) -> Result<Self, Self::Error> {
        check_offer_path(&wire.parent_path)?;
        check_offer_component(&wire.name)?;
        check_offer_byte_len(wire.byte_len)?;
        Ok(Self {
            request_id: wire.request_id,
            question_id: wire.question_id,
            parent_path: wire.parent_path,
            name: wire.name,
            device: wire.device,
            file_id: wire.file_id,
            byte_len: wire.byte_len,
            modified_ms: wire.modified_ms,
        })
    }
}

/// The daemon's question to a worker: is this offer still open, as the daemon is about to stage
/// its copy?
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferConfirmRequest {
    /// Correlates the answer with this request.
    pub request_id: RequestId,
    /// The offer.
    pub offer_id: OfferId,
}

/// What a worker says of an offer it was asked to confirm.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum OfferStanding {
    /// The offer's item is open. The first such answer marks the offer begun.
    StillOpen,
    /// The offer's item has ended, or is none this worker holds.
    Gone,
}

/// A worker's answer to an [`OfferConfirmRequest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferConfirmAnswer {
    /// The request this answers.
    pub request_id: RequestId,
    /// Where the offer stands.
    pub standing: OfferStanding,
}

/// Why the daemon tells a worker an offer is over.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum OfferCloseReason {
    /// A phone has the whole file: the item resolves as answered.
    Acknowledged,
    /// The file changed between the offer and a begin: the item resolves as cancelled.
    Changed,
}

/// The daemon's statement to a worker that an offer is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferCloseRequest {
    /// Correlates the answer with this request.
    pub request_id: RequestId,
    /// The offer.
    pub offer_id: OfferId,
    /// Why it is over.
    pub reason: OfferCloseReason,
}

/// A worker's answer to an [`OfferCloseRequest`]. An offer the worker no longer holds is answered
/// as an open one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferCloseAnswer {
    /// The request this answers.
    pub request_id: RequestId,
}

/// Windows device names, which name a device rather than a file whatever directory they appear in:
/// the legacy devices and the two console devices, `CONIN$` and `CONOUT$`.
const DEVICE_STEMS: &[&str] = &[
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    "conin$", "conout$",
];

/// Characters the destination refuses in a name, and the two separators and the colon.
const REFUSED_MARKS: &[char] = &['/', '\\', ':', '<', '>', '"', '|', '?', '*'];

/// Generates a filename the phone can display and use when saving an offered file. This does not
/// open anything and the returned name must never be used to locate the source file.
///
/// Replaces invalid UTF8 sequences with the Unicode replacement character, remove Unicode default
/// ignorables, control characters, format characters, line and paragraph separators and space
/// separators except the plain space, replace slash, backslash, colon and other marks that are not
/// allowed in filenames (`<`, `>`, `"`, `|`, `?`, `*`) with an underscore, strip trailing dots and
/// spaces, and prepend a `_` for Windows device stems such as `aux`, `com1` and `CONIN$` on every
/// platform.
///
/// If the filename is too long, shorten it at a character boundary to fit [`OFFER_NAME_MAX_BYTES`]
/// bytes, keeping the extension if it fits [`OFFER_EXTENSION_MAX_BYTES`] bytes (including the `.`).
/// If the result is empty or otherwise unacceptable to the destination, return the fallback name
/// [`OFFER_NAME_FALLBACK`].
#[must_use]
pub fn cleaned_name(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let kept: String = text
        .chars()
        .filter(|character| !dropped(*character))
        .map(|character| {
            if REFUSED_MARKS.contains(&character) {
                '_'
            } else {
                character
            }
        })
        .collect();
    let mut name = without_trailing_dots_and_spaces(&kept).to_owned();
    if device_stem_of(&name).is_some_and(|stem| DEVICE_STEMS.contains(&stem.as_str())) {
        name.insert(0, '_');
    }
    let name = cut(&name);
    let name = without_trailing_dots_and_spaces(&name);
    // The device check above ran on the whole name. A cut and a trim can leave a device stem that
    // it did not see (`con`, 118 spaces and `abc.txt` is cut to `con`, spaces and `.txt`), so the
    // destination's own test below is the check that ends such a name as the fallback.
    if name.is_empty() || !destination_accepts(name) {
        OFFER_NAME_FALLBACK.to_owned()
    } else {
        name.to_owned()
    }
}

/// Unicode 16.0.0 `Default_Ignorable_Code_Point` minus the format characters that `dropped`
/// already removes. This includes the reserved ranges in `DerivedCoreProperties.txt`.
fn default_ignorable_outside_format(character: char) -> bool {
    matches!(
        character,
        '\u{034F}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180D}'
            | '\u{180F}'
            | '\u{2065}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{E0000}'
            | '\u{E0002}'..='\u{E001F}'
            | '\u{E0080}'..='\u{E0FFF}'
    )
}

/// Whether the name is made without this character.
fn dropped(character: char) -> bool {
    if default_ignorable_outside_format(character) {
        return true;
    }
    match get_general_category(character) {
        GeneralCategory::Control
        | GeneralCategory::Format
        | GeneralCategory::LineSeparator
        | GeneralCategory::ParagraphSeparator => true,
        GeneralCategory::SpaceSeparator => character != ' ',
        _ => false,
    }
}

fn without_trailing_dots_and_spaces(name: &str) -> &str {
    name.trim_end_matches(['.', ' '])
}

/// Cuts a name to [`OFFER_NAME_MAX_BYTES`] bytes at a character boundary, keeping a short
/// extension.
fn cut(name: &str) -> String {
    if name.len() <= OFFER_NAME_MAX_BYTES {
        return name.to_owned();
    }
    let extension = name
        .rfind('.')
        .filter(|dot| *dot > 0)
        .map(|dot| &name[dot..])
        .filter(|extension| extension.len() <= OFFER_EXTENSION_MAX_BYTES);
    let extension = extension.unwrap_or("");
    let stem = &name[..name.len() - extension.len()];
    let room = OFFER_NAME_MAX_BYTES - extension.len();
    let mut end = room.min(stem.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{extension}", &stem[..end])
}

/// The stem Windows compares against its device names: everything before the first dot, without
/// surrounding space, with the superscript digits it folds onto `1`, `2` and `3`, in lower case.
fn device_stem_of(name: &str) -> Option<String> {
    let stem = name.split('.').next()?.trim();
    Some(
        stem.chars()
            .map(|character| match character {
                '¹' => '1',
                '²' => '2',
                '³' => '3',
                other => other.to_ascii_lowercase(),
            })
            .collect(),
    )
}

/// Whether the destination's own name test would pass the name as one component.
fn destination_accepts(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= OFFER_COMPONENT_MAX_BYTES
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|character| character.is_control() || REFUSED_MARKS.contains(&character))
        && !name.ends_with(['.', ' '])
        && !device_stem_of(name).is_some_and(|stem| DEVICE_STEMS.contains(&stem.as_str()))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{
        OFFER_COMPONENT_MAX_BYTES, OFFER_EXTENSION_MAX_BYTES, OFFER_MAX_BYTES, OFFER_NAME_FALLBACK,
        OFFER_NAME_MAX_BYTES, OFFER_PATH_MAX_BYTES, OfferBeginParams, OfferSourceAnswer,
        OfferSourceRequest, cleaned_name,
    };
    use crate::ids::{EnvironmentId, OfferId, QuestionId, RequestId, SessionId};
    use crate::scalars::{Nullable, U64, Uuid};

    fn cleaned(text: &str) -> String {
        cleaned_name(text.as_bytes())
    }

    /// What a request must not take beside its own members: a member no type names, a path, a
    /// folder, a scope, and a member that holds another object.
    fn members_that_are_refused() -> [(&'static str, Value); 5] {
        [
            ("unknown", json!(1)),
            ("path", json!("/etc/hostname")),
            ("folder", json!("/etc")),
            ("scope", json!("everything")),
            ("nested", json!({ "path": "/etc/hostname" })),
        ]
    }

    /// The phone names an offer and its session and nothing more: a request that carries a path, a
    /// folder, a scope or any other member is refused when it is read.
    #[test]
    fn an_offer_begin_refuses_an_unknown_member_a_path_a_folder_a_scope_and_a_nested_member() {
        let begin = OfferBeginParams {
            environment_id: EnvironmentId::new(Uuid::from_bytes([1; 16])),
            session_id: SessionId::new(Uuid::from_bytes([2; 16])),
            offer_id: OfferId::new(Uuid::from_bytes([3; 16])),
        };
        let whole = serde_json::to_value(begin).expect("encodes");
        let read: OfferBeginParams =
            serde_json::from_value(whole.clone()).expect("the request as it is read");
        assert_eq!(read, begin);
        for (member, value) in members_that_are_refused() {
            let mut object = whole.clone();
            object
                .as_object_mut()
                .expect("an object")
                .insert(member.to_owned(), value);
            assert!(
                serde_json::from_value::<OfferBeginParams>(object).is_err(),
                "a begin that carries `{member}` is refused"
            );
        }
    }

    /// The daemon asks a worker about an offer by its identifier and its session and nothing more.
    #[test]
    fn an_offer_source_request_refuses_an_unknown_member_a_path_a_folder_a_scope_and_a_nested_member()
     {
        let request = OfferSourceRequest {
            request_id: RequestId::new(1),
            offer_id: OfferId::new(Uuid::from_bytes([3; 16])),
            session_id: SessionId::new(Uuid::from_bytes([2; 16])),
        };
        let whole = serde_json::to_value(request).expect("encodes");
        let read: OfferSourceRequest =
            serde_json::from_value(whole.clone()).expect("the request as it is read");
        assert_eq!(read, request);
        for (member, value) in members_that_are_refused() {
            let mut object = whole.clone();
            object
                .as_object_mut()
                .expect("an object")
                .insert(member.to_owned(), value);
            assert!(
                serde_json::from_value::<OfferSourceRequest>(object).is_err(),
                "a source request that carries `{member}` is refused"
            );
        }
    }

    /// Dots followed by a character that shows nothing read as the parent directory to a person,
    /// and become no name at all.
    #[test]
    fn two_dots_then_a_zero_width_space_become_the_fallback() {
        assert_eq!(cleaned("..\u{200B}"), OFFER_NAME_FALLBACK);
        assert_eq!(cleaned(".\u{200B}."), OFFER_NAME_FALLBACK);
    }

    /// The other characters that draw nothing are dropped with the zero-width space: two dots
    /// followed by one of them are no name, and inside a name they leave the rest of it.
    #[test]
    fn dots_then_a_filler_a_joiner_or_a_variation_selector_become_the_fallback() {
        for hidden in ['\u{034F}', '\u{115F}', '\u{3164}', '\u{FFA0}'] {
            assert_eq!(cleaned(&format!("..{hidden}")), OFFER_NAME_FALLBACK);
            assert_eq!(cleaned(&format!(".{hidden}.")), OFFER_NAME_FALLBACK);
            assert_eq!(cleaned(&format!("a{hidden}b.txt")), "ab.txt");
        }
        for selector in '\u{FE00}'..='\u{FE0F}' {
            assert_eq!(cleaned(&format!("..{selector}")), OFFER_NAME_FALLBACK);
            assert_eq!(cleaned(&format!("a{selector}b.txt")), "ab.txt");
        }
        // The characters next to the set stay.
        assert_eq!(cleaned("a\u{FE10}b"), "a\u{FE10}b");
        assert_eq!(cleaned("a\u{FDFC}b"), "a\u{FDFC}b");
    }

    #[test]
    fn default_ignorables_are_removed_before_device_and_length_checks() {
        for hidden in ['\u{1160}', '\u{2065}']
            .into_iter()
            .chain('\u{17B4}'..='\u{17B5}')
            .chain('\u{180B}'..='\u{180F}')
            .chain('\u{FFF0}'..='\u{FFF8}')
            .chain('\u{E0000}'..='\u{E0FFF}')
        {
            assert_eq!(
                cleaned(&format!("..{hidden}")),
                OFFER_NAME_FALLBACK,
                "{hidden:?}"
            );
            assert_eq!(
                cleaned(&format!("CO{hidden}N.txt")),
                "_CON.txt",
                "{hidden:?}"
            );
        }
        let stem = "a".repeat(OFFER_NAME_MAX_BYTES - "é.txt".len());
        assert_eq!(
            cleaned(&format!("{stem}\u{E0100}é.txt")),
            format!("{stem}é.txt")
        );
    }

    #[test]
    fn ordinary_letters_marks_and_neighbours_of_default_ignorables_survive() {
        let neighbours = "\u{0301}\u{034E}\u{0350}\u{115E}\u{1161}\u{17B3}\u{17B6}\u{180A}\u{1810}\
                          \u{2070}\u{3163}\u{3165}\u{FE10}\u{FFA1}\u{FFEF}\u{1BC9F}\u{1BCA4}\
                          \u{1D172}\u{1D17B}\u{DFFFF}\u{E1000}";
        for kept in neighbours.chars() {
            let name = format!("a{kept}b.txt");
            assert_eq!(cleaned(&name), name, "{kept:?}");
        }
    }

    #[test]
    fn a_source_answer_keeps_the_real_name_and_parent_path() {
        let name = "a\u{1160}b.txt";
        let parent = "/work\u{E0100}";
        assert_eq!(read_answer("name", json!(name)).expect("a name").name, name);
        assert_eq!(
            read_answer("parent_path", json!(parent))
                .expect("a path")
                .parent_path,
            parent
        );
    }

    #[test]
    fn direction_marks_and_a_nul_are_dropped_and_the_rest_of_the_name_stays() {
        assert_eq!(cleaned("report\u{202E}fdp.exe"), "reportfdp.exe");
        assert_eq!(cleaned("\u{200E}a\u{200F}.txt"), "a.txt");
        assert_eq!(cleaned("a\u{2066}b\u{2069}.txt"), "ab.txt");
        assert_eq!(cleaned_name(b"a\0b.txt"), "ab.txt");
        assert_eq!(cleaned("a\u{2028}b\u{2029}c\u{00A0}d.txt"), "abcd.txt");
    }

    #[test]
    fn a_plain_space_stays_inside_a_name() {
        assert_eq!(cleaned("my report.pdf"), "my report.pdf");
    }

    /// A worker's answer as it is written, then read with one member changed.
    fn read_answer(member: &str, value: Value) -> Result<OfferSourceAnswer, serde_json::Error> {
        let answer = OfferSourceAnswer {
            request_id: RequestId::new(1),
            question_id: QuestionId::new(Uuid::from_bytes([4; 16])),
            parent_path: "/home/owner/work".to_owned(),
            name: "report.pdf".to_owned(),
            device: U64::new(7),
            file_id: U64::new(9),
            byte_len: U64::new(10),
            modified_ms: Nullable::null(),
        };
        let mut object = serde_json::to_value(answer).expect("encodes");
        object[member] = value;
        serde_json::from_value(object)
    }

    /// The answer as a worker writes it is read back whole.
    #[test]
    fn an_offer_source_answer_within_its_bounds_is_read() {
        let read = read_answer("name", json!("report.pdf")).expect("read");
        assert_eq!(read.name, "report.pdf");
        assert_eq!(read.parent_path, "/home/owner/work");
    }

    #[test]
    fn the_item_and_source_decoders_limit_absolute_paths_to_4096_utf8_bytes() {
        use crate::question::ItemInput;

        let input = |path: &str| {
            serde_json::from_value::<ItemInput>(json!({ "form": "file", "path": path }))
        };
        let path = "/éx".repeat(1024);
        assert_eq!(path.len(), 4096);
        assert!(input(&path).is_ok());
        assert!(read_answer("parent_path", json!(path)).is_ok());

        let over = format!("{path}x");
        assert!(input(&over).is_err());
        assert!(read_answer("parent_path", json!(over)).is_err());
    }

    #[test]
    fn the_source_decoder_limits_one_file_name_to_255_utf8_bytes() {
        let name = "éx".repeat(85);
        assert_eq!(name.len(), 255);
        assert!(read_answer("name", json!(name)).is_ok());
        assert!(read_answer("name", json!(format!("{name}x"))).is_err());
    }

    /// A directory is an absolute path of at most the path bound and holds no NUL.
    #[test]
    fn an_offer_source_answer_refuses_a_directory_that_is_not_an_absolute_path_within_its_bound() {
        let at_limit = format!("/{}", "d".repeat(OFFER_PATH_MAX_BYTES - 1));
        assert_eq!(at_limit.len(), OFFER_PATH_MAX_BYTES);
        assert!(read_answer("parent_path", json!(at_limit)).is_ok());
        let over = format!("/{}", "d".repeat(OFFER_PATH_MAX_BYTES));
        assert!(read_answer("parent_path", json!(over)).is_err());
        for good in [
            "/",
            "C:\\Tasks\\files",
            "C:/Tasks/files",
            "\\\\server\\share",
        ] {
            assert!(read_answer("parent_path", json!(good)).is_ok(), "{good}");
        }
        for bad in [
            "", "work", "./work", "../work", "\\work", "C:work", "1:/work", "/a\0b",
        ] {
            assert!(read_answer("parent_path", json!(bad)).is_err(), "{bad:?}");
        }
    }

    /// A name is one component of at most the component bound: no separator, no NUL, no empty name
    /// and neither `.` nor `..`.
    #[test]
    fn an_offer_source_answer_refuses_a_name_that_is_not_one_component_within_its_bound() {
        let at_limit = "n".repeat(OFFER_COMPONENT_MAX_BYTES);
        assert!(read_answer("name", json!(at_limit)).is_ok());
        let over = "n".repeat(OFFER_COMPONENT_MAX_BYTES + 1);
        assert!(read_answer("name", json!(over)).is_err());
        for bad in ["", ".", "..", "a/b", "a\\b", "/", "a\0b"] {
            assert!(read_answer("name", json!(bad)).is_err(), "{bad:?}");
        }
        assert!(read_answer("name", json!("..a")).is_ok());
    }

    /// A size is at most the offer's cap, and the cap itself is read.
    #[test]
    fn an_offer_source_answer_refuses_a_size_above_the_offer_cap() {
        assert!(read_answer("byte_len", json!(OFFER_MAX_BYTES.to_string())).is_ok());
        assert!(read_answer("byte_len", json!((OFFER_MAX_BYTES + 1).to_string())).is_err());
        assert!(read_answer("byte_len", json!(u64::MAX.to_string())).is_err());
        assert!(read_answer("byte_len", json!("0")).is_ok());
    }

    /// A refusal is a fixed sentence and repeats no part of the path or the name.
    #[test]
    fn a_refused_offer_source_answer_repeats_no_part_of_its_path_or_name() {
        let error = read_answer("parent_path", json!("hush-3c9e/relative")).expect_err("refused");
        assert!(!error.to_string().contains("hush"), "{error}");
        let error = read_answer("name", json!("hush-3c9e/a")).expect_err("refused");
        assert!(!error.to_string().contains("hush"), "{error}");
    }

    #[test]
    fn a_slash_a_backslash_a_colon_and_the_refused_marks_become_an_underscore() {
        assert_eq!(cleaned("a/b\\c:d.txt"), "a_b_c_d.txt");
        assert_eq!(cleaned("a<b>c\"d|e?f*g"), "a_b_c_d_e_f_g");
        assert_eq!(cleaned("../../etc/passwd"), ".._.._etc_passwd");
    }

    #[test]
    fn a_device_stem_gets_an_underscore_before_it() {
        assert_eq!(cleaned("aux.c"), "_aux.c");
        assert_eq!(cleaned("COM1"), "_COM1");
        assert_eq!(cleaned("nul .txt"), "_nul .txt");
        assert_eq!(cleaned("com\u{00B9}.txt"), "_com\u{00B9}.txt");
        assert_eq!(cleaned("auxiliary.c"), "auxiliary.c");
    }

    /// The two console devices of Windows are devices in any letter case and with any extension,
    /// and a longer name that only starts with one is a file.
    #[test]
    fn the_console_device_names_get_an_underscore_before_them() {
        assert_eq!(cleaned("CONIN$"), "_CONIN$");
        assert_eq!(cleaned("conout$"), "_conout$");
        assert_eq!(cleaned("CoNiN$.txt"), "_CoNiN$.txt");
        assert_eq!(cleaned("CONOUT$.tar.gz"), "_CONOUT$.tar.gz");
        assert_eq!(cleaned("conin$ .txt"), "_conin$ .txt");
        assert_eq!(cleaned("CONIN$1.txt"), "CONIN$1.txt");
        assert_eq!(cleaned("conin"), "conin");
        assert_eq!(cleaned("my CONIN$.txt"), "my CONIN$.txt");
    }

    #[test]
    fn the_destination_refuses_console_stems_and_accepts_the_cleaned_names() {
        for raw in ["CoNiN$.txt", "CONOUT$.tar.gz"] {
            assert!(!super::destination_accepts(raw), "{raw}");
            assert!(super::check_offered_name(raw).is_err(), "{raw}");
            let repaired = cleaned(raw);
            assert_eq!(repaired, format!("_{raw}"));
            assert!(super::destination_accepts(&repaired));
            assert_eq!(super::check_offered_name(&repaired), Ok(()));
        }
        for plain in ["CONIN$1.txt", "MYCONOUT$.txt"] {
            assert!(super::destination_accepts(plain), "{plain}");
            assert_eq!(super::check_offered_name(plain), Ok(()));
        }
    }

    #[test]
    fn a_trailing_dot_or_space_is_removed_and_a_name_of_nothing_else_is_the_fallback() {
        assert_eq!(cleaned("report. "), "report");
        assert_eq!(cleaned("name.txt. ."), "name.txt");
        assert_eq!(cleaned("..."), OFFER_NAME_FALLBACK);
        assert_eq!(cleaned("   "), OFFER_NAME_FALLBACK);
        assert_eq!(cleaned("."), OFFER_NAME_FALLBACK);
        assert_eq!(cleaned(".."), OFFER_NAME_FALLBACK);
        assert_eq!(cleaned(""), OFFER_NAME_FALLBACK);
        assert_eq!(cleaned_name(b""), OFFER_NAME_FALLBACK);
    }

    #[test]
    fn a_leading_dot_is_a_name_and_not_an_extension() {
        assert_eq!(cleaned(".bashrc"), ".bashrc");
        let long = format!(".{}", "a".repeat(OFFER_NAME_MAX_BYTES + 10));
        assert_eq!(cleaned(&long).len(), OFFER_NAME_MAX_BYTES);
    }

    #[test]
    fn a_name_cut_at_the_bound_keeps_an_extension_of_sixteen_bytes() {
        let kept = format!(".{}", "e".repeat(OFFER_EXTENSION_MAX_BYTES - 1));
        assert_eq!(kept.len(), OFFER_EXTENSION_MAX_BYTES);
        let cleaned_long = cleaned(&format!("{}{kept}", "a".repeat(200)));
        assert_eq!(cleaned_long.len(), OFFER_NAME_MAX_BYTES);
        assert!(cleaned_long.ends_with(&kept));
    }

    #[test]
    fn an_extension_of_seventeen_bytes_is_cut_with_the_rest_of_the_name() {
        let past = format!(".{}", "e".repeat(OFFER_EXTENSION_MAX_BYTES));
        assert_eq!(past.len(), OFFER_EXTENSION_MAX_BYTES + 1);
        let cleaned_long = cleaned(&format!("{}{past}", "a".repeat(200)));
        assert_eq!(cleaned_long, "a".repeat(OFFER_NAME_MAX_BYTES));
    }

    #[test]
    fn a_cut_never_falls_inside_a_character() {
        // 119 bytes of ASCII, then a two-byte character: 121 bytes, and the bound falls inside it.
        let name = format!("{}\u{00E9}", "a".repeat(OFFER_NAME_MAX_BYTES - 1));
        assert_eq!(name.len(), OFFER_NAME_MAX_BYTES + 1);
        assert_eq!(cleaned(&name), "a".repeat(OFFER_NAME_MAX_BYTES - 1));
        // The same inside a name whose extension is kept.
        let name = format!("{}\u{00E9}.txt", "a".repeat(OFFER_NAME_MAX_BYTES - 4));
        let cut = cleaned(&name);
        assert!(cut.len() <= OFFER_NAME_MAX_BYTES);
        assert!(cut.ends_with(".txt"));
    }

    #[test]
    fn a_cut_that_leaves_a_trailing_dot_or_space_loses_it() {
        let name = format!("{} {}", "a".repeat(OFFER_NAME_MAX_BYTES - 1), "b".repeat(5));
        assert_eq!(cleaned(&name), "a".repeat(OFFER_NAME_MAX_BYTES - 1));
    }

    #[test]
    fn a_cut_that_leaves_a_device_stem_is_the_fallback() {
        // The cut keeps `con` and its spaces and drops `abc`: a device's name, which the check on
        // the whole name did not see.
        let kept_extension = format!("con{}abc.txt", " ".repeat(118));
        assert_eq!(kept_extension.len(), OFFER_NAME_MAX_BYTES + 8);
        assert_eq!(cleaned(&kept_extension), OFFER_NAME_FALLBACK);
        // The cut keeps `aux` and its spaces and drops `x`; the trim then leaves `aux`.
        let trimmed = format!("aux{}x", " ".repeat(117));
        assert_eq!(trimmed.len(), OFFER_NAME_MAX_BYTES + 1);
        assert_eq!(cleaned(&trimmed), OFFER_NAME_FALLBACK);
    }

    #[test]
    fn bytes_that_are_not_text_are_replaced_and_the_name_is_still_one_name() {
        let name = cleaned_name(b"caf\xE9.txt");
        assert_eq!(name, "caf\u{FFFD}.txt");
    }
}
