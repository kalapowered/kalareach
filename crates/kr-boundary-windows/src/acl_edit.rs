//! The one change a grant makes to a permission list: one entry added, every other byte kept.
//!
//! The functions work on the bytes of a list as the platform stores it and on nothing else, so
//! what they do is shown by the same bytes on every host. A list is read whole before it is
//! changed ([`crate::acl_entries::entries`] refuses one that does not fit its own sizes), the new
//! entry goes in front of the first entry that the object took from its parent (an entry the
//! person or a tool wrote on the object itself stays before it, a denial included), and the only
//! bytes that differ from the old list are the list's size, its count of entries and the new
//! entry's own.

use crate::acl_entries::{Malformed, entries, sid_text};

/// The bytes of a list's header: the revision, a spare byte, the size, the count and a spare field.
const LIST_HEADER_BYTES: usize = 8;
/// The bytes of an allow entry before its identifier: the type, the flags, the size and the mask.
const ALLOW_ENTRY_FIXED_BYTES: usize = 8;
/// The flag of an entry that the object took from its parent.
const INHERITED_ENTRY: u8 = 0x10;
/// The bytes of a security descriptor's header: the revision, a spare byte, the control flags, and
/// the offsets of the owner, the group, the system list and the permission list.
const DESCRIPTOR_HEADER_BYTES: usize = 20;
/// The control flag of a descriptor that holds its parts after its header and not behind pointers.
const SELF_RELATIVE: u16 = 0x8000;
/// The control flag of a descriptor that has a permission list.
const LIST_PRESENT: u16 = 0x0004;
/// The control flag of a list that the system marked as maintained by inheritance.
const LIST_MAINTAINED: u16 = 0x0400;
/// The control flag that asks the system to mark a list it takes as maintained by inheritance.
const KEEP_MAINTAINED_REQUEST: u16 = 0x0100;
/// The control flags of a permission list that a write keeps as they were: that the list takes
/// nothing from the parent, and that the system marked it as maintained by inheritance.
pub const KEPT_CONTROL: u16 = 0x1000 | LIST_MAINTAINED;

/// Read, write, append, extended attributes, attributes, execute, delete and the read of the
/// descriptor, with synchronise: every right but the three that let an account change who may use
/// the object (delete what is in a folder, change the list, change the owner).
pub const MODIFY_MASK: u32 = 0x0013_01BF;
/// Read, execute and the read of the descriptor, with synchronise: no right that writes, appends,
/// adds, deletes, or changes the list or the owner.
pub const READ_MASK: u32 = 0x0012_00A9;
/// The flags of an entry that a folder's new files and folders take at their creation.
pub const INHERITED_BY_NEW: u8 = 0x03;

/// What the invocation's group gets on an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Everything an ordinary working tree needs, nothing that changes the list or the owner.
    Modify,
    /// What the group reads and runs, and no right that writes.
    Read,
}

/// The mask and the flags of the entry that gives the group `reach` on a folder or a file. A
/// folder's entry is for the folder itself and for what is made in it later; a file's is its own.
#[must_use]
pub const fn entry_for(reach: Reach, directory: bool) -> (u32, u8) {
    let mask = match reach {
        Reach::Modify => MODIFY_MASK,
        Reach::Read => READ_MASK,
    };
    (mask, if directory { INHERITED_BY_NEW } else { 0 })
}

/// What an object of a project is, for the access the group gets on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Any object of the working tree and of the Git folder that is none of the others.
    Ordinary,
    /// The repository's `config`.
    Configuration,
    /// The hooks folder and everything in it: Git runs what is there.
    Hooks,
    /// The Git folder's `info` folder and everything in it: the attributes file and the exclude
    /// file, which Git obeys.
    Information,
    /// A state of an operation in progress that the Git folder held when the tree was held, and
    /// everything below it.
    State,
}

/// The roles whose objects the group may read and never write. A file that the person's own Git
/// later runs or obeys is here, so that no account of the boundary can write one whatever the state
/// of the hold; the folders that hold them are here too, so that none can add a name to one. The
/// roles cover only the objects that are there when the group's entry is added: the Git folder's
/// own entry lets the group make a `hooks` or `info` folder that is absent, and the new folder
/// takes that entry; the hold's end check reports what the group makes in it. A role that is not
/// here gets [`Reach::Modify`]. This is the one place that says which.
pub const READ_ONLY_ROLES: [Role; 4] = [
    Role::Configuration,
    Role::Hooks,
    Role::Information,
    Role::State,
];

/// What the group gets on an object of this role.
#[must_use]
pub fn reach_for(role: Role) -> Reach {
    if READ_ONLY_ROLES.contains(&role) {
        Reach::Read
    } else {
        Reach::Modify
    }
}

/// Why a list was not changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditError {
    /// The list, or the identifier to add, does not fit its own sizes.
    Malformed,
    /// An entry of the list already names the identifier.
    AlreadyNamed,
    /// The list with its new entry would be longer than a list can be.
    TooLong,
}

impl From<Malformed> for EditError {
    fn from(_: Malformed) -> EditError {
        EditError::Malformed
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    let field = bytes.get(at..at.checked_add(2)?)?;
    Some(usize::from(u16::from_le_bytes([field[0], field[1]])))
}

/// The list with one allow entry for `sid` added, in front of the first entry that was inherited
/// (or last when none was).
///
/// # Errors
///
/// Returns [`EditError::Malformed`] when the list does not fit its own sizes or `sid` is not an
/// identifier of exactly its own length, [`EditError::AlreadyNamed`] when an entry already names
/// `sid`, and [`EditError::TooLong`] when the new list would not fit the 16-bit size of a list.
pub fn add_allow_entry(
    list: &[u8],
    sid: &[u8],
    mask: u32,
    flags: u8,
) -> Result<Vec<u8>, EditError> {
    let existing = entries(list)?;
    let named = sid_text(sid)?;
    // The identifier is the whole slice: its own length says how many bytes it has.
    if sid.len() != 8 + 4 * usize::from(sid[1]) {
        return Err(EditError::Malformed);
    }
    if existing
        .iter()
        .any(|entry| entry.understood && entry.sid == named)
    {
        return Err(EditError::AlreadyNamed);
    }
    let count = u16_at(list, 4).ok_or(EditError::Malformed)?;
    // The new entry goes in front of the first inherited one, or right after the last entry when
    // none was inherited: bytes that a list holds after its last entry stay behind it.
    let mut first_inherited = None;
    let mut offset = LIST_HEADER_BYTES;
    for _ in 0..count {
        let size = u16_at(list, offset + 2).ok_or(EditError::Malformed)?;
        if list[offset + 1] & INHERITED_ENTRY != 0 {
            first_inherited = Some(offset);
            break;
        }
        offset += size;
    }
    let insert_at = first_inherited.unwrap_or(offset);
    let entry_size = ALLOW_ENTRY_FIXED_BYTES + sid.len();
    let size = list.len() + entry_size;
    let new_size = u16::try_from(size).map_err(|_| EditError::TooLong)?;
    let new_count = count.checked_add(1).ok_or(EditError::TooLong)?;
    let mut grown = Vec::with_capacity(size);
    grown.extend_from_slice(&list[..insert_at]);
    grown.extend_from_slice(&[0, flags]);
    grown.extend_from_slice(
        &u16::try_from(entry_size)
            .map_err(|_| EditError::TooLong)?
            .to_le_bytes(),
    );
    grown.extend_from_slice(&mask.to_le_bytes());
    grown.extend_from_slice(sid);
    grown.extend_from_slice(&list[insert_at..]);
    grown[2..4].copy_from_slice(&new_size.to_le_bytes());
    grown[4..6].copy_from_slice(
        &u16::try_from(new_count)
            .map_err(|_| EditError::TooLong)?
            .to_le_bytes(),
    );
    Ok(grown)
}

/// A self-relative descriptor that holds a permission list and nothing else: no owner, no group,
/// no system list. `control` says which of [`KEPT_CONTROL`]'s flags the list keeps; any other bit
/// is left out. A list that the system maintains by inheritance also asks the system to keep that
/// mark when it takes the list.
#[must_use]
pub fn self_relative(control: u16, list: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(DESCRIPTOR_HEADER_BYTES + list.len());
    bytes.extend_from_slice(&[1, 0]);
    let kept = control & KEPT_CONTROL;
    let keep_mark = if kept & LIST_MAINTAINED != 0 {
        KEEP_MAINTAINED_REQUEST
    } else {
        0
    };
    let flags = SELF_RELATIVE | LIST_PRESENT | kept | keep_mark;
    bytes.extend_from_slice(&flags.to_le_bytes());
    bytes.extend_from_slice(&0_u32.to_le_bytes());
    bytes.extend_from_slice(&0_u32.to_le_bytes());
    bytes.extend_from_slice(&0_u32.to_le_bytes());
    bytes.extend_from_slice(&(DESCRIPTOR_HEADER_BYTES as u32).to_le_bytes());
    bytes.extend_from_slice(list);
    bytes
}
