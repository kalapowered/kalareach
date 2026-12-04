//! What a namespace leaves out of the host a case runs on: the users a file's access list may name.
//!
//! A user namespace that maps one user reads every other user id as an unmapped number, and the
//! kernel refuses a file's access list that names one with `EINVAL`. A case that gives a file a
//! list of named users needs a host that maps them, but only the host's own answer says whether it
//! does, so the case sets the list itself and passes the answer here, with the namespace's user
//! map, which tells that refusal from any other.
//!
//! Where the host leaves the users out the case stands down: it writes one line that says why (see
//! [`super::stand_down`]) and returns, unless [`MAPPED_USERS_VARIABLE`] is set, which a run that has
//! to show the case ran sets. An answer that is no refusal of an unmapped user fails the case: it
//! says the host is broken, not that it lacks mapped users.

use std::ffi::OsStr;
use std::io;

/// Set where the users a list names must be mapped: a host whose user namespace leaves them out then
/// fails the cases that need them, rather than saying why they did not run.
pub const MAPPED_USERS_VARIABLE: &str = "KR_REQUIRE_MAPPED_USERS";

/// Whether the user map `map` (the text of `/proc/self/uid_map`) leaves `user` out, so that no
/// list inside the namespace can name it.
#[must_use]
pub fn user_is_left_out(_map: &str, _user: u32) -> bool {
    true
}

/// What the host said to a list that names users.
#[derive(Debug)]
pub enum Tried {
    /// The host took the list.
    Taken,
    /// The host refused the list, and the user map leaves out these of the users it names.
    Unmapped(Vec<u32>),
    /// The host answered in a way that is no refusal of an unmapped user: the host is broken, and
    /// the case must say so.
    Failed(io::Error),
}

/// Reads what the host said, `answer`, to a list that names `users`, against `map`, the text of this
/// process's user map where it has one.
///
/// The kernel's refusal of an unmapped user is the error number `EINVAL`, and it is the namespace's
/// when the map leaves at least one of the users out. `EINVAL` with every user mapped, a volume that
/// takes no list or a shorter one, and every other answer are [`Tried::Failed`].
#[must_use]
pub fn try_list(_users: &[u32], _map: Option<&str>, _answer: io::Result<()>) -> Tried {
    Tried::Failed(io::Error::other("the answer is not read yet"))
}

/// What a case does after the list was tried.
#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    /// Run on with the list.
    Run,
    /// Stand down for this reason.
    StandDown(String),
    /// Fail with this message.
    Fail(String),
}

/// The decision on `tried`, where `required` is the value of [`MAPPED_USERS_VARIABLE`]: a run that
/// sets it fails where it would stand down.
#[must_use]
pub fn settle_list_given(_tried: Tried, _required: Option<&OsStr>) -> Settled {
    Settled::Fail(String::new())
}

/// Acts on `tried` in the case that calls it: whether to run on, or nothing after the line that
/// says why the case stands down.
///
/// # Panics
///
/// Panics where the run requires mapped users and the host leaves them out, or where the host
/// answered in a way that is no refusal of an unmapped user.
#[must_use]
pub fn settle_list(_tried: Tried) -> bool {
    true
}

/// The text of this process's user map, where `/proc` gives one.
#[must_use]
pub fn this_user_map() -> Option<String> {
    std::fs::read_to_string("/proc/self/uid_map").ok()
}
