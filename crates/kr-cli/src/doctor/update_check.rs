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

/// What the check says of the daily read: that this build makes none, that something stops or
/// turned it off, that the person was not told yet, or when it last ran and what it found.
#[must_use]
pub fn check() -> DoctorCheck {
    if pointer::locations().is_none() {
        return DoctorCheck::new(
            UPDATE_CHECK,
            TITLE,
            DoctorStatus::NotApplicable,
            Sentence::new()
                .stated("this build holds no update pointer, so the daily read does not run"),
            None,
        );
    }
    if update_notice::variable_stops(std::env::var_os(CHECK_VARIABLE).as_ref()) {
        return off(CHECK_VARIABLE, " is set, so the daily read does not run");
    }
    let Ok(paths) = HostPaths::discover() else {
        return unread();
    };
    of_this_host(&paths)
}

/// The check for a host that this build and the variable leave a daily read: the document is
/// asked first, as the notice asks it, then the mark of the telling and the record of the last
/// ask.
fn of_this_host(paths: &HostPaths) -> DoctorCheck {
    if let Some(loaded) = crate::resolve::select(paths, None)
        .ok()
        .map(|environment| crate::doctor::configuration::load(&environment.paths))
    {
        // The notice's own gate: with an update channel named, or a document that cannot be used,
        // `kr host update` does not take its release from the pointer and the daily read does not
        // run.
        if !pointer::takes_the_pointer(&loaded) {
            return DoctorCheck::new(
                UPDATE_CHECK,
                TITLE,
                DoctorStatus::Ok,
                Sentence::new().stated(
                    "the configuration names an update channel or cannot be used, so the daily read does not run",
                ),
                None,
            );
        }
        if loaded
            .document
            .as_ref()
            .is_some_and(|document| !document.updates.check_is_on())
        {
            return off(CHECK_KEY, " is off, so the daily read does not run");
        }
    }
    if !update_notice::was_told(paths) {
        return DoctorCheck::new(
            UPDATE_CHECK,
            TITLE,
            DoctorStatus::Ok,
            Sentence::new()
                .stated("setup has not yet told what the daily read does, so it does not run"),
            None,
        );
    }
    let Some(last) = update_notice::last_read(paths) else {
        return DoctorCheck::new(
            UPDATE_CHECK,
            TITLE,
            DoctorStatus::Ok,
            Sentence::new().stated("the daily read has not run yet"),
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
            .stated("the daily read last asked for the update pointer at second ")
            .number(second)
            .stated(" since 1970, and it names a release above the one that runs"),
        Found::NothingNewer => Sentence::new()
            .stated("the daily read last asked for the update pointer at second ")
            .number(second)
            .stated(" since 1970, and none is newer"),
        Found::NoAnswer => Sentence::new()
            .stated("the daily read last asked for the update pointer at second ")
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
    use kr_ipc::paths::{HostPaths, write_owner_only_file};
    use kr_protocol::hostinfo::DoctorStatus;
    use kr_protocol::hostinfo::configuration::{ConfigurationDocument, contents};
    use kr_protocol::scalars::Nullable;

    use super::{Found, asked, of_this_host};

    /// KR-REQ-26.09: the line about the last ask gives the second of the ask as a plain number
    /// and says what the ask found.
    #[test]
    fn the_line_about_the_last_ask_names_the_second_and_what_it_found() {
        assert_eq!(
            asked(86_400, Found::Newer).render(),
            "the daily read last asked for the update pointer at second 86400 since 1970, and it names a release above the one that runs"
        );
        assert_eq!(
            asked(86_400, Found::NothingNewer).render(),
            "the daily read last asked for the update pointer at second 86400 since 1970, and none is newer"
        );
        assert_eq!(
            asked(86_400, Found::NoAnswer).render(),
            "the daily read last asked for the update pointer at second 86400 since 1970, and has given no answer yet"
        );
    }

    /// A host in a folder of the case's own whose configuration document holds `text`.
    fn host_holding(text: &str) -> (kr_ipc::testing::TempHost, HostPaths) {
        let temp = kr_ipc::testing::TempHost::create();
        let paths = HostPaths::new(temp.root().join("r"), temp.root().join("s")).expect("roots");
        let environment = paths.environment(paths.open_environment_id().expect("an environment"));
        let path = crate::doctor::configuration::document_path(&environment);
        std::fs::create_dir_all(path.parent().expect("a directory")).expect("the state directory");
        write_owner_only_file(&path, text.as_bytes()).expect("the document");
        (temp, paths)
    }

    /// The text of a usable document that `edit` shapes.
    fn document(edit: impl FnOnce(&mut ConfigurationDocument)) -> String {
        let mut document = ConfigurationDocument::empty();
        document.revision = 1;
        edit(&mut document);
        contents(&document)
    }

    /// KR-REQ-26.09: where the notice's own gate stops the daily read, because an update channel is
    /// named or the document cannot be used, the doctor says in a sentence of its own that the
    /// daily read does not run; a plain host gets another line.
    #[test]
    fn the_doctor_says_that_the_daily_read_does_not_run_where_the_gate_stops_it() {
        let named = document(|document| {
            document.updates.source = Nullable::some("https://channel.example/".to_owned());
        });
        let unusable = "this is not a configuration document".to_owned();
        for (what, text) in [
            ("an update channel is named", named),
            ("the document cannot be used", unusable),
        ] {
            let (_temp, paths) = host_holding(&text);
            let found = of_this_host(&paths);
            assert_eq!(found.status, DoctorStatus::Ok, "{what}");
            assert!(
                found
                    .detail()
                    .contains("names an update channel or cannot be used"),
                "{what}: {}",
                found.detail()
            );
        }
        let (_temp, paths) = host_holding(&document(|_| {}));
        let plain = of_this_host(&paths);
        assert!(
            !plain.detail().contains("names an update channel"),
            "a plain host: {}",
            plain.detail()
        );
    }
}
