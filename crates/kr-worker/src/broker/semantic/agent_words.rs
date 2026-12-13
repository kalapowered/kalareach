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
//! Each takes a `WordsEntry`, which only the router of a qualified connector's stream makes
//! (`crate::broker::words`), so a call from any other module of the broker does not compile.
//!
//! The words are kept as any entry is: bounded in bytes, cleared with the log, and never longer
//! lived than the instance.

use kr_plugin_sdk::connector::FieldPath;
use kr_protocol::ids::{AgentBindingRevision, AgentThreadId, ApplicationInstanceId, StreamCursor};
use kr_protocol::scalars::TimestampMs;

use super::{Exhausted, ObservedUnder, Retention, SemanticLog};
use crate::broker::PackageIdentity;
use crate::broker::gateway::member_at;
use crate::broker::observation::PrivacyMark;
use crate::broker::words::WordsEntry;

/// The kind an agent's own words are recorded under.
const MESSAGE_KIND: &str = kr_protocol::agent::AGENT_WORDS_KIND;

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
    /// No turn is known for the words: the instance runs none, or the one it runs was not seen to
    /// start where its privacy mark was taken.
    #[error("the words belong to no turn that is known")]
    NoKnownTurn,
    /// The log already holds words of this identity: the instance, the conversation and the
    /// connector's identifier for the message.
    #[error("the log already holds words of this identity")]
    Repeated,
    /// Privacy mode was turned on or off between the start of the turn the words belong to and
    /// now, so they are not what privacy mode lets the worker keep. They take their number, as an
    /// entry a hook reported across such a change does, and nothing is kept.
    #[error("privacy mode changed after the turn of the words began")]
    PrivacyChanged,
    /// The log has given its last entry number.
    #[error("the history has given every entry number it has")]
    Exhausted,
}

/// An agent's own words, as one qualified connector's frame gave them.
///
/// The text, the message's identity (the instance, the thread and the connector's own identifier
/// for the message), the binding revision it was read under, and the publisher and the digest of
/// the package whose table named the places, are the frame's and the connection's own and this
/// module's alone to set. The package goes with the entry the words become, in memory only, so
/// that words from a release that is later revoked can be found. It carries no `Default`,
/// `Deserialize` or `From`, and its `Debug` leaves the text out.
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
    /// `entry` is what only the router of a qualified connector's stream makes, so that no other
    /// call compiles. `instance`, `binding_revision` and `package` are the instance the frame
    /// arrived on, the revision in force when it did, and the package whose connection carried it.
    ///
    /// Each place must hold a non-empty string, and the message's identity at most
    /// `MAX_UPSTREAM_MESSAGE_BYTES` bytes.
    ///
    /// # Errors
    ///
    /// Returns [`NotWords`] naming what the frame lacks at the place the table gives.
    pub(in crate::broker) fn decode(
        _entry: &WordsEntry,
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
    #[cfg(test)]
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
    #[cfg(test)]
    #[must_use]
    pub const fn conversation(&self) -> &AgentThreadId {
        &self.conversation
    }

    /// The binding revision the words were read under.
    #[cfg(test)]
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
    /// `entry` is what only the router of a qualified connector's stream makes, so that no other
    /// call compiles. `instance`, `conversation` and the revision in `under` are what the instance
    /// holds now. The
    /// words are written only when they are the item's own: its instance, its conversation and the
    /// binding revision it was read under, in a turn that is known, and once for each identity.
    /// `admitted` is the privacy mark taken where that turn started; the words are kept only when
    /// privacy mode was off then and has not changed since, as for an entry a hook reported. A log
    /// in privacy mode takes the entry number and keeps nothing, as for any entry.
    ///
    /// # Errors
    ///
    /// Returns [`WordsRefused`] when the words are not this instance's, this conversation's or this
    /// revision's, when no turn is known, when the log already holds the identity, when privacy
    /// mode changed since `admitted` (the entry number is taken and nothing is kept), or when the
    /// log has given its last entry number; nothing is recorded then.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::broker) fn append_agent_words(
        &mut self,
        _entry: &WordsEntry,
        words: AgentWords,
        instance: ApplicationInstanceId,
        conversation: Option<&AgentThreadId>,
        at: TimestampMs,
        under: ObservedUnder,
        admitted: PrivacyMark,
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
        if under.turn_id.is_none() {
            return Err(WordsRefused::NoKnownTurn);
        }
        if self.words_seen.iter().any(|(held, message)| {
            held == &words.conversation && message == &words.upstream_message
        }) {
            return Err(WordsRefused::Repeated);
        }
        let (cursor, retention) = self
            .push(MESSAGE_KIND, words.text, at, under, admitted)
            .map_err(|Exhausted| WordsRefused::Exhausted)?;
        match retention {
            Retention::Private => return Ok(cursor),
            Retention::Stale => return Err(WordsRefused::PrivacyChanged),
            Retention::Kept => {}
        }
        let identity = (words.conversation, words.upstream_message);
        self.words_seen.push_back(identity);
        while self.words_seen.len() > MAX_MESSAGE_ENTRIES {
            self.words_seen.pop_front();
        }
        self.routed_by.push_back((cursor, words.package));
        self.keep_to_the_message_budget();
        Ok(cursor)
    }

    /// The package whose table routed the entry at `cursor`, where the log still holds that entry
    /// and it is the agent's own words. It is for this module's own cases: nothing a caller or a
    /// reader reaches names it.
    #[cfg(test)]
    fn routing_package_of(&self, cursor: StreamCursor) -> Option<&PackageIdentity> {
        self.routed_by
            .iter()
            .find(|(held, _)| *held == cursor)
            .map(|(_, package)| package)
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
        self.drop_routes_of_evicted();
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
    use crate::broker::words::tests::an_entry;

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

    fn frame_of(item: &str, text: &str) -> serde_json::Value {
        serde_json::json!({
            "method": "item/completed",
            "params": { "threadId": "t-1", "itemId": item, "text": text },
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
        words_of(instance, "m-1", text)
    }

    /// The words of one item of the frame above.
    fn words_of(instance: ApplicationInstanceId, item: &str, text: &str) -> AgentWords {
        AgentWords::decode(
            &an_entry(),
            &places(),
            &frame_of(item, text),
            instance,
            revision(1),
            &package(),
        )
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
        let (mut log, lane) = log();
        let held = instance();
        let cursor = log
            .append_agent_words(
                &an_entry(),
                words(held, "I have read the file."),
                held,
                Some(&thread()),
                TimestampMs::new(7),
                under(1),
                lane.privacy_mark(),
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
        let (mut log, lane) = log();
        let held = instance();
        let write = |log: &mut SemanticLog,
                     words: AgentWords,
                     instance: ApplicationInstanceId,
                     conversation: Option<&AgentThreadId>,
                     number: u64| {
            log.append_agent_words(
                &an_entry(),
                words,
                instance,
                conversation,
                TimestampMs::new(1),
                under(number),
                lane.privacy_mark(),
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
            AgentWords::decode(&an_entry(), &places(), frame, held, revision(1), &package())
                .map(|_| ())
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
        let (mut log, lane) = log();
        let held = instance();
        let write = |log: &mut SemanticLog, text: &str| {
            log.append_agent_words(
                &an_entry(),
                words_of(held, "m-bound", text),
                held,
                Some(&thread()),
                TimestampMs::new(1),
                under(1),
                lane.privacy_mark(),
            )
        };
        // At the bound the whole text stays; one byte over, the start stays and the count says how
        // much was left out.
        write(&mut log, &"w".repeat(MAX_ENTRY_TEXT_BYTES)).expect("written");
        let (_, entry) = log.entries.back().expect("an entry");
        assert_eq!(entry.text.len(), MAX_ENTRY_TEXT_BYTES);
        assert_eq!(entry.omitted_text_bytes.get(), 0);
        log.discard();
        write(&mut log, &"w".repeat(MAX_ENTRY_TEXT_BYTES + 1)).expect("written");
        let (_, entry) = log.entries.back().expect("an entry");
        assert_eq!(entry.text.len(), MAX_ENTRY_TEXT_BYTES);
        assert_eq!(entry.omitted_text_bytes.get(), 1);
        // A text cut inside a character is cut before it.
        log.discard();
        let wide = "é".repeat(MAX_ENTRY_TEXT_BYTES / 2 + 1);
        write(&mut log, &wide).expect("written");
        let (_, entry) = log.entries.back().expect("an entry");
        assert!(entry.text.len() <= MAX_ENTRY_TEXT_BYTES);
        assert_eq!(
            entry.text.len() + usize::try_from(entry.omitted_text_bytes.get()).expect("a count"),
            wide.len()
        );
        assert!(wide.starts_with(&entry.text));
    }

    #[test]
    fn the_oldest_words_go_past_the_count_budget_and_the_log_says_where_it_begins() {
        let (mut log, lane) = log();
        let held = instance();
        let mut first = None;
        for number in 0..=MAX_MESSAGE_ENTRIES {
            let cursor = log
                .append_agent_words(
                    &an_entry(),
                    words_of(held, &format!("m-{number}"), "w"),
                    held,
                    Some(&thread()),
                    TimestampMs::new(1),
                    under(1),
                    lane.privacy_mark(),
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
        let (mut log, lane) = log();
        let held = instance();
        let text = "w".repeat(MAX_ENTRY_TEXT_BYTES);
        let fits = MAX_MESSAGE_BYTES / MAX_ENTRY_TEXT_BYTES;
        let mut first = None;
        for number in 0..=fits {
            let cursor = log
                .append_agent_words(
                    &an_entry(),
                    words_of(held, &format!("m-{number}"), &text),
                    held,
                    Some(&thread()),
                    TimestampMs::new(1),
                    under(1),
                    lane.privacy_mark(),
                )
                .expect("written");
            first.get_or_insert(cursor);
        }
        let first = first.expect("a first cursor");
        assert_eq!(log.entries.len(), fits);
        assert_eq!(log.first_retained.get(), first.get() + 1);
    }

    #[test]
    fn each_kept_line_keeps_the_package_that_routed_it_and_an_eviction_takes_it_along() {
        let (mut log, lane) = log();
        let held = instance();
        let other = PackageIdentity {
            package_digest: Digest256::from_bytes([6; 32]),
            ..package()
        };
        let write = |log: &mut SemanticLog, item: &str, routed_by: &PackageIdentity| {
            let words = AgentWords::decode(
                &an_entry(),
                &places(),
                &frame_of(item, "said"),
                held,
                revision(1),
                routed_by,
            )
            .expect("words");
            log.append_agent_words(
                &an_entry(),
                words,
                held,
                Some(&thread()),
                TimestampMs::new(1),
                under(1),
                lane.privacy_mark(),
            )
        };
        let first = write(&mut log, "m-first", &package()).expect("written");
        let second = write(&mut log, "m-second", &other).expect("written");
        assert_eq!(log.routing_package_of(first), Some(&package()));
        assert_eq!(
            log.routing_package_of(second),
            Some(&other),
            "each line keeps the package that routed it, not the newest one"
        );

        // A refused item keeps nothing.
        assert_eq!(
            write(&mut log, "m-first", &other),
            Err(WordsRefused::Repeated)
        );
        assert_eq!(log.routed_by.len(), log.entries.len());

        // The oldest line goes past the count budget, and its package goes with it.
        for number in 0..MAX_MESSAGE_ENTRIES - 1 {
            write(&mut log, &format!("m-{number}"), &package()).expect("written");
        }
        assert_eq!(log.entries.len(), MAX_MESSAGE_ENTRIES);
        assert_eq!(
            log.routing_package_of(first),
            None,
            "an evicted line has no package"
        );
        assert_eq!(log.routing_package_of(second), Some(&other));
        assert_eq!(
            log.routed_by.len(),
            log.entries.len(),
            "no package outlives its entry"
        );

        // Privacy mode keeps nothing, and the packages go with the entries it removes.
        lane.set_private(true);
        write(&mut log, "m-private", &package()).expect("takes its number");
        assert!(log.entries.is_empty());
        assert!(log.routed_by.is_empty());
        lane.set_private(false);
        write(&mut log, "m-after", &package()).expect("written");
        assert_eq!(log.routed_by.len(), 1);
        log.discard();
        assert!(log.routed_by.is_empty(), "a discard clears them");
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
    fn agent_words_cannot_outlive_privacy_at_their_cursor() {
        let (mut log, lane) = log();
        let held = instance();
        let write = |log: &mut SemanticLog, item: &str, mark: PrivacyMark| {
            log.append_agent_words(
                &an_entry(),
                words_of(held, item, "said"),
                held,
                Some(&thread()),
                TimestampMs::new(1),
                under(1),
                mark,
            )
        };
        let before = lane.privacy_mark();
        assert_eq!(write(&mut log, "prior", before).expect("kept").get(), 1);
        log.after_spend = Some(|lane| lane.set_private(true));
        assert_eq!(write(&mut log, "start", before).expect("spent").get(), 2);
        assert!(log.entries.is_empty());
        assert!(log.words_seen.is_empty());
        assert!(log.routed_by.is_empty());

        let private = lane.privacy_mark();
        log.after_spend = Some(|lane| lane.set_private(false));
        let spent = write(&mut log, "same", private).expect("spent");
        assert_eq!(spent.get(), 3);
        assert!(log.entries.is_empty(), "private words entered history");
        assert!(log.words_seen.is_empty());
        assert!(log.routed_by.is_empty());
        assert_eq!(log.first_retained.get(), 4);

        let fresh = write(&mut log, "same", lane.privacy_mark()).expect("kept");
        assert_eq!(fresh.get(), 4);
        assert_eq!(
            write(&mut log, "late", private),
            Err(WordsRefused::PrivacyChanged)
        );
        assert_eq!(log.next_cursor().get(), 6);
        assert_eq!(log.first_retained, fresh);
        assert_eq!(log.entries.len(), 1);
        assert_eq!(log.words_seen.len(), 1);
        assert_eq!(log.routed_by.len(), 1);
        assert_eq!(log.routing_package_of(fresh), Some(&package()));
    }

    #[test]
    fn agent_words_cannot_cross_two_privacy_changes_at_their_cursor() {
        let (mut log, lane) = log();
        let held = instance();
        log.after_spend = Some(|lane| {
            lane.set_private(true);
            lane.set_private(false);
        });
        let result = log.append_agent_words(
            &an_entry(),
            words(held, "stale"),
            held,
            Some(&thread()),
            TimestampMs::new(1),
            under(1),
            lane.privacy_mark(),
        );
        assert!(log.entries.is_empty(), "stale words entered history");
        assert_eq!(result, Err(WordsRefused::PrivacyChanged));
        assert!(log.words_seen.is_empty());
        assert!(log.routed_by.is_empty());
        assert_eq!(log.next_cursor().get(), 2);
    }

    #[test]
    fn suspended_words_preserve_the_prior_identity_and_route_until_enabling() {
        let (mut log, lane) = log();
        let held = instance();
        let write = |log: &mut SemanticLog, item: &str, mark: PrivacyMark| {
            log.append_agent_words(
                &an_entry(),
                words_of(held, item, "said"),
                held,
                Some(&thread()),
                TimestampMs::new(1),
                under(1),
                mark,
            )
        };
        let before = lane.privacy_mark();
        let cursor = write(&mut log, "original", before).expect("original");
        let epoch = lane.privacy_epoch();
        log.after_spend = Some(|lane| lane.suspend_retention());
        assert_eq!(
            write(&mut log, "delayed", before),
            Err(WordsRefused::PrivacyChanged)
        );
        let during = lane.privacy_mark();
        assert!(lane.is_private());
        assert_eq!(lane.privacy_epoch(), epoch + 1);
        assert!(!lane.unchanged_since(before));
        assert_eq!(
            write(&mut log, "later", during),
            Err(WordsRefused::PrivacyChanged)
        );
        assert_eq!(log.next_cursor().get(), 4);
        assert_eq!(log.entries.len(), 1, "suspension erased earlier words");
        assert_eq!(log.words_seen.len(), 1);
        assert_eq!(log.words_seen[0].1, "original");
        assert_eq!(log.routed_by.len(), 1);
        assert_eq!(log.routing_package_of(cursor), Some(&package()));
        lane.set_private(true);
        assert_eq!(
            lane.privacy_epoch(),
            epoch + 2,
            "enabling did not advance the epoch"
        );
        assert_eq!(log.discard().entries, 1);
        assert!(log.words_seen.is_empty() && log.routed_by.is_empty());
        lane.set_private(false);
        assert_eq!(lane.privacy_epoch(), epoch + 3);
        assert!(!lane.unchanged_since(during));
        assert_eq!(
            write(&mut log, "later", during),
            Err(WordsRefused::PrivacyChanged)
        );
        assert!(log.words_seen.is_empty() && log.routed_by.is_empty());
    }

    #[test]
    fn privacy_mode_keeps_no_words_and_enabling_it_removes_what_was_kept() {
        let (mut log, lane) = log();
        let held = instance();
        let write = |log: &mut SemanticLog, item: &str, mark: PrivacyMark| {
            log.append_agent_words(
                &an_entry(),
                words_of(held, item, "said"),
                held,
                Some(&thread()),
                TimestampMs::new(1),
                under(1),
                mark,
            )
        };
        write(&mut log, "m-1", lane.privacy_mark()).expect("written");
        assert_eq!(log.entries.len(), 1);
        lane.set_private(true);
        let spent = write(&mut log, "m-2", lane.privacy_mark()).expect("takes its number");
        assert!(
            log.entries.is_empty(),
            "privacy mode clears and keeps nothing"
        );
        assert_eq!(spent, StreamCursor::new(2));
        lane.set_private(false);
        write(&mut log, "m-3", lane.privacy_mark()).expect("written");
        assert_eq!(log.entries.len(), 1);
        assert_eq!(
            log.discard().entries,
            1,
            "the log's own discard clears them"
        );
    }

    #[test]
    fn words_of_no_known_turn_or_of_an_identity_already_written_are_refused() {
        let (mut log, lane) = log();
        let held = instance();
        let write = |log: &mut SemanticLog, words: AgentWords, under: ObservedUnder| {
            log.append_agent_words(
                &an_entry(),
                words,
                held,
                Some(&thread()),
                TimestampMs::new(1),
                under,
                lane.privacy_mark(),
            )
        };
        let no_turn = ObservedUnder {
            turn_id: None,
            ..under(1)
        };
        assert_eq!(
            write(&mut log, words(held, "a"), no_turn),
            Err(WordsRefused::NoKnownTurn)
        );
        assert_eq!(
            log.next_cursor(),
            StreamCursor::new(1),
            "a refused item takes no entry number"
        );
        write(&mut log, words(held, "a"), under(1)).expect("written");
        assert_eq!(
            write(&mut log, words(held, "again"), under(1)),
            Err(WordsRefused::Repeated),
            "a second completion of one identity is not written"
        );
        write(&mut log, words_of(held, "m-2", "b"), under(1))
            .expect("another identifier is another identity");
        assert_eq!(log.entries.len(), 2);

        // The same identifier in another conversation is another identity.
        let elsewhere = AgentWords::decode(
            &an_entry(),
            &places(),
            &serde_json::json!({ "params": { "threadId": "t-2", "itemId": "m-1", "text": "c" } }),
            held,
            revision(1),
            &package(),
        )
        .expect("words");
        let other = AgentThreadId::new("t-2").expect("a thread");
        log.append_agent_words(
            &an_entry(),
            elsewhere,
            held,
            Some(&other),
            TimestampMs::new(1),
            under(1),
            lane.privacy_mark(),
        )
        .expect("written");
        assert_eq!(log.entries.len(), 3);

        // Discarding what the log kept leaves no identity behind.
        log.discard();
        write(&mut log, words(held, "a"), under(1)).expect("written again after a discard");
    }

    #[test]
    fn words_whose_turn_began_before_a_change_of_privacy_mode_take_their_number_and_are_not_kept() {
        let (mut log, lane) = log();
        let held = instance();
        let write = |log: &mut SemanticLog, item: &str, mark: PrivacyMark| {
            log.append_agent_words(
                &an_entry(),
                words_of(held, item, "said"),
                held,
                Some(&thread()),
                TimestampMs::new(1),
                under(1),
                mark,
            )
        };
        let began = lane.privacy_mark();
        lane.set_private(true);
        lane.set_private(false);
        assert_eq!(
            write(&mut log, "m-1", began),
            Err(WordsRefused::PrivacyChanged)
        );
        assert!(log.entries.is_empty());
        assert_eq!(
            log.next_cursor(),
            StreamCursor::new(2),
            "the entry number is spent"
        );

        // A turn that began in privacy mode is not kept after it ended either.
        lane.set_private(true);
        let in_privacy = lane.privacy_mark();
        lane.set_private(false);
        assert_eq!(
            write(&mut log, "m-2", in_privacy),
            Err(WordsRefused::PrivacyChanged)
        );
        assert!(log.entries.is_empty());

        // A refused item leaves no identity behind, and a turn that began since is kept.
        write(&mut log, "m-1", lane.privacy_mark()).expect("written");
        assert_eq!(log.entries.len(), 1);
    }

    #[test]
    fn the_debug_of_the_log_says_the_kind_and_the_length_of_each_entry_and_never_the_text() {
        let (mut log, lane) = log();
        let held = instance();
        log.append_agent_words(
            &an_entry(),
            words(held, "a private sentence"),
            held,
            Some(&thread()),
            TimestampMs::new(1),
            under(1),
            lane.privacy_mark(),
        )
        .expect("written");
        log.append(
            HistoryKind::Notification,
            "a hook's private text",
            TimestampMs::new(2),
            under(1),
        )
        .expect("appended");
        let shown = format!("{log:?}");
        assert!(!shown.contains("a private sentence"), "{shown}");
        assert!(!shown.contains("sentence"), "{shown}");
        assert!(!shown.contains("hook's"), "{shown}");
        assert!(shown.contains("kind: \"message\""), "{shown}");
        assert!(shown.contains("text_bytes: 18"), "{shown}");
        assert!(shown.contains("text_bytes: 21"), "{shown}");
    }

    /// The lane that a log holds queues the frames of the route, and a frame holds its bytes: the
    /// log, and the lane on its own, format none of them, as text or as numbers.
    #[test]
    fn the_debug_of_a_log_whose_lane_holds_a_words_frame_prints_none_of_its_bytes() {
        let (log, lane) = log();
        lane.set_wanted(true, false);
        let frame =
            br#"{"method":"item/completed","params":{"item":{"text":"Words of the agent."}}}"#;
        assert!(
            lane.push_native(
                crate::broker::observation::NativeFrame {
                    instance: instance(),
                    package: package(),
                    handle: None,
                    request_id: None,
                    recorded: None,
                    bytes: Arc::from(&frame[..]),
                },
                1,
            )
            .is_some(),
            "the lane takes the frame"
        );
        for shown in [format!("{log:?}"), format!("{lane:?}")] {
            assert!(!shown.contains("Words of the agent"), "{shown}");
            assert!(!shown.contains("item/completed"), "{shown}");
            // The first bytes of the frame, as a formatted byte slice prints them.
            assert!(!shown.contains("123, 34, 109"), "{shown}");
            assert!(shown.contains("ObservationLane"), "{shown}");
        }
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
