//! `acl_edit`: the one entry a grant adds to a permission list is the only change to its bytes, and
//! what the group gets on a file, a folder and the repository's own files is fixed.

use kr_boundary_windows::acl_edit::{
    EditError, MODIFY_MASK, READ_MASK, Reach, Role, add_allow_entry, entry_for, reach_for,
    self_relative,
};
use kr_boundary_windows::acl_entries::entries;

/// An identifier's bytes: revision 1, the authority and the subordinate authorities.
fn sid(authority: u64, subs: &[u32]) -> Vec<u8> {
    let mut bytes = vec![1, u8::try_from(subs.len()).unwrap()];
    bytes.extend(&authority.to_be_bytes()[2..]);
    for sub in subs {
        bytes.extend(sub.to_le_bytes());
    }
    bytes
}

/// An entry of the plain forms: its type, its flags, its mask and its identifier.
fn plain(kind: u8, flags: u8, mask: u32, sid: &[u8]) -> Vec<u8> {
    let size = 8 + sid.len();
    let mut bytes = vec![kind, flags];
    bytes.extend(u16::try_from(size).unwrap().to_le_bytes());
    bytes.extend(mask.to_le_bytes());
    bytes.extend(sid);
    bytes
}

/// A list: the revision, the spare byte after it and the two spare bytes at the end of the header
/// as given, and the entries.
fn list(revision: u8, spares: [u8; 3], aces: &[Vec<u8>]) -> Vec<u8> {
    let size = 8 + aces.iter().map(Vec::len).sum::<usize>();
    let mut bytes = vec![revision, spares[0]];
    bytes.extend(u16::try_from(size).unwrap().to_le_bytes());
    bytes.extend(u16::try_from(aces.len()).unwrap().to_le_bytes());
    bytes.extend([spares[1], spares[2]]);
    for entry in aces {
        bytes.extend(entry);
    }
    bytes
}

const INHERITED: u8 = 0x10;
const GROUP: [u32; 4] = [0x4B52_4247, 11, 22, 33];

fn group() -> Vec<u8> {
    sid(9, &GROUP)
}

fn system() -> Vec<u8> {
    sid(5, &[18])
}

fn users() -> Vec<u8> {
    sid(5, &[32, 545])
}

fn person() -> Vec<u8> {
    sid(5, &[21, 1, 2, 3, 1001])
}

#[test]
fn the_added_entry_is_the_only_change_to_a_list_of_explicit_entries() {
    let first = plain(0, 0, 0x1f01ff, &system());
    let second = plain(0, 0x03, 0x1200a9, &users());
    let old = list(2, [0, 0, 0], &[first.clone(), second.clone()]);
    let new = add_allow_entry(&old, &group(), MODIFY_MASK, 0x03).unwrap();
    let added = plain(0, 0x03, MODIFY_MASK, &group());
    assert_eq!(new, list(2, [0, 0, 0], &[first, second, added]));
    // Nothing but the size, the count and the new entry differs from the old bytes.
    assert_eq!(new.len(), old.len() + 8 + group().len());
    assert_eq!(&new[8..old.len()], &old[8..]);
    assert_eq!(new[0], old[0]);
    assert_eq!(new[1], old[1]);
    assert_eq!(&new[6..8], &old[6..8]);
}

#[test]
fn the_entry_goes_in_front_of_the_first_inherited_entry_and_after_what_was_written_on_the_object() {
    let denial = plain(1, 0, 0x2, &users());
    let explicit = plain(0, 0, 0x1f01ff, &person());
    let inherited_one = plain(0, INHERITED | 0x03, 0x1f01ff, &system());
    let inherited_two = plain(0, INHERITED | 0x03, 0x1200a9, &users());
    let old = list(
        2,
        [0, 0, 0],
        &[
            denial.clone(),
            explicit.clone(),
            inherited_one.clone(),
            inherited_two.clone(),
        ],
    );
    let new = add_allow_entry(&old, &group(), MODIFY_MASK, 0).unwrap();
    let added = plain(0, 0, MODIFY_MASK, &group());
    assert_eq!(
        new,
        list(
            2,
            [0, 0, 0],
            &[denial, explicit, added, inherited_one, inherited_two]
        )
    );
}

#[test]
fn a_list_of_inherited_entries_only_gets_the_entry_first() {
    let inherited = plain(0, INHERITED, 0x1f01ff, &system());
    let old = list(2, [0, 0, 0], std::slice::from_ref(&inherited));
    let new = add_allow_entry(&old, &group(), READ_MASK, 0).unwrap();
    assert_eq!(
        new,
        list(2, [0, 0, 0], &[plain(0, 0, READ_MASK, &group()), inherited])
    );
}

#[test]
fn an_empty_list_takes_the_entry() {
    let old = list(2, [0, 0, 0], &[]);
    let new = add_allow_entry(&old, &group(), MODIFY_MASK, 0x03).unwrap();
    assert_eq!(
        new,
        list(2, [0, 0, 0], &[plain(0, 0x03, MODIFY_MASK, &group())])
    );
}

#[test]
fn the_revision_the_spare_bytes_and_entries_of_other_forms_are_kept_as_they_are() {
    // A list of the revision for directory objects, with spare bytes set, an entry of the object
    // form and an entry of a type that is not read: their bytes stay where they are.
    let mut object = vec![5, 0];
    let mut body = 0x2_u32.to_le_bytes().to_vec();
    body.extend(1_u32.to_le_bytes());
    body.extend([0xA5; 16]);
    body.extend(users());
    object.extend(u16::try_from(4 + body.len()).unwrap().to_le_bytes());
    object.extend(&body);
    let unread = vec![4, 0, 8, 0, 1, 2, 3, 4];
    let old = list(4, [7, 9, 5], &[object.clone(), unread.clone()]);
    let new = add_allow_entry(&old, &group(), MODIFY_MASK, 0).unwrap();
    assert_eq!(new[0], 4);
    assert_eq!(new[1], 7);
    assert_eq!(&new[6..8], &[9, 5]);
    assert_eq!(&new[8..8 + object.len()], &object[..]);
    let tail = 8 + object.len() + unread.len() + 8 + group().len();
    assert_eq!(new.len(), tail);
    assert_eq!(
        &new[8 + object.len()..8 + object.len() + unread.len()],
        &unread[..]
    );
    assert_eq!(entries(&new).unwrap().len(), 3);
}

#[test]
fn bytes_after_the_last_entry_stay_after_the_new_one() {
    // A list's size may be larger than its entries: the slack is not part of any entry.
    let first = plain(0, 0, 0x1f01ff, &system());
    let mut old = list(2, [0, 0, 0], std::slice::from_ref(&first));
    old.extend([0xEE; 4]);
    let size = u16::try_from(old.len()).unwrap();
    old[2..4].copy_from_slice(&size.to_le_bytes());
    let new = add_allow_entry(&old, &group(), MODIFY_MASK, 0).unwrap();
    let mut expected = list(2, [0, 0, 0], &[first, plain(0, 0, MODIFY_MASK, &group())]);
    expected.extend([0xEE; 4]);
    let size = u16::try_from(expected.len()).unwrap();
    expected[2..4].copy_from_slice(&size.to_le_bytes());
    assert_eq!(new, expected);
}

#[test]
fn a_list_that_already_names_the_group_is_refused_whatever_the_entry_says() {
    let old = list(
        2,
        [0, 0, 0],
        &[plain(0, 0, 0x1f01ff, &system()), plain(1, 0, 0x2, &group())],
    );
    assert_eq!(
        add_allow_entry(&old, &group(), MODIFY_MASK, 0),
        Err(EditError::AlreadyNamed)
    );
    // Another group of the same kind is not this one.
    let other = sid(9, &[GROUP[0], 11, 22, 34]);
    assert!(add_allow_entry(&old, &other, MODIFY_MASK, 0).is_ok());
}

#[test]
fn a_malformed_list_or_identifier_is_refused() {
    let good = list(2, [0, 0, 0], &[plain(0, 0, 0x1f01ff, &system())]);
    // A size field that is not the length of the bytes.
    let mut wrong_size = good.clone();
    wrong_size[2] = wrong_size[2].wrapping_add(4);
    // A revision that no list has.
    let mut wrong_revision = good.clone();
    wrong_revision[0] = 9;
    // An entry that is longer than the bytes left.
    let mut long_entry = good.clone();
    long_entry[10] = 0xF0;
    // A list cut short.
    let cut = good[..good.len() - 3].to_vec();
    for bad in [wrong_size, wrong_revision, long_entry, cut, Vec::new()] {
        assert_eq!(
            add_allow_entry(&bad, &group(), MODIFY_MASK, 0),
            Err(EditError::Malformed)
        );
    }
    // An identifier whose bytes are more than its count says, less, or of another revision.
    let mut longer = group();
    longer.extend([0, 0, 0, 0]);
    let mut shorter = group();
    shorter.truncate(shorter.len() - 4);
    let mut revised = group();
    revised[0] = 2;
    for bad in [longer, shorter, revised, Vec::new()] {
        assert_eq!(
            add_allow_entry(&good, &bad, MODIFY_MASK, 0),
            Err(EditError::Malformed)
        );
    }
}

#[test]
fn a_list_that_would_pass_the_largest_size_is_refused() {
    // 963 entries of 68 bytes make a list of 65,492 bytes; the group's entry of 32 bytes still fits.
    let filler = plain(0, 0, 0x1, &sid(5, &[21; 13]));
    let aces: Vec<Vec<u8>> = (0..963).map(|_| filler.clone()).collect();
    let old = list(2, [0, 0, 0], &aces);
    assert_eq!(old.len(), 65_492);
    let new = add_allow_entry(&old, &group(), MODIFY_MASK, 0).unwrap();
    assert_eq!(new.len(), 65_524);
    // One more entry of 40 bytes makes a list of 65,532, to which the group's does not fit.
    let mut more = aces;
    more.push(plain(0, 0, 0x1, &sid(5, &[1; 6])));
    let full = list(2, [0, 0, 0], &more);
    assert_eq!(full.len(), 65_532);
    assert_eq!(
        add_allow_entry(&full, &group(), MODIFY_MASK, 0),
        Err(EditError::TooLong)
    );
}

#[test]
fn what_the_group_gets_has_no_right_that_changes_the_list_or_the_owner() {
    const CHANGE_LIST: u32 = 0x0004_0000;
    const CHANGE_OWNER: u32 = 0x0008_0000;
    const DELETE_CHILD: u32 = 0x0040;
    // Write data, append data, write extended attributes, write attributes and delete.
    const WRITES: u32 = 0x2 | 0x4 | 0x10 | 0x100 | 0x0001_0000;
    // Every generic right maps to a write right or to all of them.
    const GENERIC: u32 = 0xF000_0000;
    for directory in [false, true] {
        let (modify, modify_flags) = entry_for(Reach::Modify, directory);
        assert_eq!(modify, MODIFY_MASK);
        assert_eq!(
            modify & (CHANGE_LIST | CHANGE_OWNER | DELETE_CHILD | GENERIC),
            0
        );
        assert_eq!(modify & WRITES, WRITES);
        let (read, read_flags) = entry_for(Reach::Read, directory);
        assert_eq!(read, READ_MASK);
        assert_eq!(
            read & (WRITES | CHANGE_LIST | CHANGE_OWNER | DELETE_CHILD | GENERIC),
            0
        );
        // A folder's entry is also what a new file or folder takes; a file's is its own.
        let flags = if directory { 0x03 } else { 0 };
        assert_eq!((modify_flags, read_flags), (flags, flags));
    }
}

#[test]
fn a_descriptor_that_holds_the_list_keeps_its_two_control_flags_and_names_no_owner() {
    let old = list(2, [0, 0, 0], &[plain(0, 0, 0x1f01ff, &system())]);
    // The flags that say the list is protected and maintained by inheritance are kept, and the second
    // one asks the system to keep its mark; a flag that says anything else about the descriptor is
    // not kept.
    let built = self_relative(0x1000 | 0x0400 | 0x0001 | 0x0800, &old);
    assert_eq!(built[0], 1);
    assert_eq!(
        u16::from_le_bytes([built[2], built[3]]),
        0x8000 | 0x0004 | 0x1000 | 0x0400 | 0x0100
    );
    // No owner, no group and no system list; the permission list follows the header.
    assert_eq!(&built[4..16], &[0; 12]);
    assert_eq!(
        u32::from_le_bytes([built[16], built[17], built[18], built[19]]),
        20
    );
    assert_eq!(&built[20..], &old[..]);
    let unprotected = self_relative(0, &old);
    assert_eq!(
        u16::from_le_bytes([unprotected[2], unprotected[3]]),
        0x8000 | 0x0004
    );
}

#[test]
fn the_group_reads_and_never_writes_what_the_persons_git_runs_or_obeys() {
    // The mask each kind of object gets, for a file and for a folder: only an ordinary object gets
    // the rights to write.
    const WRITES: u32 = 0x2 | 0x4 | 0x10 | 0x40 | 0x100 | 0x0001_0000 | 0x0004_0000 | 0x0008_0000;
    for (role, writes) in [
        (Role::Ordinary, true),
        (Role::Configuration, false),
        (Role::Hooks, false),
        (Role::Information, false),
        (Role::State, false),
    ] {
        for directory in [false, true] {
            let (mask, flags) = entry_for(reach_for(role), directory);
            assert_eq!(
                mask & WRITES != 0,
                writes,
                "{role:?} {}: {mask:#x}",
                if directory { "folder" } else { "file" }
            );
            assert_eq!(mask, if writes { MODIFY_MASK } else { READ_MASK });
            assert_eq!(flags, if directory { 0x03 } else { 0 });
        }
    }
}
