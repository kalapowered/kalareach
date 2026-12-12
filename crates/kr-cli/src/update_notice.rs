//! The notice that a newer host release is out.
//!
//! A build that a tester cut makes holds the address of the update pointer. After a command that a
//! person ran at a terminal, `kr` reads that file at most once a day, in its own process and for no
//! more than two seconds, and prints one line when it names a release above the one that runs.
//! The record of the last read is a file that nothing decides an update by.
//!
//! No read happens before the person was told what it does, and only setup tells them: it prints
//! the words of [`telling`] and then writes the mark with [`mark_told`]. The notice itself never
//! tells and never writes the mark, so a host that was installed without setup reads nothing and
//! prints nothing. The configuration value `updates.check` set to `off`, and the variable
//! `KR_NO_UPDATE_CHECK`, each stop the daily read; `kr host update` reads the pointer when a person
//! runs it, whatever either says. A build that holds no address of the pointer reads nothing and
//! prints nothing.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_controller::service::net::platform_proxy::{PlatformSettings, System};
use kr_ipc::paths::HostPaths;
use kr_protocol::hostinfo::configuration::Loaded;
use kr_protocol::update::ReleaseName;
use serde::{Deserialize, Serialize};

use crate::update::pointer::{self, Locations, Standing};

/// The configuration key that turns the daily read off.
pub const CHECK_KEY: &str = "updates.check";

/// The environment variable that stops the daily read, when it is set to anything but nothing or
/// `0`.
pub const CHECK_VARIABLE: &str = "KR_NO_UPDATE_CHECK";

/// How long the notice may wait, from its start to its end: the machine's proxy settings and the
/// request stand under this one deadline. The making of the client between them is a plain call,
/// which the deadline can cut only at the next wait. What stands outside it is local and bounded:
/// reading the configuration document and the record (a file of at most 4 KiB), taking the
/// record's lock without waiting, and writing the record.
const LIMIT: Duration = Duration::from_secs(2);

/// How long a read is good for, in seconds.
const DAY: u64 = 24 * 60 * 60;

/// The folder of the state directory that holds what the notice remembers.
const FOLDER: &str = "update-notice";

/// The file that says the person was told what the read does.
const TOLD_FILE: &str = "told";

/// The file that holds the last read.
const LAST_FILE: &str = "last.json";

/// The file whose lock keeps two commands from asking for the same day's read.
const LOCK_FILE: &str = "last.lock";

/// The most a file of the folder may hold.
const FILE_LIMIT: u64 = 4096;

/// The last read of the pointer: when it was asked for, and what it said when it answered.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Last {
    /// When the pointer was last asked for, in seconds since 1970, whether it answered or not.
    pub(crate) asked: u64,
    /// The release the pointer named when it last answered.
    pub(crate) release: Option<String>,
    /// The sequence the pointer named when it last answered.
    pub(crate) sequence: Option<u64>,
}

kr_client::debug_as_name!(Last);

/// What setup tells the person before the first read: what it is, what it tells the site, and the
/// two ways to stop it. A build that holds no address of the pointer reads nothing and has nothing
/// to tell. This is the one text of the words; the notice never prints it.
#[must_use]
pub fn telling() -> Option<Vec<Shown>> {
    pointer::locations()?;
    Some(words())
}

/// The words that tell what the read does.
fn words() -> Vec<Shown> {
    vec![
        Shown::said(
            "Once a day kr reads one small file from the site that served its install script, to \
             say when a newer host release is out.",
        ),
        Shown::said(
            "The read tells that site the network address it comes from and the time of the \
             request. It sends no other identifier.",
        ),
        shown!(
            "To stop it, set {} to off in this host's configuration document, or set {}=1 in \
             the environment.",
            Shown::said(CHECK_KEY),
            Shown::said(CHECK_VARIABLE)
        ),
    ]
}

/// Records that the person was told, so that the first read may follow. Setup calls it once its
/// words were written with a checked write, and nothing else does.
///
/// # Errors
///
/// Returns the failure to write the record.
pub fn mark_told(state_root: &Path) -> kr_ipc::Result<()> {
    let folder = state_root.join(FOLDER);
    kr_ipc::paths::create_private_tree(state_root, &folder)?;
    kr_ipc::paths::write_owner_only_file(&folder.join(TOLD_FILE), b"told\n")
}

/// Whether the person was told.
pub(crate) fn was_told(paths: &HostPaths) -> bool {
    let file = paths.state_root().join(FOLDER).join(TOLD_FILE);
    matches!(
        kr_ipc::paths::read_owner_only_file(&file, FILE_LIMIT),
        Ok(Some(_))
    )
}

/// The last read, when there is one that this build wrote.
pub(crate) fn last_read(paths: &HostPaths) -> Option<Last> {
    let file = paths.state_root().join(FOLDER).join(LAST_FILE);
    let bytes = kr_ipc::paths::read_owner_only_file(&file, FILE_LIMIT).ok()??;
    serde_json::from_slice(&bytes).ok()
}

/// Keeps `last` as the record of the last read, by the notice's own writer, and says whether it
/// stands: for the cases of the doctor's line, which need the record of a read that named a release.
#[cfg(test)]
pub(crate) fn keep(paths: &HostPaths, last: &Last) -> bool {
    folder_of(paths).is_some_and(|folder| write_record(&folder, last))
}

/// The folder of the notice's files, made when it is not there.
fn folder_of(paths: &HostPaths) -> Option<PathBuf> {
    let folder = paths.state_root().join(FOLDER);
    kr_ipc::paths::create_private_tree(paths.state_root(), &folder).ok()?;
    Some(folder)
}

/// Writes the record of the last read, whole and in one step, and says whether it stands.
fn write_record(folder: &Path, last: &Last) -> bool {
    serde_json::to_vec(last).is_ok_and(|bytes| {
        kr_ipc::paths::write_owner_only_file(&folder.join(LAST_FILE), &bytes).is_ok()
    })
}

/// Whether the record asks for a read: it is not there or does not read, it is a day old, or it is
/// dated after `now`, as it is when the clock went back. A record that is dated after `now` makes
/// one read, which writes `now` into it, and the commands after that find it fresh.
fn is_due(kept: Option<&Last>, now: u64) -> bool {
    kept.is_none_or(|last| last.asked > now || now - last.asked >= DAY)
}

/// Takes the day's read, when one is due, before any request is made. Returns the record as it
/// stood, and the reservation when this command may read.
///
/// The record that says the time is written first, in one step, and under a lock that is taken
/// without waiting and held only while the record is read again and written: of two commands at
/// once one reserves and reads, and the other finds the lock held or the record fresh and makes no
/// request. The time that is compared and written is asked of the clock under the lock, so that a
/// command that began before another one reserved does not carry an earlier time than the record
/// it finds. A record that cannot be written, or a lock that cannot be taken, means no request.
fn reserve(paths: &HostPaths, clock: &dyn Fn() -> u64) -> (Last, Option<Last>) {
    let kept = last_read(paths);
    // Only to spare the files and the lock when the record is plainly fresh: nothing is written or
    // decided by this time.
    let early = clock();
    if !is_due(kept.as_ref(), early) {
        return (kept.unwrap_or_default(), None);
    }
    let stood = kept.unwrap_or_default();
    let Some(folder) = folder_of(paths) else {
        return (stood, None);
    };
    let Ok(lock) = kr_ipc::paths::open_lock_file(&folder.join(LOCK_FILE)) else {
        return (stood, None);
    };
    if lock.try_lock().is_err() {
        return (stood, None);
    }
    // Under the lock: the time is taken now, and a command that held the lock before may have
    // reserved the day already.
    let now = clock();
    let kept = last_read(paths);
    if !is_due(kept.as_ref(), now) {
        return (kept.unwrap_or_default(), None);
    }
    let stood = kept.unwrap_or_default();
    let reserved = Last {
        asked: now,
        ..stood.clone()
    };
    let written = write_record(&folder, &reserved);
    (stood, written.then_some(reserved))
}

/// Keeps the answer of the read in the record, and says whether it did. The record is written only
/// where it still holds the reservation that this command made: under the lock, taken without
/// waiting, so that a newer reservation, which this command's answer would replace with an older
/// one, is left as it is.
fn answer(paths: &HostPaths, reserved: &Last, answered: &Last) -> bool {
    let Some(folder) = folder_of(paths) else {
        return false;
    };
    let Ok(lock) = kr_ipc::paths::open_lock_file(&folder.join(LOCK_FILE)) else {
        return false;
    };
    if lock.try_lock().is_err() || last_read(paths).as_ref() != Some(reserved) {
        return false;
    }
    write_record(&folder, answered)
}

/// Whether the variable asks for no read: it is set to something, and the something is not `0`.
pub(crate) fn variable_stops(value: Option<&OsString>) -> bool {
    value.is_some_and(|value| !value.is_empty() && value != "0")
}

/// What the notice needs to know of the run it follows.
struct Facts {
    /// Whether a person sees the output: both standard output and standard error are terminals.
    at_a_terminal: bool,
    /// Whether the command's output belongs to a document or a protocol.
    claimed: bool,
    /// Whether the command says what it did itself, or is one that a program calls: the update, and
    /// the call that an agent's hook makes.
    own_words: bool,
    /// Whether the command is a setup run that took no step: it changed nothing, and the notice
    /// neither reads nor writes after it. Making the host's environment is a write.
    after_idle_setup: bool,
    /// What the variable that stops the daily read holds.
    variable: Option<OsString>,
    /// The clock: the seconds since 1970 at the moment it is asked. The time that a reservation
    /// compares and writes is asked of it under the record's lock, and never before.
    clock: Clock,
    /// Where the machine's proxy settings are read from, when the document asks for them.
    settings: Arc<dyn PlatformSettings>,
}

/// A source of the seconds since 1970.
type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// The seconds since 1970 at this moment, by the machine's clock.
fn wall_clock() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

impl Facts {
    /// What this process is.
    fn of_this_process() -> Self {
        let arguments: Vec<_> = std::env::args_os().skip(1).take(2).collect();
        Self {
            after_idle_setup: is_idle_setup(&arguments, SETUP_TOOK_A_STEP.load(Ordering::Relaxed)),
            ..Self::from_parts(
                &arguments,
                std::env::var_os(CHECK_VARIABLE),
                (crate::output::is_terminal(), crate::report::is_terminal()),
                crate::output::is_claimed(),
                Arc::new(wall_clock),
            )
        }
    }

    /// What a run is, from what a process says of itself: its first two arguments, the variable,
    /// whether standard output and standard error are terminals, whether a document or a protocol
    /// claims the output, and the clock.
    fn from_parts(
        arguments: &[OsString],
        variable: Option<OsString>,
        (output_is_terminal, report_is_terminal): (bool, bool),
        claimed: bool,
        clock: Clock,
    ) -> Self {
        let command = |first: &str, second: &str| {
            arguments.first().is_some_and(|word| word == first)
                && arguments.get(1).is_some_and(|word| word == second)
        };
        Self {
            at_a_terminal: output_is_terminal && report_is_terminal,
            claimed,
            own_words: command("host", "update") || command("agent", "hook"),
            after_idle_setup: false,
            variable,
            clock,
            settings: Arc::new(System),
        }
    }

    /// Whether the notice has nothing to do after this run.
    fn is_silent(&self) -> bool {
        !self.at_a_terminal
            || self.claimed
            || self.own_words
            || self.after_idle_setup
            || variable_stops(self.variable.as_ref())
    }
}

/// Whether a setup run took a step. Only `kr setup` sets it, once its run took one.
static SETUP_TOOK_A_STEP: AtomicBool = AtomicBool::new(false);

/// Says that this process's setup run took a step, so the notice may follow it.
pub fn setup_took_a_step() {
    SETUP_TOOK_A_STEP.store(true, Ordering::Relaxed);
}

/// Whether the command that `arguments` start is `kr setup` and its run took no step: a stop at the
/// Enter, a refusal, a course with nothing to do, or a line that was not accepted.
fn is_idle_setup(arguments: &[OsString], took_a_step: bool) -> bool {
    !took_a_step && arguments.first().is_some_and(|word| word == "setup")
}

/// Prints the notice, when there is one to print. Called once, after the command has ended.
pub fn show() {
    // The deadline starts here, before anything of the notice that can wait is made.
    let started = Instant::now();
    let Some(locations) = pointer::locations() else {
        return;
    };
    let facts = Facts::of_this_process();
    if facts.is_silent() {
        return;
    }
    let Ok(paths) = HostPaths::discover() else {
        return;
    };
    for line in after(&paths, &locations, &facts, started, &Standing::of_this_host) {
        crate::report::say(&line);
    }
}

/// Runs the notice for a run that is described and not observed, and says how many lines it said:
/// the notice's own steps with the facts given, for the cases that need the files it leaves made by
/// its own writer. The pointer is read at `address`, a loopback address; `terminals` says whether
/// standard output and standard error are terminals, and `now` is the second the run is at. The
/// person must have been told already.
#[doc(hidden)]
#[must_use]
pub fn run_described(paths: &HostPaths, address: &str, terminals: (bool, bool), now: u64) -> usize {
    let Some(locations) = Locations::new(address, address, true) else {
        return 0;
    };
    let facts = Facts::from_parts(&[], None, terminals, false, Arc::new(move || now));
    after(
        paths,
        &locations,
        &facts,
        Instant::now(),
        &Standing::of_this_host,
    )
    .len()
}

/// The lines the notice prints: the one line that says a newer release is out, or none. Nothing is
/// read or printed before the mark that setup writes stands. The read, when one is due, is made
/// here, in this process, and ends within the limit counted from `started`.
fn after(
    paths: &HostPaths,
    locations: &Locations,
    facts: &Facts,
    started: Instant,
    standing: &dyn Fn() -> Option<Standing>,
) -> Vec<Shown> {
    if facts.is_silent() {
        return Vec::new();
    }
    let Ok(environment) = crate::resolve::select(paths, None) else {
        return Vec::new();
    };
    let loaded = crate::doctor::configuration::load(&environment.paths);
    // A host whose `kr host update` does not take its release from the pointer has no use for what
    // the pointer says: the notice neither reads nor says anything there.
    if !pointer::takes_the_pointer(&loaded)
        || loaded
            .document
            .as_ref()
            .is_some_and(|document| !document.updates.check_is_on())
    {
        return Vec::new();
    }
    // Only setup tells the person, and it writes the mark after its words were written. Until the
    // mark stands the notice reads nothing and prints nothing.
    if !was_told(paths) {
        return Vec::new();
    }
    // A system that the pointer has no archive for is never told of a release, so nothing is read
    // there: this is settled before the day's read is reserved.
    let host = standing();
    if host.as_ref().is_some_and(|host| !host.has_an_archive()) {
        return Vec::new();
    }
    // The day's read is reserved before the request: the record says `now` first.
    let (mut last, reservation) = reserve(paths, facts.clock.as_ref());
    if let Some(reserved) = reservation {
        let named = read(
            locations,
            loaded,
            Arc::clone(&facts.settings),
            started + LIMIT,
        );
        last = Last {
            asked: reserved.asked,
            release: named
                .as_ref()
                .map(|(release, _)| release.as_str().to_owned())
                .or(last.release),
            sequence: named.map(|(_, sequence)| sequence).or(last.sequence),
        };
        // The answer is kept when it can be, and only over this command's own reservation: the
        // reservation already holds the day.
        answer(paths, &reserved, &last);
    }
    let named = last
        .release
        .as_deref()
        .and_then(|name| ReleaseName::new(name).ok());
    match (named, last.sequence, host) {
        (Some(release), Some(sequence), Some(host)) if host.worth_a_line(sequence) => {
            vec![shown!(
                "A newer KalaReach host is out ({}). Run: kr host update",
                crate::shown::release(&release)
            )]
        }
        _ => Vec::new(),
    }
}

/// Reads the pointer in this process, until `deadline` at the latest, and says the release and the
/// sequence it names. The machine's proxy settings and the request stand under the deadline; the
/// client is made between them by a plain call, which the deadline can cut only at the next wait.
fn read(
    locations: &Locations,
    loaded: Loaded,
    settings: Arc<dyn PlatformSettings>,
    deadline: Instant,
) -> Option<(ReleaseName, u64)> {
    let within = deadline.saturating_duration_since(Instant::now());
    if within.is_zero() {
        return None;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let named = runtime.block_on(async {
        let work = async {
            // The settings read blocks, so it runs on a thread of its own and is waited for here.
            let proxy = tokio::task::spawn_blocking(move || {
                crate::network::followed_proxy(settings.as_ref(), &loaded).ok()
            })
            .await
            .ok()??;
            let client = pointer::pointer_client(proxy.as_ref(), (within, within)).ok()?;
            pointer::fetch(&client, locations).await.ok()
        };
        tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), work)
            .await
            .ok()?
    });
    // A lookup that is still running is left to the end of the process, which is at hand.
    runtime.shutdown_background();
    named.map(|pointer| (pointer.release().clone(), pointer.sequence()))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Instant;

    use kr_controller::service::net::platform_proxy::{MacOsSettings, Raw, Reading};
    use kr_ipc::paths::{HostPaths, write_owner_only_file};
    use kr_protocol::hostinfo::configuration::{ConfigurationDocument, UpdateCheck, UpdatePolicy};
    use kr_protocol::scalars::Nullable;

    use super::*;
    use crate::update::pointer::standin::{Reply, Standin, join_within};

    const RELEASE: &str = "0.2.0+0123456789ab";

    /// A host in a folder of the case's own, with the configuration document `edit` makes.
    fn host(
        edit: impl FnOnce(&mut ConfigurationDocument),
    ) -> (kr_ipc::testing::TempHost, HostPaths) {
        let temp = kr_ipc::testing::TempHost::create();
        let paths = HostPaths::new(temp.root().join("r"), temp.root().join("s")).expect("roots");
        let environment = paths.environment(paths.open_environment_id().expect("an environment"));
        let mut document = ConfigurationDocument::empty();
        document.revision = 1;
        edit(&mut document);
        let path = crate::doctor::configuration::document_path(&environment);
        std::fs::create_dir_all(path.parent().expect("a directory")).expect("the state directory");
        write_owner_only_file(
            &path,
            kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
        )
        .expect("the document");
        (temp, paths)
    }

    /// The pointer for `RELEASE` at `sequence`, as the stand-in serves it, and the places that
    /// read it. Each case proves first that the address in use is its own loopback stand-in.
    fn served(standin: &Standin, sequence: u64) -> Locations {
        let address = standin.address("/tester/latest.json");
        let base = standin.address("/releases");
        assert!(address.starts_with("http://127.0.0.1:"), "{address}");
        assert!(base.starts_with("http://127.0.0.1:"), "{base}");
        let places = Locations::new(&address, &base, true).expect("places");
        let release = ReleaseName::new(RELEASE).expect("a release name");
        let entries: Vec<String> = [
            "aarch64-apple-darwin",
            "x86_64-apple-darwin",
            "aarch64-unknown-linux-gnu",
            "x86_64-unknown-linux-gnu",
        ]
        .iter()
        .map(|target| {
            format!(
                r#""{target}": {{"url": "{}", "length": 10, "sha256": "{}"}}"#,
                places.archive_address(target, &release),
                "ab".repeat(32)
            )
        })
        .collect();
        let body = format!(
            r#"{{"schema": 1, "release": "{RELEASE}", "sequence": {sequence}, "targets": {{{}}}}}"#,
            entries.join(", ")
        );
        standin.reply("/tester/latest.json", Reply::Body(body.into_bytes()));
        places
    }

    /// The process numbers of the children that the calling thread made and that still run, as the
    /// kernel lists them, where it does (Linux); nothing elsewhere.
    fn own_children() -> Option<String> {
        if cfg!(target_os = "linux") {
            std::fs::read_to_string("/proc/thread-self/children").ok()
        } else {
            None
        }
    }

    /// A host that runs the release of `running` and rolled back from none, on a target that the
    /// pointer lists.
    fn standing(running: u64) -> Option<Standing> {
        Some(Standing {
            running,
            rolled_back_from: None,
            target: "x86_64-unknown-linux-gnu",
        })
    }

    /// Machine settings that name no proxy.
    struct Direct;

    impl PlatformSettings for Direct {
        fn read(&self) -> Reading {
            Reading::NotRead
        }
    }

    /// Machine settings whose store does not answer for four seconds.
    struct Blocked;

    impl PlatformSettings for Blocked {
        fn read(&self) -> Reading {
            std::thread::sleep(Duration::from_secs(4));
            Reading::NotRead
        }
    }

    /// Machine settings that name no proxy, after a third of a second, and say that the read ended.
    struct Slow(Arc<AtomicBool>);

    impl PlatformSettings for Slow {
        fn read(&self) -> Reading {
            std::thread::sleep(Duration::from_millis(300));
            self.0.store(true, Ordering::SeqCst);
            Reading::Read(Raw::MacOs(MacOsSettings::default()))
        }
    }

    /// A run at a terminal, on `now`, that nothing stops.
    fn at_a_terminal(now: u64) -> Facts {
        Facts {
            at_a_terminal: true,
            claimed: false,
            own_words: false,
            after_idle_setup: false,
            variable: None,
            clock: Arc::new(move || now),
            settings: Arc::new(Direct),
        }
    }

    fn told(paths: &HostPaths) {
        mark_told(paths.state_root()).expect("the record");
    }

    /// Waits, for 30 seconds at most, until the record's lock can be taken, and gives it back with
    /// an unlock. A lock belongs to the open file description, so a child that another case's
    /// thread forked while an earlier command held it keeps a copy of that lock until the child
    /// runs a program or ends: the wait is for every copy to go. The unlock gives back this
    /// helper's own lock, so that a child forked while the helper holds it takes no lasting copy.
    /// Under load that wait can be long.
    fn until_no_copy_of_the_lock_stands(paths: &HostPaths) {
        let file = folder_of(paths).expect("the folder").join(LOCK_FILE);
        let began = Instant::now();
        loop {
            let lock = kr_ipc::paths::open_lock_file(&file).expect("the lock file opens");
            if lock.try_lock().is_ok() {
                lock.unlock().expect("the lock is given back");
                return;
            }
            assert!(
                began.elapsed() < Duration::from_secs(30),
                "the record's lock stayed held"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// One run at a terminal that a person was told about, with the configuration document `edit`
    /// makes and the facts `change` sets: how many lines it said, and how many requests its own
    /// listener on a loopback port took.
    fn lines_and_requests(
        edit: impl FnOnce(&mut ConfigurationDocument),
        change: impl FnOnce(&mut Facts),
    ) -> (usize, usize) {
        let standin = Standin::start();
        let places = served(&standin, 5);
        let (_temp, paths) = host(edit);
        told(&paths);
        let mut facts = at_a_terminal(1_000);
        change(&mut facts);
        let began = Instant::now();
        let lines = after(&paths, &places, &facts, began, &|| standing(1));
        (lines.len(), standin.requests().len())
    }

    /// KR-REQ-26.09: no read happens before the person was told, and only setup tells. With no mark
    /// a run at a terminal that nothing else stops asks the site for nothing, prints nothing and
    /// writes no mark; the same run with the mark reads.
    #[test]
    fn nothing_is_read_before_the_person_was_told() {
        let standin = Standin::start();
        let places = served(&standin, 5);
        let (_temp, paths) = host(|_| {});

        let first = after(
            &paths,
            &places,
            &at_a_terminal(1_000),
            Instant::now(),
            &|| standing(1),
        );
        assert_eq!(first.len(), 0, "the notice does not tell");
        assert_eq!(
            standin.requests().len(),
            0,
            "no read before the person was told: {:?}",
            standin.requests()
        );
        assert!(!was_told(&paths), "the notice writes no mark");

        told(&paths);
        let second = after(
            &paths,
            &places,
            &at_a_terminal(1_001),
            Instant::now(),
            &|| standing(1),
        );
        assert_eq!(standin.requests(), vec!["/tester/latest.json".to_owned()]);
        assert_eq!(second.len(), 1, "a newer release is out: one line");
    }

    /// A setup run that took no step is followed by nothing of the notice: where the person was told
    /// already, it still reads nothing, writes no record and makes no environment. The run that took
    /// a step is followed, and reads.
    #[test]
    fn nothing_follows_a_setup_run_that_took_no_step() {
        let setup = [OsString::from("setup")];
        let standin = Standin::start();
        let places = served(&standin, 5);
        let (_temp, paths) = host(|_| {});
        told(&paths);

        let idle = Facts {
            after_idle_setup: is_idle_setup(&setup, false),
            ..at_a_terminal(1_000)
        };
        let lines = after(&paths, &places, &idle, Instant::now(), &|| standing(1));
        assert_eq!(lines.len(), 0);
        assert!(standin.requests().is_empty(), "{:?}", standin.requests());
        assert!(
            last_read(&paths).is_none(),
            "no record of a read was written"
        );

        let stepped = Facts {
            after_idle_setup: is_idle_setup(&setup, true),
            ..at_a_terminal(1_001)
        };
        let lines = after(&paths, &places, &stepped, Instant::now(), &|| standing(1));
        assert_eq!(standin.requests(), vec!["/tester/latest.json".to_owned()]);
        assert_eq!(lines.len(), 1, "a newer release is out: one line");
    }

    /// Only `kr setup` is held to the rule: any other command, and a line with no words, is not an
    /// idle setup run.
    #[test]
    fn only_a_setup_command_can_be_an_idle_setup_run() {
        let words = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(is_idle_setup(&words(&["setup", "--yes"]), false));
        assert!(!is_idle_setup(&words(&["setup", "--yes"]), true));
        assert!(!is_idle_setup(&words(&["host", "setup"]), false));
        assert!(!is_idle_setup(&words(&[]), false));
    }

    /// KR-REQ-26.09: the configuration value `off` and the variable each stop the daily read, and so
    /// does a run that is not at a terminal or whose output belongs to a document.
    #[test]
    fn the_value_and_the_variable_each_stop_the_daily_read() {
        let (lines, requests) = lines_and_requests(|_| {}, |_| {});
        assert_eq!(
            requests, 1,
            "with neither set the run reads the pointer once"
        );
        assert_eq!(lines, 1, "a newer release is out: one line");

        let (lines, requests) = lines_and_requests(
            |document| document.updates.check = Nullable::some(UpdateCheck::Off),
            |_| {},
        );
        assert_eq!(requests, 0, "the value off: the listener took a request");
        assert_eq!(lines, 0, "the value off: the run said something");

        let (lines, requests) =
            lines_and_requests(|_| {}, |facts| facts.variable = Some(OsString::from("1")));
        assert_eq!(requests, 0, "the variable: the listener took a request");
        assert_eq!(lines, 0, "the variable: the run said something");

        let (lines, requests) = lines_and_requests(|_| {}, |facts| facts.at_a_terminal = false);
        assert_eq!(requests, 0, "no terminal: the listener took a request");
        assert_eq!(lines, 0, "no terminal: the run said something");

        let (lines, requests) = lines_and_requests(|_| {}, |facts| facts.claimed = true);
        assert_eq!(
            requests, 0,
            "a document claims the output: the listener took a request"
        );
        assert_eq!(
            lines, 0,
            "a document claims the output: the run said something"
        );

        assert!(!variable_stops(None));
        assert!(!variable_stops(Some(&OsString::from("0"))));
        assert!(!variable_stops(Some(&OsString::new())));
        assert!(variable_stops(Some(&OsString::from("1"))));
    }

    /// KR-REQ-26.14: the variable that stops the daily read is among those this build reads
    /// outside the precedence, under the name the notice reads, so `kr doctor` says so.
    #[test]
    fn the_variable_that_stops_the_daily_read_is_named_among_those_read_outside_the_precedence() {
        let entry = kr_protocol::hostinfo::configuration::UNGOVERNED
            .iter()
            .find(|entry| entry.variable == CHECK_VARIABLE)
            .expect("the variable is named in the table");
        assert!(!entry.locates, "it decides no location");
    }

    /// KR-REQ-26.09: a kept configuration document of version 6 whose `updates` section has no
    /// `check` member, as every document written before the member existed, reads, and the read of
    /// the pointer follows the default: it is made once the person was told.
    #[test]
    fn a_kept_document_whose_updates_section_has_no_check_member_reads_by_default() {
        let standin = Standin::start();
        let places = served(&standin, 5);
        let (_temp, paths) = host(|document| {
            document.updates.policy = Nullable::some(UpdatePolicy::Manual);
        });
        let environment = paths.environment(paths.open_environment_id().expect("an environment"));
        let path = crate::doctor::configuration::document_path(&environment);
        let mut kept: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("the document"))
                .expect("a document");
        assert_eq!(
            kept["version"], 6,
            "a document of the version this release writes"
        );
        let updates = kept["updates"]
            .as_object_mut()
            .expect("the updates section");
        updates.remove("check");
        assert!(
            !updates.contains_key("check"),
            "the section is as it was before the member"
        );
        write_owner_only_file(&path, kept.to_string().as_bytes()).expect("the document");

        let loaded = crate::doctor::configuration::load(&environment);
        assert!(!loaded.fails_closed(), "the document reads");
        let document = loaded.document.expect("a document");
        assert_eq!(document.updates.policy(), Some(UpdatePolicy::Manual));
        assert!(
            document.updates.check_is_on(),
            "no member is the default, which is a read once a day"
        );

        told(&paths);
        let lines = after(
            &paths,
            &places,
            &at_a_terminal(1_000),
            Instant::now(),
            &|| standing(1),
        );
        assert_eq!(standin.requests(), vec!["/tester/latest.json".to_owned()]);
        assert_eq!(lines.len(), 1, "a newer release is out: one line");
    }

    /// KR-REQ-26.09: the pointer is read once a day, and the line says a release above the one that
    /// runs and nothing for one that is not above it.
    #[test]
    fn the_pointer_is_read_once_a_day_and_a_line_says_a_newer_release() {
        let standin = Standin::start();
        let places = served(&standin, 5);
        let (_temp, paths) = host(|_| {});
        told(&paths);

        let lines = after(
            &paths,
            &places,
            &at_a_terminal(10_000),
            Instant::now(),
            &|| standing(1),
        );
        assert_eq!(lines.len(), 1);
        let again = after(
            &paths,
            &places,
            &at_a_terminal(10_000 + DAY - 1),
            Instant::now(),
            &|| standing(1),
        );
        assert_eq!(again.len(), 1, "the cache still says it");
        assert_eq!(standin.requests().len(), 1, "one read in a day");
        until_no_copy_of_the_lock_stands(&paths);
        let next_day = after(
            &paths,
            &places,
            &at_a_terminal(10_000 + DAY),
            Instant::now(),
            &|| standing(5),
        );
        assert!(next_day.is_empty(), "the release that runs is the newest");
        assert_eq!(standin.requests().len(), 2, "one more read a day later");
    }

    /// KR-REQ-26.09: the read is made in this process and ends in about two seconds against a server
    /// that never answers: the call comes back after at least 1.5 and less than 3 seconds. It is
    /// done when the call returns: the settings reader has ended, the request has been made and the
    /// record is written.
    #[test]
    fn the_read_ends_inside_two_seconds_and_is_not_detached() {
        let standin = Standin::start();
        let places = served(&standin, 5);
        standin.reply("/tester/latest.json", Reply::Silent);
        let (_temp, paths) = host(|document| {
            document.network.platform_proxy = Nullable::some(true);
        });
        told(&paths);

        let (done, ended) = std::sync::mpsc::channel();
        let case_paths = paths.clone();
        let flag = Arc::new(AtomicBool::new(false));
        let reader = Arc::clone(&flag);
        let started = Instant::now();
        std::thread::spawn(move || {
            let before = own_children();
            let mut facts = at_a_terminal(10_000);
            facts.settings = Arc::new(Slow(reader));
            let lines = after(&case_paths, &places, &facts, Instant::now(), &|| {
                standing(1)
            });
            let at_return = flag.load(Ordering::SeqCst);
            let _ = done.send((lines.len(), before, own_children(), at_return));
        });
        let received = ended.recv_timeout(Duration::from_secs(8));
        let waited = started.elapsed();
        let (lines, before, children, reader_ended) =
            received.expect("the read ended within the case's own bound");
        assert!(
            reader_ended,
            "the call came back after {waited:?} with the settings reader still running"
        );
        assert!(waited < Duration::from_secs(3), "the read took {waited:?}");
        assert!(
            waited >= Duration::from_millis(1500),
            "the call came back after {waited:?}, before a read of a silent server could have ended"
        );
        assert_eq!(lines, 0, "a silent server names no release");
        // Never detached: the thread that made the read has no child process when the read is over,
        // as it had none before. Only Linux says which children one thread made; where the kernel
        // does not say, the check is not made.
        for (when, listed) in [("before", before), ("after", children)] {
            if let Some(listed) = listed {
                assert_eq!(listed.trim(), "", "a child process stood {when} the read");
            }
        }
        assert_eq!(
            standin.requests().len(),
            1,
            "the request had been made when the call returned"
        );
        let last = last_read(&paths).expect("the record had been written when the call returned");
        assert_eq!(last.asked, 10_000);
        assert_eq!(last.release, None);
    }

    /// KR-REQ-26.09: the day's read is reserved before the request. A record that cannot be written
    /// gives no request, in this command or in the next ones, and no line.
    #[test]
    fn a_record_that_cannot_be_written_means_no_request() {
        let standin = Standin::start();
        let places = served(&standin, 5);
        let (_temp, paths) = host(|_| {});
        told(&paths);
        // A directory stands where the record goes, so that no record can be put there.
        let folder = paths.state_root().join(FOLDER);
        std::fs::create_dir_all(folder.join(LAST_FILE)).expect("a directory in the record's place");

        for now in [1_000, 1_001, 1_000 + DAY + 5] {
            let lines = after(
                &paths,
                &places,
                &at_a_terminal(now),
                Instant::now(),
                &|| standing(1),
            );
            assert_eq!(lines.len(), 0, "a run at {now} said something");
            assert_eq!(
                standin.requests().len(),
                0,
                "a run at {now} made a request: {:?}",
                standin.requests()
            );
        }
    }

    /// KR-REQ-26.09: of several commands that run at once, one asks for the day's read. The pointer's
    /// answer is held until the three commands that make no request have ended, so that none of
    /// them holds the record's lock when the answer is written: a command that finds the lock held
    /// leaves an answer unwritten, and the case does not depend on which one gets there first.
    #[test]
    fn commands_at_once_make_one_request() {
        let standin = Standin::start();
        let places = served(&standin, 5);
        let gate = standin.hold("/tester/latest.json");
        let (_temp, paths) = host(|_| {});
        told(&paths);

        // The four runs start together when the flag is set; none waits for it longer than the bound.
        // Each says on the channel that it has ended.
        let go = Arc::new(AtomicBool::new(false));
        let (ended, ends) = std::sync::mpsc::channel();
        let runs: Vec<_> = (0..4)
            .map(|_| {
                let (paths, places, go, ended) = (
                    paths.clone(),
                    places.clone(),
                    Arc::clone(&go),
                    ended.clone(),
                );
                std::thread::spawn(move || {
                    let waiting = Instant::now();
                    while !go.load(Ordering::SeqCst) && waiting.elapsed() < Duration::from_secs(5) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    let said = after(
                        &paths,
                        &places,
                        &at_a_terminal(10_000),
                        Instant::now(),
                        &|| standing(1),
                    )
                    .len();
                    let _ = ended.send(());
                    said
                })
            })
            .collect();
        drop(ended);
        go.store(true, Ordering::SeqCst);
        // The three that make no request end at once; the fourth waits for the held answer. The
        // answer is let go when three have ended, or when no more end inside the bound, so that no
        // run waits for it past its own limit.
        let mut ended_without_a_request = 0;
        while ended_without_a_request < 3 && ends.recv_timeout(Duration::from_secs(5)).is_ok() {
            ended_without_a_request += 1;
        }
        gate.store(true, Ordering::SeqCst);
        let said: Vec<usize> = runs
            .into_iter()
            .map(|run| {
                join_within(run, Duration::from_secs(20))
                    .expect("a run ended inside its bound")
                    .expect("a run")
            })
            .collect();
        let requests = standin.requests();
        assert_eq!(
            requests.len(),
            1,
            "four commands at once made {} requests: {requests:?}",
            requests.len()
        );
        assert_eq!(
            ended_without_a_request, 3,
            "three of the four commands end before the answer comes"
        );
        assert_eq!(said.len(), 4);
        let last = last_read(&paths).expect("the record");
        assert_eq!(last.asked, 10_000);
        assert_eq!(last.sequence, Some(5));
    }

    /// KR-REQ-26.09: a command that finds the record's lock held by another command reserves
    /// nothing and makes no request, and the record is as it was.
    #[test]
    fn a_command_that_finds_the_record_lock_held_reserves_nothing_and_asks_nothing() {
        let standin = Standin::start();
        let places = served(&standin, 5);
        let (_temp, paths) = host(|_| {});
        told(&paths);
        // A record a day old, so that a read is due.
        let old = Last {
            asked: 1_000,
            ..Last::default()
        };
        assert!(keep(&paths, &old), "the record is kept");
        let folder = paths.state_root().join(FOLDER);
        let before = std::fs::read(folder.join(LAST_FILE)).expect("the record");
        // The lock is held by a handle of the case's own, as another command would hold it.
        let lock = kr_ipc::paths::open_lock_file(&folder.join(LOCK_FILE)).expect("the lock file");
        lock.try_lock().expect("the case takes the lock first");
        let now = 1_000 + DAY + 5;

        let (stood, reservation) = reserve(&paths, &|| now);
        assert!(
            reservation.is_none(),
            "a reservation was given while another command held the lock"
        );
        assert!(stood == old, "the record as it stood");
        let lines = after(
            &paths,
            &places,
            &at_a_terminal(now),
            Instant::now(),
            &|| standing(1),
        );
        assert_eq!(lines.len(), 0, "the held command said something");
        assert_eq!(
            standin.requests().len(),
            0,
            "a request was made while another command held the lock: {:?}",
            standin.requests()
        );
        assert_eq!(
            std::fs::read(folder.join(LAST_FILE)).expect("the record"),
            before,
            "the record changed under a lock that another command held"
        );
    }

    /// KR-REQ-26.09: bytes that are no record count as no record: the command reserves the day and
    /// writes the reservation, and its one request is made.
    #[test]
    fn a_record_that_does_not_parse_counts_as_no_record() {
        let standin = Standin::start();
        let places = served(&standin, 5);
        let (_temp, paths) = host(|_| {});
        told(&paths);
        let folder = folder_of(&paths).expect("the notice's folder");
        let bytes_that_are_no_record = || {
            write_owner_only_file(&folder.join(LAST_FILE), b"this is not a record")
                .expect("bytes that are no record");
            assert!(
                last_read(&paths).is_none(),
                "the control: the bytes do not read as a record"
            );
        };

        bytes_that_are_no_record();
        let (stood, reservation) = reserve(&paths, &|| 10_000);
        assert!(stood == Last::default(), "the bytes count as no record");
        let reserved = reservation.expect("the day is reserved");
        assert_eq!(reserved.asked, 10_000);
        assert!(
            last_read(&paths).is_some_and(|written| written == reserved),
            "the reservation is written, and the record reads afterwards"
        );

        bytes_that_are_no_record();
        until_no_copy_of_the_lock_stands(&paths);
        let lines = after(
            &paths,
            &places,
            &at_a_terminal(10_000),
            Instant::now(),
            &|| standing(1),
        );
        assert_eq!(standin.requests().len(), 1, "one request is made");
        assert_eq!(lines.len(), 1, "a newer release is out: one line");
        let last = last_read(&paths).expect("the record reads afterwards");
        assert_eq!(last.asked, 10_000);
        assert_eq!(last.sequence, Some(5));
    }

    /// KR-REQ-26.09: the time that a reservation compares and writes is taken under the lock. A
    /// command that looked at the clock before another one reserved, and reserves after it, finds
    /// the record dated no later than its own time, and makes no request.
    #[test]
    fn a_command_that_began_earlier_and_reserves_later_makes_no_request() {
        let standin = Standin::start();
        let places = served(&standin, 5);
        let (_temp, paths) = host(|_| {});
        told(&paths);

        // The first command's first look at the clock, before it holds the lock, is when another
        // command runs through at the second after: that one reserves and reads. The first
        // command's own time under the lock is that second too. No copy of the other command's
        // lock may stand when the first one takes it without waiting.
        let calls = Arc::new(AtomicUsize::new(0));
        let clock = {
            let (paths, places, calls) = (paths.clone(), places.clone(), Arc::clone(&calls));
            move || {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    after(
                        &paths,
                        &places,
                        &at_a_terminal(1_001),
                        Instant::now(),
                        &|| standing(1),
                    );
                    until_no_copy_of_the_lock_stands(&paths);
                    1_000
                } else {
                    1_001
                }
            }
        };
        let mut first = at_a_terminal(1_000);
        first.clock = Arc::new(clock);
        let lines = after(&paths, &places, &first, Instant::now(), &|| standing(1));

        assert_eq!(
            standin.requests().len(),
            1,
            "two commands, the later one began first: {:?}",
            standin.requests()
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "the time was looked at before the lock and again under it"
        );
        assert_eq!(last_read(&paths).expect("the record").asked, 1_001);
        assert_eq!(
            lines.len(),
            1,
            "the line comes from the other command's record"
        );
    }

    /// KR-REQ-26.09: an answer is kept only over the reservation of the command that made the read:
    /// one that comes after a newer reservation changes nothing.
    #[test]
    fn an_answer_that_comes_after_a_newer_reservation_changes_nothing() {
        let (_temp, paths) = host(|_| {});
        told(&paths);
        let (_, first) = reserve(&paths, &|| 1_000);
        let first = first.expect("the first command reserves the day");
        // A day later another command reserves, while the first one's answer is not in yet.
        until_no_copy_of_the_lock_stands(&paths);
        let (_, newer) = reserve(&paths, &|| 1_000 + DAY);
        let newer = newer.expect("a day later a command reserves");
        let named = |asked| Last {
            asked,
            release: Some(RELEASE.to_owned()),
            sequence: Some(5),
        };

        until_no_copy_of_the_lock_stands(&paths);
        assert!(
            !answer(&paths, &first, &named(1_000)),
            "an answer over a newer reservation is not kept"
        );
        assert_eq!(
            last_read(&paths),
            Some(newer.clone()),
            "the newer reservation stands"
        );
        // The control: an answer over its own reservation is kept.
        until_no_copy_of_the_lock_stands(&paths);
        assert!(answer(&paths, &newer, &named(newer.asked)));
        assert_eq!(last_read(&paths), Some(named(newer.asked)));
    }

    /// KR-REQ-26.09: a clock that went back, so that the record is dated after the present, makes
    /// one read, and the record then says the present time: the next command makes none.
    #[test]
    fn a_clock_that_went_back_makes_one_read_and_not_one_for_every_command() {
        let standin = Standin::start();
        let places = served(&standin, 5);
        let (_temp, paths) = host(|_| {});
        told(&paths);
        let folder = folder_of(&paths).expect("the folder");
        let ahead = Last {
            asked: 9_000_000,
            release: None,
            sequence: None,
        };
        assert!(write_record(&folder, &ahead), "the record is written");

        for now in [1_000, 1_001, 1_002] {
            after(
                &paths,
                &places,
                &at_a_terminal(now),
                Instant::now(),
                &|| standing(1),
            );
        }
        assert_eq!(
            standin.requests().len(),
            1,
            "one read for the record that is ahead: {:?}",
            standin.requests()
        );
        assert_eq!(last_read(&paths).expect("the record").asked, 1_000);
    }

    /// KR-REQ-26.09: what the notice is silent for, from what a process says of itself: the
    /// variable, each standard stream that is not a terminal, an output that a document or a
    /// protocol claims, the update command and the call that an agent's hook makes. A command at two
    /// terminals with none of these is not silent.
    #[test]
    fn the_notice_is_silent_for_what_a_process_says_of_itself() {
        let run =
            |arguments: &[&str], variable: Option<&str>, terminals: (bool, bool), claimed: bool| {
                let arguments: Vec<OsString> = arguments.iter().map(OsString::from).collect();
                Facts::from_parts(
                    &arguments,
                    variable.map(OsString::from),
                    terminals,
                    claimed,
                    Arc::new(|| 1_000),
                )
            };
        let status = ["host", "status"];
        assert!(
            !run(&status, None, (true, true), false).is_silent(),
            "the control"
        );
        assert!(!run(&[], None, (true, true), false).is_silent());
        assert!(!run(&["agent", "status"], None, (true, true), false).is_silent());
        assert!(!run(&["host", "hook"], None, (true, true), false).is_silent());
        assert!(!run(&status, Some("0"), (true, true), false).is_silent());
        assert!(!run(&status, Some(""), (true, true), false).is_silent());
        assert!(
            run(&status, Some("1"), (true, true), false).is_silent(),
            "the variable"
        );
        assert!(
            run(&status, None, (false, true), false).is_silent(),
            "standard output is not a terminal"
        );
        assert!(
            run(&status, None, (true, false), false).is_silent(),
            "standard error is not a terminal"
        );
        assert!(
            run(&status, None, (true, true), true).is_silent(),
            "a document or a protocol claims the output"
        );
        assert!(
            run(&["host", "update", "--check"], None, (true, true), false).is_silent(),
            "the update command"
        );
        assert!(
            run(&["agent", "hook", "codex"], None, (true, true), false).is_silent(),
            "the agent's hook command"
        );
    }

    /// KR-REQ-26.09: nothing is read, and no line comes, where `kr host update` does not take its
    /// release from the pointer (an update channel is named) or the pointer has no archive for this
    /// target. A host that rolled back reads, and the line never names a release at or below the one
    /// it left.
    #[test]
    fn the_line_comes_only_where_the_pointer_serves_this_host_and_the_release_is_new() {
        let run = |edit: &dyn Fn(&mut ConfigurationDocument), stands: Standing| {
            let standin = Standin::start();
            let places = served(&standin, 5);
            let (_temp, paths) = host(|document| edit(document));
            told(&paths);
            let lines = after(
                &paths,
                &places,
                &at_a_terminal(1_000),
                Instant::now(),
                &|| Some(stands.clone()),
            );
            (lines.len(), standin.requests().len())
        };
        let plain = |running, rolled_back_from| Standing {
            running,
            rolled_back_from,
            target: "x86_64-unknown-linux-gnu",
        };

        assert_eq!(run(&|_| {}, plain(1, None)), (1, 1), "the control");

        let channel = |document: &mut ConfigurationDocument| {
            document.updates.source = Nullable::some("https://channel.example/".to_owned());
        };
        assert_eq!(
            run(&channel, plain(1, None)),
            (0, 0),
            "an update channel is named: no line, and no read"
        );

        let elsewhere = Standing {
            running: 1,
            rolled_back_from: None,
            target: "x86_64-pc-windows-msvc",
        };
        assert_eq!(
            run(&|_| {}, elsewhere),
            (0, 0),
            "the pointer has no archive for this target: no line, and no read"
        );

        // A host that rolled back still reads, as `kr host update` run by hand would take the
        // release; only the line is held back, at and below the release it left.
        assert_eq!(
            run(&|_| {}, plain(1, Some(5))),
            (0, 1),
            "at the release left: a read, no line"
        );
        assert_eq!(
            run(&|_| {}, plain(1, Some(6))),
            (0, 1),
            "below it: a read, no line"
        );
        assert_eq!(
            run(&|_| {}, plain(1, Some(4))),
            (1, 1),
            "above it: a read and a line"
        );
    }

    /// KR-REQ-26.09: the machine's proxy settings stand under the deadline too: a store that does
    /// not answer for four seconds costs the notice about two (the call comes back after at least
    /// 1.5 and less than 3 seconds), and no request is made.
    #[test]
    fn a_settings_store_that_does_not_answer_ends_at_the_deadline() {
        let standin = Standin::start();
        let places = served(&standin, 5);
        let (_temp, paths) = host(|document| {
            document.network.platform_proxy = Nullable::some(true);
        });
        told(&paths);

        let (done, ended) = std::sync::mpsc::channel();
        let case_paths = paths.clone();
        let started = Instant::now();
        std::thread::spawn(move || {
            let mut facts = at_a_terminal(10_000);
            facts.settings = Arc::new(Blocked);
            let lines = after(&case_paths, &places, &facts, Instant::now(), &|| {
                standing(1)
            });
            let _ = done.send(lines.len());
        });
        let received = ended.recv_timeout(Duration::from_secs(8));
        let waited = started.elapsed();
        assert!(
            waited < Duration::from_secs(3),
            "the notice took {waited:?}"
        );
        assert!(
            waited >= Duration::from_millis(1500),
            "the notice came back after {waited:?}, before the deadline"
        );
        assert_eq!(received.expect("the notice ended"), 0);
        assert_eq!(standin.requests().len(), 0, "no request was made");
        assert_eq!(last_read(&paths).expect("the record").asked, 10_000);
    }
}
