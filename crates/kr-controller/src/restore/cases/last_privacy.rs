//! Cases of the list's hook into privacy mode: the clear of the last folders, which has to end and
//! has to be true.
//!
//! Every case drives the hook through privacy mode's own `apply`, as the host does, over a
//! stand-in store that the case holds or opens. A wait of the hook has a bound of the case's own.

use kr_protocol::scalars::TimestampMs;
use kr_worker::privacy::{
    Enabling, Fenced, PrivacyGeneration, PrivacyMode, PrivacySubsystem, Step,
};

use super::*;

/// A folder name that no case's assertion text and no notice may carry.
const PLANTED: &str = "/home/planted-name-7731/private-project";

/// Writes a list of the current version whose entries each hold the last folder named for them.
fn seed(path: &Path, folders: &[(u8, &str)]) {
    let held = folders
        .iter()
        .map(|(id, folder)| {
            let mut held = entry(*id, u64::from(*id), State::Listed);
            held.last_folder = Some(saved(folder, VOLUME_A, 100 + u64::from(*id)));
            held
        })
        .collect();
    let bytes = list_of(Some(boot(1)), held).encode().expect("encodes");
    kr_ipc::paths::write_owner_only_file(path, &bytes).expect("write");
}

/// The last folders of the entries in memory.
fn last_folders(restore: &Restore) -> usize {
    entries(restore)
        .iter()
        .filter(|entry| entry.last_folder.is_some())
        .count()
}

/// One round of privacy mode over the hook alone, as the host takes it on each try.
fn round(hook: &mut RestorePrivacy) -> Enabling {
    let mut mode = PrivacyMode::new();
    mode.open_generation(TimestampMs::new(1));
    let mut hooks: [&mut dyn PrivacySubsystem; 1] = [hook];
    mode.apply(&mut hooks, TimestampMs::new(1))
}

/// Whether the bytes hold a last folder.
fn holds_last_folder(bytes: &[u8]) -> bool {
    String::from_utf8(bytes.to_vec())
        .expect("text")
        .contains("last_folder")
}

#[test]
fn the_clear_ends_once_the_disk_takes_it_and_the_file_then_holds_no_last_folder() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    seed(&path, &[(1, "/work/src"), (2, "/work/docs")]);
    let seeded = std::fs::read(&path).expect("the seeded file");
    assert!(
        holds_last_folder(&seeded),
        "control: the file holds last folders before the clear"
    );

    let store = RecordingStore::held();
    let restore = Restore::open(path, seams_on(&store, &probe, &clock));
    let _frees = Releases(Arc::clone(&store.gate));
    assert_eq!(
        last_folders(&restore),
        2,
        "control: the list read both last folders"
    );

    // The first round: the fence clears memory at once and asks for one write; the disk holds it,
    // so the removal is owed with a reason and the round ends.
    let mut short = restore.privacy().with_wait(Duration::from_millis(50));
    let first = round(&mut short);
    assert_eq!(
        first.fenced,
        vec![(
            "restore",
            Fenced {
                queues: 0,
                items: 2
            }
        )],
        "the fence says how many last folders it cleared"
    );
    assert_eq!(
        last_folders(&restore),
        0,
        "memory holds none from the fence"
    );
    let owed = first.unfinished("restore").expect("the clear is owed");
    assert_eq!(
        owed.step,
        Step::Remove,
        "the fence and the cancel went through"
    );
    assert!(
        !owed.unavailable.reason().is_empty(),
        "and the owing says why"
    );
    store.wait_started(1);
    assert!(
        store.lists().is_empty(),
        "nothing is written while the disk holds the write: the clear is owed, not done"
    );

    // The disk answers. The retry takes all of privacy mode's steps again, asks for no new write
    // (a fence that clears nothing takes no snapshot), and ends once the held write has landed.
    store.gate.release();
    let mut patient = restore.privacy().with_wait(Duration::from_secs(20));
    let second = round(&mut patient);
    assert!(
        second.unfinished("restore").is_none(),
        "the second round ends: {:?}",
        second.unfinished("restore")
    );
    assert_eq!(
        second.fenced,
        vec![("restore", Fenced::default())],
        "the second fence found nothing to clear"
    );
    assert_eq!(
        store.started(),
        1,
        "the retry asked for no write of its own: the one write is the first round's"
    );
    let lists = store.lists();
    assert_eq!(lists.len(), 1, "one write ended");
    assert!(
        lists[0]
            .entries
            .iter()
            .all(|entry| entry.last_folder.is_none()),
        "the file that was written holds no last folder: the clear is true"
    );
    assert_eq!(lists[0].entries.len(), 2, "and it holds the entries");
    assert!(
        lists[0].entries.iter().all(|entry| entry.folder.is_some()),
        "and the start folders stay"
    );
}

/// Plants a file that holds `bytes` at the name that a write of the list makes for its temporary
/// file, as a stop between the flush of the write and its rename leaves it, and a file at the name
/// that another writer of the directory makes. Returns the two.
fn plant_leftovers(directory: &Path, bytes: &[u8]) -> (PathBuf, PathBuf) {
    let own = directory.join(format!(".{RESTORE_FILE}.{}.tmp", kr_ipc::new_uuid()));
    let others = directory.join(format!(".{}.tmp", kr_ipc::new_uuid()));
    std::fs::write(&own, bytes).expect("planted");
    std::fs::write(&others, b"another writer's").expect("planted");
    (own, others)
}

#[test]
fn a_temporary_file_that_a_stop_left_goes_with_the_clear_and_no_other_file_does() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    seed(&path, &[(1, "/work/src")]);
    let restore = Restore::open(path.clone(), seams(&probe, &clock));
    let seeded = std::fs::read(&path).expect("the seeded file");
    // The stop came after this daemon started: the temporary file holds the last folder.
    let (own, others) = plant_leftovers(directory.path(), &seeded);
    assert!(
        holds_last_folder(&std::fs::read(&own).expect("planted")),
        "control: the temporary file holds the last folder"
    );

    let mut hook = restore.privacy().with_wait(Duration::from_secs(20));
    let ended = round(&mut hook);
    assert!(
        ended.unfinished("restore").is_none(),
        "the clear ends: {:?}",
        ended.unfinished("restore")
    );
    assert!(
        !holds_last_folder(&std::fs::read(&path).expect("the file")),
        "the file holds no last folder"
    );
    assert!(
        !own.exists(),
        "the temporary file that held it went with the clear"
    );
    assert!(
        others.exists(),
        "the temporary file of another writer stays"
    );
}

#[test]
fn a_temporary_file_that_a_stop_left_goes_at_the_start_of_a_list_that_writes() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    seed(&path, &[(1, "/work/src")]);
    let seeded = std::fs::read(&path).expect("the seeded file");
    let (own, others) = plant_leftovers(directory.path(), &seeded);

    // The superuser's list writes no file: what stands beside it is not its own to remove.
    let mut as_root = seams(&probe, &clock);
    as_root.root = true;
    drop(Restore::open(path.clone(), as_root));
    assert!(own.exists(), "a list that writes no file removes nothing");

    let restore = Restore::open(path, seams(&probe, &clock));
    assert!(!own.exists(), "the start removed the temporary file");
    assert!(
        others.exists(),
        "and left the temporary file of another writer"
    );
    drop(restore);
}

#[test]
fn the_clear_stays_owed_while_a_temporary_file_cannot_be_removed_and_while_a_write_is_under_way() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    seed(&path, &[(1, "/work/src")]);
    let store = RecordingStore::open();
    let restore = Restore::open(path, seams_on(&store, &probe, &clock));
    assert_eq!(store.removals(), 1, "the start asked for the removal");

    store.fail_removals(1);
    let mut hook = restore.privacy().with_wait(Duration::from_secs(20));
    let first = round(&mut hook);
    let owed = first.unfinished("restore").expect("the clear is owed");
    assert_eq!(owed.step, Step::Remove);
    assert!(
        owed.unavailable
            .reason()
            .contains("the temporary file is held"),
        "the owing carries the store's reason: {}",
        owed.unavailable.reason()
    );
    let second = round(&mut hook);
    assert!(
        second.unfinished("restore").is_none(),
        "the clear ends once the removal works: {:?}",
        second.unfinished("restore")
    );
    assert_eq!(store.removals(), 3, "each round asked once");

    // A write that is under way owns its temporary file: the removal asks nothing of the store.
    let held = RecordingStore::held();
    let plain = Restore::open(
        directory.path().join("plain"),
        seams_on(&held, &probe, &clock),
    );
    let _frees = Releases(Arc::clone(&held.gate));
    plain.created(session(5), Some("relative/dir"));
    held.wait_started(1);
    let asked = held.removals();
    let refused = plain
        .shared
        .outbox
        .remove_leftovers()
        .expect_err("a write is under way");
    assert!(refused.contains("being written"), "{refused}");
    assert_eq!(held.removals(), asked, "the store was not asked");
    held.gate.release();
    written(&plain);
    plain
        .shared
        .outbox
        .remove_leftovers()
        .expect("no write is under way");
    assert_eq!(held.removals(), asked + 1, "and now it is");
}

#[test]
fn a_refused_write_keeps_the_clear_owed_with_the_stores_reason_until_a_write_lands() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    seed(&path, &[(1, "/work/src")]);
    let store = RecordingStore::open();
    let restore = Restore::open(path, seams_on(&store, &probe, &clock));

    // The disk refuses every write for now. A write that ended is not a write that was taken.
    store.fail_next(1_000_000);
    let mut short = restore.privacy().with_wait(Duration::from_millis(100));
    let first = round(&mut short);
    let owed = first.unfinished("restore").expect("the clear is owed");
    assert_eq!(owed.step, Step::Remove);
    assert!(
        owed.unavailable.reason().contains("the disk is full"),
        "the owing carries the store's reason: {}",
        owed.unavailable.reason()
    );
    assert!(
        !restore
            .shared
            .outbox
            .wait_written_well(1, Duration::from_millis(1)),
        "the writer's own count of ended writes moved, and the disk took none"
    );
    assert!(store.lists().is_empty(), "control: no write has landed");

    // A retry while the disk still refuses is owed again, and asks for no new write.
    let again = round(&mut short);
    assert!(again.unfinished("restore").is_some(), "still owed");
    assert_eq!(
        restore.shared.outbox.made(),
        1,
        "the retry took no snapshot: the one in the outbox is the one owed"
    );

    // The disk takes the next try: the retry ends and the file is clear.
    store.fail_next(0);
    let mut patient = restore.privacy().with_wait(Duration::from_secs(20));
    let last = round(&mut patient);
    assert!(
        last.unfinished("restore").is_none(),
        "the retry ends once a write lands: {:?}",
        last.unfinished("restore")
    );
    let lists = store.lists();
    let landed = lists.last().expect("a write landed");
    assert!(
        landed
            .entries
            .iter()
            .all(|entry| entry.last_folder.is_none()),
        "the file that landed holds no last folder"
    );
    assert_eq!(
        restore.notice(),
        None,
        "and the write that mended it clears the notice"
    );
}

#[test]
fn a_fence_that_clears_nothing_takes_no_snapshot_and_a_list_with_nothing_to_clear_is_done_at_once()
{
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    seed(&path, &[(1, "/work/src")]);
    let store = RecordingStore::open();
    let restore = Restore::open(path, seams_on(&store, &probe, &clock));
    let mut hook = restore.privacy().with_wait(Duration::from_secs(20));

    assert_eq!(restore.shared.outbox.made(), 0, "control: no snapshot yet");
    let cleared = round(&mut hook);
    assert!(cleared.unfinished("restore").is_none());
    assert_eq!(
        restore.shared.outbox.made(),
        1,
        "control: a fence that clears a last folder takes one snapshot"
    );

    for _ in 0..3 {
        let again = round(&mut hook);
        assert!(again.unfinished("restore").is_none());
    }
    assert_eq!(
        restore.shared.outbox.made(),
        1,
        "a fence that has nothing to clear takes none, however often the host asks"
    );

    // A list that never held a last folder and has made no snapshot has nothing owed, even where
    // the disk holds every write.
    let held = RecordingStore::held();
    let plain = Restore::open(
        directory.path().join("plain"),
        seams_on(&held, &probe, &clock),
    );
    let _frees = Releases(Arc::clone(&held.gate));
    let mut quick = plain.privacy().with_wait(Duration::from_millis(50));
    let started = std::time::Instant::now();
    let over_nothing = round(&mut quick);
    assert!(
        over_nothing.unfinished("restore").is_none(),
        "nothing was cleared and nothing waits for the disk: done"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "and the round did not wait for the held disk"
    );
    assert_eq!(held.started(), 0, "and it asked for no write");

    // The control: the clear rides on the newest snapshot, so a pending write of any kind is
    // waited for, and the round says that the file may not be clear yet.
    plain.created(session(5), Some("relative/dir"));
    held.wait_started(1);
    let behind_a_write = round(&mut quick);
    assert!(
        behind_a_write.unfinished("restore").is_some(),
        "control: a write that is still pending keeps the clear owed"
    );
}

#[test]
fn a_list_that_writes_no_file_answers_done_and_leaves_the_file_as_it_is() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");

    // The superuser's list: it writes nothing, and a last folder in memory still goes.
    let held = RecordingStore::held();
    let _frees = Releases(Arc::clone(&held.gate));
    let mut as_root = seams_on(&held, &probe, &clock);
    as_root.root = true;
    let superuser = Restore::open(directory.path().join("root"), as_root);
    superuser.created(session(1), Some("relative/dir"));
    superuser.shared.lock().list.entries[0].last_folder = Some(saved("/work/src", VOLUME_A, 9));
    let mut hook = superuser.privacy().with_wait(Duration::from_millis(50));
    let round_as_root = round(&mut hook);
    assert!(
        round_as_root.unfinished("restore").is_none(),
        "no writer, nothing on disk that this host may change: done"
    );
    assert_eq!(
        last_folders(&superuser),
        0,
        "memory is cleared all the same"
    );
    assert_eq!(held.started(), 0, "and no write was asked for");

    // A list that stands on a file of a newer release keeps that file as it is, last folders
    // included, and says so.
    let newer = directory.path().join("newer");
    let mut value = serde_json::to_value(list_of(Some(boot(1)), vec![entry(1, 0, State::Offered)]))
        .expect("a value");
    value["version"] = serde_json::json!(record::VERSION + 1);
    value["entries"][0]["last_folder"] =
        serde_json::to_value(saved(PLANTED, VOLUME_A, 9)).expect("a value");
    let bytes = value.to_string().into_bytes();
    kr_ipc::paths::write_owner_only_file(&newer, &bytes).expect("write");
    let standing = Restore::open(newer.clone(), seams_on(&held, &probe, &clock));
    assert!(
        standing
            .notice()
            .expect("a notice")
            .contains("newer release"),
        "control: the list stands on a file of a newer release"
    );
    let mut on_newer = standing.privacy().with_wait(Duration::from_millis(50));
    let round_on_newer = round(&mut on_newer);
    assert!(round_on_newer.unfinished("restore").is_none(), "done");
    assert_eq!(held.started(), 0, "nothing was written");
    assert_eq!(
        std::fs::read(&newer).expect("the file"),
        bytes,
        "the newer release's file is as it was, and keeps what it holds"
    );

    // The control: a list that does write answers owed over the same held disk.
    let seeded = directory.path().join("account");
    seed(&seeded, &[(1, "/work/src")]);
    let account = Restore::open(seeded, seams_on(&held, &probe, &clock));
    let mut writing = account.privacy().with_wait(Duration::from_millis(50));
    let round_of_account = round(&mut writing);
    assert!(
        round_of_account.unfinished("restore").is_some(),
        "control: a list that writes owes its clear until the disk takes it"
    );
    held.gate.release();
}

#[test]
fn a_list_whose_writer_has_stopped_answers_unavailable() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    seed(&path, &[(1, "/work/src")]);
    let store = RecordingStore::open();
    let restore = Restore::open(path, seams_on(&store, &probe, &clock));
    let mut hook = restore.privacy().with_wait(Duration::from_secs(20));

    let mut plain = restore.privacy().with_wait(Duration::from_millis(50));
    assert!(
        plain.remove_retained(PrivacyGeneration::new(1)).is_ok(),
        "control: a writer that runs, with nothing made, has nothing owed"
    );

    restore.shared.outbox.stop();
    let stopped = round(&mut hook);
    let owed = stopped.unfinished("restore").expect("the clear is owed");
    assert_eq!(owed.step, Step::Remove);
    assert!(
        owed.unavailable.reason().contains("no longer written"),
        "{}",
        owed.unavailable.reason()
    );
}

#[test]
fn what_the_hook_keeps_says_that_privacy_mode_clears_the_last_folder() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Restore::open(directory.path().join("kept"), seams(&probe, &clock));
    let hook = restore.privacy();
    assert_eq!(hook.name(), "restore");
    assert_eq!(hook.outstanding(), Ok(0), "no work is left behind a clear");

    let kept = hook.kept();
    assert_eq!(kept.len(), 1);
    assert!(
        kept[0].what.contains("the folders sessions started in"),
        "control: the start folders are named as kept"
    );
    assert!(
        !kept[0].what.contains("last folder"),
        "the last folder is not named as kept"
    );
    assert!(
        kept[0]
            .why
            .contains("privacy mode clears the last folder that a shell was read in"),
        "{}",
        kept[0].why
    );
}

#[test]
fn a_file_that_was_refused_and_not_replaced_yet_is_replaced_by_the_clear() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let damaged = b"a damaged list that still names a last_folder: /work/src";
    kr_ipc::paths::write_owner_only_file(&path, damaged).expect("write");
    assert!(
        holds_last_folder(&std::fs::read(&path).expect("the file")),
        "control: the bytes on disk hold a last folder"
    );

    let store = RecordingStore::open();
    let restore = Restore::open(path, seams_on(&store, &probe, &clock));
    assert!(
        restore
            .notice()
            .is_some_and(|said| said.contains("not used")),
        "control: the file is refused and the list starts empty"
    );
    assert_eq!(store.started(), 0, "control: the start wrote nothing");

    // The list has nothing to clear, and the file still holds the bytes: the clear is not done
    // until a write has replaced them.
    let mut hook = restore.privacy().with_wait(Duration::from_secs(20));
    let first = round(&mut hook);
    assert!(
        first.unfinished("restore").is_none(),
        "the clear ended: {:?}",
        first.unfinished("restore")
    );
    let lists = store.lists();
    assert_eq!(lists.len(), 1, "a write replaced the file that was refused");
    assert!(lists[0].entries.is_empty(), "with the list as it stands");

    let again = round(&mut hook);
    assert!(again.unfinished("restore").is_none());
    assert_eq!(
        store.started(),
        1,
        "a second round asks for no write of its own"
    );
}

#[test]
fn a_list_that_a_crash_left_with_last_folders_is_cleared_when_the_hook_is_driven_after_the_open() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    seed(&path, &[(1, "/work/src"), (2, "/work/docs")]);
    let on_disk = |path: &Path| {
        kr_ipc::paths::read_owner_only_file(path, FILE_LIMIT)
            .expect("a read")
            .expect("the file")
    };
    assert!(
        holds_last_folder(&on_disk(&path)),
        "control: the file the crash left holds last folders"
    );

    // The start opens the list and takes it through privacy mode's steps, as `resume` does.
    let restore = Restore::open(path.clone(), seams(&probe, &clock));
    let mut hook = restore.privacy().with_wait(Duration::from_secs(20));
    let resumed = round(&mut hook);
    assert!(resumed.unfinished("restore").is_none(), "the clear ended");
    written(&restore);
    assert!(
        !holds_last_folder(&on_disk(&path)),
        "the file on disk holds no last folder after the start's clear"
    );
    let again = Restore::open(path, seams(&probe, &clock));
    assert_eq!(last_folders(&again), 0, "and the next start reads none");
    assert_eq!(
        entries(&again).len(),
        2,
        "the entries and their start folders stay"
    );
}

#[test]
fn no_folder_name_is_in_what_the_hook_says() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    seed(&path, &[(1, PLANTED)]);
    let seeded = std::fs::read(&path).expect("the seeded file");
    assert!(
        String::from_utf8(seeded).expect("text").contains(PLANTED),
        "control: the planted name is in the list's own bytes, so a case can see it"
    );

    let store = RecordingStore::open();
    let restore = Restore::open(path, seams_on(&store, &probe, &clock));
    store.fail_next(1_000_000);
    let mut hook = restore.privacy().with_wait(Duration::from_millis(100));
    let refused = round(&mut hook);
    let owed = refused
        .unfinished("restore")
        .expect("owed over a refused write");
    let said = [
        owed.unavailable.reason().to_owned(),
        format!("{hook:?}"),
        format!("{owed:?}"),
        restore.notice().unwrap_or_default(),
        hook.kept()
            .iter()
            .map(|kept| format!("{} {}", kept.what, kept.why))
            .collect::<String>(),
    ];
    for text in said {
        assert!(!text.contains(PLANTED), "a folder name is in: {text}");
        assert!(
            !text.contains("planted-name"),
            "a folder name is in: {text}"
        );
    }
    store.fail_next(0);
}
