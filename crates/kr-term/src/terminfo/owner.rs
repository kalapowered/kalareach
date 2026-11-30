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
//!   encoding with application cursor keys, the mode the database's own `smkx` sets;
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
//! A name that no rule knows is reported as not examined, never as covered.

use kr_keys::{
    Arrow, Key, KeyEvent, KeyboardEncoding, Keypad, Modifiers, MouseAction, MouseButton,
    MouseEncoding, MouseEvent,
};

use super::{Coverage, Direction, StringCapability, expand, strings};
use crate::engine::{Engine, EngineConfig};
use crate::lane::LaneGate;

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

/// The keyboard encoding a key entry is held to: the ordinary one with application cursor keys,
/// which is DEC mode 1, the mode the database's own `smkx` sets.
const KEY_ENCODING: KeyboardEncoding = KeyboardEncoding::Legacy {
    application_cursor_keys: true,
};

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

/// Examines one input, report or data entry against the code that owns its bytes.
///
/// The record carries the owner's bytes or glyphs, and `supported` is true only when the entry
/// equals them. An entry that no rule knows, or whose owner gave no answer, is not examined.
pub(super) fn examine(cap: &StringCapability) -> Coverage {
    let examination = match cap.direction {
        Direction::Input => key(cap),
        Direction::Report => reply(cap),
        Direction::Data => table(cap),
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
fn key(cap: &StringCapability) -> Option<Examination> {
    let bytes = key_bytes(cap.name)?;
    let expansion = expand(cap.value, cap.arguments);
    Some(Examination {
        equal: expansion == bytes,
        expansion,
        owner: Owner::Key(bytes),
    })
}

/// The bytes the encoder sends for the entry `name` stands for, or `None` for a name that no rule
/// knows or a key that the encoder has no spelling for.
fn key_bytes(name: &str) -> Option<Vec<u8>> {
    match name {
        "kmous" => mouse_prefix(),
        "PS" => paste_marker(true),
        "PE" => paste_marker(false),
        _ => kr_keys::key(key_event(name)?, KEY_ENCODING).ok(),
    }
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
    if digits.starts_with('0') {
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
fn reply(cap: &StringCapability) -> Option<Examination> {
    match cap.name {
        // The device attributes reply carries no parameter of the cursor.
        "u8" => report("u9", "", expand(cap.value, cap.arguments)),
        // The cursor position report, from a cursor position the examination sets.
        "u6" => report(
            "u7",
            &format!("\x1b[{CURSOR_ROW};{CURSOR_COLUMN}H"),
            position_pattern(cap.value, [CURSOR_ROW, CURSOR_COLUMN])?,
        ),
        _ => None,
    }
}

/// The engine's answer to the capability named `query`, once `setup` has been fed to it, beside the
/// entry's own bytes `expansion`.
fn report(query: &str, setup: &str, expansion: Vec<u8>) -> Option<Examination> {
    let query = strings().iter().find(|found| found.name == query)?;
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
fn table(cap: &StringCapability) -> Option<Examination> {
    if cap.name != "acsc" {
        return None;
    }
    let smacs = strings().iter().find(|found| found.name == "smacs")?;
    let designation = expand(smacs.value, smacs.arguments);
    let characters: Vec<char> = cap.value.chars().collect();
    let pairs = characters.chunks_exact(2);
    let mut equal = pairs.remainder().is_empty();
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
    use super::{Owner, answer, examine, is_one_drawn_glyph};
    use crate::terminfo::{Direction, StringCapability};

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
}
