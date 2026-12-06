//! The decoder on the updates a real core hands out: what each update becomes, what the decoder
//! holds open and how much, and what it keeps while privacy mode is on.
//!
//! | Row | What proves it |
//! | --- | --- |
//! | KR-REQ-12.27 | an update of the one session becomes semantic items inside the log's bounds: message chunks are joined, tool calls, plans and the mode report are kept, an update of a kind that is not shown is dropped, and nothing is kept while privacy mode is on |

use kr_plugin_sdk::acp::{AcpDialect, AcpMember, AcpToolKind};
use kr_transport::clock::{ContinuousClock, ManualClock};
use kr_worker::acp::core::{Config, Core, Event};
use kr_worker::acp::decode::{Decoded, Decoder, Item, MAX_ID_BYTES};
use kr_worker::broker::semantic::MAX_ENTRY_TEXT_BYTES;
use serde_json::{Value, json};

const SESSION: &str = "session-1";

/// How many tool calls the decoder holds open at most.
const MAX_OPEN_TOOL_CALLS: usize = 256;

/// The notice for an update, a plan or a mode report that cannot be shown.
const NOT_SHOWN: &str = "an update that cannot be shown was dropped";

/// The notice for a part of a message that is not text.
const NOT_TEXT: &str = "a part of a message that is not text was dropped";

/// The notice for a tool call that opens when the most possible are open.
const TOO_MANY: &str = "too many tool calls are open";

/// The notice for a tool call whose id, status and kind alone are over the bound.
const TOO_LARGE: &str = "a tool call was too large to keep";

/// The kinds of update that the decoder drops with no notice.
const SILENT_KINDS: [&str; 5] = [
    "agent_thought_chunk",
    "available_commands_update",
    "config_option_update",
    "session_info_update",
    "usage_update",
];

fn member() -> AcpMember {
    AcpMember {
        protocol_version: 1,
        dialect: AcpDialect::Qoder,
        allowed_kinds: vec![AcpToolKind::Read, AcpToolKind::Edit, AcpToolKind::Execute],
        text_prefixes: vec!["/".to_owned(), "$".to_owned()],
    }
}

/// The events that `core` has queued. For each frame that these cases feed (a handshake reply or a
/// session update) a core gives at most one event, so the drain stops one past `frames` and the
/// count is asserted before any event is used: a core that never runs dry fails here and does not
/// fill the memory.
fn queued_events(core: &mut Core, frames: usize) -> Vec<Event> {
    let events: Vec<Event> = std::iter::from_fn(|| core.next_event())
        .take(frames + 1)
        .collect();
    assert!(
        events.len() <= frames,
        "the core gives at most one event for each of {frames} frames, and gave more"
    );
    events
}

/// What a real core, with its session open, hands out for each of `updates` sent to it as the
/// `update` member of a `session/update` of its session. Each case makes its own.
fn through_core(updates: &[Value]) -> Vec<Value> {
    let clock = ManualClock::new();
    let mut core = Core::new(
        Config {
            cwd: "/work".to_owned(),
            member: member(),
            expected_version: "1.1.63".to_owned(),
        },
        clock.now(),
    );
    let handshake = [
        json!({"jsonrpc": "2.0", "id": 1, "result": {
            "protocolVersion": 1, "agentInfo": {"name": "agent", "version": "1.1.63"}}}),
        json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": SESSION}}),
    ];
    for frame in &handshake {
        core.receive(frame.to_string().as_bytes(), clock.now());
    }
    drop(core.take_frames());
    drop(queued_events(&mut core, handshake.len()));
    for update in updates {
        let frame = json!({"jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": SESSION, "update": update}});
        core.receive(frame.to_string().as_bytes(), clock.now());
    }
    queued_events(&mut core, updates.len())
        .into_iter()
        .filter_map(|event| match event {
            Event::Update(value) => Some(value),
            _ => None,
        })
        .collect()
}

/// Sends the updates through a real core and gives what it handed out, after the case's
/// precondition: the core hands out every update, whole.
macro_rules! delivered {
    ($sent:expr) => {{
        let sent = $sent;
        let delivered = through_core(&sent);
        assert_eq!(delivered, sent, "the core hands out every update, whole");
        delivered
    }};
}

/// A message chunk of text with no id.
fn chunk(text: &str) -> Value {
    json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})
}

/// A message chunk of text that carries `message_id` as its `messageId`, whatever its type.
fn chunk_in(text: &str, message_id: Value) -> Value {
    json!({"sessionUpdate": "agent_message_chunk", "messageId": message_id,
        "content": {"type": "text", "text": text}})
}

/// A tool call, as an agent reports it when it starts.
fn call(id: &str, status: &str, kind: &str, title: &str) -> Value {
    json!({"sessionUpdate": "tool_call", "toolCallId": id, "status": status, "kind": kind,
        "title": title})
}

/// An update of the tool call `id` that carries `members` and no more.
fn tool_update(id: &Value, members: &Value) -> Value {
    let mut update = json!({"sessionUpdate": "tool_call_update", "toolCallId": id});
    if let (Some(base), Value::Object(more)) = (update.as_object_mut(), members) {
        base.extend(more.clone());
    }
    update
}

/// A plan of entries.
fn plan(entries: &Value) -> Value {
    json!({"sessionUpdate": "plan", "entries": entries})
}

/// A report of the agent's mode.
fn mode(id: &Value) -> Value {
    json!({"sessionUpdate": "current_mode_update", "currentModeId": id})
}

/// Decodes each of `updates` in turn, with privacy mode off, and gives everything in one list.
fn decode_all(decoder: &mut Decoder, updates: &[Value]) -> Vec<Decoded> {
    updates
        .iter()
        .flat_map(|update| decoder.decode(update, false))
        .collect()
}

/// An item with nothing left out.
fn item(kind: &'static str, text: &str) -> Decoded {
    item_cut(kind, text, 0)
}

/// An item with `omitted` bytes left out.
fn item_cut(kind: &'static str, text: &str, omitted: u64) -> Decoded {
    Decoded::Item(Item {
        kind,
        text: text.to_owned(),
        omitted_text_bytes: omitted,
    })
}

/// The items among `decoded`, as their kind and text.
fn shown(decoded: &[Decoded]) -> Vec<(&'static str, &str)> {
    decoded
        .iter()
        .filter_map(|each| match each {
            Decoded::Item(item) => Some((item.kind, item.text.as_str())),
            Decoded::Notice(_) => None,
        })
        .collect()
}

/// The items among `decoded`.
fn items(decoded: &[Decoded]) -> Vec<&Item> {
    decoded
        .iter()
        .filter_map(|each| match each {
            Decoded::Item(item) => Some(item),
            Decoded::Notice(_) => None,
        })
        .collect()
}

/// How many notices are among `decoded`.
fn notices(decoded: &[Decoded]) -> usize {
    decoded
        .iter()
        .filter(|each| matches!(each, Decoded::Notice(_)))
        .count()
}

/// Where a cut of `text` at `bound` bytes falls: the bound itself, or the nearest character
/// boundary below it.
fn cut_at(text: &str, bound: usize) -> usize {
    let mut cut = bound.min(text.len());
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    cut
}

/// The item of a text `whole` that the bound cuts: its start up to the bound, and the count of
/// every byte left out.
fn cut_item(kind: &'static str, whole: &str) -> Decoded {
    let cut = cut_at(whole, MAX_ENTRY_TEXT_BYTES);
    item_cut(
        kind,
        &whole[..cut],
        u64::try_from(whole.len() - cut).unwrap_or(u64::MAX),
    )
}

/// KR-REQ-12.27: message chunks that arrive one after another are joined into one message, and its
/// item is given when the message ends, not before.
#[test]
fn kr_req_12_27_message_chunks_join_into_one_item_when_the_message_ends() {
    let delivered = delivered!([chunk("Hel"), chunk("lo "), chunk("world")]);
    let mut decoder = Decoder::new();
    for update in &delivered {
        let given = decoder.decode(update, false);
        assert!(
            given.is_empty(),
            "no item while the message is open: {given:?}"
        );
    }
    assert_eq!(
        decoder.open_message_bytes(),
        "Hello world".len(),
        "the three chunks are one open message"
    );
    assert_eq!(decoder.finish_turn(), [item("message", "Hello world")]);
}

/// KR-REQ-12.27: a message longer than the log's bound for one entry keeps its start, cut at a
/// character boundary; once one byte is left out no later chunk is appended, not even one that
/// would fit, and the item counts every byte left out, the bytes of the chunks that arrive after
/// the message is full among them.
#[test]
fn kr_req_12_27_a_message_is_cut_at_the_bound_and_counts_every_byte_it_left_out() {
    // Two ASCII bytes and characters of three bytes fill all but two bytes of the bound; the next
    // character does not fit; an ASCII chunk of one byte that follows would fit the gap.
    let fills = format!("ab{}", "€".repeat((MAX_ENTRY_TEXT_BYTES - 2) / 3));
    let delivered = delivered!([chunk(&fills), chunk("€"), chunk("x"), chunk("more text")]);
    let all = format!("{fills}€xmore text");
    assert!(
        !all.is_char_boundary(MAX_ENTRY_TEXT_BYTES),
        "a character stands across the bound"
    );
    let cut = cut_at(&all, MAX_ENTRY_TEXT_BYTES);
    assert_eq!(
        &all[..cut],
        fills,
        "the text that fits ends before that character"
    );
    assert!(
        MAX_ENTRY_TEXT_BYTES - cut >= 1,
        "the gap before the bound would take the one byte of \"x\""
    );
    let mut decoder = Decoder::new();
    for update in &delivered {
        let given = decoder.decode(update, false);
        assert!(
            given.is_empty(),
            "no item while the message is open: {given:?}"
        );
        assert!(
            decoder.open_message_bytes() <= MAX_ENTRY_TEXT_BYTES,
            "the open message never holds more than the bound"
        );
    }
    assert_eq!(
        decoder.finish_turn(),
        [item_cut("message", &all[..cut], (all.len() - cut) as u64)],
        "the item is the start of the message and every byte left out is counted"
    );
}

/// KR-REQ-12.27: a tool call ends the message before it, so the message's item comes first, and
/// the message after the call starts afresh.
#[test]
fn kr_req_12_27_a_tool_call_ends_the_message_before_it_and_the_next_starts_afresh() {
    let delivered = delivered!([
        chunk("one"),
        call("call_1", "pending", "read", "Read config"),
        chunk("two"),
    ]);
    let mut decoder = Decoder::new();
    let mut given = decode_all(&mut decoder, &delivered);
    given.extend(decoder.finish_turn());
    assert_eq!(
        shown(&given),
        [
            ("message", "one"),
            ("tool.call", "pending | read | Read config"),
            ("message", "two"),
        ],
        "the message, the call and the next message, in that order"
    );
}

/// KR-REQ-12.27: a tool call is shown with its status, kind and title, in that order; it stays
/// open through its updates, and an update that carries a title or a kind sets it and keeps the
/// rest; a title change is an item, a change of the kind alone is not, and a terminal status ends
/// the call and gives the kind `tool.finished` for `completed` and `tool.failed` for `failed`.
#[test]
fn kr_req_12_27_a_tool_call_stays_open_until_a_terminal_status() {
    let id = |text: &str| json!(text);
    let delivered = delivered!([
        call("call_1", "pending", "read", "Read config"),
        tool_update(&id("call_1"), &json!({"status": "in_progress"})),
        tool_update(&id("call_1"), &json!({"title": "Read the config file"})),
        tool_update(&id("call_1"), &json!({"kind": "search"})),
        tool_update(&id("call_1"), &json!({"status": "completed"})),
        call("call_2", "pending", "edit", "Edit it"),
        tool_update(&id("call_2"), &json!({"status": "failed"})),
        call("call_3", "pending", "execute", "Run it"),
        tool_update(&id("call_3"), &json!({"status": "cancelled"})),
    ]);
    let expected: [Option<(&str, &str)>; 9] = [
        Some(("tool.call", "pending | read | Read config")),
        Some(("tool.call", "in_progress | read | Read config")),
        Some(("tool.call", "in_progress | read | Read the config file")),
        None,
        Some(("tool.finished", "completed | search | Read the config file")),
        Some(("tool.call", "pending | edit | Edit it")),
        Some(("tool.failed", "failed | edit | Edit it")),
        Some(("tool.call", "pending | execute | Run it")),
        Some(("tool.call", "cancelled | execute | Run it")),
    ];
    let open = [1, 1, 1, 1, 0, 1, 0, 1, 0];
    let mut decoder = Decoder::new();
    for (index, update) in delivered.iter().enumerate() {
        let given = decoder.decode(update, false);
        assert_eq!(
            shown(&given),
            expected[index].into_iter().collect::<Vec<_>>(),
            "the item of update {index}"
        );
        assert_eq!(
            decoder.open_tool_calls(),
            open[index],
            "the calls open after update {index}"
        );
    }
}

/// KR-REQ-12.27: 256 tool calls are held open at most; a 257th is shown with a notice and kept
/// nowhere, no record is dropped to make room, and each of the first 256 still ends at its own
/// terminal status.
#[test]
fn kr_req_12_27_the_257th_open_tool_call_is_shown_and_not_kept() {
    let mut sent: Vec<Value> = (0..=MAX_OPEN_TOOL_CALLS)
        .map(|number| call(&format!("call_{number}"), "pending", "read", "Read"))
        .collect();
    sent.extend((0..MAX_OPEN_TOOL_CALLS).map(|number| {
        tool_update(
            &json!(format!("call_{number}")),
            &json!({"status": "completed"}),
        )
    }));
    let delivered = delivered!(sent);
    let mut decoder = Decoder::new();
    for update in &delivered[..MAX_OPEN_TOOL_CALLS] {
        let given = decoder.decode(update, false);
        assert_eq!(
            items(&given).len(),
            1,
            "each of the first 256 calls is shown"
        );
        assert_eq!(notices(&given), 0, "and none has a notice");
    }
    assert_eq!(decoder.open_tool_calls(), MAX_OPEN_TOOL_CALLS);
    let over = decoder.decode(&delivered[MAX_OPEN_TOOL_CALLS], false);
    assert_eq!(
        over,
        [
            item("tool.call", "pending | read | Read"),
            Decoded::Notice(TOO_MANY)
        ],
        "its item, then the notice that too many are open"
    );
    assert_eq!(
        decoder.open_tool_calls(),
        MAX_OPEN_TOOL_CALLS,
        "no record is kept for it and none is dropped for it"
    );
    for (step, update) in delivered[MAX_OPEN_TOOL_CALLS + 1..].iter().enumerate() {
        let given = decoder.decode(update, false);
        assert_eq!(items(&given).len(), 1, "the end of call {step} is shown");
        assert_eq!(
            decoder.open_tool_calls(),
            MAX_OPEN_TOOL_CALLS - 1 - step,
            "each of the first 256 calls ends, one at a time"
        );
    }
}

/// KR-REQ-12.27: a tool call whose title is over 100 KiB is shown cut at the bound and the bytes
/// left out are counted, in its item and in the item of each later update of it; the record that
/// the decoder keeps holds the id, the status, the kind and the title within the bound together,
/// also when the same id is opened again with another large title.
#[test]
fn kr_req_12_27_a_record_over_the_bound_is_cut_and_counts_what_it_left_out() {
    let title = "€".repeat(34_134);
    let id = json!("call_1");
    let delivered = delivered!([
        call("call_1", "pending", "read", &title),
        tool_update(&id, &json!({"status": "in_progress"})),
    ]);
    assert!(title.len() > 100 * 1024, "the title is over 100 KiB");
    let mut decoder = Decoder::new();
    let first = decoder.decode(&delivered[0], false);
    let first = items(&first);
    assert_eq!(first.len(), 1, "the call is shown");
    let whole = format!("pending | read | {title}");
    assert!(
        first[0].text.len() <= MAX_ENTRY_TEXT_BYTES,
        "the item is cut"
    );
    assert!(
        first[0].text.starts_with("pending | read | "),
        "the status comes first, so the cut cannot hide it"
    );
    assert_eq!(
        first[0].text.len() as u64 + first[0].omitted_text_bytes,
        whole.len() as u64,
        "every byte left out is counted"
    );
    assert!(
        decoder.open_tool_record_bytes() <= MAX_ENTRY_TEXT_BYTES,
        "the record is within the bound"
    );
    assert!(
        decoder.open_tool_record_bytes() > MAX_ENTRY_TEXT_BYTES - 64,
        "and keeps what the bound allows"
    );
    let second = decoder.decode(&delivered[1], false);
    let second = items(&second);
    assert_eq!(second.len(), 1, "the status-only update is shown");
    let whole = format!("in_progress | read | {title}");
    assert!(second[0].text.starts_with("in_progress | read | "));
    assert_eq!(
        second[0].text.len() as u64 + second[0].omitted_text_bytes,
        whole.len() as u64,
        "the bytes the title left out are still counted"
    );
    assert!(decoder.open_tool_record_bytes() <= MAX_ENTRY_TEXT_BYTES);

    let titles = [title.clone(), "x".repeat(100_000), "é".repeat(60_000)];
    let delivered = delivered!([
        call("call_2", "pending", "read", &titles[0]),
        call("call_2", "pending", "read", &titles[1]),
        call("call_2", "pending", "read", &titles[2]),
    ]);
    let mut decoder = Decoder::new();
    for (index, update) in delivered.iter().enumerate() {
        let given = decoder.decode(update, false);
        assert_eq!(items(&given).len(), 1, "call {index} is shown");
        assert_eq!(decoder.open_tool_calls(), 1, "the same id is one record");
        assert!(
            decoder.open_tool_record_bytes() <= MAX_ENTRY_TEXT_BYTES,
            "the bytes stay within the bound after call {index}"
        );
    }
}

/// KR-REQ-12.27: an update whose title differs from the record's only after the start the record
/// kept, with a title of the same length, changes nothing and gives no item.
#[test]
fn kr_req_12_27_a_title_that_differs_only_after_the_kept_start_is_no_change() {
    let first = format!("{}1", "a".repeat(100_000));
    let second = format!("{}2", "a".repeat(100_000));
    let id = json!("call_1");
    let delivered = delivered!([
        call("call_1", "pending", "read", &first),
        tool_update(&id, &json!({"title": second})),
    ]);
    let mut decoder = Decoder::new();
    assert_eq!(items(&decoder.decode(&delivered[0], false)).len(), 1);
    let given = decoder.decode(&delivered[1], false);
    assert!(given.is_empty(), "the kept parts are the same: {given:?}");
    assert_eq!(decoder.open_tool_calls(), 1, "and the record stays");
}

/// KR-REQ-12.27: an id of exactly the longest allowed length opens a record; an id one byte longer
/// is no id, so its call is shown and kept nowhere, with no notice; ids that differ only in their
/// last byte are two calls.
#[test]
fn kr_req_12_27_an_id_is_kept_whole_up_to_its_bound() {
    let longest = "i".repeat(MAX_ID_BYTES);
    let too_long = "i".repeat(MAX_ID_BYTES + 1);
    let near_a = format!("{}a", "n".repeat(199));
    let near_b = format!("{}b", "n".repeat(199));
    let delivered = delivered!([
        call(&longest, "pending", "read", "One"),
        call(&too_long, "pending", "read", "Two"),
        call(&near_a, "pending", "read", "Three"),
        call(&near_b, "pending", "read", "Four"),
    ]);
    let mut decoder = Decoder::new();
    let given = decoder.decode(&delivered[0], false);
    assert_eq!(shown(&given), [("tool.call", "pending | read | One")]);
    assert_eq!(
        decoder.open_tool_calls(),
        1,
        "the longest id opens a record"
    );
    let given = decoder.decode(&delivered[1], false);
    assert_eq!(shown(&given), [("tool.call", "pending | read | Two")]);
    assert_eq!(
        notices(&given),
        0,
        "an id that is too long is no id, with no notice"
    );
    assert_eq!(decoder.open_tool_calls(), 1, "and no record is kept for it");
    decoder.decode(&delivered[2], false);
    decoder.decode(&delivered[3], false);
    assert_eq!(
        decoder.open_tool_calls(),
        3,
        "ids that differ in their last byte are two calls"
    );
}

/// KR-REQ-12.27: a tool call whose id, status and kind alone are more than the bound is shown with
/// a notice that it was too large to keep, and no record is kept, an open one included.
#[test]
fn kr_req_12_27_a_call_too_large_to_keep_is_shown_with_a_notice_and_kept_nowhere() {
    let huge = "k".repeat(MAX_ENTRY_TEXT_BYTES);
    let id = json!("call_2");
    let delivered = delivered!([
        call("call_1", "pending", &huge, "Read"),
        call("call_2", "pending", "read", "Read"),
        tool_update(&id, &json!({"status": "in_progress", "kind": huge})),
    ]);
    let mut decoder = Decoder::new();
    let given = decoder.decode(&delivered[0], false);
    assert_eq!(
        given,
        [
            cut_item("tool.call", &format!("pending | {huge} | Read")),
            Decoded::Notice(TOO_LARGE)
        ],
        "the call is shown cut at the bound, then the notice"
    );
    assert_eq!(decoder.open_tool_calls(), 0, "and no record is kept");
    assert_eq!(decoder.open_tool_record_bytes(), 0);
    assert_eq!(items(&decoder.decode(&delivered[1], false)).len(), 1);
    assert_eq!(decoder.open_tool_calls(), 1, "an ordinary call is kept");
    let given = decoder.decode(&delivered[2], false);
    assert_eq!(
        given,
        [
            cut_item("tool.call", &format!("in_progress | {huge} | Read")),
            Decoded::Notice(TOO_LARGE)
        ],
        "the update is shown cut at the bound, then the notice"
    );
    assert_eq!(
        decoder.open_tool_calls(),
        0,
        "the record the update made too large is removed"
    );
}

/// KR-REQ-12.27: a tool call that ends at once, and an update that ends an open call, are shown
/// alone when their id, status and kind are more than the bound, at any size: a call that ended
/// keeps no record that a later update could join, so there is no notice, and no record stays.
#[test]
fn kr_req_12_27_a_call_that_ends_is_shown_alone_whatever_its_size() {
    let huge = "k".repeat(MAX_ENTRY_TEXT_BYTES);
    let just_over = "k".repeat(MAX_ENTRY_TEXT_BYTES - "call_3completed".len() + 1);
    let id = json!("call_2");
    let delivered = delivered!([
        call("call_1", "completed", &huge, "Read"),
        call("call_2", "pending", "read", "Read"),
        tool_update(&id, &json!({"status": "completed", "kind": huge})),
        call("call_3", "completed", &just_over, ""),
    ]);
    let expected = [cut_item(
        "tool.finished",
        &format!("completed | {huge} | Read"),
    )];
    let mut decoder = Decoder::new();
    assert_eq!(
        decoder.decode(&delivered[0], false),
        expected,
        "the call that ends at once is shown alone"
    );
    assert_eq!(decoder.open_tool_calls(), 0, "and no record stays");
    assert_eq!(items(&decoder.decode(&delivered[1], false)).len(), 1);
    assert_eq!(decoder.open_tool_calls(), 1, "an ordinary call is kept");
    assert_eq!(
        decoder.decode(&delivered[2], false),
        expected,
        "the update that ends it is shown alone"
    );
    assert_eq!(decoder.open_tool_calls(), 0, "and the record is removed");
    assert_eq!(decoder.open_tool_record_bytes(), 0);
    assert_eq!(
        decoder.decode(&delivered[3], false),
        [item("tool.finished", &format!("completed | {just_over}"))],
        "a call whose id, status and kind are one byte over the bound is shown whole and alone"
    );
    assert_eq!(decoder.open_tool_calls(), 0, "and no record stays for it");
}

/// KR-REQ-12.27: a title that the bound leaves no room for, after the id, the status and the kind,
/// adds no separator to the item's text; the bytes of the title are still counted in the item.
#[test]
fn kr_req_12_27_a_title_cut_to_nothing_leaves_no_separator_and_keeps_its_count() {
    let kind = "k".repeat(MAX_ENTRY_TEXT_BYTES - "call_1pending".len());
    let id = json!("call_1");
    let delivered = delivered!([
        call("call_1", "pending", &kind, "t"),
        tool_update(&id, &json!({"title": "uu"})),
    ]);
    let mut decoder = Decoder::new();
    assert_eq!(items(&decoder.decode(&delivered[0], false)).len(), 1);
    assert_eq!(decoder.open_tool_calls(), 1, "the record is kept");
    assert_eq!(
        decoder.open_tool_record_bytes(),
        MAX_ENTRY_TEXT_BYTES,
        "the id, the status and the kind fill the bound and leave no room for the title"
    );
    assert_eq!(
        decoder.decode(&delivered[1], false),
        [item_cut("tool.call", &format!("pending | {kind}"), 2)],
        "the text ends with the kind, and the item counts both bytes of the title"
    );
}

/// KR-REQ-12.27: an update that carries a longer kind alone gives no item and ends no message,
/// though the kind leaves less room and cuts the kept title again; the record keeps the cut and
/// the count, and the next item shows the count.
#[test]
fn kr_req_12_27_a_longer_kind_alone_cuts_the_kept_title_and_gives_no_item() {
    let kind = "k".repeat(MAX_ENTRY_TEXT_BYTES - 14);
    let longer = "k".repeat(MAX_ENTRY_TEXT_BYTES - 13);
    let id = json!("call_1");
    let delivered = delivered!([
        call("call_1", "pending", &kind, "t"),
        chunk("m"),
        tool_update(&id, &json!({"kind": longer})),
        tool_update(&id, &json!({"status": "failed"})),
    ]);
    let mut decoder = Decoder::new();
    assert_eq!(
        decoder.decode(&delivered[0], false),
        [item("tool.call", &format!("pending | {kind} | t"))],
        "the call is shown whole"
    );
    assert_eq!(decoder.open_tool_calls(), 1);
    assert_eq!(
        decoder.open_tool_record_bytes(),
        MAX_ENTRY_TEXT_BYTES,
        "the record holds the title, which fills the last byte"
    );
    assert!(decoder.decode(&delivered[1], false).is_empty());
    let given = decoder.decode(&delivered[2], false);
    assert!(given.is_empty(), "a kind alone gives no item: {given:?}");
    assert_eq!(
        decoder.open_message_bytes(),
        1,
        "and the message stays open"
    );
    assert_eq!(decoder.open_tool_calls(), 1, "the call stays open");
    assert_eq!(
        decoder.open_tool_record_bytes(),
        MAX_ENTRY_TEXT_BYTES,
        "the longer kind took the title's last byte, and the record is within the bound"
    );
    assert_eq!(
        decoder.decode(&delivered[3], false),
        [
            item("message", "m"),
            item_cut("tool.failed", &format!("failed | {longer}"), 1)
        ],
        "the next item follows the message's, shows the new kind and counts the byte cut"
    );
    assert_eq!(
        decoder.open_tool_calls(),
        0,
        "and the failed call is closed"
    );
}

/// KR-REQ-12.27: an update for a call that is not open, whether its id is unknown, not a string or
/// missing, is shown from the parts it carries, and opens nothing; an update of the kind alone for
/// such a call gives nothing and ends no message.
#[test]
fn kr_req_12_27_an_update_for_a_call_that_is_not_open_is_shown_and_opens_nothing() {
    let delivered = delivered!([
        tool_update(&json!("never_opened"), &json!({"status": "in_progress"})),
        tool_update(
            &json!(7),
            &json!({"status": "in_progress", "title": "Number id"})
        ),
        json!({"sessionUpdate": "tool_call_update", "title": "No id"}),
    ]);
    let texts = ["in_progress", "in_progress | Number id", "No id"];
    let mut decoder = Decoder::new();
    for (index, update) in delivered.iter().enumerate() {
        let given = decoder.decode(update, false);
        assert_eq!(
            shown(&given),
            [("tool.call", texts[index])],
            "the item of update {index}"
        );
        assert_eq!(notices(&given), 0, "no notice for update {index}");
        assert_eq!(decoder.open_tool_calls(), 0, "no record for update {index}");
    }

    let delivered = delivered!([
        chunk("m"),
        tool_update(&json!("never_opened"), &json!({"kind": "search"})),
        json!({"sessionUpdate": "tool_call_update", "kind": "search"}),
    ]);
    let mut decoder = Decoder::new();
    assert!(decoder.decode(&delivered[0], false).is_empty());
    for (index, update) in delivered[1..].iter().enumerate() {
        let given = decoder.decode(update, false);
        assert!(
            given.is_empty(),
            "a kind alone is nothing to show ({index}): {given:?}"
        );
        assert_eq!(decoder.open_tool_calls(), 0, "no record for update {index}");
        assert_eq!(
            decoder.open_message_bytes(),
            1,
            "and the message stays open"
        );
    }
}

/// KR-REQ-12.27: a tool call with no usable id (missing, a number or empty) is shown and kept
/// nowhere.
#[test]
fn kr_req_12_27_a_call_with_no_usable_id_is_shown_and_kept_nowhere() {
    let delivered = delivered!([
        json!({"sessionUpdate": "tool_call", "title": "No id", "kind": "read",
            "status": "pending"}),
        json!({"sessionUpdate": "tool_call", "toolCallId": 7, "title": "Number id",
            "kind": "read", "status": "pending"}),
        json!({"sessionUpdate": "tool_call", "toolCallId": "", "title": "Empty id",
            "kind": "read", "status": "pending"}),
    ]);
    let texts = [
        "pending | read | No id",
        "pending | read | Number id",
        "pending | read | Empty id",
    ];
    let mut decoder = Decoder::new();
    for (index, update) in delivered.iter().enumerate() {
        let given = decoder.decode(update, false);
        assert_eq!(
            shown(&given),
            [("tool.call", texts[index])],
            "the item of call {index}"
        );
        assert_eq!(notices(&given), 0, "no notice for call {index}");
        assert_eq!(decoder.open_tool_calls(), 0, "no record for call {index}");
    }
}

/// KR-REQ-12.27: a tool call that opens again under an id that is already open replaces the record
/// and is not a new call, also when 256 calls are open; a later update shows the new values.
#[test]
fn kr_req_12_27_a_repeated_call_id_replaces_the_record_and_is_not_a_new_call() {
    let id = json!("call_1");
    let delivered = delivered!([
        call("call_1", "pending", "read", "First"),
        call("call_1", "in_progress", "edit", "Second"),
        tool_update(&id, &json!({"status": "completed"})),
    ]);
    let mut decoder = Decoder::new();
    let first = decoder.decode(&delivered[0], false);
    assert_eq!(shown(&first), [("tool.call", "pending | read | First")]);
    let second = decoder.decode(&delivered[1], false);
    assert_eq!(
        shown(&second),
        [("tool.call", "in_progress | edit | Second")]
    );
    assert_eq!(decoder.open_tool_calls(), 1, "the repeat is the same call");
    let third = decoder.decode(&delivered[2], false);
    assert_eq!(
        shown(&third),
        [("tool.finished", "completed | edit | Second")],
        "the record holds the values of the repeat"
    );

    let mut full: Vec<Value> = (0..MAX_OPEN_TOOL_CALLS)
        .map(|number| call(&format!("call_{number}"), "pending", "read", "Read"))
        .collect();
    full.push(call("call_7", "in_progress", "edit", "Again"));
    let delivered = delivered!(full);
    let mut decoder = Decoder::new();
    for update in &delivered[..MAX_OPEN_TOOL_CALLS] {
        decoder.decode(update, false);
    }
    assert_eq!(decoder.open_tool_calls(), MAX_OPEN_TOOL_CALLS);
    let repeat = decoder.decode(&delivered[MAX_OPEN_TOOL_CALLS], false);
    assert_eq!(
        shown(&repeat),
        [("tool.call", "in_progress | edit | Again")]
    );
    assert_eq!(notices(&repeat), 0, "a repeat is not too many calls");
    assert_eq!(decoder.open_tool_calls(), MAX_OPEN_TOOL_CALLS);
}

/// KR-REQ-12.27: a tool call whose own status is terminal is shown, with the kind `tool.finished`
/// for `completed`, and no record is kept; it removes an open record under the same id.
#[test]
fn kr_req_12_27_a_tool_call_that_is_terminal_at_once_is_shown_and_kept_nowhere() {
    let delivered = delivered!([
        call("call_1", "completed", "read", "Read config"),
        call("call_2", "pending", "read", "Read"),
        call("call_2", "failed", "read", "Read"),
    ]);
    let mut decoder = Decoder::new();
    let given = decoder.decode(&delivered[0], false);
    assert_eq!(
        shown(&given),
        [("tool.finished", "completed | read | Read config")]
    );
    assert_eq!(decoder.open_tool_calls(), 0, "no record is kept");
    decoder.decode(&delivered[1], false);
    assert_eq!(decoder.open_tool_calls(), 1, "an open record");
    let given = decoder.decode(&delivered[2], false);
    assert_eq!(shown(&given), [("tool.failed", "failed | read | Read")]);
    assert_eq!(
        decoder.open_tool_calls(),
        0,
        "a terminal call removes the open record under its id"
    );
}

/// KR-REQ-12.27: a tool call with no usable status, kind or title gives no item, and an open
/// message stays open.
#[test]
fn kr_req_12_27_a_tool_call_with_nothing_to_show_gives_no_item() {
    let delivered = delivered!([
        chunk("a"),
        json!({"sessionUpdate": "tool_call", "toolCallId": "call_1"}),
        json!({"sessionUpdate": "tool_call", "toolCallId": "call_2", "status": 7,
            "kind": "", "title": null}),
        chunk("b"),
    ]);
    let mut decoder = Decoder::new();
    assert!(decoder.decode(&delivered[0], false).is_empty());
    for update in &delivered[1..3] {
        let given = decoder.decode(update, false);
        assert!(given.is_empty(), "nothing to show: {given:?}");
    }
    assert_eq!(decoder.open_message_bytes(), 1, "the message stays open");
    assert!(decoder.decode(&delivered[3], false).is_empty());
    assert_eq!(decoder.finish_turn(), [item("message", "ab")]);
}

/// KR-REQ-12.27: an update of an open call that carries neither a status nor a title, or only the
/// record's own status or title, gives nothing and leaves the message open; the message's one item
/// holds the text from before and after.
#[test]
fn kr_req_12_27_an_update_with_nothing_to_show_gives_nothing_and_leaves_the_message_open() {
    let id = json!("call_1");
    let delivered = delivered!([
        call("call_1", "pending", "read", "Read config"),
        chunk("m"),
        tool_update(
            &id,
            &json!({"content": [{"type": "content", "content": {"type": "text", "text": "ok"}}]})
        ),
        chunk("n"),
        tool_update(&id, &json!({"status": "pending"})),
        chunk("o"),
        tool_update(&id, &json!({"title": "Read config"})),
        tool_update(&id, &json!({"status": "completed"})),
    ]);
    let mut decoder = Decoder::new();
    decoder.decode(&delivered[0], false);
    assert!(decoder.decode(&delivered[1], false).is_empty());
    let nothing = decoder.decode(&delivered[2], false);
    assert!(nothing.is_empty(), "no status and no title: {nothing:?}");
    assert_eq!(decoder.open_message_bytes(), 1, "the message stays open");
    assert!(decoder.decode(&delivered[3], false).is_empty());
    let same_status = decoder.decode(&delivered[4], false);
    assert!(
        same_status.is_empty(),
        "the record's own status: {same_status:?}"
    );
    assert_eq!(decoder.open_message_bytes(), 2, "the message stays open");
    assert!(decoder.decode(&delivered[5], false).is_empty());
    let same_title = decoder.decode(&delivered[6], false);
    assert!(
        same_title.is_empty(),
        "the record's own title: {same_title:?}"
    );
    assert_eq!(decoder.open_tool_calls(), 1, "the record stays");
    let done = decoder.decode(&delivered[7], false);
    assert_eq!(
        shown(&done),
        [
            ("message", "mno"),
            ("tool.finished", "completed | read | Read config"),
        ],
        "the message holds the text from before and after, and the record is intact"
    );
}

/// KR-REQ-12.27: a plan becomes one item with a line for each entry, its status and then its
/// content, in the agent's order; the priority is not shown.
#[test]
fn kr_req_12_27_a_plan_becomes_one_item_with_a_line_for_each_entry() {
    let delivered = delivered!([plan(&json!([
        {"content": "Read the file", "priority": "high", "status": "completed"},
        {"content": "Change it", "priority": "high", "status": "in_progress"},
        {"content": "Run the tests", "priority": "medium", "status": "pending"},
    ]))]);
    let mut decoder = Decoder::new();
    let given = decoder.decode(&delivered[0], false);
    assert_eq!(
        shown(&given),
        [(
            "plan",
            "completed: Read the file\nin_progress: Change it\npending: Run the tests"
        )]
    );
    assert_eq!(notices(&given), 0, "a plan is shown, not dropped");
}

/// KR-REQ-12.27: a plan line has what its entry has, the content alone or the status alone; an
/// entry with neither, or one that is not an object, gives no line; a plan with no line gives
/// nothing at all and ends no message; `entries` that is not an array gives a notice.
#[test]
fn kr_req_12_27_a_plan_line_has_what_the_entry_has() {
    let delivered = delivered!([
        plan(&json!([
            {"content": "Only content"},
            "a string",
            7,
            {"priority": "high"},
            {"status": "pending"},
            {"status": "pending", "content": "Both"},
        ])),
        chunk("m"),
        plan(&json!([])),
        plan(&json!(["a string", {"priority": "low"}])),
        plan(&json!("not an array")),
        json!({"sessionUpdate": "plan"}),
    ]);
    let mut decoder = Decoder::new();
    let first = decoder.decode(&delivered[0], false);
    assert_eq!(
        shown(&first),
        [("plan", "Only content\npending\npending: Both")],
        "a missing part leaves no placeholder and what has no part leaves no line"
    );
    assert!(decoder.decode(&delivered[1], false).is_empty());
    for (index, update) in delivered[2..4].iter().enumerate() {
        let given = decoder.decode(update, false);
        assert!(
            given.is_empty(),
            "a plan with no line gives nothing ({index}): {given:?}"
        );
        assert_eq!(
            decoder.open_message_bytes(),
            1,
            "and the message stays open"
        );
    }
    for update in &delivered[4..] {
        let given = decoder.decode(update, false);
        assert_eq!(
            given,
            [Decoded::Notice(NOT_SHOWN)],
            "a plan with no list of entries: {update}"
        );
        assert_eq!(
            decoder.open_message_bytes(),
            1,
            "and the message stays open"
        );
    }
}

/// KR-REQ-12.27: a plan longer than the bound for one entry is cut at a character boundary and
/// counts every byte it left out, the line feeds among them.
#[test]
fn kr_req_12_27_a_plan_over_the_bound_is_cut_and_counts_what_it_left_out() {
    let content = "€".repeat(33);
    let entries: Vec<Value> = (0..700)
        .map(|_| json!({"status": "pending", "content": content}))
        .collect();
    let delivered = delivered!([plan(&Value::Array(entries))]);
    let lines: Vec<String> = (0..700).map(|_| format!("pending: {content}")).collect();
    let all = lines.join("\n");
    assert!(
        all.len() > MAX_ENTRY_TEXT_BYTES,
        "the plan is over the bound"
    );
    let cut = cut_at(&all, MAX_ENTRY_TEXT_BYTES);
    let mut decoder = Decoder::new();
    assert_eq!(
        decoder.decode(&delivered[0], false),
        [item_cut("plan", &all[..cut], (all.len() - cut) as u64)]
    );
}

/// KR-REQ-12.27: the agent's report of its mode is shown as the id it gave, and a message that
/// reads like a mode report is message text and nothing more.
#[test]
fn kr_req_12_27_the_mode_report_is_shown_and_message_text_is_never_read_for_a_mode() {
    let delivered = delivered!([mode(&json!("yolo")), chunk("[MODE_UPDATE] yolo")]);
    let mut decoder = Decoder::new();
    let report = decoder.decode(&delivered[0], false);
    assert_eq!(shown(&report), [("mode", "yolo")]);
    assert_eq!(notices(&report), 0);
    let message = decoder.decode(&delivered[1], false);
    assert!(message.is_empty(), "a chunk is held, not read: {message:?}");
    assert_eq!(
        decoder.finish_turn(),
        [item("message", "[MODE_UPDATE] yolo")],
        "the text is a message and nothing more"
    );
}

/// KR-REQ-12.27: a mode report whose id is a number, missing, empty or null is dropped with one
/// notice and nothing else.
#[test]
fn kr_req_12_27_a_mode_report_with_no_usable_id_is_dropped_with_a_notice() {
    let delivered = delivered!([
        chunk("a"),
        mode(&json!(7)),
        json!({"sessionUpdate": "current_mode_update"}),
        mode(&json!("")),
        mode(&Value::Null),
        chunk("b"),
    ]);
    let mut decoder = Decoder::new();
    assert!(decoder.decode(&delivered[0], false).is_empty());
    for update in &delivered[1..5] {
        let given = decoder.decode(update, false);
        assert_eq!(
            given,
            [Decoded::Notice(NOT_SHOWN)],
            "the one notice and no item for {update}"
        );
    }
    assert!(decoder.decode(&delivered[5], false).is_empty());
    assert_eq!(
        decoder.finish_turn(),
        [item("message", "ab")],
        "the open message was not ended"
    );
}

/// KR-REQ-12.27: each of the five kinds of update that are not shown gives nothing, with no
/// notice, and changes nothing: the records stay and a later chunk joins the open message.
#[test]
fn kr_req_12_27_the_silent_kinds_give_nothing_and_change_nothing() {
    let mut sent = vec![call("call_1", "pending", "read", "Read config"), chunk("a")];
    sent.extend(
        SILENT_KINDS
            .iter()
            .map(|kind| json!({"sessionUpdate": kind, "content": {"type": "text", "text": "x"}})),
    );
    sent.push(chunk("b"));
    let delivered = delivered!(sent);
    let mut decoder = Decoder::new();
    decoder.decode(&delivered[0], false);
    assert!(decoder.decode(&delivered[1], false).is_empty());
    for update in &delivered[2..2 + SILENT_KINDS.len()] {
        let given = decoder.decode(update, false);
        assert!(given.is_empty(), "nothing for {update}: {given:?}");
        assert_eq!(decoder.open_message_bytes(), 1, "the message stays open");
        assert_eq!(decoder.open_tool_calls(), 1, "and the record stays");
    }
    assert!(
        decoder
            .decode(&delivered[delivered.len() - 1], false)
            .is_empty()
    );
    assert_eq!(
        decoder.finish_turn(),
        [item("message", "ab")],
        "a later chunk joins the message"
    );
}

/// KR-REQ-12.27: a message of the person ends the agent's open message, whose item is given, and
/// nothing else: the person's text is not shown, the records stay, and a later chunk opens a new
/// message.
#[test]
fn kr_req_12_27_a_message_of_the_person_ends_the_agents_message() {
    let delivered = delivered!([
        call("call_1", "pending", "read", "Read config"),
        chunk("a"),
        json!({"sessionUpdate": "user_message_chunk",
            "content": {"type": "text", "text": "the person's words"}}),
        chunk("b"),
    ]);
    let mut decoder = Decoder::new();
    decoder.decode(&delivered[0], false);
    assert!(decoder.decode(&delivered[1], false).is_empty());
    let ended = decoder.decode(&delivered[2], false);
    assert_eq!(
        ended,
        [item("message", "a")],
        "the open message ends, and no more"
    );
    assert_eq!(decoder.open_tool_calls(), 1, "the records stay");
    assert_eq!(decoder.open_message_bytes(), 0);
    assert!(decoder.decode(&delivered[3], false).is_empty());
    assert_eq!(
        decoder.finish_turn(),
        [item("message", "b")],
        "a later chunk opens a new message"
    );
}

/// KR-REQ-12.27: an update of a kind that is not known, or that is not an update at all, is
/// dropped with exactly one notice and no item; the message that was open stays open and decoding
/// goes on. A name that only starts like a silent kind is not that kind.
#[test]
fn kr_req_12_27_an_update_that_cannot_be_shown_is_dropped_with_one_notice() {
    let dropped = [
        json!({"sessionUpdate": "plan_update"}),
        json!({"sessionUpdate": "session_message_chunk"}),
        json!({"sessionUpdate": "a_kind_never_heard_of"}),
        json!({"sessionUpdate": "agent_thought_chunks"}),
        json!({"content": {"type": "text", "text": "no kind"}}),
        json!({"sessionUpdate": 7}),
        json!({"sessionUpdate": ""}),
        json!("a string"),
        Value::Null,
    ];
    let mut sent = vec![chunk("a")];
    sent.extend(dropped);
    sent.push(chunk("b"));
    let delivered = delivered!(sent);
    let mut decoder = Decoder::new();
    assert!(decoder.decode(&delivered[0], false).is_empty());
    for update in &delivered[1..delivered.len() - 1] {
        let given = decoder.decode(update, false);
        assert_eq!(
            given,
            [Decoded::Notice(NOT_SHOWN)],
            "the one notice and no item for {update}"
        );
        assert_eq!(decoder.open_message_bytes(), 1, "the message stays open");
    }
    assert!(
        decoder
            .decode(&delivered[delivered.len() - 1], false)
            .is_empty()
    );
    assert_eq!(
        decoder.finish_turn(),
        [item("message", "ab")],
        "decoding went on and a later chunk joined"
    );
}

/// KR-REQ-12.27: a message chunk whose block is not text, whatever members it has, gives a notice;
/// nothing is appended, no item is made, and an open message stays open.
#[test]
fn kr_req_12_27_a_message_part_that_is_not_text_is_dropped_with_a_notice() {
    let image = json!({"sessionUpdate": "agent_message_chunk",
        "content": {"type": "image", "data": "aGk=", "mimeType": "image/png", "text": "marker"}});
    let delivered = delivered!([
        chunk("a"),
        image.clone(),
        json!({"sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": 7}}),
        json!({"sessionUpdate": "agent_message_chunk"}),
        chunk("b"),
    ]);
    let mut decoder = Decoder::new();
    assert!(decoder.decode(&delivered[0], false).is_empty());
    for update in &delivered[1..4] {
        let given = decoder.decode(update, false);
        assert_eq!(
            given,
            [Decoded::Notice(NOT_TEXT)],
            "the one notice and no item for {update}"
        );
        assert_eq!(decoder.open_message_bytes(), 1, "nothing is appended");
    }
    assert!(decoder.decode(&delivered[4], false).is_empty());
    assert_eq!(
        decoder.finish_turn(),
        [item("message", "ab")],
        "the marker of the image is not in the message"
    );

    let alone = delivered!([image]);
    let mut decoder = Decoder::new();
    let given = decoder.decode(&alone[0], false);
    assert_eq!(
        given,
        [Decoded::Notice(NOT_TEXT)],
        "the one notice and no item for an image with no message"
    );
    assert_eq!(
        decoder.open_message_bytes(),
        0,
        "no message is opened for it"
    );
    assert!(decoder.finish_turn().is_empty(), "and none ends");
}

/// KR-REQ-12.27: a text block whose text is empty gives nothing at all: no notice, no message
/// opened, and its id is not read.
#[test]
fn kr_req_12_27_an_empty_chunk_gives_nothing_and_opens_nothing() {
    let delivered = delivered!([
        chunk_in("", json!("m1")),
        chunk_in("a", json!("m1")),
        chunk_in("", json!("m2")),
        chunk_in("b", json!("m1")),
    ]);
    let mut decoder = Decoder::new();
    let given = decoder.decode(&delivered[0], false);
    assert!(given.is_empty(), "an empty chunk gives nothing: {given:?}");
    assert_eq!(decoder.open_message_bytes(), 0, "and opens no message");
    assert!(decoder.finish_turn().is_empty(), "so none ends");
    assert!(decoder.decode(&delivered[1], false).is_empty());
    let given = decoder.decode(&delivered[2], false);
    assert!(
        given.is_empty(),
        "an empty chunk with a new id gives nothing: {given:?}"
    );
    assert!(decoder.decode(&delivered[3], false).is_empty());
    assert_eq!(
        decoder.finish_turn(),
        [item("message", "ab")],
        "the id of the empty chunk was not read, so the message went on"
    );
}

/// KR-REQ-12.27: chunks that carry the same message id are one message and a different id starts a
/// new one; a chunk with no usable id (missing, null, a number, empty, or longer than the id
/// bound) joins the open message; a message with no id takes the first usable id it meets.
#[test]
fn kr_req_12_27_a_changed_message_id_starts_a_new_message() {
    let delivered = delivered!([
        chunk_in("a", json!("m1")),
        chunk("b"),
        chunk_in("c", json!("m1")),
        chunk_in("d", json!("m2")),
        chunk_in("e", Value::Null),
        chunk_in("f", json!(7)),
        chunk_in("g", json!("")),
    ]);
    let mut decoder = Decoder::new();
    let mut given = decode_all(&mut decoder, &delivered);
    assert_eq!(
        shown(&given),
        [("message", "abc")],
        "the new id ended the first message"
    );
    given = decoder.finish_turn();
    assert_eq!(
        shown(&given),
        [("message", "defg")],
        "the chunks with no usable id joined the second"
    );

    let delivered = delivered!([
        chunk("x"),
        chunk_in("y", json!("m3")),
        chunk_in("z", json!("m4")),
    ]);
    let mut decoder = Decoder::new();
    let given = decode_all(&mut decoder, &delivered);
    assert_eq!(
        shown(&given),
        [("message", "xy")],
        "a message with no id took the first id it met, and a different one ended it"
    );
    assert_eq!(shown(&decoder.finish_turn()), [("message", "z")]);

    let too_long = json!("i".repeat(MAX_ID_BYTES + 1));
    let delivered = delivered!([chunk_in("a", json!("m1")), chunk_in("b", too_long)]);
    let mut decoder = Decoder::new();
    let given = decode_all(&mut decoder, &delivered);
    assert!(
        given.is_empty(),
        "an id that is too long is no id: {given:?}"
    );
    assert_eq!(shown(&decoder.finish_turn()), [("message", "ab")]);
}

/// KR-REQ-12.27: ending the open message gives its item and keeps every open tool call; a later
/// chunk opens a new message; with no message open it gives nothing.
#[test]
fn kr_req_12_27_ending_the_message_gives_its_item_and_keeps_the_calls() {
    let delivered = delivered!([
        call("call_1", "pending", "read", "Read config"),
        chunk("a"),
        chunk("b"),
    ]);
    let mut decoder = Decoder::new();
    decoder.decode(&delivered[0], false);
    assert!(decoder.decode(&delivered[1], false).is_empty());
    assert_eq!(
        decoder.end_message(),
        Some(Item {
            kind: "message",
            text: "a".to_owned(),
            omitted_text_bytes: 0,
        })
    );
    assert_eq!(decoder.open_tool_calls(), 1, "the call stays open");
    assert_eq!(decoder.open_message_bytes(), 0, "and no message is open");
    assert_eq!(
        decoder.end_message(),
        None,
        "with no message open it gives nothing"
    );
    assert!(decoder.decode(&delivered[2], false).is_empty());
    assert_eq!(
        decoder.finish_turn(),
        [item("message", "b")],
        "a later chunk opens a new message"
    );
}

/// KR-REQ-12.27: a message, a plan and a message are three items in that order, and so are a
/// message, a mode report and a message.
#[test]
fn kr_req_12_27_a_plan_or_a_mode_report_ends_the_message_before_it() {
    let delivered = delivered!([
        chunk("one"),
        plan(&json!([{"status": "pending", "content": "Step"}])),
        chunk("two"),
        mode(&json!("yolo")),
        chunk("three"),
    ]);
    let mut decoder = Decoder::new();
    let mut given = decode_all(&mut decoder, &delivered);
    given.extend(decoder.finish_turn());
    assert_eq!(
        shown(&given),
        [
            ("message", "one"),
            ("plan", "pending: Step"),
            ("message", "two"),
            ("mode", "yolo"),
            ("message", "three"),
        ]
    );
}

/// KR-REQ-12.27: each carriage return and each line feed in a tool call's status, kind and title
/// and in a plan line's status and content becomes one space; a message's text and a mode id are
/// not changed.
#[test]
fn kr_req_12_27_line_breaks_in_a_shown_line_become_spaces() {
    let delivered = delivered!([
        call(
            "call_1",
            "in\rprogress",
            "re\nad",
            "one\r\ntwo\nthree\rfour"
        ),
        plan(&json!([{"status": "p\rq", "content": "x\r\ny\nz"}])),
        chunk("m\r\nn\no"),
        mode(&json!("yo\nlo")),
    ]);
    let mut decoder = Decoder::new();
    let mut given = decode_all(&mut decoder, &delivered);
    given.extend(decoder.finish_turn());
    assert_eq!(
        shown(&given),
        [
            ("tool.call", "in progress | re ad | one  two three four"),
            ("plan", "p q: x  y z"),
            ("message", "m\r\nn\no"),
            ("mode", "yo\nlo"),
        ]
    );
}

/// KR-REQ-12.27: while privacy mode is on the decoder gives nothing, not even a notice, and keeps
/// nothing, whatever the update, a tool call included; once it is off a message is built from the
/// next chunk alone.
#[test]
fn kr_req_12_27_nothing_is_kept_while_privacy_mode_is_on() {
    let delivered = delivered!([
        chunk("a"),
        call("call_1", "pending", "read", "Read config"),
        json!({"sessionUpdate": "a_kind_never_heard_of"}),
        chunk("b"),
    ]);
    let mut decoder = Decoder::new();
    assert!(
        decoder.decode(&delivered[0], true).is_empty(),
        "a chunk gives nothing"
    );
    assert_eq!(decoder.open_message_bytes(), 0, "and nothing is kept");
    assert!(
        decoder.decode(&delivered[1], true).is_empty(),
        "a tool call gives nothing"
    );
    assert_eq!(decoder.open_tool_calls(), 0, "and no record is kept");
    assert!(
        decoder.decode(&delivered[2], true).is_empty(),
        "an update that cannot be shown gives not even a notice"
    );
    assert!(decoder.decode(&delivered[3], false).is_empty());
    assert_eq!(
        decoder.finish_turn(),
        [item("message", "b")],
        "the message is the chunk after the mode went off, and not \"ab\""
    );
}

/// KR-REQ-12.27: `clear` empties the open message and every open tool call at once, so the
/// buffers are empty the moment privacy mode turns on and a message that follows is built alone.
#[test]
fn kr_req_12_27_clear_empties_the_open_message_and_every_open_call() {
    let delivered = delivered!([
        call("call_1", "pending", "read", "Read config"),
        chunk_in("a", json!("m1")),
        chunk_in("b", json!("m2")),
    ]);
    let mut decoder = Decoder::new();
    decoder.decode(&delivered[0], false);
    decoder.decode(&delivered[1], false);
    assert_ne!(decoder.open_message_bytes(), 0, "a message is open");
    assert_ne!(decoder.open_tool_calls(), 0, "a call is open");
    assert_ne!(decoder.open_tool_record_bytes(), 0, "and holds bytes");
    decoder.clear();
    assert_eq!(decoder.open_message_bytes(), 0, "clear empties the message");
    assert_eq!(decoder.open_tool_calls(), 0, "and the calls");
    assert_eq!(decoder.open_tool_record_bytes(), 0, "and their bytes");
    assert!(
        decoder.decode(&delivered[2], false).is_empty(),
        "the id of the cleared message is gone, so a new id ends nothing"
    );
    assert_eq!(
        decoder.finish_turn(),
        [item("message", "b")],
        "the message that follows is built alone"
    );
}

/// KR-REQ-12.27: a decode call made while privacy mode is on, a tool call, empties the open
/// message and every open tool call, so the buffers do not wait for a chunk.
#[test]
fn kr_req_12_27_an_update_under_privacy_mode_empties_what_is_open() {
    let delivered = delivered!([
        call("call_1", "pending", "read", "Read config"),
        chunk("a"),
        call("call_2", "pending", "read", "Read"),
        chunk("b"),
    ]);
    let mut decoder = Decoder::new();
    decoder.decode(&delivered[0], false);
    decoder.decode(&delivered[1], false);
    assert_ne!(decoder.open_message_bytes(), 0, "a message is open");
    assert_ne!(decoder.open_tool_calls(), 0, "a call is open");
    assert!(decoder.decode(&delivered[2], true).is_empty());
    assert_eq!(decoder.open_message_bytes(), 0, "the message is gone");
    assert_eq!(decoder.open_tool_calls(), 0, "and so is the call");
    assert_eq!(decoder.open_tool_record_bytes(), 0, "and its bytes");
    assert!(decoder.decode(&delivered[3], false).is_empty());
    assert_eq!(
        decoder.finish_turn(),
        [item("message", "b")],
        "the message that follows is built alone"
    );
}

/// KR-REQ-12.27: the end of a turn gives the open message's item and closes every open call and the
/// message's id, and it gives nothing after `clear` or after a decode call made under privacy
/// mode.
#[test]
fn kr_req_12_27_the_end_of_a_turn_gives_the_open_message_and_closes_every_call() {
    let delivered = delivered!([
        call("call_1", "pending", "read", "Read config"),
        chunk_in("a", json!("m1")),
        chunk("x"),
        chunk_in("y", json!("m2")),
        chunk_in("z", json!("m3")),
    ]);
    let mut decoder = Decoder::new();
    decoder.decode(&delivered[0], false);
    decoder.decode(&delivered[1], false);
    assert_ne!(decoder.open_message_bytes(), 0, "a message is open");
    assert_ne!(decoder.open_tool_calls(), 0, "a call is open");
    assert_eq!(
        decoder.finish_turn(),
        [item("message", "a")],
        "the end of the turn gives the open message"
    );
    assert_eq!(decoder.open_message_bytes(), 0, "no message is left open");
    assert_eq!(decoder.open_tool_calls(), 0, "and no call");
    assert!(
        decoder.finish_turn().is_empty(),
        "a second end gives nothing"
    );
    let given = decode_all(&mut decoder, &delivered[2..]);
    assert_eq!(
        shown(&given),
        [("message", "xy")],
        "the id of the ended message is gone: the next message takes its own"
    );
    assert_eq!(shown(&decoder.finish_turn()), [("message", "z")]);

    let mut decoder = Decoder::new();
    decoder.decode(&delivered[0], false);
    decoder.decode(&delivered[1], false);
    assert_ne!(decoder.open_message_bytes(), 0, "a message is open");
    decoder.clear();
    assert!(
        decoder.finish_turn().is_empty(),
        "nothing is given after clear"
    );

    let mut decoder = Decoder::new();
    decoder.decode(&delivered[0], false);
    decoder.decode(&delivered[1], false);
    assert_ne!(decoder.open_message_bytes(), 0, "a message is open");
    assert!(decoder.decode(&delivered[0], true).is_empty());
    assert!(
        decoder.finish_turn().is_empty(),
        "nothing is given after a call made under privacy mode"
    );
}
