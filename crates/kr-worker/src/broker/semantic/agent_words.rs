//! An agent's own words, and the one writer that puts them into an instance's history.
//!
//! An entry of the kind `message` says that an agent said something. Nothing but the agent's
//! connector may say that, so the kind is not on the closed list of kinds that the hooks and the
//! broker's own notes write ([`super::HistoryKind`]), and the log's ordinary doors cannot name it.
//! It is written here and nowhere else:
//!
//! * [`AgentWords::decode`] is the one decoder. It reads a frame of a qualified connector at the
//!   places the connector's table gives ([`WordsPlaces`]), and takes the message's identity, the
//!   conversation it names and the text from that frame itself. Every member of [`AgentWords`] is
//!   private to this module, there is no conversion into it from a store, a wire entry or a
//!   default, and nothing behind a feature makes one, so a value of the type is the proof that the
//!   words came out of a frame at those places.
//! * [`SemanticLog::append_agent_words`] is the one writer. The text is the item's own: no caller
//!   passes a text beside a proof. It writes only where the instance, the conversation and the
//!   binding revision of the item are those the instance holds, and it honours privacy mode as
//!   every entry does.
//!
//! The words are kept as any entry is: bounded in bytes, cleared with the log, and never longer
//! lived than the instance.

use kr_plugin_sdk::connector::FieldPath;
use kr_protocol::ids::{AgentBindingRevision, AgentThreadId, ApplicationInstanceId, StreamCursor};
use kr_protocol::scalars::TimestampMs;

use super::{Exhausted, ObservedUnder, SemanticLog};
use crate::broker::PackageIdentity;
use crate::broker::gateway::member_at;

/// The kind an agent's own words are recorded under.
const MESSAGE_KIND: &str = "message";

/// The most bytes of a connector's own identity for a message that a value keeps.
pub const MAX_UPSTREAM_MESSAGE_BYTES: usize = 256;

/// The most entries of the kind `message` that one instance's log keeps.
///
/// Past this, or past [`MAX_MESSAGE_BYTES`], the oldest entries of the log go, whatever their
/// kind, and a reader that asked for one of them is told there is a gap.
pub const MAX_MESSAGE_ENTRIES: usize = 1_024;

/// The most bytes of text, over every entry of the kind `message`, that one instance's log keeps.
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// Where in a frame of a qualified connector an agent's words are.
///
/// Each place is read from the root of the frame, as the places of a table's other routes are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WordsPlaces {
    /// Where the frame names the thread the words belong to.
    pub thread: FieldPath,
    /// Where the frame names the connector's own identity for the message.
    pub message: FieldPath,
    /// Where the frame holds the words.
    pub text: FieldPath,
}

/// Why a frame is not an agent's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NotWords {
    /// The frame names no conversation at the place the table gives.
    #[error("the frame names no conversation where the table says it does")]
    Conversation,
    /// The frame names no identity for the message, or one that is too long or is not a non-empty
    /// string.
    #[error("the frame names no usable identity for the message")]
    Message,
    /// The frame holds no text where the table says it does.
    #[error("the frame holds no text where the table says it does")]
    Text,
}

/// Why the log refused an agent's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WordsRefused {
    /// The words are another instance's.
    #[error("the words are another instance's")]
    OtherInstance,
    /// The words belong to a conversation that is not the one the instance has selected.
    #[error("the words belong to another conversation")]
    OtherConversation,
    /// The words were read under another binding revision than the one in force.
    #[error("the words were read under another binding revision")]
    OtherRevision,
    /// The log has given its last entry number.
    #[error("the history has given every entry number it has")]
    Exhausted,
}

/// An agent's own words, as one qualified connector's frame gave them.
///
/// The text, the message's identity (the instance, the thread and the connector's own identifier
/// for the message), the binding revision it was read under, and the publisher and the digest of
/// the package whose table named the places, are the frame's and the connection's own and this
/// module's alone to set. The package is kept so that words from a release that is later revoked
/// can be found. It carries no `Default`, `Deserialize` or `From`, and its `Debug` leaves the text
/// out.
pub struct AgentWords {
    upstream_message: String,
    instance: ApplicationInstanceId,
    conversation: AgentThreadId,
    binding_revision: AgentBindingRevision,
    package: PackageIdentity,
    text: String,
}

impl AgentWords {
    /// Reads an agent's words out of one frame of a qualified connector.
    ///
    /// `instance`, `binding_revision` and `package` are the instance the frame arrived on, the
    /// revision in force when it did, and the package whose connection carried it.
    ///
    /// Each place must hold a non-empty string, and the message's identity at most
    /// [`MAX_UPSTREAM_MESSAGE_BYTES`] bytes.
    ///
    /// # Errors
    ///
    /// Returns [`NotWords`] naming what the frame lacks at the place the table gives.
    pub fn decode(
        places: &WordsPlaces,
        frame: &serde_json::Value,
        instance: ApplicationInstanceId,
        binding_revision: AgentBindingRevision,
        package: &PackageIdentity,
    ) -> Result<Self, NotWords> {
        let named = |place: &FieldPath| {
            member_at(frame, place)
                .and_then(serde_json::Value::as_str)
                .filter(|text| !text.is_empty())
        };
        let conversation = named(&places.thread)
            .and_then(|named| AgentThreadId::new(named).ok())
            .ok_or(NotWords::Conversation)?;
        let upstream_message = named(&places.message)
            .filter(|named| named.len() <= MAX_UPSTREAM_MESSAGE_BYTES)
            .ok_or(NotWords::Message)?
            .to_owned();
        let text = named(&places.text).ok_or(NotWords::Text)?.to_owned();
        Ok(Self {
            upstream_message,
            instance,
            conversation,
            binding_revision,
            package: package.clone(),
            text,
        })
    }

    /// The publisher and the digest of the package whose table named the places the words were
    /// read at.
    #[must_use]
    pub const fn package(&self) -> &PackageIdentity {
        &self.package
    }

    /// The connector's own identity for the message.
    #[must_use]
    pub fn upstream_message(&self) -> &str {
        &self.upstream_message
    }

    /// The instance the words arrived on.
    #[must_use]
    pub const fn instance(&self) -> ApplicationInstanceId {
        self.instance
    }

    /// The conversation the words belong to.
    #[must_use]
    pub const fn conversation(&self) -> &AgentThreadId {
        &self.conversation
    }

    /// The binding revision the words were read under.
    #[must_use]
    pub const fn binding_revision(&self) -> AgentBindingRevision {
        self.binding_revision
    }
}

impl std::fmt::Debug for AgentWords {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgentWords")
            .field("upstream_message", &self.upstream_message)
            .field("instance", &self.instance)
            .field("conversation", &self.conversation)
            .field("binding_revision", &self.binding_revision)
            .field("package", &self.package)
            .finish_non_exhaustive()
    }
}

impl SemanticLog {
    /// Appends an agent's own words as an entry of the kind `message`, made under `under`, and
    /// returns its cursor.
    ///
    /// `instance`, `conversation` and the revision in `under` are what the instance holds now. The
    /// words are written only when they are the item's own: its instance, its conversation and the
    /// binding revision it was read under. A log in privacy mode takes the entry number and keeps
    /// nothing, as for any entry.
    ///
    /// # Errors
    ///
    /// Returns [`WordsRefused`] when the words are not this instance's, this conversation's or this
    /// revision's, or when the log has given its last entry number; nothing is recorded then.
    pub fn append_agent_words(
        &mut self,
        words: AgentWords,
        instance: ApplicationInstanceId,
        conversation: Option<&AgentThreadId>,
        at: TimestampMs,
        under: ObservedUnder,
    ) -> Result<StreamCursor, WordsRefused> {
        if words.instance != instance {
            return Err(WordsRefused::OtherInstance);
        }
        if conversation != Some(&words.conversation) {
            return Err(WordsRefused::OtherConversation);
        }
        if words.binding_revision != under.binding_revision {
            return Err(WordsRefused::OtherRevision);
        }
        let cursor = self
            .push(MESSAGE_KIND, words.text, at, under)
            .map_err(|Exhausted| WordsRefused::Exhausted)?;
        self.keep_to_the_message_budget();
        Ok(cursor)
    }

    /// Drops the oldest entries of the log, whatever their kind, until the words it holds are
    /// within their budget, as an eviction past the log's own bound does: the earliest cursor the
    /// log still holds moves on, so a reader that asked for an entry that went is told of a gap.
    fn keep_to_the_message_budget(&mut self) {
        let (mut count, mut bytes) = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.kind == MESSAGE_KIND)
            .fold((0_usize, 0_usize), |(count, bytes), (_, entry)| {
                (count + 1, bytes + entry.text.len())
            });
        while count > MAX_MESSAGE_ENTRIES || bytes > MAX_MESSAGE_BYTES {
            let Some((evicted, entry)) = self.entries.pop_front() else {
                break;
            };
            if entry.kind == MESSAGE_KIND {
                count -= 1;
                bytes -= entry.text.len();
            }
            self.first_retained = StreamCursor::new(evicted.get().saturating_add(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kr_plugin_sdk::connector::FieldSegment;
    use kr_protocol::ids::{AgentTurnId, PluginId, PublisherId};
    use kr_protocol::scalars::Digest256;

    use super::*;
    use crate::broker::observation::ObservationLane;
    use crate::broker::semantic::{HistoryKind, MAX_ENTRY_TEXT_BYTES};

    fn path(names: &[&str]) -> FieldPath {
        FieldPath {
            segments: names
                .iter()
                .map(|name| FieldSegment::Member {
                    name: (*name).to_owned(),
                })
                .collect(),
        }
    }

    fn places() -> WordsPlaces {
        WordsPlaces {
            thread: path(&["params", "threadId"]),
            message: path(&["params", "itemId"]),
            text: path(&["params", "text"]),
        }
    }

    fn frame(text: &str) -> serde_json::Value {
        serde_json::json!({
            "method": "item/agentMessage/delta",
            "params": { "threadId": "t-1", "itemId": "m-1", "text": text },
        })
    }

    fn instance() -> ApplicationInstanceId {
        ApplicationInstanceId::new(kr_ipc::new_uuid())
    }

    fn revision(number: u64) -> AgentBindingRevision {
        AgentBindingRevision::new(number)
    }

    fn under(number: u64) -> ObservedUnder {
        ObservedUnder {
            binding_revision: revision(number),
            turn_id: Some(AgentTurnId::new("turn-1").expect("a turn")),
        }
    }

    fn thread() -> AgentThreadId {
        AgentThreadId::new("t-1").expect("a thread")
    }

    fn log() -> (SemanticLog, Arc<ObservationLane>) {
        let lane = Arc::new(ObservationLane::new());
        (SemanticLog::new(Arc::clone(&lane)), lane)
    }

    /// The words of the frame above, as the one decoder reads them.
    fn words(instance: ApplicationInstanceId, text: &str) -> AgentWords {
        AgentWords::decode(&places(), &frame(text), instance, revision(1), &package())
            .expect("words")
    }

    fn package() -> PackageIdentity {
        PackageIdentity {
            plugin_id: PluginId::new("kalareach.codex").expect("valid"),
            publisher_id: PublisherId::new("kalareach").expect("valid"),
            package_digest: Digest256::from_bytes([5; 32]),
        }
    }

    #[test]
    fn the_text_of_the_entry_is_the_text_of_the_frame() {
        let (mut log, _) = log();
        let held = instance();
        let cursor = log
            .append_agent_words(
                words(held, "I have read the file."),
                held,
                Some(&thread()),
                TimestampMs::new(7),
                under(1),
            )
            .expect("written");
        let (kept, entry) = log.entries.back().expect("an entry");
        assert_eq!(*kept, cursor);
        assert_eq!(entry.kind, "message");
        assert_eq!(entry.text, "I have read the file.");
        assert_eq!(entry.binding_revision, revision(1));
        assert_eq!(entry.observed_at, TimestampMs::new(7));
    }

    #[test]
    fn words_are_written_only_for_the_instance_the_conversation_and_the_revision_they_were_read_under()
     {
        let (mut log, _) = log();
        let held = instance();
        let write = |log: &mut SemanticLog,
                     words: AgentWords,
                     instance: ApplicationInstanceId,
                     conversation: Option<&AgentThreadId>,
                     number: u64| {
            log.append_agent_words(
                words,
                instance,
                conversation,
                TimestampMs::new(1),
                under(number),
            )
        };
        assert_eq!(
            write(&mut log, words(held, "a"), instance(), Some(&thread()), 1),
            Err(WordsRefused::OtherInstance)
        );
        let other = AgentThreadId::new("t-2").expect("a thread");
        assert_eq!(
            write(&mut log, words(held, "b"), held, Some(&other), 1),
            Err(WordsRefused::OtherConversation)
        );
        assert_eq!(
            write(&mut log, words(held, "c"), held, None, 1),
            Err(WordsRefused::OtherConversation)
        );
        assert_eq!(
            write(&mut log, words(held, "d"), held, Some(&thread()), 2),
            Err(WordsRefused::OtherRevision)
        );
        assert!(log.entries.is_empty(), "a refused item records nothing");
        assert_eq!(
            log.next_cursor(),
            StreamCursor::new(1),
            "a refused item takes no entry number"
        );
    }

    #[test]
    fn a_frame_that_lacks_a_place_is_not_words() {
        let held = instance();
        let decode = |frame: &serde_json::Value| {
            AgentWords::decode(&places(), frame, held, revision(1), &package()).map(|_| ())
        };
        assert_eq!(
            decode(&serde_json::json!({ "params": { "itemId": "m", "text": "x" } })),
            Err(NotWords::Conversation)
        );
        assert_eq!(
            decode(&serde_json::json!({ "params": { "threadId": "t", "text": "x" } })),
            Err(NotWords::Message)
        );
        assert_eq!(
            decode(
                &serde_json::json!({ "params": { "threadId": "t", "itemId": "", "text": "x" } })
            ),
            Err(NotWords::Message)
        );
        let long = "m".repeat(MAX_UPSTREAM_MESSAGE_BYTES + 1);
        assert_eq!(
            decode(
                &serde_json::json!({ "params": { "threadId": "t", "itemId": long, "text": "x" } })
            ),
            Err(NotWords::Message)
        );
        assert_eq!(
            decode(&serde_json::json!({ "params": { "threadId": "t", "itemId": "m", "text": 7 } })),
            Err(NotWords::Text)
        );
        assert_eq!(
            decode(
                &serde_json::json!({ "params": { "threadId": "t", "itemId": 12, "text": "x" } })
            ),
            Err(NotWords::Message),
            "a number is not an identity: a place holds a non-empty string"
        );
        assert_eq!(
            decode(
                &serde_json::json!({ "params": { "threadId": "t", "itemId": "m", "text": "" } })
            ),
            Err(NotWords::Text)
        );
        assert_eq!(
            decode(
                &serde_json::json!({ "params": { "threadId": "", "itemId": "m", "text": "x" } })
            ),
            Err(NotWords::Conversation)
        );
        assert_eq!(
            decode(
                &serde_json::json!({ "params": { "threadId": "t", "itemId": "m", "text": "x" } })
            ),
            Ok(())
        );
    }

    #[test]
    fn words_are_bounded_as_every_entry_is() {
        let (mut log, _) = log();
        let held = instance();
        let text = "w".repeat(MAX_ENTRY_TEXT_BYTES + 10);
        log.append_agent_words(
            words(held, &text),
            held,
            Some(&thread()),
            TimestampMs::new(1),
            under(1),
        )
        .expect("written");
        let (_, entry) = log.entries.back().expect("an entry");
        assert_eq!(entry.text.len(), MAX_ENTRY_TEXT_BYTES);
        assert_eq!(entry.omitted_text_bytes.get(), 10);
    }

    #[test]
    fn the_oldest_words_go_past_the_count_budget_and_the_log_says_where_it_begins() {
        let (mut log, _) = log();
        let held = instance();
        let mut first = None;
        for _ in 0..=MAX_MESSAGE_ENTRIES {
            let cursor = log
                .append_agent_words(
                    words(held, "w"),
                    held,
                    Some(&thread()),
                    TimestampMs::new(1),
                    under(1),
                )
                .expect("written");
            first.get_or_insert(cursor);
        }
        let first = first.expect("a first cursor");
        assert_eq!(log.entries.len(), MAX_MESSAGE_ENTRIES);
        assert_eq!(
            log.entries.front().expect("an entry").0.get(),
            first.get() + 1
        );
        assert_eq!(log.first_retained.get(), first.get() + 1);
    }

    #[test]
    fn the_oldest_words_go_past_the_byte_budget_too() {
        let (mut log, _) = log();
        let held = instance();
        let text = "w".repeat(MAX_ENTRY_TEXT_BYTES);
        let fits = MAX_MESSAGE_BYTES / MAX_ENTRY_TEXT_BYTES;
        let mut first = None;
        for _ in 0..=fits {
            let cursor = log
                .append_agent_words(
                    words(held, &text),
                    held,
                    Some(&thread()),
                    TimestampMs::new(1),
                    under(1),
                )
                .expect("written");
            first.get_or_insert(cursor);
        }
        let first = first.expect("a first cursor");
        assert_eq!(log.entries.len(), fits);
        assert_eq!(log.first_retained.get(), first.get() + 1);
    }

    #[test]
    fn words_keep_the_package_they_were_read_under() {
        let held = instance();
        let kept = words(held, "said");
        assert_eq!(kept.package(), &package());
        assert_eq!(kept.upstream_message(), "m-1");
        assert_eq!(kept.instance(), held);
        assert_eq!(kept.conversation(), &thread());
        assert_eq!(kept.binding_revision(), revision(1));
    }

    #[test]
    fn privacy_mode_keeps_no_words_and_enabling_it_removes_what_was_kept() {
        let (mut log, lane) = log();
        let held = instance();
        let write = |log: &mut SemanticLog| {
            log.append_agent_words(
                words(held, "said"),
                held,
                Some(&thread()),
                TimestampMs::new(1),
                under(1),
            )
        };
        write(&mut log).expect("written");
        assert_eq!(log.entries.len(), 1);
        lane.set_private(true);
        let spent = write(&mut log).expect("takes its number");
        assert!(
            log.entries.is_empty(),
            "privacy mode clears and keeps nothing"
        );
        assert_eq!(spent, StreamCursor::new(2));
        lane.set_private(false);
        write(&mut log).expect("written");
        assert_eq!(log.entries.len(), 1);
        assert_eq!(
            log.discard().entries,
            1,
            "the log's own discard clears them"
        );
    }

    #[test]
    fn the_debug_of_words_leaves_the_text_out() {
        let held = instance();
        let shown = format!("{:?}", words(held, "a private sentence"));
        assert!(!shown.contains("a private sentence"), "{shown}");
        assert!(shown.contains("m-1"), "{shown}");
    }

    #[test]
    fn no_kind_of_the_closed_list_says_message() {
        // The match has no wildcard, so a kind added to the list stops this case compiling until
        // it is named here.
        let names = |kind: HistoryKind| match kind {
            HistoryKind::ThreadStarted
            | HistoryKind::ThreadContinued
            | HistoryKind::ThreadEnded
            | HistoryKind::ToolFinished
            | HistoryKind::ToolFailed
            | HistoryKind::Notification
            | HistoryKind::TurnEnded
            | HistoryKind::TurnStarted
            | HistoryKind::TurnDropped => kind.as_str(),
        };
        for kind in [
            HistoryKind::ThreadStarted,
            HistoryKind::ThreadContinued,
            HistoryKind::ThreadEnded,
            HistoryKind::ToolFinished,
            HistoryKind::ToolFailed,
            HistoryKind::Notification,
            HistoryKind::TurnEnded,
            HistoryKind::TurnStarted,
            HistoryKind::TurnDropped,
        ] {
            assert_ne!(names(kind), MESSAGE_KIND, "{kind:?}");
        }
    }
}
