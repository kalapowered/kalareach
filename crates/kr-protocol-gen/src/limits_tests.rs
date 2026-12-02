//! Cases of the limits input.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::limits::limits_at;
use crate::releases::git_in;

const RECORD: &str = "crates/kr-protocol/retained/0.78/limits.json";
const RELEASE: &str = "crates/kr-protocol/retained/0.78/RELEASE";

/// Set by a run whose checkout has the whole history, as the `rust` job of the core workflow does,
/// so that a checkout without the release commit fails the equality case instead of passing without
/// having compared anything.
const REQUIRE: &str = "KR_REQUIRE_RELEASE_HISTORY";

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// What the equality case did.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// The text of this many limit constants equals the record's.
    Compared(usize),
    /// The case compared nothing, for this reason.
    StoodDown(String),
}

/// The text of the wire crate at the commit that the retained release names, against the record of
/// that release in `checkout`: an error that names each difference. Where `checkout` does not have
/// that commit, as a clone of one commit does not, the case stands down, or fails when `required`.
fn compare_with_release(checkout: &Path, required: bool) -> Result<Outcome, String> {
    let record = git_in(checkout, &["show", &format!("HEAD:{RECORD}")])?;
    let record: BTreeMap<String, String> =
        serde_json::from_str(&record).map_err(|error| format!("{RECORD}: {error}"))?;
    let release = git_in(checkout, &["show", &format!("HEAD:{RELEASE}")])?;
    let commit = release
        .lines()
        .find_map(|line| line.strip_prefix("commit="))
        .ok_or_else(|| format!("{RELEASE} names no commit"))?;
    if git_in(
        checkout,
        &["cat-file", "-e", &format!("{commit}^{{commit}}")],
    )
    .is_err()
    {
        let reason = format!("this checkout does not have the release commit {commit}");
        return if required {
            Err(format!("{REQUIRE} is set, and {reason}"))
        } else {
            Ok(Outcome::StoodDown(reason))
        };
    }
    let read = limits_at(checkout, commit)?;
    let missing: Vec<&String> = record
        .keys()
        .filter(|name| !read.contains_key(*name))
        .collect();
    let extra: Vec<&String> = read
        .keys()
        .filter(|name| !record.contains_key(*name))
        .collect();
    // The record keeps the last definition of a name that is defined twice.
    let different: Vec<(&String, &String, &String)> = record
        .iter()
        .filter_map(|(name, text)| {
            let got = read.get(name).and_then(|texts| texts.last());
            got.filter(|got| *got != text).map(|got| (name, text, got))
        })
        .collect();
    if missing.is_empty() && extra.is_empty() && different.is_empty() {
        Ok(Outcome::Compared(record.len()))
    } else {
        Err(format!(
            "missing {missing:?}, extra {extra:?}, different {different:?}"
        ))
    }
}

#[test]
fn the_text_of_the_head_equals_the_retained_record_for_every_limit() {
    let required = std::env::var_os(REQUIRE).is_some();
    match compare_with_release(&checkout(), required).expect("the record equals the text") {
        Outcome::Compared(count) => assert!(count > 100, "{count}"),
        Outcome::StoodDown(reason) => eprintln!("stood down: {reason}"),
    }
}

/// A repository in the temporary folder that is removed when it goes out of scope.
struct TemporaryRepository(PathBuf);

impl Drop for TemporaryRepository {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A repository of one commit that holds the record and names a release commit it does not have,
/// which is what a clone of one commit holds.
fn checkout_without_the_release(name: &str) -> TemporaryRepository {
    let directory = std::env::temp_dir().join(format!(
        "kr-protocol-gen-limits-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    for (path, text) in [
        (
            RECORD,
            "{\"MAX_FRAME_BYTES\":\"pub const MAX_FRAME_BYTES : usize = 1 ;\"}\n",
        ),
        (RELEASE, "commit=0123456789abcdef0123456789abcdef01234567\n"),
    ] {
        let file = directory.join(path);
        std::fs::create_dir_all(file.parent().expect("a parent")).expect("a directory");
        std::fs::write(file, text).expect("a file");
    }
    for arguments in [
        &["init", "-q", "-b", "main"][..],
        &["add", "-A"],
        &[
            "-c",
            "user.name=a",
            "-c",
            "user.email=a@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "one commit",
        ],
    ] {
        git_in(&directory, arguments).expect("git");
    }
    TemporaryRepository(directory)
}

#[test]
fn the_equality_stands_down_without_the_release_commit_and_fails_where_it_is_required() {
    let repository = checkout_without_the_release("absent-release");
    let checkout = repository.0.as_path();
    let outcome = compare_with_release(checkout, false);
    assert!(
        matches!(&outcome, Ok(Outcome::StoodDown(reason)) if reason.contains("0123456789ab")),
        "{outcome:?}"
    );
    let outcome = compare_with_release(checkout, true);
    assert!(
        matches!(&outcome, Err(error) if error.contains("0123456789ab")),
        "{outcome:?}"
    );
    // The checkout of this repository compares where it has the release commit and stands down where
    // it has not, as a clone of one commit has not; it fails in neither.
    let outcome = compare_with_release(&self::checkout(), false);
    assert!(
        matches!(&outcome, Ok(Outcome::Compared(_) | Outcome::StoodDown(_))),
        "{outcome:?}"
    );
}
