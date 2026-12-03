//! Which volumes a start folder's place can be verified on.
//!
//! The host places a session by the identities of its start folder and of every folder above it,
//! and the session's worker reads the same identities from the folder it holds open. On Windows
//! that only means something when each folder's identity is a real, stable pair on a volume this
//! host can hold: a local NTFS volume, with every folder of the chain on that one volume. Anything
//! else is not verified, and the session starts as it always has, by the name it was given.
//!
//! The judgement is a function over facts held as data, so that it is tested without a volume of
//! each kind. The facts themselves are read from a handle by the platform's own code.

/// What one folder's handle says about the volume it is on and about the folder itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeFacts {
    /// The name the platform gives the volume's file system, such as `NTFS`.
    pub file_system: String,
    /// Whether the volume is reached over a network.
    pub remote: bool,
    /// The volume's serial number, which is the device number of every identity read on it.
    pub serial: u32,
    /// The folder's own index on its volume, which is the file number of its identity.
    pub file_index: u64,
}

/// Says whether the identities of a chain of folders can be verified, given the facts of each
/// folder, nearest first: every folder is on a local NTFS volume, has an index and a volume serial
/// of its own to compare, and all of them are on the same volume.
///
/// A chain that meets a mount point to another volume is not on one volume, and a handle on one
/// volume does not stop a rename on another. An empty chain has nothing to verify.
#[must_use]
pub fn chain_can_be_verified(chain: &[VolumeFacts]) -> bool {
    let Some(first) = chain.first() else {
        return false;
    };
    chain.iter().all(|folder| {
        folder.file_system.eq_ignore_ascii_case("NTFS")
            && !folder.remote
            && folder.serial != 0
            && folder.file_index != 0
            && folder.serial == first.serial
    })
}

/// Says whether the identities of a chain of folders the caller holds can be verified: the
/// volume facts of each folder are read from its own handle, and a folder whose facts cannot be
/// read is one that cannot be verified.
#[cfg(windows)]
#[must_use]
pub fn start_can_be_verified(chain: &[cap_std::fs::Dir]) -> bool {
    use std::os::windows::io::AsHandle as _;

    let mut facts = Vec::with_capacity(chain.len());
    for folder in chain {
        match crate::windows::volume_facts(folder.as_handle()) {
            Ok(found) => facts.push(found),
            Err(_) => return false,
        }
    }
    chain_can_be_verified(&facts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(file_system: &str, serial: u32, file_index: u64) -> VolumeFacts {
        VolumeFacts {
            file_system: file_system.to_owned(),
            remote: false,
            serial,
            file_index,
        }
    }

    /// A local NTFS folder on the volume with the given serial.
    fn ntfs(serial: u32, file_index: u64) -> VolumeFacts {
        on("NTFS", serial, file_index)
    }

    /// Every folder of a chain that is on one local NTFS volume has a place that can be verified,
    /// whatever the depth.
    #[test]
    fn a_chain_on_one_local_ntfs_volume_can_be_verified() {
        for depth in [1_u64, 2, 5, 40] {
            let chain: Vec<VolumeFacts> =
                (1..=depth).map(|index| ntfs(0x1234_5678, index)).collect();
            assert!(
                chain_can_be_verified(&chain),
                "a chain of {depth} folders on one local NTFS volume"
            );
        }
    }

    /// A folder on any other kind of volume, reached over a network, or with no index to compare is
    /// not verified, wherever in the chain it stands: at the start, in the middle or at the top.
    #[test]
    fn a_chain_with_a_folder_that_is_not_on_a_local_ntfs_volume_cannot_be_verified() {
        let faults: [(&str, VolumeFacts); 7] = [
            ("a ReFS volume", on("ReFS", 7, 5)),
            ("a FAT volume", on("FAT", 7, 5)),
            ("a FAT32 volume", on("FAT32", 7, 5)),
            ("an exFAT volume", on("exFAT", 7, 5)),
            (
                "a network volume",
                VolumeFacts {
                    remote: true,
                    ..ntfs(7, 5)
                },
            ),
            ("a folder with no file index", ntfs(7, 0)),
            ("a volume with no serial", ntfs(0, 5)),
        ];
        for (what, fault) in &faults {
            for place in 0..3 {
                let mut chain = vec![ntfs(7, 1), ntfs(7, 2), ntfs(7, 3)];
                chain[place] = fault.clone();
                assert!(
                    !chain_can_be_verified(&chain),
                    "{what}, at place {place} of the chain"
                );
            }
        }
        // Folders that all report the same missing serial agree with each other, so only the
        // serial itself can refuse them.
        assert!(
            !chain_can_be_verified(&[ntfs(0, 1), ntfs(0, 2), ntfs(0, 3)]),
            "a volume that reports no serial, for every folder of the chain"
        );
    }

    /// A chain whose start is on a local NTFS volume and whose ancestor is on another volume,
    /// where a mount point to it would put it, is not verified, though every folder is local NTFS;
    /// and an empty chain has nothing to verify.
    #[test]
    fn a_chain_that_crosses_to_another_volume_cannot_be_verified() {
        assert!(
            !chain_can_be_verified(&[ntfs(7, 1), ntfs(7, 2), ntfs(9, 3)]),
            "an ancestor on another volume"
        );
        assert!(
            !chain_can_be_verified(&[ntfs(7, 1), ntfs(9, 2), ntfs(9, 3)]),
            "every ancestor on another volume than the start"
        );
        assert!(
            !chain_can_be_verified(&[ntfs(7, 1), ntfs(7, 2), on("ReFS", 9, 3)]),
            "an ancestor on another volume that is not local NTFS"
        );
        assert!(!chain_can_be_verified(&[]), "an empty chain");
    }
}
