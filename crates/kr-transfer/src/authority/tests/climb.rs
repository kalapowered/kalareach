//! The chain of a held start directory where a mount puts one folder at two places, or where a
//! parent reports the identity of the folder below it.
//!
//! The cases that mount run in a user and mount namespace of their own, started again from the
//! test program (see `kr_ipc::testing::volumes::in_a_mount_namespace`); where the host gives none
//! they stand down with the host's own answer, and where `KR_REQUIRE_MOUNT_NAMESPACE` is set that
//! is a failure.

use super::*;

/// The identities of every textual ancestor of `directory`'s canonical path, the directory
/// itself first and `/` last, each read by `stat` of its name.
#[cfg(unix)]
fn ancestors_by_name(directory: &Path) -> Vec<ObjectIdentity> {
    use std::os::unix::fs::MetadataExt;

    std::fs::canonicalize(directory)
        .expect("the folder resolves")
        .ancestors()
        .map(|path| {
            let found = std::fs::metadata(path).expect("a folder on the way up");
            ObjectIdentity {
                device: MetadataExt::dev(&found),
                file_id: MetadataExt::ino(&found),
            }
        })
        .collect()
}

/// A parent that reports the folder's own identity, in a folder that is not the top of the file
/// system, is not a top.
#[cfg(unix)]
#[test]
fn a_parent_that_shows_the_folders_own_identity_below_the_root_is_not_a_top() {
    let top = kr_ipc::testing::PrivateTempDir::create();
    let start = top.path().join("one").join("two");
    std::fs::create_dir_all(&start).expect("the start under a folder");
    let held = open_start_directory(&start).expect("the start opens");
    let by_name = identities_by_name(&start);
    let folder = by_name[0];

    let shown = testing::read_the_parent_of_as(folder, folder);
    assert_eq!(
        chain_of_held(&held),
        Err(ChainStop::ClimbStopped),
        "a parent with the folder's identity that is not the root of the file system is no top"
    );
    drop(shown);
    assert_eq!(
        chain_of_held(&held),
        Ok(by_name),
        "without the replacement the same folder gives its whole chain"
    );
}

/// Runs `body` in a namespace of its own where this host gives one. `case` is the name of the
/// test that calls this, so that the test program can run it alone inside the namespace.
#[cfg(target_os = "linux")]
fn in_a_namespace(case: &str, body: fn()) {
    let module = module_path!().split_once("::").map_or("", |(_, rest)| rest);
    kr_ipc::testing::volumes::in_a_mount_namespace(&format!("{module}::{case}"), body);
}

/// Makes what this process mounts private to it, as a namespace of its own is meant to be.
#[cfg(target_os = "linux")]
fn private_mounts() {
    use rustix::mount::{MountPropagationFlags, mount_change};

    if let Err(error) = mount_change(
        "/",
        MountPropagationFlags::PRIVATE | MountPropagationFlags::REC,
    ) {
        kr_ipc::testing::volumes::mount_refused(&format!("making the mounts private: {error}"));
    }
}

/// A mount that this case made, taken off again when it is dropped so that the folder it is in can
/// be removed.
#[cfg(target_os = "linux")]
struct Mounted(PathBuf);

#[cfg(target_os = "linux")]
impl Mounted {
    /// Binds `from` onto `onto`, and ends the case as one that could not run if the host will not.
    fn bind(from: &Path, onto: &Path) -> Self {
        if let Err(error) = rustix::mount::mount_bind(from, onto) {
            kr_ipc::testing::volumes::mount_refused(&format!(
                "binding {} onto {}: {error}",
                from.display(),
                onto.display()
            ));
        }
        Self(onto.to_path_buf())
    }
}

#[cfg(target_os = "linux")]
impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = rustix::mount::unmount(&self.0, rustix::mount::UnmountFlags::DETACH);
    }
}

/// The number of the mount that `path` is on, as the kernel lists it for a descriptor of the
/// folder in the process's own table of descriptors: the mount's own list and not a read of the
/// folder's identity.
#[cfg(target_os = "linux")]
fn mount_number_of(path: &Path) -> u64 {
    use std::os::fd::AsRawFd as _;

    let held = std::fs::File::open(path).expect("the folder opens");
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", held.as_raw_fd()))
        .expect("the descriptor's own record is read");
    info.lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .expect("the record names the mount")
        .trim()
        .parse()
        .expect("the mount has a number")
}

/// A folder bound onto its own child keeps the folders above it in the chain. From the child the
/// folder and its parent are one folder in two mounts, so the chain holds that identity twice and
/// goes on to the root. The chain it is compared with is read by the names alone, from the
/// canonical path of the folder: the independent reader of the other cases climbs `..` through the
/// same kernel and would stop at the repeat.
#[cfg(target_os = "linux")]
#[test]
fn a_folder_bound_onto_its_own_child_keeps_the_folders_above_it_in_the_chain() {
    in_a_namespace(
        "a_folder_bound_onto_its_own_child_keeps_the_folders_above_it_in_the_chain",
        a_folder_bound_onto_its_own_child,
    );
}

#[cfg(target_os = "linux")]
fn a_folder_bound_onto_its_own_child() {
    private_mounts();
    let top = kr_ipc::testing::PrivateTempDir::create();
    let folder = std::fs::canonicalize(top.path())
        .expect("the temporary folder resolves")
        .join("a");
    let child = folder.join("m");
    std::fs::create_dir_all(&child).expect("the folder and its child");
    let _bound = Mounted::bind(&folder, &child);

    let parent_mount = mount_number_of(&folder);
    let child_mount = mount_number_of(&child);
    assert_ne!(
        child_mount, parent_mount,
        "set-up: the child and its parent are on two mounts"
    );
    let mut expected = vec![ancestors_by_name(&folder)[0]];
    expected.extend(ancestors_by_name(&folder));
    assert_eq!(
        expected[0], expected[1],
        "set-up: the folder stands twice, as the child and as its parent"
    );

    let held = open_start_directory(&child).expect("the child opens");
    assert_eq!(chain_of_held(&held), Ok(expected));
}
