//! What a namespace leaves out of the host a case runs on: the users a file's access list may name,
//! and the machine's own process table.
//!
//! A user namespace that maps one user reads every other user id as an unmapped number, and the
//! kernel refuses a file's access list that names one with `EINVAL`. A case that gives a file a
//! list of named users needs a host that maps them, but only the host's own answer says whether it
//! does, so the case sets the list itself and passes the answer here, with the namespace's user
//! map, which tells that refusal from any other.
//!
//! A process namespace of its own holds only the processes started inside it, so a case that reads
//! the whole machine's process table has nothing to read there. The case asks whether its process
//! runs in the machine's own process namespace and passes the answer here.
//!
//! Where the host lacks what the case needs the case stands down: it writes one line that says why
//! (see [`super::stand_down`]) and returns, unless the variable of that precondition
//! ([`MAPPED_USERS_VARIABLE`], [`INITIAL_PID_NAMESPACE_VARIABLE`]) is set, which a run that has to
//! show the case ran sets. An answer that is no refusal of the precondition fails the case: it says
//! the host is broken, not that it lacks the precondition.

use std::ffi::OsStr;
use std::io;

/// Set where the users a list names must be mapped: a host whose user namespace leaves them out then
/// fails the cases that need them, rather than saying why they did not run.
pub const MAPPED_USERS_VARIABLE: &str = "KR_REQUIRE_MAPPED_USERS";

/// Set where a case that reads the whole machine's process table must run in the machine's own
/// process namespace: a process in a namespace of its own then fails the case, rather than the case
/// saying why it did not run.
pub const INITIAL_PID_NAMESPACE_VARIABLE: &str = "KR_REQUIRE_INITIAL_PID_NAMESPACE";

/// Whether the user map `map` (the text of `/proc/self/uid_map`) leaves `user` out, so that no
/// list inside the namespace can name it.
#[must_use]
pub fn user_is_left_out(map: &str, user: u32) -> bool {
    // A user map and a group map are written in one format.
    super::second_group::group_is_left_out(map, user)
}

/// The reason a stood-down case gives for the users a list names that the map leaves out.
fn unmapped_reason(users: &[u32]) -> String {
    format!(
        "this user namespace does not map {} of the users the list names, from user {}, so the \
         kernel refuses it",
        users.len(),
        users.first().copied().unwrap_or_default()
    )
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
pub fn try_list(users: &[u32], map: Option<&str>, answer: io::Result<()>) -> Tried {
    let error = match answer {
        Ok(()) => return Tried::Taken,
        Err(error) => error,
    };
    if error.raw_os_error() == Some(libc::EINVAL) {
        let left_out: Vec<u32> = map.map_or_else(Vec::new, |map| {
            users
                .iter()
                .copied()
                .filter(|user| user_is_left_out(map, *user))
                .collect()
        });
        if !left_out.is_empty() {
            return Tried::Unmapped(left_out);
        }
    }
    Tried::Failed(error)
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
pub fn settle_list_given(tried: Tried, required: Option<&OsStr>) -> Settled {
    match tried {
        Tried::Taken => Settled::Run,
        Tried::Unmapped(users) if required.is_some() => Settled::Fail(format!(
            "{MAPPED_USERS_VARIABLE} is set and this host leaves users out: {}",
            unmapped_reason(&users)
        )),
        Tried::Unmapped(users) => Settled::StandDown(unmapped_reason(&users)),
        Tried::Failed(error) => Settled::Fail(format!(
            "the host's answer to the list is no refusal of an unmapped user: {error}"
        )),
    }
}

/// Acts on `tried` in the case that calls it: whether to run on, or nothing after the line that
/// says why the case stands down.
///
/// # Panics
///
/// Panics where the run requires mapped users and the host leaves them out, or where the host
/// answered in a way that is no refusal of an unmapped user.
#[must_use]
pub fn settle_list(tried: Tried) -> bool {
    match settle_list_given(tried, std::env::var_os(MAPPED_USERS_VARIABLE).as_deref()) {
        Settled::Run => true,
        Settled::StandDown(reason) => {
            super::stand_down(&reason);
            false
        }
        Settled::Fail(message) => panic!("{message}"),
    }
}

/// The decision on `answer`, where `required` is the value of [`INITIAL_PID_NAMESPACE_VARIABLE`].
///
/// `answer` is whether this process runs in the machine's own process namespace, or why that could
/// not be read. A process in the machine's own namespace runs the case. A process in a namespace of
/// its own stands the case down, or fails it where the run sets the variable. An answer that could
/// not be read fails the case: it is no lack of the machine's namespace.
#[must_use]
pub fn settle_namespace_given(answer: Result<bool, String>, required: Option<&OsStr>) -> Settled {
    const REASON: &str = "this process runs in a process namespace of its own, so its process \
                          table is not the whole machine's";
    match answer {
        Ok(true) => Settled::Run,
        Ok(false) if required.is_some() => Settled::Fail(format!(
            "{INITIAL_PID_NAMESPACE_VARIABLE} is set and {REASON}"
        )),
        Ok(false) => Settled::StandDown(REASON.to_owned()),
        Err(why) => Settled::Fail(format!(
            "this process's process namespace could not be read: {why}"
        )),
    }
}

/// Acts on `answer` in the case that calls it: whether to run on, or nothing after the line that
/// says why the case stands down.
///
/// # Panics
///
/// Panics where the run requires the machine's own process namespace and this process runs in
/// another, or where the namespace could not be read.
#[must_use]
pub fn settle_namespace(answer: Result<bool, String>) -> bool {
    match settle_namespace_given(
        answer,
        std::env::var_os(INITIAL_PID_NAMESPACE_VARIABLE).as_deref(),
    ) {
        Settled::Run => true,
        Settled::StandDown(reason) => {
            super::stand_down(&reason);
            false
        }
        Settled::Fail(message) => panic!("{message}"),
    }
}

/// The text of this process's user map, where `/proc` gives one.
#[must_use]
pub fn this_user_map() -> Option<String> {
    std::fs::read_to_string("/proc/self/uid_map").ok()
}
