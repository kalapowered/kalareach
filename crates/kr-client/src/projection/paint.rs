//! Drawing a held screen into a destination terminal.
//!
//! This is the projected renderer. It is shared: the CLI draws an outer terminal with it and the
//! companion app draws its own surface with it, so there is one answer to where a canonical cell
//! goes rather than one per client.
//!
//! # The rule that shapes every byte
//!
//! Section 8: a projected renderer uses canonical cell positions and explicit cursor placement,
//! and it must *prevent* a mismatched glyph from causing an unintended wrap or scroll before the
//! next cursor placement. Repositioning after the damage is not enough, because a scroll has
//! already moved every row on the screen by the time anything could be repositioned.
//!
//! Three things together make that true:
//!
//! 1. **Autowrap is off while anything is drawn.** The painter clears DEC mode 7 before its first
//!    cell and puts the session's own value back after its last, so no glyph this renderer writes
//!    can wrap whatever the destination thinks that glyph is worth.
//! 2. **Every run is placed absolutely.** A run begins with a cursor address, so a glyph the
//!    destination measured differently moves nothing after it.
//! 3. **A span the destination cannot reproduce is replaced rather than drawn.** The width of a
//!    run's text is measured against the profile's pinned model and compared with the cell span
//!    the session says it occupies. A disagreement means the text cannot be placed at canonical
//!    positions, so the span is filled with spaces and counted. That is the encoding rejection,
//!    and it is made per run rather than once per screen.
//!
//! A cluster that would be cut in half by the window's edge is never half drawn: it is replaced by
//! a space for each cell of it that is inside, which keeps every later cell on its own column.

use kr_protocol::projection::{
    CellBlink, CellColour, CellRendition, CellRun, CellUnderline, CellVerticalAlign,
    ProjectedBuffer, ProjectedHyperlink,
};
use kr_width::{cells_for, is_zero_width};

use super::Screen;

/// The part of the canonical grid a destination is showing, in canonical coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    /// The stable identifier of the row drawn on the destination's first line.
    pub top_row: u64,
    /// The canonical column drawn in the destination's first column.
    pub left_column: u64,
    /// How many lines the destination has for the grid.
    pub rows: u32,
    /// How many columns the destination has for the grid.
    pub columns: u32,
}

impl Window {
    /// The window a screen's own viewport describes.
    #[must_use]
    pub fn of(screen: &Screen) -> Self {
        Self {
            top_row: screen.viewport.top_row.get(),
            left_column: screen.viewport.left_column.get(),
            rows: u32::try_from(screen.viewport.rows.get()).unwrap_or(u32::MAX),
            columns: u32::try_from(screen.viewport.columns.get()).unwrap_or(u32::MAX),
        }
    }

    /// The destination line one stable row identifier is drawn on, when it is shown at all.
    #[must_use]
    pub fn line_of(&self, row: u64) -> Option<u32> {
        let offset = row.checked_sub(self.top_row)?;
        let offset = u32::try_from(offset).ok()?;
        (offset < self.rows).then_some(offset)
    }
}

/// What a paint could not carry, measured rather than assumed.
///
/// Every field is a fact about this screen and this destination, so a caller can report a
/// projection that is degraded instead of presenting an approximation as the session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Comparison {
    /// Runs whose text could not be placed at canonical positions and were replaced with spaces.
    pub runs_replaced: usize,
    /// Cells that lie outside the window and were not drawn.
    pub cells_clipped: u64,
    /// Rows that had cells outside the window.
    pub rows_clipped: usize,
    /// Clusters replaced because the window's edge fell inside them.
    pub clusters_replaced: usize,
    /// Whether the canonical pending wrap could not be reproduced.
    ///
    /// Only printing into the last column sets one and every cursor movement clears one, so a
    /// renderer that places the cursor explicitly cannot leave a destination in it. The cost is
    /// one character: the next one the application prints lands beside the last column instead of
    /// wrapping.
    pub pending_wrap: bool,
    /// Whether the canonical cursor is outside the window, so it was hidden rather than misplaced.
    pub cursor_outside: bool,
    /// Soft-wrap markers, which a destination cannot be told about for a row drawn into it.
    pub soft_wraps: usize,
    /// Rows the session had already truncated to stay inside a page bound.
    pub truncated_rows: usize,
    /// Rows of the visible page that lie outside the window, on a destination too short for it.
    pub rows_outside: usize,
    /// Cells in those rows, which are cells of the session nobody is looking at.
    pub cells_outside: u64,
    /// Whether the session's keyboard negotiation was withheld from a destination nobody asked.
    pub keyboard_withheld: bool,
    /// Keyboard-stack entries the session holds, which a projection installs as a state, not a
    /// stack.
    pub keyboard_stack: usize,
    /// Control bytes dropped from a title or a link so that it could not end its own string.
    pub controls_dropped: usize,
    /// Rows of the session's own screen this window has no room for at all.
    ///
    /// Not the same as `rows_outside`, which counts rows of one frame: the session anchors a
    /// shorter attachment's viewport to part of its screen, so the rows outside that viewport never
    /// arrive and cannot be drawn. They are still rows of the screen the person believes they are
    /// looking at, which is why this is a fact about the window rather than about a frame, and why
    /// two frames do not add up to twice as many.
    pub rows_unreachable: usize,
    /// Whether the session's scroll region, margins or origin mode could not be installed.
    ///
    /// They are rows and columns of the canonical grid, so a destination showing only part of the
    /// grid has nowhere to put them. It is drawn in the plain coordinate system instead, which is
    /// right for every cell this renderer writes and wrong for an application that later writes to
    /// this terminal itself.
    pub geometry_withheld: bool,
}

impl Comparison {
    /// Whether the destination is showing the whole of what the session holds.
    ///
    /// Two fields are counts of another field's loss rather than losses of their own, and are not
    /// read here: a row is only clipped when cells of it were clipped, and a cell is only outside
    /// the window when the row holding it is. Each travels with the field that reports it, so
    /// reading them here would make a frame incomplete for a reason nothing could put into words.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.runs_replaced == 0
            && self.cells_clipped == 0
            && self.clusters_replaced == 0
            && !self.pending_wrap
            && !self.cursor_outside
            && self.soft_wraps == 0
            && self.truncated_rows == 0
            && self.rows_outside == 0
            && self.rows_unreachable == 0
            && !self.keyboard_withheld
            && self.keyboard_stack == 0
            && self.controls_dropped == 0
            && !self.geometry_withheld
    }

    /// Takes everything another frame's comparison found into this one.
    ///
    /// A caller that paints several frames before it reports reports the whole of what they could
    /// not carry, rather than only the last one's share of it.
    pub fn absorb(&mut self, other: Self) {
        self.runs_replaced += other.runs_replaced;
        self.cells_clipped = self.cells_clipped.saturating_add(other.cells_clipped);
        self.rows_clipped += other.rows_clipped;
        self.clusters_replaced += other.clusters_replaced;
        self.pending_wrap |= other.pending_wrap;
        self.cursor_outside |= other.cursor_outside;
        self.soft_wraps += other.soft_wraps;
        self.truncated_rows += other.truncated_rows;
        self.rows_outside += other.rows_outside;
        self.cells_outside = self.cells_outside.saturating_add(other.cells_outside);
        self.keyboard_withheld |= other.keyboard_withheld;
        self.keyboard_stack += other.keyboard_stack;
        self.controls_dropped += other.controls_dropped;
        // A fact about the window, not about a frame: the larger of the two answers, never their
        // sum, or a session of a thousand frames would report a thousand times the rows.
        self.rows_unreachable = self.rows_unreachable.max(other.rows_unreachable);
        self.geometry_withheld |= other.geometry_withheld;
    }
}

/// One painted frame.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Painted {
    /// The bytes to write to the destination.
    pub bytes: Vec<u8>,
    /// What the frame could not carry.
    pub comparison: Comparison,
}

impl std::fmt::Debug for Painted {
    /// How much was painted and what changed, never the bytes.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Painted")
            .field("bytes", &self.bytes.len())
            .field("comparison", &self.comparison)
            .finish()
    }
}

/// Which of this destination's keyboard protocols may be changed, and why.
///
/// The two are not one decision, because they cannot be put back the same way.
///
/// * `modifyOtherKeys` is a *level*, and `CSI > 4 m` with no parameter returns a terminal to the
///   level it started with, whoever asked it nothing. So it may be installed on any destination
///   whose person can type: the host advertises that encoding for an `xterm`-named terminal
///   whatever the probe asked, and holds the input lease to it, so a client that installed nothing
///   would leave the application reading legacy keys from a terminal the host had promised would
///   send more. On a destination whose person *cannot* type - no input lease - installing it buys
///   nothing and changes a terminal nobody asked about, so it is not installed.
/// * The Kitty protocol's flags have no such sequence, and nothing can ask a terminal how deep its
///   stack is. They may be installed only on a destination that reported its own flags, because
///   nothing else could put them back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Keyboard {
    /// Whether the session's `modifyOtherKeys` level may be installed.
    pub level: bool,
    /// Whether the session's Kitty keyboard flags may be installed.
    pub flags: bool,
    /// Whether the session's auto repeat (DEC mode 8) is left out of what is written.
    ///
    /// Not a protocol, and not a choice between destinations that were asked and ones that were
    /// not: a Windows console is written no mode 8 at all. Told `CSI ? 8 l`, it hands the reader
    /// of its input only the escape and the final byte of a bracketed-paste marker and of a mouse
    /// report, so a paste loses its markers and a click is lost. The session keeps its own mode 8,
    /// and a destination that is not a Windows console is written it as before, so this is off
    /// for every other terminal, whatever the other two fields say.
    pub skip_auto_repeat: bool,
}

impl Keyboard {
    /// Both protocols: a destination that reported its flags and a person who can type.
    pub const EVERYTHING: Self = Self {
        level: true,
        flags: true,
        skip_auto_repeat: false,
    };

    /// Neither: a destination nobody was allowed to ask, whose person cannot type either.
    pub const NOTHING: Self = Self {
        level: false,
        flags: false,
        skip_auto_repeat: false,
    };
}

/// Draws the whole screen.
///
/// This is what an installed snapshot produces: the state the destination has to be in, the
/// screen cleared, every visible row, and the cursor placed last so the destination is never left
/// mid-repaint with a live cursor on it.
#[must_use]
pub fn install(screen: &Screen, window: Window, keyboard: Keyboard) -> Painted {
    let mut writer = Writer::new(screen, window, keyboard);
    writer.begin();
    writer.state();
    writer.clear();
    let rows = screen.visible_rows();
    writer.rows(&rows);
    writer.short();
    writer.finish();
    writer.done()
}

/// Draws only the rows an update changed, and the state when the update moved any of it.
///
/// A row that is not on the destination is skipped rather than clamped: the window says which
/// canonical rows this destination shows, and a row outside it belongs to a part of the grid
/// nobody is looking at. Those cells are still counted, because a person looking at a window too
/// short for the session is not seeing the session.
///
/// `state` says whether the update carried anything but rows. A palette an application changed, a
/// title it set, a mode it turned on: a destination that was sent only the rows would show the
/// previous one until the next whole screen arrived.
#[must_use]
pub fn update(
    screen: &Screen,
    window: Window,
    rows: &[u64],
    state: bool,
    keyboard: Keyboard,
) -> Painted {
    let mut writer = Writer::new(screen, window, keyboard);
    writer.begin();
    if state {
        writer.state();
    }
    writer.rows(rows);
    writer.short();
    writer.finish();
    writer.done()
}

/// The escape introducer.
const ESC: u8 = 0x1B;

/// Shift in: the G0 set, which is where this renderer draws.
const SHIFT_IN: u8 = 0x0F;

/// Shift out: the G1 set, which only the session's own designation puts a destination into.
const SHIFT_OUT: u8 = 0x0E;

/// The string terminator every profile in the repertoire accepts.
const ST: &[u8] = b"\x1b\\";

/// DEC private mode 7, autowrap.
const AUTOWRAP: u16 = 7;

/// DEC private mode 8, auto repeat.
const AUTO_REPEAT: u16 = 8;

/// DEC private mode 25, cursor visibility.
const CURSOR_VISIBLE: u16 = 25;

/// DEC private mode 6, origin mode, which changes what every absolute address means.
const ORIGIN_MODE: u16 = 6;

/// DEC private mode 1048, a cursor save and restore rather than a state to be left in.
const CURSOR_SAVE_MODE: u16 = 1048;

/// DEC private mode 66, the application keypad.
const KEYPAD_MODE: u16 = 66;

/// DEC private mode 69, the left and right margins, which change what a column address means.
const LEFT_RIGHT_MARGINS: u16 = 69;

/// ANSI mode 4, insert mode, which would push the cells beside a drawn one along the row.
const INSERT_MODE: u16 = 4;

/// The DEC private modes that choose which mouse events a destination reports, narrowest first:
/// presses and releases (1000), those and a move with a button held (1002), and every move (1003).
const MOUSE_TRACKING_MODES: &[u16] = &[1000, 1002, 1003];

/// The DEC private modes that choose how a destination spells a mouse position, and that a screen
/// carries: UTF-8 coordinates (1005) and SGR coordinates (1006).
///
/// URXVT coordinates (1015) and SGR coordinates in pixels (1016) are outside the profile: a screen
/// never carries them, a session never puts a destination into either, and a frame resets only these
/// two. A destination that a program outside the product left in 1015 or 1016 keeps that encoding on
/// xterm while the session's application uses the default.
const MOUSE_ENCODING_MODES: &[u16] = &[1005, 1006];

/// The modes that are the buffer selection under another spelling.
///
/// Setting one of them here would clear the buffer this frame is about to paint. Which buffer is
/// showing is installed on its own.
const ALTERNATE_BUFFER_MODES: &[u16] = &[47, 1047, 1049];

/// The scroll region a frame left the destination in, in the destination's own coordinates.
///
/// It is what the last cursor placement has to be written against: once origin mode is on, an
/// absolute address is measured from the region's own corner.
#[derive(Clone, Copy, Debug)]
struct Region {
    top: u32,
    bottom: u32,
    left: u32,
    right: u32,
    /// Whether origin mode is on, which makes every address afterwards relative to this region.
    origin: bool,
    /// Whether left and right margins are in force, which is what makes the columns relative too.
    horizontal: bool,
}

struct Writer<'a> {
    screen: &'a Screen,
    window: Window,
    keyboard: Keyboard,
    out: Vec<u8>,
    /// The rendition the destination is in, once this writer has put it in one.
    ///
    /// `None` until something sets it, because a writer that assumed the destination started plain
    /// would skip the first rendition when it happens to be the default one and leave a row drawn
    /// in whatever the destination already had.
    pen: Option<CellRendition>,
    /// The hyperlink currently open, so a run does not reopen the one it is already inside.
    link: Option<ProjectedHyperlink>,
    comparison: Comparison,
}

impl<'a> Writer<'a> {
    fn new(screen: &'a Screen, window: Window, keyboard: Keyboard) -> Self {
        Self {
            screen,
            window,
            keyboard,
            out: Vec::new(),
            pen: None,
            link: None,
            comparison: Comparison::default(),
        }
    }

    /// Puts the destination into the coordinate system this frame's addresses are written in.
    ///
    /// Autowrap off is the rule that keeps a mismatched glyph from wrapping, and four more modes
    /// decide what an absolute address means at all. A destination that was forwarding directly a
    /// moment ago can be in origin mode, inside a scroll region, inside left and right margins, or
    /// in insert mode. In origin mode `CSI 5;1H` is the fifth row *of the region*; inside left and
    /// right margins a column address is measured from the left margin; in insert mode drawing a
    /// cell pushes its neighbours along the row. None of that is corrected by repositioning
    /// afterwards, so all of it is cleared before the first cell and the session's own is put back
    /// after the last.
    ///
    /// A hyperlink the destination had open when the frame began is closed too. The writer opens
    /// only the links the session holds, and a link it did not open would otherwise be the one
    /// every cell it draws belongs to.
    fn begin(&mut self) {
        self.mode(ORIGIN_MODE, false);
        self.mode(LEFT_RIGHT_MARGINS, false);
        // The whole screen is the scroll region while this frame draws.
        self.csi(b"r");
        self.mode_of(super::ProjectedModeSpelling::Ansi, INSERT_MODE, false);
        self.mode(AUTOWRAP, false);
        // And the plain character set, because a canonical cell is already the character the
        // engine decided it was. An application that selected DEC graphics and printed a `q` has
        // a horizontal line in its grid; this frame carries that line as the character it is, and
        // a destination still in the graphics set would draw the *text* of this frame through it,
        // turning ordinary ASCII into box drawing. The session's own designation goes back after
        // the last row, for the application that may write to this terminal itself.
        self.out.extend_from_slice(b"\x1b(B\x1b)B");
        self.out.push(SHIFT_IN);
        self.close_link();
    }

    /// Puts the session's own autowrap and geometry back and places the cursor.
    fn finish(&mut self) {
        if self.link.is_some() {
            self.close_link();
        }
        // The rendition the next character would be drawn with belongs to the session, so it is
        // installed after the rows and before the cursor: a row drawn afterwards would otherwise
        // be drawn through the pen of whichever run happened to be last.
        self.rendition(self.screen.rendition);
        self.mode(AUTOWRAP, self.screen.autowrap());
        self.charsets();
        let region = self.geometry();
        self.cursor(region);
    }

    /// Installs the session's scroll region, margins, insert mode and origin mode.
    ///
    /// Why install them at all, when this renderer addresses every cell absolutely and needs none
    /// of them? Because a projected presentation can become a direct one: the session hands the
    /// attachment the stream and the application writes to this terminal itself, expecting the
    /// region it set and the origin mode it turned on to be in force. A destination left in the
    /// plain coordinate system would scroll the wrong rows for it.
    ///
    /// A margin is a row and a column of the canonical grid, so this is only possible for a
    /// destination that shows the whole grid. A window showing part of it says so through the
    /// comparison instead of installing something approximate, and a projection that cannot carry
    /// the geometry is also one that will not be handed the stream.
    fn charsets(&mut self) {
        // What the *application* is writing under, installed after the last row for the same
        // reason as the scroll region: a presentation that becomes a direct one hands the
        // application the terminal it is writing for. Nothing this frame drew went through it.
        let charsets = self.screen.charsets.clone();
        let designation = |name: &str| -> &'static [u8] {
            match name {
                "DecLineDrawing" => b"0",
                "UkIso646" => b"A",
                _ => b"B",
            }
        };
        self.out.push(ESC);
        self.out.push(b'(');
        self.out
            .extend_from_slice(designation(charsets.g0.as_str()));
        self.out.push(ESC);
        self.out.push(b')');
        self.out
            .extend_from_slice(designation(charsets.g1.as_str()));
        self.out.push(if charsets.shift_out {
            SHIFT_OUT
        } else {
            SHIFT_IN
        });
    }

    fn geometry(&mut self) -> Option<Region> {
        let margins = self.screen.margins;
        let rows = self.screen.dimensions.rows.get();
        let columns = self.screen.dimensions.columns.get();
        let origin = self
            .screen
            .mode(super::ProjectedModeSpelling::Dec, u64::from(ORIGIN_MODE));
        let insert = self
            .screen
            .mode(super::ProjectedModeSpelling::Ansi, u64::from(INSERT_MODE));
        let vertical = margins.top.get() == 0 && margins.bottom.get().saturating_add(1) == rows;
        let horizontal =
            margins.left.get() == 0 && margins.right.get().saturating_add(1) == columns;
        if vertical && horizontal && !origin && !insert {
            // Nothing of the session's to install: this is the plain coordinate system the frame
            // already left the destination in.
            return None;
        }
        if !self.shows_whole_grid() {
            self.comparison.geometry_withheld = true;
            return None;
        }
        let (top, bottom) = (margins.top.get(), margins.bottom.get());
        if !vertical {
            let mut body = top.saturating_add(1).to_string().into_bytes();
            body.push(b';');
            body.extend_from_slice(bottom.saturating_add(1).to_string().as_bytes());
            body.push(b'r');
            self.csi(&body);
        }
        let (left, right) = (margins.left.get(), margins.right.get());
        if !horizontal {
            self.mode(LEFT_RIGHT_MARGINS, true);
            let mut body = left.saturating_add(1).to_string().into_bytes();
            body.push(b';');
            body.extend_from_slice(right.saturating_add(1).to_string().as_bytes());
            body.push(b's');
            self.csi(&body);
        }
        if insert {
            self.mode_of(super::ProjectedModeSpelling::Ansi, INSERT_MODE, true);
        }
        if origin {
            self.mode(ORIGIN_MODE, true);
        }
        Some(Region {
            top: u32::try_from(top).unwrap_or(0),
            bottom: u32::try_from(bottom).unwrap_or(u32::MAX),
            left: u32::try_from(left).unwrap_or(0),
            right: u32::try_from(right).unwrap_or(u32::MAX),
            origin,
            horizontal: !horizontal,
        })
    }

    /// Whether this destination shows the whole canonical grid, cell for cell.
    fn shows_whole_grid(&self) -> bool {
        self.window.left_column == 0
            && self.window.top_row == self.screen.viewport.top_row.get()
            && u64::from(self.window.columns) == self.screen.dimensions.columns.get()
            && u64::from(self.window.rows) == self.screen.dimensions.rows.get()
    }

    fn done(self) -> Painted {
        Painted {
            bytes: self.out,
            comparison: self.comparison,
        }
    }

    fn clear(&mut self) {
        self.csi(b"2J");
        self.csi(b"H");
    }

    /// Installs the state a destination has to be in for this screen to mean what it says.
    ///
    /// Two halves, and both matter. The display half is what the cells are drawn through: the
    /// palette, the title, the character sets, the scroll region. The *input* half is what the
    /// person's keyboard and mouse then produce: mouse reporting, bracketed paste, application
    /// cursor keys, the keypad and the keyboard negotiation. A destination that was drawn the cells
    /// and not put into the input modes sends the application nothing when the mouse moves and an
    /// unframed paste when text is pasted, which is a session that looks right and does not work.
    ///
    /// Four modes are deliberately not installed:
    ///
    /// * the alternate-buffer spellings, because they are the buffer selection under another name
    ///   and setting one would clear the buffer this frame is about to paint;
    /// * 1048, because it is a cursor save or restore rather than a state to be left in;
    /// * the coordinate system (origin mode, left and right margins, insert mode), because it
    ///   changes what every absolute address afterwards means and what drawing a cell does to its
    ///   neighbours; it is installed with the scroll region after the last row;
    /// * autowrap, which this frame owns: it is off while anything is drawn and put back at the end.
    fn state(&mut self) {
        self.palette();
        self.title();
        // Whether the screen tracks the mouse at all, and the widest tracking it has on.
        let mut tracked = false;
        let mut tracking = None;
        // The same for the encoding of a mouse position, which is one setting in a destination too.
        let mut encoded = false;
        let mut encoding = None;
        for ((spelling, mode), enabled) in self.screen.modes.clone() {
            let Ok(number) = u16::try_from(mode) else {
                continue;
            };
            if spelling == super::ProjectedModeSpelling::Dec
                && MOUSE_ENCODING_MODES.contains(&number)
            {
                // Written once, below, after a reset of every mode of the family.
                encoded = true;
                if enabled {
                    encoding = encoding.max(Some(number));
                }
                continue;
            }
            if spelling == super::ProjectedModeSpelling::Dec
                && MOUSE_TRACKING_MODES.contains(&number)
            {
                // Written once, below, as the one setting a terminal keeps.
                tracked = true;
                if enabled {
                    tracking = tracking.max(Some(number));
                }
                continue;
            }
            let geometry = matches!(spelling, super::ProjectedModeSpelling::Dec)
                && (number == ORIGIN_MODE || number == LEFT_RIGHT_MARGINS)
                || matches!(spelling, super::ProjectedModeSpelling::Ansi) && number == INSERT_MODE;
            if geometry {
                // The coordinate system, which this frame owns: cleared before its first cell and
                // installed with the margins after its last row.
                continue;
            }
            if spelling == super::ProjectedModeSpelling::Dec
                && (ALTERNATE_BUFFER_MODES.contains(&number)
                    || number == CURSOR_SAVE_MODE
                    || number == AUTOWRAP
                    // The keypad is installed below, in the spelling a terminal takes.
                    || number == KEYPAD_MODE)
            {
                continue;
            }
            if self.keyboard.skip_auto_repeat
                && spelling == super::ProjectedModeSpelling::Dec
                && number == AUTO_REPEAT
            {
                // Left out for a destination that loses a paste's markers when it is written.
                continue;
            }
            self.mode_of(spelling, number, enabled);
        }
        if tracked {
            self.mouse_tracking(tracking);
        }
        if encoded {
            self.mouse_encoding(encoding);
        }
        // The keypad's own mode is carried twice by a screen; this is the spelling a terminal
        // takes, and it is written whichever way the modes above spelled it.
        if self.screen.keypad_application {
            self.out.extend_from_slice(b"\x1b=");
        } else {
            self.out.extend_from_slice(b"\x1b>");
        }
        self.keyboard();
        // The tab stops, which a person's Tab key and an application's HT both land on.
        self.csi(b"3g");
        for stop in self.screen.tab_stops.clone() {
            let Ok(column) = u32::try_from(stop) else {
                continue;
            };
            let Some(destination) = self.window_column(u64::from(column)) else {
                continue;
            };
            self.place(0, destination);
            self.out.push(ESC);
            self.out.push(b'H');
        }
    }

    /// Installs the keyboard negotiation, protocol by protocol.
    ///
    /// The two are not symmetrical, so they are not decided together. `modifyOtherKeys` is a level
    /// whose initial value the terminal itself can return to - `CSI > 4 m` with no parameter is
    /// exactly that, and it is the first thing a cleanup writes - so the session's level is
    /// installed on any destination. It has to be: the host advertises that encoding for an
    /// `xterm`-named terminal whatever the probe asked, and holds the input lease to it, so a
    /// client that installed nothing would leave the application reading legacy keys from a
    /// terminal the host had promised would send more.
    ///
    /// The Kitty protocol has no "back to what you had" sequence, and nothing can ask a terminal
    /// how deep its stack is, so flags installed on a destination nobody was allowed to ask could
    /// not be put back. Those are withheld, and the fact is reported.
    fn keyboard(&mut self) {
        let negotiated = self.screen.keyboard.clone();
        let buffer = match self.screen.active_buffer {
            ProjectedBuffer::Primary => &negotiated.primary,
            ProjectedBuffer::Alternate => &negotiated.alternate,
        };
        if self.keyboard.level {
            let level = negotiated.modify_other_keys.get();
            self.csi(format!(">4;{level}m").as_bytes());
        } else if negotiated.modify_other_keys.get() != 0 {
            self.comparison.keyboard_withheld = true;
        }
        if !self.keyboard.flags {
            if buffer.flags.0.is_some() {
                self.comparison.keyboard_withheld = true;
            }
            return;
        }
        // An absolute state rather than a push, because a stack entry written here could be taken
        // off by an application inside the session and the pop would then land on somebody else's.
        let flags = buffer.flags.0.map_or(0, |flags| flags.get());
        self.csi(format!("={flags};1u").as_bytes());
        self.comparison.keyboard_stack += buffer.stack.len();
    }

    /// Installs which mouse events the destination reports, as the one setting a terminal keeps.
    ///
    /// A session holds the tracking as one state, so at most one of modes 1000, 1002 and 1003 is on
    /// in a screen. Written one by one in the screen's order, the reset of the ones that are off
    /// would turn off the one that is on, because on Terminal.app and xterm a reset of any of the
    /// three turns tracking off: all three are reset first and the one that is on is set last. The
    /// resets are written for a screen with none on too, because the destination's own tracking is
    /// not known here.
    ///
    /// A screen read from a worker of one of the first 29 releases of level 0.78 can have more than
    /// one on, and the order they were set in is lost; a delta from such a worker carries only the
    /// mode that changed, so it can leave two on as well. The widest is taken: the usual history
    /// that leaves two on is an application asking for a narrower tracking and then a wider one
    /// (`?1000h ?1002h`). It is wrong for `?1003h ?1000h` (a terminal has 1000) and for `?1000h
    /// ?1002h ?1003h ?1003l` (a terminal has none), which such a worker cannot tell from it.
    ///
    /// The cut to level 0.79 met the condition for removing the choice, as it met the same
    /// condition of the exception in `kr-cli`'s `mouse.rs`. The only caller of this code is
    /// `kr attach`, and it draws a worker only when `check_build` in `kr-cli`'s `attach.rs`
    /// finds the worker at this build's level. Every worker of level 0.79 holds the one-state
    /// tracking in `kr-term`'s `ModeState`, which came with `packages/v0.78.0+557993289f82`. A
    /// screen then holds at most one of the three. A daemon of 0.79 still runs workers of the
    /// first 29 releases of level 0.78, but `kr attach` hands each one to the `kr` of its own
    /// release or refuses it.
    fn mouse_tracking(&mut self, tracking: Option<u16>) {
        for mode in MOUSE_TRACKING_MODES {
            self.mode_of(super::ProjectedModeSpelling::Dec, *mode, false);
        }
        if let Some(mode) = tracking {
            self.mode_of(super::ProjectedModeSpelling::Dec, mode, true);
        }
    }

    /// Installs the encoding of a mouse position the screen holds, as the one setting a destination
    /// keeps.
    ///
    /// A session holds the encoding as one state, so at most one of modes 1005 and 1006 is on in a
    /// screen. Terminal.app and iTerm keep one encoding too, the last one they were given, and a
    /// reset of any mode of the family returns the default one, so writing the two in the screen's
    /// order would leave the default for a screen that holds 1005, because the reset of 1006 comes
    /// after the set of 1005. Both are reset first, because the destination's own encoding is not
    /// known here and xterm resets only the one that is in force, and the one that is on is set
    /// last.
    ///
    /// A screen read from a worker of one of the first 29 releases of level 0.78 can have both flags
    /// on, and the order they were set in is lost; a delta from such a worker carries only the mode
    /// that changed, so it can leave both on as well. 1006 is taken, as the last word of such a
    /// worker's own frame was.
    ///
    /// The cut to level 0.79 met the condition for removing the choice, as it met the same
    /// condition of the exception in `kr-cli`'s `mouse.rs`. The only caller of this code is
    /// `kr attach`, and it draws a worker only when `check_build` in `kr-cli`'s `attach.rs`
    /// finds the worker at this build's level. Every worker of level 0.79 holds the one-state
    /// encoding in `kr-term`'s `ModeState`, which came with `packages/v0.78.0+557993289f82`. A
    /// screen then holds at most one of the two. A daemon of 0.79 still runs workers of the
    /// first 29 releases of level 0.78, but `kr attach` hands each one to the `kr` of its own
    /// release or refuses it.
    fn mouse_encoding(&mut self, encoding: Option<u16>) {
        for mode in MOUSE_ENCODING_MODES {
            self.mode_of(super::ProjectedModeSpelling::Dec, *mode, false);
        }
        if let Some(mode) = encoding {
            self.mode_of(super::ProjectedModeSpelling::Dec, mode, true);
        }
    }

    /// Writes one tracked mode.
    fn mode_of(&mut self, spelling: super::ProjectedModeSpelling, mode: u16, enabled: bool) {
        let mut body = Vec::new();
        if spelling == super::ProjectedModeSpelling::Dec {
            body.push(b'?');
        }
        body.extend_from_slice(mode.to_string().as_bytes());
        body.push(if enabled { b'h' } else { b'l' });
        self.csi(&body);
    }

    /// The destination column one canonical column is drawn in, when it is shown at all.
    fn window_column(&self, canonical: u64) -> Option<u32> {
        let left = self.window.left_column;
        let right = left.saturating_add(u64::from(self.window.columns));
        if canonical < left || canonical >= right {
            return None;
        }
        u32::try_from(canonical - left).ok()
    }

    fn palette(&mut self) {
        let palette = &self.screen.palette;
        // Every indexed colour goes back to the destination's own default first. Applying only the
        // session's overrides would leave an index this destination had been given earlier and the
        // session has since put back.
        self.osc_bare(b"104");
        for entry in &palette.overrides {
            let mut body = entry.index.to_string().into_bytes();
            body.push(b';');
            body.extend_from_slice(&specification(entry.colour));
            self.osc(b"4", &body);
        }
        for (selector, colour) in [
            (&b"10"[..], palette.foreground),
            (b"11", palette.background),
            (b"12", palette.cursor),
            (b"13", palette.pointer_foreground),
            (b"14", palette.pointer_background),
            (b"17", palette.selection_background),
            (b"19", palette.selection_foreground),
        ] {
            self.osc(selector, &specification(colour));
        }
    }

    fn title(&mut self) {
        // The stack stays virtual. Pushing it onto the destination's own would grow that stack by
        // its whole depth on every repaint, and could evict a title the person's own terminal had
        // saved for itself.
        self.osc(b"1", self.screen.title.icon.clone().as_bytes());
        self.osc(b"2", self.screen.title.window.clone().as_bytes());
    }

    /// Counts the rows of the session's screen this window has no room for at all.
    ///
    /// The session anchors a shorter attachment's viewport to part of its screen, so those rows are
    /// never sent and cannot be drawn. A person looking at sixteen lines of a thirty-line session
    /// is not looking at the session, and nothing else would tell them so.
    fn short(&mut self) {
        let screen = self.screen.dimensions.rows.get();
        let shown = self.screen.viewport.rows.get();
        let missing = screen.saturating_sub(shown);
        if missing > 0 {
            self.comparison.rows_unreachable = usize::try_from(missing).unwrap_or(usize::MAX);
        }
    }

    fn rows(&mut self, rows: &[u64]) {
        for row in rows {
            let Some(line) = self.window.line_of(*row) else {
                // A row of the visible page this destination has no line for. It is counted, not
                // skipped quietly: a window shorter than the session is a window that is not
                // showing the session, and a person who is not told cannot make it taller.
                if self.screen.visible_rows().contains(row) {
                    self.comparison.rows_outside += 1;
                    let cells = self
                        .screen
                        .rows
                        .get(&(self.screen.active_buffer, *row))
                        .map_or(0, |held| {
                            held.runs
                                .iter()
                                .fold(0_u64, |total, run| total.saturating_add(run.cells.get()))
                        });
                    self.comparison.cells_outside =
                        self.comparison.cells_outside.saturating_add(cells);
                }
                continue;
            };
            self.row(*row, line);
        }
    }

    fn row(&mut self, row: u64, line: u32) {
        // The whole line is cleared before anything is drawn on it. A row's runs cover only the
        // cells that hold something, so a row whose first cell is blank has no run at column zero
        // and a row shorter than the one before it has none at its end: clearing only after the
        // runs would leave both of those showing whatever was there before. The pen goes back to
        // the default first, because an erase paints the background colour in force.
        self.rendition(CellRendition::PLAIN);
        self.place(line, 0);
        self.csi(b"K");
        let Some(content) = self.screen.rows.get(&(self.screen.active_buffer, row)) else {
            // A row the window shows and the session does not hold is blank, not stale, and the
            // line has just been cleared. That is what makes a destination taller than the grid
            // leave its unused area empty.
            return;
        };
        if content.soft_wrapped {
            // A row this writer draws itself is a hard row as far as the destination is concerned,
            // so a line the application wrapped is two lines there. The marker is what a selection
            // needs to copy one logical line, and it is reported rather than approximated.
            self.comparison.soft_wraps += 1;
        }
        if content.truncated {
            self.comparison.truncated_rows += 1;
        }
        let mut clipped = false;
        for run in &content.runs {
            clipped |= self.run(run, line);
        }
        if clipped {
            self.comparison.rows_clipped += 1;
        }
    }

    /// Draws one run, returning whether any of it lay outside the window.
    fn run(&mut self, run: &CellRun, line: u32) -> bool {
        let placement = place(run, self.window);
        self.comparison.cells_clipped = self
            .comparison
            .cells_clipped
            .saturating_add(placement.cells_clipped);
        if placement.run_replaced {
            self.comparison.runs_replaced += 1;
        }
        self.comparison.clusters_replaced += placement.clusters_replaced;
        if placement.pieces.is_empty() {
            return placement.clipped;
        }

        self.rendition(run.rendition);
        match run.hyperlink.as_ref() {
            Some(link) => self.open_link(link),
            None => {
                if self.link.is_some() {
                    self.close_link();
                }
            }
        }
        // Each piece is placed at the canonical column it occupies, and the placement is repeated
        // whenever the destination's own cursor cannot be relied on to be there. A destination that
        // joins a sequence this profile measures as two cells advances by two where the profile
        // says four, and everything after it in the run would land two columns early: the rule is
        // that a mismatched glyph must not move anything *before the next cursor placement*, so the
        // next placement is made rather than assumed. Plain single-cell ASCII is the one advance
        // every terminal agrees about, so a span of it costs one placement and not one per cell.
        let mut believed: Option<u64> = None;
        for Placed {
            text,
            column,
            cells,
        } in placement.pieces
        {
            if believed != Some(column) {
                let Some(destination) = self.window_column(column) else {
                    continue;
                };
                self.place(line, destination);
            }
            for scalar in drawable(&text) {
                let mut buffer = [0_u8; 4];
                self.out
                    .extend_from_slice(scalar.encode_utf8(&mut buffer).as_bytes());
            }
            believed = predictable(&text).then(|| column.saturating_add(cells));
        }
        placement.clipped
    }

    fn cursor(&mut self, region: Option<Region>) {
        let cursor = self.screen.cursor;
        if cursor.pending_wrap {
            self.comparison.pending_wrap = true;
        }
        let column = cursor.column.get();
        let left = self.window.left_column;
        let right = left.saturating_add(u64::from(self.window.columns));
        // The cursor's row is a line of the *live screen*, and the window says which canonical
        // rows it shows. Going through the window's own mapping is what keeps the cursor on the
        // right line when the window is panned: taking the screen line as a destination line would
        // put it one line out for every row the window has scrolled past. The two origins are
        // different for a window above the live page, which is why the screen's own first row
        // travels with the window: adding the cursor's line to the window's top row would put the
        // cursor on a line of somebody's history.
        let stable = self
            .screen
            .viewport
            .screen_top_row
            .get()
            .saturating_add(cursor.row.get());
        let Some(line) = self.window.line_of(stable) else {
            // A cursor drawn in the wrong cell is worse than no cursor: a person would type where
            // it appears to be. It is hidden and the fact is reported.
            self.comparison.cursor_outside = true;
            self.mode(CURSOR_VISIBLE, false);
            return;
        };
        if column < left || column >= right {
            self.comparison.cursor_outside = true;
            self.mode(CURSOR_VISIBLE, false);
            return;
        }
        let destination = u32::try_from(column.saturating_sub(left)).unwrap_or(u32::MAX);
        match region.filter(|region| region.origin) {
            // Origin mode is on, so the address this places is measured from the region's own
            // corner. A cursor outside the region cannot be addressed at all while it is on,
            // because a relative address is clamped into the region: that is a misplaced cursor,
            // which is the one thing this never leaves behind.
            Some(region) => {
                let outside = line < region.top
                    || line > region.bottom
                    || (region.horizontal
                        && (destination < region.left || destination > region.right));
                if outside {
                    self.comparison.cursor_outside = true;
                    self.mode(CURSOR_VISIBLE, false);
                    return;
                }
                let relative = if region.horizontal {
                    destination - region.left
                } else {
                    destination
                };
                self.place(line - region.top, relative);
            }
            None => self.place(line, destination),
        }
        self.mode(CURSOR_VISIBLE, cursor.visible);
        let style = cursor.style.get();
        let mut body = style.to_string().into_bytes();
        body.extend_from_slice(b" q");
        self.csi(&body);
    }

    /// Addresses the destination's cursor absolutely.
    fn place(&mut self, line: u32, column: u32) {
        let mut body = (line + 1).to_string().into_bytes();
        body.push(b';');
        body.extend_from_slice((column + 1).to_string().as_bytes());
        body.push(b'H');
        self.csi(&body);
    }

    fn mode(&mut self, mode: u16, enabled: bool) {
        let mut body = b"?".to_vec();
        body.extend_from_slice(mode.to_string().as_bytes());
        body.push(if enabled { b'h' } else { b'l' });
        self.csi(&body);
    }

    fn rendition(&mut self, rendition: CellRendition) {
        if self.pen == Some(rendition) {
            return;
        }
        // One reset and then the whole rendition, rather than the difference. A difference would be
        // shorter and would also depend on the destination agreeing about what the previous
        // rendition left set, which is exactly the assumption a projection exists to avoid.
        let mut parameters: Vec<String> = vec!["0".to_owned()];
        if rendition.bold {
            parameters.push("1".to_owned());
        }
        if rendition.faint {
            parameters.push("2".to_owned());
        }
        if rendition.italic {
            parameters.push("3".to_owned());
        }
        match rendition.underline {
            CellUnderline::None => {}
            CellUnderline::Single => parameters.push("4".to_owned()),
            CellUnderline::Double => parameters.push("21".to_owned()),
            CellUnderline::Curly => parameters.push("4:3".to_owned()),
            CellUnderline::Dotted => parameters.push("4:4".to_owned()),
            CellUnderline::Dashed => parameters.push("4:5".to_owned()),
        }
        match rendition.blink {
            CellBlink::None => {}
            CellBlink::Slow => parameters.push("5".to_owned()),
            CellBlink::Rapid => parameters.push("6".to_owned()),
        }
        if rendition.reverse {
            parameters.push("7".to_owned());
        }
        if rendition.invisible {
            parameters.push("8".to_owned());
        }
        if rendition.strikethrough {
            parameters.push("9".to_owned());
        }
        if rendition.overline {
            parameters.push("53".to_owned());
        }
        match rendition.vertical_align {
            CellVerticalAlign::Baseline => {}
            CellVerticalAlign::Superscript => parameters.push("73".to_owned()),
            CellVerticalAlign::Subscript => parameters.push("74".to_owned()),
        }
        if let Some(parameter) = colour_parameter(rendition.foreground, 30, 90, 38) {
            parameters.push(parameter);
        }
        if let Some(parameter) = colour_parameter(rendition.background, 40, 100, 48) {
            parameters.push(parameter);
        }
        match rendition.underline_colour {
            CellColour::Direct(rgb) => {
                parameters.push(format!("58:2::{}:{}:{}", rgb.red, rgb.green, rgb.blue));
            }
            CellColour::Indexed(index) => parameters.push(format!("58:5:{index}")),
            CellColour::Default => {}
        }
        let mut body = parameters.join(";").into_bytes();
        body.push(b'm');
        self.csi(&body);
        self.pen = Some(rendition);
    }

    /// Opens `link` with the parameters that make it the link it is, unless it is the one already
    /// open. Two links to one target stay two on the terminal that is drawn into.
    fn open_link(&mut self, link: &ProjectedHyperlink) {
        if self.link.as_ref() == Some(link) {
            return;
        }
        let mut body = link.params.clone().into_bytes();
        body.push(b';');
        body.extend_from_slice(link.uri.as_bytes());
        self.osc(b"8", &body);
        self.link = Some(link.clone());
    }

    fn close_link(&mut self) {
        self.osc(b"8", b";");
        self.link = None;
    }

    fn csi(&mut self, body: &[u8]) {
        self.out.push(ESC);
        self.out.push(b'[');
        self.out.extend_from_slice(body);
    }

    /// Writes one control string, with nothing in its payload that could end it early.
    ///
    /// A title and a link, its parameters and its target, come from the application. A payload
    /// carrying a string terminator would close this command and leave whatever followed to be
    /// read as a fresh one, which is how a restoration that emits only rendering operations could
    /// be made to emit a clipboard write. Every C0 and C1 byte is therefore dropped from the
    /// payload: a title cannot contain one and mean anything, and dropping them is what makes the
    /// closed set of operations actually closed.
    fn osc(&mut self, selector: &[u8], body: &[u8]) {
        self.out.push(ESC);
        self.out.push(b']');
        self.out.extend_from_slice(selector);
        self.out.push(b';');
        let before = self.out.len();
        // By scalar, for the reason a run's text is filtered by scalar: a byte filter would take
        // the continuation bytes of every character outside ASCII.
        let text = String::from_utf8_lossy(body);
        for scalar in text.chars().filter(|scalar| !scalar.is_control()) {
            let mut buffer = [0_u8; 4];
            self.out
                .extend_from_slice(scalar.encode_utf8(&mut buffer).as_bytes());
        }
        if self.out.len() != before + body.len() {
            self.comparison.controls_dropped += 1;
        }
        self.out.extend_from_slice(ST);
    }

    fn osc_bare(&mut self, selector: &[u8]) {
        self.out.push(ESC);
        self.out.push(b']');
        self.out.extend_from_slice(selector);
        self.out.extend_from_slice(ST);
    }
}

/// One piece of a run, at the canonical column a destination draws it in.
#[derive(Clone, PartialEq, Eq)]
pub struct Placed {
    /// The text as the run holds it. [`drawable`] is what a destination is given of it.
    pub text: String,
    /// The canonical column of its first cell.
    pub column: u64,
    /// How many cells it occupies.
    pub cells: u64,
}

impl std::fmt::Debug for Placed {
    /// How long its text is, where it goes and how many cells it covers. Never the text, which a
    /// terminal showed.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Placed")
            .field("text_bytes", &self.text.len())
            .field("column", &self.column)
            .field("cells", &self.cells)
            .finish()
    }
}

/// Where one run's text goes inside a window, and what could not go there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Placement {
    /// The pieces inside the window, left to right: one per cluster, or one blank piece for a run
    /// whose text could not be placed.
    pub pieces: Vec<Placed>,
    /// Whether any of the run lay outside the window.
    pub clipped: bool,
    /// How many of the run's cells lie outside the window.
    pub cells_clipped: u64,
    /// Whether the run's text disagreed with its cell span, so its cells inside the window are
    /// blank.
    pub run_replaced: bool,
    /// Clusters the window's edge cut, and marks with no base of their own: none of them drawn.
    pub clusters_replaced: usize,
}

/// Places one run inside a window, the way this renderer draws it into every destination.
///
/// This is the renderer's own rule, shared so that a client drawing a held screen by other means
/// puts every canonical cell where a terminal painted by [`install`] and [`update`] has it. Each
/// cluster goes at its own column. A run whose text the pinned model measures at another width
/// than its cell span is replaced by blank cells, because text that cannot be placed at canonical
/// positions would move everything after it. A cluster the window's edge cuts is blank for each of
/// its cells inside, and a cluster of no cells is counted and not drawn.
#[must_use]
pub fn place(run: &CellRun, window: Window) -> Placement {
    let start = run.column.get();
    let cells = run.cells.get();
    let end = start.saturating_add(cells);
    let left = window.left_column;
    let right = left.saturating_add(u64::from(window.columns));
    let mut placement = Placement::default();
    if end <= left || start >= right {
        placement.clipped = true;
        placement.cells_clipped = cells;
        return placement;
    }
    placement.clipped = start < left || end > right;
    if placement.clipped {
        placement.cells_clipped = left.saturating_sub(start) + end.saturating_sub(right);
    }

    // The width the profile's pinned model gives this text, against the cell span the session
    // says it occupies. A disagreement means the text cannot be placed at canonical positions,
    // and drawing it anyway is what would move everything after it.
    let measured = cells_for(&run.text) as u64;
    if measured == cells {
        let mut column = start;
        for cluster in clusters(&run.text) {
            let cluster_end = column.saturating_add(cluster.cells);
            if cluster.cells == 0 {
                // A cluster of no cells belongs to a cell that is already on the screen, and a
                // projection has no way to say "add this to what is there". It is counted rather
                // than written where a destination would attach it to a neighbour.
                placement.clusters_replaced += 1;
                continue;
            }
            if cluster_end <= left || column >= right {
                column = cluster_end;
                continue;
            }
            if column < left || cluster_end > right {
                // The window's edge falls inside this cluster. Half a wide character is not a
                // narrower character: the destination would place it somewhere of its own
                // choosing. A space for each cell of it that is inside keeps every later cell on
                // its own column.
                let inside = cluster_end.min(right).saturating_sub(column.max(left));
                placement.clusters_replaced += 1;
                placement.pieces.push(Placed {
                    text: " ".repeat(usize::try_from(inside).unwrap_or(0)),
                    column: column.max(left),
                    cells: inside,
                });
            } else {
                placement.pieces.push(Placed {
                    text: cluster.text.to_owned(),
                    column,
                    cells: cluster.cells,
                });
            }
            column = cluster_end;
        }
    } else {
        // Replaced, not dropped: the cells still belong to this run, and leaving them empty would
        // let the next run's absolute address be the only thing holding the row together.
        placement.run_replaced = true;
        let inside = end.min(right).saturating_sub(start.max(left));
        placement.pieces.push(Placed {
            text: " ".repeat(usize::try_from(inside).unwrap_or(0)),
            column: start.max(left),
            cells: inside,
        });
    }
    placement
}

/// The text a destination is given of a piece: every scalar but the control characters.
///
/// Filtered by scalar, never by byte: a continuation byte of a multi-byte scalar shares its
/// numeric range with the C1 controls, and a byte filter would take the second half of every
/// non-ASCII character.
pub fn drawable(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|scalar| !scalar.is_control())
}

/// Whether every terminal will advance by exactly this text's own cell count.
///
/// Plain ASCII of one cell each: no terminal disagrees about those. Anything else may be clustered
/// or measured differently by the destination, so the next piece of the row is placed explicitly
/// rather than written where this one is believed to have left the cursor.
fn predictable(text: &str) -> bool {
    text.len() == 1 && text.as_bytes()[0].is_ascii_graphic()
        || text.len() == 1 && text.as_bytes()[0] == b' '
}

/// One cell of text: a scalar with a width of its own, plus the zero-width scalars that join it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Cluster<'a> {
    text: &'a str,
    cells: u64,
}

impl std::fmt::Debug for Cluster<'_> {
    /// How long its text is and how many cells it covers. Never the text, which a terminal showed.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Cluster")
            .field("text_bytes", &self.text.len())
            .field("cells", &self.cells)
            .finish()
    }
}

/// Splits text into the clusters the pinned width model measures.
///
/// The model is per scalar: a combining mark, a joiner and a variation selector all belong to
/// whatever came before them. Splitting anywhere else would let a cluster be cut in half.
fn clusters(text: &str) -> Vec<Cluster<'_>> {
    let mut out: Vec<Cluster<'_>> = Vec::new();
    let mut start = 0_usize;
    let mut index = 0_usize;
    // Whether the bytes collected so far already hold a scalar with a width of its own. Zero-width
    // scalars before the first one are marks with no base in this run: they belong to a cell this
    // run does not carry, and writing them at this run's first column would attach them to whatever
    // is in the cell before it, which belongs to another run. They become a cluster of no cells,
    // which the caller counts and does not draw.
    let mut has_cell = false;
    for scalar in text.chars() {
        let width = scalar.len_utf8();
        if is_zero_width(scalar) {
            index += width;
            continue;
        }
        if index > start {
            let piece = &text[start..index];
            out.push(Cluster {
                text: piece,
                cells: if has_cell { cells_for(piece) as u64 } else { 0 },
            });
            start = index;
        }
        has_cell = true;
        index += width;
    }
    if index > start {
        let piece = &text[start..index];
        out.push(Cluster {
            text: piece,
            cells: cells_for(piece) as u64,
        });
    }
    out
}

/// The SGR parameter one colour needs, or `None` for the session default.
fn colour_parameter(colour: CellColour, base: u8, bright: u8, extended: u8) -> Option<String> {
    match colour {
        CellColour::Default => None,
        CellColour::Indexed(index) if index < 8 => {
            Some((u16::from(base) + u16::from(index)).to_string())
        }
        CellColour::Indexed(index) if index < 16 => {
            Some((u16::from(bright) + u16::from(index - 8)).to_string())
        }
        CellColour::Indexed(index) => Some(format!("{extended}:5:{index}")),
        CellColour::Direct(rgb) => Some(format!(
            "{extended}:2::{}:{}:{}",
            rgb.red, rgb.green, rgb.blue
        )),
    }
}

/// The `rgb:` specification an OSC colour command carries.
fn specification(colour: kr_protocol::projection::Rgb) -> Vec<u8> {
    format!(
        "rgb:{:02x}/{:02x}/{:02x}",
        colour.red, colour.green, colour.blue
    )
    .into_bytes()
}

/// A link to `uri` with `params`, for the tests below.
#[cfg(test)]
fn link_to(uri: &str, params: &str) -> ProjectedHyperlink {
    ProjectedHyperlink {
        uri: uri.to_owned(),
        params: params.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_of(column: u64, cells: u64, text: &str) -> CellRun {
        CellRun {
            column: kr_protocol::scalars::U64::new(column),
            cells: kr_protocol::scalars::U64::new(cells),
            text: text.to_owned(),
            rendition: CellRendition::PLAIN,
            hyperlink: kr_protocol::scalars::Nullable::null(),
        }
    }

    fn window(left_column: u64, columns: u32) -> Window {
        Window {
            top_row: 0,
            left_column,
            rows: 1,
            columns,
        }
    }

    fn pieces(placement: &Placement) -> Vec<(&str, u64, u64)> {
        placement
            .pieces
            .iter()
            .map(|piece| (piece.text.as_str(), piece.column, piece.cells))
            .collect()
    }

    /// KR-REQ-08.40: each cluster of a run is placed at its own canonical column, whatever its
    /// width, so a destination that measures one of them differently moves nothing after it.
    #[test]
    fn a_run_of_mixed_widths_places_each_cluster_at_its_own_column() {
        let placement = place(&run_of(3, 5, "a\u{4e2d}b\u{301}c"), window(0, 20));
        assert_eq!(
            pieces(&placement),
            vec![
                ("a", 3, 1),
                ("\u{4e2d}", 4, 2),
                ("b\u{301}", 6, 1),
                ("c", 7, 1)
            ]
        );
        assert!(!placement.clipped);
        assert!(!placement.run_replaced);
        assert_eq!(placement.clusters_replaced, 0);
        assert_eq!(placement.cells_clipped, 0);
    }

    /// KR-REQ-04.04: a run whose text the pinned model measures at another width than its cells is
    /// replaced by blank cells, counted, rather than drawn somewhere else.
    #[test]
    fn a_run_whose_text_disagrees_with_its_cells_is_blank_and_counted() {
        let placement = place(&run_of(2, 5, "abc"), window(0, 20));
        assert_eq!(pieces(&placement), vec![("     ", 2, 5)]);
        assert!(placement.run_replaced);
    }

    /// KR-REQ-04.04: a mark with no base in its run occupies no cell and becomes no piece, and it
    /// is counted.
    #[test]
    fn a_cluster_of_no_cells_is_counted_and_produces_no_piece() {
        let placement = place(&run_of(0, 2, "\u{301}xy"), window(0, 20));
        assert_eq!(pieces(&placement), vec![("x", 0, 1), ("y", 1, 1)]);
        assert_eq!(placement.clusters_replaced, 1);
        assert!(!placement.run_replaced);
    }

    /// KR-REQ-04.04: a wide cluster the window's edge cuts becomes a blank cell for each of its
    /// cells inside the window, at either edge, and the cells outside are counted.
    #[test]
    fn a_wide_cluster_cut_by_the_windows_edge_is_blank_inside_it() {
        let left = place(&run_of(0, 4, "\u{4e2d}\u{4e2d}"), window(1, 3));
        assert_eq!(pieces(&left), vec![(" ", 1, 1), ("\u{4e2d}", 2, 2)]);
        assert_eq!(left.clusters_replaced, 1);
        assert_eq!(left.cells_clipped, 1);
        assert!(left.clipped);

        let right = place(&run_of(1, 3, "a\u{4e2d}"), window(0, 3));
        assert_eq!(pieces(&right), vec![("a", 1, 1), (" ", 2, 1)]);
        assert_eq!(right.clusters_replaced, 1);
        assert_eq!(right.cells_clipped, 1);
    }

    /// KR-REQ-04.04: a run wholly outside the window is clipped and nothing else: its text is not
    /// measured, so a disagreement there is not counted as a replacement.
    #[test]
    fn a_run_outside_the_window_is_clipped_and_not_measured() {
        let placement = place(&run_of(12, 4, "far away"), window(0, 10));
        assert!(placement.pieces.is_empty());
        assert!(placement.clipped);
        assert_eq!(placement.cells_clipped, 4);
        assert!(!placement.run_replaced);
    }

    /// The text a destination is given has no control character in it, filtered by scalar so that
    /// a multi-byte scalar is never cut.
    #[test]
    fn drawable_text_keeps_every_scalar_but_the_controls() {
        let drawn: String = drawable("a\u{7}\u{e9}\u{9b}b\u{1b}c").collect();
        assert_eq!(drawn, "a\u{e9}bc");
    }

    #[test]
    fn a_cluster_keeps_its_combining_marks() {
        let pieces = clusters("a\u{301}b");
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0].text, "a\u{301}");
        assert_eq!(pieces[0].cells, 1);
        assert_eq!(pieces[1].text, "b");
    }

    /// KR-REQ-08.40: a mark with no base in this run is its own piece, of no cells.
    #[test]
    fn a_mark_with_no_base_of_its_own_is_a_cluster_of_no_cells() {
        let pieces = clusters("\u{301}ab");
        assert_eq!(pieces.len(), 3, "the mark is its own piece: {pieces:?}");
        assert_eq!(pieces[0].text, "\u{301}");
        assert_eq!(
            pieces[0].cells, 0,
            "a mark belongs to a cell this run does not carry, so it occupies none of them"
        );
        assert_eq!(pieces[1].text, "a");
        assert_eq!(pieces[2].text, "b");
    }

    #[test]
    fn a_wide_cluster_is_two_cells() {
        let pieces = clusters("\u{1f600}x");
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0].cells, 2);
        assert_eq!(pieces[1].cells, 1);
    }

    #[test]
    fn a_joined_sequence_is_measured_per_scalar() {
        // A multi-codepoint emoji: two wide scalars glued by a zero-width joiner. The pinned model
        // measures per scalar, so it is two cells and two cells, and the joiner belongs to the
        // scalar before it. Any other split would let a cluster be cut in half at a margin.
        let text = "\u{1f468}\u{200d}\u{1f4bb}";
        let pieces = clusters(text);
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0].text, "\u{1f468}\u{200d}");
        assert_eq!(pieces[0].cells, 2);
        assert_eq!(pieces[1].cells, 2);
        let total: u64 = pieces.iter().map(|piece| piece.cells).sum();
        assert_eq!(total, cells_for(text) as u64);
    }

    #[test]
    fn the_colour_parameters_are_the_ones_the_profile_writes() {
        assert_eq!(
            colour_parameter(CellColour::Indexed(1), 30, 90, 38).as_deref(),
            Some("31")
        );
        assert_eq!(
            colour_parameter(CellColour::Indexed(9), 30, 90, 38).as_deref(),
            Some("91")
        );
        assert_eq!(
            colour_parameter(CellColour::Indexed(200), 30, 90, 38).as_deref(),
            Some("38:5:200")
        );
        assert_eq!(colour_parameter(CellColour::Default, 30, 90, 38), None);
    }
}

/// How a destination measures what it is asked to draw.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Width {
    /// The profile's pinned model, which is the one the session measures with.
    Pinned,
    /// A destination that joins across a zero-width joiner and draws the whole sequence as one
    /// double-width glyph.
    ///
    /// Real terminals do this and the pinned model does not: the session says a joined emoji
    /// occupies four cells and this destination advances two. That disagreement is the whole
    /// reason the renderer places every cluster at an absolute address, so the corpus is checked
    /// against a destination that actually disagrees rather than against the renderer's own
    /// measurement of its own output.
    Joining,
    /// A destination that draws every non-ASCII glyph one cell wider than the pinned model says.
    ///
    /// This is the East Asian Ambiguous disagreement, which a terminal takes a side on by
    /// configuration: the pinned model gives `α` one cell and a terminal set up for CJK widths
    /// gives it two. Nothing a renderer can ask settles it, so what it owes is a bound on the
    /// damage: the glyph itself may be drawn over, and nothing after it may move.
    Widening,
}

/// A model of the terminal a frame is drawn into.
///
/// It is deliberately not a model of a *correct* terminal. It measures glyphs its own way, it can
/// start in origin mode inside a scroll region with left and right margins and insert mode set,
/// and it records anything that would have moved a cell the renderer did not address: an overflow
/// past the last column, a scroll, a wrap left pending. Comparing its grid with the canonical rows
/// is the continuous cursor and wrap comparison the projection owes, made against the bytes a
/// frame actually writes rather than against what it meant by them.
#[cfg(test)]
#[derive(Debug)]
struct Destination {
    cells: Vec<Vec<String>>,
    columns: usize,
    line: usize,
    column: usize,
    autowrap: bool,
    cursor_visible: bool,
    overflowed: bool,
    scrolled: bool,
    /// This destination's own width behaviour.
    width: Width,
    /// Whether an address is measured from the region's corner.
    origin: bool,
    /// The scroll region, as inclusive line numbers.
    region: (usize, usize),
    /// The left and right margins, once mode 69 has allowed them.
    horizontal: Option<(usize, usize)>,
    /// Whether mode 69 is on, without which a margin cannot be set.
    margins_allowed: bool,
    /// Whether drawing a cell pushes its neighbours along the row.
    insert: bool,
    /// Whether a wrap is pending: the last column holds a cell and the next one would wrap.
    pending: bool,
    /// The character set designated as G0, as the byte that designated it.
    g0: char,
    /// The character set designated as G1.
    g1: char,
    /// Whether G1 is the set in use.
    shifted: bool,
    /// Whether a hyperlink is open, so that a cell drawn now belongs to it.
    link_open: bool,
    /// How many cells were drawn inside an open hyperlink.
    linked: usize,
}

#[cfg(test)]
impl Destination {
    fn new(rows: usize, columns: usize) -> Self {
        Self {
            cells: vec![vec![" ".to_owned(); columns]; rows],
            columns,
            line: 0,
            column: 0,
            autowrap: true,
            cursor_visible: true,
            overflowed: false,
            scrolled: false,
            width: Width::Pinned,
            origin: false,
            region: (0, rows.saturating_sub(1)),
            horizontal: None,
            margins_allowed: false,
            insert: false,
            pending: false,
            g0: 'B',
            g1: 'B',
            shifted: false,
            link_open: false,
            linked: 0,
        }
    }

    /// A destination in every state a previous direct presentation could have left it in.
    ///
    /// Origin mode inside a scroll region, left and right margins in force, insert mode on, and a
    /// width model of its own. A frame that draws the canonical cells into this one draws them
    /// into any terminal.
    fn hostile(rows: usize, columns: usize) -> Self {
        let mut destination = Self::new(rows, columns);
        destination.width = Width::Joining;
        destination.margins_allowed = true;
        destination.region = (1, rows.saturating_sub(1).max(1));
        destination.horizontal = Some((1, columns.saturating_sub(1).max(1)));
        destination.origin = true;
        destination.insert = true;
        destination
    }

    fn feed(&mut self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes).into_owned();
        let mut chars = text.chars().peekable();
        let mut pending = String::new();
        while let Some(scalar) = chars.next() {
            match scalar {
                '\u{1b}' => {
                    self.print(&core::mem::take(&mut pending));
                    match chars.next() {
                        Some('[') => {
                            let mut body = String::new();
                            for next in chars.by_ref() {
                                body.push(next);
                                if next.is_ascii_alphabetic() || next == '@' || next == '`' {
                                    break;
                                }
                            }
                            self.csi(&body);
                        }
                        Some(']') => {
                            // A string, consumed to its terminator. Nothing a colour or a title
                            // command does can move a cell; a link command decides which cells
                            // belong to a link.
                            let mut previous = '\0';
                            let mut string = String::new();
                            for next in chars.by_ref() {
                                if next == '\u{7}' || (previous == '\u{1b}' && next == '\\') {
                                    break;
                                }
                                string.push(next);
                                previous = next;
                            }
                            if let Some(link) = string.strip_prefix("8;") {
                                // `params;target`, and an empty target closes the link.
                                let target = link.split_once(';').map_or("", |(_, target)| target);
                                self.link_open = !target.trim_end_matches('\u{1b}').is_empty();
                            }
                        }
                        Some('D') | Some('E') | Some('M') => self.scrolled = true,
                        Some('(') => {
                            self.g0 = chars.next().unwrap_or('B');
                        }
                        Some(')') => {
                            self.g1 = chars.next().unwrap_or('B');
                        }
                        _ => {}
                    }
                }
                '\u{0e}' => {
                    self.print(&core::mem::take(&mut pending));
                    self.shifted = true;
                }
                '\u{0f}' => {
                    self.print(&core::mem::take(&mut pending));
                    self.shifted = false;
                }
                '\n' | '\u{b}' | '\u{c}' => {
                    self.print(&core::mem::take(&mut pending));
                    self.scrolled = true;
                }
                '\r' => {
                    self.print(&core::mem::take(&mut pending));
                    self.column = 0;
                    self.pending = false;
                }
                other => pending.push(other),
            }
        }
        self.print(&pending);
    }

    fn csi(&mut self, body: &str) {
        let Some(final_byte) = body.chars().last() else {
            return;
        };
        let parameters = &body[..body.len() - final_byte.len_utf8()];
        let field = |index: usize| -> Option<usize> {
            parameters
                .split(';')
                .nth(index)
                .and_then(|field| field.parse::<usize>().ok())
        };
        match final_byte {
            'H' => {
                let line = field(0).unwrap_or(1).saturating_sub(1);
                let column = field(1).unwrap_or(1).saturating_sub(1);
                self.address(line, column);
            }
            'J' => {
                for row in &mut self.cells {
                    for cell in row.iter_mut() {
                        *cell = " ".to_owned();
                    }
                }
                self.pending = false;
            }
            'K' => {
                if let Some(row) = self.cells.get_mut(self.line) {
                    for cell in row.iter_mut().skip(self.column) {
                        *cell = " ".to_owned();
                    }
                }
                self.pending = false;
            }
            'r' => {
                // The scroll region, which also homes the cursor.
                let rows = self.cells.len();
                let top = field(0).unwrap_or(1).saturating_sub(1);
                let bottom = field(1).unwrap_or(rows).saturating_sub(1);
                self.region = (top, bottom.min(rows.saturating_sub(1)));
                self.address(0, 0);
            }
            's' if self.margins_allowed => {
                let left = field(0).unwrap_or(1).saturating_sub(1);
                let right = field(1).unwrap_or(self.columns).saturating_sub(1);
                self.horizontal = Some((left, right.min(self.columns.saturating_sub(1))));
            }
            'h' | 'l' => {
                let enabled = final_byte == 'h';
                match parameters.strip_prefix('?') {
                    Some(mode) => match mode {
                        "6" => {
                            self.origin = enabled;
                            // Changing origin mode homes the cursor, which is why a frame that
                            // installs it does so before it places the cursor and not after.
                            self.address(0, 0);
                        }
                        "7" => self.autowrap = enabled,
                        "25" => self.cursor_visible = enabled,
                        "69" => {
                            self.margins_allowed = enabled;
                            if !enabled {
                                self.horizontal = None;
                            }
                        }
                        _ => {}
                    },
                    None => {
                        if parameters == "4" {
                            self.insert = enabled;
                        }
                    }
                }
            }
            'S' | 'T' | 'L' | 'M' => self.scrolled = true,
            _ => {}
        }
    }

    /// Where an address lands, which depends on the coordinate system this destination is in.
    fn address(&mut self, line: usize, column: usize) {
        let (left, right) = self
            .horizontal
            .unwrap_or((0, self.columns.saturating_sub(1)));
        if self.origin {
            self.line = (self.region.0 + line).min(self.region.1);
            self.column = (left + column).min(right);
        } else {
            self.line = line.min(self.cells.len().saturating_sub(1));
            self.column = column.min(self.columns.saturating_sub(1));
        }
        self.pending = false;
    }

    /// This destination's own segmentation of a string, and its own width for each piece.
    fn segment(&self, text: &str) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = Vec::new();
        for cluster in clusters(text) {
            let mut width = usize::try_from(cluster.cells).unwrap_or(0);
            if self.width == Width::Widening && !cluster.text.is_ascii() && width > 0 {
                width += 1;
            }
            if self.width == Width::Joining
                && let Some(last) = out.last_mut()
                && last.0.ends_with('\u{200d}')
            {
                // Joined to what came before it, and drawn in the cells that piece already has.
                // This is where this destination and the session disagree.
                last.0.push_str(cluster.text);
                continue;
            }
            out.push((cluster.text.to_owned(), width));
        }
        out
    }

    /// What this destination actually draws for a character, through the set it is in.
    ///
    /// A terminal in the DEC graphics set draws a line where the byte says `q`. That is the whole
    /// reason a projected frame establishes the plain set before it draws: the canonical cell
    /// already *is* the line, carried as the character it is.
    fn glyph(&self, cluster: &str) -> String {
        let set = if self.shifted { self.g1 } else { self.g0 };
        if set != '0' {
            return cluster.to_owned();
        }
        cluster
            .chars()
            .map(|scalar| match scalar {
                'j' => '\u{2518}',
                'k' => '\u{2510}',
                'l' => '\u{250c}',
                'm' => '\u{2514}',
                'n' => '\u{253c}',
                'q' => '\u{2500}',
                't' => '\u{251c}',
                'u' => '\u{2524}',
                'v' => '\u{2534}',
                'w' => '\u{252c}',
                'x' => '\u{2502}',
                other => other,
            })
            .collect()
    }

    fn print(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        for (cluster, width) in self.segment(text) {
            let cluster = self.glyph(&cluster);
            if self.pending {
                // A cell was already written into the last column and this one wraps.
                self.overflowed = true;
                if self.autowrap {
                    self.scrolled = true;
                }
                return;
            }
            if self.column + width > self.columns {
                // Autowrap would move this to the next line and could scroll the screen. With it
                // off the destination discards the cell, which is still a cell the renderer had no
                // business writing here.
                self.overflowed = true;
                if self.autowrap {
                    self.scrolled = true;
                }
                return;
            }
            let columns = self.columns;
            let insert = self.insert;
            if let Some(row) = self.cells.get_mut(self.line) {
                if insert {
                    // Insert mode: the cells beside this one are pushed along the row, which is
                    // the damage a frame that did not clear it would do to every row it drew.
                    for _ in 0..width {
                        row.insert(self.column, String::new());
                    }
                    row.truncate(columns);
                }
                if let Some(cell) = row.get_mut(self.column) {
                    *cell = cluster;
                }
                if self.link_open {
                    self.linked += 1;
                }
                for offset in 1..width {
                    if let Some(cell) = row.get_mut(self.column + offset) {
                        *cell = String::new();
                    }
                }
            }
            self.column += width;
            if self.column >= self.columns && self.autowrap {
                self.column = self.columns.saturating_sub(1);
                self.pending = true;
            }
        }
    }
}

#[cfg(test)]
mod fixtures {
    use super::*;
    use kr_protocol::projection::{
        CellRendition, CellRun, CharsetState, MarginState, PaletteProvenance, PaletteState,
        ProjectedBuffer, ProjectedCursor, ProjectedKeyboard, ProjectedRow, ProjectedTitle,
        ProjectedViewport, Rgb,
    };
    use kr_protocol::scalars::{Nullable, U64};
    use std::collections::BTreeMap;

    fn plain_palette() -> PaletteState {
        let grey = Rgb {
            red: 0x80,
            green: 0x80,
            blue: 0x80,
        };
        PaletteState {
            source: PaletteProvenance::ProfileDefault,
            foreground: grey,
            background: grey,
            cursor: grey,
            pointer_foreground: grey,
            pointer_background: grey,
            selection_background: grey,
            selection_foreground: grey,
            overrides: Vec::new(),
        }
    }

    fn screen_of(case: &serde_json::Value) -> (Screen, Window) {
        let window = &case["window"];
        let top_row = window["top_row"].as_u64().expect("a top row");
        let viewport = ProjectedViewport {
            top_row: U64::new(top_row),
            // A fixture window is on the live screen unless it says otherwise, which is what a
            // window that names no separate screen origin means.
            screen_top_row: U64::new(
                window
                    .get("screen_top_row")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(top_row),
            ),
            rows: U64::new(window["rows"].as_u64().expect("rows")),
            left_column: U64::new(window["left_column"].as_u64().expect("a left column")),
            columns: U64::new(window["columns"].as_u64().expect("columns")),
        };
        let cursor = &case["cursor"];
        let mut rows = BTreeMap::new();
        for row in case["rows"].as_array().expect("rows") {
            let id = row["row"].as_u64().expect("a row identifier");
            let runs: Vec<CellRun> = row["runs"]
                .as_array()
                .expect("runs")
                .iter()
                .map(|run| CellRun {
                    column: U64::new(run["column"].as_u64().expect("a column")),
                    cells: U64::new(run["cells"].as_u64().expect("cells")),
                    text: run["text"].as_str().expect("text").to_owned(),
                    rendition: CellRendition::PLAIN,
                    hyperlink: Nullable::null(),
                })
                .collect();
            rows.insert(
                (ProjectedBuffer::Primary, id),
                ProjectedRow {
                    row: U64::new(id),
                    soft_wrapped: row["soft_wrapped"].as_bool().unwrap_or_default(),
                    truncated: false,
                    runs,
                },
            );
        }
        let screen = Screen {
            generation: 1,
            cursor_at: 0,
            window_revision: 0,
            active_buffer: ProjectedBuffer::Primary,
            dimensions: kr_protocol::session::Dimensions::new(
                window["columns"].as_u64().expect("columns"),
                window["rows"].as_u64().expect("rows"),
            ),
            viewport,
            cursor: ProjectedCursor {
                column: U64::new(cursor["column"].as_u64().expect("a column")),
                row: U64::new(cursor["row"].as_u64().expect("a row")),
                visible: cursor["visible"].as_bool().unwrap_or(true),
                style: U64::new(cursor["style"].as_u64().unwrap_or(1)),
                pending_wrap: cursor["pending_wrap"].as_bool().unwrap_or_default(),
            },
            saved_cursors: Vec::new(),
            margins: MarginState {
                top: U64::ZERO,
                bottom: U64::new(window["rows"].as_u64().expect("rows").saturating_sub(1)),
                left: U64::ZERO,
                right: U64::new(
                    window["columns"]
                        .as_u64()
                        .expect("columns")
                        .saturating_sub(1),
                ),
            },
            rendition: CellRendition::PLAIN,
            tab_stops: Vec::new(),
            charsets: CharsetState {
                g0: "Ascii".to_owned(),
                g1: "Ascii".to_owned(),
                shift_out: false,
            },
            modes: BTreeMap::new(),
            keypad_application: false,
            keyboard: ProjectedKeyboard {
                modify_other_keys: U64::ZERO,
                primary: kr_protocol::projection::KittyKeyboardState {
                    flags: Nullable::null(),
                    stack: Vec::new(),
                },
                alternate: kr_protocol::projection::KittyKeyboardState {
                    flags: Nullable::null(),
                    stack: Vec::new(),
                },
            },
            title: ProjectedTitle::default(),
            title_stack: Vec::new(),
            hyperlink: None,
            palette: plain_palette(),
            rows,
            hyperlinks: BTreeMap::new(),
            oldest_retained_row: 0,
            evicted: false,
            degraded: false,
        };
        let window = Window::of(&screen);
        (screen, window)
    }

    /// Puts on the destination whatever a case says was there before the frame.
    fn preload(destination: &mut Destination, case: &serde_json::Value) {
        if let Some(preload) = case.get("preload").and_then(serde_json::Value::as_array) {
            for (index, line) in preload.iter().enumerate() {
                destination.line = index;
                destination.column = 0;
                destination.print(line.as_str().expect("a preloaded line"));
            }
            destination.line = 0;
            destination.column = 0;
            // Whatever the preload did is not what this frame is being judged on.
            destination.overflowed = false;
            destination.scrolled = false;
            destination.pending = false;
        }
    }

    /// KR-REQ-08.40 and KR-ACC-023: the renderer's corpus, checked against a destination.
    ///
    /// Every case is drawn twice. Once as an installed snapshot into a terminal that measures
    /// glyphs the way the session does, and once as a *delta* into a terminal that disagrees about
    /// width and starts in origin mode, inside a scroll region, inside left and right margins and
    /// in insert mode. The second pass is where the promises are worth something: an update clears
    /// no screen, so every blank cell has to come from the row erasure, and every cell has to land
    /// on its canonical column although the destination advances its own cursor differently.
    #[test]
    fn the_projected_renderer_matches_its_fixtures() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("fixtures")
            .join("terminal")
            .join("projection.json");
        let text = std::fs::read_to_string(&path).expect("the projection fixtures");
        let document: serde_json::Value = serde_json::from_str(&text).expect("the fixtures parse");
        let cases = document["cases"].as_array().expect("cases");
        assert!(!cases.is_empty(), "the corpus is not empty");
        for case in cases {
            let id = case["id"].as_str().expect("an identifier");
            let (screen, window) = screen_of(case);
            let lines = usize::try_from(window.rows).expect("rows");
            let columns = usize::try_from(window.columns).expect("columns");
            let visible = screen.visible_rows();
            let passes = [
                (
                    "installed",
                    install(&screen, window, Keyboard::EVERYTHING),
                    Destination::new(lines, columns),
                ),
                (
                    "updated on a terminal that disagrees",
                    update(&screen, window, &visible, true, Keyboard::EVERYTHING),
                    Destination::hostile(lines, columns),
                ),
            ];
            for (pass, painted, mut destination) in passes {
                preload(&mut destination, case);
                destination.feed(&painted.bytes);

                assert!(
                    !destination.overflowed,
                    "{id} ({pass}): no cell was written past the last column"
                );
                assert!(
                    !destination.scrolled,
                    "{id} ({pass}): nothing the renderer wrote could scroll the destination"
                );
                assert!(
                    destination.autowrap,
                    "{id} ({pass}): the session's own autowrap was put back"
                );
                assert!(
                    !destination.pending,
                    "{id} ({pass}): and no wrap was left pending on it"
                );

                let expected = case["lines"].as_array().expect("lines");
                for (index, line) in expected.iter().enumerate() {
                    let wanted: Vec<String> = line
                        .as_array()
                        .expect("cells")
                        .iter()
                        .map(|cell| cell.as_str().expect("a cell").to_owned())
                        .collect();
                    assert_eq!(
                        destination.cells[index], wanted,
                        "{id} ({pass}): line {index} holds the canonical cells the window shows"
                    );
                }

                if let Some(cell) = case.get("cursor_cell") {
                    let wanted = cell.as_array().expect("a cursor cell");
                    assert_eq!(
                        (destination.line, destination.column),
                        (
                            usize::try_from(wanted[0].as_u64().expect("a line")).expect("a line"),
                            usize::try_from(wanted[1].as_u64().expect("a column"))
                                .expect("a column")
                        ),
                        "{id} ({pass}): the cursor was placed explicitly"
                    );
                    assert!(
                        destination.cursor_visible,
                        "{id} ({pass}): the cursor is shown"
                    );
                }
                if case
                    .get("cursor_hidden")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true)
                {
                    assert!(
                        !destination.cursor_visible,
                        "{id} ({pass}): a cursor outside the window is hidden rather than misplaced"
                    );
                }

                let expect = &case["expect"];
                let comparison = painted.comparison;
                assert_eq!(
                    comparison.runs_replaced as u64,
                    expect["runs_replaced"].as_u64().expect("runs_replaced"),
                    "{id} ({pass}): runs replaced"
                );
                assert_eq!(
                    comparison.clusters_replaced as u64,
                    expect["clusters_replaced"]
                        .as_u64()
                        .expect("clusters_replaced"),
                    "{id} ({pass}): clusters replaced"
                );
                assert_eq!(
                    comparison.cells_clipped,
                    expect["cells_clipped"].as_u64().expect("cells_clipped"),
                    "{id} ({pass}): cells clipped"
                );
                assert_eq!(
                    comparison.soft_wraps as u64,
                    expect["soft_wraps"].as_u64().expect("soft_wraps"),
                    "{id} ({pass}): soft wraps reported"
                );
                assert_eq!(
                    comparison.pending_wrap,
                    expect["pending_wrap"].as_bool().expect("pending_wrap"),
                    "{id} ({pass}): the pending wrap"
                );
                assert_eq!(
                    comparison.cursor_outside,
                    expect["cursor_outside"].as_bool().expect("cursor_outside"),
                    "{id} ({pass}): the cursor's window"
                );
            }
        }
    }

    /// Screens whose runs reach every branch of a run's placement: clusters the window's edges cut
    /// on both sides, whole clusters before its left edge in a run that reaches into it, a run whose
    /// text disagrees with its cells, a mark with no base of its own, runs of no cells inside the
    /// window, control characters inside a run's text, and a styled run inside a link.
    fn placement_screens() -> Vec<(&'static str, Screen, Window)> {
        let edges = serde_json::json!({
            "window": {"top_row": 0, "left_column": 2, "rows": 3, "columns": 8},
            "rows": [
                {"row": 0, "soft_wrapped": false, "runs": [
                    {"column": 0, "cells": 1, "text": "a"},
                    {"column": 1, "cells": 6, "text": "\u{4e2d}bc\u{6587}"},
                    {"column": 7, "cells": 5, "text": "de\u{4e2d}f"}]},
                {"row": 1, "soft_wrapped": true, "runs": [
                    {"column": 2, "cells": 5, "text": "abc"},
                    {"column": 7, "cells": 2, "text": "\u{301}xy"}]},
                {"row": 2, "soft_wrapped": false, "runs": [
                    {"column": 0, "cells": 12, "text": "outside the window"}]}
            ],
            "cursor": {"column": 4, "row": 1, "visible": true, "style": 2, "pending_wrap": false}
        });
        let styled = serde_json::json!({
            "window": {"top_row": 5, "left_column": 0, "rows": 3, "columns": 12},
            "rows": [
                {"row": 5, "soft_wrapped": false, "runs": [
                    {"column": 0, "cells": 4, "text": "a\u{7}b\u{9b}cd"},
                    {"column": 4, "cells": 5, "text": "e\u{301}f\u{1f600}g"},
                    {"column": 9, "cells": 3, "text": "hij"}]},
                {"row": 6, "soft_wrapped": false, "runs": [
                    {"column": 1, "cells": 4, "text": "link"},
                    {"column": 6, "cells": 4, "text": "\u{1f468}\u{200d}\u{1f4bb}"}]},
                {"row": 7, "soft_wrapped": false, "runs": [
                    {"column": 0, "cells": 0, "text": "x\u{7}y\u{9b}z\u{1b}w"}]}
            ],
            "cursor": {"column": 11, "row": 1, "visible": false, "style": 5,
                       "pending_wrap": true}
        });
        let overlap = serde_json::json!({
            "window": {"top_row": 0, "left_column": 3, "rows": 2, "columns": 6},
            "rows": [
                {"row": 0, "soft_wrapped": false, "runs": [
                    {"column": 0, "cells": 5, "text": "abcde"},
                    {"column": 6, "cells": 0, "text": "\u{301}"}]},
                {"row": 1, "soft_wrapped": false, "runs": [
                    {"column": 3, "cells": 2, "text": "xy"},
                    {"column": 5, "cells": 0, "text": "\u{301}\u{302}"}]}
            ],
            "cursor": {"column": 3, "row": 0, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (edges_screen, edges_window) = screen_of(&edges);
        let (overlap_screen, overlap_window) = screen_of(&overlap);
        let (mut styled_screen, styled_window) = screen_of(&styled);
        if let Some(row) = styled_screen.rows.get_mut(&(ProjectedBuffer::Primary, 5)) {
            row.runs[1].rendition = CellRendition {
                foreground: CellColour::Indexed(9),
                background: CellColour::Direct(Rgb {
                    red: 0x10,
                    green: 0x20,
                    blue: 0x30,
                }),
                underline_colour: CellColour::Indexed(200),
                underline: CellUnderline::Curly,
                blink: CellBlink::Slow,
                vertical_align: CellVerticalAlign::Superscript,
                bold: true,
                faint: false,
                italic: true,
                reverse: true,
                invisible: false,
                strikethrough: true,
                overline: true,
            };
        }
        if let Some(row) = styled_screen.rows.get_mut(&(ProjectedBuffer::Primary, 6)) {
            row.runs[0].hyperlink = Nullable::some(link_to("https://example.com/a", ""));
            row.runs[1].hyperlink = Nullable::some(link_to("https://example.com/a", ""));
        }
        // Control characters inside a run whose cells are what the pinned model measures, so the
        // run is placed rather than replaced: each control is a cluster of no cells of its own.
        if let Some(row) = styled_screen.rows.get_mut(&(ProjectedBuffer::Primary, 7)) {
            let measured = cells_for(&row.runs[0].text) as u64;
            row.runs[0].cells = U64::new(measured);
        }
        vec![
            ("edges", edges_screen, edges_window),
            ("styled", styled_screen, styled_window),
            ("overlap", overlap_screen, overlap_window),
        ]
    }

    /// Every frame the painter writes, byte for byte.
    ///
    /// Each corpus case and each placement screen is painted as an installed snapshot and as an
    /// update, with every keyboard and with and without its state, and each frame is held to the
    /// SHA-256 of the bytes it has always written. A frame is what the CLI's terminal receives, so
    /// a change to how a run is placed, a control is filtered or a piece is addressed that alters a
    /// single byte fails here rather than on somebody's screen.
    #[test]
    fn every_frame_is_the_bytes_the_painter_writes() {
        use sha2::{Digest as _, Sha256};

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("fixtures")
            .join("terminal")
            .join("projection.json");
        let text = std::fs::read_to_string(&path).expect("the projection fixtures");
        let document: serde_json::Value = serde_json::from_str(&text).expect("the fixtures parse");
        let mut screens: Vec<(String, Screen, Window)> = document["cases"]
            .as_array()
            .expect("cases")
            .iter()
            .map(|case| {
                let (screen, window) = screen_of(case);
                (
                    case["id"].as_str().expect("an identifier").to_owned(),
                    screen,
                    window,
                )
            })
            .collect();
        screens.extend(
            placement_screens()
                .into_iter()
                .map(|(name, screen, window)| (name.to_owned(), screen, window)),
        );
        let mut frames: Vec<String> = Vec::new();
        for (name, screen, window) in &screens {
            let visible = screen.visible_rows();
            let painted = [
                ("install", install(screen, *window, Keyboard::EVERYTHING)),
                (
                    "install-nothing",
                    install(screen, *window, Keyboard::NOTHING),
                ),
                (
                    "update",
                    update(screen, *window, &visible, true, Keyboard::EVERYTHING),
                ),
                (
                    "update-rows",
                    update(screen, *window, &visible, false, Keyboard::NOTHING),
                ),
            ];
            for (pass, frame) in painted {
                let digest = Sha256::digest(&frame.bytes);
                let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                frames.push(format!("{name} {pass} {hex}"));
            }
        }
        let expected: Vec<String> = FRAMES.iter().map(|line| (*line).to_owned()).collect();
        assert_eq!(
            frames,
            expected,
            "the painter's frames, one line each:\n{}",
            frames.join("\n")
        );

        // The placement screen reaches every branch it is there for: two runs whose text
        // disagrees with their cells, a cluster cut at each edge of the window and a mark with no
        // base, and cells on both sides of the window.
        let (_, edges, window) = placement_screens()
            .into_iter()
            .find(|(name, _, _)| *name == "edges")
            .expect("the placement screen");
        let comparison = install(&edges, window, Keyboard::EVERYTHING).comparison;
        assert_eq!(comparison.runs_replaced, 2, "runs replaced");
        assert_eq!(comparison.clusters_replaced, 3, "clusters replaced");
        assert_eq!(comparison.cells_clipped, 8, "cells clipped");

        // Whole clusters left of the window are neither drawn nor counted, and a run of no cells
        // inside it is counted and produces nothing.
        let (_, overlap, window) = placement_screens()
            .into_iter()
            .find(|(name, _, _)| *name == "overlap")
            .expect("the placement screen");
        let comparison = install(&overlap, window, Keyboard::EVERYTHING).comparison;
        assert_eq!(comparison.runs_replaced, 0, "runs replaced");
        assert_eq!(comparison.clusters_replaced, 2, "clusters replaced");
        assert_eq!(comparison.cells_clipped, 3, "cells clipped");

        // And the control characters inside a placed run never reach the destination: no bell,
        // and no C1 control sequence introducer, which UTF-8 carries as two bytes.
        let (_, styled, window) = placement_screens()
            .into_iter()
            .find(|(name, _, _)| *name == "styled")
            .expect("the placement screen");
        let bytes = install(&styled, window, Keyboard::EVERYTHING).bytes;
        assert!(!bytes.contains(&0x07), "no bell reaches the destination");
        assert!(
            !bytes.windows(2).any(|pair| pair == [0xc2, 0x9b]),
            "no C1 control reaches the destination"
        );
    }

    /// The SHA-256 of each frame [`every_frame_is_the_bytes_the_painter_writes`] paints.
    const FRAMES: &[&str] = &[
        "emoji_then_ascii install 430e86851b7433589c990c65f2a6b0b5218434ee940e3710c8016c08a1902e6b",
        "emoji_then_ascii install-nothing 470ee9e8d7912448149949039d531ab68c3fb6c6643c0759cbd03cffc2d6edc7",
        "emoji_then_ascii update e5af3bd2e25ae9a50b0729b22d6eb5376e8641add8e7e809ae101a74f21be6b5",
        "emoji_then_ascii update-rows 4c2eaab36bac776e68987ba5bd12d7f784dd153caf901ce10fa84202eea13a5e",
        "right_margin_splits_a_wide_cluster install ae1bc707229fa7922bc75e30849565993ef7c40e2d22e5d5c6232496d056f8ff",
        "right_margin_splits_a_wide_cluster install-nothing 16598f9c681e2d091b0651b3ddc880c0c09e530d25791fe55b58c490ac6febc4",
        "right_margin_splits_a_wide_cluster update 6c339326a29cabdd78a729dbd134a9fbfbc64f09bf6c54c88a7fc93c5cdffdc3",
        "right_margin_splits_a_wide_cluster update-rows 97f20ca96e1d27db9e5c3b8499a49d9964a7b50ed2c7aca0d2d9a4060d4742bd",
        "left_margin_splits_a_wide_cluster install 74a455a0f4106fc13d60ac5c8309a35a7eb04d1de8136f91e7420058246272ab",
        "left_margin_splits_a_wide_cluster install-nothing b11303fe023fe020648a05bc5996cb30f20340e9191b1cd8db11b33ef5465214",
        "left_margin_splits_a_wide_cluster update 8ca7fdcba3def72fb3d58c5811dca2d057a021d259d6779342d5c42107e8e998",
        "left_margin_splits_a_wide_cluster update-rows 1dab4a2c76372c1cc4ad26f2867b80ad356c317d1b4711b9d0599d8968541d7c",
        "the_last_column_and_a_delayed_wrap install 1135aa14bf59f295c17b5ad29278268e66934029fd581947f66e0e51000e7d97",
        "the_last_column_and_a_delayed_wrap install-nothing 6e761deb9219c8042c532376ab1ff3f02c77f37a5b9132430417e5bd0d23a778",
        "the_last_column_and_a_delayed_wrap update 0109e866d22226ba0cc81e0a2f2a9ef743b89142ce02994f932d0a281480cd57",
        "the_last_column_and_a_delayed_wrap update-rows 1e226ef9133509ffd56f370084b4faba0cce29bb27c5b7fc51d51b731b79326c",
        "the_bottom_row_scrolls_without_scrolling_the_destination install 806684b365cc09d090d7addff56ed9bff77aa2c974317404aa49c9100c6b367f",
        "the_bottom_row_scrolls_without_scrolling_the_destination install-nothing 9b8939640107a9ac0504827032576ed1578115993b18bd26889108f4065528ad",
        "the_bottom_row_scrolls_without_scrolling_the_destination update 084f3d80a01e55ae290e3431be904b12e59c11a75414a0991761bbe2f3106049",
        "the_bottom_row_scrolls_without_scrolling_the_destination update-rows 4164370bad719d319ef5962116fef752be4b5c30cc4832193a903a840557ef9e",
        "a_width_disagreement_is_rejected install d7806c1113833f7f11035caba189f4dd9cd302ceae8db4eef274ec6b060ea17e",
        "a_width_disagreement_is_rejected install-nothing 165db5a98a855486935a01e9cf233a5db6c837a58aec74a74689a45d792c7011",
        "a_width_disagreement_is_rejected update 01f0d61ce1293ef8d037523af046d50ce6e5a1e643504a35ed180dde573037f7",
        "a_width_disagreement_is_rejected update-rows f48ccc7aceebe034335b11d70042768e1cfbdcd8d67417d0dea72e9ff84eeced",
        "a_cursor_outside_the_window_is_hidden install 157bd2c1f2ca9e54cca848fdc43b6b3ab29ca3d5f732f4eb2c0d14a0a6dde2a3",
        "a_cursor_outside_the_window_is_hidden install-nothing aaf12f0b58cbe684b54047f8320b471162e8950d7069e5d8bd5e9fc267761d64",
        "a_cursor_outside_the_window_is_hidden update 17c20a41ce5757a092385a3da195830f10c9c3e9cfb263bc0dd947273ec70e51",
        "a_cursor_outside_the_window_is_hidden update-rows 9367c1f0bf2804da3412f406f0b7306f44727a7c3c235c0aeb16e4be834bfa12",
        "a_row_clears_what_was_on_the_line install 4705ef54693825d71822daecac0e5e736e1f8a6490e9e80aa03917b2c472cf05",
        "a_row_clears_what_was_on_the_line install-nothing cf3dd1cf5ecbd51012b404a206b16b29eadb644be7ad4494bdd291e6b8f4890c",
        "a_row_clears_what_was_on_the_line update d957a8bcb1515acae3a8046833922fcf841bcc74fd9a6ea5b22683e4015f834e",
        "a_row_clears_what_was_on_the_line update-rows 1d73de7b64ed211e14df662588f39599cfc078317da31d5e6c8efcf8ce78d4cd",
        "edges install f41d39ede549e64c234a2f35c74ebf71d5390de80cbb31253603b098507a2d75",
        "edges install-nothing bd9a45af2e51121386063d912ac348c1bab4e3529ec9cf6c65dcc5e78a4e713a",
        "edges update 072bc7367d0827c250bdcb3152ee7432fdf234cc5f78978441964926f65d71a1",
        "edges update-rows 390960d486b1645e4f8d5861a761767803f003071b8df8531f71f385a2286bb5",
        "styled install b07663e8df849d5a7eb835717e84f334a6dd89e415805aa11564cb53c7ccff42",
        "styled install-nothing bf4e79508428c662b6e01cf7b061b5ef1fda99588b3c2668f189b20c103a2ee5",
        "styled update 5be6e59ec052d3eb05da26918b02b992e2e8381e55ebea65437013fcb384e78f",
        "styled update-rows 0663453f93c14c4aa1c8e8ae94d8a3ea4bfb5dc07bdd5130a1d3df643127d2b1",
        "overlap install 0e132bc368345c7b294462ebf815429f5be405e9ebe3ccdd09b97956c3753e8e",
        "overlap install-nothing 67e35ea0e399c73df37e8f792ed0b032197e65315f3ab0edc463f4a709ad31c9",
        "overlap update 0a88704335dd745de740ac2bb2c0196652ea761c28cb4cca252ef853252e5598",
        "overlap update-rows ee94a2da938ff933d8f75218fda897ad3417ed7ce85f10fef8a5cc1706ebf976",
    ];

    /// A screen with a scroll region of its own, and origin mode on.
    fn screen_with_a_region() -> (Screen, Window) {
        let case = serde_json::json!({
            "window": {"top_row": 0, "left_column": 0, "rows": 4, "columns": 8},
            "rows": [
                {"row": 0, "soft_wrapped": false, "runs": [
                    {"column": 0, "cells": 5, "text": "first"}]},
                {"row": 2, "soft_wrapped": false, "runs": [
                    {"column": 0, "cells": 5, "text": "third"}]}
            ],
            "cursor": {"column": 3, "row": 2, "visible": true, "style": 1,
                       "pending_wrap": false}
        });
        let (mut screen, window) = screen_of(&case);
        screen.margins = MarginState {
            top: U64::new(1),
            bottom: U64::new(2),
            left: U64::ZERO,
            right: U64::new(7),
        };
        screen
            .modes
            .insert((super::super::ProjectedModeSpelling::Dec, 6), true);
        (screen, window)
    }

    /// KR-REQ-08.40: a frame draws through the plain character set, whatever the session selected.
    ///
    /// A canonical cell is already the character the engine decided it was: an application that
    /// selected DEC graphics and printed `q` has a horizontal line in its grid, and the frame
    /// carries that line. A destination left in the graphics set would draw the frame's own ASCII
    /// through it and turn the text into box drawing.
    #[test]
    fn a_frame_draws_through_the_plain_character_set() {
        let case = serde_json::json!({
            "window": {"top_row": 0, "left_column": 0, "rows": 1, "columns": 6},
            "rows": [{"row": 0, "soft_wrapped": false, "runs": [
                {"column": 0, "cells": 6, "text": "qwerty"}
            ]}],
            "cursor": {"column": 0, "row": 0, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (mut screen, window) = screen_of(&case);
        // The session is in the graphics set, and stays in it: the application is the one writing
        // through it, and a direct presentation of this session would.
        screen.charsets = CharsetState {
            g0: "DecLineDrawing".to_owned(),
            g1: "Ascii".to_owned(),
            shift_out: false,
        };
        let painted = install(&screen, window, Keyboard::EVERYTHING);
        let mut destination = Destination::new(1, 6);
        // A destination a previous direct presentation left in the graphics set.
        destination.g0 = '0';
        destination.feed(&painted.bytes);
        assert_eq!(
            destination.cells[0],
            ["q", "w", "e", "r", "t", "y"],
            "the canonical characters are drawn as the characters they are"
        );
        assert_eq!(
            destination.g0, '0',
            "and the session's own designation is left in force for the application"
        );
    }

    /// KR-ACC-023: a window too short for the session says how much of it it cannot show.
    #[test]
    fn a_window_shorter_than_the_session_reports_the_rows_it_cannot_show() {
        let case = serde_json::json!({
            "window": {"top_row": 0, "left_column": 0, "rows": 4, "columns": 8},
            "rows": [{"row": 0, "soft_wrapped": false, "runs": [
                {"column": 0, "cells": 4, "text": "here"}
            ]}],
            "cursor": {"column": 0, "row": 0, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (mut screen, window) = screen_of(&case);
        // The session's screen is thirty rows and this attachment was anchored to four of them.
        screen.dimensions = kr_protocol::session::Dimensions::new(8, 30);
        let painted = install(&screen, window, Keyboard::EVERYTHING);
        assert_eq!(
            painted.comparison.rows_unreachable, 26,
            "the rows this window has no room for are counted"
        );
        assert!(
            !painted.comparison.complete(),
            "and a window that cannot show the session is not showing all of it"
        );
        let mut both = painted.comparison;
        both.absorb(painted.comparison);
        assert_eq!(
            both.rows_unreachable, 26,
            "two frames of the same window are not twice as many rows"
        );
    }

    /// KR-REQ-08.40 and KR-ACC-023: a mark with no base is counted rather than drawn into a cell
    /// that belongs to another run.
    #[test]
    fn a_mark_with_no_base_never_reaches_the_destination() {
        let case = serde_json::json!({
            "window": {"top_row": 0, "left_column": 0, "rows": 1, "columns": 8},
            "rows": [{"row": 0, "soft_wrapped": false, "runs": [
                {"column": 0, "cells": 2, "text": "xy"},
                {"column": 4, "cells": 2, "text": "\u{301}ab"}
            ]}],
            "cursor": {"column": 0, "row": 0, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (screen, window) = screen_of(&case);
        let painted = install(&screen, window, Keyboard::NOTHING);
        assert_eq!(
            painted.comparison.clusters_replaced, 1,
            "the mark is reported as a cluster this frame could not carry"
        );
        assert!(
            !String::from_utf8_lossy(&painted.bytes).contains('\u{301}'),
            "and it never reached the destination, where it would have landed on the cell before \
             this run: {}",
            String::from_utf8_lossy(&painted.bytes).escape_debug()
        );
        let mut destination = Destination::new(1, 8);
        destination.feed(&painted.bytes);
        assert_eq!(
            destination.cells[0],
            ["x", "y", " ", " ", "a", "b", " ", " "],
            "the cells either side of it are the canonical ones"
        );
    }

    /// KR-REQ-08.40 and KR-ACC-023: a destination that draws a glyph wider than the profile says
    /// loses that glyph's own cell and nothing else.
    ///
    /// The East Asian Ambiguous width is a side a terminal takes by configuration: the pinned model
    /// gives `α` one cell, a terminal set up for CJK widths gives it two, and nothing a renderer
    /// may ask settles it - the profile pins the model, and a terminal that disagrees is outside
    /// the profile and is projected for that reason. What the renderer owes is a bound on the
    /// damage, and this is it: every cell after the disagreement is the canonical one, nothing is
    /// written past the last column, and nothing scrolls.
    #[test]
    fn a_destination_that_draws_wider_than_the_profile_loses_only_that_cell() {
        let case = serde_json::json!({
            "window": {"top_row": 0, "left_column": 0, "rows": 2, "columns": 10},
            "rows": [
                {"row": 0, "soft_wrapped": false, "runs": [
                    {"column": 0, "cells": 6, "text": "a\u{3b1}b\u{3b1}cd"}]},
                {"row": 1, "soft_wrapped": false, "runs": [
                    {"column": 8, "cells": 2, "text": "\u{3b1}z"}]}
            ],
            "cursor": {"column": 6, "row": 0, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (screen, window) = screen_of(&case);
        let painted = install(&screen, window, Keyboard::NOTHING);
        let mut destination = Destination::new(2, 10);
        destination.width = Width::Widening;
        destination.feed(&painted.bytes);
        assert!(
            !destination.overflowed,
            "nothing was written past the last column, even where the last cell of a row is one \
             this destination draws wider"
        );
        assert!(!destination.scrolled, "and nothing scrolled it");
        // Every cell the disagreement did not fall inside holds its canonical content. The cells
        // the wide drawing covered are the glyph's own and the one after it, and the one after it
        // is written again from its own absolute address, so it ends up canonical too.
        assert_eq!(
            destination.cells[0][0], "a",
            "the cells before it are its own"
        );
        assert_eq!(
            destination.cells[0][2], "b",
            "the cell after a widened glyph is the canonical one, because it was addressed"
        );
        assert_eq!(destination.cells[0][4], "c");
        assert_eq!(destination.cells[0][5], "d");
        assert_eq!(
            destination.cells[1][9], "z",
            "and a widened glyph at the end of a row does not push its neighbour off it"
        );

        // The last column is where the bound is at its widest: a canonically one-cell glyph in it,
        // drawn two cells wide, has nowhere for its second cell to go. What the frame guarantees is
        // that this cannot wrap or scroll - autowrap is off before the first cell of every frame -
        // and the destination discards what will not fit. The glyph itself is what is lost, and it
        // is lost inside its own cell.
        let edge = serde_json::json!({
            "window": {"top_row": 0, "left_column": 0, "rows": 1, "columns": 4},
            "rows": [{"row": 0, "soft_wrapped": false, "runs": [
                {"column": 0, "cells": 4, "text": "abc\u{3b1}"}
            ]}],
            "cursor": {"column": 0, "row": 0, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (screen, window) = screen_of(&edge);
        let painted = install(&screen, window, Keyboard::NOTHING);
        let mut destination = Destination::new(1, 4);
        destination.width = Width::Widening;
        destination.feed(&painted.bytes);
        assert!(
            !destination.scrolled,
            "a glyph this destination draws wider than the last column can hold does not scroll it"
        );
        assert!(
            destination.autowrap,
            "and the session's own autowrap is back afterwards, having been off throughout"
        );
        assert_eq!(
            destination.cells[0][..3],
            ["a", "b", "c"],
            "the cells before it are its own"
        );
        assert!(
            destination.overflowed,
            "what this destination could not fit it discarded, which is the glyph's own cell and \
             nothing else: a frame draws with autowrap off precisely so that this is a lost glyph \
             rather than a wrapped line"
        );

        // The last column of a row that is *not* the last row, which is the case a wrap would be
        // visible in: a disagreement there would push a cell into the row below and everything
        // after it down the screen. Nothing does, because autowrap is off before the first cell of
        // every frame and every row is addressed absolutely.
        let between = serde_json::json!({
            "window": {"top_row": 0, "left_column": 0, "rows": 2, "columns": 4},
            "rows": [
                {"row": 0, "soft_wrapped": false, "runs": [
                    {"column": 0, "cells": 4, "text": "abc\u{3b1}"}]},
                {"row": 1, "soft_wrapped": false, "runs": [
                    {"column": 0, "cells": 4, "text": "wxyz"}]}
            ],
            "cursor": {"column": 0, "row": 0, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (screen, window) = screen_of(&between);
        let painted = install(&screen, window, Keyboard::NOTHING);
        let mut destination = Destination::new(2, 4);
        destination.width = Width::Widening;
        destination.feed(&painted.bytes);
        assert!(
            !destination.scrolled,
            "a glyph the last column cannot hold does not wrap into the row below it"
        );
        assert_eq!(
            destination.cells[1],
            ["w", "x", "y", "z"],
            "and the row after it is the canonical one, drawn from its own address"
        );
        assert_eq!(
            destination.cells[0][..3],
            ["a", "b", "c"],
            "with the cells before the disagreement its own"
        );

        // And the one case where the bound is two cells rather than one: a cell the session holds
        // *blank*. A row is cleared before it is drawn and a blank cell has no run, so nothing is
        // written over the second half of a glyph this destination drew wide. The person sees the
        // glyph reaching into the space beside it. That is the whole of the damage, and it is
        // stated here rather than discovered.
        let beside = serde_json::json!({
            "window": {"top_row": 0, "left_column": 0, "rows": 1, "columns": 6},
            "rows": [{"row": 0, "soft_wrapped": false, "runs": [
                {"column": 0, "cells": 1, "text": "\u{3b1}"},
                {"column": 3, "cells": 3, "text": "end"}
            ]}],
            "cursor": {"column": 0, "row": 0, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (screen, window) = screen_of(&beside);
        let painted = install(&screen, window, Keyboard::NOTHING);
        let mut destination = Destination::new(1, 6);
        destination.width = Width::Widening;
        destination.feed(&painted.bytes);
        assert!(!destination.scrolled, "still nothing scrolls");
        assert_eq!(
            destination.cells[0][0], "\u{3b1}",
            "the glyph is in its own cell"
        );
        assert_eq!(
            destination.cells[0][1], "",
            "the blank cell beside it is where the wide drawing went, and no run rewrote it"
        );
        assert_eq!(
            destination.cells[0][3..],
            ["e", "n", "d"],
            "and the run after the blank is on its own columns, because it was addressed"
        );
    }

    /// KR-ACC-002: a run the session holds a link over is drawn inside that link's own sequence.
    ///
    /// What makes a link a link on a destination is `OSC 8`, and it is what a person's terminal
    /// acts on when they activate one. The projection carries the target as metadata and the
    /// renderer puts it back around exactly the cells it covers: opened before the run's first
    /// cell, closed after its last, so a destination that supports `OSC 8` has a link over those
    /// cells and over nothing else.
    #[test]
    fn a_linked_run_is_drawn_inside_its_own_link_sequence() {
        let case = serde_json::json!({
            "window": {"top_row": 0, "left_column": 0, "rows": 1, "columns": 12},
            "rows": [{"row": 0, "soft_wrapped": false, "runs": [
                {"column": 0, "cells": 4, "text": "read"},
                {"column": 4, "cells": 4, "text": "here"},
                {"column": 8, "cells": 4, "text": "then"}
            ]}],
            "cursor": {"column": 0, "row": 0, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (mut screen, window) = screen_of(&case);
        // The middle run carries the link, which is how the session holds one: on the cells it
        // covers rather than on the row.
        if let Some(row) = screen.rows.get_mut(&(ProjectedBuffer::Primary, 0)) {
            row.runs[1].hyperlink =
                kr_protocol::scalars::Nullable::some(link_to("https://example.invalid/guide", ""));
        }
        let painted = install(&screen, window, Keyboard::NOTHING);
        let drawn = String::from_utf8_lossy(&painted.bytes).into_owned();
        let opened = drawn
            .find("\u{1b}]8;;https://example.invalid/guide\u{1b}\\")
            .expect("the link is opened with the session's own target");
        let text = drawn[opened..]
            .find("here")
            .map(|at| at + opened)
            .expect("the linked text follows it");
        let closed = drawn[text..]
            .find("\u{1b}]8;;\u{1b}\\")
            .map(|at| at + text)
            .expect("and the link is closed after it");
        let unlinked = drawn.find("then").expect("the run after it is drawn");
        assert!(
            closed < unlinked,
            "the link closes before the run that is not in it: {}",
            drawn.escape_debug()
        );
        assert!(
            drawn[..opened].contains("read"),
            "and the run before it was drawn outside the link"
        );
    }

    /// KR-ACC-002: a frame draws outside a link the destination already had open.
    ///
    /// A destination that was being forwarded the stream a moment ago can have a link open that
    /// the application opened. A frame that did not close it first would draw every cell it writes
    /// inside that link, and a person activating any of them would follow the application's
    /// target. Only the cells the session holds a link over are inside one, and the destination
    /// is not left with one open.
    #[test]
    fn a_frame_draws_outside_a_link_the_destination_already_had_open() {
        let case = serde_json::json!({
            "window": {"top_row": 0, "left_column": 0, "rows": 1, "columns": 12},
            "rows": [{"row": 0, "soft_wrapped": false, "runs": [
                {"column": 0, "cells": 4, "text": "read"},
                {"column": 4, "cells": 4, "text": "here"},
                {"column": 8, "cells": 4, "text": "then"}
            ]}],
            "cursor": {"column": 0, "row": 0, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (mut screen, window) = screen_of(&case);
        let inherited = "\u{1b}]8;;https://earlier.invalid/\u{1b}\\";
        for (name, linked_run, linked_cells) in
            [("no link in the session", false, 0), ("one", true, 4)]
        {
            if linked_run && let Some(row) = screen.rows.get_mut(&(ProjectedBuffer::Primary, 0)) {
                row.runs[1].hyperlink = kr_protocol::scalars::Nullable::some(link_to(
                    "https://example.invalid/guide",
                    "",
                ));
            }
            let visible = screen.visible_rows();
            for (pass, painted) in [
                ("installed", install(&screen, window, Keyboard::NOTHING)),
                (
                    "updated with state",
                    update(&screen, window, &visible, true, Keyboard::NOTHING),
                ),
                (
                    "updated with rows alone",
                    update(&screen, window, &visible, false, Keyboard::NOTHING),
                ),
            ] {
                let mut destination = Destination::new(1, 12);
                destination.feed(inherited.as_bytes());
                assert!(
                    destination.link_open,
                    "{name} ({pass}): the destination starts inside the application's link"
                );
                destination.feed(&painted.bytes);
                assert_eq!(
                    destination.cells[0].concat(),
                    "readherethen",
                    "{name} ({pass}): every cell was drawn"
                );
                assert_eq!(
                    destination.linked,
                    linked_cells,
                    "{name} ({pass}): only the cells the session links are inside a link: {}",
                    String::from_utf8_lossy(&painted.bytes).escape_debug()
                );
                assert!(
                    !destination.link_open,
                    "{name} ({pass}): and no link is left open"
                );
            }
        }
    }

    /// KR-REQ-08.29: two links to one target are two links on the terminal a frame is drawn into.
    ///
    /// Drawn without their parameters they would be one link, and a terminal would join two cells an
    /// application kept apart. A run that is inside the link the one before it is inside does not
    /// open it again.
    #[test]
    fn links_to_one_target_with_different_identifiers_are_drawn_as_two() {
        let case = serde_json::json!({
            "window": {"top_row": 0, "left_column": 0, "rows": 1, "columns": 12},
            "rows": [{"row": 0, "soft_wrapped": false, "runs": [
                {"column": 0, "cells": 4, "text": "read"},
                {"column": 4, "cells": 4, "text": "here"},
                {"column": 8, "cells": 4, "text": "then"}
            ]}],
            "cursor": {"column": 0, "row": 0, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (mut screen, window) = screen_of(&case);
        let target = "https://example.invalid/guide";
        if let Some(row) = screen.rows.get_mut(&(ProjectedBuffer::Primary, 0)) {
            row.runs[0].hyperlink = Nullable::some(link_to(target, "id=a"));
            row.runs[1].hyperlink = Nullable::some(link_to(target, "id=b"));
            row.runs[2].hyperlink = Nullable::some(link_to(target, "id=b"));
        }
        let painted = install(&screen, window, Keyboard::NOTHING);
        let drawn = String::from_utf8_lossy(&painted.bytes).into_owned();
        let first = format!("\u{1b}]8;id=a;{target}\u{1b}\\");
        let second = format!("\u{1b}]8;id=b;{target}\u{1b}\\");
        let opened_first = drawn
            .find(&first)
            .expect("the first link is opened with its id");
        let opened_second = drawn
            .find(&second)
            .expect("the second is opened with its own");
        assert!(
            drawn[opened_first..opened_second].contains("read"),
            "each is opened before the text that is in it: {}",
            drawn.escape_debug()
        );
        assert_eq!(
            drawn.matches(&second).count(),
            1,
            "and the third run, inside the same link as the second, does not open it again"
        );
    }

    /// KR-REQ-08.40: a panned window places the cursor on the line that holds its row.
    #[test]
    fn a_panned_window_places_the_cursor_on_the_right_line() {
        let case = serde_json::json!({
            "window": {"top_row": 100, "left_column": 0, "rows": 3, "columns": 8},
            "rows": [
                {"row": 100, "soft_wrapped": false, "runs": [
                    {"column": 0, "cells": 3, "text": "one"}]},
                {"row": 101, "soft_wrapped": false, "runs": [
                    {"column": 0, "cells": 3, "text": "two"}]}
            ],
            "cursor": {"column": 2, "row": 1, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (screen, window) = screen_of(&case);
        let painted = install(&screen, window, Keyboard::EVERYTHING);
        let mut destination = Destination::new(3, 8);
        destination.feed(&painted.bytes);
        assert_eq!(
            (destination.line, destination.column),
            (1, 2),
            "screen line one is the window's second line, because the window starts at row 100"
        );
        assert!(destination.cursor_visible, "and the cursor is shown there");
    }

    /// KR-REQ-08.40 and KR-REQ-08.84: the session's own coordinate system is put back after the
    /// last row, so a presentation that becomes a direct one hands the application the terminal it
    /// is writing for.
    #[test]
    fn a_frame_installs_the_sessions_own_region_after_its_last_row() {
        let (screen, window) = screen_with_a_region();
        let painted = install(&screen, window, Keyboard::EVERYTHING);
        assert!(
            !painted.comparison.geometry_withheld,
            "a destination showing the whole grid can carry the geometry"
        );
        let bytes = String::from_utf8_lossy(&painted.bytes).into_owned();
        let region = bytes
            .find("\u{1b}[2;3r")
            .expect("the session's scroll region");
        let origin = bytes.find("\u{1b}[?6h").expect("the session's origin mode");
        let content = bytes.rfind("third").expect("the last row's text");
        assert!(
            region > content && origin > region,
            "the region and origin mode come after the last row, because every row before them \
             was addressed absolutely: {}",
            bytes.escape_debug()
        );

        let mut destination = Destination::new(4, 8);
        destination.feed(&painted.bytes);
        assert!(destination.origin, "the destination is left in origin mode");
        assert_eq!(
            destination.region,
            (1, 2),
            "inside the session's own scroll region"
        );
        assert_eq!(
            (destination.line, destination.column),
            (2, 3),
            "and the cursor is on the canonical cell, addressed in the coordinates that now apply"
        );
        assert_eq!(
            destination.cells[2][..5],
            ["t", "h", "i", "r", "d"],
            "while the rows were drawn where the canonical grid holds them"
        );
    }

    /// KR-REQ-08.40: a window that shows part of the grid has nowhere to put a margin, so it says
    /// so rather than installing one that means something else.
    #[test]
    fn a_window_that_cannot_carry_the_sessions_region_says_so() {
        let (mut screen, window) = screen_with_a_region();
        // The grid is wider than the window: this destination is showing a part of it.
        screen.dimensions = kr_protocol::session::Dimensions::new(12, 4);
        let painted = install(&screen, window, Keyboard::EVERYTHING);
        assert!(
            painted.comparison.geometry_withheld,
            "the projection reports what it could not carry"
        );
        assert!(
            !painted.comparison.complete(),
            "and a frame that could not carry it is not a complete one"
        );
        let bytes = String::from_utf8_lossy(&painted.bytes).into_owned();
        assert!(
            !bytes.contains("\u{1b}[?6h"),
            "nothing left this destination in origin mode: {}",
            bytes.escape_debug()
        );
        assert!(
            !bytes.contains("\u{1b}[2;3r"),
            "and nothing set a region on it: {}",
            bytes.escape_debug()
        );
        let mut destination = Destination::hostile(4, 8);
        destination.feed(&painted.bytes);
        assert!(
            !destination.origin,
            "a destination that was in origin mode is taken out of it and left out of it"
        );
        assert_eq!(
            destination.region,
            (0, 3),
            "with the whole screen as its region"
        );
        assert!(!destination.insert, "and in replace mode");
    }

    /// KR-REQ-08.40: a frame establishes the coordinate system it addresses in, and turns autowrap
    /// off, before its first cell, whatever else it does.
    #[test]
    fn every_frame_disables_autowrap_before_it_draws_anything() {
        let case = serde_json::json!({
            "window": {"top_row": 0, "left_column": 0, "rows": 1, "columns": 4},
            "rows": [{"row": 0, "soft_wrapped": false, "runs": [
                {"column": 0, "cells": 4, "text": "full"}
            ]}],
            "cursor": {"column": 0, "row": 0, "visible": true, "style": 1, "pending_wrap": false}
        });
        let (screen, window) = screen_of(&case);
        for painted in [
            install(&screen, window, Keyboard::EVERYTHING),
            update(&screen, window, &[0], false, Keyboard::EVERYTHING),
        ] {
            assert!(
                painted
                    .bytes
                    .starts_with(b"\x1b[?6l\x1b[?69l\x1b[r\x1b[4l\x1b[?7l"),
                "a frame opens with origin mode off, no margins, the whole screen as the scroll \
                 region, replace mode and autowrap off, before anything is drawn: {}",
                String::from_utf8_lossy(&painted.bytes).escape_debug()
            );
            assert!(
                painted.bytes.windows(5).any(|window| window == b"\x1b[?7h"),
                "and the session's own value is put back"
            );
        }
    }
}

#[cfg(test)]
mod safety {
    use super::*;
    use kr_protocol::projection::{
        CellRendition, CellRun, CharsetState, MarginState, PaletteProvenance, PaletteState,
        ProjectedCursor, ProjectedKeyboard, ProjectedRow, ProjectedTitle, ProjectedViewport, Rgb,
    };
    use kr_protocol::scalars::{Nullable, U64};
    use std::collections::BTreeMap;

    fn screen(title: &str, text: &str, link: Option<&str>) -> Screen {
        let colour = Rgb {
            red: 1,
            green: 2,
            blue: 3,
        };
        Screen {
            generation: 1,
            cursor_at: 0,
            window_revision: 0,
            active_buffer: ProjectedBuffer::Primary,
            dimensions: kr_protocol::session::Dimensions::new(20, 1),
            viewport: ProjectedViewport {
                top_row: U64::ZERO,
                screen_top_row: U64::ZERO,
                rows: U64::new(1),
                left_column: U64::ZERO,
                columns: U64::new(20),
            },
            cursor: ProjectedCursor {
                column: U64::ZERO,
                row: U64::ZERO,
                visible: true,
                style: U64::new(1),
                pending_wrap: false,
            },
            saved_cursors: Vec::new(),
            margins: MarginState {
                top: U64::ZERO,
                bottom: U64::ZERO,
                left: U64::ZERO,
                right: U64::new(19),
            },
            rendition: CellRendition::PLAIN,
            tab_stops: Vec::new(),
            charsets: CharsetState {
                g0: "Ascii".to_owned(),
                g1: "Ascii".to_owned(),
                shift_out: false,
            },
            modes: BTreeMap::new(),
            keypad_application: false,
            keyboard: ProjectedKeyboard {
                modify_other_keys: U64::ZERO,
                primary: kr_protocol::projection::KittyKeyboardState {
                    flags: Nullable::null(),
                    stack: Vec::new(),
                },
                alternate: kr_protocol::projection::KittyKeyboardState {
                    flags: Nullable::null(),
                    stack: Vec::new(),
                },
            },
            title: ProjectedTitle {
                icon: String::new(),
                window: title.to_owned(),
            },
            title_stack: Vec::new(),
            hyperlink: None,
            palette: PaletteState {
                source: PaletteProvenance::ProfileDefault,
                foreground: colour,
                background: colour,
                cursor: colour,
                pointer_foreground: colour,
                pointer_background: colour,
                selection_background: colour,
                selection_foreground: colour,
                overrides: Vec::new(),
            },
            rows: BTreeMap::from([(
                (ProjectedBuffer::Primary, 0),
                ProjectedRow {
                    row: U64::ZERO,
                    soft_wrapped: false,
                    truncated: false,
                    runs: vec![CellRun {
                        column: U64::ZERO,
                        cells: U64::new(u64::try_from(cells_for(text)).unwrap_or_default()),
                        text: text.to_owned(),
                        rendition: CellRendition::PLAIN,
                        hyperlink: Nullable(link.map(|uri| link_to(uri, ""))),
                    }],
                },
            )]),
            hyperlinks: BTreeMap::new(),
            oldest_retained_row: 0,
            evicted: false,
            degraded: false,
        }
    }

    /// KR-REQ-08.82: nothing a frame writes can end its own control string and start another.
    #[test]
    fn a_title_cannot_carry_a_clipboard_write_out_of_a_rendering() {
        // A title an application set, carrying a string terminator and an OSC 52 behind it. Written
        // through, it would close the title command and leave a clipboard write to be read as a
        // fresh one: a restoration that emits only rendering operations, emitting one that copies.
        let hostile = "ordinary\u{1b}\\\u{1b}]52;c;c2VjcmV0\u{7}";
        let screen = screen(hostile, "text", None);
        let painted = install(&screen, Window::of(&screen), Keyboard::EVERYTHING);
        let bytes = painted.bytes;
        assert!(
            !contains(&bytes, b"\x1b]52"),
            "no clipboard command reached the destination: {:?}",
            String::from_utf8_lossy(&bytes)
        );
        // Every control string this frame wrote is one this frame opened. The count of terminators
        // equals the count of introducers, which is what a payload ending its own string breaks.
        let introducers = bytes.windows(2).filter(|pair| *pair == b"\x1b]").count();
        let terminators = bytes.windows(2).filter(|pair| *pair == b"\x1b\\").count();
        assert_eq!(
            introducers,
            terminators,
            "no payload ended its own string: {:?}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(
            contains(&bytes, b"ordinary"),
            "what the title actually said is still drawn"
        );
        assert_eq!(
            painted.comparison.controls_dropped, 1,
            "and the frame says it dropped something rather than passing it through quietly"
        );
    }

    /// KR-REQ-08.82: the same rule for a link target and for the text of a row.
    #[test]
    fn a_link_target_and_a_cell_cannot_carry_a_control_either() {
        let screen = screen(
            "plain",
            "before\u{7}after",
            Some("https://example.invalid/\u{1b}\\\u{1b}]52;c;c2VjcmV0\u{7}"),
        );
        let painted = install(&screen, Window::of(&screen), Keyboard::EVERYTHING);
        let bytes = painted.bytes;
        assert!(
            !contains(&bytes, b"\x1b]52"),
            "no clipboard command reached the destination: {:?}",
            String::from_utf8_lossy(&bytes)
        );
        // Every control string this frame wrote is one this frame opened. The count of terminators
        // equals the count of introducers, which is what a payload ending its own string breaks.
        let introducers = bytes.windows(2).filter(|pair| *pair == b"\x1b]").count();
        let terminators = bytes.windows(2).filter(|pair| *pair == b"\x1b\\").count();
        assert_eq!(
            introducers,
            terminators,
            "no payload ended its own string: {:?}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(
            !bytes.contains(&0x07),
            "and no bell rang: {:?}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(
            contains(&bytes, b"beforeafter"),
            "the cells are still drawn"
        );
    }

    /// KR-REQ-08.82: the parameters of a link cannot end the link's own control string either.
    ///
    /// They come from the application as the target does, and are written in front of it in the
    /// same payload. A string terminator, a bell and the eight-bit string terminator in them are
    /// dropped from the payload, so what follows is not read as a command of its own.
    #[test]
    fn the_parameters_of_a_link_cannot_carry_a_control_either() {
        let mut screen = screen("plain", "text", None);
        if let Some(row) = screen.rows.get_mut(&(ProjectedBuffer::Primary, 0)) {
            row.runs[0].hyperlink = Nullable::some(link_to(
                "https://example.invalid/",
                "id=a\u{1b}\\\u{1b}]52;c;c2VjcmV0\u{7}\u{9c}:name=b",
            ));
        }
        let painted = install(&screen, Window::of(&screen), Keyboard::EVERYTHING);
        let bytes = painted.bytes;
        assert!(
            !contains(&bytes, b"\x1b]52"),
            "no clipboard command reached the destination: {:?}",
            String::from_utf8_lossy(&bytes)
        );
        let introducers = bytes.windows(2).filter(|pair| *pair == b"\x1b]").count();
        let terminators = bytes.windows(2).filter(|pair| *pair == b"\x1b\\").count();
        assert_eq!(
            introducers,
            terminators,
            "no payload ended its own string: {:?}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(
            !bytes.contains(&0x07) && !contains(&bytes, "\u{9c}".as_bytes()),
            "no bell and no eight-bit terminator: {:?}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(
            contains(&bytes, b"52;c;c2VjcmV0"),
            "the printable remainder of the parameters is still there, as a harmless part of the \
             link: {:?}",
            String::from_utf8_lossy(&bytes)
        );
    }

    /// KR-REQ-08.56: a destination that loses a paste's markers when it is written auto repeat is
    /// written none, whatever the session holds, and every other write of the frame is as it was.
    ///
    /// The session's mode 8 stays in the screen, so another destination of the same screen is
    /// written it as before.
    #[test]
    fn a_destination_that_is_written_no_auto_repeat_is_written_the_rest_of_the_frame_as_before() {
        let others = [
            (super::super::ProjectedModeSpelling::Dec, 2004),
            (super::super::ProjectedModeSpelling::Dec, 1000),
            (super::super::ProjectedModeSpelling::Dec, 1006),
        ];
        for held in [false, true] {
            let mut screen = screen("plain", "text", None);
            screen
                .modes
                .insert((super::super::ProjectedModeSpelling::Dec, 8), held);
            for other in others {
                screen.modes.insert(other, true);
            }
            let spelled: &[u8] = if held { b"\x1b[?8h" } else { b"\x1b[?8l" };
            let window = Window::of(&screen);
            let visible = screen.visible_rows();
            for keyboard in [Keyboard::EVERYTHING, Keyboard::NOTHING] {
                let skipping = Keyboard {
                    skip_auto_repeat: true,
                    ..keyboard
                };
                let frames = [
                    (
                        "installed",
                        install(&screen, window, keyboard),
                        install(&screen, window, skipping),
                    ),
                    (
                        "updated",
                        update(&screen, window, &visible, true, keyboard),
                        update(&screen, window, &visible, true, skipping),
                    ),
                ];
                for (pass, written, left_out) in frames {
                    assert!(
                        contains(&written.bytes, spelled),
                        "{pass}: a destination that is not asked to leave it out is written the \
                         session's auto repeat ({:?}): {}",
                        String::from_utf8_lossy(spelled),
                        String::from_utf8_lossy(&written.bytes).escape_debug()
                    );
                    assert!(
                        !contains(&left_out.bytes, b"\x1b[?8h")
                            && !contains(&left_out.bytes, b"\x1b[?8l"),
                        "{pass}: a destination that loses a paste's markers when it is written \
                         auto repeat is written none: {}",
                        String::from_utf8_lossy(&left_out.bytes).escape_debug()
                    );
                    let at = written
                        .bytes
                        .windows(spelled.len())
                        .position(|window| window == spelled)
                        .expect("the write was found above");
                    let mut rest = written.bytes.clone();
                    rest.drain(at..at + spelled.len());
                    assert_eq!(
                        left_out.bytes, rest,
                        "{pass}: nothing but that write is left out"
                    );
                    assert_eq!(
                        left_out.comparison, written.comparison,
                        "{pass}: and it is not a loss the frame reports"
                    );
                }
            }
        }
    }

    /// KR-REQ-08.40: the destination is put into the modes the session's input depends on.
    #[test]
    fn a_frame_installs_the_modes_the_session_needs_for_input() {
        let mut screen = screen("plain", "text", None);
        screen
            .modes
            .insert((super::super::ProjectedModeSpelling::Dec, 1006), true);
        screen
            .modes
            .insert((super::super::ProjectedModeSpelling::Dec, 1000), true);
        screen
            .modes
            .insert((super::super::ProjectedModeSpelling::Dec, 2004), true);
        screen
            .modes
            .insert((super::super::ProjectedModeSpelling::Dec, 1049), true);
        screen.keypad_application = true;
        let painted = install(&screen, Window::of(&screen), Keyboard::EVERYTHING);
        let bytes = painted.bytes;
        for mode in [&b"\x1b[?1006h"[..], b"\x1b[?1000h", b"\x1b[?2004h"] {
            assert!(
                contains(&bytes, mode),
                "the destination was put into {:?}: without it a person's mouse and paste produce \
                 nothing the application reads",
                String::from_utf8_lossy(mode)
            );
        }
        assert!(
            contains(&bytes, b"\x1b="),
            "and into the application keypad"
        );
        assert!(
            !contains(&bytes, b"\x1b[?1049h"),
            "and not into the alternate buffer, which is the buffer selection under another name \
             and would clear the screen this frame is painting"
        );
        assert!(
            contains(&bytes, b"\x1b[>4;0m") && contains(&bytes, b"\x1b[=0;1u"),
            "the keyboard negotiation is installed as a state: {:?}",
            String::from_utf8_lossy(&bytes)
        );

        // The two protocols part company on a terminal that reported neither. A person who can
        // type still gets the `modifyOtherKeys` level, because `CSI > 4 m` puts any terminal back
        // to its own initial value and the host advertises that encoding for an `xterm`-named
        // terminal whatever the probe asked. The Kitty flags are withheld, because nothing could
        // put those back.
        let typing = install(
            &screen,
            Window::of(&screen),
            Keyboard {
                level: true,
                flags: false,
                skip_auto_repeat: false,
            },
        );
        assert!(
            contains(&typing.bytes, b"\x1b[>4;"),
            "the level is installed for a terminal whose person can type: {:?}",
            String::from_utf8_lossy(&typing.bytes)
        );
        assert!(
            !contains(&typing.bytes, b"\x1b[="),
            "and the Kitty flags are not, because they could not be put back"
        );

        // And on a terminal nobody asked and nobody can type into, neither protocol is touched.
        let withheld = install(&screen, Window::of(&screen), Keyboard::NOTHING);
        assert!(
            !contains(&withheld.bytes, b"\x1b[>4;"),
            "nothing of the keyboard is changed: {:?}",
            String::from_utf8_lossy(&withheld.bytes)
        );
        assert!(!contains(&withheld.bytes, b"\x1b[="));
        assert!(
            contains(&withheld.bytes, b"\x1b[?1006h"),
            "the mouse modes still are, because those are not the keyboard's"
        );
    }

    /// KR-REQ-01.11: the mouse tracking is installed as the one setting a terminal keeps.
    #[test]
    fn a_frame_leaves_the_destination_reporting_the_mouse_the_application_asked_for() {
        let tracking_after = |modes: [(u64, bool); 3]| {
            let mut screen = screen("plain", "text", None);
            for (mode, enabled) in modes {
                screen
                    .modes
                    .insert((super::super::ProjectedModeSpelling::Dec, mode), enabled);
            }
            let painted = install(&screen, Window::of(&screen), Keyboard::EVERYTHING);
            // The destination was reporting before the frame: an all-off screen must turn it off.
            mouse_tracking(&[b"\x1b[?1003h".as_slice(), &painted.bytes].concat())
        };
        // A session holds one tracking, and a terminal holds one, so which of the three is written
        // last decides what a click reaches the application as. A screen from a worker of an
        // earlier build can have two on, in an order that is lost: the widest is what is installed,
        // as an application that asks for a narrower tracking and then a wider one leaves.
        assert_eq!(
            tracking_after([(1000, true), (1002, true), (1003, false)]),
            Some(1002)
        );
        assert_eq!(
            tracking_after([(1000, true), (1002, false), (1003, false)]),
            Some(1000)
        );
        assert_eq!(
            tracking_after([(1000, true), (1002, false), (1003, true)]),
            Some(1003)
        );
        assert_eq!(
            tracking_after([(1000, false), (1002, false), (1003, false)]),
            None
        );
    }

    /// The mouse tracking a stream leaves a terminal in, as a terminal keeps it: setting any of the
    /// three tracking modes replaces the one in force, and resetting any of them turns it off.
    fn mouse_tracking(stream: &[u8]) -> Option<u16> {
        let mut tracking = None;
        let mut rest = stream;
        while let Some(at) = rest.windows(3).position(|window| window == b"\x1b[?") {
            rest = &rest[at + 3..];
            let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
            let mode = std::str::from_utf8(&rest[..digits])
                .ok()
                .and_then(|text| text.parse::<u16>().ok());
            if let (Some(mode), Some(last)) = (mode, rest.get(digits))
                && matches!(mode, 1000 | 1002 | 1003)
            {
                match last {
                    b'h' => tracking = Some(mode),
                    b'l' => tracking = None,
                    _ => {}
                }
            }
        }
        tracking
    }

    /// KR-REQ-01.11: the mouse encoding is installed as the one setting a terminal keeps.
    #[test]
    fn a_frame_leaves_the_destination_in_the_mouse_encoding_the_application_asked_for() {
        let encoding_after = |modes: [(u64, bool); 2]| {
            let mut screen = screen("plain", "text", None);
            for (mode, enabled) in modes {
                screen
                    .modes
                    .insert((super::super::ProjectedModeSpelling::Dec, mode), enabled);
            }
            let painted = install(&screen, Window::of(&screen), Keyboard::EVERYTHING);
            // The destination was in the other encoding before the frame: a screen with none on
            // must put it back to the default.
            let before: &[u8] = if modes[1].1 {
                b"\x1b[?1005h"
            } else {
                b"\x1b[?1006h"
            };
            let stream = [before, &painted.bytes].concat();
            (
                mouse_encoding(&stream),
                mouse_encoding_writes(&painted.bytes),
            )
        };
        let resets_then = |on: Option<u16>| {
            let mut expected = vec![(1005, false), (1006, false)];
            expected.extend(on.map(|mode| (mode, true)));
            expected
        };
        assert_eq!(
            encoding_after([(1005, true), (1006, false)]),
            (Some(1005), resets_then(Some(1005)))
        );
        assert_eq!(
            encoding_after([(1005, false), (1006, true)]),
            (Some(1006), resets_then(Some(1006)))
        );
        assert_eq!(
            encoding_after([(1005, false), (1006, false)]),
            (None, resets_then(None))
        );
        // A screen from a worker of an earlier build can have both on, in an order that is lost: it
        // is read as 1006, the later number, which is what an earlier frame's last word was.
        assert_eq!(
            encoding_after([(1005, true), (1006, true)]),
            (Some(1006), resets_then(Some(1006)))
        );
    }

    /// KR-REQ-01.11: a frame asks a terminal of the profile for nothing it has no class for.
    ///
    /// A mode the profile does not track (URXVT and pixel coordinates, 1015 and 1016) is read by an
    /// engine of the profile as a sequence it has no class for, and a frame that wrote one would be
    /// a request the profile never makes of a terminal.
    #[cfg(feature = "terminal")]
    #[test]
    fn a_frame_of_the_mouse_modes_is_read_by_an_engine_of_the_profile_without_a_diagnostic() {
        let mut screen = screen("plain", "text", None);
        for (mode, enabled) in [
            (1000, false),
            (1002, false),
            (1003, true),
            (1005, false),
            (1006, true),
        ] {
            screen
                .modes
                .insert((super::super::ProjectedModeSpelling::Dec, mode), enabled);
        }
        let painted = install(&screen, Window::of(&screen), Keyboard::EVERYTHING);
        let mut engine = kr_term::engine::Engine::new(kr_term::engine::EngineConfig {
            size: kr_term::budget::GridSize { cols: 80, rows: 24 },
            ..kr_term::engine::EngineConfig::DEFAULT
        })
        .expect("an engine of the profile");
        let _ = engine.feed(&painted.bytes, 0);
        let _ = engine.quiesce(0);
        assert_eq!(engine.diagnostic_totals(), Vec::new());
    }

    /// The mouse encoding a stream leaves a terminal in, in a model of Terminal.app and iTerm:
    /// setting 1005 or 1006 replaces the one in force, and resetting either returns the default.
    fn mouse_encoding(stream: &[u8]) -> Option<u16> {
        // Every write replaces the state: a set makes its mode the one in force, a reset the default.
        mouse_encoding_writes(stream)
            .last()
            .and_then(|(mode, set)| set.then_some(*mode))
    }

    /// Every set and reset of the two mouse encoding modes in a stream, in order.
    fn mouse_encoding_writes(stream: &[u8]) -> Vec<(u16, bool)> {
        let mut writes = Vec::new();
        let mut rest = stream;
        while let Some(at) = rest.windows(3).position(|window| window == b"\x1b[?") {
            rest = &rest[at + 3..];
            let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
            let mode = std::str::from_utf8(&rest[..digits])
                .ok()
                .and_then(|text| text.parse::<u16>().ok());
            if let (Some(mode), Some(last)) = (mode, rest.get(digits))
                && matches!(mode, 1005 | 1006)
                && matches!(last, b'h' | b'l')
            {
                writes.push((mode, *last == b'h'));
            }
        }
        writes
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }
}
