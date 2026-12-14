//! Snapshot data shared by the scripted worker and the paired writer tests.
use kr_protocol::projection::{
    CellRendition, CellRun, CharsetState, KittyKeyboardState, MarginState, PaletteProvenance,
    PaletteState, ProjectedBuffer, ProjectedCursor, ProjectedKeyboard, ProjectedRow,
    ProjectedTitle, ProjectedViewport, ProjectionRowPage, ProjectionSnapshot, Rgb,
};
use kr_protocol::scalars::{Nullable, U64};
use kr_protocol::session::Dimensions;

/// One row of plain text.
pub fn row(id: u64, text: &str) -> ProjectedRow {
    ProjectedRow {
        row: U64::new(id),
        soft_wrapped: false,
        truncated: false,
        runs: if text.is_empty() {
            Vec::new()
        } else {
            vec![CellRun {
                column: U64::ZERO,
                cells: U64::new(u64::try_from(text.chars().count()).unwrap_or_default()),
                text: text.to_owned(),
                rendition: CellRendition::PLAIN,
                hyperlink: Nullable::null(),
            }]
        },
    }
}

/// The window a view of `columns` by `rows` is shown on a session of that size, on the live screen.
pub fn viewport(top_row: u64, columns: u64, rows: u64) -> ProjectedViewport {
    ProjectedViewport {
        top_row: U64::new(top_row),
        screen_top_row: U64::new(top_row),
        rows: U64::new(rows),
        left_column: U64::ZERO,
        columns: U64::new(columns),
    }
}

/// The palette a session with the dark preset has.
pub fn palette() -> PaletteState {
    let colour = |red, green, blue| Rgb { red, green, blue };
    PaletteState {
        source: PaletteProvenance::DarkPreset,
        foreground: colour(0xdc, 0xdc, 0xda),
        background: colour(0x07, 0x12, 0x17),
        cursor: colour(0xdc, 0xdc, 0xda),
        pointer_foreground: colour(0xdc, 0xdc, 0xda),
        pointer_background: colour(0x07, 0x12, 0x17),
        selection_background: colour(0x31, 0x5e, 0x4a),
        selection_foreground: colour(0xff, 0xff, 0xff),
        overrides: Vec::new(),
    }
}

/// A snapshot's header: a `columns` by `rows` session, the window at `top_row`, drawn for the
/// view's window at `window_revision`.
pub fn snapshot(
    generation: u64,
    cursor: u64,
    columns: u64,
    rows: u64,
    top_row: u64,
    window_revision: u64,
) -> ProjectionSnapshot {
    ProjectionSnapshot {
        projection_generation: U64::new(generation),
        output_cursor: U64::new(cursor),
        window_revision: U64::new(window_revision),
        active_buffer: ProjectedBuffer::Primary,
        dimensions: Dimensions::new(columns, rows),
        viewport: viewport(top_row, columns, rows),
        cursor: ProjectedCursor {
            column: U64::new(2),
            row: U64::ZERO,
            visible: true,
            style: U64::new(1),
            pending_wrap: false,
        },
        saved_cursors: Vec::new(),
        margins: MarginState {
            top: U64::ZERO,
            bottom: U64::new(rows.saturating_sub(1)),
            left: U64::ZERO,
            right: U64::new(columns.saturating_sub(1)),
        },
        rendition: CellRendition::PLAIN,
        tab_stops: Vec::new(),
        charsets: CharsetState {
            g0: "Ascii".to_owned(),
            g1: "Ascii".to_owned(),
            shift_out: false,
        },
        modes: Vec::new(),
        keypad_application: false,
        keyboard: ProjectedKeyboard {
            modify_other_keys: U64::ZERO,
            primary: KittyKeyboardState {
                flags: Nullable::null(),
                stack: Vec::new(),
            },
            alternate: KittyKeyboardState {
                flags: Nullable::null(),
                stack: Vec::new(),
            },
        },
        title: ProjectedTitle::default(),
        title_stack: Vec::new(),
        hyperlink: Nullable::null(),
        palette: palette(),
        oldest_retained_row: U64::ZERO,
        evicted: false,
        degraded: false,
    }
}

/// One page of a snapshot's rows.
pub fn page(
    generation: u64,
    cursor: u64,
    rows: Vec<ProjectedRow>,
    more: bool,
) -> ProjectionRowPage {
    ProjectionRowPage {
        projection_generation: U64::new(generation),
        output_cursor: U64::new(cursor),
        buffer: ProjectedBuffer::Primary,
        rows,
        oldest_retained_row: U64::ZERO,
        evicted: false,
        more,
    }
}
