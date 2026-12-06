//! The decoder: what an update of the session becomes.
//!
//! It takes the value of one `session/update` at a time and gives the items a person reads (a
//! message, a tool call, a plan, the agent's report of its mode) and a notice for what it drops. It
//! keeps only what is still open: the message being built and the tool calls that have not ended,
//! each inside the bounds of the semantic log. It has no input or output of its own: no clock, no
//! thread, no file and no lock. The pacing of its notices, the log the items go to and the budget of
//! the text a session may keep are not its own.
//!
//! An update is read through `Value` access alone, so a member of another type, or one that is
//! missing, is never a fault: it is an absent part. A string is usable when it has at least one
//! byte, and an id is usable when it also has at most [`MAX_ID_BYTES`] bytes; an id is kept whole
//! and compared whole.

use std::collections::HashMap;

use serde_json::Value;

use crate::broker::semantic::MAX_ENTRY_TEXT_BYTES;

/// The longest id of a tool call or of a message that the decoder keeps, in bytes. An id that is
/// longer is no id: it is never cut and never compared by a prefix.
pub const MAX_ID_BYTES: usize = 256;

/// How many tool calls the decoder holds open at most.
const MAX_OPEN_TOOL_CALLS: usize = 256;

/// The notice for an update, or a plan or a mode report, that cannot be shown.
const NOT_SHOWN: &str = "an update that cannot be shown was dropped";

/// The notice for a part of a message that is not text.
const NOT_TEXT: &str = "a part of a message that is not text was dropped";

/// The notice for a tool call that opens when the most possible are open.
const TOO_MANY: &str = "too many tool calls are open";

/// The notice for a tool call whose id, status and kind alone are over the bound, when the call
/// does not end.
const TOO_LARGE: &str = "a tool call was too large to keep";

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
pub struct Decoder {
    /// The message being built, if one is open.
    message: Option<Message>,
    /// The open tool calls, by their whole ids; at most [`MAX_OPEN_TOOL_CALLS`].
    calls: HashMap<String, Call>,
}

impl Decoder {
    /// A decoder with no open message and no open tool call.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes `update`, the value of the `update` member of a `session/update`. While `private`
    /// is true it gives nothing and keeps nothing, and drops what it held open.
    pub fn decode(&mut self, update: &Value, private: bool) -> Vec<Decoded> {
        if private {
            self.clear();
            return Vec::new();
        }
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match kind {
            "agent_message_chunk" => self.message_chunk(update),
            "user_message_chunk" => self.end_message().map(Decoded::Item).into_iter().collect(),
            "tool_call" => self.tool_call(update),
            "tool_call_update" => self.tool_call_update(update),
            "plan" => self.plan(update),
            "current_mode_update" => self.mode(update),
            "agent_thought_chunk"
            | "available_commands_update"
            | "config_option_update"
            | "session_info_update"
            | "usage_update" => Vec::new(),
            _ => vec![Decoded::Notice(NOT_SHOWN)],
        }
    }

    /// Ends the open message: gives its item and keeps every open tool call. With no message open
    /// it gives nothing.
    pub fn end_message(&mut self) -> Option<Item> {
        self.message
            .take()
            .map(|message| message.text.into_item("message"))
    }

    /// Ends the turn: gives the open message's item, if there is one, and drops every open tool
    /// call.
    pub fn finish_turn(&mut self) -> Vec<Decoded> {
        let given = self.end_message().map(Decoded::Item).into_iter().collect();
        self.calls.clear();
        given
    }

    /// Drops the open message and every open tool call at once, as the moment privacy mode turns
    /// on requires.
    pub fn clear(&mut self) {
        self.message = None;
        self.calls.clear();
    }

    /// The bytes of text the open message holds, not counting its id.
    #[must_use]
    pub fn open_message_bytes(&self) -> usize {
        self.message
            .as_ref()
            .map_or(0, |message| message.text.text.len())
    }

    /// How many tool calls are open.
    #[must_use]
    pub fn open_tool_calls(&self) -> usize {
        self.calls.len()
    }

    /// The bytes that the open tool calls hold: the id, the status, the kind and the title of each,
    /// as kept.
    #[must_use]
    pub fn open_tool_record_bytes(&self) -> usize {
        self.calls
            .iter()
            .map(|(id, call)| id.len() + call.status.len() + call.kind.len() + call.title.len())
            .sum()
    }

    /// A chunk of the agent's message. A text block with text joins the open message, or opens one;
    /// a chunk whose usable id differs from the id the message keeps ends that message first. An
    /// empty text gives nothing and reads no id, and a block that is not text gives a notice and
    /// changes nothing.
    fn message_chunk(&mut self, update: &Value) -> Vec<Decoded> {
        let block = update
            .get("content")
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"));
        let Some(text) = block
            .and_then(|block| block.get("text"))
            .and_then(Value::as_str)
        else {
            return vec![Decoded::Notice(NOT_TEXT)];
        };
        if text.is_empty() {
            return Vec::new();
        }
        let id = usable_id(update.get("messageId"));
        let kept = self
            .message
            .as_ref()
            .and_then(|message| message.id.as_deref());
        let mut given = Vec::new();
        if let (Some(id), Some(kept)) = (id, kept)
            && id != kept
        {
            given.extend(self.end_message().map(Decoded::Item));
        }
        let message = self.message.get_or_insert_default();
        if message.id.is_none() {
            message.id = id.map(str::to_owned);
        }
        message.text.push(text);
        given
    }

    /// A tool call: one item from the parts it carries, then its record. A terminal status keeps no
    /// record, removes one that is open under the same id and gives no notice, whatever the size of
    /// the call, since nothing is lost that a later update could have joined. Any other status keeps
    /// a record under a usable id, or gives a notice when none can be kept: when the id, the status
    /// and the kind alone are over the bound, the item is given, then the notice.
    fn tool_call(&mut self, update: &Value) -> Vec<Decoded> {
        let id = usable_id(update.get("toolCallId"));
        let status = usable(update.get("status")).unwrap_or_default();
        let kind = usable(update.get("kind")).unwrap_or_default();
        let title = usable(update.get("title")).unwrap_or_default();
        let mut notice = None;
        if let Some(id) = id {
            self.calls.remove(id);
            if !is_terminal(status) {
                notice = self.keep(id, Call::fit(id.len(), status, kind, title, 0));
            }
        }
        self.give(tool_item(status, kind, title, 0), notice)
    }

    /// An update of a tool call. Each of the status, the kind and the title that it carries is set
    /// on the open record, and an item is made from the record when its status changed, or when the
    /// update carries a title and the title as kept, or the count of its bytes left out, changed. A
    /// change of the kind alone gives no item and is kept: a longer kind can cut the kept title
    /// again, and the next item shows the cut and its count. The one exception is a kind that puts
    /// the id, the status and the kind over the bound: the item is given and the record is removed,
    /// with the notice that the call was too large to keep unless the status ends the call. Without
    /// an open record the item is made from the parts the update carries, when it carries a status
    /// or a title, and nothing is opened.
    fn tool_call_update(&mut self, update: &Value) -> Vec<Decoded> {
        let status = usable(update.get("status"));
        let kind = usable(update.get("kind"));
        let title = usable(update.get("title"));
        let open = usable_id(update.get("toolCallId"))
            .and_then(|id| self.calls.remove(id).map(|call| (id, call)));
        let Some((id, was)) = open else {
            let item = if status.is_some() || title.is_some() {
                tool_item(
                    status.unwrap_or_default(),
                    kind.unwrap_or_default(),
                    title.unwrap_or_default(),
                    0,
                )
            } else {
                None
            };
            return self.give(item, None);
        };
        let status = status.unwrap_or(&was.status);
        let kind = kind.unwrap_or(&was.kind);
        let carries_title = title.is_some();
        let (title, omitted) =
            title.map_or((was.title.as_str(), was.title_omitted), |title| (title, 0));
        let Some(now) = Call::fit(id.len(), status, kind, title, omitted) else {
            let notice = (!is_terminal(status)).then_some(TOO_LARGE);
            return self.give(tool_item(status, kind, title, omitted), notice);
        };
        let changed = now.status != was.status
            || (carries_title
                && (now.title != was.title || now.title_omitted != was.title_omitted));
        let item = changed
            .then(|| tool_item(&now.status, &now.kind, &now.title, now.title_omitted))
            .flatten();
        if !is_terminal(&now.status) {
            self.calls.insert(id.to_owned(), now);
        }
        self.give(item, None)
    }

    /// A plan: one item with a line for each entry that has a usable status or content. A plan with
    /// no line gives nothing, and `entries` that is not an array gives a notice.
    fn plan(&mut self, update: &Value) -> Vec<Decoded> {
        let Some(entries) = update.get("entries").and_then(Value::as_array) else {
            return vec![Decoded::Notice(NOT_SHOWN)];
        };
        let mut text = Bounded::default();
        let mut lines = false;
        for entry in entries {
            let status = usable(entry.get("status"));
            let content = usable(entry.get("content"));
            if status.is_none() && content.is_none() {
                continue;
            }
            if lines {
                text.push("\n");
            }
            lines = true;
            if let Some(status) = status {
                text.push_flat(status);
            }
            if status.is_some() && content.is_some() {
                text.push(": ");
            }
            if let Some(content) = content {
                text.push_flat(content);
            }
        }
        self.give(lines.then(|| text.into_item("plan")), None)
    }

    /// The agent's report of its mode: one item with the id as given, or a notice when there is no
    /// usable id.
    fn mode(&mut self, update: &Value) -> Vec<Decoded> {
        let Some(id) = usable(update.get("currentModeId")) else {
            return vec![Decoded::Notice(NOT_SHOWN)];
        };
        let mut text = Bounded::default();
        text.push(id);
        self.give(Some(text.into_item("mode")), None)
    }

    /// Keeps `call` under `id` when it can be kept, and says why not otherwise. The record under
    /// `id` has been taken out, so a repeated id is never counted twice.
    fn keep(&mut self, id: &str, call: Option<Call>) -> Option<&'static str> {
        let Some(call) = call else {
            return Some(TOO_LARGE);
        };
        if self.calls.len() >= MAX_OPEN_TOOL_CALLS {
            return Some(TOO_MANY);
        }
        self.calls.insert(id.to_owned(), call);
        None
    }

    /// What one update gives: when it gives an item, the open message's item comes first, then the
    /// item; the notice comes last. An update that gives no item ends no message.
    fn give(&mut self, item: Option<Item>, notice: Option<&'static str>) -> Vec<Decoded> {
        let mut given = Vec::new();
        if let Some(item) = item {
            given.extend(self.end_message().map(Decoded::Item));
            given.push(Decoded::Item(item));
        }
        given.extend(notice.map(Decoded::Notice));
        given
    }
}

/// The message being built.
#[derive(Debug, Default)]
struct Message {
    /// The text so far.
    text: Bounded,
    /// The first usable id a chunk of the message carried, if one did.
    id: Option<String>,
}

/// What the decoder keeps of an open tool call. A part that is empty is absent.
#[derive(Debug)]
struct Call {
    /// The status, kept whole.
    status: String,
    /// The kind, kept whole.
    kind: String,
    /// The start of the title that the bound leaves room for after the id, the status and the kind.
    title: String,
    /// How many bytes of the title were left out.
    title_omitted: u64,
}

impl Call {
    /// The record of a call under an id of `id_bytes` bytes, or `None` when the id, the status and
    /// the kind alone are over the bound. `title_omitted` counts what was already left out of
    /// `title`. Each part is copied as kept, never as a large buffer made shorter.
    fn fit(
        id_bytes: usize,
        status: &str,
        kind: &str,
        title: &str,
        title_omitted: u64,
    ) -> Option<Self> {
        let room = MAX_ENTRY_TEXT_BYTES.checked_sub(
            id_bytes
                .saturating_add(status.len())
                .saturating_add(kind.len()),
        )?;
        let kept = start_of(title, room);
        Some(Self {
            status: one_line(status),
            kind: one_line(kind),
            title: one_line(kept),
            title_omitted: title_omitted.saturating_add(bytes(title.len() - kept.len())),
        })
    }
}

/// A text that keeps the start of what is pushed into it, at most [`MAX_ENTRY_TEXT_BYTES`] bytes,
/// and counts every byte left out.
#[derive(Debug, Default)]
struct Bounded {
    /// What was kept.
    text: String,
    /// How many bytes were left out.
    omitted: u64,
}

impl Bounded {
    /// Appends the start of `part` that fits, cut at a character boundary. Once one byte has been
    /// left out nothing later is kept, not even what would fit, and every later byte is counted.
    fn push(&mut self, part: &str) {
        let kept = start_of(part, self.room());
        self.text.push_str(kept);
        self.leave(part, kept);
    }

    /// Like [`Bounded::push`], with each carriage return and line feed written as one space.
    fn push_flat(&mut self, part: &str) {
        let kept = start_of(part, self.room());
        self.text.extend(kept.chars().map(space));
        self.leave(part, kept);
    }

    /// How many more bytes fit.
    fn room(&self) -> usize {
        if self.omitted > 0 {
            0
        } else {
            MAX_ENTRY_TEXT_BYTES.saturating_sub(self.text.len())
        }
    }

    /// Counts the bytes of `part` that are not in `kept`, its start.
    fn leave(&mut self, part: &str, kept: &str) {
        self.omitted = self.omitted.saturating_add(bytes(part.len() - kept.len()));
    }

    /// The item of this text.
    fn into_item(self, kind: &'static str) -> Item {
        Item {
            kind,
            text: self.text,
            omitted_text_bytes: self.omitted,
        }
    }
}

/// The item of a tool call from its parts, in the order status, kind, title, joined by ` | `, with
/// no placeholder for an absent part; `title_omitted` bytes of the title were left out already. A
/// call with no part to show gives none. The kind of the item follows the status.
fn tool_item(status: &str, kind: &str, title: &str, title_omitted: u64) -> Option<Item> {
    let mut text = Bounded::default();
    let parts = [
        (status, !status.is_empty()),
        (kind, !kind.is_empty()),
        (title, !title.is_empty()),
    ];
    for (part, shown) in parts {
        if !shown {
            continue;
        }
        if !text.text.is_empty() || text.omitted > 0 {
            text.push(" | ");
        }
        text.push_flat(part);
    }
    if text.text.is_empty() {
        return None;
    }
    let mut item = text.into_item(match status {
        "completed" => "tool.finished",
        "failed" => "tool.failed",
        _ => "tool.call",
    });
    item.omitted_text_bytes = item.omitted_text_bytes.saturating_add(title_omitted);
    Some(item)
}

/// Whether `status` ends a tool call.
fn is_terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled")
}

/// `value` as a usable string: a JSON string of at least one byte.
fn usable(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// `value` as a usable id: a usable string of at most [`MAX_ID_BYTES`] bytes.
fn usable_id(value: Option<&Value>) -> Option<&str> {
    usable(value).filter(|id| id.len() <= MAX_ID_BYTES)
}

/// The start of `text` that fits in `room` bytes, cut at a character boundary.
fn start_of(text: &str, room: usize) -> &str {
    text.get(..text.floor_char_boundary(room))
        .unwrap_or_default()
}

/// `text` with each carriage return and line feed written as one space.
fn one_line(text: &str) -> String {
    text.chars().map(space).collect()
}

/// A carriage return or a line feed as one space; any other character as it is.
fn space(character: char) -> char {
    if matches!(character, '\r' | '\n') {
        ' '
    } else {
        character
    }
}

/// A count of bytes as the item's counter; it saturates.
fn bytes(count: usize) -> u64 {
    u64::try_from(count).unwrap_or(u64::MAX)
}
