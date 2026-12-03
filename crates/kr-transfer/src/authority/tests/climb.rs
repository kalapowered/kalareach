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

    /// Binds `from` and every mount below it onto `onto`, and ends the case as one that could not
    /// run if the host will not.
    fn bind_with_the_mounts_below(from: &Path, onto: &Path) -> Self {
        if let Err(error) = rustix::mount::mount_bind_recursive(from, onto) {
            kr_ipc::testing::volumes::mount_refused(&format!(
                "binding {} and what is mounted below it onto {}: {error}",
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
        || {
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
        },
    );
}

/// The root bound onto a folder and again onto that folder's `etc`: from there the chain holds the
/// identity of `/` twice and then the folders above the first bind. A compare with `/` alone takes
/// the second `/` for the top and gives one entry.
#[cfg(target_os = "linux")]
#[test]
fn nested_binds_of_the_root_keep_the_folders_above_the_first_bind_in_the_chain() {
    in_a_namespace(
        "nested_binds_of_the_root_keep_the_folders_above_the_first_bind_in_the_chain",
        || {
            private_mounts();
            let top = kr_ipc::testing::PrivateTempDir::create();
            let first = std::fs::canonicalize(top.path())
                .expect("the temporary folder resolves")
                .join("a");
            std::fs::create_dir(&first).expect("the folder for the first bind");
            let _outer = Mounted::bind_with_the_mounts_below(Path::new("/"), &first);
            let second = first.join("etc");
            let _inner = Mounted::bind_with_the_mounts_below(Path::new("/"), &second);

            assert_ne!(
                mount_number_of(&second),
                mount_number_of(&first),
                "set-up: the second bind is a mount of its own"
            );
            let mut expected = vec![ancestors_by_name(Path::new("/"))[0]];
            expected.extend(ancestors_by_name(&first));
            assert_eq!(
                expected[0], expected[1],
                "set-up: the root stands twice, as the second bind and as the first"
            );

            let held = open_start_directory(&second).expect("the second bind opens");
            assert_eq!(chain_of_held(&held), Ok(expected));
        },
    );
}

/// A bind that is taken off by a lazy unmount while a descriptor in it is held leaves a mount that
/// has no parent: its folders do not climb to the root, and the chain is a stop and not a short
/// chain.
#[cfg(target_os = "linux")]
#[test]
fn a_bind_taken_off_while_a_folder_in_it_is_held_gives_no_chain() {
    in_a_namespace(
        "a_bind_taken_off_while_a_folder_in_it_is_held_gives_no_chain",
        || {
            private_mounts();
            let top = kr_ipc::testing::PrivateTempDir::create();
            let base = std::fs::canonicalize(top.path()).expect("the temporary folder resolves");
            let folder = base.join("a");
            let bound = base.join("b");
            std::fs::create_dir_all(folder.join("x")).expect("the folder and what is in it");
            std::fs::create_dir(&bound).expect("the folder it is bound onto");
            let mount = Mounted::bind(&folder, &bound);
            let held =
                open_start_directory(&bound.join("x")).expect("the folder opens through the bind");
            assert!(
                chain_of_held(&held).is_ok(),
                "set-up: while the bind stands the chain is read"
            );

            drop(mount);
            assert_eq!(chain_of_held(&held), Err(ChainStop::ClimbStopped));
        },
    );
}

/// A recursive bind of `/` onto `/`: the process's root stays the mount it was, and `..` from it
/// leads into the cover, which is another mount. The climb enters the cover and stops there,
/// because the root that `/` opens is not the cover's. The bind is recursive because a user
/// namespace refuses a plain bind of a mount that has mounts below it.
#[cfg(target_os = "linux")]
#[test]
fn a_cover_over_the_root_stops_the_climb_that_reaches_it() {
    in_a_namespace(
        "a_cover_over_the_root_stops_the_climb_that_reaches_it",
        || {
            private_mounts();
            let top = kr_ipc::testing::PrivateTempDir::create();
            let start = std::fs::canonicalize(top.path())
                .expect("the temporary folder resolves")
                .join("x")
                .join("y");
            std::fs::create_dir_all(&start).expect("the start below the root");
            assert!(
                chain_of_held(&open_start_directory(&start).expect("the start opens")).is_ok(),
                "set-up: before the cover the chain is read"
            );

            // The namespace ends with the process; a mount over `/` cannot be named to be taken
            // off.
            std::mem::forget(Mounted::bind_with_the_mounts_below(
                Path::new("/"),
                Path::new("/"),
            ));
            assert_ne!(
                mount_number_of(Path::new("/")),
                mount_number_of(Path::new("/..")),
                "set-up: the mount that `/..` leads to is not the mount of `/`"
            );

            let held = open_start_directory(&start).expect("the start opens");
            assert_eq!(chain_of_held(&held), Err(ChainStop::ClimbStopped));
        },
    );
}

/// A host that does not report which mount a directory was resolved through cannot tell the top of
/// the file system from a folder a mount shows twice, so the climb that reaches the apparent top
/// stops there. The refusal is the mount reader's own, put in place of its answer at the root.
#[cfg(target_os = "linux")]
#[test]
fn a_host_that_reports_no_mount_gives_no_chain_at_the_top() {
    let top = kr_ipc::testing::PrivateTempDir::create();
    let start = top.path().join("one");
    std::fs::create_dir_all(&start).expect("the start");
    let held = open_start_directory(&start).expect("the start opens");
    let by_name = identities_by_name(&start);
    let root = by_name[by_name.len() - 1];

    let refusing = testing::refuse_the_mount_read_at(root);
    assert_eq!(
        chain_of_held(&held),
        Err(ChainStop::ClimbStopped),
        "no mount is read in its place"
    );
    drop(refusing);
    assert_eq!(
        chain_of_held(&held),
        Ok(by_name),
        "without the refusal the same folder gives its whole chain"
    );
}

/// A failed open of `/` at the apparent top, for example at the limit of open files, is a stop
/// and not a top.
#[cfg(unix)]
#[test]
fn a_failed_open_of_the_root_at_the_top_gives_no_chain() {
    let top = kr_ipc::testing::PrivateTempDir::create();
    let start = top.path().join("one");
    std::fs::create_dir_all(&start).expect("the start");
    let held = open_start_directory(&start).expect("the start opens");
    let by_name = identities_by_name(&start);
    let root = by_name[by_name.len() - 1];

    let failing = testing::fail_the_open_of_the_root_at(root);
    assert_eq!(chain_of_held(&held), Err(ChainStop::ClimbStopped));
    drop(failing);
    assert_eq!(
        chain_of_held(&held),
        Ok(by_name),
        "without the failure the same folder gives its whole chain"
    );
}

/// The root of the file system ends a climb as a top, and its identity stands once.
#[cfg(unix)]
#[test]
fn the_root_of_the_file_system_is_a_top_and_stands_once() {
    let held = open_start_directory(Path::new("/")).expect("the root opens");
    assert_eq!(
        chain_of_held(&held),
        Ok(ancestors_by_name(Path::new("/"))),
        "the chain of `/` is `/`"
    );
    assert_eq!(ancestors_by_name(Path::new("/")).len(), 1);
}

/// A folder held while the process's root was another folder: its climb ends at the root of the
/// file system and not at the folder `/` opens now, so it is a stop.
#[cfg(target_os = "linux")]
#[test]
fn a_folder_held_from_outside_the_root_of_the_process_gives_no_chain() {
    in_a_namespace(
        "a_folder_held_from_outside_the_root_of_the_process_gives_no_chain",
        || {
            let top = kr_ipc::testing::PrivateTempDir::create();
            let base = std::fs::canonicalize(top.path()).expect("the temporary folder resolves");
            let start = base.join("outside").join("x");
            let jail = base.join("jail");
            std::fs::create_dir_all(&start).expect("the start");
            std::fs::create_dir(&jail).expect("the folder that becomes the root");
            let held = open_start_directory(&start).expect("the start opens");
            let real_root = std::fs::File::open("/").expect("the root opens");
            let real_root_identity = ancestors_by_name(Path::new("/"))[0];

            if let Err(error) = rustix::process::chroot(&jail) {
                kr_ipc::testing::volumes::mount_refused(&format!("changing the root: {error}"));
            }
            rustix::process::chdir("/").expect("the process enters its new root");
            let root_now = ancestors_by_name(Path::new("/"))[0];
            let chain = chain_of_held(&held);
            // Back to the real root, so that the folders can be removed by their names.
            rustix::process::fchdir(&real_root).expect("the process enters the real root");
            rustix::process::chroot(".").expect("the real root is the root again");

            assert_ne!(
                root_now, real_root_identity,
                "set-up: the root of the process is another folder"
            );
            assert_eq!(chain, Err(ChainStop::ClimbStopped));
        },
    );
}
