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
/// `flags` holds the inheritance flags of a directory's own entries in the order they were read; a
/// list read from a handle carries no inherited bit in them, and one that does is answered the same.
/// An empty answer says there are none.
#[must_use]
pub fn non_propagating_entries(flags: &[u8]) -> Vec<usize> {
    flags
        .iter()
        .enumerate()
        .filter(|(_, held)| does_not_propagate(**held))
        .map(|(position, _)| position)
        .collect()
}
