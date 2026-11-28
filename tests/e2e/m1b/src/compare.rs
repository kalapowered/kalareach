//! The compare of a run's tree with its record, and the rows that say which changes are allowed.
//!
//! A restarted daemon reads the tree an agent has had the run of. Every entry below the host's two
//! roots is recorded when the agent starts ([`crate::tree::Record`]); at each kill the tree is
//! compared with that record, and before the attempt to start the daemon again with the record made
//! at the kill. A change is allowed only where a row covers the entry:
//!
//! - **The live daemon's own files** ([`Daemon`]): the daemon writes them while it serves or when it
//!   starts, so an agent's write to one of them between the record and a kill cannot be told from
//!   the daemon's. A row lists the writer, when the file changes ([`When`]), which operations are
//!   permitted ([`Operations`]) and what the entry is. Its bytes are not compared; its kind, owner
//!   and permission bits always are, and a replacement of an entry whose writer keeps its object is
//!   refused. Between the kill and the attempt no daemon runs, so a daemon's file may not change at
//!   all.
//! - **Every other entry** is refused when it changes: a changed file, a replaced object, an added
//!   or a gone entry, another kind, owner or permission bits.
//!
//! The rows hold what a survey run of the stand-in found changed
//! (`staged_a::survey_the_files_a_restart_of_the_control_daemon_changes`) and what the writer's code
//! names; an entry that the real run's daemon writes and no row names is refused, and joins a row
//! only with the writer's cite.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use kr_ipc::paths::EnvironmentPaths;

use crate::tree::{APPLICATION_ROOT, Change, Kind, PROGRAMS_ROOT, Record, STATE_ROOT};
use crate::worker::{self, Place};

/// Where the host's directories are, relative to the run's directory.
#[derive(Clone, Debug)]
pub struct Layout {
    /// The runtime directory of the environment (`--runtime-dir` and the environment's name).
    pub runtime_dir: PathBuf,
    /// The state directory of the environment (`--state-dir`, `environments` and its name).
    pub state_dir: PathBuf,
    /// The directory that holds the programs the run placed (b).
    pub programs: PathBuf,
    /// The application directory of the run's home (h/.claude), where the agent's own files live.
    pub application: PathBuf,
    /// The clock floor's file (utc-floor), relative to the run's directory.
    pub floor: PathBuf,
    /// The state root of the host (s), where the conversation claims directory is.
    pub state_root: PathBuf,
}

impl Layout {
    /// The layout of `environment`, a host over the run's directory `run_root`.
    ///
    /// # Panics
    ///
    /// Panics when a directory of the environment is not below the run's directory.
    #[must_use]
    pub fn of(run_root: &Path, environment: &EnvironmentPaths) -> Self {
        let below = |path: &Path| {
            path.strip_prefix(run_root)
                .expect("the environment lies below the run's directory")
                .to_path_buf()
        };
        Self {
            runtime_dir: below(environment.runtime_dir()),
            state_dir: below(environment.state_dir()),
            programs: PathBuf::from(PROGRAMS_ROOT),
            application: PathBuf::from(APPLICATION_ROOT),
            floor: below(&environment.utc_floor_file()),
            state_root: PathBuf::from(STATE_ROOT),
        }
    }
}

/// The two moments a tree is compared at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interval {
    /// At a kill, the record made when the agent started against the tree: the daemon ran until the
    /// kill. `restarted` is whether a daemon has started since that record was made.
    AtTheKill {
        /// Whether a daemon has started since the record.
        restarted: bool,
    },
    /// Before the attempt, the record made at the kill against the tree: no daemon runs.
    BeforeTheAttempt,
}

/// When a live daemon changes an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// While it serves, and at a start: a change is permitted at any kill.
    Serving,
    /// At a start only: a change is permitted at a kill that follows a start since the record was
    /// made, and at no other.
    Start,
}

/// The operations a row permits on its entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operations {
    /// A change of the bytes of an entry that keeps its object.
    pub content: bool,
    /// Another object in the entry's place.
    pub replace: bool,
    /// An entry the record does not hold.
    pub create: bool,
    /// An entry the record holds, gone.
    pub remove: bool,
}

impl Operations {
    /// The writer changes the file in place and keeps its object.
    pub const CONTENT: Self = Self {
        content: true,
        replace: false,
        create: false,
        remove: false,
    };
    /// The writer writes the whole file under another name and renames it over the name.
    pub const REPLACE: Self = Self {
        content: true,
        replace: true,
        create: false,
        remove: false,
    };
    /// The writer makes the entry, changes it, and removes it again.
    pub const ALL: Self = Self {
        content: true,
        replace: true,
        create: true,
        remove: true,
    };
    /// The writer makes the entry, changes it in place and removes it, and never puts another
    /// object in its place.
    pub const COMES_AND_GOES: Self = Self {
        content: true,
        replace: false,
        create: true,
        remove: true,
    };
}

/// Which names a row covers, beside the file the row is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Names {
    /// The file itself.
    Itself,
    /// The one name a SQLite database makes beside itself that ends with the suffix: `-wal`,
    /// `-shm` or `-journal`.
    Sidecar(&'static str),
    /// The names an owner-only file writer makes beside the file it writes, `.<uuid>.tmp` in the
    /// same directory, and removes or renames.
    Staging,
}

/// The length of a hyphenated UUID.
const UUID_LEN: usize = 36;

/// Whether `name` is `.<uuid>.tmp` with a hyphenated UUID of hexadecimal digits, the temporary name
/// an owner-only file writer makes beside the file it writes.
fn is_staging_name(name: &str) -> bool {
    let Some(uuid) = name
        .strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(".tmp"))
    else {
        return false;
    };
    uuid.len() == UUID_LEN
        && uuid.bytes().enumerate().all(|(at, byte)| {
            if matches!(at, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

/// A row of the live daemon's class: one entry the daemon writes, and what it may do to it.
#[derive(Clone, Debug)]
pub struct Daemon {
    /// What the entry is, as a refusal says it.
    pub name: &'static str,
    /// The code that writes it.
    pub cite: &'static str,
    /// When the daemon changes it.
    pub when: When,
    /// What the entry is.
    pub kind: Kind,
    /// What may be done to it.
    pub operations: Operations,
    /// The file the row is about, relative to the run's directory.
    path: PathBuf,
    /// The names of the row.
    names: Names,
}

impl Daemon {
    /// Whether the row covers `path`.
    fn covers(&self, path: &Path) -> bool {
        if self.names == Names::Itself {
            return path == self.path;
        }
        if path.parent() != self.path.parent() {
            return false;
        }
        let (Some(name), Some(file)) = (
            path.file_name().and_then(OsStr::to_str),
            self.path.file_name().and_then(OsStr::to_str),
        ) else {
            return false;
        };
        match self.names {
            Names::Itself => false,
            Names::Sidecar(suffix) => name.strip_prefix(file) == Some(suffix),
            Names::Staging => is_staging_name(name),
        }
    }

    /// Why the row refuses what happened to `path` between the two records, or `None` where it
    /// permits it. `changes` are the changes of that one entry, `uid` the account's.
    fn refuses(&self, changes: &[&Change], interval: Interval, uid: u32) -> Option<String> {
        match interval {
            Interval::BeforeTheAttempt => {
                return Some(format!(
                    "{} is written by the live daemon and no daemon runs between the kill and the \
                     attempt",
                    self.name
                ));
            }
            Interval::AtTheKill { restarted: false } if self.when == When::Start => {
                return Some(format!(
                    "{} changes only when a daemon starts, and none has started since the record \
                     was made",
                    self.name
                ));
            }
            Interval::AtTheKill { .. } => {}
        }
        let permits = |allowed: bool, what: &str| {
            (!allowed).then(|| format!("{} permits no {what}", self.name))
        };
        let mut replaced = false;
        for change in changes {
            let refused = match change {
                Change::Retyped { .. }
                | Change::Target { .. }
                | Change::Owner { .. }
                | Change::Mode { .. } => Some(format!(
                    "{} keeps its kind, its owner and its permission bits",
                    self.name
                )),
                Change::Added { now, .. } => permits(self.operations.create, "creation")
                    .or_else(|| {
                        (now.kind != self.kind).then(|| {
                            format!(
                                "{} holds {}, and this entry is {}",
                                self.name, self.kind, now.kind
                            )
                        })
                    })
                    .or_else(|| {
                        (now.owner != uid || now.mode & 0o077 != 0).then(|| {
                            format!(
                                "a new entry of {} is owned by the account and owner-only; this \
                                 one has owner {} and mode {:04o}",
                                self.name, now.owner, now.mode
                            )
                        })
                    }),
                Change::Gone { .. } => permits(self.operations.remove, "removal"),
                Change::Replaced { .. } => {
                    replaced = true;
                    permits(self.operations.replace, "replacement")
                }
                Change::Bytes { .. } => {
                    permits(self.operations.content || replaced, "change of content")
                }
            };
            if refused.is_some() {
                return refused;
            }
        }
        None
    }
}

/// The rows of the live daemon's class, for the host laid out as `layout`.
///
/// The entries come from what the survey run found changed, and the writer of each is cited. The
/// daemon's databases keep their object when they change; the daemon's sockets and the files an
/// owner-only writer replaces are replaced at a start.
#[must_use]
pub fn daemon_rows(layout: &Layout) -> Vec<Daemon> {
    let state = |name: &str| layout.state_dir.join(name);
    let runtime = |name: &str| layout.runtime_dir.join(name);
    let mut rows = Vec::new();
    // A database the daemon opens: the file keeps its object and changes in place. Its write-ahead
    // log does the same, and no survey list shows one made or removed. SQLite makes and removes the
    // journal an unfinished write leaves, and makes and removes the shared-memory file at the last
    // close and the next open, so that file may be another object (SQLite's behaviour, not checked
    // here).
    let mut database = |name: &'static str, cite: &'static str, when: When| {
        let path = state(name);
        rows.push(Daemon {
            name,
            cite,
            when,
            kind: Kind::File,
            operations: Operations::CONTENT,
            path: path.clone(),
            names: Names::Itself,
        });
        for (suffix, operations) in [
            ("-wal", Operations::CONTENT),
            ("-journal", Operations::COMES_AND_GOES),
            ("-shm", Operations::ALL),
        ] {
            rows.push(Daemon {
                name,
                cite,
                when,
                kind: Kind::File,
                operations,
                path: path.clone(),
                names: Names::Sidecar(suffix),
            });
        }
    };
    // The registry and the attention store are written while the daemon serves.
    database(
        "registry.sqlite",
        "crates/kr-ipc/src/paths.rs:420-424, opened at the start (service/start.rs)",
        When::Serving,
    );
    database(
        "attention.sqlite3",
        "crates/kr-controller/src/attention.rs:913",
        When::Serving,
    );
    // The delivery journal is opened at the start and written by the delivery pass while the daemon
    // serves, which takes out the deliveries that have expired.
    database(
        "delivery.sqlite3",
        "crates/kr-controller/src/push/mod.rs:256, 1033, 1342",
        When::Serving,
    );
    // The stores the daemon opens, and migrates or recovers, at its start.
    for (name, cite) in [
        (
            "capability-answers.sqlite3",
            "crates/kr-controller/src/capability_answers.rs:30",
        ),
        (
            "changesets/changesets.sqlite",
            "crates/kr-changeset/src/store.rs:50",
        ),
        (
            "descriptions.sqlite3",
            "crates/kr-describe/src/store.rs:141",
        ),
        ("privacy.sqlite3", "crates/kr-controller/src/privacy.rs:82"),
        (
            "projects/projects.sqlite",
            "crates/kr-project/src/store.rs:67",
        ),
        (
            "test-reports.sqlite3",
            "crates/kr-controller/src/test_reports.rs:29",
        ),
        (
            "transfers/draft-revisions.sqlite3",
            "crates/kr-transfer/src/revisions.rs:24",
        ),
        (
            "transfers/prompt-markers.sqlite3",
            "crates/kr-transfer/src/prompt_markers.rs:51",
        ),
        (
            "transfers/transfers.sqlite",
            "crates/kr-transfer/src/staging.rs:46",
        ),
        (
            "voice-start-holds.sqlite3",
            "crates/kr-controller/src/voice_start_holds.rs:26",
        ),
        ("workflows.db", "crates/kr-automation/src/store.rs:51"),
        (
            "workflow-resources.db",
            "crates/kr-automation/src/resources.rs:29",
        ),
    ] {
        database(name, cite, When::Start);
    }
    // A file the daemon writes whole under a staging name and renames over the name.
    let mut replaced = |name: &'static str, cite: &'static str, when: When, path: PathBuf| {
        rows.push(Daemon {
            name,
            cite,
            when,
            kind: Kind::File,
            operations: Operations::REPLACE,
            path: path.clone(),
            names: Names::Itself,
        });
        rows.push(Daemon {
            name,
            cite,
            when,
            kind: Kind::File,
            operations: Operations::ALL,
            path,
            names: Names::Staging,
        });
    };
    replaced(
        "policy-mirror.cbor",
        "crates/kr-controller/src/grants/mirror.rs:58-59; crates/kr-ipc/src/paths.rs:3235",
        When::Serving,
        state("policy-mirror.cbor"),
    );
    replaced(
        "projects/git-profile/temporary-entries",
        "crates/kr-project/src/git.rs:92; crates/kr-ipc/src/paths.rs:3235",
        When::Start,
        state("projects/git-profile/temporary-entries"),
    );
    // The singleton lock the daemon takes at its start.
    rows.push(Daemon {
        name: "controller.lock",
        cite: "crates/kr-ipc/src/paths.rs:414-416",
        when: When::Start,
        kind: Kind::File,
        operations: Operations::CONTENT,
        path: state("controller.lock"),
        names: Names::Itself,
    });
    // The daemon's sockets, bound at its start, and the lock file of each.
    for socket in ["c.sock", "r.sock", "t.sock"] {
        rows.push(Daemon {
            name: socket,
            cite: "crates/kr-ipc/src/paths.rs:366-408",
            when: When::Start,
            kind: Kind::Socket,
            operations: Operations::REPLACE,
            path: runtime(socket),
            names: Names::Itself,
        });
        rows.push(Daemon {
            name: "the lock file of a daemon socket",
            cite: "crates/kr-ipc/src/endpoint/platform/live.rs:41-43",
            when: When::Start,
            kind: Kind::File,
            operations: Operations::CONTENT,
            path: runtime(&format!("{socket}.live")),
            names: Names::Itself,
        });
    }
    rows
}

/// What a refusal is about, so that a run that must show none can name the kind it showed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// An entry, or a name beside one, that no row covers.
    UnknownEntry,
    /// A look or a copy that failed, so that what it must be compared with is not known.
    FailedLook,
    /// A change that a row covers and does not allow.
    Rule,
    /// The clock floor.
    Floor,
    /// An output-time index.
    Index,
    /// A table of a session journal.
    Table,
    /// What lies outside the run's two roots.
    Outside,
    /// The record of the run's tree, which could not be made.
    Record,
}

impl std::fmt::Display for Class {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::UnknownEntry => "an entry that no row covers",
            Self::FailedLook => "a look or a copy that failed",
            Self::Rule => "a change that a row does not allow",
            Self::Floor => "the clock floor",
            Self::Index => "an output-time index",
            Self::Table => "a journal table",
            Self::Outside => "what lies outside the run's roots",
            Self::Record => "the record of the run's tree",
        })
    }
}

/// A change the compare refuses, said in one line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// The entry, relative to the run's directory.
    pub path: PathBuf,
    /// The change and why it is refused.
    pub said: String,
    /// What the refusal is about.
    pub class: Class,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.said)
    }
}

/// What the compare found: the changes no row allows, and the notes the rows keep as evidence.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compared {
    /// The changes no row allows.
    pub refusals: Vec<Refusal>,
    /// What the rows allowed and keep as evidence.
    pub notes: Vec<String>,
}

/// Compares the tree `now` with the record `base`, and returns each change that no row allows.
///
/// `uid` is the account's: a new entry of a daemon row must be owned by it.
#[must_use]
pub fn compare(
    layout: &Layout,
    place: Place<'_>,
    base: &Record,
    now: &Record,
    interval: Interval,
    uid: u32,
) -> Compared {
    let rows = daemon_rows(layout);
    let changes = base.changes_to(now);
    let mut by_path: BTreeMap<&Path, Vec<&Change>> = BTreeMap::new();
    for change in &changes {
        by_path.entry(change.path()).or_default().push(change);
    }
    let mut refusals = Vec::new();
    for (path, changes) in by_path {
        if worker::covers(layout, path) {
            continue;
        }
        let mut class = Class::Rule;
        let said = if path.starts_with(&layout.programs) {
            Some(
                "the run's programs may not change: no name is added, and no program is changed, \
                 replaced or removed"
                    .to_owned(),
            )
        } else if path.starts_with(&layout.application) {
            // The agent makes its own files there, so a name it adds is not looked at; an entry the
            // record holds must stay as it is.
            changes
                .iter()
                .any(|change| !matches!(change, Change::Added { .. }))
                .then(|| {
                    "an entry of the application directory that the record holds may not change; \
                     names added beside it are not looked at"
                        .to_owned()
                })
        } else if path == layout.floor {
            // The words of the floor move while the worker runs, so its bytes are judged by the
            // clock floor check; the file itself stays the file the record holds.
            changes
                .iter()
                .any(|change| !matches!(change, Change::Bytes { .. }))
                .then(|| {
                    "the clock floor stays the one file the record holds, with its owner and \
                     permission bits; its bytes are judged by the clock floor check"
                        .to_owned()
                })
        } else {
            match rows.iter().find(|row| row.covers(path)) {
                None => {
                    class = Class::UnknownEntry;
                    Some("no row of the live daemon's files covers this entry".to_owned())
                }
                Some(row) => row.refuses(&changes, interval, uid),
            }
        };
        if let Some(why) = said {
            let lines: Vec<String> = changes.iter().map(ToString::to_string).collect();
            refusals.push(Refusal {
                path: path.to_path_buf(),
                said: format!("{}; {why}", lines.join("; ")),
                class,
            });
        }
    }
    let judged = worker::judge(layout, place, base, now, uid);
    refusals.extend(judged.refusals);
    Compared {
        refusals,
        notes: judged.notes,
    }
}

/// The controller's own stand-in for an organisation's policy-signing authority, which signs with real
/// keys and publishes the chain a host verifies when it enrols, included from its test support.
#[cfg(test)]
#[path = "../../../../crates/kr-controller/tests/organisation_support/mod.rs"]
mod organisation_support;

#[cfg(test)]
pub(crate) mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixListener;

    use kr_ipc::paths::HostPaths;

    use super::*;
    use crate::run::RootPin;

    const KILL: Interval = Interval::AtTheKill { restarted: false };
    const LATER_KILL: Interval = Interval::AtTheKill { restarted: true };
    const ATTEMPT: Interval = Interval::BeforeTheAttempt;

    /// A host's two roots in a run directory of this test's own, short enough for a socket.
    pub(crate) struct World {
        pub(crate) root: PathBuf,
        pub(crate) pin: RootPin,
        paths: HostPaths,
        environment: EnvironmentPaths,
        pub(crate) layout: Layout,
    }

    pub(crate) fn world(name: &str) -> World {
        let base = if cfg!(target_os = "macos") {
            PathBuf::from("/private/tmp")
        } else {
            std::fs::canonicalize(std::env::temp_dir()).expect("the temporary directory")
        };
        let root = base.join(format!(
            "kc-{name}-{}",
            &kr_ipc::new_uuid().to_string()[..8]
        ));
        std::fs::create_dir_all(root.join("r")).expect("a runtime root");
        std::fs::create_dir_all(root.join("s")).expect("a state root");
        std::fs::create_dir_all(root.join("b")).expect("the programs");
        std::fs::create_dir_all(root.join("h")).expect("the run's home");
        for name in ["r", "s", "b", "h"] {
            std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(0o700))
                .expect("owner only");
        }
        let paths = HostPaths::new(root.join("r"), root.join("s")).expect("host roots");
        let identity = paths.open_environment_id().expect("an identity");
        let environment = paths.environment(identity);
        environment.create().expect("the environment's directories");
        let pin = RootPin::of(&root).expect("a pin");
        let layout = Layout::of(&root, &environment);
        World {
            root,
            pin,
            paths,
            environment,
            layout,
        }
    }

    impl World {
        pub(crate) fn state(&self, name: &str) -> PathBuf {
            self.environment.state_dir().join(name)
        }

        pub(crate) fn runtime(&self, name: &str) -> PathBuf {
            self.environment.runtime_dir().join(name)
        }

        /// Writes an owner-only file at `path`, making its directories.
        pub(crate) fn put(&self, path: &Path, bytes: &[u8]) {
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
            std::fs::write(path, bytes).expect("a file");
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("mode");
        }

        pub(crate) fn record(&self) -> Record {
            Record::of(&self.root, &self.pin, &["r", "s", "b"], &["h/.claude"]).expect("a record")
        }

        /// What the compare refuses between `before` and the tree now, one line each.
        fn refused(&self, before: &Record, interval: Interval) -> Vec<String> {
            self.compared(before, interval).0
        }

        /// What the compare gives between `before` and the tree now.
        fn comparison(&self, before: &Record, interval: Interval) -> Compared {
            let place = Place {
                root: &self.root,
                pin: &self.pin,
            };
            compare(
                &self.layout,
                place,
                before,
                &self.record(),
                interval,
                rustix::process::getuid().as_raw(),
            )
        }

        /// What the compare refuses and notes between `before` and the tree now, one line each.
        pub(crate) fn compared(
            &self,
            before: &Record,
            interval: Interval,
        ) -> (Vec<String>, Vec<String>) {
            let compared = self.comparison(before, interval);
            (
                compared.refusals.iter().map(ToString::to_string).collect(),
                compared.notes,
            )
        }

        /// What the compare refuses between `before` and the tree now, with the class of each.
        pub(crate) fn classed(&self, before: &Record, interval: Interval) -> Vec<(Class, String)> {
            self.comparison(before, interval)
                .refusals
                .iter()
                .map(|refusal| (refusal.class, refusal.to_string()))
                .collect()
        }

        /// Puts another object, with the same bytes or others, in the place of the file at `path`.
        pub(crate) fn replace(&self, path: &Path, bytes: &[u8]) {
            let staging = path.with_extension("replacing");
            self.put(&staging, bytes);
            std::fs::rename(&staging, path).expect("renamed over");
        }

        pub(crate) fn clean(self) {
            std::fs::remove_dir_all(&self.root).expect("clean up");
        }
    }

    fn only(refused: &[String], text: &str) {
        assert!(
            refused.len() == 1 && refused[0].contains(text),
            "one refusal that says {text:?}: {refused:#?}"
        );
    }

    /// An entry no row covers is refused when it changes, at the kill, at a later kill and before
    /// the attempt: a changed file, an added entry, a gone entry.
    #[test]
    fn an_entry_that_no_row_covers_is_refused_when_it_changes_at_every_interval() {
        // The entries that no row covers: the identity file, the secret store's members, the
        // configuration, the applied policies, the catalogue and the bridge journals.
        enum Change {
            Rewrite,
            Add,
            Remove,
        }
        let cases = [
            ("the identity file", "environment-id", Change::Rewrite),
            ("a store member", "secrets/member", Change::Rewrite),
            ("an added key member", "secrets/added-key", Change::Add),
            (
                "the configuration document",
                "configuration.json",
                Change::Rewrite,
            ),
            (
                "a changed applied policy",
                "organisation-policy.json",
                Change::Rewrite,
            ),
            (
                "a removed applied policy",
                "organisation-policy.json",
                Change::Remove,
            ),
            ("a catalogue record", "catalogue/record", Change::Rewrite),
            (
                "a bridge journal",
                "native-bridges/journal",
                Change::Rewrite,
            ),
        ];
        for (label, name, change) in cases {
            let world = world("no-row");
            let path = match name {
                "environment-id" => world.paths.environment_id_file(),
                "configuration.json" => kr_worker::config::document_path(&world.environment),
                other => world.state(other),
            };
            if !matches!(change, Change::Add) {
                world.put(&path, b"before");
            }
            let before = world.record();
            match change {
                Change::Rewrite => std::fs::write(&path, b"after!").expect("rewritten"),
                Change::Add => world.put(&path, b"added"),
                Change::Remove => std::fs::remove_file(&path).expect("removed"),
            }
            for interval in [KILL, LATER_KILL, ATTEMPT] {
                let refused = world.refused(&before, interval);
                assert!(
                    refused.len() == 1
                        && refused[0]
                            .contains("no row of the live daemon's files covers this entry"),
                    "{label}, {interval:?}: {refused:#?}"
                );
            }
            world.clean();
        }
    }

    /// A recorded directory replaced by a link or by a file, and a changed owner-only mode, are
    /// refused, in an entry no row covers and in an entry a row covers.
    #[test]
    fn a_retyped_entry_and_a_changed_mode_are_refused_whether_or_not_a_row_covers_the_entry() {
        let world = world("retyped");
        world.put(&world.state("catalogue/record"), b"record");
        world.put(&world.state("bridges/journal"), b"journal");
        world.put(&world.state("registry.sqlite"), b"registry");
        let before = world.record();
        std::fs::remove_dir_all(world.state("catalogue")).expect("removed");
        std::os::unix::fs::symlink(world.state("bridges"), world.state("catalogue"))
            .expect("a link in the directory's place");
        std::fs::remove_dir_all(world.state("bridges")).expect("removed");
        world.put(&world.state("bridges"), b"a file in the directory's place");
        std::fs::set_permissions(
            world.state("registry.sqlite"),
            std::fs::Permissions::from_mode(0o644),
        )
        .expect("group and other may read");
        let refused = world.refused(&before, KILL);
        let said = |text: &str| refused.iter().any(|line| line.contains(text));
        assert!(
            said("catalogue: it was a directory and is now a link"),
            "{refused:#?}"
        );
        assert!(
            said("bridges: it was a directory and is now a file"),
            "{refused:#?}"
        );
        assert!(said("catalogue/record: gone"), "{refused:#?}");
        assert!(
            said(
                "registry.sqlite: the permission bits were 0600 and are now 0644; registry.sqlite keeps its kind, its owner and its permission bits"
            ),
            "{refused:#?}"
        );
        world.clean();
    }

    /// A database the daemon writes changes in place at a kill, and does not change between the kill
    /// and the attempt; it is not replaced, removed or given another mode; its sidecars change as
    /// their own rows say, owner-only; another name beside it is no row's.
    #[test]
    fn a_database_the_daemon_writes_changes_in_place_at_a_kill_and_nowhere_else() {
        let world = world("database");
        let registry = world.state("registry.sqlite");
        world.put(&registry, b"registry");
        world.put(&world.state("registry.sqlite-wal"), b"wal");
        world.put(&world.state("registry.sqlite-journal"), b"journal");
        let before = world.record();
        std::fs::write(&registry, b"registry, written").expect("written in place");
        std::fs::write(world.state("registry.sqlite-wal"), b"wal, written").expect("in place");
        std::fs::remove_file(world.state("registry.sqlite-journal")).expect("removed");
        world.put(&world.state("registry.sqlite-shm"), b"shm");
        assert_eq!(world.refused(&before, KILL), Vec::<String>::new());
        assert_eq!(world.refused(&before, LATER_KILL), Vec::<String>::new());
        let refused = world.refused(&before, ATTEMPT);
        assert_eq!(refused.len(), 4, "{refused:#?}");
        assert!(
            refused
                .iter()
                .all(|line| line.contains("no daemon runs between the kill and the attempt")),
            "{refused:#?}"
        );
        // Replaced, removed, another mode, another name, a sidecar anyone may read.
        let before = world.record();
        world.replace(&registry, b"registry, replaced");
        let refused = world.refused(&before, KILL);
        only(&refused, "registry.sqlite permits no replacement");
        std::fs::remove_file(&registry).expect("removed");
        only(
            &world.refused(&before, KILL),
            "registry.sqlite permits no removal",
        );
        world.put(&registry, b"registry");
        let before = world.record();
        std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(0o660))
            .expect("group may write");
        only(
            &world.refused(&before, KILL),
            "registry.sqlite keeps its kind, its owner and its permission bits",
        );
        std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(0o600)).expect("mode");
        world.put(&world.state("registry.sqlite.bak"), b"a copy");
        only(
            &world.refused(&before, KILL),
            "no row of the live daemon's files covers this entry",
        );
        std::fs::remove_file(world.state("registry.sqlite.bak")).expect("removed");
        world.put(&world.state("registry.sqlite-journal"), b"journal");
        std::fs::set_permissions(
            world.state("registry.sqlite-journal"),
            std::fs::Permissions::from_mode(0o644),
        )
        .expect("anyone may read");
        only(
            &world.refused(&before, KILL),
            "a new entry of registry.sqlite is owned by the account and owner-only",
        );
        world.clean();
    }

    /// Each sidecar of a database has the operations its own row gives it: the write-ahead log
    /// changes in place and is neither replaced, made nor removed; the journal is made, changed and
    /// removed and is never another object; the shared-memory file may also be another object.
    #[test]
    fn each_sidecar_of_a_database_has_the_operations_its_own_row_gives_it() {
        let world = world("sidecars");
        let refused_after = |suffix: &str, act: &str| {
            let path = world.state(&format!("registry.sqlite{suffix}"));
            std::fs::remove_file(&path).unwrap_or_default();
            if act != "create" {
                world.put(&path, b"before");
            }
            let before = world.record();
            match act {
                "replace" => world.replace(&path, b"after!"),
                "remove" => std::fs::remove_file(&path).expect("removed"),
                _ => world.put(&path, b"after!"),
            }
            world.refused(&before, KILL)
        };
        // One refusal that says `text` after `act` at the sidecar `suffix`; a failure names both.
        let only_after = |suffix: &str, act: &str, text: &str| {
            let refused = refused_after(suffix, act);
            assert!(
                refused.len() == 1 && refused[0].contains(text),
                "registry.sqlite{suffix}, {act}: one refusal that says {text:?}: {refused:#?}"
            );
        };
        let replacement = "registry.sqlite permits no replacement";
        only_after("-wal", "replace", replacement);
        only_after("-wal", "remove", "registry.sqlite permits no removal");
        only_after("-wal", "create", "registry.sqlite permits no creation");
        only_after("-journal", "replace", replacement);
        for (suffix, act) in [
            ("-journal", "remove"),
            ("-journal", "create"),
            ("-shm", "replace"),
            ("-shm", "remove"),
            ("-shm", "create"),
        ] {
            assert_eq!(
                refused_after(suffix, act),
                Vec::<String>::new(),
                "{suffix}: {act}"
            );
        }
        world.clean();
    }

    /// A database the daemon opens at its start changes only at a kill that follows a restart.
    #[test]
    fn a_database_the_daemon_opens_at_a_start_changes_only_at_a_kill_after_a_restart() {
        let world = world("start-database");
        world.put(&world.state("privacy.sqlite3"), b"privacy");
        world.put(&world.state("privacy.sqlite3-wal"), b"wal");
        let before = world.record();
        std::fs::write(world.state("privacy.sqlite3"), b"privacy, written").expect("written");
        std::fs::write(world.state("privacy.sqlite3-wal"), b"wal, written").expect("written");
        let refused = world.refused(&before, KILL);
        assert_eq!(refused.len(), 2, "{refused:#?}");
        assert!(
            refused.iter().all(|line| line.contains(
                "changes only when a daemon starts, and none has started since the record was made"
            )),
            "{refused:#?}"
        );
        assert_eq!(world.refused(&before, LATER_KILL), Vec::<String>::new());
        only(
            &world.refused(&before, ATTEMPT)[..1],
            "no daemon runs between the kill and the attempt",
        );
        // A database file the record does not hold is made by no start of these rows, and a sidecar
        // name that is a directory is not a file.
        let before = world.record();
        world.put(&world.state("workflows.db"), b"new");
        only(
            &world.refused(&before, LATER_KILL),
            "workflows.db permits no creation",
        );
        std::fs::remove_file(world.state("workflows.db")).expect("removed");
        std::fs::create_dir(world.state("privacy.sqlite3-shm")).expect("a directory");
        std::fs::set_permissions(
            world.state("privacy.sqlite3-shm"),
            std::fs::Permissions::from_mode(0o700),
        )
        .expect("owner only");
        only(
            &world.refused(&before, LATER_KILL),
            "privacy.sqlite3 holds a file, and this entry is a directory",
        );
        world.clean();
    }

    /// The files below `directory`, sorted.
    fn files_below(directory: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(directory).expect("a listing") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                found.extend(files_below(&path));
            } else {
                found.push(path);
            }
        }
        found.sort();
        found
    }

    /// The text of a configuration document the host wrote: an address, a discovery server and a
    /// list of command integrations.
    fn configuration_text(discovery: &str, integration: &str) -> String {
        use kr_protocol::hostinfo::configuration::{self, ConfigurationDocument};
        use kr_protocol::scalars::Nullable;
        let mut document = ConfigurationDocument::empty();
        document.network.bind_address = Nullable::some("127.0.0.1:7777".to_owned());
        document.network.pkarr_publisher_url = Nullable::some(discovery.to_owned());
        document.preferences.command_integrations = Nullable::some(vec![integration.to_owned()]);
        configuration::contents(&document)
    }

    /// Records a tree with `written` as the host's configuration document, writes `after` over it
    /// in place, and returns what the compare refuses at each of the three intervals.
    fn refused_after_a_configuration_change(
        name: &str,
        written: &str,
        after: &str,
    ) -> Vec<(Interval, Vec<String>)> {
        let world = world(name);
        let path = kr_worker::config::document_path(&world.environment);
        world.put(&path, written.as_bytes());
        let before = world.record();
        std::fs::write(&path, after).expect("rewritten");
        let refused = [KILL, LATER_KILL, ATTEMPT]
            .into_iter()
            .map(|interval| (interval, world.refused(&before, interval)))
            .collect();
        world.clean();
        refused
    }

    /// Makes the registry hold the accepted-configuration record of its environment, through the
    /// writer the daemon uses, and reads it back.
    fn accept_a_configuration(world: &World, revision: u64, discovery: &str) {
        use kr_controller::registry::{AcceptedConfiguration, Registry};
        let identity = world.paths.open_environment_id().expect("an identity");
        let mut registry =
            Registry::open(world.state("registry.sqlite"), identity).expect("a registry");
        let accepted = AcceptedConfiguration {
            revision,
            document: Some(configuration_text(discovery, "kalareach/claude-code")),
        };
        registry
            .record_accepted_configuration(&accepted)
            .expect("the accepted configuration is recorded");
        let held = registry.accepted_configuration().expect("a read");
        assert_eq!(
            (held.revision, held.document),
            (accepted.revision, accepted.document)
        );
    }

    /// Makes the registry hold the sharing policy of the host, through the writer the daemon uses,
    /// and reads it back.
    fn keep_a_sharing_policy(world: &World, exclusively_managed: bool) {
        use kr_controller::grants::{GrantDirectory, HostPolicy};
        use kr_protocol::ids::AuthorityRevision;
        let directory =
            GrantDirectory::open(world.state("registry.sqlite")).expect("a grant directory");
        let mut policy = HostPolicy::personal(AuthorityRevision::new(1)).snapshot();
        policy.exclusively_managed = exclusively_managed;
        directory.store_policy(&policy).expect("the sharing policy");
        assert_eq!(directory.stored_policy().expect("a read"), Some(policy));
    }

    /// The controller's identity marker and the device keys of its secret store are entries the
    /// record holds, and no row of the live daemon's files covers them: a marker that is gone while
    /// the keys stay, and a key that is gone while the marker stays, are each refused at every
    /// interval.
    #[test]
    fn a_missing_identity_marker_or_key_is_refused_at_every_interval() {
        use kr_ipc::verify::ControllerIdentity;
        for gone in ["marker", "key"] {
            let world = world(&format!("identity-{gone}"));
            let identity = world.paths.open_environment_id().expect("an identity");
            let secrets = world.environment.secrets_dir();
            let keys = kr_crypto::store::open_store_in(&secrets).expect("a key store");
            ControllerIdentity::initialise(keys.store.as_ref(), identity).expect("the device keys");
            let marker = world.state("controller-identity");
            kr_ipc::paths::write_owner_only_file(&marker, format!("{:?}\n", keys.kind).as_bytes())
                .expect("the marker");
            let key_files = files_below(&secrets);
            assert_eq!(key_files.len(), 4, "one file for each key: {key_files:#?}");
            let before = world.record();
            for interval in [KILL, LATER_KILL, ATTEMPT] {
                assert_eq!(
                    world.refused(&before, interval),
                    Vec::<String>::new(),
                    "{gone}, nothing changed, {interval:?}"
                );
            }
            let path = if gone == "marker" {
                marker
            } else {
                key_files[0].clone()
            };
            std::fs::remove_file(&path).expect("removed");
            let name = path.strip_prefix(&world.root).expect("below the root");
            let gone_line = format!("{}: gone", name.display());
            for interval in [KILL, LATER_KILL, ATTEMPT] {
                let refused = world.refused(&before, interval);
                assert!(
                    refused.len() == 1
                        && refused[0].starts_with(&gone_line)
                        && refused[0]
                            .ends_with("no row of the live daemon's files covers this entry"),
                    "{gone}, {interval:?}: {refused:#?}"
                );
            }
            world.clean();
        }
    }

    /// In the configuration document the host wrote, changed discovery settings at an unchanged
    /// address are refused at every interval.
    #[test]
    fn changed_discovery_settings_at_an_unchanged_address_are_refused_at_every_interval() {
        let written = configuration_text("https://discovery.example/a", "kalareach/claude-code");
        let after = configuration_text("https://discovery.example/b", "kalareach/claude-code");
        assert_ne!(written, after);
        assert_eq!(
            written.len(),
            after.len(),
            "the size does not show the change"
        );
        for (interval, refused) in
            refused_after_a_configuration_change("discovery", &written, &after)
        {
            assert!(
                refused.len() == 1
                    && refused[0].contains("config.json: the bytes changed")
                    && refused[0].ends_with("no row of the live daemon's files covers this entry"),
                "{interval:?}: {refused:#?}"
            );
        }
    }

    /// In the configuration document the host wrote, a changed list of command integrations is
    /// refused at every interval.
    #[test]
    fn a_changed_list_of_command_integrations_is_refused_at_every_interval() {
        let written = configuration_text("https://discovery.example/a", "kalareach/claude-code");
        let after = configuration_text("https://discovery.example/a", "kalareach/gemini-cli");
        assert_ne!(written, after);
        for (interval, refused) in
            refused_after_a_configuration_change("integrations", &written, &after)
        {
            assert!(
                refused.len() == 1
                    && refused[0].contains("config.json: the bytes changed")
                    && refused[0].ends_with("no row of the live daemon's files covers this entry"),
                "{interval:?}: {refused:#?}"
            );
        }
    }

    /// Changes one record of a registry that holds the accepted-configuration record and the sharing
    /// policy, each written by the daemon's own writer, and checks that the change passes at a kill,
    /// since the registry is the live daemon's, and is refused when it is made between the kill and
    /// the attempt.
    fn a_registry_record_changed_alone(name: &str, change: fn(&World)) {
        let world = world(name);
        accept_a_configuration(&world, 1, "https://discovery.example/a");
        keep_a_sharing_policy(&world, false);
        assert!(
            world.state("policy-mirror.cbor").is_file(),
            "the copy of the policy"
        );
        let before = world.record();
        change(&world);
        for interval in [KILL, LATER_KILL] {
            assert_eq!(
                world.refused(&before, interval),
                Vec::<String>::new(),
                "{name}, {interval:?}"
            );
        }
        let refused = world.refused(&before, ATTEMPT);
        assert!(
            refused
                .iter()
                .any(|line| line.contains("registry.sqlite: the bytes changed")),
            "{name}: {refused:#?}"
        );
        assert!(
            refused.iter().all(|line| line.ends_with(
                "is written by the live daemon and no daemon runs between the kill and the \
                 attempt"
            )),
            "{name}: {refused:#?}"
        );
        world.clean();
    }

    /// A changed accepted-configuration record of the registry passes at a kill and is refused
    /// before the attempt.
    #[test]
    fn a_changed_accepted_configuration_record_is_refused_after_the_kill() {
        a_registry_record_changed_alone("accepted-configuration", |world| {
            accept_a_configuration(world, 2, "https://discovery.example/b");
        });
    }

    /// A changed sharing policy of the registry passes at a kill and is refused before the attempt.
    #[test]
    fn a_changed_sharing_policy_record_is_refused_after_the_kill() {
        a_registry_record_changed_alone("sharing-policy", |world| {
            keep_a_sharing_policy(world, true);
        });
    }

    /// An `organisation-policy.json` that holds a record in the format the daemon writes, for an
    /// enrolment the host holds, is kept by the product's restoration and dropped by it where the
    /// host holds no such enrolment; once the file is gone, it is refused at every interval because
    /// no row covers the file, and not because a row of the daemon's files forbids a removal.
    #[test]
    fn a_removed_applied_policy_record_is_refused_at_every_interval() {
        use std::sync::Arc;

        use kr_controller::grants::applied::{self, StoredAppliedPolicy};
        use kr_controller::grants::policy::UtcFloor;
        use kr_controller::grants::{GrantDirectory, HostPolicy};
        use kr_protocol::ids::{AuthorityRevision, OrganisationPolicyRevision};
        use kr_protocol::scalars::Nullable;
        let world = world("applied-policy");
        let state = world.environment.state_dir().to_path_buf();
        // The host holds an enrolment, which the registry stores as the daemon stores it.
        let organisation = organisation_support::Organisation::new(7, organisation_support::T);
        let mut policy = HostPolicy::personal(AuthorityRevision::new(1));
        organisation.enrol(&mut policy, organisation_support::T);
        let directory =
            GrantDirectory::open(world.state("registry.sqlite")).expect("a grant directory");
        directory
            .store_policy(&policy.snapshot())
            .expect("the enrolment is stored");
        let stored = directory
            .stored_policy()
            .expect("a read")
            .expect("a stored policy");
        let entry = StoredAppliedPolicy {
            organisation_id: organisation.organisation_id,
            enrolment_revision: policy
                .enrolment(organisation.organisation_id)
                .expect("the host is enrolled")
                .enrolment_revision(),
            organisation_policy_revision: OrganisationPolicyRevision::new(1),
            adapter_allowlist: Nullable::null(),
        };
        // A start restores the record for the enrolment the registry holds and keeps it.
        let mut restored = HostPolicy::restore(
            &stored,
            AuthorityRevision::new(1),
            Arc::new(UtcFloor::at(stored.utc_floor_ms.get())),
        );
        restored.restore_applied_policies(std::slice::from_ref(&entry));
        assert_eq!(
            restored.applied_policies(),
            vec![entry.clone()],
            "the restoration keeps the record of an enrolment the host holds"
        );
        applied::write(&state, &restored.applied_policies()).expect("the record");
        assert_eq!(
            applied::read(&state).expect("the record reads"),
            vec![entry.clone()]
        );
        // Where the host holds no such enrolment the restoration drops it, and a start then removes
        // the file: the record must name an enrolment the run's host holds.
        let mut without = HostPolicy::personal(AuthorityRevision::new(1));
        without.restore_applied_policies(std::slice::from_ref(&entry));
        assert!(
            without.applied_policies().is_empty(),
            "the restoration drops the record of an enrolment the host does not hold"
        );
        let before = world.record();
        std::fs::remove_file(applied::file_in(&state)).expect("removed");
        for interval in [KILL, LATER_KILL, ATTEMPT] {
            let refused = world.refused(&before, interval);
            assert!(
                refused.len() == 1
                    && refused[0].contains("organisation-policy.json: gone")
                    && refused[0].ends_with("no row of the live daemon's files covers this entry"),
                "{interval:?}: {refused:#?}"
            );
        }
        world.clean();
    }

    /// A root that is renamed and replaced by a directory that holds a hard link to a file of the
    /// recorded root is refused at every interval: the file is the same object, and the root is not.
    #[test]
    fn a_root_renamed_and_replaced_by_a_directory_with_a_hard_link_is_refused() {
        let world = world("renamed-root");
        world.put(&world.root.join("s/loose"), b"kept");
        let before = world.record();
        std::fs::rename(world.root.join("s"), world.root.join("s-moved")).expect("renamed");
        std::fs::create_dir(world.root.join("s")).expect("another root");
        std::fs::set_permissions(world.root.join("s"), std::fs::Permissions::from_mode(0o700))
            .expect("owner only");
        std::fs::hard_link(world.root.join("s-moved/loose"), world.root.join("s/loose"))
            .expect("a hard link to the recorded file");
        for interval in [KILL, LATER_KILL, ATTEMPT] {
            let refused = world.refused(&before, interval);
            assert!(
                refused
                    .iter()
                    .any(|line| line.starts_with("s: another object of the same kind")),
                "{interval:?}: {refused:#?}"
            );
            assert!(
                !refused.iter().any(|line| line.starts_with("s/loose")),
                "the linked file is the same object: {refused:#?}"
            );
        }
        std::fs::remove_dir_all(world.root.join("s-moved")).expect("clean up the moved root");
        world.clean();
    }

    /// The daemon's sockets are bound at its start: a new object is permitted at a kill that follows
    /// a restart, never at the first kill and never before the attempt; the worker's endpoint is
    /// no row's, so a replaced socket of the worker is refused at every interval.
    #[test]
    fn the_daemons_sockets_are_replaced_at_a_start_and_the_workers_endpoint_never() {
        let world = world("sockets");
        let bind = |name: &str| UnixListener::bind(world.runtime(name)).expect("a socket");
        let held = [bind("c.sock"), bind("w1.sock")];
        let before = world.record();
        for name in ["c.sock", "w1.sock"] {
            let staging = world.runtime(&format!("{name}.new"));
            let _fresh = UnixListener::bind(&staging).expect("a socket beside");
            std::fs::rename(&staging, world.runtime(name)).expect("renamed over");
        }
        drop(held);
        let refused = world.refused(&before, KILL);
        assert_eq!(refused.len(), 2, "{refused:#?}");
        let refused_later = world.refused(&before, LATER_KILL);
        only(&refused_later, "w1.sock: another object of the same kind");
        assert!(
            refused_later[0].contains("no row of the live daemon's files covers this entry"),
            "{refused_later:#?}"
        );
        let attempt = world.refused(&before, ATTEMPT);
        assert_eq!(attempt.len(), 2, "{attempt:#?}");
        world.clean();
    }

    /// A file the daemon replaces may be replaced at a kill, with the staging name its writer uses
    /// made and removed beside it; another name beside it, and a staging name beside a file whose
    /// row has none, are refused; a file written at a start only waits for a restart.
    #[test]
    fn a_file_the_daemon_replaces_leaves_its_staging_names_and_a_lock_file_waits_for_a_restart() {
        let world = world("replaced");
        world.put(&world.state("policy-mirror.cbor"), b"mirror");
        world.put(&world.state("controller.lock"), b"1");
        let before = world.record();
        world.replace(&world.state("policy-mirror.cbor"), b"mirror, replaced");
        let staging = format!(".{}.tmp", kr_ipc::new_uuid());
        world.put(&world.state(&staging), b"staged");
        assert_eq!(world.refused(&before, KILL), Vec::<String>::new());
        world.put(&world.state(".not-a-uuid.tmp"), b"staged");
        only(&world.refused(&before, KILL), ".not-a-uuid.tmp: added");
        std::fs::remove_file(world.state(".not-a-uuid.tmp")).expect("removed");
        // Names of the length of a staging name that are no hyphenated UUID of hexadecimal digits.
        for name in [
            ".zzzzzzzz-zzzz-zzzz-zzzz-zzzzzzzzzzzz.tmp",
            ".0123456789abcdef0123456789abcdef0123.tmp",
        ] {
            world.put(&world.state(name), b"staged");
            only(&world.refused(&before, KILL), &format!("{name}: added"));
            std::fs::remove_file(world.state(name)).expect("removed");
        }
        std::fs::write(world.state("controller.lock"), b"22").expect("written in place");
        only(
            &world.refused(&before, KILL),
            "controller.lock changes only when a daemon starts",
        );
        assert_eq!(world.refused(&before, LATER_KILL), Vec::<String>::new());
        world.replace(&world.state("controller.lock"), b"333");
        only(
            &world.refused(&before, LATER_KILL),
            "controller.lock permits no replacement",
        );
        world.clean();
    }

    /// An entry outside the class that changes after the first restart is refused at the second
    /// kill, in the same compare that permits what a start writes.
    #[test]
    fn a_write_after_the_first_restart_to_the_identity_file_is_refused_at_the_second_kill() {
        let world = world("second-kill");
        let identity = world.paths.environment_id_file();
        world.put(&world.state("privacy.sqlite3"), b"privacy");
        let before = world.record();
        std::fs::write(
            world.state("privacy.sqlite3"),
            b"privacy, opened at the start",
        )
        .expect("what the start wrote");
        std::fs::write(&identity, b"another identity").expect("what the agent wrote");
        let refused = world.refused(&before, LATER_KILL);
        only(&refused, "environment-id: the bytes changed");
        world.clean();
    }

    /// The programs the run placed may not change at any interval: a replaced worker or
    /// controller, a changed byte, another mode, a file added to `b/` or beside the plugin host,
    /// and a program removed are refused.
    #[test]
    fn a_change_to_the_run_programs_is_refused_at_every_interval() {
        enum Act {
            Replace,
            Rewrite,
            Add,
            AddBelow,
            Remove,
            Chmod,
        }
        let acts = [
            ("a replaced worker", "kr-worker", Act::Replace),
            ("a replaced controller", "kr-controller", Act::Replace),
            ("a rewritten program", "kr-worker", Act::Rewrite),
            ("a file added to b/", "added", Act::Add),
            (
                "a file added below the plugin host",
                "kr-plugin-host",
                Act::AddBelow,
            ),
            ("a removed program", "kr-worker", Act::Remove),
            ("another mode", "kr-controller", Act::Chmod),
        ];
        for (label, name, act) in acts {
            let world = world("programs");
            let path = world.root.join("b").join(name);
            if !matches!(act, Act::Add | Act::AddBelow) {
                world.put(&path, b"program");
            }
            if matches!(act, Act::AddBelow) {
                world.put(&path.join("inside"), b"program");
            }
            let before = world.record();
            match act {
                Act::Replace => world.replace(&path, b"program"),
                Act::Rewrite => std::fs::write(&path, b"changed").expect("rewritten"),
                Act::Add => world.put(&path, b"added"),
                Act::AddBelow => world.put(&path.join("added"), b"added"),
                Act::Remove => std::fs::remove_file(&path).expect("removed"),
                Act::Chmod => {
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                        .expect("another mode")
                }
            }
            for interval in [KILL, LATER_KILL, ATTEMPT] {
                let refused = world.refused(&before, interval);
                assert!(
                    !refused.is_empty()
                        && refused.iter().all(|line| line.contains(
                            "the run's programs may not change: no name is added, and no \
                             program is changed, replaced or removed"
                        )),
                    "{label}, {interval:?}: {refused:#?}"
                );
            }
            world.clean();
        }
    }

    /// In the application directory a recorded entry that changed or is gone is refused, and a name
    /// the agent adds is not looked at.
    #[test]
    fn a_recorded_entry_of_the_application_directory_may_not_change_and_a_new_name_may_appear() {
        let world = world("application");
        let directory = world.root.join("h/.claude");
        world.put(&directory.join("recipe/settings.json"), b"recipe");
        world.put(&directory.join("kept"), b"kept");
        let before = world.record();
        world.put(&directory.join("projects/transcript"), b"the agent's own");
        world.put(&directory.join("recipe/added"), b"added");
        for interval in [KILL, LATER_KILL, ATTEMPT] {
            assert_eq!(world.refused(&before, interval), Vec::<String>::new());
        }
        let said = "an entry of the application directory that the record holds may not change; \
                    names added beside it are not looked at";
        std::fs::write(directory.join("recipe/settings.json"), b"changed").expect("rewritten");
        only(&world.refused(&before, KILL), said);
        world.replace(&directory.join("recipe/settings.json"), b"recipe");
        only(
            &world.refused(&before, ATTEMPT),
            "another object of the same kind",
        );
        std::fs::remove_file(directory.join("kept")).expect("removed");
        let refused = world.refused(&before, LATER_KILL);
        assert_eq!(refused.len(), 2, "{refused:#?}");
        assert!(
            refused.iter().all(|line| line.ends_with(said)),
            "{refused:#?}"
        );
        // Without an application directory at the record, one the agent makes is only added names.
        let world_without = self::world("application-absent");
        let before = world_without.record();
        world_without.put(
            &world_without.root.join("h/.claude/settings.json"),
            b"the agent's own",
        );
        assert_eq!(
            world_without.refused(&before, ATTEMPT),
            Vec::<String>::new()
        );
        world_without.clean();
        world.clean();
    }

    /// The clock floor may change its bytes, which its own check judges, and nothing else: a copy on
    /// a new inode, another mode, a removal and another kind are refused at every interval.
    #[test]
    fn the_clock_floor_may_change_its_bytes_and_nothing_else_at_every_interval() {
        enum Act {
            Rewrite,
            Replace,
            Chmod,
            Remove,
            Retype,
        }
        let said = "the clock floor stays the one file the record holds, with its owner and \
                    permission bits; its bytes are judged by the clock floor check";
        for (label, act) in [
            ("a rewrite", Act::Rewrite),
            ("a copy on a new inode", Act::Replace),
            ("another mode", Act::Chmod),
            ("a removal", Act::Remove),
            ("another kind", Act::Retype),
        ] {
            let world = world("floor");
            let floor = world.runtime("utc-floor");
            world.put(&floor, b"floor");
            let before = world.record();
            match act {
                Act::Rewrite => std::fs::write(&floor, b"floor, moved").expect("rewritten"),
                Act::Replace => world.replace(&floor, b"floor"),
                Act::Chmod => {
                    std::fs::set_permissions(&floor, std::fs::Permissions::from_mode(0o644))
                        .expect("readable");
                }
                Act::Remove => std::fs::remove_file(&floor).expect("removed"),
                Act::Retype => {
                    std::fs::remove_file(&floor).expect("removed");
                    std::fs::create_dir(&floor).expect("a directory");
                }
            }
            for interval in [KILL, LATER_KILL, ATTEMPT] {
                let refused = world.refused(&before, interval);
                if matches!(act, Act::Rewrite) {
                    assert_eq!(refused, Vec::<String>::new(), "{label}, {interval:?}");
                } else {
                    assert!(
                        refused.len() == 1 && refused[0].ends_with(said),
                        "{label}, {interval:?}: {refused:#?}"
                    );
                }
            }
            world.clean();
        }
    }

    /// Every row names its entry and the code that writes it.
    #[test]
    fn every_row_of_the_live_daemons_class_cites_its_writer() {
        let world = world("rows");
        let rows = daemon_rows(&world.layout);
        assert!(rows.len() > 30, "{} rows", rows.len());
        for row in &rows {
            assert!(!row.name.is_empty(), "{row:?}");
            assert!(
                row.cite.contains(".rs:"),
                "{} cites no line of the code that writes it: {}",
                row.name,
                row.cite
            );
        }
        world.clean();
    }
}
