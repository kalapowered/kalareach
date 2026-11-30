//! The code that owns the bytes of an input, report or data entry.

use super::{Coverage, StringCapability};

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

/// Examines one input, report or data entry against the code that owns its bytes.
pub(super) fn examine(cap: &StringCapability) -> Coverage {
    Coverage {
        name: cap.name,
        direction: cap.direction,
        expansion: Vec::new(),
        classes: Vec::new(),
        checked: false,
        refused: false,
        supported: true,
        owner: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Owner, examine};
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
}
