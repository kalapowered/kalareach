//! The shared host-side history filter, through the projection a client is actually installed.
//!
//! Section 10 puts the whole of a grant's history authority in one place and then names nine
//! surfaces that share it. These tests take a real terminal engine, print content at known
//! moments, and ask the filter for each surface, because the property at stake is what a viewer
//! *receives* rather than what a predicate returns.

use kr_protocol::gateway::PendingState;
use kr_protocol::grant::{EnvironmentSelector, Grant, GrantExpiry, HistoryScope, SessionSelector};
use kr_protocol::ids::{
    AuthorityRevision, DeviceId, GrantId, PendingResourceId, QuestionId, SessionId,
};
use kr_protocol::projection::{ProjectedBuffer, ProjectionEvent, ProjectionResetReason};
use kr_protocol::question::QuestionState;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs, U64, Uuid};
use kr_term::lane::LaneGate;
use kr_worker::history_filter::{
    DerivedDecision, HistoryFilter, Provenance, SourceInterval, Surface, ViewerScope,
    WithheldReason, live_screen_preview,
};
use kr_worker::projection::{TerminalEngine, Window};
use kr_worker::render::Scope;

/// The moment a grant's history begins. Everything printed before it is out of scope.
const CUTOFF_MS: u64 = 10_000;

fn question_id(byte: u8) -> QuestionId {
    QuestionId::new(Uuid::from_bytes([byte; 16]))
}

/// The resource the broker arbitrates for one approval, which is how a grant names it.
fn approval_resource(byte: u8) -> PendingResourceId {
    PendingResourceId::new(Uuid::from_bytes([byte; 16]))
}

fn dimensions(columns: u64, rows: u64) -> kr_protocol::session::Dimensions {
    kr_protocol::session::Dimensions {
        columns: U64::new(columns),
        rows: U64::new(rows),
    }
}

/// A grant with the history scope and actions a test needs.
fn grant(history: HistoryScope, actions: &[ActionRight]) -> Grant {
    Grant {
        grant_id: GrantId::new(Uuid::from_bytes([1; 16])),
        parent_grant_id: Nullable::null(),
        issuer_device_id: DeviceId::new(Uuid::from_bytes([2; 16])),
        recipient_device_id: DeviceId::new(Uuid::from_bytes([3; 16])),
        authority_revision: AuthorityRevision::new(1),
        environment_selector: EnvironmentSelector::Any,
        session_selector: SessionSelector::These {
            session_ids: [SessionId::new(Uuid::from_bytes([4; 16]))]
                .into_iter()
                .collect(),
        },
        actions: actions.iter().copied().collect(),
        history,
        expiry: GrantExpiry::Never,
        organisation: Nullable::null(),
    }
}

fn scope(
    lower_bound_ms: Option<u64>,
    include_live_screen: bool,
    named_questions: &[QuestionId],
    named_approvals: &[PendingResourceId],
) -> HistoryScope {
    HistoryScope {
        lower_bound_ms: Nullable(lower_bound_ms.map(TimestampMs::new)),
        include_live_screen,
        named_questions: named_questions.iter().copied().collect(),
        named_approvals: named_approvals.iter().copied().collect(),
    }
}

/// One retained item, with the moment it was produced.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    at_ms: u64,
    text: &'static str,
}

impl kr_worker::history_filter::Timed for Entry {
    fn produced_at_ms(&self) -> u64 {
        self.at_ms
    }
}

fn retained() -> Vec<Entry> {
    vec![
        Entry {
            at_ms: 1_000,
            text: "an api key printed before the invitation",
        },
        Entry {
            at_ms: 9_999,
            text: "the last line before the cutoff",
        },
        Entry {
            at_ms: CUTOFF_MS,
            text: "the first line the viewer may see",
        },
        Entry {
            at_ms: 20_000,
            text: "and everything after it",
        },
    ]
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.49: one filter, every surface, and derived content decided by its sources
// ---------------------------------------------------------------------------------------------

#[test]
fn one_filter_covers_every_surface_a_grant_reaches() {
    let filter = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(CUTOFF_MS), false, &[], &[]),
        &[ActionRight::SessionView, ActionRight::FilesRead],
    )));

    for surface in Surface::ALL {
        let filtered = filter.filter(surface, retained());
        assert_eq!(
            filtered.kept.len(),
            2,
            "{surface} served the wrong amount: {:?}",
            filtered.kept
        );
        assert!(
            !filtered
                .kept
                .iter()
                .any(|entry| entry.text.contains("api key")),
            "{surface} served content from before the cutoff"
        );
        let kept_back: u64 = filtered.withheld.iter().map(|run| run.count).sum();
        assert_eq!(kept_back, 2, "{surface} did not say what it kept back");
        let withheld = filtered.withheld.first().expect("one reason");
        assert_eq!(withheld.reason, WithheldReason::BeforeHistoryBound);
        assert_eq!(withheld.earliest_ms, Some(1_000));
        assert_eq!(withheld.latest_ms, Some(9_999));
        assert_eq!(withheld.surface, surface, "evidence names the surface");
    }
}

#[test]
fn a_summary_made_now_from_pre_cutoff_content_is_withheld_or_recomputed() {
    let filter = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(CUTOFF_MS), false, &[], &[]),
        &[ActionRight::SessionView],
    )));

    // A summary generated at this very moment, from a conversation that ended before the cutoff.
    // Its own timestamp is the newest thing on this host; it authorises nothing.
    let old = Provenance::over(SourceInterval::new(1_000, 9_000));
    assert_eq!(
        filter.admit_derived(Surface::Summary, &old),
        DerivedDecision::Omit {
            reason: WithheldReason::BeforeHistoryBound
        },
        "a later summary does not make old content newly authorised"
    );

    // One that straddles the cutoff is rebuilt from the part inside it, rather than served as it
    // stands: the text it holds was written from sources this viewer may not see.
    let straddling = Provenance::over(SourceInterval::new(5_000, 20_000));
    assert_eq!(
        filter.admit_derived(Surface::ChangedSinceLastVisit, &straddling),
        DerivedDecision::Recompute {
            interval: SourceInterval::new(CUTOFF_MS, 20_000)
        }
    );

    // And one wholly inside it is served.
    let inside = Provenance::over(SourceInterval::new(12_000, 20_000));
    assert!(matches!(
        filter.admit_derived(Surface::Summary, &inside),
        DerivedDecision::Serve { .. }
    ));
}

#[test]
fn derived_data_names_the_interval_and_resources_it_was_built_from() {
    let filter = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(CUTOFF_MS), false, &[], &[]),
        &[ActionRight::SessionView],
    )));
    let provenance = Provenance {
        interval: SourceInterval::new(12_000, 20_000),
        resources: vec!["session:events".to_owned(), "attachment:9f2b".to_owned()],
    };
    let DerivedDecision::Serve { provenance: named } =
        filter.admit_derived(Surface::Export, &provenance)
    else {
        panic!("an export inside the scope is served");
    };
    assert_eq!(named.interval, provenance.interval);
    assert_eq!(
        named.resources, provenance.resources,
        "what is served names the resources it was built from"
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.50: the live-screen exception, through the projection
// ---------------------------------------------------------------------------------------------

/// What a terminal printed before the invitation, before it switched to an application.
fn two_buffer_stream() -> Vec<u8> {
    let mut stream = Vec::new();
    stream.extend_from_slice(b"AWS_SECRET_ACCESS_KEY=printed-before-the-invitation\r\n");
    stream.extend_from_slice(b"\x1b[?1049h");
    stream.extend_from_slice(b"the application's screen\r\n");
    stream
}

/// A terminal that printed something before the invitation, then switched to an application.
fn engine_with_two_buffers() -> TerminalEngine {
    let mut engine = TerminalEngine::new(
        dimensions(80, 24),
        std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
    )
    .expect("a canonical grid");
    engine.feed(0, &two_buffer_stream(), LaneGate::default());
    engine
}

fn installed_buffers(engine: &mut TerminalEngine, scope: Scope) -> Vec<ProjectedBuffer> {
    let (update, _) = engine
        .projection_install(
            Window::live(dimensions(80, 24)),
            ProjectionResetReason::Attached,
            LaneGate::default(),
            kr_worker::output::DEFAULT_SEND_QUEUE_BYTES,
            scope,
        )
        .expect("a snapshot");
    let mut buffers: Vec<ProjectedBuffer> = update
        .events
        .iter()
        .filter_map(|outgoing| match &outgoing.event {
            ProjectionEvent::Rows(page) => Some(page.buffer),
            _ => None,
        })
        .collect();
    buffers.sort_unstable();
    buffers.dedup();
    buffers
}

#[test]
fn a_live_only_invitation_is_installed_the_visible_screen_only_when_the_issuer_selected_it() {
    // The exclusion case. No live screen in the grant, so the terminal-snapshot surface serves
    // nothing at all: there is no retained history and no exception to fall back on. Nothing is
    // installed for such a viewer, which is why there is no projection to inspect here: the
    // refusal happens before an installation is asked for.
    let without = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(None, false, &[], &[]),
        &[ActionRight::SessionView],
    )));
    assert_eq!(
        without.admit_at(Surface::TerminalSnapshot, 0),
        Err(WithheldReason::NoRetainedHistory),
        "an invitation that did not select the screen is served no screen"
    );
    assert!(
        without.preview_live_screen(["anything"]).is_none(),
        "and its issuer is shown no screen preview, because none is being shared"
    );

    // The inclusion case. The issuer selected it and was shown what is on it.
    let with = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(None, true, &[], &[]),
        &[ActionRight::SessionView],
    )));
    assert_eq!(with.admit_at(Surface::TerminalSnapshot, 0), Ok(()));
    let preview = with
        .preview_live_screen(["the application's screen", "$ "])
        .expect("the issuer is shown the screen");
    assert_eq!(
        preview.lines,
        vec!["the application's screen".to_owned(), "$ ".to_owned()],
        "the preview is the text, not a description of it"
    );

    // And the installation goes through the filtered projection, never the unrestricted state.
    let mut engine = engine_with_two_buffers();
    assert_eq!(
        installed_buffers(&mut engine, with.screen_scope()),
        vec![ProjectedBuffer::Alternate],
        "the visible screen, and nothing else"
    );
}

#[test]
fn the_live_screen_exception_never_reaches_the_buffer_that_is_not_showing() {
    let invited = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(None, true, &[], &[]),
        &[ActionRight::SessionView],
    )));
    let mut engine = engine_with_two_buffers();
    let buffers = installed_buffers(&mut engine, invited.screen_scope());
    assert!(
        !buffers.contains(&ProjectedBuffer::Primary),
        "what the shell left behind is not the visible screen: {buffers:?}"
    );

    // Not even a grant with retained history gets the other buffer through a projection: the
    // exception is the screen, and a grant is never drawn the unrestricted state. A grant that
    // reaches every moment is drawn the rows above the screen, and the buffer behind it is still
    // not among them.
    let deep = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(0), true, &[], &[]),
        &[ActionRight::SessionView],
    )));
    assert_eq!(deep.screen_scope(), Scope::LiveScreenAndRowsAbove);
    assert_eq!(
        installed_buffers(&mut engine, deep.screen_scope()),
        vec![ProjectedBuffer::Alternate]
    );
    let later = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(1), true, &[], &[]),
        &[ActionRight::SessionView],
    )));
    assert_eq!(later.screen_scope(), Scope::LiveScreen);
    assert_eq!(
        restored_as(&mut engine, Scope::LiveScreenAndRowsAbove),
        restored_as(&mut engine, Scope::LiveScreen),
        "the bytes that put a terminal into the screen are the same for the two scopes"
    );

    // A share's recipient is drawn the active buffer alone as well.
    assert_eq!(
        installed_buffers(&mut engine, Scope::PreviewedScreen),
        vec![ProjectedBuffer::Alternate]
    );

    // The host owner in front of the machine is a different matter: its authority is the operating
    // system account the session already runs as.
    assert_eq!(
        HistoryFilter::new(ViewerScope::owner()).screen_scope(),
        Scope::WholeScreen
    );
    let both = installed_buffers(&mut engine, Scope::WholeScreen);
    assert!(both.contains(&ProjectedBuffer::Primary));
    assert!(both.contains(&ProjectedBuffer::Alternate));

    // Scrollback and the backing transcript are the other surfaces, and the exception does not
    // reach them either.
    for surface in [
        Surface::EventPage,
        Surface::LoadedConversation,
        Surface::Export,
    ] {
        assert_eq!(
            invited.admit_at(surface, 0),
            Err(WithheldReason::OutsideTheVisibleScreen),
            "{surface} served a live-only invitation"
        );
    }
}

/// A shell that printed a hundred lines, an application that took the alternate buffer and left it
/// again: the shell's buffer has rows above its screen and the other buffer holds the application's.
fn engine_with_rows_above_and_a_visited_alternate_buffer() -> TerminalEngine {
    let mut engine = TerminalEngine::new(
        dimensions(80, 24),
        std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
    )
    .expect("a canonical grid");
    let mut stream = Vec::new();
    for line in 0..100 {
        stream.extend_from_slice(format!("shell line {line}\r\n").as_bytes());
    }
    stream.extend_from_slice(b"\x1b[?1049h");
    stream.extend_from_slice(b"the application's screen\r\n");
    stream.extend_from_slice(b"\x1b[?1049l");
    engine.feed(0, &stream, LaneGate::default());
    engine
}

/// The events of one installation of `window` for a caller drawn `scope`.
fn installed_events(
    engine: &mut TerminalEngine,
    window: Window,
    scope: Scope,
) -> Vec<ProjectionEvent> {
    let (update, _) = engine
        .projection_install(
            window,
            ProjectionResetReason::Attached,
            LaneGate::default(),
            kr_worker::output::DEFAULT_SEND_QUEUE_BYTES,
            scope,
        )
        .expect("a snapshot");
    update
        .events
        .into_iter()
        .map(|outgoing| outgoing.event)
        .collect()
}

/// The text of every row in the pages of `events`, and the buffers the pages belong to.
fn paged(events: &[ProjectionEvent]) -> (Vec<ProjectedBuffer>, String) {
    let mut buffers = Vec::new();
    let mut text = String::new();
    for event in events {
        if let ProjectionEvent::Rows(page) = event {
            buffers.push(page.buffer);
            for row in &page.rows {
                for run in &row.runs {
                    text.push_str(&run.text);
                }
                text.push('\n');
            }
        }
    }
    buffers.sort_unstable();
    buffers.dedup();
    (buffers, text)
}

/// The header of an installation: where its window starts, where the live screen starts and the
/// oldest row that it says may be reached.
fn header_of(events: &[ProjectionEvent]) -> (u64, u64, u64) {
    events
        .iter()
        .find_map(|event| match event {
            ProjectionEvent::Snapshot(header) => Some((
                header.viewport.top_row.get(),
                header.viewport.screen_top_row.get(),
                header.oldest_retained_row.get(),
            )),
            _ => None,
        })
        .expect("a header")
}

/// A caller drawn the rows above the live screen is installed a window above it, and what it is
/// sent of the session is the shell's rows: the application's buffer is not among them.
#[test]
fn the_rows_above_scope_is_installed_the_rows_above_and_never_the_buffer_behind_the_screen() {
    let mut engine = engine_with_rows_above_and_a_visited_alternate_buffer();
    let size = dimensions(80, 24);
    let above = engine.resolve_position(
        Some(kr_protocol::attachment::ViewportPosition::Above(U64::new(
            60,
        ))),
        size,
    );
    assert!(above.is_history(), "the rows above the screen exist");
    let window = Window {
        anchor: above,
        ..Window::live(size)
    };

    let events = installed_events(&mut engine, window, Scope::LiveScreenAndRowsAbove);
    let (top, live, oldest) = header_of(&events);
    assert!(
        top < live,
        "the window is above the live screen: {top} {live}"
    );
    assert_eq!(
        oldest, 0,
        "the oldest row is the engine's own, not the live top"
    );
    let (buffers, text) = paged(&events);
    assert_eq!(
        buffers,
        vec![ProjectedBuffer::Primary],
        "the rows above are the shell's and nothing of the other buffer is paged"
    );
    assert!(
        text.contains("shell line 30"),
        "a row above the screen: {text:?}"
    );
    assert!(
        !text.contains("the application's screen"),
        "the other buffer's text is not sent: {text:?}"
    );
    let restored = restored_as(&mut engine, Scope::LiveScreenAndRowsAbove);
    assert!(
        !restored.contains("the application's screen"),
        "and it is not painted either: {restored:?}"
    );
}

/// What a header and a page say is the oldest row depends on how far this caller may look: the
/// engine's value for a caller that may look above the screen, the live top for one that may not.
#[test]
fn the_oldest_row_a_caller_is_told_is_the_live_top_unless_it_may_look_above_the_screen() {
    let mut engine = engine_with_rows_above_and_a_visited_alternate_buffer();
    let live_window = Window::live(dimensions(80, 24));
    for (scope, may_look_above) in [
        (Scope::WholeScreen, true),
        (Scope::LiveScreenAndRowsAbove, true),
        (Scope::LiveScreen, false),
        (Scope::PreviewedScreen, false),
    ] {
        let events = installed_events(&mut engine, live_window, scope);
        let (_, live, oldest) = header_of(&events);
        assert!(live > 0, "the screen has scrolled: {scope:?}");
        let expected = if may_look_above { 0 } else { live };
        assert_eq!(oldest, expected, "the header of {scope:?}");
        for event in &events {
            if let ProjectionEvent::Rows(page) = event {
                assert_eq!(
                    page.oldest_retained_row.get(),
                    expected,
                    "every page of {scope:?} says the same"
                );
            }
        }
    }
}

/// A shell that printed more lines than a session keeps: its oldest rows are given up.
fn engine_that_has_given_rows_up() -> TerminalEngine {
    let mut engine = TerminalEngine::new(
        dimensions(80, 24),
        std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
    )
    .expect("a canonical grid");
    let mut stream = Vec::new();
    for line in 0..3_600 {
        stream.extend_from_slice(format!("shell line {line}\r\n").as_bytes());
    }
    engine.feed(0, &stream, LaneGate::default());
    engine
}

/// What the header of the installation of the live screen of a session that has given rows up says
/// of it, and what each of its pages says, with the buffer that the page belongs to, for a caller
/// drawn `scope`.
fn told_whether_rows_were_given_up(scope: Scope) -> (bool, Vec<(ProjectedBuffer, bool)>) {
    let mut engine = engine_that_has_given_rows_up();
    let events = installed_events(&mut engine, Window::live(dimensions(80, 24)), scope);
    let mut header = None;
    let mut pages = Vec::new();
    for event in &events {
        match event {
            ProjectionEvent::Snapshot(snapshot) => header = Some(snapshot.evicted),
            ProjectionEvent::Rows(page) => pages.push((page.buffer, page.evicted)),
            _ => {}
        }
    }
    (header.expect("a header"), pages)
}

/// A caller that may look above the screen is told that the session gave rows up, by its header and
/// by every page of the buffer that is showing: the other cases of this kind hold only because the
/// session did. Retention belongs to a buffer, so a page of the other buffer, which the whole screen
/// is also sent, says what that buffer holds: the alternate buffer keeps no rows above its screen,
/// so it has given none up.
#[test]
fn a_caller_that_may_look_above_the_screen_is_told_that_rows_were_given_up() {
    for scope in [Scope::WholeScreen, Scope::LiveScreenAndRowsAbove] {
        let (header, pages) = told_whether_rows_were_given_up(scope);
        assert!(header, "the header of {scope:?} says rows were given up");
        let showing: Vec<bool> = pages
            .iter()
            .filter(|(buffer, _)| *buffer == ProjectedBuffer::Primary)
            .map(|(_, evicted)| *evicted)
            .collect();
        assert!(
            !showing.is_empty(),
            "the screen of {scope:?} has pages of the buffer that is showing: {pages:?}"
        );
        assert!(
            showing.iter().all(|evicted| *evicted),
            "and so does every one of them in {scope:?}: {pages:?}"
        );
        assert!(
            pages
                .iter()
                .filter(|(buffer, _)| *buffer != ProjectedBuffer::Primary)
                .all(|(_, evicted)| !*evicted),
            "a page of the other buffer says what that buffer holds in {scope:?}: {pages:?}"
        );
    }
}

/// A caller shown the live screen alone is told that no rows were given up, as it is told the live
/// top for the oldest row: it learns nothing of the rows above the screen.
#[test]
fn a_caller_shown_the_live_screen_alone_is_not_told_that_rows_were_given_up() {
    let (header, pages) = told_whether_rows_were_given_up(Scope::LiveScreen);
    assert!(!header, "the header says none were");
    assert!(!pages.is_empty(), "the screen has pages");
    assert!(
        pages.iter().all(|(_, evicted)| !*evicted),
        "and so does every page: {pages:?}"
    );
}

/// A caller shown a previewed screen is told that no rows were given up, as it is told the live top
/// for the oldest row: it learns nothing of the rows above the screen.
#[test]
fn a_caller_shown_a_previewed_screen_is_not_told_that_rows_were_given_up() {
    let (header, pages) = told_whether_rows_were_given_up(Scope::PreviewedScreen);
    assert!(!header, "the header says none were");
    assert!(!pages.is_empty(), "the screen has pages");
    assert!(
        pages.iter().all(|(_, evicted)| !*evicted),
        "and so does every page: {pages:?}"
    );
}

/// KR-REQ-10.50: what the terminal shows after an invitation exists is visible to a live-only
/// viewer, and a buffer that stays hidden stays excluded until the terminal actually shows it.
/// While an application holds the alternate buffer the viewer is drawn that and nothing of what
/// the shell printed before it. Once the application leaves, the buffer the shell left is the
/// screen being shown, so that is what is drawn, with what is printed on it now, and the
/// application's screen, hidden in its turn, is not.
#[test]
fn what_the_terminal_shows_later_is_visible_to_a_live_only_viewer_and_what_stays_hidden_is_not() {
    let invited = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(None, true, &[], &[]),
        &[ActionRight::SessionView],
    )));
    let hidden_shell_line = "printed-before-the-invitation";
    let application_line = "the application's screen";
    let mut engine = engine_with_two_buffers();

    assert_eq!(
        installed_buffers(&mut engine, invited.screen_scope()),
        vec![ProjectedBuffer::Alternate]
    );
    let during = restored_as(&mut engine, invited.screen_scope());
    assert!(during.contains(application_line), "{during:?}");
    assert!(
        !during.contains(hidden_shell_line),
        "the buffer that is not showing is not drawn: {during:?}"
    );

    engine.feed(
        two_buffer_stream().len() as u64,
        b"\x1b[?1049lprinted after the application left\r\n",
        LaneGate::default(),
    );
    assert_eq!(
        installed_buffers(&mut engine, invited.screen_scope()),
        vec![ProjectedBuffer::Primary]
    );
    let after = restored_as(&mut engine, invited.screen_scope());
    assert!(
        after.contains("printed after the application left"),
        "what the terminal shows now is visible: {after:?}"
    );
    assert!(
        after.contains(hidden_shell_line),
        "the buffer now showing is the screen, whatever it held: {after:?}"
    );
    assert!(
        !after.contains(application_line),
        "the application's screen is hidden in its turn: {after:?}"
    );
}

/// What a screen's text hides: the titles of its window, the title it kept on the stack and the
/// target of each link. The issuer's preview is the text, so none of this is in it.
const ICON_TITLE: &str = "icon-title-behind-the-screen";
const KEPT_TITLE: &str = "kept-title-behind-the-screen";
const WINDOW_TITLE: &str = "window-title-behind-the-screen";
const LINK_TARGET: &str = "https://example.invalid/link-target-behind-the-screen";
const OPEN_LINK_TARGET: &str = "https://example.invalid/open-link-behind-the-screen";
const LATER_TITLE: &str = "later-title-behind-the-screen";
const LATER_LINK_TARGET: &str = "https://example.invalid/later-link-behind-the-screen";
const LATER_OPEN_LINK_TARGET: &str = "https://example.invalid/later-open-link-behind-the-screen";

/// A terminal that set its titles, kept one on the title stack, printed a link and left another
/// open with the cursor saved inside it, all before an invitation exists.
fn engine_whose_text_hides_titles_and_links() -> TerminalEngine {
    let mut engine = TerminalEngine::new(
        dimensions(80, 24),
        std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
    )
    .expect("a canonical grid");
    let stream = format!(
        "\x1b]1;{ICON_TITLE}\x1b\\\x1b]2;{KEPT_TITLE}\x1b\\\x1b[22;2t\x1b]2;{WINDOW_TITLE}\x1b\\\
         \x1b]8;;{LINK_TARGET}\x1b\\a linked word\x1b]8;;\x1b\\ and plain text\r\n\
         \x1b]8;;{OPEN_LINK_TARGET}\x1b\\\x1b7still open"
    );
    engine.feed(0, stream.as_bytes(), LaneGate::default());
    engine
}

/// Everything a set of projection events carries, as one text a test can search.
fn carried_by(events: &[kr_worker::snapshot::Outgoing]) -> String {
    format!(
        "{:?}",
        events
            .iter()
            .map(|outgoing| &outgoing.event)
            .collect::<Vec<_>>()
    )
}

/// Every scope's restoration of the screen above, as the bytes a terminal is sent.
fn restored_as(engine: &mut TerminalEngine, scope: Scope) -> String {
    let (_, restoration, _) = engine.restoration(
        dimensions(80, 24),
        LaneGate::default(),
        kr_worker::render::Keyboard::Install,
        scope,
    );
    String::from_utf8_lossy(&restoration.bytes).into_owned()
}

#[test]
fn kr_req_10_50_a_previewed_screen_restoration_carries_no_title_and_no_link_target() {
    let mut engine = engine_whose_text_hides_titles_and_links();
    // The owner and a device under its pairing grant are told every one: nothing was previewed
    // to either, and a terminal that is to show a title or open a link holds them.
    for scope in [Scope::WholeScreen, Scope::LiveScreen] {
        let told = restored_as(&mut engine, scope);
        for named in [ICON_TITLE, WINDOW_TITLE, LINK_TARGET, OPEN_LINK_TARGET] {
            assert!(told.contains(named), "{scope:?} is told {named}: {told:?}");
        }
    }

    // The recipient of a share is sent what its issuer was shown: the text.
    let previewed = restored_as(&mut engine, Scope::PreviewedScreen);
    for hidden in [
        ICON_TITLE,
        KEPT_TITLE,
        WINDOW_TITLE,
        LINK_TARGET,
        OPEN_LINK_TARGET,
    ] {
        assert!(
            !previewed.contains(hidden),
            "a caller shown a share's previewed screen is not told {hidden}: {previewed:?}"
        );
    }
    assert!(
        previewed.contains("a linked word") && previewed.contains("and plain text"),
        "the text the preview shows is drawn: {previewed:?}"
    );
}

#[test]
fn kr_req_10_50_a_previewed_screen_projection_carries_no_title_and_no_link_target_now_or_later() {
    let mut engine = engine_whose_text_hides_titles_and_links();
    let window = Window::live(dimensions(80, 24));
    let mut installed = |scope| {
        engine
            .projection_install(
                window,
                ProjectionResetReason::Attached,
                LaneGate::default(),
                kr_worker::output::DEFAULT_SEND_QUEUE_BYTES,
                scope,
            )
            .expect("a snapshot")
            .0
    };
    for scope in [Scope::WholeScreen, Scope::LiveScreen] {
        let told = carried_by(&installed(scope).events);
        for named in [
            ICON_TITLE,
            KEPT_TITLE,
            WINDOW_TITLE,
            LINK_TARGET,
            OPEN_LINK_TARGET,
        ] {
            assert!(told.contains(named), "{scope:?} is told {named}: {told:?}");
        }
    }

    let previewed = installed(Scope::PreviewedScreen);
    let screen = carried_by(&previewed.events);
    for hidden in [
        ICON_TITLE,
        KEPT_TITLE,
        WINDOW_TITLE,
        LINK_TARGET,
        OPEN_LINK_TARGET,
    ] {
        assert!(
            !screen.contains(hidden),
            "a caller shown a share's previewed screen is not told {hidden}: {screen:?}"
        );
    }
    assert!(
        screen.contains("a linked word") && screen.contains("and plain text"),
        "the text the preview shows is installed: {screen:?}"
    );

    // What the application sets afterwards is held to the same rule: a title or a link the issuer
    // could not have been shown is not sent in an update either.
    let held = kr_worker::snapshot::Held {
        base: previewed.base,
        viewport: engine.anchored_viewport(window),
        screen_top_row: engine.live_top_row(),
    };
    // A new title, kept on the stack, a linked word, and a link left open with the cursor saved
    // in it.
    let later = format!(
        "\r\n\x1b]2;{LATER_TITLE}\x1b\\\x1b[22;2t\
         \x1b]8;;{LATER_LINK_TARGET}\x1b\\a later word\x1b]8;;\x1b\\\
         \x1b]8;;{LATER_OPEN_LINK_TARGET}\x1b\\\x1b7"
    );
    let at = engine.output_cursor();
    engine.feed(at, later.as_bytes(), LaneGate::default());
    let advanced = |scope| {
        let kr_worker::snapshot::Owed::Update(update) = engine
            .projection_advance(held, window, scope)
            .expect("an answer")
        else {
            panic!("the change is a bounded update");
        };
        carried_by(&update.events)
    };
    for scope in [Scope::WholeScreen, Scope::LiveScreen] {
        let told = advanced(scope);
        for named in [LATER_TITLE, LATER_LINK_TARGET, LATER_OPEN_LINK_TARGET] {
            assert!(told.contains(named), "{scope:?} is told {named}: {told:?}");
        }
    }
    let update = advanced(Scope::PreviewedScreen);
    for hidden in [LATER_TITLE, LATER_LINK_TARGET, LATER_OPEN_LINK_TARGET] {
        assert!(
            !update.contains(hidden),
            "a caller shown a share's previewed screen is not told {hidden}: {update:?}"
        );
    }
    assert!(
        update.contains("a later word"),
        "the text is sent: {update:?}"
    );
}

#[test]
fn voice_context_intersects_the_requesting_device_scope() {
    let device = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(CUTOFF_MS), false, &[], &[]),
        &[ActionRight::SessionView],
    )));
    let filtered = device.filter(Surface::VoiceContext, retained());
    assert_eq!(filtered.kept.len(), 2);
    assert!(
        !filtered
            .kept
            .iter()
            .any(|entry| entry.text.contains("api key")),
        "voice context is the device's scope, not the host owner's broader history"
    );

    // The host owner's own scope does reach it, which is what makes the narrowing meaningful
    // rather than an accident of the fixture.
    let owner = HistoryFilter::new(ViewerScope::owner());
    assert_eq!(
        owner.filter(Surface::VoiceContext, retained()).kept.len(),
        4
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.51: named current questions and approvals
// ---------------------------------------------------------------------------------------------

#[test]
fn a_named_question_is_permitted_and_previewed_although_it_predates_the_cutoff() {
    let named = question_id(7);
    let unnamed = question_id(8);
    let approval = approval_resource(0x71);
    let other_approval = approval_resource(0x72);

    let filter = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(
            Some(CUTOFF_MS),
            false,
            &[named],
            std::slice::from_ref(&approval),
        ),
        &[ActionRight::SessionView],
    )));

    // Created long before the cutoff, and permitted because the invitation names it. The approval
    // is decided by the filter's rule for a name a grant carries, while it is still pending.
    assert_eq!(
        filter.admit_question(named, 1_000, QuestionState::Pending),
        Ok(())
    );
    assert_eq!(
        filter.admit_approval(approval, 1_000, PendingState::Pending),
        Ok(())
    );

    // The conversation those decisions came from is not thereby opened.
    assert_eq!(
        filter
            .filter(Surface::LoadedConversation, retained())
            .kept
            .len(),
        2,
        "naming a decision permits that decision, not its earlier conversation"
    );

    // And another question from the same period is not named, so it is not permitted.
    assert_eq!(
        filter.admit_question(unnamed, 1_000, QuestionState::Pending),
        Err(WithheldReason::NotNamedByTheGrant)
    );
    assert_eq!(
        filter.admit_approval(other_approval, 1_000, PendingState::Pending),
        Err(WithheldReason::NotNamedByTheGrant)
    );

    // The issuer previews what is being named. The preview is the text, bounded and marked when it
    // was cut, so an issuer is never shown less than the recipient will see without being told.
    let preview = live_screen_preview(["Approve: rm -rf /var/tmp/build", "y/N"]);
    assert_eq!(preview.lines.len(), 2);
    assert!(!preview.truncated);
}

/// Section 10 permits the exact current decisions an invitation names. A named approval is
/// excepted from the bound while it can still be decided, pending or claimed, and loses the
/// exception in every state that ends it; an approval nothing names meets the bound in every state.
/// A grant that keeps no retained history reaches a current named approval and nothing else, and a
/// grant without `session.view` reaches none, named or not.
#[test]
fn a_named_approval_is_excepted_only_while_it_is_current() {
    let named = approval_resource(0x73);
    let unnamed = approval_resource(0x74);
    let before = CUTOFF_MS - 5_000;
    let filter = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(CUTOFF_MS), false, &[], std::slice::from_ref(&named)),
        &[ActionRight::SessionView],
    )));
    for state in PendingState::ALL.iter().copied() {
        let decided = filter.admit_approval(named, before, state);
        if state.is_terminal() {
            assert_eq!(
                decided,
                Err(WithheldReason::NotNamedByTheGrant),
                "an ended approval is an old record: {state:?}"
            );
        } else {
            assert_eq!(decided, Ok(()), "a current named approval: {state:?}");
        }
        assert_eq!(
            filter.admit_approval(unnamed, before, state),
            Err(WithheldReason::NotNamedByTheGrant),
            "nothing names it: {state:?}"
        );
        assert_eq!(
            filter.admit_approval(unnamed, CUTOFF_MS, state),
            Ok(()),
            "{state:?}"
        );
        assert_eq!(
            filter.admit_approval(named, CUTOFF_MS + 1, state),
            Ok(()),
            "{state:?}"
        );
    }

    let live_only = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(None, true, &[], std::slice::from_ref(&named)),
        &[ActionRight::SessionView],
    )));
    assert_eq!(
        live_only.admit_approval(named, before, PendingState::Claimed),
        Ok(())
    );
    assert_eq!(
        live_only.admit_approval(named, before, PendingState::Expired),
        Err(WithheldReason::NotNamedByTheGrant)
    );
    assert_eq!(
        live_only.admit_approval(unnamed, CUTOFF_MS + 1, PendingState::Pending),
        Err(WithheldReason::NotNamedByTheGrant)
    );

    let blind = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(0), true, &[], std::slice::from_ref(&named)),
        &[ActionRight::FilesRead],
    )));
    assert_eq!(
        blind.admit_approval(named, before, PendingState::Pending),
        Err(WithheldReason::NoSessionView)
    );
}

/// Section 10 permits the exact current decisions an invitation names, and a question is one while
/// it can still be answered. A named question is excepted from the bound while it is pending, and
/// loses the exception once it is answered, cancelled or has expired; a question nothing names
/// meets the bound in every state. A grant that keeps no retained history reaches an open named
/// question and nothing else, and a grant without `session.view` reaches none, named or not.
#[test]
fn a_named_question_is_excepted_only_while_it_is_open() {
    let named = question_id(0x75);
    let unnamed = question_id(0x76);
    let before = CUTOFF_MS - 5_000;
    let filter = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(CUTOFF_MS), false, &[named], &[]),
        &[ActionRight::SessionView],
    )));
    for state in [
        QuestionState::Pending,
        QuestionState::Answered,
        QuestionState::Cancelled,
        QuestionState::Expired,
    ] {
        let decided = filter.admit_question(named, before, state);
        if state.is_resolved() {
            assert_eq!(
                decided,
                Err(WithheldReason::NotNamedByTheGrant),
                "a resolved question is an old record: {state}"
            );
        } else {
            assert_eq!(decided, Ok(()), "an open named question: {state}");
        }
        assert_eq!(
            filter.admit_question(unnamed, before, state),
            Err(WithheldReason::NotNamedByTheGrant),
            "nothing names it: {state}"
        );
        assert_eq!(
            filter.admit_question(unnamed, CUTOFF_MS, state),
            Ok(()),
            "{state}"
        );
        assert_eq!(
            filter.admit_question(named, CUTOFF_MS + 1, state),
            Ok(()),
            "{state}"
        );
    }

    let live_only = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(None, true, &[named], &[]),
        &[ActionRight::SessionView],
    )));
    assert_eq!(
        live_only.admit_question(named, before, QuestionState::Pending),
        Ok(())
    );
    assert_eq!(
        live_only.admit_question(named, before, QuestionState::Answered),
        Err(WithheldReason::NotNamedByTheGrant)
    );
    assert_eq!(
        live_only.admit_question(unnamed, CUTOFF_MS + 1, QuestionState::Pending),
        Err(WithheldReason::NotNamedByTheGrant)
    );

    let blind = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(0), true, &[named], &[]),
        &[ActionRight::FilesRead],
    )));
    assert_eq!(
        blind.admit_question(named, before, QuestionState::Pending),
        Err(WithheldReason::NoSessionView)
    );
}

/// The scope a worker builds from what a forwarded read carries is the grant's history scope and
/// nothing more: it sees the session only when the caller says the grant does, and it never reads
/// file bytes, which need `files.read` of their own. A grant keeps its own `files.read`.
#[test]
fn a_scope_from_a_history_reads_no_file_bytes_and_sees_the_session_only_when_told() {
    let history = scope(Some(CUTOFF_MS), false, &[], &[]);
    let told = HistoryFilter::new(ViewerScope::from_history(&history, true));
    assert_eq!(told.admit_at(Surface::SemanticSnapshot, CUTOFF_MS), Ok(()));
    assert_eq!(
        told.admit_at(Surface::SemanticSnapshot, CUTOFF_MS - 1),
        Err(WithheldReason::BeforeHistoryBound)
    );
    assert!(
        !told.scope().reads_files(),
        "a scope from a forwarded read states no file right"
    );
    let untold = HistoryFilter::new(ViewerScope::from_history(&history, false));
    assert_eq!(
        untold.admit_at(Surface::SemanticSnapshot, CUTOFF_MS),
        Err(WithheldReason::NoSessionView)
    );
    assert!(
        ViewerScope::from_grant(&grant(
            history,
            &[ActionRight::SessionView, ActionRight::FilesRead]
        ))
        .reads_files()
    );
}

#[test]
fn a_pending_resource_snapshot_does_not_bypass_the_filter_without_that_scope() {
    let pending = question_id(7);
    let filter = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(CUTOFF_MS), false, &[], &[]),
        &[ActionRight::SessionView],
    )));

    // A question that is still pending now, created before the cutoff. Being pending is not an
    // exception: without the named scope the ordinary bound applies.
    assert_eq!(
        filter.admit_question(pending, 1_000, QuestionState::Pending),
        Err(WithheldReason::NotNamedByTheGrant)
    );
    // One created after the cutoff is served on the ordinary rule, named or not.
    assert_eq!(
        filter.admit_question(pending, 20_000, QuestionState::Pending),
        Ok(())
    );

    // And a snapshot taken now of that pending resource carries the same answer, because the
    // decision reads when the content was produced rather than when the snapshot was taken.
    assert_eq!(
        filter.admit_at(Surface::SemanticSnapshot, 1_000),
        Err(WithheldReason::BeforeHistoryBound)
    );
    let taken_now = Provenance::over(SourceInterval::at(1_000));
    assert_eq!(
        filter.admit_derived(Surface::SemanticSnapshot, &taken_now),
        DerivedDecision::Omit {
            reason: WithheldReason::BeforeHistoryBound
        }
    );
}

/// A grant that carries no `session.view` reads nothing, whatever else it names.
#[test]
fn a_grant_without_session_view_reaches_no_surface() {
    let filter = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(0), true, &[question_id(7)], &[]),
        &[ActionRight::FilesRead],
    )));
    for surface in Surface::ALL {
        assert_eq!(
            filter.admit_at(surface, u64::MAX),
            Err(WithheldReason::NoSessionView),
            "{surface} served a grant with no session view"
        );
    }
    assert_eq!(
        filter.admit_question(question_id(7), 0, QuestionState::Pending),
        Err(WithheldReason::NoSessionView),
        "a named question is still session content"
    );
}

/// KR-REQ-10.49: the earliest moment a viewer reaches on a surface is the earliest the one filter
/// admits, for every kind of scope and every surface, so a reader that holds the bound as a number
/// decides as the filter does.
#[test]
fn the_first_moment_a_viewer_reaches_is_the_first_the_filter_admits() {
    let viewing = [ActionRight::SessionView];
    let filters = [
        HistoryFilter::new(ViewerScope::owner()),
        HistoryFilter::new(ViewerScope::from_grant(&grant(
            scope(Some(CUTOFF_MS), false, &[], &[]),
            &viewing,
        ))),
        HistoryFilter::new(ViewerScope::from_grant(&grant(
            scope(Some(CUTOFF_MS), true, &[], &[]),
            &viewing,
        ))),
        HistoryFilter::new(ViewerScope::from_grant(&grant(
            scope(Some(0), false, &[], &[]),
            &viewing,
        ))),
        HistoryFilter::new(ViewerScope::from_grant(&grant(
            scope(None, false, &[], &[]),
            &viewing,
        ))),
        HistoryFilter::new(ViewerScope::from_grant(&grant(
            scope(None, true, &[], &[]),
            &viewing,
        ))),
        HistoryFilter::new(ViewerScope::from_grant(&grant(
            scope(Some(CUTOFF_MS), true, &[], &[]),
            &[ActionRight::FilesRead],
        ))),
    ];
    for filter in &filters {
        for surface in Surface::ALL {
            match filter.first_moment(surface) {
                Some(first) => {
                    assert_eq!(filter.admit_at(surface, first), Ok(()), "{surface}");
                    if let Some(before) = first.checked_sub(1) {
                        assert!(
                            filter.admit_at(surface, before).is_err(),
                            "{surface} admits a moment before its first, {first}"
                        );
                    }
                    assert_eq!(filter.admit_at(surface, u64::MAX), Ok(()), "{surface}");
                }
                None => assert!(
                    filter.admit_at(surface, u64::MAX).is_err(),
                    "{surface} reaches no moment and admits one"
                ),
            }
        }
    }
}

/// The named sets are exactly the grant's, and a scope is built from nothing else.
#[test]
fn a_scope_comes_from_the_grant_and_never_from_a_label() {
    let held = grant(
        scope(Some(CUTOFF_MS), true, &[question_id(7)], &[]),
        &[ActionRight::SessionView, ActionRight::FilesRead],
    );
    let from_grant = ViewerScope::from_grant(&held);
    assert_eq!(from_grant.lower_bound_ms(), Some(CUTOFF_MS));
    assert!(from_grant.includes_the_live_screen());
    assert!(from_grant.sees_the_session());
    assert!(from_grant.reads_files());
    assert!(!from_grant.is_unrestricted());

    // Narrowing the grant narrows the scope, because the scope is the grant.
    let narrowed = Grant {
        actions: CanonicalSet::from_iter([ActionRight::SessionView]),
        ..held
    };
    assert!(!ViewerScope::from_grant(&narrowed).reads_files());
}

/// The date is tested before `session.view`, so an entry from before the bound is
/// the bound's whether or not the grant carries `session.view`, on every surface. An entry inside
/// the bound of a grant without `session.view` is the missing right's.
#[test]
fn an_entry_from_before_the_bound_is_the_bounds_whether_or_not_the_grant_carries_session_view() {
    let without = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(CUTOFF_MS), false, &[], &[]),
        &[ActionRight::FilesRead],
    )));
    let with = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(CUTOFF_MS), false, &[], &[]),
        &[ActionRight::SessionView],
    )));
    for surface in Surface::ALL {
        for filter in [&without, &with] {
            assert_eq!(
                filter.admit_at(surface, CUTOFF_MS - 1),
                Err(WithheldReason::BeforeHistoryBound),
                "{surface}: an entry from before the bound is the bound's"
            );
        }
        assert_eq!(
            without.admit_at(surface, CUTOFF_MS),
            Err(WithheldReason::NoSessionView),
            "{surface}: an entry inside the bound is the missing right's"
        );
    }
}

/// Whether the host tells a caller how many entries were withheld for `reason`, as the case below
/// states it. The match has no wildcard, so a reason added later has to be placed here.
const fn told_as_a_count(reason: WithheldReason) -> bool {
    match reason {
        WithheldReason::BeforeHistoryBound
        | WithheldReason::NoRetainedHistory
        | WithheldReason::OutsideTheVisibleScreen
        | WithheldReason::NotNamedByTheGrant => false,
        WithheldReason::SourceIntervalOutsideScope | WithheldReason::NoSessionView => true,
    }
}

/// The neutral reason that hides from a
/// device why a question or an approval was kept back arises from the three reasons that are not
/// counted and from nothing else, and it is not counted. Each of the three is seen to become the
/// neutral reason (or the entry is admitted), and none reaches a caller as itself. The walk covers
/// every shape of scope that decides differently, every state, and a moment on each side of the
/// bound.
#[test]
fn the_neutral_reason_arises_only_from_the_three_that_are_not_counted() {
    let named_question = question_id(7);
    let named_approval = approval_resource(7);
    let not_counted = [
        WithheldReason::BeforeHistoryBound,
        WithheldReason::NoRetainedHistory,
        WithheldReason::OutsideTheVisibleScreen,
    ];
    let mut seen = std::collections::BTreeSet::new();
    let mut neutral_from = std::collections::BTreeSet::new();
    for bound in [None, Some(CUTOFF_MS)] {
        for live_screen in [false, true] {
            for actions in [
                &[ActionRight::SessionView][..],
                &[ActionRight::FilesRead][..],
            ] {
                let filter = HistoryFilter::new(ViewerScope::from_grant(&grant(
                    scope(bound, live_screen, &[named_question], &[named_approval]),
                    actions,
                )));
                for at_ms in [CUTOFF_MS - 1, CUTOFF_MS] {
                    let base = filter.admit_at(Surface::LoadedConversation, at_ms);
                    let mut answers = Vec::new();
                    for state in [
                        QuestionState::Pending,
                        QuestionState::Answered,
                        QuestionState::Cancelled,
                        QuestionState::Expired,
                    ] {
                        for id in [named_question, question_id(8)] {
                            answers.push(filter.admit_question(id, at_ms, state));
                        }
                    }
                    for state in [
                        PendingState::Pending,
                        PendingState::Claimed,
                        PendingState::Resolved,
                        PendingState::Cancelled,
                        PendingState::Expired,
                        PendingState::Uncertain,
                    ] {
                        for id in [named_approval, approval_resource(8)] {
                            answers.push(filter.admit_approval(id, at_ms, state));
                        }
                    }
                    for answer in answers {
                        // Each of the three reasons that are not counted reaches a caller as the
                        // neutral reason or not at all, never as itself.
                        if let Err(from) = base
                            && not_counted.contains(&from)
                        {
                            assert!(
                                matches!(answer, Ok(()) | Err(WithheldReason::NotNamedByTheGrant)),
                                "{from} reached a caller as {answer:?}"
                            );
                        }
                        let Err(reason) = answer else { continue };
                        seen.insert(reason);
                        if reason == WithheldReason::NotNamedByTheGrant {
                            let Err(from) = base else {
                                panic!("the neutral reason came from {base:?}");
                            };
                            assert!(
                                not_counted.contains(&from),
                                "the neutral reason came from {from}"
                            );
                            neutral_from.insert(from);
                        } else {
                            assert_eq!(Err(reason), base, "any other reason is the entry's own");
                        }
                        let run = kr_worker::history_filter::Withheld {
                            surface: Surface::LoadedConversation,
                            reason,
                            count: 1,
                            earliest_ms: Some(at_ms),
                            latest_ms: Some(at_ms),
                        };
                        let filtered = kr_worker::history_filter::Filtered {
                            surface: Surface::LoadedConversation,
                            kept: Vec::<u64>::new(),
                            withheld: vec![run],
                        };
                        assert_eq!(
                            filtered.withheld_entries(),
                            u64::from(told_as_a_count(reason)),
                            "{reason} is counted only where it is told as a count"
                        );
                    }
                }
            }
        }
    }
    assert!(
        seen.contains(&WithheldReason::NotNamedByTheGrant)
            && seen.contains(&WithheldReason::NoSessionView),
        "the walk reaches both reasons the two functions give: {seen:?}"
    );
    assert_eq!(
        neutral_from,
        not_counted.into_iter().collect(),
        "the neutral reason arises from each of the three sources"
    );
}

/// The owner's bound is the first moment, and the date is tested before the session view and the
/// owner's own authority: the owner is admitted at moment 0 on every surface because no moment is
/// before its bound, and a viewer that also lacks `session.view` is told the date's reason for
/// what is before its bound and the missing right's reason for what is inside it.
#[test]
fn the_owners_bound_is_the_first_moment_and_the_date_is_tested_first() {
    let scope_of_the_owner = ViewerScope::owner();
    assert_eq!(
        scope_of_the_owner.lower_bound_ms(),
        Some(0),
        "the owner reaches the first moment"
    );
    let owner = HistoryFilter::new(scope_of_the_owner);
    let without_view = HistoryFilter::new(ViewerScope::from_grant(&grant(
        scope(Some(CUTOFF_MS), false, &[], &[]),
        &[ActionRight::FilesRead],
    )));
    for surface in [
        Surface::EventPage,
        Surface::LoadedConversation,
        Surface::SemanticSnapshot,
        Surface::VoiceContext,
    ] {
        for at_ms in [0, 1, CUTOFF_MS, u64::MAX] {
            assert_eq!(
                owner.admit_at(surface, at_ms),
                Ok(()),
                "{surface}: the owner reaches moment {at_ms}"
            );
        }
        assert_eq!(
            without_view.admit_at(surface, CUTOFF_MS - 1),
            Err(WithheldReason::BeforeHistoryBound),
            "{surface}: the date is tested before the session view"
        );
        assert_eq!(
            without_view.admit_at(surface, CUTOFF_MS),
            Err(WithheldReason::NoSessionView),
            "{surface}: inside the bound the missing right decides"
        );
    }
}

/// A grant that reaches no retained history has every entry
/// withheld, with the reason named in the evidence, and is told no count of them.
#[test]
fn a_grant_with_no_retained_history_is_told_no_count_of_what_it_was_kept_from() {
    for (live_screen, reason) in [
        (false, WithheldReason::NoRetainedHistory),
        (true, WithheldReason::OutsideTheVisibleScreen),
    ] {
        let filter = HistoryFilter::new(ViewerScope::from_grant(&grant(
            scope(None, live_screen, &[], &[]),
            &[ActionRight::SessionView],
        )));
        let filtered = filter.filter(Surface::EventPage, retained());
        assert!(filtered.kept.is_empty());
        let run = filtered.withheld.first().expect("one reason");
        assert_eq!(
            (run.reason, run.count),
            (reason, 4),
            "the evidence names it"
        );
        assert_eq!(
            filtered.withheld_entries(),
            0,
            "the caller is told no count"
        );
    }
}
