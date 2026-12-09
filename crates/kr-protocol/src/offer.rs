//! A file offered to the owner's phone: the figures, the two device methods, the three calls
//! between the control daemon and a worker, and the name a phone is shown.
//!
//! A program in a session offers one file of this computer with `kr open <file>`. The worker holds
//! the offer as a quiet item ([`crate::question::QuietItem::File`]); the owner's phone begins it
//! with `offer.begin`, takes its chunks on a stream of its own, and ends it with
//! `offer.acknowledge`. Nothing else of the computer's files is reachable from a phone this way.
//!
//! The daemon asks the worker three things about an offer, each on a connection of its own
//! ([`crate::local::ControllerConnectionRole::Offer`]): where the file is
//! ([`OfferSourceRequest`]), whether the offer is still open ([`OfferConfirmRequest`]) and that it
//! is over ([`OfferCloseRequest`]). No answer, error, log line or record holds a path.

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

/// How long `kr open` waits for the worker to raise the item.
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
/// a retained result; `Debug` prints none of it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferSourceAnswer {
    /// The request this answers.
    pub request_id: RequestId,
    /// The question the offer's item is.
    pub question_id: QuestionId,
    /// The directory that holds the file, as an absolute path.
    pub parent_path: String,
    /// The file's own name in that directory.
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

/// Windows device names, which name a device rather than a file whatever directory they appear in.
const DEVICE_STEMS: &[&str] = &[
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Characters the destination refuses in a name, and the two separators and the colon.
const REFUSED_MARKS: &[char] = &['/', '\\', ':', '<', '>', '"', '|', '?', '*'];

/// The longest component the destination accepts, in bytes.
const DESTINATION_COMPONENT_MAX_BYTES: usize = 255;

/// Returns the name a phone is shown, and saves a file under, for the file a program offered.
///
/// The raw name is decoded as text, with each byte that is not text replaced. Control, format,
/// line and paragraph separator characters, and every space that is not the plain space, are
/// dropped. A slash, a backslash, a colon and the marks the destination refuses (`<`, `>`, `"`,
/// `|`, `?`, `*`) become an underscore. A trailing dot or space is removed, and a device stem
/// (`aux`, `com1`, as Windows reads them, up to the first dot) gets an underscore before it. A
/// name cut to [`OFFER_NAME_MAX_BYTES`] bytes at a character boundary keeps an extension of at
/// most [`OFFER_EXTENSION_MAX_BYTES`] bytes. A name that is empty, only dots or only spaces, or
/// that still would not pass the destination's own name test, is [`OFFER_NAME_FALLBACK`].
///
/// This function opens nothing, and no source is ever opened by the name it returns: the name is
/// for the eye and for a new file, never for finding the old one.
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
    if name.is_empty() || !destination_accepts(name) {
        OFFER_NAME_FALLBACK.to_owned()
    } else {
        name.to_owned()
    }
}

/// Whether the name is made without this character.
fn dropped(character: char) -> bool {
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
        && name.len() <= DESTINATION_COMPONENT_MAX_BYTES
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
        OFFER_EXTENSION_MAX_BYTES, OFFER_NAME_FALLBACK, OFFER_NAME_MAX_BYTES, OfferBeginParams,
        OfferSourceRequest, cleaned_name,
    };
    use crate::ids::{EnvironmentId, OfferId, RequestId, SessionId};
    use crate::scalars::Uuid;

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
    fn bytes_that_are_not_text_are_replaced_and_the_name_is_still_one_name() {
        let name = cleaned_name(b"caf\xE9.txt");
        assert_eq!(name, "caf\u{FFFD}.txt");
    }
}
