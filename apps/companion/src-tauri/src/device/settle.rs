//! The rule of the settle step: what this application remembers of the pairing in use, and
//! whether the choice that the contact owner holds stands, from the three things the step reads
//! in one view: the file that keeps the choice, the list of pairings, and the choice the owner
//! holds.
//!
//! The rule is one pure function. It reads nothing, writes nothing and ends nothing; the step in
//! the application's state applies its answer.

use kr_client::pairing::checkpoint::PairingId;

use super::InUse;
use super::usefile::{Mark, UseRead};

/// The choice that the contact owner holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holding {
    /// No choice, or none that a pairing names.
    Nothing,
    /// The host on this machine.
    Own,
    /// A paired host, by the pairing that its keeper is for.
    Pairing(PairingId),
}

/// What the read of the list of pairings came to.
pub(super) enum Listed<'a> {
    /// The pairings that stand, which may be none.
    Read(&'a [PairingId]),
    /// The list could not be read; the words say why.
    Unread(&'a str),
}

/// What the rule answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Settled {
    /// What the application remembers from now on.
    pub memory: InUse,
    /// Whether the choice that the owner holds ends: it is a keeper's choice of a pairing that the
    /// memory does not name.
    pub ends: bool,
}

/// The listed pairing that `mark` names.
fn named_by(listed: &[PairingId], mark: Mark) -> Option<PairingId> {
    listed.iter().copied().find(|id| Mark::of(id) == mark)
}

/// What the three reads say.
///
/// - The file names no pairing, or an absent file, with the list read: the memory says none.
/// - The file names a pairing that the list does not hold: the memory says none, and nothing is put
///   in its place.
/// - The file names a pairing that the list holds: the memory names it, and only a choice for that
///   pairing stands.
/// - A read failed (the file was unreadable, damaged or of an earlier shape, or the list could not
///   be read): the memory says that nothing is known, and no choice of a pairing stands.
///
/// The host on this machine is never ended by the rule: it is no pairing.
pub(super) fn settle(file: &UseRead, listed: &Listed<'_>, holding: Holding) -> Settled {
    let memory = match (file, listed) {
        (UseRead::Unreadable(words) | UseRead::Invalid(words), _) => unread_file(words),
        (UseRead::Old(_), _) => {
            unread_file("the saved choice of host is still of an earlier shape")
        }
        (_, Listed::Unread(words)) => InUse::Unknown((*words).to_owned()),
        (UseRead::Absent, Listed::Read(_)) => InUse::Nothing,
        (UseRead::State(state), Listed::Read(listed)) => state
            .in_use
            .and_then(|mark| named_by(listed, mark))
            .map_or(InUse::Nothing, InUse::Pairing),
    };
    let ends = matches!(holding, Holding::Pairing(held) if memory.pairing() != Some(held));
    Settled { memory, ends }
}

/// What the memory says while the file cannot be used: nothing is known.
fn unread_file(words: &str) -> InUse {
    InUse::Unknown(format!(
        "this computer could not read its saved choice of host: {words}"
    ))
}

#[cfg(test)]
mod tests {
    use kr_protocol::ids::DeviceId;
    use kr_protocol::scalars::{EndpointKey, Uuid};

    use super::super::usefile::UseState;
    use super::*;

    fn pairing(number: u8) -> PairingId {
        PairingId {
            host_device_id: DeviceId::new(Uuid::from_bytes([number; 16])),
            host_endpoint_id: EndpointKey::from_bytes([number; 32]),
            device_id: DeviceId::new(Uuid::from_bytes([number.wrapping_add(100); 16])),
        }
    }

    fn naming(id: Option<PairingId>) -> UseRead {
        UseRead::State(UseState {
            in_use: id.as_ref().map(Mark::of),
            seen: std::collections::BTreeSet::new(),
        })
    }

    fn unknown(answer: &Settled) -> bool {
        matches!(answer.memory, InUse::Unknown(_))
    }

    /// Row (a): a file that names none says none, and the keeper ends, however many pairings are
    /// listed; an absent file is the same.
    #[test]
    fn a_file_that_names_none_says_none_and_ends_the_keeper() {
        let listed = [pairing(1), pairing(2)];
        for file in [naming(None), UseRead::Absent] {
            let answer = settle(&file, &Listed::Read(&listed), Holding::Pairing(pairing(1)));
            assert_eq!(answer.memory, InUse::Nothing, "the memory says none");
            assert!(answer.ends, "the keeper ends");
        }
        let none_listed = settle(
            &UseRead::Absent,
            &Listed::Read(&[]),
            Holding::Pairing(pairing(1)),
        );
        assert_eq!(none_listed.memory, InUse::Nothing);
        assert!(none_listed.ends);
    }

    /// Row (b): a file that names a pairing that the list does not hold says none, puts no other
    /// pairing of the same host in its place, and ends the keeper.
    #[test]
    fn a_file_that_names_an_unlisted_pairing_says_none_and_ends_the_keeper() {
        let same_host_newer = PairingId {
            device_id: DeviceId::new(Uuid::from_bytes([77; 16])),
            ..pairing(1)
        };
        let listed = [same_host_newer, pairing(2)];
        let answer = settle(
            &naming(Some(pairing(1))),
            &Listed::Read(&listed),
            Holding::Pairing(pairing(1)),
        );
        assert_eq!(answer.memory, InUse::Nothing, "nothing is put in its place");
        assert!(answer.ends, "the keeper ends");
    }

    /// Row (c): a file that names a listed pairing names it in the memory, and only a keeper for
    /// that pairing stays.
    #[test]
    fn a_file_that_names_a_listed_pairing_names_it_and_keeps_only_its_keeper() {
        let listed = [pairing(1), pairing(2)];
        let file = naming(Some(pairing(2)));
        let kept = settle(&file, &Listed::Read(&listed), Holding::Pairing(pairing(2)));
        assert_eq!(kept.memory, InUse::Pairing(pairing(2)));
        assert!(!kept.ends, "the keeper of that pairing stays");

        let other = settle(&file, &Listed::Read(&listed), Holding::Pairing(pairing(1)));
        assert_eq!(other.memory, InUse::Pairing(pairing(2)));
        assert!(other.ends, "the keeper of another pairing ends");

        let same_host_older = PairingId {
            device_id: DeviceId::new(Uuid::from_bytes([77; 16])),
            ..pairing(2)
        };
        let older = settle(
            &file,
            &Listed::Read(&listed),
            Holding::Pairing(same_host_older),
        );
        assert!(older.ends, "pairings are compared, never hosts");
    }

    /// Row (d): a read that fails says that nothing is known, and ends every keeper.
    #[test]
    fn a_read_that_fails_says_not_known_and_ends_the_keeper() {
        let listed = [pairing(1)];
        let held = Holding::Pairing(pairing(1));
        for file in [
            UseRead::Unreadable("the file cannot be opened".to_owned()),
            UseRead::Invalid("the file is not a JSON value".to_owned()),
            UseRead::Old(DeviceId::new(Uuid::from_bytes([1; 16]))),
        ] {
            let answer = settle(&file, &Listed::Read(&listed), held);
            assert!(unknown(&answer), "the memory is not known: {file:?}");
            assert!(answer.ends, "the keeper ends: {file:?}");
        }
        for file in [naming(Some(pairing(1))), naming(None), UseRead::Absent] {
            let answer = settle(&file, &Listed::Unread("the records cannot be read"), held);
            assert_eq!(
                answer.memory,
                InUse::Unknown("the records cannot be read".to_owned()),
                "the words are the read's own: {file:?}"
            );
            assert!(answer.ends, "the keeper ends: {file:?}");
        }
    }

    /// The host on this machine and a state with no choice are left as they are, whatever the
    /// reads say.
    #[test]
    fn the_host_on_this_machine_and_no_choice_are_never_ended() {
        let listed = [pairing(1)];
        let reads = [
            (naming(Some(pairing(1))), Listed::Read(&listed)),
            (naming(None), Listed::Read(&listed)),
            (naming(Some(pairing(9))), Listed::Read(&listed)),
            (UseRead::Absent, Listed::Read(&[])),
            (
                UseRead::Invalid("damaged".to_owned()),
                Listed::Read(&listed),
            ),
            (naming(None), Listed::Unread("unread")),
        ];
        for (file, list) in &reads {
            for holding in [Holding::Own, Holding::Nothing] {
                assert!(
                    !settle(file, list, holding).ends,
                    "nothing is ended for {holding:?} over {file:?}"
                );
            }
        }
    }
}
