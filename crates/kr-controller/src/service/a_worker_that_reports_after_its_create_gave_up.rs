//! A worker that reports itself with no create waiting for it.
//!
//! A create can stop waiting before its worker reports, and the same create can be asked again. The
//! worker's report is what makes the session, so the report is where a shell's session goes on the
//! restore list, whether or not a create is there to hear of it.

use kr_protocol::ids::{ActorId, GrantId};
use kr_protocol::scalars::Uuid;

use super::create::made_for_a_node;

/// A worker reported after its create stopped waiting for it, with nothing asking for the report:
/// the session is on the restore list with the folder its create asked for.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_reports_after_its_create_gave_up_has_its_session_listed_with_its_folder() {
    use std::sync::Arc;
    use std::time::Duration;

    use super::a_read_that_meets_a_worker_on_its_way_out::{Scripted, reported_late_in};

    // A folder other than the one a create with no folder gets, so that the entry's folder can only
    // come from the recorded create.
    let directory = tempfile::tempdir().expect("a directory");
    let real = std::fs::canonicalize(directory.path()).expect("the folder's real path");
    let asked = real.to_str().expect("a text path").to_owned();
    let script = Scripted::new();
    let world = reported_late_in(&script, &asked).await;
    let controller = Arc::clone(&world.controller);

    // The entry stands as soon as the report is recorded, with the path that was asked for.
    let listed = controller.restore.entries();
    assert_eq!(listed.len(), 1, "the reported session has an entry");
    assert_eq!(listed[0].session_id, world.session_id);
    assert_eq!(
        listed[0].folder.as_ref().map(|folder| folder.path.as_str()),
        Some(asked.as_str()),
        "the entry holds the folder that the recorded create asked for"
    );

    // The folder is read on a thread of the list's own: wait, to a bound, until it has answered.
    for _ in 0..5_000 {
        if controller.restore.live_threads() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let read = controller.restore.entries()[0]
        .folder
        .clone()
        .expect("the entry has a folder");
    assert_eq!(
        std::path::Path::new(&read.path),
        real,
        "the look gives the folder's real path"
    );
    assert!(read.file_id.is_some(), "and the number the folder has");
    world.serving.abort();
}

/// A session made for a workflow's node is not listed: the principal that its create is made under
/// is the one the automation module names, and no other principal is taken for it.
#[test]
fn only_the_principal_a_workflows_create_is_made_under_is_taken_for_a_node() {
    let grant = GrantId::new(Uuid::from_bytes([7; 16]));
    let node = ActorId::new(kr_automation::resources::session_principal(grant)).expect("an actor");
    assert!(made_for_a_node(&node));
    for other in ["local:test", "device:1", "user:1"] {
        let actor = ActorId::new(other).expect("an actor");
        assert!(!made_for_a_node(&actor), "{other} is no workflow's");
    }
}
