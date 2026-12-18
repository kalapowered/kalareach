//! The folder a process works in, read from the kernel by identifier and by start identity.
//!
//! The processes here are real children this test started: copies of this test binary that wait on
//! their standard input in a folder the test chose, and end when the test closes the pipe.

#![cfg(unix)]

use std::io::BufRead as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use kr_ipc::identity::process_start_identity;
use kr_ipc::working_directory::{WorkingDirectory, of_pid, of_process, same_device};
use kr_protocol::identity::ProcessStartIdentity;

/// The half of these tests that runs as a child: it waits until its standard input closes.
#[test]
#[ignore = "the child half of the working directory tests, run only as their own child"]
fn wait_for_the_pipe_to_close() {
    std::io::stdin().lock().lines().for_each(drop);
}

/// Starts a copy of this binary that runs the child half in `folder`. The process is running its
/// own executable, in that folder, once this returns.
fn child_in(folder: &Path) -> Child {
    Command::new(std::env::current_exe().expect("this binary"))
        .args([
            "--exact",
            "wait_for_the_pipe_to_close",
            "--ignored",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts a child")
}

fn end(mut child: Child) {
    drop(child.stdin.take());
    child.wait().expect("collects the child");
}

/// A folder of this case's own, by its real path.
fn folder(directory: &kr_ipc::testing::PrivateTempDir, name: &str) -> PathBuf {
    let made = directory.path().join(name);
    std::fs::create_dir(&made).expect("a folder");
    std::fs::canonicalize(made).expect("its real path")
}

/// Whether a look at the path that was read finds the folder that was read: the path names itself,
/// and its device and file number are the read's. The restore list asks only for the numbers; this
/// case asks for the path to name itself as well, because the folders it makes are real paths.
fn the_look_agrees(read: &WorkingDirectory) -> bool {
    let Some(path) = read.path.as_ref() else {
        return false;
    };
    let Ok(real) = std::fs::canonicalize(path) else {
        return false;
    };
    let Ok(metadata) = std::fs::metadata(&real) else {
        return false;
    };
    real == *path && same_device(read.device, metadata.dev()) && read.file_id == metadata.ino()
}

#[test]
fn a_child_started_in_a_folder_reads_as_that_folder_with_the_kernels_device_and_file_number() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let (first, second) = (folder(&directory, "first"), folder(&directory, "second"));
    let (in_first, in_second) = (child_in(&first), child_in(&second));

    let read = of_pid(in_first.id()).expect("the child's folder is read");
    assert_eq!(read.path.as_deref(), Some(first.as_path()));
    let metadata = std::fs::metadata(&first).expect("the folder");
    assert!(
        same_device(read.device, metadata.dev()),
        "the device is the kernel's: {} against {}",
        read.device,
        metadata.dev()
    );
    assert_eq!(
        read.file_id,
        metadata.ino(),
        "the file number is the kernel's"
    );
    assert!(the_look_agrees(&read), "a look at the read path agrees");

    // The control: the read follows the child. Another child in another folder reads as that
    // folder, and neither is this process's own folder.
    let other = of_pid(in_second.id()).expect("the other child's folder is read");
    assert_eq!(other.path.as_deref(), Some(second.as_path()));
    assert_ne!(other.file_id, read.file_id, "two folders have two numbers");
    let own = std::fs::metadata(std::env::current_dir().expect("own folder")).expect("metadata");
    assert_ne!(
        read.file_id,
        own.ino(),
        "the read is not this process's own folder"
    );
    end(in_first);
    end(in_second);
}

#[test]
fn an_ended_identity_and_a_changed_start_value_read_nothing_where_the_identifier_alone_still_reads()
{
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let work = folder(&directory, "work");
    let child = child_in(&work);
    let identity = process_start_identity(child.id()).expect("the child's identity");

    // The positive twin: the recorded process is read.
    let read = of_process(&identity).expect("the recorded process is read");
    assert_eq!(read.path.as_deref(), Some(work.as_path()));

    // Another start value on the same identifier is another process: nothing is read, though the
    // identifier alone still names a running process with a folder.
    let reused = ProcessStartIdentity::new(
        identity.pid.get(),
        identity.source,
        identity.start_value.get() + 1,
    );
    assert_eq!(
        of_process(&reused),
        None,
        "a changed start value reads nothing"
    );
    assert!(
        of_pid(child.id()).is_some(),
        "control: the identifier alone still reads, so the identity is what refused"
    );

    // A process that ended is not read by its recorded identity.
    end(child);
    assert_eq!(
        of_process(&identity),
        None,
        "an ended process reads nothing"
    );
}

#[test]
fn an_identifier_nobody_holds_reads_nothing_and_a_running_process_reads() {
    let own = of_pid(std::process::id()).expect("this process is read");
    assert_eq!(
        own.path,
        Some(std::fs::canonicalize(std::env::current_dir().expect("own folder")).expect("real")),
        "control: this process reads as the folder it stands in"
    );
    assert_eq!(
        of_pid(u32::MAX),
        None,
        "no process holds the largest identifier"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_folder_removed_under_the_child_disagrees_with_its_look() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let work = folder(&directory, "doomed");
    let child = child_in(&work);

    let before = of_pid(child.id()).expect("the child's folder is read");
    assert!(
        the_look_agrees(&before),
        "control: before the removal the look agrees with the read"
    );

    std::fs::remove_dir(&work).expect("the folder goes while the child stands in it");
    let after = of_pid(child.id()).expect("the numbers of the removed folder are still read");
    assert_eq!(
        after.file_id, before.file_id,
        "the child still stands in the folder that was removed"
    );
    assert!(
        !the_look_agrees(&after),
        "a look at the path that was read does not find that folder: {:?}",
        after.path
    );
    end(child);
}
