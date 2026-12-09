//! A host updated beside a live session of the release before it.
//!
//! The release before this one is built from its own commit, in a tree and a target directory of its
//! own, and installed as a host's first release; its programs, a control daemon, a worker and a
//! `kr`, run a session. The release under test is assembled from this workspace's programs, and
//! the host is updated to it by the first release's own `kr`, as a person's would be. The session's
//! worker is then a worker of the release before, beside a control daemon of this one, and each
//! case checks what the person and the programs of this release can still do with it, and that the
//! worker and the programs it started are the processes they were.
//!
//! The release before is whatever `retained/<level>/RELEASE` of the retained surface names. A
//! commit that is not there, or a build of it that fails, fails the suite: nothing here skips.
//! The cases of a release at this build's own level (`inside_the_level`) update from and roll back to
//! the newest release of that level in this commit's history. A commit whose history has no such
//! release says so and ends them, and nothing else is skipped; a checkout with no release tags at all fails them. They print `inside the level:` and
//! the release they chose, or that they have none, so run them with `--nocapture` to see it.
//! The suite is behind the `upgrade-suite` feature, because building a second tree takes minutes
//! and a network. A tree and its build are large, and `KR_UPGRADE_CACHE` names another
//! absolute folder to keep them in. The suite removes from it only folders that are named by a
//! commit, so a person's own folders there stay.

#![cfg(unix)]
#![allow(dead_code, unused_imports)]

mod stored_formats;
mod support;
#[path = "../../kr-controller/tests/teardown/mod.rs"]
mod teardown;
// The one reader of Rust source the release tooling has, which the tags' roots are read with.
#[path = "../../kr-protocol-gen/src/public_majors.rs"]
mod public_majors;
// The release tags: the same selection that `kr-protocol-gen` makes, so the suite updates from the
// release the check holds this commit to.
#[path = "../../kr-protocol-gen/src/releases.rs"]
mod releases;
// A paired draft on the installed releases, across an update.
#[path = "upgrade/checked_clear.rs"]
mod checked_clear;
// A device pairs with the installed host's daemon over the network. The pairing calls are the ones
// the control daemon's own network suites make.
#[path = "upgrade/door.rs"]
mod door;
// The one request that a device's connection sends by itself: the client library has no call for it.
#[path = "upgrade/raw_input.rs"]
mod raw_input;
// A device's typing, sent through the client library's input lane as the control daemon's suites send it.
#[path = "../../kr-controller/tests/net_support/pairing.rs"]
mod pairing;
#[path = "../../kr-controller/tests/net_support/typing.rs"]
mod typing;
// An organisation's keys, which sign the chain a host enrols from and the policy it applies.
#[path = "../../kr-controller/tests/organisation_support/mod.rs"]
mod organisation_support;
// A person's terminal: a program run on a pseudo-terminal that a case types at.
#[path = "upgrade/terminal.rs"]
mod terminal;
// The plugin host an environment publishes, seen from outside.
#[path = "upgrade/plugin_hosts.rs"]
mod plugin_hosts;
// The frames of a plugin host of the release before, taken from a real one.
#[path = "upgrade/plugin_host_frames.rs"]
mod plugin_host_frames;

include!("support/update_harness.rs");

use kr_plugin_service::protocol::HostProtocol;
use serde_json::json;

/// The release before this one, built from its commit.
struct Previous {
    /// The release's name, from the retained surface's record of it.
    release: ReleaseName,
    /// The commit it was built from.
    commit: String,
    /// The compatibility level it speaks.
    level: CompatibilityLevel,
    /// Its programs, copied once to the internal disk.
    programs: &'static [(&'static str, PathBuf, Digest256, u64)],
    /// The stores the release declares it reads, taken from its tree while the cache was held:
    /// another run may remove the tree afterwards.
    stores: Vec<ReleaseStore>,
}

impl Previous {
    /// A release of the release before's own programs, at its own level, carrying this process's
    /// channel root.
    fn assembled(&self, sequence: u64) -> Assembled {
        // The release's version is the one its name states, and its manifest names its own commit.
        let version = self
            .release
            .as_str()
            .split('+')
            .next()
            .and_then(|text| {
                let mut numbers = text.split('.').map(|part| part.parse::<u16>().ok());
                Some(PackageVersion::new(
                    numbers.next()??,
                    numbers.next()??,
                    numbers.next()??,
                ))
            })
            .expect("a release name states a version");
        let mut assembled = Assembled::of_programs(
            self.programs,
            self.release.as_str(),
            sequence,
            (self.level, version),
            the_root(),
        );
        assembled.manifest.commit = CommitId::new(self.commit.clone()).expect("a commit");
        // Its manifest has the form this build writes, which is the form that release's own build
        // wrote while `kr-protocol/src/update.rs` and `kr-release` stay as that release has them:
        // every retained release states its agent builds, its pinned libraries and what each shell
        // package is made of, and a rollback to it reads that document. A change to either makes
        // the form posed here differ from the form that release wrote, and these cases do not
        // compare the two.
        // The stores the release declares it reads are its own, and not this build's: a store this
        // build raised can exceed that release's read limit, and a store it added may be absent
        // from that release's list, so a rollback to it has to be decided by what the release says
        // it reads, not left to a daemon that cannot open it. They are the entries of the release's
        // own stored-formats lock.
        assembled.manifest.stores = self.stores.clone();
        assembled
    }
}

/// The stores the release at `commit` declares it reads: the entries of the stored-formats lock
/// that release was built with.
fn stores_of_the_release_at(commit: &str) -> Vec<ReleaseStore> {
    let path = cache_root().join(commit).join("tree/stored-formats.lock");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let lock: Value =
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    lock["stores"]
        .as_array()
        .unwrap_or_else(|| panic!("{} lists no stores", path.display()))
        .iter()
        .map(|store| {
            serde_json::from_value(store["entry"].clone())
                .unwrap_or_else(|error| panic!("{}: a store entry: {error}", path.display()))
        })
        .collect()
}

/// `stores` as a release of the same level built before a draft's binding revision had a store of
/// its own lists them: no store of binding revisions and none of prompt markers, and the transfers
/// journal at version 5 that reads no higher, so the release reads the journal below the version
/// that keeps the revision in the journal.
fn the_stores_before_binding_revisions_had_a_store(stores: &[ReleaseStore]) -> Vec<ReleaseStore> {
    stores
        .iter()
        .filter(|store| !matches!(store.store.as_str(), "draft-revisions" | "prompt-markers"))
        .map(|store| match store.store.as_str() {
            "transfers" => ReleaseStore {
                reads_through: None,
                ..store.clone()
            },
            _ => store.clone(),
        })
        .collect()
}

/// A line `name=value` of the record of a release.
fn recorded(record: &str, name: &str) -> String {
    record
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name}=")))
        .unwrap_or_else(|| panic!("the release record has no {name}: {record}"))
        .to_owned()
}

/// The variable that names the folder trees of the release before are built and kept in, in place
/// of the one under the person's home. Only the build (cargo and the tools it starts), the copy of
/// each program and this test process read that folder: every program a case starts is copied out
/// of it first (see [`Previous::built`]). The variable only names the folder: the release before is
/// built without debug information whether or not it is set (see [`previous_build_environment`]).
const CACHE_ROOT: &str = "KR_UPGRADE_CACHE";

/// The folder the variable names, where it is set. It has to be an absolute path, since a relative
/// one would name a different folder for each directory a run starts from.
fn configured_cache_root(value: Option<&std::ffi::OsStr>) -> Result<Option<PathBuf>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Ok(Some(path))
    } else {
        Err(format!(
            "{CACHE_ROOT} has to name an absolute path, and holds {value:?}"
        ))
    }
}

/// Whether `name` is the name of a folder this suite makes in the cache: a commit's, in 40
/// hexadecimal digits. The cache may be a folder a person named, so nothing else in it is the
/// suite's to remove.
fn is_a_commit_name(name: &str) -> bool {
    name.len() == 40 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Where trees of the release before are built and kept between runs.
fn cache_root() -> PathBuf {
    let configured = std::env::var_os(CACHE_ROOT);
    match configured_cache_root(configured.as_deref()) {
        Ok(Some(path)) => path,
        Ok(None) => {
            let home = PathBuf::from(std::env::var_os("HOME").expect("a home directory"));
            if cfg!(target_os = "macos") {
                home.join("Library/Caches/kalareach-upgrade")
            } else {
                home.join(".cache/kalareach-upgrade")
            }
        }
        Err(reason) => panic!("{reason}"),
    }
}

#[test]
fn the_cache_folder_variable_takes_an_absolute_path_and_nothing_else() {
    use std::ffi::OsStr;
    assert_eq!(configured_cache_root(None), Ok(None));
    assert_eq!(
        configured_cache_root(Some(OsStr::new("/srv/upgrade"))),
        Ok(Some(PathBuf::from("/srv/upgrade")))
    );
    for refused in ["upgrade", "./upgrade", "../upgrade", ""] {
        assert!(
            configured_cache_root(Some(OsStr::new(refused))).is_err(),
            "{refused:?} is not an absolute path"
        );
    }
}

#[test]
fn only_a_commits_folder_in_the_cache_is_the_suites_to_remove() {
    assert!(is_a_commit_name("94ca81cdd92a093d64008051b253c90c5f757fbb"));
    for kept in [
        "",
        ".lock",
        "release-work",
        "ios-packages",
        "94ca81cdd92a",
        "94ca81cdd92a093d64008051b253c90c5f757fb",
        "94ca81cdd92a093d64008051b253c90c5f757fbbb",
        "94ca81cdd92a093d64008051b253c90c5f757fbz",
    ] {
        assert!(!is_a_commit_name(kept), "{kept:?} is not the suite's");
    }
}

/// The programs the release before is assembled from, besides the description process.
const PREVIOUS_PROGRAMS: [&str; 6] = [
    "kr",
    "kr-attach-guard",
    "kr-controller",
    "kr-worker",
    "kr-hook",
    "kr-plugin-host",
];

/// The level the retained surface holds newest: the level of the release before this one.
fn retained_level() -> &'static kr_protocol::retained::RetainedLevel {
    kr_protocol::retained::RETAINED
        .iter()
        .max_by_key(|level| level.level)
        .expect("a level is retained")
}

/// The commits of the trees the cases of a run build: the release before this one and the newest
/// kept release of this build's own level. Each is kept when another is built.
fn trees_a_run_builds() -> Vec<String> {
    let level = retained_level();
    let own = CompatibilityLevel::of(PACKAGE_VERSION);
    [
        Some(recorded(level.release, "commit")),
        newest_kept_release(own).map(|release| release.commit),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The release before this one, built once for the whole run.
fn previous() -> &'static Previous {
    static PREVIOUS: OnceLock<Previous> = OnceLock::new();
    PREVIOUS.get_or_init(|| {
        // The release before is the newest level this build retains.
        let level = retained_level();
        let record = level.release;
        Previous::built(
            recorded(record, "commit"),
            release(&recorded(record, "release")),
            level.level,
        )
    })
}

/// The newest release of `level` in this commit's history, by the depth of its commit; none where
/// this commit's history has none.
///
/// The release tags are this checkout's, which the gates hold equal to origin's: a checkout with no
/// release tag at all fails the suite, since an empty list is not the answer "no release at the
/// level".
fn newest_kept_release(level: CompatibilityLevel) -> Option<releases::Release> {
    let repository = repository();
    let head = releases::git_in(&repository, &["rev-parse", "--verify", "HEAD^{commit}"])
        .expect("this checkout's head")
        .trim()
        .to_owned();
    let all = releases::inventory(&repository).expect("the release tags");
    assert!(
        !all.is_empty(),
        "this checkout has no release tags: fetch them (git fetch --force --prune origin \
         '+refs/tags/packages/v*:refs/tags/packages/v*'); the suite does not skip"
    );
    let mut newest: Option<(usize, releases::Release)> = None;
    for release in releases::kept(&all, level, &head) {
        if !releases::is_ancestor(&repository, &release.commit, &head)
            .expect("the history of this commit")
        {
            continue;
        }
        let depth: usize = releases::git_in(&repository, &["rev-list", "--count", &release.commit])
            .expect("the depth of a release")
            .trim()
            .parse()
            .expect("a count");
        if newest.as_ref().is_none_or(|(deepest, _)| depth > *deepest) {
            newest = Some((depth, release));
        }
    }
    newest.map(|(_, release)| release)
}

/// The newest release of this build's own level in this commit's history, built; none where this
/// commit's history has none, which is the case of a commit that moves the level. The release
/// chosen, or that there is none, is printed on standard output, which a run shows with
/// `--nocapture`.
fn inside_the_level() -> Option<&'static Previous> {
    static INSIDE: OnceLock<Option<Previous>> = OnceLock::new();
    INSIDE
        .get_or_init(|| {
            let level = CompatibilityLevel::of(PACKAGE_VERSION);
            let Some(release) = newest_kept_release(level) else {
                println!(
                    "inside the level: no kept release of level {level} is in the history of \
                     this commit, so there is no release at this level to update from or roll \
                     back to, and the cases inside the level end here"
                );
                return None;
            };
            let name = release
                .tag
                .strip_prefix("packages/v")
                .expect("a release tag");
            println!(
                "inside the level: the cases update from and roll back to {} ({})",
                release.tag, release.commit
            );
            Some(Previous::built(
                release.commit.clone(),
                self::release(name),
                level,
            ))
        })
        .as_ref()
}

/// As [`inside_the_level`], for the case `case`, which says it did not run when the commit's
/// history holds no release at its level: a case that returns with no assertion would otherwise
/// report that it passed.
fn inside_the_level_for(case: &str) -> Option<&'static Previous> {
    let found = inside_the_level();
    if found.is_none() {
        println!(
            "skipped: {case} did not run, because no kept release of level {} is in the history of this \
             commit; the cases that update from, and roll back to, the release before still run",
            CompatibilityLevel::of(PACKAGE_VERSION)
        );
    }
    found
}

impl Previous {
    /// The release at `commit`, built in a tree of its own under the cache and copied, with its
    /// programs in a directory of their own: two releases a run builds do not share one.
    fn built(commit: String, release: ReleaseName, level: CompatibilityLevel) -> Self {
        // The release's own daemon and `kr` are plain builds that hold no refusal, and a case
        // started from them loads jobs into the account's own launchd on a Mac.
        kr_ipc::testing::account_launchd::require("the daemon of the release before");
        // Held until the programs are copied and the stores read: another run for another commit
        // removes the trees no case selects, and a tree is read only under this lock.
        let _held = cache_lock();
        let built = build_previous(&commit);
        let directory = support::command_binaries().join("previous").join(&commit);
        std::fs::create_dir_all(&directory).expect("a directory for the programs");
        let mut copied = Vec::new();
        for name in PREVIOUS_PROGRAMS {
            let source = built.join(name);
            assert!(source.is_file(), "{} was not built", source.display());
            copied.push(placed(name, &source, &directory));
        }
        // No live process of the description process is under test, so this tree's is used.
        let (_, ours, _, _) = programs()
            .iter()
            .find(|(name, ..)| *name == "kr-describe-inference")
            .expect("this build's description process");
        copied.push(placed("kr-describe-inference", ours, &directory));
        let stores = stores_of_the_release_at(&commit);
        Self {
            release,
            commit,
            level,
            programs: Box::leak(copied.into_boxed_slice()),
            stores,
        }
    }
}

/// Copies one program to the internal disk and says what it is.
fn placed(
    name: &'static str,
    source: &Path,
    directory: &Path,
) -> (&'static str, PathBuf, Digest256, u64) {
    let destination = directory.join(name);
    kr_ipc::testing::place_program(source, &destination);
    let bytes = std::fs::read(&destination).expect("the program");
    (
        name,
        destination,
        Digest256::from_bytes(kr_cbor::sha256(&bytes)),
        bytes.len() as u64,
    )
}

/// The lock on the cache, taken for one run at a time and held until the guard is dropped.
fn cache_lock() -> std::fs::File {
    let cache = cache_root();
    std::fs::create_dir_all(&cache).expect("the cache directory");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.join(".lock"))
        .expect("the cache's lock");
    lock.lock().expect("the cache's lock is taken");
    lock
}

/// The environment the build of the release before runs in: `inherited` without what a test run
/// sets for this tree, so the older tree builds with its own settings and the toolchain it pins,
/// and the folder `target` its programs are built into.
///
/// The build always runs without debug information, whether or not the cache folder is named.
/// Debug information makes each program many times larger, and each install of the release before
/// copies the set twice (the harness writes the release's tree, then that release's own
/// `kr host install` copies it into the store), so a build that carried it would write hundreds of
/// gigabytes in a run. The programs are also copied away from `target`, and a copy that carried a
/// macOS debug map would still name the folder's object files.
fn previous_build_environment(
    inherited: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    target: &Path,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let carried = ["CARGO_HOME", "CARGO_NET", "CARGO_HTTP", "CARGO_REGISTR"];
    let mut environment: Vec<_> = inherited
        .into_iter()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            (!name.starts_with("CARGO") || carried.iter().any(|kept| name.starts_with(kept)))
                && !["RUSTFLAGS", "RUSTUP_TOOLCHAIN", "RUSTC_WRAPPER"].contains(&&*name)
        })
        .collect();
    environment.push(("CARGO_TARGET_DIR".into(), target.into()));
    environment.push(("CARGO_PROFILE_DEV_DEBUG".into(), "0".into()));
    environment
}

#[test]
fn the_release_before_is_built_without_debug_information_whether_or_not_the_cache_is_named() {
    use std::ffi::OsString;
    let pair = |name: &str, value: &str| (OsString::from(name), OsString::from(value));
    let cases = [
        (
            "the cache folder is not named",
            vec![pair("PATH", "/usr/bin")],
        ),
        (
            "the cache folder is named",
            vec![pair("PATH", "/usr/bin"), pair(CACHE_ROOT, "/srv/upgrade")],
        ),
        (
            "the run sets a debug setting of its own",
            vec![
                pair("PATH", "/usr/bin"),
                pair("CARGO_PROFILE_DEV_DEBUG", "2"),
            ],
        ),
    ];
    for (when, inherited) in cases {
        let environment = previous_build_environment(inherited, Path::new("/cache/target"));
        let debug: Vec<_> = environment
            .iter()
            .filter(|(name, _)| name == "CARGO_PROFILE_DEV_DEBUG")
            .collect();
        assert_eq!(
            debug,
            [&pair("CARGO_PROFILE_DEV_DEBUG", "0")],
            "the release before's build has to set the debug setting to 0 once, where {when}: \
             {environment:?}"
        );
    }
}

/// Builds the programs of `commit` in a tree and a target directory of their own under the cache,
/// and returns the directory they are in. The caller holds [`cache_lock`].
///
/// The commit has to be in this checkout's repository, whether or not an earlier run built it: a
/// checkout without it fails here, and so does a build that fails. A stamp of the commit and the
/// compiler is written once the tree is extracted, so a tree is extracted once; the build is run
/// every time, and takes seconds when nothing changed. This commit's tree and the retained level's
/// are kept, and when they are one, the tree used most recently besides it.
fn build_previous(commit: &str) -> PathBuf {
    let cache = cache_root();
    let present = Command::new("git")
        .arg("-C")
        .arg(repository())
        .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .status()
        .unwrap_or_else(|error| panic!("git did not start: {error}"));
    assert!(
        present.success(),
        "the release before is not in this repository: {commit} is absent; the suite does not skip"
    );
    let toolchain = Command::new("rustc")
        .arg("-vV")
        .output()
        .expect("rustc runs");
    assert!(
        toolchain.status.success(),
        "rustc -vV said {}",
        toolchain.status
    );
    let stamp = format!("{commit}\n{}", String::from_utf8_lossy(&toolchain.stdout));
    let place = cache.join(commit);
    let tree = place.join("tree");
    let programs = place.join("target/debug");
    // The trees the cases of a run select are kept between runs (the retained level's release and
    // the newest of this build's own level; see [`trees_a_run_builds`]); every other goes before
    // anything is extracted, since a tree and its build are large. A tree is read only while
    // the cache lock is held.
    let kept = trees_a_run_builds();
    for entry in std::fs::read_dir(&cache).expect("the cache") {
        let path = entry.expect("an entry").path();
        let name = path.file_name().and_then(|name| name.to_str());
        if !path.is_dir() || path == place || !name.is_some_and(is_a_commit_name) {
            continue;
        }
        // An extraction that did not finish has no stamp.
        let finished = std::fs::metadata(path.join("stamp")).is_ok();
        let selected = name.is_some_and(|name| kept.iter().any(|commit| commit == name));
        if !finished || !selected {
            std::fs::remove_dir_all(&path).expect("an old or unfinished tree goes");
        }
    }
    // The tree is the commit's, as extracted by a run with this compiler, or it is made again.
    if !std::fs::read_to_string(place.join("stamp")).is_ok_and(|kept| kept == stamp) {
        // An extraction that did not finish, or one made with another compiler, goes.
        if place.exists() {
            std::fs::remove_dir_all(&place).expect("an old tree goes");
        }
        std::fs::create_dir_all(&tree).expect("the tree's directory");
        let mut archive = Command::new("git")
            .arg("-C")
            .arg(repository())
            .args(["archive", "--format=tar", commit])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("git archive did not start: {error}"));
        tar::Archive::new(archive.stdout.take().expect("the archive"))
            .unpack(&tree)
            .expect("the commit's tree is unpacked");
        let status = archive.wait().expect("git archive ends");
        assert!(
            status.success(),
            "the release before is not in this repository: git archive {commit} said {status}; \
             the suite does not skip"
        );
        std::fs::write(place.join("stamp"), &stamp).expect("the stamp");
    }
    // This use is the stamp's time, so a tree in use is not the one that goes.
    std::fs::File::options()
        .write(true)
        .open(place.join("stamp"))
        .and_then(|stamp| stamp.set_modified(std::time::SystemTime::now()))
        .expect("the stamp is touched");
    {
        // The packages build every binary they have: the release before is these programs of it.
        // The environment is [`previous_build_environment`]'s: the older tree builds with its own
        // settings and the toolchain it pins, and without debug information.
        let output = Command::new("cargo")
            .current_dir(&tree)
            .env_clear()
            .envs(previous_build_environment(
                std::env::vars_os(),
                &place.join("target"),
            ))
            .args(["build", "--locked", "-p", "kr-cli", "-p", "kr-controller"])
            .args(["-p", "kr-worker", "-p", "kr-hook", "-p", "kr-plugin-host"])
            .output()
            .expect("cargo runs");
        assert!(
            output.status.success(),
            "the release before did not build: {}",
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .rev()
                .take(40)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    programs
}

/// The extra levels this build retains besides its own are named in the manifest of a release
/// assembled here, as a real release names them.
impl Assembled {
    /// This release as one that names every level this build speaks at, as its manifest does.
    fn retaining_what_this_build_does(mut self) -> Self {
        self.manifest.retained_levels = kr_protocol::retained::levels();
        self
    }
}

/// A host on the release before, with a live session, updated by that release's own `kr` to this
/// build's release.
struct Updated {
    host: Host,
    /// The release before.
    one: Assembled,
    /// This build's release, which names every level this build speaks at.
    two: Assembled,
    /// The session's display number and identifier.
    display: String,
    session_id: SessionId,
    /// The process of the session's worker before the update.
    worker: kr_protocol::identity::ProcessStartIdentity,
    /// The pipes of the session's contact server, for a host set up with one.
    contact: Option<ContactPipes>,
    /// The stand-in agent the session's root shell started, for a host set up with one.
    agent: Option<Agent>,
}

/// What a host on the release before is set up with.
#[derive(Clone, Copy, Default)]
struct Setup {
    /// The configuration document puts the host's daemon on the network, on the loopback interface
    /// alone, from the first release's daemon on.
    network: bool,
    /// The session's root shell waits at a gate and then becomes the contact server of whichever
    /// release is current, with its standard streams on named pipes.
    contact: bool,
    /// A plugin package whose component the host's plugin runtime runs is installed and enabled
    /// before the first daemon opens the catalogue.
    plugin: bool,
    /// The session's root shell starts a stand-in agent, a process of its own that outlasts the
    /// shell, before it goes on as the shell.
    agent: bool,
    /// The first release's control daemon states the public major of its own build wherever it is
    /// started from, as a release of that major does: the variable that makes a program state a
    /// later major reaches the programs a command starts, and this keeps it from this daemon.
    states_its_own_major: bool,
    /// The first release's manifest names no store for the policies applied for organisations, as
    /// the manifest of a release from before that store does not: a rollback to it is decided by
    /// the update check on that manifest, with the release's own programs behind it.
    without_the_organisation_store: bool,
    /// The first release's manifest lists the stores of a release built before a draft's binding
    /// revision had a store of its own: no store of binding revisions, and the transfers journal
    /// read at version 5 and no higher. Only the manifest is changed; the programs are those of the
    /// release before this one. A rollback to it is decided by that manifest, and states the limit
    /// of a draft's prompt record.
    without_the_store_of_binding_revisions: bool,
    /// The configuration document names a test suite, `reports`, that writes a JUnit report as its
    /// output, for a workflow's `run_tests` node to run.
    suite: bool,
}

/// The suite a host set up with one is given: it writes a report with a failed case beside a passed
/// one, as a runner does, and ends with status 0.
const REPORTING_SUITE: &str = "mkdir -p reports && printf '%s\\n' '<testsuite name=\"s\">' \
    '<testcase name=\"passes\"/>' '<testcase name=\"fails\"><failure/></testcase>' \
    '</testsuite>' > reports/junit.xml";

/// The named pipes the contact server of a session runs on.
struct ContactPipes {
    /// The root shell waits to read a line from here.
    gate: PathBuf,
    /// The server's standard input.
    to_server: PathBuf,
    /// The server's standard output.
    from_server: PathBuf,
}

/// Writes the configuration document that puts `host`'s daemon on the network, bound to `address`
/// on loopback, with no relay and no discovery. A daemon reads it when it starts.
fn bind_the_network_at(host: &Host, before: &Assembled, address: &str) {
    configure_the_host(host, before, Some(address), false);
}

/// Writes the configuration document of `host`'s daemon: on the network at `address` on loopback
/// when one is given, and naming the suite that writes a JUnit report when `suite` is set. The
/// document is the one the release `before` writes, since that release reads the file a case leaves
/// for it and this release writes a later version of the document, which it does not read.
fn configure_the_host(host: &Host, before: &Assembled, address: Option<&str>, suite: bool) {
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.revision = 1;
    if let Some(address) = address {
        document.network.enabled = Nullable::some(true);
        document.network.bind_address = Nullable::some(address.to_owned());
    }
    if suite {
        document.automation.test_suites = Nullable::some(
            [(
                "reports".to_owned(),
                kr_protocol::hostinfo::configuration::TestSuite {
                    command: REPORTING_SUITE.to_owned(),
                    outputs: vec!["reports/junit.xml".to_owned()],
                },
            )]
            .into_iter()
            .collect(),
        );
    }
    let path = kr_worker::config::document_path(&host.tree.environment());
    std::fs::create_dir_all(path.parent().expect("the document has a directory"))
        .expect("the state directory");
    kr_ipc::paths::write_owner_only_file(
        &path,
        as_the_release_before_writes_it(&document, before).as_bytes(),
    )
    .expect("the configuration document");
}

/// `document` as the release `before` writes it: the same settings under the version that release
/// lists for the configuration store.
///
/// Remove it when the release before reads the version this build writes.
fn as_the_release_before_writes_it(
    document: &kr_protocol::hostinfo::configuration::ConfigurationDocument,
    before: &Assembled,
) -> String {
    let version = before
        .manifest
        .stores
        .iter()
        .find(|listed| listed.store == "configuration")
        .map(|listed| listed.version)
        .expect("the release before lists the configuration document");
    let text = kr_protocol::hostinfo::configuration::contents(document);
    let written = format!(
        "{{\n  \"version\": {},",
        kr_protocol::hostinfo::configuration::VERSION
    );
    let rest = text
        .strip_prefix(&written)
        .expect("the document begins with its version");
    format!("{{\n  \"version\": {version},{rest}")
}

/// Whether a store that records `found` is above what the release before reads, so that a rollback
/// to it is refused: it reads what it writes, and no more unless its listing says it reads through.
fn is_above_what_the_release_before_reads(found: i64, listed: &ReleaseStore) -> bool {
    found > i64::from(listed.reads_through.unwrap_or(listed.version))
}

/// KR-REQ-24.29: a store is put back for the release before only when it is above what that release
/// reads, which is its read-through version where it lists one and the version it writes
/// otherwise. A release that writes version 8 and reads through 9 reads a store at 9 as it finds
/// it, so the store stays as the daemon of this release wrote it.
#[test]
fn a_store_the_release_before_reads_through_is_not_put_back_for_it() {
    let writes_8 = ReleaseStore {
        store: "backup".to_owned(),
        scope: StoreScope::Environment,
        path: "backup.sqlite".to_owned(),
        recording: Recording::SqliteTable {
            table: "schema_version".to_owned(),
        },
        version: 8,
        migrates_from: 6,
        reads_through: None,
    };
    let reads_through_9 = ReleaseStore {
        reads_through: Some(9),
        ..writes_8.clone()
    };
    assert!(!is_above_what_the_release_before_reads(8, &writes_8));
    assert!(
        is_above_what_the_release_before_reads(9, &writes_8),
        "a store at 9 is above a release that writes 8 and reads nothing above it"
    );
    assert!(
        !is_above_what_the_release_before_reads(9, &reads_through_9),
        "a release that reads through 9 reads a store at 9 as it finds it"
    );
    assert!(
        is_above_what_the_release_before_reads(10, &reads_through_9),
        "a store at 10 is above what a release that reads through 9 reads"
    );
}

impl Updated {
    /// Puts the registry, the attention store, the privacy record, the plugin catalogue, the
    /// change-set store and the workflow journal back to the versions the release before lists for
    /// them, so that a rollback to that release can be made.
    ///
    /// This build raised each of the six past what the release before reads, so a rollback to it
    /// is refused for each (`a_rollback_to_the_release_before_is_refused_for_the_registry_it_cannot_read`,
    /// `a_rollback_to_the_release_before_is_refused_for_the_catalogue_the_change_sets_and_the_workflows`
    /// and the rollback cases of `update.rs`). A case about another subject that needs the
    /// rollback to go on calls this first: it leaves each store as the earlier release's own tables
    /// name it, as the registry's own cases leave a file at an earlier version. The daemon of this
    /// build stays as it is until the rollback stops it, and the release before opens each file at
    /// the version it writes. A store that is not above the highest version the release before
    /// reads (the one it lists as read through, else the one it writes) is left as it is. Each
    /// store has a function of its own, and its comment says when it is removed.
    fn puts_the_stores_back_for_the_release_before(&self) {
        let environment = self.host.tree.environment();
        let registry = environment.registry_database();
        let attention = environment.state_dir().join("attention.sqlite3");
        let privacy = environment
            .state_dir()
            .join(kr_controller::privacy::PRIVACY_RECORD);
        let catalogue = catalogue_database_of(&environment);
        let changesets = changesets_database_of(&environment);
        let workflows = workflows_database_of(&environment);
        let put_back_when_above =
            |store: &str, path: &Path, read_version: &str, put_back: fn(&Path, i64)| {
                put_a_store_back_when_above(
                    store,
                    path,
                    read_version,
                    self.the_release_before_lists(store),
                    put_back,
                );
            };
        put_back_when_above(
            "registry",
            registry.as_path(),
            "SELECT version FROM schema_version",
            put_the_registry_back,
        );
        put_the_accepted_document_back(
            registry.as_path(),
            u32::try_from(self.listed_by_the_release_before("configuration"))
                .expect("a small version"),
        );
        put_back_when_above(
            "attention",
            attention.as_path(),
            "SELECT version FROM attention_schema",
            put_the_attention_back,
        );
        put_back_when_above(
            "privacy",
            privacy.as_path(),
            "SELECT version FROM privacy_schema",
            put_the_privacy_back,
        );
        put_back_when_above(
            "catalogue",
            catalogue.as_path(),
            "PRAGMA user_version",
            put_the_catalogue_back,
        );
        put_back_when_above(
            "changesets",
            changesets.as_path(),
            "SELECT version FROM schema_version",
            put_the_changesets_back,
        );
        put_back_when_above(
            "workflows",
            workflows.as_path(),
            "PRAGMA user_version",
            put_the_workflows_back,
        );
        put_back_when_above(
            "delivery",
            environment
                .state_dir()
                .join(kr_controller::push::DELIVERY_JOURNAL)
                .as_path(),
            "SELECT version FROM delivery_schema",
            put_the_delivery_back,
        );
        put_back_when_above(
            "transfers",
            kr_transfer::staging::StagingArea::store_path(&environment).as_path(),
            "SELECT version FROM schema_version",
            put_the_transfers_back,
        );
    }

    fn the_release_before_lists(&self, store: &str) -> &ReleaseStore {
        listing_in(&self.one.manifest.stores, store)
    }

    fn listed_by_the_release_before(&self, store: &str) -> i64 {
        listed_in(&self.one.manifest.stores, store)
    }

    async fn new() -> Self {
        Self::start(Setup::default()).await
    }

    /// As [`Self::new`], with the host's daemon on the network.
    async fn on_the_network() -> Self {
        Self::start(Setup {
            network: true,
            ..Setup::default()
        })
        .await
    }

    /// As [`Self::on_the_network`], with a stand-in agent started by the session's root shell.
    async fn on_the_network_with_an_agent() -> Self {
        Self::start(Setup {
            network: true,
            agent: true,
            ..Setup::default()
        })
        .await
    }

    /// As [`Self::new`], with a session whose root shell becomes the contact server once the test
    /// opens its gate.
    async fn with_a_contact_session() -> Self {
        Self::start(Setup {
            contact: true,
            ..Setup::default()
        })
        .await
    }

    async fn start(setup: Setup) -> Self {
        Self::prepare(setup).await.update().await
    }

    /// As [`Self::start`], on the release `before` and not the release before this one.
    async fn start_on(before: &'static Previous, setup: Setup) -> Self {
        Self::prepare_on(before, setup).await.update().await
    }

    /// A host on the release before with its live session, not yet updated.
    async fn prepare(setup: Setup) -> Prepared {
        Self::prepare_on(previous(), setup).await
    }

    /// A host on `before`, with its live session, not yet updated.
    async fn prepare_on(before: &'static Previous, setup: Setup) -> Prepared {
        let Setup {
            network: on_the_network,
            contact,
            plugin,
            agent,
            states_its_own_major,
            without_the_organisation_store,
            without_the_store_of_binding_revisions,
            suite,
        } = setup;
        let mut one = before.assembled(1);
        if without_the_organisation_store {
            one.manifest
                .stores
                .retain(|store| store.store != "organisation-policy");
        }
        if without_the_store_of_binding_revisions {
            let stores = the_stores_before_binding_revisions_had_a_store(&one.manifest.stores);
            one = one.reading(stores);
        }
        if states_its_own_major {
            one = one.whose_daemon_states(None);
        }
        let two = Assembled::at_this_level(&format!("{PACKAGE_VERSION}+bbbbbbbbbbbb"), 2)
            .retaining_what_this_build_does();
        let mut host = Host::bare();
        host.install(&one);
        if on_the_network || suite {
            // The document is what puts a host on the network: this one joins on loopback alone,
            // and selects no relay and no discovery.
            configure_the_host(&host, &one, on_the_network.then_some("127.0.0.1:0"), suite);
        }
        if plugin {
            install_plugin(&host, &one.manifest.stores).await;
        }
        let started_through_current = host.store.stable(Program::Controller);
        host.start_daemon(&started_through_current).await;
        let kr = host.program(one.name(), Program::Kr);
        let mut pipes = None;
        let mut started_agent = None;
        let (display, session_id) = if agent {
            let (display, session_id, made) = host.new_session_with_an_agent(&kr, "session");
            started_agent = Some(made);
            (display, session_id)
        } else if contact {
            let directory = host.scratch("contact");
            let made = ContactPipes {
                gate: directory.join("gate"),
                to_server: directory.join("to-server"),
                from_server: directory.join("from-server"),
            };
            for pipe in [&made.gate, &made.to_server, &made.from_server] {
                let status = Command::new("mkfifo")
                    .arg(pipe)
                    .status()
                    .expect("mkfifo runs");
                assert!(status.success(), "a pipe is made");
            }
            // Named for the shell it stands for, because the worker recognises a shell by its name.
            let shell = directory.join("sh");
            kr_ipc::testing::place_script(
                &shell,
                format!(
                    "#!/bin/sh\nPATH=/usr/bin:/bin\nexport PATH\nKR_RUNTIME_DIR='{runtime}'\n\
                     KR_STATE_DIR='{state}'\nexport KR_RUNTIME_DIR KR_STATE_DIR\n\
                     read -r _ < '{gate}'\nexec '{server}' agent-tools --stdio < '{to}' > '{from}'\n",
                    runtime = host.tree.paths().runtime_root().display(),
                    state = host.tree.paths().state_root().display(),
                    gate = made.gate.display(),
                    // Through `current`: the release that is current when the gate opens.
                    server = host.store.stable(Program::Kr).display(),
                    to = made.to_server.display(),
                    from = made.from_server.display(),
                ),
            );
            pipes = Some(made);
            host.new_session_as(&kr, &["--shell", &shell.display().to_string()])
        } else {
            host.new_session(&kr)
        };
        let worker = host.worker_process(session_id);
        assert_eq!(
            host.worker_build(session_id).await,
            format!("kr-worker/{}", one.name()),
            "the session's worker is the release before's"
        );
        Prepared {
            host,
            one,
            two,
            display,
            session_id,
            worker,
            contact: pipes,
            agent: started_agent,
        }
    }

    /// The release before's `kr`, and this release's.
    fn kr_before(&self) -> PathBuf {
        self.host.program(self.one.name(), Program::Kr)
    }

    fn kr_now(&self) -> PathBuf {
        self.host.program(self.two.name(), Program::Kr)
    }

    /// The worker still runs the release before, and is the process it was.
    async fn the_worker_is_as_it_was(&self) {
        assert_eq!(
            self.host.worker_build(self.session_id).await,
            format!("kr-worker/{}", self.one.name()),
            "the worker still runs the release before"
        );
        assert_eq!(
            self.host.worker_process(self.session_id),
            self.worker,
            "and it is the process it was"
        );
        if let Some(agent) = &self.agent {
            assert_eq!(
                kr_ipc::identity::process_state(&agent.identity),
                kr_ipc::identity::ProcessState::Running,
                "and the agent its shell started is the process it was, running"
            );
        }
    }
}

/// A host on the release before with its live session, before the update.
struct Prepared {
    host: Host,
    one: Assembled,
    two: Assembled,
    display: String,
    session_id: SessionId,
    worker: kr_protocol::identity::ProcessStartIdentity,
    contact: Option<ContactPipes>,
    agent: Option<Agent>,
}

impl Prepared {
    /// The release before's `kr`, and this release's once it is current.
    fn kr_before(&self) -> PathBuf {
        self.host.program(self.one.name(), Program::Kr)
    }

    /// Updates the host to this build's release with the release before's own `kr`.
    async fn update(self) -> Updated {
        let Self {
            host,
            one,
            two,
            display,
            session_id,
            worker,
            contact: pipes,
            agent,
        } = self;
        let archive = host.scratch("archives").join("two.tar.gz");
        two.archive(&archive);
        let (output, said) = host.kr_json(&[
            "host",
            "update",
            "--archive",
            &archive.display().to_string(),
            "--json",
        ]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "the release before's kr host update goes on: {said} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            host.store.current().expect("reads"),
            Some(two.name().clone())
        );
        assert_eq!(
            host.daemon_build().await,
            format!("kr-controller/{}", two.name()),
            "the daemon is of the new release"
        );
        let updated = Updated {
            host,
            one,
            two,
            display,
            session_id,
            worker,
            contact: pipes,
            agent,
        };
        updated.the_worker_is_as_it_was().await;
        updated
    }
}

/// KR-REQ-26.03: the first command of a package manager's `kr` brings a host that
/// runs the release before to this release. This release's `kr` offers its release to the `kr` of
/// the release before as what every release takes of an update, a release archive
/// (`kr host update --archive`); that `kr` checks the release and switches as it does for one a
/// person names, and the manager is recorded.
#[tokio::test(flavor = "multi_thread")]
async fn a_package_managers_first_command_updates_a_host_on_the_release_before() {
    struct Writable(PathBuf);
    impl Drop for Writable {
        fn drop(&mut self) {
            // An installed release is read-only, and the tree goes whole.
            writable(&self.0);
        }
    }

    let one = previous().assembled(1);
    let two = Assembled::at_this_level(&format!("{PACKAGE_VERSION}+bbbbbbbbbbbb"), 2)
        .retaining_what_this_build_does();
    let host = Host::bare();
    // The store at the place a default install names, which the package manager's `kr` looks in.
    let home = host.scratch("home");
    let store = Store::at(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/KalaReach/host")
    } else {
        home.join(".local/share/kalareach/host")
    });
    let _clear = Writable(store.root().to_path_buf());
    host.install_in(&store, &one);

    let tree = host
        .scratch("Cellar")
        .join("kalareach")
        .join(two.name().as_str())
        .join("libexec");
    two.write(&tree);
    start_each_once(&tree);
    let mut command = host.command(
        &tree.join("bin").join(Program::Kr.file_name()),
        &["--json", "host", "paths"],
    );
    command
        .env("HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().expect("kr starts");
    let output = finish_within(child, Duration::from_secs(300));
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );

    assert!(output.status.success(), "{said}");
    assert_eq!(
        store.current().expect("reads"),
        Some(two.name().clone()),
        "the release before's own kr took this release in as an update: {said}"
    );
    assert_eq!(
        kr_cli::update::installer(&store).expect("reads").as_deref(),
        Some("homebrew"),
        "the package manager is recorded"
    );
}

/// KR-REQ-26.06, KR-REQ-26.08, KR-REQ-20.23, KR-ACC-035: a host on the release before is updated,
/// by that release's own `kr`, to this one while a session's worker still runs the release before:
/// the update goes on and does not wait, the worker is the process it was, the new control daemon
/// lists the session and closes it with the answer of the worker's level, and the release the
/// worker holds is let go once the session ends.
#[tokio::test(flavor = "multi_thread")]
async fn kr_host_update_goes_on_beside_a_live_worker_of_the_release_before() {
    let updated = Updated::new().await;
    let host = &updated.host;

    // The new daemon lists the session it adopted.
    let listed = host.run(&updated.kr_now(), &["--json", "list"]);
    assert!(
        listed.status.success(),
        "kr list: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let listed: Value = serde_json::from_slice(&listed.stdout).expect("a document");
    assert!(
        listed.to_string().contains(&updated.session_id.to_string()),
        "the session is listed: {listed}"
    );

    // The worker of the release before holds its release, and this build's store sees the hold.
    assert!(
        host.store.held(updated.one.name()).expect("asks"),
        "the release the worker runs is held by it"
    );

    // The new daemon closes it, and the release the worker held is let go.
    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
    host.released(updated.one.name()).await;
}

/// KR-REQ-26.06, KR-REQ-20.23, KR-ACC-035: a control daemon of this release that starts again
/// beside the worker of the release before finds it again from its descriptor and publishes the
/// descriptor in the shape the release before reads, so that release's own `kr` still finds and
/// reads the session, and the restarted daemon still closes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_start_of_the_daemon_leaves_the_session_readable_by_the_release_before() {
    let mut updated = Updated::new().await;
    assert!(updated.host.stop_the_daemon().await, "the daemon stops");
    let controller = updated.host.store.stable(Program::Controller);
    updated.host.start_daemon(&controller).await;

    let host = &updated.host;
    let read = host.run(
        &updated.kr_before(),
        &["--json", "status", &updated.display],
    );
    assert!(
        read.status.success(),
        "the release before's kr status: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let read: Value = serde_json::from_slice(&read.stdout).expect("a document");
    assert_eq!(read["session_id"], updated.session_id.to_string(), "{read}");
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// KR-REQ-26.06, KR-ACC-035: the `kr` of this release does not read the frames of the worker of the
/// release before. `kr status` says which session it did not read, which release it runs and the
/// `kr` that reads it, and that `kr` does; `kr question list` says the same beside the questions it
/// did read; and `kr detach` is handed to the `kr` of the release before, which answers it.
#[tokio::test(flavor = "multi_thread")]
async fn the_kr_of_this_release_hands_the_worker_of_the_release_before_to_the_kr_that_reads_it() {
    let updated = Updated::new().await;
    let host = &updated.host;
    let their_kr = updated.kr_before().display().to_string();

    let refused = host.run(&updated.kr_now(), &["status", &updated.display]);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_eq!(refused.status.code(), Some(8), "{said}");
    for named in [
        format!("session {} was not read", updated.display),
        format!("kr-worker/{}", updated.one.name()),
        their_kr,
    ] {
        assert!(said.contains(&named), "{named} is not in: {said}");
    }
    let read = host.run(
        &updated.kr_before(),
        &["--json", "status", &updated.display],
    );
    assert!(
        read.status.success(),
        "the release before's kr reads it: {}",
        String::from_utf8_lossy(&read.stderr)
    );

    let listed = host.run(&updated.kr_now(), &["--json", "question", "list"]);
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let listed: Value = serde_json::from_slice(&listed.stdout).expect("a document");
    assert_eq!(listed["questions"], serde_json::json!([]), "{listed}");
    let unread = listed["unread"]
        .as_array()
        .expect("a list of unread sessions");
    assert_eq!(unread.len(), 1, "{listed}");
    let note = unread[0].to_string();
    assert!(
        note.contains(&format!("session {} was not read", updated.display))
            && note.contains(&updated.kr_before().display().to_string()),
        "the note names the session and the kr that reads it: {note}"
    );

    // `kr attach` of this release is handed to the `kr` of the release before, which attaches: a
    // person types at the session through it, and the worker is the process it was.
    let typing = terminal_for(host, &updated.kr_now(), &["attach", &updated.display]);
    typing.ready().await;
    updated.the_worker_is_as_it_was().await;
    drop(typing);

    // Handed over: the answer is the release before's own, whatever it is, and not this release's
    // refusal. The release before's `kr` is asked the same thing directly for the comparison.
    let session = updated.session_id.to_string();
    let direct = host.run(&updated.kr_before(), &["--json", "detach", &session]);
    let handed = host.run(&updated.kr_now(), &["--json", "detach", &updated.display]);
    let (direct_said, handed_said): (Value, Value) = (
        serde_json::from_slice(&direct.stdout).expect("the release before answers in JSON"),
        serde_json::from_slice(&handed.stdout).expect("the handed-over kr answers in JSON"),
    );
    assert_eq!(
        handed.status.code(),
        direct.status.code(),
        "{handed_said} against {direct_said}"
    );
    assert_eq!(handed_said["code"], direct_said["code"], "{handed_said}");
    assert_ne!(handed_said["code"], "UNSUPPORTED_SCHEMA", "{handed_said}");
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// The lowercase hexadecimal text of `bytes`.
fn hexadecimal(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// KR-REQ-26.06, KR-REQ-20.23, KR-ACC-035: the frames a control daemon sends a worker on its own,
/// and the worker's answers, are read by the real worker of the release before, and the exchange,
/// recorded as it went over the wire, reads under the level that release stated.
///
/// A link of the test process speaks for the host with the host's own keys, once the host's daemon
/// has stopped (a generation there takes authority from the daemon's link), and is bound to the
/// level the worker states. It proves the worker, presents a generation, and tells it what the
/// daemon tells a worker: what the local owner may do, two authority revisions (the second
/// withdrawing a grant and a device), the privacy generation, and reads the session. Every frame
/// either way is kept as its payload. Run with `KR_RECORD_FRAMES` set, the exchange is printed as
/// the record `retained/<level>/frames.json` holds, which `kr-protocol`'s retained cases decode.
#[tokio::test(flavor = "multi_thread")]
async fn the_frames_the_controller_sends_on_its_own_are_read_by_the_worker_of_the_release_before() {
    use kr_ipc::client::BoundLink;
    use kr_ipc::framed::Tap;
    use kr_ipc::verify::{CONTROLLER_SECRET_SERVICE, ControllerIdentity};
    use kr_protocol::ids::{AuthorityRevision, ControllerGeneration, DeviceId, GrantId};
    use kr_protocol::privacy::PrivacyGenerationNotice;
    use kr_protocol::retained::Level;
    use kr_protocol::session::{SessionReadParams, SessionReadResult};
    use kr_protocol::worker::{AuthorityRevisionNotice, LocalAccess, LocalBound, RevisionReach};

    let updated = Updated::new().await;
    let host = &updated.host;
    assert!(host.stop_the_daemon().await, "the daemon stops");

    let environment = host.tree.environment();
    let descriptor = kr_ipc::descriptor::read(&environment, updated.session_id)
        .expect("reads the descriptor")
        .expect("the session is published");
    let endpoint = kr_ipc::paths::Endpoint::from_path(&descriptor.endpoint).expect("an endpoint");
    let opened = kr_crypto::store::StoreSelection::File
        .open(
            CONTROLLER_SECRET_SERVICE,
            &environment.secrets_dir(),
            kr_crypto::store::KeyOwner::Host,
        )
        .expect("the host's secrets");
    let identity = ControllerIdentity::load(opened.store.as_ref(), environment.environment_id())
        .expect("the host's own identity");

    let tap = Tap::default();
    let mut link = BoundLink::connect(&endpoint, build())
        .await
        .expect("the worker of the release before is met at its own level");
    link.record_into(&tap);
    link.verify_worker(&descriptor)
        .await
        .expect("the worker proves it is the one the descriptor names");
    let boot = link.acknowledgement().boot_identity.clone();
    link.present_generation(|nonce| {
        identity
            .generation_token(ControllerGeneration::new(1_000), &boot, nonce)
            .map_err(kr_ipc::IpcError::from)
    })
    .await
    .expect("the worker accepts the generation");

    let environment_id = environment.environment_id();
    let local = link
        .announce_local_access(LocalAccess {
            sequence: kr_protocol::scalars::U64::new(1),
            bound: LocalBound::Open,
        })
        .await
        .expect("the worker holds what the local owner may do");
    assert_eq!(local.sequence.get(), 1);
    for (revision, reach) in [
        (2, RevisionReach::Host),
        (
            3,
            RevisionReach::Within {
                since: AuthorityRevision::new(2),
                grants: [GrantId::new(kr_protocol::scalars::Uuid::from_bytes(
                    [7; 16],
                ))]
                .into_iter()
                .collect(),
                devices: [DeviceId::new(kr_protocol::scalars::Uuid::from_bytes(
                    [8; 16],
                ))]
                .into_iter()
                .collect(),
            },
        ),
    ] {
        let acknowledged = link
            .announce_revision(AuthorityRevisionNotice {
                environment_id,
                revision: AuthorityRevision::new(revision),
                reach,
                evidence_from: 0,
            })
            .await
            .expect("the worker installs the revision");
        assert_eq!(acknowledged.revision.get(), revision);
    }
    link.announce_privacy(PrivacyGenerationNotice {
        environment_id,
        generation: kr_protocol::scalars::U64::new(1),
        enabled: false,
    })
    .await
    .expect("the worker takes the privacy generation");
    // The snapshot of plugin admissions a daemon sends every worker: here one with no package.
    let admitted = link
        .exchange_admissions(
            vec![kr_protocol::admission::PluginAdmissions {
                environment_id,
                frame: kr_protocol::admission::FrameId {
                    generation: ControllerGeneration::new(1_000),
                    revision: kr_protocol::scalars::U64::new(3),
                    round: kr_protocol::scalars::U64::new(1),
                },
                part: 1,
                parts: 1,
                policy: kr_protocol::admission::RevocationPolicy::WarnOnly,
                packages: Vec::new(),
                releases: Vec::new(),
            }],
            std::time::Duration::from_secs(30),
        )
        .await
        .expect("the worker takes the plugin admissions");
    assert_eq!(admitted.len(), 1);
    let read = link
        .request(
            kr_protocol::method::Method::SessionRead,
            &SessionReadParams {
                session_id: updated.session_id,
            },
        )
        .await
        .expect("the read goes over")
        .expect("the worker answers the read");
    let read: SessionReadResult = link.decode(&read).expect("the answer reads at the level");
    assert_eq!(read.session.session_id, updated.session_id);

    // Every frame of the exchange reads under the level the worker stated, which is the level of
    // the release before; what this side wrote reads back the same under it.
    let retained = kr_protocol::retained::RETAINED
        .iter()
        .find(|retained| retained.level == previous().level)
        .expect("the release before is a retained level");
    let level = Level::retained(retained);
    assert_eq!(
        format!("{:?}", link.level()),
        format!("{level:?}"),
        "the link speaks the worker's level"
    );
    let frames = tap.frames();
    let mut keys = Vec::new();
    let mut reaches = Vec::new();
    for frame in &frames {
        let decoded = level
            .decode(&frame.payload, &kr_cbor::Limits::DEFAULT)
            .unwrap_or_else(|error| panic!("a frame reads under the level: {error:?}"));
        let document = serde_json::to_value(&decoded).expect("a frame is a document");
        let (key, body) = document
            .as_object()
            .and_then(|object| object.iter().next())
            .map(|(key, body)| (key.clone(), body.clone()))
            .expect("a frame names its kind");
        if key == "authority_revision" {
            reaches.push(body.get("reach").is_some());
        }
        keys.push(key);
        if frame.written {
            assert_eq!(
                level
                    .encode(&decoded, &kr_cbor::Limits::DEFAULT)
                    .expect("it writes again"),
                frame.payload,
                "a frame this side wrote is the one the level writes"
            );
        }
    }
    assert_eq!(
        keys,
        [
            "verify_challenge",
            "verify_proof",
            "generation_token",
            "generation_accepted",
            "local_access",
            "local_access_ack",
            "authority_revision",
            "authority_revision_ack",
            "authority_revision",
            "authority_revision_ack",
            "privacy_generation",
            "privacy_generation_ack",
            "plugin_admissions",
            "plugin_admissions_ack",
            "request",
            "response",
        ],
        "the exchange, frame by frame"
    );
    assert_eq!(
        reaches,
        [false, true],
        "a revision without reach, then one with it"
    );
    if std::env::var_os("KR_RECORD_FRAMES").is_some() {
        let record: Vec<Value> = frames
            .iter()
            .map(|frame| {
                serde_json::json!({
                    "direction": if frame.written { "controller_to_worker" } else { "worker_to_controller" },
                    "payload": hexadecimal(&frame.payload),
                })
            })
            .collect();
        println!(
            "FRAMES-JSON-BEGIN\n{}\nFRAMES-JSON-END",
            serde_json::to_string_pretty(&record).expect("a record")
        );
    }
    // The session is closed with the release before's own `kr`, which reaches the worker itself now
    // that no daemon runs.
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// What the host's daemon answers to `host.info`, as this release reads it.
async fn host_info_of(host: &Host) -> kr_protocol::hostinfo::HostInfoResult {
    let endpoint = host
        .tree
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .expect("reaches the daemon");
    client
        .request(Method::HostInfo, &())
        .await
        .expect("the call reaches the daemon")
        .expect("host.info answers")
        .to_typed()
        .expect("this release reads the answer")
}

/// The schema version the registry file records, read while a daemon may hold the file open.
fn registry_version_of(host: &Host) -> i64 {
    rusqlite::Connection::open_with_flags(
        host.tree.environment().registry_database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("opens the registry")
    .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
    .expect("reads the registry's version")
}

/// Writes `listed` as the version of the registry at `path`, over this build's tables. Remove it
/// when the release before reads the registry at the version this release writes, which is when a
/// kept release of this level is the release before: a rollback to it is then no longer refused
/// for the registry.
fn put_the_registry_back(path: &Path, listed: i64) {
    let connection = rusqlite::Connection::open(path).expect("the registry opens");
    connection
        .busy_timeout(Duration::from_secs(30))
        .expect("waits for the daemon's writes");
    connection
        .execute("UPDATE schema_version SET version = ?1", [listed])
        .expect("the registry takes the version the release before writes");
}

/// Writes the copy of the configuration document that the registry at `path` accepted under the
/// version `listed`, which the release before lists for the configuration store.
///
/// A daemon of this build records the document it accepts at the version this build writes, and
/// the release before reads that copy through its own reader, which refuses a version above the
/// one it reads through, so the daemon it starts on a rollback would stop. The copy a case leaves
/// holds only members the release before reads. A registry with no copy, or one recorded under
/// another version, is left as it is.
///
/// Remove it when the release before reads the version this build writes.
fn put_the_accepted_document_back(path: &Path, listed: u32) {
    let connection = rusqlite::Connection::open(path).expect("the registry opens");
    connection
        .busy_timeout(Duration::from_secs(30))
        .expect("waits for the daemon's writes");
    let copy: Option<String> = connection
        .query_row("SELECT accepted_document FROM environment", [], |row| {
            row.get(0)
        })
        .expect("the registry records the document it accepted, or none");
    let Some(copy) = copy else {
        return;
    };
    let written = format!(
        "{{\n  \"version\": {},",
        kr_protocol::hostinfo::configuration::VERSION
    );
    let Some(rest) = copy.strip_prefix(&written) else {
        return;
    };
    connection
        .execute(
            "UPDATE environment SET accepted_document = ?1",
            [format!("{{\n  \"version\": {listed},{rest}")],
        )
        .expect("the registry takes the document the release before accepts");
}

/// The listing `stores`, the stores a release declares it reads, hold for `store`.
fn listing_in<'a>(stores: &'a [ReleaseStore], store: &str) -> &'a ReleaseStore {
    stores
        .iter()
        .find(|listed| listed.store == store)
        .unwrap_or_else(|| panic!("the release before lists its {store}"))
}

/// The version `stores`, the stores a release declares it reads, list for `store`: the version the
/// release writes.
fn listed_in(stores: &[ReleaseStore], store: &str) -> i64 {
    i64::from(listing_in(stores, store).version)
}

/// The file of the plugin catalogue in `environment`.
fn catalogue_database_of(environment: &kr_ipc::paths::EnvironmentPaths) -> PathBuf {
    environment
        .state_dir()
        .join("catalogue")
        .join(kr_plugin_catalogue::db::DATABASE_FILE)
}

/// The file of the change-set store in `environment`.
fn changesets_database_of(environment: &kr_ipc::paths::EnvironmentPaths) -> PathBuf {
    kr_changeset::service::ChangeSetService::root_of(environment)
        .join(kr_changeset::store::STORE_FILE_NAME)
}

/// The file of the workflow journal in `environment`.
fn workflows_database_of(environment: &kr_ipc::paths::EnvironmentPaths) -> PathBuf {
    environment
        .state_dir()
        .join(kr_automation::store::WORKFLOW_DB_NAME)
}

/// The versions that the plugin catalogue, the change-set store and the workflow journal of `host`
/// record, read while a daemon may hold the files open.
fn catalogue_changesets_and_workflows_versions_of(host: &Host) -> (i64, i64, i64) {
    let environment = host.tree.environment();
    let read = |path: PathBuf, query: &str| -> i64 {
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap_or_else(|error| panic!("{} opens: {error}", path.display()))
            .query_row(query, [], |row| row.get(0))
            .unwrap_or_else(|error| panic!("{} records its version: {error}", path.display()))
    };
    (
        read(catalogue_database_of(&environment), "PRAGMA user_version"),
        read(
            changesets_database_of(&environment),
            "SELECT version FROM schema_version",
        ),
        read(workflows_database_of(&environment), "PRAGMA user_version"),
    )
}

/// Puts the store at `path` back to the version `listing` lists with `put_back` when the version it
/// records, which `read_version` reads, is above what the release that lists it reads. A store
/// that is not above that is left as it is.
fn put_a_store_back_when_above(
    store: &str,
    path: &Path,
    read_version: &str,
    listing: &ReleaseStore,
    put_back: fn(&Path, i64),
) {
    let listed = i64::from(listing.version);
    let connection =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .unwrap_or_else(|error| panic!("the {store} opens: {error}"));
    connection
        .busy_timeout(Duration::from_secs(30))
        .expect("waits for the daemon's writes");
    let found: i64 = connection
        .query_row(read_version, [], |row| row.get(0))
        .unwrap_or_else(|error| panic!("the {store} records its version: {error}"));
    drop(connection);
    if is_above_what_the_release_before_reads(found, listing) {
        put_back(path, listed);
    }
}

/// Writes `listed` as the version of the transfers journal at `path`, over a journal that a daemon of
/// this build wrote at version 8, which the release before lists at an earlier one. This build added
/// the columns of an offered file's snapshot and a unique index over two of them: no row holds a
/// value in them where the release before runs, it names none of them, and the cases that use this
/// are about the rollback and not about the journal. A journal that is not at version 8 fails here
/// and is not written back.
///
/// Remove it when the release before lists the transfers journal at version 8.
fn put_the_transfers_back(path: &Path, listed: i64) {
    let connection = rusqlite::Connection::open(path).expect("the transfers journal opens");
    connection
        .busy_timeout(Duration::from_secs(30))
        .expect("waits for the daemon's writes");
    let found: i64 = connection
        .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
        .expect("the version");
    assert_eq!(
        found,
        kr_transfer::store::SCHEMA_VERSION,
        "the transfers journal records version {found}; only version {} is written back to version {listed}",
        kr_transfer::store::SCHEMA_VERSION
    );
    connection
        .execute("UPDATE schema_version SET version = ?1", [listed])
        .expect("the version is written back");
}

/// Writes `listed` as the version of the delivery journal at `path`, over a journal that a daemon of
/// this build wrote at version 12, which the release before lists at version 11. The two differ by
/// one column of each notification, `signal`, which the release before neither reads nor writes: it
/// keeps the record of what a signal caused a delivery to be about in the notice of the delivery's
/// event, where this build wrote it too. The cases that use this are about the rollback and not about
/// that journal. A journal that is not at version 12 fails here and is not written back.
///
/// Remove it when the release before lists the delivery journal at version 12.
fn put_the_delivery_back(path: &Path, listed: i64) {
    let connection = rusqlite::Connection::open(path).expect("the delivery journal");
    connection
        .busy_timeout(Duration::from_secs(10))
        .expect("a wait for the daemon's writes");
    let found: i64 = connection
        .query_row("SELECT version FROM delivery_schema", [], |row| row.get(0))
        .expect("the version");
    assert_eq!(
        found,
        kr_delivery::journal::SCHEMA_VERSION,
        "the delivery journal records version {found}; only version {} is written back to version {listed}",
        kr_delivery::journal::SCHEMA_VERSION
    );
    let changed = connection
        .execute("UPDATE delivery_schema SET version = ?1", [listed])
        .expect("the version is written back");
    assert_eq!(changed, 1, "the one row that records the version");
}

/// How many rows of `table` hold, in `column`, the name of the error code that this release added
/// and the release before does not know.
fn rows_naming_the_new_code(connection: &rusqlite::Connection, table: &str, column: &str) -> i64 {
    connection
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM \"{table}\" WHERE instr(CAST(\"{column}\" AS TEXT), ?1) > 0"
            ),
            [kr_protocol::error::ErrorCode::LibraryUnavailable.as_str()],
            |row| row.get(0),
        )
        .expect("the rows are counted")
}

/// Writes `listed` as the version of the plugin catalogue at `path`, over a catalogue that this
/// build wrote with no tester mark, at the version it gives such a catalogue, which the release
/// before lists at an earlier one. At this build the two versions differ in their number alone, and
/// the cases that use this are about the rollback and not about the catalogue, so the version is
/// written back first. The refusal itself is the subject of
/// `a_rollback_to_the_release_before_is_refused_for_the_catalogue_the_change_sets_and_the_workflows`.
/// A catalogue that is not at that version, or that keeps a receipt whose error names the code
/// this release added, which the release before cannot read, fails here and is not written back.
///
/// Remove it when the release before lists the store at the version this release writes.
fn put_the_catalogue_back(path: &Path, listed: i64) {
    use kr_plugin_catalogue::db::UNMARKED_SCHEMA_VERSION as SCHEMA_VERSION;
    let mut connection = rusqlite::Connection::open(path).expect("the catalogue opens");
    connection
        .busy_timeout(Duration::from_secs(30))
        .expect("waits for the daemon's writes");
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .expect("the catalogue is held for the write");
    let found: i64 = transaction
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("the version");
    assert_eq!(
        found, SCHEMA_VERSION,
        "the catalogue records version {found}; only version {SCHEMA_VERSION} is written back to version {listed}"
    );
    let held = rows_naming_the_new_code(&transaction, "receipts", "error");
    assert_eq!(
        held, 0,
        "the catalogue keeps {held} receipt(s) whose error names a code that a release that lists version {listed} cannot read, so its version is not written back"
    );
    transaction
        .pragma_update(None, "user_version", listed)
        .expect("the version is written back");
    transaction.commit().expect("the version is kept");
}

/// Writes `listed` as the version of the change-set store at `path`, over a store that this build
/// wrote at its own version, which the release before lists at an earlier one. The two versions
/// differ in their number alone at this build, and the cases that use this are about the rollback
/// and not about the store. A store that is not at this build's version, or that keeps an action
/// whose error code is the code this release added, which the release before cannot read, fails
/// here and is not written back.
///
/// Remove it when the release before lists the store at the version this release writes.
fn put_the_changesets_back(path: &Path, listed: i64) {
    use kr_changeset::store::SCHEMA_VERSION;
    let mut connection = rusqlite::Connection::open(path).expect("the change-set store opens");
    connection
        .busy_timeout(Duration::from_secs(30))
        .expect("waits for the daemon's writes");
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .expect("the change-set store is held for the write");
    let found: i64 = transaction
        .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
        .expect("the version");
    assert_eq!(
        found, SCHEMA_VERSION,
        "the change-set store records version {found}; only version {SCHEMA_VERSION} is written back to version {listed}"
    );
    let held = rows_naming_the_new_code(&transaction, "actions", "error_code");
    assert_eq!(
        held, 0,
        "the change-set store keeps {held} action(s) whose error code is one that a release that lists version {listed} cannot read, so its version is not written back"
    );
    transaction
        .execute("UPDATE schema_version SET version = ?1", [listed])
        .expect("the version is written back");
    transaction.commit().expect("the version is kept");
}

/// Writes `listed` as the version of the workflow journal at `path`, over a journal that a daemon
/// of this build left at its base version, which the release before lists at an earlier one. The
/// two versions differ in their number alone at the base version, and the cases that use this are
/// about the rollback and not about the journal. A journal at the version the hold on stored
/// apply nodes raises it to, or above, differs from the release before's by more than its number:
/// it is left as it is, and the rollback is refused for it. A journal below the base version, or
/// one that keeps an action record whose error code is the code this release added, which the
/// release before cannot read, fails here and is not written back.
///
/// Remove it when the release before lists the store at the version this release writes.
fn put_the_workflows_back(path: &Path, listed: i64) {
    use kr_automation::store::{WORKFLOW_BASE_SCHEMA_VERSION, WORKFLOW_HOLD_SCHEMA_VERSION};
    let mut connection = rusqlite::Connection::open(path).expect("the workflow journal opens");
    connection
        .busy_timeout(Duration::from_secs(30))
        .expect("waits for the daemon's writes");
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .expect("the workflow journal is held for the write");
    let found: i64 = transaction
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("the version");
    if found >= i64::from(WORKFLOW_HOLD_SCHEMA_VERSION) {
        return;
    }
    assert_eq!(
        found,
        i64::from(WORKFLOW_BASE_SCHEMA_VERSION),
        "the workflow journal records version {found}; only version {WORKFLOW_BASE_SCHEMA_VERSION} is written back to version {listed}"
    );
    let held = rows_naming_the_new_code(&transaction, "action_records", "error_code");
    assert_eq!(
        held, 0,
        "the workflow journal keeps {held} action record(s) whose error code is one that a release that lists version {listed} cannot read, so its version is not written back"
    );
    transaction
        .pragma_update(None, "user_version", listed)
        .expect("the version is written back");
    transaction.commit().expect("the version is kept");
}

/// Writes `listed` as the version of the attention store at `path`, over a store that a daemon of
/// this build wrote at version 16, which the release before lists at version 12. At this build the
/// two versions differ in their number alone, and the cases that use this are about the rollback
/// and not about that store, so the version is written back first. The refusal itself is the
/// subject of the case in `update.rs` that rolls back over the attention store at version 16. A
/// store that is not at version 16, or that holds a value naming `attention.receipt_uncertain`,
/// `attention.receipts_gap`, `attention.agent_waiting` or `attention.quiet_item`, which the release
/// before cannot read, fails here and is not written back.
///
/// Remove it when the release before lists the attention store at version 16.
fn put_the_attention_back(path: &Path, listed: i64) {
    use kr_attention::store::SCHEMA_VERSION;
    let connection = rusqlite::Connection::open(path).expect("the attention store");
    connection
        .busy_timeout(Duration::from_secs(10))
        .expect("a wait for the daemon's writes");
    let found: i64 = connection
        .query_row("SELECT version FROM attention_schema", [], |row| row.get(0))
        .expect("the version");
    assert_eq!(
        found, SCHEMA_VERSION,
        "the attention store records version {found}; only version {SCHEMA_VERSION} is written back to version {listed}"
    );
    // Every column of every table: an item, an acknowledgement or a client's preference may name a
    // rule, and a column is read as text whatever it holds.
    let tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
        .expect("the tables")
        .query_map([], |row| row.get(0))
        .expect("the table names")
        .collect::<Result<_, _>>()
        .expect("the names");
    let mut held: i64 = 0;
    for table in &tables {
        let columns: Vec<String> = connection
            .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
            .expect("the columns")
            .query_map([], |row| row.get(0))
            .expect("the column names")
            .collect::<Result<_, _>>()
            .expect("the names");
        for column in columns {
            for word in [
                "attention.receipt_uncertain",
                "attention.receipts_gap",
                "attention.agent_waiting",
                "attention.quiet_item",
            ] {
                held += connection
                    .query_row(
                        &format!(
                            "SELECT COUNT(*) FROM \"{table}\" \
                             WHERE instr(CAST(\"{column}\" AS TEXT), '{word}') > 0"
                        ),
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .expect("the count");
            }
        }
    }
    assert_eq!(
        held, 0,
        "the attention store holds {held} value(s) that name attention.receipt_uncertain or attention.receipts_gap, which a release that lists version {listed} cannot read, so its version is not written back"
    );
    connection
        .execute("UPDATE attention_schema SET version = ?1", [listed])
        .expect("the version is written back");
}

/// Writes `listed` as the version of the privacy record at `path`, and sets the moment and the
/// generation at which a change took effect (`effective_at_ms` and `effective_generation`) to NULL
/// in the same transaction, as the migration from version 1 leaves them: the release that lists
/// version 1 knows neither, and a record that a daemon of this build wrote after a change holds
/// both. A record that is not at version 2 fails here and is not written back.
///
/// Remove it when the release before lists the privacy record at version 2.
fn put_the_privacy_back(path: &Path, listed: i64) {
    use kr_controller::privacy::SCHEMA_VERSION;
    let mut connection = rusqlite::Connection::open(path).expect("the privacy record");
    connection
        .busy_timeout(Duration::from_secs(30))
        .expect("waits for the daemon's writes");
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .expect("the record is held for the write");
    let found: i64 = transaction
        .query_row("SELECT version FROM privacy_schema", [], |row| row.get(0))
        .expect("the version");
    assert_eq!(
        found, SCHEMA_VERSION,
        "the privacy record records version {found}; only version {SCHEMA_VERSION} is written back to version {listed}"
    );
    transaction
        .execute(
            "UPDATE privacy_record SET effective_at_ms = NULL, effective_generation = NULL",
            [],
        )
        .expect("the moment and the generation are emptied");
    transaction
        .execute("UPDATE privacy_schema SET version = ?1", [listed])
        .expect("the version is written back");
    transaction.commit().expect("both are written together");
}

/// The version of an attention store that holds a value naming the receipt rule is not written back,
/// wherever in the store the value is: a key that an acknowledgement is recorded under names a rule.
#[test]
fn the_version_of_an_attention_store_that_holds_a_value_naming_the_receipt_rule_is_not_written_back()
 {
    use kr_attention::store::SCHEMA_VERSION;
    let directory = tempfile::tempdir().expect("a temporary directory");
    let store = directory.path().join("attention.sqlite3");
    let boot = kr_attention::time::BootMark::from_bytes([7; 16]);
    let reading = kr_attention::HostReading::new(boot, 0, 12 * 60 * 60 * 1_000, true);
    let unknown = |_: &kr_protocol::identity::ProcessStartIdentity| kr_attention::Liveness::Unknown;
    let opener = kr_attention::Claimant::new(
        kr_protocol::identity::ProcessStartIdentity::new(
            1,
            kr_protocol::identity::ProcessStartSource::LinuxProcStat,
            1_001,
        ),
        &unknown,
    );
    drop(kr_attention::Attention::open(&store, reading, &opener).expect("the store opens"));
    let version = || -> i64 {
        rusqlite::Connection::open(&store)
            .expect("the attention store")
            .query_row("SELECT version FROM attention_schema", [], |row| row.get(0))
            .expect("the version")
    };
    assert_eq!(
        version(),
        SCHEMA_VERSION,
        "an opened store is at the version this build writes"
    );

    // A store that holds no such value is written back: the control.
    let control = directory.path().join("control.sqlite3");
    std::fs::copy(&store, &control).expect("a copy of the store");
    put_the_attention_back(&control, SCHEMA_VERSION - 1);
    assert_eq!(
        rusqlite::Connection::open(&control)
            .expect("the copy")
            .query_row("SELECT version FROM attention_schema", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("the version"),
        SCHEMA_VERSION - 1,
        "a store that holds no value naming the receipt rule is written back to the version before"
    );

    for (word, what) in [
        ("attention.receipt_uncertain", "the receipt rule"),
        ("attention.receipts_gap", "the results gap rule"),
        ("attention.agent_waiting", "the waiting agent rule"),
        ("attention.quiet_item", "the quiet link item rule"),
    ] {
        let held = directory.path().join(format!("{word}.sqlite3"));
        std::fs::copy(&store, &held).expect("a copy of the store");
        rusqlite::Connection::open(&held)
            .expect("the copy")
            .execute(
                "INSERT INTO attention_item_acks (actor, key, revision, at_ms)
                 VALUES ('someone', ?1, 1, 1)",
                [format!("{word}|a")],
            )
            .expect("an acknowledgement that names the rule");
        let refused =
            std::panic::catch_unwind(|| put_the_attention_back(&held, SCHEMA_VERSION - 1));
        assert!(
            refused.is_err(),
            "the version is not written back while the store holds a value that names {what}"
        );
        assert_eq!(
            rusqlite::Connection::open(&held)
                .expect("the copy")
                .query_row("SELECT version FROM attention_schema", [], |row| {
                    row.get::<_, i64>(0)
                })
                .expect("the version"),
            SCHEMA_VERSION,
            "the store is as it was found"
        );
    }
}

/// The version of an attention store that is not at 16 is not written back, whether it is below or
/// above 16.
#[test]
fn the_version_of_an_attention_store_that_is_not_at_16_is_not_written_back() {
    use kr_attention::store::SCHEMA_VERSION;
    let directory = tempfile::tempdir().expect("a temporary directory");
    let store = directory.path().join("attention.sqlite3");
    let boot = kr_attention::time::BootMark::from_bytes([7; 16]);
    let reading = kr_attention::HostReading::new(boot, 0, 12 * 60 * 60 * 1_000, true);
    let unknown = |_: &kr_protocol::identity::ProcessStartIdentity| kr_attention::Liveness::Unknown;
    let opener = kr_attention::Claimant::new(
        kr_protocol::identity::ProcessStartIdentity::new(
            1,
            kr_protocol::identity::ProcessStartSource::LinuxProcStat,
            1_001,
        ),
        &unknown,
    );
    drop(kr_attention::Attention::open(&store, reading, &opener).expect("the store opens"));
    let version_of = |path: &Path| -> i64 {
        rusqlite::Connection::open(path)
            .expect("the attention store")
            .query_row("SELECT version FROM attention_schema", [], |row| row.get(0))
            .expect("the version")
    };

    for at in [SCHEMA_VERSION - 1, SCHEMA_VERSION + 1] {
        let copy = directory.path().join(format!("at-{at}.sqlite3"));
        std::fs::copy(&store, &copy).expect("a copy of the store");
        rusqlite::Connection::open(&copy)
            .expect("the copy")
            .execute("UPDATE attention_schema SET version = ?1", [at])
            .expect("the copy");
        let refused =
            std::panic::catch_unwind(|| put_the_attention_back(&copy, SCHEMA_VERSION - 1));
        assert!(
            refused.is_err(),
            "the version is not written back while the store is at {at}"
        );
        let said = refused
            .unwrap_err()
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_default();
        assert!(
            said.contains(&format!("only version {SCHEMA_VERSION} is written back")),
            "the refusal names the one version that is written back"
        );
        assert_eq!(version_of(&copy), at, "the store is as it was found");
    }
}

/// Makes the privacy record at `path` as a daemon of this build leaves it after a change of privacy
/// mode took effect, at schema version `version`: generation 2, the mode off, changed at 1000 ms,
/// the change effective at 1500 ms in generation 2.
fn a_privacy_record_a_change_took_effect_in(path: &Path, version: i64) {
    let connection = rusqlite::Connection::open(path).expect("the record");
    connection
        .execute_batch(
            "CREATE TABLE privacy_schema (version INTEGER NOT NULL);
             CREATE TABLE privacy_record (
                 id INTEGER PRIMARY KEY CHECK (id = 0),
                 generation INTEGER NOT NULL,
                 enabled INTEGER NOT NULL,
                 changed_at_ms INTEGER NOT NULL,
                 effective_at_ms INTEGER,
                 effective_generation INTEGER
             );
             INSERT INTO privacy_record
                 (id, generation, enabled, changed_at_ms, effective_at_ms, effective_generation)
             VALUES (0, 2, 0, 1000, 1500, 2);",
        )
        .expect("a record a change has taken effect in");
    connection
        .execute(
            "INSERT INTO privacy_schema (version) VALUES (?1)",
            [version],
        )
        .expect("the version");
}

/// KR-REQ-26.10, KR-REQ-15.20: a privacy record that holds the moment a change of privacy mode took
/// effect and its generation, put back to the version the release before lists, holds neither and
/// is at that version, as a record the migration from version 1 has just made is; the rest of the
/// record is as it was.
#[test]
fn a_privacy_record_put_back_to_the_release_before_holds_no_moment_and_no_generation_of_a_change() {
    use kr_controller::privacy::{PRIVACY_RECORD, SCHEMA_VERSION};
    let directory = tempfile::tempdir().expect("a temporary directory");
    let record = directory.path().join(PRIVACY_RECORD);
    a_privacy_record_a_change_took_effect_in(&record, SCHEMA_VERSION);

    put_the_privacy_back(&record, SCHEMA_VERSION - 1);

    let connection = rusqlite::Connection::open(&record).expect("the record");
    let version: i64 = connection
        .query_row("SELECT version FROM privacy_schema", [], |row| row.get(0))
        .expect("the version");
    assert_eq!(
        version,
        SCHEMA_VERSION - 1,
        "the record is at the version the release before lists"
    );
    let (effective_at, effective_generation): (Option<i64>, Option<i64>) = connection
        .query_row(
            "SELECT effective_at_ms, effective_generation FROM privacy_record WHERE id = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("the record's change");
    assert_eq!(
        (effective_at, effective_generation),
        (None, None),
        "the moment and the generation are empty"
    );
    let rest: (i64, i64, i64) = connection
        .query_row(
            "SELECT generation, enabled, changed_at_ms FROM privacy_record WHERE id = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("the rest of the record");
    assert_eq!(rest, (2, 0, 1000), "the rest of the record is as it was");
}

/// KR-REQ-26.10, KR-REQ-15.20: the version of a privacy record that is not at 2 is not written back,
/// whether it is below or above 2, and the record is as it was found.
#[test]
fn the_version_of_a_privacy_record_that_is_not_at_2_is_not_written_back() {
    use kr_controller::privacy::{PRIVACY_RECORD, SCHEMA_VERSION};
    let directory = tempfile::tempdir().expect("a temporary directory");
    for at in [SCHEMA_VERSION - 1, SCHEMA_VERSION + 1] {
        let record = directory.path().join(format!("at-{at}-{PRIVACY_RECORD}"));
        a_privacy_record_a_change_took_effect_in(&record, at);
        let refused =
            std::panic::catch_unwind(|| put_the_privacy_back(&record, SCHEMA_VERSION - 1));
        assert!(
            refused.is_err(),
            "the version is not written back while the record is at {at}"
        );
        let said = refused
            .unwrap_err()
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_default();
        assert!(
            said.contains(&format!("only version {SCHEMA_VERSION} is written back")),
            "the refusal names the one version that is written back"
        );
        let found: (i64, Option<i64>, Option<i64>) = rusqlite::Connection::open(&record)
            .expect("the record")
            .query_row(
                "SELECT (SELECT version FROM privacy_schema), effective_at_ms, effective_generation
                 FROM privacy_record WHERE id = 0",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("the record's version and change");
        assert_eq!(
            found,
            (at, Some(1500), Some(2)),
            "the record is as it was found"
        );
    }
}

/// KR-REQ-26.10, KR-REQ-26.08: a rollback to the release before goes on while only its session is
/// live, and waits, exit 9, naming the session, while a session of this release is live.
///
/// The registry, the attention store and the privacy record are at versions under this release's
/// daemon that the release before does not read, so a rollback to it is refused
/// (`a_rollback_to_the_release_before_is_refused_for_the_registry_it_cannot_read` and the rollback
/// cases of `update.rs`). This case asks about sessions and `host.info`, not about those stores, so
/// it puts each back to the version the release before lists before the first rollback; the
/// rollback that waits leaves them there.
///
/// The two releases also read each other's `host.info`: the release before's own `kr` reads the
/// answer of this release's daemon, and this release reads the answer of the release before's
/// daemon; each says where privacy mode stands, and `privacy.status` reports it as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_to_the_release_before_goes_on_beside_its_session_and_waits_for_one_of_this_release()
 {
    let updated = Updated::new().await;
    let host = &updated.host;

    // This release's daemon tells where privacy mode stands, and the release before's `kr`, whose
    // command reads only `host.info`, reads the answer and says what it holds.
    assert_eq!(
        host_info_of(host).await.privacy.map(|state| (
            state.enabled,
            state.generation.get(),
            state.changing
        )),
        Some((false, 0, false)),
        "this release's daemon says where privacy mode stands"
    );
    assert_eq!(
        registry_version_of(host),
        kr_controller::registry::SCHEMA_VERSION,
        "the update brought the registry to the version this release writes"
    );
    let output = host.run(&updated.kr_before(), &["--json", "host", "machine"]);
    assert!(
        output.status.success(),
        "the release before's kr reads this release's host.info: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // A session of this release: the older release's daemon does not retain its level.
    let (display, session_now) = host.new_session(&updated.kr_now());
    let worker_now = host.worker_process(session_now);
    updated.puts_the_stores_back_for_the_release_before();
    let written = updated.listed_by_the_release_before("registry");
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(9),
        "a rollback waits for a session of this release: {said}"
    );
    let message = said["message"].as_str().unwrap_or_default().to_owned();
    assert!(
        message.contains(&format!(
            "session {display} runs kr-worker/{}",
            updated.two.name()
        )),
        "{said}"
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.two.name().clone()),
        "nothing was switched"
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.two.name()),
        "the daemon this release started is serving again"
    );
    host.close(&updated.kr_now(), &display);
    host.worker_ended(&worker_now).await;

    // With only the release before's session live the rollback goes on.
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.one.name().clone())
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    // The release before's daemon says where privacy mode stands in `host.info` too, and reports it
    // under `privacy.status`, which is what a device that manages the host asks of it.
    assert_eq!(
        host_info_of(host).await.privacy.map(|state| (
            state.enabled,
            state.generation.get(),
            state.changing
        )),
        Some((false, 0, false)),
        "the release before's daemon says where privacy mode stands"
    );
    assert_eq!(
        registry_version_of(host),
        written,
        "the release before opens the registry as found, at the version it writes"
    );
    {
        let endpoint = host
            .tree
            .environment()
            .controller_endpoint()
            .expect("an endpoint");
        let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .expect("reaches the daemon");
        let report: kr_protocol::privacy::PrivacyReport = client
            .request(
                Method::PrivacyStatus,
                &kr_protocol::privacy::PrivacyStatusParams {},
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the release before's daemon reports privacy mode")
            .to_typed()
            .expect("this release reads the report");
        assert!(!report.enabled);
    }
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// What the registry file holds that a refused rollback must leave as it is: its version, the text
/// of every table and index, and every device row.
fn registry_as_it_stands(host: &Host) -> (i64, Vec<String>, Vec<Vec<rusqlite::types::Value>>) {
    let connection = rusqlite::Connection::open_with_flags(
        host.tree.environment().registry_database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("the registry opens");
    connection
        .busy_timeout(Duration::from_secs(30))
        .expect("waits for the daemon's writes");
    let version = connection
        .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
        .expect("a version");
    let schema = connection
        .prepare("SELECT COALESCE(sql, name) FROM sqlite_master ORDER BY type, name")
        .expect("the schema")
        .query_map([], |row| row.get(0))
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("every row");
    let mut statement = connection
        .prepare("SELECT * FROM network_devices ORDER BY device_id")
        .expect("the device rows");
    let columns = statement.column_count();
    let devices = statement
        .query_map([], |row| {
            (0..columns).map(|column| row.get(column)).collect()
        })
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("every row");
    (version, schema, devices)
}

/// This release writes the registry at a version that the release before does not read. A host
/// that was updated cannot go back to it: the update check reads the registry's version, refuses
/// the switch before it stops anything, and names the store and the versions the release before
/// reads. The refusal changes nothing: the registry is as it was, the current release is still
/// this one, and its daemon serves.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_to_the_release_before_is_refused_for_the_registry_it_cannot_read() {
    let updated = Updated::new().await;
    let host = &updated.host;
    let before = registry_as_it_stands(host);
    assert_eq!(
        before.0,
        kr_controller::registry::SCHEMA_VERSION,
        "the update brought the registry to the version this release writes"
    );

    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "the rollback is refused: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let message = said["message"].as_str().unwrap_or_default().to_owned();
    assert!(
        message.contains("was not made")
            && message.contains("no store was brought forward")
            && message.contains("registry")
            && message.contains(&format!(
                "schema version {}",
                kr_controller::registry::SCHEMA_VERSION
            ))
            && message.contains("reads versions"),
        "the refusal names the registry, its version and what the release before reads: {said}"
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.two.name().clone()),
        "nothing was switched"
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.two.name()),
        "the daemon of this release serves"
    );
    assert_eq!(
        registry_as_it_stands(host),
        before,
        "the refusal leaves the registry as it was"
    );
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// This release writes the plugin catalogue, the change-set store and the workflow journal at
/// versions that the release before does not read, and that release lists no read-through for any
/// of the three. A host that was updated cannot go back to it: the update check reads each version,
/// refuses the switch before it stops anything, and names each store, the version it records and
/// what the release before reads. The refusal changes nothing: the three stores are as they were,
/// the current release is still this one, and its daemon serves.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_to_the_release_before_is_refused_for_the_catalogue_the_change_sets_and_the_workflows()
 {
    let updated = Updated::new().await;
    let host = &updated.host;
    let before = catalogue_changesets_and_workflows_versions_of(host);
    assert_eq!(
        before,
        (
            kr_plugin_catalogue::db::UNMARKED_SCHEMA_VERSION,
            kr_changeset::store::SCHEMA_VERSION,
            i64::from(kr_automation::store::WORKFLOW_BASE_SCHEMA_VERSION)
        ),
        "the update brought each store to the version this release writes"
    );

    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "the rollback is refused: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let message = said["message"].as_str().unwrap_or_default().to_owned();
    assert!(
        message.contains("was not made") && message.contains("no store was brought forward"),
        "the refusal says that no switch was made and no store was brought forward: {said}"
    );
    let (_, stores) = message
        .split_once("as they are: ")
        .unwrap_or_else(|| panic!("the refusal lists the stores it cannot read: {said}"));
    for (store, version) in [
        ("catalogue", before.0),
        ("changesets", before.1),
        ("workflows", before.2),
    ] {
        let sentence = stores
            .split("; ")
            .find(|sentence| sentence.starts_with(&format!("{store} of environment ")))
            .unwrap_or_else(|| panic!("the refusal names the {store}: {said}"));
        assert!(
            sentence.contains(&format!("records schema version {version},"))
                && sentence.contains("reads versions"),
            "the refusal names the {store}, its version and what the release before reads: {sentence}"
        );
    }
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.two.name().clone()),
        "nothing was switched"
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.two.name()),
        "the daemon of this release serves"
    );
    assert_eq!(
        catalogue_changesets_and_workflows_versions_of(host),
        before,
        "the refusal leaves the three stores as they were"
    );
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// KR-REQ-26.10: a session of this release whose journal holds a name for the application in its
/// foreground is read by the release before, once the session has closed and the host has been
/// rolled back to it: the archive of that release reads the summary row, which keeps the shape every
/// release reads, and shows the session as it did before, with no application. This release shows
/// a closed session no application either, whatever its journal holds: the application is what is in
/// the foreground of a session, and a closed session has none.
///
/// A worker clears the application when its session closes, so the journal is written the way a
/// worker that did not would write it, through the worker's own journal, once the session's worker
/// has ended.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_session_naming_an_application_is_read_by_the_release_before_after_a_rollback() {
    let updated = Updated::new().await;
    let host = &updated.host;
    let (display, session_id) = host.new_session(&updated.kr_now());
    let worker = host.worker_process(session_id);
    host.close(&updated.kr_now(), &display);
    host.worker_ended(&worker).await;

    let path = host.tree.environment().journal_database(session_id);
    {
        let mut journal = kr_worker::journal::Journal::open_existing(&path)
            .expect("the journal of the session this release's worker ran");
        let mut summary = journal
            .read_session(session_id)
            .expect("the journal reads")
            .expect("the worker recorded what the session was");
        assert_eq!(summary.application, None);
        summary.application = Some("Claude Code".to_owned());
        journal
            .record_session(&summary)
            .expect("the journal takes the application");
        assert_eq!(
            journal
                .read_session(session_id)
                .expect("the journal reads")
                .expect("the session")
                .application
                .as_deref(),
            Some("Claude Code"),
            "this release's journal reads the application back"
        );
    }

    // This release's daemon shows the closed session with no application, though the journal holds
    // one.
    let endpoint = host
        .tree
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .expect("reaches the daemon");
    let read: kr_protocol::session::SessionReadResult = client
        .request(
            Method::SessionRead,
            &kr_protocol::session::SessionReadParams { session_id },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("session.read answers")
        .to_typed()
        .expect("this release reads the answer");
    assert_eq!(
        read.session.application, None,
        "this release's daemon shows a closed session no application"
    );
    drop(client);

    // And the release before's daemon reads the same journal after the rollback: the summary row
    // keeps the shape it reads, so the session shows as it did, with its shell and directory.
    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let read = host.run(&updated.kr_before(), &["--json", "status", &display]);
    assert!(
        read.status.success(),
        "the release before's kr status: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let read: Value = serde_json::from_slice(&read.stdout).expect("a document");
    assert_eq!(read["session_id"], session_id.to_string(), "{read}");
    assert_eq!(read["state"], "closed", "{read}");
    // What only the summary row holds: the shell the session ran and where it ran it. A summary the
    // release before could not read would be rebuilt from the closure and hold neither.
    assert_eq!(read["shell"], "/bin/sh", "{read}");
    assert_eq!(
        read["cwd"],
        host.tree.root().display().to_string(),
        "{read}"
    );
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// Enrols the host of `updated` in an organisation on the confirmation of the owner's device and
/// applies the policy the organisation signed, which states `list` as its adapters. Returns the
/// organisation and the file the host keeps the applied policies in.
async fn enrolled_with_a_policy(
    updated: &Updated,
    list: Option<&[&str]>,
) -> (kr_protocol::ids::OrganisationId, PathBuf) {
    use kr_protocol::confirmation::ConfirmationSubject;
    use kr_protocol::organisation::{
        OrganisationEnrolParams, OrganisationEnrolResult, OrganisationListParams,
        OrganisationListResult, OrganisationPolicyApplyParams, OrganisationPolicyApplyResult,
    };

    const DAY_MS: u64 = 24 * 60 * 60 * 1000;
    let host = &updated.host;
    let endpoint = host
        .tree
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let environment_id = host.tree.environment_id();
    let door = door::Door::pair_the_first_owner(&endpoint, environment_id).await;

    let now = kr_ipc::now_ms().get();
    let mut organisation = organisation_support::Organisation::new(0x21, now - 2 * DAY_MS);
    organisation.rotate(now - DAY_MS);
    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .expect("reaches the daemon");
    let enrol = OrganisationEnrolParams {
        authority: organisation.authority(now - 1_000),
    };
    pairing::confirm_subject(
        environment_id,
        &mut client,
        ConfirmationSubject::EnrolOrganisation(Box::new(enrol.clone())),
        &pairing::Signer::OwnerDevice(&door.keys),
    )
    .await
    .expect("the owner's device confirms the chain");
    let _: OrganisationEnrolResult = pairing::mutate_as(
        environment_id,
        &mut client,
        kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
        Method::OrganisationEnrol,
        &enrol,
    )
    .await
    .expect("the host enrols");
    let applied: OrganisationPolicyApplyResult = pairing::mutate_as(
        environment_id,
        &mut client,
        kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
        Method::OrganisationPolicyApply,
        &OrganisationPolicyApplyParams {
            policy: organisation.policy(2, 1, list, now),
            authority: Nullable::null(),
        },
    )
    .await
    .expect("the host applies the organisation's policy");
    assert_eq!(
        applied
            .effective_adapter_allowlist
            .0
            .map(|stated| stated.len()),
        list.map(<[&str]>::len)
    );
    let listed: OrganisationListResult = pairing::read(
        &mut client,
        Method::OrganisationList,
        &OrganisationListParams::default(),
    )
    .await
    .expect("the owner reads what the host holds");
    assert_eq!(listed.enrolments.len(), 1);
    let store = host
        .tree
        .environment()
        .state_dir()
        .join("organisation-policy.json");
    assert!(store.is_file(), "the policy is kept in its store");
    (organisation.organisation_id, store)
}

/// KR-REQ-26.10, KR-REQ-26.08, KR-REQ-18.06: a release whose manifest names no store for the
/// policies applied for organisations would admit every adapter, so the update check refuses a
/// rollback to it while an organisation's policy states an adapter list. The refusal names the
/// organisation, with nothing switched and the daemon serving again. The way through is the
/// withdrawal from the organisation, which needs no confirmation; after it the rollback goes on.
///
/// A package manager has put these releases here: its name is in a file beside the record, and the
/// rollback leaves it where it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_that_would_lift_an_organisations_adapter_list_is_refused_until_the_host_leaves_it()
 {
    let updated = Updated::start_on(
        previous(),
        Setup {
            network: true,
            without_the_organisation_store: true,
            ..Setup::default()
        },
    )
    .await;
    let host = &updated.host;
    let (organisation_id, store) =
        enrolled_with_a_policy(&updated, Some(&["kalareach/codex"])).await;

    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a rollback that would lift the list is refused: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let message = said["message"].as_str().unwrap_or_default().to_owned();
    assert!(
        message.contains(&organisation_id.to_string())
            && message.contains("kr organisation withdraw"),
        "the refusal names the organisation and the way through: {said}"
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.two.name().clone()),
        "nothing was switched"
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.two.name()),
        "the daemon the rollback stopped serves again"
    );
    assert!(store.is_file(), "the refusal leaves the store alone");

    let (output, said) = host.kr_json(&[
        "organisation",
        "withdraw",
        &organisation_id.to_string(),
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "the withdrawal needs no confirmation: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!store.exists(), "the list went with the enrolment");

    // The refused rollback stopped the daemon of this release and started it again, which brought
    // the stores forward again: each that is above the version the release before lists goes back
    // to it once more.
    updated.puts_the_stores_back_for_the_release_before();
    std::fs::write(host.store.root().join("installer"), "homebrew\n").expect("the installer file");
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.one.name().clone())
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    assert!(
        host.store.root().join("installer").is_file(),
        "the package manager's name is where it was after the rollback"
    );
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// KR-REQ-26.10, KR-REQ-09.22: the release before does not read the owner's limits, and refuses a
/// configuration document that names them whole, so a rollback to it is refused while the file
/// does, and then while the copy the daemon accepted does. Each refusal names where the member is
/// and the way through: the file put right, and `kr doctor` run with the daemon serving, which
/// accepts it. After that the rollback goes on and the release before serves.
///
/// The document names the limits under the version the release before lists, as one that was
/// written by hand does: this release reads that as a document at its own version.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_to_the_release_before_is_refused_while_the_owners_limits_are_set_in_the_file_or_the_copy()
 {
    let updated = Updated::start_on(previous(), Setup::default()).await;
    let host = &updated.host;
    let listed = updated.listed_by_the_release_before("configuration");
    let document = kr_worker::config::document_path(&host.tree.environment());
    let setting = format!(
        "{{\"version\": {listed}, \"ceilings\": {{\"limits\": {{\"outstanding_mutations\": 8}}}}}}"
    );
    let refused_rollback = |what: &str| {
        let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{what}: {said} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        said["message"].as_str().unwrap_or_default().to_owned()
    };

    // The file sets the limits.
    updated.puts_the_stores_back_for_the_release_before();
    std::fs::create_dir_all(document.parent().expect("the document has a directory"))
        .expect("the state directory");
    kr_ipc::paths::write_owner_only_file(&document, setting.as_bytes()).expect("the document");
    let message = refused_rollback("a file that sets the limits");
    for part in [
        document.display().to_string(),
        "sets limits (ceilings.limits)".to_owned(),
        updated.one.name().to_string(),
        "run `kr doctor` with the control daemon running".to_owned(),
    ] {
        assert!(message.contains(&part), "{part}: {message}");
    }
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.two.name().clone()),
        "nothing was switched"
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.two.name()),
        "the daemon the rollback stopped serves again"
    );

    // The file put right. The daemon that started again accepted it as it was, so the registry's
    // copy sets the limits still.
    configure_the_host(host, &updated.one, None, false);
    updated.puts_the_stores_back_for_the_release_before();
    let message = refused_rollback("a copy that sets the limits");
    for part in [
        "records an accepted configuration that sets limits (ceilings.limits)".to_owned(),
        host.tree
            .environment()
            .registry_database()
            .display()
            .to_string(),
        "the control daemon would not start".to_owned(),
    ] {
        assert!(message.contains(&part), "{part}: {message}");
    }

    // The daemon accepts the file, and the copy goes with the member.
    let (output, said) = host.kr_json(&["--json", "doctor"]);
    assert!(
        output.status.success(),
        "kr doctor: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.one.name().clone())
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// KR-REQ-26.10, KR-REQ-26.08: a policy that states no adapter list lifts nothing, so a rollback to
/// a release whose manifest names no store for the policies goes on while the host keeps the
/// policy, and the file the policy is kept in stays on disk.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_goes_on_while_an_applied_policy_states_no_list_and_leaves_its_store() {
    let updated = Updated::start_on(
        previous(),
        Setup {
            network: true,
            without_the_organisation_store: true,
            ..Setup::default()
        },
    )
    .await;
    let host = &updated.host;
    let (_, store) = enrolled_with_a_policy(&updated, None).await;

    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    assert!(store.is_file(), "the rollback leaves the store alone");
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// KR-REQ-26.10, KR-REQ-26.08: the release before reads the store the host keeps the applied
/// policies in, so a rollback to it goes on while a policy states an adapter list, and its daemon
/// puts the list in force again: the rollback lifts nothing. The release's own `kr` shows the
/// policy and the list the daemon holds, and the store this release wrote is still on disk.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_to_a_release_that_reads_the_organisation_store_goes_on_with_the_list_in_force()
{
    let updated = Updated::on_the_network().await;
    let host = &updated.host;
    let (_, store) = enrolled_with_a_policy(&updated, Some(&["kalareach/codex"])).await;

    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "a rollback to a release that reads the store goes on: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.one.name().clone())
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    assert!(
        store.is_file(),
        "the store stays where this release wrote it"
    );

    let output = host.run(&updated.kr_before(), &["--json", "organisation", "list"]);
    assert!(
        output.status.success(),
        "the release before's kr lists the organisations: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let said: Value = serde_json::from_slice(&output.stdout).expect("a document");
    let listed = json!(["kalareach/codex"]);
    let enrolments = said["enrolments"].as_array().expect("a list of enrolments");
    assert_eq!(enrolments.len(), 1, "{said}");
    assert_eq!(
        enrolments[0]["organisation_policy_revision"], "1",
        "the release before applies the policy: {said}"
    );
    assert_eq!(
        enrolments[0]["adapter_allowlist"], listed,
        "and the list the policy states: {said}"
    );
    assert_eq!(
        said["effective_adapter_allowlist"], listed,
        "which its daemon puts in force: {said}"
    );
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// A mutation's expected-state evidence for a method that needs none.
#[derive(serde::Serialize)]
struct Empty {}

/// Adds host events to a session's journal through a connection of the test's own, as a worker's
/// other writer would, and leaves the worker to find them.
fn insert_host_events(journal: &Path, rows: &[(String, String)]) {
    let connection = rusqlite::Connection::open(journal).expect("opens the session's journal");
    let at = i64::try_from(kr_ipc::now_ms().get()).expect("a time that fits");
    for (kind, detail) in rows {
        connection
            .execute(
                "INSERT INTO host_events (kind, detail, output_cursor, recorded_at_ms) \
                 VALUES (?1, ?2, 0, ?3)",
                rusqlite::params![kind, detail, at],
            )
            .expect("the journal takes the row");
    }
}

/// The columns of a table of a session's journal that say where in the order of a boot a row was
/// decided, each as its name and declared type, read through a connection that writes nothing.
fn evidence_columns(journal: &Path, table: &str) -> Vec<String> {
    let connection =
        rusqlite::Connection::open_with_flags(journal, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("opens the session's journal");
    let mut statement = connection
        .prepare(
            "SELECT name || ' ' || type FROM pragma_table_info(?1)
             WHERE name LIKE 'produced_%' ORDER BY cid",
        )
        .expect("prepares");
    statement
        .query_map([table], |row| row.get::<_, String>(0))
        .expect("reads")
        .collect::<std::result::Result<Vec<_>, _>>()
        .expect("the columns")
}

/// Where the attention store has read one source of a session's journal to, through a connection
/// that writes nothing: `None` when the store holds no position for the source.
fn store_position_of(store: &Path, session_id: SessionId, source: &str) -> Option<u64> {
    let connection =
        rusqlite::Connection::open_with_flags(store, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("opens the attention store");
    match connection.query_row(
        "SELECT sequence FROM attention_consumed WHERE origin = ?1 AND source = ?2",
        rusqlite::params![session_id.to_string(), source],
        |row| row.get::<_, i64>(0),
    ) {
        Ok(sequence) => Some(u64::try_from(sequence).expect("a position that is not negative")),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(error) => panic!("the attention store is read: {error}"),
    }
}

/// The sequence of the last row of a session's question feed, through a connection that writes
/// nothing.
fn question_feed_head(journal: &Path) -> u64 {
    let connection =
        rusqlite::Connection::open_with_flags(journal, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("opens the session's journal");
    let head: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM question_events",
            [],
            |row| row.get(0),
        )
        .expect("reads the head of the question feed");
    u64::try_from(head).expect("a head that is not negative")
}

/// The two evidence cells of one row of one of a session's event tables, the boot's identity and
/// the reading, through a connection that writes nothing: `None` when either cell is NULL.
fn stamp_at(journal: &Path, table: &str, sequence: u64) -> Option<(Vec<u8>, i64)> {
    let connection =
        rusqlite::Connection::open_with_flags(journal, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("opens the session's journal");
    let (epoch, reading): (Option<Vec<u8>>, Option<i64>) = connection
        .query_row(
            &format!(
                "SELECT produced_boot_epoch, produced_boot_ms FROM {table} WHERE sequence = ?1"
            ),
            [i64::try_from(sequence).expect("a sequence that fits")],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("reads the row");
    epoch.zip(reading)
}

/// The two cells that a stamp of the order counter at `reading_ms` is stored in, as the one
/// helper that makes a stamp makes it.
fn stored_stamp(reading_ms: u64) -> (Vec<u8>, i64) {
    (
        kr_worker::testing::ORDER_STAMP_BOOT_EPOCH
            .to_be_bytes()
            .to_vec(),
        i64::try_from(reading_ms).expect("a reading that fits"),
    )
}

/// Asks a question in a session's journal as a worker of this release does, through the question
/// ledger that lives in the journal's own file, and returns what it asked.
fn ask_in_the_journal(journal: &Path, session_id: SessionId) -> String {
    let questions = kr_worker::questions::Questions::open(
        Some(journal),
        session_id,
        kr_protocol::ids::SessionEpoch::V1,
    )
    .expect("the question ledger opens in the session's journal");
    let source = kr_worker::questions::VerifiedSource {
        process: kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        executable: Some("a-test-agent".to_owned()),
        session_member: true,
        ancestry: true,
        launch_channel: false,
        connection_id: kr_protocol::ids::ConnectionId::new(kr_protocol::scalars::Uuid::from_bytes(
            [4; 16],
        )),
    };
    let params = kr_protocol::question::QuestionCreateParams {
        session_id,
        request_id: "rollback-1".to_owned(),
        agent_name: Nullable::some("a test agent".to_owned()),
        context: "The release is being rolled back.".to_owned(),
        question: "Which branch first?".to_owned(),
        kind: kr_protocol::question::QuestionKind::Confirm,
        choices: Vec::new(),
        requested_expiry_ms: Nullable::null(),
        wait_ms: Nullable::null(),
    };
    questions
        .create(
            &source,
            &params,
            kr_worker::questions::Now {
                utc_ms: kr_ipc::now_ms(),
                boot_ms: kr_ipc::clock::boot_elapsed_ms(),
            },
            kr_worker::testing::order_stamp(0),
        )
        .expect("the question is created");
    params.question
}

/// Raises, in a session of this build whose worker is live, the work its journal leaves for the
/// attention inbox, and returns the question asked and the inbox the daemon lists once it holds all
/// three items. The question is asked first and its item stands before the host events of an agent
/// turn that ended and a command that failed go in, because a page of the worker can span two
/// commits: the question's item is then the first the store takes. Both event tables of the
/// journal are checked for the two evidence columns, and every row of both is given them filled.
async fn this_build_raises_the_work_of_a_session(
    endpoint: &kr_ipc::paths::Endpoint,
    journal: &Path,
    session_id: SessionId,
) -> (String, kr_protocol::attention::AttentionReadResult) {
    use kr_protocol::attention::{AttentionReadResult, AttentionRule};
    let raised = |inbox: &AttentionReadResult, rule: AttentionRule| {
        inbox.items.iter().any(|item| item.rule == rule)
    };
    let asked = ask_in_the_journal(journal, session_id);
    until(
        "the daemon of this release to raise the question's item",
        || async {
            let inbox = read_inbox_here(endpoint, session_id).await?;
            raised(&inbox, AttentionRule::PendingInput).then_some(())
        },
    )
    .await;
    record_what_this_release_records_of_a_session_s_work(journal);
    let live = until("the daemon of this release to raise the work", || async {
        let inbox = read_inbox_here(endpoint, session_id).await?;
        (raised(&inbox, AttentionRule::ReviewReady)
            && raised(&inbox, AttentionRule::CommandFailed)
            && raised(&inbox, AttentionRule::PendingInput))
        .then_some(inbox)
    })
    .await;
    // The question's item stood before the host events existed, so it is the first the store
    // took, and the two items listed after it were taken after.
    let revision_of = |rule: AttentionRule| {
        live.items
            .iter()
            .find(|item| item.rule == rule)
            .map(|item| item.revision.get())
            .expect("the item is listed")
    };
    let question_revision = revision_of(AttentionRule::PendingInput);
    assert!(
        question_revision < revision_of(AttentionRule::ReviewReady)
            && question_revision < revision_of(AttentionRule::CommandFailed),
        "the question's item was taken before the host events' items: {live:?}"
    );
    // The journal this build's worker made holds the two evidence columns, as nullable columns of
    // the tables the release before reads by name, and the rows then carry them filled.
    let columns = ["produced_boot_epoch BLOB", "produced_boot_ms INTEGER"];
    assert_eq!(
        evidence_columns(journal, "host_events"),
        columns,
        "the host events of the journal have both columns"
    );
    assert_eq!(
        evidence_columns(journal, "question_events"),
        columns,
        "and so does the question feed"
    );
    (asked, live)
}

/// The attention inbox of one session as a paired device reads it, when it can be read.
async fn read_inbox_through(
    session: &kr_client::session::Session,
    session_id: SessionId,
) -> Option<kr_protocol::attention::AttentionReadResult> {
    session
        .read(
            Method::AttentionRead,
            &kr_protocol::attention::AttentionReadParams {
                session_id: Nullable::some(session_id),
                include_acknowledged: true,
                max_items: U64::new(50),
                after: Nullable::null(),
            },
        )
        .await
        .ok()
}

/// The attention inbox of one session as the owner at this machine reads it, when it can be read.
async fn read_inbox_here(
    endpoint: &kr_ipc::paths::Endpoint,
    session_id: SessionId,
) -> Option<kr_protocol::attention::AttentionReadResult> {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .ok()?;
    client
        .request(
            Method::AttentionRead,
            &kr_protocol::attention::AttentionReadParams {
                session_id: Nullable::some(session_id),
                include_acknowledged: true,
                max_items: U64::new(50),
                after: Nullable::null(),
            },
        )
        .await
        .ok()?
        .ok()?
        .to_typed()
        .ok()
}

/// The readings of the order counter that the helper below stamps its two rows with.
const TURN_READING: u64 = 3;
const COMMAND_READING: u64 = 4;

/// Records in a session's journal what a worker of this release records for an agent turn that
/// ended and a command that failed, through the journal's own writer, which stores the stamp of
/// each beside the row.
fn record_what_this_release_records_of_a_session_s_work(journal: &Path) {
    let mut journal =
        kr_worker::journal::Journal::open_existing(journal).expect("opens the session's journal");
    journal
        .record_session_event(
            &kr_protocol::attention::SessionEventNotice::TurnCompleted {
                turn_id: kr_protocol::ids::AgentTurnId::new("turn-1").expect("an identifier"),
            },
            0,
            kr_ipc::now_ms(),
            Some(kr_worker::testing::order_stamp(TURN_READING)),
        )
        .expect("the turn is recorded");
    journal
        .record_session_event(
            &kr_protocol::attention::SessionEventNotice::CommandCompleted {
                exit_status: U64::new(3),
            },
            0,
            kr_ipc::now_ms(),
            Some(kr_worker::testing::order_stamp(COMMAND_READING)),
        )
        .expect("the command is recorded");
}

/// KR-REQ-26.06, KR-REQ-23.34, KR-REQ-20.23, KR-ACC-035, KR-REQ-18.01: a device paired with the
/// updated host's daemon over the network, as a phone is, meets the worker of the release before
/// through the new daemon. The daemon lists the session, reads it, its description, and its
/// attention inbox at the worker's level, which holds a notification that worker recorded after
/// the rows of an agent turn that ended and a command that failed, and so an item for each of
/// them, and it reads the launch surface the worker serves, and closes the session for the device,
/// answering with what the worker answered; the worker is the process it was throughout.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_at_the_door_of_the_updated_host_meets_the_worker_of_the_release_before() {
    use kr_protocol::describe::{SessionDescribeParams, SessionDescribeResult};
    use kr_protocol::session::{
        SessionCloseParams, SessionCloseResult, SessionListParams, SessionListResult,
        SessionReadParams, SessionReadResult,
    };

    let updated = Updated::on_the_network_with_an_agent().await;
    let host = &updated.host;
    let door = door::Door::pair_the_first_owner(
        &host
            .tree
            .environment()
            .controller_endpoint()
            .expect("an endpoint"),
        host.tree.environment_id(),
    )
    .await;
    let session = &door.session;
    let session_id = updated.session_id;

    let listed: SessionListResult = session
        .read(
            Method::SessionList,
            &SessionListParams {
                environment_id: Nullable::null(),
                include_closed: false,
            },
        )
        .await
        .expect("the device lists the sessions");
    let summary = listed
        .sessions
        .iter()
        .find(|summary| summary.session_id == session_id)
        .unwrap_or_else(|| panic!("the session is listed: {listed:?}"));
    assert!(summary.closure.0.is_none(), "{summary:?}");

    let read: SessionReadResult = session
        .read(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the device reads the session");
    assert_eq!(read.session.session_id, session_id, "{read:?}");

    let described: SessionDescribeResult = session
        .read(
            Method::SessionDescribe,
            &SessionDescribeParams { session_id },
        )
        .await
        .expect("the device reads the description");
    assert_eq!(described.session_id, session_id, "{described:?}");

    // The attention inbox the daemon keeps for the session, built from what the worker reported.
    // The worker's journal then holds what a worker records of a session's own work, and a
    // notification after it. The worker of the release before reports all of it, so the inbox
    // gains the notification and an item for the turn that ended and for the command that failed,
    // and has no gap.
    let notices = |inbox: &kr_protocol::attention::AttentionReadResult| {
        inbox
            .items
            .iter()
            .filter(|item| item.rule == kr_protocol::attention::AttentionRule::ApplicationNotice)
            .count()
    };
    let before = read_inbox_through(session, session_id)
        .await
        .expect("the device reads the attention inbox");
    assert_eq!(
        notices(&before),
        0,
        "the control: the inbox holds no notification before the worker records one"
    );
    let journal = host.tree.environment().journal_database(session_id);
    record_what_this_release_records_of_a_session_s_work(&journal);
    insert_host_events(
        &journal,
        &[(
            "notification".to_owned(),
            "Normal: the build finished".to_owned(),
        )],
    );
    let attention = until(
        "the inbox to hold the notification the worker of the release before recorded",
        || async {
            let inbox = read_inbox_through(session, session_id).await?;
            (notices(&inbox) > 0).then_some(inbox)
        },
    )
    .await;
    assert!(attention.gaps.is_empty(), "{attention:?}");
    for rule in [
        kr_protocol::attention::AttentionRule::ReviewReady,
        kr_protocol::attention::AttentionRule::CommandFailed,
    ] {
        assert!(
            attention.items.iter().any(|item| item.rule == rule),
            "the work the worker records is an item of the inbox, as that worker reports it: {rule:?} in {attention:?}"
        );
    }

    // The launch surface is read of the worker, which serves it and states that it does, so the
    // daemon forwards the read and the device is given the surface. The read goes on a connection
    // of its own, as a phone's session screen does, because a connection that reads from a worker
    // ends with the worker's session.
    let screen = door.connect_again().await;
    assert!(
        matches!(
            screen
                .read_launch_surface(session_id)
                .await
                .expect("the read is answered"),
            kr_client::LaunchSurfaceRead::Served(_)
        ),
        "the worker of the release before serves the launch surface"
    );
    screen.close();

    // The worker is the process it was, and runs the release before.
    updated.the_worker_is_as_it_was().await;

    // The device closes the session, and the worker's own answer comes back through the daemon.
    let settled = session
        .mutate(
            Method::SessionClose,
            kr_protocol::envelope::ActionTarget {
                environment_id: host.tree.environment_id(),
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            None,
            &Empty {},
            &SessionCloseParams { session_id },
            kr_protocol::scalars::DurationMs::new(120_000),
        )
        .await
        .expect("the device closes the session");
    let closed: SessionCloseResult = settled
        .to_typed()
        .expect("the host answers with the closure the worker gave");
    assert_eq!(closed.session_id, session_id, "{closed:?}");
    host.worker_ended(&updated.worker).await;
    host.released(updated.one.name()).await;

    // The daemon keeps the closed session's record, with the worker's closure.
    let closed = until(
        "the closed session to be listed with its closure",
        || async {
            let listed: SessionListResult = session
                .read(
                    Method::SessionList,
                    &SessionListParams {
                        environment_id: Nullable::null(),
                        include_closed: true,
                    },
                )
                .await
                .ok()?;
            listed
                .sessions
                .into_iter()
                .find(|summary| summary.session_id == session_id && summary.closure.0.is_some())
        },
    )
    .await;
    assert!(closed.closure.0.is_some(), "{closed:?}");
}

/// KR-REQ-09.10, KR-REQ-26.06, KR-REQ-20.23: a mutation a paired device makes, which the daemon of
/// this release takes a remote dispatch lease for, is performed by the worker of the release
/// before.
///
/// That worker reads the lease: the frame the daemon sends it carries the lease and the daemon's
/// deadline, and the worker anchors both on its own clock. The device attaches to the session
/// through the updated daemon, and the worker, which is the process it was throughout, admits the
/// attachment.
#[tokio::test(flavor = "multi_thread")]
async fn a_mutation_of_a_paired_device_is_performed_by_the_worker_of_the_release_before_through_the_daemon_of_this_release()
 {
    use kr_protocol::attachment::{
        AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
    };
    use kr_protocol::scalars::CanonicalSet;
    use kr_protocol::session::Dimensions;

    let updated = Updated::on_the_network().await;
    let host = &updated.host;
    let owner = door::Door::pair_the_first_owner(
        &host
            .tree
            .environment()
            .controller_endpoint()
            .expect("an endpoint"),
        host.tree.environment_id(),
    )
    .await;
    let session_id = updated.session_id;

    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    let settled = owner
        .session
        .mutate(
            Method::SessionAttach,
            kr_protocol::envelope::ActionTarget {
                environment_id: host.tree.environment_id(),
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            None,
            &Empty {},
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
            kr_protocol::scalars::DurationMs::new(120_000),
        )
        .await
        .expect("the worker of the release before admits the device's attach");
    let attached: SessionAttachResult = settled
        .to_typed()
        .expect("the worker answers with the attachment it made");
    assert!(
        attached
            .attachment
            .granted
            .contains(&AttachmentCapability::ObserveTerminal),
        "the attachment observes the terminal: {attached:?}"
    );

    // The worker is the process it was, and runs the release before. The session is closed with
    // this release's own `kr`, which reaches the daemon's local socket, and nothing is read over the
    // device's connection after the worker ends: its link to the worker ends with it.
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
    drop(owner);
}

/// KR-REQ-26.06, KR-REQ-08.53, KR-REQ-20.23: a device paired with the updated host types into the
/// session of the release before through the new daemon. That worker reads the same input as this
/// build's, so the daemon gives it a bytes write as it is and a write of console key records as it
/// is, and the session's shell runs the line of each. The bytes go through the device's input
/// lane and the key records, which that lane does not carry, as the raw request a device of an
/// earlier release sends.
///
/// Each line the shell runs makes a file named by an arithmetic expansion the typed text does not
/// contain, so a file shows that the line was run and not that it was typed. The files are waited
/// for while the session is live, which is when the worker forwards what it accepted. They show
/// that each of the three lines was run, and not the order in which the shell ran them.
#[tokio::test(flavor = "multi_thread")]
async fn a_paired_device_types_bytes_and_key_records_into_the_session_of_the_release_before() {
    use kr_protocol::attachment::{
        AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
    };
    use kr_protocol::envelope::Outcome;
    use kr_protocol::ids::{InputLeaseEpoch, InputSequence};
    use kr_protocol::input::{
        ConsoleKey, InputAcquireParams, InputAcquireResult, InputContent, InputWriteParams,
    };
    use kr_protocol::scalars::{CanonicalSet, DurationMs};
    use kr_protocol::session::Dimensions;

    let updated = Updated::on_the_network().await;
    let host = &updated.host;
    let owner = door::Door::pair_the_first_owner(
        &host
            .tree
            .environment()
            .controller_endpoint()
            .expect("an endpoint"),
        host.tree.environment_id(),
    )
    .await;
    let session_id = updated.session_id;
    let target = || kr_protocol::envelope::ActionTarget {
        environment_id: host.tree.environment_id(),
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };

    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    let attached: SessionAttachResult = owner
        .session
        .mutate(
            Method::SessionAttach,
            target(),
            None,
            &Empty {},
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
            DurationMs::new(120_000),
        )
        .await
        .expect("the worker of the release before admits the device's attach")
        .to_typed()
        .expect("the worker answers with the attachment it made");
    assert!(
        attached
            .attachment
            .granted
            .contains(&AttachmentCapability::Input),
        "the attachment may type: {attached:?}"
    );
    let attachment_id = attached.attachment.attachment_id;
    let lease: InputAcquireResult = owner
        .session
        .mutate(
            Method::InputAcquire,
            target(),
            None,
            &Empty {},
            &InputAcquireParams {
                session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
            DurationMs::new(120_000),
        )
        .await
        .expect("the device takes the input lease")
        .to_typed()
        .expect("a lease");
    let marks = host.scratch("typed");
    // A line that makes the file `<name>-42`, named by an expansion the shell has to run.
    let typed = |name: &str| format!(": > '{}'/{name}-$((6*7))\n", marks.display());
    let mut input = typing::Typing::open(
        &owner.session,
        host.tree.environment_id(),
        session_id,
        attachment_id,
    )
    .await
    .expect("the device's input lane opens");

    input
        .type_bytes(lease.lease.epoch, typed("kept").as_bytes())
        .await
        .expect("the worker of the release before takes the bytes of a paired device");

    input
        .type_bytes(lease.lease.epoch, typed("after").as_bytes())
        .await
        .expect("the write after the first takes the next sequence number");

    // Key records spelling a line the shell has to run: the characters, then the Enter key. The
    // lane's frames carry bytes only and the client library has no call for key records, so this
    // request reaches the host as the raw frame a device of an earlier release sends, on the
    // device's own connection. It names the sequence that the stream of this epoch takes next, and
    // the worker of the release before, which reads the same input as this build's, takes it.
    let key = |virtual_key: u16, unicode: u16| ConsoleKey {
        virtual_key,
        scan_code: 0,
        unicode,
        key_down: true,
        control_keys: 0,
        repeat: 1,
    };
    let mut keys: Vec<ConsoleKey> = format!(": > '{}'/keys-$((6*7))", marks.display())
        .chars()
        .map(|character| {
            key(
                0,
                u16::try_from(u32::from(character)).expect("a basic plane character"),
            )
        })
        .collect();
    keys.push(key(0x0d, 0x0d));
    let answered = owner
        .raw
        .input_write(&InputWriteParams {
            session_id,
            attachment_id,
            epoch: lease.lease.epoch,
            sequence: InputSequence::new(2),
            input: InputContent::ConsoleKeys { keys },
        })
        .await
        .expect("the host answers the key records");
    if let Outcome::Error(refused) = &answered.outcome {
        panic!(
            "the worker of the release before takes the key records of a paired device: {refused}"
        );
    }

    // The shell ran the line of each write.
    for name in ["kept-42", "keys-42", "after-42"] {
        let file = marks.join(name);
        until(
            &format!("the shell to run the line that makes {name}"),
            || async { file.exists().then_some(()) },
        )
        .await;
    }

    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
    drop(owner);
}

/// KR-REQ-26.06, KR-REQ-26.08, KR-REQ-20.23, KR-REQ-09.10: a host on the newest release of this
/// build's own level is updated to this build, by that release's own `kr`, while a session's worker
/// still runs the release. The worker is the process it was; a device paired with the new daemon has
/// the mutation it makes forwarded, with the dispatch lease this level's frames carry, to that
/// worker, which admits it, so the updated control daemon speaks the protocol of the worker that
/// stays alive; and this build's `kr` reads that worker's frames itself (`kr status`, which never
/// hands a session over) and a person types at the session through `kr attach`. A level is one
/// surface, so none of it needs a rewrite, and a release at the level that lacked a member of the
/// level would fail here. At a base whose history holds no release of this build's level the case
/// ends at once, says that it did not run, and passes with no assertion.
#[tokio::test(flavor = "multi_thread")]
async fn inside_the_level_an_update_leaves_the_worker_running_and_serves_a_device_and_kr_attach() {
    use kr_protocol::attachment::{
        AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
    };
    use kr_protocol::scalars::CanonicalSet;
    use kr_protocol::session::Dimensions;

    let Some(before) = inside_the_level_for(
        "inside_the_level_an_update_leaves_the_worker_running_and_serves_a_device_and_kr_attach",
    ) else {
        return;
    };
    let updated = Updated::prepare_on(
        before,
        Setup {
            network: true,
            ..Setup::default()
        },
    )
    .await
    .update()
    .await;
    let host = &updated.host;
    let owner = door::Door::pair_the_first_owner(
        &host
            .tree
            .environment()
            .controller_endpoint()
            .expect("an endpoint"),
        host.tree.environment_id(),
    )
    .await;
    let session_id = updated.session_id;

    // The device's mutation goes through the new daemon, with the lease, to the worker of the
    // release before, which is at the same level and admits it.
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    let settled = owner
        .session
        .mutate(
            Method::SessionAttach,
            kr_protocol::envelope::ActionTarget {
                environment_id: host.tree.environment_id(),
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            None,
            &Empty {},
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
            kr_protocol::scalars::DurationMs::new(120_000),
        )
        .await
        .expect("the worker of the release at this level admits the device's attach");
    let attached: SessionAttachResult = settled
        .to_typed()
        .expect("the worker answers with the attachment it made");
    assert!(
        attached
            .attachment
            .granted
            .contains(&AttachmentCapability::ObserveTerminal),
        "{attached:?}"
    );
    updated.the_worker_is_as_it_was().await;

    // This build's `kr` reads the worker's frames itself: `kr status` never hands a session to the
    // `kr` of another release (it refuses a worker of another level, exit 8), so that it reads this
    // one says the frames are the same. A person then types at the session through `kr attach`.
    let read = host.run(&updated.kr_now(), &["--json", "status", &updated.display]);
    assert!(
        read.status.success(),
        "this build's kr reads the worker of the release at its level: {}{}",
        String::from_utf8_lossy(&read.stdout),
        String::from_utf8_lossy(&read.stderr)
    );
    let read: Value = serde_json::from_slice(&read.stdout).expect("a document");
    assert_eq!(read["session_id"], updated.session_id.to_string(), "{read}");
    // Only the worker's own answer carries its attachments: a status the daemon answered in its
    // place, as it does when the worker cannot be reached, does not.
    assert!(read["terminal_attachments"].is_array(), "{read}");
    let typing = terminal_for(host, &updated.kr_now(), &["attach", &updated.display]);
    typing.ready().await;
    updated.the_worker_is_as_it_was().await;
    drop(typing);

    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
    drop(owner);
}

/// KR-REQ-26.10, KR-REQ-26.08, KR-REQ-09.10: after an update inside a level, a session started by
/// this build has a worker of this build; a rollback to the release at the level goes on beside it,
/// without waiting, because the release speaks this level's frames; the workers of both releases are
/// the processes they were; a device paired with the rolled-back daemon has the mutation it makes
/// forwarded to this build's worker, which admits it; and the release's own `kr attach` reads that
/// worker and a person types at it. The session's journal holds the two evidence columns on both
/// event tables with every row filled, and the release's daemon lists the work this build raised
/// from it, the question of the live session and the two host events' items, with their words.
#[tokio::test(flavor = "multi_thread")]
async fn inside_the_level_a_rollback_goes_on_beside_a_worker_of_this_build_and_serves_a_device() {
    use kr_protocol::attachment::{
        AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
    };
    use kr_protocol::scalars::CanonicalSet;
    use kr_protocol::session::Dimensions;

    let Some(before) = inside_the_level_for(
        "inside_the_level_a_rollback_goes_on_beside_a_worker_of_this_build_and_serves_a_device",
    ) else {
        return;
    };
    let updated = Updated::prepare_on(
        before,
        Setup {
            network: true,
            ..Setup::default()
        },
    )
    .await
    .update()
    .await;
    let host = &updated.host;

    // A session of this build: its worker is the process the rollback has to leave running.
    let (display, session_now) = host.new_session(&updated.kr_now());
    let worker_now = host.worker_process(session_now);
    assert_eq!(
        host.worker_build(session_now).await,
        format!("kr-worker/{}", updated.two.name()),
        "the new session's worker is this build's"
    );
    // The session's journal takes the work a worker of this build records of it: a question, an
    // agent turn that ended and a command that failed, with the two evidence columns on both event
    // tables and every row filled. This build's daemon raises an item for each.
    let path = host.tree.environment().journal_database(session_now);
    let endpoint = host
        .tree
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let (asked, _) = this_build_raises_the_work_of_a_session(&endpoint, &path, session_now).await;

    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "a rollback to a release at this level does not wait for a session of this build: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.one.name().clone())
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release at this level again"
    );
    updated.the_worker_is_as_it_was().await;
    assert_eq!(host.worker_process(session_now), worker_now);
    assert_eq!(
        host.worker_build(session_now).await,
        format!("kr-worker/{}", updated.two.name()),
        "this build's worker still runs"
    );

    // The release's daemon lists what this build's daemon raised, with no gap, and serves the
    // words of each through this build's worker, which stays live and reads its journal.
    let inbox = until(
        "the daemon of the release at this level to list the work this build raised",
        || async {
            let inbox = read_inbox_here(&endpoint, session_now).await?;
            let listed = |rule: kr_protocol::attention::AttentionRule| {
                inbox.items.iter().any(|item| item.rule == rule)
            };
            (listed(kr_protocol::attention::AttentionRule::ReviewReady)
                && listed(kr_protocol::attention::AttentionRule::CommandFailed)
                && listed(kr_protocol::attention::AttentionRule::PendingInput)
                && inbox.items.iter().all(|item| item.summary.0.is_some()))
            .then_some(inbox)
        },
    )
    .await;
    assert!(inbox.gaps.is_empty(), "{inbox:?}");
    let words = |rule: kr_protocol::attention::AttentionRule| {
        inbox
            .items
            .iter()
            .find(|item| item.rule == rule)
            .and_then(|item| item.summary.0.clone())
            .unwrap_or_default()
    };
    assert_eq!(
        words(kr_protocol::attention::AttentionRule::ReviewReady),
        "An agent turn finished.",
        "{inbox:?}"
    );
    assert_eq!(
        words(kr_protocol::attention::AttentionRule::CommandFailed),
        "A command exited with status 3.",
        "{inbox:?}"
    );
    assert_eq!(
        words(kr_protocol::attention::AttentionRule::PendingInput),
        asked,
        "the release at this level lists the question of a live session, with its words: {inbox:?}"
    );

    // A device paired with the rolled-back daemon reaches this build's worker through it.
    let owner = door::Door::pair_the_first_owner(
        &host
            .tree
            .environment()
            .controller_endpoint()
            .expect("an endpoint"),
        host.tree.environment_id(),
    )
    .await;
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    let settled = owner
        .session
        .mutate(
            Method::SessionAttach,
            kr_protocol::envelope::ActionTarget {
                environment_id: host.tree.environment_id(),
                session_id: Nullable::some(session_now),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            None,
            &Empty {},
            &SessionAttachParams {
                session_id: session_now,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
            kr_protocol::scalars::DurationMs::new(120_000),
        )
        .await
        .expect("this build's worker admits the device's attach through the rolled-back daemon");
    let attached: SessionAttachResult = settled
        .to_typed()
        .expect("the worker answers with the attachment it made");
    assert!(
        attached
            .attachment
            .granted
            .contains(&AttachmentCapability::ObserveTerminal),
        "{attached:?}"
    );

    // The release's own `kr` reads this build's worker, which is at its level: `kr status` reads
    // it itself, and a person types at the session through `kr attach`.
    let read = host.run(&updated.kr_before(), &["--json", "status", &display]);
    assert!(
        read.status.success(),
        "the release's kr reads the worker of this build: {}{}",
        String::from_utf8_lossy(&read.stdout),
        String::from_utf8_lossy(&read.stderr)
    );
    let read: Value = serde_json::from_slice(&read.stdout).expect("a document");
    assert_eq!(read["session_id"], session_now.to_string(), "{read}");
    assert!(read["terminal_attachments"].is_array(), "{read}");
    let typing = terminal_for(host, &updated.kr_before(), &["attach", &display]);
    typing.ready().await;
    drop(typing);
    assert_eq!(host.worker_process(session_now), worker_now);

    host.close(&updated.kr_before(), &display);
    host.worker_ended(&worker_now).await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
    drop(owner);
}

/// A terminal running `program` with the arguments, as a person's does on this host.
fn terminal_for(host: &Host, program: &Path, arguments: &[&str]) -> terminal::Terminal {
    let mut command = portable_pty::CommandBuilder::new(program);
    command.args(arguments);
    command.env_clear();
    command.env("PATH", "/usr/bin:/bin");
    command.env("KR_RUNTIME_DIR", host.tree.paths().runtime_root());
    command.env("KR_STATE_DIR", host.tree.paths().state_root());
    terminal::Terminal::run(command, host.tree.root())
}

impl Updated {
    /// Opens the gate of the contact session, so its root shell becomes the contact server of
    /// the release that is current, and connects a Model Context Protocol client to that server.
    async fn contact_client(&self) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
        use rmcp::ServiceExt as _;

        let pipes = self
            .contact
            .as_ref()
            .expect("a host set up with a contact session");
        let gate = pipes.gate.clone();
        tokio::task::spawn_blocking(move || {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt as _;

            // A write end opened without waiting is refused until the root shell reads the gate.
            let deadline = Instant::now() + LIVENESS_DEADLINE;
            loop {
                match std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&gate)
                {
                    Ok(mut gate) => {
                        gate.write_all(b"\n").expect("lets the root shell past");
                        return;
                    }
                    Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                        assert!(
                            Instant::now() < deadline,
                            "the root shell never read the gate"
                        );
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(error) => panic!("opens the gate: {error}"),
                }
            }
        })
        .await
        .expect("the gate is opened");
        // The server opens its input first and its output second, and each open waits for the other
        // end. Neither end here waits: the input's writer is opened as soon as the server's open of
        // it is waiting (a reader that waits in `open` counts as one), and the output's reader
        // after it. A server that never opens its input, or never answers the handshake, fails the
        // case at the deadline.
        let deadline = Instant::now() + LIVENESS_DEADLINE;
        let writer = loop {
            match tokio::net::unix::pipe::OpenOptions::new().open_sender(&pipes.to_server) {
                Ok(writer) => break writer,
                Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                    assert!(
                        Instant::now() < deadline,
                        "the server never opened its input"
                    );
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("opens the server's input: {error}"),
            }
        };
        let reader = tokio::net::unix::pipe::OpenOptions::new()
            .open_receiver(&pipes.from_server)
            .expect("opens the server's output");
        tokio::time::timeout(LIVENESS_DEADLINE, ().serve((reader, writer)))
            .await
            .expect("the tool server answered the handshake in time")
            .expect("the tool server answered the handshake")
    }
}

/// Calls one contact tool and returns its structured content and whether it failed.
async fn call_tool(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    name: &str,
    arguments: Value,
) -> (Value, bool) {
    let result = tokio::time::timeout(
        LIVENESS_DEADLINE,
        client.call_tool(
            rmcp::model::CallToolRequestParams::new(name.to_owned())
                .with_arguments(arguments.as_object().cloned().unwrap_or_default()),
        ),
    )
    .await
    .unwrap_or_else(|_| panic!("{name} did not answer within {LIVENESS_DEADLINE:?}"))
    .unwrap_or_else(|error| panic!("{name} answered: {error}"));
    let content = result
        .structured_content
        .clone()
        .unwrap_or_else(|| panic!("{name} returned structured content"));
    (content, result.is_error.unwrap_or_default())
}

/// KR-REQ-26.06, KR-ACC-035: the contact server of this release, the root of a session whose worker
/// is of the release before, asks the person's question through that release's `kr`. The `kr` of
/// this release does not read the worker, so it lists the question as unread and does not answer
/// it; the `kr` of the release before lists and answers it, and the server returns the answer.
#[tokio::test(flavor = "multi_thread")]
async fn the_contact_server_of_this_release_asks_the_worker_of_the_release_before_and_gets_its_answer()
 {
    let updated = Updated::with_a_contact_session().await;
    let host = &updated.host;
    let client = updated.contact_client().await;
    let (created, failed) = call_tool(
        &client,
        "ask_user",
        json!({
            "request_id": "ask-1",
            "agent_name": "a test agent",
            "context": "two ways to do it",
            "question": "which one?",
            "type": "select",
            "choices": [
                {"choice_id": "left", "label": "Left"},
                {"choice_id": "right", "label": "Right"}
            ]
        }),
    )
    .await;
    assert!(!failed, "the question was created: {created}");
    assert_eq!(created["state"], "pending", "{created}");
    let question_id = created["question_id"]
        .as_str()
        .expect("an identifier")
        .to_owned();
    let token = created["caller_token"]
        .as_str()
        .expect("a token")
        .to_owned();

    // This release's `kr` does not read the worker: the question is not among its questions, and
    // the session it did not read is named with the `kr` that reads it.
    let listed = host.run(&updated.kr_now(), &["--json", "question", "list"]);
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let listed: Value = serde_json::from_slice(&listed.stdout).expect("a document");
    assert_eq!(listed["questions"], json!([]), "{listed}");
    assert_eq!(
        listed["unread"].as_array().map(Vec::len),
        Some(1),
        "{listed}"
    );
    let refused = host.run(
        &updated.kr_now(),
        &["question", "answer", &question_id, "--other", "neither"],
    );
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        !refused.status.success(),
        "this release's kr does not answer it: {said}"
    );
    assert!(
        said.contains(&updated.kr_before().display().to_string()),
        "and it names the kr that reads the worker: {said}"
    );

    // The release before's `kr` lists and answers it.
    let theirs = host.run(&updated.kr_before(), &["--json", "question", "list"]);
    assert!(
        theirs.status.success(),
        "{}",
        String::from_utf8_lossy(&theirs.stderr)
    );
    let theirs: Value = serde_json::from_slice(&theirs.stdout).expect("a document");
    assert_eq!(
        theirs["questions"][0]["question_id"],
        question_id.as_str(),
        "{theirs}"
    );
    let answered = host.run(
        &updated.kr_before(),
        &[
            "question",
            "answer",
            &question_id,
            "--other",
            "neither",
            "--json",
        ],
    );
    assert!(
        answered.status.success(),
        "the release before's kr answers: {}",
        String::from_utf8_lossy(&answered.stderr)
    );

    let (waited, failed) = call_tool(
        &client,
        "wait_for_answer",
        json!({"question_id": question_id, "caller_token": token, "wait_seconds": 20}),
    )
    .await;
    assert!(!failed, "the wait answered: {waited}");
    assert_eq!(waited["state"], "answered", "{waited}");
    assert_eq!(waited["answer"]["text"], "neither", "{waited}");

    updated.the_worker_is_as_it_was().await;
    drop(client);
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// KR-REQ-11.63, KR-REQ-26.10: a kept answer's record of sends, written beside the answer by this
/// release, is known to the release before. That release reads the answer this release writes and
/// sends it, and discards the answer and the record of the send together, so after the update
/// again nothing of either is left to read.
#[tokio::test(flavor = "multi_thread")]
async fn a_kept_answer_and_its_record_of_sends_are_sent_and_discarded_together_by_the_release_before()
 {
    use kr_client::answers::{ANSWER_FORMAT, AnswerDraft, AnswerDrafts, Leave, WRITTEN};

    let updated = Updated::with_a_contact_session().await;
    let host = &updated.host;
    let client = updated.contact_client().await;
    let (created, failed) = call_tool(
        &client,
        "ask_user",
        json!({
            "request_id": "ask-1",
            "agent_name": "a test agent",
            "context": "two ways to do it",
            "question": "which one?",
            "type": "select",
            "choices": [
                {"choice_id": "left", "label": "Left"},
                {"choice_id": "right", "label": "Right"}
            ]
        }),
    )
    .await;
    assert!(!failed, "the question was created: {created}");
    let question_id = created["question_id"]
        .as_str()
        .expect("an identifier")
        .to_owned();

    // The worker is the release before's, which this release's `kr` does not read. The pair is
    // written here as this release's `kr question answer` writes it before it sends: the answer, and
    // the record of the send it goes out under.
    let theirs = host.run(&updated.kr_before(), &["--json", "question", "list"]);
    assert!(
        theirs.status.success(),
        "{}",
        String::from_utf8_lossy(&theirs.stderr)
    );
    let theirs: serde_json::Value = serde_json::from_slice(&theirs.stdout).expect("a document");
    let revision: u64 = theirs["questions"][0]["revision"]
        .as_u64()
        .or_else(|| {
            theirs["questions"][0]["revision"]
                .as_str()
                .and_then(|text| text.parse().ok())
        })
        .expect("a revision");
    let state_root = host.tree.paths().state_root().to_path_buf();
    let kept = state_root.join("kept-answers");
    let draft = AnswerDraft {
        version: ANSWER_FORMAT,
        target: kr_protocol::envelope::ActionTarget {
            environment_id: host.tree.environment_id(),
            session_id: kr_protocol::scalars::Nullable::some(updated.session_id),
            session_epoch: kr_protocol::scalars::Nullable::some(kr_protocol::ids::SessionEpoch::V1),
            application_instance_id: kr_protocol::scalars::Nullable::null(),
            agent_binding_revision: kr_protocol::scalars::Nullable::null(),
        },
        session_id: updated.session_id,
        question_id: question_id.parse().expect("a question identifier"),
        question_revision: kr_protocol::ids::QuestionRevision::new(revision),
        answer: kr_protocol::question::QuestionAnswer::Choice {
            choice_id: "left".to_owned(),
        },
        drafted_at_ms: kr_ipc::now_ms(),
    };
    let store = AnswerDrafts::open(&kept).expect("the store opens");
    let writers = kr_ipc::install::hold_writers(
        &kr_ipc::install::Writing::in_roots(host.tree.paths().runtime_root(), &state_root),
        &mut || {},
    )
    .expect("the writers' lock");
    let leave = Leave {
        answers: writers.permit(&WRITTEN).expect("permitted"),
        sends: writers
            .permit(&kr_client::sends::WRITTEN)
            .expect("permitted"),
    };
    let basis = store.basis(draft.question_id).expect("the pair reads");
    store
        .begin(
            &draft,
            &basis,
            &[],
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            &leave,
        )
        .expect("the pair is recorded");
    drop(writers);
    let answer_file = kept.join(format!("{question_id}.answer"));
    let record_file = kept.join(format!("{question_id}.send"));
    assert!(answer_file.is_file() && record_file.is_file());

    // The host goes back to the release before: only its own session is live, so the rollback goes
    // on. Its `kr` reads the answer this release wrote, sends it to its own worker, and discards
    // the answer and the record of the send.
    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.one.name().clone())
    );
    let sent = host.run(&updated.kr_before(), &["question", "send", &question_id]);
    assert!(
        sent.status.success(),
        "the release before sends the answer this release wrote: {}{}",
        String::from_utf8_lossy(&sent.stdout),
        String::from_utf8_lossy(&sent.stderr)
    );
    assert!(
        !answer_file.exists(),
        "that release discards the answer it sent"
    );
    assert!(
        !record_file.exists(),
        "and the record of the send, which it lists with the answer"
    );

    // Forward again: there is nothing left of the answer to read.
    let archive = host.scratch("archives").join("two-again.tar.gz");
    updated.two.archive(&archive);
    let (output, said) = host.kr_json(&[
        "host",
        "update",
        "--archive",
        &archive.display().to_string(),
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "the update again goes on: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let drafts = host.run(&updated.kr_now(), &["--json", "question", "drafts"]);
    assert!(
        drafts.status.success(),
        "{}",
        String::from_utf8_lossy(&drafts.stderr)
    );
    let drafts: serde_json::Value = serde_json::from_slice(&drafts.stdout).expect("a document");
    assert_eq!(drafts["drafts"], json!([]), "{drafts}");
    assert!(
        !answer_file.exists() && !record_file.exists(),
        "the update again left neither file"
    );

    // The question lives as long as the process that asked it, which is this one's client.
    drop(client);
    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// The catalogue's own builder of signed generations, for a package this suite writes.
#[allow(dead_code)]
#[path = "../../kr-plugin-catalogue/tests/support/mod.rs"]
mod generations;

/// The variable that makes a placed copy of this binary a program a person starts in a session: it
/// sleeps for as many seconds as it names.
const STAND_IN: &str = "KR_RUNTIME_STAND_IN";

/// The variable naming a file the program writes its process number to once it runs.
const STAND_IN_RUNNING: &str = "KR_RUNTIME_STAND_IN_RUNNING";

/// The stand-in program's body. Run by the test harness with nothing set, it does nothing.
#[test]
fn the_stand_in_program() {
    if let Ok(seconds) = std::env::var(STAND_IN) {
        if let Some(running) = std::env::var_os(STAND_IN_RUNNING) {
            std::fs::write(running, std::process::id().to_string()).expect("says it is running");
        }
        let until = Instant::now() + Duration::from_secs(seconds.parse().unwrap_or(60));
        std::thread::sleep(until.saturating_duration_since(Instant::now()));
    }
}

fn the_plugin() -> kr_protocol::ids::PluginId {
    kr_protocol::ids::PluginId::new("kalareach/example-declarative").expect("an identifier")
}

fn directory_url(path: &Path) -> url::Url {
    url::Url::from_directory_path(std::fs::canonicalize(path).expect("an existing directory"))
        .expect("an absolute path")
}

/// The example declarative package with the built test component shipped in it, written into
/// `into`. The component is built by `scripts/build-plugin-fixtures.sh`; the suite fails, and does
/// not skip, when it is absent.
fn write_package(into: &Path) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/plugins");
    let component = std::fs::read(fixtures.join("components/build/well-behaved.wasm"))
        .unwrap_or_else(|error| {
            panic!(
                "the test component is not built ({error}); run scripts/build-plugin-fixtures.sh"
            )
        });
    let example = fixtures.join("valid/example-declarative");
    std::fs::create_dir_all(into).expect("a package directory");
    std::fs::copy(
        example.join("presentation.json"),
        into.join("presentation.json"),
    )
    .expect("the presentation");
    let mut manifest: Value = serde_json::from_slice(
        &std::fs::read(example.join("plugin.json")).expect("the example manifest"),
    )
    .expect("a manifest");
    manifest["payloads"]
        .as_array_mut()
        .expect("the manifest lists its payloads")
        .push(json!({
            "role": "component",
            "path": "component.wasm",
            "digest": kr_plugin_sdk::digest::PayloadDigest::of(&component).to_string(),
            "size_bytes": component.len().to_string(),
        }));
    std::fs::write(
        into.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest).expect("a manifest"),
    )
    .expect("the manifest");
    std::fs::write(into.join("component.wasm"), component).expect("the component");
}

/// Enrols a repository holding the package as the owner acting directly, synchronises it, and
/// installs and enables the package, before any daemon opens the catalogue. This build writes the
/// catalogue, so it is put back to the version the release before lists (`stores` are the stores
/// that release declares it reads) when the daemon of that release is to open it.
async fn install_plugin(host: &Host, stores: &[ReleaseStore]) {
    use kr_plugin_catalogue::transport::RepositoryTransport;
    use kr_plugin_catalogue::{
        CapabilityCeiling, Catalogue, Enrolment, InstallationGrant, RepositoryId, RepositoryKind,
    };

    let published = tempfile::tempdir().expect("a directory on the internal disk");
    let package = published.path().join("package");
    write_package(&package);
    let generation = generations::Generation::build(
        published.path(),
        generations::GenerationSpec {
            package: Some(package),
            ..generations::GenerationSpec::default()
        },
    )
    .await;
    let environment = host.tree.environment();
    let directory = generation.directory();
    let mut catalogue = Catalogue::open(
        &environment.state_dir().join("catalogue"),
        Arc::new(RepositoryTransport::local_only(
            "this test reads its repository from disk",
        )),
    )
    .expect("an openable catalogue");
    let id = RepositoryId::new("development").expect("an identifier");
    catalogue
        .enrol(
            Enrolment::new(
                id.clone(),
                RepositoryKind::Local,
                directory_url(&directory.join("metadata")),
                directory_url(&directory.join("targets")),
                std::fs::read(directory.join("root.json")).expect("a trust root"),
                kr_plugin_sdk::limits::RepositoryBudgets::defaults(),
                CapabilityCeiling::default_ceiling(),
            )
            .expect("an enrollable repository"),
            true,
        )
        .expect("the owner adopted the root");
    catalogue.sync(&id).await.expect("a generation");
    let version = kr_plugin_sdk::version::PackageVersion::parse("0.1.0").expect("a version");
    let digest = catalogue
        .index(&id)
        .expect("activated")
        .find(&the_plugin(), &version)
        .expect("the package")
        .manifest_digest;
    catalogue
        .install(
            &id,
            host.tree.environment_id(),
            &the_plugin(),
            &version,
            digest,
            InstallationGrant::none(),
        )
        .await
        .expect("installed");
    catalogue
        .set_enabled(host.tree.environment_id(), &the_plugin(), true)
        .await
        .expect("enabled");
    drop(catalogue);
    put_a_store_back_when_above(
        "catalogue",
        &catalogue_database_of(&environment),
        "PRAGMA user_version",
        listing_in(stores, "catalogue"),
        put_the_catalogue_back,
    );
}

/// Waits for `check` to give something, and fails with `what` when it never does.
async fn until<T, F, Fut>(what: &str, check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    until_seeing(what, String::new, check).await
}

/// As [`until`], and the failure also says what `seen` returns when the wait ends: the last thing
/// `check` saw, so that a wait that never ends shows what it waited on.
async fn until_seeing<T, F, Fut>(what: &str, seen: impl Fn() -> String, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let started = Instant::now();
    loop {
        if let Some(found) = check().await {
            return found;
        }
        if started.elapsed() >= LIVENESS_DEADLINE {
            let seen = seen();
            let seen = if seen.is_empty() {
                String::new()
            } else {
                format!(", which last held: {seen}")
            };
            panic!("waited {:?} for {what}{seen}", started.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl Host {
    /// A copy of this test's binary named for the program the example package recognises, placed
    /// on the internal disk.
    fn plugin_agent(&self) -> PathBuf {
        let agent = self.scratch("agent").join("example-agent");
        kr_ipc::testing::place_and_start_once(
            &std::env::current_exe().expect("this test's own binary"),
            &agent,
            &["--exact", "the_stand_in_program", "--test-threads", "1"],
        );
        agent
    }
}

/// The command line a process was started with, as the operating system reports it.
fn command_of(process: &kr_protocol::identity::ProcessStartIdentity) -> String {
    let output = Command::new("ps")
        .args(["-ww", "-o", "args=", "-p", &process.pid.get().to_string()])
        .output()
        .expect("ps runs");
    assert!(output.status.success(), "ps said {}", output.status);
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Types the program the package recognises at a terminal's prompt, and returns its process once
/// it is running. The worker finds the program in the terminal's foreground and binds the package.
async fn start_agent(
    host: &Host,
    typing: &terminal::Terminal,
    agent: &Path,
) -> kr_protocol::identity::ProcessStartIdentity {
    let running = host
        .scratch("agent-running")
        .join(format!("running-{}", kr_ipc::new_uuid()));
    typing.type_line(&format!(
        "{STAND_IN}=300 {STAND_IN_RUNNING}='{}' '{}' --exact the_stand_in_program \
         --test-threads 1 --nocapture",
        running.display(),
        agent.display()
    ));
    let pid = until("the program the line started to run", || async {
        std::fs::read_to_string(&running)
            .ok()
            .and_then(|said| said.trim().parse::<u32>().ok())
    })
    .await;
    kr_ipc::identity::process_start_identity(pid).expect("the program runs")
}

/// Ends a program the test started, by the process recorded for it.
fn end_program(program: &kr_protocol::identity::ProcessStartIdentity) {
    let ended = Command::new("kill")
        .arg(program.pid.get().to_string())
        .status()
        .expect("kill runs");
    assert!(ended.success(), "the recorded program is ended");
}

/// Asserts that the plugin host `process` runs the program of `release` from the store.
fn assert_runs_the_host_of(
    process: &kr_protocol::identity::ProcessStartIdentity,
    release: &ReleaseName,
) {
    assert!(
        command_of(process).contains(&format!("/versions/{release}/bin/kr-plugin-host")),
        "the plugin host is {release}'s: {}",
        command_of(process)
    );
}

/// The file name of the endpoint a descriptor names.
fn endpoint_name(endpoint: &str) -> Option<&str> {
    Path::new(endpoint)
        .file_name()
        .and_then(|name| name.to_str())
}

/// Asserts that a host is published under both protocols: each descriptor names its protocol and
/// its own endpoint, and both name one process.
fn assert_a_host_of_both_protocols(
    three: &kr_plugin_service::protocol::HostDescriptor,
    four: &kr_plugin_service::protocol4::HostDescriptor4,
) {
    assert_eq!(three.protocol, HostProtocol::V3.name);
    assert_eq!(four.protocol, HostProtocol::V4.name);
    assert_eq!(
        endpoint_name(&three.endpoint),
        Some(HostProtocol::V3.endpoint),
        "the descriptor of the third protocol names the endpoint of the third: {}",
        three.endpoint
    );
    assert_eq!(
        endpoint_name(&four.endpoint),
        Some(HostProtocol::V4.endpoint),
        "the descriptor of the fourth protocol names the endpoint of the fourth: {}",
        four.endpoint
    );
    assert_eq!(
        three.process_start_identity, four.process_start_identity,
        "both descriptors name one process"
    );
}

/// A session of a release whose terminal runs the program the package recognises, so that its
/// worker is bound to the plugin host.
struct BoundSession {
    display: String,
    worker: kr_protocol::identity::ProcessStartIdentity,
    terminal: terminal::Terminal,
    program: kr_protocol::identity::ProcessStartIdentity,
}

impl BoundSession {
    /// Creates a session through `kr` and starts the program in it.
    async fn start(host: &Host, kr: &Path, agent: &Path) -> Self {
        let (display, session) = host.new_session(kr);
        let worker = host.worker_process(session);
        let terminal = terminal_for(host, kr, &["attach", &display]);
        terminal.ready().await;
        let program = start_agent(host, &terminal, agent).await;
        Self {
            display,
            worker,
            terminal,
            program,
        }
    }

    /// Ends the program, then the session and its worker.
    async fn end(self, host: &Host, kr: &Path) {
        end_program(&self.program);
        drop(self.terminal);
        host.close(kr, &self.display);
        host.worker_ended(&self.worker).await;
    }
}

/// KR-REQ-05.06, KR-REQ-26.06, KR-REQ-20.23, KR-ACC-035: the plugin host the release before started
/// outlives the update and serves the sessions of both releases. A session of this release binds
/// a component and gets the process the release before started, not another, and so does a session
/// created after the daemon of this release stops and starts again. The host stays until it is
/// ended, whichever session binds to it.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_host_the_release_before_started_serves_the_sessions_of_both_releases() {
    let prepared = Updated::prepare(Setup {
        plugin: true,
        ..Setup::default()
    })
    .await;
    let agent = prepared.host.plugin_agent();
    let first = terminal_for(
        &prepared.host,
        &prepared.kr_before(),
        &["attach", &prepared.display],
    );
    first.ready().await;
    let first_program = start_agent(&prepared.host, &first, &agent).await;
    prepared.host.plugin_holding(1).await;
    let old_host = prepared
        .host
        .plugin_host()
        .expect("the release before started a plugin host");
    assert_runs_the_host_of(&old_host, prepared.one.name());

    let mut updated = prepared.update().await;
    assert_eq!(
        updated.host.plugin_host(),
        Some(old_host.clone()),
        "the update left the release before's host alone"
    );
    updated.host.plugin_holding(1).await;

    // A session of this release binds a component and is served by the same process.
    let (second_display, second_session) = updated.host.new_session(&updated.kr_now());
    let second_worker = updated.host.worker_process(second_session);
    let second = terminal_for(
        &updated.host,
        &updated.kr_now(),
        &["attach", &second_display],
    );
    second.ready().await;
    let second_program = start_agent(&updated.host, &second, &agent).await;
    updated.host.plugin_holding(2).await;
    assert_eq!(
        updated.host.plugin_host(),
        Some(old_host.clone()),
        "this release's session is served by the host the release before started"
    );

    // The daemon of this release stops and starts again: it adopts the host, and a session that
    // binds afterwards is served by it too.
    assert!(
        updated.host.stop_the_daemon().await,
        "no daemon serves the host"
    );
    let controller = updated.host.store.stable(Program::Controller);
    updated.host.start_daemon(&controller).await;
    let host = &updated.host;
    assert_eq!(host.plugin_host(), Some(old_host.clone()));
    host.plugin_holding(2).await;
    let (third_display, third_session) = host.new_session(&updated.kr_now());
    let third_worker = host.worker_process(third_session);
    let third = terminal_for(host, &updated.kr_now(), &["attach", &third_display]);
    third.ready().await;
    let third_program = start_agent(host, &third, &agent).await;
    host.plugin_holding(3).await;
    assert_eq!(
        host.plugin_host(),
        Some(old_host.clone()),
        "the daemon adopted the host and started no other"
    );
    assert_eq!(
        kr_ipc::identity::process_state(&old_host),
        kr_ipc::identity::ProcessState::Running,
        "a host runs until it is ended"
    );

    updated.the_worker_is_as_it_was().await;
    for program in [&first_program, &second_program, &third_program] {
        end_program(program);
    }
    drop(third);
    drop(second);
    drop(first);
    host.close(&updated.kr_now(), &third_display);
    host.worker_ended(&third_worker).await;
    host.close(&updated.kr_now(), &second_display);
    host.worker_ended(&second_worker).await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
    host.end_the_plugin_host().await;
}

/// KR-REQ-05.06, KR-REQ-26.06, KR-REQ-20.23, KR-ACC-035: with no plugin host running, a program the
/// package recognises, started in the session of the release before after the update, makes its
/// worker ask the daemon of this release for the plugin runtime. The daemon starts this release's
/// own host, the worker registers with it, and when the host ends under the running program the
/// daemon starts another of this release's. Each host serves both protocols, each on an endpoint
/// of its own and under a descriptor of its own: the worker of the release before reads the third's
/// alone, speaks the third protocol on its endpoint and its observation arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_of_the_release_before_gets_the_plugin_host_this_releases_daemon_starts() {
    let updated = Updated::prepare(Setup {
        plugin: true,
        ..Setup::default()
    })
    .await
    .update()
    .await;
    let host = &updated.host;
    assert_eq!(
        host.plugin_host(),
        None,
        "no program has wanted a plugin host yet"
    );
    let agent = host.plugin_agent();
    let old = terminal_for(host, &updated.kr_before(), &["attach", &updated.display]);
    old.ready().await;
    let program = start_agent(host, &old, &agent).await;

    // First use: the daemon starts this release's host, and publishes it under both protocols.
    let first = host.plugin_host_published().await;
    let (three, four) = host.descriptors_of(&first).await;
    assert_a_host_of_both_protocols(&three, &four);
    host.plugin_holding(1).await;
    assert_runs_the_host_of(&first, updated.two.name());
    assert_eq!(
        host.observed_protocol().await,
        Ok(HostProtocol::V4),
        "a client of this release meets the host on the fourth protocol"
    );

    // The host ends under the program still running; the worker asks again and gets another of
    // this release's, which is published under both protocols too.
    host.end_the_plugin_host().await;
    let second = host.another_plugin_host(&first).await;
    let (three, four) = host.descriptors_of(&second).await;
    assert_a_host_of_both_protocols(&three, &four);
    assert_runs_the_host_of(&second, updated.two.name());
    host.plugin_holding(1).await;

    updated.the_worker_is_as_it_was().await;
    // The program ends before the session does: a worker whose host ends while its program runs
    // asks for another, and nothing here would end that one.
    end_program(&program);
    drop(old);
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
    host.end_the_plugin_host().await;
}

/// KR-REQ-05.06, KR-REQ-26.06, KR-REQ-26.08, KR-REQ-26.10, KR-ACC-035: a rollback waits for a live
/// session of this release (exit 9, naming it) and then goes on. The plugin host this release's
/// daemon started survives it, running and published, and a session the release before's daemon
/// then creates binds a component and is served by that host, which the daemon adopts.
///
/// The host is published under both protocols, and the daemon of the release before knows the
/// third's alone. When the host ends and that daemon starts one of its own, the descriptor of the
/// fourth protocol is left naming a process that is gone, and a client of this release reads past
/// it and speaks the third protocol. The sessions of this release cannot be kept across the
/// rollback, which waits for them, so a client of this release stands in for a worker's next
/// connection.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_leaves_the_plugin_host_of_this_release_for_the_release_before_to_adopt() {
    let updated = Updated::prepare(Setup {
        plugin: true,
        ..Setup::default()
    })
    .await
    .update()
    .await;
    let host = &updated.host;
    let agent = host.plugin_agent();
    let (second_display, second_session) = host.new_session(&updated.kr_now());
    let second_worker = host.worker_process(second_session);
    let second = terminal_for(host, &updated.kr_now(), &["attach", &second_display]);
    second.ready().await;
    let second_program = start_agent(host, &second, &agent).await;
    let this_host = host.plugin_host_published().await;
    let (three, four) = host.descriptors_of(&this_host).await;
    assert_eq!(
        endpoint_name(&three.endpoint),
        Some("p3.sock"),
        "the descriptor of the third protocol names p3.sock, the endpoint the release before connects to: {}",
        three.endpoint
    );
    assert_a_host_of_both_protocols(&three, &four);
    host.plugin_holding(1).await;
    assert_runs_the_host_of(&this_host, updated.two.name());

    // The session of this release holds the rollback.
    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(9),
        "a rollback waits for a session of this release: {said}"
    );
    assert!(
        said["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&format!(
                "session {second_display} runs kr-worker/{}",
                updated.two.name()
            )),
        "{said}"
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.two.name().clone()),
        "nothing was switched"
    );

    // Its program and session end, and the rollback goes on.
    end_program(&second_program);
    drop(second);
    host.close(&updated.kr_now(), &second_display);
    host.worker_ended(&second_worker).await;
    host.plugin_holding(0).await;
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.one.name().clone())
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    assert_eq!(
        host.plugin_host(),
        Some(this_host.clone()),
        "this release's host survived the rollback"
    );
    assert_eq!(
        kr_ipc::identity::process_state(&this_host),
        kr_ipc::identity::ProcessState::Running,
        "this release's host runs on"
    );

    // A session of the release before binds a component; its daemon adopts the host.
    let (third_display, third_session) = host.new_session(&updated.kr_before());
    let third_worker = host.worker_process(third_session);
    let third = terminal_for(host, &updated.kr_before(), &["attach", &third_display]);
    third.ready().await;
    let third_program = start_agent(host, &third, &agent).await;
    host.plugin_holding(1).await;
    assert_eq!(
        host.plugin_host(),
        Some(this_host.clone()),
        "the release before's daemon adopted the host this release's daemon started"
    );
    let (three, four) = host.descriptors_of(&this_host).await;
    assert_a_host_of_both_protocols(&three, &four);
    assert_eq!(
        host.observed_protocol().await,
        Ok(HostProtocol::V4),
        "while the host lives, a client of this release meets it on the fourth protocol"
    );

    // The host ends; the daemon of the release before starts a host of its own, which speaks the
    // third protocol alone and publishes its descriptor alone.
    host.end_the_plugin_host().await;
    let next = host.another_plugin_host(&this_host).await;
    assert_runs_the_host_of(&next, updated.one.name());
    host.plugin_holding(1).await;
    assert_eq!(
        host.plugin_descriptor4()
            .map(|stale| stale.process_start_identity),
        Some(this_host.clone()),
        "the release before's daemon leaves the descriptor of the fourth protocol alone"
    );
    assert_eq!(
        kr_ipc::identity::process_state(&this_host),
        kr_ipc::identity::ProcessState::Ended,
        "the process the descriptor of the fourth protocol names is gone"
    );
    assert_eq!(
        host.observed_protocol().await,
        Ok(HostProtocol::V3),
        "a client of this release reads past the stale descriptor and uses the third protocol"
    );

    end_program(&third_program);
    drop(third);
    host.close(&updated.kr_before(), &third_display);
    host.worker_ended(&third_worker).await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
    host.end_the_plugin_host().await;
}

/// A position of the kind a worker's cursor holds: the last terminal event a state covers.
fn a_position() -> kr_plugin_service::protocol4::Through {
    kr_plugin_service::protocol4::Through {
        native: None,
        terminal: Some(kr_protocol::ids::SourceEventHandle::new("se-1").expect("a bounded handle")),
    }
}

/// KR-REQ-05.06, KR-REQ-26.06, KR-REQ-20.23, KR-ACC-035: a plugin host the release before
/// started speaks the third protocol alone and publishes no descriptor of the fourth. After the
/// update the daemon of this release adopts it, a client of this release meets it on the third
/// protocol, and a session of this release binds a component in it. When it ends under both
/// sessions' programs the daemon starts this release's own host, and a client of this release
/// meets that one on the fourth. A client of this release stands in for the worker's next
/// connection, because the protocol a worker speaks cannot be seen from outside its process.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_host_of_the_third_protocol_alone_is_met_on_it_and_the_next_host_on_the_fourth() {
    let prepared = Updated::prepare(Setup {
        plugin: true,
        ..Setup::default()
    })
    .await;
    let agent = prepared.host.plugin_agent();
    let first = terminal_for(
        &prepared.host,
        &prepared.kr_before(),
        &["attach", &prepared.display],
    );
    first.ready().await;
    let first_program = start_agent(&prepared.host, &first, &agent).await;
    prepared.host.plugin_holding(1).await;
    let old_host = prepared
        .host
        .plugin_host()
        .expect("the release before started a plugin host");
    assert_runs_the_host_of(&old_host, prepared.one.name());

    let updated = prepared.update().await;
    let host = &updated.host;
    assert_eq!(
        host.plugin_host(),
        Some(old_host.clone()),
        "the update left the release before's host alone"
    );
    assert_eq!(
        host.plugin_descriptor4(),
        None,
        "a host of the third protocol alone publishes no descriptor of the fourth"
    );
    assert_eq!(
        host.observed_protocol().await,
        Ok(HostProtocol::V3),
        "a client of this release meets the host of the release before on the third protocol"
    );

    // A session of this release binds a component and is served by the same host.
    let second = BoundSession::start(host, &updated.kr_now(), &agent).await;
    host.plugin_holding(2).await;
    assert_eq!(
        host.plugin_host(),
        Some(old_host.clone()),
        "the daemon adopted the host and started no other"
    );
    assert_eq!(
        host.plugin_descriptor4(),
        None,
        "adopting the host publishes no descriptor of the fourth protocol for it"
    );
    assert_eq!(host.observed_protocol().await, Ok(HostProtocol::V3));

    // The host ends under both programs; the daemon starts this release's own, which serves both
    // protocols.
    host.end_the_plugin_host().await;
    let next = host.another_plugin_host(&old_host).await;
    assert_runs_the_host_of(&next, updated.two.name());
    let (three, four) = host.descriptors_of(&next).await;
    assert_a_host_of_both_protocols(&three, &four);
    host.plugin_holding(2).await;
    assert_eq!(
        host.observed_protocol().await,
        Ok(HostProtocol::V4),
        "the next session meets this release's host on the fourth protocol"
    );

    updated.the_worker_is_as_it_was().await;
    end_program(&first_program);
    second.end(host, &updated.kr_now()).await;
    drop(first);
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
    host.end_the_plugin_host().await;
}

/// KR-REQ-24.24, KR-REQ-26.06, KR-ACC-035, the host half: a plugin host that replaces one
/// that crashed, started by the daemon of this release, answers a restore that carries a position
/// as not set, and a checkpoint of either host names no position.
///
/// This build's host writes no consumed positions, because a level it retains does not speak the
/// fourth protocol (`replay_writer_open`). So a first host's checkpoint holds no position to carry
/// to the next, and the answer to a restore that carries a position, a set record and a checkpoint
/// that names the same events, is not reachable from this suite today: the case holds what is true
/// with the writer closed, and fails where the writer opens, so that the half it cannot hold yet
/// is built beside it. The worker's side of the case, a held state trusted across connections, is
/// the worker's own.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_replaces_a_crashed_one_answers_a_restore_with_a_position_as_not_set_today() {
    assert!(
        !kr_protocol::retained::replay_writer_open(),
        "this build's host writes consumed positions: build the half that sets the record"
    );
    let updated = Updated::prepare(Setup {
        plugin: true,
        ..Setup::default()
    })
    .await
    .update()
    .await;
    let host = &updated.host;
    let agent = host.plugin_agent();
    let session = BoundSession::start(host, &updated.kr_now(), &agent).await;
    let first = host.plugin_host_published().await;
    let four = host.plugin_descriptor4_of(&first).await;
    host.plugin_holding(1).await;

    // The first host holds an instance of its own: a host with its writer closed names no
    // position for it, so there is none to carry to the next host.
    let mut raw = plugin_hosts::FourConnection::open(&four).await;
    raw.register(0x41, 1, &host.component_for(&first)).await;
    let saved = raw.checkpoint(0x41).await;
    assert!(
        saved.consumed.is_none(),
        "a host with its writer closed names no position: {:?}",
        saved.consumed
    );
    drop(raw);

    // The host crashes and the daemon starts another.
    host.end_the_plugin_host().await;
    let second = host.another_plugin_host(&first).await;
    let four = host.plugin_descriptor4_of(&second).await;
    host.plugin_holding(1).await;
    let mut raw = plugin_hosts::FourConnection::open(&four).await;
    raw.register(0x42, 2, &host.component_for(&second)).await;
    let record = raw
        .restore(0x42, 2, saved.state.clone(), Some(a_position()))
        .await;
    assert_eq!(
        record,
        Some(kr_plugin_service::protocol4::RecordState::NotSet),
        "a host with its writer closed does not set a record from a position"
    );
    let after = raw.checkpoint(0x42).await;
    assert!(
        after.consumed.is_none(),
        "the replacing host names no position either: {:?}",
        after.consumed
    );
    drop(raw);

    updated.the_worker_is_as_it_was().await;
    session.end(host, &updated.kr_now()).await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
    host.end_the_plugin_host().await;
}

/// KR-REQ-24.24, KR-REQ-26.06, KR-ACC-035, the host half: a plugin host of both protocols
/// with its writer closed, adopted by the next daemon, names no position in a checkpoint, and a
/// restore that carries one is answered as not set and leaves the instance as it was.
///
/// The case would use a host that an older release's daemon started; no release before this one
/// starts a host of the fourth protocol, so the host here is this release's, adopted by a daemon
/// that starts again. The worker's reset after the answer is the worker's own.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_the_next_daemon_adopts_answers_a_restore_with_a_position_as_not_set_and_keeps_its_instance()
 {
    assert!(
        !kr_protocol::retained::replay_writer_open(),
        "this build's host writes consumed positions: build the half that sets the record"
    );
    let mut updated = Updated::prepare(Setup {
        plugin: true,
        ..Setup::default()
    })
    .await
    .update()
    .await;
    let agent = updated.host.plugin_agent();
    let session = BoundSession::start(&updated.host, &updated.kr_now(), &agent).await;
    let process = updated.host.plugin_host_published().await;
    updated.host.plugin_descriptor4_of(&process).await;
    updated.host.plugin_holding(1).await;

    // The daemon stops and starts again, and adopts the host.
    assert!(
        updated.host.stop_the_daemon().await,
        "no daemon serves the host"
    );
    let controller = updated.host.store.stable(Program::Controller);
    updated.host.start_daemon(&controller).await;
    let host = &updated.host;
    assert_eq!(
        host.plugin_host(),
        Some(process.clone()),
        "the daemon adopted the host and started no other"
    );
    host.plugin_holding(1).await;
    let four = host.plugin_descriptor4_of(&process).await;

    let mut raw = plugin_hosts::FourConnection::open(&four).await;
    raw.register(0x51, 1, &host.component_for(&process)).await;
    let before = raw.checkpoint(0x51).await;
    assert!(
        before.consumed.is_none(),
        "a host with its writer closed names no position: {:?}",
        before.consumed
    );
    // A state another instance of the component wrote, with a position.
    let elsewhere = b"kalareach/well-behaved|7|elsewhere".to_vec();
    assert_ne!(elsewhere, before.state);
    let record = raw.restore(0x51, 1, elsewhere, Some(a_position())).await;
    assert_eq!(
        record,
        Some(kr_plugin_service::protocol4::RecordState::NotSet),
        "a host with its writer closed does not set a record from a position"
    );
    let after = raw.checkpoint(0x51).await;
    assert_eq!(
        after.state, before.state,
        "the restore that carried a position left the instance as it was"
    );
    assert!(after.consumed.is_none(), "{:?}", after.consumed);
    drop(raw);

    updated.the_worker_is_as_it_was().await;
    session.end(host, &updated.kr_now()).await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
    host.end_the_plugin_host().await;
}

/// KR-REQ-24.24, KR-REQ-26.06, KR-ACC-035, the host half: a worker of this release is
/// served over the fourth protocol by a host whose writer is closed, across a kill of the host. The
/// host the worker recovers on writes no consumed position, so the worker has none to read.
///
/// The worker's side of the case, a worker with its gate closed that reads every member of a host
/// with its writer open and uses none, needs a host with its writer open, which this build does
/// not start, and the worker's own use of a position. Neither is in this build, so the case holds
/// what is true today: a host with a closed writer names no position to a worker that asks.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_recovers_on_the_fourth_protocol_across_a_kill_and_the_host_names_no_position_today()
 {
    assert!(
        !kr_protocol::retained::replay_writer_open(),
        "this build's host writes consumed positions: build the half that reads them"
    );
    let updated = Updated::prepare(Setup {
        plugin: true,
        ..Setup::default()
    })
    .await
    .update()
    .await;
    let host = &updated.host;
    let agent = host.plugin_agent();
    let session = BoundSession::start(host, &updated.kr_now(), &agent).await;
    let first = host.plugin_host_published().await;
    host.plugin_descriptor4_of(&first).await;
    host.plugin_holding(1).await;
    assert_eq!(host.observed_protocol().await, Ok(HostProtocol::V4));

    // The host is killed under the running program; the worker asks again and binds on the next.
    host.end_the_plugin_host().await;
    let second = host.another_plugin_host(&first).await;
    let four = host.plugin_descriptor4_of(&second).await;
    host.plugin_holding(1).await;
    assert_eq!(
        host.observed_protocol().await,
        Ok(HostProtocol::V4),
        "the next session meets the host on the fourth protocol"
    );
    let mut raw = plugin_hosts::FourConnection::open(&four).await;
    raw.register(0x61, 1, &host.component_for(&second)).await;
    let checkpoint = raw.checkpoint(0x61).await;
    assert!(
        checkpoint.consumed.is_none(),
        "a host with its writer closed names no position to a worker that asks: {:?}",
        checkpoint.consumed
    );
    drop(raw);

    updated.the_worker_is_as_it_was().await;
    session.end(host, &updated.kr_now()).await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
    host.end_the_plugin_host().await;
}

/// KR-REQ-05.06, KR-REQ-26.06, KR-REQ-20.23, KR-ACC-035, the Unix half: a plugin host of both
/// protocols that outlives its daemon is adopted by the next one as the process it is. Both
/// descriptors are left as they were, nothing is started or published again, a client of this
/// release meets the host on the fourth protocol, and a session that binds afterwards is served by
/// the same process. The Windows half, the two pipes, is in `kr-controller`'s
/// `plugin_runtime_service`.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_host_of_both_protocols_is_adopted_by_the_next_daemon_as_the_process_it_is() {
    let mut updated = Updated::prepare(Setup {
        plugin: true,
        ..Setup::default()
    })
    .await
    .update()
    .await;
    let agent = updated.host.plugin_agent();
    let first = BoundSession::start(&updated.host, &updated.kr_now(), &agent).await;
    let process = updated.host.plugin_host_published().await;
    let (three, four) = updated.host.descriptors_of(&process).await;
    assert_a_host_of_both_protocols(&three, &four);
    updated.host.plugin_holding(1).await;
    let published = updated.host.plugin_descriptor_files();
    assert!(
        published.0.is_some() && published.1.is_some(),
        "both descriptor files are on disk"
    );

    assert!(
        updated.host.stop_the_daemon().await,
        "no daemon serves the host"
    );
    let controller = updated.host.store.stable(Program::Controller);
    updated.host.start_daemon(&controller).await;
    let host = &updated.host;
    assert_eq!(
        host.plugin_host(),
        Some(process.clone()),
        "the next daemon names the host the last one started"
    );
    assert_eq!(
        host.plugin_descriptor_files(),
        published,
        "the next daemon published nothing"
    );
    host.plugin_holding(1).await;
    assert_eq!(host.observed_protocol().await, Ok(HostProtocol::V4));

    // A session that binds after the adoption is served by the same process.
    let second = BoundSession::start(host, &updated.kr_now(), &agent).await;
    let held = tokio::time::timeout(Duration::from_secs(60), host.plugin_holding(2)).await;
    assert!(
        held.is_ok(),
        "the second session is served by the host the daemon adopted"
    );
    assert_eq!(
        host.plugin_host(),
        Some(process.clone()),
        "the daemon adopted the host and asked for no other"
    );
    assert_eq!(
        host.plugin_descriptor_files(),
        published,
        "no host was started: the descriptors are as they were"
    );
    assert_eq!(
        kr_ipc::identity::process_state(&process),
        kr_ipc::identity::ProcessState::Running,
        "the host runs until it is ended"
    );
    assert_eq!(host.observed_protocol().await, Ok(HostProtocol::V4));

    updated.the_worker_is_as_it_was().await;
    second.end(host, &updated.kr_now()).await;
    first.end(host, &updated.kr_now()).await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
    host.end_the_plugin_host().await;
}

/// KR-REQ-05.06, KR-REQ-26.06, KR-REQ-20.23, KR-ACC-035, the Unix half: the daemon of this
/// release starts the plugin host beside itself, from its own release, and publishes it under both
/// protocols. A client of this release meets it on the fourth protocol, a kill is recovered by
/// another host of the same release, published under both again, and the worker binds on it. The
/// layout with no release store, where the host is the program beside the daemon too, is in
/// `kr-controller`'s `plugin_runtime_service`; the suite always has a store.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_host_the_daemon_starts_is_published_under_both_protocols_and_a_kill_is_recovered()
{
    let updated = Updated::prepare(Setup {
        plugin: true,
        ..Setup::default()
    })
    .await
    .update()
    .await;
    let host = &updated.host;
    assert_eq!(
        host.plugin_host(),
        None,
        "no program has wanted a plugin host yet"
    );
    let agent = host.plugin_agent();
    let session = BoundSession::start(host, &updated.kr_now(), &agent).await;
    let first = host.plugin_host_published().await;
    // The launcher publishes `/4` before the worker is told the host is ready, so once the worker
    // holds a binding a client of this release meets the host on `/4`; the check comes before the
    // wait for the descriptor so that a launcher that publishes none fails here and not in a wait.
    host.plugin_holding(1).await;
    assert_eq!(
        host.observed_protocol().await,
        Ok(HostProtocol::V4),
        "a client of this release meets the host on the fourth protocol"
    );
    let (three, four) = host.descriptors_of(&first).await;
    assert_a_host_of_both_protocols(&three, &four);
    assert_runs_the_host_of(&first, updated.two.name());

    host.end_the_plugin_host().await;
    let second = host.another_plugin_host(&first).await;
    let (three, four) = host.descriptors_of(&second).await;
    assert_a_host_of_both_protocols(&three, &four);
    host.plugin_holding(1).await;
    assert_runs_the_host_of(&second, updated.two.name());
    assert_eq!(host.observed_protocol().await, Ok(HostProtocol::V4));

    updated.the_worker_is_as_it_was().await;
    session.end(host, &updated.kr_now()).await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
    host.end_the_plugin_host().await;
}

/// The version the delivery journal records and the privacy generation it holds, read from the
/// file beside the daemon that has it open.
fn delivery_journal_of(host: &Host) -> (i64, i64) {
    let path = host
        .tree
        .environment()
        .state_dir()
        .join(kr_controller::push::DELIVERY_JOURNAL);
    let connection =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("the delivery journal opens");
    let version = connection
        .query_row("SELECT version FROM delivery_schema", [], |row| row.get(0))
        .expect("the journal records a version");
    let generation = connection
        .query_row(
            "SELECT generation FROM delivery_privacy WHERE id = 0",
            [],
            |row| row.get(0),
        )
        .expect("the journal records a privacy generation");
    (version, generation)
}

/// Turns privacy mode on and then off with the `kr` of the current release, which writes the
/// privacy generation of the delivery journal twice. The change can report that it is still
/// settling, so each is asked for until the status says it took.
async fn privacy_on_and_off(host: &Host) {
    for enabled in [true, false] {
        let word = if enabled { "on" } else { "off" };
        until(&format!("privacy mode to be {word}"), || async {
            let _ = host.kr_json(&["privacy", word, "--json"]);
            let (_, status) = host.kr_json(&["privacy", "status", "--json"]);
            (status["enabled"] == Value::Bool(enabled)).then_some(())
        })
        .await;
    }
}

/// KR-REQ-26.10, KR-REQ-26.08: the release before writes the delivery journal at version 11, so the
/// update brings it to 12 and keeps what it holds; this release writes it; and after a rollback the
/// release before opens it at 11 again, writes it too, and the file still says 11. The privacy
/// generation is what the suite can see of the journal: no `kr` command reads a notification. Each
/// daemon writes it from the privacy record it keeps, so the case shows the open, the write and the
/// version, and not the content of a notification.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_puts_the_delivery_journal_back_to_version_11_and_the_release_before_reads_it() {
    let prepared = Updated::prepare(Setup::default()).await;
    let host = &prepared.host;

    // The release before writes the journal at version 11: two turns of privacy mode are
    // generation 2.
    privacy_on_and_off(host).await;
    assert_eq!(delivery_journal_of(host), (11, 2));

    // The update brings it to 12 as the daemon opens it, and keeps the generation.
    let updated = prepared.update().await;
    let host = &updated.host;
    assert_eq!(
        delivery_journal_of(host),
        (12, 2),
        "the update brought the journal to version 12 and kept what it held"
    );

    // This release writes it.
    privacy_on_and_off(host).await;
    assert_eq!(delivery_journal_of(host), (12, 4));

    // The rollback starts the release before's daemon, which opens the journal at version 11,
    // reads the generation this release wrote and writes the next ones.
    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    assert_eq!(delivery_journal_of(host), (11, 4));
    privacy_on_and_off(host).await;
    assert_eq!(
        delivery_journal_of(host),
        (11, 6),
        "the release before wrote the journal and left its version alone"
    );
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// The retained output an export document carries, joined.
fn exported_output(document: &Value) -> Vec<u8> {
    use base64::Engine as _;

    let mut output = Vec::new();
    for chunk in document["output"]["chunks"]
        .as_array()
        .expect("the retained output is a list of pieces")
    {
        output.extend(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(chunk["base64url"].as_str().expect("base64 text"))
                .expect("the piece decodes"),
        );
    }
    output
}

/// KR-REQ-26.06, KR-REQ-20.23, KR-ACC-029, KR-ACC-035: what the worker of the release before wrote
/// to the session's terminal is kept by the daemon of this release when the session closes, and `kr
/// export` of this release reads it back through the daemon.
#[tokio::test(flavor = "multi_thread")]
async fn the_output_of_a_session_of_the_release_before_is_exported_through_the_daemon_of_this_release()
 {
    let updated = Updated::new().await;
    let host = &updated.host;
    let typing = terminal_for(host, &updated.kr_before(), &["attach", &updated.display]);
    typing.ready().await;
    // The shell computes the marker, so the line as typed does not hold it.
    typing.type_line("echo KEPT-$((6*7))-OUTPUT");
    typing.expect("KEPT-42-OUTPUT").await;
    drop(typing);

    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
    let file = host.scratch("export").join("session.json");
    // The daemon refuses an export until it has seen the worker end and has the session's output.
    let started = Instant::now();
    loop {
        let output = host.run(
            &updated.kr_now(),
            &[
                "export",
                &updated.session_id.to_string(),
                "--output",
                &file.display().to_string(),
            ],
        );
        if output.status.success() {
            break;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "the closed session was not exported in {:?}: {}",
            started.elapsed(),
            String::from_utf8_lossy(&output.stderr)
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let document: Value = serde_json::from_slice(&std::fs::read(&file).expect("the exported file"))
        .expect("the export is one JSON document");
    assert_eq!(
        document["session"]["session_id"],
        updated.session_id.to_string(),
        "{document}"
    );
    let output = exported_output(&document);
    assert!(
        String::from_utf8_lossy(&output).contains("KEPT-42-OUTPUT"),
        "the export holds what the session showed: {}",
        String::from_utf8_lossy(&output).escape_debug()
    );
    // The closure the worker gave to the close this test asked for, not one the daemon wrote for a
    // worker that was lost.
    assert_eq!(
        document["closure"]["reason"], "close_requested",
        "and the worker's closure: {document}"
    );
    assert_eq!(
        document["closure"]["session_id"],
        updated.session_id.to_string(),
        "{document}"
    );
}

/// KR-REQ-23.34, KR-REQ-26.06, KR-REQ-20.23, KR-ACC-035: the `kr` of the release before issues a
/// share of its session with the live screen to a paired device, at a terminal. The daemon of this
/// release reads the lines on the screen from the worker of the release before, as the share asks,
/// and holds the share, which `kr share list` of this release shows.
#[tokio::test(flavor = "multi_thread")]
async fn a_share_with_the_live_screen_of_the_session_of_the_release_before_is_issued_through_the_daemon_of_this_release()
 {
    let updated = Updated::on_the_network().await;
    let host = &updated.host;
    let controller = host
        .tree
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let environment_id = host.tree.environment_id();
    let owner = door::Door::pair_the_first_owner(&controller, environment_id).await;
    owner
        .pair_a_guest(&controller, environment_id, "A guest phone")
        .await;

    let issuing = terminal_for(
        host,
        &updated.kr_before(),
        &[
            "share",
            "invite",
            &updated.display,
            "--to",
            "A guest phone",
            "--live",
        ],
    );
    issuing.expect("to issue this invitation").await;
    issuing.type_line("share");
    let code = issuing.ended().await;
    assert_eq!(
        code,
        0,
        "the release before's kr issued the share: {}",
        issuing.text().escape_debug()
    );

    let listed = host.run(&updated.kr_now(), &["--json", "share", "list"]);
    assert!(
        listed.status.success(),
        "kr share list: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let listed: Value = serde_json::from_slice(&listed.stdout).expect("a document");
    let held: Vec<&Value> = listed["grants"]
        .as_array()
        .expect("a list of shares")
        .iter()
        .filter(|share| share["recipient_name"] == "A guest phone")
        .collect();
    assert_eq!(held.len(), 1, "the guest holds the share: {listed}");
    assert_eq!(held[0]["live_screen"], true, "{listed}");

    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
    drop(owner);
}

/// KR-REQ-26.10, KR-REQ-26.08: a rollback to the release before reads every session archived under
/// this release. The journal of a closed session whose root was a command holds the session's
/// summary in the form the release before reads, so the shell and the directory it recorded are
/// what that release shows; the word that says the root was a command is kept in a row of its
/// own. The host events this release records for an agent turn that ended and a command that
/// failed are in the same journal: this release raised an item for each while the session was
/// live, and after the rollback the release before lists them, with no gap, and serves the words
/// of each from the host events of the journal, which hold the two columns that say where in the
/// order of a boot a row was decided: the release before names the columns it reads. The journal
/// holds the same two columns on its question feed, and the rows of both carry them filled. The
/// session also asked a question, which this release raised as an item while the session was live;
/// the close ended it, as the release before ends a closed session's pending question, so the
/// release before lists no question for the session. The case does not show the release before
/// reading a row of the question feed: it opens the attention store that this release's daemon
/// wrote, which has read the question already.
#[tokio::test(flavor = "multi_thread")]
async fn the_release_before_reads_the_journal_of_a_command_session_this_release_wrote() {
    let updated = Updated::new().await;
    let host = &updated.host;

    // A session of this release, live, whose journal takes what a worker of this release records of
    // the session's own work. The daemon of this release raises an item for each before the
    // session closes.
    let (display, session_now) = host.new_session(&updated.kr_now());
    let worker_now = host.worker_process(session_now);
    let path = host.tree.environment().journal_database(session_now);
    let endpoint = host
        .tree
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let raised = |inbox: &kr_protocol::attention::AttentionReadResult,
                  rule: kr_protocol::attention::AttentionRule| {
        inbox.items.iter().any(|item| item.rule == rule)
    };
    this_build_raises_the_work_of_a_session(&endpoint, &path, session_now).await;

    // The session closes, and its journal is then written as a command session's is: by this
    // release's own writer, from the summary the worker recorded with the marker set.
    host.close(&updated.kr_now(), &display);
    host.worker_ended(&worker_now).await;
    // The close ends the pending question: a closed session's request can no longer be answered,
    // while the review work and the failed command stay.
    let last_close_read = std::cell::RefCell::new(String::from("no inbox could be read"));
    until_seeing(
        "the daemon of this release to end the question's item at the close",
        || last_close_read.borrow().clone(),
        || async {
            let read = read_inbox_here(&endpoint, session_now).await;
            *last_close_read.borrow_mut() = format!("{read:?}");
            let inbox = read?;
            (raised(&inbox, kr_protocol::attention::AttentionRule::ReviewReady)
                && raised(&inbox, kr_protocol::attention::AttentionRule::CommandFailed)
                && !raised(&inbox, kr_protocol::attention::AttentionRule::PendingInput))
            .then_some(())
        },
    )
    .await;
    let recorded = {
        let mut journal = kr_worker::journal::Journal::open(&path).expect("opens the journal");
        let mut summary = journal
            .read_session(session_now)
            .expect("reads the summary")
            .expect("the worker recorded the session");
        summary.root = Some(kr_protocol::session::SessionRoot::Command);
        journal
            .record_session(&summary)
            .expect("records the command session");
        assert_eq!(
            journal
                .read_session(session_now)
                .expect("reads it back")
                .expect("the summary")
                .root,
            Some(kr_protocol::session::SessionRoot::Command),
            "this release reads the marker back"
        );
        summary
    };

    // The rollback goes on beside the release before's own session, and that release's `kr` reads
    // the closed session whole.
    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    let read = host.run(&updated.kr_before(), &["--json", "status", &display]);
    assert!(
        read.status.success(),
        "the release before's kr status: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let read: Value = serde_json::from_slice(&read.stdout).expect("a document");
    assert_eq!(read["session_id"], session_now.to_string(), "{read}");
    assert_eq!(read["shell"], recorded.shell_path, "{read}");
    assert_eq!(
        read["cwd"], recorded.cwd,
        "the directory the journal recorded is shown, not a summary rebuilt from the closure: {read}"
    );

    // The release before's daemon lists the two items this release kept, with no gap, and serves
    // the words of each from the host events of the journal. It lists no question: the session is
    // closed, and its pending question ended at the close.
    let last_read = std::cell::RefCell::new(String::from("no inbox could be read"));
    let inbox = until_seeing(
        "the daemon of the release before to list the work this release raised",
        || last_read.borrow().clone(),
        || async {
            let read = read_inbox_here(&endpoint, session_now).await;
            *last_read.borrow_mut() = format!("{read:?}");
            let inbox = read?;
            (raised(&inbox, kr_protocol::attention::AttentionRule::ReviewReady)
                && raised(&inbox, kr_protocol::attention::AttentionRule::CommandFailed)
                && inbox.items.iter().all(|item| item.summary.0.is_some()))
            .then_some(inbox)
        },
    )
    .await;
    assert!(inbox.gaps.is_empty(), "{inbox:?}");
    assert!(
        !raised(&inbox, kr_protocol::attention::AttentionRule::PendingInput),
        "the release before lists no question for a closed session: {inbox:?}"
    );
    let words = |rule: kr_protocol::attention::AttentionRule| {
        inbox
            .items
            .iter()
            .find(|item| item.rule == rule)
            .and_then(|item| item.summary.0.clone())
            .unwrap_or_default()
    };
    assert_eq!(
        words(kr_protocol::attention::AttentionRule::ReviewReady),
        "An agent turn finished.",
        "{inbox:?}"
    );
    assert_eq!(
        words(kr_protocol::attention::AttentionRule::CommandFailed),
        "A command exited with status 3.",
        "{inbox:?}"
    );

    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// KR-REQ-26.10, KR-REQ-26.08, KR-REQ-23.45: a rollback to the release before leaves a question
/// that the test's own connection wrote through this release's ledger code, while the session's
/// worker lived and no daemon ran, to the release before to read. The question is asked, with the
/// evidence columns that this release's ledger writes in its row, and the host events and their
/// evidence columns are written, after this release's daemon stopped and while the session's
/// worker still runs, so that daemon never read the row: the attention store holds no position
/// for the session's question feed.
/// The worker then ends, the stores go back to the versions the release before reads, the
/// rollback goes on with no daemon to hand over, and the release before's daemon starts. It reads
/// the session's journal to its end with no gap, and the store's position for the question feed
/// stands at the feed's head: only the release before can have moved it there.
///
/// The case does not show the words of the question: its session ended, and the question of a
/// session that ended is ended with it.
#[tokio::test(flavor = "multi_thread")]
async fn the_release_before_reads_a_question_this_release_wrote_while_no_daemon_ran() {
    use kr_protocol::attention::AttentionRule;

    let mut updated = Updated::new().await;

    // A session of this release, live, and its journal.
    let (_, session_now) = updated.host.new_session(&updated.kr_now());
    let worker_now = updated.host.worker_process(session_now);
    let environment = updated.host.tree.environment();
    let journal = environment.journal_database(session_now);
    let store = environment.state_dir().join("attention.sqlite3");
    let endpoint = environment.controller_endpoint().expect("an endpoint");

    // No daemon runs, and the session's worker does. The question, the host events and the two
    // columns of both tables go into the journal through connections of the test's own.
    assert!(
        updated.host.stop_the_daemon().await,
        "no daemon serves the host"
    );
    assert_eq!(
        kr_ipc::identity::process_state(&worker_now),
        kr_ipc::identity::ProcessState::Running,
        "the session's worker runs while no daemon does"
    );
    ask_in_the_journal(&journal, session_now);
    record_what_this_release_records_of_a_session_s_work(&journal);
    for (sequence, reading) in [(1, TURN_READING), (2, COMMAND_READING)] {
        assert_eq!(
            stamp_at(&journal, "host_events", sequence),
            Some(stored_stamp(reading)),
            "the host event at sequence {sequence} that the release before is given holds the \
             stamp that this release's journal wrote with it"
        );
    }
    let head = question_feed_head(&journal);
    assert!(head > 0, "the question is in the feed");
    assert_eq!(
        stamp_at(&journal, "question_events", head),
        Some(stored_stamp(0)),
        "the question row that the release before is given holds the stamp that this release's \
         ledger wrote with it"
    );
    assert_eq!(
        store_position_of(&store, session_now, "questions"),
        None,
        "the store holds no position for the question feed: the daemon of this release never read \
         the question at sequence {head}"
    );

    // The worker ends with no daemon to hear of it, the stores go back, the rollback goes on, and
    // the release before's daemon starts.
    assert_eq!(
        kr_ipc::identity::process_state(&worker_now),
        kr_ipc::identity::ProcessState::Running,
        "the session's worker still runs at the moment the test ends the process it recorded"
    );
    end_program(&worker_now);
    updated.host.worker_ended(&worker_now).await;
    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = updated.host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback with no daemon: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        updated.host.store.current().expect("reads"),
        Some(updated.one.name().clone()),
        "the rollback switched to the release before"
    );
    let controller = updated.host.store.stable(Program::Controller);
    assert!(
        LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .is_err(),
        "no daemon answers at the controller's endpoint before the release before's daemon starts"
    );
    updated.host.start_daemon(&controller).await;
    let host = &updated.host;
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's"
    );

    // The release before's daemon ends its pass over the journal: it lists what the host events
    // hold, or it notes a gap. A gap means it could not read what this release wrote.
    let raised = |inbox: &kr_protocol::attention::AttentionReadResult, rule: AttentionRule| {
        inbox.items.iter().any(|item| item.rule == rule)
    };
    let last_read = std::cell::RefCell::new(String::from("no inbox could be read"));
    let inbox = until_seeing(
        "the daemon of the release before to end its pass over the journal this release wrote",
        || last_read.borrow().clone(),
        || async {
            let read = read_inbox_here(&endpoint, session_now).await;
            *last_read.borrow_mut() = format!("{read:?}");
            let inbox = read?;
            ((raised(&inbox, AttentionRule::ReviewReady)
                && raised(&inbox, AttentionRule::CommandFailed))
                || !inbox.gaps.is_empty())
            .then_some(inbox)
        },
    )
    .await;
    assert!(
        inbox.gaps.is_empty(),
        "the release before read the whole journal of the session: {inbox:?}"
    );
    assert_eq!(
        store_position_of(&store, session_now, "questions"),
        Some(head),
        "the release before read the question this release wrote: {inbox:?}"
    );
    assert!(
        !raised(&inbox, AttentionRule::PendingInput),
        "the question of a session that ended is ended: {inbox:?}"
    );

    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// KR-REQ-26.10, KR-REQ-26.08, KR-REQ-25.25: a session of this release keeps when its output was
/// produced in a store of its own beside the spool, which the release before names too. A
/// rollback leaves that store where it is, and the release before reads the session's output from
/// its spool: the bytes and the file its `kr export` writes are all there.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_leaves_the_record_of_when_output_was_produced_and_the_release_before_exports_the_output()
 {
    let updated = Updated::new().await;
    let host = &updated.host;

    let (display, session_now) = host.new_session(&updated.kr_now());
    let worker_now = host.worker_process(session_now);
    let typing = terminal_for(host, &updated.kr_now(), &["attach", &display]);
    typing.ready().await;
    // The shell computes the marker, so the line as typed does not hold it.
    typing.type_line("echo KEPT-$((6*7))-OUTPUT");
    typing.expect("KEPT-42-OUTPUT").await;
    drop(typing);
    host.close(&updated.kr_now(), &display);
    host.worker_ended(&worker_now).await;
    let times = host.tree.environment().session_output_times(session_now);
    assert!(
        times.is_file(),
        "the session's worker kept when its output was produced in {}",
        times.display()
    );

    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    assert!(times.is_file(), "the rollback leaves the store alone");

    let file = host.scratch("export-after-rollback").join("session.json");
    let started = Instant::now();
    loop {
        let output = host.run(
            &updated.kr_before(),
            &[
                "export",
                &session_now.to_string(),
                "--output",
                &file.display().to_string(),
            ],
        );
        if output.status.success() {
            break;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "the release before did not export the closed session in {:?}: {}",
            started.elapsed(),
            String::from_utf8_lossy(&output.stderr)
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let document: Value = serde_json::from_slice(&std::fs::read(&file).expect("the exported file"))
        .expect("the export is one JSON document");
    assert_eq!(
        document["session"]["session_id"],
        session_now.to_string(),
        "{document}"
    );
    let output = exported_output(&document);
    assert!(
        String::from_utf8_lossy(&output).contains("KEPT-42-OUTPUT"),
        "the release before exports what the session showed: {}",
        String::from_utf8_lossy(&output).escape_debug()
    );

    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// KR-REQ-26.07, KR-REQ-20.23: the local window outlasts the public one. A host whose daemon states
/// public major 2 lists only major 2 to a device, so a device of major 1 is refused at the door; and
/// in the same run that daemon adopts the live worker of the release before, which speaks major 1
/// and is at a level the daemon retains, and the session is kept: the worker is the process it was,
/// the `kr` of release two, which states major 2, closes it through the daemon, so the daemon of
/// this release speaks the protocol of the worker that outlived the update, and a client of major 1
/// is refused by that daemon.
#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_of_a_later_public_major_keeps_the_session_of_the_release_before() {
    let mut updated = Updated::on_the_network().await;
    let host = &mut updated.host;
    assert!(host.stop_the_daemon().await, "the daemon stops");
    let controller = host.store.stable(Program::Controller);
    host.start_daemon_with(
        &controller,
        &[(LATER_MAJOR_VARIABLE, std::ffi::OsStr::new("2"))],
        &[],
    )
    .await;
    let endpoint = host
        .tree
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let later = kr_protocol::hello::ProtocolVersion::new(LATER_MAJOR, 0);
    assert_eq!(host.daemon_states().await, LATER_MAJOR);

    // Major 1 has left the device list: a device that offers it is refused at the door.
    assert_eq!(
        door::refused_at_the_door(&endpoint, host.tree.environment_id(), later).await,
        kr_protocol::error::ErrorCode::UnsupportedSchema
    );
    // And the daemon admits clients of the major it states alone.
    assert!(
        LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .is_err(),
        "a client of major 1 is refused by a daemon that states major 2"
    );

    // The worker of the release before, which speaks major 1, is still reached through the daemon
    // of major 2, and the session is kept.
    updated.the_worker_is_as_it_was().await;
    let host = &updated.host;
    let (closed, said) = host.kr_json_with(
        &[(LATER_MAJOR_VARIABLE, std::ffi::OsStr::new("2"))],
        &["close", &updated.display, "--json"],
    );
    assert!(
        closed.status.success(),
        "release two's kr closes the session through the daemon of major 2: {said} {}",
        String::from_utf8_lossy(&closed.stderr)
    );
    host.worker_ended(&updated.worker).await;
    host.released(updated.one.name()).await;
}

/// KR-REQ-26.07, KR-REQ-26.10: a rollback goes back across a public major beside a live worker of
/// the release before. The host's daemon states major 2 beside the session's worker, which speaks
/// major 1 (the case before shows the daemon adopting it); release two's `kr`, which states major 2,
/// looks at that worker with the offer of a build that retains its level, finds its level held by
/// the release it goes back to, and goes ahead: the daemon is the release before's again, and the
/// worker is the process it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_from_a_daemon_of_a_later_public_major_goes_on_beside_the_session_of_the_release_before()
 {
    // The rollback's own `kr` states major 2, and the daemon it restores is the release before's,
    // which states its own major whatever variable the program that starts it carries.
    let mut updated = Updated::start(Setup {
        states_its_own_major: true,
        ..Setup::default()
    })
    .await;
    let host = &mut updated.host;
    assert!(host.stop_the_daemon().await, "the daemon stops");
    let controller = host.store.stable(Program::Controller);
    host.start_daemon_with(
        &controller,
        &[(LATER_MAJOR_VARIABLE, std::ffi::OsStr::new("2"))],
        &[],
    )
    .await;
    assert_eq!(host.daemon_states().await, LATER_MAJOR);
    updated.the_worker_is_as_it_was().await;

    let host = &updated.host;
    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json_with(
        &[(LATER_MAJOR_VARIABLE, std::ffi::OsStr::new("2"))],
        &["host", "rollback", "--json"],
    );
    assert!(
        output.status.success(),
        "a rollback across a public major goes ahead beside the worker: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.one.name().clone())
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    assert_eq!(host.daemon_states().await, 1, "and it states major 1 again");
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// The definition E2 installs: three apply nodes in the shape the release before stored them, with
/// no object for a reference to move to. One is a reference apply that is not a preflight, which a
/// release that moves a reference would refuse for naming none, one is a preflight and one is a
/// proposal.
fn a_definition_of_stored_apply_nodes(
    grant: kr_protocol::ids::GrantId,
) -> kr_protocol::automation::WorkflowDefinition {
    use kr_protocol::automation::{
        WorkflowActionKind, WorkflowDeadlines, WorkflowDefinition, WorkflowNode,
        WorkflowResourceScope, WorkflowTrigger,
    };
    use kr_protocol::changeset::{DestinationClass, DiffApplyParams, ExpectedReference};
    use kr_protocol::ids::{ChangeSetId, ChangeSetVersion, WorkflowId, WorkspaceId};
    use kr_protocol::scalars::{U64, Uuid};

    let params = |edit: &dyn Fn(&mut DiffApplyParams)| {
        let mut params = DiffApplyParams {
            change_set_id: ChangeSetId::new(Uuid::from_bytes([0x33; 16])),
            version: ChangeSetVersion::new(1),
            destination: DestinationClass::Proposal,
            workspace_id: Nullable::some(WorkspaceId::new(Uuid::from_bytes([0x34; 16]))),
            expected_reference: Nullable::null(),
            affected: Vec::new(),
            paths: Vec::new(),
            preflight_only: false,
            acknowledged_limitations: Vec::new(),
        };
        edit(&mut params);
        serde_json::to_string(&params).expect("the node's parameters")
    };
    let reference = |expected: Nullable<String>| {
        Nullable::some(ExpectedReference {
            name: "refs/heads/main".to_owned(),
            expected_old_value: expected,
            new_value: Nullable::null(),
        })
    };
    let node = |id: &str, action_params: String| WorkflowNode {
        node_id: id.to_owned(),
        action_kind: WorkflowActionKind::ApplyDiff,
        action_params,
        declared_environment: Nullable::null(),
    };
    WorkflowDefinition {
        workflow_id: WorkflowId::new(Uuid::from_bytes([0x41; 16])),
        revision: U64::new(1),
        name: "stored apply nodes".to_owned(),
        description: Nullable::null(),
        trigger: WorkflowTrigger {
            event_type: "manual".to_owned(),
        },
        resource_scope: WorkflowResourceScope::default(),
        nodes: vec![
            node(
                "move",
                params(&|params| {
                    params.destination = DestinationClass::VersionedReference;
                    params.expected_reference = reference(Nullable::null());
                }),
            ),
            node(
                "preflight",
                params(&|params| {
                    params.destination = DestinationClass::VersionedReference;
                    params.expected_reference = reference(Nullable::some("a".repeat(40)));
                    params.preflight_only = true;
                }),
            ),
            node("proposal", params(&|_| {})),
        ],
        edges: Vec::new(),
        deadlines: WorkflowDeadlines::default(),
        grant_reference: grant,
        enabled: false,
        explicit_recurrence: false,
    }
}

/// One workflow mutation, made over the daemon's own socket as the person at the host, and what the
/// daemon answered.
async fn a_workflow_mutation<P: serde::Serialize + ?Sized>(
    endpoint: &kr_ipc::paths::Endpoint,
    environment_id: kr_protocol::ids::EnvironmentId,
    method: Method,
    params: &P,
) -> Result<kr_protocol::envelope::ParamsValue, kr_protocol::error::ProtocolError> {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .expect("reaches the daemon");
    client
        .mutate(
            method,
            kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            kr_protocol::envelope::ActionTarget::environment(environment_id),
            params,
        )
        .await
        .expect("the call reaches the daemon")
}

/// One `workflow.read` over the daemon's own socket, as the person at the host reads.
async fn a_workflow_read(
    endpoint: &kr_ipc::paths::Endpoint,
    params: &kr_protocol::automation::WorkflowReadParams,
) -> kr_protocol::automation::WorkflowReadResult {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .expect("reaches the daemon");
    client
        .request(Method::WorkflowRead, params)
        .await
        .expect("the call reaches the daemon")
        .expect("workflow.read succeeds")
        .to_typed()
        .expect("a read result")
}

/// KR-REQ-25.13, KR-REQ-26.10, KR-REQ-26.08: a definition the release before stored, with apply
/// nodes, is held when this release first opens its journal. A run of it answers that the
/// revision is paused until the owner at the host enables it. Once the owner has, the host
/// dispatches the stored nodes as this release carries them out: the nodes that name a reference
/// or a preflight fail by their destination, and the node that names a proposal reaches the check
/// of the version it names, which this host does not hold, so the run is paused there and the
/// call answers that refusal. Nothing is applied. The workflows journal is raised past what the
/// release before reads, so a rollback to it is refused, naming the workflows store.
///
/// A stored apply node is decoded again at every run's admission, and the release before decodes
/// it in the shape it stored. A node this release lets a reference move to an object with is not a
/// node a stored one can be, and a stored one that names none must stay admitted.
#[tokio::test(flavor = "multi_thread")]
async fn a_stored_apply_node_is_held_across_an_update_and_the_rollback_is_refused() {
    use kr_protocol::automation::{
        WorkflowEnableParams, WorkflowInstallParams, WorkflowRunParams, WorkflowRunResult,
    };

    let prepared = Updated::prepare(Setup {
        network: true,
        ..Setup::default()
    })
    .await;
    let endpoint = prepared
        .host
        .tree
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let environment_id = prepared.host.tree.environment_id();
    // The grant a workflow acts under is one the host issued, and the first owner's carries every
    // right, the right to apply a diff among them.
    let owner = door::Door::pair_the_first_owner(&endpoint, environment_id).await;
    let document = a_definition_of_stored_apply_nodes(owner.grant_id);
    let _: kr_protocol::automation::WorkflowInstallResult = a_workflow_mutation(
        &endpoint,
        environment_id,
        Method::WorkflowInstall,
        &WorkflowInstallParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
            definition: document.clone(),
            grant_reference: document.grant_reference,
        },
    )
    .await
    .expect("the release before installs the definition")
    .to_typed()
    .expect("an install result");
    let enable = || {
        let (endpoint, document) = (endpoint.clone(), document.clone());
        async move {
            a_workflow_mutation(
                &endpoint,
                environment_id,
                Method::WorkflowEnable,
                &WorkflowEnableParams {
                    workflow_id: document.workflow_id,
                    revision: document.revision,
                },
            )
            .await
        }
    };
    enable().await.expect("the release before enables it");

    let run = |event: &'static str| {
        let (endpoint, document) = (endpoint.clone(), document.clone());
        async move {
            a_workflow_mutation(
                &endpoint,
                environment_id,
                Method::WorkflowRun,
                &WorkflowRunParams {
                    workflow_id: document.workflow_id,
                    revision: document.revision,
                    event_id: event.to_owned(),
                    event_type: "manual".to_owned(),
                    event_payload: Nullable::null(),
                },
            )
            .await
        }
    };
    let before: WorkflowRunResult = run("evt-before-the-update")
        .await
        .expect("a run of a stored definition is admitted by the release before")
        .to_typed()
        .expect("a run result");
    assert_eq!(before.workflow_id, document.workflow_id);

    let updated = prepared.update().await;
    let refused = run("evt-after-the-update")
        .await
        .expect_err("the revision is held when this release first opens the journal");
    assert!(
        refused.message.contains("paused"),
        "the refusal says the revision is paused: {refused:?}"
    );
    enable()
        .await
        .expect("the owner at the host enables the held revision");
    // The owner's enable lets the run through to its nodes. The two nodes that name a reference
    // and a preflight fail by their destination, and the node that names a proposal reaches the
    // check of the version it names, which this host does not hold: that refusal pauses the run
    // and is what the call answers. Nothing is applied.
    let change_set =
        kr_protocol::ids::ChangeSetId::new(kr_protocol::scalars::Uuid::from_bytes([0x33; 16]));
    let reached = run("evt-after-the-enable").await;
    assert!(
        reached.is_err(),
        "the stored proposal node names a version this host does not hold: {reached:?}"
    );
    let refusal = reached.expect_err("checked above");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::PermissionDenied,
        "{refusal:?}"
    );
    assert!(
        refusal.message.contains(&change_set.to_string()),
        "the refusal names the change set the node names: {refusal:?}"
    );
    let read = a_workflow_read(
        &endpoint,
        &kr_protocol::automation::WorkflowReadParams {
            workflow_id: Nullable::some(document.workflow_id),
            revision: Nullable::some(document.revision),
            run_id: Nullable::null(),
            causal_root_id: Nullable::null(),
        },
    )
    .await;
    let run_after_the_enable = read
        .runs
        .iter()
        .find(|summary| summary.trigger_event_id == "evt-after-the-enable")
        .expect("the run the owner's enable let through is recorded");
    assert_eq!(
        run_after_the_enable.status,
        kr_protocol::automation::WorkflowRunStatus::Paused,
        "the refusal paused the run: {run_after_the_enable:?}"
    );
    // The receipts of a run are read by naming the run.
    let receipts = a_workflow_read(
        &endpoint,
        &kr_protocol::automation::WorkflowReadParams {
            workflow_id: Nullable::some(document.workflow_id),
            revision: Nullable::some(document.revision),
            run_id: Nullable::some(run_after_the_enable.run_id),
            causal_root_id: Nullable::null(),
        },
    )
    .await;
    assert_eq!(
        receipts.node_receipts.len(),
        3,
        "the run holds one receipt for each of its three nodes: {:?}",
        receipts.node_receipts
    );
    let node_status = |node: &str| {
        receipts
            .node_receipts
            .iter()
            .find(|receipt| receipt.node_id == node)
            .map(|receipt| receipt.status)
    };
    assert_eq!(
        node_status("move"),
        Some(kr_protocol::automation::NodeStatus::Failed)
    );
    assert_eq!(
        node_status("preflight"),
        Some(kr_protocol::automation::NodeStatus::Failed)
    );
    assert_eq!(
        node_status("proposal"),
        Some(kr_protocol::automation::NodeStatus::Paused)
    );
    assert!(
        receipts
            .node_receipts
            .iter()
            .all(|receipt| receipt.output.0.is_none()),
        "no node produced anything: nothing was applied"
    );

    // Only the workflows journal is left above what the release before reads.
    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = updated.host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "the rollback is refused: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let message = said["message"].as_str().unwrap_or_default().to_owned();
    assert!(
        message.contains("workflows")
            && message.contains(&format!(
                "schema version {}",
                kr_automation::store::WORKFLOW_HOLD_SCHEMA_VERSION
            ))
            && message.contains("reads versions"),
        "the refusal names the workflows store, its version and what the release before reads: {said}"
    );
    assert_eq!(
        updated.host.daemon_build().await,
        format!("kr-controller/{}", updated.two.name()),
        "the daemon of this release still serves"
    );
    drop(owner);
}

/// KR-REQ-25.17: a journal that an authorised rearm raised is refused by the rollback, naming the
/// workflows store.
///
/// A chain runs out and the owner rearms it. The rearm writes the record that ends the chain's
/// item, which raises the journal to version 10, and the release before reads neither 8 nor 9 nor
/// 10. The rollback is refused, the refusal names the workflows store and its version, and the
/// daemon that serves afterwards is the one of this release.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_is_refused_for_a_journal_a_rearm_raised() {
    use kr_protocol::automation::{
        WorkflowEnableParams, WorkflowInstallParams, WorkflowRearmParams, WorkflowRunParams,
        WorkflowRunResult,
    };
    use kr_protocol::scalars::U64;

    let updated = Updated::prepare(Setup {
        network: true,
        ..Setup::default()
    })
    .await
    .update()
    .await;
    let environment = updated.host.tree.environment();
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let environment_id = updated.host.tree.environment_id();
    let owner = door::Door::pair_the_first_owner(&endpoint, environment_id).await;
    let mut document = a_definition_of_stored_apply_nodes(owner.grant_id);
    document.name = "a chain the owner rearms".to_owned();
    document.nodes = vec![kr_protocol::automation::WorkflowNode {
        node_id: "notice".to_owned(),
        action_kind: kr_protocol::automation::WorkflowActionKind::AttentionNotice,
        action_params: r#"{"summary":"the chain ran"}"#.to_owned(),
        declared_environment: Nullable::null(),
    }];
    let _: kr_protocol::automation::WorkflowInstallResult = a_workflow_mutation(
        &endpoint,
        environment_id,
        Method::WorkflowInstall,
        &WorkflowInstallParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
            definition: document.clone(),
            grant_reference: document.grant_reference,
        },
    )
    .await
    .expect("the daemon installs the definition")
    .to_typed()
    .expect("an install result");
    a_workflow_mutation(
        &endpoint,
        environment_id,
        Method::WorkflowEnable,
        &WorkflowEnableParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
        },
    )
    .await
    .expect("the daemon enables it");
    let run: WorkflowRunResult = a_workflow_mutation(
        &endpoint,
        environment_id,
        Method::WorkflowRun,
        &WorkflowRunParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
            event_id: "evt-root".to_owned(),
            event_type: "manual".to_owned(),
            event_payload: Nullable::null(),
        },
    )
    .await
    .expect("the run is admitted")
    .to_typed()
    .expect("a run result");

    // The chain runs out, as a breached ceiling leaves it, and the owner rearms it.
    let journal = rusqlite::Connection::open(workflows_database_of(&environment))
        .expect("the workflow journal opens");
    journal
        .busy_timeout(Duration::from_secs(30))
        .expect("waits for the daemon's writes");
    journal
        .execute(
            "UPDATE causal_budgets SET exhausted = 1, paused = 1 WHERE causal_root_id = ?1",
            [run.causal_root_id.to_string()],
        )
        .expect("the chain's budget is run out");
    drop(journal);
    a_workflow_mutation(
        &endpoint,
        environment_id,
        Method::WorkflowRearm,
        &WorkflowRearmParams {
            causal_root_id: run.causal_root_id,
            grant_reference: owner.grant_id,
            generation: U64::new(0),
        },
    )
    .await
    .expect("the owner rearms the chain");

    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = updated.host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "the rollback is refused: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let message = said["message"].as_str().unwrap_or_default().to_owned();
    assert!(
        message.contains("workflows")
            && message.contains("schema version 10")
            && message.contains("reads versions"),
        "the refusal names the workflows store, its version and what the release before reads: {said}"
    );
    assert_eq!(
        updated.host.daemon_build().await,
        format!("kr-controller/{}", updated.two.name()),
        "the daemon of this release still serves"
    );
    drop(owner);
}

/// KR-REQ-23.24: the hold a voice start leaves is a store of its own that the release before names
/// too, and its daemon opens it at its start. A rollback to the release before is not refused: the
/// release before keeps the row as it stood, leaves the file unchanged from the moment its daemon
/// answers to the moment it serves the device, and serves the same device. An update again opens
/// the store, finds the row as it was left, and the host holds the device under the same action
/// until the same moment.
///
/// The registry is not what the case asks about: it is put back to the version the release before
/// writes, since a rollback to the release before is refused for the registry at the version this
/// release writes.
#[tokio::test(flavor = "multi_thread")]
async fn a_voice_start_hold_is_kept_across_a_rollback_and_an_update() {
    use kr_controller::voice_start_holds::{Decision, Record, VOICE_START_HOLDS_RECORD};

    let mut updated = Updated::on_the_network().await;
    let environment = updated.host.tree.environment();
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let door =
        door::Door::pair_the_first_owner(&endpoint, updated.host.tree.environment_id()).await;
    door.is_served_again()
        .await
        .expect("the control: this release serves the owner device");
    let actor = kr_transport::listener::device_principal(&door.device_id);

    // The daemon stops, and a start's row is written in the store the way the start writes it:
    // under an action of its own, to end a day from now.
    assert!(updated.host.stop_the_daemon().await, "the daemon stops");
    bind_the_network_at(&updated.host, &updated.one, &door.host_socket().to_string());
    let action = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
    let asked = kr_ipc::now_ms().get();
    let ends = asked + 86_400_000;
    {
        let record = Record::open(environment.state_dir()).expect("the store opens");
        let decided = record
            .begin(
                actor.clone(),
                action,
                None,
                &|| (asked, ends),
                &|_, _| Ok(false),
                &|_| true,
            )
            .expect("the row is written");
        assert_eq!(decided, Decision::Admitted);
    }
    let controller = updated.host.store.stable(Program::Controller);
    updated.host.start_daemon(&controller).await;
    let host = &updated.host;
    let file = environment.state_dir().join(VOICE_START_HOLDS_RECORD);
    let standing = |why: &str| {
        let row = Record::open(environment.state_dir())
            .expect("the store opens")
            .standing(actor.clone())
            .expect("the store reads")
            .unwrap_or_else(|| panic!("{why}: the row stands"));
        (row.action, row.asked_ms, row.ends_ms)
    };
    assert_eq!(
        standing("this release holds the row it started on"),
        (action, asked, ends)
    );

    // The row as it stands before the rollback starts the release before: what that release does
    // while it starts is compared with this one, and not with what it left once it was running.
    let before = standing("before the rollback");

    // The rollback is not refused, and the release before serves the device and leaves the store.
    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "a store of holds does not refuse a rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    let left = std::fs::read(&file).expect("the store is still there");
    door.is_served_again()
        .await
        .expect("the release before serves the device");
    assert_eq!(
        std::fs::read(&file).expect("the store is still there"),
        left,
        "the release before leaves the store unchanged until it serves the device"
    );
    assert_eq!(
        standing("the release before, from its start to its service"),
        before,
        "and the row is the one that stood before the release before started"
    );

    // The update again finds the row where it was left.
    let archive = host.scratch("archives").join("two-again.tar.gz");
    updated.two.archive(&archive);
    let (output, said) = host.kr_json(&[
        "host",
        "update",
        "--archive",
        &archive.display().to_string(),
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "the update again goes ahead: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.two.name()),
        "the daemon is this build's again"
    );
    door.is_served_again()
        .await
        .expect("this release serves the device again");
    assert_eq!(
        standing("the update again"),
        (action, asked, ends),
        "the host holds the device under the same action until the same moment"
    );
}

/// KR-REQ-26.10, KR-REQ-26.08, KR-REQ-24.15: the record that a restored policy waits for the person
/// at the machine is a store of its own that the release before names too. A host that reads it
/// refuses an owner device for the wait. A rollback to the release before is not refused, and it
/// leaves the record where it was: the release before reads it and refuses the same device for the
/// wait, so the wait holds across the rollback. An update again finds the record, and the host
/// waits again, refusing the device and with the record as the rollback left it, naming the policy
/// the host holds, and the moment the restore was found and the list of what the wait owes kept,
/// until the person at the machine has revoked what the list names and confirms.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_leaves_the_record_of_a_restored_policy_and_an_update_again_waits_on_it() {
    use kr_controller::grants::restored::{self, Found, Record};
    use kr_protocol::organisation::{HostPolicyConfirmParams, HostPolicyConfirmResult};

    let mut updated = Updated::on_the_network().await;
    let environment = updated.host.tree.environment();
    let file = restored::file_beside(&environment.registry_database());
    let endpoint = environment.controller_endpoint().expect("an endpoint");

    // An owner device is paired with this release's daemon, and the host binds where it listens
    // now, so that the device dials the same socket after each restart.
    let door =
        door::Door::pair_the_first_owner(&endpoint, updated.host.tree.environment_id()).await;
    door.is_served_again()
        .await
        .expect("the control: with no wait standing the owner device is served");
    // A device the wait will owe: the record lists it, and the release before reads and keeps the
    // list too.
    let guest = door
        .pair_a_guest(&endpoint, updated.host.tree.environment_id(), "A guest")
        .await;
    assert!(updated.host.stop_the_daemon().await, "the daemon stops");
    bind_the_network_at(&updated.host, &updated.one, &door.host_socket().to_string());
    let owed = restored::Owed {
        origin: kr_protocol::scalars::Digest256::from_bytes([9; 32]),
        target: restored::Target::Device(guest),
    };
    let found = Record {
        owed: vec![owed],
        ..Record::of(
            kr_protocol::scalars::Digest256::from_bytes([7; 32]),
            kr_protocol::scalars::TimestampMs::new(1_000),
        )
    };
    restored::write(&file, &found).expect("a record of a restore");
    let controller = updated.host.store.stable(Program::Controller);
    updated.host.start_daemon(&controller).await;
    let host = &updated.host;
    let refusal = door
        .is_served_again()
        .await
        .expect_err("a daemon that reads the record refuses the device for the wait");
    assert!(
        refusal
            .to_string()
            .contains("restored from an earlier state"),
        "refused for the restored policy: {refusal}"
    );
    // The record named another policy, so the start rewrote it to name the one the host holds and
    // kept the moment the restore was found.
    let Found::Record(held) = restored::read(&file) else {
        panic!("the record stands");
    };
    assert_ne!(held.subject, found.subject);
    assert_eq!(held.found_at_ms, found.found_at_ms);
    assert_eq!(held.owed, vec![owed], "and kept the list");
    let written = std::fs::read(&file).expect("the record reads");

    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "a record of a restore does not refuse a rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    assert_eq!(
        std::fs::read(&file).expect("the record is still there"),
        written,
        "the release before leaves the record alone"
    );
    let refusal = door
        .is_served_again()
        .await
        .expect_err("the release before reads the record too and refuses the device for the wait");
    assert!(
        refusal
            .to_string()
            .contains("restored from an earlier state"),
        "refused for the restored policy by the release before: {refusal}"
    );

    let archive = host.scratch("archives").join("two-again.tar.gz");
    updated.two.archive(&archive);
    let (output, said) = host.kr_json(&[
        "host",
        "update",
        "--archive",
        &archive.display().to_string(),
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "the update again goes ahead: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.two.name()),
        "the daemon is this build's again"
    );
    assert_eq!(
        std::fs::read(&file).expect("the record is still there"),
        written,
        "the update again finds the record as it was left, naming the policy the host holds, with \
         the moment the restore was found"
    );
    let refusal = door
        .is_served_again()
        .await
        .expect_err("the host waits again and refuses the device");
    assert!(
        refusal
            .to_string()
            .contains("restored from an earlier state"),
        "refused for the restored policy again: {refusal}"
    );

    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .expect("reaches the daemon");
    let refused = pairing::mutate_as::<_, HostPolicyConfirmResult>(
        host.tree.environment_id(),
        &mut client,
        kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
        Method::HostPolicyConfirm,
        &HostPolicyConfirmParams {},
    )
    .await
    .expect_err("the guest the list owes is live, so the wait is not ended");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::PermissionDenied
    );
    assert!(
        refused.message.contains(&guest.to_string()),
        "the refusal names it: {refused:?}"
    );
    let _: kr_protocol::sharing::RevocationResult = pairing::mutate_as(
        host.tree.environment_id(),
        &mut client,
        kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
        Method::DeviceRevoke,
        &kr_protocol::sharing::DeviceRevokeParams { device_id: guest },
    )
    .await
    .expect("the person at this machine revokes the guest");
    let confirmed: HostPolicyConfirmResult = pairing::mutate_as(
        host.tree.environment_id(),
        &mut client,
        kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
        Method::HostPolicyConfirm,
        &HostPolicyConfirmParams {},
    )
    .await
    .expect("the person at this machine confirms");
    assert!(confirmed.lifted, "the update again found a wait to end");
    assert_eq!(restored::read(&file), Found::Missing, "and it ended it");
    door.is_served_again()
        .await
        .expect("the confirmation lifts the refusal and the device is served");
    updated.the_worker_is_as_it_was().await;
    host.close(&updated.kr_before(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// Runs installed Git directly, to build a repository for the host to adopt.
fn git_fixture(directory: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(["-c", "user.name=KalaReach Fixture"])
        .args(["-c", "user.email=fixture@example.invalid"])
        .args(["-c", "commit.gpgSign=false"])
        .args(arguments)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("LC_ALL", "C")
        .output()
        .expect("installed Git runs");
    assert!(
        output.status.success(),
        "the fixture could not be built: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// What a run of the reporting suite is: a workflow of one `run_tests` node against `version`.
fn a_definition_that_runs_the_reporting_suite(
    grant: kr_protocol::ids::GrantId,
    environment_id: kr_protocol::ids::EnvironmentId,
    version: kr_protocol::changeset::VersionRef,
) -> kr_protocol::automation::WorkflowDefinition {
    use kr_protocol::automation::{
        RunTestsParams, WorkflowActionKind, WorkflowDeadlines, WorkflowDefinition, WorkflowNode,
        WorkflowResourceScope, WorkflowTrigger,
    };
    use kr_protocol::ids::WorkflowId;
    use kr_protocol::scalars::{U64, Uuid};

    WorkflowDefinition {
        workflow_id: WorkflowId::new(Uuid::from_bytes([0x42; 16])),
        revision: U64::new(1),
        name: "a suite that writes a report".to_owned(),
        description: Nullable::null(),
        trigger: WorkflowTrigger {
            event_type: "manual".to_owned(),
        },
        resource_scope: WorkflowResourceScope::default(),
        nodes: vec![WorkflowNode {
            node_id: "tests".to_owned(),
            action_kind: WorkflowActionKind::RunTests,
            action_params: serde_json::to_string(&RunTestsParams {
                suite: "reports".to_owned(),
                version,
            })
            .expect("the node's typed parameters"),
            declared_environment: Nullable::some(environment_id),
        }],
        edges: Vec::new(),
        deadlines: WorkflowDeadlines::default(),
        grant_reference: grant,
        enabled: false,
        explicit_recurrence: false,
    }
}

/// One read, made over the daemon's own socket as the person at the host, and what the daemon
/// answered.
async fn a_host_read<P: serde::Serialize + ?Sized, T: kr_protocol::wire::WireMessage>(
    endpoint: &kr_ipc::paths::Endpoint,
    method: Method,
    params: &P,
) -> Result<T, kr_protocol::error::ProtocolError> {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .expect("reaches the daemon");
    client
        .request(method, params)
        .await
        .expect("the call reaches the daemon")
        .map(|answer| answer.to_typed().expect("an answer of the declared shape"))
}

/// KR-REQ-25.06, KR-REQ-26.10, KR-REQ-26.08: what this release reads out of a suite's reports lives
/// in a store of its own, which the release before keeps too, so a rollback loses nothing it
/// protected and an update brings the reports back.
///
/// The release before runs the suite (a result and a report row), this release runs it again (a
/// second result and a second row, bound to its own run), the release before reads both results,
/// records a run of its own with a row and serves the rows of all three runs, and this release then
/// serves the rows of all three runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_report_store_the_release_before_keeps_too_is_kept_across_a_rollback_and_an_update() {
    use kr_protocol::automation::{
        WorkflowEnableParams, WorkflowInstallParams, WorkflowRunParams, WorkflowRunResult,
    };
    use kr_protocol::changeset::{ChangesetReadParams, ChangesetReadResult, VersionRef};
    use kr_protocol::ids::{ChangeSetId, ChangeSetVersion};
    use kr_protocol::scalars::Uuid;
    use kr_protocol::test_report::{ReportReading, TestReportsParams, TestReportsResult};

    let prepared = Updated::prepare(Setup {
        network: true,
        suite: true,
        ..Setup::default()
    })
    .await;
    let endpoint = prepared
        .host
        .tree
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let environment_id = prepared.host.tree.environment_id();
    let owner = door::Door::pair_the_first_owner(&endpoint, environment_id).await;

    // A repository with one edit in it, adopted, its own tree selected, and one version of that.
    let source = prepared.host.scratch("work").join("source");
    std::fs::create_dir_all(&source).expect("a directory for the repository");
    git_fixture(&source, &["init", "--initial-branch=main"]);
    std::fs::write(source.join("README.md"), "a repository\n").expect("a tracked file");
    git_fixture(&source, &["add", "-A"]);
    git_fixture(&source, &["commit", "-m", "the first commit"]);
    std::fs::write(source.join("README.md"), "changed after the commit\n").expect("a dirty file");
    let said = |(output, said): (Output, Value)| {
        assert!(
            output.status.success(),
            "{said} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        said
    };
    let adopted =
        said(
            prepared
                .host
                .kr_json(&["project", "adopt", &source.display().to_string(), "--json"]),
        );
    let project = adopted["project"]["project_repository_id"]
        .as_str()
        .expect("the project's identifier")
        .to_owned();
    let created = said(prepared.host.kr_json(&[
        "workspace",
        "create",
        &project,
        "--kind",
        "shared",
        "--json",
    ]));
    let workspace = created["workspace"]["workspace_id"]
        .as_str()
        .expect("the workspace's identifier")
        .to_owned();
    let captured = said(prepared.host.kr_json(&[
        "changeset",
        "capture",
        &workspace,
        "--label",
        "the work",
        "--include",
        "all",
        "--json",
    ]));
    let change_set = captured["version"]["change_set_id"]
        .as_str()
        .expect("the change set's identifier")
        .to_owned();
    let version = VersionRef {
        change_set_id: ChangeSetId::new(change_set.parse::<Uuid>().expect("an identifier")),
        version: ChangeSetVersion::new(1),
    };

    let document =
        a_definition_that_runs_the_reporting_suite(owner.grant_id, environment_id, version);
    a_workflow_mutation(
        &endpoint,
        environment_id,
        Method::WorkflowInstall,
        &WorkflowInstallParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
            definition: document.clone(),
            grant_reference: document.grant_reference,
        },
    )
    .await
    .expect("the release before installs the definition");
    a_workflow_mutation(
        &endpoint,
        environment_id,
        Method::WorkflowEnable,
        &WorkflowEnableParams {
            workflow_id: document.workflow_id,
            revision: document.revision,
        },
    )
    .await
    .expect("the release before enables it");
    let run = |event: &'static str| {
        let (endpoint, document) = (endpoint.clone(), document.clone());
        async move {
            let run: WorkflowRunResult = a_workflow_mutation(
                &endpoint,
                environment_id,
                Method::WorkflowRun,
                &WorkflowRunParams {
                    workflow_id: document.workflow_id,
                    revision: document.revision,
                    event_id: event.to_owned(),
                    event_type: "manual".to_owned(),
                    event_payload: Nullable::null(),
                },
            )
            .await
            .unwrap_or_else(|refusal| panic!("the run is admitted ({event}): {refusal:?}"))
            .to_typed()
            .expect("a run result");
            assert_eq!(
                run.status,
                kr_protocol::automation::WorkflowRunStatus::Completed,
                "the suite ends with status 0 against the version ({event}): {run:?}"
            );
        }
    };
    let read = || {
        let endpoint = endpoint.clone();
        async move {
            a_host_read::<_, ChangesetReadResult>(
                &endpoint,
                Method::ChangesetRead,
                &ChangesetReadParams {
                    change_set_id: version.change_set_id,
                    version: Nullable::some(version.version),
                },
            )
            .await
            .expect("changeset.read answers")
        }
    };
    let reports = || {
        let endpoint = endpoint.clone();
        async move {
            a_host_read::<_, TestReportsResult>(
                &endpoint,
                Method::ChangesetTestReports,
                &TestReportsParams {
                    change_set_id: version.change_set_id,
                    version: Nullable::some(version.version),
                    materialisation_id: Nullable::null(),
                },
            )
            .await
        }
    };

    // Whether the answer holds the report of each run the store holds a result for.
    let reported_for_each = |answered: &TestReportsResult, held: &ChangesetReadResult| {
        answered.reports.len() == held.results.len()
            && held.results.iter().all(|result| {
                answered
                    .reports
                    .iter()
                    .any(|report| report.materialisation_id == result.materialisation_id)
            })
    };

    // The release before: a result, and a report row bound to that run.
    let environment = prepared.host.tree.environment();
    let reports_store = environment
        .state_dir()
        .join(kr_controller::test_reports::TEST_REPORTS_RECORD);
    let reports_held = || {
        rusqlite::Connection::open_with_flags(
            &reports_store,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("the store of reports opens beside the daemon")
        .query_row("SELECT count(*) FROM test_reports", [], |row| {
            row.get::<_, i64>(0)
        })
        .expect("the rows are counted")
    };
    run("evt-before-the-update").await;
    let before_the_update = read().await;
    assert_eq!(before_the_update.results.len(), 1);
    let first = before_the_update.results[0].materialisation_id;
    assert_eq!(
        reports_held(),
        1,
        "one row, of the run the release before made"
    );
    let answered = reports().await.expect("the release before reads reports");
    assert!(
        answered
            .reports
            .iter()
            .any(|report| report.materialisation_id == first),
        "{answered:?}"
    );

    // This release: a copy of the change-set store as it stands with the first run in it, then a
    // result and the report beside it, bound to that run.
    let mut updated = prepared.update().await;
    let environment = updated.host.tree.environment();
    let changesets_store = kr_changeset::service::ChangeSetService::root_of(&environment)
        .join(kr_changeset::store::STORE_FILE_NAME);
    let copy_before_the_second_run = updated
        .host
        .scratch("stores")
        .join("changesets-before.sqlite");
    rusqlite::Connection::open_with_flags(
        &changesets_store,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("the change-set store opens beside the daemon")
    .execute(
        "VACUUM INTO ?1",
        [copy_before_the_second_run.to_str().expect("a path")],
    )
    .expect("a consistent copy of the store");
    run("evt-after-the-update").await;
    let after_the_update = read().await;
    assert_eq!(after_the_update.results.len(), 2);
    let second = after_the_update.results[1].materialisation_id;
    assert_eq!(
        reports_held(),
        2,
        "a row for each run, the second made by this release"
    );
    let answered = reports().await.expect("this release reads reports");
    let Some(report) = answered
        .reports
        .iter()
        .find(|report| report.materialisation_id == second)
    else {
        panic!("the report of the run this release made: {answered:?}");
    };
    assert!(
        matches!(&report.reading, ReportReading::Parsed { totals, .. }
            if totals.tests.get() == 2 && totals.failed.get() == 1),
        "{report:?}"
    );
    // The `kr` of this release prints the case that failed, by name, because it was asked for the
    // report, and not the case that passed plainly.
    let printed = updated.host.run(
        &updated.kr_now(),
        &["changeset", "test-reports", &change_set],
    );
    assert!(
        printed.status.success(),
        "{}",
        String::from_utf8_lossy(&printed.stderr)
    );
    let printed = String::from_utf8_lossy(&printed.stdout);
    assert!(
        printed
            .lines()
            .any(|line| line.trim_end().ends_with("fails")),
        "{printed}"
    );
    assert!(!printed.contains("passes"), "{printed}");

    // Back to the release before: it reads the result this release wrote, reads the rows of the
    // store of reports, and records a run of its own with a row beside them.
    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = updated.host.kr_json(&["host", "rollback", "--json"]);
    assert!(
        output.status.success(),
        "the rollback goes ahead: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        updated.host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon is the release before's again"
    );
    assert_eq!(
        read().await,
        after_the_update,
        "the result this release wrote, and the evidence beside it, read as they were"
    );
    run("evt-after-the-rollback").await;
    let after_the_rollback = read().await;
    assert_eq!(after_the_rollback.results.len(), 3);
    assert_eq!(
        reports_held(),
        3,
        "the release before wrote the row of its own run beside the two it found"
    );
    let answered = reports()
        .await
        .expect("the release before reads the rows this release kept");
    assert!(
        reported_for_each(&answered, &after_the_rollback),
        "the release before serves the report of each of the three runs: {answered:?}"
    );

    // Forward again: the store serves the report of the run this release made, and the rows of
    // the runs of the release before are kept.
    let archive = updated.host.scratch("archives").join("two-again.tar.gz");
    updated.two.archive(&archive);
    let (output, said) = updated.host.kr_json(&[
        "host",
        "update",
        "--archive",
        &archive.display().to_string(),
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "the update again goes on: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        updated.host.daemon_build().await,
        format!("kr-controller/{}", updated.two.name()),
        "the daemon is of the new release again"
    );
    let again = reports().await.expect("this release reads reports again");
    assert!(
        again
            .reports
            .iter()
            .any(|report| report.materialisation_id == second),
        "the report of the run this release made is served again: {again:?}"
    );
    assert_eq!(
        reports_held(),
        3,
        "the store of reports is as the rollback left it"
    );
    let three = read().await;
    assert_eq!(
        three.results.len(),
        3,
        "the run of the release before reads"
    );
    assert_eq!(three.results[1], after_the_update.results[1]);
    assert!(
        reported_for_each(&again, &three),
        "this release serves the report of each of the three runs: {again:?}"
    );

    // The change-set store is put back as it was before the second run, with the daemon stopped and
    // the store of reports kept: two of its rows now name a run the store holds no result for.
    // They are not served, and the daemon lets them go when it opens; the row of the first run,
    // which the store still holds, stays.
    assert!(
        updated.host.stop_the_daemon().await,
        "no daemon serves the host"
    );
    std::fs::copy(&copy_before_the_second_run, &changesets_store)
        .expect("the older copy takes the store's place");
    for beside in ["changesets.sqlite-wal", "changesets.sqlite-shm"] {
        let _ = std::fs::remove_file(changesets_store.with_file_name(beside));
    }
    assert_eq!(reports_held(), 3, "the store of reports is kept");
    let controller = updated.host.store.stable(Program::Controller);
    updated.host.start_daemon(&controller).await;
    assert_eq!(
        read().await.results.len(),
        1,
        "the store is the older copy: the two runs made after it was taken are gone"
    );
    let restored = reports().await.expect("this release reads reports");
    assert!(
        !restored.reports.is_empty()
            && restored
                .reports
                .iter()
                .all(|report| report.materialisation_id == first),
        "only the report of the run the store holds is served: {restored:?}"
    );
    assert_eq!(
        reports_held(),
        1,
        "the reports of runs no one holds are let go"
    );
    drop(owner);
}

/// KR-REQ-12.06, KR-REQ-26.10, KR-REQ-26.08: a rollback to the release before ends no draft and keeps
/// the binding revision of a draft written for an application, so that the update again meets a draft
/// whose revision is still on record. The journal is at the version the release before reads, the
/// draft and the row that holds its revision are still there, and a draft that a release from
/// before the store of binding revisions wrote for an application is given no revision, so it is
/// never sent.
///
/// The suite has no bound application, so the draft is made through the transfer store of this
/// release with the daemon stopped, by the store call the daemon's create makes (the case does not go
/// through the daemon's admission or its guard); the case asserts what the journal and the store
/// beside it hold and what the store answers for a prompt, and no answer of a daemon about a prompt.
/// The release before's daemon then starts on the journal and is stopped, and the case changes a
/// draft by SQL in the columns a `draft.update` changes: its text, its revision and its time, and
/// nothing else. The record that
/// release makes for a prompt that names the draft, a row of `draft_prompts` and nothing more, is a
/// fixture the case writes into the journal while that daemon is stopped; the daemon is not asked
/// for a prompt. After the update again the record still names its session, and a prompt under
/// another binding revision is refused and removes nothing.
///
/// The release before keeps its own programs and has its manifest changed to read as one built
/// before the binding revision had a store of its own: the manifest, which is all the update check
/// reads, lists no such store and reads the transfers journal at version 5, no higher. That is what
/// makes a rollback to it state the limit of a draft's prompt record (`draft_limit`). The release
/// this suite runs as the release before lists that store, and a rollback to it states no limit, as
/// the case after this one shows.
///
/// The registry is not what the case asks about: a rollback to the release before is refused for the
/// registry at the version this release writes, so the case puts it back to the version the release
/// before writes.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_keeps_a_draft_written_for_an_application_and_its_binding_revision_for_the_update_again()
 {
    use kr_protocol::ids::{
        ActorId, AgentBindingRevision, ApplicationInstanceId, DraftId, DraftRevision, SessionId,
    };
    use kr_protocol::scalars::{TimestampMs, Uuid};
    use kr_protocol::transfer::DraftState;

    let mut updated = Updated::start(Setup {
        without_the_store_of_binding_revisions: true,
        ..Setup::default()
    })
    .await;
    let host = &updated.host;
    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
    assert!(
        host.stop_the_daemon().await,
        "the daemon of this release is stopped through its own door"
    );

    let journal = kr_transfer::staging::StagingArea::store_path(&host.tree.environment());
    let environment = host.tree.environment_id();
    let application = ApplicationInstanceId::new(Uuid::from_bytes([0x0A; 16]));
    let written = DraftId::new(Uuid::from_bytes([0x0B; 16]));
    let before = DraftId::new(Uuid::from_bytes([0x0C; 16]));
    {
        let mut store = kr_transfer::store::Store::open(&journal, environment)
            .expect("this release's store opens the journal");
        store
            .insert_draft(
                &kr_transfer::store::DraftRow {
                    draft_id: written,
                    environment_id: environment,
                    actor_id: ActorId::new("local:501").expect("a valid principal"),
                    device_id: None,
                    session_id: None,
                    application_instance_id: Some(application),
                    agent_binding_revision: Some(kr_protocol::ids::AgentBindingRevision::new(7)),
                    revision: DraftRevision::new(1),
                    state: DraftState::Open,
                    text: "written under revision 7".to_owned(),
                    created_at_ms: TimestampMs::new(1000),
                    updated_at_ms: TimestampMs::new(1000),
                },
                None,
                None,
            )
            .expect("a draft that names an application is written with its revision");
    }
    // A draft as a release from before the store of binding revisions wrote it, for the same
    // application: the journal's own columns and no revision anywhere.
    rusqlite::Connection::open(&journal)
        .expect("opens the journal")
        .execute(
            "INSERT INTO drafts (draft_id, environment_id, actor_id, application_instance_id,
                                 revision, state, text, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, 'local:501', ?3, 1, 'open', 'written before the store of binding revisions', 1000, 1000)",
            rusqlite::params![
                before.get().as_bytes().to_vec(),
                environment.get().as_bytes().to_vec(),
                application.get().as_bytes().to_vec(),
            ],
        )
        .expect("writes the draft as a release from before the store of revisions wrote it");

    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(said["draft_limit"], true, "{said}");
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.one.name().clone()),
        "the host is on the release before"
    );
    let read = |query: &str| -> String {
        rusqlite::Connection::open(&journal)
            .expect("opens")
            .query_row(query, [], |row| row.get::<_, String>(0))
            .expect("reads")
    };
    assert_eq!(
        read("SELECT CAST(version AS TEXT) FROM schema_version"),
        "5",
        "the journal is at the version the release before reads"
    );
    assert_eq!(
        read("SELECT COUNT(*) || ' ' || MAX(text) FROM drafts WHERE state = 'open'"),
        "2 written under revision 7",
        "the rollback ended no draft"
    );
    let side = journal.with_file_name("draft-revisions.sqlite3");
    assert_eq!(
        rusqlite::Connection::open(&side)
            .expect("opens the store of binding revisions")
            .query_row(
                "SELECT agent_binding_revision FROM draft_revisions",
                [],
                |row| row.get::<_, i64>(0)
            )
            .expect("the draft's revision is still on record"),
        7
    );

    // The release before's daemon starts on the journal and is stopped; the case then changes a
    // draft in the columns a `draft.update` changes: text, revision and time.
    let controller = updated.host.store.stable(Program::Controller);
    updated.host.start_daemon(&controller).await;
    let host = &updated.host;
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the release before's daemon starts on the journal"
    );
    assert!(host.stop_the_daemon().await);
    rusqlite::Connection::open(&journal)
        .expect("opens the journal")
        .execute(
            "UPDATE drafts SET text = 'rewritten by the case', revision = revision + 1,
                               updated_at_ms = 2000
              WHERE draft_id = ?1",
            rusqlite::params![written.get().as_bytes().to_vec()],
        )
        .expect("changes the draft's text, revision and time");
    // FIXTURE, not a write of the release before's daemon: the record that release makes for a
    // prompt that names the draft, which is a row of `draft_prompts` and nothing more, written while
    // its daemon is stopped.
    let session = SessionId::new(Uuid::from_bytes([0x0D; 16]));
    rusqlite::Connection::open(&journal)
        .expect("opens the journal")
        .execute(
            "INSERT INTO draft_prompts (draft_id, session_id, sent_at_ms) VALUES (?1, ?2, 3000)",
            rusqlite::params![
                written.get().as_bytes().to_vec(),
                session.get().as_bytes().to_vec()
            ],
        )
        .expect("writes the record of a prompt as the release before makes it");
    // The session the journal records for the draft's prompt, or none when the record is gone: the
    // read ends in `optional`, so a lost record fails the assertion that reads it and not a set-up.
    let recorded = || -> Option<Vec<u8>> {
        use rusqlite::OptionalExtension as _;
        rusqlite::Connection::open(&journal)
            .expect("opens the journal")
            .query_row(
                "SELECT session_id FROM draft_prompts WHERE draft_id = ?1",
                rusqlite::params![written.get().as_bytes().to_vec()],
                |row| row.get(0),
            )
            .optional()
            .expect("reads the journal")
    };

    // Update again with the release before's `kr`.
    let archive = host.scratch("archives").join("two-again.tar.gz");
    updated.two.archive(&archive);
    let (output, said) = host.kr_json(&[
        "host",
        "update",
        "--archive",
        &archive.display().to_string(),
        "--json",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "the release before's kr host update goes on: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut store = kr_transfer::store::Store::open(&journal, environment)
        .expect("this release's store opens the journal again");
    let kept = store
        .draft(written)
        .expect("reads the draft")
        .expect("the draft is there");
    assert_eq!(kept.text, "rewritten by the case");
    assert_eq!(
        kept.agent_binding_revision.map(|revision| revision.get()),
        Some(7),
        "the revision it was written under is still on record after the case rewrote it"
    );
    assert_eq!(
        store
            .draft(before)
            .expect("reads the draft")
            .expect("the draft is there")
            .agent_binding_revision,
        None,
        "a draft written before the store of binding revisions has no revision, and is never sent"
    );

    // The record the release before made for a prompt is still there and still names its session.
    assert_eq!(
        recorded(),
        Some(session.get().as_bytes().to_vec()),
        "the record of the prompt still names its session after the update"
    );
    // The store call a daemon's prompt makes: the draft's own revision is accepted again for the same
    // session, and a prompt under another revision is refused, in the words of the revision, with the
    // record left where it was.
    let again = store.record_prompt(
        written,
        kept.revision,
        session,
        application,
        AgentBindingRevision::new(7),
        TimestampMs::new(4000),
    );
    assert!(
        again.is_ok(),
        "a prompt under the draft's own revision is accepted: {again:?}"
    );
    let refused = store
        .record_prompt(
            written,
            kept.revision,
            session,
            application,
            AgentBindingRevision::new(8),
            TimestampMs::new(4000),
        )
        .expect_err("a prompt under another binding revision is refused");
    assert!(
        matches!(&refused, kr_transfer::TransferError::DraftConflict { detail }
        if detail.contains(
            "written under binding revision 7 of this application and the prompt names 8"
        )),
        "{refused:?}"
    );
    assert_eq!(
        recorded(),
        Some(session.get().as_bytes().to_vec()),
        "a refused prompt removes no record"
    );
}

/// KR-REQ-26.10: a rollback to the release before, which lists the store of binding revisions and
/// reads the transfers journal through the version that keeps the revision in the journal, states no
/// limit of a draft's prompt record.
///
/// The registry is not what the case asks about: a rollback to the release before is refused for the
/// registry at the version this release writes, so the case puts it back to the version the release
/// before writes.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_to_a_release_that_lists_the_store_of_binding_revisions_states_no_draft_limit() {
    let updated = Updated::new().await;
    let host = &updated.host;
    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
    assert!(
        host.stop_the_daemon().await,
        "the daemon of this release is stopped through its own door"
    );

    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(said["draft_limit"], false, "{said}");
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.one.name().clone()),
        "the host is on the release before"
    );
}

/* -------------------------------------------------------------------------- */
/* A backup generation whose ciphertext only a storage service holds           */
/* -------------------------------------------------------------------------- */

/// The archive of the generation these cases seed.
fn the_seeded_archive() -> kr_protocol::ids::ArchiveId {
    kr_protocol::ids::ArchiveId::new(Uuid::from_bytes([0x11; 16]))
}

/// The keys the daemon of `host` signs and sends its generations with: its backup writer and the
/// stored-envelope key of its device keys. Each is made here the way the daemon makes it when it
/// has not yet, and the daemon loads the same one afterwards.
fn the_daemons_backup_keys(
    host: &Host,
) -> (
    kr_crypto::keys::AuthorisationKeyPair,
    kr_crypto::keys::StoredEnvelopeKeyPair,
) {
    use kr_crypto::keys::DeviceKeys;
    use kr_crypto::store::{
        load_device_keys, load_or_create_backup_writer, open_store_in, store_device_keys,
    };

    let store = open_store_in(&host.tree.environment().secrets_dir()).expect("the secret store");
    let scope = kr_controller::service::net::device_key_scope(host.tree.environment_id());
    let writer = load_or_create_backup_writer(store.store.as_ref(), &scope)
        .expect("the daemon's writer key");
    let keys = load_device_keys(store.store.as_ref(), &scope)
        .expect("the device keys read")
        .unwrap_or_else(|| {
            let keys = DeviceKeys::generate().expect("device keys");
            store_device_keys(store.store.as_ref(), &scope, &keys)
                .expect("the device keys are kept");
            keys
        });
    (writer, keys.stored_envelope)
}

/// Makes the backup store beside the daemon's state hold the owner's setup for the account `mark`
/// names at the service at `origin`, and one generation of that setup's archive whose production
/// was cancelled after the storage service acknowledged its ciphertext and before a descriptor was
/// published. Returns the identifier of every object of that generation. The daemon of the host is
/// stopped while this runs.
fn seed_a_generation_cancelled_with_ciphertext_at_the_service(
    host: &Host,
    origin: &str,
    mark: kr_client::services::AccountMark,
) -> Vec<String> {
    use kr_controller::backup::BackupService;
    use kr_controller::backup::store::SetupRecord;
    use kr_crypto::backup::{
        ArchivePlan, ArchiveRecipients, CollectionKind, KeyRotation, ObjectSource, seal_archive,
        stage_object,
    };
    use kr_crypto::keys::StoredEnvelopeKeyPair;
    use kr_protocol::ids::{BackupGeneration, BackupObjectId, DeviceId};
    use kr_protocol::scalars::TimestampMs;
    use kr_protocol::service::GatewayOrigin;

    let environment = host.tree.environment();
    let state = environment.state_dir();
    let (writer, sender) = the_daemons_backup_keys(host);
    let device = StoredEnvelopeKeyPair::generate().expect("a device key");
    let objects = [stage_object(
        &ObjectSource {
            object_id: BackupObjectId::new(Uuid::from_bytes([0x21; 16])),
            filename: "member.cbor",
            plaintext: b"one",
        },
        KeyRotation::INITIAL,
    )
    .expect("a staged object")];
    let mut recipients = ArchiveRecipients::new(CollectionKind::Owned);
    assert!(recipients.add(*device.public()));
    let sealed = seal_archive(
        &writer,
        &sender,
        &recipients,
        &ArchivePlan {
            archive_id: the_seeded_archive(),
            backup_generation: BackupGeneration::new(1),
            owner_device_id: DeviceId::new(Uuid::from_bytes([0x33; 16])),
            manifest_object_id: BackupObjectId::new(Uuid::from_bytes([0xe1; 16])),
            created_at_ms: TimestampMs::new(1_700_000_000_000),
        },
        &objects,
    )
    .expect("a sealed archive");
    let service = BackupService::open(state).expect("the backup store opens");
    service
        .reconcile(TimestampMs::new(4_000))
        .expect("the startup reconciliation");
    // The setup first, so that the generation admitted below is counted in it and the daemon's own
    // next generation is numbered after it.
    service
        .commit_setup(
            &SetupRecord {
                archive_id: the_seeded_archive(),
                origin: GatewayOrigin::new(origin)
                    .expect("the service's origin")
                    .as_str()
                    .to_owned(),
                account_mark: mark.to_bytes(),
                recovery_public_key: *device.public(),
                kit_fingerprint: kr_client::recovery::kit_fingerprint(device.public()),
                writer_key_id: writer.key_id(),
                producer_key_id: sender.key_id(),
                enabled_at_ms: TimestampMs::new(1_000),
            },
            false,
            TimestampMs::new(1_000),
            &|write| write(),
        )
        .expect("the setup is written");
    service
        .enrol_writer(writer.key_id(), the_seeded_archive(), TimestampMs::new(1))
        .expect("the writer is enrolled");
    service
        .admit(&sealed, &objects, writer.key_id(), TimestampMs::new(5_000))
        .expect("the generation is admitted");
    let held = service
        .objects(the_seeded_archive(), BackupGeneration::new(1))
        .expect("a read")
        .iter()
        .map(|object| object.object_id.to_string())
        .collect();
    drop(service);
    rusqlite::Connection::open(state.join("backup.sqlite"))
        .expect("the backup store")
        .execute_batch(
            "UPDATE outbox SET status = 'terminal', outcome = 'cancelled', settled_at_ms = 5200;
             UPDATE generations SET production = 'cancelled', remote = 'objects';",
        )
        .expect("the production was cancelled with its ciphertext at the service");
    held
}

/// Writes the configuration document that selects the storage service at `origin`, and keeps a
/// sign-in for it in the host's own secrets directory, as a finished browser sign-in leaves one.
/// Returns the mark of the account that sign-in is for.
async fn select_the_storage_service_at(
    host: &Host,
    origin: &str,
) -> kr_client::services::AccountMark {
    use kr_client::services::account::{AccountToken, IssuedGrant, RefreshToken};
    use kr_controller::account::{HostAccount, Service};
    use kr_controller::config::Outbound;
    use kr_protocol::service::GatewayOrigin;

    let environment = host.tree.environment();
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.revision = 1;
    document.storage.origin = Nullable::some(origin.to_owned());
    let path = kr_worker::config::document_path(&environment);
    std::fs::create_dir_all(path.parent().expect("the document has a directory"))
        .expect("the state directory");
    kr_ipc::paths::write_owner_only_file(
        &path,
        kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
    )
    .expect("the configuration document");

    let store =
        kr_crypto::store::open_store_in(&environment.secrets_dir()).expect("the secret store");
    let account = HostAccount::new(
        Arc::from(store.store),
        host.tree.environment_id(),
        environment.runtime_root(),
        Ok(Service::at_origin(
            &GatewayOrigin::new(origin).expect("the service's origin"),
            Vec::new(),
            Outbound::Closed("this suite only keeps the grant it seeds".to_owned()),
        )),
        None,
    );
    account
        .keep_for_test(IssuedGrant {
            client: kr_client::services::account::Client::Desktop,
            access_token: AccountToken::new(kr_service_stand_in::TOKEN).expect("a token"),
            expires_in_seconds: 3600,
            refresh_token: RefreshToken::new("a-refresh-token").expect("a token"),
            scopes: ["openid", "voice", "backup.write"]
                .iter()
                .map(|scope| (*scope).to_owned())
                .collect(),
            subject: "account-1".to_owned(),
        })
        .await;
    account
        .mark_at(
            GatewayOrigin::new(origin)
                .expect("the service's origin")
                .as_str(),
        )
        .expect("the sign-in names an account")
}

/// The rows of one table of the backup store beside the daemon's state.
fn backup_store_rows(host: &Host, table: &str) -> i64 {
    rusqlite::Connection::open_with_flags(
        host.tree.environment().state_dir().join("backup.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("opens the backup store")
    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
        row.get(0)
    })
    .expect("counts the rows")
}

/// The version the backup store beside the daemon's state records.
fn backup_store_version_of(host: &Host) -> i64 {
    rusqlite::Connection::open_with_flags(
        host.tree.environment().state_dir().join("backup.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("opens the backup store")
    .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
    .expect("reads the backup store's version")
}

/// What a daemon of this release answered when a person asked it to delete a generation that was
/// cancelled with its ciphertext at a storage service.
struct Asked {
    updated: Updated,
    served: kr_service_stand_in::Served,
    /// The identifier of every object the generation held.
    objects: Vec<String>,
    /// Whether privacy mode listed the generation as one the person can have deleted.
    deletable: bool,
    /// The kind privacy mode listed the generation under.
    kind: String,
    /// The daemon's answer to the request to delete it.
    answer: Result<
        kr_protocol::privacy::PrivacyRetainedDeleteResult,
        kr_protocol::error::ProtocolError,
    >,
}

/// A host on the release before, updated to this release, whose store holds a generation that was
/// cancelled with its ciphertext at a storage service (a stand-in the case serves), and whose
/// daemon of this release a person has asked to delete that generation. The cases say what they
/// make of the answer.
async fn an_updated_host_that_asked_to_delete_a_cancelled_generation() -> Asked {
    use kr_protocol::privacy::{
        PrivacyReport, PrivacyRetainedDeleteParams, PrivacyRetainedDeleteResult,
        PrivacyStatusParams,
    };

    let mut updated = Updated::new().await;
    let served = kr_service_stand_in::serve().await;
    // Backup storage is on for the account, as it is for a host that has set backups up there:
    // a carrier whose service says it is off sends nothing.
    served.web().set_backup(true);
    assert!(
        updated.host.stop_the_daemon().await,
        "the daemon of this release stops while the store is written"
    );
    let mark = select_the_storage_service_at(&updated.host, served.origin()).await;
    let objects = seed_a_generation_cancelled_with_ciphertext_at_the_service(
        &updated.host,
        served.origin(),
        mark,
    );
    assert!(!objects.is_empty(), "the generation holds objects");
    for object in &objects {
        served.web().put_object(
            &the_seeded_archive().to_string(),
            object,
            kr_service_stand_in::ACCOUNT,
            b"ciphertext".to_vec(),
        );
    }
    let controller = updated.host.store.stable(Program::Controller);
    updated.host.start_daemon(&controller).await;

    let endpoint = updated
        .host
        .tree
        .environment()
        .controller_endpoint()
        .expect("an endpoint");
    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .expect("reaches the daemon");
    let report: PrivacyReport = client
        .request(Method::PrivacyStatus, &PrivacyStatusParams {})
        .await
        .expect("the call reaches the daemon")
        .expect("the daemon reports privacy mode")
        .to_typed()
        .expect("this release reads the report");
    let reference = format!("{} generation 1", the_seeded_archive());
    let copy = report
        .exported
        .iter()
        .find(|copy| copy.reference == reference)
        .unwrap_or_else(|| panic!("{reference} is listed: {:?}", report.exported));
    let (deletable, kind) = (copy.deletable, copy.kind.clone());
    let answer: Result<PrivacyRetainedDeleteResult, _> = client
        .mutate(
            Method::PrivacyRetainedDelete,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(updated.host.tree.environment_id()),
            &PrivacyRetainedDeleteParams { reference },
        )
        .await
        .expect("the call reaches the daemon")
        .map(|value| value.to_typed().expect("this release reads the result"));
    Asked {
        updated,
        served,
        objects,
        deletable,
        kind,
        answer,
    }
}

/// KR-REQ-24.29, KR-ACC-033: the daemon of this release asks the storage service to delete the
/// ciphertext of a generation whose production was cancelled after the service took it and before a
/// descriptor was published, which the release before could not ask. The service deletes every
/// object, the store records one deletion for each, and the store records the version this
/// release writes.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "runs once this build writes version 9"]
async fn the_daemon_of_this_release_deletes_a_cancelled_generation_a_service_holds_only_ciphertext_of()
 {
    let asked = an_updated_host_that_asked_to_delete_a_cancelled_generation().await;
    assert!(
        asked.deletable,
        "a generation cancelled with its ciphertext at the service is listed as deletable: {}",
        asked.kind
    );
    let Ok(result) = &asked.answer else {
        panic!("the daemon asks the deletion: {:?}", asked.answer);
    };
    assert!(
        result.deleted,
        "the service confirmed every object ({} status reads and {} deletions reached it): {result:?}",
        asked.served.web().requests_to("/api/storage/status"),
        asked.served.web().requests_to("/api/storage/object/delete"),
    );
    let Asked {
        updated,
        served,
        objects,
        ..
    } = &asked;
    let host = &updated.host;
    assert_eq!(
        served.web().requests_to("/api/storage/object/delete"),
        objects.len(),
        "the daemon asked the service to delete each object once"
    );
    for object in objects {
        assert_eq!(
            served
                .web()
                .stored(&the_seeded_archive().to_string(), object),
            None,
            "the service no longer holds {object}"
        );
    }
    assert_eq!(
        backup_store_rows(host, "releases"),
        i64::try_from(objects.len()).expect("a small count"),
        "the store recorded one deletion for each object"
    );
    assert_eq!(
        backup_store_version_of(host),
        kr_controller::backup::store::SCHEMA_VERSION,
        "the store records the version this release writes"
    );
    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
}

/// KR-REQ-24.29, KR-ACC-033: the release before starts over the backup store that the daemon of this
/// release wrote at version 9 and asked a deletion in, reads it as it finds it, and leaves the
/// deletion rows and the version as they were.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "runs once the release before this one reads the backup store at schema version 9"]
async fn the_release_before_starts_over_the_backup_store_this_release_wrote_at_version_9() {
    let asked = an_updated_host_that_asked_to_delete_a_cancelled_generation().await;
    let Asked {
        updated, objects, ..
    } = &asked;
    let host = &updated.host;
    let deletions = i64::try_from(objects.len()).expect("a small count");
    assert_eq!(backup_store_rows(host, "releases"), deletions);
    host.close(&updated.kr_now(), &updated.display);
    host.worker_ended(&updated.worker).await;
    assert!(
        host.stop_the_daemon().await,
        "the daemon of this release is stopped through its own door"
    );

    updated.puts_the_stores_back_for_the_release_before();
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "kr host rollback: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(updated.one.name().clone()),
        "the host is on the release before"
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", updated.one.name()),
        "the daemon of the release before started over the store"
    );
    assert_eq!(
        backup_store_version_of(host),
        kr_controller::backup::store::SCHEMA_VERSION,
        "the release before read the store as it found it: its version is not written back"
    );
    assert_eq!(
        backup_store_rows(host, "releases"),
        deletions,
        "and the deletion rows are as they were"
    );
}

/// Writes the configuration document of `host`'s daemon by hand, at the oldest version every release
/// reads, with `platform_proxy` set to the JSON text `member` in `network` when one is given.
fn write_a_document_by_hand(host: &Host, member: Option<&str>) {
    let network = member.map_or_else(String::new, |value| {
        format!(r#", "network": {{"platform_proxy": {value}}}"#)
    });
    let path = kr_worker::config::document_path(&host.tree.environment());
    std::fs::create_dir_all(path.parent().expect("the document has a directory"))
        .expect("the state directory");
    kr_ipc::paths::write_owner_only_file(
        &path,
        format!(r#"{{"version": 1, "revision": 1{network}}}"#).as_bytes(),
    )
    .expect("the configuration document");
}

/// Starts `program` as `host`'s daemon and waits for it to end, which a daemon that refuses to start
/// does; returns the daemon's log. A daemon that is still serving at the watchdog's deadline fails
/// the case, and its own handle ends it.
fn a_daemon_that_ends_without_serving(host: &Host, program: &Path) -> String {
    let arguments = host.daemon_arguments();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let log = host.tree.root().join("daemon-refused.log");
    let file = std::fs::File::create(&log).expect("the daemon's log");
    let mut command = host.command(program, &arguments);
    command.current_dir(host.tree.root());
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(file.try_clone().expect("duplicates the log"))
        .stderr(file)
        .spawn()
        .expect("the daemon starts");
    let begun = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("asks after the daemon") {
            assert!(!status.success(), "the daemon ended as a success");
            return std::fs::read_to_string(&log).unwrap_or_default();
        }
        if begun.elapsed() > LIVENESS_DEADLINE {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the daemon serves over a document it cannot read");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// KR-REQ-10.02, layer 1, a check of what the release before did: the release before reads a
/// document that holds `network.platform_proxy`, set to `null`, `false` or `true`, as one with a
/// member it does not know. Its daemon starts in the fail-closed state, which answers on the local
/// socket and starts no session; the same document without the member is the control, and a session
/// is made. It runs no code of this build's writer: the omission of an unset key is the case of the
/// document's own reader.
#[tokio::test(flavor = "multi_thread")]
async fn the_release_before_fails_closed_over_a_document_that_holds_the_platform_proxy_switch() {
    for member in [None, Some("null"), Some("false"), Some("true")] {
        let one = previous().assembled(1);
        let mut host = Host::bare();
        host.install(&one);
        write_a_document_by_hand(&host, member);
        let controller = host.store.stable(Program::Controller);
        host.start_daemon(&controller).await;
        let kr = host.program(one.name(), Program::Kr);
        let said = format!("a document with the member {member:?}");
        let machine = host.run(&kr, &["--json", "host", "machine"]);
        assert!(
            machine.status.success(),
            "{said}: the local socket answers: {}",
            String::from_utf8_lossy(&machine.stderr)
        );
        let cwd = host.tree.root().display().to_string();
        let created = host.run(
            &kr,
            &[
                "new",
                "--shell-mode",
                "native_compat",
                "--invisible",
                "--headless",
                "--cwd",
                &cwd,
                "--shell",
                &default_shell(),
                "--startup",
                "interactive",
                "--json",
            ],
        );
        assert_eq!(
            created.status.success(),
            member.is_none(),
            "{said}: a session is made only by a host that can use its document: {}{}",
            String::from_utf8_lossy(&created.stdout),
            String::from_utf8_lossy(&created.stderr)
        );
    }
}

/// KR-REQ-10.02, layer 2, a check of what the release before did, with a copy of the accepted
/// document that this case builds by hand at the document version every release reads: the release
/// before does not start over a registry whose accepted copy holds `network.platform_proxy`, `false`
/// or `true`, and serves nothing. The control is a hand-built copy with no member (what this build
/// writes for an unset key), over which it starts. The registry stays at the schema version the
/// release before wrote.
#[tokio::test(flavor = "multi_thread")]
async fn the_release_before_does_not_start_over_an_accepted_copy_that_holds_the_platform_proxy_switch()
 {
    let one = previous().assembled(1);
    let mut host = Host::bare();
    host.install(&one);
    write_a_document_by_hand(&host, None);
    let controller = host.store.stable(Program::Controller);
    host.start_daemon(&controller).await;
    assert!(
        host.stop_the_daemon().await,
        "the daemon of the release before ends"
    );
    let registry = host.tree.environment().registry_database();
    let schema = |path: &Path| -> i64 {
        rusqlite::Connection::open(path)
            .expect("the registry")
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .expect("the version")
    };
    let written_by_the_release_before = schema(&registry);
    for (member, starts) in [(Some("false"), false), (Some("true"), false), (None, true)] {
        let network = member.map_or_else(String::new, |value| {
            format!(r#", "network": {{"platform_proxy": {value}}}"#)
        });
        // A copy built by hand and not written by any release: the name of the case says so.
        let copy = format!(r#"{{"version": 1, "revision": 3{network}}}"#);
        rusqlite::Connection::open(&registry)
            .expect("the registry")
            .execute(
                "UPDATE environment SET accepted_revision = 3, accepted_document = ?1",
                [&copy],
            )
            .expect("the hand-built copy replaces the accepted one");
        if starts {
            host.start_daemon(&controller).await;
            assert!(host.stop_the_daemon().await, "the daemon ends");
        } else {
            a_daemon_that_ends_without_serving(&host, &controller);
        }
        assert_eq!(
            schema(&registry),
            written_by_the_release_before,
            "the member {member:?}: the registry is as the release before wrote it"
        );
    }
}
