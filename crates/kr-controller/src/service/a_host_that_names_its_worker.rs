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
    // A host that names nothing gives an empty name, which no assertion below accepts.
    let named = info.worker_program.unwrap_or_default();
    assert!(PathBuf::from(&named).is_absolute(), "{named:?}");
    assert_eq!(
        PathBuf::from(&named),
        std::path::absolute(&relative).expect("the working directory is known"),
        "the name is the one the daemon resolved at start"
    );
}

/// KR-REQ-03.28: a worker program whose path is not valid Unicode cannot be written as text
/// without naming another file, so the host names none: the member is left out of its answer, and
/// a reader that finds it absent reads no file.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_program_whose_path_is_not_valid_unicode_is_not_named() {
    use std::os::unix::ffi::OsStringExt as _;

    let temp = kr_ipc::testing::TempHost::create();
    let program = PathBuf::from(std::ffi::OsString::from_vec(
        b"/nonexistent/kr-worker-\xff".to_vec(),
    ));
    assert!(program.to_str().is_none(), "the premise: not valid Unicode");
    let setup = ControllerSetup {
        worker_program: program,
        ..super::a_floor_owed_its_record::setup(&temp)
    };
    let controller = Controller::start(setup).await.expect("the daemon starts");
    let info = controller.host_info().await.expect("host.info is answered");
    assert_eq!(
        info.worker_program, None,
        "a path that is not text is named by no text"
    );
}
