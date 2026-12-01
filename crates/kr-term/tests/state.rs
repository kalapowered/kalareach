//! Snapshots, geometry, budgets, probes and the pinned terminfo database.
//!
//! The recurring theme is that reconnection must put a screen back without making anything happen
//! a second time, and that every bound is checked before the allocation rather than after it.

use kr_term::budget::{BudgetLimits, GridSize, MAX_CELLS, MAX_COLS, MAX_ROWS, SessionBudget};
use kr_term::engine::{Engine, EngineConfig};
use kr_term::error::{ProbeFailure, TermError};
use kr_term::grid::{CanonicalGrid, Colour};
use kr_term::palette::{PaletteSource, Rgb};
use kr_term::probe::{
    InputContext, NoProbeProfile, PROBE_SET, ProbeItem, ProbeProgress, ProbeSession,
};
use kr_term::snapshot::{
    ActiveBuffer, Delta, HANDOFF_WINDOW_MS, HandoffOutcome, LiveForwardingHandoff, RestoreOp,
    Viewport, restoration_operations,
};
use kr_term::terminfo::{self, Direction};

fn viewport(engine: &Engine) -> Viewport {
    Viewport {
        top_row: 0,
        rows: engine.grid().size().rows,
        left_col: 0,
        cols: engine.grid().size().cols,
    }
}

fn text_of(rows: &[kr_term::grid::GridRow]) -> Vec<String> {
    rows.iter()
        .map(|row| row.runs.iter().map(|run| run.text.as_str()).collect())
        .collect()
}

fn engine() -> Engine {
    Engine::new(EngineConfig::default()).expect("engine")
}

// ------------------------------------------------------------------------ read splits

/// KR-ACC-024: the screen does not depend on where reads end. Printing is followed by a read of the
/// cell the cursor stands on, and that read must change nothing the screen holds: two spaces after
/// an abandoned control sequence leave the same cells whether they arrive in one read or two.
#[test]
fn the_screen_is_the_same_wherever_the_reads_end() {
    // `<`, IND, `ESC [` cancelled by a raw 0x81, two spaces and a lone ESC.
    let input: &[u8] = b"<\x1bD\x1b[\x81  \x1b";
    let mut whole = engine();
    whole.feed(input, 0);
    whole.close(0);
    let mut split = engine();
    for byte in input {
        split.feed(&[*byte], 0);
    }
    split.close(0);
    let whole = whole.snapshot(viewport(&whole), 0).0;
    let split = split.snapshot(viewport(&split), 0).0;
    assert_eq!(whole.rows, split.rows);
    assert_eq!(whole.cursor, split.cursor);
}

/// KR-ACC-024: a combining mark joins the space it follows, whether or not the library stored that
/// space. A blank printed past the end of a row is implicit in the library's compact form of the
/// row, and reading it must not make it vanish: the mark belongs to the cell the person sees.
#[test]
fn a_combining_mark_joins_a_blank_the_library_keeps_implicit() {
    // Column two, two spaces, U+0301, then a letter.
    let input: &[u8] = b"\x1b[2G  \xcc\x81X";
    let mut whole = engine();
    whole.feed(input, 0);
    whole.close(0);
    let mut split = engine();
    for byte in input {
        split.feed(&[*byte], 0);
    }
    split.close(0);
    let whole = whole.snapshot(viewport(&whole), 0).0;
    let split = split.snapshot(viewport(&split), 0).0;
    let first_row = |snapshot: &kr_term::snapshot::Snapshot| text_of(&snapshot.rows)[0].clone();
    assert!(
        first_row(&whole).contains('\u{301}'),
        "the mark is kept: {:?}",
        first_row(&whole)
    );
    assert_eq!(first_row(&whole), first_row(&split));
    assert_eq!(whole.rows, split.rows);
}

// ---------------------------------------------------------------------- geometry

#[test]
fn all_three_geometry_constraints_apply_at_once() {
    assert!(GridSize::new(MAX_COLS, 1).validate().is_ok());
    assert!(GridSize::new(1, MAX_ROWS).validate().is_ok());
    // The independent maxima are not valid together.
    let error = GridSize::new(MAX_COLS, MAX_ROWS)
        .validate()
        .expect_err("2048 by 1024 is 2,097,152 cells");
    let TermError::Geometry { violated, .. } = error else {
        panic!("expected a geometry error");
    };
    assert_eq!(violated, "cells");

    for (cols, rows, expected) in [
        (0, 24, "columns"),
        (MAX_COLS + 1, 24, "columns"),
        (80, 0, "rows"),
        (80, MAX_ROWS + 1, "rows"),
        (2_000, 200, "cells"),
    ] {
        let error = GridSize::new(cols, rows)
            .validate()
            .expect_err("should be refused");
        let TermError::Geometry { violated, .. } = error else {
            panic!("expected a geometry error");
        };
        assert_eq!(violated, expected, "{cols}x{rows}");
    }
    assert_eq!(GridSize::new(MAX_COLS, 128).cells(), Some(MAX_CELLS));
}

#[test]
fn an_invalid_resize_leaves_the_grid_alone() {
    let mut engine = engine();
    let before = engine.grid().size();
    let error = engine
        .resize(GridSize::new(4_000, 4_000), 0)
        .expect_err("refused");
    assert!(matches!(error, TermError::Geometry { .. }));
    assert_eq!(engine.grid().size(), before);
    engine.resize(GridSize::new(100, 30), 0).expect("accepted");
    assert_eq!(engine.grid().size(), GridSize::new(100, 30));
}

#[test]
fn the_budget_refuses_before_it_allocates() {
    let limits = BudgetLimits {
        session_bytes: 4 * 1024,
        ..BudgetLimits::DEFAULT
    };
    let mut budget = SessionBudget::with_limits(limits);
    let error = CanonicalGrid::new(
        GridSize::new(200, 50),
        kr_term::grid::GridConfig::DEFAULT,
        &mut budget,
    )
    .expect_err("the screens do not fit");
    let TermError::Admission {
        cells,
        footprint,
        budget: limit,
        ..
    } = error
    else {
        panic!("a geometry that does not fit is refused as an admission failure: {error}");
    };
    assert_eq!(
        cells, 10_000,
        "the refusal names the cells that were asked for"
    );
    assert!(
        footprint > limit,
        "the refusal names what the cells would cost"
    );
    assert_eq!(
        error.code(),
        kr_protocol::error::ErrorCode::ResourceUnavailable,
        "a geometry the session cannot hold is a resource that is not available"
    );
    assert_eq!(
        budget.committed(),
        0,
        "nothing was committed for a refused allocation"
    );
}

#[test]
fn the_row_cache_is_measured_against_its_own_bound() {
    let mut budget = SessionBudget::new();
    let over = budget.set_row_cache(BudgetLimits::DEFAULT.row_cache_bytes * 2);
    assert!(over, "rows beyond the cache come from the spool");
    assert_eq!(
        budget.usage().rows,
        BudgetLimits::DEFAULT.row_cache_bytes * 2,
        "the measurement is what the rows cost, not what they are allowed to cost"
    );
    assert!(budget.row_cache_over_budget());
    // Eviction is not instant, so the reading stays over until the grid has caught up.
    budget.set_row_cache(BudgetLimits::DEFAULT.row_cache_bytes / 2);
    assert!(!budget.row_cache_over_budget());
}

// --------------------------------------------------------------------- snapshots

#[test]
fn a_snapshot_carries_the_state_a_reconnection_needs() {
    let mut engine = engine();
    engine.feed(
        b"\x1b]2;session\x07\x1b[?1049h\x1b[?2004h\x1b[3;12r\x1b=hello",
        0,
    );
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert_eq!(snapshot.active_buffer, ActiveBuffer::Alternate);
    assert_eq!(snapshot.title.window, "session");
    assert!(snapshot.keypad_application);
    assert!(
        snapshot
            .modes
            .iter()
            .any(|entry| entry.mode == 2004 && entry.enabled)
    );
    assert_eq!(snapshot.margins.top, 2);
    assert_eq!(snapshot.margins.bottom, 11);
    assert!(!snapshot.tab_stops.is_empty());
    assert_eq!(snapshot.output_cursor, engine.output_cursor());
    assert_eq!(
        snapshot.projection_generation,
        engine.projection_generation()
    );
}

/// The pending wrap is part of the snapshot, because the same coordinates place the next
/// character in different cells with and without it.
#[test]
fn a_snapshot_carries_the_pending_wrap() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(4, 3),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let view = viewport(&engine);

    engine.feed(b"abc", 0);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert_eq!((snapshot.cursor.col, snapshot.cursor.row), (3, 0));
    assert!(!snapshot.cursor.pending_wrap);

    // The final column is filled and the cursor stays on it.
    engine.feed(b"d", 0);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert_eq!((snapshot.cursor.col, snapshot.cursor.row), (3, 0));
    assert!(snapshot.cursor.pending_wrap);

    // Moving the cursor cancels it, at the same coordinates.
    engine.feed(b"\x1b[1;4H", 0);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert_eq!((snapshot.cursor.col, snapshot.cursor.row), (3, 0));
    assert!(!snapshot.cursor.pending_wrap);
}

/// Each buffer's saved cursor is carried, with the rendition and the character sets that were
/// saved with it. A restoration that carried only positions would put an application back in the
/// wrong colours.
#[test]
fn a_snapshot_carries_both_saved_cursors() {
    let mut engine = engine();
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert_eq!(snapshot.saved_cursors, [None, None]);

    // Bold red with line drawing designated as G1, saved on the primary buffer.
    engine.feed(b"\x1b)0\x1b[1;31m\x1b[2;4H\x1b7", 0);
    // Green on the alternate buffer with ASCII back in G1, saved there.
    engine.feed(b"\x1b[?1047h\x1b)B\x1b[42m\x1b[3;2H\x1b7", 0);

    let (snapshot, _) = engine.snapshot(view, 0);
    let primary = snapshot.saved_cursors[0]
        .as_ref()
        .expect("the primary buffer saved a cursor");
    assert_eq!(primary.buffer, ActiveBuffer::Primary);
    assert_eq!((primary.col, primary.row), (3, 1));
    assert!(primary.rendition.bold);
    assert_eq!(primary.rendition.foreground, Colour::Indexed(1));
    assert_eq!(primary.charsets.g1, "DecLineDrawing");

    let alternate = snapshot.saved_cursors[1]
        .as_ref()
        .expect("the alternate buffer saved a cursor");
    assert_eq!(alternate.buffer, ActiveBuffer::Alternate);
    assert_eq!((alternate.col, alternate.row), (1, 2));
    assert!(!alternate.rendition.bold);
    assert_eq!(alternate.rendition.background, Colour::Indexed(2));
    assert_eq!(alternate.charsets.g1, "Ascii");

    // Both reach a reconnecting client.
    let saved: Vec<_> = restoration_operations(&snapshot)
        .into_iter()
        .filter_map(|op| match op {
            RestoreOp::SetSavedCursor { cursor } => Some(cursor.buffer),
            _ => None,
        })
        .collect();
    assert_eq!(
        saved,
        vec![ActiveBuffer::Primary, ActiveBuffer::Alternate],
        "a restoration puts back the saved cursor of each buffer"
    );
}

/// A snapshot taken while a full-screen application is running carries what the shell left behind,
/// so leaving the application puts the session back where it was.
#[test]
fn a_snapshot_carries_the_buffer_that_is_not_showing() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(12, 3),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let view = viewport(&engine);
    engine.feed(b"shell one\r\nshell two", 0);

    // Before the switch the buffer that is not showing is the empty alternate one.
    let (snapshot, _) = engine.snapshot(view, 0);
    assert_eq!(snapshot.active_buffer, ActiveBuffer::Primary);
    assert_eq!(snapshot.inactive_rows.len(), 3);
    assert!(
        snapshot.inactive_rows.iter().all(|row| row.runs.is_empty()),
        "the alternate buffer has nothing on it yet"
    );

    engine.feed(b"\x1b[?1049h\x1b[2J\x1b[Hediting", 0);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert_eq!(snapshot.active_buffer, ActiveBuffer::Alternate);
    assert_eq!(text_of(&snapshot.rows), ["editing", "", ""]);
    assert_eq!(
        text_of(&snapshot.inactive_rows),
        ["shell one", "shell two", ""]
    );

    // The buffer that is not showing is painted before the one that is.
    let operations = restoration_operations(&snapshot);
    let first_inactive = operations
        .iter()
        .position(|op| matches!(op, RestoreOp::PaintInactiveRow { .. }))
        .expect("the inactive buffer is painted");
    let first_active = operations
        .iter()
        .position(|op| matches!(op, RestoreOp::PaintRow { .. }))
        .expect("the active buffer is painted");
    assert!(first_inactive < first_active);
}

/// The rows of either buffer can be read a bounded run at a time, and the runs are the screen.
///
/// A caller converting a screen into something else reads it this way rather than taking every row
/// at once, so that the session is never held twice over. What it gets that way has to be exactly
/// what the whole screen is: the same rows, in the same order, with the same identifiers.
#[test]
fn a_buffers_rows_can_be_read_a_run_at_a_time() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(12, 6),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let view = viewport(&engine);
    engine.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive", 0);
    engine.feed(b"\x1b[?1049h\x1b[2J\x1b[Hediting\r\nhere", 0);
    let (snapshot, _) = engine.snapshot(view, 0);

    for (buffer, whole) in [
        (ActiveBuffer::Alternate, &snapshot.rows),
        (ActiveBuffer::Primary, &snapshot.inactive_rows),
    ] {
        let mut walked = Vec::new();
        let mut first = 0;
        loop {
            let run = engine.rows_within(buffer, first, 4);
            if run.is_empty() {
                break;
            }
            assert!(run.len() <= 4, "a run is bounded by what was asked for");
            first += run.len();
            walked.extend(run);
        }
        assert_eq!(
            text_of(&walked),
            text_of(whole),
            "{buffer:?} read a run at a time is the buffer read whole"
        );
        assert_eq!(
            walked.iter().map(|row| row.stable_id).collect::<Vec<_>>(),
            whole.iter().map(|row| row.stable_id).collect::<Vec<_>>(),
            "and every row keeps the identifier it has on the screen"
        );
    }
    assert!(
        engine.rows_within(ActiveBuffer::Primary, 6, 4).is_empty(),
        "a run past the last row is empty, which is how a caller knows it has them all"
    );
}

/// A row that scrolls keeps the columns the pinned width model gave it, including for scalars the
/// grid library's own clustering would fold into one cell.
#[test]
fn a_scrolled_row_keeps_its_columns() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(8, 2),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let view = viewport(&engine);
    // A woman-technologist emoji sequence and a Hangul syllable written as jamo: six columns under
    // the pinned model, two under the library's own clustering.
    engine.feed(
        "\u{1f469}\u{200d}\u{1f4bb}\u{1100}\u{1161}\r\nb\r\nc".as_bytes(),
        0,
    );
    let (snapshot, _) = engine.snapshot(view, 0);

    let history = engine.grid().history_rows(snapshot.oldest_retained_row, 8);
    let row = history.first().expect("the first row has scrolled off");
    assert_eq!(
        row.runs.iter().map(|run| run.cells).sum::<u32>(),
        6,
        "a scrolled row keeps the columns it was given"
    );
    assert_eq!(
        row.runs
            .iter()
            .map(|run| run.text.as_str())
            .collect::<String>(),
        "\u{1f469}\u{200d}\u{1f4bb}\u{1100}\u{1161}"
    );
}

/// Restoration emits rendering operations and nothing that can happen twice.
#[test]
fn restoration_never_replays_a_side_effect() {
    let mut engine = engine();
    // A history full of things that were events when they happened.
    engine.feed(
        b"\x07\x1b]52;c;c2VjcmV0\x1b\\\x1b]9;done\x1b\\\x1b[c\x1b]8;;https://example.invalid/\x1b\\link\x1b]8;;\x1b\\",
        0,
    );
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    let operations = restoration_operations(&snapshot);
    assert!(!operations.is_empty());
    for operation in &operations {
        match operation {
            RestoreOp::ResetProjection { .. }
            | RestoreOp::SetDimensions { .. }
            | RestoreOp::SelectBuffer { .. }
            | RestoreOp::SetPalette { .. }
            | RestoreOp::SetMode { .. }
            | RestoreOp::SetKeypad { .. }
            | RestoreOp::SetKeyboard { .. }
            | RestoreOp::SetTabStops { .. }
            | RestoreOp::SetCharsets { .. }
            | RestoreOp::SetMargins { .. }
            | RestoreOp::PaintRow { .. }
            | RestoreOp::PaintInactiveRow { .. }
            | RestoreOp::RecordHyperlink { .. }
            | RestoreOp::SetHyperlink { .. }
            | RestoreOp::SetRendition { .. }
            | RestoreOp::SetCursor { .. }
            | RestoreOp::SetSavedCursor { .. }
            | RestoreOp::SetTitle { .. } => {}
        }
    }
    // The hyperlink survives as inert metadata.
    assert!(
        operations
            .iter()
            .any(|op| matches!(op, RestoreOp::RecordHyperlink { .. })),
        "a hyperlink range must survive reconnection"
    );
    // The projection reset comes first and the cursor last.
    assert!(matches!(
        operations.first(),
        Some(RestoreOp::ResetProjection { .. })
    ));
    assert!(matches!(
        operations.last(),
        Some(RestoreOp::SetCursor { .. })
    ));
}

#[test]
fn a_buffer_switch_advances_the_projection_generation() {
    let mut engine = engine();
    let before = engine.projection_generation();
    let outcome = engine.feed(b"\x1b[?1049h", 0);
    assert!(outcome.projection_reset);
    assert!(engine.projection_generation() > before);
}

/// A delta carries what changed since the base the client holds, and refuses a base it has lost.
#[test]
fn a_delta_names_its_base_and_carries_only_what_changed() {
    let mut engine = engine();
    engine.feed(b"first line\r\n", 0);
    let base = engine.output_cursor();

    // Nothing has changed since the base, so the delta is empty but valid.
    let generation = engine.projection_generation();
    let delta: Delta = engine
        .delta(base, generation)
        .expect("the base is inside the window");
    assert_eq!(delta.base_cursor, base);
    assert!(delta.rows.is_empty());

    // One more line changes one row, and a mode change travels with it.
    engine.feed(b"\x1b[?25lsecond", 0);
    let delta = engine
        .delta(base, generation)
        .expect("still inside the window");
    assert!(!delta.rows.is_empty(), "the changed row is carried");
    assert!(
        delta
            .modes
            .iter()
            .any(|entry| entry.mode == 25 && !entry.enabled),
        "the mode change travels with it"
    );
    assert_eq!(delta.next_cursor, engine.output_cursor());

    // A base the engine no longer holds is refused.
    let error = engine.delta(base + 1, generation).expect_err("gap");
    assert!(matches!(error, TermError::CursorGap { .. }));

    // So is a base from before a projection reset.
    engine.feed(b"\x1b[?1049h", 0);
    let error = engine
        .delta(base, generation)
        .expect_err("the projection was reset");
    assert!(matches!(error, TermError::CursorGap { .. }));
}

#[test]
fn a_history_page_stays_inside_both_of_its_bounds() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(40, 6),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let mut input = Vec::new();
    for index in 0..3_000 {
        input.extend_from_slice(format!("row {index} with some content\r\n").as_bytes());
    }
    engine.feed(&input, 0);
    let page = engine.history_page(0);
    let limits = engine.budget().limits();
    assert!(page.rows.len() <= limits.history_page_rows);
    let bytes: usize = page
        .rows
        .iter()
        .flat_map(|row| row.runs.iter().map(|run| run.text.len()))
        .sum();
    assert!(bytes <= limits.history_page_bytes);
    assert!(page.more, "a large history reports that more follows");
    assert!(
        page.oldest_retained_row >= 0,
        "the page states its oldest retained row"
    );
}

/// The 250 ms rule: forwarding starts at a parser-ground boundary or not at all.
#[test]
fn live_forwarding_waits_for_a_ground_boundary() {
    let handoff = LiveForwardingHandoff::start(1_000);
    assert_eq!(handoff.poll(1_000, None), HandoffOutcome::Waiting);
    assert_eq!(
        handoff.poll(1_100, Some(42)),
        HandoffOutcome::Ready { cursor: 42 }
    );
    assert_eq!(
        handoff.poll(1_000 + HANDOFF_WINDOW_MS, None),
        HandoffOutcome::StayProjected,
        "without a boundary the attachment stays projected"
    );
}

#[test]
fn the_engine_reports_a_boundary_only_when_it_has_one() {
    let mut engine = engine();
    engine.feed(b"text", 0);
    assert_eq!(engine.ground_boundary(), Some(engine.output_cursor()));
    engine.feed(b"\x1b[1;", 0);
    assert_eq!(
        engine.ground_boundary(),
        None,
        "never start forwarding inside a sequence"
    );
    engine.feed(b"31m", 0);
    assert_eq!(engine.ground_boundary(), Some(engine.output_cursor()));
}

// ------------------------------------------------------------------------ probes

#[test]
fn the_probe_set_ends_with_device_attributes() {
    assert_eq!(PROBE_SET.last(), Some(&ProbeItem::DeviceAttributes));
    assert!(
        PROBE_SET
            .iter()
            .filter(|item| **item == ProbeItem::DeviceAttributes)
            .count()
            == 1
    );
    // Asking a subset still ends with the terminator, and asks for it only once.
    let (_, request) = ProbeSession::start(
        0,
        InputContext::Clean,
        &[ProbeItem::Version, ProbeItem::DeviceAttributes],
    )
    .expect("clean stream");
    assert!(request.ends_with(b"\x1b[c"));
    assert_eq!(request.windows(4).filter(|w| *w == b"\x1b[0c").count(), 0);
}

#[test]
fn a_probe_completes_on_its_terminator() {
    let (mut session, request) =
        ProbeSession::start(0, InputContext::Clean, PROBE_SET).expect("clean stream");
    assert!(request.ends_with(b"\x1b[c"), "the terminator is asked last");
    assert_eq!(
        session
            .observe(b"\x1bP>|iTerm2 3.5\x1b\\", 10)
            .expect("answer"),
        ProbeProgress::Collecting
    );
    assert_eq!(
        session
            .observe(b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\", 20)
            .expect("answer"),
        ProbeProgress::Collecting
    );
    assert_eq!(
        session
            .observe(b"\x1b]11;rgb:0000/0000/0000\x1b\\", 30)
            .expect("answer"),
        ProbeProgress::Collecting
    );
    assert_eq!(
        session.observe(b"\x1b[?0u", 33).expect("answer"),
        ProbeProgress::Collecting
    );
    assert_eq!(
        session.observe(b"\x1b[?2026;2$y", 35).expect("answer"),
        ProbeProgress::Collecting
    );
    assert_eq!(
        session
            .observe(b"\x1b[?62;1;6;22c", 40)
            .expect("terminator"),
        ProbeProgress::Complete
    );
    let outcome = session.finish(50).expect("complete");
    let palette = outcome.adopt_palette().expect("colours were shared");
    assert_eq!(palette.source(), PaletteSource::ClientPreference);
    assert_eq!(
        palette.dynamic(kr_term::palette::DynamicColour::Foreground),
        Rgb::new(0xff, 0xff, 0xff)
    );
}

/// KR-REQ-08.84: a mode report is read where a terminal gives one and defaulted where it does not.
///
/// Every question a probe asks must be answered, because the attachment acts on the answer. A mode
/// report is the one question that is not like that: the mode already has a documented default, and
/// that default is what a restoration used before anything was asked. So a terminal that answers is
/// restored to what it reported, one that stays silent is restored to the default, and neither is a
/// failed handshake.
#[test]
fn a_mode_report_is_read_where_it_is_given_and_defaulted_where_it_is_not() {
    use kr_term::probe::{ProbeAnswer, SavedMode};

    let asked: Vec<ProbeItem> = SavedMode::ALL
        .iter()
        .copied()
        .map(ProbeItem::Mode)
        .chain([ProbeItem::DeviceAttributes])
        .collect();
    let (mut session, request) =
        ProbeSession::start(0, InputContext::Clean, &asked).expect("clean stream");
    assert!(request.ends_with(b"\x1b[c"), "the terminator is asked last");
    for mode in SavedMode::ALL {
        let question = format!("\x1b[?{}$p", mode.number());
        assert!(
            request
                .windows(question.len())
                .any(|window| window == question.as_bytes()),
            "each mode is asked about: {:?}",
            String::from_utf8_lossy(&request)
        );
    }

    // Two of the six answer; the terminator ends the exchange for all of them.
    session
        .observe(b"\x1b[?1000;1$y\x1b[?25;2$y\x1b[?62;22c", 10)
        .expect("the answers are well formed");
    let outcome = session
        .finish(20)
        .expect("silence on a mode report is not a failed exchange");
    assert_eq!(
        outcome.answer(ProbeItem::Mode(SavedMode::MouseClicks)),
        Some(&ProbeAnswer::ModeStatus(1)),
        "what the terminal reported is what was recorded"
    );
    assert_eq!(
        outcome.answer(ProbeItem::Mode(SavedMode::CursorVisible)),
        Some(&ProbeAnswer::ModeStatus(2))
    );
    assert!(
        outcome
            .answer(ProbeItem::Mode(SavedMode::BracketedPaste))
            .is_none(),
        "and a mode it said nothing about is one nothing was recorded for"
    );

    // The rule the mode reports are an exception to still holds for everything else: a capability
    // question this exchange asked and did not get an answer to fails the attach.
    let (mut session, _) = ProbeSession::start(
        0,
        InputContext::Clean,
        &[ProbeItem::KittyKeyboard, ProbeItem::DeviceAttributes],
    )
    .expect("clean stream");
    session
        .observe(b"\x1b[?62;22c", 10)
        .expect("the terminator is well formed");
    assert!(
        session.finish(20).is_err(),
        "a capability the attachment would act on is still required"
    );
}

/// KR-REQ-08.42: a terminal is free to answer across two reads, and the answer still counts.
#[test]
fn an_answer_split_across_two_reads_is_still_an_answer() {
    let (mut session, _) =
        ProbeSession::start(0, InputContext::Clean, PROBE_SET).expect("clean stream");
    // Every answer arrives in halves, the terminator included. Nothing here is a whole sequence.
    for half in [
        &b"\x1bP>|iTe"[..],
        &b"rm2 3.5\x1b\\"[..],
        &b"\x1b]10;rgb:ff"[..],
        &b"ff/ffff/ffff\x1b\\"[..],
        &b"\x1b]11;rgb:00"[..],
        &b"00/0000/0000\x1b\\"[..],
        &b"\x1b[?0"[..],
        &b"u"[..],
        &b"\x1b[?2026"[..],
        &b";2$y"[..],
        &b"\x1b[?62;1"[..],
    ] {
        assert_eq!(
            session.observe(half, 10).expect("a half of an answer"),
            ProbeProgress::Collecting,
            "{:?} is half of something",
            String::from_utf8_lossy(half)
        );
    }
    assert_eq!(
        session.observe(b";6;22c", 40).expect("the terminator"),
        ProbeProgress::Complete,
        "the last half of the terminator finishes the exchange"
    );
    let outcome = session.finish(50).expect("every question was answered");
    assert!(
        outcome.typed().is_empty(),
        "and none of it was mistaken for typing: {:?}",
        String::from_utf8_lossy(outcome.typed())
    );
    let palette = outcome.adopt_palette().expect("colours were shared");
    assert_eq!(palette.source(), PaletteSource::ClientPreference);
}

/// KR-REQ-08.43: what the person typed around the answers is theirs, whole keys and half ones.
#[test]
fn the_typing_around_the_answers_comes_back_whole() {
    let (mut session, _) =
        ProbeSession::start(0, InputContext::Clean, &[ProbeItem::DeviceAttributes])
            .expect("clean stream");
    // Typed before the terminator, then the terminator, then more typing with an unfinished key
    // at the end of it: the person pressed something whose sequence has not arrived yet.
    session.observe(b"ab", 5).expect("typing");
    assert_eq!(
        session
            .observe(b"\x1b[?62;22c", 10)
            .expect("the terminator"),
        ProbeProgress::Complete
    );
    session.observe(b"cd\x1b[", 12).expect("more typing");
    let outcome = session.finish(20).expect("complete");
    assert_eq!(
        outcome.typed(),
        b"abcd\x1b[",
        "every byte the person typed, in order: {:?}",
        String::from_utf8_lossy(outcome.typed())
    );
}

/// KR-REQ-08.43: an exchange that failed still gives back what the person typed into it.
#[test]
fn a_failed_exchange_still_gives_back_the_typing() {
    let (mut session, _) =
        ProbeSession::start(0, InputContext::Clean, &[ProbeItem::DeviceAttributes])
            .expect("clean stream");
    session.observe(b"hel", 5).expect("typing");
    session.observe(b"lo", 6).expect("typing");
    assert!(session.observe(b"\x1b[", 1_001).is_err(), "the deadline");
    assert_eq!(
        session.into_typing(),
        b"hello",
        "the keys are the person's whatever the terminal did"
    );
}

#[test]
fn a_probe_without_its_terminator_fails_the_attach() {
    let (mut session, _) =
        ProbeSession::start(0, InputContext::Clean, PROBE_SET).expect("clean stream");
    session
        .observe(b"\x1b]11;rgb:0000/0000/0000\x1b\\", 10)
        .expect("answer");
    let error = session.finish(500).expect_err("no terminator");
    assert!(matches!(
        error,
        TermError::ProbeFailed {
            reason: ProbeFailure::NoTerminator
        }
    ));
}

#[test]
fn a_probe_that_runs_out_of_time_fails_rather_than_forwarding() {
    let (mut session, _) =
        ProbeSession::start(0, InputContext::Clean, PROBE_SET).expect("clean stream");
    let error = session
        .observe(b"\x1b[?62;1;22c", 1_001)
        .expect_err("deadline");
    assert!(matches!(
        error,
        TermError::ProbeFailed {
            reason: ProbeFailure::DeadlinePassed
        }
    ));
    assert!(!session.is_complete());
}

#[test]
fn a_contaminated_stream_cannot_be_probed_again() {
    let error = ProbeSession::start(0, InputContext::Contaminated, PROBE_SET).expect_err("refused");
    assert!(matches!(
        error,
        TermError::ProbeFailed {
            reason: ProbeFailure::ContaminatedInput
        }
    ));
}

#[test]
fn a_no_probe_attach_asks_the_terminal_nothing() {
    let conservative = NoProbeProfile::ConservativeProjected {
        palette: PaletteSource::DarkPreset,
    };
    assert_eq!(conservative.palette().source(), PaletteSource::DarkPreset);
    let saved = NoProbeProfile::Saved {
        id: "ghostty-1.0-qualified".to_owned(),
        palette: PaletteSource::LightPreset,
    };
    assert_eq!(saved.palette().source(), PaletteSource::LightPreset);
    // The light preset really is a light palette.
    assert_eq!(
        saved
            .palette()
            .dynamic(kr_term::palette::DynamicColour::Background),
        Rgb::new(0xff, 0xff, 0xff)
    );
}

#[test]
fn the_palette_source_is_recorded_and_survives_a_snapshot() {
    let mut engine = Engine::new(EngineConfig {
        palette_source: PaletteSource::LightPreset,
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert_eq!(snapshot.palette.source, PaletteSource::LightPreset);
    engine.adopt_palette(kr_term::palette::Palette::from_client_preference(
        Rgb::new(1, 2, 3),
        Rgb::new(4, 5, 6),
    ));
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert_eq!(snapshot.palette.source, PaletteSource::ClientPreference);
    assert_eq!(snapshot.palette.foreground, Rgb::new(1, 2, 3));
}

// ---------------------------------------------------------------------- terminfo

/// KR-REQ-08.11, the part about the pinned terminfo database: every output sequence the database
/// advertises has a supported class. Each output capability's own value, expanded with its
/// representative arguments, lexes into classes the canonical grid knows and the policy does not
/// refuse. Not shown here: the input, report and data entries, which the cases below examine
/// against the code that owns their bytes; any argument value other than an entry's representative
/// one; and the capability manifest's signature, which the release tree's cases show.
#[test]
fn every_advertised_capability_has_a_class() {
    let coverage = terminfo::coverage();
    assert!(!coverage.is_empty());
    let output = coverage
        .iter()
        .filter(|entry| entry.direction == Direction::Output)
        .count();
    assert!(output > 50, "the database advertises real output sequences");
    for entry in &coverage {
        assert!(
            entry.supported,
            "capability {} produced classes {:?}",
            entry.name, entry.classes
        );
    }
}

/// KR-REQ-08.11: every entry of the pinned database has a class, whatever its kind, and is examined
/// and equal to what owns its bytes. An output entry's class is the sequence classes its expansion
/// lexes into; an input, report or data entry's class is the kind of its owner (key, reply or
/// table). One assertion names every entry that fails.
#[test]
fn every_entry_of_the_database_has_a_class_and_is_examined() {
    let strings = terminfo::strings();
    let coverage = terminfo::coverage();
    assert_eq!(coverage.len(), strings.len(), "one record for each entry");
    let mut failing: Vec<&str> = Vec::new();
    for (cap, entry) in strings.iter().zip(&coverage) {
        let has_class = match (cap.direction, &entry.owner) {
            (Direction::Output, None) => !entry.classes.is_empty(),
            (Direction::Input, Some(owner)) => owner.class() == "key",
            (Direction::Report, Some(owner)) => owner.class() == "reply",
            (Direction::Data, Some(owner)) => owner.class() == "table",
            _ => false,
        };
        if entry.name != cap.name || !entry.checked || !has_class || !entry.supported {
            failing.push(cap.name);
        }
    }
    assert!(
        failing.is_empty(),
        "{} entries are not examined, have no class or differ from their owner: {failing:?}",
        failing.len()
    );
}

/// KR-REQ-08.11: an input entry is the bytes the client's key encoder sends for the key it names,
/// under the ordinary encoding with application cursor keys, the mode the database's own `smkx`
/// sets. The spellings below are written by hand from xterm's control-sequence document, not read
/// from the encoder or from the database, because a vector made from the encoder's own output
/// would compare it with itself. The case names each entry that disagrees.
#[test]
fn every_input_entry_equals_the_clients_key_spelling() {
    let by_hand: [(&str, &[u8]); 35] = [
        ("kcuu1", b"\x1bOA"),
        ("kcud1", b"\x1bOB"),
        ("kcuf1", b"\x1bOC"),
        ("kcub1", b"\x1bOD"),
        ("khome", b"\x1bOH"),
        ("kend", b"\x1bOF"),
        ("kb2", b"\x1bOE"),
        ("kUP", b"\x1b[1;2A"),
        ("kRIT5", b"\x1b[1;5C"),
        ("kLFT3", b"\x1b[1;3D"),
        ("kHOM3", b"\x1b[1;3H"),
        ("kDC5", b"\x1b[3;5~"),
        ("kUP4", b"\x1b[1;4A"),
        ("kDN6", b"\x1b[1;6B"),
        ("kLFT7", b"\x1b[1;7D"),
        ("kind", b"\x1b[1;2B"),
        ("kri", b"\x1b[1;2A"),
        ("kf1", b"\x1bOP"),
        ("kf4", b"\x1bOS"),
        ("kf5", b"\x1b[15~"),
        ("kf12", b"\x1b[24~"),
        ("kf13", b"\x1b[1;2P"),
        ("kf17", b"\x1b[15;2~"),
        ("kf25", b"\x1b[1;5P"),
        ("kf37", b"\x1b[1;6P"),
        ("kf49", b"\x1b[1;3P"),
        ("kf61", b"\x1b[1;4P"),
        ("kf63", b"\x1b[1;4R"),
        ("kdch1", b"\x1b[3~"),
        ("kich1", b"\x1b[2~"),
        ("kcbt", b"\x1b[Z"),
        ("kbs", b"\x7f"),
        ("kmous", b"\x1b[M"),
        ("PS", b"\x1b[200~"),
        ("PE", b"\x1b[201~"),
    ];
    let strings = terminfo::strings();
    let coverage = terminfo::coverage();
    let mut disagree: Vec<String> = Vec::new();
    let mut inputs = 0;
    for (cap, entry) in strings.iter().zip(&coverage) {
        if cap.direction != Direction::Input {
            continue;
        }
        inputs += 1;
        let own = terminfo::Owner::Key(cap.value.as_bytes().to_vec());
        if !entry.checked || !entry.supported || entry.owner.as_ref() != Some(&own) {
            disagree.push(format!(
                "{}: entry {:02x?}, encoder {:02x?}",
                cap.name,
                cap.value.as_bytes(),
                entry.owner
            ));
        }
    }
    assert!(inputs > 100, "the database advertises the whole key set");
    for (name, spelling) in by_hand {
        let cap = strings
            .iter()
            .find(|cap| cap.name == name)
            .unwrap_or_else(|| panic!("{name} is advertised"));
        let entry = coverage.iter().find(|entry| entry.name == name);
        let owner = entry.and_then(|entry| entry.owner.as_ref());
        if cap.value.as_bytes() != spelling
            || owner != Some(&terminfo::Owner::Key(spelling.to_vec()))
        {
            disagree.push(format!(
                "{name}: by hand {spelling:02x?}, entry {:02x?}, encoder {owner:02x?}",
                cap.value.as_bytes()
            ));
        }
    }
    assert!(
        disagree.is_empty(),
        "{} input entries differ from the key spelling: {disagree:#?}",
        disagree.len()
    );
}

/// The one reply the engine writes to `query` after `setup`.
fn reply_after(setup: &[u8], query: &[u8]) -> Vec<u8> {
    let mut engine = engine();
    engine.feed(setup, 0);
    engine.feed(query, 0);
    let replies = engine
        .lane_mut()
        .drain(kr_term::lane::LaneGate::default(), 4096, 0);
    assert_eq!(replies.len(), 1, "one reply to {query:02x?}");
    replies[0].bytes().to_vec()
}

/// KR-REQ-08.11: the two report entries are what the engine answers. `u8` is the reply to the query
/// `u9` expands to; `u6` is the reply to the query `u7` expands to, at the cursor position the
/// record names, and its own pattern filled in for that position gives the same bytes. The pattern
/// holds both coordinate slots, and filled in for further cursor positions it gives the engine's
/// reply at each.
#[test]
fn the_report_entries_equal_the_engines_replies() {
    let strings = terminfo::strings();
    let coverage = terminfo::coverage();
    let value = |name: &str| -> &'static str {
        strings
            .iter()
            .find(|cap| cap.name == name)
            .unwrap_or_else(|| panic!("{name} is advertised"))
            .value
    };
    let record = |name: &str| coverage.iter().find(|entry| entry.name == name);
    let mut disagree: Vec<String> = Vec::new();

    let da1 = reply_after(b"", value("u9").as_bytes());
    let u8_record = record("u8");
    if !u8_record.is_some_and(|entry| entry.checked && entry.supported)
        || u8_record.and_then(|entry| entry.owner.as_ref())
            != Some(&terminfo::Owner::Reply(da1.clone()))
        || value("u8").as_bytes() != da1
    {
        disagree.push(format!("u8: engine {da1:02x?}, record {u8_record:?}"));
    }

    // The pinned pattern stands for both coordinates, so that it holds for every cursor position: a
    // literal reply, or a pattern with one coordinate fixed, equals the reply at one position only.
    // Terminfo never pushes a parameter for this entry, so `expand` would print zeros; the slots
    // `%i%d;%d` stand for the row and the column, counted from one as the reply counts, and are
    // filled in by hand here.
    let u6_pattern = value("u6");
    if u6_pattern.matches("%d").count() != 2 {
        disagree.push(format!(
            "u6: the pattern {u6_pattern:?} does not hold both coordinate slots"
        ));
    }
    for (row, column) in [(1, 1), (5, 10), (12, 40), (20, 70)] {
        let at_position = reply_after(
            format!("\x1b[{row};{column}H").as_bytes(),
            value("u7").as_bytes(),
        );
        let filled = u6_pattern
            .replace("%i%d;%d", &format!("{row};{column}"))
            .into_bytes();
        if filled != at_position {
            disagree.push(format!(
                "u6 at {row};{column}: engine {at_position:02x?}, pattern {filled:02x?}"
            ));
        }
    }

    let u6_record = record("u6");
    let owner = u6_record.and_then(|entry| entry.owner.as_ref());
    let position = match owner {
        Some(terminfo::Owner::Reply(bytes)) => std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| text.strip_prefix("\x1b[")?.strip_suffix('R'))
            .and_then(|text| text.split_once(';'))
            .and_then(|(row, column)| {
                Some((row.parse::<i32>().ok()?, column.parse::<i32>().ok()?))
            }),
        _ => None,
    };
    match (owner, position) {
        (Some(terminfo::Owner::Reply(bytes)), Some((row, column))) => {
            let engine_reply = reply_after(
                format!("\x1b[{row};{column}H").as_bytes(),
                value("u7").as_bytes(),
            );
            // The entry's own pattern with its number slots filled by hand. Terminfo never pushes a
            // parameter for this entry, so `expand` would print zeros: `%i%d;%d` stands for the
            // row and the column, counted from one as the reply counts.
            let pattern = value("u6")
                .replace("%i%d;%d", &format!("{row};{column}"))
                .into_bytes();
            if !u6_record.is_some_and(|entry| entry.checked && entry.supported)
                || row <= 1
                || column <= 1
                || row == column
                || &engine_reply != bytes
                || &pattern != bytes
            {
                disagree.push(format!(
                    "u6: record {bytes:02x?}, engine {engine_reply:02x?}, pattern {pattern:02x?}"
                ));
            }
        }
        _ => disagree.push(format!("u6: no reply recorded, record {u6_record:?}")),
    }
    assert!(
        disagree.is_empty(),
        "report entries that differ from the engine's reply: {disagree:#?}"
    );
}

/// KR-REQ-08.11: the data entry `acsc` is the line-drawing set the engine draws once `smacs` has
/// designated it. The table below is written by hand from xterm's control-sequence document, the
/// DEC special graphics set that `ESC ( 0` designates (the VT100 table of it), not read from the
/// engine or from the examination. The set is keyed by the first character of a pair, the curses
/// name an application asks for; the glyph recorded for the pair's second character, which is what
/// the engine draws, must be that name's glyph. The case names each pair that differs and asserts
/// that the record holds a glyph for every pair of the entry.
#[test]
fn the_line_drawing_entry_equals_the_engines_set() {
    let by_hand: [(char, char); 26] = [
        ('`', '\u{25c6}'),
        ('a', '\u{2592}'),
        ('f', '\u{00b0}'),
        ('g', '\u{00b1}'),
        ('i', '\u{240b}'),
        ('j', '\u{2518}'),
        ('k', '\u{2510}'),
        ('l', '\u{250c}'),
        ('m', '\u{2514}'),
        ('n', '\u{253c}'),
        ('o', '\u{23ba}'),
        ('p', '\u{23bb}'),
        ('q', '\u{2500}'),
        ('r', '\u{23bc}'),
        ('s', '\u{23bd}'),
        ('t', '\u{251c}'),
        ('u', '\u{2524}'),
        ('v', '\u{2534}'),
        ('w', '\u{252c}'),
        ('x', '\u{2502}'),
        ('y', '\u{2264}'),
        ('z', '\u{2265}'),
        ('{', '\u{03c0}'),
        ('|', '\u{2260}'),
        ('}', '\u{00a3}'),
        ('~', '\u{00b7}'),
    ];
    let entry = terminfo::coverage()
        .into_iter()
        .find(|entry| entry.name == "acsc")
        .expect("acsc is advertised");
    assert!(entry.checked, "acsc is examined");
    assert!(entry.supported, "every pair of acsc is drawn");
    let Some(terminfo::Owner::Table(glyphs)) = entry.owner else {
        panic!("acsc has no table of glyphs in its record");
    };
    let acsc = terminfo::strings()
        .iter()
        .find(|cap| cap.name == "acsc")
        .expect("acsc is advertised")
        .value;
    assert_eq!(
        glyphs.len(),
        acsc.chars().count() / 2,
        "a glyph for every pair"
    );
    let characters: Vec<char> = acsc.chars().collect();
    let pairs: Vec<&[char]> = characters.chunks(2).collect();
    let mut disagree: Vec<String> = Vec::new();
    for (index, pair) in pairs.iter().enumerate() {
        let (name, sent) = (pair[0], pair[1]);
        let Some((_, drawn)) = by_hand.iter().find(|(known, _)| *known == name) else {
            disagree.push(format!("{name}: not in the hand-written set"));
            continue;
        };
        let recorded = glyphs
            .get(index)
            .map(|(character, glyph)| (*character, glyph.as_str()));
        if recorded != Some((sent, drawn.to_string().as_str())) {
            disagree.push(format!(
                "{name}{sent}: by hand {drawn:?} for the name {name}, recorded {recorded:?}"
            ));
        }
    }
    for (name, drawn) in by_hand {
        if !pairs.iter().any(|pair| pair[0] == name) {
            disagree.push(format!("{name}: by hand {drawn:?}, no pair names it"));
        }
    }
    assert!(
        disagree.is_empty(),
        "pairs that differ from the line-drawing set: {disagree:#?}"
    );
}

/// KR-REQ-08.11: the pinned mode-setting string sets the application cursor keys and the resetting
/// string resets them, and neither changes any other mode, the keypad or the keyboard protocol, from
/// a fresh terminal or from one whose application has chosen every mode away from its default. The
/// strings are written by hand and the modes are what a fresh engine records, so the case does not
/// use the examination. The description selects no keypad, so no entry names a keypad application
/// form, and a keypad that an application selected by itself is the application's.
#[test]
fn the_mode_strings_select_and_reset_only_the_cursor_keys() {
    let value = |name: &str| -> &'static str {
        terminfo::strings()
            .iter()
            .find(|cap| cap.name == name)
            .map(|cap| cap.value)
            .unwrap_or_else(|| panic!("the database has no {name}"))
    };
    assert_eq!(value("smkx"), "\x1b[?1h");
    assert_eq!(value("rmkx"), "\x1b[?1l");
    use kr_term::modes::ModeKind;
    // An application that chose every tracked mode away from its default, the keypad included, with
    // a `modifyOtherKeys` level and a Kitty flag in force.
    let mut away: Vec<u8> = Vec::new();
    for (kind, mode, default) in engine().modes().tracked() {
        let private = if kind == ModeKind::Dec { "?" } else { "" };
        let final_byte = if default { 'l' } else { 'h' };
        away.extend(format!("\x1b[{private}{mode}{final_byte}").into_bytes());
    }
    away.extend_from_slice(b"\x1b[>4;1m\x1b[>1u");
    for (label, setup) in [
        ("a fresh terminal", &b""[..]),
        ("an application that chose every mode", &away[..]),
    ] {
        let mut engine = engine();
        engine.feed(setup, 0);
        engine.quiesce(0);
        let start = engine.modes().clone();
        engine.feed(value("smkx").as_bytes(), 0);
        engine.quiesce(0);
        let mut expected = start.clone();
        expected.set(ModeKind::Dec, 1, true);
        assert_eq!(
            *engine.modes(),
            expected,
            "{label}: smkx sets the cursor keys and leaves every other mode as it was"
        );
        engine.feed(value("rmkx").as_bytes(), 0);
        engine.quiesce(0);
        let mut expected = start;
        expected.set(ModeKind::Dec, 1, false);
        assert_eq!(
            *engine.modes(),
            expected,
            "{label}: rmkx resets the cursor keys and leaves every other mode as it was"
        );
    }
}

/// The database matches the responder: `u8` states the reply `u9` actually produces.
#[test]
fn the_database_agrees_with_the_responder() {
    let mut engine = engine();
    engine.feed(b"\x1b[c", 0);
    let replies = engine
        .lane_mut()
        .drain(kr_term::lane::LaneGate::default(), 4096, 0);
    let expected = terminfo::strings()
        .iter()
        .find(|cap| cap.name == "u8")
        .expect("u8 is advertised");
    assert_eq!(replies[0].bytes(), expected.value.as_bytes());

    let u9 = terminfo::strings()
        .iter()
        .find(|cap| cap.name == "u9")
        .expect("u9 is advertised");
    assert_eq!(u9.value.as_bytes(), b"\x1b[c");
}

/// The database does not advertise a feature the profile refuses.
#[test]
fn the_database_advertises_nothing_the_profile_refuses() {
    for cap in terminfo::strings() {
        assert!(
            !cap.value.contains("\x1b[?3l") && !cap.value.contains("\x1b[?3h"),
            "{} touches DECCOLM, which belongs to the geometry owner",
            cap.name
        );
    }
    assert!(
        !terminfo::booleans().contains(&"mc5i"),
        "kr-vt/1 has no printer"
    );
    assert!(terminfo::lookup("mc5").is_none());
    assert!(terminfo::lookup("Tc").is_some(), "truecolour is advertised");
    assert!(terminfo::lookup("Ms").is_some(), "OSC 52 is advertised");
}

#[test]
fn hex_round_trips_through_the_capability_encoding() {
    for text in [&b"TN"[..], b"colors", b"", b"Smulx"] {
        let encoded = terminfo::to_hex(text);
        assert_eq!(
            terminfo::from_hex(encoded.as_bytes()).as_deref(),
            Some(text)
        );
    }
    assert_eq!(terminfo::from_hex(b"abc"), None, "odd length is not hex");
    assert_eq!(terminfo::from_hex(b"zz"), None, "non-hex is not hex");
}

/// A snapshot carries the keyboard negotiation an input encoder has to reproduce.
#[test]
fn a_snapshot_carries_the_keyboard_protocol() {
    let mut engine = engine();
    engine.feed(b"\x1b[>4;2m\x1b[>1u\x1b[>3u", 0);
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert_eq!(snapshot.keyboard.modify_other_keys, 2);
    assert_eq!(snapshot.keyboard.primary.flags, Some(3));
    assert_eq!(
        snapshot.keyboard.primary.stack.len(),
        2,
        "the flag stack survives with it"
    );
    assert!(
        restoration_operations(&snapshot)
            .iter()
            .any(|op| matches!(op, RestoreOp::SetKeyboard { .. }))
    );
}

/// A snapshot carries the current rendition rather than a default.
#[test]
fn a_snapshot_carries_the_current_rendition() {
    let mut engine = engine();
    engine.feed(b"\x1b[1;4;31mtext", 0);
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert!(snapshot.rendition.bold);
    assert_eq!(
        snapshot.rendition.underline,
        kr_term::grid::UnderlineStyle::Single
    );
    assert_eq!(
        snapshot.rendition.foreground,
        kr_term::grid::Colour::Indexed(1)
    );
}

/// A snapshot carries every dynamic colour, not only the foreground and background.
#[test]
fn a_snapshot_carries_the_whole_palette() {
    let mut engine = engine();
    engine.feed(b"\x1b]12;#010203\x1b\\\x1b]17;#040506\x1b\\", 0);
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert_eq!(snapshot.palette.cursor, Rgb::new(1, 2, 3));
    assert_eq!(snapshot.palette.selection_background, Rgb::new(4, 5, 6));
}

/// A question the probe asked and the terminal did not answer fails the attach.
#[test]
fn a_probe_without_every_answer_fails() {
    // The terminator arrives, so nothing is still in flight, and one question is unanswered. The
    // attach fails rather than recording the silence as a capability the terminal lacks.
    let (mut session, _) =
        ProbeSession::start(0, InputContext::Clean, PROBE_SET).expect("clean stream");
    session.observe(b"\x1b[?62;22c", 10).expect("terminator");
    let error = session.finish(20).expect_err("an unanswered question");
    assert!(matches!(
        error,
        TermError::ProbeFailed {
            reason: ProbeFailure::MissingAnswer
        }
    ));
}

/// A caller that needs less asks less, and every question it did ask is answered.
#[test]
fn a_probe_asks_only_what_its_profile_needs() {
    let (mut session, request) =
        ProbeSession::start(0, InputContext::Clean, &[ProbeItem::DeviceAttributes])
            .expect("clean stream");
    assert_eq!(request, b"\x1b[c".to_vec());
    session.observe(b"\x1b[?62;22c", 10).expect("terminator");
    let outcome = session.finish(20).expect("complete");
    assert_eq!(outcome.asked(), vec![ProbeItem::DeviceAttributes]);
    assert!(outcome.adopt_palette().is_none());
}

/// The synchronised-output probe reads a real DECRPM reply.
#[test]
fn the_probe_reads_a_mode_report_in_its_real_form() {
    let (mut session, _) = ProbeSession::start(
        0,
        InputContext::Clean,
        &[ProbeItem::SynchronisedOutput, ProbeItem::DeviceAttributes],
    )
    .expect("clean stream");
    session
        .observe(b"\x1b[?2026;2$y\x1b[?62;22c", 10)
        .expect("answers");
    let outcome = session.finish(20).expect("complete");
    assert_eq!(
        outcome.answer(ProbeItem::SynchronisedOutput),
        Some(&kr_term::probe::ProbeAnswer::ModeStatus(2))
    );
}

// -------------------------------------------- deltas, snapshots, probes and reservation charges

/// Two clients reading deltas from two different bases never clear each other's changes.
#[test]
fn a_delta_belongs_to_the_base_it_names() {
    let mut engine = engine();
    engine.feed(b"first\r\n", 0);
    let older = engine.output_cursor();
    engine.feed(b"\x1b]2;renamed\x07", 0);
    let newer = engine.output_cursor();
    engine.feed(b"\x1b[?25l", 0);

    // The client on the newer base sees only the mode change.
    let generation = engine.projection_generation();
    let recent = engine.delta(newer, generation).expect("inside the window");
    assert!(recent.title.is_none(), "the title changed before this base");
    assert!(recent.modes.iter().any(|entry| entry.mode == 25));

    // The client on the older base still sees the title, after the other client read.
    let behind = engine.delta(older, generation).expect("inside the window");
    assert_eq!(
        behind.title.as_ref().map(|entry| entry.window.as_str()),
        Some("renamed"),
        "one client's read does not clear another client's changes"
    );
    assert!(behind.modes.iter().any(|entry| entry.mode == 25));

    // Reading again returns the same answer: nothing was consumed.
    let again = engine.delta(older, generation).expect("inside the window");
    assert_eq!(behind.title, again.title);
}

/// What only describes the screen is named apart from what draws it, so a caller shown the live
/// screen alone can be sent the second and none of the first.
///
/// A title, a link's target, a working directory and a shell's marks are forwarded to a terminal
/// as they were written, and each tells whoever reads it something the screen's text does not. The
/// palette and the text are what draws the screen.
#[test]
fn the_forwarded_stream_names_apart_what_only_describes_the_screen() {
    let mut engine = engine();
    let stream: &[u8] = b"\x1b]0;a-title\x07text \x1b]8;;https://example.invalid/target\x1b\\link\
        \x1b]8;;\x1b\\ \x1b]7;file://host/directory\x1b\\\x1b]133;A\x1b\\\x1b]1337;CurrentDir=/directory\x07\
        \x1b]4;1;rgb:ff/00/00\x07\x1b]10;rgb:00/ff/00\x07\x1b[31mred\r\n";
    let outcome = engine.feed(stream, 0);
    // The bytes of the stream that fall in any of `spans`.
    let within = |spans: &[kr_term::span::ByteSpan]| -> Vec<bool> {
        (0..stream.len() as u64)
            .map(|at| {
                spans
                    .iter()
                    .any(|span| span.start() <= at && at < span.end())
            })
            .collect()
    };
    let forwarded = within(&outcome.forward);
    let named = within(&outcome.behind_the_screen);
    let text = |keep: &dyn Fn(usize) -> bool| -> String {
        let bytes: Vec<u8> = (0..stream.len())
            .filter(|at| keep(*at))
            .map(|at| stream[at])
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let named_apart = text(&|at| named[at]);
    for told in [
        "a-title",
        "https://example.invalid/target",
        "file://host/directory",
    ] {
        assert!(
            named_apart.contains(told),
            "{told} is named apart: {named_apart:?}"
        );
    }
    assert!(
        (0..stream.len()).all(|at| !named[at] || forwarded[at]),
        "what is named apart is a part of what is forwarded"
    );
    // What is left once those are taken out is the text and the palette, and nothing that names a
    // title, a target or a place.
    let drawn = text(&|at| forwarded[at] && !named[at]);
    for hidden in ["a-title", "example.invalid", "file://host", "133", "1337"] {
        assert!(!drawn.contains(hidden), "{hidden} is not drawn: {drawn:?}");
    }
    for kept in [
        "text ",
        "link",
        "]4;1;rgb:ff/00/00",
        "]10;rgb:00/ff/00",
        "red",
    ] {
        assert!(drawn.contains(kept), "{kept} is drawn: {drawn:?}");
    }
}

/// A snapshot settles the held cell and hands back what settling produced.
#[test]
fn a_snapshot_returns_the_output_its_own_settling_made() {
    let mut engine = engine();
    let outcome = engine.feed(b"abc", 0);
    assert!(
        outcome.forward.iter().all(|span| span.end() < 3),
        "the last cell is held until the next read"
    );
    let before = engine.output_cursor();
    let view = viewport(&engine);
    let (snapshot, settled) = engine.snapshot(view, 0);

    // The snapshot's cursor is the committed one, and it includes the settled cell.
    assert_eq!(snapshot.output_cursor, engine.output_cursor());
    assert!(
        snapshot.output_cursor > before,
        "settling committed the cell"
    );
    assert_eq!(
        settled.forward.len(),
        1,
        "a direct attachment is given the bytes the snapshot settled"
    );

    // A delta from the snapshot's own cursor reports nothing outstanding.
    let delta = engine
        .delta(snapshot.output_cursor, snapshot.projection_generation)
        .expect("its own base");
    assert!(delta.rows.is_empty(), "the snapshot already carried it");
}

/// A qualified sequence with omitted parameters acts on its documented defaults.
#[test]
fn omitted_parameters_take_their_documented_defaults() {
    fn after(input: &[u8]) -> kr_term::snapshot::Snapshot {
        let mut session = engine();
        session.feed(input, 0);
        let view = viewport(&session);
        session.snapshot(view, 0).0
    }

    // Both slots omitted: the scroll region becomes the whole screen.
    let snapshot = after(b"\x1b[3;10r\x1b[r");
    assert_eq!(snapshot.margins.top, 0);
    assert_eq!(snapshot.margins.bottom, snapshot.dimensions.rows - 1);

    // The trailing slot omitted: the bottom margin is the last row.
    let snapshot = after(b"\x1b[2;r");
    assert_eq!(snapshot.margins.top, 1);
    assert_eq!(snapshot.margins.bottom, snapshot.dimensions.rows - 1);

    // The leading slot omitted: the top margin is the first row.
    let snapshot = after(b"\x1b[;5r");
    assert_eq!(snapshot.margins.top, 0);
    assert_eq!(snapshot.margins.bottom, 4);

    // Cursor placement with both slots omitted goes home.
    let snapshot = after(b"\x1b[5;5H\x1b[;H");
    assert_eq!((snapshot.cursor.col, snapshot.cursor.row), (0, 0));
}

/// Resident state over a bound is reported as pressure on every feed, not only as a diagnostic.
#[test]
fn resident_pressure_is_reported_while_it_lasts() {
    let mut engine = engine();
    let outcome = engine.feed(b"hello", 0);
    assert!(!outcome.resident_pressure.any());
    assert!(!engine.budget().row_cache_over_budget());
}

/// Keyboard negotiation has one owner: the tracker, the reducer and the broker never disagree.
#[test]
fn keyboard_negotiation_has_one_owner() {
    fn keyboard(input: &[u8]) -> kr_term::snapshot::KeyboardSnapshot {
        let mut session = engine();
        session.feed(input, 0);
        let view = viewport(&session);
        session.snapshot(view, 0).0.keyboard
    }

    // `CSI >m` with no parameters resets modifyOtherKeys to its default.
    assert_eq!(keyboard(b"\x1b[>4;2m").modify_other_keys, 2);
    assert_eq!(keyboard(b"\x1b[>4;2m\x1b[>m").modify_other_keys, 0);
    assert_eq!(keyboard(b"\x1b[>4;2m\x1b[>4m").modify_other_keys, 0);

    // `CSI =u` with no parameters resets the Kitty flags.
    assert_eq!(keyboard(b"\x1b[=3u").primary.flags, Some(3));
    assert_eq!(keyboard(b"\x1b[=3u\x1b[=u").primary.flags, Some(0));

    // `CSI <u` pops one entry; `CSI <0u` pops one as well, because zero means one.
    let one = keyboard(b"\x1b[>1u\x1b[>3u\x1b[<u");
    assert_eq!(one.primary.flags, Some(1));
    let zero = keyboard(b"\x1b[>1u\x1b[>3u\x1b[<0u");
    assert_eq!(zero.primary.flags, one.primary.flags);
    assert_eq!(zero.primary.stack, one.primary.stack);

    // Popping an empty stack leaves the flags alone rather than going negative.
    assert_eq!(keyboard(b"\x1b[<u\x1b[<u\x1b[<u").primary.flags, None);

    // Each screen buffer keeps its own stack, as the protocol says, and a snapshot carries both.
    let split = keyboard(b"\x1b[>1u\x1b[?1049h\x1b[>7u\x1b[?1049l");
    assert_eq!(
        split.primary.flags,
        Some(1),
        "leaving the alternate buffer restores the primary buffer's negotiation"
    );
    assert_eq!(
        split.alternate.flags,
        Some(7),
        "and the alternate buffer's own negotiation is carried too"
    );
}

/// A soft reset and a cursor restore leave the tracker and the grid agreeing about origin mode.
#[test]
fn origin_mode_has_one_answer() {
    let mut after_reset = engine();
    after_reset.feed(b"\x1b[?6h\x1b[!p", 0);
    assert!(!after_reset.grid().origin_mode());
    assert!(!after_reset.modes().is_set(kr_term::modes::ModeKind::Dec, 6));

    let mut after_restore = engine();
    after_restore.feed(b"\x1b[?6h\x1b7\x1b[?6l\x1b8", 0);
    assert!(
        after_restore.grid().origin_mode(),
        "the restore brought it back"
    );
    assert!(
        after_restore
            .modes()
            .is_set(kr_term::modes::ModeKind::Dec, 6),
        "and the tracker followed it"
    );
}

/// A base cursor names one state, and a delta carries everything a repaint needs.
#[test]
fn a_delta_carries_the_presentation_state_that_changed() {
    let mut painted = engine();
    let view = viewport(&painted);
    let (snapshot, _) = painted.snapshot(view, 0);
    painted.feed(
        b"\x1b[2;3r\x1b[31m\x1bH\x1b(0\x1b]8;;https://example.invalid/\x1b\\link",
        0,
    );
    painted.quiesce(0);
    let delta = painted
        .delta(snapshot.output_cursor, snapshot.projection_generation)
        .expect("inside the window");
    assert!(delta.margins.is_some(), "the scroll region changed");
    assert!(delta.rendition.is_some(), "the pen changed");
    assert!(delta.tab_stops.is_some(), "a tab stop was set");
    assert!(delta.charsets.is_some(), "a character set was designated");
    assert!(
        !delta.hyperlinks.is_empty(),
        "the rows carry their hyperlink ranges"
    );

    // A geometry change resets the projection, because every row reflows.
    let mut resized = engine();
    let view = viewport(&resized);
    let (snapshot, _) = resized.snapshot(view, 0);
    resized
        .resize(kr_term::budget::GridSize::new(40, 12), 0)
        .expect("valid geometry");
    resized.quiesce(0);
    let error = resized
        .delta(snapshot.output_cursor, snapshot.projection_generation)
        .expect_err("the base no longer describes anything");
    assert!(matches!(error, TermError::CursorGap { .. }));
}

/// Resident state is measured when it grows, not only every so many reads.
#[test]
fn one_large_read_is_measured_before_the_next_one() {
    let mut engine = Engine::new(EngineConfig {
        size: kr_term::budget::GridSize::new(2048, 3),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let mut input = Vec::new();
    for _ in 0..320 {
        input.extend(std::iter::repeat_n(b'x', 2048));
        input.extend_from_slice(b"\r\n");
    }
    engine.feed(&input, 0);
    assert!(
        engine.budget().usage().rows >= engine.grid().history_bytes(),
        "the budget knows what the rows cost after the read that made them, and never less"
    );
    assert!(
        engine.budget().usage().rows <= kr_term::budget::BudgetLimits::DEFAULT.row_cache_bytes,
        "the rows past the bound are gone, without waiting for more output"
    );
}

/// Printing into an admitted screen is never refused, and never finds more than the geometry
/// reserved for it, however much goes through the same cells.
#[test]
fn printing_into_an_admitted_screen_stays_inside_its_reservation() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(8, 2),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    // True colour, so every cell keeps an allocation of its own for its attributes.
    for _ in 0..128 {
        engine.feed(b"\x1b[H\x1b[38;2;10;20;30mabcdefgh", 0);
        engine.quiesce(0);
        assert_eq!(
            engine.budget().excess(),
            0,
            "a measurement found more than the geometry reserved"
        );
    }
    assert!(
        engine.budget().usage().screens() > 0,
        "the cells hold what was printed"
    );
    assert!(!engine.budget().session_over_budget());
}

/// A measurement never finds more than the reservation charged for, so usage never rises when
/// someone looks.
#[test]
fn a_link_costs_no_more_than_what_was_reserved_for_it() {
    let mut engine = engine();
    let text = "id=one:two=three;https://example.invalid/path";
    engine.feed(format!("\x1b]8;{text}\x1b\\X").as_bytes(), 0);
    engine.quiesce(0);
    let reserved = kr_term::grid::link_cost(text, 2);
    let measured = engine.grid().buffer_bytes().links;
    assert!(measured > 0, "a link on the screen is resident state");
    assert!(
        measured <= reserved,
        "measured {measured} bytes against a reservation of {reserved}"
    );
}

/// A wide cell covers two columns and the grid keeps an allocation for each of them, so a
/// reservation that counted scalars would be below what the measurement finds.
#[test]
fn a_wide_cell_is_reserved_for_the_columns_it_covers() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(8, 2),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    engine.feed("\x1b[38;2;10;20;30m\u{754c}\u{754c}".as_bytes(), 0);
    engine.quiesce(0);
    assert_eq!(
        engine.budget().excess(),
        0,
        "a wide cell measured more than the geometry reserved for its columns"
    );
    assert!(
        engine.budget().usage().screen_content[0] >= 2 * kr_term::grid::CELL_ATTRIBUTE_BYTES,
        "each column of a wide cell keeps its own attribute allocation"
    );
}

/// KR-REQ-08.79: a wide character written in the last column overhangs the margin, so its row
/// holds one cell more than the geometry has columns. The reservation covers that cell, on every
/// row of both buffers.
#[test]
fn a_wide_cell_overhanging_the_margin_is_reserved_for() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(4, 2),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    // The pen is as expensive as a pen gets, so a cell carries everything it can. Every row of
    // each buffer ends in a two-cell character that starts in the last column.
    let row = "\x1b[38;2;10;20;30;48;2;40;50;60;4:3m\x1b]8;id=x;https://example.invalid/\x1b\\abc\u{754c}\x1b[0m";
    for _ in 0..2 {
        engine.feed(format!("\x1b[H{row}\x1b[2;1H{row}").as_bytes(), 0);
        engine.feed(b"\x1b[?1049h", 0);
    }
    engine.quiesce(0);
    assert_eq!(
        engine.budget().excess(),
        0,
        "the rows hold more than the geometry reserved for them"
    );
}

/// A cell that keeps an allocation of its own for its attributes costs more than one that does
/// not, so a screen of coloured cells is not charged as a screen of plain ones.
#[test]
fn a_cell_is_charged_for_the_attributes_it_keeps() {
    fn content(input: &[u8]) -> u64 {
        let mut engine = Engine::new(EngineConfig {
            size: GridSize::new(16, 2),
            ..EngineConfig::DEFAULT
        })
        .expect("engine");
        engine.feed(input, 0);
        engine.quiesce(0);
        engine.grid().buffer_bytes().content[0]
    }

    let plain = content(b"abcdefghabcdefgh");
    let coloured = content(b"\x1b[38;2;10;20;30mabcdefghabcdefgh");
    assert!(
        coloured > plain,
        "coloured cells cost {coloured} against {plain} for plain ones"
    );
}

/// The buffer that is not showing still holds what it holds, so its charge is not replaced by the
/// other buffer's.
#[test]
fn each_buffer_keeps_its_own_charge_across_a_switch() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(16, 3),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    engine.feed(b"\x1b[41mfilled with colour", 0);
    engine.quiesce(0);
    assert!(engine.budget().usage().screen_content[0] > 0);
    let primary = engine.budget().usage().screen_content[0];

    engine.feed(b"\x1b[?1049h", 0);
    engine.quiesce(0);
    assert!(
        engine.budget().usage().screen_content[0] >= primary,
        "the primary buffer still holds its rows while the alternate one is showing"
    );
    engine.feed(b"\x1b[44malternate content", 0);
    engine.quiesce(0);
    assert!(
        engine.budget().usage().screen_content[1] > 0,
        "the alternate buffer holds its own rows"
    );
    assert!(
        engine.budget().usage().screen_content[0] >= primary,
        "and the primary buffer is still measured while it is not showing"
    );
    assert_eq!(engine.budget().excess(), 0);
}

/// A reservation and a measurement round a hyperlink's parameter table the same way, so a
/// measurement never finds more than the session was already charged.
#[test]
fn a_link_costs_no_more_than_was_reserved_at_every_table_size() {
    for parameters in [1usize, 3, 4, 7, 8, 14, 15] {
        let mut field: Vec<String> = (0..parameters)
            .map(|index| format!("k{index}=v{index}"))
            .collect();
        // The last key again. A table grows before it looks for the key it is given, so a repeat
        // leaves a table with more room in it than it has entries.
        field.push(format!("k{}=again", parameters - 1));
        let field = field.join(":");
        let text = format!("{field};https://example.invalid/p");
        let mut engine = engine();
        engine.feed(format!("\x1b]8;{text}\x1b\\X").as_bytes(), 0);
        engine.quiesce(0);
        let reserved = kr_term::grid::link_cost(&text, parameters + 1);
        let measured = engine.grid().buffer_bytes().links;
        assert!(
            measured > 0,
            "{parameters} parameters: the link is resident state"
        );
        assert!(
            measured <= reserved,
            "{parameters} parameters: measured {measured} against a reservation of {reserved}"
        );
    }
}

/// A row arriving while the library drops an older one to make room leaves the cache the same
/// length and holding something else, so what is counted is arrivals rather than rows.
#[test]
fn rows_that_replace_older_ones_are_charged() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(2048, 3),
        grid: kr_term::grid::GridConfig {
            scrollback_rows: 8,
            ..kr_term::grid::GridConfig::DEFAULT
        },
        ..EngineConfig::DEFAULT
    })
    .expect("engine");

    // Fill the cache to its row limit with rows that cost almost nothing.
    for _ in 0..16 {
        engine.feed(b"x\r\n", 0);
    }
    engine.quiesce(0);
    let cheap = engine.budget().usage().rows;

    // Two rows of links with long identifiers, then scroll them in. The cache holds the same
    // number of rows afterwards and is holding far more.
    let mut input = Vec::new();
    for row in 0..2u32 {
        for column in 0..512u32 {
            input.extend_from_slice(b"\x1b]8;id=");
            input.extend(std::iter::repeat_n(b'z', 1_900));
            input.extend_from_slice(column.to_string().as_bytes());
            input.extend_from_slice(b";u\x1b\\X\x1b]8;;\x1b\\");
        }
        if row == 0 {
            input.extend_from_slice(b"\r\n");
        }
    }
    engine.feed(&input, 0);
    engine.quiesce(0);
    engine.feed(b"\x1b[2S", 0);

    assert!(
        engine.budget().usage().rows > cheap,
        "the rows that replaced the cheap ones are charged"
    );
    assert!(
        engine.budget().usage().rows <= kr_term::budget::BudgetLimits::DEFAULT.row_cache_bytes,
        "the cache is under its bound: {} bytes",
        engine.budget().usage().rows
    );
}

/// A hyperlink with parameters and no target is a close. The parameters are not kept, because a
/// link nothing can follow is not a link.
#[test]
fn a_hyperlink_with_no_target_keeps_no_parameters() {
    let mut engine = engine();
    let before = engine.budget().usage().links;
    let identifier = "a".repeat(1_000);
    engine.feed(format!("\x1b]8;id={identifier};\x1b\\X").as_bytes(), 0);
    engine.quiesce(0);
    assert!(engine.budget().truncations() > 0);
    assert_eq!(
        engine.budget().usage().links,
        before,
        "the identifier of a link that points nowhere is not kept"
    );
    assert_eq!(
        engine.grid().buffer_bytes().links,
        0,
        "nothing on the screen belongs to a link that points nowhere"
    );

    // The ordinary close still reaches the grid.
    let mut closing = Engine::new(EngineConfig::DEFAULT).expect("engine");
    closing.feed(b"\x1b]8;;https://example.invalid/\x1b\\A\x1b]8;;\x1b\\B", 0);
    closing.quiesce(0);
    assert!(closing.grid().buffer_bytes().links > 0);
}

/// Two rows can carry more than the whole historical cache, so the bound is enforced where they
/// join it rather than at the next measurement.
#[test]
fn rows_that_scroll_off_are_charged_where_they_arrive() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(2048, 3),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");

    // Two rows of separately opened links, each with a two-kilobyte identifier.
    let mut input = Vec::new();
    for row in 0..2u32 {
        for column in 0..2048u32 {
            input.extend_from_slice(b"\x1b]8;id=");
            input.extend(std::iter::repeat_n(b'z', 1_900));
            input.extend_from_slice(column.to_string().as_bytes());
            input.extend_from_slice(b";u\x1b\\X\x1b]8;;\x1b\\");
        }
        if row == 0 {
            input.extend_from_slice(b"\r\n");
        }
    }
    engine.feed(&input, 0);
    engine.quiesce(0);

    // Scroll both rows into the cache in one step, well short of the measurement gate.
    engine.feed(b"\x1b[2S", 0);
    assert!(
        engine.budget().usage().rows <= kr_term::budget::BudgetLimits::DEFAULT.row_cache_bytes,
        "the cache is back under its bound without waiting for another read: {} bytes",
        engine.budget().usage().rows
    );
}

/// A hyperlink costs what the whole link costs, identifier included.
#[test]
fn hyperlink_identifiers_are_counted() {
    let mut counted = engine();
    let mut input = Vec::new();
    for index in 0..8u32 {
        input.extend_from_slice(b"\x1b]8;id=");
        input.extend(std::iter::repeat_n(b'a', 256));
        input.extend_from_slice(index.to_string().as_bytes());
        input.extend_from_slice(b";https://example.invalid/\x1b\\X");
    }
    counted.feed(&input, 0);
    counted.quiesce(0);
    assert!(
        counted.budget().usage().links > 8 * 256,
        "the identifiers are counted, not just the targets"
    );

    // One link is bounded on its own, because every cell inside it holds a reference to it.
    let mut oversized = engine();
    let mut input = b"\x1b]8;id=".to_vec();
    input.extend(std::iter::repeat_n(b'a', 8192));
    input.extend_from_slice(b";https://example.invalid/\x1b\\X");
    let outcome = oversized.feed(&input, 0);
    assert!(outcome.forward.is_empty());
    assert!(oversized.budget().truncations() > 0);
    assert_eq!(oversized.budget().usage().links, 0);
}

/// A cell that reaches its content bound says so rather than losing marks quietly.
#[test]
fn a_full_cell_reports_the_marks_it_dropped() {
    let mut engine = engine();
    let mut input = String::from("e");
    for _ in 0..200 {
        input.push('\u{301}');
    }
    input.push('X');
    let outcome = engine.feed(input.as_bytes(), 0);
    assert!(engine.budget().truncations() > 0);
    assert!(
        outcome.projection_required_at.is_some(),
        "a physical terminal would have kept them, so the screens differ"
    );
    assert!(
        outcome
            .diagnostics
            .iter()
            .any(|entry| entry.kind == kr_term::diag::DiagnosticKind::ResidentStateTruncated)
    );
}

/// A mark written into a cell after the fact is a change like any other.
#[test]
fn a_mark_added_to_a_settled_cell_reaches_a_delta() {
    let mut engine = engine();
    engine.feed(b"e", 0);
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    engine.feed("\u{301}".as_bytes(), 0);
    engine.quiesce(0);
    let delta = engine
        .delta(snapshot.output_cursor, snapshot.projection_generation)
        .expect("inside the window");
    assert_eq!(
        delta
            .rows
            .iter()
            .map(|row| row.runs.iter().map(|run| run.text.as_str()).collect())
            .collect::<Vec<String>>(),
        vec!["e\u{301}".to_owned()],
        "the row the mark changed is carried"
    );
}

/// A link is never admitted past the hyperlink envelope, whatever the account was holding.
///
/// Every link is charged what it will cost where it arrives, and a row that is dropped gives
/// nothing back until the objects on it are measured again, so the charged figure drifts above the
/// truth while a session prints. The engine reads the truth before it refuses a link on the drifted
/// figure. That reading replaces the account with what the grid is holding, and the object being
/// admitted is not on a row yet, so it has to happen before anything is charged for that link: a
/// reading between the object's charge and the table entry's would erase the first of them, and the
/// session would then hold more than the envelope allows while reporting that it does not.
///
/// This fills the envelope with links whose cells all stay on the screen, so nothing is given back,
/// and then offers a shorter one that fits the room left for an object but not the room left for an
/// object and a table entry together. That is the one the erasure would lose.
#[test]
fn a_link_is_never_admitted_past_the_envelope() {
    /// Links offered before the short one, enough to bring what the session holds to within one
    /// table entry of the envelope while the table of distinct targets still has room.
    const LINKS: u32 = 4_005;
    /// The longest target that fits the bound one link may hold, at this scheme and path.
    const LONG_TARGET: usize = 2_034;
    /// A target short enough that its object fits the room left and its table entry does not.
    const SHORT_TARGET: usize = 490;

    // Wide enough that every link's cell stays on the screen, so no object is given up.
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(640, 96),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let envelope = engine.budget().reserved().links;
    let long = "a".repeat(LONG_TARGET);
    for index in 0..LINKS {
        let input = format!("\u{1b}]8;;https://{index:04}/{long}\u{1b}\\x\u{1b}]8;;\u{1b}\\");
        engine.feed(input.as_bytes(), 0);
        assert!(
            engine.budget().usage().links <= envelope,
            "the hyperlink state reached {} bytes against a {envelope}-byte envelope at link \
             {index}",
            engine.budget().usage().links
        );
    }
    let short = "b".repeat(SHORT_TARGET);
    let input = format!("\u{1b}]8;;https://y/{short}\u{1b}\\x\u{1b}]8;;\u{1b}\\");
    engine.feed(input.as_bytes(), 0);
    engine.quiesce(0);

    let holding = engine.budget().usage().links;
    assert!(
        holding > envelope - envelope / 512,
        "the run has to bring the session to the envelope for this to say anything: {holding} \
         bytes of {envelope}"
    );
    assert!(
        holding <= envelope,
        "the session holds {holding} bytes of hyperlink state against a {envelope}-byte envelope"
    );
    assert_eq!(
        engine.budget().excess(),
        0,
        "the session holds more than the admitted geometry reserved for it"
    );
    assert!(
        !engine.budget().session_over_budget(),
        "the session is over its budget after admitting links inside the envelope"
    );
}

/// KR-REQ-08.79: a link the table knew, whose last cell is gone, is entered in the table again when
/// it comes back, even when the reading that finds it gone is the one the link's own admission
/// asks for. The table is read from what the grid holds, so what an entry costs and whether there
/// is one has to be worked out against the table after that reading and not before it.
#[test]
fn a_link_that_came_back_after_its_cell_was_erased_is_in_the_table_again() {
    const LINKS: u32 = 4_005;
    const LONG_TARGET: usize = 2_034;

    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(640, 96),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let envelope = engine.budget().reserved().links;
    let long = "a".repeat(LONG_TARGET);
    let link =
        |index: u32| format!("\u{1b}]8;;https://{index:04}/{long}\u{1b}\\x\u{1b}]8;;\u{1b}\\");
    for index in 0..LINKS {
        engine.feed(link(index).as_bytes(), 0);
    }
    // Short links until less room is left than the first link needs, so that admitting it again
    // takes a reading even though the table knows it.
    let needs = kr_term::grid::link_cost(&format!(";https://0000/{long}"), 1);
    let mut shorts = 0;
    while envelope - engine.budget().usage().links >= needs {
        let input = format!("\u{1b}]8;;https://s{shorts}\u{1b}\\x\u{1b}]8;;\u{1b}\\");
        engine.feed(input.as_bytes(), 0);
        shorts += 1;
        assert!(shorts < 64, "the room left does not shrink");
    }
    let held = engine.distinct_links();

    // The first link's only cell is erased, so no object holds it, and then it comes back.
    engine.feed(b"\x1b[H\x1b[X", 0);
    engine.feed(format!("\x1b[2;640H{}", link(0)).as_bytes(), 0);
    assert_eq!(
        engine.distinct_links(),
        held,
        "every link a cell holds is in the table, the one that came back included"
    );
}

/// A mark joins the cell it belongs to when the run before it was cut at every cell.
///
/// A run that is not plain ASCII is drawn a cell at a time, because the profile's width model and
/// the library's cluster reducer do not agree about every scalar. Each cell of such a run can take
/// marks of its own, and the cell the run ends on is the one a mark in the next read joins.
#[test]
fn a_cut_run_joins_its_marks_to_the_right_cells() {
    // Marks arriving with a cell in the middle of the run, and with the cell it ends on.
    let mut together = engine();
    together.feed("\u{4e2d}e\u{301}\u{6587}o\u{308}".as_bytes(), 0);
    together.quiesce(0);
    let view = viewport(&together);
    let (snapshot, _) = together.snapshot(view, 0);
    assert_eq!(
        text_of(&snapshot.rows)[0],
        "\u{4e2d}e\u{301}\u{6587}o\u{308}",
        "each cell of the run keeps the marks that arrived with it"
    );

    // A mark arriving in the next read joins the cell the run ended on.
    let mut apart = engine();
    apart.feed("\u{4e2d}\u{6587}o".as_bytes(), 0);
    apart.feed("\u{308}".as_bytes(), 0);
    apart.quiesce(0);
    let view = viewport(&apart);
    let (snapshot, _) = apart.snapshot(view, 0);
    assert_eq!(
        text_of(&snapshot.rows)[0],
        "\u{4e2d}\u{6587}o\u{308}",
        "the cell the run ended on is the one a later mark joins"
    );

    // And when the run ends on a wide cell, which covers a column of its own.
    let mut wide = engine();
    wide.feed("a\u{4e2d}".as_bytes(), 0);
    wide.feed("\u{301}".as_bytes(), 0);
    wide.quiesce(0);
    let view = viewport(&wide);
    let (snapshot, _) = wide.snapshot(view, 0);
    assert_eq!(
        text_of(&snapshot.rows)[0],
        "a\u{4e2d}\u{301}",
        "a wide final cell takes the mark too"
    );
}

/// A geometry change reflows the rows, so a mark cannot land on whatever moved into that cell.
#[test]
fn a_mark_after_a_resize_does_not_overwrite_another_cell() {
    let mut engine = Engine::new(EngineConfig {
        size: kr_term::budget::GridSize::new(4, 3),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    engine.feed(b"abcde\r\nZ\x1b[2;1H", 0);
    engine.feed(b"e", 0);
    engine.quiesce(0);
    engine
        .resize(kr_term::budget::GridSize::new(8, 3), 0)
        .expect("valid geometry");
    let before: Vec<String> = engine
        .grid()
        .visible_rows()
        .iter()
        .map(|row| row.runs.iter().map(|run| run.text.as_str()).collect())
        .collect();
    engine.feed("\u{301}".as_bytes(), 0);
    engine.quiesce(0);
    let after: Vec<String> = engine
        .grid()
        .visible_rows()
        .iter()
        .map(|row| row.runs.iter().map(|run| run.text.as_str()).collect())
        .collect();
    assert_eq!(before, after, "the mark reached a cell that had moved");
}

/// A reply that does not fit its form is not an answer.
#[test]
fn a_malformed_reply_does_not_answer_a_probe() {
    // A mode report whose prelude the parser could not keep whole.
    let (mut session, _) = ProbeSession::start(
        0,
        InputContext::Clean,
        &[ProbeItem::SynchronisedOutput, ProbeItem::DeviceAttributes],
    )
    .expect("clean stream");
    let mut input = b"\x1b[?2026;1".to_vec();
    input.extend(std::iter::repeat_n(0u8, 300));
    input.extend_from_slice(b"$y\x1b[?1c");
    session.observe(&input, 10).expect("answers");
    let error = session.finish(20).expect_err("neither reply is an answer");
    assert!(matches!(
        error,
        TermError::ProbeFailed {
            reason: ProbeFailure::MissingAnswer | ProbeFailure::NoTerminator
        }
    ));

    // A device-attributes reply with an intermediate is a different sequence.
    let (mut session, _) =
        ProbeSession::start(0, InputContext::Clean, &[ProbeItem::DeviceAttributes])
            .expect("clean stream");
    session
        .observe(b"\x1b[?1$c", 10)
        .expect("no terminator yet");
    let error = session
        .finish(20)
        .expect_err("the terminator never arrived");
    assert!(matches!(
        error,
        TermError::ProbeFailed {
            reason: ProbeFailure::NoTerminator
        }
    ));
}

/// A history page walks forward through what is retained, whatever was evicted.
#[test]
fn a_history_page_does_not_repeat_rows() {
    let mut engine = Engine::new(EngineConfig {
        size: kr_term::budget::GridSize::new(20, 3),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    engine.feed(&b"x\r\n".repeat(3_600), 0);
    engine.quiesce(0);
    let page = engine.history_page(0);
    let ids: Vec<i64> = page.rows.iter().map(|row| row.stable_id).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(ids.len(), sorted.len(), "a row appeared twice on one page");
    assert!(
        ids.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "the page is one contiguous run of rows"
    );
}

/// KR-REQ-08.78: the saved cursor of a buffer holds the character-set shift it was saved with, and
/// restoring it puts that shift back, as a terminal does. A locking shift that changed after the
/// save does not outlive the restore.
#[test]
fn a_cursor_restore_puts_back_the_character_set_shift_it_saved() {
    let line_drawing = "\u{2500}";
    let mut engine = Engine::new(EngineConfig {
        size: kr_term::budget::GridSize::new(10, 3),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    // G1 is line drawing; shift-out selects it. The cursor is saved while shifted out, the shift
    // goes back in, and the restore has to shift out again.
    engine.feed(b"\x1b)0\x0e\x1b7\x0f\x1b8q", 0);
    engine.quiesce(0);
    assert!(
        engine.grid().shift_out(),
        "the shift the cursor was saved with"
    );
    assert_eq!(
        text_of(&engine.grid().visible_rows())[0].trim_end(),
        line_drawing
    );

    // A cursor saved while shifted in restores to shifted in, whatever happened to the shift.
    engine.feed(b"\x1b[2J\x1b[H\x0f\x1b7\x0e\x1b8q", 0);
    engine.quiesce(0);
    assert!(!engine.grid().shift_out());
    assert_eq!(text_of(&engine.grid().visible_rows())[0].trim_end(), "q");

    // The alternate buffer's own cursor save is the primary buffer's, and leaving the buffer is
    // what restores it.
    engine.feed(b"\x1b[2J\x1b[H\x0e\x1b[?1049h\x0f\x1b[?1049lq", 0);
    engine.quiesce(0);
    assert!(
        engine.grid().shift_out(),
        "the shift the primary buffer's cursor was saved with"
    );
    assert_eq!(
        text_of(&engine.grid().visible_rows())[0].trim_end(),
        line_drawing
    );

    // A restore the grid library refuses restores nothing, the shift included. `CSI 1 u` is one:
    // the library takes the restore with no parameter and no other.
    engine.feed(b"\x1b[2J\x1b[H\x0e\x1b7\x0f\x1b[1uq", 0);
    engine.quiesce(0);
    assert!(!engine.grid().shift_out());
    assert_eq!(text_of(&engine.grid().visible_rows())[0].trim_end(), "q");
}

/// KR-REQ-08.18: a full reset leaves a fresh cursor saved, as xterm does, so a program that
/// restores a cursor after one finds a terminal as it starts.
///
/// Whatever was saved before is gone: home, the plain rendition, the ASCII sets and the shift in.
/// The pinned library keeps the saved cursor across a full reset, which a terminal that follows
/// xterm does not, and a direct attachment would then restore somewhere else than the canonical
/// screen does.
#[test]
fn a_full_reset_leaves_the_saved_cursor_as_a_new_terminal_has_it() {
    let mut engine = Engine::new(EngineConfig {
        size: kr_term::budget::GridSize::new(10, 4),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    // A cursor saved away from home, in red, with line drawing in G1 and the shift out, and another
    // saved in the alternate buffer with the shift out there too.
    engine.feed(b"\x1b)0\x0e\x1b[3;5H\x1b[31m\x1b7", 0);
    // The reset arrives while the alternate buffer is showing.
    engine.feed(b"\x1b[?1049h\x1b[2;3H\x1b[32m\x1b7", 0);
    assert!(engine.grid().alternate_active());
    engine.feed(b"\x1bc", 0);
    engine.quiesce(0);

    let (snapshot, _) = engine.snapshot(viewport(&engine), 0);
    let saved = snapshot.saved_cursors[0]
        .as_ref()
        .expect("a full reset saves a cursor for the buffer it leaves showing");
    assert_eq!(
        (
            saved.col,
            saved.row,
            saved.rendition,
            saved.shift_out,
            saved.charsets.g1.as_str()
        ),
        (0, 0, kr_term::grid::Rendition::default(), false, "Ascii"),
        "a client restoring from the snapshot restores the same fresh cursor"
    );
    let other = snapshot.saved_cursors[1]
        .as_ref()
        .expect("the buffer that was not showing keeps what it saved, as xterm's does");
    assert_eq!(
        (other.col, other.row, other.shift_out),
        (2, 1, true),
        "with the position and the shift it was saved with"
    );

    engine.feed(b"\x1b[3;3H\x1b[32m\x1b8q", 0);
    engine.quiesce(0);
    assert_eq!(
        text_of(&engine.grid().visible_rows())[0].trim_end(),
        "q",
        "the restore went home and printed through the ASCII set, with the shift in"
    );
    assert!(!engine.grid().shift_out());
    assert_eq!(engine.grid().pen(), kr_term::grid::Rendition::default());
}

/// KR-REQ-08.18: a soft reset leaves no cursor saved in either buffer, so a restore after one finds
/// the initial state in whichever buffer is showing.
///
/// xterm saves a fresh cursor in the buffer that is showing and keeps the other buffer's. The two
/// agree on where a restore in the buffer a reset leaves showing puts the cursor, and on the shift
/// and the character sets. They differ in a wrap that was pending at the reset, which xterm's fresh
/// cursor keeps and this does not, and for a program that restores a cursor in the other buffer
/// that it saved there before the reset and has not saved again since.
#[test]
fn a_soft_reset_leaves_no_cursor_saved_in_either_buffer() {
    let mut engine = Engine::new(EngineConfig {
        size: kr_term::budget::GridSize::new(10, 4),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    // A cursor saved in the primary buffer, and another in the alternate one, which is showing.
    engine.feed(
        b"\x1b[3;5H\x1b[31m\x1b7\x1b[?1049h\x1b[2;2H\x1b[32m\x1b7",
        0,
    );
    assert!(engine.grid().alternate_active());
    engine.quiesce(0);
    let (before, _) = engine.snapshot(viewport(&engine), 0);
    assert!(
        before.saved_cursors.iter().all(Option::is_some),
        "each buffer holds a cursor before the reset: {:?}",
        before.saved_cursors
    );
    engine.feed(b"\x1b[!p", 0);
    engine.quiesce(0);

    let (snapshot, _) = engine.snapshot(viewport(&engine), 0);
    assert!(
        snapshot.saved_cursors.iter().all(Option::is_none),
        "neither buffer holds a saved cursor: {:?}",
        snapshot.saved_cursors
    );

    // A wrap pending at the reset: the last column of a row is written, and then the cursor is
    // restored from nothing, which goes home and wraps nothing.
    engine.feed(b"\x1b[1;10Hz\x1b[!p\x1b8q", 0);
    engine.quiesce(0);
    assert_eq!(
        text_of(&engine.grid().visible_rows())[0].trim_end(),
        format!("q{}z", " ".repeat(8)),
        "a restore with nothing saved goes home, and the wrap that was pending is gone"
    );
    assert_eq!(engine.grid().pen(), kr_term::grid::Rendition::default());
}

/// A cursor restore leaves the modes a terminal would have kept.
#[test]
fn a_cursor_restore_keeps_the_modes_around_it() {
    let mut newline = Engine::new(EngineConfig {
        size: kr_term::budget::GridSize::new(10, 3),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let outcome = newline.feed(b"\x1b[20h\x1b7\x1b8abc\nd", 0);
    newline.quiesce(0);
    assert!(newline.modes().is_set(kr_term::modes::ModeKind::Ansi, 20));
    assert_eq!(
        newline.grid().cursor(),
        (1, 1),
        "newline mode still turns the line feed into a new line"
    );
    assert!(outcome.projection_required_at.is_none());

    let mut shifted = Engine::new(EngineConfig {
        size: kr_term::budget::GridSize::new(10, 3),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    shifted.feed(b"\x1b)0\x0e\x1b7\x1b8q", 0);
    shifted.quiesce(0);
    assert!(shifted.grid().shift_out(), "the character set survived");
}

/// KR-REQ-08.79: the table of distinct hyperlink targets holds the targets a session still has,
/// not every target it has ever seen. A session that prints links for long enough passes the
/// table's size in targets, and the ones that scrolled out of its history stop counting.
#[test]
fn links_that_left_the_history_stop_counting_towards_the_table() {
    let mut engine = engine();
    let limit = engine.budget().limits().unique_links;
    let retained = engine.grid().size().rows as usize + 3_500;
    assert!(
        retained < limit,
        "the rows a session keeps hold fewer targets than the table does"
    );
    for index in 0..limit + 1_500 {
        let input = format!("\x1b]8;;https://example.invalid/{index}\x1b\\x\x1b]8;;\x1b\\\r\n");
        engine.feed(input.as_bytes(), index as u64);
    }
    engine.quiesce(0);
    assert_eq!(
        engine.budget().truncations(),
        0,
        "no link was refused for want of room in a table the session had long since emptied"
    );
}

/// KR-REQ-08.79: a link the session has no room for costs the session one reading of what it
/// holds, not one for every link that is turned away. A read that carries more links than the
/// table has room for reads the screens once, whatever the flood is made of.
#[test]
fn links_turned_away_in_one_read_cost_one_reading() {
    let mut engine = engine();
    let limit = engine.budget().limits().unique_links;
    let mut flood = String::new();
    // Every target is its own, and every one is on the screen, so none of them has gone anywhere
    // to make room for the next.
    for index in 0..limit + 500 {
        flood.push_str(&format!(
            "\x1b]8;;https://example.invalid/{index}\x1b\\x\x1b]8;;\x1b\\"
        ));
    }
    let before = engine.grid().rows_read();
    engine.feed(flood.as_bytes(), 0);
    assert!(
        engine.budget().truncations() >= 500,
        "the table fills, and the links past it are refused: {} of them",
        engine.budget().truncations()
    );
    let read = engine.grid().rows_read() - before;
    let rows = u64::from(engine.grid().size().rows);
    assert!(
        read <= 4 * 2 * rows,
        "{read} rows were read for one read of links, against {rows} on each of the two screens"
    );
}

/// A session that fills its screen with hyperlinks is bounded by the session budget.
#[test]
fn hyperlinks_on_the_screen_are_counted() {
    let mut engine = Engine::new(EngineConfig {
        size: kr_term::budget::GridSize::new(80, 24),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let one = format!("\x1b]8;id={};u\x1b\\x", "z".repeat(1_000));
    let mut input = String::new();
    for _ in 0..512 {
        input.push_str(&one);
    }
    engine.feed(input.as_bytes(), 0);
    engine.quiesce(0);
    assert!(
        engine.budget().usage().links > 0,
        "the links the rows on screen hold are resident state"
    );
}

/// A hyperlink the session cannot hold ends the one before it rather than extending it.
#[test]
fn a_refused_hyperlink_does_not_extend_the_one_before_it() {
    let mut engine = engine();
    let input = format!(
        "\x1b]8;;https://old.invalid\x1b\\A\x1b]8;;https://new.invalid/{}\x1b\\B",
        "x".repeat(4096)
    );
    let outcome = engine.feed(input.as_bytes(), 0);
    engine.quiesce(0);
    assert!(engine.budget().truncations() > 0);
    assert!(
        outcome.projection_required_at.is_some(),
        "the canonical screen lost a link a terminal would have kept"
    );
    let rows = engine.grid().visible_rows();
    let linked: Vec<Option<String>> = rows[0]
        .runs
        .iter()
        .map(|run| run.hyperlink.as_ref().map(|link| link.uri.clone()))
        .collect();
    assert_eq!(
        linked,
        vec![Some("https://old.invalid".to_owned()), None],
        "the text after the refused link is not inside the previous one"
    );
}

/// KR-REQ-08.29: two links to one target are two links when their identifiers differ, and one when
/// they do not. A projected client draws and activates a link as one range, so the identifier is
/// what says where one range ends and the next begins.
#[test]
fn adjacent_links_to_one_target_with_different_identifiers_stay_apart() {
    let mut engine = engine();
    engine.feed(
        b"\x1b]8;id=a;https://example.invalid/\x1b\\ab\
          \x1b]8;id=b;https://example.invalid/\x1b\\cd\
          \x1b]8;id=b;https://example.invalid/\x1b\\ef\
          \x1b]8;;\x1b\\",
        0,
    );
    engine.quiesce(0);
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    let runs: Vec<(&str, u32, u32)> = snapshot.rows[0]
        .runs
        .iter()
        .map(|run| (run.text.as_str(), run.column, run.cells))
        .collect();
    assert_eq!(
        runs,
        vec![("ab", 0, 2), ("cdef", 2, 4)],
        "the identifier tells the first link from the second, and the second link continues"
    );
    let ranges: Vec<(u32, u32)> = snapshot
        .hyperlinks
        .iter()
        .map(|range| (range.start_col, range.end_col))
        .collect();
    assert_eq!(ranges, vec![(0, 2), (2, 6)]);

    // The link a cursor was saved inside is that link, identifier included, so text printed after a
    // restore belongs to the link it was printed in before.
    let mut saving = Engine::new(EngineConfig::default()).expect("engine");
    saving.feed(
        b"\x1b]8;x=1:id=a;https://example.invalid/\x1b\\\x1b7\x1b]8;;\x1b\\",
        0,
    );
    let view = viewport(&saving);
    let (snapshot, _) = saving.snapshot(view, 0);
    let saved = snapshot.saved_cursors[0]
        .as_ref()
        .and_then(|cursor| cursor.hyperlink.clone())
        .expect("the saved cursor holds the link");
    assert_eq!(saved.uri, "https://example.invalid/");
    assert_eq!(
        saved.params, "id=a:x=1",
        "the parameters are spelled in key order, however they arrived"
    );
}

/// KR-REQ-08.79: a row's runs each hold a copy of the link they are inside, parameters included,
/// so a row of many short runs in one link with a long identifier is cut at the row bound like any
/// other row, instead of copying the identifier once for every run.
#[test]
fn a_row_of_runs_in_one_link_is_bounded_by_every_copy_of_its_parameters() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(2_048, 2),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let identifier = "i".repeat(1_900);
    let mut input = format!("\x1b]8;id={identifier};https://example.invalid/\x1b\\");
    // Bold and plain alternate, so every cell is a run of its own.
    for _ in 0..1_024 {
        input.push_str("a\x1b[1mb\x1b[0m");
    }
    engine.feed(input.as_bytes(), 0);
    engine.quiesce(0);
    let rows = engine.grid().visible_rows();
    let carried: usize = rows[0]
        .runs
        .iter()
        .map(|run| {
            run.hyperlink
                .as_ref()
                .map_or(0, |link| link.uri.len() + link.params.len())
        })
        .sum();
    let bound = kr_term::grid::GridConfig::DEFAULT.row_bytes;
    assert!(
        carried <= bound,
        "the row carries {carried} bytes of link against a bound of {bound}"
    );
    assert!(rows[0].truncated, "and says it was cut");
}

/// The cursor style a report gives is the one the grid is using.
#[test]
fn the_cursor_style_follows_a_restore() {
    let mut engine = engine();
    engine.feed(b"\x1b[5 q\x1b7\x1b[2 q\x1b8", 0);
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert_eq!(
        snapshot.cursor.style, 5,
        "the restore put back the style that was saved with the cursor"
    );
}

/// A reply that does not fit the grammar of the question is not an answer.
#[test]
fn a_reply_in_the_wrong_shape_does_not_answer_a_probe() {
    for (item, reply) in [
        (ProbeItem::Version, b"\x1bP>1;2|fake\x1b\\".as_slice()),
        (ProbeItem::Version, b"\x1bP>!|fake\x1b\\".as_slice()),
        (
            ProbeItem::Foreground,
            b"\x1b]10;rgb:ffff/0000/0000;garbage\x1b\\".as_slice(),
        ),
    ] {
        let (mut session, _) =
            ProbeSession::start(0, InputContext::Clean, &[item]).expect("clean stream");
        let mut input = reply.to_vec();
        input.extend_from_slice(b"\x1b[?62;22c");
        session.observe(&input, 10).expect("observed");
        let error = session.finish(20).expect_err("the question is unanswered");
        assert!(matches!(
            error,
            TermError::ProbeFailed {
                reason: ProbeFailure::MissingAnswer
            }
        ));
    }
}

/// A title too long to keep is a truncation, not a quiet loss.
#[test]
fn a_title_that_does_not_fit_says_so() {
    let mut engine = engine();
    let title = "t".repeat(2_048);
    let outcome = engine.feed(format!("\x1b]2;{title}\x07").as_bytes(), 0);
    assert!(engine.budget().truncations() > 0);
    assert!(
        outcome.projection_required_at.is_some(),
        "a terminal reading the same bytes kept the whole title"
    );
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    assert!(snapshot.title.window.len() < title.len());
}

/// A reset empties both buffers, so what they were holding is no longer charged.
#[test]
fn a_reset_releases_what_the_buffers_held() {
    let mut engine = engine();
    let mut input = String::new();
    for index in 0..64u32 {
        input.push_str(&format!(
            "\x1b]8;id=link{index};https://example.invalid/{index}\x1b\\x"
        ));
    }
    engine.feed(input.as_bytes(), 0);
    engine.quiesce(0);
    assert!(engine.budget().usage().links > 0);
    engine.feed(b"\x1bc", 0);
    engine.quiesce(0);
    assert_eq!(
        engine.budget().usage().links,
        0,
        "both screens were emptied"
    );
}

/// Nothing that arrives after the terminator is an answer.
#[test]
fn a_probe_ignores_answers_behind_its_terminator() {
    let (mut session, _) = ProbeSession::start(
        0,
        InputContext::Clean,
        &[ProbeItem::Foreground, ProbeItem::DeviceAttributes],
    )
    .expect("clean stream");
    session
        .observe(b"\x1b[?62;22c\x1b]10;rgb:ffff/0000/0000\x1b\\", 10)
        .expect("observed");
    let error = session
        .finish(20)
        .expect_err("the colour answered after the terminator");
    assert!(matches!(
        error,
        TermError::ProbeFailed {
            reason: ProbeFailure::MissingAnswer
        }
    ));
}

/// A control inside a sequence can change what a repaint needs, so a delta carries it.
#[test]
fn an_embedded_control_reaches_a_delta() {
    let mut engine = engine();
    engine.feed(b"\x1b)0", 0);
    let view = viewport(&engine);
    let (snapshot, _) = engine.snapshot(view, 0);
    engine.feed(b"\x1b[\x0e6n", 0);
    engine.quiesce(0);
    assert!(engine.grid().shift_out());
    let delta = engine
        .delta(snapshot.output_cursor, snapshot.projection_generation)
        .expect("inside the window");
    assert!(
        delta.charsets.is_some(),
        "the character set the control selected travels with the delta"
    );
}

// ------------------------------------------------------- admission and the charges it replaces

/// A geometry inside the three dimension constraints that this session cannot hold is refused
/// before anything is allocated for it, and the two bounds are told apart by the code they carry.
#[test]
fn the_dimension_bound_and_the_budget_bound_are_told_apart() {
    // Every dimension constraint is satisfied: 2,048 columns, 128 rows, and exactly the 262,144
    // cells section 8 allows. Two buffers of those cells hold far more than the session budget.
    let refused = Engine::new(EngineConfig {
        size: GridSize::new(MAX_COLS, MAX_CELLS / MAX_COLS),
        ..EngineConfig::DEFAULT
    })
    .expect_err("the largest grid the dimensions allow does not fit the budget");
    assert!(matches!(refused, TermError::Admission { cells, .. } if cells == u64::from(MAX_CELLS)));
    assert_eq!(
        refused.code(),
        kr_protocol::error::ErrorCode::ResourceUnavailable
    );

    let invalid = Engine::new(EngineConfig {
        size: GridSize::new(MAX_COLS, MAX_ROWS),
        ..EngineConfig::DEFAULT
    })
    .expect_err("2,048 by 1,024 is outside the cell bound");
    assert!(matches!(invalid, TermError::Geometry { .. }));
    assert_eq!(
        invalid.code(),
        kr_protocol::error::ErrorCode::InvalidArgument
    );
}

/// A resize the session cannot hold leaves the grid, the reservation and the projection alone.
#[test]
fn a_resize_that_does_not_fit_changes_nothing() {
    let mut engine = engine();
    let before = engine.grid().size();
    let reserved = engine.budget().reserved();
    let error = engine
        .resize(GridSize::new(MAX_COLS, MAX_CELLS / MAX_COLS), 0)
        .expect_err("the new screens do not fit");
    assert_eq!(
        error.code(),
        kr_protocol::error::ErrorCode::ResourceUnavailable
    );
    assert_eq!(engine.grid().size(), before, "the grid is unchanged");
    assert_eq!(
        engine.budget().reserved(),
        reserved,
        "the reservation is unchanged"
    );
}

/// A session reserves the figures the terminal document states, and nothing for a part the
/// document does not list: the sum of the listed parts is the whole reservation.
#[test]
fn a_session_reserves_the_figures_the_document_states() {
    let default = engine().budget().reserved();
    assert_eq!(
        default.total(),
        22_003_208,
        "the default invisible 120 by 40 session reserves 22,003,208 bytes"
    );
    let small = Engine::new(EngineConfig {
        size: GridSize::new(80, 24),
        ..EngineConfig::DEFAULT
    })
    .expect("an 80 by 24 session fits")
    .budget()
    .reserved();
    assert_eq!(
        small.total(),
        19_765_512,
        "an 80 by 24 session reserves 19,765,512 bytes"
    );
    assert_eq!(
        small.total(),
        small.cell_slots + small.cell_content + small.row_arrays + small.links + small.titles,
        "no part outside the document's table is reserved"
    );
}

/// Text arriving for an admitted screen is never refused: every cell can hold what a cell may
/// hold, in both buffers, and the reservation already paid for it.
#[test]
fn text_for_an_admitted_screen_is_never_refused() {
    let size = GridSize::new(24, 6);
    let mut engine = Engine::new(EngineConfig {
        size,
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    // The worst case a cell can reach: true colour, so the cell keeps an allocation of its own,
    // and a cluster at the per-cell content bound, so its text is on the heap.
    let mut cell = String::from("\u{e9}");
    while cell.len() + 2 <= kr_term::grid::GridConfig::DEFAULT.cell_bytes {
        cell.push('\u{301}');
    }
    assert_eq!(cell.len(), kr_term::grid::GridConfig::DEFAULT.cell_bytes);
    let mut input = String::from("\x1b[38;2;10;20;30m");
    for _ in 0..(size.cols * size.rows) {
        input.push_str(&cell);
    }
    // Both buffers, because the reservation covers both.
    for buffer in ["", "\x1b[?1049h"] {
        engine.feed(buffer.as_bytes(), 0);
        engine.feed(input.as_bytes(), 0);
        engine.quiesce(0);
        assert_eq!(
            engine.budget().excess(),
            0,
            "a full screen measured more than the geometry reserved for it"
        );
        assert!(!engine.budget().session_over_budget());
    }
    assert!(
        engine.budget().usage().screens() > 0,
        "both buffers hold what was printed into them"
    );
}

/// A cell whose text is too big to live inside the cell keeps a header on the heap, and the
/// measurement counts it.
#[test]
fn a_cell_with_its_text_on_the_heap_is_charged_for_the_header() {
    fn content(cell: &str) -> u64 {
        let mut engine = Engine::new(EngineConfig {
            size: GridSize::new(4, 2),
            ..EngineConfig::DEFAULT
        })
        .expect("engine");
        engine.feed(cell.as_bytes(), 0);
        engine.quiesce(0);
        engine.grid().buffer_bytes().content[0]
    }

    // One combining mark keeps the cell's text inside the cell; four take it past a machine word.
    let inside = "e\u{301}";
    let on_the_heap = "e\u{301}\u{302}\u{303}\u{304}";
    assert!(on_the_heap.len() >= size_of::<u64>());
    let grew = content(on_the_heap) - content(inside);
    let text = 2 * (on_the_heap.len() - inside.len()) as u64;
    assert_eq!(
        grew,
        text + kr_term::grid::CELL_TEXT_HEAP_BYTES,
        "the header the text keeps on the heap is counted as well as the bytes"
    );
}

/// The array a screen keeps its rows in is reserved with the scrollback slots it can grow to, so
/// an empty row and the slot it sits in are not free. Beside it is the array of what each retained
/// row costs, which is a slot a retained row of its own.
#[test]
fn the_row_arrays_are_reserved_with_their_scrollback() {
    let budget = SessionBudget::new();
    let grid = kr_term::grid::GridConfig::DEFAULT;
    let footprint = budget.footprint(GridSize::new(80, 24), grid.scrollback_rows, 64);
    assert_eq!(
        footprint.row_arrays,
        (24 + grid.scrollback_rows as u64 + 24) * kr_term::grid::ROW_SLOT_BYTES
            + kr_term::budget::history_account_bytes(grid.scrollback_rows),
        "the primary buffer's array holds the screen and the scrollback and the alternate keeps no \
         history; the retained rows' account holds one charge a retained row"
    );
    assert!(
        footprint.cell_content >= 48 * kr_term::grid::ROW_STORAGE_BYTES,
        "every row of both screens allocates for itself whether or not anything is on it"
    );
    let taller = budget.footprint(GridSize::new(80, 48), grid.scrollback_rows, 64);
    assert!(
        taller.row_arrays > footprint.row_arrays,
        "a taller screen has more rows to keep"
    );

    // A session of empty rows still holds the array they sit in, so it is charged for it.
    let engine = Engine::new(EngineConfig {
        size: GridSize::new(80, 24),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    assert!(engine.budget().reserved().row_arrays > 0);
}

/// A title is applied inside room the geometry already reserved, the stack is charged for the room
/// it is holding, and popping an entry gives that room back.
#[test]
fn the_title_stack_is_charged_for_the_room_it_holds() {
    let mut pushed = engine();
    let long = "t".repeat(kr_term::title::MAX_TITLE_BYTES);
    let mut input = String::new();
    for _ in 0..kr_term::title::MAX_DEPTH {
        input.push_str(&format!("\x1b]0;{long}\x07\x1b[22t"));
    }
    pushed.feed(input.as_bytes(), 0);
    pushed.quiesce(0);
    let full = pushed.budget().usage().titles;
    assert!(full > 0, "the titles and the stack are resident state");
    assert!(
        full <= pushed.budget().reserved().titles,
        "a full stack of the longest titles measured {full} against a reservation of {}",
        pushed.budget().reserved().titles
    );
    let slots = kr_term::title::MAX_DEPTH as u64 * size_of::<kr_term::title::SavedTitle>() as u64;
    assert!(
        full >= slots + 2 * kr_term::title::MAX_DEPTH as u64 * long.len() as u64,
        "the stack is charged for the entries it is holding as well as for the room they sit in"
    );

    let mut popping = String::new();
    for _ in 0..kr_term::title::MAX_DEPTH {
        popping.push_str("\x1b[23t");
    }
    pushed.feed(popping.as_bytes(), 0);
    pushed.quiesce(0);
    assert_eq!(pushed.budget().excess(), 0);
    // The room the stack gave back is the room its entries took, and nothing more: the titles the
    // entries held are gone with them, and the array is no bigger than it needs to be.
    let mut fresh = engine();
    fresh.feed(format!("\x1b]0;{long}\x07").as_bytes(), 0);
    fresh.quiesce(0);
    assert_eq!(
        pushed.budget().usage().titles,
        fresh.budget().usage().titles,
        "an emptied stack keeps no more than one that was never pushed"
    );
    assert!(
        pushed.budget().usage().titles < full,
        "the entries the stack held are gone with it"
    );
}

/// A resize moves rows between the screen and the history, and the two are charged to different
/// bounds, so both are measured again where the rows move.
#[test]
fn a_resize_moves_the_charges_with_the_rows() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(40, 8),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    for index in 0..64u32 {
        engine.feed(
            format!("\x1b[41mrow {index} with some content\r\n").as_bytes(),
            0,
        );
    }
    engine.quiesce(0);
    let before = engine.budget().usage().rows;
    assert!(before > 0, "the rows that scrolled off are in the cache");

    // Fewer rows on the screen means more rows in the history, and the cache is charged for them
    // at the resize rather than at whichever read comes next.
    engine.resize(GridSize::new(40, 4), 0).expect("admitted");
    assert_eq!(
        engine.budget().usage().rows,
        engine.grid().history_bytes(),
        "the cache holds what the rows cost immediately after the resize"
    );
    assert!(
        engine.budget().usage().rows > before,
        "the rows the screen gave up are charged to the cache"
    );
    assert_eq!(engine.budget().excess(), 0);

    // And back the other way: a taller screen takes rows out of the history.
    let taller = engine.budget().usage().rows;
    engine.resize(GridSize::new(40, 12), 0).expect("admitted");
    assert_eq!(
        engine.budget().usage().rows,
        engine.grid().history_bytes(),
        "the cache holds what the rows cost immediately after the resize"
    );
    assert!(
        engine.budget().usage().rows < taller,
        "the rows the screen took back are no longer the cache's"
    );
}

/// A hyperlink the pen alone holds, or one a saved cursor carries, is on no row and is still
/// resident state.
#[test]
fn a_link_no_row_holds_is_measured() {
    // Opened over an empty screen: the pen holds it and nothing has been printed inside it.
    let mut pen = engine();
    pen.feed(b"\x1b]8;;https://example.invalid/pen\x1b\\", 0);
    pen.quiesce(0);
    assert!(
        pen.grid().buffer_bytes().links > 0,
        "the link the pen is inside is held by the pen"
    );

    // Saved with the cursor and then closed: no row holds it, and the saved cursor still does.
    let mut saved = engine();
    saved.feed(
        b"\x1b]8;;https://example.invalid/saved\x1b\\\x1b7\x1b]8;;\x1b\\",
        0,
    );
    saved.quiesce(0);
    assert!(
        saved.grid().buffer_bytes().links > 0,
        "the link the saved cursor carries is held by the saved cursor"
    );
    assert_eq!(saved.budget().excess(), 0);
}

/// Eviction lands under the bound in one pass, however unlike the rows are.
#[test]
fn eviction_lands_under_the_bound_in_one_pass() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(2_048, 3),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    // Rows of wildly different sizes, so a row count worked out from their average would land on
    // the wrong side of the bound.
    let mut input = String::new();
    for index in 0..600u32 {
        if index.is_multiple_of(8) {
            input.push_str("\x1b[38;2;10;20;30m");
            for _ in 0..2_048 {
                input.push('\u{754c}');
            }
        } else {
            input.push('x');
        }
        input.push_str("\r\n");
    }
    engine.feed(input.as_bytes(), 0);
    engine.quiesce(0);

    let limit = engine.budget().limits().row_cache_bytes;
    assert!(
        engine.grid().history_bytes() <= limit,
        "the rows left after one pass cost {} bytes against a {limit}-byte bound",
        engine.grid().history_bytes()
    );
    assert_eq!(engine.budget().usage().rows, engine.grid().history_bytes());
    assert!(!engine.budget().row_cache_over_budget());
}

/// KR-REQ-08.79: what the historical cache keeps is limited by what the rows cost, so a burst of
/// costly rows leaves it holding fewer of them, and cheap rows that follow are kept up to the
/// bound again rather than up to what the burst left.
#[test]
fn the_history_grows_back_when_the_rows_that_forced_eviction_are_gone() {
    let mut engine = engine();
    let history = |engine: &Engine| engine.grid().scrollback_rows();
    let limit = engine.budget().limits().row_cache_bytes;

    let mut burst = String::from("\x1b[38;2;10;20;30;48;5;9m");
    for _ in 0..400 {
        for _ in 0..60 {
            burst.push('\u{754c}');
        }
        burst.push_str("\r\n");
    }
    engine.feed(burst.as_bytes(), 0);
    engine.quiesce(0);
    let after_burst = history(&engine);
    assert!(
        engine.grid().history_bytes() > limit / 2,
        "the burst fills the cache: {} bytes against {limit}",
        engine.grid().history_bytes()
    );
    assert!(
        after_burst < 400,
        "the burst has to force eviction: {after_burst} rows kept"
    );

    engine.feed(b"\x1b[0m", 1);
    let plain = "x\r\n".repeat(4_000);
    engine.feed(plain.as_bytes(), 1);
    engine.quiesce(1);
    let later = history(&engine);
    assert!(
        later > 2 * after_burst,
        "{later} rows are kept once the costly ones are gone, after {after_burst} behind the burst"
    );
    assert!(engine.grid().history_bytes() <= limit);
}

/// The measurement is exact, not an estimate: a screen of identical cells costs what those cells
/// cost, counted one by one.
#[test]
fn a_screen_of_known_cells_measures_what_those_cells_cost() {
    let size = GridSize::new(4, 2);
    let mut engine = Engine::new(EngineConfig {
        size,
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    // One cell, exactly as expensive as a cell is allowed to be: an 'e' with an acute accent and
    // combining marks up to the per-cell content bound, which is far past a machine word, so its
    // text is on the heap behind a header; and a colour the packed form on the cell cannot hold,
    // so the cell keeps an allocation of its own for its attributes.
    let mut cell = String::from("\u{e9}");
    while cell.len() + 2 <= kr_term::grid::GridConfig::DEFAULT.cell_bytes {
        cell.push('\u{301}');
    }
    let cell = cell.as_str();
    assert_eq!(cell.len(), kr_term::grid::GridConfig::DEFAULT.cell_bytes);
    let mut input = String::from("\x1b[38;2;10;20;30m");
    for _ in 0..(size.cols * size.rows) {
        input.push_str(cell);
    }
    // Both buffers, because the reservation covers both.
    engine.feed(input.as_bytes(), 0);
    engine.feed(b"\x1b[?1049h", 0);
    engine.feed(input.as_bytes(), 0);
    engine.quiesce(0);

    let cells = u64::from(size.cols * size.rows);
    let expected = u64::from(size.rows) * kr_term::grid::ROW_STORAGE_BYTES
        + cells
            * (2 * cell.len() as u64
                + kr_term::grid::CELL_ATTRIBUTE_BYTES
                + kr_term::grid::CELL_TEXT_HEAP_BYTES);
    assert_eq!(
        engine.grid().buffer_bytes().content,
        [expected, expected],
        "in both buffers: what each row allocates for itself, the text at twice what it holds, \
         the attribute allocation of every cell, and the header each cell's text keeps on the heap"
    );
    assert_eq!(engine.budget().usage().screen_content, [expected, expected]);
    assert!(
        2 * expected <= engine.budget().reserved().cell_content,
        "two full screens of the most expensive cell there is fit what the geometry reserved"
    );
    assert_eq!(engine.budget().excess(), 0);
}

/// A resize while the alternate buffer is showing still moves rows into the primary buffer's
/// history, and the cache is charged for them where they move.
#[test]
fn a_resize_behind_the_alternate_buffer_still_charges_the_history() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(40, 8),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    for index in 0..64u32 {
        engine.feed(
            format!("\x1b[41mrow {index} with some content\r\n").as_bytes(),
            0,
        );
    }
    engine.feed(b"\x1b[?1049h", 0);
    engine.quiesce(0);
    let before = engine.budget().usage().rows;
    assert!(before > 0, "the primary buffer's history is still there");

    engine.resize(GridSize::new(40, 4), 0).expect("admitted");
    assert_eq!(
        engine.budget().usage().rows,
        engine.grid().history_bytes(),
        "the cache holds what the primary buffer's rows cost, whichever buffer is showing"
    );
    assert!(
        engine.budget().usage().rows > before,
        "the rows the primary screen gave up are charged to the cache"
    );
}

/// A narrower geometry brings the rows back to what it can hold: the reflow builds as many rows as
/// the text needs, and a row of blanks comes back from it at its old width.
#[test]
fn a_narrower_geometry_releases_what_it_cannot_hold() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(2_048, 8),
        grid: kr_term::grid::GridConfig {
            scrollback_rows: 64,
            ..kr_term::grid::GridConfig::DEFAULT
        },
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    // Every row full, so reflowing into one column has 16,000 rows of text to place.
    let mut input = String::from("\x1b[38;2;10;20;30m");
    for _ in 0..8 {
        for _ in 0..2_047 {
            input.push('x');
        }
        input.push_str("\r\n");
    }
    engine.feed(input.as_bytes(), 0);
    engine.quiesce(0);

    engine.resize(GridSize::new(1, 8), 0).expect("admitted");
    engine.quiesce(0);
    let rows = engine.grid().scrollback_rows();
    assert!(
        rows <= 64,
        "the reflow left {rows} rows of history against a 64-row scrollback"
    );
    assert_eq!(
        engine.budget().excess(),
        0,
        "the rows a narrower screen cannot hold are gone rather than charged"
    );

    // A screen of blanks with a background colour is whitespace to the reflow, which hands such a
    // row back whole rather than cutting it to the new width.
    let mut wide = Engine::new(EngineConfig {
        size: GridSize::new(2_048, 8),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    wide.feed(b"\x1b[48;2;10;20;30m\x1b[2J\x1b[8;1H", 0);
    wide.quiesce(0);
    wide.resize(GridSize::new(1, 8), 0).expect("admitted");
    wide.quiesce(0);
    assert_eq!(
        wide.budget().excess(),
        0,
        "a row of coloured blanks is cut to the columns the screen has"
    );
}

/// The alternate buffer keeps no history, so a shorter geometry must leave it holding no rows
/// beyond the ones it shows. Scrolling never drops them, so the resize does.
#[test]
fn a_shorter_geometry_leaves_the_alternate_buffer_no_extra_rows() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(64, 16),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    engine.feed(b"\x1b[?1049h\x1b[48;2;10;20;30m", 0);
    for row in 0..16u32 {
        engine.feed(
            format!("\x1b[{};1Halternate row {row}", row + 1).as_bytes(),
            0,
        );
    }
    engine.quiesce(0);
    let full = engine.budget().usage().screen_content[1];
    assert!(full > 0, "the alternate buffer holds its rows");

    engine.resize(GridSize::new(64, 1), 0).expect("admitted");
    engine.quiesce(0);
    assert!(
        engine.budget().usage().screen_content[1] < full / 8,
        "the rows the new geometry cannot show are gone, not held: {} bytes of {full}",
        engine.budget().usage().screen_content[1]
    );
    assert_eq!(engine.budget().excess(), 0);
    // And the row that is left is the one that was showing: the newest, not the oldest.
    let rows = engine.grid().visible_rows();
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0]
            .runs
            .iter()
            .any(|run| run.text.contains("alternate row 15")),
        "the rows dropped are the ones above the screen"
    );
}

/// A title is held by the session and by the grid, and both hold the same bounded string.
#[test]
fn the_grid_holds_no_more_of_a_title_than_the_session_does() {
    let mut engine = engine();
    let long = "t".repeat(60_000);
    engine.feed(format!("\x1b]2;{long}\x07").as_bytes(), 0);
    engine.quiesce(0);
    assert_eq!(
        engine.grid().title().len(),
        kr_term::title::MAX_TITLE_BYTES,
        "the grid keeps what a session keeps, not what arrived"
    );
    let snapshot = engine.snapshot(viewport(&engine), 0).0;
    assert_eq!(snapshot.title.window, engine.grid().title());
    assert_eq!(engine.budget().excess(), 0);
}

/// A restored title stack is rebuilt rather than adopted, so a snapshot cannot bring room with it.
#[test]
fn a_restored_title_stack_keeps_no_more_room_than_it_may() {
    let mut titles = kr_term::title::TitleState::new();
    let mut stack = Vec::with_capacity(1_000);
    for _ in 0..64 {
        stack.push(kr_term::title::SavedTitle {
            icon: Some("i".repeat(8_000)),
            window: Some("w".repeat(8_000)),
        });
    }
    titles.restore(
        kr_term::title::TitleEntry {
            icon: "i".repeat(8_000),
            window: "w".repeat(8_000),
        },
        stack,
        0,
    );
    assert_eq!(titles.depth(), kr_term::title::MAX_DEPTH);
    assert!(
        titles.resident_bytes() <= kr_term::title::MAX_RESIDENT_BYTES,
        "a restored stack holds {} bytes against a bound of {}",
        titles.resident_bytes(),
        kr_term::title::MAX_RESIDENT_BYTES
    );
    assert_eq!(titles.window().len(), kr_term::title::MAX_TITLE_BYTES);
}

/// A row scrolling off the screen moves no hyperlink object anywhere: one envelope holds every
/// link the grid keeps, wherever the row it is on sits.
#[test]
fn a_row_scrolling_off_moves_no_hyperlink_charge() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(40, 3),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    for row in 0..3u32 {
        engine.feed(
            format!("\x1b]8;;https://example.invalid/{row}\x1b\\link {row}\x1b]8;;\x1b\\\r\n")
                .as_bytes(),
            0,
        );
    }
    engine.quiesce(0);
    let on_screen = engine.budget().usage().links;
    assert!(on_screen > 0, "the links the rows hold are resident state");

    // Scroll every one of them into the retained rows.
    engine.feed(b"\r\n\r\n\r\n", 0);
    engine.quiesce(0);
    assert!(
        engine.grid().scrollback_rows() >= 3,
        "the rows carrying the links are above the screen now"
    );
    assert_eq!(
        engine.budget().usage().links,
        on_screen,
        "the objects are where they were; only the rows moved"
    );
    assert_eq!(engine.budget().excess(), 0);
}

/// A row rebuilt at a narrower width keeps the hyperlinks its cells hold. The library records on
/// the row whether any of its cells is inside a link, and a row built from cells does not carry
/// that record, so the measurement reads the cells rather than the record.
#[test]
fn a_rebuilt_row_still_shows_the_links_its_cells_hold() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(4, 2),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    // Four spaces inside a link: a row that is whitespace and holds a link object all the same.
    engine.feed(
        b"\x1b]8;;https://example.invalid/blank\x1b\\    \x1b]8;;\x1b\\",
        0,
    );
    engine.feed(b"\x1b[2;1H", 0);
    // The link is charged where it arrives, and what its object costs is read off the row once
    // something asks: a geometry change does, so asking at the geometry it already has is the
    // figure to compare the rebuilt row against.
    engine.resize(GridSize::new(4, 2), 0).expect("admitted");
    let before = engine.budget().usage().links;
    assert!(before > 0, "the link the row holds is resident state");

    engine.resize(GridSize::new(2, 2), 0).expect("admitted");
    assert_eq!(
        engine.budget().usage().links,
        before,
        "the row was rebuilt at the new width and its link is still held by its cells"
    );
    assert_eq!(engine.budget().excess(), 0);
}

/// The rows a shorter geometry leaves the buffer that is not showing are reported where they are,
/// slots and records included, and they are gone when that buffer comes back.
#[test]
fn rows_the_inactive_buffer_still_holds_are_reported_and_then_released() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(256, 24),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    // Every row of the alternate buffer filled, so none of them is blank and the library's own
    // pruning cannot drop it.
    engine.feed(b"\x1b[?1049h", 0);
    for row in 0..24u32 {
        engine.feed(format!("\x1b[{};1H", row + 1).as_bytes(), 0);
        engine.feed("x".repeat(256).as_bytes(), 0);
    }
    engine.feed(b"\x1b[?1049l", 0);
    engine.quiesce(0);
    assert_eq!(engine.budget().excess(), 0, "nothing is out of place yet");

    engine.resize(GridSize::new(256, 1), 0).expect("admitted");
    engine.quiesce(0);
    let held = engine.budget().usage().cell_slots;
    assert!(
        held > engine.budget().reserved().cell_slots,
        "the rows the alternate buffer still holds are counted where they are: {held} bytes of \
         slots against a reservation of {}",
        engine.budget().reserved().cell_slots
    );
    assert!(
        engine.budget().excess() > 0 && engine.budget().committed() > held,
        "what the session reports is not below what its measurements found"
    );

    // Showing that buffer again settles it, and the rows its geometry cannot hold are gone.
    engine.feed(b"\x1b[?1049h", 0);
    engine.quiesce(0);
    assert_eq!(
        engine.budget().excess(),
        0,
        "the rows were released when the buffer came back"
    );
}

/// Reflowing into fewer columns builds as many rows as the text needs. When the buffer it reflowed
/// is not the one showing, the rows it built are reported until it comes back.
#[test]
fn rows_a_reflow_builds_behind_the_alternate_buffer_are_reported() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(2_048, 8),
        grid: kr_term::grid::GridConfig {
            scrollback_rows: 64,
            ..kr_term::grid::GridConfig::DEFAULT
        },
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let mut input = String::new();
    for _ in 0..8 {
        for _ in 0..2_047 {
            input.push('x');
        }
        input.push_str("\r\n");
    }
    engine.feed(input.as_bytes(), 0);
    engine.feed(b"\x1b[?1049h", 0);
    engine.quiesce(0);

    engine.resize(GridSize::new(1, 8), 0).expect("admitted");
    engine.quiesce(0);
    let records = engine.budget().usage().row_records;
    assert!(
        records > engine.budget().reserved().row_arrays,
        "the rows the reflow built are counted: {records} bytes of records against a reservation \
         of {}",
        engine.budget().reserved().row_arrays
    );
    assert!(engine.budget().committed() > engine.budget().reserved().total());

    engine.feed(b"\x1b[?1049l", 0);
    engine.quiesce(0);
    assert_eq!(
        engine.budget().excess(),
        0,
        "the rows past what the geometry keeps were dropped when the buffer came back"
    );
}

/// A deterministic source of randomness for the sequence below.
///
/// A property this test proves has to be provable again from the same numbers, so the sequence is
/// generated rather than recorded and the generator is fixed.
struct Numbers(u64);

impl Numbers {
    fn next(&mut self) -> u64 {
        // xorshift64*, which is short enough to read and good enough to pick operations with.
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

/// What the retained rows cost is carried, and it is exact.
///
/// The figure is charged as rows leave the screen and given back as rows are dropped, so nothing
/// walks the history to find it. This runs the two apart: a random sequence of prints, resizes,
/// buffer switches, erasures and evictions, with the carried figure compared against a walk of the
/// rows after every one of them.
#[test]
fn the_carried_history_figure_matches_a_walk_of_the_rows() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(40, 8),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    let mut numbers = Numbers(0x5eed_1234_9abc_def1);
    let mut operations = 0usize;
    let mut resizes = 0usize;
    let mut erasures = 0usize;
    let mut deepest = 0usize;
    let mut dearest = 0u64;

    for step in 0..700u32 {
        let before = engine.grid().scrollback_rows();
        match numbers.below(64) {
            // Plain text, sometimes with a line ending and sometimes without, so a row is
            // sometimes finished and sometimes left open across the next operation.
            0..=27 => {
                let lines = numbers.below(6);
                let mut input = String::new();
                for _ in 0..=lines {
                    let width = numbers.below(60);
                    for _ in 0..width {
                        input.push('x');
                    }
                    if numbers.below(4) != 0 {
                        input.push_str("\r\n");
                    }
                }
                engine.feed(input.as_bytes(), u64::from(step));
            }
            // Rows that cost far more than a plain one: colour, wide characters and a hyperlink,
            // so the rows in the history are not all the same size.
            28..=39 => {
                let mut input = String::from("\x1b[38;2;10;20;30;48;5;9m");
                if numbers.below(2) == 0 {
                    input.push_str("\x1b]8;;https://example.invalid/a\x1b\\");
                }
                for _ in 0..=numbers.below(40) {
                    input.push('\u{754c}');
                }
                input.push_str("\x1b]8;;\x1b\\\x1b[0m\r\n");
                engine.feed(input.as_bytes(), u64::from(step));
            }
            // A burst that costs more than the whole cache, which evicts.
            40..=41 => {
                let mut input = String::from("\x1b[38;2;10;20;30;48;5;9m");
                for _ in 0..1_200 {
                    for _ in 0..20 {
                        input.push('\u{754c}');
                    }
                    input.push_str("\r\n");
                }
                input.push_str("\x1b[0m");
                engine.feed(input.as_bytes(), u64::from(step));
            }
            // A resize, which reflows every retained row and moves rows between the screen and the
            // history in both directions. A geometry the budget refuses leaves the grid alone, and
            // the account has to match after that too.
            42..=51 => {
                let rows = 2 + u32::try_from(numbers.below(20)).unwrap_or(0);
                let cols = 8 + u32::try_from(numbers.below(80)).unwrap_or(0);
                if engine
                    .resize(GridSize::new(cols, rows), u64::from(step))
                    .is_ok()
                {
                    resizes += 1;
                }
            }
            // Into the alternate buffer and back, where the primary buffer's history is out of
            // reach and a resize still moves rows into it.
            52..=55 => {
                engine.feed(b"\x1b[?1049h", u64::from(step));
            }
            56..=59 => {
                engine.feed(b"\x1b[?1049l", u64::from(step));
            }
            // The two erasures: the scrollback on its own, and a full reset.
            60..=61 => {
                if numbers.below(2) == 0 {
                    engine.feed(b"\x1b[3J", u64::from(step));
                } else {
                    engine.feed(b"\x1bc", u64::from(step));
                }
                erasures += 1;
            }
            // Nothing at all, which still has to leave the account matching.
            _ => {}
        }
        if numbers.below(3) == 0 {
            engine.quiesce(u64::from(step));
        }
        operations += 1;
        deepest = deepest.max(engine.grid().scrollback_rows());
        dearest = dearest.max(engine.grid().history_bytes());
        let carried = engine.grid().history_bytes();
        let walked = engine.grid().measure_history_bytes();
        assert_eq!(
            carried,
            walked,
            "step {step} left the carried figure at {carried} and a walk of the rows at {walked}; \
             the history held {before} rows before it and {} after",
            engine.grid().scrollback_rows()
        );
        assert!(
            engine.grid().history_bytes() <= BudgetLimits::DEFAULT.row_cache_bytes
                || engine.grid().alternate_active(),
            "step {step} left the cache over its bound"
        );
    }

    assert!(operations >= 700);
    assert!(resizes > 60, "the sequence has to resize: {resizes}");
    assert!(erasures > 8, "the sequence has to erase: {erasures}");
    assert!(
        deepest > 500,
        "the history has to get deep enough for a walk of it to be the wrong answer: {deepest}"
    );
    assert!(
        dearest > BudgetLimits::DEFAULT.row_cache_bytes * 9 / 10,
        "the cache has to reach its bound for eviction to be exercised: {dearest}"
    );
}

/// A restoration carries the keyboard stack as it carries the title stack.
///
/// The stack is the session's, not the terminal's, so nothing outside the session can be asked
/// what is on it. A reconnecting client is handed the flags in force as a state, and the entries
/// behind them travel with the snapshot so that an application's next pop lands where it would
/// have landed had nothing been disconnected.
///
/// KR-REQ-27.06, the part about the alternate screen: a snapshot taken while a full-screen
/// application is on the alternate screen restores the keyboard flags and the stack of both
/// buffers, the primary screen's among them. Not shown here: the saved cursor, output cut off
/// mid-sequence and the absence of clipboard replay.
#[test]
fn a_restoration_reproduces_the_keyboard_stack() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(40, 8),
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    // The shell negotiates, then a full-screen application negotiates its own on the other buffer.
    engine.feed(b"\x1b[>4;2m\x1b[>1u\x1b[>5u", 0);
    engine.feed(b"\x1b[?1049h\x1b[>9u\x1b[>3u", 0);
    engine.quiesce(0);

    let (snapshot, _) = engine.snapshot(viewport(&engine), 0);
    assert_eq!(snapshot.keyboard.modify_other_keys, 2);
    assert_eq!(snapshot.keyboard.primary.flags, Some(5));
    assert_eq!(snapshot.keyboard.primary.stack, vec![0, 1]);
    assert_eq!(snapshot.keyboard.alternate.flags, Some(3));
    assert_eq!(snapshot.keyboard.alternate.stack, vec![0, 9]);

    let installed = restoration_operations(&snapshot)
        .into_iter()
        .find_map(|op| match op {
            RestoreOp::SetKeyboard { keyboard } => Some(keyboard),
            _ => None,
        })
        .expect("the restoration installs the keyboard state");
    assert_eq!(
        installed, snapshot.keyboard,
        "the whole of it, both buffers and both stacks"
    );

    // And a session built from it holds what the first one held.
    let mut restored = kr_term::modes::ModeState::new();
    restored.restore_keyboard(
        snapshot.keyboard.modify_other_keys,
        [
            (
                snapshot.keyboard.primary.flags,
                snapshot.keyboard.primary.stack.clone(),
            ),
            (
                snapshot.keyboard.alternate.flags,
                snapshot.keyboard.alternate.stack.clone(),
            ),
        ],
    );
    assert_eq!(restored.kitty_buffer(false), (Some(5), vec![0, 1]));
    assert_eq!(restored.kitty_buffer(true), (Some(3), vec![0, 9]));
}

/// A restoration puts back no more than a session could have built.
///
/// A snapshot is state a session once held, but it arrives from outside. Flags the profile does
/// not advertise and a stack deeper than a session can push are both refused here rather than
/// carried into the encoder the attachment has to satisfy.
#[test]
fn a_restored_keyboard_stack_is_bounded_and_qualified() {
    let mut modes = kr_term::modes::ModeState::new();
    let deep: Vec<u8> = (0..64).map(|index| 0xffu8.wrapping_sub(index)).collect();
    modes.restore_keyboard(9, [(Some(0xff), deep), (None, Vec::new())]);

    let (flags, stack) = modes.kitty_buffer(false);
    assert_eq!(
        flags,
        Some(kr_term::modes::KITTY_QUALIFIED_FLAGS),
        "only the flags the profile advertises survive"
    );
    assert_eq!(
        stack.len(),
        16,
        "the stack is no deeper than one a push builds"
    );
    assert!(
        stack
            .iter()
            .all(|entry| entry & !kr_term::modes::KITTY_QUALIFIED_FLAGS == 0),
        "and every entry on it is qualified too"
    );
    assert_eq!(stack.capacity(), stack.len(), "with no room kept beyond it");
}

/// The account of what the retained rows cost is resident state, and it is measured.
///
/// It is one charge a retained row, in an array of its own beside the rows. The array holds room
/// for every row the scrollback may keep, whether or not the rows are there, so that a row
/// arriving never allocates and a row leaving never gives back room the next row would ask for
/// again. The geometry reserves for that room and the measurement reads it.
#[test]
fn the_retained_rows_account_is_reserved_and_measured() {
    fn engine_holding(scrollback_rows: usize) -> Engine {
        Engine::new(EngineConfig {
            size: GridSize::new(40, 8),
            grid: kr_term::grid::GridConfig {
                scrollback_rows,
                ..kr_term::grid::GridConfig::DEFAULT
            },
            ..EngineConfig::DEFAULT
        })
        .expect("engine")
    }

    // Two sessions of the same geometry holding the same rows, one keeping more scrollback than
    // the other. The rows are identical, so what separates the two measurements is the account.
    let small = engine_holding(100);
    let large = engine_holding(3_500);
    assert_eq!(
        large.grid().buffer_bytes().row_records - small.grid().buffer_bytes().row_records,
        3_400 * kr_term::grid::HISTORY_CHARGE_SLOT_BYTES,
        "the account holds one charge for every row its scrollback may keep"
    );

    // Filling it and emptying it again changes the rows, not the room.
    let mut engine = engine_holding(3_500);
    let before = engine.grid().buffer_bytes().row_records;
    let mut input = String::new();
    for index in 0..600u32 {
        input.push_str(&format!("row {index} with some content\r\n"));
    }
    engine.feed(input.as_bytes(), 0);
    engine.quiesce(0);
    assert!(
        engine.grid().history_bytes() > 0,
        "six hundred rows are retained"
    );
    assert_eq!(
        engine.budget().excess(),
        0,
        "and the geometry reserved room for their charges"
    );
    engine.feed(b"\x1b[3J", 0);
    engine.quiesce(0);
    assert_eq!(engine.grid().history_bytes(), 0, "the rows are gone");
    assert_eq!(
        engine.grid().buffer_bytes().row_records,
        before,
        "and the account is holding exactly the room it started with"
    );
    assert_eq!(engine.budget().excess(), 0);
}

/// The reservation covers the account's smallest allocation, which no geometry is below.
///
/// An array that grows by doubling does not start at one entry. A session whose scrollback is a
/// single row still holds the smallest allocation there is, and a reservation worked out from the
/// row count alone would be under it.
#[test]
fn a_session_of_one_retained_row_is_reserved_for_what_its_account_allocates() {
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(1, 1),
        grid: kr_term::grid::GridConfig {
            scrollback_rows: 1,
            ..kr_term::grid::GridConfig::DEFAULT
        },
        ..EngineConfig::DEFAULT
    })
    .expect("engine");
    engine.feed(b"a\r\nb\r\nc\r\n", 0);
    engine.quiesce(0);
    assert_eq!(engine.grid().scrollback_rows(), 1, "one row is retained");
    assert!(
        engine.grid().buffer_bytes().row_records <= engine.budget().reserved().row_arrays,
        "the arrays the smallest geometry there is holds fit what it reserved for them: {} \
         measured against {} reserved",
        engine.grid().buffer_bytes().row_records,
        engine.budget().reserved().row_arrays
    );
    assert_eq!(
        engine.budget().excess(),
        0,
        "and the smallest geometry there is reserved for what its account allocates"
    );
}

/// Rows that cost more than the rows they replace do not make the account reallocate.
///
/// Eviction gives charges back and printing takes room again, over and over, and an array sized to
/// the charges on it would shrink and grow on the arrival of a single row, copying the whole
/// history twice each time. The room is the scrollback's, not the charges', so it does not move.
#[test]
fn a_stream_of_costlier_rows_leaves_the_accounts_room_where_it_is() {
    const SCROLLBACK_ROWS: usize = 3_500;
    let mut engine = Engine::new(EngineConfig {
        size: GridSize::new(40, 8),
        grid: kr_term::grid::GridConfig {
            scrollback_rows: SCROLLBACK_ROWS,
            ..kr_term::grid::GridConfig::DEFAULT
        },
        ..EngineConfig::DEFAULT
    })
    .expect("engine");

    // What the account is holding, separated from the row records beside it: the rows of the
    // primary screen and its history, and the alternate buffer's own screen.
    let account = |engine: &Engine| {
        let lines =
            2 * u64::from(engine.grid().size().rows) + engine.grid().scrollback_rows() as u64;
        engine.grid().buffer_bytes().row_records - lines * kr_term::grid::ROW_SLOT_BYTES
    };
    let room = account(&engine);
    assert_eq!(
        room,
        SCROLLBACK_ROWS as u64 * kr_term::grid::HISTORY_CHARGE_SLOT_BYTES,
        "the account starts with room for every row the scrollback may keep"
    );

    // Rows that cost a little more each time, so eviction gives charges back on nearly every row
    // that arrives and the length of the account keeps falling.
    let mut evicted = false;
    for step in 0..120u32 {
        let width = 4 + (step % 36) as usize;
        let mut input = String::from("\x1b[38;2;10;20;30;48;5;9m");
        for _ in 0..40 {
            for _ in 0..width {
                input.push('\u{754c}');
            }
            input.push_str("\r\n");
        }
        input.push_str("\x1b[0m");
        engine.feed(input.as_bytes(), u64::from(step));
        evicted |= engine.grid().history_bytes() > BudgetLimits::DEFAULT.row_cache_bytes * 9 / 10;
        assert_eq!(
            account(&engine),
            room,
            "step {step} moved the room the account holds"
        );
    }
    engine.quiesce(0);
    assert!(
        evicted,
        "the run has to reach the cache bound to give charges back"
    );
    assert_eq!(account(&engine), room);
    assert_eq!(engine.budget().excess(), 0);
}
