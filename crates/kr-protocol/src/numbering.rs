//! The numbers a reader whose history has a bound is shown.
//!
//! A sequence that counts everything a host recorded says, at its first number the reader may be
//! shown, how much happened before the reader's history began. Section 10 keeps what lies before a
//! grant's bound from a reader of it, and a count of it is something about it. So a reader whose
//! history does not reach every moment is shown each number of such a sequence as the sequence's
//! own, from where its history starts, plus an offset the reader cannot know. The offset is a keyed
//! digest that only a host holds the key of; this module holds the arithmetic and nothing of the
//! key, so a program that numbers output and does not hold the store's secret can use it.
//!
//! The reader gives these numbers back, and a number that is not the offset's sum with a number
//! from where its history starts to the furthest it can have been shown is refused as one this host
//! did not give it. That is not where the sequence ends: a reader is not told where it ends, and a
//! refusal of every number past it would tell it.
//!
//! What this leaves is the difference between two numbers a reader is shown. An entry recorded
//! after its history began but dated before it is not the reader's, and the place it holds in the
//! sequence is a step of one the reader sees between two entries. The owner and a reader whose
//! history starts at the beginning of time are shown the sequence's own numbers.

/// The least offset, and so the least number a reader is shown: 2^60.
///
/// An offset is drawn from `[OFFSET_FLOOR, 2 * OFFSET_FLOOR)`. A sequence a host counts does not
/// reach an offset's size, so a number a reader sends back that is not an offset's sum with a
/// position of the sequence is told by that.
pub const OFFSET_FLOOR: u64 = 1 << 60;

/// What a number is drawn for: the offsets and tokens of two domains are unrelated, so two numbers
/// a reader is shown from two domains say nothing of each other.
///
/// One rule decides what a domain is: numbers that the contract compares or links share one
/// domain, and counters that nothing compares keep their own. A domain's label is an input of
/// every offset and token drawn for it, so changing one changes every number shown for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Domain {
    /// A session's output positions: every cursor the output methods compare.
    Output,
    /// A transcript node.
    Node,
    /// The broker's resource snapshot `cursor` and its stream's `sequence` and `parent_sequence`:
    /// a view installs the snapshot and applies the events whose `sequence` is above its `cursor`,
    /// and `parent_sequence` names the previous event's `sequence`, so the three share one offset.
    ResourceSequence,
    /// An attachment's join order.
    Attachment,
    /// The broker's stream generation, which a client only compares for equality.
    Generation,
    /// The broker's snapshot identity, which a client only compares for equality.
    Snapshot,
    /// A projection's generation, which a client only compares for equality.
    ProjectionGeneration,
    /// A capability record's revision, which a client only compares for equality.
    Capability,
    /// An agent binding's revision, which a client only compares for equality.
    Binding,
    /// An attention item's revision, which a client only echoes.
    Revision,
    /// A completed turn's version, which a client only echoes.
    TurnVersion,
    /// A terminal geometry owner's epoch, which a client only echoes.
    Geometry,
    /// An input lease's epoch, which a client only echoes.
    InputLease,
    /// The cursors of one session's attention change log that a visit acknowledges.
    VisitCursor,
    /// The versions of one change set: a reader whose history starts at a moment is shown a
    /// version as the host's number plus the change set's offset, from the first version it
    /// reaches.
    ChangeSetVersion,
}

impl Domain {
    /// Every domain, in declaration order.
    pub const ALL: [Self; 15] = [
        Self::Output,
        Self::Node,
        Self::ResourceSequence,
        Self::Attachment,
        Self::Generation,
        Self::Snapshot,
        Self::ProjectionGeneration,
        Self::Capability,
        Self::Binding,
        Self::Revision,
        Self::TurnVersion,
        Self::Geometry,
        Self::InputLease,
        Self::VisitCursor,
        Self::ChangeSetVersion,
    ];

    /// Returns the label the domain's offsets and tokens are drawn under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Output => "output",
            Self::Node => "node",
            Self::ResourceSequence => "resource-sequence",
            Self::Attachment => "attachment",
            Self::Generation => "generation",
            Self::Snapshot => "snapshot",
            Self::ProjectionGeneration => "projection-generation",
            Self::Capability => "capability",
            Self::Binding => "binding",
            Self::Revision => "revision",
            Self::TurnVersion => "turn-version",
            Self::Geometry => "geometry",
            Self::InputLease => "input-lease",
            Self::VisitCursor => "visit-cursor",
            Self::ChangeSetVersion => "change-set-version",
        }
    }
}

/// The inventory of the protocol's numbered fields, which the tests hold to the generated schema.
#[cfg(any(test, feature = "testing"))]
pub mod inventory;

/// How one sequence is numbered for one reader whose history has a bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offset {
    /// What is added to a position to number it for this reader.
    offset: u64,
    /// The lowest position of a retained entry this reader's history reaches, or where the
    /// sequence ends when it reaches none: no position is shown lower.
    floor: u64,
    /// The furthest this reader can have been shown: just past the last entry its history
    /// reaches, or where its visit stands when that is further.
    ceiling: u64,
}

impl Offset {
    /// Numbers a sequence by `offset` for a reader whose history reaches it from `floor` as far as
    /// `ceiling`.
    #[must_use]
    pub const fn new(offset: u64, floor: u64, ceiling: u64) -> Self {
        Self {
            offset,
            floor,
            ceiling,
        }
    }

    /// Returns the number this reader is shown for one of the sequence's positions.
    ///
    /// A position below where the sequence starts for the reader is shown as that place: the
    /// reader is told nothing of what lies before it, and a position it has not got to yet is
    /// where its history starts.
    #[must_use]
    pub const fn shown(&self, position: u64) -> u64 {
        let place = if position < self.floor {
            self.floor
        } else {
            position
        };
        place.saturating_add(self.offset)
    }

    /// Returns the sequence's own position for a number this reader sends back, or none when the
    /// number is not one this host gives this reader: below the first number it is shown, or past
    /// the furthest it can have been shown.
    ///
    /// The lowest number taken is the first one shown, not the offset. A number between the two
    /// would be taken and one below the offset would not, and a reader that tried numbers down from
    /// its first would find the offset where the answer changed, and so how many entries the
    /// sequence held before its history.
    #[must_use]
    pub const fn cursor(&self, shown: u64) -> Option<u64> {
        match shown.checked_sub(self.offset) {
            Some(position) if position >= self.floor && position <= self.ceiling => Some(position),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFFSET: u64 = OFFSET_FLOOR + 12_345;

    /// KR-REQ-10.49: every position a reader's history reaches is shown as a number that gives the
    /// same position back.
    #[test]
    fn a_shown_number_gives_back_the_position_it_stands_for_over_the_reach() {
        let numbering = Offset::new(OFFSET, 10, 20);
        for position in 10..=20 {
            assert_eq!(
                numbering.cursor(numbering.shown(position)),
                Some(position),
                "position {position}"
            );
        }
    }

    /// KR-REQ-10.49: a position before where the reader's history starts is shown as that place, so
    /// the number says nothing of how far before it the position was.
    #[test]
    fn a_position_before_the_reach_is_shown_as_where_the_reach_starts() {
        let numbering = Offset::new(OFFSET, 10, 20);
        assert_eq!(numbering.shown(0), numbering.shown(10));
        assert_eq!(numbering.shown(9), OFFSET + 10);
    }

    /// KR-REQ-10.49: a number below the first one shown, the offset itself and a number past the
    /// furthest one shown are not taken.
    #[test]
    fn a_number_outside_the_reach_is_not_taken() {
        let numbering = Offset::new(OFFSET, 10, 20);
        assert_eq!(numbering.cursor(numbering.shown(10) - 1), None);
        assert_eq!(numbering.cursor(OFFSET), None, "the offset itself");
        assert_eq!(
            numbering.cursor(OFFSET + 5),
            None,
            "between the offset and the first"
        );
        assert_eq!(numbering.cursor(numbering.shown(20) + 1), None);
        assert_eq!(
            numbering.cursor(5),
            None,
            "a position of the sequence's own"
        );
        assert_eq!(numbering.cursor(u64::MAX), None);
    }

    /// KR-REQ-10.49: every domain is listed once and has a label of its own, because the offsets
    /// and tokens of a domain are drawn under its label and two domains that shared one would
    /// share them.
    #[test]
    fn every_domain_is_listed_once_with_a_label_of_its_own() {
        let mut labels = std::collections::BTreeSet::new();
        for (index, domain) in Domain::ALL.iter().enumerate() {
            assert_eq!(*domain as usize, index, "{domain:?} is out of order");
            let label = domain.label();
            assert!(
                !label.is_empty()
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte == b'-'),
                "{domain:?}: {label:?}"
            );
            assert!(labels.insert(label), "{label} is the label of two domains");
        }
    }

    /// A number at the top of the range stays there: the sum saturates and does not wrap round to
    /// a small number that would be taken as a position.
    #[test]
    fn a_number_at_the_top_of_the_range_saturates() {
        let numbering = Offset::new(u64::MAX - 5, 0, u64::MAX);
        assert_eq!(numbering.shown(10), u64::MAX);
        assert_eq!(numbering.shown(u64::MAX), u64::MAX);
    }
}
