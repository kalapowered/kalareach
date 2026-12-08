//! What the cases that run a built `kr` as account number 0 share: the namespace that `bwrap`
//! makes, the check that it can be made, and the listing that shows a run made nothing.
//!
//! The account is number 0 in a user namespace, with a process namespace of its own, so that
//! nothing the program could reach with a signal lies outside the case. The file system is the
//! machine's own, bound as it is: the case's folders are where the program would write.

// A test program that includes this file uses a part of it.
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The program that makes the namespaces, called by its absolute path.
pub const BWRAP: &str = "/usr/bin/bwrap";

/// The arguments that make the user namespace and the process namespace, and bind the file system.
const NAMESPACE: [&str; 11] = [
    "--unshare-user",
    "--uid",
    "0",
    "--gid",
    "0",
    "--unshare-pid",
    "--die-with-parent",
    "--bind",
    "/",
    "/",
    "--proc",
];

/// The last arguments of the namespace: the process folder and the devices.
const FILE_SYSTEM: [&str; 3] = ["/proc", "--dev", "/dev"];

/// Fails the case, with words, where the namespace cannot be made: a check that cannot run here
/// never passes without a run.
pub fn require() {
    let given = Command::new(BWRAP)
        .args(NAMESPACE)
        .args(FILE_SYSTEM)
        .arg("/usr/bin/true")
        .output();
    assert!(
        given.as_ref().is_ok_and(|probe| probe.status.success()),
        "this host does not give this account a user and process namespace through bwrap, so \
         this check cannot run here: {given:?}"
    );
}

/// The arguments of `bwrap` that run `program` with `arguments` as account number 0.
pub fn arguments<'a>(program: &'a str, arguments: &[&'a str]) -> Vec<&'a str> {
    NAMESPACE
        .into_iter()
        .chain(FILE_SYSTEM)
        .chain([program])
        .chain(arguments.iter().copied())
        .collect()
}

/// Every path under `root`, so that two listings of it show whether a run made or removed one.
pub fn listing(root: &Path) -> BTreeSet<PathBuf> {
    let mut names = BTreeSet::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(&folder).expect("a folder").flatten() {
            names.insert(entry.path());
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(entry.path());
            }
        }
    }
    names
}
