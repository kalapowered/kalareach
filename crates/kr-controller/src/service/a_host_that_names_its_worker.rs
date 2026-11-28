//! What `host.info` says of the program the host starts as a worker.

use std::path::PathBuf;

use crate::service::{Controller, ControllerSetup};

/// KR-REQ-03.28: a worker program the daemon was told by a relative path is named by the absolute
/// path it was resolved to at start, because the setup assistant reads the signature of the file
/// the host launches and a relative name is a different file from the assistant's directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relative_worker_program_is_named_by_the_absolute_path_it_was_resolved_to() {
    let temp = kr_ipc::testing::TempHost::create();
    let relative = PathBuf::from("bin").join("kr-worker");
    let setup = ControllerSetup {
        worker_program: relative.clone(),
        ..super::a_floor_owed_its_record::setup(&temp)
    };
    let controller = Controller::start(setup).await.expect("the daemon starts");
    let info = controller.host_info().await.expect("host.info is answered");
    let named = info.worker_program.expect("the host names its worker");
    assert!(PathBuf::from(&named).is_absolute(), "{named}");
    assert_eq!(
        PathBuf::from(&named),
        std::path::absolute(&relative).expect("the working directory is known"),
        "the name is the one the daemon resolved at start"
    );
}
