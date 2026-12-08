//! Who can change what starts by itself.
//!
//! A unit that the user's service manager starts at login or at boot runs a program as this user.
//! Another account that can replace that program, or a folder above it, or the folder the unit is
//! written into, gets its own program started as this user. [`check`] walks the path the way the
//! system does, resolves each link on the way and looks at every folder it passes through and at
//! the last item: each must belong to this user or to the superuser, and none may be writable by a
//! group or by others.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use kr_client::shown;
use kr_client::shown::Shown;

/// The folder at which the check of a shipped build stops for a program: the root.
pub const ROOT: &str = "/";

/// The most links one walk resolves before it gives up.
const LINKS_AT_MOST: usize = 40;

/// What the walk saw of one folder or file on the way.
struct Seen {
    path: PathBuf,
    owner: u32,
    mode: u32,
}

/// Why `seen` is not safe from other accounts, where it is not.
fn trouble(seen: &Seen, uid: u32) -> Option<&'static str> {
    if seen.owner != uid && seen.owner != 0 {
        Some("belongs to another account")
    } else if seen.mode & 0o002 != 0 {
        Some("can be written by any account")
    } else if seen.mode & 0o020 != 0 {
        Some("can be written by a group")
    } else {
        None
    }
}

/// The names `path` holds, in order, with `.` left out.
fn names(path: &Path) -> Vec<OsString> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_owned()),
            Component::ParentDir => Some(OsString::from("..")),
            _ => None,
        })
        .collect()
}

/// What the walk of an absolute path saw, from the root down, and the last real place it stood in:
/// where the path ends, or where it stops because nothing is there yet.
struct Walk {
    seen: Vec<Seen>,
    last: PathBuf,
}

fn walk(path: &Path) -> std::result::Result<Walk, Shown> {
    if !path.is_absolute() {
        return Err(shown!("{} is not an absolute path", Shown::root(path)));
    }
    let look = |at: &Path| {
        std::fs::symlink_metadata(at).map_err(|error| {
            shown!(
                "{} cannot be looked at: {}",
                Shown::root(at),
                Shown::io(&error)
            )
        })
    };
    let root = Path::new(ROOT);
    let metadata = look(root)?;
    let mut seen = vec![Seen {
        path: root.to_path_buf(),
        owner: metadata.uid(),
        mode: metadata.mode(),
    }];
    let mut resolved = root.to_path_buf();
    let mut pending: VecDeque<OsString> = names(path).into();
    let mut links = 0_usize;
    while let Some(name) = pending.pop_front() {
        if name == ".." {
            resolved.pop();
            continue;
        }
        let next = resolved.join(&name);
        let metadata = match std::fs::symlink_metadata(&next) {
            Ok(metadata) => metadata,
            // Nothing is there yet: what is made there lies below `resolved`.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(shown!(
                    "{} cannot be looked at: {}",
                    Shown::root(&next),
                    Shown::io(&error)
                ));
            }
        };
        if metadata.file_type().is_symlink() {
            links += 1;
            if links > LINKS_AT_MOST {
                return Err(shown!(
                    "{} leads through more than {} links",
                    Shown::root(path),
                    LINKS_AT_MOST
                ));
            }
            let target = std::fs::read_link(&next).map_err(|error| {
                shown!(
                    "the link {} cannot be read: {}",
                    Shown::root(&next),
                    Shown::io(&error)
                )
            })?;
            if target.is_absolute() {
                resolved = root.to_path_buf();
            }
            for name in names(&target).into_iter().rev() {
                pending.push_front(name);
            }
            continue;
        }
        seen.push(Seen {
            path: next.clone(),
            owner: metadata.uid(),
            mode: metadata.mode(),
        });
        resolved = next;
    }
    // The walk stopped at a name that is not there yet; the names after it are not looked at. A
    // `..` among them would lead the folders that are made later out of the place that was checked.
    if pending.iter().any(|name| name == "..") {
        return Err(shown!(
            "{} holds `..` after a folder that does not exist yet",
            Shown::root(path)
        ));
    }
    Ok(Walk {
        seen,
        last: resolved,
    })
}

/// Checks that no other account can change `path`: it, every folder above it up to `stop`, and the
/// target of every link on the way, with the folders above each target, belong to the user `uid` or
/// to the superuser, and none is writable by a group or by others. The folders above `stop` are
/// left out where `path` lies inside it; a path that leaves it is checked up to the root.
///
/// A place that does not exist yet is not looked at: what is made there is the caller's own.
///
/// # Errors
///
/// Returns words that name the first place that fails, nearest to `path` first, and what is wrong
/// with it; or what stopped the walk.
pub fn check(path: &Path, stop: &Path, uid: u32) -> std::result::Result<(), Shown> {
    let walked = walk(path)?;
    let stop = std::fs::canonicalize(stop).unwrap_or_else(|_| stop.to_path_buf());
    let inside = walked.last.starts_with(&stop);
    for seen in walked.seen.iter().rev() {
        let above_stop = inside && seen.path != stop && stop.starts_with(&seen.path);
        if above_stop {
            continue;
        }
        if let Some(why) = trouble(seen, uid) {
            return Err(shown!("{} {}", Shown::root(&seen.path), why));
        }
    }
    Ok(())
}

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
    let refused = |why: Shown| {
        shown!(
            "{}: another account could change what this unit starts as you, so nothing was \
             written",
            why
        )
    };
    if let Some(stop) = stop_for(program, Path::new(ROOT)) {
        check(program, &stop, uid).map_err(refused)?;
    }
    if let Some(folder) = unit.parent() {
        let bound = home.unwrap_or_else(|| Path::new(ROOT));
        if let Some(stop) = stop_for(folder, bound) {
            check(folder, &stop, uid).map_err(refused)?;
        }
    }
    Ok(())
}
