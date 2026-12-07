//! What the level this release retains admits of a session's attention page that carries an agent's
//! signal row.
//!
//! The retained level's surface is what that level reads and writes. A page whose host row is of the
//! new kind is outside it, so the control daemon never writes such a page to a worker of that level,
//! and a reader of that level has no definition to read the row with. The same page with a row of a
//! kind the level knows is written as it always was: the control.

use kr_protocol::attention::{
    AttentionApprovalSlice, AttentionHostRecord, AttentionHostSlice, AttentionQuestionSlice,
    AttentionSourcePage, SessionEventNotice,
};
use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
use kr_protocol::ids::RequestId;
use kr_protocol::retained::{Level, RETAINED};
use kr_protocol::scalars::{Digest256, Nullable, TimestampMs, U64};
use kr_protocol::signal::{AgentSignalChange, AgentSignalNotice, SignalAgent};

/// A page with one host row, which says `event`.
fn page_with(event: SessionEventNotice) -> AttentionSourcePage {
    AttentionSourcePage {
        request_id: RequestId::new(1),
        built_at_boot_ms: U64::new(1),
        questions: AttentionQuestionSlice {
            head: U64::ZERO,
            records: Vec::new(),
        },
        approvals: AttentionApprovalSlice {
            head: U64::ZERO,
            records: Vec::new(),
        },
        host_events: AttentionHostSlice {
            head: U64::new(1),
            records: vec![AttentionHostRecord {
                sequence: U64::new(1),
                notification: false,
                recorded_at_ms: TimestampMs::new(1),
                text: Nullable::null(),
                fingerprint: Nullable::null(),
                adapter: Nullable::null(),
                session_event: Some(event),
            }],
        },
        receipts: Nullable::null(),
        privacy_generation: Nullable::some(U64::ZERO),
        output_floor: Nullable::null(),
    }
}

#[test]
fn a_page_with_an_agents_signal_row_is_outside_the_retained_level_and_one_with_a_known_row_is_not()
{
    let level = Level::retained(&RETAINED[0]);
    let known = page_with(SessionEventNotice::CommandCompleted {
        exit_status: U64::new(2),
    });
    assert!(
        level.encode_value(&known).is_ok(),
        "the control: a row of a kind the level knows is written to it"
    );

    let signal = page_with(SessionEventNotice::AgentSignal(AgentSignalNotice {
        process: ProcessStartIdentity::new(41, ProcessStartSource::LinuxProcStat, 9),
        source: Digest256::from_bytes([1; 32]),
        change: AgentSignalChange::Waiting,
        product: Nullable(Some(SignalAgent::ClaudeCode)),
        terminal: true,
        typed: false,
    }));
    assert!(
        level.encode_value(&signal).is_err(),
        "a row of the new kind is outside what the retained level reads"
    );
}
