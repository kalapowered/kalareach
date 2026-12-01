//! `broker_grant`: the grant of a held tree to one invocation's group, shown on a Windows guest.
//!
//! These cases run only in a disposable guest, as SYSTEM, under a Hyper-V checkpoint that is
//! restored afterwards, on NTFS. Each case makes its own tree in a folder of its own on the guest's
//! disk and grants that tree and no other: what the group gets on each object, what the journal says
//! before each change, what the grant leaves as it was, and what it refuses. A half that the guest
//! cannot show prints `NOT SHOWN` with its cause and does not pass for a pass.

#![cfg(all(windows, feature = "testing"))]
#![allow(unsafe_code)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{GetLastError, HANDLE};
use windows_sys::Win32::Security::Authorization::{SE_FILE_OBJECT, SetNamedSecurityInfoW};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ExtendedFileIdType, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_FLAG_OVERLAPPED, FILE_ID_128, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_ID_INFO,
    FileIdInfo, GetFileInformationByHandleEx, OPEN_EXISTING, OpenFileById,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, OVERLAPPED};

use kr_boundary_windows::acl_entries::entries;
use kr_boundary_windows::filekey::FileKey;
use kr_boundary_windows::journal::rows::{ObjectKind, Row};
use kr_boundary_windows::refusal::Refusal;
use kr_boundary_windows::slot::{SlotGuard, SlotTable};
use kr_boundary_windows::win::admission::{
    HARD_LINK_WORDS, LINK_WORDS, RECHECK_LINKS_WORDS, RULE_HARD_LINK, RULE_LINK,
    RULE_RECHECK_LINKS, RULE_TOO_LARGE,
};
use kr_boundary_windows::win::ffi::{Handle, Sid, wide_path};
use kr_boundary_windows::win::grant::{
    GrantRecord, NAMED_ALREADY_WORDS, NO_LIST_WORDS, RULE_GRANT_LIST, grant,
};
use kr_boundary_windows::win::hold::{TreeHold, hold_tree};
use kr_boundary_windows::win::journal::Journal;
use kr_boundary_windows::win::launch::InvocationId;
use kr_boundary_windows::win::sd::stored_of_handle;

use common::entries::grant_write_to_identifier;
use common::people::{Boundary, Person, acting_as, prepare, runs_as_the_system};
use common::project::Project;
use common::{Scratch, group, privileged, run};

/// The mask of an entry that gives the group what it reads and runs and nothing that writes: read,
/// execute, the read of the descriptor and synchronise.
const READ: u32 = 0x0012_00A9;
/// The mask of an entry that gives the group what an ordinary working tree needs: every right but
/// the three that change who may use the object (delete what a folder holds, change the list, change
/// the owner).
const MODIFY: u32 = 0x0013_01BF;
/// The flags of an entry that a folder's new files and folders take at their creation.
const INHERITED_BY_NEW: u8 = 0x03;
/// The control flag of a list that takes nothing from the parent.
const PROTECTED: u16 = 0x1000;
/// The control flag of a list that the system marked as maintained by inheritance.
const AUTO_INHERITED: u16 = 0x0400;
/// The control flag of a descriptor that holds its parts after its header, and of one that has a
/// permission list.
const SELF_RELATIVE: u16 = 0x8000;
const LIST_PRESENT: u16 = 0x0004;
/// The access errors that a refusal of the access check gives, and a sharing violation gives.
const ACCESS_DENIED: i32 = 5;
const SHARING_VIOLATION: i32 = 32;
/// The platform's names for the rights to write data, to append, to write extended attributes, to
/// write attributes, to delete, to change the list and to change the owner, and the right to delete
/// what a folder holds.
const WRITE_RIGHTS: [u32; 7] = [
    0x0002,
    0x0004,
    0x0010,
    0x0100,
    0x0001_0000,
    0x0004_0000,
    0x0008_0000,
];
const DELETE_CHILD: u32 = 0x0040;
/// The control code that asks for a level 1 opportunistic lock on a file, for the lock the case
/// holds on one of the tree's files.
const FSCTL_REQUEST_OPLOCK_LEVEL_1: u32 = 0x0009_0000;
/// The status of an overlapped request that has not completed.
const STATUS_PENDING: usize = 0x103;
const ERROR_IO_PENDING: u32 = 997;
/// How long a case waits for the grant before it stops waiting. It is the stop of the wait and never
/// the measure of anything.
const STOP_WAIT: Duration = Duration::from_secs(25);

// ---------------------------------------------------------------------------------------------
// The tree, what the platform stores for each object of it, and the journal
// ---------------------------------------------------------------------------------------------

/// A project for a person alone with the objects a grant meets: working files in two folders below
/// the root, a hook, the information folder's two files, the configuration, and three states of an
/// operation in progress.
fn make_tree(scratch: &Scratch, label: &str, person: &Person) -> Project {
    let project = Project::make_private(scratch, label, &person.sid);
    let (root, git) = (&project.root, &project.git);
    fs::write(root.join("work.txt"), b"work\n").unwrap();
    fs::create_dir_all(root.join("src").join("deep")).unwrap();
    fs::write(root.join("src").join("main.rs"), b"fn main() {}\n").unwrap();
    fs::write(root.join("src").join("deep").join("leaf.txt"), b"leaf\n").unwrap();
    fs::create_dir_all(git.join("hooks")).unwrap();
    fs::write(git.join("hooks").join("pre-commit"), b"#!/bin/sh\n").unwrap();
    fs::create_dir_all(git.join("info")).unwrap();
    fs::write(git.join("info").join("attributes"), b"*.txt text\n").unwrap();
    fs::write(git.join("info").join("exclude"), b"*.tmp\n").unwrap();
    fs::create_dir_all(git.join("rebase-merge")).unwrap();
    fs::write(
        git.join("rebase-merge").join("git-rebase-todo"),
        b"pick 1\n",
    )
    .unwrap();
    fs::create_dir_all(git.join("sequencer")).unwrap();
    fs::write(git.join("sequencer").join("todo"), b"pick 2\n").unwrap();
    fs::write(git.join("MERGE_HEAD"), b"0000\n").unwrap();
    project
}

fn display(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

/// One object of a tree as the platform stores it: its identity, its owner, its control flags and
/// its permission list.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    key: FileKey,
    directory: bool,
    owner: String,
    control: u16,
    list: Option<Vec<u8>>,
}

fn open_for_descriptor(path: &Path) -> Handle {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::IntoRawHandle as _;
    // The right to read the descriptor and the attributes and no right to the data, so that the open
    // breaks no lock and takes no part in any sharing check; backup semantics for a folder, and the
    // object itself when it is a link.
    let file = fs::OpenOptions::new()
        .access_mode(0x0002_0000 | 0x0080)
        .share_mode(7)
        .custom_flags(0x0200_0000 | 0x0020_0000)
        .open(path)
        .expect("the object opens for its descriptor");
    Handle::new(file.into_raw_handle(), "an object").unwrap()
}

fn key_of(handle: &Handle) -> FileKey {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the handle is open and the buffer is the structure the class fills.
    let read = unsafe {
        GetFileInformationByHandleEx(
            handle.raw(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    assert_ne!(read, 0, "the identity reads");
    FileKey {
        volume_serial: info.VolumeSerialNumber,
        file_id: info.FileId.Identifier,
    }
}

fn see(path: &Path, below: &str, found: &mut BTreeMap<String, Seen>) {
    use std::os::windows::fs::MetadataExt as _;
    let attributes = fs::symlink_metadata(path)
        .expect("the object is there")
        .file_attributes();
    let directory = attributes & 0x10 != 0;
    let handle = open_for_descriptor(path);
    let stored = stored_of_handle(&handle).expect("the descriptor reads");
    found.insert(
        below.to_owned(),
        Seen {
            key: key_of(&handle),
            directory,
            owner: stored.owner,
            control: stored.control,
            list: stored.list,
        },
    );
    // A link is read as itself and never entered.
    if directory && attributes & 0x400 == 0 {
        for entry in fs::read_dir(path).expect("the folder lists") {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let child = if below.is_empty() {
                name
            } else {
                format!(r"{below}\{name}")
            };
            see(&entry.path(), &child, found);
        }
    }
}

/// Every object of the tree at `root`, the root included under the empty name, by its path below
/// the root.
fn scan(root: &Path) -> BTreeMap<String, Seen> {
    privileged(|| {
        let mut found = BTreeMap::new();
        see(root, "", &mut found);
        found
    })
}

/// The names of the objects of the tree at `path` in the order the walk meets them: the platform's
/// own listing order, a folder before what it holds, a link read as itself and never entered. The
/// root has the empty name.
fn walk_order(path: &Path, below: &str, found: &mut Vec<String>) {
    use std::os::windows::fs::MetadataExt as _;
    found.push(below.to_owned());
    let attributes = fs::symlink_metadata(path)
        .expect("the object is there")
        .file_attributes();
    if attributes & 0x10 != 0 && attributes & 0x400 == 0 {
        for entry in fs::read_dir(path).expect("the folder lists") {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let child = if below.is_empty() {
                name
            } else {
                format!(r"{below}\{name}")
            };
            walk_order(&entry.path(), &child, found);
        }
    }
}

/// The objects of `now` whose owner, control flags or list are not what `before` says, and any that
/// `before` does not have.
fn changed(before: &BTreeMap<String, Seen>, now: &BTreeMap<String, Seen>) -> BTreeSet<String> {
    now.iter()
        .filter(|(below, seen)| before.get(*below) != Some(*seen))
        .map(|(below, _)| below.clone())
        .collect()
}

/// Writes the list that `path` has again, with `SetFileSecurityW`, as one that takes nothing from the
/// parent and that the system is not asked to mark as maintained by inheritance: the shape of a
/// protected list that a program of an older kind writes, whose control flags the guest then shows.
fn protect_without_the_mark(path: &Path) {
    let list = scan(path)[""]
        .list
        .clone()
        .expect("the file has a list to write again");
    // The header of a self-relative descriptor, with no owner, no group and no system list, and the
    // permission list right after it.
    let mut bytes = vec![1_u8, 0];
    bytes.extend_from_slice(&(SELF_RELATIVE | LIST_PRESENT | PROTECTED).to_le_bytes());
    bytes.extend_from_slice(&[0_u8; 12]);
    bytes.extend_from_slice(&20_u32.to_le_bytes());
    bytes.extend_from_slice(&list);
    // The platform reads a descriptor from memory that is aligned to its 32-bit fields.
    let mut aligned = vec![0_u32; bytes.len().div_ceil(4)];
    // SAFETY: the buffer holds at least `bytes.len()` bytes and the two do not overlap.
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            aligned.as_mut_ptr().cast::<u8>(),
            bytes.len(),
        );
    }
    let name = wide_path(path);
    // SAFETY: the name is NUL-terminated and outlives the call; the descriptor is a whole
    // self-relative one in memory that outlives the call.
    let written = unsafe {
        SetFileSecurityW(
            name.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            aligned.as_mut_ptr().cast(),
        )
    };
    // SAFETY: reads the calling thread's last error and nothing else.
    let code = unsafe { GetLastError() };
    assert_ne!(
        written, 0,
        "the list is written without the mark, error {code}"
    );
}

/// An object of the grant as its `Grant` row says it was.
struct Given {
    key: FileKey,
    path: String,
    directory: bool,
    owner: String,
    list: Vec<u8>,
    control: u16,
    protected: bool,
    links: u32,
    ace: String,
}

fn given_by(rows: &[Row]) -> Vec<Given> {
    rows.iter()
        .filter_map(|row| match row {
            Row::Grant {
                key,
                path,
                kind,
                owner,
                dacl_bytes,
                control_flags,
                protected,
                link_count,
                added_ace,
            } => Some(Given {
                key: *key,
                path: path.clone(),
                directory: *kind == ObjectKind::Directory,
                owner: owner.clone(),
                list: dacl_bytes.clone(),
                control: *control_flags,
                protected: *protected,
                links: *link_count,
                ace: added_ace.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// The offset and size of each entry of a list, read from the list's own sizes.
fn spots(list: &[u8]) -> Vec<(usize, usize)> {
    let count = usize::from(u16::from_le_bytes([list[4], list[5]]));
    let mut at = 8;
    let mut found = Vec::new();
    for _ in 0..count {
        let size = usize::from(u16::from_le_bytes([list[at + 2], list[at + 3]]));
        found.push((at, size));
        at += size;
    }
    found
}

/// Whether `after` is `before` with one allow entry for `group` added, in front of the first entry
/// that the object took from its parent (last when it took none), and with no other byte changed but
/// the list's size and its count of entries. Says what differs when it is not.
fn one_entry_added(
    before: &[u8],
    after: &[u8],
    group: &[u8],
    mask: u32,
    flags: u8,
) -> Result<(), String> {
    let entries = spots(before);
    let at = entries
        .iter()
        .find(|(offset, _)| before[offset + 1] & 0x10 != 0)
        .map_or_else(
            || entries.last().map_or(8, |(offset, size)| offset + size),
            |(offset, _)| *offset,
        );
    let size = 8 + group.len();
    let mut wanted = before[..at].to_vec();
    wanted.extend([0, flags]);
    wanted.extend(u16::try_from(size).unwrap().to_le_bytes());
    wanted.extend(mask.to_le_bytes());
    wanted.extend(group);
    wanted.extend(&before[at..]);
    wanted[2..4].copy_from_slice(&u16::try_from(before.len() + size).unwrap().to_le_bytes());
    wanted[4..6].copy_from_slice(&u16::try_from(entries.len() + 1).unwrap().to_le_bytes());
    if wanted == after {
        Ok(())
    } else {
        Err(format!(
            "the list is not the old list with one entry added at byte {at}: old {}, new {}, wanted {}",
            hex::encode(before),
            hex::encode(after),
            hex::encode(&wanted)
        ))
    }
}

/// The entry of a list that names `group`, as its mask and its flags, when there is one.
fn group_entry(list: &[u8], group: &Sid) -> Option<(u32, u8)> {
    let text = group.to_text().unwrap();
    entries(list)
        .expect("the list fits its own sizes")
        .into_iter()
        .find(|entry| entry.sid == text)
        .map(|entry| (entry.mask, entry.flags))
}

/// What the group gets on the object at `below`, by the rule that this file states and the product
/// does not: the repository's `config`, the hooks folder, the information folder and the states that
/// the tree had when it was held, each with what lies below it, get what the group reads; every
/// other object gets what a working tree needs.
fn expected_mask(below: &str) -> u32 {
    let first = below.split('\\').collect::<Vec<_>>();
    let in_git = first.first() == Some(&".git");
    let name = first.get(1).copied().unwrap_or("");
    let read_only = in_git
        && (name == "config"
            || ["hooks", "info", "rebase-merge", "sequencer", "MERGE_HEAD"]
                .iter()
                .any(|state| name.eq_ignore_ascii_case(state)));
    if read_only { READ } else { MODIFY }
}

const BOOT: &str = "grant-boot-marker";

/// The row that begins an invocation, which the journal takes first.
fn begin_row(id: InvocationId, person: &Person, group: &Sid, hold: &TreeHold) -> Row {
    Row::Begin {
        invocation: hex::encode(id.0),
        boot_marker: BOOT.to_owned(),
        session_luid: 0x7fff_0001,
        group_sid: group.to_text().unwrap(),
        client_sid: person.sid.to_text().unwrap(),
        client_pid: std::process::id(),
        client_creation_time: 1,
        chain: hold.identity.chain.clone(),
        tree_path: hold.path.clone(),
    }
}

/// The folder of the journal that the invocation `number` of a case writes.
fn journal_directory(scratch: &Scratch, number: u8) -> PathBuf {
    scratch.path(&format!("journal-{number}"))
}

/// A tree that is held, its slot, and the journal of the invocation that will grant it.
struct Started {
    hold: TreeHold,
    slot: SlotGuard,
    journal: Journal,
    directory: PathBuf,
    id: InvocationId,
}

/// Reads the journal of the invocation `id` in `directory` back from its file, as a restart would,
/// and checks that no row is torn and that the file is not damaged.
fn read_back(directory: &Path, id: InvocationId) -> Vec<Row> {
    let (reopened, read) =
        Journal::resume(directory, id, BOOT).expect("the journal reads back from its file");
    assert_eq!(read.torn_bytes, 0, "no row of the journal is torn");
    assert_eq!(read.damage, None, "the journal is not damaged");
    drop(reopened);
    read.rows
}

impl Started {
    /// Holds the project's tree as the person, takes its slot, and writes the row that begins the
    /// invocation into a journal in a folder of its own beside the project.
    fn new(
        person: &Person,
        scratch: &Scratch,
        project: &Project,
        group: &Sid,
        number: u8,
    ) -> Started {
        Started::over(person, scratch, &project.root, group, number)
    }

    /// As [`Started::new`], for the tree at `root`.
    fn over(person: &Person, scratch: &Scratch, root: &Path, group: &Sid, number: u8) -> Started {
        let hold =
            hold_tree(root.to_str().unwrap(), &person.as_client()).expect("the tree is held");
        let slot = SlotTable::new()
            .try_acquire(&hold.identity)
            .expect("the tree's slot");
        let id = InvocationId([number; 16]);
        let directory = journal_directory(scratch, number);
        fs::create_dir_all(&directory).unwrap();
        let mut journal = Journal::create(&directory, id).expect("the journal is made");
        journal
            .append(&begin_row(id, person, group, &hold))
            .expect("the journal takes its first row");
        Started {
            hold,
            slot,
            journal,
            directory,
            id,
        }
    }

    /// Grants the held tree to `group`, writing each row through to the journal, and calls `each`
    /// with the hold and the row after the row is durable and before the step it protects.
    fn grant(
        &mut self,
        group: &Sid,
        each: &mut dyn FnMut(&TreeHold, &Row),
    ) -> Result<GrantRecord, Refusal> {
        let Started {
            hold,
            slot,
            journal,
            ..
        } = self;
        grant(hold, slot, group, &mut |row| {
            journal.append(&row).map_err(|why| why.to_string())?;
            each(hold, &row);
            Ok(())
        })
    }

    /// As [`Started::grant`], and also gives the time spent inside the rows' closure in all: each
    /// durable row and the call of `each` after it.
    fn grant_timed(
        &mut self,
        group: &Sid,
        each: &mut dyn FnMut(&TreeHold, &Row),
    ) -> (Result<GrantRecord, Refusal>, Duration) {
        let Started {
            hold,
            slot,
            journal,
            ..
        } = self;
        let mut inside = Duration::ZERO;
        let outcome = grant(hold, slot, group, &mut |row| {
            let begun = Instant::now();
            let written = journal
                .append(&row)
                .map(|_| ())
                .map_err(|why| why.to_string());
            if written.is_ok() {
                each(hold, &row);
            }
            inside += begun.elapsed();
            written
        });
        (outcome, inside)
    }

    /// Closes the journal and reads it back from the file, as a restart would, and frees the slot.
    /// Gives the hold and every row.
    fn finish(self) -> (TreeHold, Vec<Row>) {
        let Started {
            hold,
            slot,
            journal,
            directory,
            id,
        } = self;
        drop(journal);
        let rows = read_back(&directory, id);
        slot.free_after_clean_release();
        (hold, rows)
    }
}

// ---------------------------------------------------------------------------------------------
// A stop of the process between two steps of the grant
// ---------------------------------------------------------------------------------------------

/// The variables that tell the child of a crash case what to grant and where to stop: the place of
/// the stopping row among the `Grant` rows (the root's own row is place 1), the tree's root, the
/// case's scratch folder, the person's account, the group's identifier and the invocation's number.
const CRASH_AT: &str = "KR_GRANT_CRASH_AT";
const CRASH_ROOT: &str = "KR_GRANT_CRASH_ROOT";
const CRASH_SCRATCH: &str = "KR_GRANT_CRASH_SCRATCH";
const CRASH_PERSON: &str = "KR_GRANT_CRASH_PERSON";
const CRASH_GROUP: &str = "KR_GRANT_CRASH_GROUP";
const CRASH_NUMBER: &str = "KR_GRANT_CRASH_NUMBER";
/// The exit code of a child that stopped at its row, and of one whose grant ended before it.
const CRASHED: i32 = 87;
const ENDED_BEFORE_THE_ROW: i32 = 88;
/// The name of the test that is the child of the crash cases.
const CRASH_CHILD: &str = "broker_grant_child_that_stops_at_a_row_for_the_crash_cases";

/// What a crash case finds after its child has stopped.
struct Crashed {
    /// The child's exit code.
    code: Option<i32>,
    /// What the child printed, for the message of a case that fails.
    output: String,
    /// Every row of the journal, read back from its file.
    rows: Vec<Row>,
}

/// Starts this test program again as a child that grants the tree at `root` and stops its own
/// process, with `std::process::exit`, right after the `Grant` row at `place` is durable and before
/// the step that row protects. Nothing after that row runs in the child, and nothing signals any
/// process. Gives the child's exit code and the journal as the file holds it once the child is gone.
fn crash_at(
    person: &Person,
    scratch: &Scratch,
    root: &Path,
    group: &Sid,
    number: u8,
    place: usize,
) -> Crashed {
    let output = Command::new(std::env::current_exe().expect("this program's own path"))
        .args([
            "--ignored",
            "--exact",
            CRASH_CHILD,
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CRASH_AT, place.to_string())
        .env(CRASH_ROOT, root)
        .env(CRASH_SCRATCH, &scratch.dir)
        .env(CRASH_PERSON, &person.name)
        .env(CRASH_GROUP, group.to_text().unwrap())
        .env(CRASH_NUMBER, number.to_string())
        .output()
        .expect("the child starts");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Crashed {
        code: output.status.code(),
        output: text,
        rows: read_back(
            &journal_directory(scratch, number),
            InvocationId([number; 16]),
        ),
    }
}

/// The child of the crash cases. With no stopping place set it does nothing, so a run of the whole
/// program passes it by. With one, it grants the tree that the case made, as the person that the
/// case made, and ends its own process at the row of that place: the case then reads what the grant
/// left on the disk and in the journal.
#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_child_that_stops_at_a_row_for_the_crash_cases() {
    let Ok(place) = std::env::var(CRASH_AT) else {
        eprintln!("skipped: only a crash case starts this entry, with a stopping place");
        return;
    };
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is set"));
    let place: usize = place.parse().expect("the place is a number");
    prepare();
    // The case made the account and the folder and removes them: the child never does.
    let person = Person::existing(&var(CRASH_PERSON));
    let scratch = ManuallyDrop::new(Scratch {
        dir: PathBuf::from(var(CRASH_SCRATCH)),
    });
    let root = PathBuf::from(var(CRASH_ROOT));
    let group = Sid::parse(&var(CRASH_GROUP)).expect("the group's text is an identifier");
    let number: u8 = var(CRASH_NUMBER).parse().expect("the number is a number");
    let mut started = Started::over(&person, &scratch, &root, &group, number);
    let mut seen = 0_usize;
    let outcome = started.grant(&group, &mut |_, row| {
        if matches!(row, Row::Grant { .. }) {
            seen += 1;
            if seen == place {
                std::process::exit(CRASHED);
            }
        }
    });
    eprintln!("the grant ended before the row at place {place}: {outcome:?}");
    std::process::exit(ENDED_BEFORE_THE_ROW);
}

fn nothing(_: &TreeHold, _: &Row) {}

fn skipped() -> bool {
    if runs_as_the_system() {
        return false;
    }
    eprintln!("skipped: the case needs the system's token");
    true
}

// ---------------------------------------------------------------------------------------------
// What a token that holds only the group can do
// ---------------------------------------------------------------------------------------------

/// The platform's error when a thread that acts as the token opens the object with the access
/// given, or none when the open succeeds.
fn open_as(token: &Handle, path: &Path, access: u32) -> Option<i32> {
    use std::os::windows::fs::OpenOptionsExt as _;
    acting_as(Some(token), || {
        fs::OpenOptions::new()
            .access_mode(access)
            .share_mode(7)
            .custom_flags(0x0200_0000)
            .open(path)
            .err()
            .map(|failure| failure.raw_os_error().unwrap_or(-1))
    })
}

/// The platform's error when a thread that acts as the token makes a new file at `path`, or none.
fn create_as(token: &Handle, path: &Path) -> Option<i32> {
    acting_as(Some(token), || {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .err()
            .map(|failure| failure.raw_os_error().unwrap_or(-1))
    })
}

/// The platform's error when a thread that acts as the token deletes the file at `path`, or none.
fn delete_as(token: &Handle, path: &Path) -> Option<i32> {
    acting_as(Some(token), || {
        fs::remove_file(path)
            .err()
            .map(|failure| failure.raw_os_error().unwrap_or(-1))
    })
}

// ---------------------------------------------------------------------------------------------
// The cases
// ---------------------------------------------------------------------------------------------

#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_writes_one_entry_on_every_object_and_the_changed_objects_are_the_rows() {
    if skipped() {
        return;
    }
    prepare();
    let person = Person::new("krhap");
    let scratch = Scratch::on_drive();
    let project = make_tree(&scratch, "rows", &person);
    let group = group();
    let group_bytes = group.to_bytes();
    let before = scan(&project.root);
    let mut started = Started::new(&person, &scratch, &project, &group, 1);

    // At each `Grant` row, before the object is written, the objects changed so far are the objects
    // of the rows before this one: each step changes the one object it is for, and no object is
    // changed through another.
    let mut changed_at_each_row = Vec::new();
    let outcome = started.grant(&group, &mut |_, row| {
        if matches!(row, Row::Grant { .. }) {
            changed_at_each_row.push(changed(&before, &scan(&project.root)).len());
        }
    });
    assert!(
        outcome.is_ok(),
        "the tree is granted: {:?}",
        outcome.as_ref().err()
    );
    let record = outcome.unwrap();
    let (hold, rows) = started.finish();
    drop(hold);
    let after = scan(&project.root);
    let given = given_by(&rows);
    let mut problems: Vec<String> = Vec::new();

    if !matches!(rows.first(), Some(Row::Begin { .. })) {
        problems.push("the first row is not the one that begins the invocation".to_owned());
    }
    match rows.last() {
        Some(Row::GrantComplete { count }) if *count == given.len() as u64 => {}
        other => problems.push(format!(
            "the last row is not GrantComplete with {} objects: {other:?}",
            given.len()
        )),
    }
    if rows.len() != given.len() + 2 {
        problems.push(format!(
            "the journal holds {} rows for {} objects: one to begin, one for each object, one to end",
            rows.len(),
            given.len()
        ));
    }
    if record.count != given.len() as u64 || given.len() != before.len() {
        problems.push(format!(
            "the grant counts {} objects, the journal holds {} Grant rows, the tree has {} objects",
            record.count,
            given.len(),
            before.len()
        ));
    }
    let moved = changed(&before, &after);
    let keys: BTreeSet<FileKey> = given.iter().map(|each| each.key).collect();
    let changed_keys: BTreeSet<FileKey> = moved.iter().map(|below| after[below].key).collect();
    if keys != changed_keys || keys.len() != given.len() {
        problems.push(format!(
            "the {} changed objects are not the {} objects of the rows, each once",
            moved.len(),
            given.len()
        ));
    }
    let expected_counts: Vec<usize> = (0..given.len()).collect();
    if changed_at_each_row != expected_counts {
        problems.push(format!(
            "objects changed when each row was written: {changed_at_each_row:?}, not {expected_counts:?}"
        ));
    }
    for (below, was) in &before {
        let now = &after[below];
        let Some(row) = given.iter().find(|each| each.key == was.key) else {
            problems.push(format!("{below:?}: no Grant row"));
            continue;
        };
        let wrote = |what: &str| problems_for(below, what);
        let mut object = Vec::new();
        let named = display(&project.root.join(below));
        if !row.path.eq_ignore_ascii_case(named.trim_end_matches('\\')) {
            object.push(wrote(&format!("the row names {} as its path", row.path)));
        }
        if row.directory != was.directory
            || Some(&row.list) != was.list.as_ref()
            || row.control != was.control
            || row.protected != (was.control & PROTECTED != 0)
            || row.owner != was.owner
            || row.links != 1
        {
            object.push(wrote("the row does not say what the object was"));
        }
        let mask = expected_mask(below);
        let flags = if was.directory { INHERITED_BY_NEW } else { 0 };
        if row.ace
            != format!(
                "allow {} {mask:#010x} {flags:#04x}",
                group.to_text().unwrap()
            )
        {
            object.push(wrote(&format!("the row's entry is {}", row.ace)));
        }
        if now.owner != was.owner || now.directory != was.directory {
            object.push(wrote("the owner changed"));
        }
        match (&was.list, &now.list) {
            (Some(old), Some(new)) => {
                if let Err(why) = one_entry_added(old, new, &group_bytes, mask, flags) {
                    object.push(wrote(&why));
                }
                if group_entry(new, &group) != Some((mask, flags)) {
                    object.push(wrote("the group's entry is not the one for its role"));
                }
            }
            _ => object.push(wrote("the object has no list before or after")),
        }
        problems.extend(object);
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// A line of a case's report about the object at `below`.
fn problems_for(below: &str, what: &str) -> String {
    format!("{below:?}: {what}")
}

#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_gives_the_config_none_of_the_seven_write_rights() {
    if skipped() {
        return;
    }
    prepare();
    let person = Person::new("krhap");
    let boundary = Boundary::new("krgb");
    let scratch = Scratch::on_drive();
    let project = make_tree(&scratch, "config", &person);
    let config = project.git.join("config");
    let before = scan(&project.root);
    let mut started = Started::new(&person, &scratch, &project, &boundary.group, 2);
    let outcome = started.grant(&boundary.group, &mut nothing);
    assert!(
        outcome.is_ok(),
        "the tree is granted: {:?}",
        outcome.as_ref().err()
    );
    let (hold, _rows) = started.finish();
    drop(hold);
    let after = scan(&project.root);

    let old = before[r".git\config"].list.as_ref().unwrap();
    let new = after[r".git\config"].list.as_ref().unwrap();
    let (mask, flags) = group_entry(new, &boundary.group).expect("the config has an entry");
    assert_eq!(mask, READ, "the config's entry is the read entry");
    assert_eq!(flags, 0, "the entry of a file is the file's own");
    for right in WRITE_RIGHTS {
        assert_eq!(
            mask & right,
            0,
            "the mask {mask:#x} holds the right {right:#x}"
        );
    }
    assert_eq!(mask & 0xF000_0000, 0, "no generic right stands in the mask");
    one_entry_added(old, new, &boundary.group.to_bytes(), READ, 0).unwrap();

    // The platform's own access check, as a token that holds the group and nothing else of the
    // tree: each of the seven rights alone is refused (and by the access check, not by a sharing
    // rule, which the end of the hold has lifted), and a read is not.
    match open_as(&boundary.primary, &config, READ) {
        None => {}
        Some(code) => {
            println!(
                "not exercised: the token that holds the group cannot read the config, error {code}"
            );
            return;
        }
    }
    for right in WRITE_RIGHTS {
        assert_eq!(
            open_as(&boundary.primary, &config, right),
            Some(ACCESS_DENIED),
            "the right {right:#x} on the config"
        );
    }
}

#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_leaves_the_hold_standing_and_writes_each_object_through_the_handle_it_checked() {
    if skipped() {
        return;
    }
    prepare();
    let person = Person::new("krhap");
    let scratch = Scratch::on_drive();
    let project = make_tree(&scratch, "hold", &person);
    let group = group();
    let before = scan(&project.root);
    let mut started = Started::new(&person, &scratch, &project, &group, 3);
    started
        .hold
        .pre_resume_check()
        .expect("the hold stands before the grant");
    let mut checks = 0;
    let outcome = started.grant(&group, &mut |hold, _| {
        checks += 1;
        hold.pre_resume_check()
            .expect("the hold stands while the grant runs");
    });
    assert!(
        outcome.is_ok(),
        "the tree is granted beside the hold's own sharing: {:?}",
        outcome.as_ref().err()
    );
    let (hold, rows) = started.finish();
    hold.pre_resume_check()
        .expect("the hold stands after the grant");
    hold.end_check()
        .expect("the end check finds nothing different after the grant");
    let after = scan(&project.root);
    assert_eq!(
        checks,
        given_by(&rows).len() + 1,
        "a check at every row, the last included"
    );

    // The files that the hold keeps open for reading only carry the read entry, and the open that
    // wrote their lists was allowed beside the hold's sharing.
    for below in [
        r".git\config",
        r".git\hooks\pre-commit",
        r".git\info\attributes",
        r".git\info\exclude",
    ] {
        let list = after[below].list.as_ref().unwrap();
        assert_eq!(group_entry(list, &group), Some((READ, 0)), "{below}");
        one_entry_added(
            before[below].list.as_ref().unwrap(),
            list,
            &group.to_bytes(),
            READ,
            0,
        )
        .expect(below);
    }
    // The hold still keeps them from every other writer.
    for below in [
        r".git\hooks\pre-commit",
        r".git\info\attributes",
        r".git\config",
    ] {
        use std::os::windows::fs::OpenOptionsExt as _;
        let refused = fs::OpenOptions::new()
            .write(true)
            .share_mode(7)
            .open(project.root.join(below))
            .err()
            .and_then(|failure| failure.raw_os_error());
        assert_eq!(
            refused,
            Some(SHARING_VIOLATION),
            "{below} stays held for reading only"
        );
    }
    // One handle for each object: what each row names is the object that the scan finds in that
    // place, and the object is the one changed.
    for (below, now) in &after {
        let row = given_by(&rows)
            .into_iter()
            .find(|each| each.key == now.key)
            .unwrap_or_else(|| panic!("{below:?}: no row names this object"));
        assert!(
            row.path
                .eq_ignore_ascii_case(display(&project.root.join(below)).trim_end_matches('\\')),
            "{below:?}: the row's path is {}",
            row.path
        );
        assert_ne!(Some(now), before.get(below), "{below:?} is changed");
    }
    drop(hold);
}

#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_gives_no_right_to_write_add_or_delete_in_a_state_or_in_the_hooks_and_information_folders()
 {
    if skipped() {
        return;
    }
    prepare();
    let person = Person::new("krhap");
    let boundary = Boundary::new("krgb");
    let scratch = Scratch::on_drive();
    let project = make_tree(&scratch, "states", &person);
    let git = &project.git;
    let mut started = Started::new(&person, &scratch, &project, &boundary.group, 4);
    for state in ["MERGE_HEAD", "rebase-merge", "sequencer"] {
        assert!(
            started.hold.states.iter().any(|held| held == state),
            "the hold found the state {state}: {:?}",
            started.hold.states
        );
    }
    let outcome = started.grant(&boundary.group, &mut nothing);
    assert!(
        outcome.is_ok(),
        "the tree is granted: {:?}",
        outcome.as_ref().err()
    );
    let (hold, _rows) = started.finish();
    drop(hold);
    let after = scan(&project.root);

    // What the lists say: a read entry on each of the repository's own files that Git runs or
    // obeys and on each state, the folders that hold them included and each with what lies below it;
    // a folder's entry reaches what is made in it later and a file's does not; and no object has an
    // entry that holds a right to change a list or an owner.
    let mut problems = Vec::new();
    for (below, seen) in &after {
        let (mask, flags) = group_entry(seen.list.as_ref().unwrap(), &boundary.group)
            .unwrap_or_else(|| panic!("{below:?} has no entry for the group"));
        let wanted_flags = if seen.directory { INHERITED_BY_NEW } else { 0 };
        if mask != expected_mask(below) || flags != wanted_flags {
            problems.push(format!(
                "{below:?}: the group's entry is {mask:#x} with flags {flags:#x}"
            ));
        }
        if mask & (DELETE_CHILD | 0x0004_0000 | 0x0008_0000) != 0 {
            problems.push(format!(
                "{below:?}: the entry holds a right to change who may use it"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));

    // The platform's access check for a token that holds the group and nothing else of the tree.
    // First the control: the ordinary folder takes a new file from the group.
    let control = project.root.join("src").join("by-the-group.txt");
    if let Some(code) = create_as(&boundary.primary, &control) {
        println!(
            "not exercised: the token that holds the group cannot make a file in an ordinary folder, error {code}"
        );
        return;
    }
    assert!(
        open_as(&boundary.primary, &project.root.join("work.txt"), 0x0002).is_none(),
        "the group writes an ordinary file"
    );
    for right in [0x0004_0000, 0x0008_0000] {
        assert_eq!(
            open_as(&boundary.primary, &project.root.join("work.txt"), right),
            Some(ACCESS_DENIED),
            "the right {right:#x} on an ordinary file"
        );
    }
    for right in [0x0004_0000, 0x0008_0000, DELETE_CHILD] {
        assert_eq!(
            open_as(&boundary.primary, &project.root.join("src"), right),
            Some(ACCESS_DENIED),
            "the right {right:#x} on an ordinary folder"
        );
    }
    for folder in ["rebase-merge", "sequencer", "hooks", "info"] {
        let made = git.join(folder).join("added-by-the-group");
        assert_eq!(
            create_as(&boundary.primary, &made),
            Some(ACCESS_DENIED),
            "a new file in {folder}"
        );
        assert!(!made.exists(), "no file was made in {folder}");
    }
    for below in [
        r".git\MERGE_HEAD",
        r".git\rebase-merge\git-rebase-todo",
        r".git\sequencer\todo",
        r".git\hooks\pre-commit",
        r".git\info\attributes",
        r".git\info\exclude",
        r".git\config",
    ] {
        let path = project.root.join(below);
        for right in WRITE_RIGHTS {
            assert_eq!(
                open_as(&boundary.primary, &path, right),
                Some(ACCESS_DENIED),
                "the right {right:#x} on {below}"
            );
        }
        assert_eq!(
            delete_as(&boundary.primary, &path),
            Some(ACCESS_DENIED),
            "deleting {below}"
        );
        assert!(path.exists(), "{below} is still there");
    }
}

/// A level 1 lock on a file, asked for through a handle of its own and never answered.
struct Lock {
    // The handle goes first: closing it ends the request, which the request's memory outlives.
    _file: Handle,
    request: Box<OVERLAPPED>,
}

impl Lock {
    /// Asks for the lock, or says why the platform did not give it.
    fn on(path: &Path) -> Result<Lock, String> {
        let name = wide_path(path);
        // SAFETY: the name is NUL-terminated and outlives the call.
        let raw = unsafe {
            CreateFileW(
                name.as_ptr(),
                0x8000_0000,
                7,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        let file = Handle::new(raw, "a file for a lock").map_err(|why| why.to_string())?;
        let mut request = Box::new(OVERLAPPED::default());
        let mut bytes = 0_u32;
        // SAFETY: the handle is open for overlapped calls; the request lives as long as the handle
        // does, and nothing is read from or written to a buffer.
        let sent = unsafe {
            DeviceIoControl(
                file.raw(),
                FSCTL_REQUEST_OPLOCK_LEVEL_1,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &raw mut bytes,
                &raw mut *request,
            )
        };
        // SAFETY: reads the calling thread's last error.
        let code = unsafe { GetLastError() };
        if sent == 0 && code == ERROR_IO_PENDING {
            Ok(Lock {
                _file: file,
                request,
            })
        } else {
            Err(format!("the platform did not grant the lock: error {code}"))
        }
    }

    /// Whether the request has completed, which says that a break was asked of the holder.
    fn break_asked(&self) -> bool {
        // SAFETY: the status is written by the platform while the request is out; a volatile read
        // of a field that is not otherwise touched sees it.
        unsafe { std::ptr::read_volatile(&raw const self.request.Internal) != STATUS_PENDING }
    }

    fn status(&self) -> usize {
        // SAFETY: as above.
        unsafe { std::ptr::read_volatile(&raw const self.request.Internal) }
    }
}

#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_returns_while_a_holder_has_not_answered_the_break_of_its_lock() {
    if skipped() {
        return;
    }
    prepare();
    let person = Person::new("krhap");
    let scratch = Scratch::on_drive();
    let project = make_tree(&scratch, "lock", &person);
    let group = group();
    let held = project.root.join("src").join("main.rs");
    let lock = match Lock::on(&held) {
        Ok(lock) => lock,
        Err(why) => {
            println!("not exercised: {why}");
            return;
        }
    };
    let mut started = Started::new(&person, &scratch, &project, &group, 5);
    // The case sets `let_go` just before it lets the holder go. The grant's own thread reads it at the
    // moment `grant` returns and keeps what it read, so the case asserts what the grant did and not
    // how long the case waited.
    let let_go = Arc::new(AtomicBool::new(false));
    let returned_first = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(AtomicBool::new(false));
    let granting = {
        let (let_go, returned_first, ended) = (
            Arc::clone(&let_go),
            Arc::clone(&returned_first),
            Arc::clone(&ended),
        );
        thread::spawn(move || {
            let outcome = started.grant(&group, &mut nothing);
            returned_first.store(!let_go.load(Ordering::SeqCst), Ordering::SeqCst);
            ended.store(true, Ordering::SeqCst);
            (
                started,
                outcome
                    .map(|record| record.count)
                    .map_err(|why| why.to_string()),
            )
        })
    };
    let stop = Instant::now() + STOP_WAIT;
    while !ended.load(Ordering::SeqCst) && Instant::now() < stop {
        thread::sleep(Duration::from_millis(50));
    }
    let asked = ended.load(Ordering::SeqCst)
        && (0..50).any(|_| {
            thread::sleep(Duration::from_millis(100));
            lock.break_asked()
        });
    let status = lock.status();
    // The holder is let go whatever happened: closing its handle answers the break, so that a grant
    // that waited can go on, the thread ends, and nothing of the case is left on the guest.
    let_go.store(true, Ordering::SeqCst);
    drop(lock);
    let (started, granted) = granting
        .join()
        .expect("the grant ends once the holder has let go of its lock");
    let (hold, _rows) = started.finish();
    drop(hold);
    assert!(
        returned_first.load(Ordering::SeqCst),
        "the grant returned only after the holder let go of its lock: it waited for the holder to answer the break"
    );
    assert!(
        granted.is_ok(),
        "the grant returns while the lock is held: {granted:?}"
    );
    let count = granted.unwrap();
    assert!(count > 1, "the grant covered the tree: {count}");
    if asked {
        println!("the break was asked of the holder; the request's status is {status:#x}");
    } else {
        println!(
            "NOT SHOWN: the guest did not ask the holder to break its lock for the grant's open"
        );
    }
}

#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_refuses_a_second_name_a_junction_a_named_group_and_a_missing_list_and_writes_nothing_after_it()
 {
    if skipped() {
        return;
    }
    prepare();
    let person = Person::new("krhap");
    let scratch = Scratch::on_drive();
    let group = group();
    let table: [(&str, &str, &str); 4] = [
        ("a-second-name.txt", RULE_HARD_LINK, HARD_LINK_WORDS),
        ("a-junction", RULE_LINK, LINK_WORDS),
        ("a-named-group.txt", RULE_GRANT_LIST, NAMED_ALREADY_WORDS),
        ("a-missing-list.txt", RULE_GRANT_LIST, NO_LIST_WORDS),
    ];
    // The objects outside the tree that a grant that followed a link or another name would reach.
    let decoy = scratch.path("decoy");
    fs::create_dir_all(&decoy).unwrap();
    fs::write(decoy.join("inside.txt"), b"x").unwrap();
    let elsewhere = scratch.path("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();

    for (number, (name, rule, words)) in (6_u8..).zip(table) {
        let project = make_tree(&scratch, &format!("refuse-{number}"), &person);
        let object = project.root.join(name);
        match name {
            "a-second-name.txt" => {
                fs::write(&object, b"x").unwrap();
                fs::hard_link(&object, elsewhere.join("the-other-name.txt")).unwrap();
            }
            "a-junction" => run(
                "cmd",
                &["/c", "mklink", "/J", &display(&object), &display(&decoy)],
            ),
            "a-named-group.txt" => {
                fs::write(&object, b"x").unwrap();
                grant_write_to_identifier(&object, &group.to_text().unwrap());
            }
            _ => {
                fs::write(&object, b"x").unwrap();
                let name = wide_path(&object);
                // SAFETY: the name is NUL-terminated and outlives the call; no list is passed, which
                // removes the object's list: the object then has no list at all.
                let code = unsafe {
                    SetNamedSecurityInfoW(
                        name.as_ptr(),
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        std::ptr::null(),
                    )
                };
                assert_eq!(code, 0, "the object loses its list");
            }
        }
        let before = scan(&project.root);
        let order = privileged(|| {
            let mut found = Vec::new();
            walk_order(&project.root, "", &mut found);
            found
        });
        let outside = (scan(&decoy), scan(&elsewhere));
        let mut started = Started::new(&person, &scratch, &project, &group, number);
        let refusal = started
            .grant(&group, &mut nothing)
            .expect_err(&format!("{name}: the grant refuses"));
        let (hold, rows) = started.finish();
        drop(hold);
        let after = scan(&project.root);

        // Nothing was written after the object. The walk meets the objects in the platform's listing
        // order, so each object that comes before the refused one has its row and was changed, and
        // each object that comes after it has no row and was not changed. The refused object was
        // not changed either: a refusal by the recheck of its handle comes after its row and before
        // the write, so one last row that names it, and no other row, is valid before the words of
        // the refusal are judged. None of the rows says the grant is complete, and no object outside
        // the tree changed. These checks come before the rule and the words of the refusal, so that
        // a grant that refuses with the wrong rule or words is judged on what it wrote first.
        let given = given_by(&rows);
        assert!(
            !rows
                .iter()
                .any(|row| matches!(row, Row::GrantComplete { .. })),
            "{name}: complete"
        );
        let at = order
            .iter()
            .position(|below| below == name)
            .expect("the refused object is listed");
        let intent = given
            .last()
            .is_some_and(|each| each.path.eq_ignore_ascii_case(&display(&object)));
        assert_eq!(
            given.len(),
            at + usize::from(intent),
            "{name}: the rows are those of the {at} objects before it and at most one that names it"
        );
        let keys: BTreeSet<FileKey> = given.iter().map(|each| each.key).collect();
        for (place, below) in order.iter().enumerate() {
            let (was, now) = (&before[below], &after[below]);
            let has_row = keys.contains(&was.key);
            let expected = match place.cmp(&at) {
                std::cmp::Ordering::Less => (true, true),
                std::cmp::Ordering::Equal => (has_row, false),
                std::cmp::Ordering::Greater => (false, false),
            };
            assert_eq!(
                (has_row, was != now),
                expected,
                "{name}: {below:?} at place {place} of the walk, the refused object at {at}: (has a row, was changed)"
            );
        }
        assert!(
            outside == (scan(&decoy), scan(&elsewhere)),
            "{name}: an object outside the tree was changed, by a link or by another name"
        );

        assert_eq!(refusal.rule, rule, "{name}");
        assert_eq!(
            refusal.detail(),
            format!("{}: {words}", display(&object)),
            "{name}"
        );
        // Each of the four refusals of the grant comes before the row of the object, so no row names
        // it.
        assert!(!intent, "{name}: a row names the object it refused");
    }
}

#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_keeps_each_list_as_inherited_or_protected_as_it_was() {
    if skipped() {
        return;
    }
    prepare();
    let person = Person::new("krhap");
    let scratch = Scratch::on_drive();
    let project = make_tree(&scratch, "flags", &person);
    // A file whose list takes nothing from the parent, next to the tree's own, which do.
    let alone = project.root.join("own.txt");
    fs::write(&alone, b"own\n").unwrap();
    run("icacls", &[&display(&alone), "/inheritance:d"]);
    // A file whose list takes nothing from the parent and that the system did not mark as maintained
    // by inheritance either: the one shape that the grant sends without the request to keep the mark.
    let unmarked = project.root.join("own-unmarked.txt");
    fs::write(&unmarked, b"own\n").unwrap();
    run("icacls", &[&display(&unmarked), "/inheritance:d"]);
    protect_without_the_mark(&unmarked);
    let group = group();
    let before = scan(&project.root);
    let mut started = Started::new(&person, &scratch, &project, &group, 12);
    let outcome = started.grant(&group, &mut nothing);
    assert!(
        outcome.is_ok(),
        "the tree is granted: {:?}",
        outcome.as_ref().err()
    );
    let (hold, _rows) = started.finish();
    drop(hold);
    let after = scan(&project.root);

    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();
    for (below, was) in &before {
        let now = &after[below];
        seen.insert((was.control, now.control));
        if was.control != now.control {
            problems.push(format!(
                "{below:?}: the control flags were {:#06x} and are {:#06x}",
                was.control, now.control
            ));
        }
    }
    for (was, now) in &seen {
        println!("control flags before and after: {was:#06x} {now:#06x}");
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    assert!(
        before[&"own.txt".to_owned()].control & PROTECTED != 0,
        "the file that takes nothing from the parent is protected"
    );
    let unmarked = &before["own-unmarked.txt"];
    assert!(
        unmarked.control & PROTECTED != 0,
        "the file written without the mark is protected: {:#06x}",
        unmarked.control
    );
    if unmarked.control & AUTO_INHERITED != 0 {
        println!(
            "NOT SHOWN: the guest marked a list written without the request as maintained by inheritance"
        );
    }
    if !before
        .values()
        .any(|seen| seen.control & AUTO_INHERITED != 0)
    {
        println!(
            "NOT SHOWN: no object of the tree carried the flag of a list maintained by inheritance"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// A stop of the process in the middle of the grant, and a rename out between a row and its write
// ---------------------------------------------------------------------------------------------

/// The names of the tree's objects in the order the walk meets them, read with the walk's own
/// privileges.
fn order_of(root: &Path) -> Vec<String> {
    privileged(|| {
        let mut found = Vec::new();
        walk_order(root, "", &mut found);
        found
    })
}

/// A stop of the process right after the root's row and its write, at the row of the first object
/// below the root: the root carries the group's one entry, every object that was in the tree
/// before, the one that the stopping row names included, is byte-equal, and the journal holds the
/// old list of each object whose list differs.
///
/// The stop is the child's own `std::process::exit` between two steps of the grant: it shows a stop
/// of the process and nothing of a loss of power, so it does not show that the journal's rows are
/// on the disk. A list that is inheritable on the root, written through the root's handle, must
/// leave every child's list as it was.
#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_stopped_after_the_roots_row_and_write_leaves_every_existing_child_byte_equal() {
    if skipped() {
        return;
    }
    prepare();
    let person = Person::new("krhap");
    let scratch = Scratch::on_drive();
    let project = make_tree(&scratch, "crash-root", &person);
    let group = group();
    let group_bytes = group.to_bytes();
    let before = scan(&project.root);
    let order = order_of(&project.root);
    let stopped = crash_at(&person, &scratch, &project.root, &group, 20, 2);
    let after = scan(&project.root);
    let given = given_by(&stopped.rows);
    let first_below = order[1].as_str();

    // What the grant wrote is judged first, so that a grant that wrote too much is judged on what
    // it wrote and not on how the child ended. The root carries the group's one entry, inheritable
    // by what is made later.
    let (old, new) = (
        before[""].list.as_ref().expect("the root had a list"),
        after[""].list.as_ref().expect("the root has a list"),
    );
    let added = one_entry_added(old, new, &group_bytes, MODIFY, INHERITED_BY_NEW);
    assert!(
        added.is_ok(),
        "the root's list is not the old list with one entry added: {added:?}"
    );
    assert_eq!(
        group_entry(new, &group),
        Some((MODIFY, INHERITED_BY_NEW)),
        "the group's entry on the root"
    );
    // Every object that was below the root is byte-equal: owner, control flags and list.
    for below in &order[1..] {
        assert_eq!(
            before[below], after[below],
            "{below:?} was changed by the root's write, or by its own step before its write"
        );
    }
    assert_eq!(
        changed(&before, &after),
        BTreeSet::from([String::new()]),
        "only the root was changed"
    );
    assert_eq!(
        stopped.code,
        Some(CRASHED),
        "the child did not stop at its row: {}",
        stopped.output
    );
    assert!(
        !stopped
            .rows
            .iter()
            .any(|row| matches!(row, Row::GrantComplete { .. })),
        "the journal says that every object was granted"
    );
    // The rows are the root's and the first object's below it, each holding the object as it was.
    assert_eq!(
        given.iter().map(|each| each.key).collect::<Vec<_>>(),
        [before[""].key, before[first_below].key],
        "the rows are those of the root and of {first_below:?}"
    );
    for (row, below) in given.iter().zip(["", first_below]) {
        let was = &before[below];
        assert_eq!(
            Some(&row.list),
            was.list.as_ref(),
            "{below:?}: the row holds the old list bytes"
        );
        assert_eq!(row.control, was.control, "{below:?}: the row's flags");
        assert_eq!(row.owner, was.owner, "{below:?}: the row's owner");
        assert_eq!(
            row.protected,
            was.control & PROTECTED != 0,
            "{below:?}: the row's protected bit"
        );
    }
}

/// A stop of the process halfway through the grant, in a tree whose last object in the walk's order
/// is a file that takes nothing from its parent: every object before the stopping row carries the
/// group's entry exactly once; the stopping row's object has its row and is byte-equal; every
/// object after it, the protected file among them, is byte-equal and has no row. The journal holds
/// the old list of each object that was changed. The protected file is the witness for a replay of
/// the journal: it has no row, so a restore that follows the rows cannot reach it, and it must
/// stand as it was.
///
/// The stop is the child's own `std::process::exit` between two steps of the grant: it shows a stop
/// of the process and nothing of a loss of power, so it does not show that the journal's rows are
/// on the disk.
#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_stopped_halfway_leaves_a_protected_file_in_the_unvisited_half_byte_equal() {
    if skipped() {
        return;
    }
    prepare();
    let person = Person::new("krhap");
    let scratch = Scratch::on_drive();
    let project = make_tree(&scratch, "crash-half", &person);
    // The file sorts after everything else of the tree, so the walk meets it last.
    let alone = project.root.join("zz-own.txt");
    fs::write(&alone, b"own\n").unwrap();
    run("icacls", &[&display(&alone), "/inheritance:d"]);
    let group = group();
    let group_bytes = group.to_bytes();
    let before = scan(&project.root);
    let order = order_of(&project.root);
    let place = order.len() / 2;
    let protected_place = order
        .iter()
        .position(|below| below == "zz-own.txt")
        .expect("the protected file is listed")
        + 1;
    assert!(
        before["zz-own.txt"].control & PROTECTED != 0,
        "the file takes nothing from its parent"
    );
    assert!(
        protected_place > place,
        "the protected file is place {protected_place} of the walk and the stop is place {place}"
    );
    let stopped = crash_at(&person, &scratch, &project.root, &group, 21, place);
    let after = scan(&project.root);
    let given = given_by(&stopped.rows);
    let (written, unvisited) = order.split_at(place - 1);

    assert_eq!(
        stopped.code,
        Some(CRASHED),
        "the child did not stop at its row: {}",
        stopped.output
    );
    assert!(
        !stopped
            .rows
            .iter()
            .any(|row| matches!(row, Row::GrantComplete { .. })),
        "the journal says that every object was granted"
    );
    // The rows are those of the first `place` objects of the walk, each holding the object as it was.
    assert_eq!(
        given.iter().map(|each| each.key).collect::<Vec<_>>(),
        order[..place]
            .iter()
            .map(|below| before[below].key)
            .collect::<Vec<_>>(),
        "the rows are not those of the first {place} objects of the walk"
    );
    for (row, below) in given.iter().zip(&order) {
        let was = &before[below];
        assert_eq!(
            Some(&row.list),
            was.list.as_ref(),
            "{below:?}: the row holds the old list bytes"
        );
        assert_eq!(row.control, was.control, "{below:?}: the row's flags");
        assert_eq!(row.owner, was.owner, "{below:?}: the row's owner");
        assert_eq!(
            row.protected,
            was.control & PROTECTED != 0,
            "{below:?}: the row's protected bit"
        );
    }
    // The objects before the stopping row were written, each with the group's one entry.
    assert_eq!(
        changed(&before, &after),
        written.iter().cloned().collect::<BTreeSet<_>>(),
        "the changed objects are not the {} objects before the stopping row",
        written.len()
    );
    for below in written {
        let (was, now) = (&before[below], &after[below]);
        let mask = expected_mask(below);
        let flags = if was.directory { INHERITED_BY_NEW } else { 0 };
        let added = one_entry_added(
            was.list.as_ref().expect("the object had a list"),
            now.list.as_ref().expect("the object has a list"),
            &group_bytes,
            mask,
            flags,
        );
        assert!(
            added.is_ok(),
            "{below:?}: not the old list with one entry added: {added:?}"
        );
        assert_eq!(
            group_entry(now.list.as_ref().unwrap(), &group),
            Some((mask, flags)),
            "{below:?}: the group's entry"
        );
    }
    // The stopping row's object and every object after it, byte-equal.
    for below in unvisited {
        assert_eq!(
            before[below], after[below],
            "{below:?} is at or after the stopping row and was changed"
        );
    }
    let (was, now) = (&before["zz-own.txt"], &after["zz-own.txt"]);
    assert_eq!(now.list, was.list, "the protected file's list");
    assert_eq!(
        now.control, was.control,
        "the protected file's control flags"
    );
    assert!(
        !given.iter().any(|each| each.key == was.key),
        "the protected file has a row"
    );
}

/// The grant holds an object against a rename out of the tree from the object's row to its own
/// write. The row's step renames the object that the row names to a folder outside the tree: the
/// platform refuses it with a sharing violation, because the grant opens every object relative to
/// its folder with the right to read data and a share mode of read and write and no delete (see
/// `open_beneath_shared`), so a rename, which asks for the right to delete, is refused for as long
/// as the grant's handle is open. The object is then still at its place, the grant is complete, and
/// the journal holds every row. A rename that succeeds fails this case: the grant's handles would
/// not hold what the code says. Once the grant has ended, the same rename succeeds and the case
/// moves the object back: the refusal came from the grant's own handle.
#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_holds_an_object_against_a_rename_out_between_its_row_and_its_write() {
    if skipped() {
        return;
    }
    prepare();
    let person = Person::new("krhap");
    let scratch = Scratch::on_drive();
    let project = make_tree(&scratch, "rename-out", &person);
    let group = group();
    let group_bytes = group.to_bytes();
    let target = project.root.join("src").join("main.rs");
    let outside = scratch.path("outside");
    fs::create_dir_all(&outside).unwrap();
    let moved_to = outside.join("main.rs");
    let before = scan(&project.root);
    let outside_before = scan(&outside);
    let mut started = Started::new(&person, &scratch, &project, &group, 22);

    // The error code of each rename the case makes: none for a rename that took place.
    let mut tries: Vec<Option<i32>> = Vec::new();
    let outcome = started.grant(&group, &mut |_, row| {
        if let Row::Grant { path, .. } = row
            && path.eq_ignore_ascii_case(&display(&target))
        {
            tries.push(
                fs::rename(&target, &moved_to)
                    .err()
                    .map(|failure| failure.raw_os_error().unwrap_or(-1)),
            );
        }
    });
    let (hold, rows) = started.finish();
    drop(hold);
    let after = scan(&project.root);
    let given = given_by(&rows);

    assert_eq!(
        tries,
        [Some(SHARING_VIOLATION)],
        "the rename of the object out of the tree, once, between its row and its write"
    );
    assert!(
        target.exists() && !moved_to.exists(),
        "the object is not at its place"
    );
    assert!(
        outcome.is_ok(),
        "the tree is granted: {:?}",
        outcome.as_ref().err()
    );
    assert_eq!(
        outcome.unwrap().count,
        before.len() as u64,
        "the grant counts every object"
    );
    assert_eq!(given.len(), before.len(), "a row for every object");
    assert!(
        matches!(rows.last(), Some(Row::GrantComplete { count }) if *count == before.len() as u64),
        "the last row says that every object was granted"
    );
    let (was, now) = (&before["src\\main.rs"], &after["src\\main.rs"]);
    assert_eq!(now.key, was.key, "the object is the one that the row names");
    let added = one_entry_added(
        was.list.as_ref().expect("the object had a list"),
        now.list.as_ref().expect("the object has a list"),
        &group_bytes,
        MODIFY,
        0,
    );
    assert!(
        added.is_ok(),
        "the object's list is not the old list with one entry added: {added:?}"
    );
    assert!(
        scan(&outside) == outside_before,
        "an object outside the tree was changed"
    );
    // The control: with the grant over and its handles closed, the same rename succeeds, so the
    // sharing violation above came from the grant's own handle and from no other holder. The case
    // moves the object back.
    fs::rename(&target, &moved_to)
        .expect("the same rename succeeds once the grant's handles are closed");
    assert!(
        !target.exists() && moved_to.exists(),
        "the control rename did not move the object out"
    );
    fs::rename(&moved_to, &target).expect("the object moves back to its place");
    assert!(
        target.exists() && !moved_to.exists(),
        "the object is not back at its place"
    );
}

/// The grant refuses an object that gains a second name between its row and its write. The row's
/// step makes a hard link to the object that the row names, in a folder outside the tree. Making a
/// second name asks only for the right to write attributes, which is not a data right, so the share
/// mode that the grant opens with does not refuse it while the grant's handle is open: the platform
/// takes the name. The check of the object's handle then counts two names and refuses the object
/// before its list is written. The objects before it carry the group's entry, the object and every
/// object after it are byte-equal, no row says that the grant is complete, and the second name shows
/// the object's own identity and its list as it was. The check reads the count of names once, so a
/// name made after it and before the write is not caught by it, and this case does not show that.
#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_refuses_a_second_name_made_between_an_objects_row_and_its_write() {
    if skipped() {
        return;
    }
    prepare();
    let person = Person::new("krhap");
    let scratch = Scratch::on_drive();
    let project = make_tree(&scratch, "second-name", &person);
    let group = group();
    let group_bytes = group.to_bytes();
    let target = project.root.join("src").join("main.rs");
    let outside = scratch.path("outside");
    fs::create_dir_all(&outside).unwrap();
    let second_name = outside.join("main.rs");
    let before = scan(&project.root);
    let outside_before = scan(&outside);
    let order = order_of(&project.root);
    let at = order
        .iter()
        .position(|below| below == "src\\main.rs")
        .expect("the object is listed");
    let mut started = Started::new(&person, &scratch, &project, &group, 23);

    // The error code of each second name the case makes: none for a name that was made.
    let mut tries: Vec<Option<i32>> = Vec::new();
    let outcome = started.grant(&group, &mut |_, row| {
        if let Row::Grant { path, .. } = row
            && path.eq_ignore_ascii_case(&display(&target))
        {
            tries.push(
                fs::hard_link(&target, &second_name)
                    .err()
                    .map(|failure| failure.raw_os_error().unwrap_or(-1)),
            );
        }
    });
    let (hold, rows) = started.finish();
    drop(hold);
    let after = scan(&project.root);
    let outside_after = scan(&outside);
    let given = given_by(&rows);
    let (written, unvisited) = order.split_at(at);

    assert_eq!(
        tries,
        [None],
        "the second name of the object, made once between its row and its write, while the grant's handle is open"
    );
    assert!(
        outcome.is_err(),
        "the grant did not refuse an object that gained a name: it granted {:?} objects",
        outcome.as_ref().ok().map(|record| record.count)
    );
    let refusal = outcome.expect_err("the grant refuses");
    // The rows are those of the objects of the walk up to the object and the object's own row last,
    // each holding the object as it was, and none of them says that the grant is complete.
    assert!(
        !rows
            .iter()
            .any(|row| matches!(row, Row::GrantComplete { .. })),
        "the journal says that every object was granted"
    );
    assert_eq!(
        given.iter().map(|each| each.key).collect::<Vec<_>>(),
        order[..=at]
            .iter()
            .map(|below| before[below].key)
            .collect::<Vec<_>>(),
        "the rows are not those of the first {} objects of the walk",
        at + 1
    );
    for (row, below) in given.iter().zip(&order) {
        let was = &before[below];
        assert_eq!(
            Some(&row.list),
            was.list.as_ref(),
            "{below:?}: the row holds the old list bytes"
        );
        assert_eq!(row.control, was.control, "{below:?}: the row's flags");
        assert_eq!(row.owner, was.owner, "{below:?}: the row's owner");
        assert_eq!(
            row.protected,
            was.control & PROTECTED != 0,
            "{below:?}: the row's protected bit"
        );
    }
    // The objects before the object were written, each with the group's one entry; the object and
    // every object after it were not.
    assert_eq!(
        changed(&before, &after),
        written.iter().cloned().collect::<BTreeSet<_>>(),
        "the changed objects are not the {} objects before the object",
        written.len()
    );
    let keys: BTreeSet<FileKey> = given.iter().map(|each| each.key).collect();
    for (place, below) in order.iter().enumerate() {
        let (was, now) = (&before[below], &after[below]);
        let expected = match place.cmp(&at) {
            std::cmp::Ordering::Less => (true, true),
            std::cmp::Ordering::Equal => (true, false),
            std::cmp::Ordering::Greater => (false, false),
        };
        assert_eq!(
            (keys.contains(&was.key), was != now),
            expected,
            "{below:?} at place {place} of the walk, the object at {at}: (has a row, was changed)"
        );
    }
    for below in written {
        let (was, now) = (&before[below], &after[below]);
        let mask = expected_mask(below);
        let flags = if was.directory { INHERITED_BY_NEW } else { 0 };
        let added = one_entry_added(
            was.list.as_ref().expect("the object had a list"),
            now.list.as_ref().expect("the object has a list"),
            &group_bytes,
            mask,
            flags,
        );
        assert!(
            added.is_ok(),
            "{below:?}: not the old list with one entry added: {added:?}"
        );
        assert_eq!(
            group_entry(now.list.as_ref().unwrap(), &group),
            Some((mask, flags)),
            "{below:?}: the group's entry"
        );
    }
    for below in unvisited {
        assert_eq!(
            before[below], after[below],
            "{below:?} is the object or after it and was changed"
        );
    }
    // Through the second name: the one object that the outside folder gained is the object itself,
    // with its list as it was and no entry for the group.
    assert_eq!(
        outside_after.len(),
        outside_before.len() + 1,
        "the outside folder holds exactly one object more than before"
    );
    assert_eq!(
        changed(&outside_before, &outside_after),
        BTreeSet::from(["main.rs".to_owned()]),
        "the second name is the only change outside the tree"
    );
    let (was, named) = (&before["src\\main.rs"], &outside_after["main.rs"]);
    assert_eq!(
        named.key, was.key,
        "the second name has the object's identity"
    );
    assert_eq!(
        (&named.owner, named.control, &named.list),
        (&was.owner, was.control, &was.list),
        "the second name shows the object's owner, flags and list as they were"
    );
    assert_eq!(
        group_entry(
            named.list.as_ref().expect("the second name has a list"),
            &group
        ),
        None,
        "the group has an entry through the second name"
    );
    assert!(
        target.exists() && second_name.exists(),
        "the object and its second name are not both there"
    );
    // Last, the rule and the words of the refusal.
    assert_eq!(refusal.rule, RULE_RECHECK_LINKS);
    assert_eq!(
        refusal.detail(),
        format!("{}: {RECHECK_LINKS_WORDS}", display(&target))
    );
}

// ---------------------------------------------------------------------------------------------
// The figure of the grant on larger trees
// ---------------------------------------------------------------------------------------------

/// Adds folders and files below `root`, in one loop, until the tree holds exactly `total` objects
/// with the root counted: folders of a hundred files each, three levels of folders below the root,
/// so that no object lies deeper than the fourth level.
fn lay_out(root: &Path, total: usize) {
    let mut have = order_of(root).len();
    assert!(have <= total, "the tree holds {have} objects already");
    let mut file = 0_usize;
    while have < total {
        let folder = file / 100;
        let top = root.join(format!("a{}", folder / 100));
        let middle = top.join(format!("b{}", folder / 10 % 10));
        let bottom = middle.join(format!("c{}", folder % 10));
        if file.is_multiple_of(100) {
            let new = [
                (folder.is_multiple_of(100), &top),
                (folder.is_multiple_of(10), &middle),
                (true, &bottom),
            ];
            for (is_new, path) in new {
                if is_new && have < total {
                    fs::create_dir(path).expect("the folder is made");
                    have += 1;
                }
            }
        }
        if have < total {
            fs::File::create(bottom.join(format!("f{:02}.txt", file % 100)))
                .expect("the file is made");
            have += 1;
        }
        file += 1;
    }
}

/// Opens the object with the identifier `key` on the volume of `hint`, for its descriptor alone and
/// without following a link: the way a release opens each object that a row names.
fn open_by_key_for_descriptor(hint: &Handle, key: &FileKey) -> Handle {
    let descriptor = FILE_ID_DESCRIPTOR {
        dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: ExtendedFileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 {
            ExtendedFileId: FILE_ID_128 {
                Identifier: key.file_id,
            },
        },
    };
    // SAFETY: the hint is open on the volume, the descriptor is complete and the call keeps neither.
    let raw = unsafe {
        OpenFileById(
            hint.raw(),
            &raw const descriptor,
            0x0002_0000 | 0x0080,
            7,
            std::ptr::null(),
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
    };
    Handle::new(raw as HANDLE, "an object by its identifier")
        .expect("the object opens by its identifier")
}

/// The sizes of all files in `directory`, in bytes.
fn bytes_in(directory: &Path) -> u64 {
    fs::read_dir(directory)
        .expect("the folder lists")
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .sum()
}

/// The figure of the grant on trees of 1,000, 10,000 and 100,000 objects, the last the largest that
/// the bound admits with the root counted, and the refusal of a tree of 100,001 objects. For each
/// tree the case prints one line: how long making the tree took, how long the grant took with every
/// row durable, how long the journal took to read back, how long a release-shaped re-read took
/// (every object opened by the identifier its row records and its permission list read), the
/// journal's size and its rows, and a line that splits the grant's time for each object into what
/// the rows' closure took (the durable rows) and the rest (the reads and the writes of the lists).
/// The case asserts the count that the grant returned and the refusal of the larger tree; it
/// asserts no time. Both bounds refuse with the same rule,
/// `admission-tree-too-large`, and the same words, and the number of rows does not tell them apart:
/// the walk reads a folder's names up to the room that is left before it visits any of them, so a
/// refusal by the count can leave fewer than 100,000 rows. The printed grant time is the only help:
/// a refusal that comes before the grant's time reached the bound of 60 seconds cannot be a refusal
/// by the time check, and one that comes at or after it may be either. An assertion on the rule
/// therefore shows a refusal and not which bound made it.
#[test]
#[ignore = "needs an elevated SYSTEM session in a disposable Windows guest (see the file's header)"]
fn broker_grant_figure_on_trees_of_1000_10000_and_100000_objects_and_the_refusal_of_100001() {
    if skipped() {
        return;
    }
    prepare();
    let person = Person::new("krhap");
    let scratch = Scratch::on_drive();
    let group = group();
    let mut results: Vec<(usize, Result<u64, String>)> = Vec::new();
    for (number, total) in (30_u8..).zip([1_000_usize, 10_000, 100_000, 100_001]) {
        let project = make_tree(&scratch, &format!("figure-{total}"), &person);
        let begun = Instant::now();
        lay_out(&project.root, total);
        let making = begun.elapsed();
        let mut started = Started::new(&person, &scratch, &project, &group, number);
        let begun = Instant::now();
        let (outcome, inside) = started.grant_timed(&group, &mut nothing);
        let granting = begun.elapsed();
        let begun = Instant::now();
        let (hold, rows) = started.finish();
        let reading_back = begun.elapsed();
        drop(hold);
        let journal = bytes_in(&journal_directory(&scratch, number));
        let recorded = rows
            .iter()
            .filter(|row| matches!(row, Row::Grant { .. }))
            .count();
        let hint = open_for_descriptor(&project.root);
        let begun = Instant::now();
        let listed = privileged(|| {
            let mut listed = 0_usize;
            for row in &rows {
                if let Row::Grant { key, .. } = row {
                    let handle = open_by_key_for_descriptor(&hint, key);
                    let stored = stored_of_handle(&handle).expect("the descriptor reads");
                    listed += usize::from(stored.list.is_some());
                }
            }
            listed
        });
        let rereading = begun.elapsed();
        let end = match &outcome {
            Ok(record) => format!("granted {} objects", record.count),
            Err(refusal) => format!("refused: {}: {}", refusal.rule, refusal.detail()),
        };
        println!(
            "figure: objects {total}: made in {:.3} s, grant {:.3} s, journal read back in {:.3} s, re-read {:.3} s, journal {journal} bytes, Grant rows {recorded}, lists read {listed}: {end}",
            making.as_secs_f64(),
            granting.as_secs_f64(),
            reading_back.as_secs_f64(),
            rereading.as_secs_f64(),
        );
        // The split of the grant's time for each object: inside the rows' closure, where each durable
        // row is made, against the rest, which holds the reads of the objects and the writes of their
        // lists.
        let objects = recorded.max(1) as f64;
        println!(
            "== split: rows {:.3} rest {:.3} objects {recorded}",
            inside.as_secs_f64() * 1000.0 / objects,
            granting.saturating_sub(inside).as_secs_f64() * 1000.0 / objects,
        );
        assert_eq!(
            listed, recorded,
            "the re-read opened every object that a row records and read its list"
        );
        results.push((
            total,
            outcome
                .map(|record| record.count)
                .map_err(|refusal| refusal.rule.to_owned()),
        ));
    }
    for (total, outcome) in &results {
        let wanted = if *total <= 100_000 {
            Ok(*total as u64)
        } else {
            Err(RULE_TOO_LARGE.to_owned())
        };
        assert_eq!(
            outcome, &wanted,
            "the grant of a tree of {total} objects: its count, or its refusal"
        );
    }
}
