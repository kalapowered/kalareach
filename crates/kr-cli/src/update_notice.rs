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
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kr_client::ProxyUrl;
use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::paths::HostPaths;
use kr_protocol::update::ReleaseName;
use serde::{Deserialize, Serialize};

use crate::update::pointer::{self, Locations};

/// The configuration key that turns the daily read off.
pub const CHECK_KEY: &str = "updates.check";

/// The environment variable that stops the daily read, when it is set to anything but nothing or
/// `0`.
pub const CHECK_VARIABLE: &str = "KR_NO_UPDATE_CHECK";

/// How long a read may take, from the start of the notice to its end.
const LIMIT: Duration = Duration::from_secs(2);

/// How long a read is good for, in seconds.
const DAY: u64 = 24 * 60 * 60;

/// The folder of the state directory that holds what the notice remembers.
const FOLDER: &str = "update-notice";

/// The file that says the person was told what the read does.
const TOLD_FILE: &str = "told";

/// The file that holds the last read.
const LAST_FILE: &str = "last.json";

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
pub fn mark_told(paths: &HostPaths) -> kr_ipc::Result<()> {
    let folder = paths.state_root().join(FOLDER);
    kr_ipc::paths::create_private_tree(paths.state_root(), &folder)?;
    kr_ipc::paths::write_owner_only_file(&folder.join(TOLD_FILE), b"told\n")
}

/// Whether the person was told.
fn was_told(paths: &HostPaths) -> bool {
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

/// Remembers the last read. A record that cannot be written costs one more read the next time.
fn remember(paths: &HostPaths, last: &Last) {
    let folder = paths.state_root().join(FOLDER);
    let Ok(bytes) = serde_json::to_vec(last) else {
        return;
    };
    if kr_ipc::paths::create_private_tree(paths.state_root(), &folder).is_ok() {
        let _ = kr_ipc::paths::write_owner_only_file(&folder.join(LAST_FILE), &bytes);
    }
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
    /// Whether the command is the update itself, which says what it did.
    is_the_update: bool,
    /// What the variable that stops every read holds.
    variable: Option<OsString>,
    /// The seconds since 1970 at this moment.
    now: u64,
}

impl Facts {
    /// What this process is.
    fn of_this_process() -> Self {
        let arguments: Vec<_> = std::env::args_os().skip(1).take(2).collect();
        Self {
            at_a_terminal: crate::output::is_terminal() && crate::report::is_terminal(),
            claimed: crate::output::is_claimed(),
            is_the_update: arguments.first().is_some_and(|word| word == "host")
                && arguments.get(1).is_some_and(|word| word == "update"),
            variable: std::env::var_os(CHECK_VARIABLE),
            now: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs()),
        }
    }

    /// Whether the notice has nothing to do after this run.
    fn is_silent(&self) -> bool {
        !self.at_a_terminal
            || self.claimed
            || self.is_the_update
            || variable_stops(self.variable.as_ref())
    }
}

/// Prints the notice, when there is one to print. Called once, after the command has ended.
pub fn show() {
    let Some(locations) = pointer::locations() else {
        return;
    };
    let started = Instant::now();
    let facts = Facts::of_this_process();
    if facts.is_silent() {
        return;
    }
    let Ok(paths) = HostPaths::discover() else {
        return;
    };
    for line in after(
        &paths,
        &locations,
        &facts,
        started,
        &pointer::running_sequence,
    ) {
        crate::report::say(&line);
    }
}

/// The lines the notice prints: the one line that says a newer release is out, or none. Nothing is
/// read or printed before the mark that setup writes stands. The read, when one is due, is made
/// here, in this process, and ends within the limit counted from `started`.
fn after(
    paths: &HostPaths,
    locations: &Locations,
    facts: &Facts,
    started: Instant,
    running: &dyn Fn() -> Option<u64>,
) -> Vec<Shown> {
    if facts.is_silent() {
        return Vec::new();
    }
    let Ok(environment) = crate::resolve::select(paths, None) else {
        return Vec::new();
    };
    let loaded = crate::doctor::configuration::load(&environment.paths);
    if loaded.fails_closed()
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
    let kept = last_read(paths);
    let due = kept
        .as_ref()
        .is_none_or(|last| last.asked > facts.now || facts.now - last.asked >= DAY);
    let mut last = kept.unwrap_or_default();
    if due {
        let proxy = crate::network::followed_proxy(
            &kr_controller::service::net::platform_proxy::System,
            &loaded,
        );
        let Ok(proxy) = proxy else {
            return Vec::new();
        };
        let named = read(locations, proxy, LIMIT.saturating_sub(started.elapsed()));
        last = Last {
            asked: facts.now,
            release: named
                .as_ref()
                .map(|(release, _)| release.as_str().to_owned())
                .or(last.release),
            sequence: named.map(|(_, sequence)| sequence).or(last.sequence),
        };
        remember(paths, &last);
    }
    let named = last
        .release
        .as_deref()
        .and_then(|name| ReleaseName::new(name).ok());
    match (named, last.sequence, running()) {
        (Some(release), Some(sequence), Some(running)) if sequence > running => {
            vec![shown!(
                "A newer KalaReach host is out ({}). Run: kr host update",
                crate::shown::release(&release)
            )]
        }
        _ => Vec::new(),
    }
}

/// Reads the pointer in this process, for no longer than `within`, and says the release and the
/// sequence it names.
fn read(
    locations: &Locations,
    proxy: Option<ProxyUrl>,
    within: Duration,
) -> Option<(ReleaseName, u64)> {
    if within.is_zero() {
        return None;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let named = runtime.block_on(async {
        let client = pointer::pointer_client(proxy.as_ref(), (within, within)).ok()?;
        tokio::time::timeout(within, pointer::fetch(&client, locations))
            .await
            .ok()?
            .ok()
    });
    // A lookup that is still running is left to the end of the process, which is at hand.
    runtime.shutdown_background();
    named.map(|pointer| (pointer.release().clone(), pointer.sequence()))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use kr_ipc::paths::{HostPaths, write_owner_only_file};
    use kr_protocol::hostinfo::configuration::{ConfigurationDocument, UpdateCheck, UpdatePolicy};
    use kr_protocol::scalars::Nullable;

    use super::*;
    use crate::update::pointer::standin::{Reply, Standin};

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

    /// A run at a terminal, on `now`, that nothing stops.
    fn at_a_terminal(now: u64) -> Facts {
        Facts {
            at_a_terminal: true,
            claimed: false,
            is_the_update: false,
            variable: None,
            now,
        }
    }

    fn told(paths: &HostPaths) {
        mark_told(paths).expect("the record");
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
        let lines = after(&paths, &places, &facts, began, &|| Some(1));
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
            &|| Some(1),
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
            &|| Some(1),
        );
        assert_eq!(standin.requests(), vec!["/tester/latest.json".to_owned()]);
        assert_eq!(second.len(), 1, "a newer release is out: one line");
    }

    /// KR-REQ-26.09: the configuration value `off` and the variable each stop every read, and so
    /// does a run that is not at a terminal or whose output belongs to a document.
    #[test]
    fn the_value_and_the_variable_each_stop_every_read() {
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
            &|| Some(1),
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
            &|| Some(1),
        );
        assert_eq!(lines.len(), 1);
        let again = after(
            &paths,
            &places,
            &at_a_terminal(10_000 + DAY - 1),
            Instant::now(),
            &|| Some(1),
        );
        assert_eq!(again.len(), 1, "the cache still says it");
        assert_eq!(standin.requests().len(), 1, "one read in a day");
        let next_day = after(
            &paths,
            &places,
            &at_a_terminal(10_000 + DAY),
            Instant::now(),
            &|| Some(5),
        );
        assert!(next_day.is_empty(), "the release that runs is the newest");
        assert_eq!(standin.requests().len(), 2, "one more read a day later");
    }

    /// KR-REQ-26.09: the read is made in this process and ends inside two seconds against a server
    /// that never answers, and it is done, with its record written, when the call returns.
    #[test]
    fn the_read_ends_inside_two_seconds_and_is_not_detached() {
        let standin = Standin::start();
        let places = served(&standin, 5);
        standin.reply("/tester/latest.json", Reply::Silent);
        let (_temp, paths) = host(|_| {});
        told(&paths);

        let (done, ended) = std::sync::mpsc::channel();
        let case_paths = paths.clone();
        let started = Instant::now();
        std::thread::spawn(move || {
            let lines = after(
                &case_paths,
                &places,
                &at_a_terminal(10_000),
                Instant::now(),
                &|| Some(1),
            );
            let _ = done.send(lines.len());
        });
        let received = ended.recv_timeout(Duration::from_secs(8));
        let waited = started.elapsed();
        assert!(waited < Duration::from_secs(4), "the read took {waited:?}");
        assert!(
            waited >= Duration::from_millis(1500),
            "the call came back after {waited:?}, before a read of a silent server could have ended"
        );
        let lines = received.expect("the read ended within the case's own bound");
        assert_eq!(lines, 0, "a silent server names no release");
        assert_eq!(
            standin.requests().len(),
            1,
            "the request had been made when the call returned"
        );
        let last = last_read(&paths).expect("the record had been written when the call returned");
        assert_eq!(last.asked, 10_000);
        assert_eq!(last.release, None);
    }
}
