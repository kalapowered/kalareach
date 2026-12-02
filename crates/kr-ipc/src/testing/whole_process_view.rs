//! The whole machine's process table, for the cases that read it.
//!
//! A case that measures the work of every process on the machine needs this process to see them all.
//! The kernel gives a process the table of its own process namespace, and the initial one is the only
//! namespace whose table is the machine's, so the case asks which namespace it is in before it reads
//! the table or starts anything.
//!
//! Where the process is in another namespace the case stands down: it writes one line that says why
//! (see [`super::stand_down`]) and returns, unless [`REQUIRE_VARIABLE`] is set, which a run that has
//! to show the case ran sets. A namespace that cannot be read fails the case: it says the host is
//! broken, not that it lacks the whole table. Only Linux has process namespaces; elsewhere the
//! answer is that the table is whole, and what the machine's reader makes of the host stays the
//! case's own matter.

use std::ffi::OsStr;
use std::path::Path;

/// Set where the process must see the whole machine's table: a host that does not then fails the
/// cases that need it, rather than saying why they did not run.
pub const REQUIRE_VARIABLE: &str = "KR_REQUIRE_INITIAL_PID_NAMESPACE";

/// The kernel's name for the initial process namespace: the link `/proc/self/ns/pid` reads this in
/// the namespace that holds the whole machine's processes, and another name in any other.
pub const INITIAL_PID_NAMESPACE: &str = "pid:[4026531836]";

/// What reading this process's process namespace came to.
#[derive(Debug)]
pub enum Read<'a> {
    /// The name the kernel gives the namespace, as `/proc/self/ns/pid` reads.
    Name(&'a str),
    /// The link could not be read, for this reason.
    Unreadable(String),
    /// This target has no process namespaces to read.
    NotLinux,
}

/// What a case does after the namespace was read.
#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    /// Go on with the case.
    Go,
    /// Stand down for this reason.
    StandDown(String),
    /// Fail with this message.
    Fail(String),
}

/// The decision on `read`, where `required` is the value of [`REQUIRE_VARIABLE`]: a run that sets it
/// fails where it would stand down. A namespace that cannot be read fails the case whether or not
/// the variable is set.
#[must_use]
pub fn settle_given(read: Read<'_>, required: Option<&OsStr>) -> Settled {
    match read {
        Read::NotLinux => Settled::Go,
        Read::Unreadable(error) => Settled::Fail(format!(
            "the process namespace of this process cannot be read: {error}"
        )),
        Read::Name(name) if name == INITIAL_PID_NAMESPACE => Settled::Go,
        Read::Name(name) => {
            let reason = format!(
                "this runs in process namespace {name}, so its process table is not the whole \
                 machine's"
            );
            if required.is_some() {
                Settled::Fail(format!(
                    "{REQUIRE_VARIABLE} is set and this host shows no whole process table: {reason}"
                ))
            } else {
                Settled::StandDown(reason)
            }
        }
    }
}

/// Acts on `read` in the case that calls it: whether the case goes on, after the line that says why
/// it stands down where it does not.
///
/// # Panics
///
/// Panics where the run requires the whole table and this is another namespace, and where the
/// namespace could not be read.
#[must_use]
pub fn settle(read: Read<'_>) -> bool {
    match settle_given(read, std::env::var_os(REQUIRE_VARIABLE).as_deref()) {
        Settled::Go => true,
        Settled::StandDown(reason) => {
            super::stand_down(&reason);
            false
        }
        Settled::Fail(message) => panic!("{message}"),
    }
}

/// As `whole_process_view_where_possible`, for the namespace link at `path`: a link that cannot be
/// read fails the case, whether or not the run requires the whole table, and the failure names the
/// link.
///
/// # Panics
///
/// Panics as [`settle`] does.
#[must_use]
pub fn whole_process_view_where_possible_at(path: &Path) -> bool {
    match std::fs::read_link(path) {
        Ok(name) => settle(Read::Name(&name.to_string_lossy())),
        Err(error) => settle(Read::Unreadable(format!("{}: {error}", path.display()))),
    }
}

/// Whether this process is in the initial process namespace, so that its table is the machine's, or
/// `false` after the line that says why the case stands down.
///
/// # Panics
///
/// Panics as [`settle`] does.
#[cfg(target_os = "linux")]
#[must_use]
pub fn whole_process_view_where_possible() -> bool {
    whole_process_view_where_possible_at(Path::new("/proc/self/ns/pid"))
}

/// Whether this process sees the whole machine's table, which a target that is not Linux does by
/// having no process namespaces.
///
/// # Panics
///
/// Panics as [`settle`] does.
#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn whole_process_view_where_possible() -> bool {
    settle(Read::NotLinux)
}
