//! The one line of `kr doctor` that says where the daily read of the update pointer stands.
//!
//! The line reads what the notice keeps and the configuration document, and asks no one: a
//! diagnostic makes no request of its own.

use kr_ipc::paths::HostPaths;
use kr_protocol::hostinfo::export::Sentence;
use kr_protocol::hostinfo::{DoctorCheck, DoctorStatus};

use crate::update::pointer;
use crate::update_notice::{self, CHECK_KEY, CHECK_VARIABLE};

/// The identifier the check is published under.
pub const UPDATE_CHECK: &str = "update-check";

/// What the check examines.
const TITLE: &str =
    "The daily read of the update pointer that says when a newer host release is out";

/// What the check says of the daily read: that this build makes none, that something turned it
/// off, that the person was not told yet, or when it last ran and what it found.
#[must_use]
pub fn check() -> DoctorCheck {
    if pointer::locations().is_none() {
        return DoctorCheck::new(
            UPDATE_CHECK,
            TITLE,
            DoctorStatus::NotApplicable,
            Sentence::new().stated("this build holds no update pointer, so kr reads none"),
            None,
        );
    }
    if std::env::var_os(CHECK_VARIABLE).is_some_and(|value| !value.is_empty() && value != "0") {
        return off(CHECK_VARIABLE, " is set, so kr reads no update pointer");
    }
    let Ok(paths) = HostPaths::discover() else {
        return unread();
    };
    let turned_off = crate::resolve::select(&paths, None)
        .ok()
        .map(|environment| crate::doctor::configuration::load(&environment.paths))
        .and_then(|loaded| loaded.document)
        .is_some_and(|document| !document.updates.check_is_on());
    if turned_off {
        return off(CHECK_KEY, " is off, so kr reads no update pointer");
    }
    if !update_notice::was_told(&paths) {
        return DoctorCheck::new(
            UPDATE_CHECK,
            TITLE,
            DoctorStatus::Ok,
            Sentence::new().stated(
                "setup has not yet told what the daily read does, so kr reads no update pointer",
            ),
            None,
        );
    }
    let Some(last) = update_notice::last_read(&paths) else {
        return DoctorCheck::new(
            UPDATE_CHECK,
            TITLE,
            DoctorStatus::Ok,
            Sentence::new().stated("kr has not read the update pointer yet"),
            None,
        );
    };
    // The same question the notice asks: does the release it names earn a line? A host that rolled
    // back gets none for a release at or below the one it left, though `kr host update` run by
    // hand would take that release.
    let newer = last.sequence.is_some_and(|named| {
        pointer::Standing::of_this_host().is_some_and(|host| host.worth_a_line(named))
    });
    if newer {
        return DoctorCheck::new(
            UPDATE_CHECK,
            TITLE,
            DoctorStatus::Warning,
            asked(last.asked, Found::Newer),
            Some("run kr host update"),
        );
    }
    let found = if last.release.is_some() {
        Found::NothingNewer
    } else {
        Found::NoAnswer
    };
    DoctorCheck::new(
        UPDATE_CHECK,
        TITLE,
        DoctorStatus::Ok,
        asked(last.asked, found),
        None,
    )
}

/// What the last ask of the update pointer found.
#[derive(Clone, Copy)]
enum Found {
    /// A release that `kr host update` would take.
    Newer,
    /// An answer that names no such release.
    NothingNewer,
    /// No answer yet.
    NoAnswer,
}

/// The line about the last ask: the second it was made at, counted from 1970, and what it found.
fn asked(second: u64, found: Found) -> Sentence {
    match found {
        Found::Newer => Sentence::new()
            .stated("the update pointer, last asked for at second ")
            .number(second)
            .stated(" since 1970, names a release above the one that runs"),
        Found::NothingNewer => Sentence::new()
            .stated("kr reads the update pointer once a day; it was last asked for at second ")
            .number(second)
            .stated(" since 1970, and none is newer"),
        Found::NoAnswer => Sentence::new()
            .stated("kr reads the update pointer once a day; it was last asked for at second ")
            .number(second)
            .stated(" since 1970, and has given no answer yet"),
    }
}

/// The check of a read that something turned off.
fn off(name: &'static str, rest: &'static str) -> DoctorCheck {
    DoctorCheck::new(
        UPDATE_CHECK,
        TITLE,
        DoctorStatus::Ok,
        Sentence::new().stated(name).stated(rest),
        None,
    )
}

/// The check where this host's state could not be found.
fn unread() -> DoctorCheck {
    DoctorCheck::new(
        UPDATE_CHECK,
        TITLE,
        DoctorStatus::NotApplicable,
        Sentence::new()
            .stated("this host's state directory is not known, so the last read is not either"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::{Found, asked};

    /// KR-REQ-26.09: the line about the last ask gives the second of the ask as a plain number
    /// and says what the ask found.
    #[test]
    fn the_line_about_the_last_ask_names_the_second_and_what_it_found() {
        assert_eq!(
            asked(86_400, Found::Newer).render(),
            "the update pointer, last asked for at second 86400 since 1970, names a release above the one that runs"
        );
        assert_eq!(
            asked(86_400, Found::NothingNewer).render(),
            "kr reads the update pointer once a day; it was last asked for at second 86400 since 1970, and none is newer"
        );
        assert_eq!(
            asked(86_400, Found::NoAnswer).render(),
            "kr reads the update pointer once a day; it was last asked for at second 86400 since 1970, and has given no answer yet"
        );
    }
}
