//! The grant of a held, admitted tree to one invocation's group.
//!
//! The grant adds one entry for the invocation's group to the permission list of every object of
//! the tree, the tree's root first and then each object below it, a folder before what it holds.
//! It writes each list through the object's own handle with `NtSetSecurityObject`, which changes
//! that one object and passes nothing on to the objects below it: every existing object gets its
//! own entry from this walk, and no object's list is computed from another's. It runs with no
//! privilege, so an object whose list the broker cannot write was refused at admission.
//!
//! One object's step, in this order: the object is opened by the name its folder listed, relative
//! to the folder's handle, with the right to read and to change the list and a data right, so that
//! the handle stays open without delete sharing; its stored descriptor is read from that handle;
//! the object's `Grant` row (its whole list and its flags, as they are now) is written through to
//! the journal; the handle is checked again (the same object, not a link, still beneath its folder,
//! one name); and the new list is written through the same handle. When every object is done and the
//! walk met nothing it could not show, `GrantComplete` is written.
//!
//! The group gets [`crate::acl_edit::Reach::Modify`] on an ordinary object and [`crate::acl_edit::Reach::Read`] on an object of a role
//! in [`crate::acl_edit::READ_ONLY_ROLES`]: the repository's `config`, the hooks folder, the `info`
//! folder, and a state of an operation in progress that the Git folder held when the tree was held,
//! each with everything below it.
//!
//! Every open of a name completes at once on an opportunistic lock (see
//! [`super::walk::DirHandle::open_beneath_shared`]), and the sixty seconds of the walk are read
//! once more after the walk returns, so that a call that blocked in the last visit is counted.

use std::collections::HashMap;
use std::time::Instant;

use windows_sys::Win32::Storage::FileSystem::{FILE_STANDARD_INFO, FileStandardInfo};

use crate::acl_edit::{EditError, Role, entry_for, reach_for};
use crate::filekey::FileKey;
use crate::frame::invocation::RefusedKind;
use crate::journal::rows::{ObjectKind, Row};
use crate::refusal::Refusal;
use crate::slot::SlotGuard;

use super::admission::{
    Expected, HARD_LINK_WORDS, LIMITS, LINK_WORDS, Names, OPEN_WORDS, RULE_HARD_LINK, RULE_LINK,
    RULE_OPEN, failed, object_refusal, path_of, recheck, recheck_refusal, spelled, too_large,
};
use super::ffi::{Handle, Sid};
use super::hold::{FOLDER_CHANGED_WORDS, RULE_FOLDER_CHANGED, TreeHold};
use super::sd::{self, SE_DACL_PROTECTED};
use super::walk::{
    Bounds, DirHandle, Entry, Kind, LIST, Lost, Opened, Verdict, WalkError, query, walk,
};

/// The right to change an object's permission list.
const WRITE_DAC: u32 = 0x0004_0000;
/// What every object of the grant is opened with: the right to list or read it, to read its
/// descriptor and to change its list. The data right makes the open count in the sharing checks, so
/// the handle holds the object against a rename or a removal.
const GRANT_ACCESS: u32 = LIST | WRITE_DAC;

/// The rule of a refusal for an object whose permission list cannot take the group's entry.
pub const RULE_GRANT_LIST: &str = "grant-list";
/// The rule of a refusal for a row that the journal did not take.
pub const RULE_GRANT_RECORD: &str = "grant-record";

/// The end of the reply when an object has no permission list; the path comes before it.
// text: NO_LIST_WORDS
pub const NO_LIST_WORDS: &str =
    "this object has no permission list, and the broker does not add one";

/// The end of the reply when an object's list already names the group of the invocation; the path
/// comes before it.
// text: NAMED_ALREADY_WORDS
pub const NAMED_ALREADY_WORDS: &str =
    "this object's permission list already names the group of this run";

/// The end of the reply when an object's list does not fit its own sizes; the path comes before it.
// text: LIST_FORM_WORDS
pub const LIST_FORM_WORDS: &str = "this object's permission list does not fit its own sizes";

/// The end of the reply when an object's list has no room for one more entry; the path comes before
/// it.
// text: LIST_FULL_WORDS
pub const LIST_FULL_WORDS: &str =
    "this object's permission list is too long to take one more entry";

/// The start of the end of the reply when the journal did not take an object's row; the journal's
/// own reason follows after a colon.
// text: RECORD_WORDS
pub const RECORD_WORDS: &str =
    "the broker could not record the change it was about to make to this object";

/// The reply when the journal did not take the row that says every object was granted; the
/// journal's own reason follows after a colon.
// text: RECORD_COMPLETE_WORDS
pub const RECORD_COMPLETE_WORDS: &str =
    "the broker could not record that every object of the project was granted";

/// The journal's side of the grant: what the grant calls with each row before the step it protects
/// and that answers an error, in words, when the row is not durable.
pub type Rows<'a> = dyn FnMut(Row) -> Result<(), String> + 'a;

/// What the grant did, for the caller that goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrantRecord {
    /// How many objects the grant covered: the tree's root and every object below it.
    pub count: u64,
}

/// An object of the grant as its step meets it.
struct Object<'a> {
    handle: &'a Handle,
    expected: Expected<'a>,
    /// The object's path as the person spelled the tree's.
    path: &'a str,
    directory: bool,
    role: Role,
    links: u32,
}

struct Granting<'a> {
    hold: &'a TreeHold,
    group: &'a Sid,
    group_text: String,
    rows: &'a mut Rows<'a>,
    count: u64,
    /// The folders of the Git folder that are not ordinary, by identity: what is in one takes its
    /// role.
    roles: HashMap<FileKey, Role>,
}

/// Grants the held tree to the invocation's group: an entry for the group on the tree's root and on
/// every object below it, each object's `Grant` row written before its change and `GrantComplete`
/// after the last. The caller must take the tree's slot before it admits the tree; `grant` takes the
/// slot's guard as an argument and does not check that it is the tree's. A refusal after some
/// objects were changed leaves their rows in the journal, which say what a release must undo.
///
/// # Errors
///
/// Refuses, naming the object, when an object cannot be opened, is a link or has more than one name,
/// when its list cannot take the entry, when the journal does not take a row, when an object is no
/// longer the one the walk met, or when the tree is larger than the bounds of the walk.
pub fn grant(
    hold: &TreeHold,
    _slot: &SlotGuard,
    group: &Sid,
    rows: &mut Rows<'_>,
) -> Result<GrantRecord, Refusal> {
    let started = Instant::now();
    let group_text = group.to_text().map_err(|failure| failed(&failure))?;
    let mut granting = Granting {
        hold,
        group,
        group_text,
        rows,
        count: 0,
        roles: HashMap::new(),
    };
    granting.root()?;
    granting.tree(started)?;
    // The walk reads the clock between two visits; a call that blocked in the last one is counted
    // here.
    if started.elapsed() >= LIMITS.time {
        return Err(too_large());
    }
    let count = granting.count;
    (granting.rows)(Row::GrantComplete { count }).map_err(|why| {
        Refusal::new(
            RefusedKind::Admission,
            RULE_GRANT_RECORD,
            &format!("{RECORD_COMPLETE_WORDS}: {why}"),
        )
    })?;
    Ok(GrantRecord { count })
}

fn folder_changed() -> Refusal {
    Refusal::new(
        RefusedKind::Admission,
        RULE_FOLDER_CHANGED,
        FOLDER_CHANGED_WORDS,
    )
}

impl Granting<'_> {
    /// The tree's root: opened again, relative to its parent in the chain, with the right to change
    /// its list, since the chain's handle was opened to list it.
    fn root(&mut self) -> Result<(), Refusal> {
        let chain = &self.hold.chain;
        let (Some(root), Some(parent)) = (
            chain.last(),
            chain
                .len()
                .checked_sub(2)
                .and_then(|index| chain.get(index)),
        ) else {
            return Err(folder_changed());
        };
        let units = root.path();
        let start = units
            .iter()
            .rposition(|unit| *unit == u16::from(b'\\'))
            .map_or(0, |at| at + 1);
        let name = &units[start..];
        let opened = match parent.open_directory_named(name, GRANT_ACCESS) {
            Ok(Ok(opened)) if opened.key() == root.key() => opened,
            Ok(Ok(_) | Err(_)) => return Err(folder_changed()),
            Err(failure) => return Err(failed(&failure)),
        };
        // A volume's root already ends in a backslash; the check of the place adds its own.
        let parent_path = parent.path();
        let directory = parent_path
            .strip_suffix(&[u16::from(b'\\')])
            .unwrap_or(parent_path);
        let standard: FILE_STANDARD_INFO = query(
            opened.handle(),
            FileStandardInfo,
            "reading an object's names",
        )
        .map_err(|failure| failed(&failure))?;
        let path = spelled(&self.hold.path).to_owned();
        self.object(&Object {
            handle: opened.handle(),
            expected: Expected {
                key: root.key(),
                directory,
                name,
            },
            path: &path,
            directory: true,
            role: Role::Ordinary,
            links: standard.NumberOfLinks,
        })
    }

    /// Every object below the root, a folder before what it holds.
    fn tree(&mut self, started: Instant) -> Result<(), Refusal> {
        let hold = self.hold;
        let Some(root) = hold.chain.last() else {
            return Err(folder_changed());
        };
        // The root has its row too: with it the journal's cap of objects is reached at the bound.
        let bounds = Bounds {
            objects: LIMITS.objects - 1,
            depth: LIMITS.depth,
        };
        let mut refusal: Option<Refusal> = None;
        let outcome = walk(root, bounds, &mut |entry: &Entry<'_>| {
            if refusal.is_some() {
                return Ok(Verdict::Skip);
            }
            if started.elapsed() >= LIMITS.time {
                refusal = Some(too_large());
                return Ok(Verdict::Skip);
            }
            if let Err(found) = self.visit(root, entry) {
                refusal = Some(found);
                return Ok(Verdict::Skip);
            }
            Ok(Verdict::Descend)
        });
        if let Some(found) = refusal {
            return Err(found);
        }
        match outcome {
            Ok(report) if report.problems.is_empty() => Ok(()),
            Ok(_) => Err(folder_changed()),
            Err(WalkError::TooLarge(_) | WalkError::TooDeep(_)) => Err(too_large()),
            Err(other) => Err(failed(&other)),
        }
    }

    fn visit(&mut self, root: &DirHandle, entry: &Entry<'_>) -> Result<(), Refusal> {
        let path = path_of(self.hold, root, entry);
        let opened = match entry.open(GRANT_ACCESS) {
            Ok(Ok(opened)) => opened,
            Ok(Err(Lost::Refused(_))) => return Err(object_refusal(RULE_OPEN, &path, OPEN_WORDS)),
            Ok(Err(Lost::Gone | Lost::IdentityChanged | Lost::MovedOut)) => {
                return Err(folder_changed());
            }
            Err(failure) => return Err(failed(&failure)),
        };
        let directory = match opened.kind {
            Kind::File => false,
            Kind::Directory => true,
            Kind::ReparsePoint => return Err(object_refusal(RULE_LINK, &path, LINK_WORDS)),
        };
        if !directory && opened.links > 1 {
            return Err(object_refusal(RULE_HARD_LINK, &path, HARD_LINK_WORDS));
        }
        let role = self.role_of(entry, &opened, directory);
        self.object(&Object {
            handle: &opened.handle,
            expected: Expected {
                key: opened.key,
                directory: entry.dir.path(),
                name: &entry.child.name,
            },
            path: &path,
            directory,
            role,
            links: opened.links,
        })
    }

    /// The role of an object of the walk: what its folder's role passes down, or, directly in the Git
    /// folder, what its name and identity say. A folder that is not ordinary records its role for
    /// what it holds.
    fn role_of(&mut self, entry: &Entry<'_>, opened: &Opened, directory: bool) -> Role {
        let hold = self.hold;
        let role = match self.roles.get(&entry.dir.key()) {
            Some(role) => *role,
            None if entry.dir.key() == hold.git_dir.key() => {
                let name = entry.child.display();
                let is = |wanted: &str| name.eq_ignore_ascii_case(wanted);
                if opened.key == hold.config.identity {
                    Role::Configuration
                } else if is("hooks") {
                    Role::Hooks
                } else if is("info") {
                    Role::Information
                } else if hold.states.iter().any(|state| is(state)) {
                    Role::State
                } else {
                    Role::Ordinary
                }
            }
            None => Role::Ordinary,
        };
        if directory && role != Role::Ordinary {
            self.roles.insert(opened.key, role);
        }
        role
    }

    /// One object's step: its stored descriptor, its row, the check of its handle, its new list.
    fn object(&mut self, object: &Object<'_>) -> Result<(), Refusal> {
        let path = object.path;
        let stored = sd::stored_of_handle(object.handle).map_err(|failure| failed(&failure))?;
        let Some(before) = stored.list.as_ref() else {
            return Err(object_refusal(RULE_GRANT_LIST, path, NO_LIST_WORDS));
        };
        let reach = reach_for(object.role);
        let after =
            sd::add_group_entry(before, self.group, reach, object.directory).map_err(|found| {
                let words = match found {
                    EditError::AlreadyNamed => NAMED_ALREADY_WORDS,
                    EditError::Malformed => LIST_FORM_WORDS,
                    EditError::TooLong => LIST_FULL_WORDS,
                };
                object_refusal(RULE_GRANT_LIST, path, words)
            })?;
        let (mask, flags) = entry_for(reach, object.directory);
        (self.rows)(Row::Grant {
            key: object.expected.key,
            path: path.to_owned(),
            kind: if object.directory {
                ObjectKind::Directory
            } else {
                ObjectKind::File
            },
            owner: stored.owner.clone(),
            dacl_bytes: before.clone(),
            control_flags: stored.control,
            protected: stored.control & SE_DACL_PROTECTED != 0,
            link_count: object.links,
            added_ace: format!("allow {} {mask:#010x} {flags:#04x}", self.group_text),
        })
        .map_err(|why| {
            object_refusal(RULE_GRANT_RECORD, path, &format!("{RECORD_WORDS}: {why}"))
        })?;
        recheck(object.handle, &object.expected, Names::One)
            .map_err(|found| recheck_refusal(&found, path))?;
        sd::write_list(object.handle, &after, stored.control)
            .map_err(|failure| failed(&failure))?;
        self.count += 1;
        Ok(())
    }
}
