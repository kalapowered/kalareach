//! Rendering a side-effect-free restoration into terminal bytes.
//!
//! The terminal engine describes a screen as [`RestoreOp`], a closed set of rendering operations
//! with no member that can ring, copy, notify, download, launch or ask anything. That closure is
//! the whole point: a session's history is full of things that *were* events when they happened,
//! and replaying its bytes would do all of them again to whoever is attached now.
//!
//! A client that keeps its own grid applies the operations directly. A client whose screen is a
//! real terminal cannot: it needs bytes. This module is that translation, and it is the only place
//! in the host that turns presentation state back into a byte stream.
//!
//! # What the translation can and cannot carry
//!
//! Everything a terminal can be told over its own wire is emitted: the buffer, the palette, the
//! modes, the keypad and keyboard negotiation, the tab stops, the character sets, the margins, the
//! rows with their renditions and hyperlinks, the current title, the saved cursor of the buffer
//! that is showing, the buffer that is not, and the cursor.
//!
//! The buffer that is not showing is painted by switching to it with `?1049` and back, before
//! anything else is installed. Entering through `?1049` clears the buffer it enters and leaving
//! keeps it, so the other buffer is empty when it is painted and the buffer that is showing is
//! painted afterwards. Mode 47, which would switch without clearing, is not one of the modes
//! kr-vt/1 tracks, so a restoration never asks a terminal for it.
//!
//! `?1049` saves the cursor on the way in and restores it on the way out, and the restore turns
//! line-feed/new-line mode and shift-out off on some terminals. So the switches come before
//! anything that would be undone, and what they leave saved is what the session has saved.
//!
//! A restoration never sends a soft reset, because terminals disagree about what one does. xterm
//! resets origin mode, the scroll region and the character sets, and saves a fresh cursor in the
//! buffer that is showing. Alacritty, Ghostty, tmux and GNU screen ignore it, so they keep whatever
//! origin mode, region and character set an earlier application left. foot keeps origin mode and
//! every saved cursor, and kitty and foot empty the keyboard stack, which belongs to the person's
//! other programs and not to this session. State the profile does not track stays as an earlier
//! application left it. WezTerm's bidirectional mode and the character protection of xterm and
//! Ghostty are two. The soft reset of xterm and WezTerm would clear them, and would clear the
//! person's own state with them. So every part of the state a restoration draws under is written
//! instead: the cursor hidden, the plain rendition, no open link, origin mode and left and right
//! margins off, the whole screen as the scroll region, ASCII in `G0` and `G1` with `G0`
//! selected, the default cursor shape, and the cursor at home, with autowrap and reverse video as
//! the session has them, because kitty saves both with a cursor. Then `DECSC` saves the cursor,
//! which keeps the position, the rendition, the character sets and origin mode on most terminals.
//!
//! The terminal can be showing either buffer when a restoration begins, and the buffer it is not
//! showing can hold a cursor an earlier application saved there. A restore that comes before any
//! save of the application's would go where that cursor was. So the plain state is saved where the
//! terminal stands, in the alternate buffer and then in the primary one, which leaves both saved
//! cursors plain whichever it started in. The cursor is hidden at the start of each visit and is
//! shown, or left hidden, only by the cursor's own operation at the end: nobody watches it travel
//! across the repaint.
//!
//! A switch can give back a link the terminal saved with its cursor, so the hyperlink is closed
//! after every switch, and the pen is taken as unknown after one. The stream the terminal was
//! handed can have left a link open, and one the writer did not open would otherwise attach to the
//! first cells it draws.
//!
//! The sequence that sets left and right margins, `CSI Pl;Pr s`, is a cursor save on Alacritty,
//! foot, tmux and GNU screen, which have no margin mode, so it is written while the state a saved
//! cursor holds is still in force: directly after the `ESC 7` that saves the session's cursor, or
//! after the plain state is saved again where the restoration installs no saved cursor for the
//! buffer that shows.
//!
//! When the primary buffer is the one that is showing, the other buffer is painted right after
//! those saves, and the plain state is saved again: entering the other buffer saved a cursor, which
//! a session that never saved one has no counterpart of. When the alternate buffer is showing, the
//! switch back into it saves the plain state.
//!
//! What a byte stream still cannot carry is named here rather than approximated, and every one of
//! them is counted in [`Restoration::carried`] rather than left for a caller to discover:
//!
//! * **The saved cursor and keyboard negotiation of the buffer that is not showing.** `DECSC` saves
//!   the state of the buffer in force, and the keyboard stack belongs to one buffer, so installing
//!   either for the other one means leaving the screen inside the wrong buffer.
//! * **The virtual title stack.** Pushing it onto the terminal's own stack would grow that stack
//!   on every repaint and could evict what the person's own terminal had saved. Only the current
//!   title is set.
//! * **Soft-wrap markers.** A row this writer draws itself is a hard row as far as the terminal is
//!   concerned, so a line the application wrapped is copied as two lines rather than one.
//! * **The right-hand side of a row wider than the window.** A terminal narrower than the session
//!   is shown the part it has room for; nothing is reflowed and nothing wraps into the next row.
//! * **A pending wrap.** Every cursor movement clears one, and printing into the last column sets
//!   one. The margins and the origin home the cursor, so they are installed before the cursor is
//!   placed, and this restoration does not print the last cell again after them. No measurement
//!   shows that the terminals keep a wrap through the pen and character sets that would follow
//!   such a print. The cost is that the next character the application prints overwrites the
//!   last column instead of going to the next row, and the characters after it land one cell to
//!   the left of where the grid puts them until the cursor is placed. A carriage return that
//!   comes while the terminal's own wrap is pending leaves the terminal a row above the grid. A
//!   saved cursor's pending wrap is not set either. Terminal.app and iTerm2 give a restored
//!   cursor no pending wrap whatever a restoration does, and xterm gives back the wrap that was
//!   pending when the cursor was saved, which only the same print could set. The cost is the
//!   same, from the first character printed after the restore.

use kr_term::grid::Link;
use kr_term::grid::{Blink, Colour, GridRow, Rendition, Run, UnderlineStyle, VerticalPosition};
use kr_term::modes::{ALTERNATE_BUFFER_MODES, MOUSE_ENCODING_MODES, MOUSE_TRACKING_MODES};
use kr_term::palette::Rgb;
use kr_term::sideeffect::{
    ClipboardSelection, NotificationDisplay, NotificationUrgency, Progress, SideEffectKind,
};
use kr_term::snapshot::{
    ActiveBuffer, Charsets, CursorState, Designations, KeyboardSnapshot, Margins, PaletteSnapshot,
    RestoreOp, SavedCursor, Viewport,
};

/// What a rendered restoration could not carry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Carried {
    /// Rows of the buffer that is not showing, which a byte stream cannot paint.
    pub inactive_rows: usize,
    /// Saved cursors belonging to the buffer that is not showing.
    pub other_saved_cursors: usize,
    /// Title-stack entries, which are held virtually rather than pushed onto the terminal's own.
    pub title_stack: usize,
    /// Rows whose right-hand side lies outside the window this terminal is looking at.
    pub clipped_rows: usize,
    /// Soft-wrap markers, which a byte stream cannot set on a row it has drawn itself.
    pub soft_wraps: usize,
    /// Keyboard negotiation this restoration does not install, other than the stack of the buffer
    /// that is showing, which [`Carried::keyboard_stack`] counts.
    ///
    /// For a terminal that was asked about its keyboard that is the other buffer's flags and
    /// stack. For one that was not asked it is whatever the session holds: the `modifyOtherKeys`
    /// level, both buffers' flags and the other buffer's stack.
    pub other_keyboard: bool,
    /// Keyboard-stack entries the session holds, which this restoration does not install.
    pub keyboard_stack: usize,
    /// A pending wrap this restoration could not reproduce, on the cursor or on a saved cursor.
    pub pending_wrap: bool,
}

impl Carried {
    /// Returns whether everything the operations described was emitted.
    #[must_use]
    pub const fn complete(self) -> bool {
        self.inactive_rows == 0
            && self.other_saved_cursors == 0
            && self.title_stack == 0
            && self.clipped_rows == 0
            && self.soft_wraps == 0
            && !self.other_keyboard
            && self.keyboard_stack == 0
            && !self.pending_wrap
    }

    /// Returns whether a terminal given this restoration can be handed the raw stream afterwards.
    ///
    /// The same question as [`Carried::complete`], with one member left out. A row clipped to a
    /// narrower window is not this question: a terminal narrower than the session is never handed
    /// the stream in the first place, so a restoration that clipped is one for an attachment that
    /// is already projected. Everything else a restoration could not carry does decide it, and each
    /// for its own reason: a pending wrap decides whether the next character wraps or replaces the
    /// last cell, a saved cursor decides where a restore goes, a title stack decides what a pop
    /// shows, an inactive buffer and its keyboard negotiation decide what a switch back reveals,
    /// and a soft-wrap marker decides what a selection copies, which section 8 requires to stay
    /// correct after a reconnection.
    #[must_use]
    pub const fn continues_the_stream(self) -> bool {
        self.inactive_rows == 0
            && self.other_saved_cursors == 0
            && self.title_stack == 0
            && self.soft_wraps == 0
            && !self.other_keyboard
            && self.keyboard_stack == 0
            && !self.pending_wrap
    }
}

/// One rendered restoration.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Restoration {
    /// The bytes that put a terminal into the state the operations described.
    pub bytes: Vec<u8>,
    /// What the translation could not carry.
    pub carried: Carried,
}

impl std::fmt::Debug for Restoration {
    /// How many bytes it holds and what it could not carry, never the bytes: they are the
    /// application's screen.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Restoration")
            .field("bytes", &self.bytes.len())
            .field("carried", &self.carried)
            .finish()
    }
}

/// Whether a restoration may change the terminal's keyboard protocols.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Keyboard {
    /// The session's keyboard state is installed, because this terminal said what it is and its
    /// own state was read before the attachment began, so it can be put back exactly.
    #[default]
    Install,
    /// Nothing about the keyboard is changed, because nobody was allowed to ask this terminal what
    /// it had negotiated and nothing else can put back what an install would take away.
    ///
    /// This is what an attachment that asked its terminal nothing is served: section 8's
    /// conservative profile is one that does not touch what it cannot restore. What the session
    /// holds is counted as something the restoration did not carry.
    Withhold,
}

/// What of the session's screen a restoration may carry.
///
/// Section 10's live-screen exception is exactly that: the currently visible screen, and never the
/// buffer that is not showing, the scrollback or the backing transcript. A caller whose authority
/// is that exception is served [`Scope::LiveScreen`], and the rows of the other buffer are counted
/// among what the restoration did not carry rather than painted into it.
///
/// A caller acting under a pairing grant that holds `session.view`, includes the live screen and
/// has a history bound of exactly zero is served the visible screen and the rows above it
/// ([`Scope::LiveScreenAndRowsAbove`]), and still never the buffer that is not showing. The history
/// filter's `screen_scope` is the one place that chooses it.
///
/// A caller acting under a share is served less: the screen as the share's issuer previewed it,
/// which is the text and how it is drawn ([`Scope::PreviewedScreen`]). The window title, the title
/// stack and the target of every link are behind that text and are not in the preview, so they are
/// not sent, whichever way the screen is carried.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    /// Everything the snapshot describes, including the buffer that is not showing.
    #[default]
    WholeScreen,
    /// The currently visible screen only.
    LiveScreen,
    /// The currently visible screen and the retained rows above it, and never the buffer that is
    /// not showing.
    LiveScreenAndRowsAbove,
    /// The currently visible screen as a share's issuer previewed it: its text and how it is
    /// drawn, and no title and no link target.
    PreviewedScreen,
}

impl Scope {
    /// Whether a caller served this scope is shown the buffer that is not showing.
    #[must_use]
    pub const fn shows_the_other_buffer(self) -> bool {
        matches!(self, Self::WholeScreen)
    }

    /// Whether a caller served this scope may place its window in the retained rows above the live
    /// screen of the buffer that is showing.
    #[must_use]
    pub const fn shows_the_rows_above(self) -> bool {
        matches!(self, Self::WholeScreen | Self::LiveScreenAndRowsAbove)
    }

    /// Whether a caller served this scope is told the titles and the link targets behind the
    /// screen's text.
    #[must_use]
    pub const fn names_titles_and_links(self) -> bool {
        !matches!(self, Self::PreviewedScreen)
    }
}

/// Renders a restoration for a terminal showing `viewport` of the canonical grid.
///
/// The viewport decides which canonical rows land on which screen lines and which columns are
/// shown, so a terminal smaller than the session sees the part it is looking at rather than a
/// wrapped approximation of the whole. `keyboard` decides whether this terminal's keyboard
/// protocols may be changed at all, and `scope` decides how much of the screen this caller's
/// authority reaches.
#[must_use]
pub fn render(
    operations: &[RestoreOp],
    viewport: Viewport,
    keyboard: Keyboard,
    scope: Scope,
) -> Restoration {
    let mut writer = Writer::new(viewport, keyboard);
    writer.scope = scope;
    // The rows of the buffer that is not showing are painted before the operations that carry them,
    // at the point the buffer that is showing makes it safe.
    writer.selected = operations
        .iter()
        .find_map(|operation| match operation {
            RestoreOp::SelectBuffer { buffer } => Some(*buffer),
            _ => None,
        })
        .unwrap_or(ActiveBuffer::Primary);
    writer.inactive = operations
        .iter()
        .filter_map(|operation| match operation {
            RestoreOp::PaintInactiveRow { row } => Some(row.clone()),
            _ => None,
        })
        .collect();
    // Two modes some terminals save with a cursor, so each save has to find the session's values.
    for (mode, held) in [
        (AUTOWRAP_MODE, &mut writer.autowrap),
        (REVERSE_VIDEO_MODE, &mut writer.reverse_video),
    ] {
        if let Some(enabled) = operations.iter().find_map(|operation| match operation {
            RestoreOp::SetMode { entry }
                if entry.kind == kr_term::modes::ModeKind::Dec && entry.mode == mode =>
            {
                Some(entry.enabled)
            }
            _ => None,
        }) {
            *held = enabled;
        }
    }
    // The session holds the mouse tracking as one state (at most one of the three modes is on), and
    // what is written is that one, found here and written where the first of the three is reached.
    // The operations come from this build's engine, which cannot hold two on, so there is no choice
    // to make between two; the projected display, which can read a screen from a worker of an
    // earlier build, takes the widest.
    let tracking_entries: Vec<_> = operations
        .iter()
        .filter_map(|operation| match operation {
            RestoreOp::SetMode { entry }
                if entry.kind == kr_term::modes::ModeKind::Dec
                    && MOUSE_TRACKING_MODES.contains(&entry.mode) =>
            {
                Some(entry)
            }
            _ => None,
        })
        .collect();
    if !tracking_entries.is_empty() {
        writer.mouse_tracking = Some(
            tracking_entries
                .iter()
                .find(|entry| entry.enabled)
                .map(|entry| entry.mode),
        );
    }
    // The mouse encoding is one state in the same way (at most one of 1005 and 1006 is on), found
    // here and written where the first of the two is reached. The later number is taken if a screen
    // holds both, which this build's engine does not produce.
    let encoding_entries: Vec<_> = operations
        .iter()
        .filter_map(|operation| match operation {
            RestoreOp::SetMode { entry }
                if entry.kind == kr_term::modes::ModeKind::Dec
                    && MOUSE_ENCODING_MODES.contains(&entry.mode) =>
            {
                Some(entry)
            }
            _ => None,
        })
        .collect();
    if !encoding_entries.is_empty() {
        writer.mouse_encoding = Some(
            encoding_entries
                .iter()
                .filter(|entry| entry.enabled)
                .map(|entry| entry.mode)
                .max(),
        );
    }
    for operation in operations {
        writer.apply(operation);
    }
    writer.finish()
}

/// The escape introducer.
const ESC: u8 = 0x1B;

/// DEC private mode 6, origin mode, which changes what every absolute address means.
const ORIGIN_MODE: u16 = 6;

/// DEC private mode 1048, which is a cursor save and restore rather than a state to be left in.
const CURSOR_SAVE_MODE: u16 = 1048;

/// DEC private mode 25, whether the cursor shows.
const CURSOR_VISIBLE_MODE: u16 = 25;

/// DEC private mode 7, autowrap.
const AUTOWRAP_MODE: u16 = 7;

/// DEC private mode 5, reverse video.
const REVERSE_VIDEO_MODE: u16 = 5;
/// The string terminator this writer uses, which every profile in the repertoire accepts.
const ST: &[u8] = b"\x1b\\";

struct Writer {
    out: Vec<u8>,
    viewport: Viewport,
    /// How much of the screen this caller's authority reaches.
    scope: Scope,
    active: ActiveBuffer,
    /// The buffer the restoration makes the one that is showing.
    selected: ActiveBuffer,
    /// The rendition the terminal is in, once this writer has put it in one.
    ///
    /// `None` until something sets it. A writer that assumed the terminal started plain would skip
    /// the first rendition when it happens to be the default one, and leave a row drawn in whatever
    /// the terminal already had.
    pen: Option<Rendition>,
    /// The hyperlink currently open, so a run does not reopen the one it is already inside.
    link: Option<Link>,
    /// True once the snapshot's own open hyperlink has been installed, so it is not closed again.
    link_is_the_snapshots: bool,
    /// The character sets the application had selected, held back until the rows are painted.
    charsets: Option<Charsets>,
    /// The rows of the buffer that is not showing, held back until the switch can be made.
    inactive: Vec<GridRow>,
    /// Whether this terminal's keyboard protocols may be changed at all.
    keyboard: Keyboard,
    /// The scroll region and the left and right margins, held back until the rows have been
    /// painted.
    ///
    /// Every row is addressed absolutely, and an absolute address means something different once
    /// margins and origin mode are in force. The screen is therefore painted with neither, and both
    /// are installed afterwards. The scroll region goes in with the cursor, which is the only thing
    /// whose position it then applies to. The left and right margins go in with the saved cursor,
    /// for the reason `install_left_right_margins` gives.
    margins: Option<Margins>,
    /// Whether the session's left and right margins have been written to this terminal.
    left_right_margins_written: bool,
    /// Whether the snapshot had origin mode set, held back for the same reason.
    origin_mode: bool,
    /// Whether the session has autowrap on, which the plain state writes before every save.
    autowrap: bool,
    /// Whether the session has reverse video on, which the plain state writes before every save.
    reverse_video: bool,
    /// The mouse tracking to install, held until the first of the three tracking modes is reached:
    /// `Some(None)` is tracking off, and `None` is nothing to write (no tracking mode is carried,
    /// or it has been written).
    mouse_tracking: Option<Option<u16>>,
    /// The mouse encoding to install, held until the first of the two encoding modes is reached:
    /// `Some(None)` is the default encoding, and `None` is nothing to write (no encoding mode is
    /// carried, or it has been written).
    mouse_encoding: Option<Option<u16>>,
    carried: Carried,
}

impl Writer {
    fn new(viewport: Viewport, keyboard: Keyboard) -> Self {
        Self {
            out: Vec::new(),
            viewport,
            scope: Scope::WholeScreen,
            active: ActiveBuffer::Primary,
            selected: ActiveBuffer::Primary,
            pen: None,
            link: None,
            link_is_the_snapshots: false,
            charsets: None,
            inactive: Vec::new(),
            margins: None,
            left_right_margins_written: false,
            origin_mode: false,
            autowrap: true,
            reverse_video: false,
            mouse_tracking: None,
            mouse_encoding: None,
            keyboard,
            carried: Carried::default(),
        }
    }

    fn finish(mut self) -> Restoration {
        // A link the snapshot had open stays open: the next character the application prints
        // belongs to it. A link this writer opened only to draw a run does not.
        if self.link.is_some() && !self.link_is_the_snapshots {
            self.close_link();
        }
        // Rows of the other buffer that no switch painted, because the operations never selected a
        // buffer, are what this restoration did not carry, not what it quietly left out.
        self.carried.inactive_rows = self
            .carried
            .inactive_rows
            .saturating_add(self.inactive.len());
        Restoration {
            bytes: self.out,
            carried: self.carried,
        }
    }

    fn apply(&mut self, operation: &RestoreOp) {
        match operation {
            // The plain state is written, never asked of the terminal's reset. A hard reset would
            // clear the scrollback the person can still scroll back through, a soft reset would
            // take the keyboard stack of some terminals with it, and the operations that follow
            // describe everything else completely.
            RestoreOp::ResetProjection { .. } => {
                self.save_plain_state_in_both_buffers();
                if self.selected == ActiveBuffer::Primary {
                    // The other buffer is painted from here, in the plain state, and that state is
                    // saved again: going into the other buffer saved a cursor, which the session
                    // has no counterpart of.
                    if !self.inactive.is_empty() {
                        self.paint_inactive_buffer();
                        self.save_plain_state();
                    }
                }
                self.erase(b"2J");
                self.csi(b"H");
            }
            // The canonical size belongs to the session, not to this terminal. A terminal is never
            // told to resize itself: a viewport shows the part of the grid it can, and a direct
            // attachment already is the canonical size.
            RestoreOp::SetDimensions { .. } => {}
            RestoreOp::SelectBuffer { buffer } => {
                self.active = *buffer;
                self.switch_buffer(*buffer == ActiveBuffer::Alternate);
                // Before the palette, the modes and everything else a switch could undo. A
                // restoration that shows the primary buffer has painted the other one by now.
                self.paint_inactive_buffer();
            }
            RestoreOp::SetPalette { palette } => self.palette(palette),
            RestoreOp::SetMode { entry } => {
                if entry.kind == kr_term::modes::ModeKind::Dec {
                    // The alternate-buffer modes are the buffer selection under another spelling,
                    // and that has already been made. Setting them again here would clear the
                    // buffer this restoration is about to paint.
                    if ALTERNATE_BUFFER_MODES.contains(&entry.mode) {
                        return;
                    }
                    // 1048 is not a mode a terminal can be left in: setting it saves the cursor and
                    // clearing it restores one, either of which would overwrite the pen, the
                    // character sets and the origin this restoration is installing. The saved
                    // cursor is installed by its own operation instead.
                    if entry.mode == CURSOR_SAVE_MODE {
                        return;
                    }
                    // Origin mode changes what every absolute address afterwards means, and
                    // enabling it homes the cursor. It is installed with the margins, after the
                    // rows are painted.
                    if entry.mode == ORIGIN_MODE {
                        self.origin_mode = entry.enabled;
                        return;
                    }
                    // Whether the cursor shows is the cursor's own operation, which comes last,
                    // so that nobody watches it travel across the repaint.
                    if entry.mode == CURSOR_VISIBLE_MODE {
                        return;
                    }
                    // The three mouse tracking modes are one setting on a terminal, so they are
                    // written together, where the first of them is reached: all three reset, then
                    // the one that is on set. A terminal's own tracking is not known at this point,
                    // so the resets are written even for a state with none on, and written one by
                    // one in the order they are carried, the reset of a mode that is off would turn
                    // off the one that is on.
                    if MOUSE_TRACKING_MODES.contains(&entry.mode) {
                        if let Some(tracking) = self.mouse_tracking.take() {
                            for mode in MOUSE_TRACKING_MODES {
                                self.csi(format!("?{mode}l").as_bytes());
                            }
                            if let Some(mode) = tracking {
                                self.csi(format!("?{mode}h").as_bytes());
                            }
                        }
                        return;
                    }
                    // The mouse encoding modes are one setting on a terminal too: the last one set
                    // is in force and a reset returns the default. They are written together, where
                    // the first of them is reached, as a reset of both (a terminal's own encoding is
                    // not known at this point, and xterm resets only the one that is in force) and
                    // then the one that is on. Written one by one in the order they are carried,
                    // 1006 would come after 1005 whichever of them the application set last. Only
                    // the two modes the session tracks are written: a restoration asks a terminal
                    // for nothing outside the profile, and the session never puts a terminal into
                    // any other encoding.
                    if MOUSE_ENCODING_MODES.contains(&entry.mode) {
                        if let Some(encoding) = self.mouse_encoding.take() {
                            for mode in MOUSE_ENCODING_MODES {
                                self.csi(format!("?{mode}l").as_bytes());
                            }
                            if let Some(mode) = encoding {
                                self.csi(format!("?{mode}h").as_bytes());
                            }
                        }
                        return;
                    }
                }
                let prefix: &[u8] = match entry.kind {
                    kr_term::modes::ModeKind::Ansi => b"",
                    kr_term::modes::ModeKind::Dec => b"?",
                };
                let suffix: &[u8] = if entry.enabled { b"h" } else { b"l" };
                let mut body = prefix.to_vec();
                body.extend_from_slice(entry.mode.to_string().as_bytes());
                body.extend_from_slice(suffix);
                self.csi(&body);
            }
            RestoreOp::SetKeypad { application } => {
                self.out.push(ESC);
                self.out.push(if *application { b'=' } else { b'>' });
            }
            RestoreOp::SetKeyboard { keyboard } => self.keyboard(keyboard),
            RestoreOp::SetTabStops { columns } => self.tab_stops(columns),
            // Held back with the margins. The rows carry canonical text, and a character set the
            // application selected afterwards would redraw that text as something else: an `q`
            // printed before DEC line drawing was selected is the letter, not a horizontal line.
            RestoreOp::SetCharsets { charsets } => self.charsets = Some(charsets.clone()),
            // Held back until the rows are painted; see the field's own note.
            RestoreOp::SetMargins { margins } => self.margins = Some(*margins),
            // Already taken: the rows of the buffer that is not showing are painted in one run at
            // the switch to the buffer that is, so the screen this restoration is drawing is never
            // left half drawn while the other one is filled.
            RestoreOp::PaintInactiveRow { .. } => {}
            RestoreOp::PaintRow { row } => self.paint(row),
            // Inert metadata. The runs of each row carry the link they belong to, and this writer
            // opens and closes it around them, so a terminal already has every range this names.
            RestoreOp::RecordHyperlink { .. } => {}
            RestoreOp::SetTitle { title, stack } => {
                // The stack stays virtual. Pushing it onto the terminal's own would grow that stack
                // by its whole depth on every repaint, and could evict a title the person's
                // terminal had saved for itself.
                self.carried.title_stack += stack.len();
                // The recipient of a share is told no title: the preview its issuer saw is the
                // text.
                if self.scope.names_titles_and_links() {
                    self.osc(b"1", title.icon.as_bytes());
                    self.osc(b"2", title.window.as_bytes());
                }
            }
            RestoreOp::SetRendition { rendition } => self.rendition(*rendition),
            RestoreOp::SetHyperlink { link } => {
                match link {
                    Some(link) => self.open_link(link),
                    None => {
                        if self.link.is_some() {
                            self.close_link();
                        }
                    }
                }
                // Whatever this leaves open is the link the application has open, so the next
                // character it prints belongs to it and this writer does not close it again.
                self.link_is_the_snapshots = link.is_some();
            }
            RestoreOp::SetSavedCursor { cursor } => self.saved_cursor(cursor),
            RestoreOp::SetCursor { cursor } => self.cursor(*cursor),
        }
    }

    /// Puts the terminal in the plain state a restoration draws under, and leaves the cursor at
    /// home with the cursor hidden.
    ///
    /// Every part of that state is written. None of it is left to a terminal's soft reset, which
    /// terminals disagree about. xterm resets origin mode, the scroll region, the character sets
    /// and the saved cursor of the buffer that shows. Alacritty, Ghostty, tmux and GNU screen
    /// ignore it, so a restoration that depended on it would draw into origin mode, a region or a
    /// character set an earlier application left behind. foot leaves origin mode and every saved
    /// cursor as they were. kitty and foot also empty the keyboard stack, and foot the title
    /// stack, which are the person's own and not the session's to take.
    ///
    /// The cursor is hidden first, so nobody watches it travel. The rendition and the link are the
    /// plain ones, origin mode and left and right margins are off, the scroll region is the whole
    /// screen, `G0` and `G1` are ASCII with `G0` in use, and the cursor shape is the default.
    /// Autowrap and reverse video are the session's own, because kitty saves both with the cursor
    /// and a restore of that cursor would put back the values an earlier application left. The
    /// cursor then goes home, which also ends a pending wrap.
    fn plain_state(&mut self) {
        self.csi(b"?25l");
        self.csi(b"0m");
        self.pen = Some(Rendition::default());
        self.close_link();
        self.csi(b"?6l");
        self.csi(b"?69l");
        self.csi(b"r");
        self.csi(if self.autowrap { b"?7h" } else { b"?7l" });
        self.csi(if self.reverse_video { b"?5h" } else { b"?5l" });
        self.out.extend_from_slice(b"\x1b(B\x1b)B\x0f");
        self.csi(b"0 q");
        self.csi(b"H");
    }

    /// Puts the terminal in the plain state and saves the cursor, in the buffer that is showing.
    ///
    /// What `DECSC` saves is what a `DECRC` with no save of the application's in between puts
    /// back, and a session that has saved no cursor puts back the plain state at home. That is the
    /// position, the rendition, the character sets and origin mode on most terminals, and the
    /// shape on a few. It is not the scroll region, the margin mode or whether the cursor shows.
    /// Saving it is also what makes a terminal that keeps a saved cursor through everything else,
    /// or ignores the soft reset, hold the session's cursor and not an earlier application's.
    fn save_plain_state(&mut self) {
        self.plain_state();
        self.out.push(ESC);
        self.out.push(b'7');
    }

    /// Saves the plain state in both buffers' saved cursors, and leaves the primary buffer showing.
    ///
    /// The terminal can be showing either buffer when a restoration begins, and the one it is not
    /// showing can hold a cursor an earlier application saved there, which the session knows
    /// nothing of: a restore that comes before any save of the application's would go where that
    /// cursor was. So the state is saved where the terminal stands, in the alternate buffer and
    /// then in the primary one, which leaves both saved cursors plain whichever buffer it started
    /// in. A terminal that keeps one saved cursor for both buffers holds the last of them, and a
    /// terminal that has no alternate buffer, or does not switch to it, holds the same state three
    /// times.
    fn save_plain_state_in_both_buffers(&mut self) {
        self.save_plain_state();
        self.switch_buffer(true);
        self.save_plain_state();
        self.switch_buffer(false);
        self.save_plain_state();
    }

    /// Writes one switch between the buffers, and forgets what this writer knew of the pen and the
    /// open hyperlink.
    ///
    /// A switch changes the terminal under the writer. Entering saves the cursor and leaving
    /// restores it, and the cursor a terminal saves can hold the pen and the hyperlink the
    /// application left in force: some terminals give back at the switch a link the saved cursor
    /// held, in the buffer the writer did not write the plain state in. So the pen is unknown after
    /// a switch, as it is at the start, and the link is closed again rather than assumed closed: a
    /// link this writer did not open would otherwise attach to the next cells drawn.
    fn switch_buffer(&mut self, alternate: bool) {
        self.csi(if alternate { b"?1049h" } else { b"?1049l" });
        self.pen = None;
        self.close_link();
    }

    /// Writes one CSI sequence.
    fn csi(&mut self, body: &[u8]) {
        self.out.push(ESC);
        self.out.push(b'[');
        self.out.extend_from_slice(body);
    }

    /// Writes one erase, in the plain rendition.
    ///
    /// A terminal erases with the pen it holds, and whatever run was drawn last would otherwise
    /// colour, underline or reverse every cell the erase empties. Every erase this writer makes goes
    /// through here, so none can.
    fn erase(&mut self, body: &[u8]) {
        self.rendition(Rendition::default());
        self.csi(body);
    }

    /// Writes one OSC command, terminated with ST.
    ///
    /// The payload is the engine's own state, never a byte a caller supplied, but a control
    /// character inside a string would end the command early and leave the rest as screen text, so
    /// they are dropped rather than passed on.
    fn osc(&mut self, number: &[u8], payload: &[u8]) {
        osc_into(&mut self.out, number, payload);
    }

    /// Writes one OSC command that carries no parameter at all.
    ///
    /// A command with an empty parameter and one with no parameter are two different commands:
    /// `OSC 104` with nothing after it resets every indexed colour, and `OSC 104 ;` asks about an
    /// index that is not there.
    fn osc_bare(&mut self, number: &[u8]) {
        self.out.push(ESC);
        self.out.push(b']');
        self.out.extend_from_slice(number);
        self.out.extend_from_slice(ST);
    }

    fn palette(&mut self, palette: &PaletteSnapshot) {
        // Every indexed colour goes back to the terminal's own default first. Applying only the
        // session's overrides would leave an index this terminal had been given earlier and the
        // session has since put back, because a colour that matches the default is not an override
        // and so says nothing at all.
        self.osc_bare(b"104");
        for (index, colour) in &palette.overrides {
            let mut body = index.to_string().into_bytes();
            body.push(b';');
            body.extend_from_slice(&rgb_specification(*colour));
            self.osc(b"4", &body);
        }
        self.osc(b"10", &rgb_specification(palette.foreground));
        self.osc(b"11", &rgb_specification(palette.background));
        self.osc(b"12", &rgb_specification(palette.cursor));
        self.osc(b"13", &rgb_specification(palette.pointer_foreground));
        self.osc(b"14", &rgb_specification(palette.pointer_background));
        self.osc(b"17", &rgb_specification(palette.selection_background));
        self.osc(b"19", &rgb_specification(palette.selection_foreground));
    }

    fn keyboard(&mut self, keyboard: &KeyboardSnapshot) {
        let (kitty, other) = match self.active {
            ActiveBuffer::Primary => (&keyboard.primary, &keyboard.alternate),
            ActiveBuffer::Alternate => (&keyboard.alternate, &keyboard.primary),
        };
        if self.keyboard == Keyboard::Withhold {
            // Nobody was allowed to ask this terminal what it had negotiated, so nothing here
            // changes it: a level or a flag installed now could not be put back, and a person left
            // in an encoding their shell does not expect is the failure they cannot work around.
            // What the session holds is counted as something this restoration did not carry. An
            // attachment that declared no terminal is never handed the stream whatever is counted,
            // because it is shown a projection for having no profile.
            if keyboard.modify_other_keys != 0
                || kitty.flags.is_some()
                || other.flags.is_some()
                || !other.stack.is_empty()
            {
                self.carried.other_keyboard = true;
            }
            self.carried.keyboard_stack += kitty.stack.len();
            return;
        }
        let mut body = b">".to_vec();
        body.extend_from_slice(b"4;");
        body.extend_from_slice(keyboard.modify_other_keys.to_string().as_bytes());
        body.push(b'm');
        self.csi(&body);
        // The other buffer's negotiation has no sequence that installs it without switching to that
        // buffer, which a restoration must not do.
        if other.flags.is_some() || !other.stack.is_empty() {
            self.carried.other_keyboard = true;
        }
        // What is installed is the flags in force, and nothing else. The terminal's keyboard stack
        // is not this session's: the attachment that borrowed the terminal saved its owner's own
        // negotiation there before any of this arrived, and emptying it or pushing onto it would
        // take that away or bury it. A stack the session holds is therefore counted as something
        // this restoration did not carry, which is what keeps such an attachment projected rather
        // than handed the stream with a stack it would pop into somebody else's state.
        // The flags are always installed, including none of them. A terminal reached by a
        // restoration is not a terminal that started empty: what an earlier application negotiated
        // there stays in force until something says otherwise, and a session whose own flags are
        // none would otherwise leave the application reading an encoding it never asked for.
        let mut set = b"=".to_vec();
        set.extend_from_slice(kitty.flags.unwrap_or(0).to_string().as_bytes());
        set.extend_from_slice(b";1u");
        self.csi(&set);
        self.carried.keyboard_stack += kitty.stack.len();
    }

    fn tab_stops(&mut self, columns: &[u32]) {
        self.csi(b"3g");
        for column in columns {
            if *column < self.viewport.left_col
                || *column >= self.viewport.left_col.saturating_add(self.viewport.cols)
            {
                continue;
            }
            let screen = column - self.viewport.left_col;
            self.move_to(0, screen);
            self.out.push(ESC);
            self.out.push(b'H');
        }
    }

    /// Writes the character-set designations and the shift state.
    ///
    /// Rows are painted before this runs, under the plain state the restoration wrote, which is
    /// ASCII in both sets with the shift-out inactive, which is what canonical text is.
    fn charsets(&mut self, charsets: &Charsets) {
        self.designations(&Designations {
            g0: charsets.g0.clone(),
            g1: charsets.g1.clone(),
        });
        self.out.push(if charsets.shift_out { 0x0E } else { 0x0F });
    }

    /// Writes the character-set designations, leaving the locking shift as it is.
    fn designations(&mut self, designations: &Designations) {
        if let Some(byte) = designation(&designations.g0) {
            self.out.push(ESC);
            self.out.push(b'(');
            self.out.push(byte);
        }
        if let Some(byte) = designation(&designations.g1) {
            self.out.push(ESC);
            self.out.push(b')');
            self.out.push(byte);
        }
    }

    fn paint(&mut self, row: &GridRow) {
        let Some(line) = self.line_of(row.stable_id) else {
            return;
        };
        self.move_to(line, 0);
        // The row is drawn from an empty line, so a shorter row does not leave the tail of
        // whatever the terminal had there before.
        self.erase(b"K");
        let mut clipped = false;
        for run in &row.runs {
            clipped |= self.run(run);
        }
        if clipped {
            self.carried.clipped_rows += 1;
        }
        // A row the application wrapped is drawn as a row of its own, because a terminal has no
        // sequence that marks one. Copying it will produce two lines rather than one.
        if row.soft_wrapped {
            self.carried.soft_wraps += 1;
        }
    }

    fn run(&mut self, run: &Run) -> bool {
        let Some(column) = self.column_of(run.column) else {
            // The run begins to the right of the window. Nothing of it is shown, and the row it
            // belongs to is reported as clipped.
            return run.column >= self.viewport.left_col;
        };
        // What the window has room for, in cells. Drawing a run wider than that would wrap into
        // the row below and, on the last row, scroll the screen this restoration is drawing.
        let room = self.viewport.cols.saturating_sub(column);
        let (text, clipped) = clip_to_cells(&run.text, room as usize);
        if text.is_empty() {
            return clipped;
        }
        self.move_to_column(column);
        self.rendition(run.rendition);
        match run.hyperlink.as_ref() {
            Some(link) => self.open_link(link),
            None => {
                if self.link.is_some() {
                    self.close_link();
                }
            }
        }
        // Control characters cannot appear in a run: the grid holds graphemes, not bytes. Dropping
        // anything below the space keeps that true of this writer as well, so no row can carry a
        // sequence back into the stream it was parsed out of.
        self.out.extend(
            text.chars()
                .filter(|character| !character.is_control())
                .flat_map(|character| {
                    let mut buffer = [0_u8; 4];
                    character.encode_utf8(&mut buffer).as_bytes().to_vec()
                }),
        );
        clipped
    }

    fn rendition(&mut self, rendition: Rendition) {
        if self.pen == Some(rendition) {
            return;
        }
        // One reset and then the whole rendition, rather than the difference. A difference would
        // be shorter and would also depend on the terminal agreeing about what the previous
        // rendition left set, which is exactly the assumption a restoration exists to avoid.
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
            UnderlineStyle::None => {}
            UnderlineStyle::Single => parameters.push("4".to_owned()),
            UnderlineStyle::Double => parameters.push("21".to_owned()),
            UnderlineStyle::Curly => parameters.push("4:3".to_owned()),
            UnderlineStyle::Dotted => parameters.push("4:4".to_owned()),
            UnderlineStyle::Dashed => parameters.push("4:5".to_owned()),
        }
        match rendition.blink {
            Blink::None => {}
            Blink::Slow => parameters.push("5".to_owned()),
            Blink::Rapid => parameters.push("6".to_owned()),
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
            VerticalPosition::Baseline => {}
            VerticalPosition::Superscript => parameters.push("73".to_owned()),
            VerticalPosition::Subscript => parameters.push("74".to_owned()),
        }
        if let Some(parameter) = colour_parameter(rendition.foreground, 30, 90, 38) {
            parameters.push(parameter);
        }
        if let Some(parameter) = colour_parameter(rendition.background, 40, 100, 48) {
            parameters.push(parameter);
        }
        if let Colour::Direct(rgb) = rendition.underline_colour {
            parameters.push(format!("58:2::{}:{}:{}", rgb.r, rgb.g, rgb.b));
        } else if let Colour::Indexed(index) = rendition.underline_colour {
            parameters.push(format!("58:5:{index}"));
        }
        let mut body = parameters.join(";").into_bytes();
        body.push(b'm');
        self.csi(&body);
        self.pen = Some(rendition);
    }

    /// Opens `link`, with the parameters that make it the link it is, unless it is the one already
    /// open. Two links to one target stay two on the terminal that is drawn into.
    ///
    /// Every link a restoration opens is opened here, and the recipient of a share is given the
    /// text of a link and never its target.
    fn open_link(&mut self, link: &Link) {
        if !self.scope.names_titles_and_links() || self.link.as_ref() == Some(link) {
            return;
        }
        self.osc(b"8", link.payload().as_bytes());
        self.link = Some(link.clone());
    }

    fn close_link(&mut self) {
        self.osc(b"8", b";");
        self.link = None;
    }

    fn saved_cursor(&mut self, cursor: &SavedCursor) {
        // `DECSC` saves the state of the buffer that is showing, so the other buffer's saved cursor
        // has no sequence that installs it. It is reported rather than approximated.
        if cursor.buffer != self.active {
            self.carried.other_saved_cursors += 1;
            return;
        }
        let Some(line) = self.line_of_row(cursor.row) else {
            self.carried.other_saved_cursors += 1;
            return;
        };
        let Some(column) = self.column_of(cursor.col) else {
            self.carried.other_saved_cursors += 1;
            return;
        };
        // What can be installed is installed below. A wrap the cursor was saved with is not: this
        // restoration sets none, and Terminal.app and iTerm2 give a restored cursor no wrap in any
        // case, where xterm gives back only a wrap that was pending when it saved the cursor.
        if cursor.pending_wrap {
            self.carried.pending_wrap = true;
        }
        let restore_pen = self.pen.unwrap_or_default();
        let restore_link = self.link.clone();
        self.csi(if cursor.origin_mode { b"?6h" } else { b"?6l" });
        // `DECSC` saves the designations and the locking shift together, so both are put in force
        // for the save. The shift the screen is drawn with is written last, by the cursor.
        self.designations(&cursor.charsets);
        self.out.push(if cursor.shift_out { 0x0E } else { 0x0F });
        self.rendition(cursor.rendition);
        match cursor.hyperlink.as_ref() {
            Some(link) => self.open_link(link),
            None => {
                if self.link.is_some() {
                    self.close_link();
                }
            }
        }
        let mut style = cursor.style.to_string().into_bytes();
        style.extend_from_slice(b" q");
        self.csi(&style);
        self.move_to(line, column);
        self.out.push(ESC);
        self.out.push(b'7');
        // With the saved state still in force, for the reason `install_left_right_margins` gives.
        self.install_left_right_margins();
        // Everything the save disturbed is put back, so the operations that follow describe the
        // screen rather than the pen this one happened to leave behind.
        self.rendition(restore_pen);
        match restore_link {
            Some(link) => self.open_link(&link),
            None => {
                if self.link.is_some() {
                    self.close_link();
                }
            }
        }
        // Origin mode was set for the save and is the session's own again only through `cursor`,
        // which turns it on when the session has it on. A terminal left in origin mode here would
        // read every absolute address after the restoration relative to the scroll region.
        if cursor.origin_mode {
            self.csi(b"?6l");
        }
    }

    fn cursor(&mut self, cursor: CursorState) {
        // Everything the rows had to be painted without goes in here: the character sets the text
        // would have been drawn through, and the scroll region and origin mode that would have
        // moved every absolute address.
        //
        // Where the restoration installed no saved cursor for the buffer that is showing, the left
        // and right margins are written here, over the plain cursor the buffer holds, and before
        // the character sets so that the plain state does not undo them.
        self.install_left_right_margins_over_the_plain_cursor();
        if let Some(charsets) = self.charsets.take() {
            self.charsets(&charsets);
        }
        let margins = self.margins.take();
        if let Some(margins) = margins {
            self.install_scroll_region(margins);
        }
        if self.origin_mode {
            // Enabling origin mode homes the cursor, so it happens before the cursor is placed and
            // the placement is then expressed in the origin's own coordinates.
            self.csi(b"?6h");
        }
        let mut style = cursor.style.to_string().into_bytes();
        style.extend_from_slice(b" q");
        self.csi(&style);
        let placed = match (self.line_of_row(cursor.row), self.column_of(cursor.col)) {
            (Some(line), Some(column)) => {
                // A pending wrap is not reproduced here. Every cursor movement clears one, and
                // printing into the last column sets one. The margins and the origin home the
                // cursor, so that print would have to come after them, through whatever pen and
                // character sets are then in force, and no measurement shows that the terminals
                // keep a wrap through the changes that would follow it. So it is reported rather
                // than approximated: the next character an application prints overwrites the last
                // column instead of going to the next row.
                if cursor.pending_wrap {
                    self.carried.pending_wrap = true;
                }
                let (line, column) = if self.origin_mode {
                    let top = margins.map_or(0, |margins| margins.top);
                    let left = margins.map_or(0, |margins| margins.left);
                    (line.saturating_sub(top), column.saturating_sub(left))
                } else {
                    (line, column)
                };
                self.move_to(line, column);
                true
            }
            // The cursor is outside the window this terminal is looking at. Leaving it visible
            // wherever the last row happened to end would show a cursor that is not the session's.
            _ => false,
        };
        // Visibility comes last, so the person never watches a cursor travel across a repaint.
        self.csi(if cursor.visible && placed {
            b"?25h"
        } else {
            b"?25l"
        });
    }

    /// Paints the buffer that is not showing, by switching to it and back.
    ///
    /// Entering through `?1049` clears the buffer it enters and leaving keeps it, so the other buffer
    /// is empty when its rows are painted and holds them afterwards. It saves the cursor going in
    /// and restores it coming out. When the alternate buffer is the one that is showing, the way
    /// back into it saves the cursor too, and a later `?1049l` from the application restores that,
    /// so the terminal is put in the plain state first: whatever painting the other buffer's rows
    /// left in the pen and at the cursor is not what the application saved.
    fn paint_inactive_buffer(&mut self) {
        if self.inactive.is_empty() {
            return;
        }
        let rows = std::mem::take(&mut self.inactive);
        if !self.scope.shows_the_other_buffer() {
            // Outside this caller's authority. The rows are counted among what the restoration did
            // not carry, which is the same accounting a row a byte stream cannot paint gets: what
            // the screen holds and the caller was not shown is never silently dropped.
            self.carried.inactive_rows = self.carried.inactive_rows.saturating_add(rows.len());
            return;
        }
        let active = self.active;
        let window = self.viewport;
        // Into the other buffer. Switching resets the pen on the terminals this profile is written
        // against, so this writer's idea of what the terminal is in goes with it, in both
        // directions.
        if active == ActiveBuffer::Primary {
            // What the switch saves for the buffer that is showing: the default cursor shape.
            self.csi(b"0 q");
        }
        self.switch_buffer(active == ActiveBuffer::Primary);
        self.active = match active {
            ActiveBuffer::Primary => ActiveBuffer::Alternate,
            ActiveBuffer::Alternate => ActiveBuffer::Primary,
        };
        self.csi(b"H");
        self.erase(b"2J");
        // The other buffer's rows have their own stable identifiers, which are not the active
        // buffer's: anchoring them on the active window's top row would place them somewhere else
        // entirely, or nowhere at all.
        if let Some(first) = rows.first() {
            self.viewport = Viewport {
                top_row: first.stable_id,
                ..window
            };
        }
        for row in &rows {
            self.paint(row);
        }
        self.viewport = window;
        // A link the last row left open is closed before the switch, which would otherwise carry it
        // into the state the switch saves or restores.
        if self.link.is_some() {
            self.close_link();
        }
        if active == ActiveBuffer::Alternate {
            // The switch back into the alternate buffer saves the cursor: the plain pen, the
            // default shape, and the cursor at home.
            self.rendition(Rendition::default());
            self.csi(b"0 q");
            self.csi(b"H");
        }
        // And back, before anything of the active buffer is drawn.
        self.switch_buffer(active == ActiveBuffer::Alternate);
        self.active = active;
    }

    /// Sets the scroll region the session has.
    fn install_scroll_region(&mut self, margins: Margins) {
        let mut vertical = (margins.top.saturating_add(1)).to_string().into_bytes();
        vertical.push(b';');
        vertical.extend_from_slice((margins.bottom.saturating_add(1)).to_string().as_bytes());
        vertical.push(b'r');
        self.csi(&vertical);
    }

    /// The left and right margins the session has, when they are not the whole width and have not
    /// been written yet.
    ///
    /// A session that never set them has them at the full width, and enabling the mode for that
    /// would change nothing while leaving a mode set that the snapshot did not have set.
    fn left_right_margins_to_write(&self) -> Option<Margins> {
        self.margins.filter(|margins| {
            !self.left_right_margins_written
                && (margins.left > 0 || margins.right.saturating_add(1) < self.viewport.cols)
        })
    }

    /// Writes the session's left and right margins, with the mode that enables them.
    ///
    /// The sequence that sets them, `CSI Pl;Pr s`, saves the cursor on Alacritty, foot, tmux and
    /// GNU screen, which have no margin mode: they read it as they read `ESC 7` and put the cursor
    /// into the slot that writes. kitty, which has none either, ignores it with parameters, and
    /// xterm, WezTerm and Ghostty take it as margins once the mode is set. So it is written while
    /// the state the saved cursor holds is still in force, and on a terminal that reads it as a
    /// save it saves that same cursor again. Written anywhere else it would replace the cursor the
    /// session saved with wherever the cursor happened to be.
    fn install_left_right_margins(&mut self) {
        let Some(margins) = self.left_right_margins_to_write() else {
            return;
        };
        self.csi(b"?69h");
        let mut horizontal = (margins.left.saturating_add(1)).to_string().into_bytes();
        horizontal.push(b';');
        horizontal.extend_from_slice((margins.right.saturating_add(1)).to_string().as_bytes());
        horizontal.push(b's');
        self.csi(&horizontal);
        self.left_right_margins_written = true;
    }

    /// Writes the left and right margins that no saved cursor of the buffer that is showing
    /// carried, over the plain cursor that buffer holds.
    ///
    /// The plain state is written and saved again first, so that a terminal that reads the
    /// sequence as a save of the cursor saves the plain cursor and not wherever the cursor stands
    /// after the rows.
    /// What that disturbs is put back: the rendition and the link the session has open.
    fn install_left_right_margins_over_the_plain_cursor(&mut self) {
        if self.left_right_margins_to_write().is_none() {
            return;
        }
        let restore_pen = self.pen.unwrap_or_default();
        let restore_link = self.link.clone();
        self.save_plain_state();
        self.install_left_right_margins();
        self.rendition(restore_pen);
        if let Some(link) = restore_link {
            self.open_link(&link);
        }
    }

    /// Returns the screen line one canonical row lands on, when the viewport shows it.
    fn line_of(&self, stable_id: i64) -> Option<u32> {
        let offset = stable_id.checked_sub(self.viewport.top_row)?;
        let line = u32::try_from(offset).ok()?;
        (line < self.viewport.rows).then_some(line)
    }

    /// Returns the screen line one row *of the visible page* lands on.
    ///
    /// A cursor row is counted from the top of the page rather than by stable identifier, which is
    /// what the engine's own cursor state carries.
    fn line_of_row(&self, row: u32) -> Option<u32> {
        (row < self.viewport.rows).then_some(row)
    }

    /// Returns the screen column one canonical column lands on, when the viewport shows it.
    fn column_of(&self, column: u32) -> Option<u32> {
        let offset = column.checked_sub(self.viewport.left_col)?;
        (offset < self.viewport.cols).then_some(offset)
    }

    fn move_to(&mut self, line: u32, column: u32) {
        let mut body = (line.saturating_add(1)).to_string().into_bytes();
        body.push(b';');
        body.extend_from_slice((column.saturating_add(1)).to_string().as_bytes());
        body.push(b'H');
        self.csi(&body);
    }

    fn move_to_column(&mut self, column: u32) {
        let mut body = (column.saturating_add(1)).to_string().into_bytes();
        body.push(b'G');
        self.csi(&body);
    }
}

/// Returns the SGR parameter one colour needs, or `None` for the session default.
fn colour_parameter(colour: Colour, base: u8, bright: u8, extended: u8) -> Option<String> {
    match colour {
        Colour::Default => None,
        Colour::Indexed(index) if index < 8 => Some((base + index).to_string()),
        Colour::Indexed(index) if index < 16 => Some((bright + (index - 8)).to_string()),
        Colour::Indexed(index) => Some(format!("{extended}:5:{index}")),
        Colour::Direct(rgb) => Some(format!("{extended}:2::{}:{}:{}", rgb.r, rgb.g, rgb.b)),
    }
}

/// Returns the `rgb:` specification an OSC colour command carries.
fn rgb_specification(colour: Rgb) -> Vec<u8> {
    format!("rgb:{:02x}/{:02x}/{:02x}", colour.r, colour.g, colour.b).into_bytes()
}

/// Returns as much of `text` as fits in `room` cells, and whether anything was left out.
///
/// The grid's own width model decides how many cells a grapheme occupies, so a wide character is
/// never split in half: a cell that would be cut leaves the character out instead of drawing a
/// half of it that the terminal would place somewhere of its own choosing.
fn clip_to_cells(text: &str, room: usize) -> (&str, bool) {
    if room == 0 {
        return ("", !text.is_empty());
    }
    if kr_term::unicode::cells_for(text) <= room {
        return (text, false);
    }
    let mut end = 0;
    let mut used = 0;
    for (offset, character) in text.char_indices() {
        let width = kr_term::unicode::cells_for(character.encode_utf8(&mut [0_u8; 4]));
        if used + width > room {
            break;
        }
        used += width;
        end = offset + character.len_utf8();
    }
    (&text[..end], true)
}

/// Returns the DEC designation byte of one character set the engine named.
///
/// The engine reports the grid library's own names. They are the three sets the kr-vt/1 profile
/// implements, and each has exactly one designation byte in the `SCS` sequences. A name this build
/// does not know is not guessed at: the designation is left alone and the run is drawn under
/// whatever the terminal already had, which is what the snapshot's own text already assumes.
const fn designation(name: &str) -> Option<u8> {
    match name.as_bytes() {
        b"Ascii" => Some(b'B'),
        b"Uk" => Some(b'A'),
        b"DecLineDrawing" => Some(b'0'),
        _ => None,
    }
}

/// Returns the bytes one side effect takes when its destination is a terminal.
///
/// The engine decodes a side effect rather than passing its bytes on, because deciding where it
/// goes means understanding what it asks for. Sending it to the one attachment that holds the
/// input lease therefore means writing it again, in the profile's own spelling rather than
/// whatever the application happened to use. Two consequences follow and both are wanted: a
/// sequence a terminal would not have understood becomes one it will, and nothing a terminal was
/// never meant to see can travel through here, because only the kinds below have a spelling at
/// all.
///
/// A clipboard *read* has none. The engine answers it, from the session rather than from whichever
/// terminal happens to be attached, so there is nothing to forward.
#[must_use]
pub fn side_effect(kind: &SideEffectKind) -> Option<Vec<u8>> {
    match kind {
        SideEffectKind::Bell => Some(vec![0x07]),
        SideEffectKind::ClipboardWrite { selection, content } => {
            let mut body = b";".to_vec();
            body.insert(0, selection_byte(*selection));
            body.extend_from_slice(base64(content).as_bytes());
            let mut out = Vec::new();
            osc_into(&mut out, b"52", &body);
            Some(out)
        }
        SideEffectKind::Notification {
            title,
            body,
            id,
            urgency,
            display,
        } => {
            // OSC 99 rather than OSC 777, because it is the spelling that carries everything the
            // application said: the identifier that groups and replaces a notification, the
            // urgency, and the condition under which it asked to be shown. OSC 777 has fields for
            // none of those, so converting to it would quietly turn a notification meant only for
            // an unfocused session into an unconditional one, and would leave an identifier to be
            // used as a title.
            let mut metadata: Vec<String> = Vec::new();
            if let Some(id) = id {
                metadata.push(format!("i={id}"));
            }
            metadata.push(format!(
                "u={}",
                match urgency {
                    NotificationUrgency::Low => 0,
                    NotificationUrgency::Normal => 1,
                    NotificationUrgency::Critical => 2,
                }
            ));
            metadata.push(
                match display {
                    NotificationDisplay::Always => "o=always",
                    NotificationDisplay::Unfocused => "o=unfocused",
                    NotificationDisplay::Invisible => "o=invisible",
                }
                .to_owned(),
            );
            let common = metadata.join(":");
            let mut out = Vec::new();
            // A title and a body are two payloads of one notification, and a payload longer than
            // the protocol's own bound is sent in parts. Only the very last one is marked complete,
            // because that is what tells the terminal the notification is whole.
            if let Some(title) = title {
                notification_payload(&mut out, &common, "title", title, false);
            }
            notification_payload(&mut out, &common, "body", body, true);
            Some(out)
        }
        SideEffectKind::Progress { progress } => {
            let (state, value) = match progress {
                Progress::None => (0_u8, 0_u8),
                Progress::Percent(percent) => (1, *percent),
                Progress::Error(percent) => (2, *percent),
                Progress::Indeterminate => (3, 0),
                Progress::Paused(percent) => (4, *percent),
            };
            let mut payload = b"4;".to_vec();
            payload.extend_from_slice(state.to_string().as_bytes());
            payload.push(b';');
            payload.extend_from_slice(value.to_string().as_bytes());
            let mut out = Vec::new();
            osc_into(&mut out, b"9", &payload);
            Some(out)
        }
        SideEffectKind::ClipboardRead { .. } => None,
    }
}

/// The largest payload one OSC 99 message carries.
const MAX_NOTIFICATION_PAYLOAD: usize = 2048;

/// Writes one notification payload, in as many messages as its length needs.
fn notification_payload(out: &mut Vec<u8>, common: &str, kind: &str, text: &str, last: bool) {
    // Split on character boundaries, not on bytes: half of a character is not a shorter payload,
    // it is an invalid one, and a terminal decoding it shows a replacement where the application
    // wrote a letter.
    let mut pieces: Vec<&str> = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = MAX_NOTIFICATION_PAYLOAD.min(rest.len());
        while end > 0 && !rest.is_char_boundary(end) {
            end -= 1;
        }
        if end == 0 {
            // One character wider than the whole payload bound. Nothing can carry it.
            break;
        }
        pieces.push(&rest[..end]);
        rest = &rest[end..];
    }
    let mut chunks = pieces.into_iter().peekable();
    if chunks.peek().is_none() {
        let mut only = common.as_bytes().to_vec();
        only.extend_from_slice(format!(":p={kind}:d={};", u8::from(last)).as_bytes());
        osc_into(out, b"99", &only);
        return;
    }
    while let Some(chunk) = chunks.next() {
        let done = last && chunks.peek().is_none();
        let mut payload = common.as_bytes().to_vec();
        payload.extend_from_slice(format!(":p={kind}:d={};", u8::from(done)).as_bytes());
        payload.extend_from_slice(chunk.as_bytes());
        osc_into(out, b"99", &payload);
    }
}

/// Returns the byte that names one clipboard selection in an OSC 52 command.
const fn selection_byte(selection: ClipboardSelection) -> u8 {
    match selection {
        ClipboardSelection::Clipboard => b'c',
        ClipboardSelection::Primary => b'p',
    }
}

/// Writes one OSC command into a buffer.
fn osc_into(out: &mut Vec<u8>, number: &[u8], payload: &[u8]) {
    out.push(ESC);
    out.push(b']');
    out.extend_from_slice(number);
    out.push(b';');
    out.extend(payload.iter().copied().filter(|byte| *byte >= 0x20));
    out.extend_from_slice(ST);
}

/// Encodes bytes as standard base64, which is what an OSC 52 payload carries.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = u32::from(chunk[0]) << 16
            | u32::from(chunk.get(1).copied().unwrap_or(0)) << 8
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        out.push(char::from(ALPHABET[((first >> 18) & 0x3F) as usize]));
        out.push(char::from(ALPHABET[((first >> 12) & 0x3F) as usize]));
        out.push(if chunk.len() > 1 {
            char::from(ALPHABET[((first >> 6) & 0x3F) as usize])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(ALPHABET[(first & 0x3F) as usize])
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_term::budget::GridSize;
    use kr_term::snapshot::{KittyKeyboard, ModeEntry};
    use kr_term::title::{SavedTitle, TitleEntry};

    fn viewport(rows: u32, cols: u32) -> Viewport {
        Viewport {
            top_row: 0,
            rows,
            left_col: 0,
            cols,
        }
    }

    fn row(stable_id: i64, column: u32, text: &str) -> GridRow {
        GridRow {
            stable_id,
            soft_wrapped: false,
            truncated: false,
            runs: vec![Run {
                text: text.to_owned(),
                column,
                cells: u32::try_from(text.chars().count()).unwrap_or(0),
                rendition: Rendition::default(),
                hyperlink: None,
            }],
        }
    }

    #[test]
    fn a_restoration_carries_no_sequence_that_can_do_anything() {
        // Every command this writer emits is a rendering command. None of them rings a bell, asks
        // a question, writes a clipboard or starts anything, which is what makes a restoration
        // safe to send to a terminal that was not there when the history happened.
        let operations = vec![
            RestoreOp::ResetProjection { generation: 3 },
            RestoreOp::SetDimensions {
                size: GridSize::new(80, 24),
            },
            RestoreOp::SelectBuffer {
                buffer: ActiveBuffer::Primary,
            },
            RestoreOp::PaintRow {
                row: row(0, 0, "hello"),
            },
            RestoreOp::SetCursor {
                cursor: CursorState {
                    col: 5,
                    row: 0,
                    visible: true,
                    style: 1,
                    pending_wrap: false,
                },
            },
        ];
        let rendered = render(
            &operations,
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let bytes = rendered.bytes;
        assert!(
            !bytes.windows(2).any(|pair| pair == b"\x1b]52"),
            "no clipboard write"
        );
        assert!(!bytes.contains(&0x07), "no bell");
        assert!(
            !bytes.windows(3).any(|triple| triple == b"\x1b[c"),
            "no query"
        );
        assert!(rendered.carried.complete());
    }

    #[test]
    fn a_row_is_drawn_from_an_empty_line() {
        let rendered = render(
            &[RestoreOp::PaintRow {
                row: row(2, 0, "text"),
            }],
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        // Line three, cleared in the plain rendition, then the text.
        assert_eq!(
            rendered.bytes,
            b"\x1b[3;1H\x1b[0m\x1b[K\x1b[1Gtext".to_vec()
        );
    }

    #[test]
    fn a_row_outside_the_viewport_is_not_drawn() {
        let rendered = render(
            &[RestoreOp::PaintRow {
                row: row(40, 0, "below"),
            }],
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        assert!(rendered.bytes.is_empty());
    }

    #[test]
    fn a_run_wider_than_the_window_is_clipped_rather_than_wrapped() {
        // A run drawn past the last column would wrap into the row below, and on the last row it
        // would scroll the screen this restoration is drawing.
        let rendered = render(
            &[RestoreOp::PaintRow {
                row: row(0, 0, "abcdefghij"),
            }],
            viewport(24, 4),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        assert!(text.ends_with("abcd"), "{text:?}");
        assert_eq!(rendered.carried.clipped_rows, 1);
    }

    #[test]
    fn a_wide_character_is_left_out_rather_than_half_drawn() {
        let rendered = render(
            &[RestoreOp::PaintRow {
                row: row(0, 0, "a\u{4e00}"),
            }],
            viewport(24, 2),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        assert!(text.ends_with('a'), "{text:?}");
        assert_eq!(rendered.carried.clipped_rows, 1);
    }

    #[test]
    fn a_cursor_outside_the_window_is_hidden_rather_than_left_somewhere_else() {
        let rendered = render(
            &[RestoreOp::SetCursor {
                cursor: CursorState {
                    col: 100,
                    row: 0,
                    visible: true,
                    style: 1,
                    pending_wrap: false,
                },
            }],
            viewport(24, 40),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        assert!(text.ends_with("\x1b[?25l"), "{text:?}");
    }

    #[test]
    fn rows_are_painted_before_the_margins_and_origin_that_would_move_them() {
        let operations = vec![
            RestoreOp::SetMode {
                entry: ModeEntry {
                    kind: kr_term::modes::ModeKind::Dec,
                    mode: 6,
                    enabled: true,
                },
            },
            RestoreOp::SetMargins {
                margins: Margins {
                    top: 5,
                    bottom: 20,
                    left: 0,
                    right: 79,
                },
            },
            RestoreOp::PaintRow {
                row: row(0, 0, "top"),
            },
            RestoreOp::SetCursor {
                cursor: CursorState {
                    col: 0,
                    row: 7,
                    visible: true,
                    style: 1,
                    pending_wrap: false,
                },
            },
        ];
        let rendered = render(
            &operations,
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        let painted = text.find("top").expect("the row is painted");
        let region = text.find("\x1b[6;21r").expect("the scroll region is set");
        let origin = text.find("\x1b[?6h").expect("origin mode is set");
        assert!(painted < region, "the row is painted first: {text:?}");
        assert!(
            region < origin,
            "then the region, then origin mode: {text:?}"
        );
        // With origin mode in force, the cursor's absolute row 7 is row 2 of the region.
        assert!(text.contains("\x1b[3;1H"), "{text:?}");
    }

    #[test]
    fn a_cursor_save_is_not_treated_as_a_mode() {
        let rendered = render(
            &[RestoreOp::SetMode {
                entry: ModeEntry {
                    kind: kr_term::modes::ModeKind::Dec,
                    mode: 1048,
                    enabled: false,
                },
            }],
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        assert!(
            rendered.bytes.is_empty(),
            "restoring a saved cursor is not a mode to be left in"
        );
    }

    #[test]
    fn a_viewport_offsets_the_rows_and_columns_it_shows() {
        let looking_at = Viewport {
            top_row: 10,
            rows: 5,
            left_col: 4,
            cols: 10,
        };
        let rendered = render(
            &[RestoreOp::PaintRow {
                row: row(11, 6, "ab"),
            }],
            looking_at,
            Keyboard::Install,
            Scope::WholeScreen,
        );
        // Canonical row 11 is the second line shown; canonical column 6 is the third column shown.
        assert_eq!(rendered.bytes, b"\x1b[2;1H\x1b[0m\x1b[K\x1b[3Gab".to_vec());
    }

    /// A row that ends in a reverse, coloured or underlined run leaves the terminal's pen in that
    /// rendition, and a terminal erases with the pen it holds. The next row is emptied in the plain
    /// rendition, so its blank cells are blank as they are in the session, not a bar of the
    /// previous row's colour.
    #[test]
    fn a_row_is_emptied_in_the_plain_rendition_whatever_the_row_above_ended_in() {
        let mut above = row(0, 0, "title");
        above.runs[0].rendition = Rendition {
            reverse: true,
            background: Colour::Indexed(4),
            ..Rendition::default()
        };
        let rendered = render(
            &[
                RestoreOp::PaintRow { row: above },
                RestoreOp::PaintRow {
                    row: row(1, 0, "ab"),
                },
            ],
            viewport(3, 8),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let mut terminal = kr_term::engine::Engine::new(kr_term::engine::EngineConfig {
            size: GridSize::new(8, 3),
            ..kr_term::engine::EngineConfig::DEFAULT
        })
        .expect("a terminal");
        let _ = terminal.feed(&rendered.bytes, 0);
        let rows = terminal.grid().visible_rows();
        let styled: Vec<&Run> = rows[1]
            .runs
            .iter()
            .filter(|run| run.rendition != Rendition::default())
            .collect();
        assert!(
            styled.is_empty(),
            "the second line holds only plain cells, and holds {styled:?}"
        );
        assert!(
            rows[0].runs.iter().any(|run| run.rendition.reverse),
            "while the first keeps its own rendition"
        );
    }

    /// Every erase in a restoration is made with the plain rendition: the last rendition sequence
    /// before it is the plain one. The restoration here has a reversed run in each buffer and ends
    /// a row on one, so every erase follows one.
    #[test]
    fn every_erase_a_restoration_makes_is_made_with_the_plain_rendition() {
        let mut reversed = row(0, 0, "bar");
        reversed.runs[0].rendition = Rendition {
            reverse: true,
            ..Rendition::default()
        };
        let mut other = reversed.clone();
        other.stable_id = 0;
        let mut second = reversed.clone();
        second.stable_id = 1;
        let rendered = render(
            &[
                RestoreOp::ResetProjection { generation: 1 },
                RestoreOp::SelectBuffer {
                    buffer: ActiveBuffer::Alternate,
                },
                RestoreOp::PaintInactiveRow { row: other },
                RestoreOp::PaintRow { row: reversed },
                RestoreOp::PaintRow { row: second },
            ],
            viewport(3, 8),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let bytes = rendered.bytes;
        let mut erases = 0;
        let mut plain = false;
        let mut at = 0;
        while at < bytes.len() {
            if !bytes[at..].starts_with(b"\x1b[") {
                at += 1;
                continue;
            }
            let end = at
                + 2
                + bytes[at + 2..]
                    .iter()
                    .position(|byte| (0x40..=0x7e).contains(byte))
                    .expect("every sequence is finished");
            let sequence = &bytes[at..=end];
            match bytes[end] {
                b'm' => plain = sequence == b"\x1b[0m",
                b'K' | b'J' => {
                    erases += 1;
                    assert!(
                        plain,
                        "an erase at byte {at} follows a rendition that is not the plain one"
                    );
                }
                _ => {}
            }
            at = end + 1;
        }
        assert!(
            erases >= 4,
            "the screen, the other buffer and each row: {erases}"
        );
    }

    #[test]
    fn the_alternate_buffer_modes_are_not_set_twice() {
        let operations = vec![
            RestoreOp::SelectBuffer {
                buffer: ActiveBuffer::Alternate,
            },
            RestoreOp::SetMode {
                entry: ModeEntry {
                    kind: kr_term::modes::ModeKind::Dec,
                    mode: 1049,
                    enabled: true,
                },
            },
            RestoreOp::SetMode {
                entry: ModeEntry {
                    kind: kr_term::modes::ModeKind::Dec,
                    mode: 7,
                    enabled: true,
                },
            },
        ];
        let rendered = render(
            &operations,
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let switches: Vec<(u16, bool)> = dec_switches(&rendered.bytes)
            .into_iter()
            .map(|(_, mode, set)| (mode, set))
            .collect();
        assert_eq!(
            switches,
            vec![(1049, true), (7, true)],
            "the buffer is entered once, by the selection, and the mode that names it adds nothing"
        );
    }

    /// KR-REQ-01.11: a restoration leaves a terminal reporting the mouse the way the screen holds it.
    ///
    /// Read as Terminal.app and xterm keep it, the tracking is one state: a set of any of the three
    /// modes replaces it and a reset of any of them turns it off. The three entries of a screen are
    /// carried in numeric order, so a reset that follows the set would leave nothing on.
    #[test]
    fn a_restoration_leaves_the_terminal_reporting_the_mouse_the_screen_holds() {
        let tracking_after = |flags: [bool; 3]| {
            let operations: Vec<RestoreOp> = [1000_u16, 1002, 1003]
                .into_iter()
                .zip(flags)
                .map(|(mode, enabled)| RestoreOp::SetMode {
                    entry: ModeEntry {
                        kind: kr_term::modes::ModeKind::Dec,
                        mode,
                        enabled,
                    },
                })
                .collect();
            let rendered = render(
                &operations,
                viewport(24, 80),
                Keyboard::Install,
                Scope::WholeScreen,
            );
            // The terminal was reporting before the restoration: an all-off screen must turn it off.
            let mut tracking = Some(1003);
            for (_, mode, set) in dec_switches(&rendered.bytes) {
                if matches!(mode, 1000 | 1002 | 1003) {
                    tracking = set.then_some(mode);
                }
            }
            tracking
        };
        assert_eq!(tracking_after([true, false, false]), Some(1000));
        assert_eq!(tracking_after([false, true, false]), Some(1002));
        assert_eq!(tracking_after([false, false, true]), Some(1003));
        assert_eq!(tracking_after([false, false, false]), None);
    }

    /// KR-REQ-01.11: a restoration leaves a terminal in the mouse encoding the screen holds.
    ///
    /// Read as Terminal.app and iTerm keep it, the encoding is one state: a set of 1005 or 1006
    /// replaces it and a reset of either returns the default. The two entries of a screen are carried
    /// in numeric order, so writing them one by one would leave the default for a screen that holds
    /// 1005, because the reset of 1006 comes after the set of 1005. Both are reset first, then the one
    /// that is on is set, and nothing else is written: a terminal of the profile has no other
    /// encoding to be left in.
    #[test]
    fn a_restoration_leaves_the_terminal_in_the_mouse_encoding_the_screen_holds() {
        let written_after = |flags: [bool; 2]| {
            let operations: Vec<RestoreOp> = [1005_u16, 1006]
                .into_iter()
                .zip(flags)
                .map(|(mode, enabled)| RestoreOp::SetMode {
                    entry: ModeEntry {
                        kind: kr_term::modes::ModeKind::Dec,
                        mode,
                        enabled,
                    },
                })
                .collect();
            let rendered = render(
                &operations,
                viewport(24, 80),
                Keyboard::Install,
                Scope::WholeScreen,
            );
            // The terminal was in the other encoding before the restoration: a screen with none
            // on must put it back to the default.
            let mut encoding = Some(if flags[1] { 1005 } else { 1006 });
            let mut written = Vec::new();
            for (_, mode, set) in dec_switches(&rendered.bytes) {
                if matches!(mode, 1005 | 1006) {
                    encoding = set.then_some(mode);
                    written.push((mode, set));
                }
            }
            (encoding, written)
        };
        let resets_then = |on: Option<u16>| {
            let mut expected = vec![(1005, false), (1006, false)];
            expected.extend(on.map(|mode| (mode, true)));
            expected
        };
        assert_eq!(
            written_after([true, false]),
            (Some(1005), resets_then(Some(1005)))
        );
        assert_eq!(
            written_after([false, true]),
            (Some(1006), resets_then(Some(1006)))
        );
        assert_eq!(written_after([false, false]), (None, resets_then(None)));
    }

    /// KR-REQ-08.56: a restoration of a session whose application never touched auto repeat (DEC
    /// mode 8) writes it set and never reset.
    ///
    /// A Windows console that is written `CSI ? 8 l` hands the reader of its input only the escape and
    /// the final byte of a paste's markers and of a mouse report, so the reset must not be the
    /// session's start. An application's own reset is still restored as it asked.
    #[test]
    fn a_restoration_of_a_session_that_never_touched_auto_repeat_writes_it_set() {
        let restored = |application: &[u8]| {
            let mut engine = kr_term::engine::Engine::new(kr_term::engine::EngineConfig {
                size: kr_term::budget::GridSize { cols: 80, rows: 24 },
                ..kr_term::engine::EngineConfig::DEFAULT
            })
            .expect("an engine of the profile");
            let _ = engine.feed(application, 0);
            let (snapshot, _) = engine.snapshot(viewport(24, 80), 0);
            let rendered = render(
                &kr_term::snapshot::restoration_operations(&snapshot),
                viewport(24, 80),
                Keyboard::Install,
                Scope::WholeScreen,
            );
            dec_switches(&rendered.bytes)
                .into_iter()
                .filter(|(_, mode, _)| *mode == 8)
                .map(|(_, _, set)| set)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            restored(b"hello\r\n"),
            vec![true],
            "a fresh session is restored with auto repeat set, once and never reset"
        );
        assert_eq!(
            restored(b"\x1b[?8l"),
            vec![false],
            "an application's own reset is restored as it asked"
        );
    }

    /// A restoration prints how much it wrote and what it could not carry, and nothing of the
    /// screen it describes, whose bytes are the application's.
    #[test]
    fn a_restoration_prints_none_of_the_screen_it_carries() {
        let restoration = Restoration {
            bytes: vec![0xe2, 0x82, 0xac, 0xe2, 0x82, 0xac],
            carried: Carried::default(),
        };
        let printed = format!("{restoration:?}");
        assert!(
            !printed.contains("226") && !printed.contains("130") && !printed.contains("172"),
            "{printed}"
        );
    }

    /// KR-REQ-01.11: a restoration asks a terminal of the profile for nothing it has no class for.
    ///
    /// The mouse modes are written as resets and a set whatever the screen holds, and a mode the
    /// profile does not track (URXVT and pixel coordinates, 1015 and 1016) is read by an engine of the
    /// profile as a sequence it has no class for. A restoration that wrote one would be a request
    /// the profile never makes of a terminal.
    #[test]
    fn a_restoration_of_the_mouse_modes_is_read_by_an_engine_of_the_profile_without_a_diagnostic() {
        let operations: Vec<RestoreOp> = [1000_u16, 1002, 1003, 1005, 1006]
            .into_iter()
            .map(|mode| RestoreOp::SetMode {
                entry: ModeEntry {
                    kind: kr_term::modes::ModeKind::Dec,
                    mode,
                    enabled: mode == 1003 || mode == 1006,
                },
            })
            .collect();
        let rendered = render(
            &operations,
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let mut engine = kr_term::engine::Engine::new(kr_term::engine::EngineConfig {
            size: kr_term::budget::GridSize { cols: 80, rows: 24 },
            ..kr_term::engine::EngineConfig::DEFAULT
        })
        .expect("an engine of the profile");
        let _ = engine.feed(&rendered.bytes, 0);
        let _ = engine.quiesce(0);
        assert_eq!(engine.diagnostic_totals(), Vec::new());
    }

    #[test]
    fn a_rendition_is_emitted_whole_rather_than_as_a_difference() {
        let bold = Rendition {
            bold: true,
            foreground: Colour::Indexed(9),
            background: Colour::Direct(Rgb::new(1, 2, 3)),
            ..Rendition::default()
        };
        let rendered = render(
            &[RestoreOp::SetRendition { rendition: bold }],
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        assert_eq!(rendered.bytes, b"\x1b[0;1;91;48:2::1:2:3m".to_vec());
    }

    /// The positions of every `CSI ? n h` and `CSI ? n l` in `bytes`, with the mode and which it is.
    fn dec_switches(bytes: &[u8]) -> Vec<(usize, u16, bool)> {
        let mut found = Vec::new();
        let mut at = 0;
        while at + 3 < bytes.len() {
            if bytes[at..].starts_with(b"\x1b[?") {
                let digits: String = bytes[at + 3..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .map(|byte| char::from(*byte))
                    .collect();
                let end = at + 3 + digits.len();
                if let (Ok(mode), Some(last)) = (digits.parse::<u16>(), bytes.get(end))
                    && (*last == b'h' || *last == b'l')
                {
                    found.push((at, mode, *last == b'h'));
                }
            }
            at += 1;
        }
        found
    }

    fn lnm() -> RestoreOp {
        RestoreOp::SetMode {
            entry: ModeEntry {
                kind: kr_term::modes::ModeKind::Ansi,
                mode: 20,
                enabled: true,
            },
        }
    }

    #[test]
    fn the_buffer_that_is_not_showing_is_painted_through_1049_straight_after_the_switch() {
        // Entering the other buffer through mode 1049 clears it and leaving keeps it, so the buffer
        // that is showing is never emptied to fill the other one. The profile tracks 1049 and does not
        // track 47, which is what a restoration may not ask a terminal for.
        let operations = vec![
            RestoreOp::SelectBuffer {
                buffer: ActiveBuffer::Alternate,
            },
            lnm(),
            RestoreOp::PaintInactiveRow {
                row: row(0, 0, "shell"),
            },
            RestoreOp::PaintRow {
                row: row(0, 0, "application"),
            },
        ];
        let rendered = render(
            &operations,
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        let switches: Vec<(u16, bool)> = dec_switches(&rendered.bytes)
            .into_iter()
            .map(|(_, mode, set)| (mode, set))
            .collect();
        assert_eq!(
            switches,
            vec![(1049, true), (1049, false), (1049, true)],
            "into the alternate buffer, out to the other one, and back: {text:?}"
        );
        let positions: Vec<usize> = dec_switches(&rendered.bytes)
            .into_iter()
            .map(|(at, _, _)| at)
            .collect();
        let shell = text.find("shell").expect("the other buffer is painted");
        let application = text
            .find("application")
            .expect("the active buffer is painted");
        assert!(positions[1] < shell && shell < positions[2], "{text:?}");
        assert!(positions[2] < application, "{text:?}");
        assert_eq!(rendered.carried.inactive_rows, 0);
    }

    #[test]
    fn the_other_buffer_is_painted_before_any_state_a_switch_would_undo() {
        // Leaving the alternate buffer restores the cursor, which turns line-feed/new-line mode off
        // on the terminals of the xterm family, so every mode is installed after the switches.
        for active in [ActiveBuffer::Primary, ActiveBuffer::Alternate] {
            let operations = vec![
                RestoreOp::SelectBuffer { buffer: active },
                lnm(),
                RestoreOp::PaintInactiveRow {
                    row: row(0, 0, "other"),
                },
                RestoreOp::PaintRow {
                    row: row(0, 0, "showing"),
                },
            ];
            let rendered = render(
                &operations,
                viewport(24, 80),
                Keyboard::Install,
                Scope::WholeScreen,
            );
            let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
            let last_switch = dec_switches(&rendered.bytes)
                .into_iter()
                .map(|(at, _, _)| at)
                .max()
                .expect("a switch");
            let mode = text.find("\x1b[20h").expect("line-feed mode is installed");
            assert!(mode > last_switch, "{active:?}: {text:?}");
            assert!(text.find("other").expect("painted") < mode, "{text:?}");
        }
    }

    #[test]
    fn the_saved_cursor_the_other_buffer_is_painted_through_holds_the_plain_state() {
        // Entering the alternate buffer through 1049 saves the cursor, and the application's own
        // leaving restores it. What is saved must be the plain state, not wherever painting the rows
        // of the other buffer left the cursor and the pen.
        let coloured = GridRow {
            stable_id: 0,
            soft_wrapped: false,
            truncated: false,
            runs: vec![Run {
                text: "red".to_owned(),
                column: 3,
                cells: 3,
                rendition: Rendition {
                    bold: true,
                    foreground: Colour::Indexed(1),
                    ..Rendition::default()
                },
                hyperlink: None,
            }],
        };
        let operations = vec![
            RestoreOp::SelectBuffer {
                buffer: ActiveBuffer::Alternate,
            },
            RestoreOp::PaintInactiveRow { row: coloured },
            RestoreOp::PaintRow {
                row: row(0, 0, "application"),
            },
        ];
        let rendered = render(
            &operations,
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let enter = dec_switches(&rendered.bytes)
            .into_iter()
            .filter(|(_, mode, set)| *mode == 1049 && *set)
            .map(|(at, _, _)| at)
            .nth(1)
            .expect("the switch back into the alternate buffer");
        let before = &rendered.bytes[..enter];
        assert!(
            before.ends_with(b"\x1b[0m\x1b[0 q\x1b[H"),
            "plain pen, default shape and home before it saves the cursor: {:?}",
            String::from_utf8_lossy(&rendered.bytes[enter.saturating_sub(24)..enter + 8])
        );
    }

    /// What a restoration writes to put a terminal in the plain state, in the order it writes it:
    /// the cursor hidden, the plain rendition, no link, no origin mode, no left and right margins,
    /// the whole screen as the region, autowrap on and reverse video off (a session that has not
    /// changed them), ASCII in both sets with the first in use, the default shape, and home.
    fn plain() -> Vec<u8> {
        [
            &b"\x1b[?25l\x1b[0m"[..],
            b"\x1b]8;;\x1b\\",
            b"\x1b[?6l\x1b[?69l\x1b[r\x1b[?7h\x1b[?5l",
            b"\x1b(B\x1b)B\x0f",
            b"\x1b[0 q\x1b[H",
        ]
        .concat()
    }

    /// A terminal can start in any state an earlier application left, and terminals disagree about
    /// what a soft reset puts right, so none is sent. What the restoration draws under is written
    /// instead and saved with `DECSC`, in the buffer the terminal shows and in the other one, and
    /// the terminal is left showing the primary buffer, whichever it started in. Each switch of
    /// buffer is followed by the link being closed again, because a switch can give one back.
    #[test]
    fn a_restoration_begins_by_saving_the_plain_state_in_each_buffer() {
        let expected = [
            &plain()[..],
            b"\x1b7",
            b"\x1b[?1049h\x1b]8;;\x1b\\",
            &plain()[..],
            b"\x1b7",
            b"\x1b[?1049l\x1b]8;;\x1b\\",
            &plain()[..],
            b"\x1b7",
        ]
        .concat();
        for active in [ActiveBuffer::Primary, ActiveBuffer::Alternate] {
            let rendered = render(
                &[
                    RestoreOp::ResetProjection { generation: 1 },
                    RestoreOp::SelectBuffer { buffer: active },
                    RestoreOp::PaintRow {
                        row: row(0, 0, "showing"),
                    },
                ],
                viewport(24, 80),
                Keyboard::Install,
                Scope::WholeScreen,
            );
            assert!(
                rendered.bytes.starts_with(&expected),
                "{active:?}: {:?}",
                String::from_utf8_lossy(&rendered.bytes)
            );
            assert!(
                !rendered.bytes.windows(4).any(|window| window == b"\x1b[!p"),
                "{active:?}: no soft reset is sent"
            );
        }
    }

    #[test]
    fn a_cursor_saved_going_into_the_other_buffer_is_replaced_when_the_primary_buffer_shows() {
        // The session has no saved cursor, so the terminal must not be left holding the one that
        // entering the other buffer saved: the plain state is saved again, after the last such
        // entry and before the screen that shows is drawn.
        let operations = vec![
            RestoreOp::ResetProjection { generation: 1 },
            RestoreOp::SelectBuffer {
                buffer: ActiveBuffer::Primary,
            },
            RestoreOp::PaintInactiveRow {
                row: row(0, 0, "other"),
            },
            RestoreOp::PaintRow {
                row: row(0, 0, "showing"),
            },
        ];
        let rendered = render(
            &operations,
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        let last_entry = dec_switches(&rendered.bytes)
            .into_iter()
            .filter(|(_, mode, set)| *mode == 1049 && *set)
            .map(|(at, _, _)| at)
            .max()
            .expect("the other buffer is entered");
        let last_save = text.rfind("\x1b7").expect("a save of the cursor");
        assert!(last_entry < last_save, "{text:?}");
        assert!(text.find("other").expect("painted") < last_save, "{text:?}");
        assert!(
            text.find("showing").expect("painted") > last_save,
            "{text:?}"
        );
        assert!(
            text[..last_save].ends_with("\x1b[H"),
            "the save is made at home: {text:?}"
        );
    }

    #[test]
    fn what_a_switch_saves_is_the_default_shape_and_no_open_link_in_either_buffer_order() {
        // The last row of the other buffer ends inside a link. Leaving the buffer must not carry it
        // into what the switch saves, and the switch that saves the cursor for the buffer that is
        // showing is preceded by the default shape.
        for active in [ActiveBuffer::Primary, ActiveBuffer::Alternate] {
            let mut linked = row(0, 0, "link");
            linked.runs[0].hyperlink = Some(Link::new("https://example.invalid/", ""));
            let operations = vec![
                RestoreOp::SelectBuffer { buffer: active },
                RestoreOp::PaintInactiveRow { row: linked },
                RestoreOp::PaintRow {
                    row: row(0, 0, "showing"),
                },
            ];
            let rendered = render(
                &operations,
                viewport(24, 80),
                Keyboard::Install,
                Scope::WholeScreen,
            );
            let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
            let link = text
                .find("\x1b]8;;https")
                .expect("the row's link is opened");
            let closed = text[link..]
                .find("\x1b]8;;\x1b\\")
                .map(|at| at + link)
                .expect("and closed");
            let switches = dec_switches(&rendered.bytes);
            let leave = switches
                .iter()
                .map(|(at, _, _)| *at)
                .find(|at| *at > link)
                .expect("the buffer is left after its row is painted");
            assert!(closed < leave, "{active:?}: {text:?}");
            let entering = switches
                .iter()
                .filter(|(_, mode, set)| *mode == 1049 && *set)
                .map(|(at, _, _)| *at)
                .max()
                .expect("a switch into a buffer");
            assert!(
                text[..entering].ends_with("\x1b[0 q") || text[..entering].ends_with("\x1b[H"),
                "{active:?}: the cursor is plain before it is saved: {text:?}"
            );
            assert!(
                text[..entering].contains("\x1b[0 q"),
                "{active:?}: and has the default shape: {text:?}"
            );
        }
    }

    #[test]
    fn a_restoration_asks_a_terminal_only_for_modes_the_profile_tracks() {
        // Section 8 gives kr-vt/1 a list of DEC modes, and a mode outside it is consumed by the
        // engine without effect. A restoration written for the profile never switches one.
        for active in [ActiveBuffer::Primary, ActiveBuffer::Alternate] {
            let operations = vec![
                RestoreOp::ResetProjection { generation: 1 },
                RestoreOp::SelectBuffer { buffer: active },
                RestoreOp::SetMode {
                    entry: ModeEntry {
                        kind: kr_term::modes::ModeKind::Dec,
                        mode: 2004,
                        enabled: true,
                    },
                },
                RestoreOp::PaintInactiveRow {
                    row: row(0, 0, "other"),
                },
                RestoreOp::PaintRow {
                    row: row(0, 0, "showing"),
                },
            ];
            let rendered = render(
                &operations,
                viewport(24, 80),
                Keyboard::Install,
                Scope::WholeScreen,
            );
            for (_, mode, _) in dec_switches(&rendered.bytes) {
                assert!(
                    kr_term::classify::TRACKED_DEC_MODES.contains(&mode),
                    "mode {mode} is not one the profile tracks, in {:?}",
                    String::from_utf8_lossy(&rendered.bytes)
                );
            }
        }
    }

    #[test]
    fn the_saved_cursor_of_the_other_buffer_is_reported_rather_than_approximated() {
        let operations = vec![
            RestoreOp::SelectBuffer {
                buffer: ActiveBuffer::Primary,
            },
            RestoreOp::SetSavedCursor {
                cursor: SavedCursor {
                    buffer: ActiveBuffer::Alternate,
                    col: 0,
                    row: 0,
                    pending_wrap: false,
                    rendition: Rendition::default(),
                    charsets: Designations {
                        g0: "Ascii".to_owned(),
                        g1: "Ascii".to_owned(),
                    },
                    shift_out: false,
                    origin_mode: false,
                    style: 1,
                    hyperlink: None,
                },
            },
        ];
        let rendered = render(
            &operations,
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        assert_eq!(rendered.carried.other_saved_cursors, 1);
        assert!(!rendered.carried.complete());
    }

    /// KR-REQ-08.78: the shift a cursor was saved with is the shift in force when it is saved
    /// again on the terminal being drawn into, and the shift the screen is drawn with comes last.
    #[test]
    fn a_saved_cursor_is_saved_with_its_shift_and_the_screen_keeps_its_own() {
        let operations = vec![
            RestoreOp::SetCharsets {
                charsets: Charsets {
                    g0: "Ascii".to_owned(),
                    g1: "DecLineDrawing".to_owned(),
                    shift_out: false,
                },
            },
            RestoreOp::SetSavedCursor {
                cursor: SavedCursor {
                    buffer: ActiveBuffer::Primary,
                    col: 0,
                    row: 0,
                    pending_wrap: false,
                    rendition: Rendition::default(),
                    charsets: Designations {
                        g0: "Ascii".to_owned(),
                        g1: "DecLineDrawing".to_owned(),
                    },
                    shift_out: true,
                    origin_mode: false,
                    style: 1,
                    hyperlink: None,
                },
            },
            RestoreOp::SetCursor {
                cursor: CursorState {
                    col: 0,
                    row: 0,
                    visible: true,
                    style: 1,
                    pending_wrap: false,
                },
            },
        ];
        let rendered = render(
            &operations,
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        let save = text.find("\x1b7").expect("a save");
        let shifted_out = text.find('\x0e').expect("the cursor is saved shifted out");
        assert!(
            shifted_out < save,
            "the shift is in force before the save: {text:?}"
        );
        assert!(
            text.rfind('\x0f')
                .expect("and the screen's own shift follows")
                > save,
            "{text:?}"
        );
    }

    #[test]
    fn a_pending_wrap_is_reported_rather_than_approximated() {
        // Every cursor movement clears a pending wrap and printing into the last column sets one.
        // The restoration installs the margins and the origin, which home the cursor, before it
        // places the cursor, and does not print the last cell again after them. It is counted
        // instead, and the cost is that the next character overwrites the last column.
        let operations = vec![
            RestoreOp::PaintRow {
                row: row(0, 0, "abcd"),
            },
            RestoreOp::SetCursor {
                cursor: CursorState {
                    col: 3,
                    row: 0,
                    visible: true,
                    style: 1,
                    pending_wrap: true,
                },
            },
        ];
        let rendered = render(
            &operations,
            viewport(24, 4),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        assert_eq!(text.matches("abcd").count(), 1, "{text:?}");
        assert!(rendered.carried.pending_wrap);
        assert!(!rendered.carried.complete());
    }

    #[test]
    fn a_live_screen_scope_is_not_drawn_the_buffer_that_is_not_showing() {
        let operations = [
            RestoreOp::SelectBuffer {
                buffer: ActiveBuffer::Alternate,
            },
            RestoreOp::PaintInactiveRow {
                row: row(0, 0, "secret"),
            },
            RestoreOp::PaintRow {
                row: row(0, 0, "shown"),
            },
        ];
        let whole = render(
            &operations,
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let whole_text = String::from_utf8_lossy(&whole.bytes).into_owned();
        assert!(
            whole_text.contains("secret"),
            "the whole screen carries both buffers"
        );
        assert_eq!(whole.carried.inactive_rows, 0);

        let live = render(
            &operations,
            viewport(24, 80),
            Keyboard::Install,
            Scope::LiveScreen,
        );
        let live_text = String::from_utf8_lossy(&live.bytes).into_owned();
        assert!(
            !live_text.contains("secret"),
            "the live screen is the visible screen and nothing behind it: {live_text:?}"
        );
        assert!(live_text.contains("shown"), "and it is still drawn");
        assert_eq!(
            live.carried.inactive_rows, 1,
            "what it did not carry is counted rather than forgotten"
        );
    }

    #[test]
    fn only_the_whole_screen_shows_the_other_buffer_and_two_scopes_show_the_rows_above() {
        for (scope, other_buffer, rows_above, titles) in [
            (Scope::WholeScreen, true, true, true),
            (Scope::LiveScreenAndRowsAbove, false, true, true),
            (Scope::LiveScreen, false, false, true),
            (Scope::PreviewedScreen, false, false, false),
        ] {
            assert_eq!(scope.shows_the_other_buffer(), other_buffer, "{scope:?}");
            assert_eq!(scope.shows_the_rows_above(), rows_above, "{scope:?}");
            assert_eq!(scope.names_titles_and_links(), titles, "{scope:?}");
        }
    }

    #[test]
    fn the_rows_above_scope_is_not_drawn_the_buffer_that_is_not_showing() {
        let operations = [
            RestoreOp::SelectBuffer {
                buffer: ActiveBuffer::Alternate,
            },
            RestoreOp::PaintInactiveRow {
                row: row(0, 0, "secret"),
            },
            RestoreOp::PaintRow {
                row: row(0, 0, "shown"),
            },
        ];
        let rendered = render(
            &operations,
            viewport(24, 80),
            Keyboard::Install,
            Scope::LiveScreenAndRowsAbove,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        assert!(
            !text.contains("secret"),
            "the rows above are not the buffer behind the screen: {text:?}"
        );
        assert!(text.contains("shown"), "and the screen is still drawn");
        assert_eq!(rendered.carried.inactive_rows, 1);
    }

    #[test]
    fn the_title_stack_stays_virtual_rather_than_growing_the_terminals_own() {
        let rendered = render(
            &[RestoreOp::SetTitle {
                title: TitleEntry {
                    icon: "now".to_owned(),
                    window: "now".to_owned(),
                },
                stack: vec![SavedTitle {
                    icon: None,
                    window: Some("older".to_owned()),
                }],
            }],
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        assert!(
            !text.contains("older"),
            "the stack is not replayed: {text:?}"
        );
        assert!(
            !text.contains("22;0t"),
            "nothing is pushed onto the terminal's own stack: {text:?}"
        );
        assert!(text.ends_with("\x1b]2;now\x1b\\"));
        assert_eq!(rendered.carried.title_stack, 1, "and the loss is reported");
    }

    #[test]
    fn a_control_character_cannot_travel_back_through_a_row() {
        let mut dangerous = row(0, 0, "a\u{7}b");
        dangerous.runs[0].cells = 3;
        let rendered = render(
            &[RestoreOp::PaintRow { row: dangerous }],
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        assert!(!rendered.bytes.contains(&0x07));
    }

    #[test]
    fn the_link_the_application_has_open_is_left_open() {
        // The next character the application prints belongs to it, so closing it here would put
        // that text outside the link.
        let rendered = render(
            &[RestoreOp::SetHyperlink {
                link: Some(Link::new("https://example.invalid/", "")),
            }],
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        assert_eq!(text, "\x1b]8;;https://example.invalid/\x1b\\");
    }

    /// Two links to one target are two links on the terminal a restoration is drawn into, because
    /// each is opened with the identifier it had.
    #[test]
    fn a_restoration_opens_each_link_with_the_parameters_it_has() {
        let mut linked = row(0, 0, "abcd");
        let first = Link::new("https://example.invalid/", "id=a");
        let second = Link::new("https://example.invalid/", "id=b");
        linked.runs[0].text = "ab".to_owned();
        linked.runs[0].cells = 2;
        linked.runs[0].hyperlink = Some(first);
        let mut next = linked.runs[0].clone();
        next.text = "cd".to_owned();
        next.column = 2;
        next.hyperlink = Some(second);
        linked.runs.push(next);
        let rendered = render(
            &[RestoreOp::PaintRow { row: linked }],
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        let opened: Vec<&str> = text.matches("\x1b]8;id=").collect();
        assert_eq!(opened.len(), 2, "{text:?}");
        assert!(
            text.contains("\x1b]8;id=a;https://example.invalid/\x1b\\ab")
                && text.contains("\x1b]8;id=b;https://example.invalid/\x1b\\cd"),
            "{text:?}"
        );
    }

    #[test]
    fn a_link_opened_only_to_draw_a_run_is_closed_again() {
        let mut linked = row(0, 0, "text");
        linked.runs[0].hyperlink = Some(Link::new("https://example.invalid/", ""));
        let rendered = render(
            &[
                RestoreOp::PaintRow { row: linked },
                RestoreOp::SetHyperlink { link: None },
            ],
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        let text = String::from_utf8_lossy(&rendered.bytes).into_owned();
        assert!(text.ends_with("\x1b]8;;\x1b\\"), "{text:?}");
    }

    #[test]
    fn a_restoration_installs_the_flags_in_force_and_leaves_the_terminals_stack_alone() {
        let rendered = render(
            &[RestoreOp::SetKeyboard {
                keyboard: KeyboardSnapshot {
                    modify_other_keys: 2,
                    primary: KittyKeyboard {
                        flags: Some(5),
                        stack: vec![1, 3],
                    },
                    alternate: KittyKeyboard {
                        flags: None,
                        stack: Vec::new(),
                    },
                },
            }],
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        // The level and the flags in force, and nothing that touches the terminal's stack: the
        // entry the attachment saved its owner's negotiation in sits there, and a restoration that
        // emptied the stack or pushed onto it would take that away or bury it.
        assert_eq!(rendered.bytes, b"\x1b[>4;2m\x1b[=5;1u".to_vec());
        assert_eq!(
            rendered.carried.keyboard_stack, 2,
            "and the stack the session holds is counted as something this could not carry"
        );
        assert!(
            !rendered.carried.continues_the_stream(),
            "so the terminal is not handed the stream with a stack it would pop into \
             somebody else's state"
        );
    }

    #[test]
    fn a_terminal_that_was_asked_nothing_is_never_given_a_keyboard_protocol() {
        // `--no-probe` asks the terminal nothing, so nothing it has negotiated is known and nothing
        // could put back what installing a protocol would take away. The restoration leaves it
        // alone and counts what the session holds as something it could not carry.
        let keyboard = KeyboardSnapshot {
            modify_other_keys: 2,
            primary: KittyKeyboard {
                flags: Some(5),
                stack: vec![1],
            },
            alternate: KittyKeyboard {
                flags: None,
                stack: Vec::new(),
            },
        };
        let withheld = render(
            &[RestoreOp::SetKeyboard {
                keyboard: keyboard.clone(),
            }],
            viewport(24, 80),
            Keyboard::Withhold,
            Scope::WholeScreen,
        );
        assert!(
            withheld.bytes.is_empty(),
            "nothing about the keyboard is written: {:?}",
            String::from_utf8_lossy(&withheld.bytes)
        );
        assert!(
            withheld.carried.other_keyboard,
            "and what the session holds is counted as something this could not carry"
        );
        assert!(
            !withheld.carried.continues_the_stream(),
            "so the terminal is not handed the stream either"
        );

        // A terminal that said what it is gets the session's state, because the client read its own
        // before anything happened to it and can put that back exactly.
        let installed = render(
            &[RestoreOp::SetKeyboard { keyboard }],
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        assert_eq!(installed.bytes, b"\x1b[>4;2m\x1b[=5;1u".to_vec());
    }

    #[test]
    fn a_negotiation_only_the_other_buffer_holds_is_counted_for_a_terminal_asked_nothing() {
        // Nothing is installed for such a terminal in either buffer, so what the buffer that is
        // not showing holds is as much a loss as what the one that is showing holds.
        let withheld = render(
            &[RestoreOp::SetKeyboard {
                keyboard: KeyboardSnapshot {
                    modify_other_keys: 0,
                    primary: KittyKeyboard {
                        flags: None,
                        stack: Vec::new(),
                    },
                    alternate: KittyKeyboard {
                        flags: Some(1),
                        stack: Vec::new(),
                    },
                },
            }],
            viewport(24, 80),
            Keyboard::Withhold,
            Scope::WholeScreen,
        );
        assert!(withheld.bytes.is_empty());
        assert!(withheld.carried.other_keyboard);
    }

    #[test]
    fn a_session_that_negotiated_no_keyboard_flags_installs_none_rather_than_nothing() {
        // A terminal a restoration reaches is not a terminal that started empty: whatever an
        // earlier application negotiated there is still in force. A session holding no flags has
        // to say so, or the application reads an encoding it never asked for.
        let rendered = render(
            &[RestoreOp::SetKeyboard {
                keyboard: KeyboardSnapshot {
                    modify_other_keys: 0,
                    primary: KittyKeyboard {
                        flags: None,
                        stack: Vec::new(),
                    },
                    alternate: KittyKeyboard {
                        flags: None,
                        stack: Vec::new(),
                    },
                },
            }],
            viewport(24, 80),
            Keyboard::Install,
            Scope::WholeScreen,
        );
        assert_eq!(rendered.bytes, b"\x1b[>4;0m\x1b[=0;1u".to_vec());
        assert_eq!(rendered.carried.keyboard_stack, 0);
    }
}
