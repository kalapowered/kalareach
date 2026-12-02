//! Which entries of a directory's access-control list a copy staged inside a directory made there
//! does not receive.
//!
//! An apply to a Windows directory stages its copy inside a directory it makes in the destination's
//! directory, and then renames the copy into place. The copy is therefore an object made one level
//! below the directory, where a file made in the directory itself is an object made directly in it.
//! Windows hands a directory's entries to such objects by the flags each entry carries. The platform
//! documents them on `ACE_HEADER` (`AceFlags`):
//!
//! | Flag | Value | What the platform documentation says |
//! | --- | --- | --- |
//! | `OBJECT_INHERIT_ACE` | `0x01` | "Noncontainer child objects inherit the ACE as an effective ACE. For child objects that are containers, the ACE is inherited as an inherit-only ACE unless the NO_PROPAGATE_INHERIT_ACE bit flag is also set." |
//! | `CONTAINER_INHERIT_ACE` | `0x02` | "Child objects that are containers, such as directories, inherit the ACE as an effective ACE. The inherited ACE is inheritable unless the NO_PROPAGATE_INHERIT_ACE bit flag is also set." |
//! | `NO_PROPAGATE_INHERIT_ACE` | `0x04` | "If the ACE is inherited by a child object, the system clears the OBJECT_INHERIT_ACE and CONTAINER_INHERIT_ACE flags in the inherited ACE. This prevents the ACE from being inherited by subsequent generations of objects." |
//! | `INHERIT_ONLY_ACE` | `0x08` | "Indicates an inherit-only ACE, which does not control access to the object to which it is attached. If this flag is not set, the ACE is an effective ACE which controls access to the object to which it is attached. Both effective and inherit-only ACEs can be inherited depending on the state of the other inheritance flags." |
//! | `INHERITED_ACE` | `0x10` | "Indicates that the ACE was inherited. The system sets this bit when it propagates an inherited ACE to a child object." |
//!
//! Only two of those bits decide whether the copy misses an entry that a file made in the directory
//! receives. A file made directly in the directory receives an entry exactly when the entry holds
//! object-inherit. The copy receives it exactly when the entry holds object-inherit and does not
//! hold no-propagate: the staging directory takes the entry, as an effective entry for
//! container-inherit and as an inherit-only entry for object-inherit alone, and the copy takes it
//! from there; no-propagate clears both inherit flags on the entry the staging directory takes, so
//! nothing is left to hand on. An entry that holds object-inherit and no-propagate therefore
//! reaches the file and not the copy, whatever else it holds. Container-inherit, inherit-only and
//! the inherited bit, like the audit bits that a list of access entries never carries, change
//! neither side of that comparison, and neither do an entry's kind, its rights or its account.
//!
//! The answer is about a file made beside the staging directory and a file made inside it. It is
//! not about a person's access: it says nothing of whom an entry allows or denies, or of what.
//!
//! The same module reads the directory a file would be published into.
//! [`classify_destination_directory`] walks the directories above the file from an authorised root
//! without creating one, and hands the directory it reaches to a reader; the reader's answer is the
//! walk's answer. A directory that is not there carries no entry of its own, so it is
//! [`DestinationDirectory::Absent`]. A directory that cannot be opened for any other reason, a link,
//! a mount or a program holding it, is [`DestinationDirectory::Unopenable`], never taken for one that
//! is not there. [`classify_destination_list`] turns the result of reading a directory's list into
//! the answer, on every host: a failed read is [`DestinationDirectory::Unreadable`], and the
//! entries the directory holds and the entries it inherits are classified together. On Windows,
//! `read_destination_directory` reads the list of the directory it reaches, through the directory's
//! own handle, and gives the result to it.

use crate::authority::{AuthorisedDirectory, Escape, RelativeName};

/// `OBJECT_INHERIT_ACE`: the objects that are not containers, such as a file, inherit the entry as
/// an effective entry.
const OBJECT_INHERIT: u8 = 0x01;

/// `NO_PROPAGATE_INHERIT_ACE`: the system clears the inherit flags in the entry a child receives,
/// so no later generation of objects inherits it.
const NO_PROPAGATE_INHERIT: u8 = 0x04;

/// Whether an entry with these flags reaches a file made in its directory and not a copy staged
/// inside a directory made there.
const fn does_not_propagate(flags: u8) -> bool {
    flags & OBJECT_INHERIT != 0 && flags & NO_PROPAGATE_INHERIT != 0
}

/// Returns the positions of the entries that do not propagate, in the order they were given.
///
/// `flags` holds the inheritance flags of a directory's entries, own and inherited, in the order
/// they were read; a list read from a handle carries no inherited bit in them, and one that does is
/// answered the same. An empty answer says there are none.
#[must_use]
pub fn non_propagating_entries(flags: &[u8]) -> Vec<usize> {
    flags
        .iter()
        .enumerate()
        .filter(|(_, held)| does_not_propagate(**held))
        .map(|(position, _)| position)
        .collect()
}

/// What reading the directory a file would be published into said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DestinationDirectory {
    /// The directory is not there, so it carries no entry of its own.
    Absent,
    /// A file published there carries what a file made there does.
    Matches,
    /// The directory holds an entry that reaches a file made directly in it and not a copy staged
    /// inside a directory made there.
    DoesNotPropagate,
    /// The directory could not be opened, or one above it, for this reason.
    Unopenable(String),
    /// The directory's list could not be read, or holds an entry of a kind this host does not read,
    /// for this reason.
    Unreadable(String),
}

/// Answers for a directory from the result of reading its list.
///
/// `list` holds the inheritance flags of the entries the directory carries itself and the flags of
/// the entries it inherits, each in the order they were read. An entry that does not propagate
/// decides in either: the platform never hands such an entry on, but a descriptor already on disk
/// may hold one that is marked as inherited all the same. A list with none answers
/// [`DestinationDirectory::Matches`]. A read that failed answers
/// [`DestinationDirectory::Unreadable`] with its reason, never `Matches`.
pub fn classify_destination_list<E: std::fmt::Display>(
    list: Result<(&[u8], &[u8]), E>,
) -> DestinationDirectory {
    match list {
        Ok((own, inherited)) => {
            if own
                .iter()
                .chain(inherited)
                .any(|flags| does_not_propagate(*flags))
            {
                DestinationDirectory::DoesNotPropagate
            } else {
                DestinationDirectory::Matches
            }
        }
        Err(error) => DestinationDirectory::Unreadable(error.to_string()),
    }
}

/// Walks `parents` below `root`, creating no directory, and answers for the directory it reaches.
///
/// `root` is the authorised directory the walk starts from, or the reason it could not be had. A
/// name that is not there ends the walk with [`DestinationDirectory::Absent`]. Any other failure to
/// open a component, and a root that is an error, end it with [`DestinationDirectory::Unopenable`]
/// and the reason. A directory that opens is given to `read`, which runs once, and its answer is
/// returned. An empty `parents` reads `root` itself.
pub fn classify_destination_directory<E: std::fmt::Display>(
    root: Result<&AuthorisedDirectory, E>,
    parents: &[&str],
    read: impl FnOnce(&AuthorisedDirectory) -> DestinationDirectory,
) -> DestinationDirectory {
    let root = match root {
        Ok(root) => root,
        Err(error) => return DestinationDirectory::Unopenable(error.to_string()),
    };
    let mut opened: Option<AuthorisedDirectory> = None;
    for component in parents {
        let component = match RelativeName::parse(component) {
            Ok(component) => component,
            Err(error) => return DestinationDirectory::Unopenable(error.to_string()),
        };
        match opened.as_ref().unwrap_or(root).subdirectory(&component) {
            Ok(directory) => opened = Some(directory),
            // A directory that is not there carries no entry of its own.
            Err(Escape::NotFound { .. }) => return DestinationDirectory::Absent,
            Err(error) => return DestinationDirectory::Unopenable(error.to_string()),
        }
    }
    read(opened.as_ref().unwrap_or(root))
}

/// Reads the list of the directory a file would be published into, on Windows.
///
/// The directory is reached as [`classify_destination_directory`] reaches it and its list is read
/// through its own handle. The flags of the entries it holds and of the entries it inherits are
/// classified together, by [`classify_destination_list`]: a descriptor on disk may hold an entry
/// marked as inherited that does not propagate, though the platform never hands one on. A list that
/// cannot be read, or holds an entry of a kind this host does not read, is
/// [`DestinationDirectory::Unreadable`] with the reason.
#[cfg(windows)]
pub fn read_destination_directory<E: std::fmt::Display>(
    root: Result<&AuthorisedDirectory, E>,
    parents: &[&str],
) -> DestinationDirectory {
    use std::os::windows::io::AsHandle as _;

    classify_destination_directory(root, parents, |directory| {
        let list = crate::windows::read_access_control(directory.handle().as_handle())
            .map(|list| list.inheritance_flags());
        classify_destination_list(
            list.as_ref()
                .map(|(own, inherited)| (own.as_slice(), inherited.as_slice())),
        )
    })
}
