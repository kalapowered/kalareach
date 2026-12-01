//! The code that owns the bytes of an input, report or data entry, and the examination that holds
//! the entry to it.
//!
//! An output entry is a sequence the application writes, and the class table says what it is. The
//! other entries are not: an input entry is what a key sends, a report entry is the shape of a
//! reply, and `acsc` is a table of glyphs. Each has an owner, the code that produces those bytes,
//! and an entry is supported only when it equals what its owner produces:
//!
//! - an input entry is a key, owned by the client's key encoder. The entry's name says which key
//!   (the rule is by name, not a list of entries) and the encoder spells it under the ordinary
//!   encoding and the cursor key mode that the description's own `smkx` selects, read from the
//!   string by feeding it to a fresh engine. Only the ordinary encoding is used: a string that
//!   negotiates another keyboard protocol is not supported, so the description's own strings never
//!   move a terminal off the ordinary encoding. The keyboard state that an attach installs from
//!   the session, and what an application negotiates by itself, are not the description's and are
//!   not examined here. The encoder has no application keypad spelling for any key, so a keypad
//!   entry, the centre key's included, is examined only while that string selects no keypad (the
//!   centre key follows the cursor key mode: `kr_keys::key` spells it with the encoding's
//!   `application_cursor_keys`);
//! - a report entry is a reply, owned by the engine. `u8` is the answer to the query `u9` expands
//!   to, and `u6` is the answer to the query `u7` expands to, at a cursor position the examination
//!   sets, beside the entry's own pattern filled in for that position, which is the expansion the
//!   record holds for it. The `u6` pattern is the form of the reply to read, not a `tparm` string,
//!   so the examination fills in its `%i` and `%d` itself, and an entry that does not stand for both
//!   coordinates is not examined;
//! - the data entry `acsc` is a table, owned by the line-drawing set that `smacs` designates, which
//!   the grid library draws. The examination designates the set on a fresh engine, sends the second
//!   character of each pair, which is what the terminal is sent, and reads the glyph that was drawn.
//!   The first character of a pair is the curses name an application asks for, and the set draws the
//!   name's glyph when that character is sent. A pair is supported when the two glyphs are the same
//!   and are one glyph that is not the character itself.
//!
//! The two strings that set and reset the key modes are held to the same reading. `smkx` is
//! supported when it sets the application cursor keys and changes no other mode, keypad or keyboard
//! state: not another ANSI or DEC mode, not the keypad, because no entry can name an application
//! keypad form while the encoder spells none, and not the keyboard state, the `modifyOtherKeys`
//! level and the Kitty flags that change the bytes of a key. `rmkx` is supported when it resets the
//! cursor keys after `smkx` and changes no other mode, keypad or keyboard state. Both are held to
//! that from the same list of starts, the fresh engine and the states an application can leave
//! behind. Those states together move every mode off its default, though no one of them does: a
//! state holds one mouse tracking mode and one mouse encoding, and each mouse mode is the one in
//! force in a state of its own. So a string that sets or resets another mode is seen even when that
//! mode stands at its default in a fresh engine. A string that names DEC mode 9001 is refused by
//! name: the mode state holds it but the engine leaves it alone, so no comparison of states could
//! judge such a string.
//!
//! The check compares the mode state only, as a limit: a string that changes anything outside it,
//! such as one that clears the screen or sets a scroll region, is not seen by it.
//!
//! A name that no rule knows is reported as not examined, never as covered.

use kr_keys::{
    Arrow, Key, KeyEvent, KeyboardEncoding, Keypad, Modifiers, MouseAction, MouseButton,
    MouseEncoding, MouseEvent,
};

use super::{Coverage, Direction, StringCapability, expand};
use crate::engine::{Engine, EngineConfig};
use crate::event::Event;
use crate::lane::LaneGate;
use crate::lexer::Lexer;
use crate::modes::{
    KeyboardEncoding as Negotiated, MOUSE_ENCODING_MODES, MOUSE_TRACKING_MODES, ModeKind, ModeState,
};
use crate::policy::requests_win32_input;

/// What the owner of an input, report or data entry produced, and so which kind the entry is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    /// A key: the bytes the client's key encoder sends for the key the entry names.
    Key(Vec<u8>),
    /// A reply: the bytes the engine answers the entry's query with.
    Reply(Vec<u8>),
    /// A table: the glyph the engine draws for each character the entry maps, in the entry's order.
    Table(Vec<(char, String)>),
}

impl Owner {
    /// The name of the kind of entry this owner stands for.
    #[must_use]
    pub const fn class(&self) -> &'static str {
        match self {
            Self::Key(_) => "key",
            Self::Reply(_) => "reply",
            Self::Table(_) => "table",
        }
    }
}

/// DEC mode 1, which makes the cursor keys send their application forms.
const CURSOR_KEYS_MODE: u16 = 1;
/// DEC mode 66, the other spelling of the application keypad that DECKPAM sets.
const KEYPAD_MODE: u16 = 66;

/// What a description's mode-setting string selects, read from the string itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SelectedModes {
    /// DEC mode 1: the cursor keys send their application forms.
    pub application_cursor_keys: bool,
    /// DECKPAM or DEC mode 66: the keypad sends its application forms.
    pub application_keypad: bool,
    /// The keyboard protocol the string ends in: the `modifyOtherKeys` level or the Kitty flags that
    /// it negotiates, or the ordinary encoding when it negotiates none. A string that negotiates
    /// one is not supported.
    pub keyboard: Negotiated,
    /// Every other mode the string changes, as the engine tracks it.
    pub others: Vec<(ModeKind, u16)>,
}

/// The modes that `smkx` selects in `description`, read by feeding the string to a fresh engine and
/// comparing the modes it tracks with a fresh engine's, beside the keypad and the keyboard protocol
/// the engine ends in, or `None` when it holds no `smkx`. A supported string selects the cursor
/// keys and no other mode, keypad or keyboard state.
pub(super) fn selected_modes(description: &[StringCapability]) -> Option<SelectedModes> {
    let smkx = named(description, "smkx")?;
    let before = engine_after(&[])?;
    let after = engine_after(&[&expand(smkx.value, smkx.arguments)])?;
    let was = before.modes().tracked();
    let others = after
        .modes()
        .tracked()
        .into_iter()
        .filter(|entry| !was.contains(entry))
        .map(|(kind, mode, _)| (kind, mode))
        .filter(|&(kind, mode)| {
            kind != ModeKind::Dec || (mode != CURSOR_KEYS_MODE && mode != KEYPAD_MODE)
        })
        .collect();
    Some(SelectedModes {
        application_cursor_keys: after.modes().is_set(ModeKind::Dec, CURSOR_KEYS_MODE),
        application_keypad: after.modes().keypad_application(),
        keyboard: after.modes().keyboard_encoding(),
        others,
    })
}

/// Whether the mode string `name` of `description` is what the examination of the keys rests on:
/// `smkx` sets the application cursor keys and `rmkx` resets them, and neither changes any other
/// mode, keypad or keyboard state, whatever value those have. `smkx` is read from a fresh
/// engine, which is what the keys are examined under, and both strings are held to it from the same
/// list of starts, the fresh engine and the states an application can leave behind. Any other name
/// is not a mode string, and is not held to anything here.
pub(super) fn mode_string_supported(description: &[StringCapability], name: &str) -> bool {
    match name {
        "smkx" => {
            selected_modes(description)
                == Some(SelectedModes {
                    application_cursor_keys: true,
                    application_keypad: false,
                    keyboard: Negotiated::Legacy,
                    others: Vec::new(),
                })
                && changes_only_the_cursor_keys(description, name, &start_states())
        }
        "rmkx" => changes_only_the_cursor_keys(description, name, &start_states()),
        _ => true,
    }
}

/// The states a mode string is held from, each as the bytes that bring a fresh engine to it: the
/// fresh engine itself, where the modes stand at their defaults, and the states an application can
/// leave behind.
fn start_states() -> Vec<Vec<u8>> {
    let mut starts = vec![Vec::new()];
    starts.extend(chosen_states());
    starts
}

/// The states an application can leave the session in before a mode string runs, each as the bytes
/// that bring a fresh engine to it: the tracked modes away from their defaults, with one mouse mode
/// in force. The mouse tracking modes are one state, so are the mouse encodings, and a reset of an
/// encoding that is not in force changes nothing, so no one state moves every mouse mode. Each of
/// the mouse modes is the one in force in a state of its own, and the states together move every
/// tracked mode off its default.
fn chosen_states() -> Vec<Vec<u8>> {
    MOUSE_TRACKING_MODES
        .iter()
        .chain(MOUSE_ENCODING_MODES)
        .map(|&mouse| away_from_defaults(mouse))
        .collect()
}

/// The bytes that bring a fresh engine to the state of an application that has chosen every mode
/// away from its default: each tracked mode has the opposite value, the `modifyOtherKeys` level is
/// one and a Kitty flag is pushed. The switches leave 1003 and 1006 in force, as the last of each
/// kind; `mouse`, a mouse mode, is set after them and is the one in force.
fn away_from_defaults(mouse: u16) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (kind, mode, default) in ModeState::new().tracked() {
        bytes.extend(switch(kind, mode, !default));
    }
    bytes.extend_from_slice(b"\x1b[>4;1m\x1b[>1u");
    bytes.extend(switch(ModeKind::Dec, mouse, true));
    bytes
}

/// `CSI Ps h` or `CSI Ps l` for an ANSI mode, and `CSI ? Ps h` or `CSI ? Ps l` for a DEC mode.
fn switch(kind: ModeKind, mode: u16, on: bool) -> Vec<u8> {
    let private = if kind == ModeKind::Dec { "?" } else { "" };
    let final_byte = if on { 'h' } else { 'l' };
    format!("\x1b[{private}{mode}{final_byte}").into_bytes()
}

/// Whether the mode string `name`, `smkx` or `rmkx`, changes the cursor key mode and no other mode,
/// keypad or keyboard state from every one of `starts`: `smkx` sets it, and `rmkx` resets it after
/// `smkx` has run. What the string leaves has to be the start's own state with the cursor key mode
/// set or reset, so a string that resets or sets another mode, the keypad, the `modifyOtherKeys`
/// level or the Kitty flags fails from any start in which that changes a value. A string that names
/// DEC mode 9001 fails whatever the states are, because the engine does not apply that mode.
///
/// The comparison is of the mode state only, a limit of the check: a string that changes anything
/// outside it, such as one that clears the screen or sets a scroll region, is not seen by it.
fn changes_only_the_cursor_keys(
    description: &[StringCapability],
    name: &str,
    starts: &[Vec<u8>],
) -> bool {
    let (Some(smkx), Some(string)) = (named(description, "smkx"), named(description, name)) else {
        return false;
    };
    let selects = name == "smkx";
    let set = expand(smkx.value, smkx.arguments);
    let own = expand(string.value, string.arguments);
    !names_win32_input(&own)
        && !starts.is_empty()
        && starts.iter().all(|start| {
            let mut inputs: Vec<&[u8]> = vec![start];
            if !selects {
                inputs.push(&set);
            }
            inputs.push(&own);
            match (engine_after(&[start]), engine_after(&inputs)) {
                (Some(before), Some(after)) => {
                    let mut expected = before.modes().clone();
                    expected.set(ModeKind::Dec, CURSOR_KEYS_MODE, selects);
                    *after.modes() == expected
                }
                _ => false,
            }
        })
}

/// Whether `bytes` set or reset DEC mode 9001, alone or among other modes.
///
/// The mode state holds that mode, but it is not one of the tracked modes, and the engine leaves it
/// alone on a Unix backend, so no comparison of states sees a string that names it. A mode string
/// that does is refused by name. The test of each sequence is the policy layer's own.
fn names_win32_input(bytes: &[u8]) -> bool {
    let mut lexer = Lexer::new();
    let mut events: Vec<Event> = Vec::new();
    lexer.feed(bytes, &mut events);
    lexer.close(&mut events);
    events.iter().any(requests_win32_input)
}

/// The entry of `description` called `name`.
fn named<'a>(description: &'a [StringCapability], name: &str) -> Option<&'a StringCapability> {
    description.iter().find(|found| found.name == name)
}

/// A fresh engine that has been fed each of `inputs` in order.
fn engine_after(inputs: &[&[u8]]) -> Option<Engine> {
    let mut engine = Engine::new(EngineConfig::default()).ok()?;
    for input in inputs {
        engine.feed(input, 0);
    }
    engine.quiesce(0);
    Some(engine)
}

/// Where the examination puts the cursor for `u6`, counted from one as the reply counts. Both are
/// above one and differ, so a reply that swaps the two, or counts from zero, differs.
const CURSOR_ROW: i32 = 5;
const CURSOR_COLUMN: i32 = 10;

/// What the owner produced for one entry, and the entry's own bytes beside it.
struct Examination {
    /// What the owner produced.
    owner: Owner,
    /// The entry's own value, expanded.
    expansion: Vec<u8>,
    /// Whether the entry equals what the owner produced.
    equal: bool,
}

/// Examines one input, report or data entry of `description` against the code that owns its bytes.
///
/// The record carries the owner's bytes or glyphs, and `supported` is true only when the entry
/// equals them. An entry that no rule knows, or whose owner gave no answer, is not examined. The
/// strings an entry depends on, the mode-setting string of a key and the queries of a reply, are
/// read from `description` too.
pub(super) fn examine_in(description: &[StringCapability], cap: &StringCapability) -> Coverage {
    let examination = match cap.direction {
        Direction::Input => key(description, cap),
        Direction::Report => reply(description, cap),
        Direction::Data => table(description, cap),
        Direction::Output => None,
    };
    let (expansion, checked, supported, owner) = match examination {
        Some(found) => (found.expansion, true, found.equal, Some(found.owner)),
        None => (Vec::new(), false, false, None),
    };
    Coverage {
        name: cap.name,
        direction: cap.direction,
        expansion,
        classes: Vec::new(),
        checked,
        refused: false,
        supported,
        owner,
    }
}

/// An input entry against the bytes the client's key encoder sends for the key its name gives.
fn key(description: &[StringCapability], cap: &StringCapability) -> Option<Examination> {
    let bytes = key_bytes(description, cap.name)?;
    let expansion = expand(cap.value, cap.arguments);
    Some(Examination {
        equal: expansion == bytes,
        expansion,
        owner: Owner::Key(bytes),
    })
}

/// The bytes the encoder sends for the entry `name` stands for, under the cursor key mode and the
/// keypad that `description`'s own `smkx` selects, or `None` for a name that no rule knows, a
/// description with no `smkx` and a key that the encoder has no spelling for.
///
/// The keys are examined under the ordinary encoding only. A setting string that selects another
/// keyboard protocol, the `modifyOtherKeys` level or the Kitty flags, is not supported, so the
/// description's own strings never move a terminal off the ordinary encoding. The claim is about
/// those strings only: a description whose setting string negotiates another level fails as a whole
/// through that string, whatever its key entries read, and the keyboard state that an attach
/// installs from the session or that an application negotiates by itself is not examined here.
fn key_bytes(description: &[StringCapability], name: &str) -> Option<Vec<u8>> {
    match name {
        "kmous" => mouse_prefix(),
        "PS" => paste_marker(true),
        "PE" => paste_marker(false),
        _ => {
            let event = key_event(name)?;
            let modes = selected_modes(description)?;
            // The encoder spells no keypad key in its application form.
            if modes.application_keypad && is_keypad_key(name) {
                return None;
            }
            let application_cursor_keys = modes.application_cursor_keys;
            let encoding = KeyboardEncoding::Legacy {
                application_cursor_keys,
            };
            kr_keys::key(event, encoding).ok()
        }
    }
}

/// Whether the entry `name` is a key of the keypad, which the application keypad spells differently.
fn is_keypad_key(name: &str) -> bool {
    matches!(name, "kb2" | "kent")
}

/// The key event a key entry's name stands for.
fn key_event(name: &str) -> Option<KeyEvent> {
    plain_key(name)
        .or_else(|| function_key(name))
        .or_else(|| modified_key(name))
}

/// The names of one key each, which carry no modifier digit.
fn plain_key(name: &str) -> Option<KeyEvent> {
    let (key, modifiers) = match name {
        "kb2" => (Key::Keypad(Keypad::Begin), Modifiers::NONE),
        "kbs" => (Key::Backspace, Modifiers::NONE),
        "kcbt" => (Key::Tab, Modifiers::shift()),
        "kcub1" => (Key::Arrow(Arrow::Left), Modifiers::NONE),
        "kcud1" => (Key::Arrow(Arrow::Down), Modifiers::NONE),
        "kcuf1" => (Key::Arrow(Arrow::Right), Modifiers::NONE),
        "kcuu1" => (Key::Arrow(Arrow::Up), Modifiers::NONE),
        "kdch1" => (Key::Delete, Modifiers::NONE),
        "kend" => (Key::End, Modifiers::NONE),
        "kent" => (Key::Keypad(Keypad::Enter), Modifiers::NONE),
        "khome" => (Key::Home, Modifiers::NONE),
        "kich1" => (Key::Insert, Modifiers::NONE),
        "kind" => (Key::Arrow(Arrow::Down), Modifiers::shift()),
        "knp" => (Key::PageDown, Modifiers::NONE),
        "kpp" => (Key::PageUp, Modifiers::NONE),
        "kri" => (Key::Arrow(Arrow::Up), Modifiers::shift()),
        _ => return None,
    };
    Some(KeyEvent::with(key, modifiers))
}

/// `kf1` to `kf63`: the twelve function keys, then the same twelve with Shift, Control, Shift and
/// Control, and Alt, and the first three with Shift and Alt.
fn function_key(name: &str) -> Option<KeyEvent> {
    let digits = name.strip_prefix("kf")?;
    // Digits only, without a sign or a leading zero: `parse` would read `+5` as 5.
    if digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number: u8 = digits.parse().ok()?;
    if !(1..=63).contains(&number) {
        return None;
    }
    let modifiers = match (number - 1) / 12 {
        0 => Modifiers::NONE,
        1 => Modifiers::shift(),
        2 => Modifiers::control(),
        3 => Modifiers {
            shift: true,
            control: true,
            ..Modifiers::NONE
        },
        4 => Modifiers {
            alt: true,
            ..Modifiers::NONE
        },
        _ => Modifiers {
            shift: true,
            alt: true,
            ..Modifiers::NONE
        },
    };
    Some(KeyEvent::with(
        Key::Function((number - 1) % 12 + 1),
        modifiers,
    ))
}

/// The modified navigation keys: `k`, the base key (`DC` Delete, `DN` Down, `END` End, `HOM` Home,
/// `IC` Insert, `LFT` Left, `NXT` Page down, `PRV` Page up, `RIT` Right, `UP` Up) and a modifier
/// digit from 3 to 7, which is xterm's modifier parameter (a bit set, plus one). No digit is Shift,
/// which is parameter 2.
fn modified_key(name: &str) -> Option<KeyEvent> {
    const BASES: [(&str, Key); 10] = [
        ("DC", Key::Delete),
        ("DN", Key::Arrow(Arrow::Down)),
        ("END", Key::End),
        ("HOM", Key::Home),
        ("IC", Key::Insert),
        ("LFT", Key::Arrow(Arrow::Left)),
        ("NXT", Key::PageDown),
        ("PRV", Key::PageUp),
        ("RIT", Key::Arrow(Arrow::Right)),
        ("UP", Key::Arrow(Arrow::Up)),
    ];
    let rest = name.strip_prefix('k')?;
    let (digit, key) = BASES
        .iter()
        .find_map(|(base, key)| Some((rest.strip_prefix(base)?, *key)))?;
    let parameter = match digit {
        "" => 2,
        "3" => 3,
        "4" => 4,
        "5" => 5,
        "6" => 6,
        "7" => 7,
        _ => return None,
    };
    let mask = parameter - 1;
    Some(KeyEvent::with(
        key,
        Modifiers {
            shift: mask & 1 != 0,
            alt: mask & 2 != 0,
            control: mask & 4 != 0,
            superkey: false,
        },
    ))
}

/// The three bytes every mouse report in the original form begins with, which `kmous` names.
fn mouse_prefix() -> Option<Vec<u8>> {
    let report = kr_keys::mouse(
        MouseEvent {
            action: MouseAction::Press(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: Modifiers::NONE,
        },
        MouseEncoding::X10,
    )
    .ok()?;
    report.get(..3).map(<[u8]>::to_vec)
}

/// The bytes `paste` puts before a text in bracketed form, or after it.
fn paste_marker(start: bool) -> Option<Vec<u8>> {
    let framed = kr_keys::paste("x", true);
    let at = framed.iter().position(|byte| *byte == b'x')?;
    Some(if start {
        framed[..at].to_vec()
    } else {
        framed[at + 1..].to_vec()
    })
}

/// A report entry against the engine's answer to the query that the entry's own query expands to.
fn reply(description: &[StringCapability], cap: &StringCapability) -> Option<Examination> {
    match cap.name {
        // The device attributes reply carries no parameter of the cursor.
        "u8" => report(description, "u9", "", expand(cap.value, cap.arguments)),
        // The cursor position report, from a cursor position the examination sets.
        "u6" => report(
            description,
            "u7",
            &format!("\x1b[{CURSOR_ROW};{CURSOR_COLUMN}H"),
            position_pattern(cap.value, [CURSOR_ROW, CURSOR_COLUMN])?,
        ),
        _ => None,
    }
}

/// The engine's answer to the capability named `query`, once `setup` has been fed to it, beside the
/// entry's own bytes `expansion`.
fn report(
    description: &[StringCapability],
    query: &str,
    setup: &str,
    expansion: Vec<u8>,
) -> Option<Examination> {
    let query = named(description, query)?;
    let bytes = answer(setup.as_bytes(), &expand(query.value, query.arguments))?;
    Some(Examination {
        equal: expansion == bytes,
        expansion,
        owner: Owner::Reply(bytes),
    })
}

/// A cursor position report's pattern, filled in for a cursor `position` (row, column, counted from
/// one, as the reply counts).
///
/// Terminfo spells this entry the way a program matches the reply, not as a program that prints
/// it: it never pushes a parameter, so `expand` would print zeros. `%d` stands for the next number
/// of the position, and `%i` says that the numbers count from zero while the reply counts from one.
/// The pattern has to stand for both numbers: a literal reply, or a pattern with one coordinate
/// fixed, would equal the reply at the examined position and at no other. A pattern with another
/// number of slots, or any other directive, is not one this examination knows, and gives `None`.
fn position_pattern(pattern: &str, position: [i32; 2]) -> Option<Vec<u8>> {
    let mut numbers = position.iter().map(|from_one| from_one - 1);
    let mut offset = 0;
    let mut filled = Vec::new();
    let mut bytes = pattern.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            filled.push(byte);
            continue;
        }
        match bytes.next()? {
            b'i' => offset = 1,
            b'd' => filled.extend((numbers.next()? + offset).to_string().into_bytes()),
            b'%' => filled.push(b'%'),
            _ => return None,
        }
    }
    // Both numbers were used. A number left over is a coordinate that the pattern fixes.
    numbers.next().is_none().then_some(filled)
}

/// The one reply a fresh engine writes to `query`, after `setup` has been fed to it.
fn answer(setup: &[u8], query: &[u8]) -> Option<Vec<u8>> {
    let mut engine = Engine::new(EngineConfig::default()).ok()?;
    engine.feed(setup, 0);
    engine.feed(query, 0);
    let replies = engine.lane_mut().drain(LaneGate::default(), 4096, 0);
    match replies.as_slice() {
        [only] => Some(only.bytes().to_vec()),
        _ => None,
    }
}

/// `acsc` against what the engine draws once `smacs` has designated the line-drawing set.
fn table(description: &[StringCapability], cap: &StringCapability) -> Option<Examination> {
    if cap.name != "acsc" {
        return None;
    }
    let smacs = named(description, "smacs")?;
    let designation = expand(smacs.value, smacs.arguments);
    let characters: Vec<char> = cap.value.chars().collect();
    let pairs = characters.chunks_exact(2);
    // A table of no pairs draws nothing, and a character with no partner is not a pair.
    let mut equal = !characters.is_empty() && pairs.remainder().is_empty();
    let mut glyphs = Vec::new();
    for pair in pairs {
        // The first character is the curses name an application asks for, and the set draws the
        // glyph that the name stands for when that character is sent. The second is what the
        // terminal is sent, so its glyph has to be the name's.
        let (name, sent) = (pair[0], pair[1]);
        let glyph = drawn(&designation, sent)?;
        let expected = drawn(&designation, name)?;
        equal &= glyph == expected && is_one_drawn_glyph(&glyph, sent);
        glyphs.push((sent, glyph));
    }
    Some(Examination {
        equal,
        expansion: expand(cap.value, cap.arguments),
        owner: Owner::Table(glyphs),
    })
}

/// Whether `glyph`, what the engine drew in the cell for `sent`, is one glyph and not the character
/// itself, which is what a pair of the line-drawing set promises. An empty cell is not one glyph.
fn is_one_drawn_glyph(glyph: &str, sent: char) -> bool {
    glyph.chars().count() == 1 && glyph != sent.to_string()
}

/// The glyph a fresh engine draws in its first cell for `sent`, after `designation`.
fn drawn(designation: &[u8], sent: char) -> Option<String> {
    let mut engine = Engine::new(EngineConfig::default()).ok()?;
    engine.feed(designation, 0);
    let mut buffer = [0; 4];
    engine.feed(sent.encode_utf8(&mut buffer).as_bytes(), 0);
    engine.quiesce(0);
    let rows = engine.grid().visible_rows();
    let text: String = rows
        .first()?
        .runs
        .iter()
        .map(|run| run.text.as_str())
        .collect();
    Some(text.trim_end().to_owned())
}

#[cfg(test)]
mod tests {
    use super::{
        Negotiated, Owner, SelectedModes, answer, away_from_defaults, chosen_states, engine_after,
        examine_in, is_one_drawn_glyph, selected_modes,
    };
    use crate::modes::ModeKind;
    use crate::terminfo::{Coverage, Direction, StringCapability, coverage_of, strings};

    /// An entry examined within the pinned description.
    fn examine(cap: &StringCapability) -> Coverage {
        examine_in(strings(), cap)
    }

    fn capability(
        name: &'static str,
        value: &'static str,
        direction: Direction,
    ) -> StringCapability {
        StringCapability {
            name,
            value,
            arguments: &[],
            direction,
        }
    }

    /// The setting and the resetting string of the pinned description, as they stand.
    const PINNED_SMKX: &str = "\x1b[?1h";
    const PINNED_RMKX: &str = "\x1b[?1l";
    /// The setting string that selects the application keypad as well, in its two spellings.
    const KEYPAD_SMKX: [&str; 2] = ["\x1b[?1h\x1b=", "\x1b[?1h\x1b[?66h"];

    /// A description of the case's own: the pinned entries with `smkx` and `rmkx` given the values
    /// the case names, and `extra` entries appended.
    fn planted(
        smkx: &'static str,
        rmkx: &'static str,
        extra: &[StringCapability],
    ) -> Vec<StringCapability> {
        let mut description: Vec<StringCapability> = strings()
            .iter()
            .map(|cap| match cap.name {
                "smkx" => StringCapability {
                    value: smkx,
                    ..*cap
                },
                "rmkx" => StringCapability {
                    value: rmkx,
                    ..*cap
                },
                _ => *cap,
            })
            .collect();
        description.extend_from_slice(extra);
        description
    }

    /// The record of the entry `name`.
    fn entry<'a>(coverage: &'a [Coverage], name: &str) -> &'a Coverage {
        coverage
            .iter()
            .find(|found| found.name == name)
            .unwrap_or_else(|| panic!("the description has no entry {name}"))
    }

    /// KR-REQ-08.11: a name that no rule knows is reported as not examined, never as covered.
    #[test]
    fn a_name_no_rule_knows_is_not_covered() {
        for direction in [Direction::Input, Direction::Report, Direction::Data] {
            let entry = examine(&capability("kzz9", "\x1b[99~", direction));
            assert!(!entry.checked, "{direction:?}: nothing was examined");
            assert!(
                !entry.supported,
                "{direction:?}: an unknown name is not covered"
            );
            assert!(entry.owner.is_none(), "{direction:?}: no owner spoke");
        }
    }

    /// KR-REQ-08.11: the examination reads the owner. A copy of an entry with one value changed is
    /// not supported and the record holds the owner's bytes, not the entry's own; the same entry with
    /// its right value is supported.
    #[test]
    fn a_key_entry_that_differs_from_the_encoder_is_not_supported() {
        let cases: [(&str, &str, &str, &[u8]); 3] = [
            ("kf5", "\x1b[14~", "\x1b[15~", b"\x1b[15~"),
            ("kbs", "\x08", "\x7f", b"\x7f"),
            ("PS", "\x1b[201~", "\x1b[200~", b"\x1b[200~"),
        ];
        for (name, wrong, right, owner) in cases {
            let changed = examine(&capability(name, wrong, Direction::Input));
            assert!(changed.checked, "{name} was examined");
            assert!(
                !changed.supported,
                "{name} with a changed value is not supported"
            );
            assert_eq!(
                changed.owner,
                Some(Owner::Key(owner.to_vec())),
                "{name}: the record holds the encoder's bytes"
            );
            let kept = examine(&capability(name, right, Direction::Input));
            assert!(
                kept.checked && kept.supported,
                "{name} with its own value is supported"
            );
        }
    }

    /// KR-REQ-08.11: a report entry with another parameter is not supported, and the record holds the
    /// engine's reply.
    #[test]
    fn a_report_entry_that_differs_from_the_reply_is_not_supported() {
        let changed = examine(&capability("u8", "\x1b[?62;23c", Direction::Report));
        assert!(changed.checked);
        assert!(!changed.supported);
        assert_eq!(
            changed.owner,
            Some(Owner::Reply(b"\x1b[?62;22c".to_vec())),
            "the record holds the engine's reply"
        );
        let kept = examine(&capability("u8", "\x1b[?62;22c", Direction::Report));
        assert!(kept.checked && kept.supported);
    }

    /// KR-REQ-08.11: a table entry that maps a character the line-drawing set does not draw is not
    /// supported, and the record holds the glyph the engine drew, which is the character itself.
    #[test]
    fn a_table_entry_with_an_undrawn_pair_is_not_supported() {
        let changed = examine(&capability("acsc", "qqAA", Direction::Data));
        assert!(changed.checked);
        assert!(!changed.supported);
        assert_eq!(
            changed.owner,
            Some(Owner::Table(vec![
                ('q', "\u{2500}".to_owned()),
                ('A', "A".to_owned()),
            ])),
            "the record holds what the engine drew for each pair"
        );
        let kept = examine(&capability("acsc", "qqxx", Direction::Data));
        assert!(kept.checked && kept.supported);
    }

    /// KR-REQ-08.11: the first character of a pair is the curses name an application asks for, and
    /// the engine draws the second. A table that exchanges the names of two pairs would draw a
    /// vertical line for the horizontal one, so it is not supported; the record holds the glyph that
    /// was drawn for each character sent.
    #[test]
    fn a_table_entry_that_exchanges_two_names_is_not_supported() {
        let changed = examine(&capability("acsc", "xqqx", Direction::Data));
        assert!(changed.checked);
        assert!(
            !changed.supported,
            "the pairs xq and qx give each line the other's glyph"
        );
        assert_eq!(
            changed.owner,
            Some(Owner::Table(vec![
                ('q', "\u{2500}".to_owned()),
                ('x', "\u{2502}".to_owned()),
            ])),
            "the record holds what the engine drew for each character sent"
        );
        let kept = examine(&capability("acsc", "qqxx", Direction::Data));
        assert!(kept.checked && kept.supported);
    }

    /// KR-REQ-08.11: a table of an odd number of characters has a character with no partner, so it
    /// is not a table of pairs and is not supported.
    #[test]
    fn a_table_entry_with_an_odd_number_of_characters_is_not_supported() {
        let changed = examine(&capability("acsc", "qqx", Direction::Data));
        assert!(changed.checked, "the whole pair was examined");
        assert!(!changed.supported, "a character with no partner");
    }

    /// KR-REQ-08.11: a pair whose character the engine draws as an empty cell is not supported, and
    /// the record holds the empty glyph.
    #[test]
    fn a_table_entry_that_draws_an_empty_cell_is_not_supported() {
        let changed = examine(&capability("acsc", "  ", Direction::Data));
        assert!(changed.checked);
        assert!(!changed.supported, "a space draws nothing");
        assert_eq!(
            changed.owner,
            Some(Owner::Table(vec![(' ', String::new())])),
            "the record holds the empty cell"
        );
    }

    /// KR-REQ-08.11: a cell is a drawn glyph only when it holds one glyph that is not the character
    /// itself: an empty cell, two glyphs and the character are each refused.
    #[test]
    fn a_cell_is_a_drawn_glyph_only_when_it_holds_one_glyph_other_than_the_character() {
        assert!(is_one_drawn_glyph("\u{2500}", 'q'));
        assert!(!is_one_drawn_glyph("", 'q'), "an empty cell");
        assert!(
            !is_one_drawn_glyph("\u{2500}\u{2500}", 'q'),
            "two glyphs in one cell"
        );
        assert!(!is_one_drawn_glyph("q", 'q'), "the character itself");
    }

    /// KR-REQ-08.11: the cursor position pattern stands for both coordinates. A literal reply, a
    /// pattern with the column fixed and a pattern with a third slot do not, so none is supported
    /// even where the fixed coordinates happen to equal the reply at the examined position.
    #[test]
    fn a_cursor_position_pattern_needs_both_coordinate_slots() {
        let right = examine(&capability("u6", "\x1b[%i%d;%dR", Direction::Report));
        assert!(right.checked && right.supported, "both slots filled");
        for pattern in ["\x1b[5;10R", "\x1b[%i%d;10R", "\x1b[%i%d;%d;%dR"] {
            let entry = examine(&capability("u6", pattern, Direction::Report));
            assert!(
                !entry.supported,
                "{pattern:?} does not stand for both coordinates"
            );
        }
    }

    /// KR-REQ-08.11: a query that gets no reply, or two, has no answer: the examination reads the
    /// one reply the engine writes and nothing else.
    #[test]
    fn a_query_without_exactly_one_reply_has_no_answer() {
        assert_eq!(
            answer(b"", b"\x1b[c"),
            Some(b"\x1b[?62;22c".to_vec()),
            "one reply"
        );
        assert_eq!(answer(b"", b""), None, "no reply");
        assert_eq!(answer(b"", b"\x1b[c\x1b[c"), None, "two replies");
    }

    /// KR-REQ-08.11: a function key name with a leading zero is not a name the database holds, so no
    /// rule knows it and it is reported as not examined, even with the bytes of the key it resembles.
    #[test]
    fn a_function_key_name_with_a_leading_zero_is_not_covered() {
        let entry = examine(&capability("kf05", "\x1b[15~", Direction::Input));
        assert!(!entry.checked, "nothing was examined");
        assert!(!entry.supported, "kf05 is not kf5");
        assert!(entry.owner.is_none(), "no owner spoke");
    }

    /// KR-REQ-08.11: a function key name with a sign is not a name the database holds either, so it
    /// is reported as not examined and is not read as the plain name.
    #[test]
    fn a_function_key_name_with_a_sign_is_not_covered() {
        for name in ["kf+5", "kf-5"] {
            let found = examine(&capability(name, "\x1b[15~", Direction::Input));
            assert!(!found.checked, "{name}: nothing was examined");
            assert!(!found.supported, "{name} is not kf5");
            assert!(found.owner.is_none(), "{name}: no owner spoke");
        }
    }

    /// KR-REQ-08.11: a line-drawing table with no pairs draws nothing, so it is not supported.
    #[test]
    fn an_empty_line_drawing_table_is_not_supported() {
        let found = examine(&capability("acsc", "", Direction::Data));
        assert!(found.checked, "the table was examined");
        assert!(!found.supported, "a table of no pairs draws nothing");
        assert_eq!(found.owner, Some(Owner::Table(Vec::new())));
    }

    /// KR-REQ-08.11: the pinned description's mode-setting string selects the application cursor
    /// keys and no other mode, keypad or keyboard state, read from the string itself; every entry
    /// that depends on that, the strings and the keys, is supported.
    #[test]
    fn the_pinned_mode_setting_string_selects_only_the_cursor_keys() {
        assert_eq!(
            selected_modes(strings()),
            Some(SelectedModes {
                application_cursor_keys: true,
                application_keypad: false,
                keyboard: Negotiated::Legacy,
                others: Vec::new(),
            })
        );
        let coverage = coverage_of(strings());
        for name in ["smkx", "rmkx", "kcuu1", "kb2"] {
            let found = entry(&coverage, name);
            assert!(found.checked && found.supported, "{name} is supported");
        }
    }

    /// KR-REQ-08.11: a mode-setting string that selects the application keypad again, in either of
    /// its spellings, is not supported while no entry names a keypad application form, and the report
    /// names the keypad as selected.
    #[test]
    fn a_mode_setting_string_that_selects_the_keypad_again_is_not_supported() {
        for smkx in KEYPAD_SMKX {
            let description = planted(smkx, PINNED_RMKX, &[]);
            assert_eq!(
                selected_modes(&description),
                Some(SelectedModes {
                    application_cursor_keys: true,
                    application_keypad: true,
                    keyboard: Negotiated::Legacy,
                    others: Vec::new(),
                }),
                "{smkx:?} selects the cursor keys and the keypad"
            );
            let coverage = coverage_of(&description);
            assert!(
                !entry(&coverage, "smkx").supported,
                "{smkx:?} selects a keypad that no entry names a form of"
            );
        }
    }

    /// KR-REQ-08.11: an entry that names the application keypad's Enter while the string selects no
    /// keypad is not supported, and the record holds the ordinary Return, which is what the keypad
    /// sends then. The same entry with that spelling is supported.
    #[test]
    fn a_keypad_application_entry_is_not_supported_while_the_string_selects_no_keypad() {
        let wrong = capability("kent", "\x1bOM", Direction::Input);
        let coverage = coverage_of(&planted(PINNED_SMKX, PINNED_RMKX, &[wrong]));
        let found = entry(&coverage, "kent");
        assert!(found.checked, "the entry was examined");
        assert!(!found.supported, "ESC O M is the application form");
        assert_eq!(found.owner, Some(Owner::Key(b"\r".to_vec())));
        let right = capability("kent", "\r", Direction::Input);
        let coverage = coverage_of(&planted(PINNED_SMKX, PINNED_RMKX, &[right]));
        let kept = entry(&coverage, "kent");
        assert!(kept.checked && kept.supported, "the numeric spelling");
    }

    /// KR-REQ-08.11: while the string selects the application keypad the client's key encoder has no
    /// spelling for a keypad key, so no keypad entry, the centre key's included, is examined or
    /// supported, whatever its bytes.
    #[test]
    fn no_keypad_entry_is_supported_while_the_string_selects_the_keypad() {
        let enter = capability("kent", "\x1bOM", Direction::Input);
        let coverage = coverage_of(&planted(KEYPAD_SMKX[0], PINNED_RMKX, &[enter]));
        for name in ["kent", "kb2"] {
            let found = entry(&coverage, name);
            assert!(!found.checked, "{name}: the encoder has no spelling");
            assert!(!found.supported, "{name} is not supported");
            assert!(found.owner.is_none(), "{name}: no owner spoke");
        }
    }

    /// KR-REQ-08.11: the resetting string resets exactly what the setting string set. The stock
    /// string also resets the keypad, which an application may have selected by itself, and a string
    /// that resets only the keypad leaves the cursor keys set; neither is supported.
    #[test]
    fn a_resetting_string_that_does_not_undo_exactly_the_setting_string_is_not_supported() {
        let cases = [
            (
                "\x1b[?1l\x1b>",
                "it also resets a keypad the application chose",
            ),
            ("\x1b>", "it leaves the cursor keys set"),
        ];
        for (rmkx, why) in cases {
            let coverage = coverage_of(&planted(PINNED_SMKX, rmkx, &[]));
            assert!(!entry(&coverage, "rmkx").supported, "{rmkx:?}: {why}");
        }
        let coverage = coverage_of(&planted(PINNED_SMKX, PINNED_RMKX, &[]));
        assert!(entry(&coverage, "rmkx").supported, "the pinned string");
    }

    /// KR-REQ-08.11: the examination reads the cursor key mode from the string. A string that selects
    /// no cursor mode holds the arrows to their ordinary forms, so the application forms the database
    /// pins are not supported and the record holds the ordinary form; a description with no
    /// mode-setting string has no mode to examine the keys under.
    #[test]
    fn a_key_entry_is_held_to_the_cursor_key_mode_that_the_string_selects() {
        let coverage = coverage_of(&planted("\x1b[?1l", PINNED_RMKX, &[]));
        let arrow = entry(&coverage, "kcuu1");
        assert!(arrow.checked, "the arrow was examined");
        assert!(!arrow.supported, "ESC O A is the application form");
        assert_eq!(arrow.owner, Some(Owner::Key(b"\x1b[A".to_vec())));
        assert!(
            !entry(&coverage, "smkx").supported,
            "a string that selects no cursor keys is not the pinned mode"
        );

        let without: Vec<StringCapability> = strings()
            .iter()
            .filter(|cap| cap.name != "smkx")
            .copied()
            .collect();
        assert_eq!(selected_modes(&without), None, "no string, no modes");
        let coverage = coverage_of(&without);
        let arrow = entry(&coverage, "kcuu1");
        assert!(!arrow.checked, "no mode to examine the key under");
        assert!(!arrow.supported);
    }

    /// KR-REQ-08.11: a mode-setting string that selects the application cursor keys and another mode
    /// is not supported, and the report names the other mode.
    #[test]
    fn a_mode_setting_string_that_selects_another_mode_is_not_supported() {
        let cases = [
            ("\x1b[?1h\x1b[?25l", (ModeKind::Dec, 25)),
            ("\x1b[?1h\x1b[?2004h", (ModeKind::Dec, 2004)),
        ];
        for (smkx, other) in cases {
            let description = planted(smkx, PINNED_RMKX, &[]);
            assert_eq!(
                selected_modes(&description),
                Some(SelectedModes {
                    application_cursor_keys: true,
                    application_keypad: false,
                    keyboard: Negotiated::Legacy,
                    others: vec![other],
                }),
                "{smkx:?} changes a mode besides the cursor keys"
            );
            let coverage = coverage_of(&description);
            assert!(!entry(&coverage, "smkx").supported, "{smkx:?}");
        }
    }

    /// KR-REQ-08.11: a mode-setting string that also changes what the key encoder sends, the
    /// `modifyOtherKeys` level or the Kitty flags, is not supported. The product never sends such a
    /// string, so the terminal that reads the description stays in the ordinary encoding, and the key
    /// entries are examined under it: the entry `kcbt` with `CSI Z`, which xterm would not send at
    /// level two, is still examined and supported, with the bytes of the ordinary encoding.
    #[test]
    fn a_mode_setting_string_that_changes_the_keyboard_protocol_is_not_supported() {
        let cases = [
            (
                "\x1b[?1h\x1b[>4;2m",
                "\x1b[?1l\x1b[>4m",
                "the modifyOtherKeys level",
                Negotiated::ModifyOtherKeys(2),
            ),
            (
                "\x1b[?1h\x1b[>1u",
                "\x1b[?1l\x1b[<u",
                "the Kitty flags",
                Negotiated::Kitty(1),
            ),
        ];
        for (smkx, rmkx, what, negotiated) in cases {
            let description = planted(smkx, rmkx, &[]);
            assert_eq!(
                selected_modes(&description).map(|modes| modes.keyboard),
                Some(negotiated),
                "{smkx:?} negotiates {what}"
            );
            let coverage = coverage_of(&description);
            assert!(
                !entry(&coverage, "smkx").supported,
                "{smkx:?} changes {what}"
            );
        }
        let coverage = coverage_of(&planted(cases[0].0, cases[0].1, &[]));
        let backtab = entry(&coverage, "kcbt");
        assert!(backtab.checked, "the entry was examined");
        assert!(
            backtab.supported,
            "CSI Z is what the ordinary encoding sends"
        );
        assert_eq!(backtab.owner, Some(Owner::Key(b"\x1b[Z".to_vec())));
    }

    /// Whether feeding `strings` to an engine that `start` brought to a state changes the cursor key
    /// mode to `on` and no other mode, keypad or keyboard state.
    fn only_the_cursor_keys_change(start: &[u8], strings: &[&str], on: bool) -> bool {
        let before = engine_after(&[start]).expect("an engine starts");
        let mut inputs: Vec<&[u8]> = vec![start];
        inputs.extend(strings.iter().map(|string| string.as_bytes()));
        let after = engine_after(&inputs).expect("an engine starts");
        let mut expected = before.modes().clone();
        expected.set(ModeKind::Dec, 1, on);
        *after.modes() == expected
    }

    /// KR-REQ-08.11: the resetting string resets the cursor keys and no other mode, whatever value
    /// the other modes have. Each string below resets or sets a mode that stands at its default in a
    /// fresh engine, so from the defaults it changes the cursor keys alone, as the old comparison saw;
    /// from the state of an application that has chosen every mode away from its default it changes
    /// another mode too. A string that resets only the cursor keys is supported from both.
    #[test]
    fn a_resetting_string_that_resets_another_mode_is_not_supported_from_any_start() {
        let cases = [
            ("\x1b[?1l\x1b[?2004l", "bracketed paste"),
            ("\x1b[?1l\x1b[?25h", "the cursor's visibility"),
            ("\x1b[?1l\x1b>", "the keypad"),
            ("\x1b[?1l\x1b[>4m", "the modifyOtherKeys level"),
            ("\x1b[?1l\x1b[<u", "the Kitty flags"),
        ];
        let away = away_from_defaults(1003);
        for (rmkx, what) in cases {
            assert!(
                only_the_cursor_keys_change(b"", &[PINNED_SMKX, rmkx], false),
                "{rmkx:?}: from the defaults it resets only the cursor keys"
            );
            assert!(
                !only_the_cursor_keys_change(&away, &[PINNED_SMKX, rmkx], false),
                "{rmkx:?}: from the chosen values it changes {what} too"
            );
            let coverage = coverage_of(&planted(PINNED_SMKX, rmkx, &[]));
            assert!(
                !entry(&coverage, "rmkx").supported,
                "{rmkx:?} changes {what}"
            );
        }
        for rmkx in [PINNED_RMKX, "\x1b[?1l\x1b[?1l"] {
            for start in [&b""[..], &away] {
                assert!(only_the_cursor_keys_change(
                    start,
                    &[PINNED_SMKX, rmkx],
                    false
                ));
            }
            let coverage = coverage_of(&planted(PINNED_SMKX, rmkx, &[]));
            assert!(
                entry(&coverage, "rmkx").supported,
                "{rmkx:?} resets only the cursor keys"
            );
        }
    }

    /// KR-REQ-08.11: the same for the setting string: one that also changes a mode that stands at its
    /// default, or the keypad or the keyboard state, is not supported even when it changes nothing
    /// else in a fresh engine.
    #[test]
    fn a_setting_string_that_changes_another_mode_is_not_supported_from_any_start() {
        let cases = [
            ("\x1b[?1h\x1b[?2004l", "bracketed paste"),
            ("\x1b[?1h\x1b[?25h", "the cursor's visibility"),
            ("\x1b[?1h\x1b>", "the keypad"),
            ("\x1b[?1h\x1b[>4m", "the modifyOtherKeys level"),
            ("\x1b[?1h\x1b[<u", "the Kitty flags"),
        ];
        let away = away_from_defaults(1003);
        for (smkx, what) in cases {
            assert!(
                only_the_cursor_keys_change(b"", &[smkx], true),
                "{smkx:?}: from the defaults it sets only the cursor keys"
            );
            assert!(
                !only_the_cursor_keys_change(&away, &[smkx], true),
                "{smkx:?}: from the chosen values it changes {what} too"
            );
            let coverage = coverage_of(&planted(smkx, PINNED_RMKX, &[]));
            assert!(
                !entry(&coverage, "smkx").supported,
                "{smkx:?} changes {what}"
            );
        }
        let coverage = coverage_of(&planted("\x1b[?1h\x1b[?1h", PINNED_RMKX, &[]));
        assert!(
            entry(&coverage, "smkx").supported,
            "a string that sets only the cursor keys"
        );
    }

    /// KR-REQ-08.11: a reset of the mouse encoding that is not in force changes nothing, so it is
    /// seen only from the state in which that encoding is the one in force: the start where an
    /// application chose 1006 does not show it, the start where it chose 1005 does.
    #[test]
    fn a_resetting_string_that_resets_a_mouse_mode_is_seen_from_the_state_that_names_it() {
        let rmkx = "\x1b[?1l\x1b[?1005l";
        assert!(
            only_the_cursor_keys_change(&away_from_defaults(1003), &[PINNED_SMKX, rmkx], false),
            "1006 is in force, so resetting 1005 changes nothing"
        );
        assert!(
            !only_the_cursor_keys_change(&away_from_defaults(1005), &[PINNED_SMKX, rmkx], false),
            "1005 is in force, so resetting it changes the encoding"
        );
        let coverage = coverage_of(&planted(PINNED_SMKX, rmkx, &[]));
        assert!(
            !entry(&coverage, "rmkx").supported,
            "{rmkx:?} resets the mouse encoding"
        );
    }

    /// KR-REQ-08.11: the resetting string is held from the fresh engine as well as from the states an
    /// application can leave behind. A string that sets a mode that stands at its default in a fresh
    /// engine changes it there, and changes nothing in a state where an application already set it.
    #[test]
    fn a_resetting_string_that_sets_another_mode_is_seen_from_the_fresh_engine() {
        let rmkx = "\x1b[?1l\x1b[?2004h";
        assert!(
            only_the_cursor_keys_change(&away_from_defaults(1003), &[PINNED_SMKX, rmkx], false),
            "bracketed paste is set already, so setting it changes nothing"
        );
        assert!(
            !only_the_cursor_keys_change(b"", &[PINNED_SMKX, rmkx], false),
            "a fresh engine has bracketed paste reset, so the string sets it"
        );
        let coverage = coverage_of(&planted(PINNED_SMKX, rmkx, &[]));
        assert!(
            !entry(&coverage, "rmkx").supported,
            "{rmkx:?} sets bracketed paste"
        );
    }

    /// KR-REQ-08.11: the setting string is held from the fresh engine by the whole mode state, as
    /// the resetting string is. A string that pushes a keyboard flag and pops it ends in the
    /// ordinary encoding, which is all the narrower reading of the keyboard protocol sees, but it
    /// leaves the keyboard state of the engine other than a fresh engine's. Both strings are held to
    /// the same start list, so each is refused.
    #[test]
    fn a_setting_string_that_pushes_and_pops_a_keyboard_flag_is_seen_from_the_fresh_engine() {
        let smkx = "\x1b[?1h\x1b[>1u\x1b[<u";
        let rmkx = "\x1b[?1l\x1b[>1u\x1b[<u";
        assert_eq!(
            selected_modes(&planted(smkx, PINNED_RMKX, &[])).map(|modes| modes.keyboard),
            Some(Negotiated::Legacy),
            "the narrower reading ends in the ordinary encoding"
        );
        assert!(
            !only_the_cursor_keys_change(b"", &[smkx], true),
            "{smkx:?} leaves the keyboard state of a fresh engine changed"
        );
        assert!(
            !only_the_cursor_keys_change(b"", &[PINNED_SMKX, rmkx], false),
            "{rmkx:?} leaves the keyboard state of a fresh engine changed"
        );
        let coverage = coverage_of(&planted(smkx, PINNED_RMKX, &[]));
        assert!(
            !entry(&coverage, "smkx").supported,
            "{smkx:?} pushes and pops a keyboard flag"
        );
        let coverage = coverage_of(&planted(PINNED_SMKX, rmkx, &[]));
        assert!(
            !entry(&coverage, "rmkx").supported,
            "{rmkx:?} pushes and pops a keyboard flag"
        );
    }

    /// KR-REQ-08.11: DEC mode 9001 is held in the mode state and is not one of the tracked modes,
    /// and the engine leaves it alone on a Unix backend, so a comparison of states sees nothing in a
    /// string that sets or resets it, from any start. A mode string that names it is refused by
    /// name, however it spells the mode.
    #[test]
    fn a_mode_string_that_names_the_win32_input_mode_is_not_supported() {
        let away = away_from_defaults(1003);
        let settings = [
            "\x1b[?1h\x1b[?9001h",
            "\x1b[?9001l\x1b[?1h",
            "\x1b[?1;9001h",
            "\x1b[?9001;1h",
        ];
        for smkx in settings {
            for start in [&b""[..], &away] {
                assert!(
                    only_the_cursor_keys_change(start, &[smkx], true),
                    "{smkx:?}: a comparison of states sees only the cursor keys change"
                );
            }
            let coverage = coverage_of(&planted(smkx, PINNED_RMKX, &[]));
            assert!(
                !entry(&coverage, "smkx").supported,
                "{smkx:?} names mode 9001"
            );
        }
        let resettings = [
            "\x1b[?1l\x1b[?9001l",
            "\x1b[?9001h\x1b[?1l",
            "\x1b[?1;9001l",
            "\x1b[?9001;1l",
        ];
        for rmkx in resettings {
            for start in [&b""[..], &away] {
                assert!(
                    only_the_cursor_keys_change(start, &[PINNED_SMKX, rmkx], false),
                    "{rmkx:?}: a comparison of states sees only the cursor keys change"
                );
            }
            let coverage = coverage_of(&planted(PINNED_SMKX, rmkx, &[]));
            assert!(
                !entry(&coverage, "rmkx").supported,
                "{rmkx:?} names mode 9001"
            );
        }
    }

    /// KR-REQ-08.11: the states that the mode strings are held from give every tracked mode a value
    /// that is not its default in at least one of them (the mouse tracking modes are one state and so
    /// are the mouse encodings, so each of those modes is the one in force in a state of its own), and
    /// they put the keypad, the `modifyOtherKeys` level and the Kitty flags away from theirs too.
    #[test]
    fn the_states_the_mode_strings_are_held_from_put_every_tracked_mode_off_its_default() {
        let defaults = engine_after(&[]).expect("an engine starts");
        let mut at_default: Vec<(ModeKind, u16)> = defaults
            .modes()
            .tracked()
            .into_iter()
            .map(|(kind, mode, _)| (kind, mode))
            .collect();
        let states = chosen_states();
        assert!(!states.is_empty(), "there are states to start from");
        for state in &states {
            let engine = engine_after(&[state]).expect("an engine starts");
            at_default.retain(|&(kind, mode)| {
                engine.modes().is_set(kind, mode) == defaults.modes().is_set(kind, mode)
            });
            assert!(engine.modes().keypad_application(), "the keypad is chosen");
            assert_eq!(engine.modes().modify_other_keys(), 1, "a level is chosen");
            assert_eq!(engine.modes().kitty_flags(), Some(1), "a flag is pushed");
        }
        assert!(
            at_default.is_empty(),
            "modes that no state moves off their default: {at_default:?}"
        );
    }

    /// KR-REQ-08.11: the resetting string undoes the setting string, so a description with no setting
    /// string has nothing for it to undo and its resetting string is not supported.
    #[test]
    fn a_resetting_string_is_not_supported_without_a_setting_string() {
        let without: Vec<StringCapability> = strings()
            .iter()
            .filter(|cap| cap.name != "smkx")
            .copied()
            .collect();
        let coverage = coverage_of(&without);
        assert!(!entry(&coverage, "rmkx").supported);
    }
}
