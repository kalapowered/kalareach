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
use kr_protocol::envelope::ParamsValue;
use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
use kr_protocol::ids::RequestId;
use kr_protocol::retained::{CodecError, Level, RETAINED, RETAINED_WORKER_LEVELS, remove_member};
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

/// A page whose one host row says that an agent waits.
fn a_page_with_a_signal_row() -> AttentionSourcePage {
    page_with(SessionEventNotice::AgentSignal(AgentSignalNotice {
        process: ProcessStartIdentity::new(41, ProcessStartSource::LinuxProcStat, 9),
        source: Digest256::from_bytes([1; 32]),
        change: AgentSignalChange::Waiting,
        product: Nullable(Some(SignalAgent::ClaudeCode)),
        terminal: true,
        typed: false,
    }))
}

/// A page whose one host row is of a kind the level knows.
fn a_page_with_a_known_row() -> AttentionSourcePage {
    page_with(SessionEventNotice::CommandCompleted {
        exit_status: U64::new(2),
    })
}

#[test]
fn a_page_with_an_agents_signal_row_is_outside_the_retained_level_and_one_with_a_known_row_is_not()
{
    let level = Level::retained(&RETAINED[0]);
    assert!(
        level.encode_value(&a_page_with_a_known_row()).is_ok(),
        "the control: a row of a kind the level knows is written to it"
    );
    let refused = level
        .encode_value(&a_page_with_a_signal_row())
        .expect_err("a row of the new kind is outside what the retained level reads");
    assert!(
        matches!(refused, CodecError::NotInLevel { .. }),
        "nothing is sent: {refused}"
    );
}

/// The value of `page` as a worker of the retained level would have it on the wire: this build's
/// value without the receipt slice, which that level's pages do not have. Only the row differs
/// between two pages made this way.
fn as_that_levels_worker_has_it(page: &AttentionSourcePage) -> ParamsValue {
    let mut value = Level::this()
        .encode_value(page)
        .expect("this build writes the page")
        .as_value()
        .clone();
    assert!(remove_member(&mut value, "receipts"), "the slice stood");
    ParamsValue::new(value)
}

#[test]
fn a_page_with_an_agents_signal_row_is_refused_when_read_under_the_retained_level() {
    let level = Level::retained(&RETAINED[0]);
    // The control: a page of a kind the level knows is read under it, row and all.
    let written = as_that_levels_worker_has_it(&a_page_with_a_known_row());
    let read: AttentionSourcePage = level
        .decode_value(&written)
        .expect("the level reads a row of a kind it knows");
    assert!(
        matches!(
            read.host_events
                .records
                .first()
                .map(|row| &row.session_event),
            Some(Some(SessionEventNotice::CommandCompleted { .. }))
        ),
        "the row is the one that was written"
    );

    // A worker of that level writes no such row, so a page that holds one is not that level's.
    let written = as_that_levels_worker_has_it(&a_page_with_a_signal_row());
    let refused = level
        .decode_value::<AttentionSourcePage>(&written)
        .expect_err("the level's surface has no definition of the row");
    assert!(
        matches!(refused, CodecError::OutsideLevel { .. }),
        "nothing of the new kind is read from the level: {refused}"
    );
}

/// A controller of the earlier release admits workers of its own level and the levels it retains,
/// and the level this build's worker states is neither: such a controller refuses this build's
/// worker at the hello, so it is never sent a page that holds the new row.
#[test]
fn the_worker_of_this_build_is_not_of_the_level_the_retained_level_admits() {
    use kr_protocol::hello::PACKAGE_VERSION;
    use kr_protocol::update::THIS_LEVEL;

    assert_ne!(
        THIS_LEVEL, RETAINED[0].level,
        "the retained level is another level"
    );
    assert!(
        !RETAINED[0].level.admits(PACKAGE_VERSION),
        "the earlier release's controller does not admit a worker of this build"
    );
    assert!(
        RETAINED_WORKER_LEVELS
            .iter()
            .all(|retained| !retained.admits(PACKAGE_VERSION)),
        "and no level this release retains is this build's own"
    );
}
