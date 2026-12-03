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
///
/// One volume is one serial number, and the serial is 32 bits wide: two volumes that carry the same
/// serial, such as a copy of a disk mounted in a folder, read as one volume here. A mount in a
/// folder needs an administrator, so this is a limit of the check and not a case it covers.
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

/// Returns the part of a path that begins with the verbatim prefix and a drive letter, from the
/// letter on (`C:\a\b` for `\\?\C:\a\b`), and nothing for any other form: a network share, a
/// volume named by its own name, a device path, a path with no drive.
#[cfg(any(windows, test))]
fn verbatim_disk_form(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(r"\\?\")?;
    let mut characters = rest.chars();
    let letter = characters.next()?;
    (letter.is_ascii_alphabetic() && characters.as_str().starts_with(r":\")).then_some(rest)
}

/// Returns the path to create a process in for a folder whose final path is given, in the drive
/// form (`C:\a\b`), and nothing when that form can name another folder.
///
/// The final path a handle reports begins with the verbatim prefix, which the system reads
/// literally. Without the prefix the system reads the name by its own rules: it drops a period or a
/// space at the end of a name, reads `.` and `..` as steps and gives a reserved device name its own
/// meaning. A folder whose verbatim name ends in a period is another folder than the one whose name
/// is the same without it, and the system would enter the second. So the drive form is returned
/// only when the final path has a drive letter after the prefix and the system's own full-path
/// call (`GetFullPathNameW`, which `std::path::absolute` calls for a name without the prefix) gives
/// that form back letter for letter. Every other form, a share and a volume's own name among them,
/// is refused.
///
/// The system also reads the name again when the process opens its current directory. That read
/// is of the name given here, so a name this function returns is one both reads take as the same
/// folder; a change of what a drive letter stands for is not covered, and no handle stops it.
#[cfg(windows)]
#[must_use]
pub fn process_directory_in_drive_form(final_path: &std::path::Path) -> Option<std::path::PathBuf> {
    let candidate = std::path::PathBuf::from(verbatim_disk_form(final_path.to_str()?)?);
    let full = std::path::absolute(&candidate).ok()?;
    // Compared as text: a comparison of paths by their parts would read `a\.\b` as `a\b`.
    (full.as_os_str() == candidate.as_os_str()).then_some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a path with the verbatim prefix and a drive letter has a drive form; every other form
    /// has none, and a drive that is not one letter followed by a colon and a separator is not one.
    #[test]
    fn only_a_verbatim_path_with_a_drive_letter_has_a_drive_form() {
        for (named, drive_form) in [
            (r"\\?\C:\a\b", r"C:\a\b"),
            (r"\\?\c:\a b\c", r"c:\a b\c"),
            (r"\\?\Z:\", r"Z:\"),
            (r"\\?\C:\a\work.", r"C:\a\work."),
        ] {
            assert_eq!(verbatim_disk_form(named), Some(drive_form), "{named}");
        }
        for named in [
            r"\\?\UNC\server\share\a",
            r"\\?\Volume{e871c140-8e54-4904-91f8-2be79ab291a0}\a",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1\a",
            r"\\.\C:\a",
            r"C:\a\b",
            r"\\server\share\a",
            r"\\?\C:",
            r"\\?\C:a",
            r"\\?\C:/a",
            r"\\?\1:\a",
            r"\\?\CC:\a",
            r"\\?\\a",
            r"\\?\",
            "",
        ] {
            assert_eq!(verbatim_disk_form(named), None, "{named}");
        }
    }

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

    /// The drive form is given for a name the system reads as the same folder, and refused for one
    /// it reads as another: a period or a space at the end, a step that is `.` or `..`, and every
    /// form that is not a drive. The names are data; no folder of them need exist.
    #[cfg(windows)]
    #[test]
    fn the_drive_form_of_a_name_is_given_only_when_the_system_reads_it_as_the_same_folder() {
        use std::path::{Path, PathBuf};

        let form = |named: &str| process_directory_in_drive_form(Path::new(named));
        assert_eq!(
            form(r"\\?\C:\a\b"),
            Some(PathBuf::from(r"C:\a\b")),
            "a plain name"
        );
        assert_eq!(
            form(r"\\?\C:\a b\c d"),
            Some(PathBuf::from(r"C:\a b\c d")),
            "a space inside a name"
        );
        assert_eq!(
            form(r"\\?\C:\"),
            Some(PathBuf::from(r"C:\")),
            "a drive's root"
        );
        for (what, named) in [
            ("a period at the end", r"\\?\C:\a\work."),
            ("a space at the end", r"\\?\C:\a\work "),
            ("a period at the end of a folder above", r"\\?\C:\a\work.\b"),
            ("a step that stays", r"\\?\C:\a\.\b"),
            ("a step up", r"\\?\C:\a\..\b"),
            ("a share", r"\\?\UNC\server\share\a"),
            (
                "a volume's own name",
                r"\\?\Volume{e871c140-8e54-4904-91f8-2be79ab291a0}\a",
            ),
            ("a name with no prefix", r"C:\a\b"),
        ] {
            assert_eq!(form(named), None, "{what}: {named}");
        }
    }
}
