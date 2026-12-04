//! The decoder: what an update of the session becomes.
//!
//! It takes the value of one `session/update` at a time and gives the items a person reads (a
//! message, a tool call, a plan, the agent's report of its mode) and a notice for what it drops. It
//! keeps only what is still open: the message being built and the tool calls that have not ended,
//! each inside the bounds of the semantic log. It has no input or output of its own: no clock, no
//! thread, no file and no lock. The pacing of its notices, the log the items go to and the budget of
//! the text a session may keep are not its own.

use serde_json::Value;

/// The longest id of a tool call or of a message that the decoder keeps, in bytes. An id that is
/// longer is no id: it is never cut and never compared by a prefix.
pub const MAX_ID_BYTES: usize = 256;

/// What the decoder gives for an update: an item to show, or a notice about what was dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decoded {
    /// A semantic item.
    Item(Item),
    /// An update, or a part of one, was dropped; this says what.
    Notice(&'static str),
}

/// One semantic item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// What kind of item it is: `message`, `tool.call`, `tool.finished`, `tool.failed`, `plan` or
    /// `mode`.
    pub kind: &'static str,
    /// The item's text, cut at a character boundary at the log's bound.
    pub text: String,
    /// How many bytes of the item's text were left out, from its end and from any part that
    /// arrived after the bound was reached.
    pub omitted_text_bytes: u64,
}

/// The decoder: the message being built and the tool calls that have not ended.
#[derive(Debug, Default)]
pub struct Decoder;

impl Decoder {
    /// A decoder with no open message and no open tool call.
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Decodes `update`, the value of the `update` member of a `session/update`. While `private`
    /// is true it gives nothing and keeps nothing, and drops what it held open.
    pub fn decode(&mut self, update: &Value, private: bool) -> Vec<Decoded> {
        let _ = (update, private);
        Vec::new()
    }

    /// Ends the open message: gives its item and keeps every open tool call. With no message open
    /// it gives nothing.
    pub fn end_message(&mut self) -> Option<Item> {
        None
    }

    /// Ends the turn: gives the open message's item, if there is one, and drops every open tool
    /// call.
    pub fn finish_turn(&mut self) -> Vec<Decoded> {
        Vec::new()
    }

    /// Drops the open message and every open tool call at once, as the moment privacy mode turns
    /// on requires.
    pub fn clear(&mut self) {}

    /// The bytes of text the open message holds, not counting its id.
    #[must_use]
    pub fn open_message_bytes(&self) -> usize {
        0
    }

    /// How many tool calls are open.
    #[must_use]
    pub fn open_tool_calls(&self) -> usize {
        0
    }

    /// The bytes that the open tool calls hold: the id, the status, the kind and the title of each,
    /// as kept.
    #[must_use]
    pub fn open_tool_record_bytes(&self) -> usize {
        0
    }
}
