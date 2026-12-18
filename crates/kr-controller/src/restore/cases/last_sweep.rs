//! Cases of the sweep of the shells' folders.
//!
//! The system's record of a process's folder, the folder look, the mounts and the clock all stand
//! behind the list's seams, so no case reads a real process. A case sets where the system says a
//! shell works with `stand_in`, and what a look at that path finds with the probe's own looks. A
//! look that never returns is held at a gate that the case opens at its end, and every wait has a
//! bound of its own.

use kr_protocol::identity::ProcessStartSource;
use kr_protocol::scalars::TimestampMs;
use kr_worker::privacy::{PrivacyGeneration, PrivacyMode, PrivacySubsystem};

use super::*;
use crate::privacy::Published;
use crate::restore::sweep::agreed;

/// The device that every folder of the cases is on.
const DEVICE: u64 = 5;

/// The root process of the session numbered `number`.
fn shell(number: u64) -> ProcessStartIdentity {
    ProcessStartIdentity::new(1_000 + number, ProcessStartSource::LinuxProcStat, 77)
}

/// A list on a stand-in probe and a store that takes every write, with the state of privacy mode
/// that the case moves.
struct World {
    restore: Restore,
    store: Arc<RecordingStore>,
    probe: Arc<FakeProbe>,
    privacy: PrivacyState,
    _directory: tempfile::TempDir,
}

fn a_list(change: impl FnOnce(&mut Seams)) -> World {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    let privacy = PrivacyState::default();
    let store = RecordingStore::open();
    let directory = tempfile::tempdir().expect("a directory");
    let mut seams = seams_on(&store, &probe, &clock);
    seams.privacy = privacy.clone();
    change(&mut seams);
    let restore = Restore::open(directory.path().join(RESTORE_FILE), seams);
    World {
        restore,
        store,
        probe,
        privacy,
        _directory: directory,
    }
}

/// Waits, to a bound, until `done` holds.
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..5_000 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("{what} did not come");
}

impl World {
    /// A session numbered `id` that started in `start` (on a folder with the number `inode`) and
    /// whose root process is reported: the system says the shell works there.
    fn shell_in(&self, id: u8, start: &str, inode: u64) -> ProcessStartIdentity {
        self.probe
            .put(start, present(start, DEVICE, VOLUME_A, inode));
        self.restore.created(session(id), Some(start));
        settled(&self.restore);
        let process = shell(u64::from(id));
        self.probe.stand_in(&process, start, DEVICE, inode);
        self.restore.rooted(session(id), process.clone());
        process
    }

    /// The shell now works in `path`, and a look at it finds the folder the system names.
    fn moves_to(&self, process: &ProcessStartIdentity, path: &str, inode: u64) {
        self.probe.put(path, present(path, DEVICE, VOLUME_A, inode));
        self.probe.stand_in(process, path, DEVICE, inode);
    }

    /// One sweep of the reads, to its end.
    fn sweep(&self) {
        wait_for(self.restore.shared.read_folders());
    }

    fn entry_of(&self, id: u8) -> Entry {
        entries(&self.restore)
            .into_iter()
            .find(|entry| entry.session_id == session(id))
            .expect("the session's entry")
    }

    fn last(&self, id: u8) -> Option<Folder> {
        self.entry_of(id).last_folder
    }

    /// How many snapshots the list has handed to its writer.
    fn made(&self) -> u64 {
        self.restore.shared.outbox.made()
    }
}

/// The last folder of a shell that began in `/work` and was then read in `path`, where a look at
/// `path` finds `look` and the system names the folder on `DEVICE` with the number 8.
fn last_after_moving_to(path: &str, look: Look) -> Option<Folder> {
    let world = a_list(|_| {});
    let process = world.shell_in(1, "/work", 7);
    world.sweep();
    world.probe.stand_in(&process, path, DEVICE, 8);
    world.probe.put(path, look);
    world.sweep();
    world.last(1)
}

#[test]
fn a_moved_shell_is_in_its_entry_after_one_sweep_and_the_start_folder_is_not_touched() {
    let world = a_list(|_| {});
    let process = world.shell_in(1, "/work", 7);

    world.sweep();
    assert_eq!(
        world.last(1),
        None,
        "control: a shell that is still in its start folder has no last folder"
    );
    assert_eq!(
        world.probe.looks_begun(),
        2,
        "the first reading of a session is looked at: the create's look and this one"
    );

    world.moves_to(&process, "/work/src", 8);
    world.sweep();
    assert_eq!(world.last(1), Some(saved("/work/src", VOLUME_A, 8)));
    assert_eq!(
        world.entry_of(1).folder,
        Some(saved("/work", VOLUME_A, 7)),
        "the start folder is as it was"
    );

    // What is on disk is what a daemon that starts again reads.
    written(&world.restore);
    let lists = world.store.lists();
    let newest = lists.last().expect("a write ended");
    assert_eq!(
        newest.entries[0].last_folder,
        Some(saved("/work/src", VOLUME_A, 8)),
        "the file holds the last folder"
    );
}

#[test]
fn shells_that_moved_in_one_sweep_make_one_snapshot_and_one_move_for_each_sweep_makes_one_each() {
    let world = a_list(|_| {});
    let shells: Vec<(u8, ProcessStartIdentity)> = (1..=3_u8)
        .map(|id| (id, world.shell_in(id, &format!("/w{id}"), u64::from(id))))
        .collect();
    world.sweep();

    let before = world.made();
    for (id, process) in &shells {
        world.moves_to(process, &format!("/w{id}/src"), 10 + u64::from(*id));
    }
    world.sweep();
    for (id, _) in &shells {
        assert_eq!(
            world.last(*id),
            Some(saved(&format!("/w{id}/src"), VOLUME_A, 10 + u64::from(*id))),
            "each shell that moved is in its entry"
        );
    }
    assert_eq!(
        world.made(),
        before + 1,
        "all the moves of one sweep make one snapshot"
    );

    // Control: a move in each of three sweeps makes a snapshot for each.
    let before = world.made();
    for (id, process) in &shells {
        world.moves_to(process, &format!("/w{id}/lib"), 20 + u64::from(*id));
        world.sweep();
    }
    assert_eq!(world.made(), before + 3, "control: one for each sweep");
}

#[test]
fn a_shell_that_did_not_move_is_not_looked_at_again_and_makes_no_snapshot() {
    let world = a_list(|_| {});
    let process = world.shell_in(1, "/work", 7);
    world.moves_to(&process, "/work/src", 8);
    world.sweep();
    assert_eq!(world.last(1), Some(saved("/work/src", VOLUME_A, 8)));
    let (looks, made) = (world.probe.looks_begun(), world.made());

    world.sweep();
    world.sweep();
    assert_eq!(
        world.probe.looks_begun(),
        looks,
        "a reading that is the one remembered is not looked at"
    );
    assert_eq!(
        world.made(),
        made,
        "and nothing moved, so nothing is written"
    );

    // The twin: a move is looked at and makes one snapshot.
    world.moves_to(&process, "/work/lib", 9);
    world.sweep();
    assert_eq!(world.probe.looks_begun(), looks + 1);
    assert_eq!(world.made(), made + 1);
}

#[test]
fn a_folder_made_again_at_the_same_path_reads_as_new() {
    let world = a_list(|_| {});
    let process = world.shell_in(1, "/work", 7);
    world.moves_to(&process, "/work/src", 8);
    world.sweep();
    assert_eq!(world.last(1), Some(saved("/work/src", VOLUME_A, 8)));

    // The folder was removed and made again: the path and the device are the ones remembered, the
    // number is new.
    world.moves_to(&process, "/work/src", 9);
    world.sweep();
    assert_eq!(
        world.last(1),
        Some(saved("/work/src", VOLUME_A, 9)),
        "the new number is a new reading, and the folder is read again"
    );
}

#[test]
fn a_look_that_disagrees_with_the_systems_folder_keeps_the_earlier_last_folder() {
    // Control: a look that finds the folder the system names is kept.
    assert_eq!(
        last_after_moving_to("/work/src", present("/work/src", DEVICE, VOLUME_A, 8)),
        Some(saved("/work/src", VOLUME_A, 8)),
        "control: the device and the number agree"
    );
    // Each number alone: the other holds and the folder is not read.
    assert_eq!(
        last_after_moving_to("/work/src", present("/work/src", DEVICE + 1, VOLUME_A, 8)),
        None,
        "another device alone disagrees"
    );
    assert_eq!(
        last_after_moving_to("/work/src", present("/work/src", DEVICE, VOLUME_A, 9)),
        None,
        "another number alone disagrees"
    );
    // A path that the list cannot keep is not read, though everything agrees.
    let odd = "/work/a\nb";
    assert_eq!(
        last_after_moving_to(odd, present(odd, DEVICE, VOLUME_A, 8)),
        None,
        "a folder whose path holds a control character is not kept"
    );

    // The earlier last folder stays where a later reading disagrees.
    let world = a_list(|_| {});
    let process = world.shell_in(1, "/work", 7);
    world.moves_to(&process, "/work/src", 8);
    world.sweep();
    world.probe.stand_in(&process, "/work/lib", DEVICE, 9);
    world
        .probe
        .put("/work/lib", present("/work/lib", DEVICE, VOLUME_A, 10));
    world.sweep();
    assert_eq!(
        world.last(1),
        Some(saved("/work/src", VOLUME_A, 8)),
        "the earlier last folder stays"
    );
}

#[test]
fn the_device_and_the_number_decide_and_the_spelling_of_the_paths_does_not() {
    // The system names the folder by a link, and the look resolves it: the numbers are the system's
    // own, so the folder is kept under the real path the look found.
    assert_eq!(
        last_after_moving_to("/work/link", present("/work/src", DEVICE, VOLUME_A, 8)),
        Some(saved("/work/src", VOLUME_A, 8)),
        "a real path that differs from the system's spelling is kept where the numbers agree"
    );
    // The twins: the same spelling difference with a number that disagrees is not read.
    assert_eq!(
        last_after_moving_to("/work/link", present("/work/src", DEVICE, VOLUME_A, 9)),
        None,
        "another number alone disagrees, whatever the spelling"
    );
    assert_eq!(
        last_after_moving_to("/work/link", present("/work/src", DEVICE + 1, VOLUME_A, 8)),
        None,
        "another device alone disagrees, whatever the spelling"
    );
    // As a pure rule: the system's path is not read by it, so a reading that gave none agrees by
    // its numbers too, and the real path the look found is what the list keeps.
    let read = |path: Option<&str>| WorkingDirectory {
        device: DEVICE,
        file_id: 8,
        path: path.map(PathBuf::from),
    };
    let look = present("/work/src", DEVICE, VOLUME_A, 8);
    let expected = Some(saved("/work/src", VOLUME_A, 8));
    assert_eq!(agreed(&read(Some("/work/src")), &look), expected);
    assert_eq!(agreed(&read(Some("/private/work/src")), &look), expected);
    assert_eq!(agreed(&read(None), &look), expected);
    assert_eq!(
        agreed(
            &read(Some("/work/src")),
            &present("/work/src", DEVICE, VOLUME_A, 9)
        ),
        None,
        "control: a number that differs agrees with no spelling"
    );
}

#[test]
fn the_32_bit_form_of_a_device_number_is_the_same_device_on_macos_only() {
    let read = WorkingDirectory {
        device: 0xffff_ffff_8000_0001,
        file_id: 8,
        path: Some(PathBuf::from("/work/src")),
    };
    let look = |device| present("/work/src", device, VOLUME_A, 8);
    assert_eq!(
        agreed(&read, &look(0x8000_0001)).is_some(),
        cfg!(target_vendor = "apple"),
        "the number as the standard library widens it and the kernel's own record are one device \
         on macOS, and no claim of the kind elsewhere"
    );
    assert!(
        agreed(&read, &look(0x8000_0002)).is_none(),
        "control: a number that differs in its low bits is another device"
    );
    let same = WorkingDirectory {
        device: 0x0801,
        ..read
    };
    assert!(
        agreed(&same, &look(0x0801)).is_some(),
        "control: equal numbers agree"
    );
    assert!(
        agreed(&same, &Look::Missing).is_none() && agreed(&same, &Look::Unreadable).is_none(),
        "a look that found no folder agrees with nothing"
    );
}

#[test]
fn a_missing_and_an_unreadable_folder_keep_the_earlier_last_folder_and_only_the_unreadable_is_tried_again()
 {
    let world = a_list(|_| {});
    let process = world.shell_in(1, "/work", 7);
    world.moves_to(&process, "/work/src", 8);
    world.sweep();
    assert_eq!(
        world.last(1),
        Some(saved("/work/src", VOLUME_A, 8)),
        "set up: the shell has a last folder"
    );

    // The folder is missing now: the earlier last folder stays.
    world.probe.stand_in(&process, "/work/gone", DEVICE, 9);
    world.probe.put("/work/gone", Look::Missing);
    world.sweep();
    assert_eq!(
        world.last(1),
        Some(saved("/work/src", VOLUME_A, 8)),
        "a missing folder keeps it"
    );
    let looks = world.probe.looks_begun();
    world.sweep();
    assert_eq!(
        world.probe.looks_begun(),
        looks,
        "a look that answered 'missing' is an answer: the same reading is not looked at again"
    );

    // The look cannot be made: the earlier last folder stays, and the next sweep looks again.
    world.probe.stand_in(&process, "/work/odd", DEVICE, 10);
    world.probe.put("/work/odd", Look::Unreadable);
    world.sweep();
    assert_eq!(
        world.last(1),
        Some(saved("/work/src", VOLUME_A, 8)),
        "an unreadable folder keeps it"
    );
    let looks = world.probe.looks_begun();
    world.sweep();
    assert_eq!(
        world.probe.looks_begun(),
        looks + 1,
        "a look that could not be made is made again at the next sweep"
    );
    world
        .probe
        .put("/work/odd", present("/work/odd", DEVICE, VOLUME_A, 10));
    world.sweep();
    assert_eq!(
        world.last(1),
        Some(saved("/work/odd", VOLUME_A, 10)),
        "and the look that then answers is taken"
    );
}

#[test]
fn a_shell_that_goes_back_to_its_start_folder_has_no_last_folder() {
    let world = a_list(|_| {});
    let process = world.shell_in(1, "/work", 7);
    world.moves_to(&process, "/work/src", 8);
    world.sweep();
    assert_eq!(
        world.last(1),
        Some(saved("/work/src", VOLUME_A, 8)),
        "set up: away from the start folder"
    );

    world.moves_to(&process, "/work", 7);
    world.sweep();
    assert_eq!(
        world.last(1),
        None,
        "a folder equal to the start folder, by path and identity, sets none"
    );
    assert_eq!(
        world.entry_of(1).folder,
        Some(saved("/work", VOLUME_A, 7)),
        "and the start folder is as it was"
    );
}

#[test]
fn a_closed_session_a_changed_start_value_and_a_list_that_is_not_written_are_not_read() {
    // A closed session: read while it lives (twin), not once it has closed.
    let world = a_list(|_| {});
    let kept = world.shell_in(1, "/work", 7);
    let closed = world.shell_in(2, "/other", 17);
    world
        .restore
        .closed(session(2), ClosureReason::RootExit, 5_000);
    world.moves_to(&kept, "/work/src", 8);
    world.moves_to(&closed, "/other/src", 18);
    world.sweep();
    assert_eq!(
        world.last(1),
        Some(saved("/work/src", VOLUME_A, 8)),
        "twin: the session that lives is read"
    );
    assert_eq!(world.last(2), None, "a session that has closed is not read");
    assert_eq!(
        world.probe.identities_read(),
        vec![kept.clone()],
        "and nothing is read of its process"
    );

    // A changed start value: the system holds the pid under another start value, and the session
    // is read by the identity that was reported, with its start value.
    let (world, process) = world_with_one_shell();
    let reborn =
        ProcessStartIdentity::new(process.pid.get(), ProcessStartSource::LinuxProcStat, 78);
    world.probe.ended(&process);
    world.probe.stand_in(&reborn, "/work/src", DEVICE, 8);
    world
        .probe
        .put("/work/src", present("/work/src", DEVICE, VOLUME_A, 8));
    world.sweep();
    assert_eq!(
        world.last(1),
        None,
        "another process under the same identifier is not the shell"
    );
    assert_eq!(
        world.probe.identities_read(),
        vec![process.clone()],
        "the read asked for the identity that was reported"
    );
    // Twin: the process that was reported, read by that identity, is read.
    world.probe.stand_in(&process, "/work/src", DEVICE, 8);
    world.sweep();
    assert_eq!(world.last(1), Some(saved("/work/src", VOLUME_A, 8)));

    // A host that writes no list reads nothing, and the one that does (twin) reads.
    let root = a_list(|seams| seams.root = true);
    let process = root.shell_in(1, "/work", 7);
    root.moves_to(&process, "/work/src", 8);
    root.sweep();
    assert_eq!(
        root.probe.reads_made(),
        0,
        "a list that writes no file is not read"
    );
    assert_eq!(root.last(1), None);
    let writing = a_list(|_| {});
    let process = writing.shell_in(1, "/work", 7);
    writing.moves_to(&process, "/work/src", 8);
    writing.sweep();
    assert_eq!(
        writing.probe.reads_made(),
        1,
        "twin: a list that is written is read"
    );
}

/// A list with session 1 in `/work`, read once.
fn world_with_one_shell() -> (World, ProcessStartIdentity) {
    let world = a_list(|_| {});
    let process = world.shell_in(1, "/work", 7);
    world.sweep();
    // The first reading is of the start folder; the reads of it are forgotten for the case that
    // counts the reads that follow.
    world.probe.read.lock().expect("the reads").clear();
    (world, process)
}

#[test]
fn a_session_without_an_entry_or_without_an_identity_is_not_read_and_an_identity_is_kept_by_value()
{
    let world = a_list(|_| {});
    world.restore.rooted(session(5), shell(5));
    assert!(
        world.restore.shared.lock().roots.is_empty(),
        "a session with no entry is not kept"
    );

    // A session with an entry and no identity is not read; with one (twin) it is.
    world.restore.created(session(1), Some("/work"));
    settled(&world.restore);
    world.sweep();
    assert_eq!(world.probe.reads_made(), 0, "no identity, no read");
    let process = shell(1);
    world.probe.stand_in(&process, "/work", DEVICE, 7);
    world.restore.rooted(session(1), process.clone());
    world.sweep();
    assert_eq!(
        world.probe.reads_made(),
        1,
        "twin: with an identity it is read"
    );

    // The same identity again keeps what was read of it, another identity forgets it.
    let looks = world.probe.looks_begun();
    world.restore.rooted(session(1), process.clone());
    world.sweep();
    assert_eq!(
        world.probe.looks_begun(),
        looks,
        "the same identity keeps the remembered reading"
    );
    let other = ProcessStartIdentity::new(2_000, ProcessStartSource::LinuxProcStat, 5);
    world.probe.stand_in(&other, "/work", DEVICE, 7);
    world.restore.rooted(session(1), other);
    world.sweep();
    assert_eq!(
        world.probe.looks_begun(),
        looks + 1,
        "another identity is read as a new one"
    );
}

#[test]
fn a_stalled_look_holds_one_place_and_the_sweep_leaves_half_of_the_places_and_a_create_its_own() {
    let gate = Gate::closed();
    let world = a_list(|seams| {
        seams.most_threads = 4;
        seams.sweep_bound_ms = 400;
    });
    // Declared after the list, so the gate opens before the list's drop joins its writer.
    let _frees = Releases(Arc::clone(&gate));
    let shells: Vec<(u8, ProcessStartIdentity)> = (1..=4_u8)
        .map(|id| (id, world.shell_in(id, &format!("/w{id}"), u64::from(id))))
        .collect();
    world.sweep();
    for (id, process) in &shells {
        world.moves_to(process, &format!("/w{id}/src"), 10 + u64::from(*id));
    }

    // Every look now stands at the gate.
    world.probe.hold_looks_at(&gate);
    let begun = world.probe.looks_begun();
    world.sweep();
    wait_until("the two reads' looks", || {
        world.probe.looks_begun() == begun + 2
    });
    assert_eq!(
        world.restore.live_threads(),
        2,
        "the sweep takes a place only while fewer than half of the four are held"
    );

    // A second sweep starts no second look for a session whose look has not returned, and the
    // places that are held are half: it takes no place.
    world.sweep();
    assert_eq!(
        world.probe.looks_begun(),
        begun + 2,
        "no second look is begun while two stand and half the places are held"
    );
    assert_eq!(world.restore.live_threads(), 2);

    // A create's look still finds a place.
    world
        .probe
        .put("/new", present("/new", DEVICE, VOLUME_A, 99));
    world.restore.created(session(9), Some("/new"));
    assert_eq!(
        world.restore.notice(),
        None,
        "a place was free for the look at a new session's folder"
    );
    assert_eq!(world.restore.live_threads(), 3);

    // The looks return, the places come back, and the next sweep reads every shell: the reads that
    // were cut at the bound left their readings unremembered.
    gate.release();
    settled(&world.restore);
    world.sweep();
    for (id, _) in &shells {
        assert_eq!(
            world.last(*id),
            Some(saved(&format!("/w{id}/src"), VOLUME_A, 10 + u64::from(*id))),
            "after the looks returned, a look is made again and taken"
        );
    }
}

#[tokio::test]
async fn a_result_begun_under_an_older_generation_is_dropped_whatever_state_it_ends_in() {
    for toggled in [false, true] {
        let gate = Gate::closed();
        let world = a_list(|seams| seams.sweep_bound_ms = 20_000);
        let _frees = Releases(Arc::clone(&gate));
        let process = world.shell_in(1, "/work", 7);
        world.restore.shared.read_folders().await;
        world.moves_to(&process, "/work/src", 8);
        world.probe.hold_looks_at(&gate);
        let begun = world.probe.looks_begun();

        // Privacy mode goes on and off again while the look stands: the state it ends in is the
        // one it began in, and only the generation tells the two apart.
        let sweep = world.restore.shared.read_folders();
        let change = async {
            for _ in 0..5_000 {
                if world.probe.looks_begun() == begun + 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            assert_eq!(world.probe.looks_begun(), begun + 1, "the look began");
            if toggled {
                let on = Published {
                    generation: PrivacyGeneration::new(1),
                    private: true,
                    ..Published::default()
                };
                world.privacy.set(on);
                let off = Published {
                    generation: PrivacyGeneration::new(2),
                    private: false,
                    ..Published::default()
                };
                world.privacy.set(off);
            }
            gate.release();
        };
        tokio::join!(sweep, change);
        settled(&world.restore);

        if toggled {
            assert_eq!(
                world.last(1),
                None,
                "a result of an older generation is dropped"
            );
            // Turning it off resumes at the next sweep.
            world.restore.shared.read_folders().await;
            assert_eq!(
                world.last(1),
                Some(saved("/work/src", VOLUME_A, 8)),
                "the next sweep reads the shell again"
            );
        } else {
            assert_eq!(
                world.last(1),
                Some(saved("/work/src", VOLUME_A, 8)),
                "control: with no change of privacy mode the result is taken"
            );
        }
    }
}

/// Privacy mode goes on and off again, which moves the generation by two and leaves the state as it
/// was.
fn privacy_mode_goes_on_and_off(world: &World) {
    world.privacy.set(Published {
        generation: PrivacyGeneration::new(1),
        private: true,
        ..Published::default()
    });
    world.privacy.set(Published {
        generation: PrivacyGeneration::new(2),
        private: false,
        ..Published::default()
    });
}

#[tokio::test]
async fn a_sweep_whose_look_was_held_begins_no_read_after_privacy_mode_took_effect() {
    for toggled in [false, true] {
        let gate = Gate::closed();
        // Two places, of which the sweep takes one: its jobs run one after another on one thread.
        let world = a_list(|seams| {
            seams.most_threads = 2;
            seams.sweep_bound_ms = 20_000;
        });
        // Declared after the list, so the gate opens before the list's drop joins its writer.
        let _frees = Releases(Arc::clone(&gate));
        let first = world.shell_in(1, "/w1", 1);
        let second = world.shell_in(2, "/w2", 2);
        world.restore.shared.read_folders().await;
        // The thread of that sweep gives its place back, so that the next sweep can take it.
        settled(&world.restore);
        world.moves_to(&first, "/w1/src", 11);
        world.moves_to(&second, "/w2/src", 12);
        world.probe.hold_looks_at(&gate);
        let (reads, begun) = (world.probe.reads_made(), world.probe.looks_begun());

        // The look of the job that runs first stands at the gate while privacy mode takes effect.
        let sweep = world.restore.shared.read_folders();
        let change = async {
            for _ in 0..5_000 {
                if world.probe.looks_begun() == begun + 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            assert_eq!(world.probe.looks_begun(), begun + 1, "the first look began");
            assert_eq!(
                world.probe.reads_made(),
                reads + 1,
                "the other job has not begun"
            );
            if toggled {
                privacy_mode_goes_on_and_off(&world);
            }
            gate.release();
        };
        tokio::join!(sweep, change);
        settled(&world.restore);

        if toggled {
            assert_eq!(
                world.probe.reads_made(),
                reads + 1,
                "no folder is read once privacy mode has taken effect"
            );
            assert_eq!(world.probe.looks_begun(), begun + 1);
        } else {
            assert_eq!(
                world.probe.reads_made(),
                reads + 2,
                "control: with no change of privacy mode the other job reads its folder"
            );
            assert_eq!(world.probe.looks_begun(), begun + 2);
        }
    }
}

#[tokio::test]
async fn a_sweep_whose_read_was_held_makes_no_look_after_privacy_mode_took_effect() {
    for toggled in [false, true] {
        let gate = Gate::closed();
        let world = a_list(|seams| seams.sweep_bound_ms = 20_000);
        // Declared after the list, so the gate opens before the list's drop joins its writer.
        let _frees = Releases(Arc::clone(&gate));
        let process = world.shell_in(1, "/work", 7);
        world.restore.shared.read_folders().await;
        // The thread of that sweep gives its place back, so that the next sweep can take it.
        settled(&world.restore);
        world.moves_to(&process, "/work/src", 8);
        world.probe.hold_reads_at(&gate);
        let (reads, begun) = (world.probe.reads_made(), world.probe.looks_begun());

        // The read of the process's folder stands at the gate while privacy mode takes effect.
        let sweep = world.restore.shared.read_folders();
        let change = async {
            for _ in 0..5_000 {
                if world.probe.reads_made() == reads + 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            assert_eq!(world.probe.reads_made(), reads + 1, "the read began");
            assert_eq!(
                world.probe.looks_begun(),
                begun,
                "no look begins while the read waits"
            );
            if toggled {
                privacy_mode_goes_on_and_off(&world);
            }
            gate.release();
        };
        tokio::join!(sweep, change);
        settled(&world.restore);

        if toggled {
            assert_eq!(
                world.probe.looks_begun(),
                begun,
                "no look is made once privacy mode has taken effect"
            );
            assert_eq!(world.last(1), None);
        } else {
            assert_eq!(
                world.probe.looks_begun(),
                begun + 1,
                "control: with no change of privacy mode the folder is looked at"
            );
            assert_eq!(world.last(1), Some(saved("/work/src", VOLUME_A, 8)));
        }
    }
}

/// One round of privacy mode over the hook alone, as the host takes it on each try.
fn round(hook: &mut RestorePrivacy) {
    let mut mode = PrivacyMode::new();
    mode.open_generation(TimestampMs::new(1));
    let mut hooks: [&mut dyn PrivacySubsystem; 1] = [hook];
    let ended = mode.apply(&mut hooks, TimestampMs::new(1));
    assert!(
        ended.unfinished("restore").is_none(),
        "the clear ends: {:?}",
        ended.unfinished("restore")
    );
}

#[test]
fn no_folder_is_read_while_privacy_mode_stands_and_a_shell_that_did_not_move_is_read_after_it() {
    let world = a_list(|_| {});
    let process = world.shell_in(1, "/work", 7);
    world.moves_to(&process, "/work/src", 8);
    world.sweep();
    assert_eq!(
        world.last(1),
        Some(saved("/work/src", VOLUME_A, 8)),
        "set up: the shell has a last folder"
    );

    // Privacy mode goes on: the state is published, then the hook clears.
    world.privacy.set(Published {
        generation: PrivacyGeneration::new(1),
        private: true,
        ..Published::default()
    });
    let mut hook = world.restore.privacy().with_wait(Duration::from_secs(20));
    round(&mut hook);
    assert_eq!(world.last(1), None, "the clear took the last folder");
    let (reads, looks) = (world.probe.reads_made(), world.probe.looks_begun());
    world.moves_to(&process, "/work/lib", 9);
    world.sweep();
    assert_eq!(
        world.probe.reads_made(),
        reads,
        "no read is made while it stands"
    );
    assert_eq!(world.last(1), None);

    // It goes off. The shell stands in the folder it stood in before the clear, so the reading is
    // the one that was remembered then: the clear forgot it, and the shell is looked at again.
    world.moves_to(&process, "/work/src", 8);
    world.privacy.set(Published {
        generation: PrivacyGeneration::new(2),
        private: false,
        ..Published::default()
    });
    world.sweep();
    assert_eq!(
        world.probe.looks_begun(),
        looks + 1,
        "a shell that did not move is looked at again"
    );
    assert_eq!(
        world.last(1),
        Some(saved("/work/src", VOLUME_A, 8)),
        "and its last folder is back at the first sweep after privacy mode went off"
    );
}

#[test]
fn nothing_is_read_while_a_change_of_privacy_mode_is_under_way() {
    let world = a_list(|_| {});
    let process = world.shell_in(1, "/work", 7);
    world.moves_to(&process, "/work/src", 8);

    // A change holds the write side of the state; a read of the state that may not wait finds it
    // so, and takes it as the state having moved.
    let held = world.privacy.change_to_give_up();
    world.sweep();
    assert_eq!(
        world.probe.reads_made(),
        0,
        "no read while a change is under way"
    );
    drop(held);

    world.sweep();
    assert_eq!(
        world.last(1),
        Some(saved("/work/src", VOLUME_A, 8)),
        "twin: once the change is given up the shell is read"
    );
}

#[test]
fn a_mount_detached_under_the_shell_is_not_read_and_the_earlier_last_folder_stays() {
    let world = a_list(|_| {});
    let process = world.shell_in(1, "/work", 7);
    world.moves_to(&process, "/work/src", 8);
    world.sweep();
    assert_eq!(
        world.last(1),
        Some(saved("/work/src", VOLUME_A, 8)),
        "control: a shell on a mount that answers is read"
    );
    let made = world.made();

    // The shell stays in a folder of a mount that was detached. The system names it by a path
    // that now leads to another folder: on another device, with another number.
    world.probe.stand_in(&process, "/src", DEVICE + 1, 8);
    world
        .probe
        .put("/src", present("/src", DEVICE, VOLUME_A, 3));
    let looks = world.probe.looks_begun();
    world.sweep();
    assert_eq!(
        world.probe.looks_begun(),
        looks + 1,
        "the path the system gave is looked at"
    );
    assert_eq!(
        world.last(1),
        Some(saved("/work/src", VOLUME_A, 8)),
        "the folder the look found is not the shell's, so the earlier last folder stays"
    );
    assert_eq!(
        world.made(),
        made,
        "and nothing moved, so nothing is written"
    );
}

#[tokio::test]
async fn the_sweep_task_reads_the_shells_folders_on_its_own_each_period_and_ends_with_the_list() {
    let world = a_list(|seams| seams.sweep_period_ms = 20);
    let process = world.shell_in(1, "/work", 7);
    // A session whose root process was never reported has nothing to read.
    world.restore.created(session(2), Some("/work"));
    settled(&world.restore);
    world.moves_to(&process, "/work/src", 8);

    world.restore.begin(&boot(1), &BTreeSet::new());
    let folder_becomes = |expected: Folder| {
        let world = &world;
        async move {
            let began = std::time::Instant::now();
            while world.last(1).as_ref() != Some(&expected) {
                assert!(
                    began.elapsed() < Duration::from_secs(10),
                    "the task did not read the shell's folder: {expected:?}"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    };
    folder_becomes(saved("/work/src", VOLUME_A, 8)).await;
    assert_eq!(
        world.last(2),
        None,
        "control: a session with no root process is not read"
    );

    // A later move is read by the same task, with no call but its own.
    world.moves_to(&process, "/work/lib", 9);
    folder_becomes(saved("/work/lib", VOLUME_A, 9)).await;

    // The list's drop ends the task: the shell moves again and nothing reads it.
    let World { restore, probe, .. } = world;
    drop(restore);
    // A read that was under way when the list went has ended by now.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let looks = probe.looks_begun();
    probe.put("/work/doc", present("/work/doc", DEVICE, VOLUME_A, 10));
    probe.stand_in(&process, "/work/doc", DEVICE, 10);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        probe.looks_begun(),
        looks,
        "no look is made after the list is dropped"
    );
}
