//! A second group of this account, for the cases that give a document to another group.
//!
//! A case that shows what happens to a document of another group of this user's needs the host to
//! let it give a file to one. The groups of the account say which to try, but only the host's own
//! answer says whether it works: a user namespace that maps one group reads every other group of
//! the account as an unmapped number, and `chown` to it fails with `EINVAL`. So the case makes the
//! change itself, on a file of its own in the directory it works in, which is the same act as its
//! set-up.
//!
//! Where the host gives no second group the case stands down: it writes one line that says why
//! (see [`super::stand_down`]) and returns, unless [`REQUIRE_VARIABLE`] is set, which a run that has
//! to show the case ran sets. A probe that cannot be made or cleaned up, and a refusal that is not
//! one of a group the host will not give, fail the case: they say the host is broken, not that it
//! lacks a second group.

use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

/// Set where a second group must be there: a host that cannot give one then fails the cases that
/// need it, rather than saying why they did not run.
pub const REQUIRE_VARIABLE: &str = "KR_REQUIRE_SECOND_GROUP";

/// Why the host gives no second group.
#[derive(Debug, PartialEq, Eq)]
pub enum Lack {
    /// This account belongs to no group but the one a new file is given.
    NoOtherGroup,
    /// This process's user namespace maps none of the other groups of the account, so no file can
    /// be given to one from inside it.
    Unmapped(Vec<u32>),
    /// The host refuses to give a file to any of the other groups, and the namespace is not why.
    Refused {
        /// The first group the host refused.
        group: u32,
        /// What the host said.
        said: String,
    },
}

impl Lack {
    /// The reason a stood-down case gives, as a sentence.
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::NoOtherGroup => {
                "this account belongs to no group but the one a new file here is given".to_owned()
            }
            Self::Unmapped(groups) => format!(
                "this user namespace does not map the other groups of this account ({groups:?}), \
                 so no file can be given to one"
            ),
            Self::Refused { group, said } => {
                format!("the host refuses to give a file to group {group}: {said}")
            }
        }
    }
}

/// What trying the groups came to.
#[derive(Debug)]
pub enum Tried {
    /// The host gave a file to this group, which is not the one a new file is given.
    Another(u32),
    /// The host gives no second group.
    Lacks(Lack),
    /// A group was refused for a reason that is not a refusal to give a file to it: the host is
    /// broken, and the case must say so.
    Failed {
        /// The group being tried.
        group: u32,
        /// What went wrong.
        error: io::Error,
    },
}

/// The groups to try, each once, in the order `supplementary` lists them, then `effective`.
///
/// A process's effective group need not be among its supplementary groups, and a directory that
/// gives new files a group of its own makes it the one to leave out, so it is a candidate like any
/// other.
#[must_use]
pub fn candidate_groups(supplementary: &[u32], effective: u32) -> Vec<u32> {
    let mut groups = Vec::new();
    for group in supplementary.iter().copied().chain([effective]) {
        if !groups.contains(&group) {
            groups.push(group);
        }
    }
    groups
}

/// Whether the group map `map` (the text of `/proc/self/gid_map`) leaves `group` out, so that no
/// file can be given to it from inside the namespace. A line has three fields, which the file pads
/// with spaces; a line that does not read as three numbers names nothing.
#[must_use]
pub fn group_is_left_out(map: &str, group: u32) -> bool {
    let group = u64::from(group);
    !map.lines().any(|line| {
        let mut fields = line.split_whitespace().map(str::parse::<u64>);
        matches!(
            (fields.next(), fields.next(), fields.next()),
            (Some(Ok(first)), Some(Ok(_)), Some(Ok(count)))
                if (first..first.saturating_add(count)).contains(&group)
        )
    })
}

/// Whether this process's user namespace leaves `group` out of its group map. A host that has no
/// map to read, or whose map names the group, answers `false`.
#[must_use]
pub fn group_is_unmapped(group: u32) -> bool {
    std::fs::read_to_string("/proc/self/gid_map").is_ok_and(|map| group_is_left_out(&map, group))
}

/// Tries each of `candidates` other than `given`, the group a new file here is given, until the host
/// accepts one: `give` makes the change to a group and answers what the host says. `map` is the
/// text of this process's group map, where it has one.
///
/// A refusal is the error number `EPERM` or `EINVAL`: the host will not give a file to that group.
/// Any other answer, `EACCES` (a path that cannot be reached, not a group that cannot be given)
/// and an error with no number among them, is [`Tried::Failed`].
pub fn try_groups(
    given: u32,
    candidates: &[u32],
    map: Option<&str>,
    mut give: impl FnMut(u32) -> io::Result<()>,
) -> Tried {
    let mut refused: Vec<(u32, io::Error)> = Vec::new();
    for group in candidates.iter().copied().filter(|group| *group != given) {
        match give(group) {
            Ok(()) => return Tried::Another(group),
            Err(error) if matches!(error.raw_os_error(), Some(libc::EPERM | libc::EINVAL)) => {
                refused.push((group, error));
            }
            Err(error) => return Tried::Failed { group, error },
        }
    }
    let Some((group, said)) = refused
        .first()
        .map(|(group, error)| (*group, error.to_string()))
    else {
        return Tried::Lacks(Lack::NoOtherGroup);
    };
    let unmapped: Vec<u32> = refused
        .iter()
        .map(|(group, _)| *group)
        .filter(|group| map.is_some_and(|map| group_is_left_out(map, *group)))
        .collect();
    if unmapped.len() == refused.len() {
        Tried::Lacks(Lack::Unmapped(unmapped))
    } else {
        Tried::Lacks(Lack::Refused { group, said })
    }
}

/// What a case does after the groups were tried.
#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    /// Run with this group.
    Use(u32),
    /// Stand down for this reason.
    StandDown(String),
    /// Fail with this message.
    Fail(String),
}

/// The decision on `tried`, where `required` is the value of [`REQUIRE_VARIABLE`]: a run that sets it
/// fails where it would stand down.
#[must_use]
pub fn settle_given(tried: Tried, required: Option<&OsStr>) -> Settled {
    match tried {
        Tried::Another(group) => Settled::Use(group),
        Tried::Lacks(lack) if required.is_some() => Settled::Fail(format!(
            "{REQUIRE_VARIABLE} is set and this host gives no second group: {}",
            lack.reason()
        )),
        Tried::Lacks(lack) => Settled::StandDown(lack.reason()),
        Tried::Failed { group, error } => Settled::Fail(format!(
            "giving a file to group {group} failed, and not in the way a refusal does: {error}"
        )),
    }
}

/// Acts on `tried` in the case that calls it: the group to use, or nothing after the line that says
/// why the case stands down.
///
/// # Panics
///
/// Panics where the run requires a second group and there is none, or where the host failed in a
/// way that is not a refusal.
#[must_use]
pub fn settle(tried: Tried) -> Option<u32> {
    match settle_given(tried, std::env::var_os(REQUIRE_VARIABLE).as_deref()) {
        Settled::Use(group) => Some(group),
        Settled::StandDown(reason) => {
            super::stand_down(&reason);
            None
        }
        Settled::Fail(message) => panic!("{message}"),
    }
}

/// A group of this account other than the one a new file in `directory` is given, which the host
/// lets a file be given to, or `None` after the line that says why the case stands down.
///
/// It makes a file of its own in `directory`, learns the group the file is given (a new file takes
/// its directory's group on macOS and this process's on Linux), tries the change to each other
/// group of the account, and removes the file by the path it made. A case that gives a directory
/// the group, as one that makes a directory pass its group on does, takes the same answer: the host
/// accepts a group for a file where it accepts it for a directory.
///
/// # Panics
///
/// Panics where the probe cannot be made, read or removed, where the groups of the account cannot be
/// listed, and as [`settle`] does.
#[must_use]
pub fn another_group_where_possible(directory: &Path) -> Option<u32> {
    let probe = directory.join(".group-probe");
    std::fs::write(&probe, b"").expect("the probe file of the second-group check is made");
    let given = std::fs::metadata(&probe)
        .expect("the probe file of the second-group check is read")
        .gid();
    let supplementary: Vec<u32> = rustix::process::getgroups()
        .expect("this process's groups are listed")
        .into_iter()
        .map(rustix::process::Gid::as_raw)
        .collect();
    let candidates = candidate_groups(&supplementary, rustix::process::getegid().as_raw());
    let map = std::fs::read_to_string("/proc/self/gid_map").ok();
    let tried = try_groups(given, &candidates, map.as_deref(), |group| {
        std::os::unix::fs::chown(&probe, None, Some(group))
    });
    std::fs::remove_file(&probe).expect("the probe file of the second-group check goes");
    settle(tried)
}
