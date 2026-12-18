//! The sweep of the shells' folders, as the daemon joins it to the rest of the host.
//!
//! The list reads a shell's folder through the root process that the daemon gives it: from the
//! worker's report, and at a start that finds the worker, from the description the worker gives of
//! its session. It reads no folder while the state that the privacy record publishes says that
//! privacy mode is on. The list's own cases hold the sweep with stand-ins; these hold the three
//! places where the daemon hands the list what the sweep reads by. The root process of each case is
//! this test's own, so the folder that the sweep finds is the folder this test runs in.

use std::time::Duration;

use super::a_read_that_meets_a_worker_on_its_way_out::{Scripted, reported_late_in, restarted};
use crate::service::Controller;

/// The real path of `path`, as text.
pub(super) fn real_path(path: &std::path::Path) -> String {
    std::fs::canonicalize(path)
        .expect("the real path")
        .to_str()
        .expect("a text path")
        .to_owned()
}

/// The folder this test runs in, as the sweep finds it.
pub(super) fn here() -> String {
    real_path(&std::env::current_dir().expect("the folder this test runs in"))
}

/// The last folder of the one entry on the list, where it has one.
pub(super) fn last_folder_of(controller: &Controller) -> Option<String> {
    let listed = controller.restore.entries();
    assert_eq!(listed.len(), 1, "the one session is listed");
    listed[0]
        .last_folder
        .as_ref()
        .map(|folder| folder.path.clone())
}

/// Waits, to a bound, until no look at a folder is under way, so that the list is settled.
pub(super) async fn looks_have_ended(controller: &Controller) {
    for _ in 0..5_000 {
        if controller.restore.live_threads() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("a look at a folder did not end");
}

/// The root process that a worker names in its report is the one the sweep reads: a session whose
/// create asked for another folder has its last folder read from where this test stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_root_process_a_worker_reports_is_the_one_the_sweep_reads() {
    let directory = tempfile::tempdir().expect("a directory");
    let script = Scripted::new();
    let world = reported_late_in(&script, &real_path(directory.path())).await;
    looks_have_ended(&world.controller).await;
    assert_eq!(
        last_folder_of(&world.controller),
        None,
        "control: nothing has been read yet"
    );

    world.controller.restore.read_folders_once().await;

    assert_eq!(
        last_folder_of(&world.controller),
        Some(here()),
        "the sweep read the folder of the process that the report named"
    );
    world.serving.abort();
}

/// A start that finds a worker takes the root process from the description the worker gives of its
/// session: the root process that a daemon holds in memory is gone with that daemon, and the
/// sweep of the daemon that starts again reads the shell through the worker's own account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_reads_the_shell_through_the_root_process_the_worker_describes() {
    let directory = tempfile::tempdir().expect("a directory");
    let script = Scripted::new();
    script.names_its_root_process(
        kr_ipc::identity::process_start_identity(std::process::id())
            .expect("this process's start identity"),
    );
    let world = reported_late_in(&script, &real_path(directory.path())).await;
    looks_have_ended(&world.controller).await;

    let world = restarted(world).await;
    assert_eq!(
        world.controller.restore.listed(),
        vec![world.session_id],
        "control: the session stands listed after the start"
    );
    looks_have_ended(&world.controller).await;
    assert_eq!(
        last_folder_of(&world.controller),
        None,
        "control: the daemon that started has read nothing yet"
    );

    world.controller.restore.read_folders_once().await;

    assert_eq!(
        last_folder_of(&world.controller),
        Some(here()),
        "the sweep read the folder of the process that the worker described"
    );
    world.serving.abort();
}

/// The list reads the state that the privacy record publishes: once privacy mode is on, its last
/// folders are gone and the sweep puts none back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sweep_reads_no_folder_while_the_privacy_record_says_privacy_mode_is_on() {
    let directory = tempfile::tempdir().expect("a directory");
    let script = Scripted::new();
    let world = reported_late_in(&script, &real_path(directory.path())).await;
    let controller = &world.controller;
    looks_have_ended(controller).await;
    controller.restore.read_folders_once().await;
    assert_eq!(
        last_folder_of(controller),
        Some(here()),
        "control: with privacy mode off the sweep reads the folder"
    );

    controller
        .privacy
        .enable(&[world.session_id], kr_ipc::now_ms(), &|write| write())
        .expect("privacy mode starts");
    assert!(controller.privacy.state().now().private);
    assert_eq!(
        last_folder_of(controller),
        None,
        "enabling privacy mode cleared the last folder"
    );

    controller.restore.read_folders_once().await;

    assert_eq!(
        last_folder_of(controller),
        None,
        "the sweep read no folder while privacy mode was on"
    );
    world.serving.abort();
}
