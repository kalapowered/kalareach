//! What a release tree may hold of the tester catalogue root.
//!
//! A tester cut builds the controller with the tester catalogue root, which compiles the root's
//! key identifiers into the program. A production cut builds no program with it. The tool holds
//! each tree to that, as a second check beside the build step that sets the feature in the tester
//! cut alone: it reads the root-role key identifiers from the tester bundle's own root file and
//! looks for their bytes in the tree. A production tree holds none of them in any file, its
//! manifest included. A tester tree's controller holds every one of them, and one built without the
//! feature does not.
//!
//! The check matches the exact bytes of each identifier as 64 lower-case hexadecimal digits of text,
//! and refuses a root file that holds one in another form. A program that held a key in another
//! form, as raw bytes or in another case, would escape the production side of this check. The tester
//! side holds the product to the same form: the controller of a tester tree must hold every
//! identifier as this text, so that check fails as soon as the product's form changes.
//!
//! No message here carries an identifier: a refusal that matches identifiers names a file and a
//! count.
//!
//! The same module holds the last check of a seal: the update root a tree carries is not a root that
//! the checkout commits for a channel other than the cut's own.

use std::collections::BTreeSet;
use std::path::Path;

use kr_protocol::update::MANIFEST_FILE;

use crate::assemble::CHANNEL_ROOT;
use crate::cut::{self, CHANNEL_ROOT_FILE, CHANNELS, Cut};
use crate::refusal::{Refusal, Result, read, read_json, refuse};
use crate::tree;

/// The program of a tester tree that is built with the tester catalogue root.
const CONTROLLER: &str = "bin/kr-controller";

/// Holds a tree to what its cut may carry of the tester catalogue root's key identifiers.
///
/// # Errors
///
/// Returns a refusal naming the files of a production tree that hold an identifier and how many
/// each holds (its manifest is one of its files), or the count of identifiers a tester tree's
/// controller lacks, and when the tester bundle's root file cannot be read as a root that names key
/// identifiers.
///
/// A tester tree that is held returns how many identifiers its controller holds, which is all of
/// them; a production tree returns nothing.
pub fn held(tree: &Path, checkout: &Path, cut: Cut, target: &str) -> Result<Option<usize>> {
    let needles = identifiers(checkout)?;
    let controller = match cut {
        Cut::Production => {
            // The lister leaves the manifest out, and the manifest is read as a file of its own: a
            // member that the manifest's own check does not look at could hold an identifier.
            let mut paths: Vec<String> = tree::files(tree, target)?
                .into_iter()
                .map(|file| file.path)
                .collect();
            paths.push(MANIFEST_FILE.to_owned());
            let mut holding = Vec::new();
            for path in paths {
                let found = count_in(&read(&tree.join(&path))?, &needles);
                if found > 0 {
                    holding.push(format!("{path} holds {found}"));
                }
            }
            if !holding.is_empty() {
                refuse!(
                    "a production tree holds none of the tester catalogue root's {} key \
                     identifiers, and {} of its files hold some: {}",
                    needles.len(),
                    holding.len(),
                    holding.join(", ")
                );
            }
            None
        }
        Cut::Tester => {
            let program = read(&tree.join(CONTROLLER))
                .map_err(|_| Refusal(format!("a tester tree carries no {CONTROLLER}")))?;
            let found = count_in(&program, &needles);
            if found != needles.len() {
                refuse!(
                    "{CONTROLLER} holds {found} of the tester catalogue root's {} key identifiers, \
                     and a tester tree's controller is built with all of them",
                    needles.len()
                );
            }
            Some(found)
        }
    };
    Ok(controller)
}

/// Holds the update root a tree carries to the cut that made it: a root that the checkout commits
/// for a channel other than the cut's own is refused. A checkout carries one channel folder, so only
/// a Windows tree can meet this. A root that the checkout does not commit is not judged: it may be a
/// root of the run's own.
///
/// # Errors
///
/// Returns a refusal naming the other channel whose committed root the tree carries.
pub fn channel(tree: &Path, checkout: &Path, cut: Cut) -> Result<()> {
    let sealed = root_role_identifiers(&tree.join(CHANNEL_ROOT), CHANNEL_ROOT)?;
    for name in cut::channels(checkout)? {
        let file = format!("{CHANNELS}/{name}/{CHANNEL_ROOT_FILE}");
        let committed = root_role_identifiers(&checkout.join(&file), &file)?;
        if committed == sealed && name != cut.channel() {
            refuse!(
                "the update root of this tree is the root committed in {CHANNELS}/{name}, and \
                 this is a {} cut",
                cut.name()
            );
        }
    }
    Ok(())
}

/// The root-role key identifiers of the tester bundle's own root file: the strings that the tester
/// build compiles in, which are 64 lower-case hexadecimal digits each, the one form that the tester
/// bundle's own script accepts. A root that names none, or one in another form, is a refusal, not a
/// tree that holds nothing.
fn identifiers(checkout: &Path) -> Result<Vec<String>> {
    let file = Cut::Tester.bundle().root;
    let found = root_role_identifiers(&checkout.join(file), file)?;
    let malformed = found
        .iter()
        .filter(|id| {
            id.len() != 64
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        })
        .count();
    if malformed > 0 {
        refuse!(
            "{file} names {malformed} root-role key identifiers that are not 64 lower-case \
             hexadecimal digits"
        );
    }
    Ok(found.into_iter().collect())
}

/// The root-role key identifiers a root document names, as a set. `shown` is how the file is
/// called in a refusal.
fn root_role_identifiers(path: &Path, shown: &str) -> Result<BTreeSet<String>> {
    let root = read_json(path)?;
    let Some(listed) = root["signed"]["roles"]["root"]["keyids"].as_array() else {
        refuse!("{shown} names no root-role key identifiers");
    };
    let mut found = BTreeSet::new();
    for id in listed {
        let Some(text) = id.as_str() else {
            refuse!("{shown} lists a root-role key identifier that is not text");
        };
        found.insert(text.to_owned());
    }
    if found.is_empty() {
        refuse!("{shown} names no root-role key identifiers");
    }
    Ok(found)
}

/// How many of the needles the bytes hold, each counted once.
fn count_in(bytes: &[u8], needles: &[String]) -> usize {
    needles
        .iter()
        .filter(|needle| contains(bytes, needle.as_bytes()))
        .count()
}

/// Whether `haystack` holds `needle`, which is not empty.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((first, rest)) = needle.split_first() else {
        return false;
    };
    let mut from = 0;
    while let Some(at) = haystack[from..].iter().position(|byte| byte == first) {
        let start = from + at;
        if haystack[start + 1..].starts_with(rest) {
            return true;
        }
        from = start + 1;
    }
    false
}
