//! What each destination class commits under, and that none of the classes this host defines locks
//! a destination or keeps out a writer that this host does not run.
//!
//! The specification says that an enforceably coordinated destination commits under its own
//! writer-exclusion protocol. This host defines three destination classes and none of them is
//! coordinated: a proposal writes no working tree, a versioned reference moves by an
//! expected-old-value update, and a shared working tree is rechecked as late as the platform
//! permits and then renamed over. The case below holds that list closed, so that a class added
//! later fails it until someone decides what that class commits under.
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
    /// The words of the host's own limitations that say what this class commits under.
    fn statements(self) -> &'static [&'static str] {
        match self {
            Self::NoWorkingTree => &["writes to no working tree"],
            Self::ExpectedOldValueUpdate => &["compare-and-swap on the reference"],
            Self::RecheckThenRename => &[
                "is not excluded by it",
                "does not exclude an editor that does not take it",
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

/// Adds every name that `value` lists as a constant or as a member of an enumeration.
///
/// The protocol's schema lists a unit variant in one of two forms: a variant with a doc comment is
/// an entry of its own with a `const` name, and the variants without one share one entry with an
/// `enum` list. A class added later is read in either form.
fn collect_names(value: &Value, names: &mut BTreeSet<String>) {
    match value {
        Value::Object(members) => {
            for (key, member) in members {
                match (key.as_str(), member) {
                    ("const", Value::String(name)) => {
                        names.insert(name.clone());
                    }
                    ("enum", Value::Array(listed)) => {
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
        after_claim: None,
        refuse_staging_record: false,
        detail: String::new(),
    }
}

/// KR-REQ-14.27: no destination class locks a destination or keeps out a writer that this host
/// does not run, and this host defines these three classes and no others. A proposal writes no
/// working tree, a versioned reference moves by an expected-old-value update, and a shared working
/// tree is rechecked and then renamed over: the host's limitations say so for every class, the
/// protocol's own list of classes is the table's, and a real direct apply holds no lock on the
/// destination at the one point where a lock would show. (The writers of this host are kept apart
/// from a capture's reservation by the project service, which the cases of `holds.rs` show and
/// this one does not.)
#[test]
fn no_destination_class_claims_a_writer_exclusion() {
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
    // The host says what each class commits under, so a class with no statement cannot pass.
    for (class, commits) in CLASSES {
        let stated = apply::limitations(class);
        for statement in commits.statements() {
            assert!(
                stated.iter().any(|line| line.contains(statement)),
                "the limitations of {} do not say {statement:?}: {stated:?}",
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

    // The control: on a scratch file beside the destination, one handle takes the lock and a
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

    // A real direct apply. At the seam, after the last recheck and immediately before the rename,
    // a second handle on the destination file tries the lock.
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
        "an apply that held a lock on the destination would have turned the second handle away"
    );
    assert_eq!(result.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
    assert_eq!(
        result.limitations, limitations,
        "the apply answers with the limitations of its class and no claim of an exclusion"
    );
}
