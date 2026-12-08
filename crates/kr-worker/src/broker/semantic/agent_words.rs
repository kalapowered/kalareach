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
use crate::broker::gateway::member_at;

/// The kind an agent's own words are recorded under.
const MESSAGE_KIND: &str = "message";

/// The most bytes of a connector's own identity for a message that a value keeps.
pub const MAX_UPSTREAM_MESSAGE_BYTES: usize = 256;

/// Where in a frame of a qualified connector an agent's words are.
///
/// Each place is read from the root of the frame, as the places of a table's other routes are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WordsPlaces {
    /// Where the frame names the conversation the words belong to.
    pub conversation: FieldPath,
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
    /// The frame names no identity for the message, or one that is too long or is not text or a
    /// whole number.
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
/// The text, the message's identity, the conversation, the instance and the binding revision it
/// was read under are the frame's own and this module's alone to set. It carries no `Default`,
/// `Deserialize` or `From`, and its `Debug` leaves the text out.
pub struct AgentWords {
    upstream_message: String,
    instance: ApplicationInstanceId,
    conversation: AgentThreadId,
    binding_revision: AgentBindingRevision,
    text: String,
}

impl AgentWords {
    /// Reads an agent's words out of one frame of a qualified connector.
    ///
    /// `instance` and `binding_revision` are the instance the frame arrived on and the revision
    /// in force when it did.
    ///
    /// # Errors
    ///
    /// Returns [`NotWords`] naming what the frame lacks at the place the table gives.
    pub fn decode(
        places: &WordsPlaces,
        frame: &serde_json::Value,
        instance: ApplicationInstanceId,
        binding_revision: AgentBindingRevision,
    ) -> Result<Self, NotWords> {
        let conversation = member_at(frame, &places.conversation)
            .and_then(serde_json::Value::as_str)
            .and_then(|named| AgentThreadId::new(named).ok())
            .ok_or(NotWords::Conversation)?;
        let upstream_message = match member_at(frame, &places.message) {
            Some(serde_json::Value::String(named)) => Some(named.clone()),
            Some(serde_json::Value::Number(number)) if number.is_u64() || number.is_i64() => {
                Some(number.to_string())
            }
            _ => None,
        }
        .filter(|named| !named.is_empty() && named.len() <= MAX_UPSTREAM_MESSAGE_BYTES)
        .ok_or(NotWords::Message)?;
        let text = member_at(frame, &places.text)
            .and_then(serde_json::Value::as_str)
            .ok_or(NotWords::Text)?
            .to_owned();
        Ok(Self {
            upstream_message,
            instance,
            conversation,
            binding_revision,
            text,
        })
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
        self.push(MESSAGE_KIND, words.text, at, under)
            .map_err(|Exhausted| WordsRefused::Exhausted)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kr_plugin_sdk::connector::FieldSegment;
    use kr_protocol::ids::AgentTurnId;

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
            conversation: path(&["params", "threadId"]),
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
        AgentWords::decode(&places(), &frame(text), instance, revision(1)).expect("words")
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
            AgentWords::decode(&places(), frame, held, revision(1)).map(|_| ())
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
            Ok(()),
            "a connector may number its messages"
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
