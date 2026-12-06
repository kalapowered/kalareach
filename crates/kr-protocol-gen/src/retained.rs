//! The retained levels: checking them against this build, and cutting a new one.
//!
//! ```text
//! kr-protocol-gen --retain <level> --commit <full-commit>
//! kr-protocol-gen --release-commit <level> <full-commit>
//! ```
//!
//! `--retain` writes `crates/kr-protocol/retained/<level>/` from the release at `<commit>`: the
//! surface cut from the schema that release committed, its release record, the plugin host
//! protocol it spoke, the table of public majors it listed (`PUBLIC_MAJORS`: the table its source
//! has, or for a release before the support window the one major it negotiated) and an empty list
//! of recorded frames. It refuses to overwrite a level. The record is given to `RETAINED` with
//! `RetainedLevel::with_public_majors`, and `--check` fails until it is.
//! `--release-commit` is for when the release a level was cut from is not the commit its record
//! names: it compares the schema, the table of public majors and the plugin host protocol of every
//! release of the level, from the release tags and not from the history of this checkout, with the
//! kept ones, refuses on a difference, and only then edits the record. The commit has to be the
//! release before this one, the newest release tagged in this checkout's history at the highest
//! level below its own, and `--predecessor` prints that release and fails unless its level is the
//! newest retained.

use std::path::{Path, PathBuf};

use kr_protocol::hello::PACKAGE_VERSION;
use kr_protocol::retained::{
    RETAINED, RETAINED_WORKER_LEVELS, SURFACE_ROOTS, Surface, host_names_outside,
};

use crate::{in_level, predecessor, public_majors, releases};

/// The directory the retained levels are kept in.
pub fn retained_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../kr-protocol/retained")
}

pub fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn git(arguments: &[&str]) -> Result<String, String> {
    releases::git_in(&repository(), arguments)
}

/// What is wrong with the retained levels as they stand, without comparing them with this build's
/// surface: the directories, the list in the code and the records must agree.
pub fn problems(directory: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let mut kept: Vec<String> = match std::fs::read_dir(directory) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect(),
        Err(error) => {
            problems.push(format!("{}: {error}", directory.display()));
            return problems;
        }
    };
    kept.sort();
    let mut listed: Vec<String> = RETAINED_WORKER_LEVELS
        .iter()
        .map(ToString::to_string)
        .collect();
    listed.sort();
    if kept != listed {
        problems.push(format!(
            "the retained directories are {kept:?} and RETAINED_WORKER_LEVELS lists {listed:?}"
        ));
    }
    for retained in &RETAINED {
        let level = retained.level.to_string();
        for (name, embedded) in [
            ("surface.schema.json", retained.surface),
            ("RELEASE", retained.release),
            ("PLUGIN_HOST", retained.plugin_host),
        ] {
            match std::fs::read_to_string(directory.join(&level).join(name)) {
                Ok(on_disk) if on_disk == embedded => {}
                Ok(_) => problems.push(format!("{level}/{name} on disk is not the one built in")),
                Err(error) => problems.push(format!("{level}/{name}: {error}")),
            }
        }
        // Every level records the table its release listed, and the record is built in.
        match (
            retained.public_majors,
            std::fs::read_to_string(directory.join(&level).join("PUBLIC_MAJORS")),
        ) {
            (Some(embedded), Ok(on_disk)) if on_disk == embedded => {
                // From the first release that listed a table on, the record is the table's own,
                // with the digest of its source, and not the one major of a release without one.
                if retained.level >= kr_protocol::update::CompatibilityLevel::of(
                    kr_protocol::hello::PackageVersion::new(0, 75, 0),
                ) && !embedded.contains("digest=")
                {
                    problems.push(format!("{level}/PUBLIC_MAJORS has no digest of the table's source"));
                }
            }
            (Some(_), Ok(_)) => problems.push(format!(
                "{level}/PUBLIC_MAJORS on disk is not the one built in"
            )),
            (None, _) => problems.push(format!(
                "{level} is built without its table of public majors (RetainedLevel::with_public_majors)"
            )),
            (Some(_), Err(error)) => problems.push(format!("{level}/PUBLIC_MAJORS: {error}")),
        }
        for name in ["frames.json"] {
            if !directory.join(&level).join(name).is_file() {
                problems.push(format!("{level}/{name} is missing"));
            }
        }
        for field in ["release", "commit", "released", "source"] {
            if retained.record(field).is_none() {
                problems.push(format!("{level}/RELEASE has no {field}"));
            }
        }
        if let Err(error) = Surface::parse(retained.surface) {
            problems.push(format!("{level}/surface.schema.json: {error}"));
        }
    }
    problems
}

/// What differs between one release of a retained level and what the level kept: the schema, cut
/// over both revisions' roots (the kept surface's, and the ones the release's own source declares),
/// the table of public majors and the plugin host protocol. Each is a line.
///
/// `source_commit` is the release the level's record is taken from: the record lists exactly what
/// that release lists, and what every other release of the level lists is inside it.
///
/// # Errors
///
/// When the release's schema or sources cannot be read, or its declared roots are not definitions of
/// its own schema.
pub fn kept_release_differences(
    repository: &Path,
    release: &releases::Release,
    kept: &Surface,
    kept_majors: Option<&str>,
    kept_host: &[&str],
    source_commit: &str,
) -> Result<Vec<String>, String> {
    let schema_text = releases::git_in(
        repository,
        &[
            "show",
            &format!(
                "{}:packages/protocol/schema/kalareach-protocol.schema.json",
                release.commit
            ),
        ],
    )
    .map_err(|error| format!("the schema of {} cannot be read: {error}", release.tag))?;
    let schema: serde_json::Value = serde_json::from_str(&schema_text)
        .map_err(|error| format!("the schema at {}: {error}", release.tag))?;
    let declared: std::collections::BTreeSet<String> =
        releases::surface_roots_at(repository, &release.commit)?
            .map(|list| list.into_iter().collect())
            .unwrap_or_default();
    in_level::declared_in(&schema, &declared, &release.tag)?;
    let mut roots: std::collections::BTreeSet<String> = kept.roots().iter().cloned().collect();
    roots.extend(declared);
    let surface = in_level::cut_over(&schema, &roots).map_err(|error| error.to_string())?;
    let mut found: Vec<String> = kr_protocol::retained::differences(kept, &surface)
        .iter()
        .map(ToString::to_string)
        .collect();
    let majors = expected_public_majors_in(repository, &release.commit)?;
    if kept_majors != Some(majors.as_str()) {
        found.push(format!(
            "the table of public majors is not the one kept\n  kept: {}\n  there: {majors}",
            kept_majors.unwrap_or("none")
        ));
    }
    let host = plugin_host_in(repository, &release.commit)?;
    let listed: Vec<&str> = host.iter().map(String::as_str).collect();
    for name in host_names_outside(&listed, kept_host) {
        found.push(format!(
            "the plugin host protocol {name} is listed by {} and is not in the kept record ({})",
            release.tag,
            kept_host.join(", ")
        ));
    }
    // The record is taken from the release at `source_commit`, so it lists what that release lists
    // and no name more; every other release of the level lists some of the record's names.
    if release.commit == source_commit {
        for name in host_names_outside(kept_host, &listed) {
            found.push(format!(
                "the plugin host protocol {name} is in the kept record ({}) and is not listed by {}, the release the record is taken from",
                kept_host.join(", "),
                release.tag
            ));
        }
    }
    Ok(found)
}

/// Cuts a new retained level from the release at `commit`.
pub fn retain(level: &str, commit: &str) -> Result<(), String> {
    let target = retained_dir().join(level);
    if target.exists() {
        return Err(format!(
            "{} exists; a retained level is cut once",
            target.display()
        ));
    }
    let full = git(&["rev-parse", "--verify", &format!("{commit}^{{commit}}")])?
        .trim()
        .to_owned();
    if full != commit {
        return Err(format!("give the full commit: {commit} is {full}"));
    }
    let schema_text = git(&[
        "show",
        &format!("{full}:packages/protocol/schema/kalareach-protocol.schema.json"),
    ])?;
    let schema: serde_json::Value = serde_json::from_str(&schema_text)
        .map_err(|error| format!("the schema at {full}: {error}"))?;
    let surface = Surface::cut(&schema, SURFACE_ROOTS).map_err(|error| error.to_string())?;
    let package = git(&["show", &format!("{full}:packages/protocol/package.json")])?;
    let version = package
        .split("\"version\"")
        .nth(1)
        .and_then(|rest| rest.split('"').nth(1))
        .ok_or("the package manifest states no version")?
        .to_owned();
    if !version.starts_with(&format!("{level}.")) {
        return Err(format!(
            "the release at {full} is {version}, not level {level}"
        ));
    }
    let released = git(&["show", "-s", "--format=%cI", &full])?
        .trim()
        .to_owned();
    // Everything read from the release is read before anything is written, so a source this tool
    // cannot read leaves no half-cut level behind.
    let plugin_host = plugin_host_at(&full)?;
    let public_majors = expected_public_majors_at(&full)?;
    std::fs::create_dir_all(&target).map_err(|error| error.to_string())?;
    let write = |name: &str, contents: String| {
        std::fs::write(target.join(name), contents).map_err(|error| format!("{name}: {error}"))
    };
    write("surface.schema.json", surface.render())?;
    write(
        "RELEASE",
        format!(
            "release={version}+{}\ncommit={full}\nreleased={released}\nsource=the committer date of the commit\n",
            &full[..12]
        ),
    )?;
    write("PLUGIN_HOST", format!("{}\n", plugin_host.join("\n")))?;
    write("PUBLIC_MAJORS", public_majors)?;
    write("frames.json", "[]\n".to_owned())?;
    println!("wrote {}", target.display());
    Ok(())
}

/// The record of the table of public majors a release listed, read from its source at `commit`:
/// the table's own, or for a release whose source has none, the one major it negotiated.
pub fn expected_public_majors_at(commit: &str) -> Result<String, String> {
    expected_public_majors_in(&repository(), commit)
}

/// As [`expected_public_majors_at`], in the repository at `repository`.
pub fn expected_public_majors_in(repository: &Path, commit: &str) -> Result<String, String> {
    let source = releases::git_in(
        repository,
        &["show", &format!("{commit}:crates/kr-protocol/src/hello.rs")],
    )?;
    let context = |error: String| format!("the table of public majors at {commit}: {error}");
    match public_majors::record_of(&source).map_err(context)? {
        Some(record) => Ok(record),
        None => public_majors::record_without_a_table(&source).map_err(context),
    }
}

/// The protocol names the plugin host speaks at `commit`, read from that commit's source and not
/// from this build's: where the names are kept moved, and a level records what its own release
/// spoke.
fn plugin_host_at(commit: &str) -> Result<Vec<String>, String> {
    plugin_host_in(&repository(), commit)
}

/// As [`plugin_host_at`], in the repository at `repository`.
pub fn plugin_host_in(repository: &Path, commit: &str) -> Result<Vec<String>, String> {
    for (path, one, many) in [
        (
            "crates/kr-protocol/src/retained.rs",
            "PLUGIN_HOST_PROTOCOL",
            Some("PLUGIN_HOST_PROTOCOLS"),
        ),
        ("crates/kr-plugin-service/src/protocol.rs", "PROTOCOL", None),
    ] {
        let Some(source) = releases::file_at(repository, commit, path)
            .map_err(|error| format!("{path} at {commit} cannot be read: {error}"))?
        else {
            continue;
        };
        if let Some(names) = plugin_host_from_source(&source, one, many)
            .map_err(|error| format!("{one} at {commit} ({path}): {error}"))?
        {
            return Ok(names);
        }
    }
    Err(format!(
        "the source at {commit} does not state the plugin host protocol"
    ))
}

/// The plugin host protocol names one source states: the one name `one` (`pub const NAME: &str`)
/// of every release before the list, or the list `many` (`pub const NAME: &[&str]`) of every release
/// after it; none where the source states neither.
///
/// # Errors
///
/// When the source states both, a list that is empty or names a protocol twice, or either in a form
/// the reader does not read.
pub fn plugin_host_from_source(
    source: &str,
    one: &str,
    many: Option<&str>,
) -> Result<Option<Vec<String>>, String> {
    let name = public_majors::string_const(source, one)?;
    let list = match many {
        Some(many) => public_majors::name_list(source, many)?,
        None => None,
    };
    match (name, list) {
        (Some(_), Some(_)) => {
            Err("the source states the plugin host protocol as a name and as a list".to_owned())
        }
        (Some(name), None) => Ok(Some(vec![name])),
        (None, Some(names)) => {
            if names.is_empty() {
                return Err("the list of plugin host protocols is empty".to_owned());
            }
            for (at, name) in names.iter().enumerate() {
                if names[..at].contains(name) {
                    return Err(format!("the plugin host protocol {name} is listed twice"));
                }
            }
            Ok(Some(names))
        }
        (None, None) => Ok(None),
    }
}

/// The level, full commit and tag of the release before this one, as one line of text. It fails
/// unless that release's level is the newest this build retains, and unless this build is the one
/// the checkout's `HEAD` makes, since the tags are read from `HEAD`'s history.
pub fn release_before() -> Result<String, String> {
    let head = releases::package_version_at(&repository(), "HEAD")?;
    if head != PACKAGE_VERSION {
        return Err(format!(
            "the package at HEAD is {head} and this build is {PACKAGE_VERSION}; run this in a \
             clean checkout of the commit to release"
        ));
    }
    let history = predecessor::before(&repository(), "HEAD")?;
    let release = history
        .last()
        .ok_or("no release is tagged before this one")?;
    predecessor::is_the_newest_retained(release, &RETAINED_WORKER_LEVELS)?;
    Ok(format!(
        "{} {} {}",
        release.level(),
        release.commit,
        release.tag
    ))
}

/// Moves a level's record to the release before this one, after comparing the schema, the table of
/// public majors and the plugin host protocol of every release of the level with the kept ones. `commit` has to be the release before this one: the newest tagged in this
/// checkout's history at the highest level below its own, which is the level's last release. The
/// sources the rules, limits and probes read are compared by the `retained_surface` test run with
/// `KR_RELEASE_TREE` set to that release's tree.
pub fn release_commit(level: &str, commit: &str) -> Result<(), String> {
    let retained = RETAINED
        .iter()
        .find(|retained| retained.level.to_string() == level)
        .ok_or_else(|| format!("{level} is not a retained level"))?;
    let full = git(&["rev-parse", "--verify", &format!("{commit}^{{commit}}")])?
        .trim()
        .to_owned();
    if full != commit {
        return Err(format!("give the full commit: {commit} is {full}"));
    }
    let history = predecessor::before(&repository(), "HEAD")?;
    let before = history
        .last()
        .ok_or("no release is tagged before this one")?;
    if before.commit != full || before.level() != retained.level {
        return Err(format!(
            "{full} is not the release before this one at level {level}: that is {} at {}",
            before.tag, before.commit
        ));
    }
    // The record moves forward: a checkout that lacks the newest tags would take an older release
    // for the newest, and move the record back to it.
    let recorded = retained
        .record("commit")
        .ok_or("the record names no commit")?;
    if recorded != full && !releases::is_ancestor(&repository(), recorded, &full)? {
        return Err(format!(
            "the record for {level} names {recorded}, which is not in the history of {full}; fetch \
             the release tags (git fetch --tags)"
        ));
    }
    // Every release of the level was spoken to by workers in the field, not only the newest, and
    // the tags say which they are whether or not this checkout's history reaches them. The cut
    // covers the kept surface's roots and the ones the release declares, and a root one of them
    // lacks is a difference.
    let peers = releases::kept(&releases::inventory(&repository())?, retained.level, "");
    for release in &peers {
        let found = kept_release_differences(
            &repository(),
            release,
            retained.surface(),
            retained.public_majors,
            &retained.plugin_host_names(),
            &full,
        )?;
        if !found.is_empty() {
            let mut lines = vec![format!(
                "{} differs from what is kept for {level}; rebase onto that release and cut the level again at the rebased commit:",
                release.tag
            )];
            lines.extend(found);
            return Err(lines.join("\n"));
        }
        println!(
            "{} has the surface, the table of public majors and the plugin host protocol kept for {level}",
            release.tag
        );
    }
    let source_changes = git(&[
        "diff",
        "--stat",
        recorded,
        &full,
        "--",
        "crates/kr-protocol",
        "crates/kr-plugin-service",
        "crates/kr-cbor",
    ])?;
    if !source_changes.trim().is_empty() {
        println!(
            "these sources changed between the recorded commit and {full}; the kr-cli retained_surface test run with KR_RELEASE_TREE decides whether the rules and limits recorded still hold:\n{source_changes}"
        );
    }
    let version = before.version;
    let released = git(&["show", "-s", "--format=%cI", &full])?
        .trim()
        .to_owned();
    let release = format!("{version}+{}", &full[..12]);
    move_record(
        &retained_dir(),
        &repository().join("docs/releases/support-window.md"),
        level,
        &release,
        &full,
        &released,
    )
}

/// Moves a level's record to `release`: the level's `RELEASE` file under `retained`, and the level's
/// row in `document`, the document on the support window.
///
/// The document is prepared first: a document without the level's row stops the command before
/// the record changes.
fn move_record(
    retained: &Path,
    document: &Path,
    level: &str,
    release: &str,
    full: &str,
    released: &str,
) -> Result<(), String> {
    let text = document_with(document, level, release, released)?;
    write_record(
        &retained.join(level).join("RELEASE"),
        &format!(
            "release={release}\ncommit={full}\nreleased={released}\nsource=the committer date of the commit\n",
        ),
    )?;
    write_record(document, &text)
}

/// Writes one file of the record, unless it already holds `content`.
///
/// A file that is written with what it holds is a file that changed, as far as anything that
/// compares times can tell: the upgrade suite takes a program built before such a write for one
/// built from another tree, and a list that builds the programs first and runs this afterwards
/// would fail every upgrade case with nothing wrong in the product.
fn write_record(path: &Path, content: &str) -> Result<(), String> {
    match std::fs::read_to_string(path) {
        Ok(held) if held == content => {
            println!("{} is unchanged", path.display());
            return Ok(());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{}: {error}", path.display())),
    }
    std::fs::write(path, content).map_err(|error| format!("{}: {error}", path.display()))?;
    println!("wrote {}", path.display());
    Ok(())
}

/// The text of `document`, the document on the support window, with the row of `level` given its
/// release and the day it was built, which the document's test holds equal to the records.
fn document_with(
    path: &Path,
    level: &str,
    release: &str,
    released: &str,
) -> Result<String, String> {
    let text =
        std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let begin = "<!-- retained-levels:begin -->\n";
    let end = "<!-- retained-levels:end -->";
    let (Some(from), Some(to)) = (text.find(begin), text.find(end)) else {
        return Err(format!(
            "{} has no block of retained levels",
            path.display()
        ));
    };
    let from = from + begin.len();
    let row = format!("| {level} |");
    let mut changed = false;
    let block: String = text[from..to]
        .lines()
        .map(|line| {
            if line.starts_with(&row) {
                changed = true;
                format!("| {level} | {release} | {released} |\n")
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    if !changed {
        return Err(format!("{} has no row for level {level}", path.display()));
    }
    Ok(format!("{}{block}{}", &text[..from], &text[to..]))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use crate::public_majors::record_of;

    use super::move_record;

    const FULL: &str = "0123456789abcdef0123456789abcdef01234567";

    fn modified(path: &Path) -> SystemTime {
        std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .expect("the file's time")
    }

    /// Gives a file a modification time in the past, which nothing that runs now can give it.
    fn long_ago(path: &Path) -> SystemTime {
        let then = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(then))
            .expect("the time is set");
        then
    }

    /// Moving a level's record to the release it already names writes nothing: the files keep the
    /// times they have, so a build that was made from them is not taken for one made before a change
    /// that was never made, and a change of content is written.
    #[test]
    fn a_record_that_names_the_same_release_is_not_written_again() {
        let root =
            std::env::temp_dir().join(format!("kr-protocol-gen-record-{}", std::process::id()));
        let retained = root.join("retained");
        std::fs::create_dir_all(retained.join("0.75")).expect("the level's directory");
        let document = root.join("support-window.md");
        std::fs::write(
            &document,
            "the window\n<!-- retained-levels:begin -->\n| 0.75 | 0.75.0+aaaaaaaaaaaa | 2026-01-01 |\n<!-- retained-levels:end -->\n",
        )
        .expect("the document");
        let record = retained.join("0.75").join("RELEASE");

        move_record(
            &retained,
            &document,
            "0.75",
            "0.75.0+bbbbbbbbbbbb",
            FULL,
            "2026-02-02",
        )
        .expect("the record moves");
        let written = std::fs::read_to_string(&record).expect("the record");
        assert!(written.contains("release=0.75.0+bbbbbbbbbbbb"), "{written}");
        let row = std::fs::read_to_string(&document).expect("the document");
        assert!(
            row.contains("| 0.75 | 0.75.0+bbbbbbbbbbbb | 2026-02-02 |"),
            "{row}"
        );

        let times = [long_ago(&record), long_ago(&document)];
        move_record(
            &retained,
            &document,
            "0.75",
            "0.75.0+bbbbbbbbbbbb",
            FULL,
            "2026-02-02",
        )
        .expect("the same record is moved to again");
        assert_eq!(
            [modified(&record), modified(&document)],
            times,
            "the files are as they were, not written with what they already hold"
        );

        move_record(
            &retained,
            &document,
            "0.75",
            "0.75.0+cccccccccccc",
            FULL,
            "2026-03-03",
        )
        .expect("the record moves to another release");
        assert!(
            std::fs::read_to_string(&record)
                .expect("the record")
                .contains("release=0.75.0+cccccccccccc"),
            "a change of content is written"
        );
        assert!(
            std::fs::read_to_string(&document)
                .expect("the document")
                .contains("| 0.75 | 0.75.0+cccccccccccc | 2026-03-03 |"),
            "and so is the document's"
        );
        std::fs::remove_dir_all(&root).expect("the directory goes");
    }

    const TWO_ROWS: &str = r#"pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(2, 0);
pub const PUBLIC_MAJORS: &[PublicMajor] = &[
    // the first
    PublicMajor {
        major: 1,
        versions: &[ProtocolVersion::new(1, 0), ProtocolVersion::new(1, 1)],
        replaced: Some("2030-03-01"),
        supported_until: Some("2031-09-01"),
        retired: true,
    },
    PublicMajor {
        major: 2,
        versions: &[PROTOCOL_VERSION],
        replaced: None, // none yet
        supported_until: None,
        retired: false,
    },
];
"#;

    /// A level names the protocol of its workers by the newest major of the table its release
    /// recorded, and a worker states the protocol its source declares: a source whose table ends at
    /// another major than the declaration's is refused, whichever is the larger, so a cut, the
    /// in-level check and the retained-surface check never meet a level that names a protocol its
    /// workers do not speak.
    #[test]
    fn a_table_that_does_not_end_at_the_declared_protocol_is_refused() {
        for declared in [1, 3] {
            let source = TWO_ROWS.replace(
                "ProtocolVersion::new(2, 0);\npub const PUBLIC_MAJORS",
                &format!("ProtocolVersion::new({declared}, 0);\npub const PUBLIC_MAJORS"),
            );
            assert_ne!(source, TWO_ROWS, "the declaration was replaced");
            let refused = record_of(&source).expect_err("a table that ends at another major");
            assert!(
                refused.contains("newest major of the table is 2"),
                "{refused}"
            );
        }
        assert!(record_of(TWO_ROWS).is_ok(), "the control: it ends at it");
    }

    /// The table in this tree's own source reads as the one the build has.
    #[test]
    fn this_trees_table_is_read_as_it_is() {
        let record = record_of(include_str!("../../kr-protocol/src/hello.rs"))
            .expect("the source is read")
            .expect("this tree has a table");
        assert!(
            record.starts_with(
                "major=1 versions=1.0 replaced=- supported_until=- retired=false\ndigest="
            ),
            "{record}"
        );
    }

    /// The tool finds the wire crate's own files, which sit beside its crate and not in it: the
    /// worker surface and the retained levels, one of which holds a release record.
    #[test]
    fn the_tool_finds_the_wire_crates_files() {
        assert!(
            crate::worker_surface_path().is_file(),
            "the worker surface is a file of the wire crate"
        );
        let levels = super::retained_dir();
        assert!(
            levels.is_dir(),
            "the retained levels are a folder of the wire crate"
        );
        assert!(
            levels.ends_with("kr-protocol/retained"),
            "{}",
            levels.display()
        );
        let listing = std::fs::read_dir(&levels).expect("the folder lists");
        assert!(
            listing
                .filter_map(Result::ok)
                .any(|level| level.path().join("RELEASE").is_file()),
            "no level of the folder holds a release record"
        );
    }

    /// Rows with days, several versions, a constant and a retirement are read; the digest is the
    /// same whatever the comments and layout, and moves with a row.
    #[test]
    fn rows_are_read_and_the_digest_ignores_comments_and_layout() {
        let record = record_of(TWO_ROWS).expect("read").expect("a table");
        let rows: Vec<&str> = record.lines().filter(|l| l.starts_with("major=")).collect();
        assert_eq!(
            rows,
            [
                "major=1 versions=1.0,1.1 replaced=2030-03-01 supported_until=2031-09-01 retired=true",
                "major=2 versions=2.0 replaced=- supported_until=- retired=false",
            ]
        );
        let reflowed = TWO_ROWS
            .replace("    // the first\n", "")
            .replace(" // none yet", "")
            .replace("\n        ", " ");
        assert_eq!(record_of(&reflowed).unwrap(), Some(record.clone()));
        let moved = TWO_ROWS.replace("2031-09-01", "2031-09-02");
        assert_ne!(record_of(&moved).unwrap(), Some(record));
    }

    /// A release before the support window lists one major, from the protocol version it
    /// implements, and its record says so.
    #[test]
    fn a_release_without_a_table_is_recorded_as_the_one_major_it_negotiated() {
        let source = "// the version\npub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(1, 0);\n";
        assert_eq!(record_of(source), Ok(None));
        assert_eq!(
            crate::public_majors::record_without_a_table(source).as_deref(),
            Ok("major=1 versions=1.0 replaced=- supported_until=- retired=false\n")
        );
        assert!(crate::public_majors::record_without_a_table("fn nothing() {}").is_err());
    }

    /// A source with no table is no table, and every other shape is refused: a different
    /// declaration, an entry that is not a literal, a value that is not a literal, a field twice or
    /// unknown, and a table followed by more code.
    #[test]
    fn a_shape_the_reader_does_not_know_is_refused_and_a_source_without_a_table_is_not_one() {
        assert_eq!(record_of("fn nothing() {}"), Ok(None));
        let named_entry = TWO_ROWS.replace(
            "    PublicMajor {\n        major: 2",
            "    OLD,\n    PublicMajor {\n        major: 2",
        );
        for (what, source) in [
            (
                "another declaration",
                TWO_ROWS.replace("pub const", "pub static"),
            ),
            (
                "the type spelled otherwise",
                TWO_ROWS.replace("&[PublicMajor]", "&'static [PublicMajor]"),
            ),
            ("a named entry", named_entry),
            (
                "a negated retired",
                TWO_ROWS.replace("retired: false", "retired: !false"),
            ),
            (
                "a named retired",
                TWO_ROWS.replace("retired: false", "retired: LATER"),
            ),
            (
                "a named version",
                TWO_ROWS.replace(
                    "ProtocolVersion::new(1, 1)",
                    "ProtocolVersion::new(1, MINOR)",
                ),
            ),
            (
                "a day that is not a day",
                TWO_ROWS.replace("2030-03-01", "March 2030"),
            ),
            (
                "an unknown field",
                TWO_ROWS.replace("retired: false", "retired: false, extra: 1"),
            ),
            (
                "a field twice",
                TWO_ROWS.replace("retired: false", "retired: false, retired: true"),
            ),
            (
                "a missing field",
                TWO_ROWS.replace("        retired: false,\n", ""),
            ),
            ("a major twice", TWO_ROWS.replace("major: 2", "major: 1")),
            ("text after the table", TWO_ROWS.replace("];", "].len();")),
        ] {
            assert!(record_of(&source).is_err(), "{what} is refused: {source}");
        }
        // A block comment is a comment, nested ones included.
        let block = TWO_ROWS.replace("// the first", "/* the /* first */ row */");
        assert_eq!(record_of(&block), record_of(TWO_ROWS));
        // A bracket or a declaration inside a comment is neither the end of the table nor a table.
        let bracket = TWO_ROWS.replace(
            "    PublicMajor {\n        major: 2",
            "    // ];\n    PublicMajor {\n        major: 2",
        );
        assert_eq!(
            record_of(&bracket),
            record_of(TWO_ROWS),
            "a comment holding `];` ends nothing"
        );
        let older = format!("// pub const PUBLIC_MAJORS: &[PublicMajor] = &[];\n{TWO_ROWS}");
        assert_eq!(
            record_of(&older),
            record_of(TWO_ROWS),
            "a commented declaration is not the table"
        );
        let twice = format!("{TWO_ROWS}{TWO_ROWS}");
        assert!(record_of(&twice).is_err(), "two declarations are refused");
        // A declaration a string holds is not a declaration, and a quote in a character literal does
        // not open a string.
        let example = format!(
            "const EXAMPLE: &str = \"pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(9, 0);\";\nconst QUOTE: u8 = b'\"';\nconst PATH: &str = \"// not a comment\";\n{TWO_ROWS}"
        );
        assert_eq!(record_of(&example), record_of(TWO_ROWS));
        let version = "const EXAMPLE: &str = \"pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(9, 0);\";\npub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(1, 0);\n";
        assert_eq!(
            crate::public_majors::record_without_a_table(version).as_deref(),
            Ok("major=1 versions=1.0 replaced=- supported_until=- retired=false\n")
        );
        // A comment that only looks like a row is not one, and does not move the digest.
        let commented = TWO_ROWS.replace(
            "// the first",
            "// PublicMajor { major: 9, versions: &[], replaced: None, supported_until: None, retired: false },",
        );
        assert_eq!(record_of(&commented), record_of(TWO_ROWS));
    }
}
