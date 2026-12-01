//! What each destination class commits under, and what one direct apply holds at its rename.
//!
//! The specification says that an enforceably coordinated destination commits under its own
//! writer-exclusion protocol. This host defines three destination classes and none of them is
//! coordinated: a proposal writes no working tree, a versioned reference moves by an
//! expected-old-value update, and a shared working tree is rechecked as late as the platform
//! permits and then renamed over. The case below holds that list closed, so that a class added
//! later fails it until someone decides what that class commits under, and it holds the
//! statements the host makes for each class, word for word, to a contract written here, so that a
//! claim of an exclusion added to them, as a new statement or inside one, fails it too.
//!
//! About locks the case shows one thing: one direct apply to a shared existing folder holds no
//! `flock` on the destination file at the point just before its rename. It does not probe a lock of
//! another kind (a record lock by `fcntl` on a byte range, for one), the lock that Git takes on a
//! reference while one update runs, a lock on a directory or on a separate lock file, a lock taken
//! after that point, or a second writer that the host turns away.
//!
//! Every test here asks the project service to run Git, which it does not do on Windows.

#![cfg(not(windows))]

mod support;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use kr_changeset::apply::{self, Fault};
use kr_protocol::changeset::{ApplyOutcomeClass, DestinationClass};
use kr_protocol::scalars::Nullable;
use serde_json::Value;

use support::{Fixture, expectations, include_everything, ordinary_repository, reference, write};

/// What a destination class commits under. There is no value for a lock or for a writer
/// exclusion: whoever adds a class that coordinates its writers adds that value here, on purpose,
/// together with the case that shows it.
#[derive(Clone, Copy, Debug)]
enum Commits {
    /// A proposal: two immutable versions, and no write to any working tree.
    NoWorkingTree,
    /// A versioned reference: moved by an expected-old-value update, which is compare-and-swap on
    /// the reference.
    ExpectedOldValueUpdate,
    /// A shared working tree: rechecked as late as the platform permits, then renamed over.
    RecheckThenRename,
}

impl Commits {
    /// The statements the host makes for a class that commits this way, in order, each in full.
    /// Their words are part of the contract: a statement added to these, or a sentence added
    /// inside one, such as a claim that writers are excluded, is a decision made in this file and
    /// not a line that can arrive unseen. So is any other change of their words.
    fn statements(self) -> &'static [&'static str] {
        match self {
            Self::NoWorkingTree => &[
                "a proposal writes to no working tree: it records an immutable version of what the \
                 destination holds now and a second one with this change applied, and a person \
                 decides what to do with them",
            ],
            Self::ExpectedOldValueUpdate => &[
                "an expected-old-value update is compare-and-swap on the reference; it does not \
                 atomically update a dirty working tree, and a tree with uncommitted work in it is \
                 unchanged by one",
                "this host moves the reference with an expected-old-value update, in which Git \
                 compares the value the reference holds with the value the request expects and \
                 moves it in one step; the host makes no commit, so the object is one the \
                 repository already holds, and this host does not check that it holds the content \
                 of this version; when the reference is the branch checked out in a working tree, \
                 Git may show that tree's files as differing from the new commit",
            ],
            Self::RecheckThenRename => &[
                "a direct apply to a shared working tree is best-effort conflict detection, not \
                 universal no-clobber compare-and-swap: this host rechecks each path as late as \
                 the platform permits and an editor or an agent that writes between that recheck \
                 and the rename is not excluded by it",
                "an atomic rename protects the destination from holding half of one version and \
                 half of another; it does not protect it from an external write, and a lock this \
                 host holds does not exclude an editor that does not take it",
                "this host retains an immutable version of the tree before the apply and one after \
                 it; it does not claim to have captured every intermediate version, and it cannot \
                 undo whatever else a command run in that tree did",
            ],
        }
    }
}

/// The destination classes this host defines, and what each one commits under.
const CLASSES: [(DestinationClass, Commits); 3] = [
    (DestinationClass::Proposal, Commits::NoWorkingTree),
    (
        DestinationClass::VersionedReference,
        Commits::ExpectedOldValueUpdate,
    ),
    (DestinationClass::SharedExisting, Commits::RecheckThenRename),
];

/// Adds every name that `value` lists as a constant, as a member of an enumeration, or as a
/// required property.
///
/// The protocol's schema lists a class in one of three forms. A unit variant with a doc comment is
/// an entry of its own with a `const` name. The unit variants without one share one entry with an
/// `enum` list. A variant that carries data is an object entry with one property named for the
/// class, and that name is in its `required` list. A class added later is read in any of the
/// three; a name that a `required` list holds and that is not a class can only make the case
/// fail, which is the safe side.
fn collect_names(value: &Value, names: &mut BTreeSet<String>) {
    match value {
        Value::Object(members) => {
            for (key, member) in members {
                match (key.as_str(), member) {
                    ("const", Value::String(name)) => {
                        names.insert(name.clone());
                    }
                    ("enum" | "required", Value::Array(listed)) => {
                        names.extend(listed.iter().filter_map(Value::as_str).map(str::to_owned));
                    }
                    _ => {}
                }
                collect_names(member, names);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_names(item, names);
            }
        }
        _ => {}
    }
}

/// What one try at the exclusive lock of a file answered.
#[derive(Debug, PartialEq, Eq)]
enum Probe {
    /// Another handle holds the lock.
    Blocked,
    /// No other handle holds the lock; the try took it, and let it go again.
    Took,
    /// The file could not be opened or the file system could not answer.
    Failed(String),
}

/// Opens `file` by a handle of its own and tries the exclusive lock without waiting.
fn try_the_lock(file: &Path) -> Probe {
    let handle = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(file)
    {
        Ok(handle) => handle,
        Err(error) => return Probe::Failed(format!("the file does not open: {error}")),
    };
    match kr_flush::lock::try_exclusive(&handle) {
        Ok(()) => match kr_flush::lock::release(&handle) {
            Ok(()) => Probe::Took,
            Err(error) => Probe::Failed(format!("the lock was taken and not released: {error}")),
        },
        Err(std::fs::TryLockError::WouldBlock) => Probe::Blocked,
        Err(std::fs::TryLockError::Error(error)) => Probe::Failed(error.to_string()),
    }
}

/// A fault that acts immediately before one path's rename and at no other point.
///
/// `Fault` has no default, so this is the one place the case names its fields.
fn fault_before_rename(act: apply::BeforeRename) -> Fault {
    Fault {
        after_paths: usize::MAX,
        act: None,
        stop: false,
        before_rename: Some(act),
        before_checks: None,
        trace: None,
        after_claim: None,
        refuse_staging_record: false,
        detail: String::new(),
    }
}

/// KR-REQ-14.27: this host defines three destination classes and none of them claims a writer
/// exclusion. A proposal writes no working tree, a versioned reference moves by an
/// expected-old-value update, and a shared working tree is rechecked and then renamed over: the
/// protocol's own list of classes is the table's, and the host makes for each class exactly the
/// statements the table holds, word for word, none of them a claim that writers are excluded. One
/// direct apply to a shared existing folder holds no `flock` on the destination file at the point
/// just before the rename, which is all that the lock probe shows: it is not a proof that no class
/// locks anything, it does not probe a lock of another kind (a record lock by `fcntl`, for one),
/// it does not probe the lock that Git takes on a reference for one update, and it submits no
/// second writer. (The host's own writers are kept apart from a capture's reservation by the
/// project service, which the cases of `holds.rs` show and this one does not.)
#[test]
fn no_destination_class_claims_a_writer_exclusion() {
    // The reading of the schema takes each form in which a class can be listed (see
    // `collect_names`), shown on a schema written here.
    let forms = serde_json::json!({
        "oneOf": [
            {"type": "string", "const": "documented"},
            {"type": "string", "enum": ["undocumented", "another"]},
            {
                "type": "object",
                "properties": {"carrying_data": {"type": "object"}},
                "required": ["carrying_data"],
                "additionalProperties": false
            }
        ]
    });
    let mut read = BTreeSet::new();
    collect_names(&forms, &mut read);
    assert_eq!(
        read.iter().map(String::as_str).collect::<Vec<_>>(),
        ["another", "carrying_data", "documented", "undocumented"],
        "the reading of the schema takes a class listed as a constant, in an enumeration or as the \
         one required property of a variant that carries data"
    );

    // The closed list: the names the protocol lists are the table's names, and nothing else.
    let mut listed = BTreeSet::new();
    collect_names(
        &kr_protocol::schema::schema_for::<DestinationClass>(),
        &mut listed,
    );
    let named: BTreeSet<String> = CLASSES
        .iter()
        .map(|(class, _)| class.as_str().to_owned())
        .collect();
    let unnamed: Vec<&String> = listed.difference(&named).collect();
    assert!(
        unnamed.is_empty(),
        "the protocol lists the destination class(es) {unnamed:?}, which this table does not \
         name: decide what each commits under, and whether it keeps writers out, before adding \
         it here"
    );
    let dropped: Vec<&String> = named.difference(&listed).collect();
    assert!(
        dropped.is_empty(),
        "this table names the destination class(es) {dropped:?}, which the protocol no longer \
         lists: {listed:?}"
    );
    // The host makes for each class the statements the table holds, in order, no more and in the
    // same words: a class with no statement cannot pass, and neither can a class that gains a
    // line, or a sentence inside a line, such as a claim that writers are excluded.
    for (class, commits) in CLASSES {
        let stated = apply::limitations(class);
        let expected = commits.statements();
        assert_eq!(
            stated.len(),
            expected.len(),
            "the host makes {} statements for {} and this table holds {}: {stated:?}",
            stated.len(),
            class.as_str(),
            expected.len()
        );
        for (line, statement) in stated.iter().zip(expected) {
            assert_eq!(
                line,
                statement,
                "a statement for {} is not the one this table holds: decide here what the new \
                 words commit it to, and whether they claim that writers are excluded, before \
                 changing the table",
                class.as_str()
            );
        }
    }

    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "exclusion-source");
    write(&source, "README.md", "the change this apply carries\n");
    let source_workspace = fixture.workspace("exclusion-source");
    let record = fixture.capture(source_workspace, &include_everything());
    let destination = ordinary_repository(fixture.work(), "exclusion-destination");
    let workspace = fixture.workspace("exclusion-destination");
    let affected = expectations(&destination, &["README.md"]);

    // The control: on a scratch file beside the destination, one handle takes the `flock` and a
    // second handle is turned away. Without it, a file system whose locks never conflict would
    // pass the probe below whatever the apply did.
    let scratch = fixture.work().join("lock-control");
    let holder = std::fs::File::create(&scratch).expect("the scratch file is made");
    kr_flush::lock::exclusive(&holder).expect("the first handle takes the lock");
    let control = try_the_lock(&scratch);
    kr_flush::lock::release(&holder).expect("the first handle lets go");
    match control {
        Probe::Blocked => {}
        Probe::Took => panic!(
            "a second handle took the lock while the first held it, so this file system's locks \
             never conflict and this case cannot show whether an apply holds a lock"
        ),
        Probe::Failed(error) => panic!(
            "the lock could not be tried on a scratch file beside the destination ({error}): this \
             file system cannot show whether an apply holds a lock"
        ),
    }

    // A real direct apply to a shared existing folder. At the seam, after the last recheck and
    // immediately before the rename, a second handle on the destination file tries the `flock`.
    // This is the one kind of lock the probe sees, at the one point, in the one class.
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let probed: Arc<Mutex<Vec<(String, Probe)>>> = Arc::new(Mutex::new(Vec::new()));
    let seam = Arc::clone(&probed);
    let target = destination.join("README.md");
    fixture
        .service()
        .inject(Some(fault_before_rename(Arc::new(move |path: &str| {
            let answer = try_the_lock(&target);
            seam.lock()
                .expect("the record of the probe is writable")
                .push((path.to_owned(), answer));
            true
        }))));
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply runs");

    let probed = probed.lock().expect("the record of the probe is readable");
    let paths: Vec<&str> = probed.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(
        paths,
        ["README.md"],
        "the seam runs once, for the one path this apply writes"
    );
    assert_eq!(
        probed[0].1,
        Probe::Took,
        "an apply that held a `flock` on the destination file at the seam would have turned the \
         second handle away"
    );
    assert_eq!(result.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
    assert_eq!(
        result.limitations, limitations,
        "the apply answers with the limitations of its class"
    );
}
