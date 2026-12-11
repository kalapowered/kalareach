//! Who can change what starts by itself.
//!
//! A unit that the user's service manager starts at login or at boot, and a login entry that a
//! desktop session runs, start a program as this user. Another account that can replace that
//! program, or a folder above it, or the folder the unit or entry is written into, gets its own
//! program started as this user. The walk that decides it is [`kr_client::writers::check`]; this
//! module applies it to a unit's program and folder and to a login entry's.

use std::path::{Path, PathBuf};

use kr_client::shown;
use kr_client::shown::Shown;
use kr_client::writers::{ROOT, check};

/// The folder at which the check of `path` stops in this build: `stop`. A build with the `testing`
/// feature stops at the top of a case's own tree where `KR_TESTING_WRITERS_TOP` names one, and
/// leaves a path outside that tree unchecked, since the temporary folders of a build host stand
/// under a folder that every account can write. No shipped build has the feature.
fn stop_for(path: &Path, stop: &Path) -> Option<PathBuf> {
    #[cfg(feature = "testing")]
    if let Some(top) = std::env::var_os("KR_TESTING_WRITERS_TOP").map(PathBuf::from) {
        return path.starts_with(&top).then_some(top);
    }
    let _ = path;
    Some(stop.to_path_buf())
}

/// Refuses to write a unit that starts `program` where another account could change `program`
/// or the folder `unit` is written into, with nothing written.
///
/// The program is checked up to the root, and the folder the unit goes into up to `home`.
///
/// # Errors
///
/// Returns words that name the first place that fails and what is wrong with it.
pub fn refuse_unit(
    program: &Path,
    unit: &Path,
    home: Option<&Path>,
    uid: u32,
) -> std::result::Result<(), Shown> {
    refuse("unit", program, unit.parent(), home, uid, None)
}

/// Refuses to write a login entry that starts `program` where another account could change
/// `program` or `folder`, the folder the entry is written into, with nothing written. The rule is
/// the unit's; `trusted_group` names the one group that may write a place besides the user and the
/// superuser, where there is one.
///
/// # Errors
///
/// Returns words that name the first place that fails and what is wrong with it.
pub fn refuse_entry(
    program: &Path,
    folder: &Path,
    home: Option<&Path>,
    uid: u32,
    trusted_group: Option<u32>,
) -> std::result::Result<(), Shown> {
    refuse("entry", program, Some(folder), home, uid, trusted_group)
}

fn refuse(
    what: &'static str,
    program: &Path,
    folder: Option<&Path>,
    home: Option<&Path>,
    uid: u32,
    trusted_group: Option<u32>,
) -> std::result::Result<(), Shown> {
    let refused = |why: Shown| {
        shown!(
            "{}: another account could change what this {} starts as you, so nothing was written",
            why,
            what
        )
    };
    if let Some(stop) = stop_for(program, Path::new(ROOT)) {
        check(program, &stop, uid, trusted_group).map_err(refused)?;
    }
    if let Some(folder) = folder {
        let bound = home.unwrap_or_else(|| Path::new(ROOT));
        if let Some(stop) = stop_for(folder, bound) {
            check(folder, &stop, uid, trusted_group).map_err(refused)?;
        }
    }
    Ok(())
}
