//! Tracked terminal modes, keypad state and keyboard protocol negotiation.
//!
//! The engine tracks every mode it advertises, because a reconnecting client has to be put back
//! into the same state and because the query broker answers mode queries from here rather than
//! from a physical terminal.
//!
//! Modes the profile does not implement are not silently tracked as though they worked. Asked
//! about one, the broker says "not recognised", which is what an application needs to hear in
//! order to fall back.

use std::collections::BTreeMap;

use crate::classify::{
    MODE_DECCOLM, MODE_GRAPHEME_CLUSTERING, MODE_INBAND_RESIZE, MODE_WIN32_INPUT,
    TRACKED_ANSI_MODES, TRACKED_DEC_MODES,
};

/// The DECRQM report status for one mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeReport {
    /// `0`: the profile does not recognise the mode.
    NotRecognised,
    /// `1`: set.
    Set,
    /// `2`: reset.
    Reset,
    /// `3`: always set and cannot be reset.
    PermanentlySet,
    /// `4`: always reset and cannot be set.
    PermanentlyReset,
}

impl ModeReport {
    /// The numeric status the reply carries.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::NotRecognised => 0,
            Self::Set => 1,
            Self::Reset => 2,
            Self::PermanentlySet => 3,
            Self::PermanentlyReset => 4,
        }
    }
}

/// Which spelling of a mode a sequence used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ModeKind {
    /// `CSI Ps h` and `CSI Ps l`.
    Ansi,
    /// `CSI ? Ps h` and `CSI ? Ps l`.
    Dec,
}

/// The keyboard protocol an application has negotiated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardEncoding {
    /// The legacy xterm encoding.
    Legacy,
    /// xterm `modifyOtherKeys` at the given level.
    ModifyOtherKeys(u8),
    /// The Kitty keyboard protocol with the given flags.
    Kitty(u8),
}

/// The qualified Kitty keyboard flags kr-vt/1 accepts.
///
/// Bit 1 disambiguates escape codes, bit 2 reports event types, bit 4 reports alternate keys and
/// bit 8 reports all keys as escape codes. Bit 16, text association, is not advertised: the
/// encoders on the client side are not qualified for it, and advertising a flag the input path
/// drops is exactly what section 8 forbids.
pub const KITTY_QUALIFIED_FLAGS: u8 = 0b0000_1111;

/// Depth of the Kitty keyboard flag stack.
const KITTY_STACK_DEPTH: usize = 16;

/// The DEC modes that all name the same thing: whether the alternate buffer is active.
pub const ALTERNATE_BUFFER_MODES: &[u16] = &[47, 1047, 1049];

/// The DEC modes that choose which mouse events are reported, narrowest first: presses, releases
/// and the wheel (1000), those and a move with a button held (1002), and every move (1003).
///
/// They are one state, as Terminal.app and xterm keep it: setting any of them replaces the tracking
/// in force, and resetting any of them turns tracking off whichever of them had set it. So at most
/// one of the three is set at any time, in the session's state as in the terminal.
pub const MOUSE_TRACKING_MODES: &[u16] = &[1000, 1002, 1003];

/// The DEC modes that choose how a mouse report spells a position, and that the session tracks:
/// UTF-8 coordinates (1005) and SGR coordinates (1006).
///
/// They are one state, as xterm documents it: setting one makes it the encoding in force and
/// replaces the other, and resetting the one in force returns the default encoding. A reset of the
/// other one changes nothing. So at most one of the two is set at any time, in the session's state
/// as in the terminal. Terminal.app and iTerm differ in one case: there a reset of either returns
/// the default, also when it names the one that is not in force, so the attachment writes what puts
/// them in the session's state.
///
/// URXVT coordinates (1015) and SGR coordinates in pixels (1016) are outside the profile: the engine
/// consumes them and never forwards them, so a session cannot put a terminal into either, and a
/// restoration resets only these two. A terminal that a program outside the product left in 1015 or
/// 1016 keeps that encoding on xterm while the session's application uses the default.
pub const MOUSE_ENCODING_MODES: &[u16] = &[1005, 1006];

/// The modes a terminal keeps as one state with the given mode, when it is one of the mouse's: the
/// tracking modes, or the encoding modes.
#[must_use]
pub fn mouse_state_group(mode: u16) -> Option<&'static [u16]> {
    [MOUSE_TRACKING_MODES, MOUSE_ENCODING_MODES]
        .into_iter()
        .find(|group| group.contains(&mode))
}

/// Every mode the engine tracks, and the keyboard state that goes with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeState {
    ansi: BTreeMap<u16, bool>,
    dec: BTreeMap<u16, bool>,
    keypad_application: bool,
    modify_other_keys: u8,
    /// The Kitty keyboard state of each buffer: primary first, alternate second.
    ///
    /// The protocol gives each screen its own stack, so a full-screen application's negotiation
    /// cannot leak into the shell's when it exits. One shared stack would leave the shell speaking
    /// a protocol it never asked for.
    kitty: [KittyState; 2],
    /// Whether the backend this session owns asked for win32 input.
    ///
    /// What the owned backend sent, and nothing more. Keeping a console nested inside the session
    /// from disabling the outer console's mode is that inner boundary's behaviour rather than this
    /// host's; what this host owes is that neither the request nor the disable is ever forwarded
    /// to a client, which the engine's policy does.
    win32_input: bool,
}

/// One buffer's Kitty keyboard negotiation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct KittyState {
    flags: Option<u8>,
    stack: Vec<u8>,
}

impl ModeState {
    /// The state a fresh session starts in.
    ///
    /// DEC modes 7 (autowrap), 12 (cursor blink) and 25 (cursor visible) start set, matching the
    /// pinned terminfo entry; so does mode 8 (auto repeat), which every terminal starts in. A session
    /// that started with it reset would have a restoration write `CSI ? 8 l` to a terminal whose
    /// application never asked for it. Everything else starts reset.
    #[must_use]
    pub fn new() -> Self {
        let mut dec = BTreeMap::new();
        for mode in TRACKED_DEC_MODES {
            dec.insert(*mode, matches!(mode, 7 | 8 | 12 | 25));
        }
        for mode in ALTERNATE_BUFFER_MODES {
            dec.insert(*mode, false);
        }
        let mut ansi = BTreeMap::new();
        for mode in TRACKED_ANSI_MODES {
            ansi.insert(*mode, false);
        }
        Self {
            ansi,
            dec,
            keypad_application: false,
            modify_other_keys: 0,
            kitty: [KittyState::default(), KittyState::default()],
            win32_input: false,
        }
    }

    /// Records a set or reset of a tracked mode. Returns whether the mode is tracked at all.
    pub fn set(&mut self, kind: ModeKind, mode: u16, enabled: bool) -> bool {
        match kind {
            ModeKind::Ansi => match self.ansi.get_mut(&mode) {
                Some(slot) => {
                    *slot = enabled;
                    true
                }
                None => false,
            },
            ModeKind::Dec => {
                if mode == MODE_WIN32_INPUT {
                    self.win32_input = enabled;
                    return true;
                }
                // Modes 47, 1047 and 1049 all name one thing: whether the alternate buffer is
                // active. Recording them separately would let the tracker disagree with the grid
                // about which screen is showing.
                if ALTERNATE_BUFFER_MODES.contains(&mode) {
                    for alias in ALTERNATE_BUFFER_MODES {
                        self.dec.insert(*alias, enabled);
                    }
                    return true;
                }
                // The mouse tracking is one state, as xterm and Terminal.app keep it: a set of one
                // of the three replaces the one in force, and a reset of any of them turns tracking
                // off, whichever of them had set it. The mouse encoding is one state too, and
                // xterm's rule decides it: a set of 1005 or 1006 replaces the encoding in force, and
                // a reset returns the default only when it names the encoding in force; a reset of
                // the other mode changes nothing.
                if let Some(group) = mouse_state_group(mode) {
                    if !enabled
                        && group == MOUSE_ENCODING_MODES
                        && !self.dec.get(&mode).copied().unwrap_or(false)
                    {
                        return true;
                    }
                    for member in group {
                        if let Some(slot) = self.dec.get_mut(member) {
                            *slot = enabled && *member == mode;
                        }
                    }
                    return true;
                }
                match self.dec.get_mut(&mode) {
                    Some(slot) => {
                        *slot = enabled;
                        // DECNKM is the other spelling of the keypad state.
                        if mode == 66 {
                            self.keypad_application = enabled;
                        }
                        true
                    }
                    None => false,
                }
            }
        }
    }

    /// Whether a tracked mode is set.
    #[must_use]
    pub fn is_set(&self, kind: ModeKind, mode: u16) -> bool {
        match kind {
            ModeKind::Ansi => self.ansi.get(&mode).copied().unwrap_or(false),
            ModeKind::Dec => {
                if mode == MODE_WIN32_INPUT {
                    return self.win32_input;
                }
                self.dec.get(&mode).copied().unwrap_or(false)
            }
        }
    }

    /// The DECRQM answer for one mode.
    #[must_use]
    pub fn report(&self, kind: ModeKind, mode: u16) -> ModeReport {
        match kind {
            ModeKind::Ansi => match self.ansi.get(&mode) {
                Some(true) => ModeReport::Set,
                Some(false) => ModeReport::Reset,
                None => ModeReport::NotRecognised,
            },
            ModeKind::Dec => {
                // Their own rows in the class table. Each one is answered honestly rather than
                // tracked as though the profile implemented it.
                match mode {
                    MODE_DECCOLM => return ModeReport::PermanentlyReset,
                    MODE_GRAPHEME_CLUSTERING | MODE_INBAND_RESIZE => {
                        return ModeReport::NotRecognised;
                    }
                    MODE_WIN32_INPUT => {
                        return if self.win32_input {
                            ModeReport::Set
                        } else {
                            ModeReport::Reset
                        };
                    }
                    _ => {}
                }
                match self.dec.get(&mode) {
                    Some(true) => ModeReport::Set,
                    Some(false) => ModeReport::Reset,
                    None => ModeReport::NotRecognised,
                }
            }
        }
    }

    /// Whether the keypad is in application mode.
    #[must_use]
    pub const fn keypad_application(&self) -> bool {
        self.keypad_application
    }

    /// Records DECKPAM, DECKPNM or DEC mode 66, which all name the same state.
    pub fn set_keypad_application(&mut self, application: bool) {
        self.keypad_application = application;
        self.dec.insert(66, application);
    }

    /// Whether the ConPTY win32 input mode is on for the owned backend.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn win32_input(&self) -> bool {
        self.win32_input
    }

    /// What this session can honestly say about the input it carries for the owned backend.
    ///
    /// The backend asked for records, or it did not. Nothing here claims a fidelity a client's
    /// input does not have: a client without console records sends legacy VT input on either path.
    #[must_use]
    pub const fn backend_input_fidelity(&self) -> crate::win32::Fidelity {
        if self.win32_input {
            crate::win32::Fidelity::Records
        } else {
            crate::win32::Fidelity::LegacyVt
        }
    }

    /// The `modifyOtherKeys` level.
    #[must_use]
    pub const fn modify_other_keys(&self) -> u8 {
        self.modify_other_keys
    }

    /// Records a `modifyOtherKeys` resource change. Only resource 4 is qualified.
    ///
    /// `CSI > m` with no resource resets every resource to its initial value, and `CSI > 4 m` with
    /// no value resets that one. Both mean level zero here.
    pub const fn set_modify_other_keys(&mut self, resource: Option<u8>, value: Option<u8>) -> bool {
        match resource {
            None => {
                self.modify_other_keys = 0;
                true
            }
            Some(4) => {
                self.modify_other_keys = match value {
                    None => 0,
                    Some(level) if level > 2 => 2,
                    Some(level) => level,
                };
                true
            }
            Some(_) => false,
        }
    }

    /// Which buffer's keyboard negotiation is in force.
    fn kitty_slot(&self) -> usize {
        usize::from(self.is_set(ModeKind::Dec, 1049))
    }

    /// The active Kitty keyboard flags, when the protocol is in use.
    #[must_use]
    pub fn kitty_flags(&self) -> Option<u8> {
        self.kitty[self.kitty_slot()].flags
    }

    /// Pushes Kitty keyboard flags, keeping only the qualified bits.
    pub fn push_kitty(&mut self, flags: u8) {
        let slot = self.kitty_slot();
        let state = &mut self.kitty[slot];
        if state.stack.len() >= KITTY_STACK_DEPTH {
            state.stack.remove(0);
        }
        state.stack.push(state.flags.unwrap_or(0));
        state.flags = Some(flags & KITTY_QUALIFIED_FLAGS);
    }

    /// Pops `count` entries from the Kitty keyboard flag stack.
    ///
    /// The protocol's default is one entry, and so is an explicit zero, because a parameter of zero
    /// takes the sequence's default.
    pub fn pop_kitty(&mut self, count: usize) {
        let slot = self.kitty_slot();
        let state = &mut self.kitty[slot];
        for _ in 0..count.max(1) {
            match state.stack.pop() {
                Some(previous) => state.flags = Some(previous),
                None => {
                    state.flags = None;
                    break;
                }
            }
        }
    }

    /// Sets the Kitty keyboard flags in place, honouring the set, or, and and modes.
    pub fn set_kitty(&mut self, flags: u8, mode: u8) {
        let qualified = flags & KITTY_QUALIFIED_FLAGS;
        let slot = self.kitty_slot();
        let state = &mut self.kitty[slot];
        let current = state.flags.unwrap_or(0);
        let next = match mode {
            2 => current | qualified,
            3 => current & !qualified,
            _ => qualified,
        };
        state.flags = Some(next);
    }

    /// The encoding an input path must produce to control this application.
    ///
    /// An attachment that cannot produce it is refused rather than allowed to send an encoding the
    /// application does not accept.
    #[must_use]
    pub fn keyboard_encoding(&self) -> KeyboardEncoding {
        match self.kitty_flags() {
            Some(flags) if flags != 0 => KeyboardEncoding::Kitty(flags),
            _ => {
                if self.modify_other_keys > 0 {
                    KeyboardEncoding::ModifyOtherKeys(self.modify_other_keys)
                } else {
                    KeyboardEncoding::Legacy
                }
            }
        }
    }

    /// Applies a full reset: every mode returns to its initial value.
    pub fn full_reset(&mut self) {
        *self = Self::new();
    }

    /// Applies a soft reset.
    ///
    /// DECSTR touches a named set of state and leaves the rest alone, and the tracker resets
    /// exactly what the canonical grid resets. Resetting more would put the two out of step in the
    /// other direction, which is just as wrong as resetting less.
    ///
    /// The set is: application cursor keys (1), reverse video (5), origin mode (6), autowrap (7,
    /// which DECSTR sets rather than clears, following xterm), reverse wraparound (45), the keypad
    /// (66), left and right margin mode (69), insert mode (4), the alternate buffer, the character
    /// sets and `modifyOtherKeys`. Line feed mode, the cursor modes, the mouse modes, bracketed
    /// paste, synchronised output and the backend's own input mode all survive.
    pub fn soft_reset(&mut self) {
        for mode in [1u16, 5, 6, 45, 69] {
            self.dec.insert(mode, false);
        }
        self.dec.insert(7, true);
        self.set_keypad_application(false);
        self.ansi.insert(4, false);
        for alias in ALTERNATE_BUFFER_MODES {
            self.dec.insert(*alias, false);
        }
        self.modify_other_keys = 0;
    }

    /// One buffer's Kitty keyboard negotiation, for a snapshot.
    ///
    /// Both buffers are carried, because a restored session may leave the alternate buffer later
    /// and has to speak what the primary buffer negotiated when it does.
    #[must_use]
    pub fn kitty_buffer(&self, alternate: bool) -> (Option<u8>, Vec<u8>) {
        let state = &self.kitty[usize::from(alternate)];
        (state.flags, state.stack.clone())
    }

    /// Restores the keyboard negotiation state from a snapshot.
    ///
    /// Every entry goes through the same bound an entry from the session does. A snapshot is state
    /// this session once held, but it arrives from outside, and a restoration that took it at its
    /// word could put back flags the profile does not advertise or a stack deeper than one a
    /// session can build.
    #[cfg(any(test, feature = "testing"))]
    pub fn restore_keyboard(&mut self, modify_other_keys: u8, buffers: [(Option<u8>, Vec<u8>); 2]) {
        self.modify_other_keys = modify_other_keys.min(2);
        for (slot, (flags, stack)) in buffers.into_iter().enumerate() {
            let state = &mut self.kitty[slot];
            state.flags = flags.map(|flags| flags & KITTY_QUALIFIED_FLAGS);
            // Into an array of exactly the entries kept, not the one that arrived: a vector
            // carries the room it was built with, and a snapshot could have been built with a
            // great deal of it.
            state.stack = stack
                .into_iter()
                .take(KITTY_STACK_DEPTH)
                .map(|entry| entry & KITTY_QUALIFIED_FLAGS)
                .collect();
            state.stack.shrink_to_fit();
        }
    }

    /// Whether a client is told about this mode, in a snapshot or in a change since one.
    ///
    /// Every mode except the backend's own input mode. Section 8 terminates mode 9001 at the
    /// boundary that owns it and never broadcasts it to a remote client, so it is in neither
    /// [`Self::tracked`] nor a delta.
    #[must_use]
    pub const fn is_told_to_clients(kind: ModeKind, mode: u16) -> bool {
        !matches!(kind, ModeKind::Dec) || mode != MODE_WIN32_INPUT
    }

    /// Every tracked mode and its value, for a snapshot.
    ///
    /// The backend's own input mode is **not** here. A snapshot is what a client is served and what
    /// a restoration paints back into a terminal, and mode 9001 is the one mode that must never
    /// reach either: section 8 terminates it at the boundary that owns it and never broadcasts it
    /// to a remote client. Carrying it in a snapshot would do exactly that, as a set on a Windows
    /// session and as a reset on every other one. `ModeState::win32_input` is how this host reads
    /// what its own backend asked for.
    #[must_use]
    pub fn tracked(&self) -> Vec<(ModeKind, u16, bool)> {
        let mut out = Vec::with_capacity(self.ansi.len() + self.dec.len());
        for (mode, value) in &self.ansi {
            out.push((ModeKind::Ansi, *mode, *value));
        }
        for (mode, value) in &self.dec {
            out.push((ModeKind::Dec, *mode, *value));
        }
        out
    }
}

impl Default for ModeState {
    fn default() -> Self {
        Self::new()
    }
}
