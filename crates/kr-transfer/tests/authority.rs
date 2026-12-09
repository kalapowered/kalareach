//! Handle-based filesystem authority, driven from the committed no-escape fixture.
//!
//! The fixture at `fixtures/transfer/no-escape.json` is the policy in one place: the names the
//! validator accepts and refuses, the tree a lookup runs against, and what each lookup must do.
//! Each platform builds the objects the fixture names for it and runs every lookup against them;
//! the other platform's cases are named as skipped, so a run shows which ones it left to the other
//! platform. An object this platform cannot build fails the run, whatever the reason, because a
//! lookup that did not run would otherwise be counted as one that passed.

mod support;

use std::convert::Infallible;
use std::ops::ControlFlow;
use std::path::Path;

#[cfg(target_os = "linux")]
use kr_ipc::testing::hung_mount::HungMount;
use kr_protocol::ids::EnvironmentId;
use kr_protocol::scalars::Uuid;
use kr_transfer::{AuthorisedDirectory, Escape, ObjectPolicy, RelativeName};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct Fixture {
    id: String,
    names: Vec<NameCase>,
    tree: Vec<Entry>,
    outside: Vec<Entry>,
    lookups: Vec<LookupCase>,
}

#[derive(Debug, Deserialize)]
struct NameCase {
    name: String,
    refusal: String,
}

#[derive(Debug, Deserialize)]
struct Entry {
    kind: String,
    path: String,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    contents: Option<String>,
    #[serde(default)]
    platforms: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct LookupCase {
    name: String,
    refusal: String,
    #[serde(default)]
    platforms: Option<Vec<String>>,
}

/// Returns the name this platform is called in the fixture.
const fn platform() -> &'static str {
    if cfg!(windows) { "windows" } else { "unix" }
}

fn applies(platforms: &Option<Vec<String>>) -> bool {
    match platforms {
        None => true,
        Some(names) => names.iter().any(|name| name == platform()),
    }
}

fn fixture() -> Fixture {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/transfer/no-escape.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("reads {}: {error}", path.display()));
    serde_json::from_str(&text).expect("the fixture is a document this build reads")
}

/// Returns the name of the refusal an outcome is, in the fixture's vocabulary.
fn refusal_of(outcome: &Result<(), Escape>) -> &'static str {
    match outcome {
        Ok(()) => "ok",
        Err(Escape::Empty) => "empty",
        Err(Escape::NotRelative { .. }) => "not_relative",
        Err(Escape::ParentSegment) => "parent_segment",
        Err(Escape::CurrentSegment) => "current_segment",
        Err(Escape::EmptyComponent) => "empty_component",
        Err(Escape::ForbiddenByte { .. }) => "forbidden_byte",
        Err(Escape::ReservedName { .. }) => "reserved_name",
        Err(Escape::TooLong { .. }) => "too_long",
        Err(Escape::Link { .. }) => "link",
        Err(Escape::NotFound { .. }) => "not_found",
        Err(Escape::Unopenable { .. }) => "unopenable",
        Err(Escape::WrongKind { .. }) => "wrong_kind",
        Err(Escape::IdentityChanged { .. }) => "identity_changed",
        Err(Escape::WrongEnvironment { .. }) => "wrong_environment",
        Err(_) => "unopenable",
    }
}

/// A caller's check before a rename's attempt that finds nothing it stands on changed.
fn nothing_changed() -> ControlFlow<Infallible> {
    ControlFlow::Continue(())
}

fn environment() -> EnvironmentId {
    EnvironmentId::new(Uuid::from_bytes([12; 16]))
}

/// KR-REQ-14.05: the accepted form of a relative name is the fixture's.
#[test]
fn every_name_in_the_fixture_is_decided_as_the_fixture_says() {
    let fixture = fixture();
    assert_eq!(fixture.id, "KR-ACC-030");
    assert!(fixture.names.len() > 20, "the fixture covers the policy");
    for case in &fixture.names {
        let outcome = RelativeName::parse(&case.name).map(|_| ());
        assert_eq!(
            refusal_of(&outcome),
            case.refusal,
            "{:?} was {outcome:?}",
            case.name
        );
    }
}

/// KR-REQ-14.05, KR-ACC-030: every lookup in the fixture resolves, or is refused, as it says.
#[test]
fn every_lookup_in_the_fixture_resolves_as_the_fixture_says() {
    let fixture = fixture();
    let root = kr_ipc::testing::PrivateTempDir::create();
    let inside = root.path().join("authorised");
    let outside = root.path().join("outside");
    std::fs::create_dir_all(&inside).expect("creates the authorised tree");
    std::fs::create_dir_all(&outside).expect("creates the tree outside it");

    for entry in &fixture.outside {
        build(&outside, entry).expect("builds the tree outside the authority");
    }
    // Every object the fixture names for *this* platform has to exist, or the run has not
    // exercised the policy and must not pass as though it had. A case for the other platform is
    // skipped by name, which is a stated exclusion rather than a silent one.
    let mut missing = Vec::new();
    let mut skipped_objects = Vec::new();
    for entry in &fixture.tree {
        if !applies(&entry.platforms) {
            skipped_objects.push(entry.path.clone());
            continue;
        }
        if let Err(reason) = build(&inside, entry) {
            missing.push(format!("{} ({}): {reason}", entry.path, entry.kind));
        }
    }
    assert!(
        missing.is_empty(),
        "these objects the fixture requires on {} could not be created, so the policy was not \
         exercised: {missing:?}",
        platform()
    );

    let authority =
        AuthorisedDirectory::open_root(environment(), &inside).expect("opens the authority");
    let mut exercised = Vec::new();
    let mut skipped = Vec::new();
    for case in &fixture.lookups {
        if !applies(&case.platforms) {
            skipped.push(case.name.clone());
            continue;
        }
        let outcome = RelativeName::parse(&case.name).and_then(|name| {
            authority
                .open_read(&name, ObjectPolicy::ReadableFile)
                .map(|_| ())
        });
        assert_eq!(
            refusal_of(&outcome),
            case.refusal,
            "{:?} was {outcome:?}",
            case.name
        );
        exercised.push(case.name.clone());
    }
    let expected = fixture
        .lookups
        .iter()
        .filter(|case| applies(&case.platforms))
        .count();
    assert_eq!(
        exercised.len(),
        expected,
        "every lookup this platform covers has to run"
    );
    // The other platform's cases are named, so the qualification run there can see which ones it
    // is responsible for rather than inferring them from a quiet pass here.
    println!(
        "{}: {} lookups skipped {skipped:?}, {} objects skipped {skipped_objects:?}",
        platform(),
        skipped.len(),
        skipped_objects.len()
    );
    // Nothing beneath the authority ever reached the tree outside it.
    assert_eq!(
        std::fs::read_to_string(outside.join("secret.txt")).expect("the outside file is intact"),
        "outside the authorised tree"
    );
}

/// KR-REQ-14.05 and KR-ACC-030, the part about a link put in a component's place: a component
/// replaced with a link between two lookups is refused at the second. The replacement is made on
/// Unix only.
#[test]
fn a_component_replaced_with_a_link_is_refused_at_the_next_lookup() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let inside = root.path().join("authorised");
    let outside = root.path().join("outside");
    std::fs::create_dir_all(inside.join("src")).expect("creates the authorised tree");
    std::fs::create_dir_all(&outside).expect("creates the tree outside it");
    std::fs::write(inside.join("src/notes.txt"), b"inside").expect("writes the source");
    std::fs::write(outside.join("notes.txt"), b"outside").expect("writes the decoy");
    let authority =
        AuthorisedDirectory::open_root(environment(), &inside).expect("opens the authority");
    let name = RelativeName::parse("src/notes.txt").expect("a valid relative name");
    authority
        .open_read(&name, ObjectPolicy::ReadableFile)
        .expect("opens what is there");

    #[cfg(unix)]
    {
        std::fs::remove_dir_all(inside.join("src")).expect("removes the directory");
        std::os::unix::fs::symlink(&outside, inside.join("src")).expect("replaces it with a link");
        assert!(
            matches!(
                authority.open_read(&name, ObjectPolicy::ReadableFile),
                Err(Escape::Link { .. })
            ),
            "the replacement is refused at the open that would have crossed it"
        );
    }
}

/// KR-REQ-14.05: an authorised handle keeps naming the object it opened, whatever happens to the
/// path afterwards, and a scope reopened at a replaced path is refused.
#[test]
fn a_handle_keeps_its_object_and_a_replaced_path_does_not_extend_the_grant() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let original = root.path().join("project");
    std::fs::create_dir(&original).expect("creates the tree");
    std::fs::write(original.join("notes.txt"), b"the recorded tree").expect("writes a file");
    let authority =
        AuthorisedDirectory::open_root(environment(), &original).expect("opens the authority");
    let recorded = authority.recorded().expect("reads its identity");
    let name = RelativeName::parse("notes.txt").expect("a valid relative name");

    // What the platform does with an authorised directory whose path is taken away differs, and
    // both answers are the guarantee: the handle keeps its object either way.
    #[cfg(unix)]
    {
        // The tree is renamed away and an unrelated one takes its name.
        std::fs::rename(&original, root.path().join("moved")).expect("renames the tree");
        std::fs::create_dir(&original).expect("creates a different tree");
        std::fs::write(original.join("notes.txt"), b"an unrelated tree").expect("writes a file");
    }
    #[cfg(windows)]
    {
        // A directory handle here is opened without delete sharing, so the platform refuses to
        // move the directory at all while this authority holds it. Error 32 is the sharing
        // violation.
        let refusal = std::fs::rename(&original, root.path().join("moved"))
            .expect_err("an authorised directory cannot be moved while it is held");
        assert_eq!(
            refusal.raw_os_error(),
            Some(32),
            "the refusal is a sharing violation, not something else: {refusal}"
        );
    }

    // The open handle still names what it opened.
    authority.revalidate().expect("the handle is unchanged");
    assert_eq!(read_through(&authority, &name), "the recorded tree");

    // A scope reopened from the recorded path finds a different object and is refused. The
    // authority is released first, because the directory cannot move on Windows while it is held.
    drop(authority);
    #[cfg(windows)]
    {
        std::fs::rename(&original, root.path().join("moved")).expect("renames the released tree");
        std::fs::create_dir(&original).expect("creates a different tree");
        std::fs::write(original.join("notes.txt"), b"an unrelated tree").expect("writes a file");
    }
    let reopened =
        AuthorisedDirectory::open_root(environment(), &original).expect("opens the new tree");
    assert!(matches!(
        reopened.check_recorded(recorded),
        Err(Escape::IdentityChanged { .. })
    ));
}

/// Section 24: a name the authority changes is durable before the record that depends on it, so
/// the directory holding it is flushed first, through a second handle opened from the one the
/// authority holds with the right the name needs. While a handle that shares no writing holds that
/// directory, the second handle cannot be opened: a new subdirectory is reported as the flush it
/// could not make, and so is a flush for a file's name. Once that handle is let go, both go
/// through.
#[cfg(windows)]
#[test]
fn a_name_is_not_reported_durable_while_its_directory_cannot_be_flushed() {
    use kr_flush::NameKind;

    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the authority");
    let name = RelativeName::parse("made").expect("a valid relative name");

    let held = hold_without_shared_writing(root.path());
    let refused = authority
        .create_subdirectory(&name)
        .expect_err("the new directory's name cannot be flushed");
    assert!(
        matches!(refused, Escape::Unopenable { .. }),
        "the refusal is the flush's: {refused:?}"
    );
    assert!(
        matches!(
            authority.sync(NameKind::File),
            Err(Escape::Unopenable { .. })
        ),
        "nor can a file's"
    );
    drop(held);

    authority
        .create_subdirectory(&name)
        .expect("with the directory free, the creation goes through");
    authority
        .sync(NameKind::File)
        .expect("and so does a flush for a file's name");
}

/// Holds a directory through a handle that shares no writing with any other.
///
/// A name can still be created or removed in the directory while it is held, since that opens the
/// name rather than the directory, but nothing can open the directory itself with a right to add
/// to it, which is what a flush of it has to do on Windows.
#[cfg(windows)]
fn hold_without_shared_writing(directory: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ,
    };

    std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(directory)
        .expect("the directory is held")
}

/// KR-REQ-14.05 on Windows: a staged file that another program holds without sharing its
/// deletion while it is published, as a scanner holds a file it has just seen written, is given
/// its name once that program lets go, and the staged name goes as every publication takes it
/// away. The file ends with its one name, so replacing or removing that name later leaves nothing
/// behind under another.
#[cfg(windows)]
#[test]
fn a_file_held_while_it_is_published_ends_with_its_one_name() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    std::fs::write(root.path().join("staged.part"), b"published").expect("stages the file");
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the authority");
    let staged = RelativeName::parse("staged.part").expect("a valid relative name");
    let published = RelativeName::parse("published.bin").expect("a valid relative name");

    let (refusals, guard) =
        support::at_the_first_refusal(support::hold(&root.path().join("staged.part")), drop);
    let publication = authority.publish_into(&staged, &authority, &published, nothing_changed);
    drop(guard);
    let removal = authority.remove(&staged);
    publication.expect("published once it is let go");
    assert_eq!(refusals.get(), 1, "refused once while it was held");
    removal.expect("the staged name goes");
    assert_eq!(read_through(&authority, &published), "published");
    assert!(
        !root.path().join("staged.part").exists(),
        "the staged name is gone"
    );

    std::fs::write(root.path().join("next.part"), b"next").expect("stages the next file");
    let next = RelativeName::parse("next.part").expect("a valid relative name");
    authority
        .rename_into(&next, &authority, &published, nothing_changed)
        .expect("a later publication replaces it");
    assert_eq!(read_through(&authority, &published), "next");
    let mut left: Vec<String> = std::fs::read_dir(root.path())
        .expect("reads the directory")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    left.sort();
    assert_eq!(left, vec!["published.bin".to_owned()], "one name, one file");
}

/// KR-REQ-14.05 on Windows: the caller's check of what a rename stands on is made again before
/// every attempt. While another program holds the destination without sharing its deletion, as a
/// scanner holds a file it reads, the rename waits; a newer edit saved meanwhile is seen by the
/// next check, the rename ends with the caller's own refusal, and the edit and the staged file are
/// both kept. With nothing edited, the same rename replaces the destination once the program lets
/// go.
#[cfg(windows)]
#[test]
fn a_destination_edited_while_its_held_replacement_waits_is_not_replaced() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let destination = root.path().join("notes.txt");
    let staged = root.path().join("staged.part");
    std::fs::write(&destination, b"what the check read").expect("the destination");
    std::fs::write(&staged, b"the replacement").expect("stages the replacement");
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the authority");
    let staged_name = RelativeName::parse("staged.part").expect("a valid relative name");
    let name = RelativeName::parse("notes.txt").expect("a valid relative name");
    let still = |expected: &'static [u8]| {
        let destination = destination.clone();
        move || {
            if std::fs::read(&destination).expect("reads the destination") == expected {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break("the destination changed")
            }
        }
    };

    let edited = destination.clone();
    let (refusals, guard) =
        support::at_the_first_refusal(support::hold(&destination), move |holding| {
            // The person saves while the first attempt is refused; the holder shares writing.
            std::fs::write(&edited, b"the person's edit").expect("the edit is saved");
            drop(holding);
        });
    let replaced = authority.rename_into(
        &staged_name,
        &authority,
        &name,
        still(b"what the check read"),
    );
    drop(guard);
    assert_eq!(refusals.get(), 1);
    assert_eq!(
        replaced.expect("the rename was asked"),
        ControlFlow::Break("the destination changed")
    );
    assert_eq!(
        std::fs::read(&destination).expect("reads the destination"),
        b"the person's edit",
        "the edit is kept"
    );
    assert_eq!(
        std::fs::read(&staged).expect("reads the staged file"),
        b"the replacement",
        "and nothing was renamed"
    );

    let (refusals, guard) = support::at_the_first_refusal(support::hold(&destination), drop);
    let replaced =
        authority.rename_into(&staged_name, &authority, &name, still(b"the person's edit"));
    drop(guard);
    assert_eq!(refusals.get(), 1);
    assert_eq!(
        replaced.expect("the rename was asked"),
        ControlFlow::Continue(())
    );
    assert_eq!(
        std::fs::read(&destination).expect("reads the destination"),
        b"the replacement",
        "with nothing changed it replaces the destination once it is let go"
    );
    assert!(!staged.exists());
}

/// KR-REQ-14.05 on Windows: a first publication never replaces what holds the name, a file taken
/// there after the caller's last check included, and gives a directory its name the same way when
/// the name is free.
#[cfg(windows)]
#[test]
fn a_first_publication_never_replaces_a_file_that_took_the_name() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    std::fs::create_dir_all(root.path().join("tree/objects")).expect("a staged tree");
    std::fs::write(root.path().join("tree/objects/pack"), b"staged").expect("a file in it");
    std::fs::write(root.path().join("published"), b"somebody's file").expect("the name is taken");
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the authority");
    let tree = RelativeName::parse("tree").expect("a valid relative name");
    let published = RelativeName::parse("published").expect("a valid relative name");

    // The caller's check found the name free a moment before it was taken.
    authority
        .publish_into(&tree, &authority, &published, nothing_changed)
        .expect_err("the name is taken");
    assert_eq!(
        std::fs::read(root.path().join("published")).expect("somebody's file"),
        b"somebody's file"
    );
    assert!(root.path().join("tree/objects/pack").is_file());

    std::fs::remove_file(root.path().join("published")).expect("the name is free again");
    authority
        .publish_into(&tree, &authority, &published, nothing_changed)
        .expect("the directory is given the free name");
    assert!(root.path().join("published/objects/pack").is_file());
    assert!(!root.path().join("tree").exists());
}

/// Reads one file through an authority, which is the only way a test is allowed to reach it.
fn read_through(authority: &AuthorisedDirectory, name: &RelativeName) -> String {
    use std::io::Read as _;

    let mut file = authority
        .open_read(name, ObjectPolicy::ReadableFile)
        .expect("opens the file the authority names");
    let mut contents = String::new();
    file.handle_mut()
        .read_to_string(&mut contents)
        .expect("reads the file");
    contents
}

/// KR-REQ-14.05: a directory moved out of the authorised tree during a lookup takes the rest of
/// the lookup with it.
///
/// This is the case a component-wise walk from the *previous* component would miss: each open
/// there carries the boundary of whatever it last reached. Every open here carries the boundary of
/// the authorised directory, so the accumulated path stops resolving the moment the prefix leaves
/// it.
#[test]
fn a_directory_moved_out_of_the_tree_takes_the_rest_of_the_lookup_with_it() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let inside = root.path().join("authorised");
    let outside = root.path().join("outside");
    std::fs::create_dir_all(inside.join("src")).expect("creates the authorised tree");
    std::fs::create_dir_all(&outside).expect("creates the tree outside it");
    std::fs::write(inside.join("src/notes.txt"), b"inside").expect("writes the source");
    let authority =
        AuthorisedDirectory::open_root(environment(), &inside).expect("opens the authority");
    let name = RelativeName::parse("src/notes.txt").expect("a valid relative name");
    authority
        .open_read(&name, ObjectPolicy::ReadableFile)
        .expect("opens what is there");

    // The intermediate directory, with the file still inside it, is moved out of the tree.
    std::fs::rename(inside.join("src"), outside.join("src")).expect("moves the directory");
    let refusal = authority
        .open_read(&name, ObjectPolicy::ReadableFile)
        .expect_err("the accumulated path no longer resolves beneath the root");
    assert!(
        matches!(refusal, Escape::NotFound { .. }),
        "expected the name to be gone, got {refusal:?}"
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("src/notes.txt")).expect("still there"),
        "inside",
        "and the file that left is untouched"
    );
}

/// KR-REQ-14.05: a rename refuses two authorities that belong to different environments.
#[test]
fn a_rename_refuses_two_environments() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let from = root.path().join("one");
    let to = root.path().join("two");
    std::fs::create_dir_all(&from).expect("creates a tree");
    std::fs::create_dir_all(&to).expect("creates a tree");
    std::fs::write(from.join("payload.bin"), b"bytes").expect("writes the payload");
    let source = AuthorisedDirectory::open_root(environment(), &from).expect("opens the authority");
    let elsewhere =
        AuthorisedDirectory::open_root(EnvironmentId::new(Uuid::from_bytes([200; 16])), &to)
            .expect("opens the authority");
    let name = RelativeName::parse("payload.bin").expect("a valid relative name");
    let refusal = source
        .rename_into(&name, &elsewhere, &name, nothing_changed)
        .expect_err("refuses two environments");
    assert!(
        matches!(refusal, Escape::WrongEnvironment { .. }),
        "expected an environment refusal, got {refusal:?}"
    );
    assert!(from.join("payload.bin").exists(), "and nothing moved");
    assert!(!to.join("payload.bin").exists());

    // The same two names inside one environment do move.
    let same = AuthorisedDirectory::open_root(environment(), &to).expect("opens the authority");
    source
        .rename_into(&name, &same, &name, nothing_changed)
        .expect("one environment, one authority");
    assert!(to.join("payload.bin").exists());
}

/// KR-REQ-14.05: a handle from one environment is never accepted by another.
#[test]
fn a_handle_from_one_environment_is_never_accepted_by_another() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    std::fs::write(root.path().join("notes.txt"), b"inside").expect("writes a file");
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("opens the authority");
    let elsewhere = EnvironmentId::new(Uuid::from_bytes([200; 16]));
    assert!(matches!(
        authority.check_environment(elsewhere),
        Err(Escape::WrongEnvironment { .. })
    ));
    let name = RelativeName::parse("notes.txt").expect("a valid relative name");
    let file = authority
        .open_read(&name, ObjectPolicy::ReadableFile)
        .expect("opens the descendant");
    assert!(matches!(
        file.check_environment(elsewhere),
        Err(Escape::WrongEnvironment { .. })
    ));
    file.check_environment(environment())
        .expect("its own environment");
}

/// Builds one fixture entry, or says why this platform could not.
fn build(root: &Path, entry: &Entry) -> Result<(), String> {
    let path = root.join(&entry.path);
    match entry.kind.as_str() {
        "directory" => std::fs::create_dir_all(&path).map_err(|error| error.to_string()),
        "file" => std::fs::write(
            &path,
            entry.contents.as_deref().unwrap_or_default().as_bytes(),
        )
        .map_err(|error| error.to_string()),
        "symlink" => symlink(entry, &path),
        "hard_link" => {
            let target = root.join(entry.target.as_deref().unwrap_or_default());
            std::fs::hard_link(&target, &path).map_err(|error| error.to_string())
        }
        "fifo" => fifo(&path),
        "reparse_point" | "reparse_point_file" => reparse_point(entry, root, &path),
        other => Err(format!("{other} is not an object this build creates")),
    }
}

#[cfg(unix)]
fn symlink(entry: &Entry, path: &Path) -> Result<(), String> {
    std::os::unix::fs::symlink(entry.target.as_deref().unwrap_or_default(), path)
        .map_err(|error| error.to_string())
}

#[cfg(not(unix))]
fn symlink(_entry: &Entry, _path: &Path) -> Result<(), String> {
    Err("this platform's symbolic links are covered by its reparse-point cases".to_owned())
}

#[cfg(unix)]
fn fifo(path: &Path) -> Result<(), String> {
    let status = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .map_err(|error| format!("the mkfifo tool could not be run: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("mkfifo exited with {status}"))
    }
}

#[cfg(not(unix))]
fn fifo(_path: &Path) -> Result<(), String> {
    Err("this platform has no named pipe in the filesystem namespace".to_owned())
}

#[cfg(windows)]
fn reparse_point(entry: &Entry, root: &Path, path: &Path) -> Result<(), String> {
    let target = root.join(entry.target.as_deref().unwrap_or_default());
    if entry.kind == "reparse_point_file" {
        // A file symbolic link needs a privilege this host never asks for. An account that does
        // not hold it cannot build this object, and the lookups beneath the link would go
        // unexercised, so the run fails with what the host said.
        return std::os::windows::fs::symlink_file(&target, path)
            .map_err(|error| format!("a file symbolic link could not be made: {error}"));
    }
    junction(path, &target)
}

/// Makes `link` a directory junction to the directory `target`.
///
/// A directory junction needs no privilege, which is why it is the reparse point the fixtures rely
/// on.
#[cfg(windows)]
fn junction(link: &Path, target: &Path) -> Result<(), String> {
    let status = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &command_line_path(link),
            &command_line_path(target),
        ])
        .status()
        .map_err(|error| format!("mklink could not be run: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("mklink exited with {status}"))
    }
}

/// Spells one path the way the command interpreter reads it.
///
/// A forward slash begins a switch there, and the fixture writes its paths with one, so a path
/// handed over unchanged is read as an option and the object is never made.
#[cfg(windows)]
fn command_line_path(path: &Path) -> String {
    path.display().to_string().replace('/', "\\")
}

#[cfg(not(windows))]
fn reparse_point(_entry: &Entry, _root: &Path, _path: &Path) -> Result<(), String> {
    Err("this platform has no reparse points".to_owned())
}

/// KR-REQ-14.05 and KR-ACC-030, the part about a link put in a component's place during a lookup: a
/// component replaced with a link *while* lookups are running never resolves outside the authorised
/// tree.
///
/// The case the between-two-lookups test cannot reach is the replacement that lands inside one
/// resolution. This runs the replacement in a loop beside the lookups and asserts what has to hold
/// whatever the interleaving was: every lookup that succeeded read the authorised tree's own file,
/// and every one that did not was refused. The first swap holds its link in place until a lookup
/// has been refused, which only a swap in progress makes happen, so at least one lookup meets a
/// changed tree whatever the scheduling; the swaps then go on as fast as they can for as long as
/// the lookups run.
#[cfg(unix)]
#[test]
fn a_component_swapped_under_running_lookups_never_resolves_outside() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// Raises the flag when it is dropped, which an assertion that fails in the lookups below also
    /// does by unwinding, so that the swapper ends and the scope with it.
    struct Raise<'a>(&'a AtomicBool);

    impl Drop for Raise<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    let root = kr_ipc::testing::PrivateTempDir::create();
    let inside = root.path().join("authorised");
    let outside = root.path().join("outside");
    std::fs::create_dir_all(inside.join("src")).expect("creates the authorised tree");
    std::fs::create_dir_all(&outside).expect("creates the tree outside it");
    std::fs::write(inside.join("src/notes.txt"), b"inside").expect("writes the source");
    std::fs::write(outside.join("notes.txt"), b"outside").expect("writes the decoy");
    let authority =
        AuthorisedDirectory::open_root(environment(), &inside).expect("opens the authority");
    let name = RelativeName::parse("src/notes.txt").expect("a valid relative name");
    let stop = AtomicBool::new(false);
    let met = AtomicBool::new(false);
    let swaps = AtomicUsize::new(0);

    std::thread::scope(|threads| {
        let swapper = threads.spawn(|| {
            let real = inside.join("src");
            let parked = inside.join(".parked");
            // Swaps for as long as the lookups run.
            while !stop.load(Ordering::Relaxed) {
                // The real directory is parked and a link to the tree outside takes its name.
                std::fs::rename(&real, &parked).expect("parks the real directory");
                std::os::unix::fs::symlink(&outside, &real).expect("links to the outside tree");
                // The first link stays until a lookup has been refused, so that a lookup is sure to
                // meet a changed tree; once one has, the swaps run on without waiting.
                while !met.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    std::thread::yield_now();
                }
                // And then back again.
                std::fs::remove_file(&real).expect("removes the link");
                std::fs::rename(&parked, &real).expect("restores the real directory");
                swaps.fetch_add(1, Ordering::Relaxed);
            }
        });

        let _raise = Raise(&stop);
        let mut opened = 0_usize;
        let mut refused = 0_usize;
        // At least 400 lookups, and on until one is refused. A tree that no swap is changing
        // resolves every lookup, so a refusal is a lookup that ran while a swap was under way, and
        // the first swap holds its link until there is one, whatever the scheduling. Only a
        // swapper that has ended, which is one that panicked, ends the wait without one, and the
        // join below then says so.
        while opened + refused < 400 || (refused == 0 && !swapper.is_finished()) {
            match authority.open_read(&name, ObjectPolicy::ReadableFile) {
                Ok(mut file) => {
                    use std::io::Read as _;
                    let mut contents = String::new();
                    file.handle_mut()
                        .read_to_string(&mut contents)
                        .expect("reads what was opened");
                    assert_eq!(
                        contents, "inside",
                        "a lookup resolved to the tree outside the authority"
                    );
                    opened += 1;
                }
                Err(escape) => {
                    assert!(
                        matches!(
                            escape,
                            Escape::Link { .. }
                                | Escape::NotFound { .. }
                                | Escape::Unopenable { .. }
                                | Escape::WrongKind { .. }
                                | Escape::IdentityChanged { .. }
                        ),
                        "the refusal names what it found: {escape:?}"
                    );
                    refused += 1;
                    met.store(true, Ordering::Relaxed);
                }
            }
        }

        stop.store(true, Ordering::Relaxed);
        swapper.join().expect("the swapper did not panic");
        assert!(
            refused > 0,
            "no lookup met a swap in progress: {opened} resolved over {} swaps",
            swaps.load(Ordering::Relaxed)
        );
        println!(
            "{opened} lookups resolved, {refused} were refused, over {} swaps",
            swaps.load(Ordering::Relaxed)
        );
    });

    // The file outside the authority is exactly as it was.
    assert_eq!(
        std::fs::read_to_string(outside.join("notes.txt")).expect("the outside file is intact"),
        "outside"
    );
}

/// KR-REQ-14.29: a file's own protection is asked of the handle this host holds on it.
///
/// Both halves matter. An ordinary file carries its mode bits and nothing else, and a caller that
/// replaces it takes nothing away. A file somebody gave an access-control list carries protection
/// no mode says, and a caller that replaces it would.
#[test]
fn a_file_says_through_its_own_handle_whether_it_carries_an_access_control_list() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let name = RelativeName::parse("ordinary.txt").expect("a name");
    // Created through the authority rather than beside it, because on Windows the right to write a
    // file's list belongs to the handle that made it, and the half below writes one.
    let ordinary = authority.create_new(&name).expect("a file");
    // Every Windows file carries a list, so "carries none" there means "carries none of its own":
    // the case puts the file in that state deliberately instead of assuming a fresh file is in it.
    // Through the handle that created it, which is the one open this service gives the right to
    // write a list at all.
    #[cfg(windows)]
    ordinary
        .clear_access_control()
        .expect("takes the file's own entries off it");
    drop(ordinary);

    let file = authority
        .open_read(&name, ObjectPolicy::ReadableFile)
        .expect("it opens");
    assert!(
        !file.carries_access_control(),
        "a file whose protection is its mode bits alone carries no list"
    );
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    assert_eq!(
        file.access_control().expect("reads access control"),
        kr_transfer::AccessControl::None,
        "ordinary file has no access-control list"
    );
    // Every object on this platform carries a list, so a reading is always one: what it says here
    // is that the object has no entry of its own, and what the directory above it gives is still
    // reported rather than dropped.
    #[cfg(windows)]
    assert!(
        !file
            .access_control()
            .expect("reads access control")
            .has_entries(),
        "a file whose list is entirely the directory's carries no entry of its own"
    );
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    assert_eq!(
        file.access_control().expect("reads access control"),
        kr_transfer::AccessControl::Unsupported,
        "ordinary file reports Unsupported on non-Apple non-Linux platform"
    );
    drop(file);

    // The other half needs a file with a list. The list is built here and written through the
    // file's own descriptor, so the case runs on every host this crate supports rather than only
    // on one with the platform's command-line tool installed.
    let second = RelativeName::parse("listed.txt").expect("a name");
    let acl = give_an_access_control_list(&authority, &second).unwrap_or_else(|reason| {
        panic!(
            "this host would not put an access-control list on a file, so the half of this check \
             that needs one cannot run here: {reason}"
        )
    });
    let file = authority
        .open_read(&second, ObjectPolicy::ReadableFile)
        .expect("it opens");
    assert!(
        file.carries_access_control(),
        "a file with a list says so through its own handle"
    );
    assert_eq!(
        file.access_control().expect("reads access control"),
        acl,
        "the list read through the handle is the one the file was given"
    );
    // The entries themselves, not merely the fact of them: a list that came back with the
    // right number of entries and none of their rights would pass everything else here.
    #[cfg(target_os = "macos")]
    {
        let kr_transfer::AccessControl::Apple(apple) = &acl else {
            panic!("this platform's list is an Apple list");
        };
        assert_eq!(apple.entry_count(), 2, "both entries came back");
        let raw = apple.as_bytes();
        assert_eq!(
            u32::from_ne_bytes(raw[60..64].try_into().expect("four bytes")),
            1,
            "the first entry still allows"
        );
        assert_eq!(
            u32::from_ne_bytes(raw[64..68].try_into().expect("four bytes")),
            0x0000_0002,
            "the right it allows came back"
        );
        assert_eq!(
            u32::from_ne_bytes(raw[84..88].try_into().expect("four bytes")),
            2,
            "the second entry still denies"
        );
        assert_eq!(
            u32::from_ne_bytes(raw[88..92].try_into().expect("four bytes")),
            0x0000_0400,
            "the right it denies came back"
        );
    }
    drop(file);

    // Restoring the read access-control list onto a second file descriptor sets the same list.
    let target_name = RelativeName::parse("target.txt").expect("a name");
    let mut target = authority.create_new(&target_name).expect("a target file");
    std::io::Write::write_all(target.handle_mut(), b"target\n").expect("content");
    #[cfg(windows)]
    target
        .clear_access_control()
        .expect("takes the target's own entries off it");
    assert!(!target.carries_access_control());
    target
        .set_access_control(&acl)
        .expect("restores access-control list");

    // Re-read target and verify it matches the source list.
    let target_read = authority
        .open_read(&target_name, ObjectPolicy::ReadableFile)
        .expect("opens target read");
    assert!(target_read.carries_access_control());
    assert_eq!(
        target_read.access_control().expect("reads target acl"),
        acl,
        "restored access-control list matches the source exactly"
    );
    drop(target_read);

    // Clearing the access-control list leaves the file with no list.
    target
        .clear_access_control()
        .expect("clears access-control list");
    drop(target);

    let target_cleared = authority
        .open_read(&target_name, ObjectPolicy::ReadableFile)
        .expect("opens target read");
    assert!(
        !target_cleared.carries_access_control(),
        "cleared file carries no access-control list"
    );
    #[cfg(not(windows))]
    assert_eq!(
        target_cleared.access_control().expect("reads cleared acl"),
        kr_transfer::AccessControl::None
    );
    #[cfg(windows)]
    assert!(
        !target_cleared
            .access_control()
            .expect("reads cleared acl")
            .has_entries(),
        "a cleared file is left with what the directory above it gives and nothing of \
         its own"
    );
}

/// KR-REQ-14.29: a POSIX list too long for the first read's buffer is read back whole.
///
/// The first read offers a fixed buffer. When the list does not fit, the read asks the platform for
/// the list's length and reads again into a buffer of that size. A list of forty named users is
/// 356 bytes, past the 256 the first read offers, so a length that came back as nothing would show
/// as a list that is empty or cut short.
///
/// The case needs a host that maps the forty users the list names: the kernel refuses a user id
/// its namespace does not map, so where the ids above the file's owner are unmapped the case stands
/// down with a printed reason, and fails where `KR_REQUIRE_MAPPED_USERS` is set. A volume that
/// refuses a list this long, as a version 4 XFS volume refuses one of more than 25 entries, fails
/// the case.
#[cfg(target_os = "linux")]
#[test]
fn a_posix_list_longer_than_the_first_read_comes_back_whole() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let name = RelativeName::parse("long.txt").expect("a name");
    let file = authority.create_new(&name).expect("a file");
    let owner = file.owner().expect("the file has an owner");
    // The attribute's own layout: a version, then one eight-byte row per entry, each a tag, the
    // rights it allows and the user or group it names. The named users follow the owner's row and
    // come before the group's.
    let mut raw = Vec::new();
    raw.extend_from_slice(&2_u32.to_le_bytes());
    let mut row = |tag: u16, rights: u16, who: u32| {
        raw.extend_from_slice(&tag.to_le_bytes());
        raw.extend_from_slice(&rights.to_le_bytes());
        raw.extend_from_slice(&who.to_le_bytes());
    };
    let users: Vec<u32> = (1..=40).map(|offset| owner.user + offset).collect();
    row(0x0001, 0x0006, u32::MAX);
    for user in &users {
        row(0x0002, 0x0004, *user);
    }
    row(0x0004, 0x0004, u32::MAX);
    row(0x0010, 0x0004, u32::MAX);
    row(0x0020, 0x0004, u32::MAX);
    assert_eq!(raw.len(), 356, "the list is past the first read's buffer");
    let wanted = kr_transfer::AccessControl::Posix(raw);
    let tried = kr_ipc::testing::namespace_limits::try_list(
        &users,
        kr_ipc::testing::namespace_limits::this_user_map().as_deref(),
        file.set_access_control(&wanted),
    );
    if !kr_ipc::testing::namespace_limits::settle_list(tried) {
        return;
    }
    drop(file);

    let read = authority
        .open_read(&name, ObjectPolicy::ReadableFile)
        .expect("it opens");
    assert!(
        read.carries_access_control(),
        "a file with a long list says so through its own handle"
    );
    assert_eq!(
        read.access_control().expect("reads access control"),
        wanted,
        "the whole list came back, not what fits the first buffer"
    );
}

/// Makes one file, puts an access-control list on it through its own descriptor, and returns what
/// the platform reports afterwards, or why it would not take one.
///
/// The list is built here rather than asked of the platform's command-line tool. That tool is a
/// package a host need not have, and a case that quietly does nothing where the package is missing
/// is a case that proves nothing on the machine that most needs it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn give_an_access_control_list(
    authority: &AuthorisedDirectory,
    name: &RelativeName,
) -> Result<kr_transfer::AccessControl, String> {
    let mut file = authority
        .create_new(name)
        .map_err(|error| format!("{name} could not be made: {error}"))?;
    std::io::Write::write_all(file.handle_mut(), b"content\n")
        .map_err(|error| format!("{name} could not be written: {error}"))?;
    #[cfg(target_os = "macos")]
    let wanted = {
        // This platform's external representation: a 44-byte header declaring how many entries
        // follow, then 24 bytes an entry, each one the user or group it applies to (16 bytes),
        // what kind of entry it is, and the rights it decides. Two entries, one allowing and one
        // denying, so a list that lost a kind, a right or an entry would be seen to have. What
        // the second entry denies is deliberately not deletion: this platform checks that right
        // against the file a rename replaces, so denying it would stop the very replacement these
        // cases are about.
        let owner = file
            .owner()
            .map_err(|error| format!("{name} has no owner to read: {error}"))?;
        let mut applicable = [
            0xff, 0xff, 0xee, 0xee, 0xdd, 0xdd, 0xcc, 0xcc, 0xbb, 0xbb, 0xaa, 0xaa, 0, 0, 0, 0,
        ];
        applicable[12..16].copy_from_slice(&owner.user.to_be_bytes());
        let mut raw = vec![0_u8; 44 + 2 * 24];
        raw[0..4].copy_from_slice(&0x012c_c16d_u32.to_ne_bytes());
        raw[36..40].copy_from_slice(&2_u32.to_ne_bytes());
        for (index, (kind, rights)) in [(1_u32, 0x0000_0002_u32), (2, 0x0000_0400)]
            .into_iter()
            .enumerate()
        {
            let at = 44 + index * 24;
            raw[at..at + 16].copy_from_slice(&applicable);
            raw[at + 16..at + 20].copy_from_slice(&kind.to_ne_bytes());
            raw[at + 20..at + 24].copy_from_slice(&rights.to_ne_bytes());
        }
        kr_transfer::AccessControl::Apple(
            kr_transfer::AppleAcl::from_bytes(&raw)
                .map_err(|error| format!("the list this case builds is not one: {error}"))?,
        )
    };
    #[cfg(target_os = "linux")]
    let wanted = {
        // A POSIX list in the attribute's own layout: a version, then one eight-byte entry per
        // row, each a tag, the rights it allows and the user or group it names. Naming a user is
        // what makes the list say more than the mode bits do, and a list that names one carries a
        // mask beside it.
        let owner = file
            .owner()
            .map_err(|error| format!("{name} has no owner to read: {error}"))?;
        let mut raw = Vec::with_capacity(4 + 5 * 8);
        raw.extend_from_slice(&2_u32.to_le_bytes());
        for (tag, rights, who) in [
            (0x0001_u16, 0x0006_u16, u32::MAX),
            (0x0002, 0x0004, owner.user),
            (0x0004, 0x0004, u32::MAX),
            (0x0010, 0x0004, u32::MAX),
            (0x0020, 0x0004, u32::MAX),
        ] {
            raw.extend_from_slice(&tag.to_le_bytes());
            raw.extend_from_slice(&rights.to_le_bytes());
            raw.extend_from_slice(&who.to_le_bytes());
        }
        kr_transfer::AccessControl::Posix(raw)
    };
    file.set_access_control(&wanted)
        .map_err(|error| format!("{name} would not take an access-control list: {error}"))?;
    drop(file);
    carried_list(authority, name)
}

/// Reads back what one file carries of its own, and says so when it carries nothing.
fn carried_list(
    authority: &AuthorisedDirectory,
    name: &RelativeName,
) -> Result<kr_transfer::AccessControl, String> {
    let read = authority
        .open_read(name, ObjectPolicy::ReadableFile)
        .map_err(|error| format!("{name} would not open for reading: {error}"))?;
    let carried = read
        .access_control()
        .map_err(|error| format!("the list on {name} could not be read back: {error}"))?;
    if carried.has_entries() {
        Ok(carried)
    } else {
        Err(format!(
            "{name} carries no entry of its own after it was given a list"
        ))
    }
}

/// Puts a discretionary access-control list on one file through the file's own handle.
///
/// A protected list with one explicit entry: protected, so nothing the directory above it carries
/// widens it, and one entry allowing the account the file belongs to, so a list that lost the entry
/// or its rights would be seen to have. Built here rather than asked of a command-line tool, for
/// the same reason the other platforms build theirs.
#[cfg(windows)]
fn give_an_access_control_list(
    authority: &AuthorisedDirectory,
    name: &RelativeName,
) -> Result<kr_transfer::AccessControl, String> {
    /// Reading a file's content, its attributes and its list.
    const FILE_GENERIC_READ: u32 = 0x0012_0089;

    let mut file = authority
        .create_new(name)
        .map_err(|error| format!("{name} could not be made: {error}"))?;
    std::io::Write::write_all(file.handle_mut(), b"content\n")
        .map_err(|error| format!("{name} could not be written: {error}"))?;
    let owner = file
        .owner()
        .map_err(|error| format!("{name} has no owner to read: {error}"))?;
    let wanted = kr_transfer::AccessControl::Windows(kr_transfer::WindowsAcl::new(
        true,
        vec![kr_transfer::AclEntry::new(
            0,
            0,
            FILE_GENERIC_READ,
            owner.account().clone(),
        )],
        Vec::new(),
    ));
    file.set_access_control(&wanted)
        .map_err(|error| format!("{name} would not take an access-control list: {error}"))?;
    drop(file);
    carried_list(authority, name)
}

/// Says why not: this platform keeps its access-control lists where this host cannot write one.
///
/// It stands in on the Unix hosts that are neither Apple's nor Linux.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn give_an_access_control_list(
    _authority: &AuthorisedDirectory,
    name: &RelativeName,
) -> Result<kr_transfer::AccessControl, String> {
    Err(format!(
        "this platform keeps its access-control lists where this host cannot write one, so {name} \
         was given none"
    ))
}

/// KR-REQ-14.05: a name resolves through directories on this authority's own mount.
///
/// The ordinary case, which stays ordinary once an authority is confined to one mount. The test
/// after this one is the other half: a name on another mount does not resolve.
#[test]
fn a_name_that_resolves_within_one_mount_is_opened() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    std::fs::create_dir_all(root.path().join("src/inner")).expect("creates the tree");
    std::fs::write(root.path().join("src/inner/notes.txt"), b"inside").expect("writes a file");
    let authority = AuthorisedDirectory::open_root(environment(), root.path())
        .and_then(AuthorisedDirectory::confined_to_one_mount)
        .expect("opens the authority, confined to one mount");

    // One mount, which is the ordinary case and stays ordinary.
    let inner = RelativeName::parse("src/inner").expect("a valid relative name");
    let held = authority.subdirectory(&inner).expect("opens what is there");
    assert_eq!(
        held.mount(),
        authority.mount(),
        "a directory of the tree is on the tree's own mount"
    );
    let name = RelativeName::parse("src/inner/notes.txt").expect("a valid relative name");
    authority
        .open_read(&name, ObjectPolicy::ReadableFile)
        .expect("reads through directories on one mount");
}

/// KR-REQ-14.05: a name on another mount is refused before anything beneath it is reached.
///
/// A link is not the only way a path reaches content the path does not name. A directory mounted
/// over a name inside the tree holds another tree entirely, and the path that gets there crosses
/// nothing a no-follow open would see. So the mount is compared as the object is, and a name that
/// resolves through another one does not resolve.
///
/// The boundary is one every Unix host carries: `/dev` on a filesystem of its own. Where the host
/// does not have it this fails and says so, because a check that returned early would be counted
/// as one that passed.
#[cfg(unix)]
#[test]
fn a_name_that_resolves_through_another_mount_is_refused() {
    use std::os::unix::fs::MetadataExt as _;

    let top = AuthorisedDirectory::open_root(environment(), Path::new("/"))
        .and_then(AuthorisedDirectory::confined_to_one_mount)
        .unwrap_or_else(|error| {
            panic!(
                "this host would not open its root directory, so this check cannot run: {error:?}"
            )
        });
    let here = std::fs::metadata("/").expect("the root directory is described");
    let there = std::fs::metadata("/dev").unwrap_or_else(|error| {
        panic!("this host has no /dev to cross into, so this check cannot run: {error}")
    });
    assert_ne!(
        here.dev(),
        there.dev(),
        "this host puts /dev on the filesystem that holds /, so this check cannot run"
    );
    let device = RelativeName::parse("dev").expect("a valid relative name");
    assert!(
        matches!(top.subdirectory(&device), Err(Escape::CrossedMount { .. })),
        "a directory on another filesystem is refused, not opened"
    );
    let beneath = RelativeName::parse("dev/null").expect("a valid relative name");
    assert!(
        matches!(
            top.open_read(&beneath, ObjectPolicy::ReadableFile),
            Err(Escape::CrossedMount { .. })
        ),
        "a read refuses at the directory that crosses the mount, before what is under it"
    );
    assert!(
        matches!(top.probe(&beneath), Err(Escape::CrossedMount { .. })),
        "so does a question about what is under it"
    );

    // And an authority that asked for none of this reads across the same boundary as before.
    let ordinary =
        AuthorisedDirectory::open_root(environment(), Path::new("/")).expect("opens the root");
    ordinary
        .subdirectory(&device)
        .expect("an authority that is not confined resolves across a mount as it always did");
}

/// KR-REQ-14.05: a mount placed while names are being resolved never reaches the tree it covers.
///
/// This is the case the descent exists for. A mount is not a link: nothing in the path says one is
/// there, and a resolution that starts again after a check can cross one that appeared in between.
/// The descent holds each directory it checked and opens the next component in it, so a mount that
/// arrives after a directory was opened cannot redirect what is read from it, and one that is
/// there when the directory is opened is refused by the mount comparison. Either way the bytes of
/// the covering tree are never returned.
///
/// It needs a mount namespace this account may create, which some Linux distributions deny an
/// unprivileged account by default, so an ordinary run leaves it out. Run it with `--ignored` where
/// the namespace is allowed. Where the host allows none it fails and says so, because a check that
/// returned early would be counted as one that passed.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs a mount namespace this account may create (`unshare -r -m`), which some Linux distributions deny an unprivileged account by default; run it with --ignored where one is allowed"]
fn a_mount_placed_while_reads_resolve_never_reaches_the_other_tree() {
    if std::env::var_os("KR_AUTHORITY_MOUNT_RACE").is_some() {
        mount_race();
        return;
    }
    a_mount_namespace_is_given();
    let binary = std::env::current_exe().expect("the test binary");
    let status = std::process::Command::new("unshare")
        .args(["-r", "-m", "--"])
        .arg(binary)
        .args([
            "--exact",
            "--nocapture",
            "--test-threads=1",
            "--include-ignored",
        ])
        .arg("a_mount_placed_while_reads_resolve_never_reaches_the_other_tree")
        .env("KR_AUTHORITY_MOUNT_RACE", "1")
        .status()
        .expect("the test binary runs inside a mount namespace");
    assert_ne!(
        status.code(),
        Some(NOT_EXERCISED),
        "this namespace would not place a bind mount, so this check did not run"
    );
    assert!(
        status.success(),
        "the reads inside the mount namespace did not hold: {status}"
    );
}

/// Requires a mount namespace this account may create, and fails, with what the host answered,
/// where there is none.
#[cfg(target_os = "linux")]
fn a_mount_namespace_is_given() {
    let probe = std::process::Command::new("unshare")
        .args(["-r", "-m", "--", "true"])
        .output();
    let refused = match &probe {
        Ok(probe) if probe.status.success() => return,
        Ok(probe) => String::from_utf8_lossy(&probe.stderr).trim().to_owned(),
        Err(error) => error.to_string(),
    };
    panic!(
        "this host does not give this account a mount namespace, so this check cannot run here: \
         {refused}"
    );
}

/// What the half inside the namespace exits with when it could not place a mount at all.
#[cfg(target_os = "linux")]
const NOT_EXERCISED: i32 = 42;

/// The half that runs inside the mount namespace.
#[cfg(target_os = "linux")]
fn mount_race() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let root = kr_ipc::testing::PrivateTempDir::create();
    std::fs::create_dir_all(root.path().join("history")).expect("the tree's own directory");
    std::fs::write(root.path().join("history/main"), b"inside").expect("the tree's own file");
    std::fs::create_dir_all(root.path().join("elsewhere")).expect("the covering tree");
    std::fs::write(root.path().join("elsewhere/main"), b"covering").expect("its own file");
    let authority = AuthorisedDirectory::open_root(environment(), root.path())
        .and_then(AuthorisedDirectory::confined_to_one_mount)
        .expect("opens the authority, confined to one mount");
    let name = RelativeName::parse("history/main").expect("a valid relative name");

    // Both states, before anything races: the tree's own bytes when nothing covers the directory,
    // and a refusal while something does. A run that reached neither would prove nothing, so this
    // is asserted rather than hoped for.
    assert_eq!(
        read_through(&authority, &name),
        "inside",
        "the tree's own bytes when nothing covers its directory"
    );
    let onto = root.path().join("history");
    let from = root.path().join("elsewhere");
    if rustix::mount::mount_bind(&from, &onto).is_err() {
        std::process::exit(NOT_EXERCISED);
    }
    assert!(
        matches!(
            authority.open_read(&name, ObjectPolicy::ReadableFile),
            Err(Escape::CrossedMount { .. })
        ),
        "a read refuses while another tree is mounted over the directory it descends through"
    );
    rustix::mount::unmount(&onto, rustix::mount::UnmountFlags::DETACH)
        .expect("the mount comes off");
    assert_eq!(
        read_through(&authority, &name),
        "inside",
        "and the tree's own bytes again once it is off"
    );

    let stop = AtomicBool::new(false);
    let placed = AtomicUsize::new(0);

    std::thread::scope(|threads| {
        let mounter = threads.spawn(|| {
            for _ in 0..2_000 {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if rustix::mount::mount_bind(&from, &onto).is_err() {
                    break;
                }
                placed.fetch_add(1, Ordering::Relaxed);
                if rustix::mount::unmount(&onto, rustix::mount::UnmountFlags::DETACH).is_err() {
                    break;
                }
            }
        });

        let mut read = 0_usize;
        let mut refused = 0_usize;
        for _ in 0..400 {
            match authority.open_read(&name, ObjectPolicy::ReadableFile) {
                Ok(mut file) => {
                    use std::io::Read as _;
                    let mut contents = String::new();
                    file.handle_mut()
                        .read_to_string(&mut contents)
                        .expect("reads what was opened");
                    assert_eq!(
                        contents, "inside",
                        "a read returned the bytes of the tree mounted over this one"
                    );
                    read += 1;
                }
                Err(escape) => {
                    assert!(
                        matches!(
                            escape,
                            Escape::CrossedMount { .. }
                                | Escape::NotFound { .. }
                                | Escape::Unopenable { .. }
                                | Escape::Link { .. }
                                | Escape::WrongKind { .. }
                        ),
                        "the refusal names what it found: {escape:?}"
                    );
                    refused += 1;
                }
            }
        }

        stop.store(true, Ordering::Relaxed);
        mounter.join().expect("the mounter did not panic");
        let mounts = placed.load(Ordering::Relaxed);
        assert_eq!(read + refused, 400);
        assert!(
            mounts > 0,
            "the mount loop placed nothing, so the reads raced against nothing"
        );
        println!("{read} reads resolved, {refused} were refused, over {mounts} mounts");
    });
}

#[cfg(target_os = "macos")]
#[test]
fn a_macos_access_control_list_preserves_acl_level_flags() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let name = RelativeName::parse("flagged.txt").expect("a name");
    std::fs::write(root.path().join("flagged.txt"), b"flagged\n").expect("a file");

    let file = authority.open_write(&name).expect("opens write");

    // Construct an AppleAcl carrying an entry and an ACL-level flag (e.g. ACL_FLAG_DEFER_INHERIT = 1).
    // Validate that setting and re-reading preserves both the entry and the flags independently.
    let mut raw = vec![0_u8; 68];
    // Magic: 0x012cc16d
    raw[0..4].copy_from_slice(&0x012c_c16d_u32.to_ne_bytes());
    // Entry count: 1 at offset 36
    raw[36..40].copy_from_slice(&1_u32.to_ne_bytes());
    // Flags: 1 (ACL_FLAG_DEFER_INHERIT) at offset 40
    raw[40..44].copy_from_slice(&1_u32.to_ne_bytes());
    // An ACE entry (24 bytes) at offset 44..68
    raw[44..68].copy_from_slice(&[
        0x01, 0x00, 0x00, 0x00, // tag type
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // qualifier
        0x01, 0x00, 0x00, 0x00, // permissions
        0x00, 0x00, 0x00, 0x00, // flags
    ]);
    let acl = kr_transfer::AppleAcl::from_bytes(&raw).expect("valid flagged acl");
    assert_eq!(acl.entry_count(), 1);
    assert_eq!(acl.flags(), 1);
    assert!(acl.has_flags());

    file.set_access_control(&kr_transfer::AccessControl::Apple(acl.clone()))
        .expect("sets flagged acl");
    drop(file);

    let read_back = authority
        .open_read(&name, ObjectPolicy::ReadableFile)
        .expect("opens read");
    assert!(read_back.carries_access_control());
    let read_acl = read_back.access_control().expect("reads acl");
    match read_acl {
        kr_transfer::AccessControl::Apple(read_apple) => {
            assert_eq!(read_apple.flags(), 1, "ACL-level flags are preserved");
            assert_eq!(read_apple.entry_count(), 1, "ACE entries are preserved");
            assert_eq!(read_apple, acl, "exact binary ACL matches");
        }
        _ => panic!("expected Apple ACL"),
    }

    // Second: A 44-byte fixture with zero entries and a nonzero ACL flag (e.g. ACL_FLAG_DEFER_INHERIT = 1).
    // Exercises preservation of ACL-level flags on empty entry lists without discarding as absence.
    let zero_name = RelativeName::parse("zero_entries_flagged.txt").expect("a name");
    std::fs::write(
        root.path().join("zero_entries_flagged.txt"),
        b"zero_entries\n",
    )
    .expect("a file");
    let file_zero = authority.open_write(&zero_name).expect("opens write");

    let mut raw_zero = vec![0_u8; 44];
    raw_zero[0..4].copy_from_slice(&0x012c_c16d_u32.to_ne_bytes());
    raw_zero[36..40].copy_from_slice(&0_u32.to_ne_bytes());
    raw_zero[40..44].copy_from_slice(&1_u32.to_ne_bytes());
    let acl_zero =
        kr_transfer::AppleAcl::from_bytes(&raw_zero).expect("valid 44-byte zero-entry flagged acl");
    assert_eq!(acl_zero.entry_count(), 0);
    assert_eq!(acl_zero.flags(), 1);
    assert!(!acl_zero.has_entries());
    assert!(acl_zero.has_flags());

    file_zero
        .set_access_control(&kr_transfer::AccessControl::Apple(acl_zero.clone()))
        .expect("setting a zero-entry flagged acl succeeds");
    drop(file_zero);

    // What the filesystem then keeps is its own decision, and on APFS it keeps nothing: a list of
    // no entries put on an inode deletes the inode's list, so reading the file back reports the
    // absence the platform made. That is an observation about the store, not about this host's
    // reading, which the case below settles on the representation itself.
    let read_zero = authority
        .open_read(&zero_name, ObjectPolicy::ReadableFile)
        .expect("opens read");
    assert_eq!(
        read_zero.access_control().expect("reads acl"),
        kr_transfer::AccessControl::None,
        "macOS filesystem clears ACL when entry count is zero"
    );
}

/// KR-REQ-14.29: a list of no entries that carries a flag of its own is still a list.
///
/// The filesystem will not hold such a list on an inode, so a case that wrote one and read it back
/// would prove what APFS does rather than what this host decides. This asks the decoding and the
/// classification directly instead: the representation the platform hands back is read, and what
/// the host makes of it is what a replacement consults before it takes a destination's protection
/// away.
#[cfg(target_os = "macos")]
#[test]
fn a_list_of_no_entries_that_carries_a_flag_is_protection_beyond_the_mode_bits() {
    /// The list's own flag that stops its entries being inherited by what is made below it.
    const KAUTH_ACL_NO_INHERIT: u32 = 1 << 17;

    let mut raw = vec![0_u8; 44];
    raw[0..4].copy_from_slice(&0x012c_c16d_u32.to_ne_bytes());
    raw[36..40].copy_from_slice(&0_u32.to_ne_bytes());
    raw[40..44].copy_from_slice(&KAUTH_ACL_NO_INHERIT.to_ne_bytes());

    let acl = kr_transfer::AppleAcl::from_bytes(&raw).expect("a 44-byte list of no entries");
    assert_eq!(acl.entry_count(), 0, "the list has no entries");
    assert_eq!(
        acl.flags(),
        KAUTH_ACL_NO_INHERIT,
        "the list's own flag survives the decoding"
    );
    assert!(!acl.has_entries());
    assert!(acl.has_flags());
    assert_eq!(
        acl.as_bytes(),
        raw.as_slice(),
        "the representation is carried across byte for byte"
    );

    let carried = kr_transfer::AccessControl::Apple(acl);
    assert!(
        carried.has_entries(),
        "a flag with no entries is protection a replacement would take away"
    );
    assert_ne!(
        carried,
        kr_transfer::AccessControl::None,
        "a list of no entries is not the absence of a list"
    );
}

/// KR-REQ-14.29: the user and the group a file belongs to are read through its own handle.
///
/// A list says what one named user and one named group may do and leaves the rest to the file's
/// own user and group, so a replacement that carried the list and not these would publish the same
/// protection to different people.
#[cfg(unix)]
#[test]
fn a_file_says_through_its_own_handle_which_user_and_group_it_belongs_to() {
    use std::os::unix::fs::MetadataExt as _;

    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let name = RelativeName::parse("owned.txt").expect("a name");
    let path = root.path().join("owned.txt");
    std::fs::write(&path, b"content\n").expect("a file");

    let file = authority
        .open_read(&name, ObjectPolicy::ReadableFile)
        .expect("it opens");
    let owner = file.owner().expect("reads the owner");
    let metadata = std::fs::metadata(&path).expect("reads the file");
    assert_eq!(owner.user, metadata.uid(), "the user is the file's own");
    assert_eq!(owner.group, metadata.gid(), "the group is the file's own");
    drop(file);

    // Giving a file to the user and group it already belongs to is what a replacement does when
    // nothing has to change, and it has to succeed rather than refuse.
    let writable = authority.open_write(&name).expect("it opens for writing");
    writable.set_owner(&owner).expect("keeps the owner it has");
    assert_eq!(
        writable.owner().expect("reads the owner again"),
        owner,
        "the owner is unchanged"
    );

    // A host that is not the superuser cannot give a file to another user, and the refusal is what
    // makes an apply leave such a destination alone rather than publish over it.
    if owner.user != 0 {
        let stranger = kr_transfer::FileOwner {
            user: owner.user.wrapping_add(1),
            group: owner.group,
        };
        assert!(
            writable.set_owner(&stranger).is_err(),
            "a file cannot be given to a user this host is not"
        );
        assert_eq!(
            writable.owner().expect("reads the owner once more"),
            owner,
            "a refused change leaves the file where it was"
        );
    }
}

/// KR-REQ-14.29: the account a file belongs to is read through its own handle on Windows.
///
/// A list says what one named account may do and leaves the rest to the account the file itself
/// belongs to, so a replacement that carried the list and not the account would publish the same
/// protection to different people. The account is compared by identity, never by its text.
#[cfg(windows)]
#[test]
fn a_file_says_through_its_own_handle_which_account_it_belongs_to() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let name = RelativeName::parse("owned.txt").expect("a name");
    let file = authority.create_new(&name).expect("a file");
    let owner = file.owner().expect("reads the owner");

    // Two handles on one file say the same thing, which is what makes the answer the object's
    // rather than the handle's.
    let second = authority
        .open_read(&name, ObjectPolicy::ReadableFile)
        .expect("it opens again");
    assert_eq!(
        second.owner().expect("reads the owner again"),
        owner,
        "two handles on one file agree about the account it belongs to"
    );
    drop(second);

    // Giving a file to the account it already belongs to is what a replacement does when nothing
    // has to change, and it has to succeed rather than refuse.
    file.set_owner(&owner).expect("keeps the account it has");
    assert_eq!(
        file.owner().expect("reads the owner once more"),
        owner,
        "the account is unchanged"
    );

    // An account this process may not give a file to. Handing an object to another account needs
    // the restore privilege, which this service neither holds nor asks for, so the platform
    // refuses and the file stays where it was: that refusal is what makes an apply leave such a
    // destination alone rather than publish it under an account that admits different people.
    let elsewhere = kr_transfer::FileOwner::from_account(
        kr_transfer::account_named("S-1-5-18").expect("the system account resolves"),
    );
    assert_ne!(elsewhere, owner, "the two accounts are different accounts");
    assert!(
        file.set_owner(&elsewhere).is_err(),
        "a file cannot be given to an account this host may not give it to"
    );
    assert_eq!(
        file.owner().expect("reads the owner after the refusal"),
        owner,
        "a refused change leaves the file where it was"
    );
}

/// KR-REQ-14.29: a replacement carries a destination's own entries, its protection and its account
/// onto the copy that takes its place, through handles alone.
///
/// This is everything a replacement does to protection on this platform, driven here by the
/// authority's own operations: no repository, no checkout, no tool. The destination is given a
/// protected list whose two entries decide different things in a fixed order, so a carry that lost
/// the order, the kind, the rights or the account of either would be seen to have. The copy is
/// staged beside it, given that list and that account through its own handle, read back while the
/// destination is still untouched, renamed over it, and read once more off the published object.
#[cfg(windows)]
#[test]
fn a_replacement_carries_a_windows_list_and_account_through_handles() {
    /// Reading a file's content, its attributes and its list.
    const FILE_GENERIC_READ: u32 = 0x0012_0089;
    /// Removing a name, which is what a rename over a destination needs.
    const DELETE: u32 = 0x0001_0000;
    /// Writing a file's content.
    const FILE_WRITE_DATA: u32 = 0x0000_0002;
    /// An entry that allows.
    const ALLOW: u8 = 0;
    /// An entry that denies.
    const DENY: u8 = 1;

    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");

    let name = RelativeName::parse("notes.txt").expect("a name");
    let mut destination = authority.create_new(&name).expect("a destination");
    std::io::Write::write_all(destination.handle_mut(), b"what is there\n").expect("content");
    let account = destination.owner().expect("the account it belongs to");
    // A denial before an allowance, over a right the allowance grants: the platform stops at the
    // first entry that decides the access asked for, so this pair refuses a write that the same two
    // entries the other way round permit. The order is therefore part of what the replacement has
    // to carry. The allowance also keeps the rights a replacement itself needs: reading the
    // destination, and removing its name to rename over it.
    let wanted = kr_transfer::AccessControl::Windows(kr_transfer::WindowsAcl::new(
        true,
        vec![
            kr_transfer::AclEntry::new(DENY, 0, FILE_WRITE_DATA, account.account().clone()),
            kr_transfer::AclEntry::new(
                ALLOW,
                0,
                FILE_GENERIC_READ | DELETE | FILE_WRITE_DATA,
                account.account().clone(),
            ),
        ],
        Vec::new(),
    ));
    destination
        .set_access_control(&wanted)
        .expect("the destination takes a list of its own");
    drop(destination);

    // What a replacement reads, off the destination's own handle.
    let opened = authority
        .open_read(&name, ObjectPolicy::ReadableFile)
        .expect("the destination opens");
    assert!(
        opened.carries_access_control(),
        "a destination with entries of its own carries protection to be carried across"
    );
    let carried = opened.access_control().expect("its list is read");
    let owner = opened.owner().expect("its account is read");
    drop(opened);

    // The copy a replacement stages, created in the same directory and holding what replaces it.
    let staged_name = RelativeName::parse(".kr-apply-notes.txt").expect("a name");
    let mut staged = authority.create_new(&staged_name).expect("a staged copy");
    std::io::Write::write_all(staged.handle_mut(), b"what replaces it\n").expect("content");
    staged
        .set_access_control(&carried)
        .expect("the copy takes the destination's list");
    staged
        .set_owner(&owner)
        .expect("and the account the destination belongs to");
    // Read back before anything is renamed, which is where a platform that did part of what it was
    // asked is caught while the destination still holds everything it had.
    assert_eq!(
        staged.access_control().expect("the copy's list is read"),
        carried,
        "the copy carries the destination's list before the rename"
    );
    assert_eq!(
        staged.owner().expect("the copy's account is read"),
        owner,
        "and the account it belongs to"
    );
    drop(staged);

    authority
        .rename_into(&staged_name, &authority, &name, nothing_changed)
        .expect("the copy replaces the destination");

    let published = authority
        .open_read(&name, ObjectPolicy::ReadableFile)
        .expect("the published object opens");
    assert_eq!(
        published.access_control().expect("the published list"),
        carried,
        "the published object carries what the destination carried"
    );
    assert_eq!(
        published.owner().expect("the published account"),
        owner,
        "and belongs to the same account"
    );
    let published_list = published
        .access_control()
        .expect("the published list again");
    let kr_transfer::AccessControl::Windows(list) = &published_list else {
        panic!("this platform's list is a Windows list");
    };
    assert!(
        list.is_protected(),
        "a protected destination is published protected"
    );
    assert_eq!(
        list.explicit().len(),
        2,
        "both of its own entries: {list:?}"
    );
    assert_eq!(
        list.explicit()[0].kind(),
        DENY,
        "the denial is still the first thing the platform reads"
    );
    assert_eq!(list.explicit()[0].mask(), FILE_WRITE_DATA);
    assert_eq!(list.explicit()[1].kind(), ALLOW, "and the allowance second");
    assert_eq!(
        list.explicit()[1].mask(),
        FILE_GENERIC_READ | DELETE | FILE_WRITE_DATA
    );
    assert_eq!(list.explicit()[1].account(), account.account());
    assert!(
        list.inherited().is_empty(),
        "and a protected list took nothing from the directory above it: {list:?}"
    );
    drop(published);
    assert_eq!(
        std::fs::read(root.path().join("notes.txt")).expect("the published content"),
        b"what replaces it\n",
        "the content is the one the copy held"
    );
}

/// KR-REQ-14.29, KR-REQ-14.10: a copy is still staged in a directory that gives this account no
/// authority over an object's protection.
///
/// A created file asks for the rights a replacement needs before it can put a destination's list
/// and account on the copy, and those rights come from the directory the copy is created in. A
/// directory that lets this account write files and nothing else is what decides whether asking
/// for them costs the service the creation itself.
///
/// What the copy may then be given depends on the account the run is under, so the run records it
/// rather than asserting it: an account holding the privilege to take ownership is granted the
/// right to give a file away whatever the directory says, and an account without it is not.
#[cfg(windows)]
#[test]
fn a_copy_is_staged_where_the_directory_grants_no_authority_over_protection() {
    /// Everything an object can grant.
    const FILE_ALL_ACCESS: u32 = 0x001f_01ff;
    /// Reading a file's content and its attributes.
    const FILE_GENERIC_READ: u32 = 0x0012_0089;
    /// Writing a file's content and its attributes.
    const FILE_GENERIC_WRITE: u32 = 0x0012_0116;
    /// Removing a name.
    const DELETE: u32 = 0x0001_0000;
    /// An entry the objects inside a directory receive, and which the directory itself does not
    /// decide by: what this account may do to files, without what it may do to the directory.
    const INHERIT_ONLY_FOR_OBJECTS: u8 = 0x01 | 0x08;
    /// Opening a directory rather than a file.
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    /// Reading and writing a list, which the open has to ask for before a write is allowed.
    const READ_CONTROL_AND_WRITE_DAC: u32 = 0x0002_0000 | 0x0004_0000;

    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsHandle as _;

    let root = kr_ipc::testing::PrivateTempDir::create();
    let restricted = root.path().join("restricted");
    std::fs::create_dir(&restricted).expect("a directory to stage in");
    let authority =
        AuthorisedDirectory::open_root(environment(), &restricted).expect("the authority opens");
    let probe_name = RelativeName::parse("probe.txt").expect("a name");
    let account = {
        let probe = authority.create_new(&probe_name).expect("a probe file");
        let account = probe.owner().expect("this account").account().clone();
        drop(probe);
        authority.remove(&probe_name).expect("the probe goes away");
        account
    };
    // The right to write the list and nothing besides. Asking for more, the right to remove the
    // directory among it, is refused outright while the authority above holds the directory open.
    let handle = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL_AND_WRITE_DAC)
        .custom_flags(BACKUP_SEMANTICS)
        .open(&restricted)
        .expect("the directory opens with the right to write its list");
    // Protected, so nothing above it widens what it says: this account may do anything to the
    // directory, and to the files in it may read, write and remove and nothing else. Neither the
    // right to write a file's list nor the right to give one away is in that.
    kr_transfer::set_access_control(
        handle.as_handle(),
        Some(&kr_transfer::WindowsAcl::new(
            true,
            vec![
                kr_transfer::AclEntry::new(0, 0, FILE_ALL_ACCESS, account.clone()),
                kr_transfer::AclEntry::new(
                    0,
                    INHERIT_ONLY_FOR_OBJECTS,
                    FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE,
                    account,
                ),
            ],
            Vec::new(),
        )),
    )
    .expect("the directory takes the list");
    drop(handle);

    let name = RelativeName::parse("staged.txt").expect("a name");
    let mut staged = authority
        .create_new(&name)
        .expect("a copy is staged where this account may write files");
    std::io::Write::write_all(staged.handle_mut(), b"staged\n").expect("content");
    let list = staged
        .access_control()
        .expect("the copy says what it carries");
    let owner = staged.owner().expect("and which account it belongs to");
    // What such a copy can then be *given* is the question a replacement answers: where it cannot
    // put the destination's protection on the copy, the destination is left exactly as it was
    // rather than published under protection this host could not reproduce. Both attempts are
    // recorded, because which of them a directory allows is a fact of the host rather than of
    // this service.
    println!(
        "a copy staged where the directory grants no authority over protection: writing its own \
         list {}, giving it to the account it already belongs to {}",
        outcome_of(staged.set_access_control(&list)),
        outcome_of(staged.set_owner(&owner))
    );
}

/// Names what one attempt did, for an observation a run records rather than asserts.
#[cfg(windows)]
fn outcome_of(outcome: std::io::Result<()>) -> String {
    match outcome {
        Ok(()) => "succeeded".to_owned(),
        Err(error) => format!("was refused: {error}"),
    }
}

/// KR-REQ-14.29: a Windows reading keeps the entries an object carries apart from the entries it
/// inherits, and says whether the list is protected.
///
/// These are the two facts of this platform with no counterpart on the others, and they decide
/// what a replacement has to write: a copy created in the same directory receives the inherited
/// entries by itself, so only the entries of its own are carried.
#[cfg(windows)]
#[test]
fn a_windows_list_separates_what_an_object_carries_from_what_it_inherits() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");

    // A file whose own entries have been taken off reports whatever the directory above it gives,
    // and reports the list unprotected.
    let plain = RelativeName::parse("inherited.txt").expect("a name");
    let file = authority.create_new(&plain).expect("a file");
    file.clear_access_control()
        .expect("takes its own entries off");
    assert!(
        !file.carries_access_control(),
        "a list that is entirely the directory's doing is not protection the object carries"
    );
    let reading =
        kr_transfer::read_access_control(std::os::windows::io::AsHandle::as_handle(file.handle()))
            .expect("reads the whole list");
    assert!(
        reading.explicit().is_empty(),
        "the object carries nothing of its own: {reading:?}"
    );
    assert!(
        !reading.is_protected(),
        "and a list it did not write itself is not protected"
    );
    // The entries it does have are still reported. A reading that dropped them because the object
    // had none of its own would say the same thing about two objects protected differently.
    assert!(
        !reading.inherited().is_empty(),
        "what the directory above it gives is reported rather than dropped: {reading:?}"
    );
    drop(file);

    // The same file given a protected list with one entry of its own reports both.
    match give_an_access_control_list(&authority, &RelativeName::parse("own.txt").expect("a name"))
    {
        Ok(kr_transfer::AccessControl::Windows(list)) => {
            assert!(list.is_protected(), "the list this host wrote is protected");
            assert_eq!(list.explicit().len(), 1, "one entry of the object's own");
            assert!(
                list.inherited().is_empty(),
                "a protected list inherits nothing from the directory above it"
            );
            assert_eq!(
                list.explicit()[0].mask(),
                0x0012_0089,
                "the rights the entry allows came back"
            );
            assert_eq!(list.explicit()[0].kind(), 0, "the entry still allows");
        }
        other => panic!("this platform's list is a Windows list, and this read {other:?}"),
    }

    // A directory answers through its own handle too, which is what the staging area's check needs.
    // Opening one needs the flag that says "a directory is what is meant".
    use std::os::windows::fs::OpenOptionsExt as _;
    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(0x0200_0000)
        .open(root.path())
        .expect("the directory opens");
    let read =
        kr_transfer::read_access_control(std::os::windows::io::AsHandle::as_handle(&directory));
    assert!(
        read.is_ok(),
        "a directory handle answers about its own list: {read:?}"
    );
}

/// KR-REQ-14.29: an entry marked not to propagate reaches a file made in its directory and not a
/// copy staged inside a directory made there, and exactly those entries are the ones the classifier
/// refuses.
///
/// This is the platform's own answer to what an apply meets, driven by the authority's own
/// operations with no repository and no checkout. For each combination of inheritance flags that
/// carries object-inherit or container-inherit, one entry is put on a fresh directory: the owner's
/// account, a right no other entry of these objects holds, and the combination's flags. A file is
/// made directly in the directory, and so is a child directory with a file inside it, made as an
/// apply makes its staging directory and its copy: the child by the plain creation, which gives it
/// the directory's list by inheritance, and opened as an authority, and the copy created in it. The
/// case reads both files' whole lists and says whether the entry reached each. The row of each
/// combination is printed before anything is asserted, so a run that fails still records the table.
#[cfg(windows)]
#[test]
fn an_entry_marked_not_to_propagate_reaches_a_file_in_its_directory_and_not_a_copy_staged_inside_it()
 {
    /// Reading a file's content, its attributes and its list.
    const FILE_GENERIC_READ: u32 = 0x0012_0089;
    /// Writing an object's list, which a handle has to ask for before a write is allowed.
    const WRITE_DAC: u32 = 0x0004_0000;
    /// Opening a directory rather than a file.
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    /// Reading and writing extended attributes: a right that no other entry of these objects holds,
    /// and that means the same on a file as on a directory, so no mapping changes it on the way down.
    const PLANTED_MASK: u32 = 0x0000_0018;
    /// An entry that allows.
    const ALLOW: u8 = 0;

    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsHandle as _;

    /// Whether a whole list holds the entry this case planted, wherever the object got it from.
    fn holds(list: &kr_transfer::WindowsAcl, account: &kr_transfer::Sid) -> bool {
        list.explicit().iter().chain(list.inherited()).any(|entry| {
            entry.kind() == ALLOW && entry.mask() == PLANTED_MASK && entry.account() == account
        })
    }

    let root = kr_ipc::testing::PrivateTempDir::create();
    let account = {
        let authority = AuthorisedDirectory::open_root(environment(), root.path())
            .expect("the authority opens");
        let probe_name = RelativeName::parse("probe.txt").expect("a name");
        let probe = authority.create_new(&probe_name).expect("a probe file");
        let account = probe.owner().expect("this account").account().clone();
        drop(probe);
        authority.remove(&probe_name).expect("the probe goes away");
        account
    };

    // Each row: the flags, whether the directory held the entry before it was planted, whether the
    // file made in the directory has it, whether the copy staged inside a child has it.
    let mut table: Vec<(u8, bool, bool, bool)> = Vec::new();
    for flags in [
        0x01_u8, 0x02, 0x03, 0x05, 0x06, 0x07, 0x09, 0x0a, 0x0b, 0x0d, 0x0e, 0x0f,
    ] {
        let directory = root.path().join(format!("flags-{flags:02x}"));
        std::fs::create_dir(&directory).expect("a fresh directory");
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .access_mode(FILE_GENERIC_READ | WRITE_DAC)
            .custom_flags(BACKUP_SEMANTICS)
            .open(&directory)
            .expect("the directory opens with the right to write its list");
        let clean = !holds(
            &kr_transfer::read_access_control(handle.as_handle()).expect("its list is read"),
            &account,
        );
        // Not protected, so what the directory above gives still reaches it and the account keeps
        // its way into the directory beside the one entry planted.
        kr_transfer::set_access_control(
            handle.as_handle(),
            Some(&kr_transfer::WindowsAcl::new(
                false,
                vec![kr_transfer::AclEntry::new(
                    ALLOW,
                    flags,
                    PLANTED_MASK,
                    account.clone(),
                )],
                Vec::new(),
            )),
        )
        .expect("the directory takes the entry");
        drop(handle);

        let authority =
            AuthorisedDirectory::open_root(environment(), &directory).expect("the authority opens");
        let beside = authority
            .create_new(&RelativeName::parse("beside.txt").expect("a name"))
            .expect("a file made directly in the directory");
        let in_file = holds(
            &kr_transfer::read_access_control(beside.handle().as_handle())
                .expect("the file's whole list is read"),
            &account,
        );
        // The staging directory as an apply makes it: created plainly against the directory's own
        // handle, then opened as an authority, then the copy created inside it.
        let staging_name = RelativeName::parse(".kr-staging").expect("a name");
        authority
            .handle()
            .create_dir(staging_name.as_str())
            .expect("the child directory is made");
        let staging = authority
            .subdirectory(&staging_name)
            .expect("the child directory opens");
        let copy = staging
            .create_new(&RelativeName::parse("copy.txt").expect("a name"))
            .expect("the copy is made inside the child directory");
        let in_copy = holds(
            &kr_transfer::read_access_control(copy.handle().as_handle())
                .expect("the copy's whole list is read"),
            &account,
        );
        println!(
            "flags {flags:#04x}: the file made in the directory has the entry: {in_file}; the \
             copy staged inside a directory made there has it: {in_copy}"
        );
        table.push((flags, clean, in_file, in_copy));
    }

    for (flags, clean, _, _) in &table {
        assert!(
            *clean,
            "flags {flags:#04x}: the directory held no entry with the planted right before it was planted"
        );
    }
    for (flags, _, in_file, in_copy) in &table {
        let lost = *in_file && !*in_copy;
        let refused = !kr_transfer::non_propagating_entries(&[*flags]).is_empty();
        assert_eq!(
            lost, refused,
            "flags {flags:#04x}: an entry that reaches the file and not the copy is the entry the \
             classifier refuses"
        );
    }
    let row = |flags: u8| {
        table
            .iter()
            .find(|row| row.0 == flags)
            .map(|row| (row.2, row.3))
            .expect("the combination ran")
    };
    assert_eq!(
        row(0x05),
        (true, false),
        "an entry for the objects in a directory that is marked not to propagate reaches the file \
         and not the copy"
    );
    assert_eq!(
        row(0x01),
        (true, true),
        "an entry for the objects in a directory that propagates reaches both"
    );
}

/// A tree goes through the handle that was checked, whatever names it holds, and nothing it links
/// to goes with it.
///
/// The names include ones a relative name refuses, because a tree on this platform can hold them
/// and a removal that could not take them away would leave the tree behind. A link is removed as
/// a link, so the directory and the file it names outside the tree are left exactly as they were.
#[cfg(unix)]
#[test]
fn a_tree_goes_through_the_handle_that_was_checked_and_nothing_it_links_to_goes() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = kr_ipc::testing::PrivateTempDir::create();
    let outside = kr_ipc::testing::PrivateTempDir::create();
    std::fs::create_dir(outside.path().join("kept")).expect("a directory outside");
    std::fs::write(outside.path().join("kept/notes.txt"), b"outside\n").expect("a file outside");
    let tree = root.path().join("tree");
    std::fs::create_dir_all(tree.join("src/deep/deeper")).expect("the tree");
    std::fs::write(tree.join("src/deep/deeper/leaf.rs"), b"leaf\n").expect("a file");
    std::fs::write(tree.join("aux.c"), b"a device stem\n").expect("a name Windows reserves");
    std::fs::write(tree.join("why?"), b"a character Windows refuses\n").expect("another");
    std::fs::write(tree.join("pack"), b"read-only\n").expect("a file");
    std::fs::set_permissions(tree.join("pack"), std::fs::Permissions::from_mode(0o444))
        .expect("made read-only, as Git makes its objects");
    std::os::unix::fs::symlink(outside.path().join("kept"), tree.join("src/to-a-directory"))
        .expect("a link to a directory outside");
    std::os::unix::fs::symlink(
        outside.path().join("kept/notes.txt"),
        tree.join("to-a-file"),
    )
    .expect("a link to a file outside");
    fifo(&tree.join("src/pipe")).expect("a named pipe, which is never opened");

    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let name = RelativeName::parse("tree").expect("a name");
    let opened = authority.subdirectory(&name).expect("the tree opens");
    authority
        .remove_tree(&name, opened)
        .expect("the whole tree goes");

    assert!(
        std::fs::symlink_metadata(&tree)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
        "nothing is left at the tree's name"
    );
    assert_eq!(
        std::fs::read(outside.path().join("kept/notes.txt")).expect("the file outside is there"),
        b"outside\n",
        "a link is removed as a link, and what it names is not reached"
    );
}

/// KR-REQ-14.05: a removal goes only through the object that was checked, refuses a replacement
/// rather than emptying it, and a removal that stops says where and keeps what it removed.
///
/// KR-ACC-030, the part about a directory replaced under a removal: a different directory at the
/// name before the removal starts is refused and left whole, and a different directory that a
/// racing swap puts at the name is left whole in each of forty rounds, whichever moment the swap
/// lands in. Not shown here: that the swap landed before the end of a removal in any round; a
/// partial apply, for a removal that stops part way is no apply.
///
/// Three moments. Before it starts, a different directory at the name means nothing is removed at
/// all. Part way, an entry it cannot take away stops it, and it reports the entry and how many
/// went before it rather than putting anything back. And at the end the name has to hold the
/// directory it emptied: a replacement is left whole, and a removal that answers Ok has left
/// nothing of the directory it emptied.
#[cfg(unix)]
#[test]
fn remove_tree_refuses_a_replacement_and_reports_partial() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let name = RelativeName::parse("tree").expect("a name");

    // Before it starts: the name holds another directory.
    std::fs::create_dir_all(root.path().join("tree/inside")).expect("the tree");
    std::fs::write(root.path().join("tree/inside/file"), b"checked\n").expect("its file");
    let opened = authority.subdirectory(&name).expect("the tree opens");
    std::fs::rename(root.path().join("tree"), root.path().join("moved")).expect("moved aside");
    std::fs::create_dir(root.path().join("tree")).expect("somebody else's directory");
    std::fs::write(root.path().join("tree/theirs"), b"theirs\n").expect("their file");
    let refusal = authority
        .remove_tree(&name, opened)
        .expect_err("a different directory at the name is not what was checked");
    assert!(
        matches!(refusal, Escape::IdentityChanged { .. }),
        "the refusal says the name holds something else: {refusal}"
    );
    assert!(
        root.path().join("tree/theirs").is_file(),
        "the replacement is untouched"
    );
    assert!(
        root.path().join("moved/inside/file").is_file(),
        "and so is the directory that was checked, because nothing was removed"
    );
    std::fs::remove_dir_all(root.path().join("tree")).expect("clears the replacement");
    std::fs::rename(root.path().join("moved"), root.path().join("tree")).expect("puts it back");

    // Part way, twice, each counted against what is gone. A process that ignores modes cannot be
    // stopped part way by one, so it fails here and says so rather than passing either.
    assert!(
        std::fs::metadata(root.path()).is_ok_and(|metadata| metadata.uid() != 0),
        "this process removes entries whatever a directory's mode says, so a removal that stops \
         part way cannot be arranged here; run it as an account that holds no such privilege"
    );
    // Progress that is certain: everything inside goes, and the tree's own name cannot,
    // because the directory that holds it lets nothing be removed from it.
    let holder = root.path().join("holder");
    std::fs::create_dir_all(holder.join("partial/sub")).expect("a tree");
    for index in 0..4 {
        std::fs::write(holder.join(format!("partial/free-{index}")), b"free\n").expect("a file");
    }
    std::fs::write(holder.join("partial/sub/inner"), b"inner\n").expect("a file");
    let held = AuthorisedDirectory::open_root(environment(), &holder).expect("the holder opens");
    let partial = RelativeName::parse("partial").expect("a name");
    let opened = held.subdirectory(&partial).expect("the tree opens");
    std::fs::set_permissions(&holder, std::fs::Permissions::from_mode(0o500))
        .expect("nothing can be removed from the holder");
    let outcome = held.remove_tree(&partial, opened);
    std::fs::set_permissions(&holder, std::fs::Permissions::from_mode(0o700))
        .expect("the holder is writable again");
    let refusal = outcome.expect_err("a name that cannot be removed stops the removal");
    let Escape::RemovalStopped {
        stopped_at,
        removed,
        ..
    } = &refusal
    else {
        panic!("the refusal is a stopped removal: {refusal}");
    };
    assert_eq!(stopped_at, "partial", "it stops at the tree's own name");
    assert_eq!(
        *removed, 6,
        "four files, the directory inside and its file went before it stopped"
    );
    assert!(
        std::fs::read_dir(holder.join("partial"))
            .expect("the tree is still there")
            .next()
            .is_none(),
        "and nothing it removed came back"
    );

    // A stop deep inside, counted whatever order the directory lists its entries in.
    std::fs::create_dir_all(root.path().join("deep/locked")).expect("a directory");
    std::fs::write(root.path().join("deep/locked/stuck"), b"stuck\n").expect("its file");
    std::fs::create_dir(root.path().join("deep/dir")).expect("a directory");
    std::fs::write(root.path().join("deep/dir/file"), b"file\n").expect("its file");
    for index in 0..8 {
        std::fs::write(root.path().join(format!("deep/free-{index}")), b"free\n").expect("a file");
    }
    std::fs::set_permissions(
        root.path().join("deep/locked"),
        std::fs::Permissions::from_mode(0o500),
    )
    .expect("its entries cannot be removed");
    let deep = RelativeName::parse("deep").expect("a name");
    let opened = authority.subdirectory(&deep).expect("the tree opens");
    let outcome = authority.remove_tree(&deep, opened);
    std::fs::set_permissions(
        root.path().join("deep/locked"),
        std::fs::Permissions::from_mode(0o700),
    )
    .expect("the directory is writable again");
    let refusal = outcome.expect_err("an entry that cannot be removed stops the removal");
    let Escape::RemovalStopped {
        stopped_at,
        removed,
        reason,
        ..
    } = &refusal
    else {
        panic!("the refusal is a stopped removal: {refusal}");
    };
    assert_eq!(
        stopped_at, "deep/locked/stuck",
        "it names the entry it stopped at"
    );
    assert!(
        matches!(**reason, Escape::Unopenable { .. }),
        "and why: {reason}"
    );
    assert!(
        root.path().join("deep/locked/stuck").is_file(),
        "that entry is still there"
    );
    let mut gone = (0..8)
        .filter(|index| !root.path().join(format!("deep/free-{index}")).exists())
        .count();
    gone += usize::from(!root.path().join("deep/dir/file").exists());
    gone += usize::from(!root.path().join("deep/dir").exists());
    assert_eq!(
        *removed,
        u64::try_from(gone).expect("a count"),
        "what it says it removed is every entry that is gone, and none of it came back"
    );
    assert!(
        root.path().join("deep").is_dir(),
        "the tree's own name stays"
    );

    // At the end: the directory it emptied is moved away and a replacement holding something is
    // put at its name. The replacement is built elsewhere and renamed in whole, so whenever the
    // name is looked at it holds either the checked directory or a directory with something in
    // it. Whichever moment the swap lands in, the replacement is never emptied, and Ok is never
    // the answer while the directory the removal emptied is still there under the name it was
    // moved to, not even when the platform answers the removal of the name as done while the
    // rename is taking the directory elsewhere, as Apple's filesystem can. The test below makes
    // the swap at each of those moments in turn.
    //
    // Forty rounds. A round whose removal finished before its swap answers Ok and shows nothing of
    // a swap that lands during a removal; the printed outcomes say how the rounds went.
    let mut outcomes = std::collections::BTreeMap::<&str, usize>::new();
    for round in 0..40 {
        let tree = root.path().join("tree");
        let _ = std::fs::remove_dir_all(&tree);
        std::fs::create_dir_all(tree.join("a/b")).expect("the tree");
        for index in 0..64 {
            std::fs::write(tree.join(format!("a/b/{index}")), b"staged\n").expect("a file");
        }
        let theirs = root.path().join(format!("theirs-{round}"));
        std::fs::create_dir(&theirs).expect("their directory");
        std::fs::write(theirs.join("keep"), b"theirs\n").expect("their file");
        let opened = authority.subdirectory(&name).expect("the tree opens");
        let moved = root.path().join(format!("moved-{round}"));
        let outcome = std::thread::scope(|threads| {
            let swapper = threads.spawn(|| {
                std::thread::sleep(std::time::Duration::from_micros(50 * (round % 8)));
                // Either rename can find nothing to move: the removal may have finished first.
                let _ = std::fs::rename(&tree, &moved);
                std::fs::rename(&theirs, &tree).expect("their directory takes the name");
            });
            let outcome = authority.remove_tree(&name, opened);
            swapper.join().expect("the swap did not panic");
            outcome
        });
        assert_eq!(
            std::fs::read(tree.join("keep")).expect("their file is at the name"),
            b"theirs\n",
            "round {round}: a replacement at the name is never emptied ({outcome:?})"
        );
        let label = match &outcome {
            Ok(()) => "removed before the swap",
            Err(Escape::IdentityChanged { .. }) => "refused before anything was removed",
            Err(Escape::RemovalStopped { .. }) => "stopped at the name",
            Err(other) => panic!("round {round}: an unexpected refusal: {other}"),
        };
        if outcome.is_ok() {
            assert!(
                !moved.exists(),
                "round {round}: a completed removal left nothing behind"
            );
        }
        *outcomes.entry(label).or_default() += 1;
    }
    println!("{outcomes:?}");
}

/// The removal cases of [`a_removal_answers_ok_only_once_the_directory_it_emptied_is_gone`], run
/// on the filesystem `root` is on.
#[cfg(unix)]
fn removal_answers_ok_only_once_the_directory_it_emptied_is_gone_on(root: &std::path::Path) {
    use kr_transfer::authority::testing::{RemovalStep, at_removal_step};

    let authority =
        AuthorisedDirectory::open_root(environment(), root).expect("the authority opens");
    let name = RelativeName::parse("tree").expect("a name");
    let tree = root.join("tree");
    let moved = root.join("moved");
    let theirs = root.join("theirs");
    let cases = [
        ("undisturbed", None, true),
        ("after the emptying", Some(RemovalStep::Emptied), true),
        (
            "after the check, a replacement holding a file",
            Some(RemovalStep::Checked),
            true,
        ),
        ("after the name is gone", Some(RemovalStep::Removed), true),
        (
            "after the check, an empty replacement",
            Some(RemovalStep::Checked),
            false,
        ),
    ];
    for (case, step, holding) in cases {
        for leftover in [&tree, &moved, &theirs] {
            let _ = std::fs::remove_dir_all(leftover);
        }
        std::fs::create_dir_all(tree.join("a/b")).expect("the tree");
        std::fs::write(tree.join("a/b/staged"), b"staged\n").expect("its file");
        std::fs::create_dir(&theirs).expect("their directory");
        if holding {
            std::fs::write(theirs.join("keep"), b"theirs\n").expect("their file");
        }
        let opened = authority.subdirectory(&name).expect("the tree opens");
        let hook = {
            let (tree, moved, theirs) = (tree.clone(), moved.clone(), theirs.clone());
            at_removal_step(move |reached, directory| {
                if Some(reached) == step && directory == "tree" {
                    // Once the name is gone there is nothing at it to move.
                    let _ = std::fs::rename(&tree, &moved);
                    std::fs::rename(&theirs, &tree).expect("their directory takes the name");
                }
            })
        };
        let outcome = authority.remove_tree(&name, opened);
        drop(hook);
        if outcome.is_ok() {
            assert!(
                !moved.exists(),
                "{case}: a removal that answers Ok has left nothing of the directory it emptied"
            );
        }
        match step {
            None => {
                assert_eq!(outcome, Ok(()), "{case}: the whole tree goes");
                assert!(!tree.exists(), "{case}: nothing is left at the tree's name");
            }
            Some(RemovalStep::Removed) => {
                assert_eq!(outcome, Ok(()), "{case}: the whole tree went first");
            }
            Some(_) => {
                let Err(Escape::RemovalStopped {
                    stopped_at, reason, ..
                }) = &outcome
                else {
                    panic!("{case}: the removal says it stopped: {outcome:?}");
                };
                assert_eq!(stopped_at, "tree", "{case}: at the tree's own name");
                assert!(
                    std::fs::read_dir(&moved).is_ok_and(|mut left| left.next().is_none()),
                    "{case}: the directory it emptied is left where it was moved, and empty"
                );
                if holding {
                    assert!(
                        !matches!(**reason, Escape::NotFound { .. }),
                        "{case}: the name held a directory: {reason}"
                    );
                } else {
                    assert!(
                        matches!(**reason, Escape::IdentityChanged { .. }),
                        "{case}: the refusal says the directory it emptied is still there: {reason}"
                    );
                }
            }
        }
        if holding && step.is_some() {
            assert_eq!(
                std::fs::read(tree.join("keep")).expect("their file is at the name"),
                b"theirs\n",
                "{case}: a replacement holding something is never emptied"
            );
        }
    }
}

/// KR-REQ-14.05: a removal answers Ok only once the directory it emptied is gone.
///
/// The swap the test above races is made here at each step at the end of the removal, through the
/// removal's own seam: the directory it emptied is moved away and somebody else's directory is put
/// at its name. After the emptying, the name's check finds the replacement and nothing more goes.
/// Between that check and the removal of the name, a replacement holding something is not an
/// empty directory and is not removed, while an empty one goes in its place, as the method's
/// documentation says a directory put there in that moment does; either way the directory the
/// removal emptied is still there under the name it was moved to, and the removal says so rather
/// than answering Ok. After the name is gone there is nothing left to move, and the removal answers
/// Ok with nothing of the tree left.
#[cfg(unix)]
#[test]
fn a_removal_answers_ok_only_once_the_directory_it_emptied_is_gone() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    removal_answers_ok_only_once_the_directory_it_emptied_is_gone_on(root.path());
}

/// KR-REQ-14.05: the same cases on the other filesystems whose removed directory lists nothing,
/// where what the directory lists is the whole answer: HFS+ and FAT, each on a disk image the
/// platform's tool creates and attaches. A filesystem that went on listing a removed directory, as
/// exFAT does, would refuse the undisturbed removal here. Where the tool will not create or attach
/// an image this fails and says so.
#[cfg(target_os = "macos")]
#[test]
fn a_removal_is_decided_by_the_listing_on_hfs_and_fat_volumes() {
    for (filesystem, size) in [("HFS+", "8m"), ("MS-DOS", "4m")] {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let image = root.path().join("volume.dmg");
        let volume = root.path().join("volume");
        std::fs::create_dir(&volume).expect("a mount point");
        if let Err(why) = make_image(&image, size, filesystem, "decided") {
            panic!("{why}");
        }
        let attached = std::process::Command::new("/usr/bin/hdiutil")
            .args([
                "attach",
                "-nobrowse",
                "-noverify",
                "-noautoopen",
                "-quiet",
                "-mountpoint",
            ])
            .arg(&volume)
            .arg(&image)
            .status();
        assert!(
            attached.is_ok_and(|status| status.success()),
            "this host would not attach a {filesystem} image, so this check cannot run here"
        );
        let attached = Attached {
            image: image.clone(),
            mount_point: volume.clone(),
            detached: false,
        };
        // The cases below can only show that the listing decides if the volume is of a type the
        // removal decides by its listing, so the type is read from the mounted volume.
        let volume_type = rustix::fs::statfs(&volume).expect("the volume's type is read");
        let name: Vec<u8> = volume_type
            .f_fstypename
            .iter()
            .take_while(|character| **character != 0)
            .map(|character| character.cast_unsigned())
            .collect();
        assert!(
            matches!(name.as_slice(), b"hfs" | b"msdos"),
            "a {filesystem} image is mounted as {}",
            String::from_utf8_lossy(&name)
        );
        removal_answers_ok_only_once_the_directory_it_emptied_is_gone_on(&volume);
        if let Err(report) = attached.detach() {
            panic!("{report}");
        }
    }
}

/// A removal goes no deeper than its bound, and stops before removing anything beneath it.
#[cfg(unix)]
#[test]
fn a_removal_deeper_than_its_bound_stops_at_the_bound() {
    use kr_transfer::authority::MAX_REMOVAL_DEPTH;

    let root = kr_ipc::testing::PrivateTempDir::create();
    let mut deepest = root.path().join("tree");
    for _ in 0..MAX_REMOVAL_DEPTH {
        deepest.push("d");
    }
    std::fs::create_dir_all(&deepest).expect("a deep tree");
    std::fs::write(deepest.join("bottom"), b"deep\n").expect("a file at the bottom");
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let name = RelativeName::parse("tree").expect("a name");
    let opened = authority.subdirectory(&name).expect("the tree opens");
    let refusal = authority
        .remove_tree(&name, opened)
        .expect_err("a tree deeper than the bound stops the removal");
    let Escape::RemovalStopped {
        stopped_at,
        removed,
        reason,
        ..
    } = &refusal
    else {
        panic!("the refusal is a stopped removal: {refusal}");
    };
    assert!(
        matches!(**reason, Escape::TooLong { .. }),
        "the reason is the depth: {reason}"
    );
    assert_eq!(
        stopped_at.split('/').count(),
        MAX_REMOVAL_DEPTH + 1,
        "it stops at the first directory past the bound: {stopped_at}"
    );
    assert_eq!(*removed, 0, "nothing on the way down was removed before it");
    assert!(
        deepest.join("bottom").is_file(),
        "and nothing beneath it was reached"
    );
}

/// An exclusive directory is one only this account can change: its owner is this account, its
/// mode admits nobody else, and on Apple platforms nothing beside the mode says otherwise.
#[cfg(unix)]
#[test]
fn an_exclusive_directory_admits_nobody_its_mode_does_not() {
    use kr_transfer::Privacy;
    use std::os::unix::fs::PermissionsExt as _;

    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    for (name, mode, admitted) in [
        ("shut", 0o700, true),
        ("grouped", 0o750, false),
        ("open", 0o755, false),
    ] {
        std::fs::create_dir(root.path().join(name)).expect("a directory");
        std::fs::set_permissions(
            root.path().join(name),
            std::fs::Permissions::from_mode(mode),
        )
        .expect("its mode");
        let held = authority
            .subdirectory(&RelativeName::parse(name).expect("a name"))
            .expect("it opens");
        assert_eq!(
            held.check_privacy(Privacy::Exclusive).is_ok(),
            admitted,
            "{name} is mode {mode:o}"
        );
    }

    // A list beside the mode, put there by the platform's own tool: `chmod` on Apple platforms,
    // and `setfacl` from the access-control package on Linux. A host without the tool fails here
    // and says so, rather than passing with only the mode half checked.
    std::fs::create_dir(root.path().join("listed")).expect("a directory");
    std::fs::set_permissions(
        root.path().join("listed"),
        std::fs::Permissions::from_mode(0o700),
    )
    .expect("an owner-only mode");
    let who = std::env::var("USER").unwrap_or_else(|_| "root".to_owned());
    let (tool, given) = if cfg!(target_os = "macos") {
        (
            "/bin/chmod",
            std::process::Command::new("/bin/chmod")
                .arg("+a")
                .arg(format!("{who} allow list"))
                .arg(root.path().join("listed"))
                .output(),
        )
    } else {
        (
            "setfacl",
            std::process::Command::new("setfacl")
                .arg("-m")
                .arg(format!("u:{who}:rx"))
                .arg(root.path().join("listed"))
                .output(),
        )
    };
    let given = given.unwrap_or_else(|error| {
        panic!("{tool} could not be run, so the list half of this check cannot run here: {error}")
    });
    assert!(
        given.status.success(),
        "{tool} would not put a list on the directory, so the list half of this check cannot run \
         here: {}",
        String::from_utf8_lossy(&given.stderr)
    );
    let held = authority
        .subdirectory(&RelativeName::parse("listed").expect("a name"))
        .expect("it opens");
    assert!(
        held.check_privacy(Privacy::Exclusive).is_err(),
        "a directory carrying a list is not one only its mode decides"
    );
}

/// KR-REQ-14.05: a recursive removal stops before a directory mounted into the tree, and the tree
/// mounted there is not reached.
///
/// It needs a mount namespace this account may create, which some Linux distributions deny an
/// unprivileged account by default, so an ordinary run leaves it out. Run it with `--ignored` where
/// the namespace is allowed. Where the host allows none it fails and says so, because a check that
/// returned early would be counted as one that passed.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs a mount namespace this account may create (`unshare -r -m`), which some Linux distributions deny an unprivileged account by default; run it with --ignored where one is allowed"]
fn a_removal_stops_before_a_directory_mounted_into_the_tree() {
    if std::env::var_os("KR_AUTHORITY_REMOVAL_MOUNT").is_some() {
        removal_mount();
        return;
    }
    a_mount_namespace_is_given();
    let binary = std::env::current_exe().expect("the test binary");
    let status = std::process::Command::new("unshare")
        .args(["-r", "-m", "--"])
        .arg(binary)
        .args([
            "--exact",
            "--nocapture",
            "--test-threads=1",
            "--include-ignored",
        ])
        .arg("a_removal_stops_before_a_directory_mounted_into_the_tree")
        .env("KR_AUTHORITY_REMOVAL_MOUNT", "1")
        .status()
        .expect("the test binary runs inside a mount namespace");
    assert_ne!(
        status.code(),
        Some(NOT_EXERCISED),
        "this namespace would not place a bind mount, so this check did not run"
    );
    assert!(
        status.success(),
        "the removal inside the mount namespace did not hold: {status}"
    );
}

/// The half that runs inside the mount namespace.
#[cfg(target_os = "linux")]
fn removal_mount() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    std::fs::create_dir_all(root.path().join("tree/graft")).expect("the tree");
    std::fs::write(root.path().join("tree/staged"), b"staged\n").expect("the tree's file");
    std::fs::create_dir(root.path().join("elsewhere")).expect("another tree");
    std::fs::write(root.path().join("elsewhere/kept"), b"elsewhere\n").expect("its file");
    if rustix::mount::mount_bind(
        root.path().join("elsewhere"),
        root.path().join("tree/graft"),
    )
    .is_err()
    {
        std::process::exit(NOT_EXERCISED);
    }
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let name = RelativeName::parse("tree").expect("a name");
    let opened = authority.subdirectory(&name).expect("the tree opens");
    let refusal = authority
        .remove_tree(&name, opened)
        .expect_err("a directory mounted into the tree stops the removal");
    let Escape::RemovalStopped {
        stopped_at, reason, ..
    } = &refusal
    else {
        panic!("the refusal is a stopped removal: {refusal}");
    };
    assert_eq!(
        stopped_at, "tree/graft",
        "it stops at the directory mounted there"
    );
    assert!(
        matches!(**reason, Escape::CrossedMount { .. }),
        "because it is on another mount: {reason}"
    );
    assert_eq!(
        std::fs::read(root.path().join("elsewhere/kept")).expect("the other tree's file"),
        b"elsewhere\n",
        "nothing in the mounted tree was reached"
    );
    rustix::mount::unmount(
        root.path().join("tree/graft"),
        rustix::mount::UnmountFlags::DETACH,
    )
    .expect("the mount comes off");
}

/// How long [`a_removal_does_not_wait_on_a_mount_that_never_answers`] waits for the removal before
/// it calls it blocked. It only ends a removal that is stuck: a removal that is not stuck answers
/// at once, and the case does not wait for this.
#[cfg(target_os = "linux")]
const HUNG_REMOVAL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

/// KR-REQ-14.05: a recursive removal does not wait on a mount that never answers. It stops at the
/// mount as at any other, and names it, without a single request reaching the mounted filesystem:
/// a look at the root of a mount whose server has gone does not return.
///
/// The mount is a user-space filesystem that is attached and never served, which this account can
/// place with the helper its distribution installs. A host without `/dev/fuse` or the helper
/// leaves the case out and says why, unless `KR_REQUIRE_FUSE` is set, which a run that has to
/// show the case ran sets.
#[cfg(target_os = "linux")]
#[test]
fn a_removal_does_not_wait_on_a_mount_that_never_answers() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let mount_point = root.path().join("tree/branch/mount");
    std::fs::create_dir_all(&mount_point).expect("the tree");
    std::fs::write(root.path().join("tree/staged"), b"staged\n").expect("the tree's file");
    let Some(hung) = HungMount::attach_where_possible(&mount_point) else {
        return;
    };
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let name = RelativeName::parse("tree").expect("a name");
    let opened = authority.subdirectory(&name).expect("the tree opens");

    // On another thread, so that a removal that waits on the mount is a failure of this case and
    // not a case that never ends.
    let (sender, receiver) = std::sync::mpsc::channel();
    let removal = std::thread::spawn(move || {
        let _ = sender.send(authority.remove_tree(&name, opened));
    });
    let outcome = receiver.recv_timeout(HUNG_REMOVAL_DEADLINE);
    // Letting the mount go ends a call that is still waiting on it, so the thread can be joined
    // whatever the outcome was.
    drop(hung);
    removal.join().expect("the removal's thread ends");
    let refusal = outcome
        .expect("the removal waits on a mount that never answers")
        .expect_err("a mount in the tree stops the removal");
    let Escape::RemovalStopped {
        stopped_at, reason, ..
    } = &refusal
    else {
        panic!("the refusal is a stopped removal: {refusal}");
    };
    assert_eq!(
        stopped_at, "tree/branch/mount",
        "it stops at the directory mounted there"
    );
    assert!(
        matches!(**reason, Escape::CrossedMount { .. }),
        "because it is on another mount: {reason}"
    );
}

/// KR-REQ-14.05: a mount put on a directory the removal has already emptied is not waited on
/// either, whether the directory is beneath the tree or is the tree the removal was asked to take.
/// The removal asks the name of such a directory whether it still holds the directory before it
/// takes the name away, and that look must not go into a mount that never answers.
///
/// The mount is attached at the one moment that decides it: after the directory is emptied and
/// before its name is looked at, where the removal's own test seam stands. The host leaves the
/// case out as the case above does.
#[cfg(target_os = "linux")]
#[test]
fn a_removal_does_not_wait_on_a_mount_put_on_a_directory_it_has_emptied() {
    use std::sync::{Arc, Mutex};

    use kr_transfer::authority::testing::{RemovalStep, at_removal_step};

    /// Where the mount is: not yet placed, placed, or no longer to be placed because the case has
    /// given up waiting. One state under one lock, so that a mount placed after the case gave up
    /// is never left holding a removal that nothing will free.
    enum Mount {
        Waiting,
        Placed { _held: HungMount },
        Cancelled,
    }

    for mounted in ["tree/branch/inner", "tree"] {
        let root = kr_ipc::testing::PrivateTempDir::create();
        std::fs::create_dir_all(root.path().join("tree/branch/inner")).expect("the tree");
        std::fs::create_dir(root.path().join("probe")).expect("a place to try a mount");
        if HungMount::attach_where_possible(&root.path().join("probe")).is_none() {
            return;
        }
        let authority = AuthorisedDirectory::open_root(environment(), root.path())
            .expect("the authority opens");
        let name = RelativeName::parse("tree").expect("a name");
        let opened = authority.subdirectory(&name).expect("the tree opens");

        let mount = Arc::new(Mutex::new(Mount::Waiting));
        let (sender, receiver) = std::sync::mpsc::channel();
        let removal = {
            let (mount, at) = (Arc::clone(&mount), root.path().join(mounted));
            std::thread::spawn(move || {
                // The hook belongs to the thread that removes, and the mount is placed by it.
                let _hook = at_removal_step(move |reached, directory| {
                    if reached == RemovalStep::Emptied && directory == mounted {
                        let mut state = mount.lock().expect("the mount's holder");
                        if matches!(*state, Mount::Waiting) {
                            *state = Mount::Placed {
                                _held: HungMount::attach(&at).expect("the mount is placed"),
                            };
                        }
                    }
                });
                let _ = sender.send(authority.remove_tree(&name, opened));
            })
        };
        let outcome = receiver.recv_timeout(HUNG_REMOVAL_DEADLINE);
        // Letting the mount go ends a call that is still waiting on it, so the thread can be
        // joined whatever the outcome was, and a mount that has not been placed yet is not placed.
        *mount.lock().expect("the mount's holder") = Mount::Cancelled;
        removal.join().expect("the removal's thread ends");
        let refusal = outcome
            .unwrap_or_else(|_| {
                panic!("{mounted}: the removal waits on a mount that never answers")
            })
            .expect_err("a mount on the directory stops the removal");
        let Escape::RemovalStopped {
            stopped_at, reason, ..
        } = &refusal
        else {
            panic!("{mounted}: the refusal is a stopped removal: {refusal}");
        };
        assert_eq!(
            stopped_at, mounted,
            "it stops at the directory the mount is on"
        );
        assert!(
            matches!(**reason, Escape::IdentityChanged { .. }),
            "{mounted}: because its name no longer holds the directory that was emptied: {reason}"
        );
    }
}

/// KR-REQ-14.05: a mount put on the name of the tree a removal is asked to take, after the caller
/// opened the tree and before the removal starts, is not waited on. The removal's first look at the
/// name, which asks whether it still holds the directory the caller opened, must not go into a
/// mount that never answers: it is refused as a replacement of the tree, and nothing is removed.
/// The control is the same removal with nothing mounted, which takes the tree away.
///
/// The mount is attached where no seam of the removal's own is needed: before the call. A host
/// without `/dev/fuse` or the helper leaves the case out as the cases above do.
#[cfg(target_os = "linux")]
#[test]
fn a_removal_does_not_wait_on_a_mount_put_on_the_name_it_was_asked_to_take() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    std::fs::create_dir_all(root.path().join("tree/branch")).expect("the tree");
    std::fs::write(root.path().join("tree/branch/staged"), b"staged\n").expect("a file");
    std::fs::create_dir_all(root.path().join("control/branch")).expect("the control tree");
    std::fs::create_dir(root.path().join("probe")).expect("a place to try a mount");
    if HungMount::attach_where_possible(&root.path().join("probe")).is_none() {
        return;
    }
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let control = RelativeName::parse("control").expect("a name");
    let opened = authority.subdirectory(&control).expect("the control opens");
    authority
        .remove_tree(&control, opened)
        .expect("a tree with nothing mounted on it is removed");
    assert!(
        !root.path().join("control").exists(),
        "the control tree is gone"
    );

    let name = RelativeName::parse("tree").expect("a name");
    let opened = authority.subdirectory(&name).expect("the tree opens");
    // After the caller has opened the tree, as a mount put on it by somebody else would be.
    let hung = HungMount::attach(&root.path().join("tree")).expect("the mount is placed");

    // On another thread, so that a removal that waits on the mount is a failure of this case and
    // not a case that never ends.
    let (sender, receiver) = std::sync::mpsc::channel();
    let removal = std::thread::spawn(move || {
        let _ = sender.send(authority.remove_tree(&name, opened));
    });
    let outcome = receiver.recv_timeout(HUNG_REMOVAL_DEADLINE);
    // Letting the mount go ends a call that is still waiting on it, so the thread can be joined
    // whatever the outcome was.
    drop(hung);
    removal.join().expect("the removal's thread ends");
    let refusal = outcome
        .expect("the removal waits on a mount that never answers")
        .expect_err("a mount on the tree's name stops the removal");
    assert!(
        matches!(refusal, Escape::IdentityChanged { .. }),
        "because its name no longer holds the directory that was opened: {refusal}"
    );
    assert_eq!(
        std::fs::read(root.path().join("tree/branch/staged")).expect("the file is still there"),
        b"staged\n",
        "nothing was removed"
    );
}

/// KR-REQ-14.05: the same on macOS, where this account can attach a disk image inside the tree.
///
/// A mount this account places itself is the graft a removal has to refuse: the image's volume is
/// another filesystem at a name inside the tree, and nothing in the path says so. Where the
/// platform's disk image tool will not create or attach one this fails and says so, because a
/// check that returned early would be counted as one that passed.
#[cfg(target_os = "macos")]
#[test]
fn a_removal_stops_before_a_disk_image_attached_inside_the_tree() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let graft = root.path().join("tree/graft");
    std::fs::create_dir_all(&graft).expect("the tree");
    std::fs::write(root.path().join("tree/staged"), b"staged\n").expect("the tree's file");
    let image = root.path().join("elsewhere.dmg");
    if let Err(why) = make_image(&image, "1m", "HFS+", "elsewhere") {
        panic!("{why}");
    }
    let attached = std::process::Command::new("/usr/bin/hdiutil")
        .args([
            "attach",
            "-nobrowse",
            "-noverify",
            "-noautoopen",
            "-quiet",
            "-mountpoint",
        ])
        .arg(&graft)
        .arg(&image)
        .status();
    assert!(
        attached.is_ok_and(|status| status.success()),
        "this host would not attach a disk image inside the tree, so this check cannot run here"
    );
    let attached = Attached {
        image: image.clone(),
        mount_point: graft.clone(),
        detached: false,
    };
    std::fs::write(graft.join("kept"), b"elsewhere\n").expect("a file on the image");

    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let name = RelativeName::parse("tree").expect("a name");
    let opened = authority.subdirectory(&name).expect("the tree opens");
    let refusal = authority
        .remove_tree(&name, opened)
        .expect_err("a volume attached inside the tree stops the removal");
    let Escape::RemovalStopped {
        stopped_at, reason, ..
    } = &refusal
    else {
        panic!("the refusal is a stopped removal: {refusal}");
    };
    assert_eq!(
        stopped_at, "tree/graft",
        "it stops at the directory the volume is on"
    );
    assert!(
        matches!(**reason, Escape::CrossedMount { .. }),
        "because it is another filesystem: {reason}"
    );
    assert_eq!(
        std::fs::read(graft.join("kept")).expect("the volume's file"),
        b"elsewhere\n",
        "nothing on the attached volume was reached"
    );
    if let Err(report) = attached.detach() {
        panic!("{report}");
    }
}

/// KR-REQ-14.05: on a filesystem that goes on listing a removed directory's own entries, as the
/// exFAT driver on macOS does, a removal answers Ok once the tree is gone and still refuses when
/// the directory it emptied is left under another name.
///
/// Such a filesystem cannot say through the directory's handle that the directory went, so the
/// removal asks whether the path the handle reports holds it now. Where the platform's disk image
/// tool will not create or attach an exFAT image this fails and says so.
#[cfg(target_os = "macos")]
#[test]
fn a_removal_on_a_filesystem_that_lists_a_removed_directory_answers_by_where_it_is() {
    use kr_transfer::authority::testing::{RemovalStep, at_removal_step};

    let root = kr_ipc::testing::PrivateTempDir::create();
    let image = root.path().join("exfat.dmg");
    let volume = root.path().join("volume");
    std::fs::create_dir(&volume).expect("a mount point");
    if let Err(why) = make_image(&image, "4m", "ExFAT", "exfat") {
        panic!("{why}");
    }
    let attached = std::process::Command::new("/usr/bin/hdiutil")
        .args([
            "attach",
            "-nobrowse",
            "-noverify",
            "-noautoopen",
            "-quiet",
            "-mountpoint",
        ])
        .arg(&volume)
        .arg(&image)
        .status();
    assert!(
        attached.is_ok_and(|status| status.success()),
        "this host would not attach an exFAT image, so this check cannot run here"
    );
    let attached = Attached {
        image: image.clone(),
        mount_point: volume.clone(),
        detached: false,
    };

    let authority =
        AuthorisedDirectory::open_root(environment(), &volume).expect("the volume opens");
    let name = RelativeName::parse("tree").expect("a name");
    let tree = volume.join("tree");
    let moved = volume.join("moved");
    let theirs = volume.join("theirs");

    // Undisturbed, every directory goes and the removal says so.
    std::fs::create_dir_all(tree.join("a/b")).expect("the tree");
    std::fs::write(tree.join("a/b/staged"), b"staged\n").expect("its file");
    let opened = authority.subdirectory(&name).expect("the tree opens");
    assert_eq!(
        authority.remove_tree(&name, opened),
        Ok(()),
        "the whole tree goes"
    );
    assert!(!tree.exists(), "nothing is left at the tree's name");

    // Three swaps. The directory it emptied is moved away between the check and the removal of its
    // name and an empty directory put there goes in its place, alone and then with the moved
    // directory moved again while its path is being read; and the swap comes after the name is
    // gone, when there is nothing left at the name to move.
    let moved_again = volume.join("moved-again");
    for (case, step, again) in [
        (
            "after the check, an empty replacement",
            RemovalStep::Checked,
            false,
        ),
        (
            "after the check, and moved again while its path is read",
            RemovalStep::Checked,
            true,
        ),
        ("after the name is gone", RemovalStep::Removed, false),
    ] {
        for leftover in [&tree, &moved, &moved_again, &theirs] {
            let _ = std::fs::remove_dir_all(leftover);
        }
        std::fs::create_dir_all(tree.join("a/b")).expect("the tree");
        std::fs::write(tree.join("a/b/staged"), b"staged\n").expect("its file");
        std::fs::create_dir(&theirs).expect("their directory");
        let opened = authority.subdirectory(&name).expect("the tree opens");
        let hook = {
            let (tree, moved, moved_again, theirs) = (
                tree.clone(),
                moved.clone(),
                moved_again.clone(),
                theirs.clone(),
            );
            at_removal_step(move |reached, directory| {
                if reached == step && directory == "tree" {
                    // Once the name is gone there is nothing at it to move.
                    let _ = std::fs::rename(&tree, &moved);
                    std::fs::rename(&theirs, &tree).expect("their directory takes the name");
                } else if again && reached == RemovalStep::Located && directory == "tree" {
                    std::fs::rename(&moved, &moved_again).expect("the directory is moved again");
                }
            })
        };
        let outcome = authority.remove_tree(&name, opened);
        drop(hook);
        if step == RemovalStep::Removed {
            assert_eq!(outcome, Ok(()), "{case}: the whole tree went first");
            assert!(
                tree.is_dir() && !moved.exists(),
                "{case}: their directory is at the name, and nothing of the tree is left"
            );
            continue;
        }
        let Err(Escape::RemovalStopped {
            stopped_at, reason, ..
        }) = &outcome
        else {
            panic!("{case}: the removal says it stopped: {outcome:?}");
        };
        assert_eq!(stopped_at, "tree", "{case}: at the tree's own name");
        assert!(
            matches!(**reason, Escape::IdentityChanged { .. }),
            "{case}: because the directory it emptied is still there: {reason}"
        );
        let survivor = if again { &moved_again } else { &moved };
        assert!(
            survivor.is_dir(),
            "{case}: the directory it emptied is where it was left"
        );
    }
    if let Err(report) = attached.detach() {
        panic!("{report}");
    }
}

/// How long a creation waits after each refusal the disk image tool gives for a moment, before it
/// asks again: one entry for each new attempt, so a creation is made at most one more time than
/// there are entries.
///
/// The pauses double up to sixteen seconds, which is about a minute and a quarter in all. What
/// holds a new image for a moment is the system's own scan of a file it has not seen, which a busy
/// machine takes longer over. A load makes the attempts slower and so the whole longer, never
/// shorter, and a first attempt that succeeds waits for nothing.
#[cfg(target_os = "macos")]
const CREATION_PAUSES: [std::time::Duration; 7] = {
    use std::time::Duration;
    [
        Duration::from_secs(2),
        Duration::from_secs(4),
        Duration::from_secs(8),
        Duration::from_secs(16),
        Duration::from_secs(16),
        Duration::from_secs(16),
        Duration::from_secs(16),
    ]
};

/// Creates the disk image `image` of `size` with `filesystem` in it, where a tool whose refusal
/// may pass (see [`may_pass_at_create`]) is asked again and one that cannot make the image fails.
///
/// # Errors
///
/// Returns why the image was not made: what `hdiutil` said, how many times it was asked, and, for
/// a refusal that left an attachment it will not release, what still serves the image.
#[cfg(target_os = "macos")]
fn make_image(
    image: &std::path::Path,
    size: &str,
    filesystem: &str,
    volume_name: &str,
) -> Result<(), String> {
    make_image_with(
        std::path::Path::new("/usr/bin/hdiutil"),
        &CREATION_PAUSES,
        image,
        [size, filesystem, volume_name],
    )
}

/// What `hdiutil` says when it cannot get the access it needs for a moment: a resource it wants
/// exclusively is held (`EBUSY`), or a lock on the image is (`EAGAIN`). Anything else it says,
/// such as a missing directory or a full disk, is not that.
#[cfg(target_os = "macos")]
fn is_transient(said: &str) -> bool {
    said.contains("Resource busy") || said.contains("Resource temporarily unavailable")
}

/// What `hdiutil create` says that may pass: a refusal of [`is_transient`], or that the image it
/// formatted showed no file system to mount, which the tool has said for one image and not for the
/// next one of the same kind, made a moment later by the same call.
#[cfg(target_os = "macos")]
fn may_pass_at_create(said: &str) -> bool {
    is_transient(said) || said.contains("no mountable file systems")
}

/// How a program ended and what it wrote.
#[cfg(target_os = "macos")]
struct Ran {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

/// Runs `tool` with `arguments` and returns how it ended and what it wrote.
///
/// What it writes goes to two files of this process's own, not to pipes. A disk image tool starts
/// a helper to serve an image and the helper inherits what the tool had open, so a pipe the helper
/// holds keeps a read of it from ending for as long as the image stays attached, which is the case
/// a refused creation leaves behind. A file is read after the program has ended, whatever still
/// holds it.
///
/// # Errors
///
/// Returns why the program could not be run or its output could not be read.
#[cfg(target_os = "macos")]
fn run_tool<A: AsRef<std::ffi::OsStr>>(
    tool: &std::path::Path,
    arguments: impl IntoIterator<Item = A>,
) -> Result<Ran, String> {
    use std::io::{Read as _, Seek as _};

    let reading =
        |error: std::io::Error| format!("what {} wrote could not be read: {error}", tool.display());
    let mut stdout = tempfile::tempfile().map_err(reading)?;
    let mut stderr = tempfile::tempfile().map_err(reading)?;
    let status = std::process::Command::new(tool)
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .stdout(stdout.try_clone().map_err(reading)?)
        .stderr(stderr.try_clone().map_err(reading)?)
        .status()
        .map_err(|error| format!("{} could not be run: {error}", tool.display()))?;
    let read = |file: &mut std::fs::File| -> Result<String, String> {
        let mut bytes = Vec::new();
        file.rewind()
            .and_then(|()| file.read_to_end(&mut bytes))
            .map_err(reading)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    Ok(Ran {
        status,
        stdout: read(&mut stdout)?,
        stderr: read(&mut stderr)?,
    })
}

/// Why one attempt to make an image did not.
#[cfg(target_os = "macos")]
enum Refusal {
    /// The tool refused in a way that may pass, such as for want of access for a moment. Asked again.
    Transient(String),
    /// Anything else. The creation fails.
    Fatal(String),
}

/// [`make_image`] with the tool and the pauses between its attempts given.
///
/// The tool formats an image by attaching it, and can end with a refusal after the image exists
/// and is attached. A new attempt over that finds the file in its way, and the attachment's helper
/// goes on holding whatever volume the image file is on, so each refusal that is asked again
/// first lets go of what the tool left. That release is asked again as well when the tool refuses
/// it for a moment: the helper that serves a new image is the very thing that refused.
#[cfg(target_os = "macos")]
fn make_image_with(
    tool: &std::path::Path,
    pauses: &[std::time::Duration],
    image: &std::path::Path,
    details: [&str; 3],
) -> Result<(), String> {
    let attempts = pauses.len() + 1;
    let mut left_something = false;
    for attempt in 1..=attempts {
        let why = match attempt_once(tool, image, details, &mut left_something) {
            Ok(()) => return Ok(()),
            Err(Refusal::Transient(said)) if attempt < attempts => {
                let pause = pauses[attempt - 1];
                eprintln!(
                    "hdiutil refused for a moment, on attempt {attempt} of {attempts} to make {} ({said}); asking again in {pause:?}",
                    image.display()
                );
                std::thread::sleep(pause);
                continue;
            }
            Err(Refusal::Transient(said) | Refusal::Fatal(said)) => said,
        };
        // Nothing is left attached for the next run of the machine to find, whatever ended this.
        let released = if left_something {
            match release_refused_image(tool, image) {
                Ok(()) => "; what the refusal left was released".to_owned(),
                Err(Release::Retry(said) | Release::Failed(said)) => {
                    format!("; releasing what the refusal left said: {said}")
                }
            }
        } else {
            String::new()
        };
        return Err(format!(
            "this host's disk image tool would not create a {} image after {attempt} of {attempts} attempts (it said {why}){released}, so this check cannot run here",
            details[1]
        ));
    }
    unreachable!("the last attempt returns")
}

/// One attempt: first lets go of what an earlier refusal left, then asks the tool to make the image.
#[cfg(target_os = "macos")]
fn attempt_once(
    tool: &std::path::Path,
    image: &std::path::Path,
    [size, filesystem, volume_name]: [&str; 3],
    left_something: &mut bool,
) -> Result<(), Refusal> {
    if *left_something {
        release_refused_image(tool, image).map_err(|release| match release {
            Release::Retry(said) => Refusal::Transient(said),
            Release::Failed(said) => Refusal::Fatal(said),
        })?;
        *left_something = false;
    }
    // The image holds what keeps the system's indexer from reading it once it is attached, and
    // the directory it is made from is a place of its own: the image's directory is the caller's.
    let source = tempfile::tempdir().map_err(|error| {
        Refusal::Fatal(format!("the image's contents could not be made: {error}"))
    })?;
    let contents = kr_ipc::testing::volumes::never_indexed_contents(source.path(), "contents");
    let ran = run_tool(
        tool,
        [
            "create",
            "-size",
            size,
            "-fs",
            filesystem,
            "-volname",
            volume_name,
            "-format",
            "UDRW",
            "-srcfolder",
        ]
        .map(std::ffi::OsStr::new)
        .into_iter()
        .chain([contents.as_os_str(), image.as_os_str()]),
    )
    .map_err(Refusal::Fatal)?;
    if ran.status.success() {
        return Ok(());
    }
    *left_something = true;
    let said = format!("{}: {}", ran.status, ran.stderr.trim());
    Err(if may_pass_at_create(&ran.stderr) {
        Refusal::Transient(said)
    } else {
        Refusal::Fatal(said)
    })
}

/// Why what a refused creation left could not be let go of.
#[cfg(target_os = "macos")]
enum Release {
    /// The tool refused for a moment, or could not say what is attached. Asked again.
    Retry(String),
    /// It cannot be let go of.
    Failed(String),
}

/// Lets go of what a creation that was refused left: every attachment of `image` the tool lists,
/// and the file. The file is removed only once the tool lists no attachment of the image.
///
/// # Errors
///
/// Returns why an attachment did not come off, as [`detach_image`] does, or why the tool could not
/// say what is attached.
#[cfg(target_os = "macos")]
fn release_refused_image(tool: &std::path::Path, image: &std::path::Path) -> Result<(), Release> {
    let names = [
        image.to_path_buf(),
        std::fs::canonicalize(image).unwrap_or_else(|_| image.to_path_buf()),
    ];
    let attached = || -> Result<Vec<String>, Release> {
        let listing = run_tool(tool, ["info"]).map_err(Release::Failed)?;
        if !listing.status.success() {
            return Err(Release::Retry(format!(
                "hdiutil info ended with {}: {}",
                listing.status,
                listing.stderr.trim()
            )));
        }
        Ok(devices_in(&listing.stdout, &names))
    };
    for device in attached()? {
        eprintln!(
            "the refused creation left {} attached at {device}; detaching it",
            image.display()
        );
        let detached = run_tool(tool, ["detach", "-force", &device]).map_err(Release::Failed)?;
        if !detached.status.success() {
            let said = format!(
                "the disk image {} a refused creation left attached did not detach from {device} (hdiutil ended with {}: {}); {}",
                image.display(),
                detached.status,
                detached.stderr.trim(),
                serving(image)
            );
            return Err(if is_transient(&detached.stderr) {
                Release::Retry(said)
            } else {
                Release::Failed(said)
            });
        }
    }
    // Nothing is made again over an attachment that is still there.
    let remaining = attached()?;
    if !remaining.is_empty() {
        return Err(Release::Retry(format!(
            "the disk image {} is still attached at {} after it was detached; {}",
            image.display(),
            remaining.join(", "),
            serving(image)
        )));
    }
    match std::fs::remove_file(image) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Release::Failed(format!(
            "the half-made disk image {} could not be removed: {error}",
            image.display()
        ))),
    }
}

/// The whole device (`/dev/diskN`) of each attachment an `hdiutil info` listing shows of an image
/// that goes by one of `names`, in the order the listing gives them.
///
/// The listing gives an image's path as it was attached and, beside it, the path resolved, and the
/// temporary directory is reached through a link, so either may be the one a caller holds.
#[cfg(target_os = "macos")]
fn devices_in(listing: &str, names: &[std::path::PathBuf]) -> Vec<String> {
    let mut ours = false;
    let mut taken = false;
    let mut devices = Vec::new();
    for line in listing.lines() {
        if line.starts_with("====") {
            ours = false;
            taken = false;
        } else if let Some((key, value)) = line.split_once(':')
            && matches!(key.trim(), "image-path" | "image-alias")
        {
            ours |= names
                .iter()
                .any(|name| name == std::path::Path::new(value.trim()));
        } else if ours && !taken && line.starts_with("/dev/disk") {
            let device = line.split_whitespace().next().unwrap_or_default();
            let number = device.trim_start_matches("/dev/disk");
            if !number.is_empty() && number.chars().all(|digit| digit.is_ascii_digit()) {
                devices.push(device.to_owned());
                taken = true;
            }
        }
    }
    devices
}

/// A disk image a test attached at a mount point, which the test detaches with [`Self::detach`]
/// before it ends.
///
/// Dropped without that, as when the test fails first, it still detaches the image, and a detach
/// that fails then is reported rather than passed over: an image left attached keeps its helper
/// serving it, and that helper holds the volume the image lives on.
#[cfg(target_os = "macos")]
struct Attached {
    image: std::path::PathBuf,
    mount_point: std::path::PathBuf,
    detached: bool,
}

#[cfg(target_os = "macos")]
impl Attached {
    /// Detaches the image.
    ///
    /// # Errors
    ///
    /// Returns what [`detach_image`] reports when the image does not come off.
    fn detach(mut self) -> Result<(), String> {
        self.detached = true;
        detach_image(&self.image, &self.mount_point)
    }
}

#[cfg(target_os = "macos")]
impl Drop for Attached {
    fn drop(&mut self) {
        if self.detached {
            return;
        }
        if let Err(report) = detach_image(&self.image, &self.mount_point) {
            // A second panic while the first unwinds would abort the whole test binary, so a test
            // that has already failed says it here instead.
            if std::thread::panicking() {
                eprintln!("{report}");
            } else {
                panic!("{report}");
            }
        }
    }
}

/// Detaches the disk image `image` from `mount_point`.
///
/// # Errors
///
/// Returns why it did not come off: what `hdiutil` said, the image and the mount point, and every
/// process `hdiutil info` still shows serving the image.
#[cfg(target_os = "macos")]
fn detach_image(image: &std::path::Path, mount_point: &std::path::Path) -> Result<(), String> {
    kr_ipc::testing::volumes::detach_attached(mount_point).map_err(|said| {
        format!(
            "the disk image {} did not detach from {} ({said}); {}",
            image.display(),
            mount_point.display(),
            serving(image)
        )
    })
}

/// Says which processes `hdiutil info` shows serving `image`, by number and name.
#[cfg(target_os = "macos")]
fn serving(image: &std::path::Path) -> String {
    // The listing names an image by the path it was attached by and, beside it, by the path
    // resolved: the temporary directory is reached through a link, and either may be the one the
    // caller holds.
    let names = [
        image.to_path_buf(),
        std::fs::canonicalize(image).unwrap_or_else(|_| image.to_path_buf()),
    ];
    match std::process::Command::new("/usr/bin/hdiutil")
        .arg("info")
        .output()
    {
        Ok(output) if output.status.success() => described(&serving_in(
            &String::from_utf8_lossy(&output.stdout),
            &names,
        )),
        Ok(output) => format!("hdiutil info ended with {}", output.status),
        Err(error) => format!("hdiutil info could not be run: {error}"),
    }
}

/// The process of each attachment an `hdiutil info` listing shows of an image that goes by one of
/// `names`, by number, in the order the listing gives them.
#[cfg(target_os = "macos")]
fn serving_in(listing: &str, names: &[std::path::PathBuf]) -> Vec<String> {
    let mut ours = false;
    let mut processes = Vec::new();
    for line in listing.lines() {
        if line.starts_with("====") {
            ours = false;
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "image-path" | "image-alias" => {
                ours |= names
                    .iter()
                    .any(|name| name == std::path::Path::new(value.trim()));
            }
            "process ID" if ours => processes.push(value.trim().to_owned()),
            _ => {}
        }
    }
    processes
}

/// Says which processes serve an image, each by number and by the name `ps` gives it.
#[cfg(target_os = "macos")]
fn described(processes: &[String]) -> String {
    if processes.is_empty() {
        return "hdiutil info shows no process serving it".to_owned();
    }
    let named: Vec<String> = processes
        .iter()
        .map(|pid| {
            let name = std::process::Command::new("/bin/ps")
                .args(["-o", "comm=", "-p", pid])
                .output()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                .unwrap_or_default();
            format!("{pid} ({name})")
        })
        .collect();
    format!(
        "hdiutil info shows it still served by process {}",
        named.join(", ")
    )
}

/// A report names the processes `hdiutil info` shows serving the image it is about, every
/// attachment of it and nothing another image has, each by number and by the name `ps` gives it.
#[cfg(target_os = "macos")]
#[test]
fn the_processes_serving_an_image_are_named_from_hdiutil_info() {
    let own = std::process::id().to_string();
    let listing = format!(
        "framework       : 683.160.3\n\
         ================================================\n\
         image-path      : /private/tmp/another.dmg\n\
         image-alias     : /private/tmp/another.dmg\n\
         process ID      : 101\n\
         /dev/disk4s1\tGUID\t/private/tmp/another\n\
         ================================================\n\
         image-path      : /private/tmp/served.dmg\n\
         image-alias     : /private/tmp/served.dmg\n\
         process ID      : {own}\n\
         /dev/disk5s1\tGUID\t/private/tmp/first\n\
         ================================================\n\
         image-path      : /tmp/served.dmg\n\
         image-alias     : /private/tmp/served.dmg\n\
         process ID      : 303\n\
         /dev/disk6s1\tGUID\t/private/tmp/second\n"
    );
    let named = |name: &str| vec![std::path::PathBuf::from(name)];
    assert_eq!(
        serving_in(&listing, &named("/private/tmp/served.dmg")),
        [own.clone(), "303".to_owned()],
        "both attachments of the image, whichever path each was attached by, and not the other image's"
    );
    assert_eq!(
        serving_in(&listing, &named("/tmp/served.dmg")),
        ["303"],
        "the path an attachment was made by finds that one"
    );
    assert!(serving_in(&listing, &named("/private/tmp/absent.dmg")).is_empty());
    let this_test = std::env::current_exe().expect("this test's own executable");
    let name = this_test
        .file_name()
        .expect("a name")
        .to_string_lossy()
        .into_owned();
    let said = described(std::slice::from_ref(&own));
    assert!(
        said.contains(&format!("{own} (")) && said.contains(&name),
        "the process is named by number and by name: {said}"
    );
    assert_eq!(described(&[]), "hdiutil info shows no process serving it");
}

/// A detach that fails is reported, naming the image and the mount point, rather than passed over
/// without a word. The detach here is of a mount point with nothing attached, which fails as any
/// failed detach does.
#[cfg(target_os = "macos")]
#[test]
fn a_disk_image_that_does_not_detach_is_reported_by_name() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let nothing = root.path().join("nothing-attached");
    std::fs::create_dir(&nothing).expect("a mount point");
    let image = root.path().join("never-attached.dmg");
    let report = detach_image(&image, &nothing)
        .expect_err("a mount point with nothing attached does not detach");
    assert!(
        report.contains(&image.display().to_string())
            && report.contains(&nothing.display().to_string()),
        "the report names the image and the mount point: {report}"
    );
    assert!(
        report.contains("hdiutil info shows"),
        "and says what hdiutil info shows serving the image: {report}"
    );
}

/// The same failure, met by a guard the test did not detach, fails the test with the report.
#[cfg(target_os = "macos")]
#[test]
#[should_panic(expected = "did not detach")]
fn a_guard_dropped_before_its_image_detaches_fails_with_the_report() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let nothing = root.path().join("nothing-attached");
    std::fs::create_dir(&nothing).expect("a mount point");
    drop(Attached {
        image: root.path().join("never-attached.dmg"),
        mount_point: nothing,
        detached: false,
    });
}

/// What a stand-in for `hdiutil` does.
///
/// Its `create` refuses `create_refusals` times with `create_said`, each time leaving the image
/// file made and, if `attached`, attached at `/dev/disk77` as the real tool's formatting step can,
/// and after that makes the image, but refuses over a file that is already there, as the real tool
/// does. Its `detach` refuses `detach_refusals` times with `detach_said` before it releases the
/// attachment; with `stays_attached` it says it did and does not. Its `info` fails when
/// `info_fails`. A `create` that `holds_output` leaves a process behind that holds what the tool
/// wrote to, until the file `release` is made or the stand-in's directory is gone, as a helper that
/// serves an attached image can.
#[cfg(target_os = "macos")]
struct Behaviour {
    create_refusals: u32,
    create_said: &'static str,
    attached: bool,
    detach_refusals: u32,
    detach_said: &'static str,
    stays_attached: bool,
    info_fails: bool,
    holds_output: bool,
}

#[cfg(target_os = "macos")]
impl Default for Behaviour {
    fn default() -> Self {
        Self {
            create_refusals: 0,
            create_said: "Resource busy",
            attached: false,
            detach_refusals: 0,
            detach_said: "couldn't eject - Resource busy",
            stays_attached: false,
            info_fails: false,
            holds_output: false,
        }
    }
}

/// A program standing in for `hdiutil` in a directory of its own, which keeps a `log` of the calls
/// it takes, one to a line.
#[cfg(target_os = "macos")]
struct StandIn {
    directory: std::path::PathBuf,
    tool: std::path::PathBuf,
}

#[cfg(target_os = "macos")]
impl StandIn {
    fn new(root: &Path, behaviour: &Behaviour) -> Self {
        let directory = std::fs::canonicalize(root).expect("the directory resolves");
        let tool = directory.join("hdiutil");
        let Behaviour {
            create_refusals,
            create_said,
            attached,
            detach_refusals,
            detach_said,
            stays_attached,
            info_fails,
            holds_output,
        } = behaviour;
        let leave = if *attached {
            r#"echo "$image" > "$d/attached""#
        } else {
            ":"
        };
        let hold = if *holds_output {
            r#"( while [ -d "$d" ] && [ ! -e "$d/release" ]; do sleep 0.1; done ) &"#
        } else {
            ":"
        };
        let release = if *stays_attached {
            ":"
        } else {
            r#"rm -f "$d/attached""#
        };
        let info = if *info_fails {
            r#"echo "hdiutil: info failed - Resource busy" >&2; exit 16"#
        } else {
            r#"if [ -e "$d/attached" ]; then
    printf '====\nimage-path      : %s\nimage-alias     : %s\nprocess ID      : 4242\n/dev/disk77\tGUID_partition_scheme\t\n/dev/disk77s1\tApple_HFS\t/Volumes/elsewhere\n' "$(cat "$d/attached")" "$(cat "$d/attached")"
  fi"#
        };
        kr_ipc::testing::place_script(
            &tool,
            format!(
                r#"#!/bin/sh
d=$(dirname "$0")
case "$1" in
create)
  for image; do :; done
  echo create >> "$d/log"
  if [ "$(grep -c '^create' "$d/log")" -le {create_refusals} ]; then
    : > "$image"
    {leave}
    {hold}
    echo "hdiutil: create failed - {create_said}" >&2
    exit 1
  fi
  if [ -e "$image" ]; then echo "hdiutil: create failed - File exists" >&2; exit 1; fi
  : > "$image"
  echo "created: $image";;
info)
  {info};;
detach)
  echo "$*" >> "$d/log"
  if [ "$(grep -c '^detach' "$d/log")" -le {detach_refusals} ]; then
    echo "hdiutil: {detach_said}" >&2
    exit 16
  fi
  {release};;
esac
"#
            ),
        );
        Self { directory, tool }
    }

    /// What the stand-in was asked, in order, one call to a line.
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.directory.join("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// Pauses that are no pause, for as many new attempts as there are entries.
#[cfg(target_os = "macos")]
const NO_PAUSE: std::time::Duration = std::time::Duration::ZERO;

/// A creation the tool refuses once for a moment, leaving the image made and attached, is made
/// again after the attachment is released and the half-made file is removed.
#[cfg(target_os = "macos")]
#[test]
fn a_creation_refused_for_a_moment_is_made_again_once_what_it_left_is_released() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let stand_in = StandIn::new(
        root.path(),
        &Behaviour {
            create_refusals: 1,
            attached: true,
            ..Behaviour::default()
        },
    );
    let image = stand_in.directory.join("elsewhere.dmg");
    make_image_with(
        &stand_in.tool,
        &[NO_PAUSE; 3],
        &image,
        ["1m", "HFS+", "elsewhere"],
    )
    .expect("the second attempt makes the image");
    assert_eq!(
        stand_in.calls(),
        ["create", "detach -force /dev/disk77", "create"],
        "the refusal's attachment is released before the second attempt"
    );
    assert!(image.exists(), "the image is there");
    assert!(
        !stand_in.directory.join("attached").exists(),
        "and nothing is left attached"
    );
}

/// The release of what a refusal left is asked again when the tool refuses it for a moment, which
/// the helper that serves a new image does for as long as it holds the image: the creation is not
/// made again over an attachment that is still there.
#[cfg(target_os = "macos")]
#[test]
fn a_detach_refused_for_a_moment_is_asked_again_before_the_creation_is() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let stand_in = StandIn::new(
        root.path(),
        &Behaviour {
            create_refusals: 1,
            attached: true,
            detach_refusals: 2,
            ..Behaviour::default()
        },
    );
    let image = stand_in.directory.join("elsewhere.dmg");
    make_image_with(
        &stand_in.tool,
        &[NO_PAUSE; 5],
        &image,
        ["1m", "HFS+", "elsewhere"],
    )
    .expect("the image is made once the attachment came off");
    assert_eq!(
        stand_in.calls(),
        [
            "create",
            "detach -force /dev/disk77",
            "detach -force /dev/disk77",
            "detach -force /dev/disk77",
            "create"
        ],
        "the detach is asked until it is taken and the creation only after"
    );
}

/// A creation the tool refuses every time fails once its bound is spent, saying what the tool said
/// and how many times it was asked.
#[cfg(target_os = "macos")]
#[test]
fn a_creation_refused_every_time_fails_after_its_bound() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let stand_in = StandIn::new(
        root.path(),
        &Behaviour {
            create_refusals: u32::MAX,
            create_said: "Resource temporarily unavailable",
            ..Behaviour::default()
        },
    );
    let image = stand_in.directory.join("elsewhere.dmg");
    let why = make_image_with(
        &stand_in.tool,
        &[NO_PAUSE; 2],
        &image,
        ["1m", "HFS+", "elsewhere"],
    )
    .expect_err("a tool that never makes the image fails");
    assert!(
        why.contains("3 of 3 attempts") && why.contains("Resource temporarily unavailable"),
        "it says how often it asked and what the tool said: {why}"
    );
    assert_eq!(
        stand_in.calls(),
        ["create"; 3],
        "the tool was asked as often as the bound allows and no more"
    );
}

/// What the tool printed when it refused to make an image that holds no file system to mount.
#[cfg(target_os = "macos")]
const NO_MOUNTABLE: &str = "no mountable file systems";

/// A creation the tool refuses once with `no mountable file systems` is made again after what the
/// refusal left is released: the image of the second attempt is made.
#[cfg(target_os = "macos")]
#[test]
fn a_creation_with_no_mountable_file_system_once_is_made_again() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let stand_in = StandIn::new(
        root.path(),
        &Behaviour {
            create_refusals: 1,
            create_said: NO_MOUNTABLE,
            attached: true,
            ..Behaviour::default()
        },
    );
    let image = stand_in.directory.join("elsewhere.dmg");
    make_image_with(
        &stand_in.tool,
        &[NO_PAUSE; 3],
        &image,
        ["1m", "MS-DOS", "elsewhere"],
    )
    .expect("the second attempt makes the image");
    assert_eq!(
        stand_in.calls(),
        ["create", "detach -force /dev/disk77", "create"],
        "what the refusal left is released before the second attempt"
    );
    assert!(image.exists(), "the image is there");
    assert!(
        !stand_in.directory.join("attached").exists(),
        "and nothing is left attached"
    );
}

/// A creation the tool refuses every time with `no mountable file systems` fails once its bound is
/// spent, with the words it fails with for any refusal and the count of the attempts it made.
#[cfg(target_os = "macos")]
#[test]
fn a_creation_with_no_mountable_file_system_every_time_fails_after_its_bound() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let stand_in = StandIn::new(
        root.path(),
        &Behaviour {
            create_refusals: u32::MAX,
            create_said: NO_MOUNTABLE,
            ..Behaviour::default()
        },
    );
    let image = stand_in.directory.join("elsewhere.dmg");
    let why = make_image_with(
        &stand_in.tool,
        &[NO_PAUSE; 7],
        &image,
        ["1m", "MS-DOS", "elsewhere"],
    )
    .expect_err("a tool that never makes the image fails");
    assert_eq!(
        why,
        "this host's disk image tool would not create a MS-DOS image after 8 of 8 attempts (it said exit status: 1: hdiutil: create failed - no mountable file systems); what the refusal left was released, so this check cannot run here"
    );
    assert_eq!(
        stand_in.calls(),
        ["create"; 8],
        "the tool was asked as often as the bound allows and no more"
    );
    assert!(!image.exists(), "and the half-made image is gone");
}

/// A refusal that is not a moment's one is not asked again.
#[cfg(target_os = "macos")]
#[test]
fn a_creation_refused_for_any_other_reason_is_asked_once() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let stand_in = StandIn::new(
        root.path(),
        &Behaviour {
            create_refusals: u32::MAX,
            create_said: "No space left on device",
            ..Behaviour::default()
        },
    );
    let image = stand_in.directory.join("elsewhere.dmg");
    let why = make_image_with(
        &stand_in.tool,
        &[NO_PAUSE; 3],
        &image,
        ["1m", "HFS+", "elsewhere"],
    )
    .expect_err("a full disk is not a moment's refusal");
    assert!(
        why.contains("1 of 4 attempts") && why.contains("No space left on device"),
        "it fails at once and says what the tool said: {why}"
    );
    assert_eq!(stand_in.calls(), ["create"], "the tool was asked once");
}

/// A creation that ends for good, by its bound or by a refusal that is not a moment's, does not
/// leave what the refusal made attached: it is released first, and the failure says so.
#[cfg(target_os = "macos")]
#[test]
fn a_creation_that_fails_releases_what_the_last_refusal_left() {
    for (said, bound, attempts) in [
        ("Resource busy", 1, "2 of 2 attempts"),
        ("Operation not permitted", 3, "1 of 4 attempts"),
    ] {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let stand_in = StandIn::new(
            root.path(),
            &Behaviour {
                create_refusals: u32::MAX,
                create_said: said,
                attached: true,
                ..Behaviour::default()
            },
        );
        let image = stand_in.directory.join("elsewhere.dmg");
        let why = make_image_with(
            &stand_in.tool,
            &vec![NO_PAUSE; bound],
            &image,
            ["1m", "HFS+", "elsewhere"],
        )
        .expect_err("a tool that never makes the image fails");
        assert!(why.contains(attempts), "{said}: {why}");
        assert!(
            why.contains("what the refusal left was released"),
            "{said}: {why}"
        );
        assert!(
            !stand_in.directory.join("attached").exists() && !image.exists(),
            "{said}: nothing is left attached or on disk"
        );
    }
}

/// A refusal whose attachment the tool refuses to release for good fails the creation with the
/// report of what serves the image, rather than asking again over it.
#[cfg(target_os = "macos")]
#[test]
fn a_refusal_whose_attachment_does_not_detach_fails_the_creation() {
    for (behaviour, attempts_made) in [
        // Refused for a moment every time: asked until the bound is spent.
        (
            Behaviour {
                create_refusals: 1,
                attached: true,
                detach_refusals: u32::MAX,
                ..Behaviour::default()
            },
            3,
        ),
        // Refused for another reason: asked once.
        (
            Behaviour {
                create_refusals: 1,
                attached: true,
                detach_refusals: u32::MAX,
                detach_said: "couldn't eject - Operation not permitted",
                ..Behaviour::default()
            },
            1,
        ),
        // Taken, and still listed afterwards.
        (
            Behaviour {
                create_refusals: 1,
                attached: true,
                stays_attached: true,
                ..Behaviour::default()
            },
            3,
        ),
    ] {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let stand_in = StandIn::new(root.path(), &behaviour);
        let image = stand_in.directory.join("elsewhere.dmg");
        let why = make_image_with(
            &stand_in.tool,
            &[NO_PAUSE; 2],
            &image,
            ["1m", "HFS+", "elsewhere"],
        )
        .expect_err("an attachment that stays fails the creation");
        assert!(
            why.contains("/dev/disk77") && why.contains("hdiutil info shows"),
            "it names the device and what serves the image: {why}"
        );
        let calls = stand_in.calls();
        assert_eq!(
            calls.iter().filter(|call| *call == "create").count(),
            1,
            "and the tool was not asked to create again over it: {calls:?}"
        );
        assert!(
            calls
                .iter()
                .filter(|call| call.starts_with("detach"))
                .count()
                >= attempts_made,
            "{calls:?}"
        );
        assert!(image.exists(), "the file is not removed from under it");
    }
}

/// A tool that cannot say what is attached is not taken to have nothing attached: the file is not
/// removed and the creation is not made again over what may be there.
#[cfg(target_os = "macos")]
#[test]
fn a_tool_that_cannot_list_what_is_attached_is_not_taken_to_list_nothing() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let stand_in = StandIn::new(
        root.path(),
        &Behaviour {
            create_refusals: 1,
            attached: true,
            info_fails: true,
            ..Behaviour::default()
        },
    );
    let image = stand_in.directory.join("elsewhere.dmg");
    let why = make_image_with(
        &stand_in.tool,
        &[NO_PAUSE; 2],
        &image,
        ["1m", "HFS+", "elsewhere"],
    )
    .expect_err("a tool that cannot list what is attached fails the creation");
    assert!(why.contains("hdiutil info ended with"), "{why}");
    assert_eq!(
        stand_in.calls(),
        ["create"],
        "nothing was detached or made again"
    );
    assert!(image.exists(), "and the file is not removed");
}

/// A creation does not wait for a process the refused tool left behind that still holds what the
/// tool wrote to: what it wrote is kept in files and read once the tool has ended.
#[cfg(target_os = "macos")]
#[test]
fn a_creation_does_not_wait_for_a_process_that_holds_the_tools_output() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    let root = kr_ipc::testing::PrivateTempDir::create();
    let stand_in = StandIn::new(
        root.path(),
        &Behaviour {
            create_refusals: u32::MAX,
            create_said: "Operation not permitted",
            holds_output: true,
            ..Behaviour::default()
        },
    );
    let image = stand_in.directory.join("elsewhere.dmg");
    let release = stand_in.directory.join("release");
    let gave_up = AtomicBool::new(false);
    let (done, waiting) = mpsc::channel::<()>();
    let (gave_up_flag, released_by) = (&gave_up, &release);
    std::thread::scope(|scope| {
        // The holder is let go after a minute if the creation is still waiting for it, so that a
        // creation that does wait ends and is failed below instead of hanging.
        scope.spawn(move || {
            if waiting
                .recv_timeout(std::time::Duration::from_secs(60))
                .is_err()
            {
                gave_up_flag.store(true, Ordering::SeqCst);
                std::fs::write(released_by, b"").expect("the holder is let go");
            }
        });
        let why = make_image_with(
            &stand_in.tool,
            &[NO_PAUSE; 1],
            &image,
            ["1m", "HFS+", "elsewhere"],
        )
        .expect_err("the refusal is not a moment's");
        assert!(why.contains("Operation not permitted"), "{why}");
        let _ = done.send(());
    });
    std::fs::write(&release, b"").expect("the holder is let go");
    assert!(
        !gave_up.load(Ordering::SeqCst),
        "the creation waited for the process that held the tool's output"
    );
    // Nothing of the stand-in is left running when the test ends: the holder goes with the file,
    // and a holder that did not would outlive this test.
    let started = std::time::Instant::now();
    let directory = stand_in.directory.display().to_string();
    loop {
        let listing = std::process::Command::new("/bin/ps")
            .args(["axww", "-o", "command="])
            .output()
            .expect("ps lists the processes");
        assert!(
            listing.status.success(),
            "ps could not list the processes: {}",
            listing.status
        );
        if !String::from_utf8_lossy(&listing.stdout).contains(&directory) {
            break;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "the process that held the tool's output did not end with the file that releases it"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// A host whose tool truly cannot make an image, here by a directory that is not there, fails on
/// the first refusal with the tool's own words, under the pauses the cases use.
#[cfg(target_os = "macos")]
#[test]
fn a_host_that_cannot_make_an_image_still_fails() {
    let root = kr_ipc::testing::PrivateTempDir::create();
    let why = make_image(
        &root.path().join("not-there/elsewhere.dmg"),
        "1m",
        "HFS+",
        "elsewhere",
    )
    .expect_err("an image cannot be made in a directory that is not there");
    assert!(
        why.contains("1 of 8 attempts") && why.contains("No such file or directory"),
        "it fails at once with what hdiutil said: {why}"
    );
}

/// The device of each attachment of an image is read from an `hdiutil info` listing: the whole
/// device, once for each attachment of that image, and nothing another image has.
#[cfg(target_os = "macos")]
#[test]
fn the_devices_of_an_image_are_read_from_hdiutil_info() {
    let listing = "framework       : 683.160.3\n\
         ================================================\n\
         image-path      : /private/tmp/another.dmg\n\
         image-alias     : /private/tmp/another.dmg\n\
         process ID      : 101\n\
         /dev/disk4          \tGUID_partition_scheme\t\n\
         /dev/disk4s1        \tApple_HFS\t/private/tmp/another\n\
         ================================================\n\
         image-path      : /private/tmp/served.dmg\n\
         image-alias     : /private/tmp/served.dmg\n\
         process ID      : 202\n\
         /dev/disk5          \tGUID_partition_scheme\t\n\
         /dev/disk5s1        \tApple_HFS\t/private/tmp/first\n\
         ================================================\n\
         image-path      : /tmp/served.dmg\n\
         image-alias     : /private/tmp/served.dmg\n\
         process ID      : 303\n\
         /dev/disk6s1        \tApple_HFS\t/private/tmp/second\n\
         /dev/disk6          \tGUID_partition_scheme\t\n";
    let served = |name: &str| vec![std::path::PathBuf::from(name)];
    assert_eq!(
        devices_in(listing, &served("/private/tmp/served.dmg")),
        ["/dev/disk5", "/dev/disk6"],
        "the whole device of each attachment of the image, whichever path it was attached by, and \
         not the other image's"
    );
    assert_eq!(
        devices_in(listing, &served("/tmp/served.dmg")),
        ["/dev/disk6"],
        "a name that is the path an attachment was made by finds that one"
    );
    assert!(devices_in(listing, &served("/private/tmp/absent.dmg")).is_empty());
}

/// A directory made to stage in is made only where nothing was, and it is this account's alone.
#[cfg(unix)]
#[test]
fn a_new_directory_is_made_only_where_nothing_was() {
    use kr_transfer::Privacy;

    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");

    // A name that is taken is refused, and what is there stays.
    std::fs::create_dir(root.path().join("taken")).expect("a directory");
    std::fs::write(root.path().join("taken/theirs"), b"theirs\n").expect("its file");
    let refusal = authority
        .create_new_subdirectory(
            &RelativeName::parse("taken").expect("a name"),
            Privacy::Exclusive,
        )
        .expect_err("a name that is taken is not made again");
    assert!(
        matches!(refusal, Escape::Unopenable { .. }),
        "the refusal is the creation's: {refusal}"
    );
    assert!(
        root.path().join("taken/theirs").is_file(),
        "what was there stays"
    );

    // Where nothing was, it is made, and it is this account's alone.
    let made = authority
        .create_new_subdirectory(
            &RelativeName::parse("made").expect("a name"),
            Privacy::Exclusive,
        )
        .expect("a directory is made where nothing was");
    made.check_privacy(Privacy::Exclusive)
        .expect("and nobody but this account can change it");
}

/// A directory made to stage in that turns out not to be this account's alone is taken away again
/// only while nothing has been put inside it.
///
/// On macOS a directory made inside one that carries an inheritable access-control list carries
/// one too, which can admit an account the mode does not mention, so it is not exclusive. Whoever
/// that list admits may put something inside it the moment it exists; what they put there is
/// never taken away with it. A Linux list is bounded by the mode's group bits, which a directory
/// made owner-only has clear, so there a list makes nothing less exclusive and this case has
/// nothing to show.
#[cfg(target_os = "macos")]
#[test]
fn a_new_directory_that_inherited_a_list_is_kept_whenever_anything_was_put_inside() {
    use kr_transfer::Privacy;
    use std::os::unix::fs::PermissionsExt as _;

    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let listed = root.path().join("listed");
    std::fs::create_dir(&listed).expect("a directory");
    std::fs::set_permissions(&listed, std::fs::Permissions::from_mode(0o700)).expect("its mode");
    let who = std::env::var("USER").unwrap_or_else(|_| "root".to_owned());
    let given = std::process::Command::new("/bin/chmod")
        .arg("+a")
        .arg(format!(
            "{who} allow list,add_file,search,add_subdirectory,file_inherit,directory_inherit"
        ))
        .arg(&listed)
        .output()
        .unwrap_or_else(|error| {
            panic!("/bin/chmod could not be run, so this check cannot run here: {error}")
        });
    assert!(
        given.status.success(),
        "/bin/chmod would not put an inheritable list on the directory, so this check cannot run \
         here: {}",
        String::from_utf8_lossy(&given.stderr)
    );
    let parent = authority
        .subdirectory(&RelativeName::parse("listed").expect("a name"))
        .expect("it opens");
    let mut kept = 0_usize;
    let mut taken = 0_usize;
    for round in 0..50 {
        let name = format!("staging-{round}");
        let path = listed.join(&name);
        let stop = std::sync::atomic::AtomicBool::new(false);
        let (outcome, wrote) = std::thread::scope(|threads| {
            // Somebody the list admits puts something inside as soon as the directory exists.
            let writer = threads.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    if std::fs::write(path.join("theirs"), b"theirs\n").is_ok() {
                        return true;
                    }
                    std::hint::spin_loop();
                }
                false
            });
            let outcome = parent.create_new_subdirectory(
                &RelativeName::parse(&name).expect("a name"),
                Privacy::Exclusive,
            );
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            (outcome, writer.join().expect("the writer did not panic"))
        });
        assert!(
            outcome.is_err(),
            "round {round}: a directory that inherited a list is not this account's alone"
        );
        if wrote {
            assert_eq!(
                std::fs::read(path.join("theirs")).expect("what was put inside is still there"),
                b"theirs\n",
                "round {round}: what somebody put inside is never taken away with it"
            );
            kept += 1;
        } else {
            assert!(
                std::fs::symlink_metadata(&path)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
                "round {round}: an empty directory that was refused is taken away"
            );
            taken += 1;
        }
    }
    println!("{kept} kept with something inside, {taken} taken away empty");
}

/// A directory put over a new one between its creation and its open is never adopted while it
/// holds anything, and nothing in it is touched.
///
/// Whoever may write in the directory that holds the name can rename a directory of their own
/// over the empty one this host has just made. A directory this host made holds nothing, so one
/// that holds something when it is opened is not it. Each round races a rename of a populated
/// directory against the creation; whichever moment it lands in, the file in it survives, and a
/// directory that is adopted is an empty one.
#[cfg(unix)]
#[test]
fn a_directory_put_over_a_new_one_before_it_is_opened_is_never_adopted_with_anything_in_it() {
    use kr_transfer::Privacy;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicBool, Ordering};

    let root = kr_ipc::testing::PrivateTempDir::create();
    let authority =
        AuthorisedDirectory::open_root(environment(), root.path()).expect("the authority opens");
    let mut outcomes = std::collections::BTreeMap::<&str, usize>::new();
    for round in 0..60 {
        let name = format!("staging-{round}");
        let target = root.path().join(&name);
        let theirs = root.path().join(format!("theirs-{round}"));
        std::fs::create_dir(&theirs).expect("their directory");
        // As private as one this host makes, so nothing but its contents tells the two apart.
        std::fs::set_permissions(&theirs, std::fs::Permissions::from_mode(0o700))
            .expect("its mode");
        std::fs::write(theirs.join("keep"), b"theirs\n").expect("their file");
        let stop = AtomicBool::new(false);
        let outcome = std::thread::scope(|threads| {
            let swapper = threads.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    if target.is_dir() {
                        let _ = std::fs::rename(&theirs, &target);
                        return;
                    }
                    std::hint::spin_loop();
                }
            });
            let outcome = authority.create_new_subdirectory(
                &RelativeName::parse(&name).expect("a name"),
                Privacy::Exclusive,
            );
            stop.store(true, Ordering::Relaxed);
            swapper.join().expect("the swapper did not panic");
            outcome
        });
        assert!(
            target.join("keep").is_file() || theirs.join("keep").is_file(),
            "round {round}: their file survives wherever it ended up"
        );
        let label = match outcome {
            Ok(made) => {
                assert!(
                    made.handle()
                        .entries()
                        .expect("the directory lists")
                        .next()
                        .is_none(),
                    "round {round}: a directory that is adopted holds nothing"
                );
                "adopted an empty directory"
            }
            Err(Escape::IdentityChanged { .. }) => "refused a directory with something in it",
            Err(other) => panic!("round {round}: an unexpected refusal: {other}"),
        };
        *outcomes.entry(label).or_default() += 1;
    }
    println!("{outcomes:?}");
}

/// Makes `link` a link to the directory `target`: a symbolic link where there are such links, a
/// directory junction on Windows, which needs no privilege.
fn make_directory_link(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("makes the link");
    #[cfg(windows)]
    junction(link, target).expect("makes the junction");
}

/// A reader of a destination directory that records how often it ran, and answers `answer`.
fn counting_reader(
    reads: &std::cell::Cell<u32>,
    answer: kr_transfer::DestinationDirectory,
) -> impl FnOnce(&AuthorisedDirectory) -> kr_transfer::DestinationDirectory + '_ {
    move |_| {
        reads.set(reads.get() + 1);
        answer
    }
}

/// KR-REQ-14.29: a work tree whose handle could not be had is a destination that cannot be opened,
/// said with the reason, and is never read and never taken for a directory that is not there.
#[test]
fn a_destination_whose_root_could_not_be_had_is_unopenable_and_never_read() {
    use kr_transfer::DestinationDirectory;

    let reads = std::cell::Cell::new(0);
    for parents in [&["src"][..], &["src", "deeper"][..], &[][..]] {
        let answer = kr_transfer::classify_destination_directory(
            Err::<&AuthorisedDirectory, _>("the work tree could not be cloned: out of handles"),
            parents,
            counting_reader(&reads, DestinationDirectory::Matches),
        );
        let DestinationDirectory::Unopenable(reason) = answer else {
            panic!(
                "a root that is an error is unopenable for {parents:?}, and it answered {answer:?}"
            );
        };
        assert!(
            reason.contains("out of handles"),
            "the reason is the root's own: {reason}"
        );
    }
    assert_eq!(reads.get(), 0, "no directory was read");
}

/// KR-REQ-14.29: a directory below a link is a destination that cannot be opened, not one that is
/// not there, and it is never read; the same walk through no link reaches and reads the directory.
/// A component that is not a name is as unopenable, with the reason the name's own check gave.
#[test]
fn a_destination_below_a_link_is_unopenable_and_never_read() {
    use kr_transfer::DestinationDirectory;

    let scratch = kr_ipc::testing::PrivateTempDir::create();
    let tree = scratch.path().join("tree");
    let outside = scratch.path().join("outside");
    std::fs::create_dir_all(tree.join("real")).expect("a directory inside the tree");
    std::fs::create_dir_all(outside.join("kept")).expect("a directory outside it");
    make_directory_link(&outside, &tree.join("link"));
    let root = AuthorisedDirectory::open_root(environment(), &tree).expect("the authority opens");

    let reads = std::cell::Cell::new(0);
    for parents in [&["link"][..], &["link", "kept"][..]] {
        let answer = kr_transfer::classify_destination_directory(
            Ok::<_, Escape>(&root),
            parents,
            counting_reader(&reads, DestinationDirectory::Matches),
        );
        assert!(
            matches!(
                &answer,
                DestinationDirectory::Unopenable(reason) if reason.contains("is a link")
            ),
            "a path through a link is unopenable as a link for {parents:?}, and it answered \
             {answer:?}"
        );
    }
    let answer = kr_transfer::classify_destination_directory(
        Ok::<_, Escape>(&root),
        &["real", ".."],
        counting_reader(&reads, DestinationDirectory::Matches),
    );
    let refusal = RelativeName::parse("..").expect_err("a parent segment is no name");
    assert_eq!(
        answer,
        DestinationDirectory::Unopenable(refusal.to_string()),
        "a component that is not a name is unopenable, with the check's own reason"
    );
    assert_eq!(
        reads.get(),
        0,
        "nothing below a link, or past a component that is not a name, was read"
    );

    let answer = kr_transfer::classify_destination_directory(
        Ok::<_, Escape>(&root),
        &["real"],
        counting_reader(&reads, DestinationDirectory::Matches),
    );
    assert_eq!(
        answer,
        DestinationDirectory::Matches,
        "a directory with no link in its path reads"
    );
    assert_eq!(reads.get(), 1, "and it was read once");
}

/// KR-REQ-14.29: a directory that is not there carries no entry of its own, so the walk ends with
/// "absent" at the first name that is missing, wherever it stands, and reads nothing.
#[test]
fn a_destination_directory_that_is_not_there_is_absent_and_never_read() {
    use kr_transfer::DestinationDirectory;

    let scratch = kr_ipc::testing::PrivateTempDir::create();
    std::fs::create_dir_all(scratch.path().join("a")).expect("a directory that is there");
    let root =
        AuthorisedDirectory::open_root(environment(), scratch.path()).expect("the authority opens");

    let reads = std::cell::Cell::new(0);
    for parents in [
        &["missing"][..],
        &["a", "missing"][..],
        &["missing", "deeper"][..],
    ] {
        let answer = kr_transfer::classify_destination_directory(
            Ok::<_, Escape>(&root),
            parents,
            counting_reader(&reads, DestinationDirectory::Matches),
        );
        assert_eq!(
            answer,
            DestinationDirectory::Absent,
            "a directory that is not there is absent for {parents:?}"
        );
    }
    assert_eq!(reads.get(), 0, "no directory was read");
}

/// KR-REQ-14.29: the directory the walk reaches is the one given to the reader, however deep, and
/// the reader's own answer is the walk's answer, each of the five kinds as it was given.
#[test]
fn the_directory_a_walk_reaches_is_the_one_its_reader_is_given() {
    use kr_transfer::DestinationDirectory;

    let scratch = kr_ipc::testing::PrivateTempDir::create();
    std::fs::create_dir_all(scratch.path().join("a/b")).expect("a nested directory");
    for (directory, marker) in [("", "root-marker"), ("a", "a-marker"), ("a/b", "b-marker")] {
        std::fs::write(scratch.path().join(directory).join(marker), b"here").expect("a marker");
    }
    let root =
        AuthorisedDirectory::open_root(environment(), scratch.path()).expect("the authority opens");

    for (parents, marker) in [
        (&[][..], "root-marker"),
        (&["a"][..], "a-marker"),
        (&["a", "b"][..], "b-marker"),
    ] {
        let marker = RelativeName::parse(marker).expect("a name");
        let answer = kr_transfer::classify_destination_directory(
            Ok::<_, Escape>(&root),
            parents,
            |directory| match directory.occupied(&marker) {
                Ok(true) => DestinationDirectory::DoesNotPropagate,
                Ok(false) => DestinationDirectory::Matches,
                Err(error) => DestinationDirectory::Unreadable(error.to_string()),
            },
        );
        assert_eq!(
            answer,
            DestinationDirectory::DoesNotPropagate,
            "the reader was given the directory at {parents:?}, which holds {}",
            marker.as_str()
        );
    }

    for given in [
        DestinationDirectory::Absent,
        DestinationDirectory::Matches,
        DestinationDirectory::DoesNotPropagate,
        DestinationDirectory::Unopenable("closed".to_owned()),
        DestinationDirectory::Unreadable("unread".to_owned()),
    ] {
        let reads = std::cell::Cell::new(0);
        let answer = kr_transfer::classify_destination_directory(
            Ok::<_, Escape>(&root),
            &["a"],
            counting_reader(&reads, given.clone()),
        );
        assert_eq!(answer, given, "the reader's answer is the walk's answer");
        assert_eq!(reads.get(), 1, "the reader ran once");
    }
}

/// KR-REQ-14.29: a list that could not be read is a directory that cannot be said to match, with
/// the reason the read gave, and is never taken for one that matches.
#[test]
fn a_list_that_could_not_be_read_is_unreadable_with_its_reason() {
    use kr_transfer::DestinationDirectory;

    let answer = kr_transfer::classify_destination_list(Err::<(&[u8], &[u8]), _>(
        "the list could not be read: access denied",
    ));
    let DestinationDirectory::Unreadable(reason) = answer else {
        panic!("a list that could not be read is unreadable, and it answered {answer:?}");
    };
    assert!(
        reason.contains("access denied"),
        "the reason is the read's own: {reason}"
    );
}

/// KR-REQ-14.29: a list is classified in the entries the object carries itself and in the entries
/// it inherits together: an entry that does not propagate counts in either, and entries that all
/// reach the copy count for nothing.
#[test]
fn a_list_is_classified_in_its_own_entries_and_in_its_inherited_ones() {
    use kr_transfer::DestinationDirectory::{DoesNotPropagate, Matches};

    let answer = |own: &[u8], inherited: &[u8]| {
        kr_transfer::classify_destination_list(Ok::<_, Escape>((own, inherited)))
    };
    assert_eq!(answer(&[], &[]), Matches, "an empty list matches");
    assert_eq!(
        answer(&[0x05], &[]),
        DoesNotPropagate,
        "an entry of its own that does not propagate"
    );
    assert_eq!(
        answer(&[], &[0x05]),
        DoesNotPropagate,
        "an inherited entry that does not propagate, alone"
    );
    assert_eq!(
        answer(&[0x01], &[0x0b]),
        Matches,
        "entries that reach the copy, own and inherited, match"
    );
}

/// The account the current user is, read from a file made in `directory`.
#[cfg(windows)]
fn this_account(directory: &Path) -> kr_transfer::Sid {
    let authority =
        AuthorisedDirectory::open_root(environment(), directory).expect("the authority opens");
    let name = RelativeName::parse("probe.txt").expect("a name");
    let probe = authority.create_new(&name).expect("a probe file");
    let account = probe.owner().expect("this account").account().clone();
    drop(probe);
    authority.remove(&name).expect("the probe goes away");
    account
}

/// Puts one entry for `account` on the directory `path`, with `flags`, and leaves the list
/// unprotected, so what the directory above gives still reaches it.
#[cfg(windows)]
fn put_entry_on_directory(path: &Path, account: &kr_transfer::Sid, flags: u8) {
    /// Reading a directory's content, its attributes and its list.
    const FILE_GENERIC_READ: u32 = 0x0012_0089;
    /// Writing an object's list, which a handle has to ask for before a write is allowed.
    const WRITE_DAC: u32 = 0x0004_0000;
    /// Opening a directory rather than a file.
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    /// An entry that allows.
    const ALLOW: u8 = 0;

    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsHandle as _;

    let handle = std::fs::OpenOptions::new()
        .read(true)
        .access_mode(FILE_GENERIC_READ | WRITE_DAC)
        .custom_flags(BACKUP_SEMANTICS)
        .open(path)
        .expect("the directory opens with the right to write its list");
    kr_transfer::set_access_control(
        handle.as_handle(),
        Some(&kr_transfer::WindowsAcl::new(
            false,
            vec![kr_transfer::AclEntry::new(
                ALLOW,
                flags,
                0x0000_0018,
                account.clone(),
            )],
            Vec::new(),
        )),
    )
    .expect("the directory takes the entry");
}

/// KR-REQ-14.29: reading a real directory's list says "does not propagate" for an entry of its own
/// that holds object-inherit and no-propagate, and "matches" for every other kind of list, so a
/// directory that holds only entries that reach the copy is not refused.
#[cfg(windows)]
#[test]
fn a_directory_that_holds_an_entry_marked_not_to_propagate_is_told_apart_by_its_list() {
    use kr_transfer::DestinationDirectory;

    let scratch = kr_ipc::testing::PrivateTempDir::create();
    let account = this_account(scratch.path());
    let root =
        AuthorisedDirectory::open_root(environment(), scratch.path()).expect("the authority opens");

    std::fs::create_dir(scratch.path().join("none")).expect("a directory with no entry planted");
    let mut rows = vec![("none".to_owned(), None, DestinationDirectory::Matches)];
    for (flags, answer) in [
        (0x01_u8, DestinationDirectory::Matches),
        (0x02, DestinationDirectory::Matches),
        (0x03, DestinationDirectory::Matches),
        (0x05, DestinationDirectory::DoesNotPropagate),
        (0x07, DestinationDirectory::DoesNotPropagate),
        (0x09, DestinationDirectory::Matches),
        (0x0d, DestinationDirectory::DoesNotPropagate),
        (0x0f, DestinationDirectory::DoesNotPropagate),
    ] {
        let name = format!("flags-{flags:02x}");
        std::fs::create_dir(scratch.path().join(&name)).expect("a fresh directory");
        put_entry_on_directory(&scratch.path().join(&name), &account, flags);
        rows.push((name, Some(flags), answer));
    }

    let answers: Vec<_> = rows
        .iter()
        .map(|(name, _, _)| {
            let answer =
                kr_transfer::read_destination_directory(Ok::<_, Escape>(&root), &[name.as_str()]);
            println!("{name}: {answer:?}");
            answer
        })
        .collect();
    for ((name, flags, expected), answer) in rows.iter().zip(&answers) {
        assert_eq!(
            answer, expected,
            "{name}: the list with the entry flags {flags:?} is read as the rule says"
        );
    }
}

/// KR-REQ-14.29: a list gives the inheritance flags of the entries the object carries itself and
/// of the entries it inherits, each in the order they were read and the two kept apart, so an
/// inherited entry that does not propagate reaches the classifier, which the platform never makes
/// but a descriptor on disk may hold.
#[cfg(windows)]
#[test]
fn a_list_gives_the_flags_of_its_own_entries_and_of_its_inherited_ones() {
    use kr_transfer::{AclEntry, WindowsAcl};

    let scratch = kr_ipc::testing::PrivateTempDir::create();
    let account = this_account(scratch.path());
    let entries = |flags: &[u8]| -> Vec<AclEntry> {
        flags
            .iter()
            .map(|flags| AclEntry::new(0, *flags, 0x0000_0018, account.clone()))
            .collect()
    };
    let flags = |explicit: &[u8], inherited: &[u8]| -> (Vec<u8>, Vec<u8>) {
        WindowsAcl::new(false, entries(explicit), entries(inherited)).inheritance_flags()
    };

    assert_eq!(
        flags(&[], &[]),
        (Vec::new(), Vec::new()),
        "an empty list holds none"
    );
    assert_eq!(
        flags(&[0x05], &[]),
        (vec![0x05], Vec::new()),
        "an entry of its own"
    );
    assert_eq!(
        flags(&[], &[0x05]),
        (Vec::new(), vec![0x05]),
        "an inherited entry alone"
    );
    assert_eq!(
        flags(&[0x01], &[0x05, 0x02, 0x07]),
        (vec![0x01], vec![0x05, 0x02, 0x07]),
        "own entries and inherited ones apart, each in the order read"
    );
}
