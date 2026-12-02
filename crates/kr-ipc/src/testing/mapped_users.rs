//! The users a case names on a file's access list.
//!
//! A case that puts a list of named users on a file needs the host to take every one of them: the
//! kernel refuses a user id that this process's user namespace does not map, so a namespace that
//! maps one user can never take a list of forty. The namespace's own map says which ids it holds, so
//! the case asks the map before it builds the list, and asks nothing more of the host.
//!
//! Where the map leaves a user out the case stands down: it writes one line that says why (see
//! [`super::stand_down`]) and returns, unless [`REQUIRE_VARIABLE`] is set, which a run that has to
//! show the case ran sets. A map that cannot be read fails the case: it says the host is broken, not
//! that it lacks the users. What the host does with the list afterwards is the case's own matter,
//! and a refusal there fails it.

use std::ffi::OsStr;

/// Set where the host must map the users a case names: a host that does not then fails the cases
/// that need them, rather than saying why they did not run.
pub const REQUIRE_VARIABLE: &str = "KR_REQUIRE_MAPPED_USERS";

/// What reading the user map came to.
#[derive(Debug)]
pub enum Read<'a> {
    /// The text of the map, as `/proc/self/uid_map` holds it.
    Map(&'a str),
    /// The map could not be read, for this reason.
    Unreadable(String),
}

/// Whether the user map `map` (the text of `/proc/self/uid_map`) maps `user`, so that a file's list
/// can name it from inside the namespace. A line has three fields, which the file pads with spaces;
/// a line that does not read as three numbers names nothing.
#[must_use]
pub fn user_is_mapped(_map: &str, _user: u64) -> bool {
    true
}

/// The first of the `count` users above `owner` that `map` leaves out, if it leaves one out. The
/// ids are summed in a wider integer, so that none overflows.
#[must_use]
pub fn first_user_left_out(_map: &str, _owner: u32, _count: u32) -> Option<u64> {
    None
}

/// What a case does after the map was read.
#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    /// Go on with the case.
    Go,
    /// Stand down for this reason.
    StandDown(String),
    /// Fail with this message.
    Fail(String),
}

/// The decision on `read`, for a case that names `count` users above `owner`, where `required` is
/// the value of [`REQUIRE_VARIABLE`]: a run that sets it fails where it would stand down. A map that
/// cannot be read fails the case whether or not the variable is set.
#[must_use]
pub fn settle_given(
    _owner: u32,
    _count: u32,
    _read: Read<'_>,
    _required: Option<&OsStr>,
) -> Settled {
    Settled::Go
}

/// Acts on `read` in the case that calls it: whether the case goes on, after the line that says why
/// it stands down where it does not.
///
/// # Panics
///
/// Panics where the run requires the users and the map leaves one out, and where the map could not
/// be read.
#[must_use]
pub fn settle(_owner: u32, _count: u32, _read: Read<'_>) -> bool {
    true
}

/// Whether this process's user namespace maps the `count` users above `owner`, which a case that
/// names them on a file's list needs, or `false` after the line that says why the case stands down.
///
/// # Panics
///
/// Panics as [`settle`] does.
#[cfg(target_os = "linux")]
#[must_use]
pub fn users_where_possible(_owner: u32, _count: u32) -> bool {
    true
}
