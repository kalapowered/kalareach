//! Cases of the restore list.
//!
//! The file system, the mounts, the boot and the clock stand behind the list's seams, so no case
//! mounts, unmounts or restarts anything. A look that never answers is a stand-in thread of the
//! case's own, held at a gate that the case opens at its end.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

use kr_ipc::working_directory::WorkingDirectory;
use kr_protocol::identity::{BootIdentity, BootIdentitySource, ProcessStartIdentity};
use kr_protocol::scalars::{Bytes, Uuid};

use super::folder::mounted_answer;
use super::record::FILE_LIMIT;
use super::*;

mod last_order;
mod last_privacy;
mod last_record;
mod last_sweep;

// The volumes the cases stand on, named as a volume names itself: hexadecimal digits and hyphens.
// The list refuses any other text as a volume's identity when it reads a file back.
const VOLUME_A: &str = "5c1f0a52-9b1e-4a77-8d2f-0c3d5e6f7a81";
const INTERNAL: &str = "0b9d3e11-7a2c-4f5e-9c10-2e8a6b4d1f03";
const EXTERNAL: &str = "7e4a1c99-3d08-4b26-a5f7-9c0e2d8b6a14";

fn session(byte: u8) -> SessionId {
    SessionId::new(Uuid::from_bytes([byte; 16]))
}

fn boot(byte: u8) -> BootIdentity {
    BootIdentity {
        source: BootIdentitySource::LinuxBootId,
        value: Bytes::new(vec![byte; 16]),
    }
}

/// The two clocks of the list, which only the case moves: the wall clock, and the boot's continuous
/// clock, which starts at a reading of its own so that a case cannot mix the two up.
struct TestClock {
    wall: AtomicU64,
    boot: AtomicU64,
}

/// Where the boot's clock stands when a case's clock is made.
const BOOT_START_MS: u64 = 50_000;

impl TestClock {
    fn at(ms: u64) -> Arc<Self> {
        Arc::new(Self {
            wall: AtomicU64::new(ms),
            boot: AtomicU64::new(BOOT_START_MS),
        })
    }

    /// Time passes: both clocks move.
    fn advance(&self, ms: u64) {
        self.wall.fetch_add(ms, Ordering::SeqCst);
        self.boot.fetch_add(ms, Ordering::SeqCst);
    }

    /// A person or a time service sets the wall clock: the boot's clock does not move.
    fn set_wall(&self, ms: u64) {
        self.wall.store(ms, Ordering::SeqCst);
    }

    /// The machine starts again: the boot's clock begins at a new reading.
    fn restart_boot(&self, ms: u64) {
        self.boot.store(ms, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now_ms(&self) -> u64 {
        self.wall.load(Ordering::SeqCst)
    }

    fn boot_ms(&self) -> u64 {
        self.boot.load(Ordering::SeqCst)
    }
}

/// A gate that stand-in looks wait at. A wait ends at the longest bound even if the case never
/// opens it, so a failing case leaves no thread for good.
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn closed() -> Arc<Self> {
        Arc::new(Self {
            open: Mutex::new(false),
            changed: Condvar::new(),
        })
    }

    fn wait(&self) {
        let guard = self.open.lock().expect("the gate");
        let _ = self
            .changed
            .wait_timeout_while(guard, Duration::from_secs(20), |open| !*open);
    }

    fn release(&self) {
        *self.open.lock().expect("the gate") = true;
        self.changed.notify_all();
    }
}

/// What the file system and its mounts say, as the case sets it.
#[derive(Default)]
struct FakeProbe {
    looks: Mutex<BTreeMap<String, Look>>,
    mounted: Mutex<Option<kr_ipc::volume::Mounted>>,
    gate: Mutex<Option<Arc<Gate>>>,
    /// How many looks have begun, whether or not they have returned.
    begun: AtomicUsize,
    /// The folder that the system says each process works in, as the case sets it. A process that
    /// is not here reads as ended, or as another process that took its identifier.
    working: Mutex<BTreeMap<ProcessStartIdentity, WorkingDirectory>>,
    /// The identities that were read, in the order they were read.
    read: Mutex<Vec<ProcessStartIdentity>>,
    /// A gate that each read of a process's folder waits at, once it has been counted.
    read_gate: Mutex<Option<Arc<Gate>>>,
}

impl FakeProbe {
    fn put(&self, path: &str, look: Look) {
        self.looks
            .lock()
            .expect("the looks")
            .insert(path.to_owned(), look);
    }

    /// A whole table with each volume once.
    fn mount(&self, volumes: &[&str]) {
        self.mount_table(volumes, true);
    }

    /// A table that shows `volumes` (one volume for each name, so a name twice is two volumes) and
    /// was read whole or not.
    fn mount_table(&self, volumes: &[&str], whole: bool) {
        let found = volumes
            .iter()
            .map(|volume| kr_ipc::volume::VolumeId::new(volume).expect("an identity"));
        *self.mounted.lock().expect("the mounts") =
            Some(kr_ipc::volume::Mounted::new(found, whole));
    }

    fn hold_looks_at(&self, gate: &Arc<Gate>) {
        *self.gate.lock().expect("the gate") = Some(Arc::clone(gate));
    }

    /// Every read of a process's folder from now on waits at `gate` after it is counted.
    fn hold_reads_at(&self, gate: &Arc<Gate>) {
        *self.read_gate.lock().expect("the read gate") = Some(Arc::clone(gate));
    }

    fn looks_begun(&self) -> usize {
        self.begun.load(Ordering::SeqCst)
    }

    /// The system says that `process` works in the folder at `path`, which is on `device` and has
    /// the number `file_id`.
    fn stand_in(&self, process: &ProcessStartIdentity, path: &str, device: u64, file_id: u64) {
        self.working.lock().expect("the processes").insert(
            process.clone(),
            WorkingDirectory {
                device,
                file_id,
                path: Some(PathBuf::from(path)),
            },
        );
    }

    /// The system no longer holds `process`.
    fn ended(&self, process: &ProcessStartIdentity) {
        self.working.lock().expect("the processes").remove(process);
    }

    /// How many reads of a process's folder have been made.
    fn reads_made(&self) -> usize {
        self.read.lock().expect("the reads").len()
    }

    /// The identities that were read.
    fn identities_read(&self) -> Vec<ProcessStartIdentity> {
        self.read.lock().expect("the reads").clone()
    }
}

impl Probe for FakeProbe {
    fn look(&self, path: &Path) -> Look {
        self.begun.fetch_add(1, Ordering::SeqCst);
        let gate = self.gate.lock().expect("the gate").clone();
        if let Some(gate) = gate {
            gate.wait();
        }
        self.looks
            .lock()
            .expect("the looks")
            .get(path.to_str().expect("a text path"))
            .cloned()
            .unwrap_or(Look::Missing)
    }

    fn mounted(&self, volume: &str) -> Option<bool> {
        let table = self.mounted.lock().expect("the mounts");
        mounted_answer(table.as_ref()?, volume)
    }

    fn working_directory(&self, process: &ProcessStartIdentity) -> Option<WorkingDirectory> {
        self.read.lock().expect("the reads").push(process.clone());
        let gate = self.read_gate.lock().expect("the read gate").clone();
        if let Some(gate) = gate {
            gate.wait();
        }
        self.working
            .lock()
            .expect("the processes")
            .get(process)
            .cloned()
    }
}

fn present(path: &str, device: u64, volume: &str, file_id: u64) -> Look {
    Look::Present {
        real: PathBuf::from(path),
        device,
        volume: Some(volume.to_owned()),
        file_id: Some(file_id),
    }
}

fn saved(path: &str, volume: &str, file_id: u64) -> Folder {
    Folder {
        path: path.to_owned(),
        volume: Some(volume.to_owned()),
        file_id: Some(file_id),
    }
}

fn asked(id: u8, folder: Option<Folder>, needs_desktop: bool) -> Asked {
    Asked {
        session_id: session(id),
        folder,
        needs_desktop,
    }
}

fn seams(probe: &Arc<FakeProbe>, clock: &Arc<TestClock>) -> Seams {
    Seams {
        root: false,
        probe: Arc::clone(probe) as Arc<dyn Probe>,
        store: Arc::new(SystemStore),
        clock: Arc::clone(clock) as Arc<dyn Clock>,
        most_threads: 4,
        read_bound_ms: READ_BOUND_MS,
        sweep_bound_ms: SWEEP_BOUND_MS,
        sweep_period_ms: SWEEP_PERIOD_MS,
        privacy: PrivacyState::default(),
        write_retry_ms: 5,
    }
}

/// The seams of a list whose bytes go to a stand-in store.
fn seams_on(store: &Arc<RecordingStore>, probe: &Arc<FakeProbe>, clock: &Arc<TestClock>) -> Seams {
    Seams {
        store: Arc::clone(store) as Arc<dyn Store>,
        ..seams(probe, clock)
    }
}

/// Waits, to a bound, until no look is under way, so that the case reads a settled list.
fn settled(restore: &Restore) {
    for _ in 0..5_000 {
        if restore.live_threads() == 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("a look at a folder did not end");
}

/// Waits, to a bound, until the writer has written every change made so far, so that the case
/// reads the file as the list stands.
fn written(restore: &Restore) {
    wait_for(restore.settled());
}

/// Runs `future` to its end on a runtime of its own, and fails at a bound.
fn wait_for(future: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime")
        .block_on(async {
            let settled = tokio::time::timeout(Duration::from_secs(20), future).await;
            assert!(settled.is_ok(), "the writer did not settle");
        });
}

fn entries(restore: &Restore) -> Vec<Entry> {
    restore.shared.lock().list.entries.clone()
}

/// A store that records each write, and holds each at a gate while the case says so.
struct RecordingStore {
    gate: Arc<Gate>,
    seen: Mutex<Seen>,
    changed: Condvar,
}

#[derive(Default)]
struct Seen {
    started: usize,
    /// How many of the writes that begin from now on fail.
    failing: usize,
    ended: Vec<Vec<u8>>,
    /// The name of the thread that made each write, in the order the writes began.
    writers: Vec<Option<String>>,
    /// How many removals of an earlier write's temporary files were asked for.
    removals: usize,
    /// How many of the removals that are asked for from now on fail.
    removals_failing: usize,
}

impl RecordingStore {
    /// A store whose writes stand at a closed gate until the case opens it.
    fn held() -> Arc<Self> {
        Arc::new(Self {
            gate: Gate::closed(),
            seen: Mutex::new(Seen::default()),
            changed: Condvar::new(),
        })
    }

    /// A store whose writes return at once.
    fn open() -> Arc<Self> {
        let store = Self::held();
        store.gate.release();
        store
    }

    /// Waits, to a bound, until `count` writes have begun.
    fn wait_started(&self, count: usize) {
        let seen = self.seen.lock().expect("the store");
        let (seen, _) = self
            .changed
            .wait_timeout_while(seen, Duration::from_secs(20), |seen| seen.started < count)
            .expect("the store");
        assert!(seen.started >= count, "the write did not begin");
    }

    fn started(&self) -> usize {
        self.seen.lock().expect("the store").started
    }

    /// The name of the thread that made each write, in the order the writes began.
    fn writers(&self) -> Vec<Option<String>> {
        self.seen.lock().expect("the store").writers.clone()
    }

    /// Makes the next `count` writes that begin fail, as a full disk does.
    fn fail_next(&self, count: usize) {
        self.seen.lock().expect("the store").failing = count;
    }

    /// How many removals of an earlier write's temporary files were asked for.
    fn removals(&self) -> usize {
        self.seen.lock().expect("the store").removals
    }

    /// Makes the next `count` removals of temporary files that are asked for fail.
    fn fail_removals(&self, count: usize) {
        self.seen.lock().expect("the store").removals_failing = count;
    }

    /// The lists whose writes have ended, in the order they ended.
    fn lists(&self) -> Vec<List> {
        self.seen
            .lock()
            .expect("the store")
            .ended
            .iter()
            .map(|bytes| List::parse(bytes).expect("a list this host wrote"))
            .collect()
    }
}

impl Store for RecordingStore {
    fn write(&self, _path: &Path, bytes: &[u8]) -> Result<(), String> {
        {
            let mut seen = self.seen.lock().expect("the store");
            seen.started += 1;
            seen.writers
                .push(std::thread::current().name().map(str::to_owned));
            drop(seen);
            self.changed.notify_all();
        }
        self.gate.wait();
        let mut seen = self.seen.lock().expect("the store");
        if seen.failing > 0 {
            seen.failing -= 1;
            drop(seen);
            self.changed.notify_all();
            return Err("the disk is full".to_owned());
        }
        seen.ended.push(bytes.to_vec());
        drop(seen);
        self.changed.notify_all();
        Ok(())
    }

    fn remove_leftovers(&self, _path: &Path) -> Result<(), String> {
        let mut seen = self.seen.lock().expect("the store");
        seen.removals += 1;
        if seen.removals_failing > 0 {
            seen.removals_failing -= 1;
            return Err("the temporary file is held".to_owned());
        }
        Ok(())
    }
}

/// Opens a gate when it goes out of scope, so that a case that fails leaves no writer held.
struct Releases(Arc<Gate>);

impl Drop for Releases {
    fn drop(&mut self) {
        self.0.release();
    }
}

fn entry(id: u8, order: u64, state: State) -> Entry {
    Entry {
        session_id: session(id),
        order,
        folder: Some(saved("/work", VOLUME_A, 7)),
        last_folder: None,
        closed_at_ms: None,
        state,
        offered_at_ms: None,
    }
}

fn list_of(boot: Option<BootIdentity>, entries: Vec<Entry>) -> List {
    List {
        version: record::VERSION,
        boot,
        next_order: 100,
        entries,
    }
}

#[test]
fn a_created_session_is_listed_with_the_folder_it_started_in() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    probe.put("/work", present("/work", 5, VOLUME_A, 7));
    probe.put("/", present("/", 5, VOLUME_A, 2));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let restore = Arc::new(Restore::open(path.clone(), seams(&probe, &clock)));

    restore.created(session(1), Some("/work"));
    restore.created(session(1), Some("/work"));
    restore.created(session(2), Some("/"));
    restore.created(session(3), Some("relative/dir"));
    settled(&restore);

    let listed = entries(&restore);
    assert_eq!(listed.len(), 3, "a repeat of a create adds no second entry");
    assert_eq!(listed[0].folder, Some(saved("/work", VOLUME_A, 7)));
    assert_eq!(
        listed[1].folder,
        Some(saved("/", VOLUME_A, 2)),
        "a known root folder is kept"
    );
    assert_eq!(
        listed[2].folder, None,
        "a path that is not absolute is not kept"
    );
    assert!(listed.windows(2).all(|pair| pair[0].order < pair[1].order));

    // What is on disk is what a daemon that starts again reads.
    written(&restore);
    let again = Restore::open(path, seams(&probe, &clock));
    assert_eq!(entries(&again), listed);
    assert_eq!(again.notice(), None);
}

#[test]
fn the_superuser_writes_no_list() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    probe.put("/work", present("/work", 5, VOLUME_A, 7));
    let directory = tempfile::tempdir().expect("a directory");
    let (normal, root) = (
        directory.path().join("normal"),
        directory.path().join("root"),
    );

    let account = Arc::new(Restore::open(normal.clone(), seams(&probe, &clock)));
    account.created(session(1), Some("/work"));
    settled(&account);
    written(&account);
    assert!(normal.exists(), "control: an account's list is written");

    let mut as_root = seams(&probe, &clock);
    as_root.root = true;
    let superuser = Arc::new(Restore::open(root.clone(), as_root));
    superuser.created(session(2), Some("/work"));
    settled(&superuser);
    superuser.begin_boot(&boot(1), &BTreeSet::new());
    superuser.closed(session(2), ClosureReason::RootExit, 5);
    written(&superuser);
    assert!(!root.exists(), "the superuser's daemon writes no list");
}

#[cfg(unix)]
#[test]
fn a_list_that_another_account_can_reach_is_not_used() {
    use std::os::unix::fs::PermissionsExt as _;

    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let bytes = list_of(Some(boot(1)), vec![entry(1, 0, State::Offered)])
        .encode()
        .expect("encodes");
    std::fs::write(&path, &bytes).expect("a list");

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("mode");
    let owned = Restore::open(path.clone(), seams(&probe, &clock));
    assert_eq!(
        entries(&owned).len(),
        1,
        "control: an owner-only list is read"
    );
    assert_eq!(owned.notice(), None);

    for mode in [0o644, 0o640, 0o660] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("mode");
        let refused = Restore::open(path.clone(), seams(&probe, &clock));
        assert!(entries(&refused).is_empty(), "mode {mode:o} is not used");
        assert!(refused.notice().is_some(), "mode {mode:o} is said");
    }
}

#[test]
fn an_unknown_field_and_an_over_long_record_are_refused_and_the_list_starts_empty() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let good = list_of(Some(boot(1)), vec![entry(1, 0, State::Offered)]);

    kr_ipc::paths::write_owner_only_file(&path, &good.encode().expect("encodes")).expect("write");
    let read = Restore::open(path.clone(), seams(&probe, &clock));
    assert_eq!(
        entries(&read).len(),
        1,
        "control: a list this host wrote is read"
    );
    assert_eq!(read.notice(), None);

    let mut value: serde_json::Value = serde_json::to_value(&good).expect("a value");
    value["entries"][0]["launch"] = serde_json::json!("sh -c anything");
    kr_ipc::paths::write_owner_only_file(&path, value.to_string().as_bytes()).expect("write");
    let unknown = Restore::open(path.clone(), seams(&probe, &clock));
    assert!(
        entries(&unknown).is_empty(),
        "an unknown member is not accepted"
    );
    assert!(unknown.notice().is_some(), "and the empty list is said");

    // A member in the folder, and a member at the top of the list, each on its own: the layout
    // names every field at all three places.
    let mut in_folder: serde_json::Value = serde_json::to_value(&good).expect("a value");
    in_folder["entries"][0]["folder"]["inode"] = serde_json::json!(7);
    kr_ipc::paths::write_owner_only_file(&path, in_folder.to_string().as_bytes()).expect("write");
    let folder_member = Restore::open(path.clone(), seams(&probe, &clock));
    assert!(
        entries(&folder_member).is_empty(),
        "an unknown member of a folder is not accepted"
    );
    assert!(
        folder_member.notice().is_some(),
        "and the empty list is said"
    );

    let mut at_the_top: serde_json::Value = serde_json::to_value(&good).expect("a value");
    at_the_top["launch"] = serde_json::json!("sh -c anything");
    kr_ipc::paths::write_owner_only_file(&path, at_the_top.to_string().as_bytes()).expect("write");
    let top_member = Restore::open(path.clone(), seams(&probe, &clock));
    assert!(
        entries(&top_member).is_empty(),
        "an unknown member at the top of the list is not accepted"
    );
    assert!(top_member.notice().is_some(), "and the empty list is said");

    let filler = vec![b' '; usize::try_from(FILE_LIMIT).expect("fits") + 1];
    let mut long = good.encode().expect("encodes");
    long.extend_from_slice(&filler);
    kr_ipc::paths::write_owner_only_file(&path, &long).expect("write");
    let over = Restore::open(path.clone(), seams(&probe, &clock));
    assert!(
        entries(&over).is_empty(),
        "an over-long file is not accepted"
    );
    assert!(over.notice().is_some());

    let mut many = good;
    many.entries = (0..=MAX_ENTRIES as u64)
        .map(|position| Entry {
            session_id: SessionId::new(Uuid::from_bytes(u128::from(position).to_be_bytes())),
            ..entry(1, position, State::Offered)
        })
        .collect();
    many.next_order = MAX_ENTRIES as u64 + 2;
    kr_ipc::paths::write_owner_only_file(&path, &serde_json::to_vec(&many).expect("json"))
        .expect("write");
    let crowded = Restore::open(path, seams(&probe, &clock));
    assert!(
        entries(&crowded).is_empty(),
        "too many entries are not accepted"
    );
}

#[test]
fn the_notice_of_a_file_that_was_refused_stands_after_the_first_write_replaces_it() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    kr_ipc::paths::write_owner_only_file(&path, b"these bytes are no list").expect("write");

    let restore = Restore::open(path.clone(), seams(&probe, &clock));
    let said = restore.notice().expect("the refusal is said at the start");
    assert!(
        said.contains("not used"),
        "the notice says what happened: {said}"
    );

    // A start and a create write the file, and the write that succeeds is no reason to forget
    // that the file was refused.
    restore.begin_boot(&boot(1), &BTreeSet::new());
    restore.created(session(1), Some("relative/dir"));
    written(&restore);
    let replaced = std::fs::read(&path).expect("the file");
    assert!(
        List::parse(&replaced).is_ok_and(|list| list.entries.len() == 1),
        "control: the bytes that were no list are replaced by the first write"
    );
    assert_eq!(
        restore.notice(),
        Some(said),
        "the notice of the refused file outlives the write that replaced it"
    );
}

#[test]
fn the_boots_value_has_a_limit_of_its_own() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let boot_of = |length: usize| BootIdentity {
        source: BootIdentitySource::LinuxBootId,
        value: Bytes::new(vec![7; length]),
    };

    let at_the_limit = boot_of(record::MAX_BOOT_VALUE_BYTES);
    let bytes = list_of(
        Some(at_the_limit.clone()),
        vec![entry(1, 0, State::Offered)],
    )
    .encode()
    .expect("encodes");
    kr_ipc::paths::write_owner_only_file(&path, &bytes).expect("write");
    let read = Restore::open(path.clone(), seams(&probe, &clock));
    assert_eq!(read.notice(), None, "control: a value at the limit is read");
    assert_eq!(read.shared.lock().list.boot, Some(at_the_limit));

    let over = list_of(
        Some(boot_of(record::MAX_BOOT_VALUE_BYTES + 1)),
        vec![entry(1, 0, State::Offered)],
    )
    .encode()
    .expect("encodes");
    kr_ipc::paths::write_owner_only_file(&path, &over).expect("write");
    let refused = Restore::open(path, seams(&probe, &clock));
    assert!(
        entries(&refused).is_empty() && refused.shared.lock().list.boot.is_none(),
        "a boot's value over the limit is not accepted"
    );
    assert!(refused.notice().is_some(), "and the empty list is said");
}

#[test]
fn a_volumes_text_is_kept_in_the_form_that_was_checked() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let good = list_of(Some(boot(1)), vec![entry(1, 0, State::Offered)]);

    // The check trims the text and reads it in lower case; what the list keeps is that form.
    let mut padded: serde_json::Value = serde_json::to_value(&good).expect("a value");
    padded["entries"][0]["folder"]["volume"] =
        serde_json::json!(format!("  {}  ", VOLUME_A.to_ascii_uppercase()));
    kr_ipc::paths::write_owner_only_file(&path, padded.to_string().as_bytes()).expect("write");
    let restore = Restore::open(path, seams(&probe, &clock));
    assert_eq!(
        restore.notice(),
        None,
        "control: the padded text passes the check"
    );
    assert_eq!(
        entries(&restore)[0]
            .folder
            .as_ref()
            .and_then(|folder| folder.volume.as_deref()),
        Some(VOLUME_A),
        "the text kept is the text that was checked"
    );
}

#[test]
fn a_saved_volume_of_all_zeros_is_no_identity_and_keeps_its_entry_and_the_list() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let good = list_of(
        Some(boot(1)),
        vec![entry(1, 0, State::Offered), entry(2, 1, State::Offered)],
    );

    // A volume that carries no identity of its own reads as zeros on some platforms. Only a file
    // made by hand holds it: the host drops such an identity before it keeps a folder.
    let mut value: serde_json::Value = serde_json::to_value(&good).expect("a value");
    value["entries"][0]["folder"]["volume"] =
        serde_json::json!("00000000-0000-0000-0000-000000000000");
    kr_ipc::paths::write_owner_only_file(&path, value.to_string().as_bytes()).expect("write");
    let restore = Restore::open(path, seams(&probe, &clock));

    assert_eq!(
        restore.notice(),
        None,
        "zeros are no identity, and no damage to the list"
    );
    let kept = entries(&restore);
    assert_eq!(kept.len(), 2, "both entries stand");
    assert_eq!(
        kept[0].folder,
        Some(Folder {
            path: "/work".to_owned(),
            volume: None,
            file_id: Some(7),
        }),
        "the entry with zeros keeps its folder and its number, and no volume"
    );
    assert_eq!(
        kept[1].folder,
        Some(saved("/work", VOLUME_A, 7)),
        "the entry with a real identity is as it was"
    );
}

#[cfg(unix)]
#[test]
fn a_link_at_the_lists_name_is_not_read_and_a_write_replaces_it_and_touches_what_it_names_not() {
    use std::os::unix::fs::symlink;

    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let good = list_of(Some(boot(1)), vec![entry(1, 0, State::Offered)])
        .encode()
        .expect("encodes");

    // One link names a list that this host wrote, and one names nothing.
    for (what, holds) in [("a list", true), ("nothing", false)] {
        let directory = tempfile::tempdir().expect("a directory");
        let (path, target) = (
            directory.path().join(RESTORE_FILE),
            directory.path().join("elsewhere"),
        );
        if holds {
            kr_ipc::paths::write_owner_only_file(&target, &good).expect("write");
        }
        symlink(&target, &path).expect("a link");

        let restore = Restore::open(path.clone(), seams(&probe, &clock));
        assert!(
            entries(&restore).is_empty(),
            "a link to {what}: nothing is read through it"
        );
        assert!(restore.notice().is_some(), "a link to {what}: it is said");

        restore.created(session(2), Some("relative/dir"));
        written(&restore);
        assert_eq!(
            std::fs::read(&target).ok(),
            holds.then(|| good.clone()),
            "a link to {what}: nothing is written through it"
        );
        let kind = std::fs::symlink_metadata(&path)
            .expect("the name")
            .file_type();
        assert!(
            kind.is_file(),
            "a link to {what}: the write put a file in the link's place"
        );
        let mut names: Vec<String> = std::fs::read_dir(directory.path())
            .expect("the folder")
            .map(|item| {
                item.expect("an item")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        let expected: Vec<&str> = if holds {
            vec!["elsewhere", RESTORE_FILE]
        } else {
            vec![RESTORE_FILE]
        };
        assert_eq!(
            names, expected,
            "a link to {what}: no temporary file is left"
        );
    }
}

#[test]
fn a_list_of_a_newer_release_is_never_written_over() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let good = list_of(Some(boot(1)), vec![entry(1, 0, State::Offered)]);

    // A newer release's file: one has a higher version than this release's, one a member at the
    // top, and one a member in an entry.
    let mut other_version = serde_json::to_value(&good).expect("a value");
    other_version["version"] = serde_json::json!(record::VERSION + 1);
    let mut top_member = serde_json::to_value(&good).expect("a value");
    top_member["attempts"] = serde_json::json!(3);
    let mut entry_member = serde_json::to_value(&good).expect("a value");
    entry_member["entries"][0]["attempts"] = serde_json::json!(3);

    for (what, value) in [
        ("a version higher than this release's", other_version),
        ("a member at the top", top_member),
        ("a member in an entry", entry_member),
    ] {
        let kept = value.to_string().into_bytes();
        kr_ipc::paths::write_owner_only_file(&path, &kept).expect("write");
        let store = RecordingStore::open();
        let restore = Arc::new(Restore::open(
            path.clone(),
            seams_on(&store, &probe, &clock),
        ));
        assert!(
            restore
                .notice()
                .is_some_and(|notice| notice.contains("newer release")),
            "{what}: the notice says why"
        );

        // A start, a create and a close.
        restore.begin_boot(&boot(2), &BTreeSet::new());
        restore.created(session(5), Some("/work"));
        settled(&restore);
        restore.closed(session(5), ClosureReason::RootExit, clock.now_ms());
        restore.closed(session(6), ClosureReason::CloseRequested, clock.now_ms());
        restore.sweep();
        written(&restore);
        assert_eq!(
            store.started(),
            0,
            "{what}: no write was begun while the file stands"
        );
        assert_eq!(
            std::fs::read(&path).expect("the file"),
            kept,
            "{what}: the file's bytes are as the newer release left them"
        );
        assert!(
            restore.offer().is_empty(),
            "{what}: a restore is offered nothing"
        );
        assert!(
            restore
                .notice()
                .is_some_and(|notice| notice.contains("newer release")),
            "{what}: the notice stands after the start, the create and the close"
        );
    }

    // Control: bytes that are no list at all are replaced by the first write, as before.
    kr_ipc::paths::write_owner_only_file(&path, b"not a list").expect("bytes");
    let restore = Arc::new(Restore::open(path.clone(), seams(&probe, &clock)));
    assert!(restore.notice().is_some());
    restore.created(session(7), Some("/work"));
    settled(&restore);
    written(&restore);
    let replaced = std::fs::read(&path).expect("the file");
    assert!(
        List::parse(&replaced).is_ok(),
        "bytes that are no list are replaced by a list"
    );
}

#[test]
fn a_requested_close_removes_the_entry_at_once_and_another_close_keeps_it_for_ten_minutes() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let restore = Arc::new(Restore::open(path.clone(), seams(&probe, &clock)));
    for id in 1..=3 {
        restore.created(session(id), Some("/work"));
    }
    settled(&restore);

    restore.closed(session(1), ClosureReason::CloseRequested, clock.now_ms());
    restore.closed(session(2), ClosureReason::RootExit, clock.now_ms());
    let kept: Vec<_> = entries(&restore).iter().map(|e| e.session_id).collect();
    assert_eq!(
        kept,
        vec![session(2), session(3)],
        "only the asked-for close leaves at once"
    );

    clock.advance(GRACE_MS - 1);
    restore.sweep();
    assert_eq!(
        entries(&restore).len(),
        2,
        "a close that was not asked for waits"
    );
    clock.advance(1);
    restore.sweep();
    let left: Vec<_> = entries(&restore).iter().map(|e| e.session_id).collect();
    assert_eq!(
        left,
        vec![session(3)],
        "and leaves when ten minutes have passed"
    );

    // A daemon that starts after the ten minutes were up takes the entry at its first sweep, so a
    // crash long before a reboot is not offered by what the boot's last start finds.
    restore.closed(session(3), ClosureReason::WorkerCrash, clock.now_ms());
    written(&restore);
    clock.advance(GRACE_MS * 3);
    let later = Restore::open(path, seams(&probe, &clock));
    later.sweep();
    assert!(
        entries(&later).is_empty(),
        "an entry that fell due while no daemon ran goes at the first sweep"
    );
}

#[test]
fn a_daemon_that_starts_again_inside_the_ten_minutes_keeps_the_entry_to_their_end() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let restore = Arc::new(Restore::open(path.clone(), seams(&probe, &clock)));
    restore.created(session(1), Some("/work"));
    settled(&restore);
    restore.closed(session(1), ClosureReason::WorkerCrash, clock.now_ms());
    written(&restore);
    drop(restore);

    // No daemon runs for a little less than the ten minutes, and one starts again.
    clock.advance(GRACE_MS - 1_000);
    let again = Restore::open(path, seams(&probe, &clock));
    again.sweep();
    assert_eq!(
        entries(&again).len(),
        1,
        "control: the ten minutes are not up at the start"
    );
    clock.advance(999);
    again.sweep();
    assert_eq!(
        entries(&again).len(),
        1,
        "nor a millisecond before their end"
    );
    clock.advance(1);
    again.sweep();
    assert!(
        entries(&again).is_empty(),
        "the ten minutes end at the same moment as for a daemon that ran through them"
    );
}

#[test]
fn the_ten_minutes_run_on_the_boots_clock_and_no_setting_of_the_wall_clock_moves_them() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000_000));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Arc::new(Restore::open(
        directory.path().join(RESTORE_FILE),
        seams(&probe, &clock),
    ));
    for id in 1..=3 {
        restore.created(session(id), Some("/work"));
    }
    settled(&restore);

    // One entry closes, and the wall clock is set back an hour: the ten minutes end on the boot's
    // clock all the same, though the wall clock reads less than ten minutes after the close.
    restore.closed(session(1), ClosureReason::RootExit, clock.now_ms());
    let closed_at = clock.now_ms();
    clock.set_wall(closed_at - 60 * 60 * 1000);
    clock.advance(GRACE_MS - 1);
    restore.sweep();
    assert_eq!(
        entries(&restore).len(),
        3,
        "control: a millisecond before the ten minutes the entry stays"
    );
    clock.advance(1);
    restore.sweep();
    let left: Vec<_> = entries(&restore).iter().map(|e| e.session_id).collect();
    assert_eq!(
        left,
        vec![session(2), session(3)],
        "a wall clock set back does not keep the entry past ten minutes of the boot's time"
    );

    // Another entry closes, and the wall clock is set forward a day: it does not take the entry
    // before the ten minutes are up.
    restore.closed(session(2), ClosureReason::RootExit, clock.now_ms());
    clock.set_wall(clock.now_ms() + 24 * 60 * 60 * 1000);
    clock.advance(GRACE_MS - 1);
    restore.sweep();
    assert_eq!(
        entries(&restore).len(),
        2,
        "a wall clock set forward does not take the entry before ten minutes of the boot's time"
    );
    clock.advance(1);
    restore.sweep();
    let left: Vec<_> = entries(&restore).iter().map(|e| e.session_id).collect();
    assert_eq!(
        left,
        vec![session(3)],
        "and the entry goes when they are up"
    );
}

#[test]
fn a_session_that_was_alive_when_the_boot_ended_is_offered_whatever_the_wall_clock_says() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let restore = Arc::new(Restore::open(path.clone(), seams(&probe, &clock)));
    // The session is alive when the boot ends: it never closed, so the list holds no close time
    // for it.
    restore.created(session(1), Some("/work"));
    settled(&restore);
    restore.begin_boot(&boot(1), &BTreeSet::new());
    written(&restore);
    drop(restore);

    // The wall clock reads a day later, and the machine starts again: a new boot.
    clock.advance(24 * 60 * 60 * 1000);
    clock.restart_boot(1_000);
    let next = Restore::open(path, seams(&probe, &clock));
    next.sweep();
    assert_eq!(
        entries(&next).len(),
        1,
        "no ten minutes run for a session that has no close time, whatever the clocks say"
    );
    next.begin_boot(&boot(2), &BTreeSet::new());
    next.sweep();
    let offered: Vec<_> = next.offer().iter().map(|e| e.session_id).collect();
    assert_eq!(
        offered,
        vec![session(1)],
        "the new boot offers the session that the end of the boot took"
    );
}

#[test]
fn a_look_is_taken_to_answer_by_the_boots_clock_and_no_setting_of_the_wall_clock_moves_its_bound() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000_000));
    probe.put("/work", present("/work", 5, VOLUME_A, 7));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Arc::new(Restore::open(
        directory.path().join(RESTORE_FILE),
        seams(&probe, &clock),
    ));
    let gate = Gate::closed();
    probe.hold_looks_at(&gate);

    // The wall clock is set back an hour, and the look answers after the bound on the boot's
    // clock: the answer is not taken, though the wall clock reads little time since the create.
    restore.created(session(1), Some("/work"));
    clock.set_wall(clock.now_ms() - 60 * 60 * 1000);
    clock.advance(READ_BOUND_MS + 1);
    gate.release();
    settled(&restore);
    assert_eq!(
        entries(&restore)[0].folder,
        Some(asked_only("/work")),
        "a late answer is not taken, whatever the wall clock reads"
    );

    // The wall clock is set forward a day while a look is under way, and the look answers at
    // once on the boot's clock: the answer is taken.
    let quick = Gate::closed();
    probe.hold_looks_at(&quick);
    restore.created(session(2), Some("/work"));
    clock.set_wall(clock.now_ms() + 24 * 60 * 60 * 1000);
    quick.release();
    settled(&restore);
    assert_eq!(
        entries(&restore)[1].folder,
        Some(saved("/work", VOLUME_A, 7)),
        "an answer in time is taken, whatever the wall clock reads"
    );
}

#[test]
fn the_list_is_frozen_once_in_a_boot_and_offers_nothing_that_lives() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Arc::new(Restore::open(
        directory.path().join(RESTORE_FILE),
        seams(&probe, &clock),
    ));
    for id in 1..=3 {
        restore.created(session(id), Some("/work"));
    }
    settled(&restore);
    restore.begin_boot(&boot(1), &BTreeSet::new());
    assert!(
        restore.offer().is_empty(),
        "a list no boot has used offers nothing"
    );

    // The restart: session 3's worker is found alive, and session 2 was closed on the way down.
    restore.closed(session(2), ClosureReason::HostShutdown, clock.now_ms());
    restore.begin_boot(&boot(2), &BTreeSet::from([session(3)]));
    let offered: Vec<_> = restore.offer().iter().map(|e| e.session_id).collect();
    assert_eq!(
        offered,
        vec![session(1), session(2)],
        "the sessions that no longer live"
    );

    // A start in the same boot freezes nothing, so a session made since is not offered.
    restore.created(session(4), Some("/work"));
    settled(&restore);
    restore.begin_boot(&boot(2), &BTreeSet::new());
    let again: Vec<_> = restore.offer().iter().map(|e| e.session_id).collect();
    assert_eq!(again, offered);

    // An offered entry stays until it is marked, and is marked once.
    assert!(restore.mark(session(1), Mark::Restored));
    assert!(!restore.mark(session(1), Mark::Dismissed));
    assert!(
        !restore.mark(session(4), Mark::Dismissed),
        "a live session is not offered"
    );
    clock.advance(OFFER_LIFE_MS - 1);
    restore.sweep();
    assert_eq!(restore.offer().len(), 2);
    clock.advance(1);
    restore.sweep();
    assert!(
        restore.offer().is_empty(),
        "seven days after the offer, marked or not"
    );
}

#[test]
fn a_persons_own_close_ends_the_offer_and_the_hosts_shutdown_leaves_it() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Restore::open(directory.path().join(RESTORE_FILE), seams(&probe, &clock));
    for id in 1..=3 {
        restore.created(session(id), Some("/work"));
    }
    settled(&restore);
    restore.begin_boot(&boot(1), &BTreeSet::new());
    restore.begin_boot(&boot(2), &BTreeSet::new());
    assert_eq!(
        restore.offer().len(),
        3,
        "control: every session whose worker is gone is offered"
    );

    // A session that was held for a later recovery is closed after the offer was made.
    restore.closed(session(1), ClosureReason::CloseRequested, clock.now_ms());
    restore.closed(session(2), ClosureReason::HostShutdown, clock.now_ms());
    let offered: Vec<_> = restore.offer().iter().map(|e| e.session_id).collect();
    assert_eq!(
        offered,
        vec![session(2), session(3)],
        "a person's own close takes the entry off the offer, the host's shutdown does not"
    );
    assert!(
        entries(&restore)
            .iter()
            .all(|entry| entry.state == State::Offered && entry.closed_at_ms.is_none()),
        "the entries that stay are offered as they were"
    );
}

#[tokio::test]
async fn a_volume_that_is_not_mounted_is_not_there_yet_and_another_folder_is_replaced() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Restore::open(directory.path().join(RESTORE_FILE), seams(&probe, &clock));
    let folder = saved("/mnt/ext/proj", EXTERNAL, 9);
    let answer = |entry: Asked, desktop: bool| {
        let restore = &restore;
        async move {
            restore
                .check(&[entry], desktop, Duration::from_secs(5))
                .await
                .remove(0)
                .1
        }
    };
    let ask = || asked(1, Some(folder.clone()), false);

    // The disk is out and its mount point is an empty folder of the root volume.
    probe.mount(&[INTERNAL]);
    probe.put("/mnt/ext/proj", present("/mnt/ext/proj", 1, INTERNAL, 3));
    assert_eq!(answer(ask(), true).await, Answer::NotThereYet);

    // The disk is in, and the path holds another folder, or a folder on another volume.
    probe.mount(&[INTERNAL, EXTERNAL]);
    probe.put("/mnt/ext/proj", present("/mnt/ext/proj", 2, EXTERNAL, 10));
    assert_eq!(answer(ask(), true).await, Answer::Replaced);
    probe.put("/mnt/ext/proj", present("/mnt/ext/proj", 1, INTERNAL, 3));
    assert_eq!(answer(ask(), true).await, Answer::Replaced);
    probe.put("/mnt/ext/proj", present("/elsewhere/proj", 2, EXTERNAL, 9));
    assert_eq!(
        answer(ask(), true).await,
        Answer::Replaced,
        "a link to the folder is not the path"
    );

    // The folder itself.
    probe.put("/mnt/ext/proj", present("/mnt/ext/proj", 2, EXTERNAL, 9));
    assert_eq!(answer(ask(), true).await, Answer::Same);

    // Not there at all: gone where its volume is mounted, not there yet where it is not.
    probe.put("/mnt/ext/proj", Look::Missing);
    assert_eq!(answer(ask(), true).await, Answer::Gone);
    probe.mount(&[INTERNAL]);
    assert_eq!(answer(ask(), true).await, Answer::NotThereYet);

    // What cannot be read cannot be checked.
    probe.put("/mnt/ext/proj", Look::Unreadable);
    assert_eq!(answer(ask(), true).await, Answer::CannotCheck);
    *probe.mounted.lock().expect("the mounts") = None;
    probe.put("/mnt/ext/proj", Look::Missing);
    assert_eq!(answer(ask(), true).await, Answer::CannotCheck);
    let unread = Folder {
        volume: None,
        ..folder.clone()
    };
    assert_eq!(
        answer(asked(1, Some(unread), false), true).await,
        Answer::CannotCheck
    );
    assert_eq!(
        answer(asked(1, None, false), true).await,
        Answer::CannotCheck
    );

    // A session bound to a desktop, on a host with none, is not there yet without any look.
    probe.mount(&[INTERNAL, EXTERNAL]);
    probe.put("/mnt/ext/proj", present("/mnt/ext/proj", 2, EXTERNAL, 9));
    assert_eq!(
        answer(asked(1, Some(folder.clone()), true), false).await,
        Answer::NotThereYet
    );
    assert_eq!(
        answer(asked(1, Some(folder), true), true).await,
        Answer::Same
    );
}

#[tokio::test]
async fn the_same_folder_under_a_changed_device_number_reads_the_same() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Arc::new(Restore::open(
        directory.path().join(RESTORE_FILE),
        seams(&probe, &clock),
    ));
    probe.mount(&[VOLUME_A]);
    probe.put("/work", present("/work", 16_777_220, VOLUME_A, 7));
    restore.created(session(1), Some("/work"));
    settled(&restore);
    let folder = entries(&restore)[0].folder.clone();
    assert_eq!(
        folder,
        Some(saved("/work", VOLUME_A, 7)),
        "no device number is kept"
    );

    // The machine restarted, and the kernel numbers the volume differently.
    probe.put("/work", present("/work", 33_554_437, VOLUME_A, 7));
    let answers = restore
        .check(&[asked(1, folder, false)], true, Duration::from_secs(5))
        .await;
    assert_eq!(answers, vec![(session(1), Answer::Same)]);
}

#[tokio::test]
async fn looks_at_folders_hold_no_more_threads_than_the_bound() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let mut bounded = seams(&probe, &clock);
    bounded.most_threads = 2;
    let restore = Restore::open(directory.path().join(RESTORE_FILE), bounded);
    let gate = Gate::closed();
    probe.hold_looks_at(&gate);
    let folder = saved("/work", VOLUME_A, 7);
    let many: Vec<Asked> = (1..=5)
        .map(|id| asked(id, Some(folder.clone()), false))
        .collect();

    // Five checks against mounts that never answer: all five are answered by the deadline, none
    // with a folder's answer, and no more than the bound's threads are held by them.
    let answers = restore.check(&many, true, Duration::from_millis(200)).await;
    assert_eq!(
        answers.len(),
        5,
        "every entry has an answer by the deadline"
    );
    assert!(
        answers
            .iter()
            .all(|(_, answer)| *answer == Answer::CannotCheck),
        "an entry that no thread could look at in time is cannot-check"
    );
    let held = restore.live_threads();
    gate.release();
    assert_eq!(held, 2, "the threads that hung mounts hold are bounded");

    // Released, the threads end and give their places back.
    settled(&restore);
    probe.put("/work", present("/work", 1, VOLUME_A, 7));
    probe.mount(&[VOLUME_A]);
    let after = restore
        .check(&many[..1], true, Duration::from_secs(5))
        .await;
    assert_eq!(
        after[0].1,
        Answer::Same,
        "control: with the gate open a look answers"
    );
}

/// `count` entries whose folders the probe holds, each on its own path.
fn folders_held(probe: &FakeProbe, count: u8) -> Vec<Asked> {
    probe.mount(&[VOLUME_A]);
    (1..=count)
        .map(|id| {
            let path = format!("/work/{id}");
            probe.put(&path, present(&path, 1, VOLUME_A, u64::from(id)));
            asked(id, Some(saved(&path, VOLUME_A, u64::from(id))), false)
        })
        .collect()
}

#[tokio::test]
async fn thirty_seven_entries_on_a_probe_that_answers_all_get_their_answer_from_four_threads() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let bounded = seams(&probe, &clock);
    assert_eq!(bounded.most_threads, 4, "the bound of the case");
    let restore = Restore::open(directory.path().join(RESTORE_FILE), bounded);
    let many = folders_held(&probe, 37);

    let answers = restore.check(&many, true, Duration::from_secs(5)).await;

    assert_eq!(answers.len(), 37);
    for (position, (session_id, answer)) in answers.iter().enumerate() {
        let id = u8::try_from(position + 1).expect("a small count");
        assert_eq!(*session_id, session(id), "the answers keep the order asked");
        assert_eq!(
            *answer,
            Answer::Same,
            "entry {id} was looked at, though only four threads were free to look"
        );
    }
    settled(&restore);
    assert_eq!(probe.looks_begun(), 37, "one look for each entry");
}

#[tokio::test]
async fn an_answer_that_returns_after_the_deadline_is_refused_and_no_look_is_given_out_after_it() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let mut bounded = seams(&probe, &clock);
    bounded.most_threads = 2;
    let restore = Restore::open(directory.path().join(RESTORE_FILE), bounded);
    let many = folders_held(&probe, 5);
    let budget = Duration::from_secs(5);

    // Control: with the mounts answering, every entry has its answer.
    let control = restore.check(&many, true, budget).await;
    assert!(
        control.iter().all(|(_, answer)| *answer == Answer::Same),
        "control: every entry answers while the mounts answer"
    );
    settled(&restore);
    let begun = probe.looks_begun();

    // Both threads stand in a look that does not return. The deadline passes, and then the mounts
    // wake up and answer.
    let gate = Gate::closed();
    probe.hold_looks_at(&gate);
    let (answers, ()) = tokio::join!(restore.check(&many, true, budget), async {
        for _ in 0..5_000 {
            if probe.looks_begun() == begun + 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(probe.looks_begun(), begun + 2, "one look for each thread");
        clock.advance(5_001);
        gate.release();
    });
    settled(&restore);

    assert!(
        answers
            .iter()
            .all(|(_, answer)| *answer == Answer::CannotCheck),
        "an answer that returned after the deadline is not taken"
    );
    assert_eq!(
        probe.looks_begun(),
        begun + 2,
        "no look is given out after the deadline"
    );
}

/// The boot's clock of a case, which counts the threads of the folder looks that read it: every
/// thread that a check starts reads the clock first of all. Where it is made to pass, each reading
/// by another thread moves it on by a millisecond, so that the deadline of a check of no time has
/// passed by the check's second reading.
struct WatchedClock {
    inner: Arc<TestClock>,
    passing: AtomicBool,
    looks: Mutex<std::collections::HashSet<std::thread::ThreadId>>,
}

impl WatchedClock {
    fn on(inner: &Arc<TestClock>) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::clone(inner),
            passing: AtomicBool::new(false),
            looks: Mutex::new(std::collections::HashSet::new()),
        })
    }

    /// How many threads of folder looks have read the clock since the count was last cleared.
    fn threads_started(&self) -> usize {
        self.looks.lock().expect("the readers").len()
    }

    fn clear(&self) {
        self.looks.lock().expect("the readers").clear();
    }
}

impl Clock for WatchedClock {
    fn now_ms(&self) -> u64 {
        self.inner.now_ms()
    }

    fn boot_ms(&self) -> u64 {
        let thread = std::thread::current();
        if thread.name() == Some("kr-restore-check") {
            self.looks.lock().expect("the readers").insert(thread.id());
        } else if self.passing.load(Ordering::SeqCst) {
            self.inner.advance(1);
        }
        self.inner.boot_ms()
    }
}

#[tokio::test]
async fn no_thread_is_started_for_a_set_whose_deadline_has_passed() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let watched = WatchedClock::on(&clock);
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Restore::open(
        directory.path().join(RESTORE_FILE),
        Seams {
            clock: Arc::clone(&watched) as Arc<dyn Clock>,
            ..seams(&probe, &clock)
        },
    );
    let many = folders_held(&probe, 5);

    // Control: with time to spare the check starts threads to look, and every entry answers.
    let control = restore.check(&many, true, Duration::from_secs(5)).await;
    settled(&restore);
    assert!(
        control.iter().all(|(_, answer)| *answer == Answer::Same),
        "control: every entry answers while there is time"
    );
    assert!(
        watched.threads_started() >= 1,
        "control: the count sees the threads that a check starts"
    );

    // A check of no time: its deadline has passed when the check next reads the clock, and the
    // entries are all still to be taken.
    watched.clear();
    watched.passing.store(true, Ordering::SeqCst);
    let answers = restore.check(&many, true, Duration::ZERO).await;
    settled(&restore);
    assert_eq!(
        watched.threads_started(),
        0,
        "no thread is started for work that its deadline has passed"
    );
    assert!(
        answers
            .iter()
            .all(|(_, answer)| *answer == Answer::CannotCheck),
        "an entry that no look reached is cannot-check"
    );
}

#[test]
fn a_create_whose_look_could_not_be_started_sets_the_notice_while_its_entry_stands() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    probe.put("/work", present("/work", 5, VOLUME_A, 7));
    let directory = tempfile::tempdir().expect("a directory");
    let mut bounded = seams(&probe, &clock);
    bounded.most_threads = 1;
    let restore = Arc::new(Restore::open(directory.path().join(RESTORE_FILE), bounded));
    let gate = Gate::closed();
    probe.hold_looks_at(&gate);

    // The first look holds the one place, as a mount that has stopped answering does.
    restore.created(session(1), Some("/work"));
    assert_eq!(restore.notice(), None, "control: every look so far started");
    restore.created(session(2), Some("/work"));
    gate.release();
    settled(&restore);

    assert_eq!(entries(&restore).len(), 2, "the entry is made all the same");
    assert_eq!(
        entries(&restore)[1].folder,
        Some(asked_only("/work")),
        "the entry whose look was never started keeps the path that was asked for"
    );
    assert!(
        restore.notice().is_some(),
        "an entry whose folder was never read is said so in the notice"
    );

    // The entry that was never read leaves the list, and the notice with it.
    restore.closed(session(2), ClosureReason::CloseRequested, 2_000);
    assert_eq!(restore.notice(), None, "no entry is left without its look");
}

#[test]
fn a_close_that_arrives_before_its_entry_is_applied_when_the_entry_is_made() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Arc::new(Restore::open(
        directory.path().join(RESTORE_FILE),
        seams(&probe, &clock),
    ));

    // A shell that ended at once: its closure is recorded between the worker's report and the
    // entry. One close was asked for, the other was not.
    restore.expecting(session(1));
    restore.expecting(session(2));
    restore.closed(session(1), ClosureReason::CloseRequested, 500);
    restore.closed(session(2), ClosureReason::RootExit, 600);
    restore.created(session(1), Some("/work"));
    restore.created(session(2), Some("/work"));
    settled(&restore);

    let listed = entries(&restore);
    assert_eq!(
        listed.len(),
        1,
        "a session closed on request is never listed"
    );
    assert_eq!(listed[0].session_id, session(2));
    assert_eq!(
        listed[0].closed_at_ms,
        Some(600),
        "the other waits its ten minutes"
    );
}

/// A session id that is not one of `session`'s: `number` is any count.
fn session_numbered(number: u32) -> SessionId {
    let mut bytes = [0xa5_u8; 16];
    bytes[..4].copy_from_slice(&number.to_be_bytes());
    SessionId::new(Uuid::from_bytes(bytes))
}

#[test]
fn closes_of_sessions_that_are_no_shells_create_in_flight_push_no_close_out() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Restore::open(directory.path().join(RESTORE_FILE), seams(&probe, &clock));

    // A shell's create is in flight, and three hundred sessions that no shell's create made (a
    // workflow's nodes) close before it: none of them is held.
    restore.expecting(session(1));
    for number in 1..=300 {
        restore.closed(session_numbered(number), ClosureReason::CloseRequested, 100);
    }
    assert_eq!(
        restore.shared.lock().early.len(),
        1,
        "only the create in flight is held"
    );

    // Its own close was asked for, and comes before its entry: no entry is made.
    restore.closed(session(1), ClosureReason::CloseRequested, 500);
    restore.created(session(1), Some("/work"));
    settled(&restore);
    assert!(
        entries(&restore).is_empty(),
        "a session closed on request is never listed, whatever other sessions closed before it"
    );

    // Control: a create in flight whose close was not asked for is listed with its close time.
    restore.expecting(session(2));
    restore.closed(session(2), ClosureReason::RootExit, 600);
    restore.created(session(2), Some("/work"));
    settled(&restore);
    assert_eq!(entries(&restore)[0].closed_at_ms, Some(600));
}

#[test]
fn the_oldest_create_in_flight_goes_where_the_set_is_full() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Restore::open(directory.path().join(RESTORE_FILE), seams(&probe, &clock));

    // The set holds MOST_EARLY creates. One more marks, and the one marked first goes. The marks
    // are made from the largest id to the smallest, so that the oldest mark is the largest id and
    // the newest the smallest: a set that drops the smallest id, or the first in its order, drops
    // another create than the oldest.
    let most = u32::try_from(MOST_EARLY).expect("a small count");
    for number in (1..=most + 1).rev() {
        restore.expecting(session_numbered(number));
    }
    assert_eq!(restore.shared.lock().early.len(), MOST_EARLY);
    let first = session_numbered(most + 1);
    let last = session_numbered(1);

    // A close of the oldest is not held, and its entry is made; a close of the newest is held.
    restore.closed(first, ClosureReason::CloseRequested, 100);
    restore.closed(last, ClosureReason::CloseRequested, 100);
    restore.created(first, Some("/work"));
    restore.created(last, Some("/work"));
    settled(&restore);
    let listed: Vec<SessionId> = entries(&restore)
        .iter()
        .map(|entry| entry.session_id)
        .collect();
    assert_eq!(
        listed,
        vec![first],
        "the oldest was pushed out and its close was lost, the newest kept its close"
    );
}

#[test]
fn a_create_does_not_wait_for_the_read_of_its_folder() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    probe.put("/work", present("/work", 5, VOLUME_A, 7));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Arc::new(Restore::open(
        directory.path().join(RESTORE_FILE),
        seams(&probe, &clock),
    ));
    let gate = Gate::closed();
    probe.hold_looks_at(&gate);

    // The look stands at the gate, as a mount that has stopped answering holds it.
    restore.created(session(1), Some("/work"));
    let listed = entries(&restore);
    let under_way = restore.live_threads();
    gate.release();

    assert_eq!(listed.len(), 1, "the create returned with its entry");
    assert_eq!(
        listed[0].folder,
        Some(asked_only("/work")),
        "the entry is made before the folder is read, with the path that was asked for"
    );
    assert_eq!(under_way, 1, "the look was still under way");

    settled(&restore);
    assert_eq!(
        entries(&restore)[0].folder,
        Some(saved("/work", VOLUME_A, 7)),
        "control: an answer in time fills the entry"
    );
}

/// The form of an entry whose folder no look in time confirmed: the path that the create asked
/// for, with no volume and no number.
fn asked_only(path: &str) -> Folder {
    Folder {
        path: path.to_owned(),
        volume: None,
        file_id: None,
    }
}

#[test]
fn a_look_that_finds_no_folder_leaves_none_and_one_that_cannot_read_leaves_the_asked_path() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    probe.put("/work", present("/work", 5, VOLUME_A, 7));
    probe.put("/denied", Look::Unreadable);
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Restore::open(directory.path().join(RESTORE_FILE), seams(&probe, &clock));

    restore.created(session(1), Some("/work"));
    restore.created(session(2), Some("/gone"));
    restore.created(session(3), Some("/denied"));
    settled(&restore);

    let listed = entries(&restore);
    assert_eq!(
        listed[0].folder,
        Some(saved("/work", VOLUME_A, 7)),
        "control: a folder that was found is kept as it was found"
    );
    assert_eq!(
        listed[1].folder, None,
        "a path that is no folder keeps no folder: the session started somewhere else"
    );
    assert_eq!(
        listed[2].folder,
        Some(asked_only("/denied")),
        "a path that could not be read keeps the path that was asked for"
    );
    assert_eq!(restore.notice(), None);
}

#[test]
fn a_path_that_is_a_file_is_no_folder_to_the_hosts_own_look() {
    let directory = tempfile::tempdir().expect("a directory");
    let file = directory.path().join("a-file");
    std::fs::write(&file, b"not a folder").expect("a file");

    assert_eq!(SystemProbe.look(&file), Look::Missing);
    assert!(
        matches!(SystemProbe.look(directory.path()), Look::Present { .. }),
        "control: a folder is found"
    );
}

#[test]
fn a_look_that_answers_after_its_bound_leaves_the_entry_with_the_path_that_was_asked_for() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    probe.put("/work", present("/work", 5, VOLUME_A, 7));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Arc::new(Restore::open(
        directory.path().join(RESTORE_FILE),
        seams(&probe, &clock),
    ));
    let gate = Gate::closed();
    probe.hold_looks_at(&gate);

    restore.created(session(1), Some("/work"));
    // The mount wakes up after the bound, and says what it holds then.
    clock.advance(READ_BOUND_MS + 1);
    gate.release();
    settled(&restore);

    let listed = entries(&restore);
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].folder,
        Some(asked_only("/work")),
        "a late answer is not taken, and the path that was asked for stays"
    );
}

#[test]
fn a_write_that_the_disk_holds_delays_no_path_that_changes_the_list() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let store = RecordingStore::held();
    let _frees = Releases(Arc::clone(&store.gate));
    let restore = Arc::new(Restore::open(
        PathBuf::from("unused"),
        seams_on(&store, &probe, &clock),
    ));
    let (done, finished) = std::sync::mpsc::channel();
    let paths = {
        let restore = Arc::clone(&restore);
        std::thread::spawn(move || {
            restore.created(session(1), Some("relative/dir"));
            restore.closed(session(1), ClosureReason::RootExit, 700);
            restore.created(session(2), Some("relative/dir"));
            restore.begin_boot(&boot(1), &BTreeSet::new());
            restore.sweep();
            restore.closed(session(2), ClosureReason::CloseRequested, 800);
            let _ = done.send(());
        })
    };
    let returned = finished.recv_timeout(Duration::from_secs(5)).is_ok();
    store.gate.release();
    paths.join().expect("the case's thread");
    assert!(
        returned,
        "a create, a close, the start's freeze and the sweep returned while a write was held"
    );

    // Once the disk answers, the file holds the list as the last of those left it.
    written(&restore);
    let lists = store.lists();
    let last = lists.last().expect("a write ended");
    assert_eq!(last.boot, Some(boot(1)));
    assert_eq!(
        last.entries.len(),
        1,
        "the close that was asked for took session 2 off"
    );
    assert_eq!(last.entries[0].session_id, session(1));
    assert_eq!(last.entries[0].closed_at_ms, Some(700));
}

#[test]
fn every_write_is_made_by_the_lists_own_writer_thread() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    // A store that answers at once: no case here depends on a held write, so a path that wrote on
    // the caller's thread would still return, and only the thread's name tells.
    let store = RecordingStore::open();
    let restore = Restore::open(PathBuf::from("unused"), seams_on(&store, &probe, &clock));
    restore.created(session(1), Some("relative/dir"));
    restore.closed(session(1), ClosureReason::RootExit, 700);
    restore.begin_boot(&boot(1), &BTreeSet::new());
    restore.sweep();
    written(&restore);

    let writers = store.writers();
    assert!(!writers.is_empty(), "control: the changes were written");
    assert!(
        writers
            .iter()
            .all(|name| name.as_deref() == Some("kr-restore-writer")),
        "a write was made on another thread than the writer's: {writers:?}"
    );
}

#[test]
fn a_later_snapshot_is_written_last_and_one_it_overtook_is_never_written() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let store = RecordingStore::held();
    let _frees = Releases(Arc::clone(&store.gate));
    let restore = Restore::open(PathBuf::from("unused"), seams_on(&store, &probe, &clock));

    // The writer takes the first snapshot and stands at the gate; the next two wait behind it.
    restore.created(session(1), Some("relative/dir"));
    store.wait_started(1);
    restore.created(session(2), Some("relative/dir"));
    restore.closed(session(1), ClosureReason::RootExit, 700);
    store.gate.release();
    written(&restore);

    let lists = store.lists();
    assert_eq!(
        lists.len(),
        2,
        "the snapshot that a newer one overtook was never written"
    );
    assert_eq!(
        lists[0].entries.len(),
        1,
        "control: the write that was under way is the first snapshot's"
    );
    assert_eq!(lists[1].entries.len(), 2);
    assert_eq!(
        lists[1].entries[0].closed_at_ms,
        Some(700),
        "the newest snapshot is the last one written"
    );
}

#[test]
fn nothing_that_a_thread_of_a_dropped_list_changes_reaches_the_file() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let store = RecordingStore::open();
    let restore = Restore::open(PathBuf::from("unused"), seams_on(&store, &probe, &clock));
    restore.created(session(1), Some("relative/dir"));
    written(&restore);
    assert_eq!(
        store.lists().len(),
        1,
        "control: a change made before the drop is written"
    );

    // A look that outlives the list holds what the list shares, and asks for a snapshot.
    let stale = Arc::clone(&restore.shared);
    drop(restore);
    let before = store.started();
    stale.fill(session(1), Some(saved("/work", VOLUME_A, 7)));
    wait_for(stale.outbox.settled());

    assert!(
        stale.lock().list.entries[0].folder.is_some(),
        "control: the late look changed the list in memory"
    );
    assert_eq!(
        store.started(),
        before,
        "no write reaches the file after the list is dropped"
    );
}

#[test]
fn a_drop_waits_for_a_write_the_disk_holds_then_flushes_the_newest_snapshot_and_ends() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let store = RecordingStore::held();
    let _frees = Releases(Arc::clone(&store.gate));
    let restore = Restore::open(PathBuf::from("unused"), seams_on(&store, &probe, &clock));
    restore.created(session(1), Some("relative/dir"));
    store.wait_started(1);
    restore.closed(session(1), ClosureReason::RootExit, 700);

    let outbox = Arc::clone(&restore.shared.outbox);
    let (done, dropped) = std::sync::mpsc::channel();
    let dropper = std::thread::spawn(move || {
        drop(restore);
        let _ = done.send(());
    });
    assert!(
        outbox.wait_stopped(Duration::from_secs(5)),
        "the drop stopped the writer's intake"
    );
    // A drop that did not wait would have returned by now; this wait can only end early.
    assert!(
        dropped.recv_timeout(Duration::from_millis(200)).is_err(),
        "the drop waits for the write that the disk holds"
    );
    store.gate.release();
    assert!(
        dropped.recv_timeout(Duration::from_secs(10)).is_ok(),
        "and returns once the disk answers"
    );
    dropper.join().expect("the case's thread");

    let lists = store.lists();
    assert_eq!(
        lists.len(),
        2,
        "the write that was held, and the newest snapshot that the drop flushed"
    );
    assert_eq!(lists[1].entries[0].closed_at_ms, Some(700));
}

/// A list that stands on one earlier boot, listing one session, ready to be frozen by the next.
fn list_with_a_session_in_the_boot_before(restore: &Restore) {
    restore.created(session(1), Some("relative/dir"));
    restore.begin_boot(&boot(1), &BTreeSet::new());
    written(restore);
}

#[test]
fn a_write_that_fails_is_tried_again_until_the_file_holds_the_boots_freeze() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let store = RecordingStore::open();
    let restore = Restore::open(PathBuf::from("unused"), seams_on(&store, &probe, &clock));
    list_with_a_session_in_the_boot_before(&restore);
    let (ended, started) = (store.lists().len(), store.started());
    assert!(
        ended >= 1,
        "control: the list before the freeze was written"
    );

    // The disk refuses the freeze three times and then takes it.
    store.fail_next(3);
    restore.begin_boot(&boot(2), &BTreeSet::new());
    // The writer tries again until the disk takes the freeze: wait, to a bound, for that write,
    // so that every try has been made before the lines are counted.
    for _ in 0..5_000 {
        if store.lists().len() == ended + 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let said = restore.shared.outbox.wait_said(2, Duration::from_secs(20));
    assert_eq!(
        said.len(),
        2,
        "a run of three failures and its mend is said twice, not once for each try"
    );

    assert_eq!(store.started(), started + 4, "three refused tries and one");
    let lists = store.lists();
    assert_eq!(lists.len(), ended + 1);
    let last = lists.last().expect("a write ended");
    assert_eq!(
        last.boot,
        Some(boot(2)),
        "the file holds the new boot's stamp"
    );
    assert_eq!(last.entries[0].state, State::Offered, "and the freeze");
    assert_eq!(
        restore.notice(),
        None,
        "the write that mended it clears the notice"
    );
    assert!(
        said[0].contains("the disk is full"),
        "the first failure says why"
    );
}

#[test]
fn a_newer_snapshot_ends_the_wait_for_a_retry_and_takes_the_place_of_the_one_that_failed() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let store = RecordingStore::open();
    store.fail_next(1);
    // A first wait of a minute: only the newer snapshot can end it inside the case's bound.
    let seams = Seams {
        write_retry_ms: 60_000,
        ..seams_on(&store, &probe, &clock)
    };
    let restore = Restore::open(PathBuf::from("unused"), seams);
    restore.created(session(1), Some("relative/dir"));
    written(&restore);
    assert!(
        restore.notice().is_some(),
        "control: the write that failed is said, and the retry waits"
    );
    assert!(store.lists().is_empty(), "control: nothing was written yet");

    restore.created(session(2), Some("relative/dir"));
    written(&restore);
    let lists = store.lists();
    assert_eq!(lists.len(), 1, "the newer snapshot is the one written");
    assert_eq!(lists[0].entries.len(), 2);
    assert_eq!(
        store.started(),
        2,
        "the snapshot that failed is not tried again"
    );
    assert_eq!(restore.notice(), None);
}

#[test]
fn a_stop_gives_the_snapshot_that_waits_for_its_retry_one_last_try() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let store = RecordingStore::open();
    store.fail_next(1);
    let seams = Seams {
        write_retry_ms: 60_000,
        ..seams_on(&store, &probe, &clock)
    };
    let restore = Restore::open(PathBuf::from("unused"), seams);
    restore.begin_boot(&boot(1), &BTreeSet::new());
    written(&restore);
    assert!(store.lists().is_empty(), "control: the first write failed");

    // The drop ends the minute's wait at once, and the writer's last try writes the stamp.
    let (done, dropped) = std::sync::mpsc::channel();
    let dropper = std::thread::spawn(move || {
        drop(restore);
        let _ = done.send(());
    });
    assert!(
        dropped.recv_timeout(Duration::from_secs(10)).is_ok(),
        "the stop ended the wait for the retry at once"
    );
    dropper.join().expect("the case's thread");
    let lists = store.lists();
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].boot, Some(boot(1)));
    assert_eq!(store.started(), 2);
}

#[test]
fn a_write_that_fails_at_the_stop_is_not_tried_again() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let store = RecordingStore::open();
    store.fail_next(2);
    let seams = Seams {
        write_retry_ms: 60_000,
        ..seams_on(&store, &probe, &clock)
    };
    let restore = Restore::open(PathBuf::from("unused"), seams);
    restore.begin_boot(&boot(1), &BTreeSet::new());
    written(&restore);
    let outbox = Arc::clone(&restore.shared.outbox);

    drop(restore);
    assert_eq!(
        store.started(),
        2,
        "the last try failed and nothing tried again"
    );
    assert!(store.lists().is_empty());
    assert_eq!(
        outbox.wait_said(1, Duration::ZERO).len(),
        1,
        "the two failures are one run, said once"
    );
}

/// The identity that a volume with none of its own shows on some platforms.
const NIL_VOLUME: &str = "00000000-0000-0000-0000-000000000000";

#[tokio::test]
async fn an_identity_of_all_zeros_reads_as_no_identity() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Arc::new(Restore::open(
        directory.path().join(RESTORE_FILE),
        seams(&probe, &clock),
    ));
    probe.mount(&[VOLUME_A]);
    probe.put("/work", present("/work", 5, NIL_VOLUME, 7));
    probe.put("/real", present("/real", 5, VOLUME_A, 8));
    restore.created(session(1), Some("/work"));
    restore.created(session(2), Some("/real"));
    settled(&restore);
    let listed = entries(&restore);
    assert_eq!(
        listed[0].folder,
        Some(Folder {
            path: "/work".to_owned(),
            volume: None,
            file_id: Some(7)
        }),
        "an identity of all zeros is not kept: the entry says the volume is unknown"
    );
    assert_eq!(
        listed[1].folder,
        Some(saved("/real", VOLUME_A, 8)),
        "control: a real identity is kept"
    );

    // A saved folder that names the all-zero identity, and a volume under the path that shows it,
    // is not the same folder: neither is an identity.
    let answers = restore
        .check(
            &[asked(3, Some(saved("/work", NIL_VOLUME, 7)), false)],
            true,
            Duration::from_secs(5),
        )
        .await;
    assert_eq!(answers, vec![(session(3), Answer::CannotCheck)]);
    probe.put("/gone", Look::Missing);
    let answers = restore
        .check(
            &[asked(4, Some(saved("/gone", NIL_VOLUME, 7)), false)],
            true,
            Duration::from_secs(5),
        )
        .await;
    assert_eq!(
        answers,
        vec![(session(4), Answer::CannotCheck)],
        "an all-zero identity is not 'not there yet' either"
    );
}

#[tokio::test]
async fn an_identity_that_two_mounted_volumes_show_answers_cannot_check() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Restore::open(directory.path().join(RESTORE_FILE), seams(&probe, &clock));
    probe.put("/work", present("/work", 5, VOLUME_A, 7));
    probe.put("/gone", Look::Missing);
    let (here, missing) = (
        asked(1, Some(saved("/work", VOLUME_A, 7)), false),
        asked(2, Some(saved("/gone", VOLUME_A, 7)), false),
    );

    probe.mount_table(&[VOLUME_A, INTERNAL], true);
    let answers = restore
        .check(
            &[here.clone(), missing.clone()],
            true,
            Duration::from_secs(5),
        )
        .await;
    assert_eq!(
        answers,
        vec![(session(1), Answer::Same), (session(2), Answer::Gone)],
        "control: one volume shows the identity"
    );

    // A disk was cloned: two mounted volumes show the identity, and it tells neither from the other.
    probe.mount_table(&[VOLUME_A, VOLUME_A], true);
    let answers = restore
        .check(&[here, missing], true, Duration::from_secs(5))
        .await;
    assert_eq!(
        answers,
        vec![
            (session(1), Answer::CannotCheck),
            (session(2), Answer::CannotCheck)
        ],
        "two volumes with one identity are not 'the same', and not 'gone' either"
    );
}

#[tokio::test]
async fn a_table_of_mounts_that_was_cut_never_proves_that_a_volume_is_absent() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Restore::open(directory.path().join(RESTORE_FILE), seams(&probe, &clock));
    probe.put("/ext/proj", Look::Missing);
    let saved_on_ext = asked(1, Some(saved("/ext/proj", EXTERNAL, 9)), false);

    probe.mount_table(&[INTERNAL], true);
    let answers = restore
        .check(
            std::slice::from_ref(&saved_on_ext),
            true,
            Duration::from_secs(5),
        )
        .await;
    assert_eq!(
        answers,
        vec![(session(1), Answer::NotThereYet)],
        "control: a whole table that does not show the volume says it is not there yet"
    );

    probe.mount_table(&[INTERNAL], false);
    let answers = restore
        .check(&[saved_on_ext], true, Duration::from_secs(5))
        .await;
    assert_eq!(
        answers,
        vec![(session(1), Answer::CannotCheck)],
        "a table that was cut or read in part proves nothing of what is not on it"
    );
    assert_eq!(
        probe.mounted(INTERNAL),
        Some(true),
        "and what the cut table shows is still there"
    );
}
